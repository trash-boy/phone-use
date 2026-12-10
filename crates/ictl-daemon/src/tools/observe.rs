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
            g.dev.seen.saw_tree(&tree);
            return Ok(tree);
        }
        g.dev.ios_core.stopped = None;
        g.dev.ios_core.text_readback = None;
        let tree = match self.route(g) {
            Route::Wda(w) => w.tree().await?,
            Route::Native => Box::pin(self.ax_tree(g, super::native::AX_WAIT)).await?,
            Route::Hid | Route::Unavailable => return Err(wda_unavailable(g)),
        };
        g.elements_cache = Some((Instant::now(), tree.clone()));
        g.dev.seen.saw_tree(&tree);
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
                return Err(ictl_l10n::tr!(
                    "手机锁着：只看不操作时不会替你解锁",
                    "The phone is locked: it isn't unlocked for someone who only watches"
                )
                .into());
            }
        } else {
            self.ensure_unlocked(g).await?;
        }
        if g.dev.ios_core.enabled
            && !keep_locked
            && !max_age.is_zero()
            && let Some((at, tree)) = g.dev.ios_core.text_readback.as_ref()
            && at.elapsed() < Duration::from_secs(1)
        {
            return Ok(ictl_look::observe::list_elements(tree, filter, limit, &snapshot_note(None, tree)));
        }
        let tree = self.tree(g, max_age).await?;
        let note = self.snapshot_note(g, &tree);
        Ok(ictl_look::observe::list_elements(&tree, filter, limit, &note))
    }

    /// 上一次读的元素树受了快照上限或原生无障碍截断时，接在结果后面的说明（含换行）；没有限制时为空
    pub(super) fn snapshot_note(&self, g: &mut Inner, tree: &Tree) -> String {
        snapshot_note(self.wda(g).and_then(|w| w.snapshot_note()), tree)
    }

    /// 等界面稳定，最多等 `max`：
    /// - 有元素树的界面：连续两次读到的元素一样，并且没有加载圈。轮询期间让 WDA 读树时不等界面空闲、动画冷却
    ///   （否则滑完第一次读要等惯性滚动停下再冷却 2 秒，页面加载时一次能卡好几秒，超过上限很多）
    /// - 元素很少的界面（游戏、地图，画面变化不反映在元素树里）：改看画面，连续两帧缩略图几乎一样。
    ///   截图约 0.2 秒一张，两帧之间再隔一点，避免两帧落在同一段静止的过渡里
    ///
    /// 屏幕上有弹窗时在结果里提醒（读树时顺带看，不多花时间）
    pub(crate) async fn settle(&self, g: &mut Inner, max: Duration) -> crate::error::Result<String> {
        let t0 = Instant::now();
        // 刚滑完读到的树：只作比较的起点，是不是真稳定还要看下一次读到的
        // a starting point only, confirmed or not: it still has to be read the same again
        let seed = g.swiped_tree.take().filter(|s| s.at.elapsed() < SWIPED_TREE_FRESH).map(|s| s.read);
        let native_seed = g.swiped_snap.take().filter(|s| s.at.elapsed() < SWIPED_TREE_FRESH).map(|s| s.read);
        let w = match self.route(g) {
            Route::Wda(w) => w,
            Route::Native => return Box::pin(self.settle_native(g, t0, max, native_seed)).await,
            Route::Hid | Route::Unavailable => {
                tokio::time::sleep(max.min(Duration::from_millis(500))).await;
                return Ok(ictl_l10n::tr!("WDA 不可用,等了 0.5 秒", "WDA unavailable, waited 0.5 s").into());
            }
        };
        w.begin_polling().await?;
        let r = poll_stable(w, t0, max, seed).await;
        w.end_polling().await;
        let (msg, settled, tree) = match r? {
            Polled::FewElements(first) => {
                // 元素很少：改看画面
                let note = alert_note(&first);
                let msg = self.settle_visually(g, t0, max).await?;
                let change = self.change_note(g, None).await;
                return Ok(msg + &change + &note);
            }
            Polled::Done { msg, settled, tree } => (msg, settled, tree),
        };
        let note = alert_note(&tree);
        // 自己画的加载圈（不是 ActivityIndicator）不在树里，树稳定了页面可能还在加载。
        // 加载中的页面中间是空的：只在这种时候多看一眼画面（约 0.5 秒），平常不多花时间
        let screen = self.screen(g).await?;
        let msg = if settled && middle_is_empty(&tree, screen.height) { msg + &self.motion_note(g).await } else { msg };
        let change = self.change_note(g, Some(&tree)).await;
        g.dev.seen.saw_tree(&tree);
        // 紧接着的 then=elements 直接用这棵树
        g.elements_cache = Some((Instant::now(), tree));
        Ok(msg + &change + &note)
    }

    /// [`Self::settle`] without WDA: the trees the phone pushes say when the screen has settled; a screen with few
    /// elements (a game, a map) is judged by its picture, as through WDA
    async fn settle_native(
        &self,
        g: &mut Inner,
        t0: Instant,
        max: Duration,
        seed: Option<ictl_device::ax::AxScreen>,
    ) -> crate::error::Result<String> {
        let (msg, tree) = Box::pin(self.native_settle(g, max, seed)).await?;
        let note = alert_note(&tree);
        // no word from it: a screen with few elements that stay the same (a game, a map), judged by the picture
        if msg.is_empty() {
            let left = settle::picture_time_left(t0, max);
            let msg = self.settle_visually(g, Instant::now(), left).await?;
            let change = self.change_note(g, None).await;
            return Ok(msg + &change + &note);
        }
        let change = self.change_note(g, Some(&tree)).await;
        g.dev.seen.saw_tree(&tree);
        g.elements_cache = Some((Instant::now(), tree));
        Ok(msg + &change + &note)
    }

    /// 操作做完、界面稳定后，和操作前（[`PerDevice::before_action`](crate::core::PerDevice)）比有没有变化，
    /// 接在 settle 结果后面的说明。`tree`：稳定时读到的元素树（看画面判断稳定时为 None，用记下的画面指纹）。
    /// 操作前只截过图、没读过元素树时，补截一张图来比（约 0.3 秒）；操作前什么都没看过就不说
    async fn change_note(&self, g: &mut Inner, tree: Option<&Tree>) -> String {
        let Some(before) = g.dev.before_action.take() else { return String::new() };
        let mut thumb = g.dev.seen.thumb.clone();
        if before.tree.as_ref().zip(tree).is_none()
            && before.thumb.is_some()
            && thumb.is_none()
            && let Ok(png) = self.raw_png(g).await
            && let Ok(t) = thumbnail(png).await
        {
            g.dev.seen.saw_thumb(t.clone());
            thumb = Some(t);
        }
        let change = compare(&before, tree, thumb.as_deref());
        let n = g.dev.repeats.settled(change);
        change_text(change) + &repeat_text(n)
    }

    pub(super) async fn settle_visually(
        &self,
        g: &mut Inner,
        t0: Instant,
        max: Duration,
    ) -> crate::error::Result<String> {
        let mut picture = settle::PictureSettle::new(t0, max);
        loop {
            let png = self.raw_png(g).await?;
            let cur = thumbnail(png).await?;
            // 最后一帧就是操作后的画面：和操作前比（[`Self::change_note`]），也是下一个操作的「操作前」
            g.dev.seen.saw_thumb(cur.clone());
            // 不够再截一张（约 0.2 秒）、隔一下再比的时间了也停
            if let Some(msg) = picture.next(cur) {
                return Ok(msg);
            }
            tokio::time::sleep(settle::PICTURE_GAP).await;
        }
    }

    /// 隔一下截两张图，画面还在动就返回提醒，否则返回空串
    pub(super) async fn motion_note(&self, g: &mut Inner) -> String {
        let mut thumbs = Vec::new();
        for i in 0..2 {
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(150)).await;
            }
            let Ok(png) = self.raw_png(g).await else { return String::new() };
            let Ok(t) = thumbnail(png).await else { return String::new() };
            thumbs.push(t);
        }
        let m = imaging::thumb_motion(&thumbs[0], &thumbs[1]);
        if (m.mean >= VISUAL_STILL || m.max_tile >= LOCAL_MOTION) && imaging::mostly_blank(&thumbs[1]) {
            ictl_l10n::tr!(";但画面中间是空的、还有东西在动(可能还在加载),要等结果用 iphone_wait_for 或稍后再截图", "; but the middle of the screen is empty and something is still moving (perhaps still loading); to wait for a result use iphone_wait_for or take a screenshot later").into()
        } else {
            String::new()
        }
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

    /// Wait for text (or selector match) to appear or to be absent from a successfully read screen.
    pub(crate) async fn wait_for(
        &self,
        g: &mut Inner,
        text: &str,
        selector: &crate::protocol::ElementSelector,
        timeout: Duration,
        disappeared: bool,
        may_continue: &mut dyn FnMut() -> bool,
    ) -> crate::error::Result<String> {
        self.ensure_unlocked(g).await?;
        let t0 = Instant::now();
        let unlocked = g.dev.unlocked.is_some();
        let w = match self.route(g) {
            Route::Wda(w) => w,
            Route::Native => {
                return Box::pin(self.native_wait_for(g, text, selector, timeout, disappeared, may_continue)).await;
            }
            Route::Hid | Route::Unavailable => return Err(wda_unavailable(g)),
        };
        let sel = ui_selector(text, selector);
        let desc = describe_selector(text, selector);
        // 轮询时不等界面空闲：页面还在加载、播放动画时每次读树也只要约 0.2 秒
        w.begin_polling().await?;
        let r = async {
            loop {
                let tree = w.tree().await?;
                let why = match wait_match(&tree, sel, &desc, disappeared, t0.elapsed()) {
                    Some(result) if !disappeared => return Ok(result),
                    // the lock screen lacks the text too: asked only when it would count as gone
                    Some(result) => match w.check_lock(None, true).await {
                        Ok(c) if c.locked => return Err(wait_locked().into()),
                        Ok(c) if !c.uncertain => return Ok(result),
                        Ok(_) => Waited::Covered,
                        // not known whether locked: not gone yet, asked again on the next read
                        Err(e) => {
                            tracing::debug!("lock state while waiting for {desc:?} to disappear: {e}");
                            Waited::Covered
                        }
                    },
                    None => Waited::after(&tree, sel, disappeared),
                };
                if t0.elapsed() >= timeout {
                    let message = wait_timeout(&desc, !selector.is_empty(), timeout, why);
                    return Err(if unlocked { Error::readback(message) } else { Error::preflight(message) });
                }
                if !may_continue() {
                    return Err(wait_interrupted(&desc, t0.elapsed()));
                }
                tokio::time::sleep(Duration::from_millis(300).min(timeout.saturating_sub(t0.elapsed()))).await;
            }
        }
        .await;
        w.end_polling().await;
        r
    }
}

/// [`Daemon::wait_for`] stopped before it was done: the task was paused or taken over, or the caller went away
pub(super) fn wait_interrupted(text: &str, waited: Duration) -> Error {
    let waited = waited.as_secs_f64();
    Error::from(ictl_l10n::trf!(
        "等「{text}」时被打断（任务暂停、被接管或调用方已离开），已等 {waited:.1} 秒",
        "Waiting for \"{text}\" was interrupted (the task was paused or taken over, or the caller went away) after {waited:.1} s"
    ))
}

/// 屏幕中间（上下各去掉一段，留给导航栏、标签栏）几乎没有元素：加载中、空白页
pub(super) fn middle_is_empty(tree: &Tree, screen_h: f64) -> bool {
    let (top, bottom) = ((screen_h * 0.25) as i64, (screen_h * 0.85) as i64);
    tree.elements.iter().filter(|e| e.center.1 > top && e.center.1 < bottom).count() <= 1
}

/// 轮询元素树直到连续两次一样（位置差不超过 [`STILL_TOLERANCE`]，且没有加载圈）或到 `max`。返回第一次读到的树，以及 (结果说明, 最后的树)；
/// 第一次读到的元素很少（游戏、地图）时第二项是 None，由调用方改看画面。
/// 不中途丢弃请求：丢掉的请求手机上仍在执行，后面的请求要排在它后面
pub(super) async fn poll_stable(
    w: &mut WdaClient<DeviceTransport>,
    t0: Instant,
    max: Duration,
    seed: Option<Tree>,
) -> crate::error::Result<Polled> {
    let first = match seed {
        Some(t) => t,
        None => w.tree().await?,
    };
    if settle::few_elements(&first) {
        return Ok(Polled::FewElements(first));
    }
    let mut prev = first;
    let (msg, settled) = loop {
        if t0.elapsed() >= max {
            break (settle::tree_kept_changing(&prev, max), false);
        }
        // 一次读树本身约 0.2 秒，两次之间不用再多等
        tokio::time::sleep(settle::POLL_GAP).await;
        let cur = w.tree().await?;
        let still = settle::tree_still(&prev, &cur);
        prev = cur;
        if still {
            break (settle::tree_settled(t0), true);
        }
    };
    Ok(Polled::Done { msg, settled, tree: prev })
}

/// 轮询元素树的结果
pub(super) enum Polled {
    /// 元素太少（游戏、地图），元素树看不出界面变化，要改看画面
    FewElements(Tree),
    Done {
        msg: String,
        /// 真的稳定了（不是等到上限）
        settled: bool,
        tree: Tree,
    },
}

impl Daemon {
    pub(crate) async fn observe(
        &self,
        g: &mut Inner,
        limit: usize,
        snapshot_timeout_ms: u64,
    ) -> crate::error::Result<String> {
        let start = Instant::now();
        let Response::Image { jpeg_base64: jpeg, caption, geometry: Some(geometry) } = self.screenshot(g, None).await?
        else {
            return Err("Invalid screenshot response".into());
        };
        let screenshot_ms = start.elapsed().as_millis() as u64;
        let mut value = serde_json::json!({
            "imageBase64": jpeg, "caption": caption, "geometry": geometry,
            "coordinateMapping": {"offsetX": geometry.region.x, "offsetY": geometry.region.y,
                "scaleX": 1.0 / geometry.coordinate_scale, "scaleY": 1.0 / geometry.coordinate_scale},
            "deviceId": g.device.as_ref().map(|d| d.udid.as_str()).unwrap_or(""), "elementsText": "",
            "timings": {"screenshotMs": screenshot_ms}
        });
        if limit > 0 {
            let read = self.list_elements(g, "", limit, Duration::ZERO, false);
            match tokio::time::timeout(Duration::from_millis(snapshot_timeout_ms.max(1)), read).await {
                Ok(Ok((text, _))) => value["elementsText"] = text.into(),
                Ok(Err(e)) => value["elementsError"] = e.to_string().into(),
                Err(_) => value["elementsError"] = "Accessibility snapshot timed out".into(),
            }
        }
        Ok(value.to_string())
    }
}
