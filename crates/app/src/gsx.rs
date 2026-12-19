// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Keeps the installed aeroplanes' GSX scripts in GSX's own folder: at
//! startup, after each install, and out again with the package.
//!
//! The file work, and why GSX needs the copy, is in
//! [`infinity_installer::gsx`]; this module only decides when it runs. GSX
//! reads a script as it loads an aeroplane, so a change is in force from the
//! next load.

use std::path::PathBuf;
use std::sync::Arc;

use infinity_installer::gsx::{self, Placed, Script, USER_FOLDER};
use infinity_ipc::dto::InstalledPackage;
use infinity_persistence::InstalledStore;
use tauri::Manager;
use tokio::sync::Mutex;

/// One pass at a time, so two triggers never write the same file.
static PASS: Mutex<()> = Mutex::const_new(());

/// Every installed package: once at startup, after each job (an update, a
/// repair), and after an uninstall, for an aeroplane two packages bring.
pub(crate) fn apply(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let (Some(folder), Some(registry)) =
            (user_folder(&app), app.try_state::<Arc<InstalledStore>>())
        else {
            return;
        };
        let installed = match registry.list().await {
            Ok(installed) => installed,
            Err(e) => {
                tracing::warn!(code = %e.code, "could not read installed products for GSX");
                return;
            }
        };
        let _one_at_a_time = PASS.lock().await;
        let done = tauri::async_runtime::spawn_blocking(move || {
            for package in &installed {
                for script in carried(package) {
                    place(&folder, &script);
                }
            }
        })
        .await;
        if let Err(e) = done {
            tracing::warn!(error = %e, "placing the GSX scripts failed");
        }
    });
}

/// The scripts `package` carries, read before it is uninstalled.
pub(crate) async fn before_uninstall(package: &InstalledPackage) -> Vec<Script> {
    let package = package.clone();
    tauri::async_runtime::spawn_blocking(move || carried(&package))
        .await
        .unwrap_or_default()
}

/// Takes the scripts of an uninstalled package out of GSX's folder.
pub(crate) async fn after_uninstall(app: &tauri::AppHandle, scripts: Vec<Script>) {
    let Some(folder) = user_folder(app).filter(|_| !scripts.is_empty()) else {
        return;
    };
    {
        let _one_at_a_time = PASS.lock().await;
        let done = tauri::async_runtime::spawn_blocking(move || {
            for script in &scripts {
                match gsx::remove(&folder, script) {
                    Ok(true) => {
                        tracing::info!(airplane = script.airplane, "GSX script removed");
                    }
                    Ok(false) => {}
                    Err(e) => {
                        tracing::warn!(airplane = script.airplane, error = %e, "could not remove the GSX script");
                    }
                }
            }
        })
        .await;
        if let Err(e) = done {
            tracing::warn!(error = %e, "removing the GSX scripts failed");
        }
    }
    apply(app);
}

/// GSX's folder, there or not. The roaming AppData on Windows, where GSX is.
fn user_folder(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path().data_dir().ok().map(|d| d.join(USER_FOLDER))
}

fn carried(package: &InstalledPackage) -> Vec<Script> {
    gsx::scripts(&PathBuf::from(&package.path)).unwrap_or_else(|e| {
        tracing::warn!(product = package.product_id, error = %e, "could not read the package's GSX script");
        Vec::new()
    })
}

fn place(folder: &std::path::Path, script: &Script) {
    let airplane = &script.airplane;
    match gsx::place(folder, script) {
        Ok(Some(Placed::Written)) => tracing::info!(airplane, "GSX script placed"),
        Ok(Some(Placed::Theirs)) => {
            tracing::info!(
                airplane,
                "the GSX script there is the user's own; left alone"
            );
        }
        Ok(Some(Placed::UpToDate) | None) => {}
        Err(e) => tracing::warn!(airplane, error = %e, "could not place the GSX script"),
    }
}
