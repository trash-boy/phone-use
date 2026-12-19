//! Session relay handshake, platform services, and socket lifecycle.
use super::*;

impl Session {
    pub(crate) async fn hello(self: &Arc<Self>, frame: Frame, outbound: mpsc::Sender<Frame>) -> anyhow::Result<()> {
        anyhow::ensure!(frame.kind == relay::HELLO, "DeviceHello required first");
        let hello_json: Value = serde_json::from_slice(&frame.payload)?;
        let device = validate_device(&hello_json)?;
        anyhow::ensure!(
            device.serial_number == self.device.serial_number
                && device.product_id == self.device.product_id
                && device.vendor_id == self.device.vendor_id,
            "DeviceHello identity mismatch"
        );
        anyhow::ensure!(device.platform == self.device.platform, "Device platform mismatch");
        if device.product_name.is_some() && device.product_name != self.device.product_name {
            *self.hello_name.lock().unwrap_or_else(|e| e.into_inner()) = device.product_name.clone();
        }
        // which page build drives the device: an old tab left open keeps its old device code
        let client_build: String = hello_json["build"]
            .as_str()
            .unwrap_or("unknown")
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            .take(40)
            .collect();
        eprintln!(
            "{} event=device_hello session={} client_build={client_build} server_build={BUILD}{}",
            chrono::Utc::now().to_rfc3339(),
            self.id,
            if client_build == BUILD { "" } else { " stale_client=true" }
        );
        self.hello.cancel();
        let controller = BrowserController::new(
            self.device.platform,
            self.device.serial_number.clone(),
            outbound.clone(),
            self.cancel.clone(),
        );
        self.node_lease.store(hello_json["taskLease"] == true, Ordering::Release);
        controller.set_log_session(&self.id);
        controller.set_control_fence(self.control.fence());
        self.controller.set(controller).map_err(|_| anyhow::anyhow!("Duplicate DeviceHello"))?;
        *self.state.lock().await = "connected".into();
        // Hello accepted. Device readiness then follows the browser's frame 17 events
        // (Android is ready at once: its executor predates events).
        outbound
            .send(Frame::json(relay::EVENT, 0, &json!({"ready":true,"deviceId":self.device.serial_number})))
            .await
            .map_err(|_| anyhow::anyhow!("Relay closed"))?;
        Ok(())
    }
    /// A frame 19 service call runs beside the executor traffic; its frame 18 reply carries the call's ID.
    fn service_call(self: &Arc<Self>, frame: Frame, outbound: mpsc::Sender<Frame>) -> anyhow::Result<()> {
        anyhow::ensure!(frame.request_id != 0, "Invalid service call");
        let id = frame.request_id;
        let input: Value = serde_json::from_slice(&frame.payload)?;
        let signing = input["service"] == "wdaSign";
        let limiter = if signing { &self.sign_calls } else { &self.service_calls };
        let Ok(permit) = limiter.clone().try_acquire_owned() else {
            let busy = json!({"ok":false,"error": if signing {
                "WDA signing is already in progress for this session"
            } else {
                "Too many service calls in flight"
            }});
            let _ = outbound.try_send(Frame::json(relay::SERVICE_REPLY, id, &busy));
            return Ok(());
        };
        let session = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let Some(gateway) = session.gateway.upgrade() else {
                return;
            };
            let started = Instant::now();
            let caller = Caller {
                session_id: &session.id,
                platform: session.device.platform,
                device_id: &session.device.serial_number,
            };
            let call = gateway.services.call(caller, &input);
            let reply = tokio::select! {
                biased;
                _ = session.cancel.cancelled() => return,
                reply = call => reply,
            };
            // Only known names reach the log; the call itself may carry caller content.
            const KNOWN: [&str; 5] = ["fetch", "pairRecord.get", "pairRecord.put", "pairRecord.delete", "wdaSign"];
            let service = input["service"].as_str().filter(|name| KNOWN.contains(name)).unwrap_or("unknown");
            // Upstream errors may carry secrets; log only a stable service classification.
            let error = service_error_log(&reply);
            let status = reply["result"]["status"].as_u64().map(|s| format!(" status={s}")).unwrap_or_default();
            eprintln!(
                "{} event=service_call session={} service={service} ok={}{status} duration_ms={}{}",
                chrono::Utc::now().to_rfc3339(),
                session.id,
                reply["ok"] == true,
                started.elapsed().as_millis(),
                error
            );
            let _ = outbound.send(Frame::json(relay::SERVICE_REPLY, id, &reply)).await;
        });
        Ok(())
    }
    /// Common session protocol for WebSockets and trusted in-process transports.
    pub(crate) async fn receive_frame(
        self: &Arc<Self>,
        frame: Frame,
        outbound: mpsc::Sender<Frame>,
    ) -> anyhow::Result<()> {
        match frame.kind {
            relay::OBSERVATION_IMAGE => {
                self.controller
                    .get()
                    .ok_or_else(|| anyhow::anyhow!("Image before DeviceHello"))?
                    .handle_image(frame)
                    .await
            }
            relay::RESULT => {
                self.controller
                    .get()
                    .ok_or_else(|| anyhow::anyhow!("Result before DeviceHello"))?
                    .handle_result(frame)
                    .await
            }
            relay::EVENT => {
                self.controller.get().ok_or_else(|| anyhow::anyhow!("Event before DeviceHello"))?.handle_event(&frame)
            }
            relay::SERVICE_CALL => self.service_call(frame, outbound),
            relay::PING => outbound
                .send(Frame::json(relay::PONG, frame.request_id, &Value::Null))
                .await
                .map_err(|_| anyhow::anyhow!("Relay closed")),
            relay::PONG => Ok(()),
            _ => Err(anyhow::anyhow!("Invalid relay message")),
        }
    }
    pub(super) async fn websocket(self: Arc<Self>, socket: WebSocket) {
        let (sink, mut source) = socket.split();
        let (outbound, frames) = mpsc::channel::<Frame>(64);
        let alive = Arc::new(AtomicBool::new(true));
        let writer_alive = alive.clone();
        let cancel = self.cancel.clone();
        let writer = tokio::spawn(crate::heartbeat::write_frames(
            sink,
            frames,
            writer_alive,
            cancel,
            self.id.clone(),
            self.close_reason.clone(),
        ));
        let deadline = tokio::time::sleep(Duration::from_secs(10));
        tokio::pin!(deadline);
        let mut hello = false;
        let started = Instant::now();
        let mut frames_received = 0u64;
        let mut bytes_received = 0u64;
        eprintln!(
            "{} event=ws_opened session={} namespace={}",
            chrono::Utc::now().to_rfc3339(),
            self.id,
            self.namespace
        );
        let reason = loop {
            let next = tokio::select! {
                biased;
                _ = self.cancel.cancelled() => break "cancel",
                _ = &mut deadline, if !hello => break "hello_timeout",
                next = source.next() => next,
            };
            if let Some(Ok(Message::Binary(bytes))) = &next {
                frames_received += 1;
                bytes_received += bytes.len() as u64;
            }
            let result = match next {
                Some(Ok(Message::Binary(bytes))) => match Frame::decode(&bytes) {
                    Ok(frame) if !hello => {
                        hello = true;
                        self.hello(frame, outbound.clone()).await
                    }
                    Ok(frame) => self.receive_frame(frame, outbound.clone()).await,
                    Err(e) => Err(e.into()),
                },
                Some(Ok(Message::Pong(_))) => {
                    alive.store(true, Ordering::SeqCst);
                    Ok(())
                }
                Some(Ok(Message::Ping(_))) => Ok(()),
                Some(Ok(Message::Close(_))) => break "browser_close",
                Some(Err(_)) => break "socket_error",
                None => break "eof",
                _ => break "unsupported_frame",
            };
            if let Err(error) = result {
                // Only fixed categories leave this boundary: SDK/device error strings
                // may contain caller-supplied content or access-bearing URLs.
                let category = match error.to_string().as_str() {
                    "Invalid relay header" | "Invalid relay length" => "invalid_frame",
                    "Invalid device event" | "Device event identity mismatch" => "invalid_event",
                    "Invalid service call" => "invalid_service_call",
                    "Relay closed" => "relay_closed",
                    _ => "invalid_protocol_or_hello",
                };
                eprintln!(
                    "{} event=ws_protocol_error session={} category={category}",
                    chrono::Utc::now().to_rfc3339(),
                    self.id
                );
                break "protocol_error";
            }
        };
        self.close_reason.record(reason);
        let reason = self.close_reason.get();
        eprintln!(
            "{} event=ws_closed session={} namespace={} reason={reason} duration_ms={} frames_received={frames_received} bytes_received={bytes_received}",
            chrono::Utc::now().to_rfc3339(),
            self.id,
            self.namespace,
            started.elapsed().as_millis()
        );
        self.close_with_reason(reason).await;
        let _ = writer.await;
    }
}
