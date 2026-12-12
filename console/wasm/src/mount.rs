//! API mounts are independent of Vite's static WEB_BASE. Only the embedded host
//! opts into a prefixed API; /iphone/ proxy deployments retain origin-root APIs.
fn resolve_base(explicit: &str, origin: &str, embedded: bool) -> String {
    let base = explicit.trim().trim_end_matches('/');
    if embedded && (base.is_empty() || (!origin.is_empty() && base == origin.trim_end_matches('/'))) {
        format!("{base}/console")
    } else {
        base.to_owned()
    }
}

fn join_api_route(base: &str, route: &str) -> String {
    let path = if base.starts_with('/') {
        base
    } else {
        base.split_once("://").and_then(|(_, rest)| rest.find('/').map(|at| &rest[at..])).unwrap_or("")
    };
    // Server-generated media descriptors may already include the mount.
    if !path.is_empty() && route.strip_prefix(path).is_some_and(|r| r.starts_with('/')) {
        format!("{}{route}", &base[..base.len() - path.len()])
    } else {
        format!("{base}{route}")
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn embedded() -> bool {
    crate::js::truth(&crate::js::get(&crate::js::global(), "__PHONE_USE_CONSOLE__"))
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn api_base(explicit: &str) -> String {
    use crate::js::*;
    resolve_base(explicit, &text(&get(&global(), "location"), "origin"), embedded())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn api_url(base: &str, route: &str) -> String {
    join_api_route(&api_base(base), route)
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn absolute_base(base: &str) -> String {
    let base = api_base(base);
    if base.is_empty() || base.starts_with('/') {
        format!("{}{base}", crate::js::text(&crate::js::get(&crate::js::global(), "location"), "origin"))
    } else {
        base
    }
}

fn resolve_page_base(static_base: &str, embedded: bool) -> String {
    if embedded {
        "/console".into()
    } else if static_base.starts_with('/') && !static_base.starts_with("//") {
        static_base.trim_end_matches('/').to_owned()
    } else {
        String::new()
    }
}
#[cfg(target_arch = "wasm32")]
pub(crate) fn page_base() -> String {
    resolve_page_base(&crate::js::text(&crate::js::global(), "__PHONE_USE_STATIC_BASE__"), embedded())
}
#[cfg(target_arch = "wasm32")]
pub(crate) fn page_url(route: &str) -> String {
    format!("{}{route}", page_base())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn page_navigation_preserves_static_prefix_but_normalizes_relative_builds() {
        for base in ["", ".", "./", "/", "https://cdn/assets/"] {
            assert_eq!(resolve_page_base(base, false), "");
            assert_eq!(resolve_page_base(base, true), "/console");
        }
        assert_eq!(resolve_page_base("/iphone/", false), "/iphone");
    }
    #[test]
    fn generated_media_urls_do_not_repeat_the_mount() {
        for (base, expected) in [
            ("/console", "/console/api/sessions/s/preview/mjpeg/id"),
            ("https://host/console", "https://host/console/api/sessions/s/preview/mjpeg/id"),
        ] {
            for route in ["/api/sessions/s/preview/mjpeg/id", "/console/api/sessions/s/preview/mjpeg/id"] {
                assert_eq!(join_api_route(base, route), expected);
            }
        }
    }
    #[test]
    fn api_mount_is_independent_of_static_proxy_prefix() {
        for embedded in [false, true] {
            assert_eq!(resolve_base("", "https://host", embedded), if embedded { "/console" } else { "" });
            assert_eq!(
                resolve_base("https://host/", "https://host", embedded),
                if embedded { "https://host/console" } else { "https://host" }
            );
            assert_eq!(resolve_base("https://other/", "https://host", embedded), "https://other");
            assert_eq!(resolve_base("https://host/console/", "https://host", embedded), "https://host/console");
        }
    }
}
