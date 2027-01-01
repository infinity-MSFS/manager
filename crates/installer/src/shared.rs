// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Packages installed into one shared folder: an aircraft's liveries, when
//! its livery catalog names one.
//!
//! Each member's files go into the folder as they are, except those that
//! describe a package of its own (`manifest.json`, `layout.json`,
//! `ContentInfo`): those are kept with the member's install state, under
//! `.infinity/members/<member>/`, where the sim does not look. What is the
//! folder's own the manager writes after every change: a `layout.json`
//! listing every file in it, a `manifest.json` (the newest member's,
//! retitled) and a thumbnail.
//!
//! A member owns exactly the files its install state lists, and no two
//! members may list the same file: an install that would is refused. So
//! removing one never takes a file another needs, and the folder goes
//! with the last one.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use infinity_depot::Manifest;
use infinity_ipc::catalog::is_package_description;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::depot::io::write_atomic;
use crate::depot::state::InstalledState;
use crate::error::{Error, IoContext, Result};
use crate::presets::filetime;
use crate::staging::{Staging, remove_dir};
use crate::swap;

/// What the manager keeps inside a shared folder, out of the sim's sight:
/// the folder is only loaded as `layout.json` lists it.
pub const PRIVATE_DIR: &str = ".infinity";
const MEMBERS: &str = "members";
/// Marks a folder as shared: its members are removed one by one, and the
/// folder is never deleted as a whole while one is left.
const FOLDER_FILE: &str = "shared.json";
/// A member's own package description, in its folder.
const OWN: &str = "package";
const LAYOUT: &str = "layout.json";
const MANIFEST: &str = "manifest.json";
const THUMBNAIL: &str = "Thumbnail.jpg";

/// An install into a shared folder. The folder is the plan's
/// `package_dir_name`; the member is the plan's product.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shared {
    /// The folder's title in the sim.
    pub title: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct FolderRecord {
    title: String,
}

/// A member's folder, relative to the shared folder. Named after the
/// product id, whose `:` a file name cannot hold; ids have no `.`.
pub(crate) fn member_rel(product_id: &str) -> String {
    format!("{PRIVATE_DIR}/{MEMBERS}/{}", product_id.replace(':', "."))
}

fn product_of(member: &str) -> String {
    member.replace('.', ":")
}

/// Whether `folder` is a shared folder.
pub fn is_shared(folder: &Path) -> bool {
    folder.join(PRIVATE_DIR).join(FOLDER_FILE).is_file()
}

/// `manifest`, with the member's own package description moved into its
/// folder.
pub(crate) fn remap(mut manifest: Manifest, product_id: &str) -> Manifest {
    let own = format!("{}/{OWN}", member_rel(product_id));
    let moved = |path: &mut String| {
        if is_package_description(path) {
            *path = format!("{own}/{path}");
        }
    };
    manifest.files.iter_mut().for_each(|f| moved(&mut f.path));
    manifest.dirs.iter_mut().for_each(moved);
    manifest
}

/// The product ids of the folder's members, sorted.
pub(crate) fn member_ids(folder: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder.join(PRIVATE_DIR).join(MEMBERS)) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .map(|m| product_of(&m))
        .collect();
    ids.sort();
    ids
}

/// The member's install state, if it has a readable one.
fn member_state(folder: &Path, product_id: &str) -> Option<InstalledState> {
    InstalledState::read(&folder.join(member_rel(product_id)))
}

/// Bytes the member's files take, from its install state.
pub(crate) fn member_size(folder: &Path, product_id: &str) -> Option<u64> {
    member_state(folder, product_id).map(|s| s.manifest.files.iter().map(|f| f.size).sum())
}

/// Refuses an install into `folder` that would take files from another
/// member or another package, before anything is downloaded. Blocking.
pub(crate) fn check(folder: &Path, product_id: &str, manifest: &Manifest) -> Result<()> {
    if folder.exists() && !is_shared(folder) && !is_empty_dir(folder) {
        return Err(Error::Conflict(format!(
            "{} already holds a package that is not the manager's shared folder; move it out of the way and try again",
            folder.display()
        )));
    }
    let mine: HashSet<String> = manifest
        .files
        .iter()
        .map(|f| f.path.to_lowercase())
        .collect();
    for other in member_ids(folder) {
        if other == product_id {
            continue;
        }
        let Some(state) = member_state(folder, &other) else {
            continue;
        };
        if let Some(file) = state
            .manifest
            .files
            .iter()
            .find(|f| mine.contains(&f.path.to_lowercase()))
        {
            return Err(Error::Conflict(format!(
                "{} is already installed in {} by {}; two packages in one folder cannot share a file",
                file.path,
                folder.display(),
                display_name(&other)
            )));
        }
    }
    Ok(())
}

/// A livery by its own id, anything else by its product id.
fn display_name(product_id: &str) -> &str {
    infinity_ipc::dto::parse_livery_job_id(product_id).map_or(product_id, |(_, livery)| livery)
}

fn is_empty_dir(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|mut e| e.next().is_none())
}

/// Makes `folder` a shared folder titled `title`. Blocking.
pub(crate) fn open(folder: &Path, title: &str) -> Result<()> {
    if folder.exists() && !is_shared(folder) && !is_empty_dir(folder) {
        return Err(Error::Conflict(format!(
            "{} already holds a package that is not the manager's shared folder",
            folder.display()
        )));
    }
    let record = folder.join(PRIVATE_DIR).join(FOLDER_FILE);
    if let Some(parent) = record.parent() {
        std::fs::create_dir_all(parent).at(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(&FolderRecord {
        title: title.to_owned(),
    })
    .map_err(|e| Error::Internal(e.to_string()))?;
    write_atomic(&record, &bytes).at(&record)
}

fn title_of(folder: &Path) -> String {
    std::fs::read(folder.join(PRIVATE_DIR).join(FOLDER_FILE))
        .ok()
        .and_then(|b| serde_json::from_slice::<FolderRecord>(&b).ok())
        .map(|r| r.title)
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| folder_name(folder))
}

fn folder_name(folder: &Path) -> String {
    folder
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Writes what makes the folder a package, for the members it has now:
/// its thumbnail, `layout.json` and `manifest.json`. `newest` is the member
/// just installed, whose manifest and thumbnail are preferred. Blocking.
pub(crate) fn refresh(folder: &Path, newest: Option<&str>) -> Result<()> {
    let ids = member_ids(folder);
    let order: Vec<&str> = newest
        .filter(|n| ids.iter().any(|i| i == n))
        .into_iter()
        .chain(
            ids.iter()
                .map(String::as_str)
                .filter(|i| Some(*i) != newest),
        )
        .collect();
    let own = |id: &str| folder.join(member_rel(id)).join(OWN);

    let thumbnail = folder
        .join("ContentInfo")
        .join(folder_name(folder))
        .join(THUMBNAIL);
    match order.iter().find_map(|id| find_thumbnail(&own(id))) {
        // The picture is not worth an install. Stopping here would also
        // leave the member's files out of `layout.json`, unseen by the sim.
        Some(source) => {
            if let Err(e) = place_thumbnail(&source, &thumbnail) {
                tracing::warn!(error = %e, "could not update the shared folder's thumbnail; keeping the one it has");
            }
        }
        None => remove_generated_thumbnail(folder, &thumbnail),
    }

    let mut content = Vec::new();
    collect_files(folder, folder, &mut content);
    content.sort_by(|a, b| a.0.cmp(&b.0));
    let total: u64 = content.iter().map(|(_, size, _)| size).sum();
    let layout = json!({
        "content": content
            .iter()
            .map(|(path, size, date)| json!({ "path": path, "size": size, "date": date }))
            .collect::<Vec<_>>(),
    });
    write_json(&folder.join(LAYOUT), &layout)?;

    let template = order.iter().find_map(|id| {
        let bytes = std::fs::read(own(id).join(MANIFEST)).ok()?;
        serde_json::from_slice::<Map<String, Value>>(&bytes).ok()
    });
    let manifest = package_manifest(template.unwrap_or_default(), &title_of(folder), total);
    write_json(&folder.join(MANIFEST), &Value::Object(manifest))
}

/// A member's manifest, standing for the folder: retitled and resized,
/// with whatever the sim requires and it lacks.
fn package_manifest(mut m: Map<String, Value>, title: &str, total: u64) -> Map<String, Value> {
    let defaults = [
        ("dependencies", json!([])),
        ("content_type", json!("LIVERY")),
        ("manufacturer", json!("")),
        ("creator", json!("")),
        ("package_version", json!("1.0.0")),
        ("minimum_game_version", json!("1.0.0")),
        (
            "release_notes",
            json!({ "neutral": { "LastUpdate": "", "OlderHistory": "" } }),
        ),
    ];
    for (key, value) in defaults {
        m.entry(key).or_insert(value);
    }
    m.insert("title".into(), json!(title));
    m.insert("total_package_size".into(), json!(format!("{total:020}")));
    m
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| Error::Internal(e.to_string()))?;
    write_atomic(path, &bytes).at(path)
}

/// Every file the sim should see, with its size and date: all but the
/// folder's own description and the manager's private folder.
fn collect_files(root: &Path, dir: &Path, out: &mut Vec<(String, u64, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(rel) = path.strip_prefix(root) else {
            continue;
        };
        let rel = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        match entry.file_type() {
            Ok(t) if t.is_dir() => {
                if !rel.eq_ignore_ascii_case(PRIVATE_DIR) {
                    collect_files(root, &path, out);
                }
            }
            Ok(t) if t.is_file() => {
                let top = !rel.contains('/');
                if top && (rel.eq_ignore_ascii_case(LAYOUT) || rel.eq_ignore_ascii_case(MANIFEST)) {
                    continue;
                }
                let size = entry.metadata().map_or(0, |m| m.len());
                out.push((rel, size, filetime(&path).unwrap_or(0)));
            }
            _ => {}
        }
    }
}

/// A `ContentInfo/<any>/Thumbnail.jpg` under a member's own description.
fn find_thumbnail(own: &Path) -> Option<PathBuf> {
    let content_info = child_ignoring_case(own, "ContentInfo")?;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(content_info)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.iter()
        .find_map(|d| child_ignoring_case(d, THUMBNAIL).filter(|p| p.is_file()))
}

fn child_ignoring_case(dir: &Path, name: &str) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(name))
        .map(|e| e.path())
}

/// Makes `thumbnail` a copy of `source`, by a new file renamed over it
/// like the folder's other files. Copying onto it in place fails when the
/// thumbnail there is read-only, and would carry that mark over from a
/// read-only source, failing on the next install instead.
fn place_thumbnail(source: &Path, thumbnail: &Path) -> Result<()> {
    let bytes = std::fs::read(source).at(source)?;
    if std::fs::read(thumbnail).is_ok_and(|held| held == bytes) {
        return Ok(());
    }
    if let Some(parent) = thumbnail.parent() {
        std::fs::create_dir_all(parent).at(parent)?;
    }
    write_atomic(thumbnail, &bytes).at(thumbnail)
}

fn remove_generated_thumbnail(folder: &Path, thumbnail: &Path) {
    let _ = std::fs::remove_file(thumbnail);
    prune_up(folder, thumbnail.parent());
}

/// Removes `from` and its parents while they are empty, up to `folder`.
fn prune_up(folder: &Path, from: Option<&Path>) {
    let mut at = from;
    while let Some(dir) = at.filter(|d| d.starts_with(folder) && *d != folder) {
        if std::fs::remove_dir(dir).is_err() {
            break;
        }
        at = dir.parent();
    }
}

/// Takes a member out of `folder`: its files, then its record, then the
/// folder itself if it was the last one. A file the sim holds open puts
/// every file back and fails. Blocking.
pub(crate) fn remove_member(folder: &Path, product_id: &str, staging: &Staging) -> Result<()> {
    let rel = member_rel(product_id);
    let member = folder.join(&rel);
    let private = format!("{}/", rel.to_lowercase());
    let others: HashSet<String> = member_ids(folder)
        .into_iter()
        .filter(|id| id != product_id)
        .filter_map(|id| member_state(folder, &id))
        .flat_map(|s| s.manifest.files.into_iter().map(|f| f.path.to_lowercase()))
        .collect();
    let files: Vec<String> = match member_state(folder, product_id) {
        Some(state) => state
            .manifest
            .files
            .into_iter()
            .map(|f| f.path)
            .filter(|p| {
                let p = p.to_lowercase();
                !p.starts_with(&private) && !others.contains(&p)
            })
            .collect(),
        None => {
            tracing::warn!(member = product_id, folder = %folder.display(), "no install state; its files are left in the shared folder");
            Vec::new()
        }
    };

    let trash = staging.trash();
    remove_dir(&trash);
    let mut moved: Vec<&str> = Vec::new();
    for path in &files {
        let from = folder.join(path);
        if !from.is_file() {
            continue;
        }
        let to = trash.join(path);
        let step = to
            .parent()
            .map_or(Ok(()), |p| std::fs::create_dir_all(p).at(p))
            .and_then(|()| swap::rename(&from, &to));
        if let Err(e) = step {
            tracing::warn!(file = path, error = %e, "a file is in use; leaving the shared folder as it was");
            put_back(folder, &trash, &moved);
            return Err(e);
        }
        moved.push(path);
    }
    if member.exists()
        && let Err(e) = swap::rename(&member, &trash.join(PRIVATE_DIR))
    {
        put_back(folder, &trash, &moved);
        return Err(e);
    }
    for path in &files {
        prune_up(folder, folder.join(path).parent());
    }
    let done = if member_ids(folder).is_empty() {
        close(folder);
        Ok(())
    } else {
        refresh(folder, None)
    };
    remove_dir(&trash);
    done
}

fn put_back(folder: &Path, trash: &Path, moved: &[&str]) {
    for path in moved.iter().rev() {
        let back = folder.join(path);
        let result = back
            .parent()
            .map_or(Ok(()), |p| std::fs::create_dir_all(p).at(p))
            .and_then(|()| swap::rename(&trash.join(path), &back));
        if let Err(e) = result {
            tracing::error!(file = path, error = %e, kept_at = %trash.display(), "could not put a file back");
        }
    }
}

/// Removes what the manager wrote, and the folder if nothing else is left
/// in it.
fn close(folder: &Path) {
    let _ = std::fs::remove_file(folder.join(LAYOUT));
    let _ = std::fs::remove_file(folder.join(MANIFEST));
    let thumbnail = folder
        .join("ContentInfo")
        .join(folder_name(folder))
        .join(THUMBNAIL);
    remove_generated_thumbnail(folder, &thumbnail);
    remove_dir(&folder.join(PRIVATE_DIR));
    if std::fs::remove_dir(folder).is_err() {
        tracing::info!(folder = %folder.display(), "the shared folder holds files of no package; leaving it");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn members_are_named_after_their_product() {
        assert_eq!(
            member_rel("livery:dc10:fedex"),
            ".infinity/members/livery.dc10.fedex"
        );
        assert_eq!(product_of("livery.dc10.fedex"), "livery:dc10:fedex");
    }

    const FOLDER: &str = "test-liveries";

    /// A shared folder under `root`, empty.
    fn shared_folder(root: &Path) -> PathBuf {
        let folder = root.join(FOLDER);
        open(&folder, "Test Liveries").unwrap();
        folder
    }

    /// Adds a member as an install leaves it: one file of its own in the
    /// folder, its thumbnail kept aside.
    fn add_member(folder: &Path, name: &str, thumbnail: &[u8]) -> String {
        let id = format!("livery:test:{name}");
        let own = folder
            .join(member_rel(&id))
            .join(OWN)
            .join("ContentInfo")
            .join(name);
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join(THUMBNAIL), thumbnail).unwrap();
        let livery = folder.join("SimObjects").join(name);
        std::fs::create_dir_all(&livery).unwrap();
        std::fs::write(livery.join("livery.cfg"), name).unwrap();
        id
    }

    fn thumbnail_of(folder: &Path) -> PathBuf {
        folder.join("ContentInfo").join(FOLDER).join(THUMBNAIL)
    }

    fn layout_paths(folder: &Path) -> Vec<String> {
        let layout: Value =
            serde_json::from_slice(&std::fs::read(folder.join(LAYOUT)).unwrap()).unwrap();
        layout["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["path"].as_str().unwrap().to_owned())
            .collect()
    }

    fn mark_read_only(path: &Path) {
        let mut permissions = std::fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn a_read_only_folder_takes_another_member() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = shared_folder(tmp.path());
        let a = add_member(&folder, "a", b"picture of a");
        refresh(&folder, Some(&a)).unwrap();
        assert_eq!(
            std::fs::read(thumbnail_of(&folder)).unwrap(),
            b"picture of a"
        );
        // As Explorer's "Read-only" box on the folder leaves it.
        for file in [
            thumbnail_of(&folder),
            folder.join(LAYOUT),
            folder.join(MANIFEST),
        ] {
            mark_read_only(&file);
        }

        let b = add_member(&folder, "b", b"picture of b");
        refresh(&folder, Some(&b)).unwrap();
        assert_eq!(
            std::fs::read(thumbnail_of(&folder)).unwrap(),
            b"picture of b"
        );
        assert!(layout_paths(&folder).contains(&"SimObjects/b/livery.cfg".to_owned()));
    }

    #[test]
    fn a_read_only_members_thumbnail_is_not_passed_on() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = shared_folder(tmp.path());
        let a = add_member(&folder, "a", b"picture of a");
        let own = folder
            .join(member_rel(&a))
            .join(OWN)
            .join("ContentInfo/a")
            .join(THUMBNAIL);
        mark_read_only(&own);
        refresh(&folder, Some(&a)).unwrap();
        assert!(
            !std::fs::metadata(thumbnail_of(&folder))
                .unwrap()
                .permissions()
                .readonly()
        );
        // So the folder can be deleted again.
        crate::depot::io::clear_read_only(&own);
    }

    #[test]
    fn a_thumbnail_that_cannot_be_replaced_does_not_stop_the_install() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = shared_folder(tmp.path());
        // Something no file can be renamed over.
        let blocked = thumbnail_of(&folder);
        std::fs::create_dir_all(blocked.join("in the way")).unwrap();

        let a = add_member(&folder, "a", b"picture of a");
        refresh(&folder, Some(&a)).unwrap();
        assert!(blocked.is_dir());
        let layout = layout_paths(&folder);
        assert_eq!(layout, ["SimObjects/a/livery.cfg"]);
        assert!(folder.join(MANIFEST).is_file());
    }

    #[test]
    fn a_manifest_keeps_its_own_template_and_gets_the_folder_title() {
        let mut template = Map::new();
        template.insert("title".into(), json!("FedEx"));
        template.insert("content_type".into(), json!("AIRCRAFT"));
        template.insert("builder".into(), json!("MSFS 2024"));
        let m = package_manifest(template, "DC-10 Liveries", 1234);
        assert_eq!(m["title"], "DC-10 Liveries");
        assert_eq!(m["content_type"], "AIRCRAFT");
        assert_eq!(m["builder"], "MSFS 2024");
        assert_eq!(m["total_package_size"], "00000000000000001234");
        assert_eq!(
            package_manifest(Map::new(), "T", 0)["content_type"],
            "LIVERY"
        );
    }
}
