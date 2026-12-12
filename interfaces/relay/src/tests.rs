use super::*;
use std::{rc::Rc, time::Duration};
#[tokio::test(start_paused = true)]
async fn p1b_generic_device_cancel_keeps_heartbeat_live_and_suppresses_result() {
    struct Slow {
        cancelled: Rc<std::cell::Cell<usize>>,
        started: Rc<tokio::sync::Notify>,
    }
    impl Device for Slow {
        fn identity(&self) -> Value {
            json!({})
        }
        async fn handle(&mut self, _: Value) -> Response {
            self.started.notify_one();
            tokio::time::sleep(Duration::from_secs(30)).await;
            Response::text("cancelled normal result")
        }
        fn cancel(&mut self) {
            self.cancelled.set(self.cancelled.get() + 1);
        }
    }
    let node = Node::new("http://localhost", "token", None).unwrap();
    let created =
        Created { id: "s".into(), device_id: "d".into(), token: "t".into(), relay_url: "ws://localhost".into() };
    let (input, rx) = futures_channel::mpsc::unbounded();
    let (output, mut replies) = futures_channel::mpsc::unbounded();
    let cancelled = Rc::new(std::cell::Cell::new(0));
    let started = Rc::new(tokio::sync::Notify::new());
    let mut slow = Slow { cancelled: cancelled.clone(), started: started.clone() };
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
        let request = Frame::json(REQUEST, 1, &json!({"deviceId":"d","request":{"op":"tap"}}));
        input.unbounded_send(Ok(Message::Binary(request.encode().unwrap().into()))).unwrap();
        // Exercise cancellation of an in-flight operation. A queued cancellation
        // is handled before the backend starts and has no backend hook to run.
        tokio::time::timeout(Duration::from_secs(1), started.notified()).await.unwrap();
        for frame in [Frame::json(CANCEL, 1, &Value::Null), Frame::json(PING, 2, &Value::Null)] {
            input.unbounded_send(Ok(Message::Binary(frame.encode().unwrap().into()))).unwrap();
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
        // A cancelled queued operation has a definite NotSent receipt. The running
        // legacy request below did not opt into receipts and must stay silent.
        for frame in [
            Frame::json(REQUEST, 2, &json!({"deviceId":"local","cancelReceipt":true,"request":{"op":"tap"}})),
            Frame::json(CANCEL, 2, &Value::Null),
        ] {
            to_backend.send(frame.encode().unwrap()).await.unwrap();
        }
        let queued = Frame::decode(&from_backend.recv().await.unwrap()).unwrap();
        assert_eq!((queued.kind, queued.request_id), (RESULT, 2));
        assert_eq!(queued.value().unwrap()["result"]["failure"]["delivery"], "not_sent");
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
        let expired = json!({"deviceId":"local", "remainingMs":30_000, "expiresAtMs":1, "request":{"op":"tap"}});
        to_backend.send(Frame::json(REQUEST, 4, &expired).encode().unwrap()).await.unwrap();
        let stale = Frame::decode(&from_backend.recv().await.unwrap()).unwrap();
        assert_eq!((stale.kind, stale.request_id), (RESULT, 4));
        assert_eq!(stale.value().unwrap()["result"]["failure"]["delivery"], "not_sent");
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

#[tokio::test(start_paused = true)]
async fn stop_interrupts_a_blocked_pong() {
    struct Idle;
    impl RelayBackend for Idle {
        fn identity(&self) -> Value {
            json!({"serialNumber":"local"})
        }
        async fn handle(&mut self, _: Value) -> Response {
            Response::text("ok")
        }
    }
    let (to_gateway, mut replies) = tokio::sync::mpsc::channel(1);
    let (requests, mut from_gateway) = tokio::sync::mpsc::channel(3);
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let mut dev = Idle;
    let work = serve_in_process(&mut dev, "local", to_gateway, &mut from_gateway, async {
        let _ = stopped.await;
    });
    tokio::pin!(work);
    assert!(futures_util::poll!(&mut work).is_pending());
    assert_eq!(replies.len(), 1);
    requests.send(Frame::json(PING, 2, &Value::Null).encode().unwrap()).await.unwrap();
    assert!(futures_util::poll!(&mut work).is_pending());
    stop.send(()).unwrap();
    tokio::time::timeout(Duration::from_millis(100), &mut work)
        .await
        .expect("stop must not wait for a write timeout")
        .unwrap();
    let hello = Frame::decode(&replies.recv().await.unwrap()).unwrap();
    assert_eq!(hello.kind, HELLO);
}

#[tokio::test(start_paused = true)]
async fn blocked_result_times_out_without_dispatching_the_next_input() {
    struct Counting(Rc<std::cell::Cell<u32>>);
    impl RelayBackend for Counting {
        fn identity(&self) -> Value {
            json!({})
        }
        async fn handle(&mut self, _: Value) -> Response {
            self.0.set(self.0.get() + 1);
            Response::text("done")
        }
    }
    let calls = Rc::new(std::cell::Cell::new(0));
    let mut device = Counting(calls.clone());
    let (output, mut replies) = tokio::sync::mpsc::channel(1);
    let (input, mut requests) = tokio::sync::mpsc::channel(2);
    for id in [1, 2] {
        let request = Frame::json(REQUEST, id, &json!({"deviceId":"d","request":{"op":"tap"}}));
        input.send(request.encode().unwrap()).await.unwrap();
    }
    let at = tokio::time::Instant::now();
    let run = serve_in_process(&mut device, "d", output, &mut requests, std::future::pending());
    let error = tokio::time::timeout(WRITE_TIMEOUT + Duration::from_secs(1), run).await.unwrap().unwrap_err();
    assert!(error.to_string().contains("write timed out"), "{error}");
    assert!(at.elapsed() >= WRITE_TIMEOUT);
    assert_eq!(calls.get(), 1);
    assert_eq!(Frame::decode(&replies.recv().await.unwrap()).unwrap().kind, HELLO);
    assert!(replies.recv().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn blocked_feedback_quiesces_an_active_input_on_stop_timeout_or_sink_loss() {
    use phone_use_execution::context::CancelHandle;
    struct Gesture {
        cancel: CancelHandle,
        started: Rc<std::cell::Cell<bool>>,
        released: Rc<std::cell::Cell<bool>>,
    }
    impl RelayBackend for Gesture {
        fn identity(&self) -> Value {
            json!({})
        }
        fn prepare_cancellation(&mut self) -> Option<CancelHandle> {
            Some(self.cancel.clone())
        }
        async fn handle(&mut self, _: Value) -> Response {
            self.started.set(true);
            self.cancel.cancelled().await;
            tokio::time::sleep(Duration::from_millis(5)).await;
            self.released.set(true);
            Response::error("gesture cancelled")
        }
    }
    for cause in ["stop", "timeout", "disconnect", "cancel"] {
        let started = Rc::new(std::cell::Cell::new(false));
        let released = Rc::new(std::cell::Cell::new(false));
        let mut device =
            Gesture { cancel: CancelHandle::default(), started: started.clone(), released: released.clone() };
        let (output, mut replies) = tokio::sync::mpsc::channel(1);
        let (input, mut requests) = tokio::sync::mpsc::channel(3);
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let run = serve_in_process(&mut device, "d", output, &mut requests, async {
            let _ = stopped.await;
        });
        tokio::pin!(run);
        for frame in [
            Frame::json(REQUEST, 1, &json!({"deviceId":"d","request":{"op":"tap"}})),
            Frame::json(PING, 2, &Value::Null),
        ] {
            input.send(frame.encode().unwrap()).await.unwrap();
            assert!(futures_util::poll!(&mut run).is_pending());
        }
        assert!(started.get());
        assert!(!released.get());
        match cause {
            "stop" => stop.send(()).unwrap(),
            "disconnect" => replies.close(),
            "cancel" => {
                input.send(Frame::json(CANCEL, 1, &Value::Null).encode().unwrap()).await.unwrap();
                assert!(tokio::time::timeout(Duration::from_millis(50), &mut run).await.is_err());
                assert!(released.get(), "a blocked pong must not delay CANCEL or cleanup");
                stop.send(()).unwrap();
            }
            _ => {}
        }
        let bound =
            if cause == "timeout" { WRITE_TIMEOUT + Duration::from_secs(1) } else { Duration::from_millis(100) };
        let result = tokio::time::timeout(bound, &mut run).await.expect("relay blocked");
        assert_eq!(result.is_ok(), matches!(cause, "stop" | "cancel"), "{cause}: {result:?}");
        assert!(released.get(), "{cause} returned before asynchronous release");
    }
}

#[tokio::test(start_paused = true)]
async fn followup_cancel_while_previous_reply_blocked() {
    struct DeviceStub(Rc<std::cell::Cell<u32>>);
    impl RelayBackend for DeviceStub {
        fn identity(&self) -> Value {
            json!({})
        }
        async fn handle(&mut self, _: Value) -> Response {
            self.0.set(self.0.get() + 1);
            if self.0.get() == 1 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Response::text("ok")
        }
    }
    let count = Rc::new(std::cell::Cell::new(0));
    let mut device = DeviceStub(count.clone());
    let (output, mut replies) = tokio::sync::mpsc::channel(1);
    let (input, mut requests) = tokio::sync::mpsc::channel(4);
    let run = serve_in_process(&mut device, "d", output, &mut requests, std::future::pending());
    tokio::pin!(run);
    for id in 1..=2 {
        let request = Frame::json(REQUEST, id, &json!({"deviceId":"d","cancelReceipt":true,"request":{"op":"tap"}}));
        input.send(request.encode().unwrap()).await.unwrap();
        assert!(futures_util::poll!(&mut run).is_pending());
    }
    assert_eq!(input.capacity(), 4, "second request should already be in relay queue");
    tokio::time::advance(Duration::from_millis(20)).await;
    assert!(futures_util::poll!(&mut run).is_pending());
    assert_eq!(count.get(), 1);
    input.send(Frame::json(CANCEL, 2, &Value::Null).encode().unwrap()).await.unwrap();
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(futures_util::poll!(&mut run).is_pending());
    assert_eq!(count.get(), 1);
    assert_eq!(Frame::decode(&replies.recv().await.unwrap()).unwrap().kind, HELLO);
    assert!(futures_util::poll!(&mut run).is_pending());
    assert_eq!(Frame::decode(&replies.recv().await.unwrap()).unwrap().request_id, 1);
    assert!(futures_util::poll!(&mut run).is_pending());
    let receipt = Frame::decode(&replies.recv().await.unwrap()).unwrap();
    assert_eq!(receipt.request_id, 2);
    assert_eq!(count.get(), 1, "second operation ran despite queued CANCEL, reply: {}", receipt.value().unwrap());
    assert_eq!(receipt.value().unwrap()["result"]["failure"]["delivery"], "not_sent");
}

#[tokio::test(start_paused = true)]
async fn flush_and_buffered_cancel_ready_together_skip_only_the_cancelled_request() {
    struct Echo;
    impl RelayBackend for Echo {
        fn identity(&self) -> Value {
            json!({})
        }
        async fn handle(&mut self, request: Value) -> Response {
            assert_ne!(request["n"], 2, "buffered cancel must win even with immediate work");
            Response::text(request["n"].to_string())
        }
    }
    let mut device = Echo;
    let (output, mut replies) = tokio::sync::mpsc::channel(1);
    let (input, mut requests) = tokio::sync::mpsc::channel(4);
    let run = serve_in_process(&mut device, "d", output, &mut requests, std::future::pending());
    tokio::pin!(run);
    for id in 1..=3 {
        let frame = Frame::json(REQUEST, id, &json!({"cancelReceipt":true,"request":{"n":id}}));
        input.send(frame.encode().unwrap()).await.unwrap();
    }
    assert!(futures_util::poll!(&mut run).is_pending());
    // Release the first result and supply CANCEL before polling the relay again.
    assert_eq!(Frame::decode(&replies.recv().await.unwrap()).unwrap().kind, HELLO);
    input.send(Frame::json(CANCEL, 2, &Value::Null).encode().unwrap()).await.unwrap();
    for id in 1..=3 {
        assert!(futures_util::poll!(&mut run).is_pending());
        let frame = Frame::decode(&replies.try_recv().unwrap()).unwrap();
        assert_eq!((frame.kind, frame.request_id), (RESULT, id));
        let result = &frame.value().unwrap()["result"];
        if id == 2 {
            assert_eq!(result["failure"]["delivery"], "not_sent");
        } else {
            assert_eq!(result["text"], id.to_string());
        }
    }
}
