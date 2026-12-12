//! Transport-level policy for the local console and remote session routes.
use http::Method;
use phone_use_auth::Role;

/// Screens are JPEG; sniff the rare PNG/WebP frame instead of mislabelling it.
pub fn image_type(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.len() > 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/jpeg"
    }
}
/// Required authority is server policy; tokens and scoped capabilities stay in phone-use-auth.
pub fn role_allows(role: Role, required: Role) -> bool {
    role == Role::Owner || role == required || required == Role::View
}

/// This whitelist is bounded by the pre-F1 CONTROL_ACCESS_TOKEN overrides.
/// A named role never substitutes for a session-only execution or approval capability.
pub fn session_role_allowed(role: Role, method: &Method, route: &[&str]) -> bool {
    let required = match (method, route) {
        (&Method::GET, ["frame.jpg"]) => Role::View,
        (&Method::POST, ["tasks", _, "stop"]) => Role::Operate,
        (&Method::POST, ["tasks", _, "confirm"] | ["takeover", _, "resume" | "reconcile"]) => Role::Owner,
        _ => return false,
    };
    role_allows(role, required)
}

// Explicit grants for trusted in-process attachments only. A relay/WebSocket connection
// alone never makes a session local. Deletion and signing remain capability-only.
pub fn local_session_role(method: &Method, route: &[&str]) -> Option<Role> {
    match (method, route) {
        (&Method::GET, [] | ["screen" | "screen.jpg" | "frame.jpg" | "preview" | "diagnostics"]) => Some(Role::View),
        (&Method::GET | &Method::POST | &Method::DELETE, ["mcp"]) => Some(Role::Operate),
        (
            &Method::POST,
            ["command" | "tasks" | "messages" | "attachments" | "diagnostics" | "client-log"]
            | ["tasks", _, "stop" | "instruction"],
        ) => Some(Role::Operate),
        (&Method::DELETE, ["attachments", _]) => Some(Role::Operate),
        (&Method::POST, ["tasks", _, "confirm"] | ["takeover", _, "resume" | "reconcile"]) => Some(Role::Owner),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_command_grant_is_not_a_remote_session_grant() {
        let command = &["command"];
        assert_eq!(local_session_role(&Method::POST, command), Some(Role::Operate));
        assert_eq!(local_session_role(&Method::GET, command), None);
        for role in [Role::View, Role::Operate, Role::Owner] {
            assert!(!session_role_allowed(role, &Method::POST, command));
            assert_eq!(session_role_allowed(role, &Method::POST, &["tasks", "id", "confirm"]), role == Role::Owner);
        }
    }
}
