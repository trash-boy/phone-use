//! Text routing uses positive pre-input connection evidence; it never retries an uncertain operation.
use super::*;
use phone_use_ios::wda_text::TextAttempt;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Backend {
    Wda,
    Native,
    Hid,
    Unavailable,
}
trait Routes {
    fn backend(&mut self) -> Backend;
    fn native_available(&self) -> bool;
    fn hid_available(&self) -> bool;
    fn unavailable(&self) -> Response;
    async fn wda(&mut self, text: &str, submit: bool, replace: bool) -> TextAttempt;
    async fn native(&mut self, text: &str, submit: bool, replace: bool) -> Response;
    async fn hid(&mut self, text: &str, submit: bool) -> Response;
}
async fn execute<H: Routes>(host: &mut H, text: &str, submit: bool, replace: bool) -> Response {
    let route = host.backend();
    if route == Backend::Wda {
        let attempt = host.wda(text, submit, replace).await;
        if !attempt.untouched_unavailable {
            return attempt.response;
        }
        if host.native_available() {
            return host.native(text, submit, replace).await;
        }
        // Blind HID cannot safely replace an unreadable field.
        if !replace && host.hid_available() {
            return host.hid(text, submit).await;
        }
        return attempt.response;
    }
    match route {
        Backend::Native => host.native(text, submit, replace).await,
        Backend::Hid if !replace => host.hid(text, submit).await,
        _ => host.unavailable(),
    }
}
impl Routes for Services<'_> {
    fn backend(&mut self) -> Backend {
        match self.scope.d.route(self.g) {
            Route::Wda(_) => Backend::Wda,
            Route::Native => Backend::Native,
            Route::Hid => Backend::Hid,
            Route::Unavailable => Backend::Unavailable,
        }
    }
    fn native_available(&self) -> bool {
        self.scope.d.native(self.g)
    }
    fn hid_available(&self) -> bool {
        super::super::hid_supported(self.g.info.as_ref())
    }
    fn unavailable(&self) -> Response {
        Response::error(super::super::wda_down(&self.g.state, self.g.info.as_ref()))
            .with_failure(Delivery::NotSent, FailureStage::Preflight)
    }
    async fn wda(&mut self, text: &str, submit: bool, replace: bool) -> TextAttempt {
        let attempt = Box::pin(phone_use_ios::wda_text::attempt(self, text, submit, replace)).await;
        if attempt.untouched_unavailable {
            self.scope.d.note_wda_unavailable(self.g);
        }
        attempt
    }
    async fn native(&mut self, text: &str, submit: bool, replace: bool) -> Response {
        Box::pin(self.scope.d.restore_deferred_paste(self.g, false)).await;
        if replace {
            Box::pin(phone_use_ios::text_execution::native_replace(self, text, submit)).await
        } else {
            Box::pin(phone_use_ios::text_execution::native(self, text, submit)).await
        }
    }
    async fn hid(&mut self, text: &str, submit: bool) -> Response {
        hid_input(self, text, submit).await
    }
}

/// HID connection, authorization and input are separate so connection failures remain NotSent.
trait HidText {
    async fn connect(&mut self) -> Result<(), Response>;
    async fn recheck(&mut self) -> Result<(), Response>;
    async fn ascii(&mut self, payload: &str) -> Result<(), Response>;
    async fn paste(&mut self, text: &str) -> Result<(), Response>;
}
async fn hid_input<H: HidText>(host: &mut H, text: &str, submit: bool) -> Response {
    if let Err(r) = host.connect().await {
        return r;
    }
    if let Err(r) = host.recheck().await {
        return r;
    }
    let payload = if submit { format!("{text}\n") } else { text.into() };
    let ascii = payload.chars().all(|c| phone_use_ios_device::hid::ascii_to_usage(c).is_some());
    let result = if ascii { host.ascii(&payload).await } else { host.paste(text).await };
    if let Err(r) = result {
        return r;
    }
    let note = if ascii {
        phone_use_l10n::tr!(
            "已通过 HID 输入，无法读回核对，请截图确认",
            "Typed via HID; readback unverified, inspect a screenshot"
        )
    } else {
        phone_use_l10n::tr!(
            "已按 Cmd-V（HID），无法读回核对。请截图，点来自 dtpasteboardd 的「允许粘贴」，再截图确认；剪贴板将在 45 秒后还原。未另按回车，粘贴后再操作",
            "Cmd-V sent via HID; readback unverified. Take a screenshot, tap Allow Paste from dtpasteboardd, then check again; the clipboard will be restored after 45 seconds. No separate Return was sent; continue after pasting"
        )
    };
    Response::text_with(
        note,
        Outcome { delivery: Some(Delivery::Sent), field_verified: Some(false), ..Default::default() },
    )
}
impl HidText for Services<'_> {
    async fn connect(&mut self) -> Result<(), Response> {
        Box::pin(self.scope.d.restore_deferred_paste(self.g, false)).await;
        self.scope
            .d
            .hid(self.g)
            .await
            .map(|_| ())
            .map_err(|e| crate::error::Error::action(Delivery::NotSent, FailureStage::Connect, e).response())
    }
    async fn recheck(&mut self) -> Result<(), Response> {
        self.scope
            .recheck(self.g)
            .await
            .map_err(|e| Response::error(e.to_string()).with_failure(Delivery::NotSent, FailureStage::Preflight))?;
        self.input.check().map_err(|e| e.response())
    }
    async fn ascii(&mut self, payload: &str) -> Result<(), Response> {
        let input = self.input.clone();
        let h = self.g.ios.tunnel.as_mut().and_then(|t| t.open_hid()).expect("prepared HID");
        let result = h
            .type_ascii_checked(payload, || {
                input
                    .before_send()
                    .map_err(|_| phone_use_ios_device::DeviceError::InvalidInput("Input cancelled".into()))
            })
            .await;
        self.g.ios.hid_used = Some(Instant::now());
        self.hid_receipt(result)
    }
    async fn paste(&mut self, text: &str) -> Result<(), Response> {
        // Keep the restore token before the first write, including partial stage/shortcut failures.
        let t = self.g.ios.tunnel.as_mut().expect("prepared HID tunnel");
        let mut pending = t.prepare_text_paste(text, Duration::from_secs(5)).await.map_err(|_| {
            Response::error("Clipboard unavailable or not restorable; no paste sent")
                .with_failure(Delivery::NotSent, FailureStage::Preflight)
        })?;
        HidText::recheck(self).await?;
        let input = self.input.clone();
        let t = self.g.ios.tunnel.as_mut().expect("prepared HID tunnel");
        let result = async {
            input.check().map_err(|_| phone_use_ios_device::DeviceError::InvalidInput("Input cancelled".into()))?;
            t.stage_text_paste(&mut pending, Duration::from_secs(10)).await?;
            t.open_hid()
                .expect("prepared HID")
                .text_key(true, Duration::from_secs(2), || {
                    input
                        .before_send()
                        .map_err(|_| phone_use_ios_device::DeviceError::InvalidInput("Input cancelled".into()))
                })
                .await
        }
        .await;
        self.g.ios.dev.pending_paste = Some((Instant::now(), pending));
        self.g.ios.hid_used = Some(Instant::now());
        if result.is_err() && !Box::pin(self.scope.d.restore_deferred_paste(self.g, false)).await {
            self.core.release_unknown = true;
            self.input.unknown();
        }
        self.hid_receipt(result)
    }
}
impl Services<'_> {
    fn hid_receipt(&mut self, result: phone_use_ios_device::Result<()>) -> Result<(), Response> {
        match result {
            Ok(()) => {
                self.input.sent();
                Ok(())
            }
            Err(_) => {
                let delivery = self.input.delivery();
                if delivery != Delivery::NotSent {
                    self.input.unknown();
                    self.core.release_unknown = true;
                }
                Err(Response::error("HID text input failed; inspect the screen before continuing").with_failure(
                    delivery,
                    if delivery == Delivery::NotSent { FailureStage::Preflight } else { FailureStage::Send },
                ))
            }
        }
    }
    pub(super) async fn text(&mut self, text: &str, submit: bool, replace: bool) -> Response {
        execute(self, text, submit, replace).await
    }
}
impl Daemon {
    /// Delayed restoration leaves the user's paste prompt available; never overwrite another copy operation.
    pub(crate) async fn restore_deferred_paste(&self, g: &mut Inner, due_only: bool) -> bool {
        if due_only && g.ios.dev.pending_paste.as_ref().is_none_or(|(at, _)| at.elapsed() < Duration::from_secs(45)) {
            return true;
        }
        let Some((_, pending)) = g.ios.dev.pending_paste.take() else {
            return true;
        };
        if g.ios.tunnel.is_none()
            && let Some(device) = g.ios.device.clone()
        {
            let _ = self.ensure_tunnel(g, &device).await;
        }
        if let Some(t) = g.ios.tunnel.as_mut() {
            let result = Box::pin(t.restore_text_paste(pending)).await;
            if matches!(result, phone_use_ios_device::ClipboardRestore::Failed(_)) {
                tracing::warn!("Deferred text clipboard restore unavailable");
                return false;
            }
            return true;
        }
        tracing::warn!("Deferred text clipboard restore has no connection");
        false
    }
}
#[cfg(test)]
mod tests;
