use super::*;
use anyhow::{Result, bail};
use phone_use_protocol::relay::{Frame, REQUEST, RESULT};
use phone_use_relay::quiesce;
use std::{cell::RefCell, rc::Rc, time::Duration};
struct Shell {
    calls: Rc<RefCell<Vec<String>>>,
    started: RefCell<Option<tokio::sync::oneshot::Sender<()>>>,
}
impl phone_use_android::Shell for Shell {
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
impl phone_use_android::Images for Images {
    type Bitmap = ();
    async fn decode(&self, _: Vec<u8>) -> Result<()> {
        Ok(())
    }
    fn size(&self, _: &()) -> (u32, u32) {
        (1080, 2400)
    }
    async fn render_jpeg(&self, _: &(), _: phone_use_android::Rect, _: u32, _: u32) -> Result<Vec<u8>> {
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

#[tokio::test]
async fn p1b_relay_trace_and_contact_quarantine_survive_reconnect() {
    struct Lost(Shell);
    impl phone_use_android::Shell for Lost {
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
    for round in 0..2 {
        let (input, mut rx) = tokio::sync::mpsc::channel(4);
        let (output, mut replies) = tokio::sync::mpsc::channel(4);
        let io = serve_in_process(&mut device, "d", output, &mut rx, std::future::pending());
        tokio::pin!(io);
        let test = async {
            replies.recv().await.unwrap();
            let trace = json!({"traceId":"abcd","spanId":"1234","operationId":"5678"});
            let req = if round == 0 {
                json!({"op":"long_press","x":50,"y":100,"seconds":2})
            } else {
                json!({"op":"tap","x":50,"y":100,"count":1})
            };
            let request = Frame::json(REQUEST, 1, &json!({"deviceId":"d","trace":trace,"request":req}));
            input.send(request.encode().unwrap()).await.unwrap();
            let bytes = replies.recv().await.unwrap();
            let frame = Frame::decode(&bytes).unwrap();
            assert_eq!(frame.kind, RESULT);
            let result = frame.value().unwrap();
            if round == 0 {
                assert_eq!(result["result"]["error"]["traceId"], "abcd", "{result}");
            } else {
                assert_eq!(result["result"]["failure"]["delivery"], "not_sent", "{result}");
            }
            drop(input);
        };
        tokio::pin!(test);
        tokio::select! {r=&mut io=>panic!("relay ended early: {r:?}"),_=&mut test=>{}}
        assert!(io.await.is_err());
    }
    assert_eq!(calls.borrow().iter().filter(|c| c.starts_with("input swipe")).count(), 1);
    assert!(!calls.borrow().iter().any(|c| c.starts_with("input tap")));
}
