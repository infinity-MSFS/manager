// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The tablet EFB an aircraft package carries: the mirror build of the EFB
//! in its cockpit, in `Data/EFB/<family>`.
//!
//! The manager serves tablets the EFB of the aircraft in the sim. Bundled
//! with the manager alone, that EFB was only as new as the manager: a tablet
//! ran one build of the EFB against another in the cockpit until the next
//! manager release, and every change to an aircraft's EFB needed one. A
//! package that carries its own is served that one, which is by construction
//! the build its cockpit runs, and the bundled copy is what is left for a
//! package that carries none.
//!
//! `<family>` is the id the manager knows the aircraft's EFB by (`dc10`,
//! `t38`). Beside the build's `index.html` lies `efb-mirror.json`, which
//! names the protocol the build speaks: the manager and a build speak to
//! each other, so a build made for another protocol is not one to serve.
//!
//! Everything here is blocking file work, free of the app shell.

use std::io;
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Where a package carries its EFBs, one folder per aircraft family.
const CARRIED: [&str; 2] = ["Data", "EFB"];
const INDEX: &str = "index.html";
/// Written by the aircraft's build beside the index.
const MANIFEST: &str = "efb-mirror.json";

/// The EFB one package carries for one aircraft family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mirror {
    /// The family, as the folder is named: lower case.
    pub id: String,
    /// The mirror protocol the build speaks.
    pub proto: u32,
    /// Holds its `index.html`.
    pub dir: PathBuf,
}

#[derive(Deserialize)]
struct Manifest {
    proto: u32,
}

/// The EFBs `package` carries. A folder without an index or without the
/// manifest is not one (a build that was never copied in, or half of an
/// update); a manifest that does not read is an error, since the package
/// meant to carry one and the caller should say so.
pub fn mirrors(package: &Path) -> io::Result<Vec<Mirror>> {
    let carried = CARRIED.iter().fold(package.to_path_buf(), |p, f| p.join(f));
    let entries = match std::fs::read_dir(&carried) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    let mut found = Vec::new();
    for dir in dirs {
        let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !dir.join(INDEX).is_file() {
            continue;
        }
        let manifest = match std::fs::read(dir.join(MANIFEST)) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        let manifest: Manifest = serde_json::from_slice(&manifest).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {e}", dir.join(MANIFEST).display()),
            )
        })?;
        found.push(Mirror {
            id: name.to_lowercase(),
            proto: manifest.proto,
            dir,
        });
    }
    Ok(found)
}

/// Of the EFBs installed packages carry, each with when its package was
/// installed, the one to serve for `family`: it speaks `proto`, and where two
/// packages carry one for the same family it came with the later install.
pub fn newest<'a>(
    carried: &'a [(Mirror, Option<u64>)],
    family: &str,
    proto: u32,
) -> Option<&'a Mirror> {
    carried
        .iter()
        .filter(|(m, _)| m.id == family && m.proto == proto)
        .max_by_key(|(_, installed_at)| *installed_at)
        .map(|(m, _)| m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn mirror(dir: &str, id: &str, proto: u32) -> Mirror {
        Mirror {
            id: id.into(),
            proto,
            dir: dir.into(),
        }
    }

    #[test]
    fn the_later_install_that_speaks_the_protocol_is_served() {
        let carried = [
            (mirror("old", "dc10", 1), Some(10)),
            (mirror("new", "dc10", 1), Some(30)),
            (mirror("undated", "dc10", 1), None),
            (mirror("newest, another protocol", "dc10", 2), Some(40)),
            (mirror("another family", "t38", 1), Some(50)),
        ];
        let dir = |family, proto| newest(&carried, family, proto).map(|m| m.dir.clone());
        assert_eq!(dir("dc10", 1), Some("new".into()));
        assert_eq!(dir("dc10", 2), Some("newest, another protocol".into()));
        assert_eq!(dir("t38", 1), Some("another family".into()));
        assert_eq!(dir("t38", 2), None, "the bundled copy is what is left");
        assert_eq!(dir("md11", 1), None);
        assert_eq!(
            newest(&carried[2..3], "dc10", 1).map(|m| &*m.dir),
            Some(Path::new("undated"))
        );
    }

    /// A package on disk that carries an EFB for `family`.
    fn carry(package: &Path, family: &str, manifest: Option<&str>) -> PathBuf {
        let dir = package.join("Data/EFB").join(family);
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join(INDEX), "<head></head>").unwrap();
        if let Some(manifest) = manifest {
            fs::write(dir.join(MANIFEST), manifest).unwrap();
        }
        dir
    }

    #[test]
    fn a_package_carries_the_efb_of_its_family() {
        let package = tempfile::tempdir().unwrap();
        let dir = carry(
            package.path(),
            "DC10",
            Some(r#"{"proto":1,"later":"field"}"#),
        );
        assert_eq!(
            mirrors(package.path()).unwrap(),
            [Mirror {
                id: "dc10".into(),
                proto: 1,
                dir,
            }]
        );
    }

    #[test]
    fn a_package_without_one_carries_none() {
        let package = tempfile::tempdir().unwrap();
        assert!(mirrors(package.path()).unwrap().is_empty());
        fs::create_dir_all(package.path().join("Data/GSX/dc10")).unwrap();
        assert!(mirrors(package.path()).unwrap().is_empty());
        fs::create_dir_all(package.path().join("Data/EFB")).unwrap();
        fs::write(package.path().join("Data/EFB/readme.txt"), "x").unwrap();
        assert!(mirrors(package.path()).unwrap().is_empty());
    }

    #[test]
    fn half_a_build_is_not_one() {
        let package = tempfile::tempdir().unwrap();
        // No manifest: the copy never finished, or it is not ours.
        carry(package.path(), "dc10", None);
        // No index: nothing to serve.
        let bare = carry(package.path(), "t38", Some(r#"{"proto":1}"#));
        fs::remove_file(bare.join(INDEX)).unwrap();
        assert!(mirrors(package.path()).unwrap().is_empty());
    }

    #[test]
    fn a_manifest_that_does_not_read_is_reported() {
        let package = tempfile::tempdir().unwrap();
        for bad in ["", "{}", r#"{"proto":"one"}"#, r#"{"proto":-1}"#] {
            carry(package.path(), "dc10", Some(bad));
            let e = mirrors(package.path()).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{bad:?}");
            assert!(e.to_string().contains(MANIFEST), "{e}");
        }
    }

    #[test]
    fn several_families_come_in_order() {
        let package = tempfile::tempdir().unwrap();
        carry(package.path(), "t38", Some(r#"{"proto":2}"#));
        carry(package.path(), "dc10", Some(r#"{"proto":1}"#));
        let found: Vec<(String, u32)> = mirrors(package.path())
            .unwrap()
            .into_iter()
            .map(|m| (m.id, m.proto))
            .collect();
        assert_eq!(found, [("dc10".to_owned(), 1), ("t38".to_owned(), 2)]);
    }
}
