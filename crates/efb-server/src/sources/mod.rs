// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! Providers that need nothing but a file or a public HTTP API, and helpers
//! for the ones the app has to write itself.

mod binds_file;
mod charts;
mod ctl_file;
mod local_docs;
mod tiles;
mod weather;

pub use binds_file::FileBindStore;
pub use charts::navigraph_entries;
pub use ctl_file::FileCtlStore;
pub use local_docs::{
    LOCAL_DOC_CATEGORY, LOCAL_DOC_PREFIX, LocalDoc, sanitize_doc_id, scan_local_docs,
};
pub use tiles::PublicTiles;
pub use weather::AviationWeather;
