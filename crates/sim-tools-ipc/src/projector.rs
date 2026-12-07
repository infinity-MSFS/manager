// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The DC-10 cabin projector: settings, the playlist, status and the
//! preview. The sim turns it on, plays and pauses it and sets its volume
//! (`projector_stream::LVAR_*`); the manager picks what it plays.

use serde::{Deserialize, Serialize};

/// The library rows that carry the Projector button: the aircraft with the
/// cabin screen.
pub const PROJECTOR_PRODUCT_IDS: &[&str] = &["aerodynamics-dc10"];

/// The manager's side of the projector, persisted as
/// `<appdata>/projector/settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectorSettings {
    /// Master volume, 0–1. Multiplies the sim's projector volume and the
    /// listener's place in the aircraft.
    pub volume: f32,
    /// Widest picture sent, pixels; the height follows the video's aspect
    /// within 16:9 of this.
    pub max_width: u32,
    /// Frames per second sent, at most 24.
    pub max_fps: f32,
    /// JPEG quality, 20–95.
    pub jpeg_quality: u8,
    /// Measure the picture's delay to the screen and send it that much
    /// early, so it lines up with the sound.
    pub auto_sync: bool,
    /// Extra trim, milliseconds: positive sends the picture earlier.
    pub sync_offset_ms: i32,
}

impl Default for ProjectorSettings {
    fn default() -> Self {
        Self {
            volume: 0.8,
            max_width: 480,
            max_fps: 24.0,
            jpeg_quality: 60,
            auto_sync: true,
            sync_offset_ms: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectorSettingsSetArgs {
    pub settings: ProjectorSettings,
    /// Also write them to disk.
    pub persist: bool,
}

/// What the projector plays, persisted as
/// `<appdata>/projector/playlist.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Playlist {
    /// Local video files, absolute paths, in order.
    pub items: Vec<String>,
    /// The item to play (or playing).
    pub current: usize,
    /// After the last item, start over from the first.
    pub repeat: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayState {
    /// Nothing to play: the playlist is empty.
    #[default]
    Empty,
    /// The sim has the projector off (or no gauge is up).
    Off,
    /// Loaded and paused (by the sim's play switch or a sim pause).
    Paused,
    Playing,
    /// The playlist ran out.
    Ended,
    /// The item could not be played; see [`ProjectorStatus::error`].
    Error,
    /// Video decoding needs Windows.
    Unsupported,
}

/// The gauge as it last reported.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GaugeStatus {
    pub source: String,
    pub power: bool,
    pub play: bool,
    /// The sim's projector volume, 0–100.
    pub volume: f64,
    pub sim_paused: bool,
    /// `unknown`, `cabin`, `cockpit` or `outside`.
    pub zone: String,
    pub distance_m: Option<f64>,
    /// Milliseconds since the report.
    pub age_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlaying {
    pub index: usize,
    pub title: String,
    pub path: String,
    pub position_s: f64,
    /// `None` when the file does not say.
    pub duration_s: Option<f64>,
    /// The picture as sent.
    pub width: u32,
    pub height: u32,
    pub has_audio: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectorStatus {
    pub state: PlayState,
    pub error: Option<String>,
    /// `None` while no gauge is reporting.
    pub gauge: Option<GaugeStatus>,
    pub now: Option<NowPlaying>,
    /// The sound's level now, 0–1: master × sim volume × listener.
    pub gain: f32,
    /// The output device, or `None` without sound.
    pub audio_device: Option<String>,
    pub audio_error: Option<String>,
    /// The picture's measured delay to the screen, milliseconds.
    pub latency_ms: f32,
    /// Frames sent per second, last second.
    pub fps: f32,
    /// Base64 kilobytes per second on the wire, last second.
    pub wire_kbps: f32,
    pub frames_sent: u64,
    pub frames_failed: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectorPreviewArgs {
    /// Only return a frame newer than this `seq`.
    pub after_seq: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectorPreview {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    /// `data:image/jpeg;base64,...`
    pub data_url: String,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn missing_fields_take_defaults() {
        let s: ProjectorSettings = serde_json::from_str(r#"{ "volume": 0.5 }"#).unwrap();
        assert_eq!(s.volume, 0.5);
        assert_eq!(s.max_fps, 24.0);
        let p: Playlist = serde_json::from_str("{}").unwrap();
        assert!(p.items.is_empty());
    }
}
