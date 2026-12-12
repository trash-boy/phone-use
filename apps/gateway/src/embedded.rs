//! Embed the gateway on an existing HTTP server without process configuration or OCR startup.
use std::sync::Arc;

use axum::Router;
use phone_use_auth::Auth;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    gateway::{Config, Gateway, Session},
    model::Model,
};

/// All settings are explicit. The host supplies the *same* auth object it uses for login,
/// preserving cookie scope, hot reload, roles and the login rate limiter.
pub struct EmbeddedConfig {
    pub gateway: Config,
    pub model: Model,
    pub auth: Arc<Auth>,
    /// External prefix for generated relay/media URLs, empty or `/prefix` without a trailing slash.
    /// The host strips it before calling `router`, for example with axum's `nest`.
    pub base_path: String,
}

#[derive(Clone)]
pub struct Embedded {
    gateway: Arc<Gateway>,
}

impl Embedded {
    /// Does not read environment variables, start a listener, or warm OCR.
    /// `gateway.token` is replaced by a private service namespace secret, never a login token.
    pub async fn start(mut config: EmbeddedConfig) -> anyhow::Result<Self> {
        anyhow::ensure!(
            config.base_path.is_empty()
                || (config.base_path.starts_with('/')
                    && !config.base_path.ends_with('/')
                    && config
                        .base_path
                        .split('/')
                        .skip(1)
                        .all(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)))),
            "Invalid gateway base path"
        );
        config.gateway.token = phone_use_auth::new_token()?;
        let gateway = Gateway::with_auth(config.gateway, config.model, Some(config.auth), config.base_path).await?;
        Ok(Self { gateway })
    }

    /// Routes are relative to `/`; hosts may nest this router under a prefix.
    pub fn router(&self) -> Router {
        self.gateway.router()
    }

    pub async fn attach(&self, identity: Value) -> anyhow::Result<Attachment> {
        self.gateway.attach(identity).await
    }

    pub async fn close(&self) {
        self.gateway.close().await;
    }
}

/// A local relay transport. Run the backend against these bounded channels with the
/// standard relay codec. Dropping this handle cancels its session; `detach` also awaits cleanup.
pub struct Attachment {
    pub(crate) session: Arc<Session>,
    pub(crate) cancel: CancellationToken,
    pub to_gateway: mpsc::Sender<Vec<u8>>,
    pub from_gateway: mpsc::Receiver<Vec<u8>>,
}

impl Attachment {
    pub fn session_id(&self) -> &str {
        &self.session.id
    }

    /// Canonical identity used in gateway REQUEST/RESULT envelopes.
    pub fn device_id(&self) -> &str {
        &self.session.device.serial_number
    }

    pub async fn detach(self) {
        self.session.close_with_reason("local_detach").await;
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}
