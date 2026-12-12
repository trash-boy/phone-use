//! Session admission, command deduplication, serial execution, and delivery receipts.
use super::*;

impl Session {
    pub(super) async fn wait_result(
        &self,
        mut result: watch::Receiver<Option<Result<Output>>>,
        cancel: CancellationToken,
    ) -> Result<Output> {
        loop {
            if let Some(value) = result.borrow().clone() {
                return value;
            }
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err(ApiError::new(410, "Session closed")),
                _ = cancel.cancelled() => return Err(ApiError::new(409, "Request cancelled; sent action is not retried")),
                changed = result.changed() => {
                    if changed.is_err() { return Err(ApiError::unavailable("Operation unavailable")); }
                }
            }
        }
    }
    /// Queues a job, or joins an identical shared read that has not finished yet.
    /// Shared I/O belongs to the session; each waiter retains its own admission until it stops waiting.
    pub(super) async fn enqueue(&self, mut job: Job) -> Result<(JobResult, Option<crate::control::Admission>)> {
        let key = job.request.shared_key();
        // Admission and the sharing boundary must be ordered by the same lock. A
        // non-shareable job (including every input) ends the current read group
        // *on successful enqueue*, not when the worker eventually dispatches it.
        // Existing waiters still own their receivers and finish normally.
        let mut shared = self.shared_reads.lock().await;
        let Some(key) = key else {
            let result = job.result.clone();
            self.jobs.try_send(job).map_err(|_| ApiError::new(429, "Command queue full"))?;
            shared.clear();
            return Ok((result, None));
        };
        if job.admission.as_ref().is_some_and(|a| !a.valid(&self.control)) {
            return Err(ApiError::new(409, "Read admission revoked"));
        }
        let waiter_admission = job.admission.take();
        if let Some(existing) = shared.get(&key)
            && existing.result.borrow().is_none()
        {
            let mut links = existing.links.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(owner) = links.first() {
                eprintln!(
                    "event=shared_read_waiter trace={} operation={} io_trace={} shared=true io_accounting=owned device_requests=0",
                    job.trace.context.trace_id, job.trace.context.operation_id, owner.trace_id
                );
            }
            links.push(job.trace.context.clone());
            return Ok((existing.result.clone(), waiter_admission));
        }
        // A shared read outlives any one waiter's cancellation; each waiter still stops waiting on its own.
        job.cancel = self.cancel.clone();
        let result = job.result.clone();
        let links = job.links.clone();
        links.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(job.trace.context.clone());
        self.jobs.try_send(job).map_err(|_| ApiError::new(429, "Command queue full"))?;
        shared.insert(key, SharedRead { result: result.clone(), links });
        Ok((result, waiter_admission))
    }
    pub async fn run_command(&self, input: Value, cancel: CancellationToken) -> Result<Value> {
        self.run_command_at(
            input,
            cancel,
            Instant::now(),
            phone_use_protocol::ActionDeadline::admit()
                .map_err(|_| ApiError::unavailable("Action clock unavailable"))?,
        )
        .await
    }
    pub(super) async fn run_command_at(
        &self,
        input: Value,
        cancel: CancellationToken,
        entered: Instant,
        deadline: phone_use_protocol::ActionDeadline,
    ) -> Result<Value> {
        self.run_command_admitted(input, cancel, entered, deadline, None, false).await
    }
    pub(crate) async fn run_task_command(
        &self,
        input: Value,
        cancel: CancellationToken,
        lease: &crate::control::TaskLease,
    ) -> Result<Value> {
        let entered = Instant::now();
        let deadline = phone_use_protocol::ActionDeadline::admit()
            .map_err(|_| ApiError::unavailable("Action clock unavailable"))?;
        self.run_command_admitted(input, cancel, entered, deadline, Some(lease), false).await
    }
    #[cfg(test)]
    pub(crate) fn approval_token_for_test(&self) -> &str {
        &self.approval_token
    }
    pub(crate) fn control_lease(&self) -> Option<phone_use_execution::control::ControlLease> {
        self.control.fence().lease(phone_use_execution::control::Owner::Actor).ok()
    }
    pub(super) fn manual_admission(&self) -> Result<crate::control::Admission> {
        self.control.manual().map_err(ApiError::from).inspect_err(|_| {
            eprintln!(
                "{} event=control_rejected session={} namespace={} category=control_busy stage=manual_admission",
                chrono::Utc::now().to_rfc3339(),
                self.id,
                self.namespace
            );
        })
    }
    /// Control for a task. Commands already admitted — the page's live preview polls screenshots one after another,
    /// an MCP client may be mid-call — are waited for (up to [`TASK_ADMISSION_WAIT`]) rather than refused; new ones
    /// are refused meanwhile, and previews show the cached frame. Another task owning the session is refused at once
    pub(crate) async fn claim_task(&self) -> Result<crate::control::TaskLease> {
        let lease = self.control.task_after(TASK_ADMISSION_WAIT).await.inspect_err(|_| {
            eprintln!(
                "{} event=control_rejected session={} namespace={} category=control_busy stage=task_admission",
                chrono::Utc::now().to_rfc3339(),
                self.id,
                self.namespace
            );
        })?;
        if self.node_lease.load(Ordering::Acquire) {
            let node = self.controller.get().ok_or_else(|| ApiError::unavailable("Node not connected"))?;
            crate::control::bind_node(lease, node.clone()).await
        } else {
            Ok(lease)
        }
    }
    pub(super) async fn run_command_admitted(
        &self,
        input: Value,
        cancel: CancellationToken,
        entered: Instant,
        deadline: phone_use_protocol::ActionDeadline,
        task: Option<&crate::control::TaskLease>,
        human_authorized: bool,
    ) -> Result<Value> {
        if device_uid(self.device.platform, input["deviceId"].as_str().unwrap_or("")).ok().as_deref()
            != Some(self.device.serial_number.as_str())
        {
            return Err(ApiError::new(409, "Device identity mismatch"));
        }
        let request_id = input["requestId"]
            .as_str()
            .filter(|s| {
                !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.:-".contains(&b))
            })
            .ok_or_else(|| ApiError::new(400, "Invalid requestId"))?;
        let request = command_request(input["tool"].as_str().unwrap_or(""), input.get("args").unwrap_or(&json!({})))?;
        if self.device.platform == Platform::Ios && request["op"] == "press_button" && request["button"] == "back" {
            return Err(ApiError::new(400, "Back is supported on Android only"));
        }
        let typed: phone_use_protocol::Request =
            serde_json::from_value(request.clone()).map_err(|_| ApiError::new(400, "Invalid command"))?;
        if mcp_changes_device(&typed)
            && !human_authorized
            && self.control.fence().snapshot().phase == phone_use_execution::control::ControlPhase::HumanOwned
        {
            return Err(ApiError::new(
                403,
                "Human control credentials required; execution token cannot act as the human owner",
            ));
        }
        let deadline = typed.requires_control().then_some(deadline);
        let fingerprint = request.to_string();
        let mut commands = self.commands.lock().await;
        let trace = crate::mcp::CallTrace::capture();
        let (receiver, trace, _admission) = if let Some(entry) = commands.cached.get(request_id) {
            if entry.fingerprint != fingerprint {
                return Err(ApiError::new(409, "requestId already used for another command"));
            }
            (entry.result.subscribe(), entry.trace.clone(), None)
        } else {
            let key = commands.used.prepare(request_id, &self.socket_dir, self.limits.command_ids).await?;
            if commands.cached.len() >= self.limits.replies {
                let expired = commands
                    .order
                    .iter()
                    .find(|key| commands.cached.get(*key).is_some_and(|v| v.result.borrow().is_some()))
                    .cloned()
                    .ok_or_else(|| ApiError::new(429, "Command queue full"))?;
                commands.cached.remove(&expired);
                commands.order.retain(|k| k != &expired);
            }
            let admission = if let Some(task) = task {
                Some(self.control.task_job(task)?)
            } else if typed.requires_control() {
                Some(self.control.manual_for(!human_authorized)?)
            } else {
                None
            };
            let (sender, waiter_admission) = self
                .enqueue(Job {
                    links: Default::default(),
                    trace: trace.clone(),
                    request: JobRequest::Command(request, false),
                    result: watch::channel(None).0,
                    cancel: cancel.clone(),
                    queued_at: entered,
                    deadline,
                    admission,
                })
                .await?;
            let receiver = sender.subscribe();
            commands.used.record(key);
            commands.order.push_back(request_id.to_owned());
            commands
                .cached
                .insert(request_id.to_owned(), CachedCommand { fingerprint, result: sender, trace: trace.clone() });
            (receiver, trace, waiter_admission)
        };
        drop(commands);
        self.wait_result(receiver, cancel).await.map(|mut output| {
            if output.value.is_object() {
                output.value["operationId"] = json!(trace.context.operation_id);
                output.value["trace"] = json!(trace.context);
                if let Some(error) = output.value.get_mut("error").filter(|e| e.is_object()) {
                    error["operationId"] = json!(trace.context.operation_id);
                    error["traceId"] = json!(trace.context.trace_id);
                }
            }
            output.value
        })
    }
    pub(super) async fn work(self: Arc<Self>, mut jobs: mpsc::Receiver<Job>) {
        loop {
            let job = tokio::select! {biased;_=self.cancel.cancelled()=>break,job=jobs.recv()=>match job{Some(j)=>j,None=>break}};
            let typed = match &job.request {
                JobRequest::Command(v, _) => serde_json::from_value::<phone_use_protocol::Request>(v.clone()).ok(),
                _ => None,
            };
            let queue_ms = job.queued_at.elapsed().as_millis() as u64;
            let mut result =
                if job.cancel.is_cancelled() || job.admission.as_ref().is_some_and(|a| !a.valid(&self.control)) {
                    Err(ApiError::new(409, "Request cancelled; sent action is not retried").with_execution(
                        phone_use_protocol::ExecutionError::new(
                            phone_use_protocol::ErrorCode::Cancelled,
                            phone_use_protocol::Delivery::NotSent,
                            phone_use_protocol::FailureStage::Preflight,
                            job.trace.context.clone(),
                        ),
                    ))
                } else {
                    crate::mcp::CALL_TRACE
                        .scope(
                            job.trace.clone(),
                            self.execute_bound(
                                job.request,
                                job.cancel,
                                job.deadline,
                                job.queued_at,
                                job.admission.as_ref().and_then(|a| a.lease().cloned()),
                            ),
                        )
                        .await
                };
            if let Ok(Output { value, .. }) = &mut result
                && value.is_object()
            {
                value["timings"]["queueMs"] = json!(queue_ms);
                value["trace"] = json!(job.trace.context);
                let links = job.links.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if links.len() > 1 {
                    value["traceLinks"] = json!(
                        links
                            .iter()
                            .enumerate()
                            .map(|(index, context)| {
                                let mut link = json!(context);
                                link["shared"] = json!(true);
                                link["role"] = json!(if index == 0 { "owner" } else { "waiter" });
                                link["ioTraceId"] = json!(job.trace.context.trace_id);
                                link
                            })
                            .collect::<Vec<_>>()
                    );
                }
                value["operationId"] = json!(job.trace.context.operation_id);
                if let Some(request) = typed
                    && let Ok(response) = serde_json::from_value::<phone_use_protocol::Response>(value.clone())
                {
                    let facts =
                        phone_use_protocol::ExecutionResponse::new(response, &request, job.trace.context.clone());
                    value["delivery"] = json!(facts.delivery);
                    if value.get("error").is_none()
                        && let Some(error) = facts.error
                    {
                        value["error"] = json!(error);
                    }
                }
            }
            let result = result.map_err(|error| {
                if error.execution.is_some() {
                    error
                } else {
                    error.with_execution(phone_use_protocol::ExecutionError::legacy_error_adapter(
                        None,
                        job.trace.context.clone(),
                    ))
                }
            });
            eprintln!(
                "event=execution_job trace={} operation={} queue_ms={queue_ms} ok={}",
                job.trace.context.trace_id,
                job.trace.context.operation_id,
                result.is_ok()
            );
            job.result.send_replace(Some(result));
            self.shared_reads.lock().await.retain(|_, read| read.result.borrow().is_none());
        }
        while let Ok(job) = jobs.try_recv() {
            job.result.send_replace(Some(Err(ApiError::new(410, "Session closed").with_execution(
                phone_use_protocol::ExecutionError::new(
                    phone_use_protocol::ErrorCode::DeviceDisconnected,
                    phone_use_protocol::Delivery::NotSent,
                    phone_use_protocol::FailureStage::Preflight,
                    job.trace.context.clone(),
                ),
            ))));
        }
        self.shared_reads.lock().await.clear();
    }
    fn check_deadline(
        &self,
        deadline: Option<phone_use_protocol::ActionDeadline>,
        entered: Instant,
        stage: &str,
    ) -> Result<()> {
        if deadline.is_some_and(|deadline| {
            entered.elapsed() >= phone_use_protocol::ACTION_LIFETIME || deadline.expired().unwrap_or(true)
        }) {
            eprintln!(
                "{} event=action_rejected session={} namespace={} category=expired stage={stage} queue_age_ms={} budget_ms=30000",
                chrono::Utc::now().to_rfc3339(),
                self.id,
                self.namespace,
                entered.elapsed().as_millis()
            );
            return Err(ApiError::new(409, "Action expired before dispatch; request was not sent").with_execution(
                phone_use_protocol::ExecutionError::new(
                    phone_use_protocol::ErrorCode::DeadlineExceeded,
                    phone_use_protocol::Delivery::NotSent,
                    phone_use_protocol::FailureStage::Preflight,
                    crate::mcp::CallTrace::capture().context.clone(),
                ),
            ));
        }
        Ok(())
    }
    #[cfg(test)]
    pub(super) async fn execute(
        &self,
        request: JobRequest,
        cancel: CancellationToken,
        deadline: Option<phone_use_protocol::ActionDeadline>,
        entered: Instant,
    ) -> Result<Output> {
        let lease = self
            .control
            .fence()
            .lease(if self.control.fence().snapshot().phase == phone_use_execution::control::ControlPhase::HumanOwned {
                phone_use_execution::control::Owner::Human
            } else {
                phone_use_execution::control::Owner::Actor
            })
            .ok();
        self.execute_bound(request, cancel, deadline, entered, lease).await
    }
    pub(super) async fn execute_bound(
        &self,
        request: JobRequest,
        cancel: CancellationToken,
        deadline: Option<phone_use_protocol::ActionDeadline>,
        entered: Instant,
        lease: Option<phone_use_execution::control::ControlLease>,
    ) -> Result<Output> {
        self.check_deadline(deadline, entered, "gateway_queue")?;
        let typed = match &request {
            JobRequest::Command(value, _) => serde_json::from_value::<phone_use_protocol::Request>(value.clone()).ok(),
            _ => None,
        };
        let changes = typed.as_ref().is_some_and(mcp_changes_device);
        let lease = lease.filter(|_| typed.as_ref().is_none_or(phone_use_protocol::Request::requires_control));
        let flight = match lease.as_ref().filter(|_| changes) {
            Some(lease) => self.control.fence().start(lease).ok(),
            None => None,
        };
        if changes && flight.is_none() {
            if matches!(request, JobRequest::Command(_, false)) {
                return Err(ApiError::new(409, "Control unavailable; take a fresh observation before input; reconcile if executor stop or contact release is unknown").with_execution(phone_use_protocol::ExecutionError::new(
                    phone_use_protocol::ErrorCode::OperationNeedsReconciliation,
                    phone_use_protocol::Delivery::NotSent,
                    phone_use_protocol::FailureStage::Preflight,
                    crate::mcp::CallTrace::capture().context.clone(),
                )));
            }
            return Ok(Output::value(
                serde_json::to_value(
                    phone_use_protocol::Response::error("Stale or unavailable control fence; input not sent")
                        .with_failure(
                            phone_use_protocol::Delivery::NotSent,
                            phone_use_protocol::FailureStage::Preflight,
                        ),
                )
                .unwrap(),
            ));
        }
        let cached_preview = matches!(&request, JobRequest::Preview) && self.control.task_owned();
        let observation = self.control.fence().observation();
        let mut dispatch = crate::browser::Dispatch { deadline, lease, ..Default::default() };
        let mut result = self.execute_inner(request, cancel.clone(), entered, &mut dispatch).await;
        if let Some(flight) = flight {
            if !dispatch.sent {
                flight.finish(
                    phone_use_protocol::Delivery::NotSent,
                    phone_use_execution::control::ContactRelease::NotNeeded,
                );
                if let Err(error) = &mut result
                    && error.execution.is_none()
                {
                    let (code, status, message) = if deadline.is_some_and(|d| d.expired().unwrap_or(true)) {
                        (
                            phone_use_protocol::ErrorCode::DeadlineExceeded,
                            409,
                            "Action expired before dispatch; request was not sent",
                        )
                    } else if cancel.is_cancelled() {
                        (
                            phone_use_protocol::ErrorCode::Cancelled,
                            409,
                            "Cancelled before dispatch; request was not sent",
                        )
                    } else if dispatch.lease.as_ref().is_some_and(|lease| lease.check().is_err()) {
                        (
                            phone_use_protocol::ErrorCode::LeaseRevoked,
                            409,
                            "Control revoked before dispatch; request was not sent",
                        )
                    } else {
                        (
                            phone_use_protocol::ErrorCode::DeviceDisconnected,
                            error.status,
                            "Device not available before dispatch; request was not sent",
                        )
                    };
                    *error = ApiError::new(status, message).with_execution(phone_use_protocol::ExecutionError::new(
                        code,
                        phone_use_protocol::Delivery::NotSent,
                        phone_use_protocol::FailureStage::Preflight,
                        crate::mcp::CallTrace::capture().context.clone(),
                    ));
                }
            } else if let Ok(output) = &result
                && let Some(typed) = &typed
                && let Ok(response) = serde_json::from_value::<phone_use_protocol::Response>(output.value.clone())
            {
                let (delivery, release) = phone_use_execution::control::response_facts(typed, &response);
                flight.finish(delivery, release);
            }
            // Lost/malformed receipts after dispatch deliberately drop the flight as Unknown.
        }
        let fresh = typed.as_ref().is_none_or(|req| {
            matches!(
                req,
                phone_use_protocol::Request::Screenshot { .. }
                    | phone_use_protocol::Request::Observe { .. }
                    | phone_use_protocol::Request::ListElements { max_age_ms: 0, .. }
            )
        });
        let success = result.as_ref().is_ok_and(|out| match typed.as_ref() {
            Some(phone_use_protocol::Request::Screenshot { .. }) => {
                out.value["kind"] == "image" && out.value["jpeg_base64"].as_str().is_some_and(|image| !image.is_empty())
            }
            Some(phone_use_protocol::Request::Observe { .. }) => out.value["text"]
                .as_str()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
                .is_some_and(|value| {
                    value["deviceId"] == self.device.serial_number
                        && value["imageBase64"].as_str().is_some_and(|image| !image.is_empty())
                }),
            Some(_) => out.value["kind"] == "text",
            None => {
                out.value["deviceId"] == self.device.serial_number
                    && out.value["imageBase64"].as_str().is_some_and(|image| !image.is_empty())
            }
        });
        if !changes && fresh && success && !cached_preview {
            observation.observed();
        }
        result
    }
    async fn execute_inner(
        &self,
        request: JobRequest,
        cancel: CancellationToken,
        entered: Instant,
        dispatch: &mut crate::browser::Dispatch,
    ) -> Result<Output> {
        let deadline = dispatch.deadline;
        self.check_deadline(deadline, entered, "gateway_queue")?;
        let observe = matches!(request, JobRequest::Observe { .. });
        let include_elements = matches!(request, JobRequest::Observe { include_elements: true });
        if matches!(request, JobRequest::Preview) && self.control.task_owned() {
            return Ok(Output::value(self.cached_preview().await));
        }
        let status_read = matches!(&request, JobRequest::Command(value, _) if matches!(value["op"].as_str(), Some("status" | "daemon")));
        // Recovery status reads bypass current backend health only after the browser's first Ready.
        // Connecting/pairing still waits for the explicit browser readiness event.
        let controller = if status_read
            && !self.cancel.is_cancelled()
            && self.controller.get().is_some_and(|controller| controller.state().was_ready)
        {
            self.controller.get().ok_or_else(|| ApiError::unavailable("Device relay is not connected"))
        } else {
            self.ready().await
        };
        self.check_deadline(deadline, entered, "gateway_ready")?;
        let controller = controller?;
        let changes = matches!(&request, JobRequest::Command(value, _) if
            serde_json::from_value::<phone_use_protocol::Request>(value.clone()).is_ok_and(|req| mcp_changes_device(&req)));
        if !changes && self.control.fence().snapshot().phase != phone_use_execution::control::ControlPhase::ActorOwned {
            dispatch.lease = None;
        }
        dispatch.input_blocked = dispatch.lease.is_none();
        let native = move |r| controller.request_with_fence(r, self.limits.device_timeout, cancel, dispatch);
        if let JobRequest::Command(request, mcp) = request {
            if mcp
                && serde_json::from_value::<phone_use_protocol::Request>(request.clone())
                    .is_ok_and(|r| mcp_changes_device(&r))
                && let Some(message) = self.mcp_activity.action_blocked().await
            {
                return Ok(Output::value(
                    serde_json::to_value(phone_use_protocol::Response::error(message).with_failure(
                        phone_use_protocol::Delivery::NotSent,
                        phone_use_protocol::FailureStage::Preflight,
                    ))
                    .unwrap(),
                ));
            }
            if let Some(frame) = self.latest_screen.lock().await.as_mut() {
                frame.fresh = false;
            }
            let mut result = native(request.clone()).await.map_err(native_error)?;
            if self.device.platform == Platform::Ios && request["op"] == "type_text" {
                crate::error::normalize_legacy_typing_failure(&mut result);
            }
            return Ok(Output::value(result));
        }
        let capture = Instant::now();
        let mut result = if observe {
            let response = native(json!({"op":"observe","limit":if include_elements { 80 } else { 0 },"snapshot_timeout_ms":if include_elements { 1000 } else { 0 }}))
                .await
                .map_err(|_| ApiError::unavailable("WDA observation unavailable"))?;
            if response["kind"] != "text" {
                if crate::error::recoverable_wda_error(response["message"].as_str().unwrap_or("")) {
                    return Err(ApiError::unavailable("WDA observation unavailable"));
                }
                return Err(ApiError::unavailable("Observation unavailable"));
            }
            let value: Value = serde_json::from_str(response["text"].as_str().unwrap_or(""))
                .map_err(|_| ApiError::unavailable("Invalid native observation"))?;
            if value["deviceId"] != self.device.serial_number
                || !value["imageBase64"].is_string()
                || !value["caption"].is_string()
            {
                return Err(ApiError::unavailable("Invalid native observation identity or image"));
            }
            value
        } else {
            let image = native(json!({"op":"screenshot","region":null}))
                .await
                .map_err(|_| ApiError::unavailable("暂时无法读取设备截图，请稍后刷新画面。"))?;
            if image["kind"] != "image" {
                return Err(ApiError::unavailable("Screenshot unavailable"));
            }
            json!({"imageBase64":image["jpeg_base64"],"caption":image["caption"],"coordinateMapping":coordinate_mapping(&image),"elementsText":"","deviceId":self.device.serial_number,
                "timings":{"screenshotMs":capture.elapsed().as_millis() as u64}})
        };
        result["capturedAt"] = json!(chrono::Utc::now().to_rfc3339());
        // Decoded once here; the task loop, OCR and the binary screen route reuse these bytes.
        let jpeg = crate::model::decode_image(&result);
        let mut preview = result.clone();
        preview["elementsText"] = json!("");
        preview.as_object_mut().unwrap().remove("elementsError");
        self.cache_screen(preview, jpeg.clone()).await;
        Ok(Output { value: result, jpeg })
    }
}
