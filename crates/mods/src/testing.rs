// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Builders the tests share.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use infinity_mod_protocol::manifest::Manifest;
use infinity_mods_ipc::Source;

use crate::scan::FoundMod;

/// A minimal `mod.toml` writing one param.
pub(crate) fn manifest(id: &str, name: &str) -> String {
    format!(
        r#"schema = 1

[mod]
id = "{id}"
name = "{name}"
version = "1.0.0"

[params]
"hydraulics.sys.1.edp.max_flow_gpm" = 48.0
"#
    )
}

/// A found mod at `key`; an empty `id` is a manifest that does not parse.
pub(crate) fn found(key: &str, id: &str) -> FoundMod {
    let manifest = if id.is_empty() {
        Err("mod.toml does not parse".to_owned())
    } else {
        Ok(Manifest::parse(&manifest(id, key)).unwrap())
    };
    FoundMod {
        key: key.to_owned(),
        folder: PathBuf::from(key),
        source: Source::Community,
        manifest,
    }
}
