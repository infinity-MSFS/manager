// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{LoginStarted, SessionState};
use tauri::State;
use tauri_plugin_opener::OpenerExt;

use super::{Args, Out};
use crate::presets::session_changed;
use crate::state::AppState;

#[tauri::command]
pub(crate) async fn auth_session(state: State<'_, AppState>) -> Out<cmd::AuthSession> {
    Ok(state.providers.identity.session().await)
}

#[tauri::command]
pub(crate) async fn auth_begin_login(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Out<cmd::AuthBeginLogin> {
    let url = state.providers.identity.begin_login().await?;
    if let Err(e) = app.opener().open_url(url.as_str(), None::<&str>) {
        tracing::warn!(error = %e, "could not open the system browser");
    }
    session_changed(&app, &SessionState::Pending);
    Ok(LoginStarted {
        authorize_url: url.into(),
    })
}

#[tauri::command]
pub(crate) async fn auth_logout(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Out<cmd::AuthLogout> {
    state.providers.identity.logout().await?;
    session_changed(&app, &SessionState::SignedOut);
    Ok(())
}

#[tauri::command]
pub(crate) async fn auth_password_login(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    args: Args<cmd::AuthPasswordLogin>,
) -> Out<cmd::AuthPasswordLogin> {
    let session = state
        .providers
        .identity
        .login_with_password(&args.email, &args.password)
        .await?;
    session_changed(&app, &session);
    Ok(session)
}

#[tauri::command]
pub(crate) async fn auth_signup(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    args: Args<cmd::AuthSignup>,
) -> Out<cmd::AuthSignup> {
    let session = state
        .providers
        .identity
        .signup(&args.email, &args.password)
        .await?;
    session_changed(&app, &session);
    Ok(session)
}

#[tauri::command]
pub(crate) async fn auth_request_password_reset(
    state: State<'_, AppState>,
    args: Args<cmd::AuthRequestPasswordReset>,
) -> Out<cmd::AuthRequestPasswordReset> {
    state.providers.identity.request_password_reset(&args).await
}

#[tauri::command]
pub(crate) async fn auth_cancel_login(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
) -> Out<cmd::AuthCancelLogin> {
    state.providers.identity.cancel_login().await;
    session_changed(&app, &state.providers.identity.session().await);
    Ok(())
}
