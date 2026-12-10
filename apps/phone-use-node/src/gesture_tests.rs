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
    device.executor.set_execution_core_enabled(true);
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
