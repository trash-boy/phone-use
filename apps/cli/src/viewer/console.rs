//! The gateway shares the viewer's listener and auth; only this prefix reaches it.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use http_body_util::BodyExt;
use phone_use_gateway::{Embedded, EmbeddedConfig, gateway::Config, model::Model};
use tower::ServiceExt;

use super::{
    auth, lan,
    server::{Reply, reply, reply_with},
};

pub(super) fn assets(explicit: Option<&Path>, executable: Option<&Path>) -> PathBuf {
    if let Some(path) = explicit {
        return path.to_owned();
    }
    let adjacent = executable.and_then(Path::parent).map(|dir| dir.join("console"));
    adjacent.filter(|p| p.is_dir()).unwrap_or_else(|| PathBuf::from("/usr/share/phone-use/console"))
}

pub(super) async fn start(
    auth: &Arc<auth::Auth>,
    access: &lan::Access,
    port: u16,
    tls: bool,
    data_dir: &Path,
    console_dir: Option<&Path>,
) -> anyhow::Result<Embedded> {
    let mut origins = std::collections::HashSet::new();
    for host in access.names() {
        let host = if host.contains(':') { format!("[{host}]") } else { host };
        for scheme in ["http", "https"] {
            let origin = reqwest::Url::parse(&format!("{scheme}://{host}:{port}"))?.origin().ascii_serialization();
            if access.origin_allowed(&origin, port, tls) {
                origins.insert(origin);
            }
        }
    }
    let runtime = data_dir.join("console-runtime");
    // Model settings are explicit at the library boundary. In particular, start never warms OCR.
    let mut env: HashMap<String, String> = std::env::vars().collect();
    env.insert("RUNTIME_DIR".into(), runtime.to_string_lossy().into_owned());
    Embedded::start(EmbeddedConfig {
        gateway: Config {
            token: String::new(),
            tokens_file: None,
            cookie_secure: tls,
            port,
            origins,
            public_url: None,
            runtime,
            web_dist: assets(console_dir, std::env::current_exe().ok().as_deref()),
            ddi_url: env
                .get(phone_use_daemon::protocol::env::DDI_URL)
                .filter(|s| !s.trim().is_empty())
                .map(|s| reqwest::Url::parse(s))
                .transpose()?,
            apple: phone_use_gateway::apple::AppleConfig {
                account_dir: Some(
                    env.get(phone_use_daemon::protocol::env::APPLE_ACCOUNT_DIR)
                        .filter(|s| !s.trim().is_empty())
                        .map_or_else(|| data_dir.join("console-apple"), PathBuf::from),
                ),
                anisette_url: env
                    .get(phone_use_daemon::protocol::env::ANISETTE_URL)
                    .filter(|s| !s.trim().is_empty())
                    .cloned(),
                wda_unsigned: env
                    .get(phone_use_daemon::protocol::env::WDA_UNSIGNED)
                    .filter(|s| !s.trim().is_empty())
                    .map_or_else(|| PathBuf::from(phone_use_gateway::apple::DEFAULT_WDA_UNSIGNED), PathBuf::from),
                fixture: false,
            },
        },
        model: Model::new(&env)?,
        auth: auth.clone(),
        base_path: "/console".into(),
    })
    .await
}

pub(super) async fn serve(
    gateway: &Embedded,
    auth: Option<&auth::Auth>,
    prefer_embedded: bool,
    mut parts: http::request::Parts,
    body: axum::body::Body,
) -> Reply {
    let path = parts.uri.path().strip_prefix("/console").unwrap_or_default().to_owned();
    if path.is_empty() {
        return reply_with(308, "text/plain", "", &[("Location", "/console/")]);
    }
    // APIs keep the gateway's scoped capabilities and role policy. Static pages use
    // the viewer login form, posting to /login and issuing the same scoped cookie.
    let api = path == "/api"
        || path.starts_with("/api/")
        || path == "/mcp"
        || path.starts_with("/device/")
        || path.starts_with("/ios/");
    if !api && let Some(auth) = auth {
        let verdict = auth.check_headers(&parts.headers);
        if !matches!(verdict, auth::Verdict::Ok(_)) {
            return auth_response(phone_use_auth::login_response(auth, verdict, false));
        }
    }
    if path == "/login" {
        return reply_with(303, "text/plain", "", &[("Location", "/")]);
    }
    let root = path == "/";
    let uri = match parts.uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    parts.uri = uri.parse().expect("a prefix-stripped URI");
    let embedded = prefer_embedded.then(|| super::console_assets::serve(&parts.method, &path)).flatten();
    let from_embedded = embedded.is_some();
    let response = if let Some(response) = embedded {
        response.map(axum::body::Body::new)
    } else {
        let request = http::Request::from_parts(parts, body);
        gateway.router().oneshot(request).await.unwrap_or_else(|never| match never {})
    };
    let html = response.headers().get("content-type").is_some_and(|v| v.as_bytes().starts_with(b"text/html"));
    if !from_embedded && html && response.status().is_success() {
        let (mut parts, body) = response.into_parts();
        let bytes = match axum::body::to_bytes(body, 4 * 1024 * 1024).await {
            Ok(bytes) => bytes,
            Err(_) => return reply(500, "text/plain", "Console HTML unavailable"),
        };
        let page = String::from_utf8_lossy(&bytes).replacen(
            "<head>",
            "<head><script>window.__PHONE_USE_CONSOLE__=true;</script>",
            1,
        );
        parts.headers.remove("content-length");
        return http::Response::from_parts(
            parts,
            http_body_util::Full::new(bytes::Bytes::from(page)).map_err(|never| match never {}).boxed_unsync(),
        );
    }
    if root && response.status() == http::StatusCode::NOT_FOUND {
        return reply(
            200,
            "text/html; charset=utf-8",
            "<!doctype html><html><head><title>Phone Use console</title></head><body><h1>Console assets needed</h1><p>In console, run <code>npm ci &amp;&amp; npm run build</code> to produce dist/.</p><p>Then run <code>phone-use viewer --console-dir /path/to/console/dist</code>, or set PHONE_USE_CONSOLE_DIR. You can also install dist/ as console/ next to the executable or at /usr/share/phone-use/console.</p><p>Release binaries include these assets; source builds can embed them with PHONE_USE_CONSOLE_EMBED=/path/to/dist cargo build --release -p phone-use.</p></body></html>",
        );
    }
    response.map(|body| body.map_err(std::io::Error::other).boxed_unsync())
}

fn auth_response(response: http::Response<String>) -> Reply {
    response
        .map(|body| http_body_util::Full::new(bytes::Bytes::from(body)).map_err(|never| match never {}).boxed_unsync())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_search_uses_only_explicit_adjacent_then_share() {
        let dir = tempfile::tempdir().unwrap();
        let executable = dir.path().join("phone-use");
        assert_eq!(assets(None, Some(&executable)), PathBuf::from("/usr/share/phone-use/console"));
        std::fs::create_dir(dir.path().join("console")).unwrap();
        assert_eq!(assets(None, Some(&executable)), dir.path().join("console"));
        assert_eq!(assets(Some(Path::new("explicit")), Some(&executable)), PathBuf::from("explicit"));
    }

    // The mounted HTTP service can be exercised without binding sockets (including in the sandbox).
    #[tokio::test]
    async fn embedded_console_service_auth_assets_and_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let entries: Vec<_> = [("operator", auth::Role::Operate), ("watcher", auth::Role::View)]
            .into_iter()
            .map(|(name, role)| phone_use_auth::Entry {
                name: name.into(),
                role,
                token: format!("{name}-token"),
                created: 0,
            })
            .collect();
        let auth = Arc::new(auth::Auth::fixed(entries, 8202));
        let gateway = start(&auth, &lan::Access::local(), 8202, false, dir.path(), Some(dir.path())).await.unwrap();
        for (name, expected) in [("operator", 200), ("watcher", 200), ("", 401)] {
            let cookie = if name.is_empty() { String::new() } else { auth.set_cookie(name, false) };
            let request = http::Request::get("/console/api/fleet")
                .header("host", "localhost:8202")
                .header("cookie", &cookie)
                .body(axum::body::Body::empty())
                .unwrap();
            let (parts, body) = request.into_parts();
            let response = serve(&gateway, Some(&auth), false, parts, body).await;
            assert_eq!(response.status().as_u16(), expected, "{name}");
        }
        let request = http::Request::post("/console/api/fleet/tasks")
            .header("host", "localhost:8202")
            .header("origin", "http://localhost:8202")
            .header("cookie", auth.set_cookie("watcher", false))
            .body(axum::body::Body::empty())
            .unwrap();
        let (parts, body) = request.into_parts();
        assert_eq!(serve(&gateway, Some(&auth), false, parts, body).await.status(), 403);
        for assets in [false, true] {
            if assets {
                std::fs::write(
                    dir.path().join("index.html"),
                    "<html><head></head><body><script src=\"./assets/main.js\"></script></body></html>",
                )
                .unwrap();
            }
            let request = http::Request::get("/console/")
                .header("host", "localhost:8202")
                .header("cookie", auth.set_cookie("operator", false))
                .body(axum::body::Body::empty())
                .unwrap();
            let (parts, body) = request.into_parts();
            let response = serve(&gateway, Some(&auth), false, parts, body).await;
            assert_eq!(response.status(), 200);
            let body = response.into_body().collect().await.unwrap().to_bytes();
            let page = std::str::from_utf8(&body).unwrap();
            assert!(
                page.contains(if assets {
                    "window.__PHONE_USE_CONSOLE__=true"
                } else {
                    "npm ci &amp;&amp; npm run build"
                }),
                "{page}"
            );
        }
        gateway.close().await;
    }
}
