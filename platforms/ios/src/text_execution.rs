//! Shared iOS text mechanisms; focus/readback/submit policy lives in execution-core.
use crate::{IosExecutor, abort::InputContext, execution::Host};
use phone_use_execution::{
    context::{ExecutionContext, ExecutionError, LocalFuture, RuntimeClock},
    model::SensitiveValue,
    text::{self, ClearKey, TextBackend, TextField, Unavailable, Verification},
};
use phone_use_protocol::{Delivery, Outcome, Response};
use std::time::Duration;

pub(crate) fn unreadable(_: impl std::fmt::Display) -> ExecutionError {
    ExecutionError::Backend("Text I/O unavailable".into())
}
pub(crate) async fn execute<B: TextBackend>(
    backend: &mut B,
    input: InputContext,
    text: &str,
    submit: bool,
) -> Response {
    execute_policy(backend, input, text, submit, false).await
}
pub(crate) async fn execute_policy<B: TextBackend>(
    backend: &mut B,
    input: InputContext,
    text: &str,
    submit: bool,
    replace: bool,
) -> Response {
    let clock = RuntimeClock::default();
    let cx = ExecutionContext::new(&clock, input.core_cancel(), Duration::from_secs(8));
    let r = text::type_with_policy(backend, text, submit, replace, true, &cx).await;
    if let Some(code) = r.failure {
        static OPERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = format!("{:016x}", OPERATION.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
        let trace = phone_use_protocol::TraceContext {
            operation_id: id.clone(),
            trace_id: id.clone(),
            span_id: id,
            ..Default::default()
        };
        let mut error = phone_use_protocol::ExecutionError::new(code, r.delivery, r.stage, trace);
        error.side_effect_delivery = r.side_effect_delivery;
        error.reason = Some(
            match r.verification {
                Verification::Verified => "verified",
                Verification::Mismatch => "mismatch",
                Verification::Unavailable(Unavailable::Secure) => "secure",
                Verification::Unavailable(Unavailable::Unreadable) => "unreadable",
                Verification::Unavailable(Unavailable::Incomplete) => "incomplete",
                Verification::Unavailable(Unavailable::Ambiguous) => "ambiguous",
                Verification::Unavailable(Unavailable::FocusChanged) => "focus_changed",
            }
            .into(),
        );
        if backend.clipboard_not_restorable() {
            error.reason = Some("clipboard_not_restorable".into());
        }
        let message = if backend.clipboard_not_restorable() {
            phone_use_l10n::tr!(
                "手机剪贴板含有无法原样还原的富媒体内容，未粘贴文字；请在手机上处理剪贴板后再操作",
                "The phone clipboard contains rich media that cannot be restored; no text was pasted. Resolve the clipboard on the phone before continuing"
            )
        } else if code == phone_use_protocol::ErrorCode::FieldUnreadable
            && r.delivery == Delivery::NotSent
            && r.stage == phone_use_protocol::FailureStage::Preflight
        {
            phone_use_l10n::tr!(
                "没有键盘或无法确认手机字段焦点，未输入文字",
                "No keyboard or usable phone field focus; no text was typed"
            )
        } else {
            phone_use_l10n::tr!(
                "输入未完成核验或提交；未重发文字，请观察屏幕后再操作",
                "Text verification or submission did not complete; text was not retried. Inspect the screen before continuing"
            )
        };
        return Response::Error {
            message: message.into(),
            retry_as_gesture: false,
            failure: Some(phone_use_protocol::ActionFailure { delivery: r.delivery, stage: r.stage }),
            error: Some(Box::new(error)),
        };
    }
    let n = text.chars().count();
    let note = if r.verification == Verification::Verified {
        ""
    } else {
        phone_use_l10n::tr!(
            "（无法核对输入框内容，请查看屏幕确认）",
            " (field contents could not be verified; inspect the screen)"
        )
    };
    Response::text_with(
        phone_use_l10n::trf!(
            "已输入 {n} 个字符{note}{}",
            "Typed {n} characters{note}{}",
            if r.submitted { phone_use_l10n::tr!(",并按了回车", " and pressed Return") } else { "" }
        ),
        Outcome {
            side_effect_delivery: r.side_effect_delivery,
            field_verified: Some(r.verification == Verification::Verified),
            delivery: Some(r.delivery),
            ..Default::default()
        },
    )
}

/// Project the unique readable AX focus without inferring missing values.
pub fn native_field(
    screen: &phone_use_ios_device::ax::AxScreen,
    tree: &phone_use_ui::Tree,
    epoch: u64,
) -> Option<TextField> {
    let mut fields = screen.app.iter().filter(|f| {
        f.focused
            && f.enabled
            && f.visible
            && matches!(phone_use_ios_ax::node::kind(f), "TextField" | "TextView" | "SearchField" | "SecureTextField")
    });
    let field = fields.next();
    let unique = fields.next().is_none();
    field.filter(|_| unique).and_then(|f| {
        let object = f.object?;
        let reason = if phone_use_ios_ax::node::kind(f) == "SecureTextField" {
            Some(Unavailable::Secure)
        } else if !screen.app_complete || !screen.overlays_complete {
            Some(Unavailable::Incomplete)
        } else if !f.value_readable || screen.springboard_front || tree.alert().is_some() {
            Some(Unavailable::Unreadable)
        } else {
            None
        };
        Some(TextField {
            secure: phone_use_execution::model::Knowledge::Known(phone_use_ios_ax::node::kind(f) == "SecureTextField"),
            identity: format!("{object:?}"),
            context: format!("{}:{}:{:?}", epoch, screen.app_pid, tree.screen),
            value: reason.is_none().then(|| SensitiveValue::new(crate::text::shown_text(f).into())),
            unavailable: reason.unwrap_or(Unavailable::Unreadable),
        })
    })
}

/// Native mechanisms supplied by each host; policy and clipboard/key cleanup remain shared.
/// Preparation may connect services; `open_text_tunnel` never reconnects during cleanup or field guards.
pub trait NativeHost: Host {
    fn text_unlock<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>>;
    fn text_tunnel<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>>;
    fn open_text_tunnel(&mut self) -> Option<&mut phone_use_ios_device::Tunnel>;
    fn text_tree<'a>(
        &'a mut self,
        screen: &'a phone_use_ios_device::ax::AxScreen,
    ) -> LocalFuture<'a, Result<phone_use_ui::Tree, ExecutionError>>;
    fn text_hid<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>>;
    fn text_rotation<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<phone_use_ios_device::Rotation, ExecutionError>>;
    fn text_hid_used(&mut self);
    fn text_readback(&mut self, tree: phone_use_ui::Tree) {
        self.state().text_readback = Some((phone_use_runtime::Instant::now(), tree));
    }
}
pub async fn native<H: NativeHost>(host: &mut H, text: &str, submit: bool) -> Response {
    let input = host.input().clone();
    execute(
        &mut NativeText {
            host,
            pending: None,
            before: None,
            clipboard_not_restorable: false,
            paste: None,
            field: None,
        },
        input,
        text,
        submit,
    )
    .await
}
pub async fn native_replace<H: NativeHost>(host: &mut H, text: &str, submit: bool) -> Response {
    let input = host.input().clone();
    execute_policy(
        &mut NativeText {
            host,
            pending: None,
            before: None,
            clipboard_not_restorable: false,
            paste: None,
            field: None,
        },
        input,
        text,
        submit,
        true,
    )
    .await
}
enum NativeKey {
    Paste,
    Return,
    Clear(ClearKey),
}
struct NativeText<'a, H: NativeHost> {
    host: &'a mut H,
    pending: Option<phone_use_ios_device::PendingRestore>,
    before: Option<phone_use_ios_device::ax::AxScreen>,
    clipboard_not_restorable: bool,
    paste: Option<crate::text::PasteReadback>,
    field: Option<TextField>,
}
impl<H: NativeHost> NativeText<'_, H> {
    async fn check_focus(&mut self, cx: &ExecutionContext<'_>) -> Result<(), ExecutionError> {
        let before = self.before.as_ref().ok_or(ExecutionError::ContextChanged)?;
        let field = before
            .app
            .iter()
            .find(|f| {
                f.focused
                    && f.enabled
                    && f.visible
                    && matches!(
                        phone_use_ios_ax::node::kind(f),
                        "TextField" | "TextView" | "SearchField" | "SecureTextField"
                    )
            })
            .and_then(|f| f.object)
            .ok_or(ExecutionError::ContextChanged)?;
        let t = self.host.open_text_tunnel().filter(|t| t.ax_open()).ok_or(ExecutionError::ContextChanged)?;
        let result = cx
            .run(async {
                let ax = t.ax().await.map_err(unreadable)?;
                let app = ax.frontmost_app().await.map_err(unreadable)?;
                if app.pid != before.app_pid {
                    return Err(ExecutionError::ContextChanged);
                }
                let attrs = ax.attributes(field).await.map_err(unreadable)?;
                if attrs.int_key(phone_use_ios_ax::tree::attr::FOCUSED).and_then(phone_use_ios_ax::Obj::as_bool)
                    != Some(true)
                {
                    return Err(ExecutionError::ContextChanged);
                }
                Ok(())
            })
            .await;
        if result.is_err() {
            t.discard_ax();
        }
        result
    }
    async fn key(&mut self, key: NativeKey, cx: &ExecutionContext<'_>) -> Result<Delivery, ExecutionError> {
        cx.checkpoint()?;
        self.check_focus(cx).await?;
        self.host.recheck(cx).await?;
        let input = self.host.input().clone();
        let hid =
            self.host.open_text_tunnel().and_then(|t| t.open_hid()).ok_or_else(|| unreadable("HID unavailable"))?;
        input.before_send().map_err(unreadable)?;
        // Never race this future against cancellation: it explicitly awaits both key releases.
        let check = || {
            cx.checkpoint()
                .map_err(|_| phone_use_ios_device::DeviceError::PasteNotSent("Text input stopped".into()))?;
            input.check().map_err(|_| phone_use_ios_device::DeviceError::PasteNotSent("Text input stopped".into()))
        };
        let result = match key {
            NativeKey::Paste => hid.text_key(true, cx.remaining(), check).await,
            NativeKey::Return => hid.text_key(false, cx.remaining(), check).await,
            NativeKey::Clear(key) => {
                hid.text_clear_key(matches!(key, ClearKey::SelectAll), cx.remaining(), check).await
            }
        };
        self.host.text_hid_used();
        if result.is_err() {
            input.unknown();
            self.host.state().release_unknown = true;
            return Ok(Delivery::Unknown);
        }
        input.sent();
        Ok(Delivery::Sent)
    }
    async fn paste_prompt(&mut self, cx: &ExecutionContext<'_>) -> Result<(), ExecutionError> {
        // Prompt inspection is mechanism work, not field verification. Never restart AX or rebind a field.
        let before = self.before.as_ref().ok_or_else(|| unreadable("No focus snapshot"))?;
        let start = cx.now();
        let mut shown = None;
        loop {
            cx.checkpoint()?;
            let t = self.host.open_text_tunnel().ok_or_else(|| unreadable("Tunnel closed"))?;
            let mut overlay = before.clone();
            let result = cx
                .run(async {
                    let (elements, cutoff) = t.ax_overlays_report(before.app_pid).await;
                    if cutoff.is_some() {
                        return Err(unreadable("Incomplete overlays"));
                    }
                    overlay.overlays = elements;
                    overlay.overlays_complete = true;
                    Ok(())
                })
                .await;
            if result.is_err() {
                t.discard_ax();
            }
            result?;
            let tree = cx.run(async { self.host.text_tree(&overlay).await.map_err(unreadable) }).await?;
            if let Some((x, y)) = crate::text::paste_allow(&tree) {
                let since = shown.get_or_insert_with(|| cx.now());
                if cx.now().saturating_sub(*since) < Duration::from_millis(800) {
                    cx.sleep(Duration::from_millis(150)).await?;
                    continue;
                }
                let rotation = cx.run(async { self.host.text_rotation(cx).await.map_err(unreadable) }).await?;
                self.host.recheck(cx).await?;
                cx.checkpoint()?;
                let input = self.host.input().clone();
                let h =
                    self.host.open_text_tunnel().and_then(|t| t.open_hid()).ok_or_else(|| unreadable("HID closed"))?;
                h.rotation = rotation;
                input.before_send().map_err(unreadable)?;
                let down = phone_use_runtime::time::timeout(
                    cx.remaining().min(Duration::from_millis(200)),
                    h.touch(true, x, y),
                )
                .await;
                let sent = matches!(down, Ok(Ok(())));
                if sent {
                    input.sent();
                } else {
                    input.unknown();
                }
                let pause = if sent {
                    cx.sleep(Duration::from_millis(80)).await
                } else {
                    Err(unreadable("Prompt tap unknown"))
                };
                // Keep the clipboard tunnel and explicitly await the old contact's release, including on cancel.
                let up = phone_use_runtime::time::timeout(Duration::from_millis(500), h.touch(false, x, y)).await;
                if !matches!(up, Ok(Ok(()))) {
                    self.host.state().release_unknown = true;
                    input.unknown();
                    return Err(unreadable("Prompt contact release unknown"));
                }
                pause?;
                if let Some(paste) = &mut self.paste {
                    paste.answered = Some(cx.now());
                }
                cx.sleep(Duration::from_millis(300)).await?;
                return Ok(());
            }
            if cx.now().saturating_sub(start) >= Duration::from_millis(2500) {
                return Ok(());
            }
            cx.sleep(Duration::from_millis(150)).await?;
        }
    }
}
impl<H: NativeHost> TextBackend for NativeText<'_, H> {
    fn verification(&self, before: &TextField, after: Option<&TextField>, input: &str, replace: bool) -> Verification {
        crate::text::paste_verification(self.paste, before, after, input, replace)
    }
    fn clipboard_not_restorable(&self) -> bool {
        self.clipboard_not_restorable
    }
    fn begin_input(&mut self) {
        self.host.input().not_sent();
    }
    fn clear_key<'a>(
        &'a mut self,
        key: ClearKey,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            self.host.text_hid(cx).await?;
            self.host.recheck(cx).await?;
            self.host.state().text_readback = None;
            self.key(NativeKey::Clear(key), cx).await
        })
    }
    fn literal_controls(&self) -> bool {
        true
    }
    fn input_delivery(&self) -> Delivery {
        self.host.input().delivery()
    }
    fn focus<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Option<TextField>, ExecutionError>> {
        Box::pin(async move {
            self.host.recheck(cx).await?;
            // A daemon unlock is a state machine with its own cleanup. Never drop it on cancellation.
            self.host.text_unlock(cx).await?;
            self.host.recheck(cx).await?;
            let prior = self.field.clone();
            let read_cx = cx.child(self.paste.map_or(cx.remaining(), |p| p.remaining(cx.now())));
            let result = read_cx
                .run(async {
                    self.host.text_tunnel(cx).await?;
                    self.host.recheck(cx).await?;
                    let t = self.host.open_text_tunnel().ok_or_else(|| unreadable("Tunnel closed"))?;
                    let screen =
                        t.ax_screen(read_cx.remaining().min(crate::device::AX_WAIT), true).await.map_err(unreadable)?;
                    let tree = self.host.text_tree(&screen).await?;
                    self.host.recheck(cx).await?;
                    let result = native_field(&screen, &tree, self.host.state().text_epoch());
                    self.host.text_readback(tree);
                    self.before = Some(screen);
                    Ok(result)
                })
                .await;
            if result.is_err()
                && let Some(t) = self.host.open_text_tunnel()
            {
                t.discard_ax();
            }
            let result = match result {
                Err(ExecutionError::BudgetExhausted | ExecutionError::Backend(_)) if self.paste.is_some() => {
                    Ok(prior.clone().map(|mut field| {
                        field.value = None;
                        field.unavailable = Unavailable::Unreadable;
                        field
                    }))
                }
                result => result,
            };
            if let Ok(field) = &result {
                if let Some(paste) = &self.paste {
                    paste.wait_if_uncertain(prior.as_ref(), field.as_ref(), cx).await?;
                }
                self.host.recheck(cx).await?;
                self.field = field.clone();
            }
            result
        })
    }
    fn insert<'a>(
        &'a mut self,
        text: &'a str,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            self.host.state().text_readback = None;
            self.host.text_hid(cx).await?;
            self.host.recheck(cx).await?;
            cx.checkpoint()?;
            // Do not drop transaction I/O: the restore token must remain owned across partial writes.
            self.pending = Some(
                self.host
                    .open_text_tunnel()
                    .ok_or_else(|| unreadable("Tunnel closed"))?
                    .prepare_text_paste(text, cx.remaining())
                    .await
                    .map_err(|e| {
                        self.clipboard_not_restorable =
                            matches!(e, phone_use_ios_device::DeviceError::PasteboardNotRestorable);
                        unreadable(e)
                    })?,
            );
            self.host.recheck(cx).await?;
            cx.checkpoint()?;
            self.host
                .open_text_tunnel()
                .ok_or_else(|| unreadable("Tunnel closed"))?
                .stage_text_paste(self.pending.as_mut().unwrap(), cx.remaining())
                .await
                .map_err(unreadable)?;
            cx.checkpoint()?;
            let delivery = self.key(NativeKey::Paste, cx).await?;
            if delivery == Delivery::Sent {
                self.paste = Some(crate::text::PasteReadback { started: cx.now(), answered: None });
                self.paste_prompt(cx).await?;
            }
            Ok(delivery)
        })
    }
    fn cleanup(&mut self) -> LocalFuture<'_, Result<(), ExecutionError>> {
        Box::pin(async move {
            if let Some(pending) = self.pending.take() {
                let restored = if let Some(t) = self.host.open_text_tunnel() {
                    !matches!(t.restore_text_paste(pending).await, phone_use_ios_device::ClipboardRestore::Failed(_))
                } else {
                    false
                };
                if !restored {
                    self.host.state().release_unknown = true;
                    self.host.input().unknown();
                    return Err(unreadable("Clipboard restore unknown"));
                }
            }
            Ok(())
        })
    }
    fn submit<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            self.host.text_hid(cx).await?;
            self.host.recheck(cx).await?;
            self.host.state().text_readback = None;
            self.key(NativeKey::Return, cx).await
        })
    }
}

impl NativeHost for IosExecutor {
    fn text_unlock<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move { cx.run(async { self.ensure_unlocked().await.map_err(unreadable) }).await })
    }
    fn text_tunnel<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move { cx.run(async { self.tunnel().await.map(|_| ()).map_err(unreadable) }).await })
    }
    fn open_text_tunnel(&mut self) -> Option<&mut phone_use_ios_device::Tunnel> {
        self.tunnel.as_mut()
    }
    fn text_tree<'a>(
        &'a mut self,
        screen: &'a phone_use_ios_device::ax::AxScreen,
    ) -> LocalFuture<'a, Result<phone_use_ui::Tree, ExecutionError>> {
        Box::pin(async move { self.snapshot_tree(screen).await.map_err(unreadable) })
    }
    fn text_hid<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move { cx.run(async { self.hid().await.map(|_| ()).map_err(unreadable) }).await })
    }
    fn text_rotation<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<phone_use_ios_device::Rotation, ExecutionError>> {
        Box::pin(async move { cx.run(async { self.touch_rotation().await.map_err(unreadable) }).await })
    }
    fn text_hid_used(&mut self) {
        self.hid_used = Some(phone_use_runtime::Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    include!("../tests/fixtures/m3-native-text.rs");
    #[test]
    fn native_focus_keeps_secure_missing_and_truncated_values_unreadable() {
        let mut screen = text_screen();
        let tree = phone_use_ui::Tree::default();
        assert_eq!(native_field(&screen, &tree, 1).unwrap().value.unwrap().expose(), "canary");
        screen.app[0].value_readable = false;
        assert!(native_field(&screen, &tree, 1).unwrap().value.is_none());
        screen.app[0].value_readable = true;
        screen.app_complete = false;
        assert_eq!(native_field(&screen, &tree, 1).unwrap().unavailable, Unavailable::Incomplete);
        screen.app_complete = true;
        screen.app[0].xc_type = 50;
        assert_eq!(phone_use_ios_ax::node::kind(&screen.app[0]), "SecureTextField");
        assert_eq!(native_field(&screen, &tree, 1).unwrap().unavailable, Unavailable::Secure);
        screen.app.push(screen.app[0].clone());
        assert!(native_field(&screen, &tree, 1).is_none(), "duplicate focus cannot bind a field");
    }

    include!("text_regression_tests.rs");
}
