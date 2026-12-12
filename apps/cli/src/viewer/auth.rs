//! Shared native authentication; preserve the viewer CLI’s data-directory API.
pub use phone_use_auth::viewer::{add, get, load, remove, renew};
pub use phone_use_auth::{Auth, LoginError, OWNER, Role, Scope, Verdict, Who, form_token, login_page, tokens_file};

#[cfg(test)]
pub use phone_use_auth::Entry;
