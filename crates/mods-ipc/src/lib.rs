// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! IPC contract of the `infinity-mods` plugin: the Mod Manager.
//!
//! The manager finds `mod.toml` mods (in the sim's Community folders and in
//! its own `mods` folder), keeps which are enabled and in what order, and
//! holds that set on the aircraft over the modding API
//! ([`infinity_mod_protocol`], re-exported as [`protocol`]). This crate is
//! what the page sees of it: one [`ModsView`], and the few commands that
//! change it.
//!
//! Shared by the plugin (native) and the UI (wasm32), so it holds plain data
//! only. Nothing here asks for an account: mods are for everyone, and what a
//! user may change is the aircraft's to say, never the manager's.

pub use infinity_mod_protocol as protocol;

use infinity_ipc::define_commands;
use protocol::{ApplyReply, HostState, ModStatus, StatusReason};
use serde::{Deserialize, Serialize};

define_commands! {
    plugin = "infinity-mods";

    /// Everything the Mods page draws.
    mods_view => ModsViewGet(()) -> ModsView;
    /// Scans the mod folders again and re-sends the wanted set.
    mods_rescan => ModsRescan(()) -> ModsView;
    /// Enables or disables one copy of a mod. Enabling a copy whose id
    /// another copy has enabled moves the id to this copy.
    mods_set_enabled => ModsSetEnabled(SetEnabledArgs) -> ModsView;
    /// The mod ids in the order they are applied; the earlier holds an entry
    /// two mods both write. Ids it leaves out keep their place behind it.
    mods_set_order => ModsSetOrder(Vec<String>) -> ModsView;
    /// Opens a folder in Explorer: the manager's own mods folder, or the
    /// folder of the found mod with this key.
    mods_open_folder => ModsOpenFolder(Option<String>) -> ();
}

/// Where a mod was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// A folder directly inside a sim's Community folder.
    Community,
    /// A folder inside the manager's own `mods` folder.
    Manager,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetEnabledArgs {
    /// [`ModCard::key`].
    pub key: String,
    pub enabled: bool,
}

/// How far the manager has got to the aircraft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Link {
    /// The bridge could not be opened (the port is taken).
    Down,
    /// Nothing is connected: the sim is not running the aircraft.
    Waiting,
    /// The sim's bridge is connected but the aircraft has not answered yet.
    Connecting,
    /// The aircraft answered `mod_hello`.
    Answered,
}

/// The aircraft, as its last `mod_hello` and `mod_status` described it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AircraftStatus {
    /// `dc10`, `kc10` or `md10`.
    pub module: String,
    pub variant: Option<String>,
    pub host: HostState,
    pub paid: bool,
    pub modded: bool,
    pub schema_rev: u32,
    pub api_minor: u32,
    /// Why it last said something of its own, if it has.
    pub last_reason: Option<StatusReason>,
    /// A `rebuild` param is waiting for the aircraft to be built.
    pub pending_rebuild: bool,
}

/// What the manager found wrong with one path BEFORE sending, against the
/// aircraft's live schema. Advisory: the mod is sent anyway, because the
/// aircraft is the authority and a held path lands later.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Issue {
    pub path: String,
    pub kind: IssueKind,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueKind {
    /// No such entry in the loaded aircraft.
    UnknownPath,
    /// The entry exists but a manifest cannot write it (not a `param`).
    NotAParam,
    /// A number for a boolean, and so on.
    WrongKind,
    /// Outside the entry's `[min, max]`.
    OutOfRange,
    /// Malformed (a table with `x` not increasing, a non-finite number).
    BadValue,
    /// Needs Paid, not verified for this user: HELD by the aircraft until it
    /// is, not refused.
    NeedsPaid,
    /// Not available to this user for another reason.
    Unavailable,
}

impl IssueKind {
    /// Whether the aircraft will refuse the whole changeset for it (`false`
    /// for a path it holds and applies later).
    #[must_use]
    pub fn refuses(self) -> bool {
        !matches!(self, Self::NeedsPaid)
    }
}

/// The aircraft's answer to this mod's last `mod_apply`, or why there was
/// none.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum Answer {
    /// The aircraft answered the changeset: accepted, or rejected with the
    /// problems it names.
    Replied { reply: ApplyReply },
    /// The aircraft refused the command itself (`CODE: detail`).
    Refused { code: String, detail: String },
    /// The mod does not target the loaded module, so nothing was sent.
    NotTargeted { module: String },
}

/// The mod's `[mod]` table, as the page shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub authors: Vec<String>,
    pub description: String,
    pub homepage: Option<String>,
    /// The modules it is for; empty for all of them.
    pub modules: Vec<String>,
    /// Params and faults across every module.
    pub params: usize,
    pub faults: usize,
}

/// One mod folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModCard {
    /// Stable for the folder: its path.
    pub key: String,
    pub folder: String,
    pub source: Source,
    /// `None` when the manifest could not be used; `error` says why.
    pub info: Option<ModInfo>,
    pub error: Option<String>,
    /// This copy is enabled.
    pub enabled: bool,
    /// Another folder carries a mod with the same id.
    pub duplicate: bool,
    /// Another copy of this id is the enabled one.
    pub shadowed: bool,
    /// Whether it targets the loaded module; `None` with no aircraft.
    pub targets_loaded: Option<bool>,
    /// Checked against the live schema; `None` until there is one.
    pub issues: Option<Vec<Issue>>,
    pub answer: Option<Answer>,
}

/// Everything the Mods page draws.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModsView {
    pub link: Link,
    /// The last thing that stopped the manager reaching the aircraft (a
    /// relay timeout, `LOCKED`), for the header.
    pub link_error: Option<String>,
    pub aircraft: Option<AircraftStatus>,
    /// Entries in the schema the manager holds.
    pub schema_entries: Option<usize>,
    /// Found mods, in apply order; unusable manifests last.
    pub mods: Vec<ModCard>,
    /// Mods the aircraft holds that this manager did not load (code mods,
    /// other clients), from `mod_query`. Read-only.
    pub others: Vec<ModStatus>,
    /// The folders scanned.
    pub roots: Vec<String>,
    /// The manager's own mods folder.
    pub manager_dir: String,
    /// Seconds since the manager last heard the aircraft.
    pub last_contact_s: Option<u64>,
}

#[cfg(test)]
mod tests {
    use infinity_ipc::Command;

    #[test]
    fn commands_are_namespaced_to_the_plugin() {
        assert_eq!(super::PLUGIN, "infinity-mods");
        assert_eq!(super::ModsViewGet::NAME, "plugin:infinity-mods|mods_view");
        assert_eq!(super::ALL.len(), 5);
    }

    #[test]
    fn an_answer_carries_the_protocols_own_reply() -> Result<(), serde_json::Error> {
        let a = super::Answer::Replied {
            reply: super::ApplyReply {
                accepted: true,
                seq: 3,
                ..Default::default()
            },
        };
        let text = serde_json::to_string(&a)?;
        assert!(text.contains(r#""type":"replied""#), "{text}");
        assert_eq!(serde_json::from_str::<super::Answer>(&text)?, a);
        Ok(())
    }
}
