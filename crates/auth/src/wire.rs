// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use infinity_ipc::dto::UserProfile;
use infinity_ipc::{IpcError, IpcErrorCode, IpcResult};
use serde::Deserialize;

use crate::AuthConfig;

#[derive(Debug, Clone)]
pub(crate) struct Tokens {
    pub(crate) access_token: String,
    pub(crate) refresh_token: Option<String>,
    pub(crate) expires_at: u64,
}

impl Tokens {
    pub(crate) fn is_fresh(&self) -> bool {
        now() + 60 < self.expires_at
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
}

#[derive(Deserialize)]
struct OAuthError {
    error: String,
    #[serde(default)]
    error_description: String,
}

pub(crate) async fn exchange_code(
    http: &reqwest::Client,
    cfg: &AuthConfig,
    code: &str,
    verifier: &str,
) -> IpcResult<Tokens> {
    let form = [
        ("grant_type", "authorization_code"),
        ("client_id", cfg.client_id.as_str()),
        ("code", code),
        ("code_verifier", verifier),
        ("redirect_uri", cfg.redirect_uri.as_str()),
    ];
    token_request(http, cfg, &form, IpcErrorCode::AuthForbidden).await
}

pub(crate) async fn refresh(
    http: &reqwest::Client,
    cfg: &AuthConfig,
    refresh_token: &str,
) -> IpcResult<Tokens> {
    let form = [
        ("grant_type", "refresh_token"),
        ("client_id", cfg.client_id.as_str()),
        ("refresh_token", refresh_token),
    ];
    let mut tokens = token_request(http, cfg, &form, IpcErrorCode::AuthExpired).await?;
    tokens
        .refresh_token
        .get_or_insert_with(|| refresh_token.to_owned());
    Ok(tokens)
}

async fn token_request(
    http: &reqwest::Client,
    cfg: &AuthConfig,
    form: &[(&str, &str)],
    rejected: IpcErrorCode,
) -> IpcResult<Tokens> {
    let resp = http
        .post(cfg.endpoints.token.clone())
        .form(form)
        .send()
        .await
        .map_err(network)?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        let oauth = serde_json::from_str::<OAuthError>(&body).ok();
        // Only `invalid_grant` says the grant itself is no good. Another
        // OAuth error is a refusal the grant may outlive, and a 4xx without
        // one came from something in between (a proxy, a captive portal).
        let code = match (status.as_u16(), &oauth) {
            (429, _) => IpcErrorCode::RateLimited,
            (400 | 401 | 403, Some(e)) if e.error == "invalid_grant" => rejected,
            (400 | 401 | 403, Some(_)) => IpcErrorCode::AuthForbidden,
            _ => IpcErrorCode::NetworkUnreachable,
        };
        let reason = oauth.as_ref().map_or_else(String::new, |e| {
            format!(": {} ({})", e.error, e.error_description)
        });
        let (error, description) = oauth.map_or((None, None), |e| {
            (Some(e.error), Some(e.error_description))
        });
        return Err(
            IpcError::new(code, format!("token endpoint returned {status}{reason}"))
                .with_details(serde_json::json!({
                    "body": body,
                    "error": error,
                    "error_description": description,
                })),
        );
    }
    let body = resp.bytes().await.map_err(network)?;
    let raw: TokenResponse = serde_json::from_slice(&body)
        .map_err(|e| IpcError::internal(format!("token response: {e}")))?;
    Ok(Tokens {
        access_token: raw.access_token,
        refresh_token: raw.refresh_token,
        expires_at: now() + raw.expires_in,
    })
}

/// Email and password sign-in against [`AuthConfig::password_realm`]
/// (Auth0's password-realm grant). Errors carry a message fit to show as
/// it is; the password is never part of one.
pub(crate) async fn password_grant(
    http: &reqwest::Client,
    cfg: &AuthConfig,
    realm: &str,
    email: &str,
    password: &str,
) -> IpcResult<Tokens> {
    let mut form = vec![
        ("grant_type", PASSWORD_REALM_GRANT),
        ("client_id", cfg.client_id.as_str()),
        ("username", email),
        ("password", password),
        ("realm", realm),
        ("scope", cfg.scope.as_str()),
    ];
    if let Some(aud) = &cfg.audience {
        form.push(("audience", aud.as_str()));
    }
    token_request(http, cfg, &form, IpcErrorCode::AuthForbidden)
        .await
        .map_err(password_error)
}

const PASSWORD_REALM_GRANT: &str = "http://auth0.com/oauth/grant-type/password-realm";

/// Rewrites a refused password sign-in into words for the sign-in form.
fn password_error(e: IpcError) -> IpcError {
    let detail = |key: &str| {
        e.details
            .as_ref()
            .and_then(|d| d.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let description = detail("error_description").filter(|d| !d.trim().is_empty());
    let message = match detail("error").as_deref() {
        Some("invalid_grant") => description.unwrap_or_else(|| WRONG_CREDENTIALS.to_owned()),
        Some("too_many_attempts") => "Too many sign-in attempts. Check your email for an \
            unblock link, or try again later."
            .to_owned(),
        Some("mfa_required") => "This account uses two-step sign-in. Continue in your \
            browser instead."
            .to_owned(),
        Some("unauthorized_client" | "unsupported_grant_type") => {
            "Email sign-in isn't available right now. Continue in your browser instead."
                .to_owned()
        }
        Some(_) => description.unwrap_or_else(|| "Sign-in was refused.".to_owned()),
        None if e.code == IpcErrorCode::RateLimited => {
            "Too many sign-in attempts. Try again in a minute.".to_owned()
        }
        None if e.code == IpcErrorCode::NetworkUnreachable => {
            "Couldn't reach the sign-in service. Check your connection.".to_owned()
        }
        None => return e,
    };
    let code = e.code;
    IpcError::new(code, message).with_details(e.details.unwrap_or_default())
}

const WRONG_CREDENTIALS: &str = "Wrong email or password.";

/// Creates an account with email and password in the realm's database
/// connection. Does not sign in.
pub(crate) async fn signup(
    http: &reqwest::Client,
    cfg: &AuthConfig,
    realm: &str,
    email: &str,
    password: &str,
) -> IpcResult<()> {
    let endpoint = cfg
        .endpoints
        .signup
        .clone()
        .ok_or_else(|| IpcError::new(IpcErrorCode::Unsupported, "sign-up is not available"))?;
    let body = serde_json::json!({
        "client_id": cfg.client_id,
        "email": email,
        "password": password,
        "connection": realm,
    });
    let resp = http
        .post(endpoint)
        .json(&body)
        .send()
        .await
        .map_err(network)?;
    let status = resp.status();
    if status.is_success() {
        return Ok(());
    }
    let text = resp.text().await.unwrap_or_default();
    Err(signup_error(status, &text))
}

fn signup_error(status: reqwest::StatusCode, body: &str) -> IpcError {
    #[derive(Deserialize, Default)]
    struct Raw {
        #[serde(default)]
        code: String,
        #[serde(default)]
        name: String,
        #[serde(default)]
        description: serde_json::Value,
        #[serde(default)]
        message: String,
    }
    if status.as_u16() == 429 {
        return IpcError::new(
            IpcErrorCode::RateLimited,
            "Too many attempts. Try again in a minute.",
        );
    }
    let raw: Raw = serde_json::from_str(body).unwrap_or_default();
    let message = if raw.code == "invalid_password" || raw.name == "PasswordStrengthError" {
        "That password is too weak. Use a longer one with a mix of letters, numbers and \
         symbols."
            .to_owned()
    } else if raw.code == "user_exists" || raw.code == "invalid_signup" {
        "Couldn't create that account. If you already have one, sign in or reset your \
         password."
            .to_owned()
    } else if let Some(d) = raw.description.as_str().filter(|d| !d.trim().is_empty()) {
        d.to_owned()
    } else if !raw.message.trim().is_empty() {
        raw.message
    } else {
        format!("Sign-up failed ({status}).")
    };
    let code = if status.is_client_error() {
        IpcErrorCode::ValidationFailed
    } else {
        IpcErrorCode::NetworkUnreachable
    };
    IpcError::new(code, message).with_details(serde_json::json!({ "code": raw.code }))
}

/// Asks the identity provider to email a password reset link. It answers
/// the same whether or not the address has an account.
pub(crate) async fn request_password_reset(
    http: &reqwest::Client,
    cfg: &AuthConfig,
    realm: &str,
    email: &str,
) -> IpcResult<()> {
    let endpoint = cfg.endpoints.change_password.clone().ok_or_else(|| {
        IpcError::new(IpcErrorCode::Unsupported, "password reset is not available")
    })?;
    let body = serde_json::json!({
        "client_id": cfg.client_id,
        "email": email,
        "connection": realm,
    });
    let resp = http
        .post(endpoint)
        .json(&body)
        .send()
        .await
        .map_err(network)?;
    let status = resp.status();
    if status.is_success() {
        Ok(())
    } else if status.as_u16() == 429 {
        Err(IpcError::new(
            IpcErrorCode::RateLimited,
            "Too many attempts. Try again in a minute.",
        ))
    } else {
        Err(IpcError::new(
            IpcErrorCode::NetworkUnreachable,
            format!("Couldn't send the reset email ({status})."),
        ))
    }
}

pub(crate) async fn userinfo(
    http: &reqwest::Client,
    cfg: &AuthConfig,
    access_token: &str,
) -> IpcResult<UserProfile> {
    #[derive(Deserialize)]
    struct Raw {
        sub: String,
        name: Option<String>,
        email: Option<String>,
        picture: Option<String>,
    }

    let resp = http
        .get(cfg.endpoints.userinfo.clone())
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(network)?;
    let status = resp.status();
    if !status.is_success() {
        let code = if status == reqwest::StatusCode::UNAUTHORIZED {
            IpcErrorCode::AuthExpired
        } else {
            IpcErrorCode::AuthForbidden
        };
        return Err(IpcError::new(code, format!("userinfo returned {status}")));
    }
    let raw: Raw = resp
        .json()
        .await
        .map_err(|e| IpcError::internal(format!("userinfo response: {e}")))?;
    Ok(UserProfile {
        subject: raw.sub,
        name: raw.name,
        email: raw.email,
        picture: raw.picture,
        permissions: token_permissions(access_token),
    })
}

pub(crate) fn token_permissions(access_token: &str) -> Vec<String> {
    #[derive(Deserialize)]
    struct Claims {
        #[serde(default)]
        permissions: Vec<String>,
    }
    access_token
        .split('.')
        .nth(1)
        .and_then(|payload| URL_SAFE_NO_PAD.decode(payload).ok())
        .and_then(|bytes| serde_json::from_slice::<Claims>(&bytes).ok())
        .map(|c| c.permissions)
        .unwrap_or_default()
}

pub(crate) async fn revoke(
    http: &reqwest::Client,
    cfg: &AuthConfig,
    refresh_token: &str,
) -> IpcResult<()> {
    let Some(endpoint) = &cfg.endpoints.revoke else {
        return Ok(());
    };
    let form = [
        ("client_id", cfg.client_id.as_str()),
        ("token", refresh_token),
    ];
    let resp = http
        .post(endpoint.clone())
        .form(&form)
        .send()
        .await
        .map_err(network)?;
    if resp.status().is_success() {
        Ok(())
    } else {
        Err(IpcError::new(
            IpcErrorCode::AuthForbidden,
            format!("revoke returned {}", resp.status()),
        ))
    }
}

fn network(e: reqwest::Error) -> IpcError {
    IpcError::new(IpcErrorCode::NetworkUnreachable, e.to_string())
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_permissions_claim() {
        let payload =
            URL_SAFE_NO_PAD.encode(br#"{"sub":"u","permissions":["developer","channel:beta"]}"#);
        let token = format!("h.{payload}.s");
        assert_eq!(token_permissions(&token), ["developer", "channel:beta"]);
        assert!(token_permissions("not-a-jwt").is_empty());
    }

    fn refused(error: &str, description: &str) -> IpcError {
        IpcError::new(IpcErrorCode::AuthForbidden, "token endpoint returned 403").with_details(
            serde_json::json!({ "error": error, "error_description": description }),
        )
    }

    #[test]
    fn password_errors_read_as_sentences() {
        assert_eq!(
            password_error(refused("invalid_grant", "")).message,
            WRONG_CREDENTIALS
        );
        assert_eq!(
            password_error(refused("invalid_grant", "Wrong email or password.")).message,
            "Wrong email or password."
        );
        assert!(
            password_error(refused("mfa_required", "Multifactor authentication required"))
                .message
                .contains("browser")
        );
        assert!(
            password_error(refused("unauthorized_client", "Grant type not allowed"))
                .message
                .contains("browser")
        );
        let offline = IpcError::new(IpcErrorCode::NetworkUnreachable, "dns error");
        assert!(password_error(offline).message.contains("connection"));
    }

    #[test]
    fn signup_errors_read_as_sentences() {
        let weak = signup_error(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"name":"PasswordStrengthError","code":"invalid_password","description":{"rules":[]}}"#,
        );
        assert!(weak.message.contains("too weak"));
        let taken = signup_error(
            reqwest::StatusCode::BAD_REQUEST,
            r#"{"code":"invalid_signup","description":"Invalid sign up"}"#,
        );
        assert!(taken.message.contains("already have one"));
        let limited = signup_error(reqwest::StatusCode::TOO_MANY_REQUESTS, "");
        assert_eq!(limited.code, IpcErrorCode::RateLimited);
    }
}
