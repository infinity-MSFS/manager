// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! ACARS account persistence: follows every `acars.account` an aircraft
//! pushes on any bridge, saves the callsign, network and credentials the user
//! typed into the aircraft's EFB, and hands them back when the aircraft next
//! loads. The rule itself is [`infinity_persistence::acars::observe`]; this
//! module only runs it. `equipment`'s shape, for its reasons: it lives in
//! the backend, so the account is restored and remembered whether or not the
//! manager's window is open.
//!
//! The callsign and the network are saved in `<app_data>/acars/<ns>.json`. The
//! Hoppie logon code and the SayIntentions API key are credentials (the user's
//! account on each network) and are kept in the OS keyring under the app's
//! identifier, never on disk and never in a log line. If the keyring cannot be
//! reached they are simply not remembered: they are not written anywhere else
//! instead.
//!
//! The aircraft's event name is dotted so that `forward_bridges` does not
//! pass it to the UI (`BridgeEvent::channel`): the snapshot carries the
//! credentials while a choice waits to be saved.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use infinity_bridge::{BridgeManager, DEFAULT_CMD_TIMEOUT};
use infinity_persistence::AcarsStore;
use infinity_persistence::acars::{AcarsProfile, Account, Observed, observe};
use tokio::sync::Mutex;
use tokio::sync::broadcast::error::RecvError;

pub(crate) const ACCOUNT_EVENT: &str = "acars.account";
pub(crate) const APPLY: &str = "acars_account_apply";

/// An apply that has not landed is not re-sent sooner than this. The
/// aircraft re-pushes every 2 s until it lands, and a slow module must not
/// be handed a second one while it is still answering the first.
const APPLY_RETRY: Duration = Duration::from_secs(6);

/// The keyring entries' names, each followed by `-<namespace>`.
const HOPPIE_LOGON: &str = "acars-logon";
const SAYINTENTIONS_KEY: &str = "acars-sayintentions-key";

/// Starts following `bridges`.
pub(crate) fn start(app: &tauri::AppHandle, bridges: &BridgeManager, store: Arc<AcarsStore>) {
    let mut events = bridges.subscribe();
    let bridges = bridges.clone();
    let identifier = app.config().identifier.clone();
    let attempts: Arc<Mutex<HashMap<String, Instant>>> = Arc::default();
    tauri::async_runtime::spawn(async move {
        loop {
            let event = match events.recv().await {
                Ok(e) => e,
                Err(RecvError::Lagged(n)) => {
                    tracing::debug!(skipped = n, "acars: events lagged");
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            if event.name != ACCOUNT_EVENT {
                continue;
            }
            let Some(seen) = Observed::parse(&event.data) else {
                continue;
            };
            let ns = event.namespace;
            let saved = load(&store, &identifier, &ns).await;
            let observation = observe(&saved, &seen);
            if let Some(account) = &observation.save {
                save(&store, &identifier, &ns, account).await;
            }
            let Some(account) = observation.send else {
                attempts.lock().await.remove(&ns);
                continue;
            };
            {
                let mut a = attempts.lock().await;
                if a.get(&ns).is_some_and(|t| t.elapsed() < APPLY_RETRY) {
                    continue;
                }
                a.insert(ns.clone(), Instant::now());
            }
            let bridges = bridges.clone();
            tauri::async_runtime::spawn(async move {
                tracing::info!(namespace = ns, ?account, "acars: sending the saved account");
                // Retried on a later push once APPLY_RETRY has passed.
                if let Err(e) = bridges
                    .command(&ns, APPLY, account.restore_payload(), DEFAULT_CMD_TIMEOUT)
                    .await
                {
                    tracing::warn!(namespace = ns, error = %e, "acars: account not delivered");
                }
            });
        }
    });
}

/// The saved account: the callsign and network from the store, the credentials
/// from the keyring. A part that cannot be read is empty, or not said.
async fn load(store: &AcarsStore, identifier: &str, namespace: &str) -> Account {
    let profile = match store.load(namespace).await {
        Ok(profile) => profile,
        Err(e) => {
            tracing::warn!(namespace, error = %e, "acars: could not read the saved account");
            AcarsProfile::default()
        }
    };
    Account {
        callsign: profile.callsign,
        network: profile.network,
        logon: read_credential(identifier, HOPPIE_LOGON, namespace).unwrap_or_default(),
        sayintentions_key: read_credential(identifier, SAYINTENTIONS_KEY, namespace),
    }
}

async fn save(store: &AcarsStore, identifier: &str, namespace: &str, account: &Account) {
    let profile = AcarsProfile {
        callsign: account.callsign.clone(),
        network: account.network.clone(),
    };
    match store.save(namespace, &profile).await {
        Ok(true) => tracing::info!(
            namespace,
            callsign = profile.callsign,
            network = profile.network,
            "acars: account saved"
        ),
        Ok(false) => {}
        Err(e) => tracing::warn!(namespace, error = %e, "acars: could not save the account"),
    }
    write_credential(identifier, HOPPIE_LOGON, namespace, &account.logon);
    if let Some(key) = &account.sayintentions_key {
        write_credential(identifier, SAYINTENTIONS_KEY, namespace, key);
    }
}

/// A credential from the keyring, empty when it holds none. `None` when the
/// keyring could not be read.
fn read_credential(identifier: &str, name: &str, namespace: &str) -> Option<String> {
    match credential_entry(identifier, name, namespace).and_then(|e| e.get_password()) {
        Ok(credential) => Some(credential),
        Err(keyring::Error::NoEntry) => Some(String::new()),
        Err(e) => {
            tracing::warn!(namespace, name, error = %e, "acars: could not read the keyring");
            None
        }
    }
}

/// `credential` into the keyring, or out of it when empty: the user removed it.
fn write_credential(identifier: &str, name: &str, namespace: &str, credential: &str) {
    let written = credential_entry(identifier, name, namespace).and_then(|entry| {
        if credential.is_empty() {
            match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(e) => Err(e),
            }
        } else {
            entry.set_password(credential)
        }
    });
    if let Err(e) = written {
        tracing::warn!(namespace, name, error = %e, "acars: could not write the keyring");
    }
}

fn credential_entry(
    identifier: &str,
    name: &str,
    namespace: &str,
) -> Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new(identifier, &format!("{name}-{namespace}"))
}
