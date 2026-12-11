use super::*;
use std::{cell::RefCell, rc::Rc, time::Duration};
struct Shell {
    calls: Rc<RefCell<Vec<String>>>,
    started: RefCell<Option<tokio::sync::oneshot::Sender<()>>>,
}
impl ictl_adb::Shell for Shell {
    async fn exec(&self, command: &str, _: Duration) -> Result<Vec<u8>> {
        self.calls.borrow_mut().push(command.into());
        if command.starts_with("dumpsys input") {
            return Ok(
                b"Viewport INTERNAL: displayId=0, valid=true, orientation=0, logicalFrame=[0, 0, 1080, 2400]".to_vec()
            );
        }
        if command.starts_with("dumpsys window") {
            return Ok(b"mCurrentFocus=Window{42 u0 com.example/.Main}".to_vec());
        }
        if command.starts_with("input swipe") {
            if let Some(tx) = self.started.borrow_mut().take() {
                let _ = tx.send(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok(vec![])
    }
}
struct Images;
impl ictl_adb::Images for Images {
    type Bitmap = ();
    async fn decode(&self, _: Vec<u8>) -> Result<()> {
        Ok(())
    }
    fn size(&self, _: &()) -> (u32, u32) {
        (1080, 2400)
    }
    async fn render_jpeg(&self, _: &(), _: ictl_adb::Rect, _: u32, _: u32) -> Result<Vec<u8>> {
        Ok(vec![])
    }
}
#[tokio::test]
async fn m2b_node_cancel_stop_or_disconnect_quiesces_an_inflight_android_gesture() {
    let (tx, mut started) = tokio::sync::oneshot::channel();
    let calls = Rc::new(RefCell::new(vec![]));
    let mut device =
        AndroidDevice::new("core", "fake", Shell { calls: calls.clone(), started: RefCell::new(Some(tx)) }, Images);
    let cancel = device.prepare_cancellation();
    let work = device.handle(json!({"op":"long_press","x":50,"y":100,"seconds":2}));
    tokio::pin!(work);
    tokio::select! {_=&mut started=>{},_=&mut work=>panic!("gesture completed before the cancellation test")}
    quiesce(cancel.as_ref(), &mut work).await;
    let calls = calls.borrow();
    assert_eq!(calls.iter().filter(|s| s.starts_with("input swipe")).count(), 1);
    assert_eq!(calls.iter().filter(|s| s.starts_with("input motionevent UP")).count(), 1);
    assert!(calls.last().unwrap().starts_with("input motionevent UP"));
}

#[tokio::test(start_paused = true)]
async fn p1b_generic_device_cancel_keeps_heartbeat_live_and_suppresses_result() {
    struct Slow(Rc<std::cell::Cell<usize>>);
    impl Device for Slow {
        fn identity(&self) -> Value {
            json!({})
        }
        async fn handle(&mut self, _: Value) -> Response {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Response::text("cancelled normal result")
        }
        fn cancel(&mut self) {
            self.0.set(self.0.get() + 1);
        }
    }
    let node = Node::new("http://localhost", "token", None).unwrap();
    let created =
        Created { id: "s".into(), device_id: "d".into(), token: "t".into(), relay_url: "ws://localhost".into() };
    let (input, rx) = futures_channel::mpsc::unbounded();
    let (output, mut replies) = futures_channel::mpsc::unbounded();
    let cancelled = Rc::new(std::cell::Cell::new(0));
    let mut slow = Slow(cancelled.clone());
    let io = node.relay_io(&mut slow, json!({}), &created, std::future::pending(), output, rx);
    tokio::pin!(io);
    let test = async {
        assert_eq!(
            Frame::decode(&match replies.next().await.unwrap() {
                Message::Binary(b) => b,
                _ => panic!(),
            })
            .unwrap()
            .kind,
            HELLO
        );
        for frame in [
            Frame::json(REQUEST, 1, &json!({"deviceId":"d","request":{"op":"tap"}})),
            Frame::json(CANCEL, 1, &Value::Null),
            Frame::json(PING, 2, &Value::Null),
        ] {
            input.unbounded_send(Ok(Message::Binary(frame.encode().unwrap().into()))).unwrap();
            tokio::task::yield_now().await;
        }
        let at = tokio::time::Instant::now();
        let message = replies.next().await.unwrap();
        assert!(at.elapsed() < Duration::from_secs(1), "cancel starved heartbeat");
        let frame = Frame::decode(&match message {
            Message::Binary(b) => b,
            _ => panic!(),
        })
        .unwrap();
        assert_eq!(frame.kind, PONG, "cancelled request emitted RESULT");
        assert_eq!(cancelled.get(), 1, "backend cancellation hook was skipped");
    };
    tokio::pin!(test);
    tokio::select! { r=&mut io=>panic!("relay ended: {r:?}"), _=&mut test=>{} }
}

#[tokio::test]
async fn p1b_relay_trace_and_contact_quarantine_survive_reconnect() {
    struct Lost(Shell);
    impl ictl_adb::Shell for Lost {
        async fn exec(&self, c: &str, t: Duration) -> Result<Vec<u8>> {
            let out = self.0.exec(c, t).await?;
            if c.starts_with("input swipe") || c.starts_with("input motionevent") {
                bail!("lost receipt");
            }
            Ok(out)
        }
    }
    let calls = Rc::new(RefCell::new(vec![]));
    let mut device = AndroidDevice::new(
        "same-device",
        "fake",
        Lost(Shell { calls: calls.clone(), started: RefCell::new(None) }),
        Images,
    );
    let node = Node::new("http://localhost", "token", None).unwrap();
    for round in 0..2 {
        let created = Created {
            id: format!("s{round}"),
            device_id: "d".into(),
            token: "t".into(),
            relay_url: "ws://localhost".into(),
        };
        let (input, rx) = futures_channel::mpsc::unbounded();
        let (output, mut replies) = futures_channel::mpsc::unbounded();
        let io = node.relay_io(&mut device, json!({}), &created, std::future::pending(), output, rx);
        tokio::pin!(io);
        let test = async {
            replies.next().await.unwrap();
            let trace = json!({"traceId":"abcd","spanId":"1234","operationId":"5678"});
            let req = if round == 0 {
                json!({"op":"long_press","x":50,"y":100,"seconds":2})
            } else {
                json!({"op":"tap","x":50,"y":100,"count":1})
            };
            input
                .unbounded_send(Ok(Message::Binary(
                    Frame::json(REQUEST, 1, &json!({"deviceId":"d","trace":trace,"request":req}))
                        .encode()
                        .unwrap()
                        .into(),
                )))
                .unwrap();
            let Message::Binary(bytes) = replies.next().await.unwrap() else { panic!() };
            let frame = Frame::decode(&bytes).unwrap();
            assert_eq!(frame.kind, RESULT);
            let result = frame.value().unwrap();
            if round == 0 {
                assert_eq!(result["result"]["error"]["traceId"], "abcd", "{result}");
            } else {
                assert_eq!(result["result"]["failure"]["delivery"], "not_sent", "{result}");
            }
            input.unbounded_send(Ok(Message::Close(None))).unwrap();
        };
        tokio::pin!(test);
        tokio::select! {r=&mut io=>panic!("relay ended early: {r:?}"),_=&mut test=>{}}
        assert!(io.await.is_err());
    }
    assert_eq!(calls.borrow().iter().filter(|c| c.starts_with("input swipe")).count(), 1);
    assert!(!calls.borrow().iter().any(|c| c.starts_with("input tap")));
}

#[tokio::test]
async fn p1b_outer_trace_does_not_panic_on_malformed_request() {
    struct Invalid;
    impl Device for Invalid {
        fn identity(&self) -> Value {
            json!({})
        }
        async fn handle(&mut self, request: Value) -> Response {
            assert!(request.is_array());
            Response::error("Invalid request")
        }
    }
    let node = Node::new("http://localhost", "token", None).unwrap();
    let created =
        Created { id: "s".into(), device_id: "d".into(), token: "t".into(), relay_url: "ws://localhost".into() };
    let (input, rx) = futures_channel::mpsc::unbounded();
    let (output, mut replies) = futures_channel::mpsc::unbounded();
    let mut device = Invalid;
    let io = node.relay_io(&mut device, json!({}), &created, std::future::pending(), output, rx);
    tokio::pin!(io);
    let test = async {
        replies.next().await.unwrap();
        input
            .unbounded_send(Ok(Message::Binary(
                Frame::json(REQUEST, 1, &json!({"deviceId":"d","trace":{"traceId":"abcd"},"request":[]}))
                    .encode()
                    .unwrap()
                    .into(),
            )))
            .unwrap();
        let Message::Binary(bytes) = replies.next().await.unwrap() else { panic!() };
        assert_eq!(Frame::decode(&bytes).unwrap().value().unwrap()["result"]["kind"], "error");
    };
    tokio::pin!(test);
    tokio::select! {r=&mut io=>panic!("relay ended: {r:?}"),_=&mut test=>{}}
}

#[tokio::test]
async fn in_process_relay_runs_requests_results_and_cancel_without_a_socket() {
    struct Backend {
        cancelled: Rc<std::cell::Cell<usize>>,
        started: Option<tokio::sync::oneshot::Sender<()>>,
    }
    impl RelayBackend for Backend {
        fn identity(&self) -> Value {
            json!({"serialNumber":"local"})
        }
        async fn handle(&mut self, request: Value) -> Response {
            if request["op"] == "tap" {
                let _ = self.started.take().unwrap().send(());
                std::future::pending().await
            } else {
                Response::text("local-result")
            }
        }
        fn cancel(&mut self) {
            self.cancelled.set(self.cancelled.get() + 1);
        }
    }
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel();
    let (to_gateway, mut from_backend) = tokio::sync::mpsc::channel(8);
    let (to_backend, mut from_gateway) = tokio::sync::mpsc::channel(8);
    let cancelled = Rc::new(std::cell::Cell::new(0));
    let mut device = Backend { cancelled: cancelled.clone(), started: Some(started_tx) };
    let serve = serve_in_process(&mut device, "local", to_gateway, &mut from_gateway, async {
        let _ = stop_rx.await;
    });
    let gateway = async {
        assert_eq!(Frame::decode(&from_backend.recv().await.unwrap()).unwrap().kind, HELLO);
        to_backend.send(Frame::json(EVENT, 0, &json!({"ready":true})).encode().unwrap()).await.unwrap();
        assert_eq!(Frame::decode(&from_backend.recv().await.unwrap()).unwrap().kind, EVENT);
        to_backend
            .send(Frame::json(REQUEST, 1, &json!({"deviceId":"local","request":{"op":"tap"}})).encode().unwrap())
            .await
            .unwrap();
        started_rx.await.unwrap();
        for frame in [
            Frame::json(CANCEL, 1, &Value::Null),
            Frame::json(PING, 2, &Value::Null),
            Frame::json(REQUEST, 3, &json!({"deviceId":"local","request":{"op":"status"}})),
        ] {
            to_backend.send(frame.encode().unwrap()).await.unwrap();
        }
        assert_eq!(Frame::decode(&from_backend.recv().await.unwrap()).unwrap().kind, PONG);
        let frame = Frame::decode(&from_backend.recv().await.unwrap()).unwrap();
        assert_eq!(frame.kind, RESULT);
        assert_eq!(frame.request_id, 3, "cancelled request must not produce a result");
        assert_eq!(frame.value().unwrap()["result"]["text"], "local-result");
        assert_eq!(cancelled.get(), 1);
        stop_tx.send(()).unwrap();
    };
    tokio::time::timeout(Duration::from_secs(5), async {
        let (result, ()) = tokio::join!(serve, gateway);
        result.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(cancelled.get(), 2, "shutdown also calls backend cancellation");
}
