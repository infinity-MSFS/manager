// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};

use infinity_ipc::{IpcError, IpcErrorCode, IpcResult};
use serde::Serialize;
use serde::de::{DeserializeOwned, IgnoredAny};
use tokio::fs;

pub(crate) async fn read_json_or_default<T>(path: &Path) -> IpcResult<T>
where
    T: DeserializeOwned + Default,
{
    let read = read_checked(path, |bytes| {
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    });
    Ok(read.await?.unwrap_or_default())
}

/// A JSON file as its own text, byte for byte, or `None` when there is none.
pub(crate) async fn read_text(path: &Path) -> IpcResult<Option<String>> {
    read_checked(path, |bytes| {
        let text = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        serde_json::from_str::<IgnoredAny>(&text).map_err(|e| e.to_string())?;
        Ok(text)
    })
    .await
}

/// What `check` makes of a file, or `None` when there is none. One it refuses
/// is moved aside, and is none.
async fn read_checked<T>(
    path: &Path,
    check: impl FnOnce(Vec<u8>) -> Result<T, String>,
) -> IpcResult<Option<T>> {
    let bytes = match fs::read(path).await {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io(path, &e)),
    };
    match check(bytes) {
        Ok(v) => Ok(Some(v)),
        Err(error) => {
            let aside = with_suffix(path, "corrupt");
            tracing::warn!(path = %path.display(), error, "unreadable state file moved aside");
            fs::rename(path, &aside).await.map_err(|e| io(path, &e))?;
            Ok(None)
        }
    }
}

pub(crate) async fn write_json<T: Serialize>(path: &Path, value: &T) -> IpcResult<()> {
    let json = serde_json::to_vec_pretty(value)
        .map_err(|e| IpcError::internal(format!("encode {}: {e}", path.display())))?;
    write_bytes(path, &json).await
}

/// `text`, which the caller has checked is JSON, byte for byte.
pub(crate) async fn write_text(path: &Path, text: &str) -> IpcResult<()> {
    write_bytes(path, text.as_bytes()).await
}

async fn write_bytes(path: &Path, bytes: &[u8]) -> IpcResult<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).await.map_err(|e| io(dir, &e))?;
    }
    let tmp = with_suffix(path, "tmp");
    fs::write(&tmp, bytes).await.map_err(|e| io(&tmp, &e))?;
    fs::rename(&tmp, path).await.map_err(|e| io(path, &e))
}

fn with_suffix(path: &Path, suffux: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".");
    name.push(suffux);
    PathBuf::from(name)
}

fn io(path: &Path, e: &std::io::Error) -> IpcError {
    IpcError::new(IpcErrorCode::IoError, format!("{}: {e}", path.display()))
        .with_details(serde_json::json!({"path": path.display().to_string()}))
}
