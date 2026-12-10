use super::WdaExecutor;
use crate::{
    abort::InputContext,
    execution::{CoreState, Host, Page},
};
use ictl_execution_core::{
    context::{ExecutionContext, ExecutionError, LocalFuture},
    model::Knowledge,
};
use ictl_wda::http::Transport;
use std::time::Duration;
fn error(e: impl std::fmt::Display) -> ExecutionError {
    ExecutionError::Backend(e.to_string())
}
impl<T: Transport + Clone + 'static> Host for WdaExecutor<T> {
    fn input(&self) -> &InputContext {
        &self.input
    }
    fn state(&mut self) -> &mut CoreState {
        &mut self.core
    }
    fn keep_stopped(&mut self, tree: ictl_ui::Tree, proof: ictl_protocol::SettleOutcome) {
        let at = ictl_rt::Instant::now();
        self.swiped = Some(super::Swiped { at, tree: tree.clone(), still: true });
        self.core.stopped = Some((at, tree, proof));
    }
    fn probe_image<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async move {
            self.input.bound(cx.remaining());
            let result = cx
                .run(async {
                    let png = self.client.screenshot_probe(cx.remaining()).await.map_err(error)?;
                    let image = self.images.decode_png(&png).await.map_err(error)?;
                    self.look.settled_frame = Some((ictl_rt::Instant::now(), image.clone()));
                    Ok(image)
                })
                .await;
            self.input.unbound();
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
            self.input.bound(cx.remaining());
            let result = cx
                .run(async {
                    self.ensure_unlocked().await.map_err(error)?;
                    let (tree, source, view) = self.client.tree_source().await.map_err(error)?;
                    if let Some(s) = tree.screen {
                        self.screen = Some(s);
                    }
                    let foreground = self.client.active_app().await.map_err(error)?;
                    let cover = if verify_cover {
                        match self.client.check_lock(None, true).await {
                            Ok(c) if c.locked => return Err(error(ictl_look::observe::wait_locked())),
                            Ok(c) if !c.uncertain => Knowledge::Known(false),
                            _ => Knowledge::Unknown,
                        }
                    } else {
                        // A swipe already passed the lock check. Classify its source without adding another
                        // lockdown/XCTest probe; explicit disappearance waits still request the strict check.
                        match ictl_look::observe::cover(&source, foreground == ictl_wda::client::SPRINGBOARD, &tree) {
                            ictl_look::observe::Cover::None => Knowledge::Known(false),
                            _ => Knowledge::Unknown,
                        }
                    };
                    self.cache = Some((ictl_rt::Instant::now(), tree.clone()));
                    self.look.seen.saw_tree(&tree);
                    let mut observation = ictl_ui::Tree::of_structural(&source, view);
                    observation.incomplete |= tree.incomplete;
                    let mut page = self.core.page(
                        tree,
                        cover,
                        Some(format!("{foreground}:wda-generation:{}", self.client.session_generation())),
                    );
                    page.observation = observation;
                    Ok(page)
                })
                .await;
            self.input.unbound();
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
            let s = self.screen.ok_or_else(|| error("Screen geometry unknown"))?;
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
            self.input.bound(cx.remaining().min(Duration::from_millis(2500)));
            // WDA owns an atomic W3C gesture containing pointerUp. Never drop it on local cancellation:
            // await its acknowledgement (including Up), then stop the composition. Unknown never retries.
            let r = ictl_rt::time::timeout(
                cx.remaining().min(Duration::from_millis(2500)),
                self.client.swipe(from, to, 1000),
            )
            .await;
            self.input.unbound();
            match r {
                Ok(Ok(())) => cx.checkpoint(),
                other => {
                    let why = match other {
                        Ok(Err(e)) => e.to_string(),
                        Err(_) => {
                            ictl_l10n::tr!("等待手势回执超时", "Timed out awaiting gesture acknowledgement").into()
                        }
                        Ok(Ok(())) => unreachable!(),
                    };
                    if self.input.delivery() == ictl_protocol::Delivery::NotSent {
                        return Err(error(ictl_l10n::trf!("WDA 手势未发送：{why}", "WDA gesture not sent: {why}")));
                    }
                    self.input.unknown();
                    self.core.release_unknown = true;
                    Err(error(ictl_l10n::trf!(
                        "WDA 手势释放状态未知：{why}；请重连并核对屏幕",
                        "WDA gesture release unknown: {why}; reconnect and inspect the screen"
                    )))
                }
            }
        })
    }
}
