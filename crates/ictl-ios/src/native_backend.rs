use crate::{
    IosExecutor,
    abort::InputContext,
    execution::{CoreState, Host, Page},
};
use ictl_device::Rotation;
use ictl_execution_core::{
    context::{ExecutionContext, ExecutionError, LocalFuture},
    gesture::{self, CleanupPermit, ContactBackend, ContactRelease},
    model::Knowledge,
};
use ictl_look::observe::{self, Cover};
use ictl_protocol::Delivery;
use ictl_ui::Tree;
use std::time::Duration;

fn error(e: impl std::fmt::Display) -> ExecutionError {
    ExecutionError::Backend(e.to_string())
}
impl Host for IosExecutor {
    fn input(&self) -> &InputContext {
        &self.input
    }
    fn state(&mut self) -> &mut CoreState {
        &mut self.core
    }
    fn keep_stopped(&mut self, tree: Tree, proof: ictl_protocol::SettleOutcome) {
        self.core.stopped = Some((ictl_rt::Instant::now(), tree, proof));
    }
    fn probe_image<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async move {
            let result = cx
                .run(async {
                    let png = self.tunnel().await.map_err(error)?.screenshot_png().await.map_err(error)?;
                    let image = self.images.decode_png(&png).await.map_err(error)?;
                    self.look.settled_frame = Some((ictl_rt::Instant::now(), image.clone()));
                    Ok(image)
                })
                .await;
            if result.is_err()
                && let Some(t) = self.tunnel.as_mut()
            {
                t.discard_screenshot();
            }
            result
        })
    }
    fn capture<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async move {
            use crate::look::Screen;
            cx.run(async { self.frame().await.map_err(error) }).await
        })
    }
    fn read_page<'a>(
        &'a mut self,
        verify_cover: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Page, ExecutionError>> {
        Box::pin(async move {
            self.core.stopped = None;
            self.core.text_readback = None;
            let result = cx
                .run(async {
                    self.ensure_unlocked().await.map_err(error)?;
                    let t = self.tunnel().await.map_err(error)?;
                    let snap = t.ax_screen(cx.remaining().min(crate::device::AX_WAIT), true).await.map_err(error)?;
                    let (source, size, _) = self.ax_render(&snap).await.map_err(error)?;
                    let mut tree = Tree::of(&source, size);
                    crate::device::apply_completeness(&mut tree, &snap);
                    let cover = match observe::cover(&source, snap.springboard_front, &tree) {
                        Cover::Locked => return Err(error(observe::wait_locked())),
                        Cover::Other => Knowledge::Unknown,
                        Cover::None if verify_cover => match self.locked().await {
                            Ok(true) => return Err(error(observe::wait_locked())),
                            Ok(false) => Knowledge::Known(false),
                            Err(_) => Knowledge::Unknown,
                        },
                        Cover::None => Knowledge::Known(false),
                    };
                    self.cache = Some((ictl_rt::Instant::now(), tree.clone()));
                    self.look.seen.saw_tree(&tree);
                    let mut page = self.core.page(tree, cover, Some(format!("pid:{}", snap.app_pid)));
                    page.observation = Tree::of_structural(&source, size);
                    crate::device::apply_completeness(&mut page.observation, &snap);
                    Ok(page)
                })
                .await;
            if result.is_err() {
                // A dropped AX read owns only the AX connection. HID and screenshot services remain independent.
                if let Some(t) = self.tunnel.as_mut() {
                    t.discard_ax();
                }
            }
            result
        })
    }
    fn search_input<'a>(
        &'a mut self,
        down: bool,
        x: Option<f64>,
        small: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            if self.core.release_unknown {
                return Err(error("Contact release unknown"));
            }
            let (from, to, rotation) = cx
                .run(async {
                    let s = self.screen_now().await.map_err(error)?;
                    if x.is_some_and(|x| !x.is_finite() || x < 0. || x > s.width) {
                        return Err(error("x outside screen"));
                    }
                    let (mut from, mut to) = crate::search::search_stroke(s.width, s.height, down);
                    if small {
                        to.1 = from.1 + (to.1 - from.1) * 0.25;
                    }
                    if let Some(x) = x {
                        from.0 = x;
                        to.0 = x;
                    }
                    let rotation = self.touch_rotation().await.map_err(error)?;
                    self.hid().await.map_err(error)?;
                    Ok((from, to, rotation))
                })
                .await?;
            let r = gesture::search_drag(&mut NativeContact { host: self, rotation }, from, to, cx).await;
            if r.delivery == Delivery::Unknown {
                self.input.unknown();
            }
            if r.release == ContactRelease::Unknown {
                self.core.release_unknown = true;
                self.input.unknown();
                return Err(error("Contact release unknown; reconnect and reconcile"));
            }
            r.result
        })
    }
}
struct NativeContact<'a> {
    host: &'a mut IosExecutor,
    rotation: Rotation,
}
impl ContactBackend for NativeContact<'_> {
    fn contact<'a>(
        &'a mut self,
        _initial: bool,
        point: (f64, f64),
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            cx.checkpoint()?;
            let h = self.host.tunnel.as_mut().and_then(|t| t.open_hid()).ok_or_else(|| error("HID session closed"))?;
            h.rotation = self.rotation;
            self.host.input.before_send().map_err(error)?;
            let result =
                ictl_rt::time::timeout(cx.remaining().min(Duration::from_millis(200)), h.touch(true, point.0, point.1))
                    .await;
            self.host.hid_used = Some(ictl_rt::Instant::now());
            match result {
                Ok(Ok(())) => {
                    self.host.input.sent();
                    Ok(Delivery::Sent)
                }
                _ => {
                    self.host.input.unknown();
                    Ok(Delivery::Unknown)
                }
            }
        })
    }
    fn release<'a>(
        &'a mut self,
        _permit: CleanupPermit,
        point: (f64, f64),
    ) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            let h = self
                .host
                .tunnel
                .as_mut()
                .and_then(|t| t.open_hid())
                .ok_or_else(|| error("Old HID contact unavailable"))?;
            h.rotation = self.rotation;
            // Deliberately no ordinary abort check. The unforgeable permit allows only this old contact's Up.
            h.touch(false, point.0, point.1).await.map_err(error)
        })
    }
}
