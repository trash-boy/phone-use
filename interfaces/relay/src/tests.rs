use super::*;
use std::{rc::Rc, time::Duration};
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
