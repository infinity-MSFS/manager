// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use infinity_ipc::dto::{SessionState, UserProfile};
use infinity_ipc::{IpcError, IpcErrorCode, IpcResult};
use infinity_providers::{AccessToken, IdentityProvider};
use tokio::sync::Mutex;

use crate::pkce::{Pkce, random_token};
use crate::wire::{self, Tokens};
use crate::{AuthConfig, TokenStore};

const PENDING_TTL: Duration = Duration::from_secs(10 * 60);
const RESTORE_RETRY_MIN: Duration = Duration::from_secs(2);
const RESTORE_RETRY_MAX: Duration = Duration::from_secs(60);
/// Before a refresh that got no answer is sent once more. Short, to land
/// inside the identity provider's rotation overlap (if it allows one) in
/// case the answer was lost on the way back.
const REFRESH_RETRY: Duration = Duration::from_secs(1);
/// Longest an exiting app waits for a refresh in flight.
const SETTLE_TIMEOUT: Duration = Duration::from_secs(5);

/// Clones share one session.
#[derive(Debug, Clone)]
pub struct PkceIdentity {
    cfg: AuthConfig,
    http: reqwest::Client,
    store: Arc<dyn TokenStore>,
    state: Arc<Mutex<State>>,
    /// Held while a refresh is in flight, so concurrent callers wait for
    /// one refresh instead of each spending the refresh token. With
    /// rotation on, a second use of the same refresh token is a reuse and
    /// the identity provider revokes the whole session.
    refreshing: Arc<Mutex<()>>,
    /// The newest refresh token, while the store refuses to take it.
    unsaved: Arc<std::sync::Mutex<Option<String>>>,
}

#[derive(Debug, Default)]
struct State {
    pending: Option<Pending>,
    tokens: Option<Tokens>,
    profile: Option<UserProfile>,
    /// Bumped whenever the session is replaced or ended, so a refresh that
    /// started under an older session cannot write its tokens back.
    generation: u64,
}

impl State {
    fn sign_in(&mut self, tokens: Tokens, profile: UserProfile) -> SessionState {
        self.tokens = Some(tokens);
        self.profile = Some(profile.clone());
        self.generation += 1;
        SessionState::SignedIn { profile }
    }
}

#[derive(Debug)]
struct Pending {
    csrf: String,
    pkce: Pkce,
    started: tokio::time::Instant,
}

impl PkceIdentity {
    async fn fresh_token(&self) -> Option<AccessToken> {
        let state = self.state.lock().await;
        state
            .tokens
            .as_ref()
            .filter(|t| t.is_fresh())
            .map(|t| AccessToken::new(t.access_token.clone()))
    }

    pub fn new(cfg: AuthConfig, store: Arc<dyn TokenStore>) -> IpcResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| IpcError::internal(format!("http client: {e}")))?;
        Ok(Self {
            cfg,
            http,
            store,
            state: Arc::default(),
            refreshing: Arc::default(),
            unsaved: Arc::default(),
        })
    }

    /// Signs back in with the stored session. `Ok` is an answer: signed in,
    /// or nothing valid stored. `Err` means it could not be told (offline, a
    /// timeout, a locked credential store): the stored session is kept, and
    /// [`Self::restore_when_reachable`] can pick it up later in this run.
    pub async fn restore(&self) -> IpcResult<SessionState> {
        let _refreshing = self.refreshing.lock().await;
        let generation = {
            let state = self.state.lock().await;
            if let Some(profile) = &state.profile {
                // Signed in by hand in the meantime.
                return Ok(SessionState::SignedIn {
                    profile: profile.clone(),
                });
            }
            state.generation
        };
        let stored = self.newest_refresh_token().inspect_err(|e| {
            tracing::warn!(error = %e, "could not read stored session");
        })?;
        let Some(refresh_token) = stored else {
            return Ok(SessionState::SignedOut);
        };
        let tokens = match wire::refresh(&self.http, &self.cfg, &refresh_token).await {
            Ok(tokens) => tokens,
            // Only the identity provider turning the token down ends the
            // session. Offline, a timeout or a 5xx says nothing about it.
            Err(e) if e.code == IpcErrorCode::AuthExpired => {
                tracing::warn!(error = %e, "stored session no longer valid");
                *self.unsaved() = None;
                if let Err(e) = self.store.clear() {
                    tracing::warn!(error = %e, "could not clear stored session");
                }
                return Ok(SessionState::SignedOut);
            }
            Err(e) => {
                tracing::warn!(error = %e, "could not restore session; keeping it");
                return Err(e);
            }
        };
        // Rotation has spent the stored token: keep its replacement before
        // anything else can fail.
        {
            let state = self.state.lock().await;
            if state.generation != generation {
                return Ok(SessionState::SignedOut);
            }
            self.keep(&tokens);
        }
        let profile = wire::userinfo(&self.http, &self.cfg, &tokens.access_token)
            .await
            .inspect_err(|e| {
                tracing::warn!(error = %e, "could not load the profile; keeping the session");
            })?;
        let mut state = self.state.lock().await;
        if state.generation != generation {
            return Ok(SessionState::SignedOut);
        }
        Ok(state.sign_in(tokens, profile))
    }

    /// After [`Self::restore`] failed: tries again until there is an answer,
    /// so starting before the network is up does not cost a sign-in.
    pub async fn restore_when_reachable(&self) -> SessionState {
        let mut delay = RESTORE_RETRY_MIN;
        loop {
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(RESTORE_RETRY_MAX);
            match self.restore().await {
                Ok(_) => break,
                // Refused for a reason waiting does not change, such as a
                // blocked account.
                Err(e) if e.code == IpcErrorCode::AuthForbidden => break,
                Err(_) => {}
            }
        }
        // Not restore's own answer: a sign-in may be pending in the browser.
        self.session().await
    }

    /// Stores the newest refresh token. The one it replaces is already
    /// spent, so if the store refuses, it is held in memory instead.
    fn keep(&self, tokens: &Tokens) {
        let Some(rt) = &tokens.refresh_token else {
            return;
        };
        let unsaved = match self.store.save(rt) {
            Ok(()) => None,
            Err(e) => {
                tracing::warn!(error = %e, "could not store the rotated session");
                Some(rt.clone())
            }
        };
        *self.unsaved() = unsaved;
    }

    fn newest_refresh_token(&self) -> IpcResult<Option<String>> {
        let unsaved = self.unsaved().clone();
        match unsaved {
            Some(rt) => Ok(Some(rt)),
            None => self.store.load(),
        }
    }

    fn realm(&self) -> IpcResult<&str> {
        self.cfg.password_realm.as_deref().ok_or_else(|| {
            IpcError::new(
                IpcErrorCode::Unsupported,
                "email sign-in is not configured; continue in the browser",
            )
        })
    }

    fn unsaved(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.unsaved
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl IdentityProvider for PkceIdentity {
    fn is_callback(&self, url: &url::Url) -> bool {
        let expected = &self.cfg.redirect_uri;
        url.scheme() == expected.scheme()
            && url.host_str() == expected.host_str()
            && url.path() == expected.path()
    }

    async fn session(&self) -> SessionState {
        let state = self.state.lock().await;
        match (&state.profile, &state.pending) {
            (Some(profile), _) => SessionState::SignedIn {
                profile: profile.clone(),
            },
            (None, Some(p)) if p.started.elapsed() < PENDING_TTL => SessionState::Pending,
            _ => SessionState::SignedOut,
        }
    }

    async fn begin_login(&self) -> IpcResult<url::Url> {
        let pkce = Pkce::generate();
        let csrf = random_token();

        let mut url = self.cfg.endpoints.authorize.clone();
        {
            let mut q = url.query_pairs_mut();
            q.append_pair("response_type", "code")
                .append_pair("client_id", &self.cfg.client_id)
                .append_pair("redirect_uri", self.cfg.redirect_uri.as_str())
                .append_pair("scope", &self.cfg.scope)
                .append_pair("state", &csrf)
                .append_pair("code_challenge", &pkce.challenge)
                .append_pair("code_challenge_method", "S256");
            if let Some(aud) = &self.cfg.audience {
                q.append_pair("audience", aud);
            }
        }

        self.state.lock().await.pending = Some(Pending {
            csrf,
            pkce,
            started: tokio::time::Instant::now(),
        });
        Ok(url)
    }

    async fn complete_login(&self, callback: &url::Url) -> IpcResult<SessionState> {
        let params = Callback::parse(callback)?;
        let pending =
            self.state.lock().await.pending.take().ok_or_else(|| {
                IpcError::new(IpcErrorCode::AuthRequired, "no sign-in in progress")
            })?;
        if pending.started.elapsed() >= PENDING_TTL {
            return Err(IpcError::new(
                IpcErrorCode::AuthExpired,
                "sign-in timed out",
            ));
        }
        if params.state != pending.csrf {
            return Err(IpcError::new(
                IpcErrorCode::AuthForbidden,
                "sign-in state mismatch",
            ));
        }
        // A restore or refresh of the previous session finishes first, so it
        // cannot store its token over this one's.
        let _refreshing = self.refreshing.lock().await;
        let tokens =
            wire::exchange_code(&self.http, &self.cfg, &params.code, &pending.pkce.verifier)
                .await?;
        let profile = wire::userinfo(&self.http, &self.cfg, &tokens.access_token).await?;
        let mut state = self.state.lock().await;
        self.keep(&tokens);
        Ok(state.sign_in(tokens, profile))
    }

    async fn logout(&self) -> IpcResult<()> {
        let refresh_token = {
            let mut state = self.state.lock().await;
            let rt = state.tokens.take().and_then(|t| t.refresh_token);
            *state = State {
                generation: state.generation + 1,
                ..State::default()
            };
            rt
        };
        *self.unsaved() = None;
        self.store.clear()?;
        if let Some(rt) = refresh_token
            && let Err(e) = wire::revoke(&self.http, &self.cfg, &rt).await
        {
            tracing::warn!(code = %e.code, "token revocation failed");
        }
        Ok(())
    }

    async fn access_token(&self) -> IpcResult<AccessToken> {
        if let Some(token) = self.fresh_token().await {
            return Ok(token);
        }
        self.refresh(false).await
    }

    async fn renew(&self) -> IpcResult<()> {
        self.refresh(true).await.map(drop)
    }

    fn password_login(&self) -> bool {
        self.cfg.password_realm.is_some()
    }

    async fn login_with_password(&self, email: &str, password: &str) -> IpcResult<SessionState> {
        let realm = self.realm()?;
        // As in `complete_login`: a refresh of the previous session finishes
        // first, so it cannot store its token over this one's.
        let _refreshing = self.refreshing.lock().await;
        let tokens = wire::password_grant(&self.http, &self.cfg, realm, email.trim(), password)
            .await
            .inspect_err(|e| tracing::info!(code = %e.code, "email sign-in refused"))?;
        let profile = wire::userinfo(&self.http, &self.cfg, &tokens.access_token).await?;
        let mut state = self.state.lock().await;
        // A browser sign-in left open is now moot.
        state.pending = None;
        self.keep(&tokens);
        Ok(state.sign_in(tokens, profile))
    }

    async fn signup(&self, email: &str, password: &str) -> IpcResult<SessionState> {
        let realm = self.realm()?;
        wire::signup(&self.http, &self.cfg, realm, email.trim(), password).await?;
        self.login_with_password(email, password).await
    }

    async fn request_password_reset(&self, email: &str) -> IpcResult<()> {
        let realm = self.realm()?;
        wire::request_password_reset(&self.http, &self.cfg, realm, email.trim()).await
    }

    async fn cancel_login(&self) {
        self.state.lock().await.pending = None;
    }

    async fn settle(&self) {
        let Ok(_refreshing) = tokio::time::timeout(SETTLE_TIMEOUT, self.refreshing.lock()).await
        else {
            tracing::warn!("exiting with a token refresh still in flight");
            return;
        };
        // Last chance for a token the store refused earlier.
        let unsaved = self.unsaved().clone();
        if let Some(rt) = unsaved
            && let Err(e) = self.store.save(&rt)
        {
            tracing::warn!(error = %e, "exiting without storing the session");
        }
    }
}

impl PkceIdentity {
    /// Spends the refresh token for a new access token. Without `force`, a
    /// token another caller refreshed while we waited is used instead.
    ///
    /// Runs as its own task: a caller that times out or is cancelled must
    /// not drop the answer, which holds the only valid refresh token.
    async fn refresh(&self, force: bool) -> IpcResult<AccessToken> {
        let this = self.clone();
        tokio::spawn(async move { this.refresh_now(force).await })
            .await
            .map_err(|e| IpcError::internal(format!("token refresh: {e}")))?
    }

    async fn refresh_now(&self, force: bool) -> IpcResult<AccessToken> {
        let _refreshing = self.refreshing.lock().await;
        // Whoever held the gate before us may have refreshed already.
        let (generation, refresh_token) = {
            let state = self.state.lock().await;
            match &state.tokens {
                Some(t) if !force && t.is_fresh() => {
                    return Ok(AccessToken::new(t.access_token.clone()));
                }
                Some(t) => (state.generation, t.refresh_token.clone()),
                None => (state.generation, None),
            }
        };
        let refresh_token = refresh_token
            .ok_or_else(|| IpcError::new(IpcErrorCode::AuthRequired, "not signed in"))?;
        // Another process sharing the store may have rotated the token
        // since we read it; ours would then be a reuse. The store has the
        // newest.
        let refresh_token = match self.newest_refresh_token() {
            Ok(Some(newest)) => newest,
            _ => refresh_token,
        };

        let mut answer = wire::refresh(&self.http, &self.cfg, &refresh_token).await;
        if matches!(&answer, Err(e) if e.code == IpcErrorCode::NetworkUnreachable) {
            tokio::time::sleep(REFRESH_RETRY).await;
            answer = wire::refresh(&self.http, &self.cfg, &refresh_token).await;
        }
        let tokens = answer.inspect_err(|e| tracing::warn!(error = %e, "token refresh failed"))?;
        let mut state = self.state.lock().await;
        if state.generation != generation {
            // Signed out (or in as someone else) while refreshing: these
            // tokens belong to a session that no longer exists.
            return Err(IpcError::new(IpcErrorCode::AuthRequired, "not signed in"));
        }
        self.keep(&tokens);
        let access = AccessToken::new(tokens.access_token.clone());
        // What the account may use rides the access token, and a renewal is
        // how a purchase made while signed in arrives. The profile is what
        // every ownership check reads (the gauge link's, for the aircraft's
        // DRM), so it follows the token: left as it was at sign-in, a product
        // bought this session stayed "not owned" in the sim until the manager
        // was restarted.
        if let Some(profile) = state.profile.as_mut() {
            profile.permissions = wire::token_permissions(&tokens.access_token);
        }
        state.tokens = Some(tokens);
        Ok(access)
    }
}

#[derive(Debug)]
struct Callback {
    code: String,
    state: String,
}

impl Callback {
    fn parse(url: &url::Url) -> IpcResult<Self> {
        let (mut code, mut state, mut error, mut description) = (None, None, None, None);
        for (k, v) in url.query_pairs() {
            match k.as_ref() {
                "code" => code = Some(v.into_owned()),
                "state" => state = Some(v.into_owned()),
                "error" => error = Some(v.into_owned()),
                "error_description" => description = Some(v.into_owned()),
                _ => {}
            }
        }
        if let Some(error) = error {
            return Err(IpcError::new(
                IpcErrorCode::AuthForbidden,
                description.unwrap_or_else(|| error.clone()),
            )
            .with_details(serde_json::json!({ "error": error })));
        }
        match (code, state) {
            (Some(code), Some(state)) => Ok(Self { code, state }),
            _ => Err(IpcError::new(
                IpcErrorCode::AuthRequired,
                "callback is missing code or state",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Endpoints, MemoryStore};

    fn provider() -> PkceIdentity {
        let cfg = AuthConfig {
            endpoints: Endpoints::auth0("example.auth0.com").unwrap(),
            client_id: "client".into(),
            audience: Some("https://api.example.com".into()),
            redirect_uri: url::Url::parse("infinity-manager://auth/callback").unwrap(),
            scope: AuthConfig::DEFAULT_SCOPE.into(),
            password_realm: Some("Username-Password-Authentication".into()),
        };
        PkceIdentity::new(cfg, Arc::new(MemoryStore::default())).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn password_login_sends_the_password_realm_grant() {
        let (token_url, _hits, requests) = recording_token_server();
        let mut p = provider();
        p.cfg.endpoints.token = token_url;
        // Userinfo is unreachable here, so only the grant itself is checked.
        let _ = p.login_with_password(" pilot@example.com ", "hunter2").await;
        let requests = requests.lock().unwrap();
        assert!(requests[0].contains("password-realm"));
        assert!(requests[0].contains("username=pilot%40example.com"));
        assert!(requests[0].contains("realm=Username-Password-Authentication"));
        assert!(requests[0].contains("audience="));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn wrong_password_is_forbidden_with_a_readable_message() {
        let mut p = provider();
        p.cfg.endpoints.token = failing_token_server(
            "403 Forbidden",
            r#"{"error":"invalid_grant","error_description":"Wrong email or password."}"#,
        );
        let err = p.login_with_password("a@b.c", "nope").await.unwrap_err();
        assert_eq!(err.code, IpcErrorCode::AuthForbidden);
        assert_eq!(err.message, "Wrong email or password.");
        assert_eq!(p.session().await, SessionState::SignedOut);
        // A refused password never touches the stored session.
        assert_eq!(p.store.load().unwrap(), None);
    }

    #[tokio::test]
    async fn without_a_realm_password_login_is_unsupported() {
        let mut p = provider();
        p.cfg.password_realm = None;
        assert!(!p.password_login());
        let err = p.login_with_password("a@b.c", "x").await.unwrap_err();
        assert_eq!(err.code, IpcErrorCode::Unsupported);
    }

    #[tokio::test]
    async fn cancel_login_drops_the_pending_browser_login() {
        let p = provider();
        p.begin_login().await.unwrap();
        p.cancel_login().await;
        assert_eq!(p.session().await, SessionState::SignedOut);
    }

    #[tokio::test]
    async fn begin_login_builds_pkce_url_and_goes_pending() {
        let p = provider();
        let url = p.begin_login().await.unwrap();
        let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
        assert_eq!(url.host_str(), Some("example.auth0.com"));
        assert_eq!(q["code_challenge_method"], "S256");
        assert_eq!(q["client_id"], "client");
        assert!(q.contains_key("state"));
        assert_eq!(p.session().await, SessionState::Pending);
    }

    #[tokio::test]
    async fn mismatched_state_is_rejected_and_consumes_pending() {
        let p = provider();
        p.begin_login().await.unwrap();
        let cb = url::Url::parse("infinity-manager://auth/callback?code=c&state=forged").unwrap();
        let err = p.complete_login(&cb).await.unwrap_err();
        assert_eq!(err.code, IpcErrorCode::AuthForbidden);
        assert_eq!(p.session().await, SessionState::SignedOut);
    }

    /// A token endpoint that counts refreshes and answers each with a new
    /// rotated refresh token, after a delay so callers overlap.
    fn token_server() -> (url::Url, Arc<std::sync::atomic::AtomicUsize>) {
        let (url, hits, _requests) = recording_token_server();
        (url, hits)
    }

    /// [`token_server`], also keeping each request as it was received.
    fn recording_token_server() -> (
        url::Url,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::Mutex<Vec<String>>>,
    ) {
        use std::io::{Read, Write};
        use std::sync::atomic::Ordering;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = url::Url::parse(&format!("http://{addr}/oauth/token")).unwrap();
        let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = hits.clone();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                // The form may arrive after the headers.
                let mut request = String::new();
                let mut buf = [0u8; 4096];
                while !request.contains("grant_type=") {
                    match stream.read(&mut buf) {
                        Ok(read) if read > 0 => {
                            request.push_str(&String::from_utf8_lossy(&buf[..read]));
                        }
                        _ => break,
                    }
                }
                seen.lock().unwrap().push(request);
                std::thread::sleep(Duration::from_millis(150));
                let body = format!(
                    r#"{{"access_token":"access-{n}","refresh_token":"refresh-{n}","expires_in":3600}}"#
                );
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, hits, requests)
    }

    /// A second launch restores the session (rotating the stored token)
    /// and hands over to the running instance, whose own copy is now spent.
    #[tokio::test(flavor = "multi_thread")]
    async fn refresh_spends_the_token_another_process_stored() {
        let (token_url, _hits, requests) = recording_token_server();
        let mut p = provider();
        p.cfg.endpoints.token = token_url;
        p.state.lock().await.tokens = Some(expired("spent-here"));
        p.store.save("rotated-elsewhere").unwrap();

        assert_eq!(p.access_token().await.unwrap().expose(), "access-1");
        let requests = requests.lock().unwrap();
        assert!(requests[0].contains("refresh_token=rotated-elsewhere"));
        assert!(!requests[0].contains("spent-here"));
    }

    /// Every request gets `status` and `body`.
    fn failing_token_server(status: &'static str, body: &'static str) -> url::Url {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url::Url::parse(&format!("http://{addr}/oauth/token")).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restore_keeps_the_session_unless_it_was_rejected() {
        let mut p = provider();
        p.store.save("refresh-0").unwrap();
        let unreachable = IpcErrorCode::NetworkUnreachable;
        for (status, body, code) in [
            ("503 Service Unavailable", "", unreachable),
            // A firewall or captive portal, not the identity provider.
            ("403 Forbidden", "<html>blocked</html>", unreachable),
            (
                "403 Forbidden",
                r#"{"error":"unauthorized","error_description":"user is blocked"}"#,
                IpcErrorCode::AuthForbidden,
            ),
        ] {
            p.cfg.endpoints.token = failing_token_server(status, body);
            assert_eq!(p.restore().await.unwrap_err().code, code, "{status} {body}");
            assert_eq!(p.store.load().unwrap().as_deref(), Some("refresh-0"));
        }

        p.cfg.endpoints.token = failing_token_server(
            "403 Forbidden",
            r#"{"error":"invalid_grant","error_description":"Unknown or invalid refresh token."}"#,
        );
        assert_eq!(p.restore().await.unwrap(), SessionState::SignedOut);
        assert_eq!(p.store.load().unwrap(), None);
    }

    /// Answers `failures` requests with a 503, then serves both the token
    /// and the userinfo endpoint.
    fn recovering_server(failures: usize) -> url::Url {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let Ok(mut stream) = stream else { return };
                let mut request = String::new();
                let mut buf = [0u8; 4096];
                // The form may arrive after the headers.
                while !request.contains("grant_type=") && !request.starts_with("GET ") {
                    match stream.read(&mut buf) {
                        Ok(read) if read > 0 => {
                            request.push_str(&String::from_utf8_lossy(&buf[..read]));
                        }
                        _ => break,
                    }
                }
                let (status, body) = if n < failures {
                    ("503 Service Unavailable", "")
                } else {
                    (
                        "200 OK",
                        r#"{"access_token":"a","refresh_token":"refresh-1","expires_in":3600,"sub":"u"}"#,
                    )
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url::Url::parse(&format!("http://{addr}/")).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_failed_restore_recovers_in_the_same_run() {
        let mut p = provider();
        let url = recovering_server(2);
        p.cfg.endpoints.token = url.clone();
        p.cfg.endpoints.userinfo = url;
        p.store.save("refresh-0").unwrap();

        p.restore().await.unwrap_err();
        assert_eq!(p.session().await, SessionState::SignedOut);
        assert!(matches!(
            p.restore_when_reachable().await,
            SessionState::SignedIn { .. }
        ));
        assert_eq!(p.store.load().unwrap().as_deref(), Some("refresh-1"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_cancelled_caller_does_not_lose_the_rotated_token() {
        let (token_url, _hits) = token_server();
        let mut p = provider();
        p.cfg.endpoints.token = token_url;
        p.state.lock().await.tokens = Some(expired("refresh-0"));
        p.store.save("refresh-0").unwrap();

        // The server takes 150 ms to answer.
        tokio::time::timeout(Duration::from_millis(50), p.access_token())
            .await
            .unwrap_err();
        p.settle().await;
        assert_eq!(p.store.load().unwrap().as_deref(), Some("refresh-1"));
    }

    /// Holds a token it will not replace.
    #[derive(Debug)]
    struct ReadOnlyStore;

    impl TokenStore for ReadOnlyStore {
        fn load(&self) -> IpcResult<Option<String>> {
            Ok(Some("refresh-0".into()))
        }
        fn save(&self, _: &str) -> IpcResult<()> {
            Err(IpcError::internal("read only"))
        }
        fn clear(&self) -> IpcResult<()> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_token_the_store_refused_is_still_the_next_one_spent() {
        let (token_url, _hits, requests) = recording_token_server();
        let mut p = provider();
        p.cfg.endpoints.token = token_url;
        p.store = Arc::new(ReadOnlyStore);
        p.state.lock().await.tokens = Some(expired("refresh-0"));

        p.renew().await.unwrap();
        p.renew().await.unwrap();
        let requests = requests.lock().unwrap();
        assert!(requests[0].contains("refresh_token=refresh-0"));
        assert!(requests[1].contains("refresh_token=refresh-1"));
    }

    fn expired(refresh: &str) -> Tokens {
        Tokens {
            access_token: "stale".into(),
            refresh_token: Some(refresh.into()),
            expires_at: 0,
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_callers_share_one_refresh() {
        let (token_url, hits) = token_server();
        let mut p = provider();
        p.cfg.endpoints.token = token_url;
        p.state.lock().await.tokens = Some(expired("refresh-0"));
        let p = Arc::new(p);

        let calls: Vec<_> = (0..5)
            .map(|_| {
                let p = p.clone();
                tokio::spawn(async move { p.access_token().await })
            })
            .collect();
        for call in calls {
            assert_eq!(call.await.unwrap().unwrap().expose(), "access-1");
        }
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(p.store.load().unwrap().as_deref(), Some("refresh-1"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn renew_replaces_a_fresh_token() {
        let (token_url, hits) = token_server();
        let mut p = provider();
        p.cfg.endpoints.token = token_url;
        p.state.lock().await.tokens = Some(Tokens {
            expires_at: wire::now() + 3600,
            ..expired("refresh-0")
        });

        // Fresh: plain access_token reuses it and spends nothing.
        p.access_token().await.unwrap();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);

        p.renew().await.unwrap();
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(p.access_token().await.unwrap().expose(), "access-1");
        assert_eq!(p.store.load().unwrap().as_deref(), Some("refresh-1"));
    }

    /// A token server whose access token is a JWT carrying `permissions`.
    fn permissions_token_server(permissions: &'static str) -> url::Url {
        use base64::Engine;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = String::new();
                let mut buf = [0u8; 4096];
                while !request.contains("grant_type=") {
                    match stream.read(&mut buf) {
                        Ok(read) if read > 0 => {
                            request.push_str(&String::from_utf8_lossy(&buf[..read]));
                        }
                        _ => break,
                    }
                }
                let claims = URL_SAFE_NO_PAD
                    .encode(format!(r#"{{"sub":"u","permissions":{permissions}}}"#));
                let body = format!(
                    r#"{{"access_token":"h.{claims}.s","refresh_token":"refresh-1","expires_in":3600}}"#
                );
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        url::Url::parse(&format!("http://{addr}/oauth/token")).unwrap()
    }

    /// A product bought while signed in: the renewed token carries it, and
    /// the session's profile — what ownership is read from — must too.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_renewal_brings_the_profile_the_tokens_permissions() {
        let mut p = provider();
        p.cfg.endpoints.token = permissions_token_server(r#"["channel:beta","bought-today"]"#);
        p.state.lock().await.sign_in(
            expired("refresh-0"),
            UserProfile {
                subject: "u".into(),
                name: None,
                email: None,
                picture: None,
                permissions: vec!["channel:beta".into()],
            },
        );

        p.renew().await.unwrap();

        let SessionState::SignedIn { profile } = p.session().await else {
            panic!("the renewal signed the session out");
        };
        assert_eq!(profile.permissions, ["channel:beta", "bought-today"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn refresh_finishing_after_logout_is_discarded() {
        let (token_url, _hits) = token_server();
        let mut p = provider();
        p.cfg.endpoints.token = token_url;
        p.cfg.endpoints.revoke = None;
        p.state.lock().await.tokens = Some(expired("refresh-0"));
        let p = Arc::new(p);

        let refreshing = tokio::spawn({
            let p = p.clone();
            async move { p.access_token().await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        p.logout().await.unwrap();

        let err = refreshing.await.unwrap().unwrap_err();
        assert_eq!(err.code, IpcErrorCode::AuthRequired);
        assert!(p.state.lock().await.tokens.is_none());
        assert_eq!(p.store.load().unwrap(), None, "no token written back");
    }

    #[test]
    fn server_error_in_callback_is_forbidden() {
        let cb = url::Url::parse(
            "infinity-manager://auth/callback?error=access_denied&error_description=nope",
        )
        .unwrap();
        let err = Callback::parse(&cb).unwrap_err();
        assert_eq!(err.code, IpcErrorCode::AuthForbidden);
        assert_eq!(err.message, "nope");
    }
}
