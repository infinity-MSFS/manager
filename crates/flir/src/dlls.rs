// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Finding the two infinity-viewports DLLs.
//!
//! The nose view needs both in the sim: `infinity_viewports_bridge.dll` (GPU
//! hooks, command channel, video stream; injected by `Host::attach`) and
//! `infinity_viewports_core.dll` (creates the extra scene view and places its
//! camera; nothing in the library injects it, so the engine does).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use infinity_sim_tools_ipc::flir::{DllProbe, DllSource, FlirDlls, FlirSettings};

pub const BRIDGE_DLL: &str = "infinity_viewports_bridge.dll";
pub const CORE_DLL: &str = "infinity_viewports_core.dll";

/// Where to look, in order, when the settings name no path.
///
/// A release build looks where the installer puts them: `<exe dir>/
/// viewports/`, `<exe dir>`, then `<appdata>/flir/viewports/`. A dev build
/// first uses a sibling `infinity-viewports` checkout's `target/release`
/// (`INFINITY_VIEWPORTS_DIR` overrides the checkout, as for `xtask dist`),
/// so a fresh `cargo build --release` there is picked up over anything
/// staged; its `target/debug` is the last resort.
pub fn candidates(app_data_dir: &Path) -> Vec<PathBuf> {
    let checkouts = if cfg!(debug_assertions) {
        sibling_checkouts()
    } else {
        Vec::new()
    };
    let mut dirs: Vec<PathBuf> = checkouts
        .iter()
        .map(|repo| repo.join("target").join("release"))
        .collect();
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        dirs.push(exe_dir.join("viewports"));
        dirs.push(exe_dir);
    }
    dirs.push(app_data_dir.join("flir").join("viewports"));
    dirs.extend(
        checkouts
            .iter()
            .map(|repo| repo.join("target").join("debug")),
    );
    dirs
}

/// `infinity-viewports` checkouts next to this source tree (found from where
/// it was compiled, so the working directory does not matter) or named by
/// `INFINITY_VIEWPORTS_DIR`.
fn sibling_checkouts() -> Vec<PathBuf> {
    let mut repos: Vec<PathBuf> = std::env::var_os("INFINITY_VIEWPORTS_DIR")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    let roots = [
        Some(PathBuf::from(env!("CARGO_MANIFEST_DIR"))),
        std::env::current_dir().ok(),
    ];
    for root in roots.into_iter().flatten() {
        for base in root.ancestors().take(5) {
            let repo = base.join("infinity-viewports");
            if repo.is_dir() && !repos.contains(&repo) {
                repos.push(repo);
            }
        }
    }
    repos
}

/// `configured` if given, else the first candidate holding `name`. The
/// error is a sentence for the panel.
pub fn resolve(
    configured: Option<&Path>,
    name: &str,
    app_data_dir: &Path,
) -> Result<PathBuf, String> {
    if let Some(p) = configured {
        return if p.is_file() {
            Ok(p.to_path_buf())
        } else {
            Err(format!(
                "{name}: configured path {} does not exist",
                p.display()
            ))
        };
    }
    let found = candidates(app_data_dir)
        .into_iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file());
    if let Some(p) = &found {
        tracing::info!(dll = %p.display(), "flir: using viewports DLL");
    }
    found.ok_or_else(|| {
        format!(
            "{name} not found: build infinity-viewports (with MSFS closed) or set its path in the FLIR settings"
        )
    })
}

/// Both DLLs as `settings` choose them: `(bridge, core)`.
pub fn resolve_both(
    settings: &FlirSettings,
    app_data_dir: &Path,
) -> (Result<PathBuf, String>, Result<PathBuf, String>) {
    let one = |name: &str, manual: &Option<String>| match settings.dll_source {
        DllSource::Bundled => resolve(None, name, app_data_dir),
        DllSource::BuildDir => in_build_dir(settings.dll_dir.as_deref(), name),
        DllSource::Manual => match manual.as_deref() {
            Some(p) => resolve(Some(Path::new(p)), name, app_data_dir),
            None => Err(format!("{name}: pick the file in the FLIR settings")),
        },
    };
    (
        one(BRIDGE_DLL, &settings.bridge_dll),
        one(CORE_DLL, &settings.core_dll),
    )
}

/// Folders tried under a picked build folder: the folder itself, then (for
/// a checkout or its `target`) the release build.
pub fn build_dir_candidates(dir: &Path) -> [PathBuf; 3] {
    [
        dir.to_path_buf(),
        dir.join("release"),
        dir.join("target").join("release"),
    ]
}

fn in_build_dir(dir: Option<&str>, name: &str) -> Result<PathBuf, String> {
    let Some(dir) = dir.map(Path::new) else {
        return Err(format!(
            "{name}: pick the build folder in the FLIR settings"
        ));
    };
    if !dir.is_dir() {
        return Err(format!("build folder {} does not exist", dir.display()));
    }
    build_dir_candidates(dir)
        .into_iter()
        .map(|d| d.join(name))
        .find(|p| p.is_file())
        .ok_or_else(|| {
            format!(
                "{name} is not in {} (or its target/release): build infinity-viewports with MSFS closed",
                dir.display()
            )
        })
}

/// What the panel shows for `settings`, without touching the sim.
pub fn probe(settings: &FlirSettings, app_data_dir: &Path) -> FlirDlls {
    let (bridge, core) = resolve_both(settings, app_data_dir);
    FlirDlls {
        bridge: describe(bridge),
        core: describe(core),
    }
}

fn describe(found: Result<PathBuf, String>) -> DllProbe {
    match found {
        Ok(path) => {
            let meta = std::fs::metadata(&path).ok();
            DllProbe {
                path: Some(path.display().to_string()),
                error: None,
                modified_unix: meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs_f64()),
                bytes: meta.map(|m| m.len()),
            }
        }
        Err(e) => DllProbe {
            error: Some(e),
            ..DllProbe::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configured_path_must_exist() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join(BRIDGE_DLL);
        assert!(resolve(Some(&missing), BRIDGE_DLL, dir.path()).is_err());
        std::fs::write(&missing, b"").unwrap();
        assert_eq!(
            resolve(Some(&missing), BRIDGE_DLL, dir.path()).unwrap(),
            missing
        );
    }

    #[test]
    fn dev_builds_prefer_the_sibling_release_build() {
        let dirs = candidates(Path::new("appdata"));
        let release = dirs.iter().position(|d| d.ends_with("target/release"));
        let staged = dirs
            .iter()
            .position(|d| d.ends_with("viewports") && !d.ends_with("infinity-viewports"));
        let debug = dirs.iter().position(|d| d.ends_with("target/debug"));
        // Only meaningful where the sibling checkout exists (a dev machine).
        if let (Some(release), Some(staged), Some(debug)) = (release, staged, debug) {
            assert!(release < staged && staged < debug, "{dirs:?}");
        }
    }

    #[test]
    fn finds_the_dll_in_app_data() {
        let dir = tempfile::tempdir().unwrap();
        let viewports = dir.path().join("flir").join("viewports");
        std::fs::create_dir_all(&viewports).unwrap();
        // A name nothing else on the machine has.
        let name = "infinity_viewports_test_probe.dll";
        std::fs::write(viewports.join(name), b"").unwrap();
        assert_eq!(
            resolve(None, name, dir.path()).unwrap(),
            viewports.join(name)
        );
    }

    fn with(source: DllSource) -> FlirSettings {
        FlirSettings {
            dll_source: source,
            ..crate::settings::defaults()
        }
    }

    #[test]
    fn a_build_dir_finds_both_dlls_in_a_checkouts_release_build() {
        let repo = tempfile::tempdir().unwrap();
        let release = repo.path().join("target").join("release");
        std::fs::create_dir_all(&release).unwrap();
        std::fs::write(release.join(BRIDGE_DLL), b"b").unwrap();
        std::fs::write(release.join(CORE_DLL), b"c").unwrap();
        let s = FlirSettings {
            dll_dir: Some(repo.path().display().to_string()),
            ..with(DllSource::BuildDir)
        };
        let (b, c) = resolve_both(&s, repo.path());
        assert_eq!(b.unwrap(), release.join(BRIDGE_DLL));
        assert_eq!(c.unwrap(), release.join(CORE_DLL));
        let probed = probe(&s, repo.path());
        assert_eq!(probed.core.bytes, Some(1));
        assert!(probed.core.modified_unix.is_some());
    }

    #[test]
    fn a_build_dir_or_manual_source_without_paths_says_what_to_pick() {
        let dir = tempfile::tempdir().unwrap();
        let (b, _) = resolve_both(&with(DllSource::BuildDir), dir.path());
        assert!(b.unwrap_err().contains("build folder"));
        let (b, c) = resolve_both(&with(DllSource::Manual), dir.path());
        assert!(b.unwrap_err().contains("pick the file"));
        assert!(c.is_err());
    }

    #[test]
    fn a_build_dir_missing_a_dll_names_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(BRIDGE_DLL), b"").unwrap();
        let s = FlirSettings {
            dll_dir: Some(dir.path().display().to_string()),
            ..with(DllSource::BuildDir)
        };
        let (b, c) = resolve_both(&s, dir.path());
        assert!(b.is_ok());
        assert!(c.unwrap_err().starts_with(CORE_DLL));
    }
}
