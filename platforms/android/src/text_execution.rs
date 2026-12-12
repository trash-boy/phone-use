//! Android text mechanisms shared by native and WASM; policy belongs to execution-core.
use super::*;
use phone_use_execution::{
    context::{DeliveryTracker, ExecutionContext, ExecutionError, LocalFuture, RuntimeClock},
    model::SensitiveValue,
    text::{self as policy, ClearKey, TextBackend, TextField, Unavailable, Verification},
};

fn unreadable() -> ExecutionError {
    ExecutionError::Backend("Android text I/O unavailable".into())
}
struct Backend<'a, S, I> {
    executor: &'a mut AndroidExecutor<S, I>,
    delivery: DeliveryTracker,
    binding: Option<(String, String)>,
    missing_keyboard: bool,
}
impl<S: Shell, I: Images> Backend<'_, S, I> {
    async fn window(&self, cx: &ExecutionContext<'_>) -> std::result::Result<String, ExecutionError> {
        let out = self.executor.core_read("dumpsys window | grep -E 'mCurrentFocus'", DISPLAY, cx).await?;
        let line = out
            .lines()
            .map(str::trim)
            .find(|s| s.starts_with("mCurrentFocus=Window{"))
            .filter(|s| text::foreground_package(s).is_some())
            .ok_or_else(unreadable)?;
        Ok(line.to_owned())
    }
    async fn guard(&self, cx: &ExecutionContext<'_>) -> std::result::Result<(), ExecutionError> {
        cx.checkpoint()?;
        let (_, window) = self.binding.as_ref().ok_or(ExecutionError::ContextChanged)?;
        if self.window(cx).await? != *window {
            return Err(ExecutionError::ContextChanged);
        }
        cx.checkpoint()
    }
    async fn command(
        &mut self,
        command: &str,
        cx: &ExecutionContext<'_>,
    ) -> std::result::Result<Delivery, ExecutionError> {
        self.guard(cx).await?;
        // Atomic Android CLI input: await its bounded reply, never race business cancellation against input.
        let out = self.executor.exec_text(&format!("{command} 2>&1"), SHELL.min(cx.remaining())).await;
        match out {
            Ok(out) if !text::reports_error(&out) && !out.contains("Unknown") => {
                self.delivery.record(Delivery::Sent);
                Ok(Delivery::Sent)
            }
            Err(e) if matches!(e.downcast_ref::<ExecutionError>(), Some(ExecutionError::BeforeSend(_))) => {
                Err(ExecutionError::BeforeSend(Box::new(unreadable())))
            }
            _ => {
                self.delivery.record(Delivery::Unknown);
                Err(unreadable())
            }
        }
    }
    async fn key(&mut self, key: u32, cx: &ExecutionContext<'_>) -> std::result::Result<Delivery, ExecutionError> {
        self.guard(cx).await?;
        phone_use_execution::control::input_boundary().map_err(|_| ExecutionError::ContextChanged)?;
        match self.executor.shell.key_for_text(key, cx.remaining()).await {
            Ok(true) => {
                self.delivery.record(Delivery::Sent);
                Ok(Delivery::Sent)
            }
            Ok(false) => self.command(&format!("input keyevent {key}"), cx).await,
            Err(e) if matches!(e.downcast_ref::<ExecutionError>(), Some(ExecutionError::BeforeSend(_))) => {
                Err(ExecutionError::BeforeSend(Box::new(unreadable())))
            }
            Err(_) => {
                self.delivery.record(Delivery::Unknown);
                Err(unreadable())
            }
        }
    }
}
impl<S: Shell, I: Images> TextBackend for Backend<'_, S, I> {
    fn preflight<'a>(
        &'a mut self,
        value: &'a str,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<(), ExecutionError>> {
        Box::pin(async move {
            if !plain(value) && self.executor.shell.text_paste_available() == Some(false) {
                let ime = self.executor.core_read("settings get secure default_input_method", SHELL, cx).await?;
                if ime.trim() != ADB_KEYBOARD {
                    self.missing_keyboard = true;
                    return Err(unreadable());
                }
            }
            Ok(())
        })
    }
    fn begin_input(&mut self) {
        self.delivery = DeliveryTracker::default();
    }
    fn input_delivery(&self) -> Delivery {
        self.delivery.finish()
    }
    fn focus<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Option<TextField>, ExecutionError>> {
        Box::pin(async move {
            let window = self.window(cx).await?;
            // Plain dump is intentionally used: no failed multi-window probe adds an unaccounted R.
            // Bind it to the full focused Window token and foreground on both sides of the dump.
            let path = UI_DUMP;
            let xml = self
                .executor
                .core_read(
                    &format!("uiautomator dump --compressed {path} >/dev/null 2>&1 && cat {path}; rm -f {path}"),
                    LAYOUT,
                    cx,
                )
                .await?;
            if self.window(cx).await? != window {
                return Err(ExecutionError::ContextChanged);
            }
            let Some(node) = text::focused_node(&xml) else {
                return Ok(None);
            };
            let package = text::foreground_package(&window).ok_or_else(unreadable)?;
            let identity = format!(
                "{:?}",
                (
                    &node.window,
                    &node.id,
                    // MIUI switches between its EditText subclass and the base class when cleared.
                    if node.editable() { "EditText" } else { node.raw_type.as_str() },
                    &node.package,
                    if node.id.is_empty() { Some((node.x, node.y, node.right, node.bottom)) } else { None }
                )
            );
            let geometry =
                xml.split_once("<hierarchy").and_then(|(_, s)| s.split_once('>')).map(|(s, _)| s).unwrap_or_default();
            let screen = text::ui_nodes(&xml).and_then(|(_, screen)| screen);
            let context = format!("{}:{window}:{geometry}:{screen:?}", self.executor.core_epoch);
            let unavailable = if node.password == Some(true) {
                Unavailable::Secure
            } else if !node.text_complete || !node.identity_complete {
                Unavailable::Incomplete
            } else {
                Unavailable::Unreadable
            };
            let readable =
                node.password == Some(false) && node.text_complete && node.identity_complete && node.package == package;
            self.binding = Some((identity.clone(), window));
            self.executor.core_text_snapshot = Some((phone_use_runtime::Instant::now(), xml));
            Ok(Some(TextField {
                secure: node.password.map_or(
                    phone_use_execution::model::Knowledge::Unknown,
                    phone_use_execution::model::Knowledge::Known,
                ),
                identity,
                context,
                value: readable.then(|| SensitiveValue::new(node.text)),
                unavailable,
            }))
        })
    }
    fn clear_key<'a>(
        &'a mut self,
        key: ClearKey,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            match key {
                ClearKey::SelectAll => self.command("input keycombination 113 29", cx).await,
                ClearKey::Delete => self.key(KEY_DEL, cx).await,
            }
        })
    }
    fn insert<'a>(
        &'a mut self,
        value: &'a str,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            self.guard(cx).await?;
            self.executor.core_text_snapshot = None;
            phone_use_execution::control::input_boundary().map_err(|_| ExecutionError::ContextChanged)?;
            match self.executor.shell.paste_for_text(value, cx.remaining()).await {
                Ok(true) => {
                    self.delivery.record(Delivery::Sent);
                    return Ok(Delivery::Sent);
                }
                Ok(false) => {} // Explicitly NotSent: only this case permits another mechanism.
                Err(e) if matches!(e.downcast_ref::<ExecutionError>(), Some(ExecutionError::BeforeSend(_))) => {
                    return Err(ExecutionError::BeforeSend(Box::new(unreadable())));
                }
                Err(_) => {
                    self.delivery.record(Delivery::Unknown);
                    return Err(unreadable());
                }
            }
            if plain(value) {
                for command in input_text_commands(value) {
                    self.command(&command, cx).await?;
                }
            } else {
                let ime = self.executor.core_read("settings get secure default_input_method", SHELL, cx).await?;
                if ime.trim() != ADB_KEYBOARD {
                    self.missing_keyboard = true;
                    return Err(unreadable());
                }
                self.command(&format!("am broadcast -a ADB_INPUT_B64 --es msg {}", quote(&b64(value.as_bytes()))), cx)
                    .await?;
            }
            Ok(self.delivery.finish())
        })
    }
    fn cleanup(&mut self) -> LocalFuture<'_, std::result::Result<(), ExecutionError>> {
        // Shell key/paste are atomic and must await their receipt; browser key() awaits Up even after abort.
        Box::pin(async { Ok(()) })
    }
    fn submit<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, std::result::Result<Delivery, ExecutionError>> {
        Box::pin(async move {
            self.executor.core_text_snapshot = None;
            self.key(KEY_ENTER, cx).await
        })
    }
}
impl<S: Shell, I: Images> AndroidExecutor<S, I> {
    pub(super) async fn text_core(&mut self, value: &str, replace: bool, submit: bool) -> Response {
        let clock = RuntimeClock::default();
        let cx = ExecutionContext::new(&clock, self.core_cancel.clone(), Duration::from_secs(20));
        let mut backend =
            Backend { executor: self, delivery: DeliveryTracker::default(), binding: None, missing_keyboard: false };
        let report = policy::type_with_policy(&mut backend, value, submit, replace, submit || replace, &cx).await;
        if report.delivery == Delivery::Unknown || report.side_effect_delivery == Some(Delivery::Unknown) {
            backend.executor.core_input_unknown = true;
        }
        if report.failure.is_some() || !matches!(report.verification, Verification::Verified) {
            backend.executor.core_text_snapshot = None;
        }
        if let Some(code) = report.failure {
            let trace = backend.executor.core_trace.take().map(|t| *t).unwrap_or_else(|| {
                let id = format!("android-text-{}", core::next_device_epoch());
                phone_use_protocol::TraceContext {
                    operation_id: id.clone(),
                    trace_id: id.clone(),
                    span_id: id,
                    ..Default::default()
                }
            });
            let mut error = phone_use_protocol::ExecutionError::new(code, report.delivery, report.stage, trace);
            error.side_effect_delivery = report.side_effect_delivery;
            error.reason = Some(
                match report.verification {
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
            let message = if backend.missing_keyboard {
                phone_use_l10n::tr!(
                    "安卓上输入中文等非 ASCII 文字需要 ADBKeyBoard 输入法（github.com/senzhk/ADBKeyBoard）：安装后在手机上把它设为当前键盘",
                    "Typing text beyond ASCII (Chinese, emoji) on Android needs the ADBKeyBoard input method (github.com/senzhk/ADBKeyBoard): install it and make it the current keyboard"
                )
            } else {
                phone_use_l10n::tr!(
                    "输入未完成核验或提交，请观察屏幕后再操作",
                    "Text verification or submission did not complete; inspect the screen before continuing"
                )
            };
            let mut response = Response::Error {
                message: message.into(),
                retry_as_gesture: false,
                failure: Some(phone_use_protocol::ActionFailure { delivery: report.delivery, stage: report.stage }),
                error: Some(Box::new(error)),
            };
            if report.delivery != Delivery::Unknown
                && report.side_effect_delivery != Some(Delivery::Unknown)
                && (report.delivery == Delivery::Sent || report.side_effect_delivery == Some(Delivery::Sent))
                && let Response::Error { error: Some(error), .. } = &mut response
            {
                // Atomic CLI/key/paste receipts prove release even when only clear keys were sent.
                error.reason = Some(phone_use_execution::control::CONTACT_RELEASED.into());
            }
            return response;
        }
        let note = if report.verification == Verification::Verified {
            ""
        } else {
            phone_use_l10n::tr!("（内容未核验，请查看屏幕）", " (field unverified; inspect the screen)")
        };
        let enter =
            if report.submitted { phone_use_l10n::tr!("，并按了回车", ", then pressed Enter") } else { "" };
        Response::text_with(
            phone_use_l10n::trf!(
                "已输入 {} 个字符{note}{enter}",
                "Typed {} characters{note}{enter}",
                value.chars().count()
            ),
            Outcome {
                side_effect_delivery: report.side_effect_delivery,
                field_verified: Some(report.verification == Verification::Verified),
                delivery: Some(report.delivery),
                ..Default::default()
            },
        )
    }
    pub(super) fn take_text_snapshot(&mut self) -> Option<String> {
        self.core_text_snapshot
            .take()
            .or_else(|| self.core_stopped.take())
            .filter(|(at, _)| at.elapsed() <= Duration::from_secs(1))
            .map(|(_, xml)| xml)
    }
}
