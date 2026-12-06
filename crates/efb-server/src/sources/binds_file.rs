// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::Value;

use crate::providers::{BindStore, ProviderError};

/// The longest key a module may store under.
const MAX_KEY_LEN: usize = 32;
/// The largest blob kept, in bytes of pretty JSON. A module holds at most a
/// few hundred bindings; anything far past that is not a bindings document.
const MAX_BLOB_BYTES: usize = 1024 * 1024;

/// Keybinds, one JSON file per key under one folder, each written atomically.
#[derive(Debug, Clone)]
pub struct FileBindStore {
    dir: PathBuf,
}

impl FileBindStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// `<app_data>/bindings/<key>.json`.
    pub fn in_app_data(app_data_dir: &Path) -> Self {
        Self::new(app_data_dir.join("bindings"))
    }

    /// The key's file. A key is a file name, so only `[a-z0-9_-]`: nothing
    /// a client sends can climb out of the folder.
    fn path(&self, key: &str) -> Result<PathBuf, ProviderError> {
        let ok = !key.is_empty()
            && key.len() <= MAX_KEY_LEN
            && key
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if ok {
            Ok(self.dir.join(format!("{key}.json")))
        } else {
            Err(ProviderError::new("validation", "bad bindings key"))
        }
    }
}

#[async_trait]
impl BindStore for FileBindStore {
    async fn load(&self, key: &str) -> Result<Value, ProviderError> {
        let path = self.path(key)?;
        let Ok(text) = tokio::fs::read_to_string(&path).await else {
            return Ok(Value::Null);
        };
        Ok(serde_json::from_str(&text).unwrap_or_else(|e| {
            tracing::warn!(error = %e, key, "efb-binds: stored bindings unreadable; treating as empty");
            Value::Null
        }))
    }

    async fn save(&self, key: &str, blob: Value) -> Result<(), ProviderError> {
        let path = self.path(key)?;
        if !blob.is_object() {
            return Err(ProviderError::new(
                "validation",
                "bindings blob must be an object",
            ));
        }
        let internal =
            |what: &str, e: std::io::Error| ProviderError::new("internal", format!("{what}: {e}"));
        let text = serde_json::to_string_pretty(&blob)
            .map_err(|e| ProviderError::new("internal", e.to_string()))?;
        if text.len() > MAX_BLOB_BYTES {
            return Err(ProviderError::new("validation", "bindings blob too large"));
        }
        tokio::fs::create_dir_all(&self.dir)
            .await
            .map_err(|e| internal("create dir", e))?;
        let tmp = path.with_extension("json.tmp");
        tokio::fs::write(&tmp, text)
            .await
            .map_err(|e| internal("write", e))?;
        tokio::fs::rename(&tmp, &path)
            .await
            .map_err(|e| internal("rename", e))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn keys_are_kept_apart() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileBindStore::in_app_data(dir.path());
        assert_eq!(store.load("dc10").await.unwrap(), Value::Null);
        let dc = json!({ "version": 1, "bindings": [{ "id": "a" }] });
        let kc = json!({ "version": 1, "bindings": [] });
        store.save("dc10", dc.clone()).await.unwrap();
        store.save("kc10", kc.clone()).await.unwrap();
        assert_eq!(store.load("dc10").await.unwrap(), dc);
        assert_eq!(store.load("kc10").await.unwrap(), kc);
        assert_eq!(store.load("md10").await.unwrap(), Value::Null);
        assert!(dir.path().join("bindings").join("dc10.json").is_file());
    }

    #[tokio::test]
    async fn refuses_bad_keys_and_blobs() {
        let dir = tempfile::tempdir().unwrap();
        let store = FileBindStore::in_app_data(dir.path());
        for key in ["", "../t38-controls", "DC10", "a/b", "a.b", &"x".repeat(33)] {
            assert_eq!(
                store.save(key, json!({})).await.unwrap_err().code,
                "validation",
                "{key:?}"
            );
            assert_eq!(
                store.load(key).await.unwrap_err().code,
                "validation",
                "{key:?}"
            );
        }
        assert_eq!(
            store.save("dc10", json!([1])).await.unwrap_err().code,
            "validation"
        );
        assert!(!dir.path().join("t38-controls.json").exists());
    }
}
