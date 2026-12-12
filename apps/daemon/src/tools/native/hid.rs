//! Native HID gestures and Home.
use super::super::*;
const HOME_ANIMATION: Duration = Duration::from_millis(600);
impl Daemon {
    pub(crate) async fn native_home(&self, g: &mut Inner, watched: bool) -> crate::error::Result<(String, bool)> {
        if !watched && let (_, Some(text)) = self.native_alert(g).await? {
            return Ok((
                phone_use_l10n::trf!(
                    "{},按 Home 不会生效,没有按;{TAP_ALERT}",
                    "{}, pressing Home would have no effect, not pressed; {TAP_ALERT_EN}",
                    blocking(&text)
                ),
                true,
            ));
        }
        // the HID session opened first, the wait below counted from the press: opening it (the screen stream, about
        // 0.6 s after the daemon left it idle) used up the whole wait, and an app launched right after a Home on the
        // home screen was sent back there (7 times in 8; 0 in 8 with the session already open)
        self.hid(g).await?;
        let pressed = Instant::now();
        self.hid_do(g, |h| Box::pin(h.press(Button::Home))).await?;
        if self.native_reached_home(g).await {
            // already on the home screen (Home closed a menu, a folder): what it closes is still animating, and an
            // app launched meanwhile was sent back to the home screen once it ended (3 times in 3)
            if let Some(left) = HOME_ANIMATION.checked_sub(pressed.elapsed()) {
                tokio::time::sleep(left).await;
            }
            return Ok((phone_use_l10n::tr!("已按 home", "Pressed home").into(), false));
        }
        // the rotation first: it refreshes the one `screen` turns the size by
        let rot = self.hid_touch_rotation(g).await?;
        let s = self.screen(g).await?;
        let (from, to) = ((s.width / 2.0, s.height - 2.0), (s.width / 2.0, s.height * 0.55));
        self.hid_do(g, move |h| {
            Box::pin(async move {
                h.rotation = rot;
                h.drag(from, to, 0.25).await
            })
        })
        .await?;
        if self.native_reached_home(g).await {
            let text = phone_use_l10n::tr!(
                "已按 home(Home 键没反应,改为从屏幕底部上滑)",
                "Pressed home (the key did nothing, swiped up from the bottom edge instead)"
            );
            return Ok((text.into(), false));
        }
        if let (_, Some(text)) = self.native_alert(g).await? {
            return Ok((
                phone_use_l10n::trf!(
                    "{},按 Home 没有生效,先点弹窗上的按钮",
                    "{}, pressing Home had no effect; first tap a button on the alert",
                    blocking(&text)
                ),
                true,
            ));
        }
        let app = self.native_foreground(g).await.unwrap_or_default();
        let text = phone_use_l10n::trf!(
            "已按 home,但前台还是 {app},先截图看看",
            "Pressed home, but the foreground is still {app}; take a screenshot"
        );
        Ok((text, false))
    }
    async fn native_reached_home(&self, g: &mut Inner) -> bool {
        let deadline = Instant::now() + HOME_SETTLE;
        loop {
            if self.native_foreground(g).await.is_ok_and(|b| b == SPRINGBOARD) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }
    pub(crate) async fn native_tap(&self, g: &mut Inner, x: f64, y: f64) -> crate::error::Result<()> {
        let rot = self.hid_touch_rotation(g).await.map_err(Error::preflight)?;
        self.hid_do(g, move |h| {
            Box::pin(async move {
                h.rotation = rot;
                h.tap(x, y).await
            })
        })
        .await
    }
    pub(crate) async fn native_long_press(
        &self,
        g: &mut Inner,
        x: f64,
        y: f64,
        seconds: f64,
    ) -> crate::error::Result<()> {
        let rot = self.hid_touch_rotation(g).await.map_err(Error::preflight)?;
        self.hid_do(g, move |h| {
            Box::pin(async move {
                h.rotation = rot;
                h.long_press(x, y, seconds).await
            })
        })
        .await
    }
}
