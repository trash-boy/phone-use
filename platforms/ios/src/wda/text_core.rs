//! WDA text primitives. Policy and result classification live in execution-core.
use super::WdaExecutor;
use crate::execution::Host;
use crate::text_execution::unreadable;
use phone_use_execution::{
    context::{ExecutionContext, ExecutionError, LocalFuture},
    model::SensitiveValue,
    text::{self, ClearKey, TextBackend, TextField, Unavailable, Verification},
};
use phone_use_ios_wda::{WdaClient, http::Transport};
use phone_use_protocol::{Delivery, Response};
/// Hosts own unlock, scope and leases; this backend owns targeted reads and single-attempt keys.
pub trait WdaHost: Host {
    type Transport: Transport;
    fn text_client(&mut self) -> Result<&mut WdaClient<Self::Transport>, ExecutionError>;
    fn text_unlock<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>>;
}
/// A fallback is authorized only by a connection failure before any clear/key primitive was sent.
pub struct TextAttempt {
    pub response: Response,
    pub untouched_unavailable: bool,
}
pub async fn execute<H: WdaHost>(host: &mut H, text: &str, submit: bool) -> Response {
    attempt(host, text, submit, false).await.response
}
pub async fn replace<H: WdaHost>(host: &mut H, text: &str, submit: bool) -> Response {
    attempt(host, text, submit, true).await.response
}
pub async fn attempt<H: WdaHost>(host: &mut H, text: &str, submit: bool, replace: bool) -> TextAttempt {
    let input = host.input().clone();
    let mut backend =
        WdaText { host, generation: 0, cached: None, thorough: submit || replace, unavailable: false, touched: false };
    let response = crate::text_execution::execute_policy(&mut backend, input, text, submit, replace).await;
    TextAttempt { response, untouched_unavailable: backend.unavailable && !backend.touched }
}
struct WdaText<'a, H: WdaHost> {
    host: &'a mut H,
    generation: u64,
    cached: Option<(phone_use_ios_wda::client::FocusedField, String)>,
    thorough: bool,
    unavailable: bool,
    touched: bool,
}
impl<H: WdaHost> WdaText<'_, H> {
    fn read_error(&mut self, error: phone_use_ios_wda::WdaError) -> ExecutionError {
        if matches!(error, phone_use_ios_wda::WdaError::Unavailable(_)) {
            self.unavailable = true;
        }
        unreadable(error)
    }
    async fn keys(&mut self, text: &str, cx: &ExecutionContext<'_>) -> Result<Delivery, ExecutionError> {
        cx.checkpoint()?;
        self.host.recheck(cx).await?;
        self.host.input().bound(cx.remaining());
        self.host.input().check().map_err(unreadable)?;
        let result = self.host.text_client()?.text_keys_once(text, self.generation, cx.remaining()).await;
        self.host.input().unbound();
        if let Err(error) = result {
            if matches!(error, phone_use_ios_wda::WdaError::Unavailable(_)) {
                self.unavailable = true;
            }
            // No retry even for session errors; the operation must be observed again.
            if matches!(
                error,
                phone_use_ios_wda::WdaError::BeforeInput(_) | phone_use_ios_wda::WdaError::Unavailable(_)
            ) {
                self.host.input().not_sent();
                return Err(ExecutionError::BeforeSend(Box::new(ExecutionError::Backend(
                    "WDA text connection unavailable".into(),
                ))));
            }
            self.touched = true;
            self.host.input().unknown();
            return Err(unreadable("WDA text input failed"));
        }
        self.touched = true;
        self.host.input().sent();
        Ok(Delivery::Sent)
    }
}
impl<H: WdaHost> TextBackend for WdaText<'_, H> {
    fn literal_controls(&self) -> bool {
        true
    }
    fn verification(&self, before: &TextField, after: Option<&TextField>, input: &str, replace: bool) -> Verification {
        let result = text::verify_input(before, after, input, replace);
        if !replace
            && input.bytes().all(|c| c.is_ascii_digit())
            && !input.is_empty()
            && let Some(after) = after
        {
            let normalize = |field: &TextField| TextField {
                value: field.value.as_ref().map(|v| SensitiveValue::new(v.expose().split_whitespace().collect())),
                ..field.clone()
            };
            return text::verify_input(&normalize(before), Some(&normalize(after)), input, false);
        }
        if result == Verification::Mismatch
            && !replace
            && let Some(after) = after
            && before.identity == after.identity
            && before.context == after.context
            && before.secure == phone_use_execution::model::Knowledge::Known(false)
            && after.secure == phone_use_execution::model::Knowledge::Known(false)
            && let (Some(old), Some(now)) = (&before.value, &after.value)
        {
            let bare = |value: &str| value.chars().filter(|c| !c.is_whitespace()).collect::<String>();
            let wanted = bare(input);
            if wanted.is_empty() && !input.is_empty() && input.chars().any(char::is_control) {
                return Verification::Unavailable(Unavailable::Unreadable);
            }
            let formatted = text::verify_input(
                &TextField { value: Some(SensitiveValue::new(bare(old.expose()))), ..before.clone() },
                Some(&TextField { value: Some(SensitiveValue::new(bare(now.expose()))), ..after.clone() }),
                &wanted,
                false,
            );
            if !wanted.is_empty() {
                if formatted == Verification::Verified {
                    return Verification::Unavailable(Unavailable::Unreadable);
                }
                if formatted == Verification::Unavailable(Unavailable::Ambiguous) {
                    return formatted;
                }
            }
        }
        result
    }
    fn repair_suffix<'t>(&self, before: &TextField, after: &TextField, input: &'t str) -> Option<&'t str> {
        if before.identity != after.identity
            || before.context != after.context
            || before.secure != phone_use_execution::model::Knowledge::Known(false)
            || after.secure != phone_use_execution::model::Knowledge::Known(false)
        {
            return None;
        }
        missing_suffix(before.value.as_ref()?.expose(), after.value.as_ref()?.expose(), input)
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
            // WDA clear is one atomic primitive. The shared policy still independently verifies emptiness.
            if matches!(key, ClearKey::SelectAll) {
                return Ok(Delivery::NotSent);
            }
            cx.checkpoint()?;
            self.host.recheck(cx).await?;
            let field = self.cached.as_ref().ok_or(ExecutionError::ContextChanged)?.0.id.clone();
            self.host.input().bound(cx.remaining());
            let result = self.host.text_client()?.text_clear_once(&field, self.generation, cx.remaining()).await;
            self.host.input().unbound();
            match result {
                Ok(()) => {
                    self.touched = true;
                    self.host.input().sent();
                    Ok(Delivery::Sent)
                }
                Err(
                    e @ (phone_use_ios_wda::WdaError::BeforeInput(_) | phone_use_ios_wda::WdaError::Unavailable(_)),
                ) => {
                    self.unavailable |= matches!(e, phone_use_ios_wda::WdaError::Unavailable(_));
                    self.host.input().not_sent();
                    Err(ExecutionError::ContextChanged)
                }
                Err(_) => {
                    self.touched = true;
                    self.host.input().unknown();
                    Err(unreadable("Clear failed"))
                }
            }
        })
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
            self.host.text_unlock(cx).await?;
            self.host.recheck(cx).await?;
            self.host.input().bound(cx.remaining());
            let result = cx
                .run(async {
                    if !self.thorough
                        && let Some((field, context)) = self.cached.clone()
                    {
                        let active = self.host.text_client()?.active_element().await.map_err(|e| self.read_error(e))?;
                        if active.as_deref() != Some(field.id.as_str())
                            || self.host.text_client()?.session_generation() != self.generation
                        {
                            return Err(ExecutionError::ContextChanged);
                        }
                        let app = self.host.text_client()?.active_app().await.map_err(|e| self.read_error(e))?;
                        if !context.starts_with(&format!("{app}:")) {
                            return Err(ExecutionError::ContextChanged);
                        }
                        let readable = field.kind != "SecureTextField";
                        let value = if readable {
                            self.host
                                .text_client()?
                                .text_value(&field)
                                .await
                                .map_err(|e| self.read_error(e))
                                .ok()
                                .flatten()
                        } else {
                            None
                        };
                        return Ok(Some(TextField {
                            secure: phone_use_execution::model::Knowledge::Known(!readable),
                            identity: field.id.clone(),
                            context: context.clone(),
                            value: value.map(SensitiveValue::new),
                            unavailable: if readable { Unavailable::Unreadable } else { Unavailable::Secure },
                        }));
                    }
                    // A hardware keyboard may hide the on-screen one; actual phone field focus is required.
                    let keyboard_ready = if self.cached.is_none() {
                        let started = cx.now();
                        loop {
                            if self.host.text_client()?.keyboard_shown().await.map_err(|e| self.read_error(e))? {
                                break true;
                            }
                            let elapsed = cx.now().saturating_sub(started);
                            if elapsed >= std::time::Duration::from_millis(1500) {
                                break false;
                            }
                            cx.sleep(
                                (std::time::Duration::from_millis(1500) - elapsed)
                                    .min(std::time::Duration::from_millis(300)),
                            )
                            .await?;
                        }
                    } else {
                        true
                    };
                    let started = cx.now();
                    let field = loop {
                        let field = self.host.text_client()?.focused_field().await.map_err(|e| self.read_error(e))?;
                        if field.is_some()
                            || !keyboard_ready
                            || cx.now().saturating_sub(started) >= std::time::Duration::from_millis(1500)
                        {
                            break field;
                        }
                        cx.sleep(std::time::Duration::from_millis(100)).await?;
                    };
                    let Some(field) = field else {
                        return Ok(None);
                    };
                    let generation = self.host.text_client()?.session_generation();
                    let readable = matches!(field.kind.as_str(), "TextField" | "SearchField" | "TextView");
                    if !readable && field.kind != "SecureTextField" {
                        return Ok(None);
                    }
                    let app = self.host.text_client()?.active_app().await.map_err(|e| self.read_error(e))?;
                    let orientation = self.host.text_client()?.rotation().await.map_err(|e| self.read_error(e)).ok();
                    let screen = self.host.text_client()?.base_screen_size().await.map_err(|e| self.read_error(e))?;
                    let value = if readable {
                        self.host.text_client()?.text_value(&field).await.map_err(|e| self.read_error(e)).ok().flatten()
                    } else {
                        None
                    };
                    let active = if self.thorough {
                        self.host.text_client()?.active_element().await.map_err(|e| self.read_error(e))?
                    } else {
                        Some(field.id.clone())
                    };
                    let foreground = if self.thorough {
                        self.host.text_client()?.active_app().await.map_err(|e| self.read_error(e))?
                    } else {
                        app.clone()
                    };
                    if active.as_deref() != Some(field.id.as_str())
                        || app != foreground
                        || self.host.text_client()?.session_generation() != generation
                    {
                        return Ok(None);
                    }
                    self.host.recheck(cx).await?;
                    if self.host.text_client()?.session_generation() != generation {
                        return Err(ExecutionError::ContextChanged);
                    }
                    self.generation = generation;
                    let context = format!("{app}:{}:{orientation:?}:{screen:?}", self.generation);
                    self.cached = Some((field.clone(), context.clone()));
                    Ok(Some(TextField {
                        secure: phone_use_execution::model::Knowledge::Known(!readable),
                        identity: field.id,
                        context,
                        value: value
                            .filter(|_| !app.is_empty() && app != phone_use_ios_wda::client::SPRINGBOARD)
                            .map(SensitiveValue::new),
                        unavailable: if readable { Unavailable::Unreadable } else { Unavailable::Secure },
                    }))
                })
                .await;
            self.host.input().unbound();
            result
        })
    }
    fn insert<'a>(
        &'a mut self,
        text: &'a str,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(self.keys(text, cx))
    }
    fn cleanup(&mut self) -> LocalFuture<'_, Result<(), ExecutionError>> {
        Box::pin(async { Ok(()) })
    }
    fn submit<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<Delivery, ExecutionError>> {
        Box::pin(self.keys("\n", cx))
    }
}

/// Only the observed exact prefix may be completed; never resend control characters or uncertain whitespace.
fn missing_suffix<'a>(before: &str, after: &str, input: &'a str) -> Option<&'a str> {
    if input.is_empty() || input.chars().any(char::is_control) {
        return None;
    }
    let digits = input.bytes().all(|c| c.is_ascii_digit());
    let normalize = |s: &str| if digits { s.split_whitespace().collect::<String>() } else { s.to_owned() };
    let (before, after) = (normalize(before), normalize(after));
    let prefix = after.strip_prefix(&before)?;
    if prefix.is_empty() {
        return None;
    }
    input.strip_prefix(prefix).filter(|rest| !rest.is_empty() && !rest.chars().any(char::is_whitespace))
}

impl<T: Transport + Clone + 'static> WdaHost for WdaExecutor<T> {
    type Transport = crate::CancellableTransport<T>;
    fn text_client(&mut self) -> Result<&mut WdaClient<Self::Transport>, ExecutionError> {
        Ok(&mut self.client)
    }
    fn text_unlock<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>> {
        Box::pin(async move {
            self.input.bound(cx.remaining());
            let r = cx.run(async { self.ensure_unlocked().await.map_err(unreadable) }).await;
            self.input.unbound();
            r
        })
    }
}
