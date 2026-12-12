// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Finding mods: every folder directly inside a scanned root that has a
//! `mod.toml` at its own root.
//!
//! A manifest that cannot be used is still a found mod, carrying the reason:
//! the page shows it on that mod's card, and nothing else is affected.

use std::path::{Path, PathBuf};

use infinity_mod_protocol::manifest::{MANIFEST_FILE, Manifest};
use infinity_mods_ipc::Source;

/// A `mod.toml` larger than this is not read. Real ones are a few KB; this
/// only stops a stray file from being pulled into memory.
pub(crate) const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// One mod folder.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct FoundMod {
    /// The folder's path, as text: stable for the folder, and what the page
    /// names a copy by.
    pub key: String,
    pub folder: PathBuf,
    pub source: Source,
    pub manifest: Result<Manifest, String>,
}

impl FoundMod {
    pub(crate) fn id(&self) -> Option<&str> {
        self.manifest.as_ref().ok().map(|m| m.meta.id.as_str())
    }
}

/// Scans every root, in the order given; within a root, folders in name
/// order. A root that does not exist is skipped. Blocking.
pub(crate) fn scan(roots: &[(Source, PathBuf)]) -> Vec<FoundMod> {
    let mut found = Vec::new();
    for (source, root) in roots {
        let entries = match std::fs::read_dir(root) {
            Ok(e) => e,
            Err(e) => {
                tracing::debug!(root = %root.display(), error = %e, "mods: root not readable");
                continue;
            }
        };
        let mut folders: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            // Follows links: Community folders are often junctions.
            .filter(|p| p.is_dir() && p.join(MANIFEST_FILE).is_file())
            .collect();
        folders.sort();
        for folder in folders {
            let manifest = read_manifest(&folder.join(MANIFEST_FILE));
            found.push(FoundMod {
                key: folder.display().to_string(),
                folder,
                source: *source,
                manifest,
            });
        }
    }
    found
}

fn read_manifest(path: &Path) -> Result<Manifest, String> {
    let size = std::fs::metadata(path)
        .map_err(|e| format!("cannot read mod.toml: {e}"))?
        .len();
    if size > MAX_MANIFEST_BYTES {
        return Err(format!(
            "mod.toml is {size} bytes, more than a manifest can be"
        ));
    }
    let text = std::fs::read_to_string(path).map_err(|e| format!("cannot read mod.toml: {e}"))?;
    Manifest::parse(&text).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::testing::manifest;

    fn put(root: &Path, folder: &str, text: &str) {
        let dir = root.join(folder);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(MANIFEST_FILE), text).unwrap();
    }

    #[test]
    fn finds_good_bad_and_duplicate_manifests_and_skips_the_rest() {
        let community = tempfile::tempdir().unwrap();
        let manager = tempfile::tempdir().unwrap();
        put(
            community.path(),
            "b-heavy",
            &manifest("com.example.heavy", "Heavy"),
        );
        put(
            community.path(),
            "a-broken",
            "schema = 1\n[mod]\nid = \"Bad Id\"\n",
        );
        // A package without a manifest, and a manifest one level too deep.
        std::fs::create_dir_all(community.path().join("some-livery")).unwrap();
        put(
            &community.path().join("nested"),
            "inner",
            &manifest("com.example.deep", "Deep"),
        );
        // A stray file at the root is not a mod.
        std::fs::write(
            community.path().join(MANIFEST_FILE),
            manifest("com.x.y", "Y"),
        )
        .unwrap();
        put(
            manager.path(),
            "heavy-copy",
            &manifest("com.example.heavy", "Heavy (copy)"),
        );

        let found = scan(&[
            (Source::Community, community.path().to_path_buf()),
            (Source::Manager, manager.path().to_path_buf()),
            (Source::Community, community.path().join("missing")),
        ]);

        let summary: Vec<(String, Source, Option<&str>)> = found
            .iter()
            .map(|f| {
                let name = f.folder.file_name().unwrap().to_string_lossy().into_owned();
                (name, f.source, f.id())
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("a-broken".to_owned(), Source::Community, None),
                (
                    "b-heavy".to_owned(),
                    Source::Community,
                    Some("com.example.heavy")
                ),
                (
                    "heavy-copy".to_owned(),
                    Source::Manager,
                    Some("com.example.heavy")
                ),
            ]
        );
        let error = found[0].manifest.as_ref().unwrap_err();
        assert!(
            error.contains("Bad Id") || error.contains("parse"),
            "{error}"
        );
        assert_eq!(
            found[1].key,
            community.path().join("b-heavy").display().to_string()
        );
    }

    #[test]
    fn an_oversized_manifest_is_an_error_on_its_card() {
        let root = tempfile::tempdir().unwrap();
        let mut text = manifest("com.example.big", "Big");
        text.push_str(&format!("# {}\n", "x".repeat(MAX_MANIFEST_BYTES as usize)));
        put(root.path(), "big", &text);
        let found = scan(&[(Source::Manager, root.path().to_path_buf())]);
        assert_eq!(found.len(), 1);
        assert!(found[0].manifest.as_ref().unwrap_err().contains("bytes"));
    }
}
