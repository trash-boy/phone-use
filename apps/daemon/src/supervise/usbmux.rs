//! Optional container usbmuxd supervision (no udev); system services stay external by default.
use super::*;
const USBMUXD_QUICK_EXIT: Duration = Duration::from_secs(30);
const USBMUXD_MAX_DELAY: Duration = Duration::from_secs(300);
impl Daemon {
    pub(crate) async fn ensure_usbmuxd(&self, g: &mut Inner, restart: bool) -> bool {
        if !self.cfg.manage_usbmuxd {
            return false;
        }
        let exited = match g.ios.usbmuxd.as_mut().map(|c| c.try_wait()) {
            Some(Ok(None)) => None,
            Some(Ok(Some(st))) => Some(st.to_string()),
            Some(Err(e)) => Some(e.to_string()),
            None => Some(String::new()),
        };
        if exited.is_none() && !restart {
            return false;
        }
        if !restart {
            // 起来就退出（例如宿主机上已有 usbmuxd 占着 socket）：退避重试，不要每 10 秒拆一次会话、写一行日志
            if let Some(why) = exited.filter(|w| !w.is_empty())
                && g.ios.usbmuxd_started.is_some_and(|t| t.elapsed() < USBMUXD_QUICK_EXIT)
            {
                g.ios.usbmuxd_delay = (g.ios.usbmuxd_delay * 2).clamp(Duration::from_secs(10), USBMUXD_MAX_DELAY);
                g.ios.usbmuxd_retry_at = Some(Instant::now() + g.ios.usbmuxd_delay);
                g.ios.usbmuxd_started = None;
                self.log.log(&format!(
                    "usbmuxd 启动后很快就退出了（{why}），{} 秒后再试；宿主机已在运行 usbmuxd 时设 PHONE_USE_MANAGE_USBMUXD=0",
                    g.ios.usbmuxd_delay.as_secs()
                ));
            }
            if g.ios.usbmuxd_retry_at.is_some_and(|t| Instant::now() < t) {
                return false;
            }
        }
        // 经旧 usbmuxd 建立的连接（隧道、runner、WDA）都要失效：先停 HID 媒体流（还要经它），再停它
        if !g.ios.device.as_ref().is_some_and(Device::is_remote_pairing) {
            crate::diagnostics::lock(&self.diagnostics)
                .stop(phone_use_ios_wda::diagnostics::StopReason::UsbmuxdReplacement);
            self.drop_session(g).await;
        }
        if let Some(mut c) = g.ios.usbmuxd.take() {
            let _ = c.kill().await;
        }
        let log = std::fs::OpenOptions::new().create(true).append(true).open(self.cfg.logs().join("usbmuxd.log"));
        let mut cmd = tokio::process::Command::new(&self.cfg.usbmuxd_bin);
        cmd.args(["-U", "root", "-f"]).kill_on_drop(true);
        if let Ok(f) = log
            && let Ok(f2) = f.try_clone()
        {
            cmd.stdout(f).stderr(f2);
        }
        match cmd.spawn() {
            Ok(c) => {
                g.ios.usbmuxd = Some(c);
                g.ios.usbmuxd_started = Some(Instant::now());
                if g.ios.usbmuxd_retry_at.take().is_none() {
                    g.ios.usbmuxd_delay = Duration::ZERO;
                }
                self.log.log("usbmuxd 已(重新)启动");
                true
            }
            Err(e) => {
                // backed off like a quick exit: not a torn-down session and a log line every tick
                g.ios.usbmuxd_delay = (g.ios.usbmuxd_delay * 2).clamp(Duration::from_secs(10), USBMUXD_MAX_DELAY);
                g.ios.usbmuxd_retry_at = Some(Instant::now() + g.ios.usbmuxd_delay);
                self.log.log(&format!("启动 usbmuxd 失败：{e}，{} 秒后再试", g.ios.usbmuxd_delay.as_secs()));
                false
            }
        }
    }
}
