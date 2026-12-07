// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};

use infinity_ipc::{IpcError, IpcErrorCode};

pub type Result<T, E = ProjectorError> = std::result::Result<T, E>;

#[derive(Debug, thiserror::Error)]
pub enum ProjectorError {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("projector settings: {0}")]
    Json(#[from] serde_json::Error),
    /// The file could not be opened or decoded.
    #[error("{0}")]
    Media(String),
    #[error("projector: {0}")]
    Encode(String),
}

impl ProjectorError {
    pub(crate) fn io(path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

impl From<ProjectorError> for IpcError {
    fn from(e: ProjectorError) -> Self {
        let code = match &e {
            ProjectorError::Io { .. } => IpcErrorCode::IoError,
            ProjectorError::Json(_) => IpcErrorCode::ValidationFailed,
            ProjectorError::Media(_) | ProjectorError::Encode(_) => IpcErrorCode::Internal,
        };
        Self::new(code, e.to_string())
    }
}
