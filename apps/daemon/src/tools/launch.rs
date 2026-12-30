//! Apps: listing, resolving a name to a bundle ID, launching, quitting, opening links

use super::*;
use phone_use_ios::Due;

/// AppService and WDA don't need DisplayService. On iOS 27 it can block the camera,
/// including in third-party apps. Keep only the time needed for the last touch to land.
async fn release_for_app(g: &mut Inner, open: bool) {
    match g.ios.hid_due(open, native::TOUCH_LANDS) {
        Due::Never => return,
        Due::At(at) => tokio::time::sleep_until(at.into()).await,
        Due::Now => {}
    }
    // The caller holds the device lock through the wait and the app transition.
    crate::core::close_hid(g).await;
}

impl Daemon {
    async fn prepare_app_action(&self, g: &mut Inner) -> crate::error::Result<()> {
        // Unlock can itself open HID. Release it even if unlocking failed.
        let unlocked = self.ensure_unlocked(g).await;
        let open = g.ios.hid_open();
        release_for_app(g, open).await;
        unlocked
    }

    pub(crate) async fn list_apps(&self, g: &mut Inner, include_system: bool) -> crate::error::Result<Vec<AppInfo>> {
        // Resolving Camera by name may spend several seconds listing system apps.
        let open = g.ios.hid_open();
        release_for_app(g, open).await;
        self.lookup_apps(g, include_system).await
    }

    /// A foreground scope check can run between preparing HID and sending the first report.
    /// Looking up a PID during that check must leave the prepared session alone.
    pub(super) async fn lookup_apps(&self, g: &mut Inner, include_system: bool) -> crate::error::Result<Vec<AppInfo>> {
        if let Some(a) = g.ios.dev.apps.get(&include_system) {
            return Ok(a.clone());
        }
        let device = g.ios.device.clone().ok_or(phone_use_l10n::tr!("手机未连接", "Phone not connected"))?;
        let a = device.list_apps(include_system).await?;
        g.ios.dev.apps.insert(include_system, a.clone());
        Ok(a)
    }

    pub(crate) async fn resolve_app(&self, g: &mut Inner, app: &str) -> crate::error::Result<String> {
        if g.non_ios_selected().is_some() {
            if phone_use_android::text::loose_package(app) {
                return Ok(app.to_owned());
            }
            return Err(phone_use_l10n::tr!(
                "Android / HarmonyOS App 请使用包名（phone_list_apps）",
                "Use an Android / HarmonyOS package name (phone_list_apps)"
            )
            .into());
        }
        if apps::looks_like_bundle_id(app) {
            return Ok(app.to_owned());
        }
        if let Some(b) = self.resolve_cached(g, app).await.map_err(Error::preflight)? {
            return Ok(b);
        }
        // 守护进程启动后新装的 App 不在缓存里：刷新一次再找
        g.ios.dev.apps.clear();
        self.resolve_cached(g, app).await.map_err(Error::preflight)?.ok_or_else(|| {
            Error::preflight(phone_use_l10n::trf!(
                "找不到名为 \"{app}\" 的 App,用 phone_list_apps 查看",
                "No app named \"{app}\"; see phone_list_apps"
            ))
        })
    }

    pub(super) async fn resolve_cached(&self, g: &mut Inner, app: &str) -> crate::error::Result<Option<String>> {
        // 先只查用户 App；列系统 App 要好几秒，只在找不到时才去取
        let user = self.list_apps(g, false).await?;
        if let Some(b) = user.iter().find(|a| a.name == app) {
            return Ok(Some(b.bundle_id.clone()));
        }
        let system = self.list_apps(g, true).await?;
        Ok(apps::resolve(app, [&user[..], &system[..]]))
    }

    pub(crate) async fn launch_app(&self, g: &mut Inner, app: &str) -> crate::error::Result<(String, bool)> {
        let bid = self.resolve_app(g, app).await?;
        self.prepare_app_action(g).await?;
        let r = match self.route(g) {
            Route::Wda(w) => w.launch_app(&bid).await?,
            Route::Native => Box::pin(self.native_launch(g, &bid, None)).await?,
            Route::Hid | Route::Unavailable => return Err(wda_unavailable(g)),
        };
        let blocked = matches!(r, Launch::Blocked(_));
        let text = match r {
            Launch::Foreground => phone_use_l10n::trf!("已启动 {bid}", "Launched {bid}"),
            Launch::Blocked(text) => {
                phone_use_l10n::trf!(
                    "已启动 {bid},但{};{TAP_ALERT}",
                    "Launched {bid}, but {}; {TAP_ALERT_EN}",
                    blocking(&text)
                )
            }
            Launch::Slow => phone_use_l10n::trf!(
                "已启动 {bid},但 8 秒内没到前台(可能启动慢),先截图确认",
                "Launched {bid}, but it didn't come to the foreground within 8 s (maybe slow to start); check with a screenshot"
            ),
        };
        Ok((text, blocked))
    }

    pub(crate) async fn terminate_app(&self, g: &mut Inner, app: &str) -> crate::error::Result<String> {
        let bid = self.resolve_app(g, app).await?;
        self.prepare_app_action(g).await?;
        match self.route(g) {
            Route::Wda(w) => w.terminate_app(&bid).await?,
            Route::Native => {
                if !Box::pin(self.native_terminate(g, &bid)).await? {
                    return Ok(phone_use_l10n::trf!("{bid} 没在运行", "{bid} wasn't running"));
                }
            }
            Route::Hid | Route::Unavailable => return Err(wda_unavailable(g)),
        }
        Ok(phone_use_l10n::trf!("已结束 {bid}", "Terminated {bid}"))
    }

    pub(crate) async fn open_url(&self, g: &mut Inner, url: &str) -> crate::error::Result<(String, bool)> {
        self.prepare_app_action(g).await?;
        let (r, app) = match self.route(g) {
            Route::Wda(w) => w.open_url(url).await?,
            Route::Native => {
                // the app the link is for, launched with it
                let bid = Box::pin(self.native_app_for_url(g, url)).await?;
                let r = Box::pin(self.native_launch(g, &bid, Some(url))).await?;
                let app = match r {
                    Launch::Slow => Box::pin(self.native_foreground(g)).await.unwrap_or_default(),
                    _ => bid,
                };
                (r, app)
            }
            Route::Hid | Route::Unavailable => return Err(wda_unavailable(g)),
        };
        let blocked = matches!(r, Launch::Blocked(_));
        let text = match r {
            Launch::Foreground => phone_use_l10n::trf!("已打开 {url}(前台 {app})", "Opened {url} (foreground {app})"),
            Launch::Blocked(text) => {
                phone_use_l10n::trf!(
                    "已打开 {url},但{};{TAP_ALERT}",
                    "Opened {url}, but {}; {TAP_ALERT_EN}",
                    blocking(&text)
                )
            }
            Launch::Slow => phone_use_l10n::trf!(
                "已打开 {url},但 8 秒内没有 App 到前台(前台还是 {app}),先截图确认",
                "Opened {url}, but no app came to the foreground within 8 s (still {app}); check with a screenshot"
            ),
        };
        Ok((text, blocked))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tests::test_daemon;
    use tokio::time::Instant;

    #[tokio::test(start_paused = true)]
    async fn app_release_waits_only_for_the_last_touch_and_clears_the_hid_marker() {
        let (d, dir) = test_daemon("hid-app");
        let mut g = d.inner.lock().await;
        let marker = dir.join("camera");
        for elapsed in [Some(100), Some(350), Some(2500), None] {
            let now = Instant::now();
            g.ios.hid_used = elapsed.map(|ms| now.into_std() - Duration::from_millis(ms));
            std::fs::write(&marker, b"").unwrap();
            g.ios.hid_marker = Some(marker.clone());
            release_for_app(&mut g, true).await;
            if elapsed == Some(100) {
                assert!((250..=252).contains(&now.elapsed().as_millis()));
            } else {
                assert_eq!(now.elapsed(), Duration::ZERO);
            }
            assert!(!marker.exists());
            assert!(g.ios.hid_used.is_none());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_app_release_leaves_the_original_deadline_for_idle_cleanup() {
        let (d, dir) = test_daemon("hid-app-cancel");
        let mut g = d.inner.lock().await;
        let last = Instant::now().into_std();
        g.ios.hid_used = Some(last);
        let marker = dir.join("camera");
        std::fs::write(&marker, b"").unwrap();
        g.ios.hid_marker = Some(marker.clone());
        assert!(tokio::time::timeout(Duration::from_millis(50), release_for_app(&mut g, true)).await.is_err());
        assert!(marker.exists());
        assert_eq!(g.ios.hid_due(true, phone_use_ios::DEFAULT_HID_IDLE), Due::At(last + Duration::from_secs(2)));
        // A scope check after cancellation can still resolve a PID without touching the session.
        g.ios.dev.apps.insert(false, Vec::new());
        assert!(d.lookup_apps(&mut g, false).await.unwrap().is_empty());
        assert!(d.lookup_apps(&mut g, true).await.is_err());
        assert_eq!(g.ios.hid_used, Some(last));
        assert_eq!(g.ios.hid_marker.as_ref(), Some(&marker));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn app_release_skips_a_viewer_contact_or_closed_session() {
        let (d, dir) = test_daemon("hid-app-busy");
        let mut g = d.inner.lock().await;
        let now = Instant::now();
        for (open, viewers, finger) in [(true, 1, None), (true, 0, Some(Rotation::Portrait)), (false, 0, None)] {
            g.ios.hid_used = Some(now.into_std());
            g.ios.screen_viewers = viewers;
            g.ios.dev.touch_rotation = finger;
            release_for_app(&mut g, open).await;
            assert_eq!(g.ios.dev.touch_rotation, finger);
            assert_eq!(g.ios.hid_used, Some(now.into_std()));
            assert_eq!(now.elapsed(), Duration::ZERO);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
