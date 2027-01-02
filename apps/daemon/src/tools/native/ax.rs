//! AX screen reading, rendering, self-healing, settle/scroll/wait observation, and status.

use super::super::*;

/// A read of the screen waits at most this long for a tree (the first one of a session comes in about a second)
pub(crate) const AX_WAIT: Duration = Duration::from_secs(5);
/// 无障碍服务不应答时，同一台设备这么久内最多重启一次 axauditd：重启了还不行就照常报错，不反复结束它
pub(crate) const AX_RESTART_EVERY: Duration = Duration::from_secs(60);

impl Daemon {
    /// One read of the screen through remoteAXService, as an element tree like WDA's `/source`: the frontmost app's
    /// tree as it is now and SpringBoard's elements over the app. Returns the tree, the screen (as turned now) and the
    /// frontmost app's process
    pub(crate) async fn ax_read(
        &self,
        g: &mut Inner,
        wait: Duration,
    ) -> crate::error::Result<(elements::Source, ScreenSize, i64)> {
        self.ax_read_with(g, wait, true).await
    }

    /// [`Self::ax_read`], SpringBoard's elements over the app left out unless `overlays` (they don't tell whether a
    /// list has stopped, and reading them takes as long again)
    async fn ax_read_with(
        &self,
        g: &mut Inner,
        wait: Duration,
        overlays: bool,
    ) -> crate::error::Result<(elements::Source, ScreenSize, i64)> {
        let s = self.ax_snapshot(g, wait, overlays).await?;
        self.ax_render(g, &s).await
    }

    /// One read of the screen as the phone gives it ([`Self::ax_read_with`] before it becomes a tree)
    pub(super) async fn ax_snapshot(
        &self,
        g: &mut Inner,
        wait: Duration,
        overlays: bool,
    ) -> crate::error::Result<phone_use_ios_device::ax::AxScreen> {
        self.ax_snapshot_with(g, wait, overlays, true).await
    }

    /// [`Self::ax_snapshot`]; `restart_stuck`: an unanswered read may restart axauditd ([`Self::restart_stuck_ax`]).
    /// Not while pasting: an app waiting for the paste prompt's answer doesn't answer either, and a restarted
    /// axauditd gives the elements new references, so the field typed into isn't found again
    pub(super) async fn ax_snapshot_with(
        &self,
        g: &mut Inner,
        wait: Duration,
        overlays: bool,
        restart_stuck: bool,
    ) -> crate::error::Result<phone_use_ios_device::ax::AxScreen> {
        let device = g.ios.device.clone().ok_or(phone_use_l10n::tr!("手机未连接", "Phone not connected"))?;
        let (mut restarted, mut rebuilt) = (false, false);
        loop {
            let t = self.ensure_tunnel(g, &device).await.map_err(|e| {
                phone_use_l10n::trf!("读界面失败（建隧道）：{e}", "Reading the screen failed (tunnel): {e}")
            })?;
            let r = t.ax_screen(wait, overlays).await;
            if r.is_err() {
                t.close_ax().await;
            }
            g.ios.ax_used = Some(Instant::now());
            if tunnel_timed_out(&r) {
                drop_tunnel(g).await;
                if !std::mem::replace(&mut rebuilt, true) {
                    continue;
                }
            }
            if let Err(phone_use_ios_device::DeviceError::AxUnanswered(e)) = &r
                && restart_stuck
                && !restarted
                && Box::pin(self.restart_stuck_ax(g, &device, &e.to_string())).await
            {
                restarted = true;
                continue;
            }
            return Ok(r.map_err(|e| phone_use_l10n::trf!("读界面失败：{e}", "Reading the screen failed: {e}"))?);
        }
    }

    /// remoteAXService didn't answer: unless that was already tried within [`AX_RESTART_EVERY`], end axauditd on the
    /// phone ([`phone_use_ios_device::Tunnel::restart_ax_daemon`]). Whether it was ended, so the read is worth repeating
    pub(crate) async fn restart_stuck_ax(
        &self,
        g: &mut Inner,
        device: &phone_use_ios_device::Device,
        why: &str,
    ) -> bool {
        // a background check (the page's alert and status polls) doesn't restart it: it may be dropped halfway for an
        // action, and the next action finds out for itself
        if crate::core::in_background() {
            return false;
        }
        if g.ios.dev.ax_restarted.is_some_and(|t| t.elapsed() < AX_RESTART_EVERY) {
            return false;
        }
        g.ios.dev.ax_restarted = Some(Instant::now());
        let Ok(t) = self.ensure_tunnel(g, device).await else { return false };
        match t.restart_ax_daemon().await {
            Ok(n) if n > 0 => {
                self.log.log(&phone_use_l10n::log_trf!(
                    "无障碍服务没有应答（{why}），已重启手机上的 axauditd",
                    "The accessibility service didn't answer ({why}), restarted axauditd on the phone"
                ));
                true
            }
            Ok(_) => false,
            Err(e) => {
                tracing::info!(
                    "{}",
                    phone_use_l10n::log_trf!("重启 axauditd 失败：{e}", "Restarting axauditd failed: {e}")
                );
                false
            }
        }
    }

    /// A read as an element tree like WDA's, the screen (as turned now) and the frontmost app's process
    pub(crate) async fn ax_render(
        &self,
        g: &mut Inner,
        s: &phone_use_ios_device::ax::AxScreen,
    ) -> crate::error::Result<(elements::Source, ScreenSize, i64)> {
        // the application element covers the screen: its frame is the screen in points, as turned now
        let root = s.app.first().and_then(|e| e.frame).map(|f| ScreenSize { width: f.2, height: f.3 });
        let size = match root.filter(|r| r.width > 1.0 && r.height > 1.0) {
            Some(r) => {
                if let Some(udid) = g.ios.device.as_ref().map(|d| d.udid.clone())
                    && g.persisted.record_screen(&udid, r.portrait())
                {
                    g.persisted.save(&self.cfg.state_file());
                }
                r
            }
            None => self.screen(g).await?,
        };
        tracing::debug!(
            "native read: app pid {} with {} elements, {} over it, app frame {:?}, screen {}x{}",
            s.app_pid,
            s.app.len(),
            s.overlays.len(),
            s.app.first().and_then(|e| e.frame),
            size.width,
            size.height
        );
        let web = self.web_processes(g, &s.app).await;
        Ok((
            phone_use_ios_ax::node::to_node(&s.app, &s.overlays, size.width, size.height, &web, s.springboard_front),
            size,
            s.app_pid,
        ))
    }

    /// Which of the processes in a read are WebKit's web content (a page's elements, listed without a host): from
    /// the process list, read again only for a process not seen yet
    async fn web_processes(&self, g: &mut Inner, app: &[phone_use_ios_ax::Element]) -> std::collections::HashSet<i64> {
        let app_pid = app.first().map_or(0, phone_use_ios_ax::Element::pid);
        let mut pids: Vec<i64> = app.iter().map(phone_use_ios_ax::Element::pid).filter(|p| *p != app_pid).collect();
        pids.sort_unstable();
        pids.dedup();
        if pids.iter().any(|p| g.ios.dev.web_pids.get(*p).is_none())
            && let Some(device) = g.ios.device.clone()
            && let Ok(t) = self.ensure_tunnel(g, &device).await
            && let Ok(procs) = t.processes().await
        {
            for p in &pids {
                let exe = procs.iter().find(|(q, _)| *q as i64 == *p).map(|(_, e)| e.as_str()).unwrap_or("");
                let name = exe.rsplit('/').next().unwrap_or("");
                g.ios.dev.web_pids.insert(*p, name.starts_with("com.apple.WebKit.WebContent"));
            }
        }
        pids.into_iter().filter(|p| g.ios.dev.web_pids.get(*p) == Some(&true)).collect()
    }

    /// The screen's elements through remoteAXService (see [`Self::ax_read`])
    pub(crate) async fn ax_tree(&self, g: &mut Inner, wait: Duration) -> crate::error::Result<Tree> {
        let screen = self.ax_snapshot(g, wait, true).await?;
        self.snapshot_tree(g, &screen).await
    }

    /// The frontmost app's bundle ID (one request, no walk)
    pub(crate) async fn native_foreground(&self, g: &mut Inner) -> crate::error::Result<String> {
        let device = g.ios.device.clone().ok_or(phone_use_l10n::tr!("手机未连接", "Phone not connected"))?;
        let (mut restarted, mut rebuilt) = (false, false);
        let r = loop {
            let t = self.ensure_tunnel(g, &device).await?;
            let r = t.ax_frontmost_pid(AX_WAIT).await;
            if r.is_err() {
                t.close_ax().await;
            }
            g.ios.ax_used = Some(Instant::now());
            if tunnel_timed_out(&r) {
                drop_tunnel(g).await;
                if !std::mem::replace(&mut rebuilt, true) {
                    continue;
                }
            }
            if let Err(phone_use_ios_device::DeviceError::AxUnanswered(e)) = &r
                && !restarted
                && Box::pin(self.restart_stuck_ax(g, &device, &e.to_string())).await
            {
                restarted = true;
                continue;
            }
            break r;
        };
        let pid =
            r.map_err(|e| phone_use_l10n::trf!("读前台 App 失败：{e}", "Reading the foreground app failed: {e}"))?;
        self.bundle_of_pid(g, pid).await
    }

    pub(super) async fn bundle_of_pid(&self, g: &mut Inner, pid: i64) -> crate::error::Result<String> {
        if let Some(b) = g.ios.dev.bundles.get(pid) {
            return Ok(b.clone());
        }
        let device = g.ios.device.clone().ok_or(phone_use_l10n::tr!("手机未连接", "Phone not connected"))?;
        let procs = self.ensure_tunnel(g, &device).await?.processes().await?;
        let exe =
            procs.into_iter().find(|(p, _)| *p as i64 == pid).map(|(_, e)| e).ok_or_else(|| {
                phone_use_l10n::trf!("前台进程 {pid} 已经不在了", "The foreground process {pid} is gone")
            })?;
        for attempt in 0..2 {
            // the user's apps first: a system app never shares their paths, but this keeps the order of resolve
            let mut apps = self.lookup_apps(g, false).await?;
            apps.extend(self.lookup_apps(g, true).await?);
            if let Some(b) = apps::bundle_of_process(&exe, &apps) {
                g.ios.dev.bundles.insert(pid, b.clone());
                return Ok(b);
            }
            // installed since the list was read
            if attempt == 0 {
                g.ios.dev.apps.clear();
            }
        }
        Err(phone_use_l10n::trf!(
            "看不出进程 {pid}（{exe}）是哪个 App",
            "Can't tell which app process {pid} ({exe}) is"
        )
        .into())
    }

    /// [`Self::status`] for a phone driven natively
    pub(crate) async fn native_status(
        &self,
        g: &mut Inner,
        unlock: &phone_use_ios_unlock::UnlockConfig,
    ) -> (String, StatusData) {
        let mut data = StatusData { native: true, transport: g.current_transport(), ..Default::default() };
        let mut lines = vec![phone_use_l10n::tr!(
            "控制方式: 原生(iOS 27 起不用 WDA:读界面经无障碍服务,触摸和按键经 HID)",
            "Control: native (no WDA from iOS 27: the screen through the accessibility service, touches and keys through HID)"
        )
        .to_owned()];
        match self.native_locked(g).await {
            Ok(locked) => {
                data.locked = Some(locked);
                lines.push(phone_use_l10n::trf!("锁屏: {}", "Locked: {}", lock_text(locked, false, unlock)));
            }
            Err(e) => lines.push(phone_use_l10n::trf!("锁屏: 查不到({e})", "Locked: unknown ({e})")),
        }
        match self.native_foreground(g).await {
            Ok(app) => {
                lines.push(phone_use_l10n::trf!("前台 App: {app}", "Foreground app: {app}"));
                data.foreground = Some(app);
            }
            Err(e) => lines.push(phone_use_l10n::trf!("前台 App: 查不到({e})", "Foreground app: unknown ({e})")),
        }
        if let Ok(s) = self.screen(g).await {
            lines.push(phone_use_l10n::trf!("屏幕: {}x{} 点", "Screen: {}x{} points", fmt_g(s.width), fmt_g(s.height)));
            (data.width, data.height) = (Some(s.width), Some(s.height));
        }
        (lines.join("\n"), data)
    }

    /// The interface's rotation, from SpringBoard (a lockdown service: no tunnel, no screenshot)
    pub(crate) async fn native_rotation(&self, g: &Inner) -> Option<Rotation> {
        Box::pin(g.ios.device.as_ref()?.interface_rotation()).await.ok().flatten()
    }

    pub(super) async fn snapshot_tree(
        &self,
        g: &mut Inner,
        s: &phone_use_ios_device::ax::AxScreen,
    ) -> crate::error::Result<Tree> {
        let (src, size, _) = self.ax_render(g, s).await?;
        let mut tree = Tree::of(&src, size);
        apply_ax_completeness(&mut tree, s);
        Ok(tree)
    }

    /// A system alert over the screen, natively: SpringBoard's elements are part of every read
    pub(crate) async fn native_alert(&self, g: &mut Inner) -> crate::error::Result<(String, Option<String>)> {
        let tree = self.ax_tree(g, AX_WAIT).await?;
        Ok(match tree.alert().map(|a| a.label.clone()).filter(|l| !l.is_empty()) {
            Some(text) => (alert_msg(&text), Some(text)),
            None => (String::new(), None),
        })
    }
}

pub(super) fn apply_ax_completeness(tree: &mut Tree, s: &phone_use_ios_device::ax::AxScreen) {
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

/// A read that timed out in the tunnel itself (connecting to the service's port, a query through it): the tunnel
/// is stuck, and keeping it would time out every read after it. It is dropped (and the read tried once more on a new
/// one). Not [`phone_use_ios_device::DeviceError::AxUnanswered`]: that is the accessibility daemon, restarted instead
pub(super) fn tunnel_timed_out<T>(r: &phone_use_ios_device::Result<T>) -> bool {
    matches!(r, Err(phone_use_ios_device::DeviceError::Timeout(_)))
}
