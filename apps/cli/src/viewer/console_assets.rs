//! Static assets carried by the native binary; the standalone gateway is unchanged.
use std::path::Path;

use super::server::{Reply, reply_with};

type Assets = &'static [(&'static str, &'static [u8])];
const ASSETS: Assets = include!(concat!(env!("OUT_DIR"), "/console-assets.rs"));

pub(super) fn serve(method: &http::Method, path: &str) -> Option<Reply> {
    serve_assets(ASSETS, method, path)
}

fn serve_assets(assets: Assets, method: &http::Method, path: &str) -> Option<Reply> {
    if assets.is_empty() || !matches!(*method, http::Method::GET | http::Method::HEAD) {
        return None;
    }
    // Decode without query-form '+' conversion, and fail closed on invalid UTF-8/escapes.
    let mut decoded = Vec::new();
    let mut bytes = path.bytes();
    while let Some(b) = bytes.next() {
        decoded.push(if b == b'%' {
            let hi = char::from(bytes.next()?).to_digit(16)?;
            let lo = char::from(bytes.next()?).to_digit(16)?;
            (hi * 16 + lo) as u8
        } else {
            b
        });
    }
    let path = std::str::from_utf8(&decoded).ok()?;
    if !path.starts_with('/') || path.contains(['\0', '\\']) || path.split('/').any(|p| p.starts_with('.')) {
        return None;
    }
    let name = path.trim_start_matches('/');
    if matches!(name.split('/').next(), Some("api" | "mcp" | "ios" | "device")) {
        return None;
    }
    let entry = assets.iter().find(|(key, _)| *key == name).or_else(|| {
        // Match the gateway's SPA fallback, without turning missing assets into HTML.
        (Path::new(name).extension().is_none() && !name.starts_with("assets/"))
            .then(|| assets.iter().find(|(key, _)| *key == "index.html"))
            .flatten()
    })?;
    let mime = match Path::new(entry.0).extension().and_then(|v| v.to_str()).unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    };
    let body: bytes::Bytes = if entry.0.ends_with(".html") {
        String::from_utf8_lossy(entry.1)
            .replacen("<head>", "<head><base href=\"/console/\"><script>window.__PHONE_USE_CONSOLE__=true;</script>", 1)
            .into_bytes()
            .into()
    } else {
        bytes::Bytes::from_static(entry.1)
    };
    let length = body.len().to_string();
    Some(reply_with(
        200,
        mime,
        if *method == http::Method::HEAD { bytes::Bytes::new() } else { body },
        &[
            ("Content-Length", &length),
            ("Cache-Control", "no-cache"),
            ("X-Content-Type-Options", "nosniff"),
            ("Referrer-Policy", "no-referrer"),
        ],
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    const FIXTURE: Assets = &[
        ("index.html", b"<html><head></head><script src=\"./assets/app.js\"></script></html>"),
        ("assets/app.js", b"console.log('console')"),
        ("assets/app.wasm", b"\0asm\x01\0\0\0"),
    ];

    #[tokio::test]
    async fn embedded_assets_have_mount_mime_and_safe_spa_fallback() {
        for path in ["/", "/session/local", "/connect"] {
            let r = serve_assets(FIXTURE, &http::Method::GET, path).unwrap();
            let body = r.into_body().collect().await.unwrap().to_bytes();
            assert!(std::str::from_utf8(&body).unwrap().contains("<base href=\"/console/\">"));
        }
        for path in [
            "/api",
            "/api/fleet",
            "/mcp",
            "/device/ws",
            "/ios/device/ws",
            "/%2e%2e/index.html",
            "/assets/missing",
            "/assets/missing.js",
            "/bad%FF",
            "/bad%",
            "/%5cindex.html",
            "/%00",
        ] {
            assert!(serve_assets(FIXTURE, &http::Method::GET, path).is_none(), "{path}");
        }
        let r = serve_assets(FIXTURE, &http::Method::HEAD, "/assets/app.wasm").unwrap();
        assert_eq!(r.headers()["content-type"], "application/wasm");
        assert_eq!(r.headers()["content-length"], "8");
        assert!(r.into_body().collect().await.unwrap().to_bytes().is_empty());
        assert!(serve_assets(FIXTURE, &http::Method::POST, "/").is_none());
        assert!(serve_assets(&[], &http::Method::GET, "/").is_none());
    }

    #[tokio::test]
    async fn configured_embed_contains_real_entry_and_wasm() {
        let flag = env!("PHONE_USE_CONSOLE_EMBEDDED");
        assert!(matches!(flag, "0" | "1"));
        let embedded = flag == "1";
        assert_eq!(!ASSETS.is_empty(), embedded, "asset table must match the build script decision");
        if !embedded {
            return;
        }
        assert!(ASSETS.iter().any(|(name, _)| *name == "index.html"));
        assert!(ASSETS.iter().any(|(name, data)| name.ends_with(".wasm") && data.starts_with(b"\0asm")));
        for (name, data) in ASSETS {
            let r = serve(&http::Method::GET, &format!("/{name}")).unwrap();
            let body = r.into_body().collect().await.unwrap().to_bytes();
            if !name.ends_with(".html") {
                assert_eq!(&body[..], *data, "{name}");
            }
        }
    }
}
