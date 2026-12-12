use crate::{
    IosExecutor,
    abort::InputContext,
    execution::{CoreState, Host, Page},
};
use phone_use_execution::{
    context::{ExecutionContext, ExecutionError, LocalFuture},
    gesture::{self, CleanupPermit, ContactBackend, ContactRelease},
    model::Knowledge,
};
use phone_use_ios_device::Rotation;
use phone_use_perception::observe::{self, Cover};
use phone_use_protocol::Delivery;
use phone_use_ui::Tree;
use std::time::Duration;

fn error(e: impl std::fmt::Display) -> ExecutionError {
    ExecutionError::Backend(e.to_string())
}
impl Host for IosExecutor {
    fn cheap_stability_sources(&self) -> Vec<phone_use_execution::settle::EvidenceSource> {
        if self.images.decodes_video() && self.tunnel.as_ref().is_some_and(|t| t.hid_open()) {
            vec![phone_use_execution::settle::EvidenceSource::Frame]
        } else {
            vec![]
        }
    }
    fn probe_cheap_image<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async move {
            let feed = self
                .tunnel
                .as_mut()
                .and_then(|t| t.open_hid())
                .and_then(|h| h.screen_feed())
                .ok_or_else(|| error("No existing video stream"))?;
            let image = cx
                .run(async { self.images.video_frame(&feed).await.map_err(error) })
                .await?
                .ok_or_else(|| error("No fresh video frame"))?;
            self.look.settled_frame = Some((phone_use_runtime::Instant::now(), image.clone()));
            Ok(image)
        })
    }
    fn input(&self) -> &InputContext {
        &self.input
    }
    fn state(&mut self) -> &mut CoreState {
        &mut self.core
    }
    fn keep_stopped(&mut self, tree: Tree, proof: phone_use_protocol::SettleOutcome) {
        self.core.stopped = Some((phone_use_runtime::Instant::now(), tree, proof));
    }
    fn probe_image<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async move {
            cx.run(async {
                let png = self.tunnel().await.map_err(error)?.screenshot_png().await.map_err(error)?;
                let image = self.images.decode_png(&png).await.map_err(error)?;
                self.look.settled_frame = Some((phone_use_runtime::Instant::now(), image.clone()));
                Ok(image)
            })
            .await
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
                    let page = crate::execution::native_page(&mut self.core, &source, size, &snap, cover);
                    self.cache = Some((phone_use_runtime::Instant::now(), page.tree.clone()));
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
                    let (from, to) = crate::execution::search_points(s, down, x, small)?;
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
            cx.checkpoint().map_err(|e| ExecutionError::BeforeSend(Box::new(e)))?;
            let h = self
                .host
                .tunnel
                .as_mut()
                .and_then(|t| t.open_hid())
                .ok_or_else(|| ExecutionError::BeforeSend(Box::new(error("HID session closed"))))?;
            h.rotation = self.rotation;
            self.host
                .input
                .before_send()
                .map_err(|_| ExecutionError::BeforeSend(Box::new(ExecutionError::ContextChanged)))?;
            let result = phone_use_runtime::time::timeout(
                cx.remaining().min(Duration::from_millis(200)),
                h.contact_sample(point, cx),
            )
            .await;
            self.host.hid_used = Some(phone_use_runtime::Instant::now());
            match result {
                Ok(Err(e @ ExecutionError::BeforeSend(_))) => Err(e),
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
        permit: CleanupPermit,
        point: (f64, f64),
    ) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            if permit.point() != point || !permit.validate() {
                return Err(ExecutionError::ContextChanged);
            }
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
