use super::WdaExecutor;
use crate::{
    abort::InputContext,
    execution::{CoreState, Host, Page},
};
use phone_use_execution::context::{ExecutionContext, ExecutionError, LocalFuture};
use phone_use_ios_wda::http::Transport;
use std::time::Duration;
fn error(e: impl std::fmt::Display) -> ExecutionError {
    ExecutionError::Backend(e.to_string())
}
impl<T: Transport + Clone + 'static> Host for WdaExecutor<T> {
    fn cheap_stability_sources(&self) -> Vec<phone_use_execution::settle::EvidenceSource> {
        if self.client.has_cheap_capture() { vec![phone_use_execution::settle::EvidenceSource::Frame] } else { vec![] }
    }
    fn stability_sources(&self) -> Vec<phone_use_execution::settle::EvidenceSource> {
        let mut sources = self.cheap_stability_sources();
        sources.push(phone_use_execution::settle::EvidenceSource::Screenshot);
        sources
    }
    fn open_cheap_stream<'a>(
        &'a mut self,
    ) -> LocalFuture<'a, Result<Option<Box<dyn phone_use_ios_wda::mjpeg::FrameStream>>, ExecutionError>> {
        Box::pin(async move { self.client.open_mjpeg().await.map_err(|_| ExecutionError::NoCheapEvidence) })
    }
    fn decode_cheap_frame<'a>(&'a mut self, jpeg: &'a [u8]) -> LocalFuture<'a, Result<crate::Bitmap, ExecutionError>> {
        Box::pin(async move {
            let image = self.images.decode_png(jpeg).await.map_err(error)?;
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
    fn keep_stopped(&mut self, tree: phone_use_ui::Tree, proof: phone_use_protocol::SettleOutcome) {
        let at = phone_use_runtime::Instant::now();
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
                    self.look.settled_frame = Some((phone_use_runtime::Instant::now(), image.clone()));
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
        Box::pin(self.core_page(verify_cover, false, cx))
    }
    fn read_wait_page<'a>(
        &'a mut self,
        verify_cover: bool,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Page, ExecutionError>> {
        Box::pin(self.core_page(verify_cover, true, cx))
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
            let (from, to) = crate::execution::search_points(s, down, x, small)?;
            self.input.bound(cx.remaining().min(Duration::from_millis(2500)));
            let prepared = cx
                .run(async {
                    self.client.set_idle_settings(phone_use_ios_wda::IdleSettings::NO_COOL_OFF).await.map_err(error)
                })
                .await;
            let result = match prepared {
                Err(e) => Err(e),
                Ok(()) => {
                    crate::execution::wda_gesture(
                        &mut self.client,
                        &self.input,
                        &mut self.core,
                        &phone_use_ios_wda::client::swipe_steps(from, to, 1000),
                        cx,
                    )
                    .await
                }
            };
            self.input.unbound();
            result
        })
    }
}

impl<T: Transport + Clone + 'static> WdaExecutor<T> {
    async fn core_page(
        &mut self,
        verify_cover: bool,
        waiting: bool,
        cx: &ExecutionContext<'_>,
    ) -> Result<Page, ExecutionError> {
        self.core.stopped = None;
        self.input.bound(cx.remaining());
        let result = cx
            .run(async {
                self.ensure_unlocked().await.map_err(error)?;
                let page = if waiting {
                    crate::execution::read_wda_wait_page(&mut self.client, &mut self.core, verify_cover).await?
                } else {
                    crate::execution::read_wda_page(&mut self.client, &mut self.core, verify_cover).await?
                };
                if let Some(s) = page.tree.screen {
                    self.screen = Some(s);
                }
                self.cache = Some((phone_use_runtime::Instant::now(), page.tree.clone()));
                Ok(page)
            })
            .await;
        self.input.unbound();
        result
    }
}
