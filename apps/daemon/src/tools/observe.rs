//! Looking at the screen: the element tree, waiting for it to settle or for a text, system alerts

use super::*;

impl Daemon {
    /// 当前界面的元素树。缓存不超过 `max_age` 就直接用（0 = 总是重读）；重读的结果写回缓存
    pub(super) async fn tree(&self, g: &mut Inner, max_age: Duration) -> crate::error::Result<Tree> {
        if !max_age.is_zero()
            && let Some((t, tree)) = &g.elements_cache
            && t.elapsed() <= max_age
        {
            let tree = tree.clone();
            return Ok(tree);
        }
        g.ios.dev.core.stopped = None;
        g.ios.dev.core.text_readback = None;
        let tree = match self.route(g) {
            Route::Wda(w) => w.tree().await?,
            Route::Native => Box::pin(self.ax_tree(g, super::native::AX_WAIT)).await?,
            Route::Hid | Route::Unavailable => return Err(wda_unavailable(g)),
        };
        g.elements_cache = Some((Instant::now(), tree.clone()));
        Ok(tree)
    }

    pub(crate) async fn list_elements(
        &self,
        g: &mut Inner,
        filter: &str,
        limit: usize,
        max_age: Duration,
        keep_locked: bool,
    ) -> crate::error::Result<(String, crate::protocol::Data)> {
        if keep_locked {
            // only looking (a read-only viewer): the passcode isn't typed for it
            let locked = match self.route(g) {
                Route::Wda(w) => w.locked().await?,
                Route::Native => self.native_locked(g).await?,
                Route::Hid | Route::Unavailable => false,
            };
            if locked {
                return Err(phone_use_l10n::tr!(
                    "手机锁着：只看不操作时不会替你解锁",
                    "The phone is locked: it isn't unlocked for someone who only watches"
                )
                .into());
            }
        } else {
            self.ensure_unlocked(g).await?;
        }
        if !keep_locked
            && !max_age.is_zero()
            && let Some((at, tree)) = g.ios.dev.core.text_readback.as_ref()
            && at.elapsed() < Duration::from_secs(1)
        {
            return Ok(phone_use_perception::observe::list_elements(tree, filter, limit, &snapshot_note(None, tree)));
        }
        let tree = self.tree(g, max_age).await?;
        let note = self.snapshot_note(g, &tree);
        Ok(phone_use_perception::observe::list_elements(&tree, filter, limit, &note))
    }

    /// 上一次读的元素树受了快照上限或原生无障碍截断时，接在结果后面的说明（含换行）；没有限制时为空
    pub(super) fn snapshot_note(&self, g: &mut Inner, tree: &Tree) -> String {
        snapshot_note(self.wda(g).and_then(|w| w.snapshot_note()), tree)
    }

    /// 前台是 SpringBoard 时查有没有系统弹窗（权限请求等），有就返回提醒，没有返回空串。
    /// 不带 then 的操作做完后调：弹窗挡着时点击、滑动都会落在弹窗上，WDA 却照样报成功。
    /// 前台是 App 时只多一次约 0.13 秒的查询；在主屏上再多约 0.4 秒
    /// A system alert in front: the note for the agent, and the alert's own text
    pub(crate) async fn alert_check(&self, g: &mut Inner) -> crate::error::Result<(String, Option<String>)> {
        let w = match self.route(g) {
            Route::Wda(w) => w,
            Route::Native => return Box::pin(self.native_alert(g)).await,
            Route::Hid | Route::Unavailable => return Ok((String::new(), None)),
        };
        if w.active_app().await? != SPRINGBOARD {
            return Ok((String::new(), None));
        }
        Ok(match w.alert_text().await {
            Ok(Some(text)) => (alert_msg(&text), Some(text)),
            _ => (String::new(), None),
        })
    }
}

impl Daemon {
    pub(crate) async fn observe(
        &self,
        g: &mut Inner,
        limit: usize,
        snapshot_timeout_ms: u64,
    ) -> crate::error::Result<String> {
        let start = Instant::now();
        let capture = self.capture_screen(g, None).await?;
        let image = async { (capture.encode().await, start.elapsed().as_millis() as u64) };
        let tree = async {
            if limit == 0 {
                return None;
            }
            let t = Instant::now();
            let read = self.list_elements(g, "", limit, Duration::ZERO, false);
            let result = tokio::time::timeout(Duration::from_millis(snapshot_timeout_ms.max(1)), read).await;
            Some((result, t.elapsed().as_millis() as u64))
        };
        // Only the tree owns the device. Wait for it even if the host codec
        // fails, so no in-flight session read is silently abandoned.
        let ((image, screenshot_ms), elements) = tokio::join!(biased; image, Box::pin(tree));
        let Response::Image { jpeg_base64: jpeg, caption, geometry: Some(geometry) } = image? else {
            return Err("Invalid screenshot response".into());
        };
        let mut value = serde_json::json!({
            "imageBase64": jpeg, "caption": caption, "geometry": geometry,
            "coordinateMapping": {"offsetX": geometry.region.x, "offsetY": geometry.region.y,
                "scaleX": 1.0 / geometry.coordinate_scale, "scaleY": 1.0 / geometry.coordinate_scale},
            "deviceId": g.ios.device.as_ref().map(|d| d.udid.as_str()).unwrap_or(""), "elementsText": "",
            "timings": {"screenshotMs": screenshot_ms}
        });
        if let Some((result, elements_ms)) = elements {
            value["timings"]["elementsMs"] = elements_ms.into();
            match result {
                Ok(Ok((text, _))) => value["elementsText"] = text.into(),
                Ok(Err(e)) => value["elementsError"] = e.to_string().into(),
                Err(_) => value["elementsError"] = "Accessibility snapshot timed out".into(),
            }
        }
        Ok(value.to_string())
    }
}
