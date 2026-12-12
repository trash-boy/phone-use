//! Host services must run inside the shared backend, before device I/O.
use super::execution::*;
use crate::abort::InputContext;
use phone_use_execution::{
    context::{ExecutionContext, ExecutionError, LocalFuture, RuntimeClock},
    model::{DeviceBackend, Knowledge},
};
use std::time::Duration;

#[derive(Default)]
struct Host {
    state: CoreState,
    input: InputContext,
    locked: bool,
    denied: bool,
    reads: usize,
    unlocks: usize,
}
impl super::execution::Host for Host {
    fn input(&self) -> &InputContext {
        &self.input
    }
    fn state(&mut self) -> &mut CoreState {
        &mut self.state
    }
    fn ensure_unlocked<'a>(&'a mut self, _cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            if self.locked {
                self.unlocks += 1;
                self.locked = false;
            }
            Ok(())
        })
    }
    fn recheck<'a>(&'a mut self, _cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move { if self.denied { Err(ExecutionError::ContextChanged) } else { Ok(()) } })
    }
    fn read_page<'a>(
        &'a mut self,
        _: bool,
        _: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Page, ExecutionError>> {
        Box::pin(async move {
            assert!(!self.locked);
            self.reads += 1;
            let tree = phone_use_ui::Tree::of(
                &phone_use_ui::Source::from_xml(
                    r#"<App><Button label="Wi-Fi" x="10" y="100" width="200" height="40"/></App>"#,
                ),
                phone_use_ios_device::ScreenSize { width: 430., height: 932. },
            );
            Ok(self.state.page(tree, Knowledge::Known(false), Some("app".into())))
        })
    }
    fn search_input<'a>(
        &'a mut self,
        _: bool,
        _: Option<f64>,
        _: bool,
        _: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async { Ok(()) })
    }
    fn capture<'a>(
        &'a mut self,
        _: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async { unreachable!() })
    }
    fn probe_image<'a>(
        &'a mut self,
        _: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async { unreachable!() })
    }
    fn keep_stopped(&mut self, _: phone_use_ui::Tree, _: phone_use_protocol::SettleOutcome) {}
}

#[tokio::test(start_paused = true)]
async fn host_unlock_and_scope_are_checked_before_every_read_without_extra_trees() {
    let mut host = Host { locked: true, ..Default::default() };
    let clock = RuntimeClock::default();
    let cx = ExecutionContext::new(&clock, host.input.core_cancel(), Duration::from_secs(1));
    let mut backend = Backend::new(&mut host, false);
    assert_eq!(backend.snapshot(&cx).await.unwrap().nodes.len(), 1);
    drop(backend);
    host.denied = true;
    let mut backend = Backend::new(&mut host, false);
    assert_eq!(backend.snapshot(&cx).await.unwrap_err(), ExecutionError::ContextChanged);
    assert_eq!((host.unlocks, host.reads), (1, 1));
}
