// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The settings and the playlist on disk, under `<appdata>/projector/`.
//! A missing or unreadable file is the defaults: neither is worth failing
//! the projector over.

use std::path::{Path, PathBuf};

use infinity_sim_tools_ipc::projector::{Playlist, ProjectorSettings};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::error::{ProjectorError, Result};

/// Narrowest and widest picture the manager will send.
pub const MIN_WIDTH: u32 = 160;
pub const MAX_WIDTH: u32 = 960;

fn dir(app_data: &Path) -> PathBuf {
    app_data.join("projector")
}

pub fn settings_path(app_data: &Path) -> PathBuf {
    dir(app_data).join("settings.json")
}

pub fn playlist_path(app_data: &Path) -> PathBuf {
    dir(app_data).join("playlist.json")
}

pub fn defaults() -> ProjectorSettings {
    ProjectorSettings::default()
}

/// Clamps everything to what the engine accepts.
pub fn sanitized(mut s: ProjectorSettings) -> ProjectorSettings {
    let d = defaults();
    let f = |v: f32, lo: f32, hi: f32, d: f32| if v.is_finite() { v.clamp(lo, hi) } else { d };
    s.volume = f(s.volume, 0.0, 1.0, d.volume);
    s.max_fps = f(s.max_fps, 1.0, projector_stream::MAX_FPS, d.max_fps);
    s.max_width = s.max_width.clamp(MIN_WIDTH, MAX_WIDTH) & !1;
    s.jpeg_quality = s.jpeg_quality.clamp(20, 95);
    s.sync_offset_ms = s.sync_offset_ms.clamp(-1000, 1000);
    s
}

/// Clamps `current` into the list.
pub fn sanitized_playlist(mut p: Playlist) -> Playlist {
    p.items.retain(|i| !i.trim().is_empty());
    if p.current >= p.items.len() {
        p.current = 0;
    }
    p
}

pub fn load(app_data: &Path) -> ProjectorSettings {
    sanitized(read(&settings_path(app_data)).unwrap_or_default())
}

pub fn load_playlist(app_data: &Path) -> Playlist {
    sanitized_playlist(read(&playlist_path(app_data)).unwrap_or_default())
}

pub fn save(app_data: &Path, s: &ProjectorSettings) -> Result<()> {
    write(&settings_path(app_data), s)
}

pub fn save_playlist(app_data: &Path, p: &Playlist) -> Result<()> {
    write(&playlist_path(app_data), p)
}

fn read<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "projector: unreadable file, using defaults");
            None
        }
    }
}

fn write<T: Serialize>(path: &Path, v: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| ProjectorError::io(parent, e))?;
    }
    let json = serde_json::to_vec_pretty(v)?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json).map_err(|e| ProjectorError::io(&tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| ProjectorError::io(path, e))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn round_trips_and_clamps() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), defaults());
        let s = ProjectorSettings {
            volume: 7.0,
            max_fps: 60.0,
            max_width: 4001,
            jpeg_quality: 1,
            ..defaults()
        };
        save(dir.path(), &sanitized(s)).unwrap();
        let back = load(dir.path());
        assert_eq!(back.volume, 1.0);
        assert_eq!(back.max_fps, 24.0);
        assert_eq!(back.max_width, MAX_WIDTH);
        assert_eq!(back.jpeg_quality, 20);
        let nan = sanitized(ProjectorSettings {
            volume: f32::NAN,
            ..defaults()
        });
        assert_eq!(nan.volume, defaults().volume);
    }

    #[test]
    fn playlist_round_trips_and_clamps_current() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load_playlist(dir.path()), Playlist::default());
        let p = Playlist {
            items: vec!["C:/a.mp4".into(), " ".into(), "C:/b.mp4".into()],
            current: 9,
            repeat: true,
        };
        save_playlist(dir.path(), &sanitized_playlist(p)).unwrap();
        let back = load_playlist(dir.path());
        assert_eq!(back.items.len(), 2);
        assert_eq!(back.current, 0);
        assert!(back.repeat);
    }

    #[test]
    fn garbage_on_disk_is_the_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = settings_path(dir.path());
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, b"{ not json").unwrap();
        assert_eq!(load(dir.path()), defaults());
    }
}
