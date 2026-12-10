//! WDA text primitives. Policy and result classification live in execution-core.
use super::WdaExecutor;
use crate::execution::Host;
use crate::text_execution::unreadable;
use ictl_execution_core::{
    context::{ExecutionContext, ExecutionError, LocalFuture},
    model::SensitiveValue,
    text::{TextBackend, TextField, Unavailable},
};
use ictl_protocol::{Delivery, Response};
use ictl_wda::{WdaClient, http::Transport};
/// Hosts own unlock, scope and leases; this backend owns targeted reads and single-attempt keys.
pub trait WdaHost: Host {
    type Transport: Transport;
    fn text_client(&mut self) -> Result<&mut WdaClient<Self::Transport>, ExecutionError>;
    fn text_unlock<'a>(&'a mut self, cx: &'a ExecutionContext<'_>) -> LocalFuture<'a, Result<(), ExecutionError>>;
}
pub async fn execute<H: WdaHost>(host: &mut H, text: &str, submit: bool) -> Response {
    let input = host.input().clone();
    crate::text_execution::execute(&mut WdaText { host, generation: 0 }, input, text, submit).await
}
struct WdaText<'a, H: WdaHost> {
    host: &'a mut H,
    generation: u64,
}
impl<H: WdaHost> WdaText<'_, H> {
    async fn keys(&mut self, text: &str, cx: &ExecutionContext<'_>) -> Result<Delivery, ExecutionError> {
        cx.checkpoint()?;
        self.host.recheck(cx).await?;
        self.host.input().bound(cx.remaining());
        self.host.input().check().map_err(unreadable)?;
        let result = self.host.text_client()?.text_keys_once(text, self.generation, cx.remaining()).await;
        self.host.input().unbound();
        if let Err(error) = result {
            // No retry even for session errors; the operation must be observed again.
            if matches!(error, ictl_wda::WdaError::BeforeInput(_)) {
                return Err(ExecutionError::ContextChanged);
            }
            self.host.input().unknown();
            self.host.state().release_unknown = true;
            return Err(unreadable("WDA text input failed"));
        }
        self.host.input().sent();
        Ok(Delivery::Sent)
    }
}
impl<H: WdaHost> TextBackend for WdaText<'_, H> {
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
                    // A hardware keyboard may hide the on-screen one; actual phone field focus is required.
                    let field = self.host.text_client()?.focused_field().await.map_err(unreadable)?;
                    let Some(field) = field else {
                        return Ok(None);
                    };
                    let generation = self.host.text_client()?.session_generation();
                    let readable = matches!(field.kind.as_str(), "TextField" | "SearchField" | "TextView");
                    if !readable && field.kind != "SecureTextField" {
                        return Ok(None);
                    }
                    let app = self.host.text_client()?.active_app().await.map_err(unreadable)?;
                    let orientation = self.host.text_client()?.rotation().await.map_err(unreadable)?;
                    let screen = self.host.text_client()?.measure_screen().await.map_err(unreadable)?;
                    let value =
                        if readable { self.host.text_client()?.text_value(&field).await.ok().flatten() } else { None };
                    let active = self.host.text_client()?.active_element().await.map_err(unreadable)?;
                    let foreground = self.host.text_client()?.active_app().await.map_err(unreadable)?;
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
                    Ok(Some(TextField {
                        secure: ictl_execution_core::model::Knowledge::Known(!readable),
                        identity: field.id,
                        context: format!("{app}:{}:{orientation:?}:{screen:?}", self.generation),
                        value: value
                            .filter(|_| !app.is_empty() && app != ictl_wda::client::SPRINGBOARD)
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
