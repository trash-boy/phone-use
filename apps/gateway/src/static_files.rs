use axum::{
    http::Method,
    response::{IntoResponse, Response},
};
use percent_encoding::percent_decode_str;
use std::path::{Component, Path};

pub async fn serve(root: &Path, method: &Method, path: &str) -> Option<Response> {
    serve_mounted(root, method, path, "").await
}

pub(crate) async fn serve_mounted(root: &Path, method: &Method, path: &str, base_path: &str) -> Option<Response> {
    if *method != Method::GET && *method != Method::HEAD {
        return None;
    }
    let path = percent_decode_str(path).decode_utf8().ok()?;
    if path == "/api"
        || path.starts_with("/api/")
        || path == "/mcp"
        || path.starts_with("/mcp/")
        || path.starts_with("/ios/")
        || path.starts_with("/device/")
        || path.contains(['\0', '\\'])
        || path.split('/').any(|p| p.starts_with('.'))
    {
        return None;
    }
    let relative = Path::new(path.trim_start_matches('/'));
    if relative.components().any(|c| !matches!(c, Component::Normal(_))) {
        return None;
    }
    let candidate = root.join(relative);
    let file = match tokio::fs::metadata(&candidate).await {
        Ok(info) if info.is_file() => candidate,
        Ok(_) if path == "/" => root.join("index.html"),
        Err(e)
            if e.kind() == std::io::ErrorKind::NotFound
                && relative.extension().is_none()
                && !path.starts_with("/assets/") =>
        {
            root.join("index.html")
        }
        _ => return None,
    };
    let resolved_root = tokio::fs::canonicalize(root).await.ok()?;
    let resolved = tokio::fs::canonicalize(&file).await.ok()?;
    if !resolved.starts_with(&resolved_root) || resolved == resolved_root {
        return None;
    }
    let mut bytes = tokio::fs::read(&resolved).await.ok()?;
    let mime = match file.extension().and_then(|v| v.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    };
    if file.extension().is_some_and(|e| e == "html") {
        // Relative Vite builds also work on SPA URLs such as /console/: resolve
        // their initial scripts/styles at the gateway's external mount, not that URL.
        bytes = String::from_utf8_lossy(&bytes)
            .replacen("<head>", &format!("<head><base href=\"{base_path}/\">"), 1)
            .into_bytes();
    }
    let length = bytes.len();
    let mut response = if *method == Method::HEAD { Vec::new() } else { bytes }.into_response();
    let headers = response.headers_mut();
    headers.insert("content-type", mime.parse().unwrap());
    headers.insert("content-length", length.to_string().parse().unwrap());
    headers.insert("cache-control", "no-cache".parse().unwrap());
    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
    headers.insert("referrer-policy", "no-referrer".parse().unwrap());
    Some(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn relative_assets_resolve_at_the_mount_on_root_and_spa_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("index.html"),
            "<html><head></head><script src=\"./assets/main.js\"></script></html>",
        )
        .unwrap();
        for (mount, expected) in [("", "<base href=\"/\">"), ("/console", "<base href=\"/console/\">")] {
            for path in ["/", "/console", "/console/"] {
                let response = serve_mounted(dir.path(), &Method::GET, path, mount).await.unwrap();
                let length = response.headers()["content-length"].to_str().unwrap().parse::<usize>().unwrap();
                let body = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
                assert_eq!(body.len(), length);
                assert!(std::str::from_utf8(&body).unwrap().contains(expected));
            }
        }
    }
}
