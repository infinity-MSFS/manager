// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use async_trait::async_trait;
use infinity_ipc::{IpcError, IpcErrorCode, IpcResult};
use infinity_ipc::dto::SessionState;

#[async_trait]
pub trait IdentityProvider: Send + Sync + std::fmt::Debug {
    fn available(&self) -> bool {
        true
    }

    fn is_callback(&self, _url: &url::Url) -> bool {
        false
    }
    async fn session(&self) -> SessionState;
    async fn begin_login(&self) -> IpcResult<url::Url>;
    async fn complete_login(&self, callback: &url::Url) -> IpcResult<SessionState>;
    async fn logout(&self) -> IpcResult<()>;
    async fn access_token(&self) -> IpcResult<AccessToken>;
    /// Replaces the access token now, even if the cached one is still
    /// fresh, so claims granted since it was issued (a purchase, a role)
    /// apply without signing out and in. One token-endpoint call; callers
    /// throttle. Providers without renewable sessions do nothing.
    async fn renew(&self) -> IpcResult<()> {
        Ok(())
    }
    /// Waits, briefly, for a token refresh in flight. Call before the
    /// process exits: one cut off after the identity provider answered
    /// loses the rotated token, and with it the session.
    async fn settle(&self) {}

    /// Whether this identity takes an email and password in the app, as
    /// well as the browser sign-in.
    fn password_login(&self) -> bool {
        false
    }
    /// Signs in with an email and password without leaving the app.
    async fn login_with_password(&self, _email: &str, _password: &str) -> IpcResult<SessionState> {
        Err(unsupported("email sign-in"))
    }
    /// Creates an account, then signs in to it.
    async fn signup(&self, _email: &str, _password: &str) -> IpcResult<SessionState> {
        Err(unsupported("sign-up"))
    }
    /// Emails a password reset link to `email`.
    async fn request_password_reset(&self, _email: &str) -> IpcResult<()> {
        Err(unsupported("password reset"))
    }
    /// Abandons a browser sign-in that has not come back yet.
    async fn cancel_login(&self) {}
}

fn unsupported(what: &str) -> IpcError {
    IpcError::new(
        IpcErrorCode::Unsupported,
        format!("{what} is not available in this build"),
    )
}

#[derive(Clone)]
pub struct AccessToken(String);

impl AccessToken {
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for AccessToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AccessToken(<redacted>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_never_prints_the_token() {
        let token = AccessToken::new("eyJsecret");
        assert!(!format!("{token:?}").contains("eyJsecret"));
    }
}
