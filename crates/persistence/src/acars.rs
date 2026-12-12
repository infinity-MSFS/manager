// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The saved ACARS account, per bridge namespace: `<app_data>/acars/<ns>.json`.
//!
//! The aircraft's ACARS link needs the user's callsign, the network they chose
//! (Hoppie or SayIntentions) and that network's credential: a Hoppie logon
//! code or a SayIntentions API key. They are typed into the aircraft's EFB;
//! this is what remembers them between flights, as [`crate::equipment`]
//! remembers the fit. [`observe`] is the whole rule, kept pure so it is
//! testable without a sim: fed every `acars.account` snapshot the aircraft
//! pushes, it says what to save and what to send back.
//!
//! The file holds the CALLSIGN and the NETWORK only. The logon code and the
//! API key are credentials and go in the OS keyring, which the app owns
//! (`infinity-app`'s `acars`), so [`Account`] is what the rule works on and
//! [`AcarsProfile`] what reaches disk.

use std::fmt;
use std::path::{Path, PathBuf};

use infinity_ipc::{IpcError, IpcErrorCode, IpcResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::atomic::{read_json_or_default, write_json};

/// What is written to disk. Never a credential.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AcarsProfile {
    pub callsign: String,
    /// [`Account::network`]. `None` in a file from before there was a choice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network: Option<String>,
}

#[derive(Debug)]
pub struct AcarsStore {
    dir: PathBuf,
    write: Mutex<()>,
}

impl AcarsStore {
    pub fn new(app_data: &Path) -> Self {
        Self {
            dir: app_data.join("acars"),
            write: Mutex::new(()),
        }
    }

    fn path(&self, namespace: &str) -> IpcResult<PathBuf> {
        let ok = !namespace.is_empty()
            && namespace
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !ok {
            return Err(IpcError::new(
                IpcErrorCode::ValidationFailed,
                format!("not a bridge namespace: {namespace:?}"),
            ));
        }
        Ok(self.dir.join(format!("{namespace}.json")))
    }

    pub async fn load(&self, namespace: &str) -> IpcResult<AcarsProfile> {
        read_json_or_default(&self.path(namespace)?).await
    }

    /// Writes `profile` if it differs from what is saved. Whether it wrote.
    pub async fn save(&self, namespace: &str, profile: &AcarsProfile) -> IpcResult<bool> {
        let path = self.path(namespace)?;
        let _guard = self.write.lock().await;
        let current: AcarsProfile = read_json_or_default(&path).await?;
        if &current == profile {
            return Ok(false);
        }
        write_json(&path, profile).await?;
        Ok(true)
    }
}

/// A callsign, the network in use and each network's credential.
///
/// An empty string is "none". `None` is "not said": by an aircraft or a saved
/// file from before there was a choice of network, or by a keyring that could
/// not be read.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Account {
    pub callsign: String,
    /// The aircraft's own key for it, `hoppie` or `sayintentions`. Kept as the
    /// aircraft spells it: the aircraft is what knows which networks exist.
    pub network: Option<String>,
    /// The Hoppie logon code.
    pub logon: String,
    /// The SayIntentions API key.
    pub sayintentions_key: Option<String>,
}

impl Account {
    /// The `acars_account_apply` that hands this account to the aircraft.
    ///
    /// As the acknowledgement of a save it must carry EVERY field of the
    /// account: the aircraft compares it with its own, and one that differs is
    /// not an acknowledgement, so it goes on pushing the credentials.
    pub fn restore_payload(&self) -> Value {
        let mut payload = json!({
            "callsign": self.callsign,
            "logon": self.logon,
            "restore": true,
        });
        // Left out when not known: without a `network` the aircraft keeps the
        // one it is on.
        if let Some(network) = &self.network {
            payload["network"] = json!(network);
        }
        if let Some(key) = &self.sayintentions_key {
            payload["sayintentionsKey"] = json!(key);
        }
        payload
    }
}

/// Never a credential: this type ends up in `tracing` fields.
impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("callsign", &self.callsign)
            .field("network", &self.network)
            .field("logon_set", &!self.logon.is_empty())
            .field(
                "sayintentions_key_set",
                &self.sayintentions_key.as_ref().map(|k| !k.is_empty()),
            )
            .finish()
    }
}

/// The parts of an `acars.account` snapshot persistence reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// `default`, `restore` or `select`.
    pub origin: String,
    pub restored: bool,
    /// The aircraft's account. It has no credentials unless `origin` is
    /// `select`: the aircraft sends them only when there is a user's choice
    /// to save.
    pub account: Account,
}

impl Observed {
    /// `None` unless the snapshot is from an aircraft that carries ACARS.
    pub fn parse(snapshot: &Value) -> Option<Self> {
        let o = snapshot.as_object()?;
        if o.get("fitted").and_then(Value::as_bool) != Some(true) {
            return None;
        }
        let said = |key: &str| o.get(key).and_then(Value::as_str).map(str::to_owned);
        let text = |key: &str| said(key).unwrap_or_default();
        Some(Self {
            origin: text("origin"),
            restored: o.get("restored").and_then(Value::as_bool) == Some(true),
            account: Account {
                callsign: text("callsign"),
                network: said("network"),
                logon: text("logon"),
                sayintentions_key: said("sayintentionsKey"),
            },
        })
    }
}

/// What to do about one snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Observation {
    /// Save this account: the user's choice, when it differs from `saved`.
    pub save: Option<Account>,
    /// Send `acars_account_apply` with this account's
    /// [`Account::restore_payload`].
    pub send: Option<Account>,
}

/// The persistence rule, applied to every snapshot the aircraft pushes.
///
/// * A fresh aircraft (`restored: false`) is sent the saved account — an
///   empty one when nothing is saved: it still has to hear that the restore
///   happened, or it would ask on every push. Nothing it reports is recorded
///   until that has landed.
/// * A USER change (`origin: select`, typed into the EFB) is saved, and the
///   same account is sent back as a restore. That is the acknowledgement:
///   the aircraft stops pushing the credentials once it has it. An aircraft
///   from before the choice of network says nothing of the network or the
///   SayIntentions key, and what is saved of them stands.
/// * Anything else (`restore`, `default`) is not a choice and is ignored.
pub fn observe(saved: &Account, seen: &Observed) -> Observation {
    if !seen.restored {
        return Observation {
            save: None,
            send: Some(saved.clone()),
        };
    }
    if seen.origin != "select" {
        return Observation::default();
    }
    let mut chosen = seen.account.clone();
    chosen.network = chosen.network.or_else(|| saved.network.clone());
    chosen.sayintentions_key = chosen
        .sayintentions_key
        .or_else(|| saved.sayintentions_key.clone());
    Observation {
        save: (chosen != *saved).then(|| chosen.clone()),
        send: Some(chosen),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An account that says nothing of the network or the SayIntentions key.
    fn account(callsign: &str, logon: &str) -> Account {
        Account {
            callsign: callsign.into(),
            logon: logon.into(),
            ..Account::default()
        }
    }

    /// An `acars.account` with a user's choice in it.
    fn choice(network: &str, logon: &str, key: &str) -> Value {
        json!({ "fitted": true, "origin": "select", "restored": true, "callsign": "FDX123",
            "network": network, "logon": logon, "sayintentionsKey": key })
    }

    /// The aircraft's test of an acknowledgement (`AccountLink::apply`): its
    /// own account came back. A field the apply leaves out reads as empty, a
    /// `network` it leaves out as the one in use.
    fn acknowledges(apply: &Value, pushed: &Value) -> bool {
        let same = |key: &str| apply[key].as_str().unwrap_or_default() == pushed[key];
        apply["restore"] == true
            && ["callsign", "logon", "sayintentionsKey"]
                .into_iter()
                .all(same)
            && (apply.get("network").is_none() || same("network"))
    }

    /// What `observe` says of `snapshot`.
    fn observed(saved: &Account, snapshot: &Value) -> Observation {
        observe(
            saved,
            &Observed::parse(snapshot).expect("a fitted aircraft"),
        )
    }

    fn seen(origin: &str, restored: bool, callsign: &str, logon: &str) -> Observed {
        Observed {
            origin: origin.into(),
            restored,
            account: account(callsign, logon),
        }
    }

    #[test]
    fn a_fresh_aircraft_is_sent_the_saved_account_and_what_it_reports_is_not_recorded() {
        let saved = account("FDX123", "Code1");
        let o = observe(&saved, &seen("default", false, "", ""));
        assert_eq!(o.send, Some(saved.clone()));
        assert_eq!(o.save, None);
        // Even a choice is not recorded before the restore has landed.
        let o = observe(&saved, &seen("select", false, "NEW1", "Other"));
        assert_eq!(o.save, None);
        assert_eq!(o.send, Some(saved));
    }

    #[test]
    fn with_nothing_saved_the_restore_is_still_sent_empty() {
        let o = observe(&Account::default(), &seen("default", false, "", ""));
        assert_eq!(o.send, Some(Account::default()));
    }

    #[test]
    fn a_users_choice_is_saved_and_acknowledged() {
        let saved = account("FDX123", "Code1");
        let o = observe(&saved, &seen("select", true, "FDX456", "Code1"));
        assert_eq!(o.save, Some(account("FDX456", "Code1")));
        assert_eq!(o.send, Some(account("FDX456", "Code1")));
        // The re-push of a choice already saved writes nothing, and is
        // acknowledged again in case the first acknowledgement was lost.
        let o = observe(
            &account("FDX456", "Code1"),
            &seen("select", true, "FDX456", "Code1"),
        );
        assert_eq!(o.save, None);
        assert!(o.send.is_some());
    }

    #[test]
    fn removing_the_logon_code_is_a_choice_too() {
        let o = observe(
            &account("FDX123", "Code1"),
            &seen("select", true, "FDX123", ""),
        );
        assert_eq!(o.save, Some(account("FDX123", "")));
    }

    #[test]
    fn each_network_is_saved_acknowledged_and_restored_on_the_next_flight() {
        for (network, logon, key) in [
            ("hoppie", "Code1", ""),
            ("sayintentions", "", "Key1"),
            // Each keeps its own credential, whichever is in use.
            ("hoppie", "Code1", "Key1"),
            ("sayintentions", "Code1", "Key1"),
        ] {
            let pushed = choice(network, logon, key);
            let o = observed(&Account::default(), &pushed);
            let saved = o.save.expect("a choice is saved");
            assert_eq!(saved.network.as_deref(), Some(network));
            assert_eq!(saved.logon, logon);
            assert_eq!(saved.sayintentions_key.as_deref(), Some(key));
            let apply = o.send.expect("and acknowledged").restore_payload();
            assert!(acknowledges(&apply, &pushed), "{network}: {apply}");

            // Pushed again: nothing to write, and the same acknowledgement.
            let o = observed(&saved, &pushed);
            assert_eq!(o.save, None);
            assert_eq!(o.send.map(|a| a.restore_payload()), Some(apply.clone()));

            // The next flight's fresh module is on its default network.
            let fresh = json!({ "fitted": true, "origin": "default", "restored": false,
                "callsign": "", "network": "hoppie" });
            let o = observed(&saved, &fresh);
            assert_eq!(o.save, None);
            assert_eq!(o.send.map(|a| a.restore_payload()), Some(apply));
        }
    }

    #[test]
    fn changing_only_the_network_or_only_its_key_is_a_choice() {
        let first = choice("hoppie", "Code1", "Key1");
        let saved = observed(&Account::default(), &first).save.expect("saved");
        for changed in [
            choice("sayintentions", "Code1", "Key1"),
            choice("hoppie", "Code1", "Key2"),
            // The user removed the key.
            choice("hoppie", "Code1", ""),
        ] {
            let o = observed(&saved, &changed);
            assert_eq!(o.save, o.send);
            let apply = o.send.expect("acknowledged").restore_payload();
            assert!(acknowledges(&apply, &changed), "{apply}");
        }
    }

    #[test]
    fn an_acknowledgement_without_the_key_would_not_be_one() {
        // What the manager sent before it knew of the second network.
        let apply = json!({ "callsign": "FDX123", "logon": "Code1", "restore": true });
        assert!(acknowledges(&apply, &choice("hoppie", "Code1", "")));
        assert!(!acknowledges(&apply, &choice("hoppie", "Code1", "Key1")));
    }

    #[test]
    fn an_aircraft_from_before_the_networks_does_not_wipe_what_is_saved_of_them() {
        let saved = observed(
            &Account::default(),
            &choice("sayintentions", "Code1", "Key1"),
        )
        .save
        .expect("saved");
        let o = observe(&saved, &seen("select", true, "FDX456", "Code2"));
        let kept = Account {
            callsign: "FDX456".into(),
            logon: "Code2".into(),
            ..saved
        };
        assert_eq!(o.save, Some(kept.clone()));
        assert_eq!(o.send, Some(kept));
    }

    #[test]
    fn a_restore_and_the_defaults_are_not_choices() {
        let saved = account("FDX123", "Code1");
        for origin in ["restore", "default", ""] {
            let o = observe(&saved, &seen(origin, true, "FDX123", ""));
            assert_eq!(o, Observation::default(), "{origin}");
        }
    }

    #[test]
    fn parse_needs_an_aircraft_that_carries_acars() {
        let ok = json!({ "fitted": true, "origin": "select", "restored": true,
            "callsign": "FDX123", "logon": "Code1" });
        assert_eq!(
            Observed::parse(&ok),
            Some(seen("select", true, "FDX123", "Code1"))
        );
        let both = Observed::parse(&choice("sayintentions", "Code1", "Key1"));
        assert_eq!(
            both.map(|o| o.account),
            Some(Account {
                network: Some("sayintentions".into()),
                sayintentions_key: Some("Key1".into()),
                ..account("FDX123", "Code1")
            })
        );
        // The logon is absent unless there is a choice to save.
        let quiet =
            json!({ "fitted": true, "origin": "restore", "restored": true, "callsign": "FDX123" });
        assert_eq!(
            Observed::parse(&quiet),
            Some(seen("restore", true, "FDX123", ""))
        );
        for bad in [
            json!({ "fitted": false, "origin": "default", "restored": false, "callsign": "" }),
            json!({ "origin": "select" }),
            json!("text"),
        ] {
            assert_eq!(Observed::parse(&bad), None, "{bad}");
        }
    }

    #[test]
    fn an_account_never_prints_a_credential() {
        let seen = Observed::parse(&choice("sayintentions", "S3cretCode", "S3cretKey"))
            .expect("a fitted aircraft");
        let o = observe(&Account::default(), &seen);
        for text in [format!("{seen:?}"), format!("{o:?}")] {
            assert!(text.contains("FDX123") && text.contains("sayintentions"));
            assert!(!text.contains("S3cret"), "{text}");
        }
    }

    #[tokio::test]
    async fn the_store_round_trips_writes_only_a_change_and_rejects_bad_namespaces() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let store = AcarsStore::new(dir.path());
        assert_eq!(store.load("dc10").await.ok(), Some(AcarsProfile::default()));
        for network in ["hoppie", "sayintentions"] {
            let profile = AcarsProfile {
                callsign: "FDX123".into(),
                network: Some(network.into()),
            };
            assert_eq!(store.save("dc10", &profile).await.ok(), Some(true));
            assert_eq!(store.save("dc10", &profile).await.ok(), Some(false));
            assert_eq!(store.load("dc10").await.ok(), Some(profile));
        }
        assert!(store.load("../x").await.is_err());
    }

    #[tokio::test]
    async fn an_account_saved_before_the_networks_still_restores() {
        let dir = tempfile::tempdir().expect("a temp dir");
        std::fs::create_dir(dir.path().join("acars")).expect("the store's dir");
        // That manager's file, as it wrote it.
        std::fs::write(
            dir.path().join("acars/dc10.json"),
            "{\n  \"callsign\": \"FDX123\"\n}",
        )
        .expect("the saved file");
        let profile = AcarsStore::new(dir.path()).load("dc10").await.ok();
        assert_eq!(
            profile,
            Some(AcarsProfile {
                callsign: "FDX123".into(),
                network: None,
            })
        );
        // No `network`: the aircraft keeps its default, which is Hoppie.
        assert_eq!(
            account("FDX123", "Code1").restore_payload(),
            json!({ "callsign": "FDX123", "logon": "Code1", "restore": true })
        );
    }
}
