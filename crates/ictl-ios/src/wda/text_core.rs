//! WDA text primitives. Policy and result classification live in execution-core.
use super::WdaExecutor;
use crate::text_execution::unreadable;
use ictl_execution_core::{
    context::{ExecutionContext, ExecutionError, LocalFuture},
    model::SensitiveValue,
    text::{TextBackend, TextField, Unavailable},
};
use ictl_protocol::{Delivery, Response};
use ictl_wda::http::Transport;
pub(crate) async fn execute<T: Transport + Clone + 'static>(
    host: &mut WdaExecutor<T>,
    text: &str,
    submit: bool,
) -> Response {
    let input = host.input.clone();
    crate::text_execution::execute(&mut WdaText { host, generation: 0 }, input, text, submit).await
}
struct WdaText<'a, T: Transport + Clone + 'static> {
    host: &'a mut WdaExecutor<T>,
    generation: u64,
}
impl<T: Transport + Clone + 'static> WdaText<'_, T> {
    async fn keys(&mut self, text: &str, cx: &ExecutionContext<'_>) -> Result<Delivery, ExecutionError> {
        cx.checkpoint()?;
        self.host.input.bound(cx.remaining());
        let result = self.host.client.text_keys_once(text, self.generation, cx.remaining()).await;
        self.host.input.unbound();
        if let Err(error) = result {
            // No retry even for session errors; the operation must be observed again.
            if matches!(error, ictl_wda::WdaError::BeforeInput(_)) {
                return Err(ExecutionError::ContextChanged);
            }
            self.host.input.unknown();
            self.host.core.release_unknown = true;
            return Err(unreadable("WDA text input failed"));
        }
        Ok(Delivery::Sent)
    }
}
impl<T: Transport + Clone + 'static> TextBackend for WdaText<'_, T> {
    fn input_delivery(&self) -> Delivery {
        self.host.input.delivery()
    }
    fn focus<'a>(
        &'a mut self,
        cx: &'a ExecutionContext<'_>,
    ) -> LocalFuture<'a, Result<Option<TextField>, ExecutionError>> {
        Box::pin(async move {
            self.host.input.bound(cx.remaining());
            let result = cx
                .run(async {
                    self.host.ensure_unlocked().await.map_err(unreadable)?;
                    // A hardware keyboard may hide the on-screen one; actual phone field focus is required.
                    let field = self.host.client.focused_field().await.map_err(unreadable)?;
                    let Some(field) = field else {
                        return Ok(None);
                    };
                    let generation = self.host.client.session_generation();
                    let readable = matches!(field.kind.as_str(), "TextField" | "SearchField" | "TextView");
                    if !readable && field.kind != "SecureTextField" {
                        return Ok(None);
                    }
                    let app = self.host.client.active_app().await.map_err(unreadable)?;
                    let orientation = self.host.client.rotation().await.map_err(unreadable)?;
                    let screen = self.host.client.measure_screen().await.map_err(unreadable)?;
                    let value = if readable { self.host.client.text_value(&field).await.ok().flatten() } else { None };
                    let active = self.host.client.active_element().await.map_err(unreadable)?;
                    let foreground = self.host.client.active_app().await.map_err(unreadable)?;
                    if active.as_deref() != Some(field.id.as_str())
                        || app != foreground
                        || self.host.client.session_generation() != generation
                    {
                        return Ok(None);
                    }
                    self.generation = self.host.client.session_generation();
                    Ok(Some(TextField {
                        identity: field.id,
                        context: format!("{app}:{}:{orientation:?}:{screen:?}", self.generation),
                        value: value
                            .filter(|_| !app.is_empty() && app != ictl_wda::client::SPRINGBOARD)
                            .map(SensitiveValue::new),
                        unavailable: if readable { Unavailable::Unreadable } else { Unavailable::Secure },
                    }))
                })
                .await;
            self.host.input.unbound();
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
