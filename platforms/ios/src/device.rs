//! The phone's services as the actions use them: the tunnel, reads of the screen through remoteAXService (with
//! the daemon's self-healing), the HID session, apps and processes, lock state and rotation.

use std::collections::HashSet;
use std::time::Duration;

use phone_use_ios_device::ax::AxScreen;
use phone_use_ios_device::{AppInfo, DeviceError, HidSession, Rotation, ScreenSize, Tunnel, apps};
use phone_use_protocol::{Delivery, FailureStage};
use phone_use_runtime::Instant;
use phone_use_ui::{self as elements, Tree};

use crate::IosExecutor;
use crate::error::{Error, Result};

/// A read of the screen waits at most this long for a tree (the first one of a session comes in about a second)
pub const AX_WAIT: Duration = Duration::from_secs(5);
/// axauditd is restarted at most this often when the accessibility service stops answering
const AX_RESTART_EVERY: Duration = Duration::from_secs(60);
/// How long an "unlocked" read is trusted before an action asks again (each ask is a lockdown session with its TLS
/// handshake, seconds over WebUSB). iOS auto-locks after 30 s without a touch at the earliest, and the agent touches
/// it far more often; a phone locked by hand in between only costs the action that lands on the lock screen
pub const LOCK_FRESH: Duration = Duration::from_secs(20);
/// How long the interface rotation read is trusted (also a lockdown session). A screen read since that disagrees
/// with it (landscape vs portrait) asks again at once
pub const ROTATION_FRESH: Duration = Duration::from_secs(10);

impl IosExecutor {
    pub(crate) async fn tunnel(&mut self) -> Result<&mut Tunnel> {
        if self.tunnel.is_none() {
            let t0 = Instant::now();
            let t = Box::pin(self.device.open_tunnel()).await.map_err(|e| match e {
                DeviceError::PasswordProtected => Error::from(phone_use_l10n::tr!(
                    "手机锁着,隧道建不起来:请解锁手机",
                    "The phone is locked and the tunnel can't be opened: unlock the phone"
                )),
                e => Error::from(phone_use_l10n::trf!("建隧道失败:{e}", "Opening the tunnel failed: {e}")),
            })?;
            self.timings.add("tunnel", t0);
            self.tunnel = Some(t);
        }
        Ok(self.tunnel.as_mut().expect("just opened"))
    }

    /// Drops the tunnel (stuck, or the phone went away); the next request opens a new one
    pub(crate) async fn drop_tunnel(&mut self) {
        self.core.invalidate();
        if let Some(t) = self.tunnel.take() {
            t.close().await;
        }
        self.core.reconcile_input();
        self.touch_rotation = None;
        // a phone that went away may come back locked or turned
        self.unlocked_at = None;
        self.rotation = None;
    }

    // ---------------------------------------------------------------------------------------- reading the screen

    pub(crate) async fn ax_snapshot(&mut self, wait: Duration, overlays: bool) -> Result<AxScreen> {
        self.ax_snapshot_with(wait, overlays, true).await
    }

    /// One read of the screen as the phone gives it. A read that times out in the tunnel drops it and is tried once
    /// on a new one; one the accessibility daemon doesn't answer restarts it (`restart_stuck`, not while pasting: an
    /// app waiting for the paste prompt doesn't answer either)
    pub(crate) async fn ax_snapshot_with(
        &mut self,
        wait: Duration,
        overlays: bool,
        restart_stuck: bool,
    ) -> Result<AxScreen> {
        self.core.text_readback = None;

        let t0 = Instant::now();
        let r = self.ax_snapshot_inner(wait, overlays, restart_stuck).await;
        self.timings.add("ax", t0);
        r
    }

    async fn ax_snapshot_inner(&mut self, wait: Duration, overlays: bool, restart_stuck: bool) -> Result<AxScreen> {
        let (mut restarted, mut rebuilt) = (false, false);
        loop {
            let t = self.tunnel().await.map_err(|e| {
                phone_use_l10n::trf!("读界面失败（建隧道）：{e}", "Reading the screen failed (tunnel): {e}")
            })?;
            let r = t.ax_screen(wait, overlays).await;
            if r.is_err() {
                t.close_ax().await;
            }
            if matches!(r, Err(DeviceError::Timeout(_))) {
                self.drop_tunnel().await;
                if !std::mem::replace(&mut rebuilt, true) {
                    continue;
                }
            }
            if let Err(DeviceError::AxUnanswered(e)) = &r
                && restart_stuck
                && !restarted
                && self.restart_stuck_ax(&e.to_string()).await
            {
                restarted = true;
                continue;
            }
            return r.map_err(|e| phone_use_l10n::trf!("读界面失败：{e}", "Reading the screen failed: {e}").into());
        }
    }

    /// remoteAXService didn't answer: unless that was tried within [`AX_RESTART_EVERY`], end axauditd on the phone.
    /// Whether it was ended (the read is worth repeating)
    pub(crate) async fn restart_stuck_ax(&mut self, why: &str) -> bool {
        if self.ax_restarted.is_some_and(|t| t.elapsed() < AX_RESTART_EVERY) {
            return false;
        }
        self.ax_restarted = Some(Instant::now());
        let Ok(t) = self.tunnel().await else { return false };
        match t.restart_ax_daemon().await {
            Ok(n) if n > 0 => {
                tracing::info!("the accessibility service didn't answer ({why}); restarted axauditd on the phone");
                true
            }
            Ok(_) => false,
            Err(e) => {
                tracing::info!("restarting axauditd failed: {e}");
                false
            }
        }
    }

    /// A read as an element tree like WDA's, the screen as turned now (remembered) and the frontmost app's process
    pub(crate) async fn ax_render(&mut self, s: &AxScreen) -> Result<(elements::Source, ScreenSize, i64)> {
        let root = s.app.first().and_then(|e| e.frame).map(|f| ScreenSize { width: f.2, height: f.3 });
        let size = match root.filter(|r| r.width > 1.0 && r.height > 1.0) {
            Some(r) => {
                self.screen = Some(r);
                r
            }
            None => self.screen.ok_or(phone_use_l10n::tr!("不知道屏幕尺寸", "The screen size is unknown"))?,
        };
        let web = self.web_processes(&s.app).await;
        Ok((
            phone_use_ios_ax::node::to_node(&s.app, &s.overlays, size.width, size.height, &web, s.springboard_front),
            size,
            s.app_pid,
        ))
    }

    /// Which processes in a read are WebKit's web content (a page's elements, already in screen coordinates)
    async fn web_processes(&mut self, app: &[phone_use_ios_ax::Element]) -> HashSet<i64> {
        let app_pid = app.first().map_or(0, phone_use_ios_ax::Element::pid);
        let mut pids: Vec<i64> = app.iter().map(phone_use_ios_ax::Element::pid).filter(|p| *p != app_pid).collect();
        pids.sort_unstable();
        pids.dedup();
        if pids.iter().any(|p| !self.web_pids.contains_key(p))
            && let Some(t) = self.tunnel.as_mut()
            && let Ok(procs) = t.processes().await
        {
            for p in &pids {
                let exe = procs.iter().find(|(q, _)| *q as i64 == *p).map(|(_, e)| e.as_str()).unwrap_or("");
                let name = exe.rsplit('/').next().unwrap_or("");
                self.web_pids.insert(*p, name.starts_with("com.apple.WebKit.WebContent"));
            }
        }
        pids.into_iter().filter(|p| self.web_pids.get(p) == Some(&true)).collect()
    }

    pub(crate) async fn snapshot_tree(&mut self, s: &AxScreen) -> Result<Tree> {
        let (src, size, _) = self.ax_render(s).await?;
        let mut tree = Tree::of(&src, size);
        apply_completeness(&mut tree, s);
        Ok(tree)
    }

    /// The screen's elements, SpringBoard's over the app included
    pub(crate) async fn ax_tree(&mut self) -> Result<Tree> {
        let s = self.ax_snapshot(AX_WAIT, true).await?;
        self.snapshot_tree(&s).await
    }

    /// The screen's tree; the last one if it is no older than `max_age` (0: always read)
    pub(crate) async fn tree(&mut self, max_age: Duration) -> Result<Tree> {
        if !max_age.is_zero()
            && let Some((t, tree)) = &self.cache
            && t.elapsed() <= max_age
        {
            let tree = tree.clone();
            return Ok(tree);
        }
        let tree = self.ax_tree().await?;
        self.cache = Some((Instant::now(), tree.clone()));
        Ok(tree)
    }

    /// The screen in points as turned now: from the last read, or read now
    pub(crate) async fn screen_now(&mut self) -> Result<ScreenSize> {
        if let Some(s) = self.screen {
            return Ok(s);
        }
        let s = self.ax_snapshot(AX_WAIT, false).await?;
        Ok(self.ax_render(&s).await?.1)
    }

    // ------------------------------------------------------------------------------------------- apps, processes

    /// The frontmost app's process (one request)
    pub(crate) async fn frontmost_pid(&mut self, wait: Duration) -> Result<i64> {
        let (mut restarted, mut rebuilt) = (false, false);
        loop {
            let t = self.tunnel().await?;
            let r = t.ax_frontmost_pid(wait).await;
            if r.is_err() {
                t.close_ax().await;
            }
            if matches!(r, Err(DeviceError::Timeout(_))) {
                self.drop_tunnel().await;
                if !std::mem::replace(&mut rebuilt, true) {
                    continue;
                }
            }
            if let Err(DeviceError::AxUnanswered(e)) = &r
                && !restarted
                && self.restart_stuck_ax(&e.to_string()).await
            {
                restarted = true;
                continue;
            }
            return r.map_err(|e| {
                phone_use_l10n::trf!("读前台 App 失败：{e}", "Reading the foreground app failed: {e}").into()
            });
        }
    }

    /// Identity for a browser-side guarded read. Never reuse an earlier settle frame.
    pub async fn frame_guard_context(&mut self) -> Option<String> {
        self.look.settled_frame = None;
        // AX uses the tunnel, rotation uses a separate SpringBoard service.
        // Neither read may stand in for the other. A slow AX reconnect must
        // not leave us with a stale direction sampled before recovery.
        let device = self.device.clone();
        self.rotation = None;
        let mut measured = None;
        let (pid, rotation) = phone_use_execution::context::paired_evidence(
            async || self.frontmost_pid(AX_WAIT).await.ok().filter(|pid| *pid > 0).ok_or(()),
            async || {
                let rotation = device.interface_rotation().await.ok().flatten().ok_or(())?;
                measured = Some(Instant::now());
                Ok(rotation)
            },
        )
        .await
        .ok()??;
        self.rotation = Some((measured?, rotation));
        Some(format!("{pid}:{rotation:?}"))
    }

    /// Avoid a cached bundle for a recycled PID. Recheck rotation and PID
    /// after resolving the process, not just when capture started.
    pub async fn observed_app(&mut self, before: &str) -> Option<String> {
        // Lockdown uses a separate connection from the AX tunnel. Record the
        // actual lock reply time so a slow PID lookup cannot extend its lease.
        let device = self.device.clone();
        self.unlocked_at = None;
        let mut unlocked_at = None;
        let mut lock_ms = 0;
        let mut lock_reads = 0;
        let pair = phone_use_execution::context::paired_evidence(
            async || {
                let started = Instant::now();
                let locked = device.passcode_locked().await;
                lock_ms += started.elapsed().as_millis() as u64;
                lock_reads += 1;
                if !matches!(locked, Ok(false)) {
                    return Err(());
                }
                unlocked_at = Some(Instant::now());
                Ok(())
            },
            async || {
                let pid = self.frontmost_pid(AX_WAIT).await.map_err(|_| ())?;
                (pid > 0 && before.starts_with(&format!("{pid}:"))).then_some(pid).ok_or(())
            },
        )
        .await;
        self.timings.merge("lock", lock_reads, lock_ms);
        let ((), pid) = pair.ok()??;
        self.unlocked_at = unlocked_at;
        self.bundles.remove(&pid);
        let app = self.bundle_of_pid(pid).await.ok()?;
        (self.frame_guard_context().await? == before).then_some(app)
    }

    /// The frontmost app's bundle ID
    pub(crate) async fn foreground(&mut self) -> Result<String> {
        let pid = self.frontmost_pid(AX_WAIT).await?;
        self.bundle_of_pid(pid).await
    }

    pub(crate) async fn bundle_of_pid(&mut self, pid: i64) -> Result<String> {
        if let Some(b) = self.bundles.get(&pid) {
            return Ok(b.clone());
        }
        let procs = self.tunnel().await?.processes().await?;
        let exe =
            procs.into_iter().find(|(p, _)| *p as i64 == pid).map(|(_, e)| e).ok_or_else(|| {
                phone_use_l10n::trf!("前台进程 {pid} 已经不在了", "The foreground process {pid} is gone")
            })?;
        for attempt in 0..2 {
            let mut all = self.list_apps(false).await?;
            all.extend(self.list_apps(true).await?);
            if let Some(b) = apps::bundle_of_process(&exe, &all) {
                self.bundles.insert(pid, b.clone());
                return Ok(b);
            }
            // installed since the list was read
            if attempt == 0 {
                self.apps.clear();
            }
        }
        Err(phone_use_l10n::trf!(
            "看不出进程 {pid}（{exe}）是哪个 App",
            "Can't tell which app process {pid} ({exe}) is"
        )
        .into())
    }

    pub(crate) async fn list_apps(&mut self, include_system: bool) -> Result<Vec<AppInfo>> {
        if let Some(a) = self.apps.get(&include_system) {
            return Ok(a.clone());
        }
        let a = self.device.list_apps(include_system).await?;
        self.apps.insert(include_system, a.clone());
        Ok(a)
    }

    /// A name or bundle ID → the bundle ID
    pub(crate) async fn resolve_app(&mut self, app: &str) -> Result<String> {
        if apps::looks_like_bundle_id(app) {
            return Ok(app.to_owned());
        }
        if let Some(b) = self.resolve_cached(app).await? {
            return Ok(b);
        }
        self.apps.clear();
        self.resolve_cached(app).await?.ok_or_else(|| {
            phone_use_l10n::trf!(
                "找不到名为 \"{app}\" 的 App,用 phone_list_apps 查看",
                "No app named \"{app}\"; see phone_list_apps"
            )
            .into()
        })
    }

    async fn resolve_cached(&mut self, app: &str) -> Result<Option<String>> {
        let user = self.list_apps(false).await?;
        if let Some(b) = user.iter().find(|a| a.name == app) {
            return Ok(Some(b.bundle_id.clone()));
        }
        let system = self.list_apps(true).await?;
        Ok(apps::resolve(app, [&user[..], &system[..]]))
    }

    // ------------------------------------------------------------------------------------------ lock, rotation

    /// Whether the phone is locked (lockdown's `PasswordProtected`: a phone without a passcode never is)
    pub(crate) async fn locked(&mut self) -> Result<bool> {
        let t0 = Instant::now();
        let locked = self.device.passcode_locked().await;
        self.timings.add("lock", t0);
        let locked = locked?;
        self.unlocked_at = (!locked).then(Instant::now);
        Ok(locked)
    }

    /// Before an action: the browser executor doesn't type the passcode, so a locked phone is an error the agent
    /// can tell the user about. A failed check doesn't stop the action (the action then says what went wrong)
    pub(crate) async fn ensure_unlocked(&mut self) -> Result<()> {
        if self.unlocked_at.is_some_and(|t| t.elapsed() < LOCK_FRESH) {
            return Ok(());
        }
        match self.locked().await {
            Ok(true) => Err(Error::preflight(phone_use_l10n::tr!(
                "手机已锁屏,需要人工解锁(浏览器执行器不会输入锁屏密码);解锁后再试",
                "The phone is locked and has to be unlocked by hand (the browser executor doesn't enter the passcode); try again once it is unlocked"
            ))),
            Ok(false) => Ok(()),
            Err(e) => {
                tracing::debug!("lock state before an action: {e}");
                Ok(())
            }
        }
    }

    /// The interface's rotation, from SpringBoard (lockdown), for HID: touches are in portrait coordinates. Unknown
    /// on a landscape screen is an error (a touch would land elsewhere); on a portrait one it is portrait
    pub(crate) async fn touch_rotation(&mut self) -> Result<Rotation> {
        if let Some((at, r)) = self.rotation
            && at.elapsed() < ROTATION_FRESH
            && self.screen.is_none_or(|s| (s.width > s.height) == r.is_landscape())
        {
            return Ok(r);
        }
        let t0 = Instant::now();
        let read = self.device.interface_rotation().await;
        self.timings.add("rotation", t0);
        match read {
            Ok(Some(r)) => {
                self.rotation = Some((Instant::now(), r));
                Ok(r)
            }
            other => {
                if let Err(e) = other {
                    tracing::debug!("interface rotation: {e}");
                }
                match self.screen {
                    Some(s) if s.width > s.height => Err(Error::preflight(phone_use_l10n::tr!(
                        "当前为横屏,但读不出转向,没有发送触摸;稍后重试,或转回竖屏",
                        "The screen is landscape but its rotation can't be read, no touch sent; retry shortly, or rotate to portrait"
                    ))),
                    _ => Ok(Rotation::Portrait),
                }
            }
        }
    }

    // ------------------------------------------------------------------------------------------------------ HID

    /// The HID session, opened if needed (with the screen video it needs; about half a second)
    pub(crate) async fn hid(&mut self) -> Result<&mut HidSession> {
        let screen = self.screen_now().await?.portrait();
        let rate = phone_use_ios_device::FULL_BITRATE;
        let t = self.tunnel().await.map_err(|e| phone_use_l10n::trf!("HID 不可用：{e}", "HID unavailable: {e}"))?;
        if let Err(e) = Box::pin(t.hid(screen, rate)).await {
            self.drop_tunnel().await;
            return Err(phone_use_l10n::trf!("HID 不可用：{e}", "HID unavailable: {e}").into());
        }
        self.hid_used = Some(Instant::now());
        Ok(Box::pin(self.tunnel.as_mut().expect("just opened").hid(screen, rate)).await?)
    }

    /// One HID action, at `rotation`: a session that can't be opened sent nothing; one that fails midway is
    /// dropped with the tunnel (the input may have gone through)
    pub(crate) async fn hid_do<F>(&mut self, rotation: Rotation, f: F) -> Result<()>
    where
        F: for<'h> FnOnce(
            &'h mut HidSession,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = phone_use_ios_device::Result<()>> + 'h>,
        >,
    {
        let t0 = Instant::now();
        let opened = self.hid().await.map(|_| ());
        self.timings.add("hid_open", t0);
        opened.map_err(|e| Error::action(Delivery::NotSent, FailureStage::Connect, e))?;
        self.input.check()?;
        let input = self.input.clone();
        let h = self.hid().await.map_err(|e| Error::action(Delivery::NotSent, FailureStage::Connect, e))?;
        h.rotation = rotation;
        let t0 = Instant::now();
        input.before_send()?;
        let r = f(h).await;
        self.timings.add("hid", t0);
        self.hid_used = Some(Instant::now());
        match r {
            Ok(()) => {
                self.input.sent();
                Ok(())
            }
            Err(e @ DeviceError::InvalidInput(_)) => Err(Error::preflight(e)),
            Err(e) => {
                self.drop_tunnel().await;
                Err(Error::action(
                    Delivery::Unknown,
                    FailureStage::Send,
                    phone_use_l10n::trf!("HID 命令失败: {e}", "HID command failed: {e}"),
                ))
            }
        }
    }
}

/// Marks a tree read with a walk that stopped early, and why
pub(crate) fn apply_completeness(tree: &mut Tree, s: &AxScreen) {
    tree.app_pid = Some(s.app_pid);
    tree.incomplete |= !s.app_complete || !s.overlays_complete;
    if tree.incomplete_reason.is_none() {
        tree.incomplete_reason = s
            .app_cutoff
            .map(cutoff_reason)
            .or_else(|| (!s.app_complete).then_some(elements::IncompleteReason::Unreadable))
            .or_else(|| (!s.overlays_complete).then_some(elements::IncompleteReason::OverlaysIncomplete));
    }
}

fn cutoff_reason(c: phone_use_ios_ax::WalkCutoff) -> elements::IncompleteReason {
    match c {
        phone_use_ios_ax::WalkCutoff::ElementLimit => elements::IncompleteReason::ElementLimit,
        phone_use_ios_ax::WalkCutoff::Timeout => elements::IncompleteReason::Timeout,
        phone_use_ios_ax::WalkCutoff::DepthLimit => elements::IncompleteReason::DepthLimit,
        phone_use_ios_ax::WalkCutoff::Unreadable => elements::IncompleteReason::Unreadable,
    }
}

/// The status's lock line (no auto-unlock in the browser)
pub(crate) fn lock_text(locked: bool) -> String {
    if locked {
        phone_use_l10n::tr!("已锁屏(需要人工解锁)", "locked (unlock by hand)").into()
    } else {
        phone_use_l10n::tr!("未锁屏", "unlocked").into()
    }
}
