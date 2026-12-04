use ictl_gateway::{
    gateway::{Config, Gateway},
    model::Model,
};
use std::{collections::HashMap, path::PathBuf};

fn main() {
    let result = start();
    if let Err(error) = &result {
        eprintln!("Gateway startup failed: {error}");
    }
    ictl_gateway::event_log::finish();
    if result.is_err() {
        std::process::exit(1);
    }
}
fn start() -> anyhow::Result<()> {
    // Load gateway overrides before Tokio creates worker threads.
    if let Err(error) = dotenvy::from_path(".env")
        && !matches!(&error, dotenvy::Error::Io(e) if e.kind() == std::io::ErrorKind::NotFound)
    {
        anyhow::bail!("Invalid .env configuration");
    }
    // A copy of stderr in daily files, started before any other thread writes to it
    if let Some(dir) = std::env::var_os(ictl_protocol::env::EVENT_LOG_DIR).filter(|d| !d.is_empty()) {
        ictl_gateway::event_log::tee_stderr(PathBuf::from(dir))?;
    }
    tokio::runtime::Builder::new_multi_thread().enable_all().build()?.block_on(run())
}
async fn run() -> anyhow::Result<()> {
    let env: HashMap<String, String> = std::env::vars().collect();
    let value = |key: &str, default: &str| env.get(key).cloned().unwrap_or_else(|| default.to_owned());
    let setting = |key: &str| env.get(key).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    let host = value("HOST", "127.0.0.1");
    let port = value("PORT", "8787").parse::<u16>()?;
    let origins = value("ALLOWED_ORIGINS", &format!("http://127.0.0.1:{port},http://localhost:{port}"))
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let public_url =
        env.get("PUBLIC_BASE_URL").filter(|s| !s.trim().is_empty()).map(|s| reqwest::Url::parse(s)).transpose()?;
    if let Some(url) = &public_url {
        anyhow::ensure!(
            ["http", "https"].contains(&url.scheme()) && url.username().is_empty() && url.password().is_none(),
            "HTTP(S) PUBLIC_BASE_URL required"
        );
    }
    let default_dist =
        if std::path::Path::new("browser-control/dist").is_dir() { "browser-control/dist" } else { "dist" };
    let config = Config {
        token: value("CONTROL_ACCESS_TOKEN", ""),
        origins,
        public_url,
        runtime: PathBuf::from(value("RUNTIME_DIR", ".runtime")),
        web_dist: PathBuf::from(value("WEB_DIST_DIR", default_dist)),
        ddi_url: env
            .get(ictl_protocol::env::DDI_URL)
            .filter(|s| !s.trim().is_empty())
            .map(|s| reqwest::Url::parse(s.trim()))
            .transpose()?,
        apple: ictl_gateway::apple::AppleConfig {
            account_dir: setting(ictl_protocol::env::APPLE_ACCOUNT_DIR).map(PathBuf::from),
            anisette_url: setting(ictl_protocol::env::ANISETTE_URL),
            wda_unsigned: setting(ictl_protocol::env::WDA_UNSIGNED)
                .map_or_else(|| PathBuf::from(ictl_gateway::apple::DEFAULT_WDA_UNSIGNED), PathBuf::from),
            fixture: setting(ictl_protocol::env::FIXTURE_WDA_SIGN).as_deref() == Some("1"),
        },
    };
    let model = Model::new(&env)?;
    model.warm_ocr();
    let gateway = Gateway::new(config, model).await?;
    let listener = tokio::net::TcpListener::bind((host.as_str(), port)).await?;
    println!("Gateway listening http://{}", listener.local_addr()?);
    // `docker stop` sends SIGTERM: return, so `main` copies the last lines to the log file before exiting
    tokio::select! {
        served = ictl_gateway::server::serve(listener, gateway) => served,
        () = terminated() => Ok(()),
    }
}
#[cfg(unix)]
async fn terminated() {
    match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
        Ok(mut term) => {
            term.recv().await;
        }
        Err(_) => std::future::pending().await,
    }
}
#[cfg(not(unix))]
async fn terminated() {
    std::future::pending().await
}
