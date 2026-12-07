// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The DC-10 cabin projector for the manager.
//!
//! ```text
//! playlist (local files) -> Media Foundation decode (player thread)
//!   |-- sound -> resample -> PC output device (cpal), level =
//!   |            master volume x sim volume x listener's place
//!   '-- picture (paced by the sound, sent early by the screen's measured
//!       delay, at most 24 fps) -> JPEG -> latest frame
//!         v
//! the sim-tools plugin: projector-stream chunks -> bridge -> Coherent
//! relay -> the cabin screen gauge
//! ```
//!
//! The sim drives it: the gauge reports the projector's power, play and
//! volume variables and where the camera is
//! ([`projector_stream::StateReport`]); the manager picks what plays
//! ([`Playlist`]) and how it is sent ([`ProjectorSettings`]). No gauge
//! reporting counts as the projector being off.
//!
//! The player thread ends when the last [`ProjectorEngine`] handle is
//! dropped.

mod error;
pub mod settings;
pub mod sync;

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod media;
#[cfg(windows)]
mod player;

use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use infinity_sim_tools_ipc::projector::{
    Playlist, ProjectorPreview, ProjectorSettings, ProjectorStatus,
};
use projector_stream::{Frame, StateReport};
use tokio::sync::watch;

pub use error::{ProjectorError, Result};

/// What the handles tell the player thread.
#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
enum Cmd {
    Report(StateReport, Instant),
    Goodbye(String),
    Select(usize),
    Seek(f64),
}

#[derive(Debug, Default)]
struct Counters {
    sent: u64,
    failed: u64,
    fps: Option<sync::Rate>,
    wire: Option<sync::Rate>,
}

#[derive(Debug)]
struct Shared {
    app_data: PathBuf,
    settings: Mutex<ProjectorSettings>,
    playlist: Mutex<Playlist>,
    status: Mutex<ProjectorStatus>,
    /// The newest frame sent, for the preview.
    latest: Mutex<Option<Arc<Frame>>>,
    counters: Mutex<Counters>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A handle on the projector. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ProjectorEngine {
    shared: Arc<Shared>,
    cmd: mpsc::Sender<Cmd>,
    frames: watch::Receiver<Option<Arc<Frame>>>,
}

impl ProjectorEngine {
    /// Loads the settings and the playlist from `app_data` and starts the
    /// player thread.
    pub fn spawn(app_data: PathBuf) -> Self {
        let shared = Arc::new(Shared {
            settings: Mutex::new(settings::load(&app_data)),
            playlist: Mutex::new(settings::load_playlist(&app_data)),
            status: Mutex::new(ProjectorStatus::default()),
            latest: Mutex::new(None),
            counters: Mutex::default(),
            app_data,
        });
        let (cmd, rx) = mpsc::channel();
        let (frames_tx, frames) = watch::channel(None);
        #[cfg(windows)]
        player::spawn(Arc::clone(&shared), rx, frames_tx);
        #[cfg(not(windows))]
        {
            drop((rx, frames_tx));
            lock(&shared.status).state = infinity_sim_tools_ipc::projector::PlayState::Unsupported;
        }
        Self {
            shared,
            cmd,
            frames,
        }
    }

    /// A state report from the screen gauge.
    pub fn report(&self, report: StateReport) {
        let _ = self.cmd.send(Cmd::Report(report, Instant::now()));
    }

    /// The gauge `source` is going away.
    pub fn goodbye(&self, source: &str) {
        let _ = self.cmd.send(Cmd::Goodbye(source.to_owned()));
    }

    /// Frames to send, newest only.
    pub fn frames(&self) -> watch::Receiver<Option<Arc<Frame>>> {
        self.frames.clone()
    }

    /// One frame was delivered (or not), `wire_bytes` of base64.
    pub fn note_sent(&self, ok: bool, wire_bytes: u64) {
        let now = Instant::now();
        let mut c = lock(&self.shared.counters);
        if ok {
            c.sent += 1;
            c.fps.get_or_insert_with(|| sync::Rate::new(now)).add(1.0, now);
        } else {
            c.failed += 1;
        }
        c.wire
            .get_or_insert_with(|| sync::Rate::new(now))
            .add(wire_bytes as f64, now);
    }

    pub fn status(&self) -> ProjectorStatus {
        let mut s = lock(&self.shared.status).clone();
        let now = Instant::now();
        let mut c = lock(&self.shared.counters);
        s.frames_sent = c.sent;
        s.frames_failed = c.failed;
        s.fps = c.fps.as_mut().map_or(0.0, |r| r.per_second(now));
        s.wire_kbps = c.wire.as_mut().map_or(0.0, |r| r.per_second(now) / 1024.0);
        s
    }

    pub fn settings(&self) -> ProjectorSettings {
        lock(&self.shared.settings).clone()
    }

    /// Applies at once (the player reads them every tick); `persist`
    /// also saves them.
    pub fn set_settings(&self, s: ProjectorSettings, persist: bool) -> Result<ProjectorSettings> {
        let s = settings::sanitized(s);
        if persist {
            settings::save(&self.shared.app_data, &s)?;
        }
        *lock(&self.shared.settings) = s.clone();
        Ok(s)
    }

    pub fn playlist(&self) -> Playlist {
        lock(&self.shared.playlist).clone()
    }

    /// Replaces and saves the playlist.
    pub fn set_playlist(&self, p: Playlist) -> Result<Playlist> {
        let p = settings::sanitized_playlist(p);
        settings::save_playlist(&self.shared.app_data, &p)?;
        *lock(&self.shared.playlist) = p.clone();
        Ok(p)
    }

    /// Appends files to the playlist and saves it.
    pub fn add_files(&self, files: Vec<PathBuf>) -> Result<Playlist> {
        let mut p = self.playlist();
        for f in files {
            let f = f.to_string_lossy().into_owned();
            if !p.items.contains(&f) {
                p.items.push(f);
            }
        }
        self.set_playlist(p)
    }

    /// Plays item `n` from its start.
    pub fn select(&self, n: usize) -> Result<()> {
        let mut p = self.playlist();
        if n >= p.items.len() {
            return Err(ProjectorError::Media(format!("no playlist item {n}")));
        }
        p.current = n;
        self.set_playlist(p)?;
        let _ = self.cmd.send(Cmd::Select(n));
        Ok(())
    }

    pub fn seek(&self, pos_s: f64) {
        if pos_s.is_finite() {
            let _ = self.cmd.send(Cmd::Seek(pos_s.max(0.0)));
        }
    }

    /// The newest frame as a data URL, `None` if there is none newer than
    /// `after_seq`.
    pub fn preview(&self, after_seq: Option<u64>) -> Option<ProjectorPreview> {
        let f = lock(&self.shared.latest).clone()?;
        if after_seq.is_some_and(|s| f.seq <= s) {
            return None;
        }
        Some(ProjectorPreview {
            seq: f.seq,
            width: f.width,
            height: f.height,
            data_url: format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(&f.jpeg)
            ),
        })
    }
}

/// The first frame `seq`: the wall clock in milliseconds, so a restarted
/// manager never counts below what a gauge has seen
/// ([`projector_stream::RESTART_GAP`]).
#[cfg_attr(not(windows), allow(dead_code))]
fn first_seq() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(1, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn playlist_edits_persist() {
        let dir = tempfile::tempdir().unwrap();
        let engine = ProjectorEngine::spawn(dir.path().to_path_buf());
        let p = engine
            .add_files(vec!["C:\\films\\a.mp4".into(), "C:\\films\\b.mp4".into()])
            .unwrap();
        assert_eq!(p.items.len(), 2);
        // Adding the same file twice keeps one.
        let p = engine.add_files(vec!["C:\\films\\a.mp4".into()]).unwrap();
        assert_eq!(p.items.len(), 2);
        engine.select(1).unwrap();
        assert!(engine.select(5).is_err());
        assert_eq!(settings::load_playlist(dir.path()).current, 1);
    }

    #[test]
    fn settings_are_clamped_and_persisted() {
        let dir = tempfile::tempdir().unwrap();
        let engine = ProjectorEngine::spawn(dir.path().to_path_buf());
        let s = engine
            .set_settings(
                ProjectorSettings {
                    max_fps: 100.0,
                    ..ProjectorSettings::default()
                },
                true,
            )
            .unwrap();
        assert_eq!(s.max_fps, 24.0);
        assert_eq!(settings::load(dir.path()).max_fps, 24.0);
    }

    #[test]
    fn preview_is_empty_before_any_frame() {
        let dir = tempfile::tempdir().unwrap();
        let engine = ProjectorEngine::spawn(dir.path().to_path_buf());
        assert!(engine.preview(None).is_none());
        engine.note_sent(true, 1000);
        assert_eq!(engine.status().frames_sent, 1);
    }

    /// Plays a real file as a gauge would drive it (at volume 0):
    /// `PROJECTOR_TEST_VIDEO=<path> cargo test -p infinity-projector --
    /// --ignored plays_a_file`.
    #[cfg(windows)]
    #[test]
    #[ignore = "needs a video file and an audio device"]
    #[allow(clippy::print_stdout)]
    fn plays_a_file_paced_and_capped() {
        use infinity_sim_tools_ipc::projector::PlayState;
        use projector_stream::Listener;
        use std::time::Duration;

        let video = std::env::var("PROJECTOR_TEST_VIDEO").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let engine = ProjectorEngine::spawn(dir.path().to_path_buf());
        engine.add_files(vec![video.into()]).unwrap();
        let report = |play: bool| StateReport {
            power: true,
            play,
            volume: 0.0,
            sim_paused: false,
            listener: Listener::default(),
            shown_seq: None,
            source: "test".into(),
        };
        // Powered and paused: the first picture appears, nothing else.
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(8) && engine.preview(None).is_none() {
            engine.report(report(false));
            std::thread::sleep(Duration::from_millis(20));
        }
        println!("first picture after {:?}", t.elapsed());
        let st = engine.status();
        println!("paused: {:?} audio {:?} {:?}", st.state, st.audio_device, st.audio_error);
        assert_eq!(st.state, PlayState::Paused);
        let first = engine.preview(None).unwrap().seq;

        // Play for two seconds, counting distinct frames.
        let mut frames = engine.frames();
        let mut seqs = std::collections::BTreeSet::new();
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) {
            engine.report(report(true));
            if let Some(f) = frames.borrow_and_update().clone() {
                seqs.insert(f.seq);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let st = engine.status();
        let pos = st.now.as_ref().unwrap().position_s;
        println!(
            "playing: {:?} pos {pos:.2}s, {} frames since first {first}, size {}x{}",
            st.state,
            seqs.len(),
            st.now.as_ref().unwrap().width,
            st.now.as_ref().unwrap().height
        );
        assert_eq!(st.state, PlayState::Playing);
        assert!((1.6..2.4).contains(&pos), "{pos}");
        // 30 fps source capped at 24: about 48 in two seconds.
        assert!((38..=50).contains(&seqs.len()), "{}", seqs.len());

        // Pausing holds the position.
        engine.report(report(false));
        std::thread::sleep(Duration::from_millis(300));
        let held = engine.status().now.unwrap().position_s;
        std::thread::sleep(Duration::from_millis(500));
        engine.report(report(false));
        let later = engine.status().now.unwrap().position_s;
        assert!((later - held).abs() < 0.05, "{held} -> {later}");

        // Seek, then play to the end: the playlist ends.
        engine.seek(2.5);
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(3) && engine.status().state != PlayState::Ended {
            engine.report(report(true));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(engine.status().state, PlayState::Ended);

        // Play pressed again starts the playlist over.
        engine.report(report(false));
        std::thread::sleep(Duration::from_millis(100));
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(2) && engine.status().state != PlayState::Playing {
            engine.report(report(true));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(engine.status().state, PlayState::Playing);
        assert!(engine.status().now.unwrap().position_s < 1.0);
    }
}
