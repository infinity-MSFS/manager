// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! What an aircraft keeps between flights, per bridge namespace:
//! `<app_data>/aircraft/<ns>/<key>.json`.
//!
//! The sim gives a module nowhere to write that works, so the aircraft hands
//! its documents to the manager over the bridge: the cargo aboard each
//! variant, an FMS's stored routes, a GPS's user waypoints. The manager reads
//! none of them. A document is a KEY the aircraft chose and a JSON text, kept
//! byte for byte, so an aircraft with a new thing to remember needs no new
//! manager.
//!
//! A document is longer than one message should be, so it crosses in pieces;
//! [`Assembly`] puts a save back together and [`pieces`] takes a restore
//! apart. Both are pure, so the wire is testable without a sim.

use std::path::{Path, PathBuf};

use infinity_ipc::{IpcError, IpcErrorCode, IpcResult};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::atomic::{read_text, write_text};

/// Characters in one piece sent to the aircraft. Its module takes messages
/// of 6 KB, and a piece's quotes are escaped on the way.
const PIECE_CHARS: usize = 4_000;
/// The most an aircraft may send as one document: a count off the wire is
/// never an allocation.
const MAX_PIECES: usize = 2_000;
const MAX_PIECE_BYTES: usize = 64 * 1024;
/// A key is a file name.
const MAX_KEY: usize = 64;

#[derive(Debug)]
pub struct DocStore {
    dir: PathBuf,
    write: Mutex<()>,
}

fn named(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_KEY
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl DocStore {
    pub fn new(app_data: &Path) -> Self {
        Self {
            dir: app_data.join("aircraft"),
            write: Mutex::new(()),
        }
    }

    fn path(&self, namespace: &str, key: &str) -> IpcResult<PathBuf> {
        if !named(namespace) || !named(key) {
            return Err(IpcError::new(
                IpcErrorCode::ValidationFailed,
                format!("not an aircraft document: {namespace:?} {key:?}"),
            ));
        }
        Ok(self.dir.join(namespace).join(format!("{key}.json")))
    }

    /// The document, or `None` when nothing is kept. One that is no longer
    /// JSON is moved aside, as every other state file is.
    pub async fn load(&self, namespace: &str, key: &str) -> IpcResult<Option<String>> {
        read_text(&self.path(namespace, key)?).await
    }

    /// Keeps `text`, which must be JSON. Whether it wrote.
    pub async fn save(&self, namespace: &str, key: &str, text: &str) -> IpcResult<bool> {
        let path = self.path(namespace, key)?;
        if serde_json::from_str::<serde::de::IgnoredAny>(text).is_err() {
            return Err(IpcError::new(
                IpcErrorCode::ValidationFailed,
                format!("{key} is not JSON"),
            ));
        }
        let _guard = self.write.lock().await;
        if read_text(&path).await?.as_deref() == Some(text) {
            return Ok(false);
        }
        write_text(&path, text).await?;
        Ok(true)
    }
}

/// `text` as the pieces of one restore. None for an empty text, which is
/// "nothing is kept".
pub fn pieces(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    chars
        .chunks(PIECE_CHARS)
        .map(|piece| piece.iter().collect())
        .collect()
}

/// The keys a `docs.state` asks for.
pub fn wanted(data: &Value) -> Vec<String> {
    data.get("wants")
        .and_then(Value::as_array)
        .map(|keys| {
            keys.iter()
                .filter_map(Value::as_str)
                .filter(|key| named(key))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// One piece of a document being saved: a `docs.save`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    pub key: String,
    /// The save it belongs to, to acknowledge it by.
    pub rev: u64,
    pub index: usize,
    pub count: usize,
    pub text: String,
}

impl Piece {
    pub fn parse(data: &Value) -> Option<Self> {
        let whole = |field: &str| usize::try_from(data.get(field)?.as_u64()?).ok();
        let piece = Self {
            key: data.get("key")?.as_str()?.to_owned(),
            rev: data.get("rev")?.as_u64()?,
            index: whole("i")?,
            count: whole("n")?,
            text: data.get("d")?.as_str()?.to_owned(),
        };
        let sound = named(&piece.key)
            && piece.index < piece.count
            && piece.count <= MAX_PIECES
            && piece.text.len() <= MAX_PIECE_BYTES;
        sound.then_some(piece)
    }
}

/// A document arriving. A piece that does not follow the last one drops what
/// was held: the aircraft sends a save it has not heard back about again,
/// from the first piece.
#[derive(Debug, Default)]
pub struct Assembly {
    rev: u64,
    count: usize,
    parts: Vec<String>,
}

impl Assembly {
    /// The whole document, once its last piece is in.
    pub fn take(&mut self, piece: Piece) -> Option<String> {
        if piece.index == 0 {
            self.rev = piece.rev;
            self.count = piece.count;
            self.parts.clear();
        }
        if piece.rev != self.rev || piece.count != self.count || piece.index != self.parts.len() {
            self.parts.clear();
            return None;
        }
        self.parts.push(piece.text);
        (self.parts.len() == self.count).then(|| std::mem::take(&mut self.parts).concat())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn piece(rev: u64, index: usize, count: usize, text: &str) -> Piece {
        Piece {
            key: "cargo-DC30L".into(),
            rev,
            index,
            count,
            text: text.into(),
        }
    }

    #[tokio::test]
    async fn a_document_is_kept_byte_for_byte_and_written_only_when_it_changes() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let store = DocStore::new(dir.path());
        assert_eq!(store.load("dc10", "ht9100").await.ok(), Some(None));
        // Spacing, key order and a number's last digit are the aircraft's.
        let text = "{\"b\": 1.10,\"a\":0.30000000000000004}";
        assert_eq!(store.save("dc10", "ht9100", text).await.ok(), Some(true));
        assert_eq!(store.save("dc10", "ht9100", text).await.ok(), Some(false));
        assert_eq!(
            store.load("dc10", "ht9100").await.ok(),
            Some(Some(text.to_owned()))
        );
        // Each key, and each aircraft, its own.
        assert_eq!(store.load("dc10", "kc10-fms").await.ok(), Some(None));
        assert_eq!(store.load("kc10", "ht9100").await.ok(), Some(None));
    }

    #[tokio::test]
    async fn a_document_that_is_not_json_never_replaces_one_that_is() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let store = DocStore::new(dir.path());
        assert!(store.save("dc10", "ht9100", "{\"a\":1}").await.is_ok());
        assert!(store.save("dc10", "ht9100", "{\"a\":").await.is_err());
        assert_eq!(
            store.load("dc10", "ht9100").await.ok(),
            Some(Some("{\"a\":1}".to_owned()))
        );
        // One damaged on disk is moved aside, not handed to the aircraft.
        let path = dir.path().join("aircraft/dc10/ht9100.json");
        assert!(std::fs::write(&path, "").is_ok());
        assert_eq!(store.load("dc10", "ht9100").await.ok(), Some(None));
        assert!(path.with_extension("json.corrupt").exists());
    }

    #[tokio::test]
    async fn a_name_that_is_not_one_never_leaves_the_folder() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let store = DocStore::new(dir.path());
        for (ns, key) in [("dc10", "../x"), ("..", "x"), ("dc10", ""), ("", "x")] {
            assert!(store.load(ns, key).await.is_err(), "{ns:?} {key:?}");
            assert!(store.save(ns, key, "{}").await.is_err(), "{ns:?} {key:?}");
        }
        assert_eq!(wanted(&json!({"wants": ["ht9100", "../x", 4]})), ["ht9100"]);
        assert!(wanted(&json!({"wants": "ht9100"})).is_empty());
    }

    #[test]
    fn a_document_taken_apart_is_put_back_together() {
        let text = "°abc".repeat(3_000);
        let parts = pieces(&text);
        assert_eq!(parts.len(), 3);
        let mut assembly = Assembly::default();
        let count = parts.len();
        let mut whole = None;
        for (index, part) in parts.iter().enumerate() {
            assert_eq!(whole, None);
            whole = assembly.take(piece(1, index, count, part));
        }
        assert_eq!(whole, Some(text));
        assert!(pieces("").is_empty());
    }

    #[test]
    fn a_save_with_a_piece_missing_is_dropped_and_the_next_try_is_whole() {
        let mut assembly = Assembly::default();
        assert_eq!(assembly.take(piece(1, 0, 3, "a")), None);
        assert_eq!(assembly.take(piece(1, 2, 3, "c")), None, "one was lost");
        assert_eq!(assembly.take(piece(1, 1, 3, "b")), None);
        for (i, d) in ["a", "b"].iter().enumerate() {
            assert_eq!(assembly.take(piece(1, i, 3, d)), None);
        }
        // A newer save in the middle of it wins.
        assert_eq!(assembly.take(piece(2, 0, 2, "x")), None);
        assert_eq!(assembly.take(piece(1, 2, 3, "c")), None);
        assert_eq!(assembly.take(piece(3, 0, 1, "z")), Some("z".into()));
    }

    #[test]
    fn a_piece_off_the_wire_is_checked() {
        let good = json!({"key": "cargo-DC30L", "rev": 4, "i": 0, "n": 2, "d": "{"});
        assert_eq!(Piece::parse(&good), Some(piece(4, 0, 2, "{")));
        for (field, bad) in [
            ("key", json!("../x")),
            ("i", json!(2)),
            ("n", json!(0)),
            ("n", json!(1_000_000)),
            ("rev", json!(-1)),
            ("d", json!(7)),
            ("d", json!("x".repeat(MAX_PIECE_BYTES + 1))),
        ] {
            let mut data = good.clone();
            data[field] = bad;
            assert_eq!(Piece::parse(&data), None, "{field}");
        }
    }
}
