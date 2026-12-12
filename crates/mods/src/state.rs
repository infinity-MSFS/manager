// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! What the user chose, on disk at `<app data>/mods/state.json`: which mods
//! are enabled and the order they are applied in.
//!
//! Keyed by MOD ID, not folder, so a mod updated into a new folder keeps its
//! place. When two folders carry the same id only one copy can be enabled;
//! `chosen` remembers which.
//!
//! Order matters because the aircraft refuses a second mod writing an entry
//! another mod holds (`CONFLICT`, never last-writer-wins): mods are applied
//! in this order, so the earlier one holds the entry.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::scan::FoundMod;

pub(crate) const STATE_FILE: &str = "state.json";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct UserState {
    /// Mod id → enabled. A mod first seen is added disabled.
    pub enabled: BTreeMap<String, bool>,
    /// Every mod id seen, in apply order.
    pub order: Vec<String>,
    /// Mod id → the key (folder) of the copy the user enabled, for an id
    /// more than one folder carries.
    pub chosen: BTreeMap<String, String>,
}

impl UserState {
    pub(crate) fn path(mods_dir: &Path) -> PathBuf {
        mods_dir.join(STATE_FILE)
    }

    /// The saved state; the defaults when there is none. An unreadable file
    /// is moved aside rather than failing the Mod Manager over it.
    pub(crate) fn load(mods_dir: &Path) -> Self {
        let path = Self::path(mods_dir);
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "mods: state unreadable");
                return Self::default();
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "mods: state corrupt, moved aside");
                let _ = std::fs::rename(&path, path.with_extension("json.corrupt"));
                Self::default()
            }
        }
    }

    /// Writes it through a temporary file, so a crash never leaves half.
    pub(crate) fn save(&self, mods_dir: &Path) -> Result<(), String> {
        let path = Self::path(mods_dir);
        std::fs::create_dir_all(mods_dir).map_err(|e| format!("{}: {e}", mods_dir.display()))?;
        let json = serde_json::to_vec_pretty(self).map_err(|e| format!("encode state: {e}"))?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Records mods seen for the first time: disabled, at the end of the
    /// order. Whether anything changed (and so wants saving).
    pub(crate) fn adopt(&mut self, found: &[FoundMod]) -> bool {
        let mut changed = false;
        for id in found.iter().filter_map(FoundMod::id) {
            if !self.order.iter().any(|o| o == id) {
                self.order.push(id.to_owned());
                changed = true;
            }
            if !self.enabled.contains_key(id) {
                self.enabled.insert(id.to_owned(), false);
                changed = true;
            }
        }
        changed
    }

    pub(crate) fn is_enabled(&self, id: &str) -> bool {
        self.enabled.get(id).copied().unwrap_or(false)
    }

    /// The copy of `id` that counts: the chosen one if it is still there,
    /// else the first found.
    pub(crate) fn active_copy<'a>(&self, found: &'a [FoundMod], id: &str) -> Option<&'a FoundMod> {
        let mut copies = found.iter().filter(|f| f.id() == Some(id));
        let chosen = self.chosen.get(id);
        let first = copies.next()?;
        if chosen.is_none_or(|k| *k == first.key) {
            return Some(first);
        }
        copies.find(|f| Some(&f.key) == chosen).or(Some(first))
    }

    /// Enables or disables the copy at `key`. Enabling a copy whose id
    /// another copy holds moves the id to this copy; disabling a copy that
    /// is not the active one changes nothing.
    pub(crate) fn set_enabled(
        &mut self,
        found: &[FoundMod],
        key: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let copy = found
            .iter()
            .find(|f| f.key == key)
            .ok_or_else(|| format!("no mod is found at {key}; rescan"))?;
        let Some(id) = copy.id() else {
            return Err("its mod.toml cannot be used, so it cannot be enabled".to_owned());
        };
        let id = id.to_owned();
        if enabled {
            if !self.order.contains(&id) {
                self.order.push(id.clone());
            }
            self.enabled.insert(id.clone(), true);
            self.chosen.insert(id, key.to_owned());
        } else if self.active_copy(found, &id).is_some_and(|a| a.key == key) {
            self.enabled.insert(id, false);
        }
        Ok(())
    }

    /// Puts `ids` first, in that order; ids it leaves out keep their
    /// relative place behind it.
    pub(crate) fn set_order(&mut self, ids: Vec<String>) {
        let mut seen = BTreeSet::new();
        let mut order: Vec<String> = ids
            .into_iter()
            .filter(|id| seen.insert(id.clone()))
            .collect();
        order.extend(self.order.iter().filter(|id| !seen.contains(*id)).cloned());
        self.order = order;
    }

    /// Every found mod, in apply order: by the id's place in `order`, and
    /// mods whose manifest cannot be used last. Scan order breaks ties.
    pub(crate) fn ordered<'a>(&self, found: &'a [FoundMod]) -> Vec<&'a FoundMod> {
        let mut out: Vec<&FoundMod> = found.iter().collect();
        out.sort_by_key(|f| {
            f.id()
                .and_then(|id| self.order.iter().position(|o| o == id))
                .unwrap_or(usize::MAX)
        });
        out
    }

    /// The mods the user wants on the aircraft, in apply order: one copy per
    /// enabled id.
    pub(crate) fn wanted<'a>(&self, found: &'a [FoundMod]) -> Vec<&'a FoundMod> {
        let mut seen = BTreeSet::new();
        self.ordered(found)
            .into_iter()
            .filter_map(|f| {
                let id = f.id()?;
                if !self.is_enabled(id) || !seen.insert(id) {
                    return None;
                }
                self.active_copy(found, id)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::testing::found;

    fn ids<'a>(mods: &[&'a FoundMod]) -> Vec<&'a str> {
        mods.iter().filter_map(|f| f.id()).collect()
    }

    #[test]
    fn round_trips_and_a_missing_or_corrupt_file_is_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(UserState::load(dir.path()), UserState::default());

        let mut s = UserState::default();
        s.enabled.insert("com.a".into(), true);
        s.enabled.insert("com.b".into(), false);
        s.order = vec!["com.b".into(), "com.a".into()];
        s.chosen.insert("com.a".into(), "C:/Community/a".into());
        s.save(dir.path()).unwrap();
        assert_eq!(UserState::load(dir.path()), s);
        assert!(!dir.path().join("state.json.tmp").exists());

        std::fs::write(UserState::path(dir.path()), b"{ not json").unwrap();
        assert_eq!(UserState::load(dir.path()), UserState::default());
        assert!(dir.path().join("state.json.corrupt").exists());
    }

    #[test]
    fn new_mods_are_adopted_disabled_at_the_end() {
        let mods = [found("a", "com.a"), found("b", "com.b"), found("x", "")];
        let mut s = UserState {
            order: vec!["com.b".into()],
            ..UserState::default()
        };
        assert!(s.adopt(&mods));
        assert_eq!(s.order, vec!["com.b".to_owned(), "com.a".to_owned()]);
        assert!(!s.is_enabled("com.a") && !s.is_enabled("com.b"));
        assert!(!s.adopt(&mods), "nothing new the second time");
        assert_eq!(ids(&s.ordered(&mods)), vec!["com.b", "com.a"]);
        assert_eq!(
            s.ordered(&mods)[2].key,
            "x",
            "the unusable manifest is last"
        );
        assert!(s.wanted(&mods).is_empty());
    }

    #[test]
    fn only_one_copy_of_a_duplicate_id_is_enabled() {
        let mods = [found("one", "com.dup"), found("two", "com.dup")];
        let mut s = UserState::default();
        s.adopt(&mods);
        s.set_enabled(&mods, "two", true).unwrap();
        let wanted = s.wanted(&mods);
        assert_eq!(wanted.len(), 1);
        assert_eq!(wanted[0].key, "two");

        // Disabling the copy that is not active changes nothing.
        s.set_enabled(&mods, "one", false).unwrap();
        assert_eq!(s.wanted(&mods)[0].key, "two");
        // Enabling the other copy moves the id to it.
        s.set_enabled(&mods, "one", true).unwrap();
        assert_eq!(s.wanted(&mods)[0].key, "one");
        s.set_enabled(&mods, "one", false).unwrap();
        assert!(s.wanted(&mods).is_empty());

        // The chosen copy gone: the first found stands in.
        s.set_enabled(&mods, "two", true).unwrap();
        let only_one = [found("one", "com.dup")];
        assert_eq!(s.wanted(&only_one)[0].key, "one");
    }

    #[test]
    fn an_unusable_or_unknown_mod_cannot_be_enabled() {
        let mods = [found("bad", "")];
        let mut s = UserState::default();
        assert!(s.set_enabled(&mods, "bad", true).is_err());
        assert!(s.set_enabled(&mods, "nowhere", true).is_err());
    }

    #[test]
    fn reordering_keeps_left_out_ids_behind_in_their_order() {
        let mods = [
            found("a", "com.a"),
            found("b", "com.b"),
            found("c", "com.c"),
        ];
        let mut s = UserState::default();
        s.adopt(&mods);
        for key in ["a", "b", "c"] {
            s.set_enabled(&mods, key, true).unwrap();
        }
        s.set_order(vec!["com.c".into(), "com.a".into(), "com.c".into()]);
        assert_eq!(
            s.order,
            vec!["com.c".to_owned(), "com.a".to_owned(), "com.b".to_owned()]
        );
        assert_eq!(ids(&s.wanted(&mods)), vec!["com.c", "com.a", "com.b"]);
    }
}
