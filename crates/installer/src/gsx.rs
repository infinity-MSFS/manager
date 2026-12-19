// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! GSX Pro's handler scripts: the aeroplane's own rules for its ground
//! services (`gsx_handler.py`), put where GSX always reads them.
//!
//! GSX looks for a script in two places: the `config` folder of the preset
//! that is loaded, and `Airplanes\<container>` in its own folder under the
//! user's roaming AppData. A package can fill neither. The MSFS package
//! builder fails on a script in a preset's `config` folder, and the second is
//! outside the package. So a package carries its script in
//! `Data/GSX/<container>`, and it is copied from there to the second, which
//! GSX reads on every load.
//!
//! That folder is the user's, and they may have written a script of their own
//! or changed ours. A copy made here ends in a stamp, the hash of everything
//! before it, and only a copy whose stamp still holds is ever replaced or
//! removed.
//!
//! Everything here is blocking file work, free of the app shell.

use std::io;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::inspect::MARKER_FILE;
use crate::manifest::hex;
use crate::presets::write_atomic;

/// GSX's folder under the user's roaming AppData.
pub const USER_FOLDER: &str = "Virtuali";
const AIRPLANES: &str = "Airplanes";
/// Where a package carries its scripts, one folder per aeroplane.
const CARRIED: [&str; 2] = ["Data", "GSX"];
const SCRIPT: &str = "gsx_handler.py";
/// The last line of a copy made here, up to its hash. A comment to Python.
const STAMP: &str = "# Placed by Infinity Manager, which updates it until you change it. sha256:";

/// The script one aeroplane of a package brings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    /// The aeroplane's folder name as GSX spells it: lower case.
    pub airplane: String,
    pub bytes: Vec<u8>,
}

/// What [`place`] did with one script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placed {
    Written,
    UpToDate,
    /// There is a script there that this manager did not write, or that was
    /// changed since: the user's.
    Theirs,
}

/// The scripts of a package this manager installed, one per aeroplane. None
/// for a folder without the manager's marker (a dev build linked in, a manual
/// install): whoever put that there looks after its script too.
pub fn scripts(package: &Path) -> io::Result<Vec<Script>> {
    if !package.join(MARKER_FILE).is_file() {
        return Ok(Vec::new());
    }
    let mut found = Vec::new();
    for airplane in folders(&CARRIED.iter().fold(package.to_path_buf(), |p, f| p.join(f)))? {
        let Some(name) = airplane.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        match std::fs::read(airplane.join(SCRIPT)) {
            Ok(bytes) => found.push(Script {
                airplane: name.to_lowercase(),
                bytes,
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

/// Copies `script` into GSX's folder `gsx` ([`USER_FOLDER`]). `None` when
/// there is no such folder: GSX is not installed.
pub fn place(gsx: &Path, script: &Script) -> io::Result<Option<Placed>> {
    if !gsx.is_dir() {
        return Ok(None);
    }
    let path = target(gsx, script);
    let ours = stamped(&script.bytes);
    match std::fs::read(&path) {
        Ok(there) if there == ours => return Ok(Some(Placed::UpToDate)),
        Ok(there) if !is_ours(&there) => return Ok(Some(Placed::Theirs)),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder)?;
            }
        }
        Err(e) => return Err(e),
    }
    write_atomic(&path, &ours)?;
    Ok(Some(Placed::Written))
}

/// Takes the aeroplane's script out of GSX's folder again, unless it is the
/// user's. The folder stays: it holds the user's GSX profile. Returns whether
/// there was one to take.
pub fn remove(gsx: &Path, script: &Script) -> io::Result<bool> {
    let path = target(gsx, script);
    match std::fs::read(&path) {
        Ok(there) if is_ours(&there) => std::fs::remove_file(&path).map(|()| true),
        Ok(_) => Ok(false),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn target(gsx: &Path, script: &Script) -> PathBuf {
    gsx.join(AIRPLANES).join(&script.airplane).join(SCRIPT)
}

fn stamped(script: &[u8]) -> Vec<u8> {
    let mut out = script.to_vec();
    if !out.is_empty() && !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let hash = hex(&Sha256::digest(&out));
    out.extend_from_slice(format!("{STAMP}{hash}\n").as_bytes());
    out
}

/// Whether the file's last line is the stamp of what stands above it.
fn is_ours(file: &[u8]) -> bool {
    let Some(body) = file.strip_suffix(b"\n") else {
        return false;
    };
    let at = body.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let (above, last) = body.split_at(at);
    last.strip_prefix(STAMP.as_bytes())
        .is_some_and(|hash| hash == hex(&Sha256::digest(above)).as_bytes())
}

/// The folders in `dir`, by name; none when it is not there.
fn folders(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    found.sort();
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const V1: &[u8] = b"class A(object):\n    pass\n";
    const V2: &[u8] = b"class A(object):\n    two = 2\n";

    /// A package on disk that carries `script` for one aeroplane.
    fn package(root: &Path, marker: bool, script: &[u8]) -> PathBuf {
        let package = root.join("aerodynamics-dc10");
        let carried = package.join("Data/GSX/DC10");
        fs::create_dir_all(&carried).unwrap();
        fs::write(carried.join(SCRIPT), script).unwrap();
        if marker {
            fs::write(package.join(MARKER_FILE), "{}").unwrap();
        }
        package
    }

    fn one(package: &Path) -> Script {
        let mut found = scripts(package).unwrap();
        assert_eq!(found.len(), 1);
        found.remove(0)
    }

    #[test]
    fn a_package_brings_one_script_for_its_aeroplane() {
        let dir = tempfile::tempdir().unwrap();
        let script = one(&package(dir.path(), true, V1));
        assert_eq!(script.airplane, "dc10", "as GSX names the folder");
        assert_eq!(script.bytes, V1);
    }

    #[test]
    fn a_package_the_manager_did_not_install_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        assert!(scripts(&package(dir.path(), false, V1)).unwrap().is_empty());
    }

    #[test]
    fn a_package_without_scripts_or_aeroplanes_brings_none() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join(MARKER_FILE), "{}").unwrap();
        assert!(scripts(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn a_folder_without_a_script_brings_none() {
        let dir = tempfile::tempdir().unwrap();
        let package = package(dir.path(), true, V1);
        fs::create_dir_all(package.join("Data/GSX/other")).unwrap();
        fs::write(package.join("Data/GSX/readme.txt"), "x").unwrap();
        assert_eq!(one(&package).airplane, "dc10");
    }

    #[test]
    fn it_is_placed_once_updated_with_the_package_and_taken_away_again() {
        let dir = tempfile::tempdir().unwrap();
        let gsx = dir.path().join(USER_FOLDER);
        fs::create_dir(&gsx).unwrap();
        let file = gsx.join("Airplanes/dc10").join(SCRIPT);
        let v1 = one(&package(dir.path(), true, V1));
        assert_eq!(place(&gsx, &v1).unwrap(), Some(Placed::Written));
        assert!(fs::read(&file).unwrap().starts_with(V1));
        assert_eq!(place(&gsx, &v1).unwrap(), Some(Placed::UpToDate));
        let v2 = one(&package(dir.path(), true, V2));
        assert_eq!(place(&gsx, &v2).unwrap(), Some(Placed::Written));
        assert!(fs::read(&file).unwrap().starts_with(V2));
        // The GSX profile beside it is the user's, whoever made the folder.
        fs::write(file.with_file_name("gsx.cfg"), "[aircraft]").unwrap();
        assert!(remove(&gsx, &v2).unwrap());
        assert!(!file.exists() && file.with_file_name("gsx.cfg").exists());
        assert!(!remove(&gsx, &v2).unwrap(), "nothing left to take");
    }

    #[test]
    fn the_users_own_script_and_a_changed_copy_are_never_touched() {
        let dir = tempfile::tempdir().unwrap();
        let gsx = dir.path().join(USER_FOLDER);
        let file = gsx.join("Airplanes/dc10").join(SCRIPT);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let script = one(&package(dir.path(), true, V2));
        let mut edited = stamped(V1);
        edited.splice(0..0, b"# mine\n".iter().copied());
        let mut added = stamped(V1);
        added.extend_from_slice(b"x = 1\n");
        for theirs in [
            b"import os\n".to_vec(),
            V1.to_vec(),
            edited,
            added,
            Vec::new(),
        ] {
            fs::write(&file, &theirs).unwrap();
            assert_eq!(place(&gsx, &script).unwrap(), Some(Placed::Theirs));
            assert!(!remove(&gsx, &script).unwrap());
            assert_eq!(fs::read(&file).unwrap(), theirs);
        }
    }

    #[test]
    fn without_gsx_nothing_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let gsx = dir.path().join(USER_FOLDER);
        let script = one(&package(dir.path(), true, V1));
        assert_eq!(place(&gsx, &script).unwrap(), None);
        assert!(!gsx.exists());
        assert!(!remove(&gsx, &script).unwrap());
    }

    #[test]
    fn a_script_with_no_last_newline_keeps_its_last_line() {
        let copy = stamped(b"x = 1");
        assert!(copy.starts_with(b"x = 1\n# Placed by"));
        assert!(is_ours(&copy));
    }
}
