// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The page's [`ModsView`], from what was found, what the user chose and
//! what the aircraft said.

use std::path::{Path, PathBuf};

use infinity_mod_protocol::manifest::Manifest;
use infinity_mods_ipc::{ModCard, ModInfo, ModsView};

use crate::scan::FoundMod;
use crate::state::UserState;
use crate::sync::LinkState;
use crate::validate::validate;

pub(crate) fn build(
    found: &[FoundMod],
    state: &UserState,
    roots: &[PathBuf],
    link: &LinkState,
    manager_dir: &Path,
) -> ModsView {
    let aircraft = link.aircraft.as_ref();
    let module = aircraft.map(|a| a.module.as_str());
    let paid = aircraft.is_some_and(|a| a.paid);
    // Only a schema read for the module that is loaded now says anything.
    let schema = link
        .schema_for
        .as_ref()
        .filter(|(m, _)| Some(m.as_str()) == module)
        .map(|_| &link.schema);

    let mods = state
        .ordered(found)
        .into_iter()
        .map(|f| {
            let id = f.id();
            let copies = id.map_or(0, |id| found.iter().filter(|o| o.id() == Some(id)).count());
            let active = id
                .and_then(|id| state.active_copy(found, id))
                .is_some_and(|a| a.key == f.key);
            let id_enabled = id.is_some_and(|id| state.is_enabled(id));
            let manifest = f.manifest.as_ref().ok();
            let targets_loaded = manifest.zip(module).map(|(m, module)| m.targets(module));
            let issues = match (manifest, module, schema) {
                (Some(m), Some(module), Some(schema)) if m.targets(module) => {
                    Some(validate(&m.changeset_for(module), schema, paid))
                }
                _ => None,
            };
            let enabled = id_enabled && active;
            ModCard {
                key: f.key.clone(),
                folder: f.folder.display().to_string(),
                source: f.source,
                info: manifest.map(info),
                error: f.manifest.as_ref().err().cloned(),
                enabled,
                duplicate: copies > 1,
                shadowed: id_enabled && !active,
                targets_loaded,
                issues,
                answer: id
                    .filter(|_| enabled)
                    .and_then(|id| link.answers.get(id))
                    .cloned(),
            }
        })
        .collect();

    ModsView {
        link: link.link,
        link_error: link.link_error.clone(),
        aircraft: link.aircraft.clone(),
        schema_entries: schema.map(|s| s.len()),
        mods,
        others: link.others.clone(),
        roots: roots.iter().map(|r| r.display().to_string()).collect(),
        manager_dir: manager_dir.display().to_string(),
        last_contact_s: link.last_contact.map(|t| t.elapsed().as_secs()),
    }
}

fn info(m: &Manifest) -> ModInfo {
    let overrides = m.modules.values();
    ModInfo {
        id: m.meta.id.clone(),
        name: m.meta.name.clone(),
        version: m.meta.version.clone(),
        authors: m.meta.authors.clone(),
        description: m.meta.description.clone(),
        homepage: m.meta.homepage.clone(),
        modules: m.meta.modules.clone(),
        params: m.params.len() + overrides.clone().map(|o| o.params.len()).sum::<usize>(),
        faults: m.faults.active.len()
            + overrides
                .filter_map(|o| o.faults.as_ref())
                .map(|f| f.active.len())
                .sum::<usize>(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::testing::found;
    use infinity_mod_protocol::HostState;
    use infinity_mods_ipc::{AircraftStatus, IssueKind};

    #[test]
    fn cards_follow_the_order_and_mark_the_enabled_copy() {
        let mods = [
            found("bad", ""),
            found("one", "com.dup"),
            found("two", "com.dup"),
        ];
        let mut state = UserState::default();
        state.adopt(&mods);
        state.set_enabled(&mods, "two", true).unwrap();
        let link = LinkState {
            aircraft: Some(AircraftStatus {
                module: "dc10".into(),
                variant: None,
                host: HostState::Ready,
                paid: false,
                modded: false,
                schema_rev: 1,
                api_minor: 0,
                last_reason: None,
                pending_rebuild: false,
            }),
            // A schema for dc10 that lacks the manifest's path.
            schema_for: Some(("dc10".into(), 1)),
            ..LinkState::default()
        };

        let view = build(&mods, &state, &[], &link, Path::new("M"));
        let cards: Vec<(&str, bool, bool, bool)> = view
            .mods
            .iter()
            .map(|c| (c.key.as_str(), c.enabled, c.shadowed, c.duplicate))
            .collect();
        assert_eq!(
            cards,
            [
                ("one", false, true, true),
                ("two", true, false, true),
                ("bad", false, false, false)
            ]
        );
        assert!(view.mods[2].error.is_some() && view.mods[2].info.is_none());
        let issues = view.mods[1].issues.as_ref().unwrap();
        assert_eq!(issues[0].kind, IssueKind::UnknownPath);
        assert_eq!(view.mods[1].targets_loaded, Some(true));
        assert_eq!(view.schema_entries, Some(0));
    }
}
