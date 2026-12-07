// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The player thread: opens playlist items, keeps the sound queued, picks
//! the picture due on the screen and encodes it.
//!
//! The clock is the sound: the position heard is the end of what was
//! queued less what is still waiting in the queue. Without sound (a silent
//! file, no output device, or past the end of the file's sound) it is the
//! wall clock. A picture is sent once the clock is within the screen's
//! measured delay of it, so it lands on the screen with its sound.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use infinity_sim_tools_ipc::projector::{
    GaugeStatus, NowPlaying, PlayState, ProjectorSettings, ProjectorStatus,
};
use projector_stream::{Frame, REPORT_TTL_S, StateReport, Zone};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::audio::AudioOut;
use crate::media::{self, AudioReader, Media, Picture};
use crate::sync::{LatencyMeter, Resampler, WallClock, fit};
use crate::{Cmd, Shared, first_seq, lock};

/// Sound kept queued ahead of the device.
const AUDIO_AHEAD_S: f64 = 0.5;
/// The tick while something is loaded and powered, and while idle.
const TICK_BUSY: Duration = Duration::from_millis(4);
const TICK_IDLE: Duration = Duration::from_millis(50);
/// While paused, the frame on the screen is sent again this often, so a
/// gauge that was reloaded gets a picture.
const KEEPALIVE: Duration = Duration::from_secs(1);
/// How often a missing output device is looked for again.
const AUDIO_RETRY: Duration = Duration::from_secs(5);
/// Most pictures decoded in one tick when catching up.
const MAX_DECODES_PER_TICK: usize = 12;

pub(crate) fn spawn(
    shared: Arc<Shared>,
    rx: mpsc::Receiver<Cmd>,
    frames: watch::Sender<Option<Arc<Frame>>>,
) {
    let spawned = std::thread::Builder::new()
        .name("projector".into())
        .spawn(move || {
            if let Err(e) = media::init_thread() {
                warn!(error = %e, "projector: no Media Foundation");
                let mut st = lock(&shared.status);
                st.state = PlayState::Unsupported;
                st.error = Some(e.to_string());
                return;
            }
            Player::new(shared, frames).run(&rx);
        });
    if let Err(e) = spawned {
        warn!(error = %e, "projector: thread did not start");
    }
}

/// A playlist item being played.
struct Loaded {
    index: usize,
    path: String,
    title: String,
    max_width: u32,
    media: Media,
    resampler: Option<Resampler>,
    /// Media time at the end of the sound queued so far.
    audio_end_s: f64,
    /// Sound and video before this are dropped (after a seek: the readers
    /// land on the key frame before it).
    skip_until_s: f64,
    /// The clock once the sound is gone (or there is none).
    wall: Option<WallClock>,
    /// The next decoded picture, not yet due.
    next: Option<Picture>,
    /// The newest picture due, waiting for the frame-rate cap.
    pending: Option<Picture>,
    /// The position last computed, for the status.
    pos_s: f64,
}

struct Player {
    shared: Arc<Shared>,
    frames: watch::Sender<Option<Arc<Frame>>>,
    audio: Option<AudioOut>,
    audio_error: Option<String>,
    audio_tried: Option<Instant>,
    loaded: Option<Loaded>,
    report: Option<(StateReport, Instant)>,
    latency: LatencyMeter,
    seq: u64,
    last_frame: Option<Arc<Frame>>,
    last_send: Option<Instant>,
    /// Latched until play is pressed again, a video is selected or the
    /// playlist is edited.
    ended: bool,
    /// The playlist's items and repeat as last seen, to notice edits.
    seen: (Vec<String>, bool),
    error: Option<(usize, String)>,
    /// What was last shown on the screen (power, playing), for logging.
    was: (bool, bool),
}

impl Player {
    fn new(shared: Arc<Shared>, frames: watch::Sender<Option<Arc<Frame>>>) -> Self {
        Self {
            shared,
            frames,
            audio: None,
            audio_error: None,
            audio_tried: None,
            loaded: None,
            report: None,
            latency: LatencyMeter::default(),
            seq: first_seq(),
            last_frame: None,
            last_send: None,
            ended: false,
            seen: (Vec::new(), false),
            error: None,
            was: (false, false),
        }
    }

    fn run(mut self, rx: &mpsc::Receiver<Cmd>) {
        let mut tick = TICK_IDLE;
        loop {
            match rx.recv_timeout(tick) {
                Ok(cmd) => {
                    self.command(cmd);
                    while let Ok(cmd) = rx.try_recv() {
                        self.command(cmd);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            tick = self.step(Instant::now());
        }
        if let Some(a) = &self.audio {
            a.set_running(false);
        }
        info!("projector: stopped");
    }

    fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Report(r, at) => {
                if let Some(seq) = r.shown_seq {
                    self.latency.shown(seq, at);
                }
                self.report = Some((r, at));
            }
            Cmd::Goodbye(source) => {
                if self.report.as_ref().is_some_and(|(r, _)| r.source == source) {
                    info!(%source, "projector: gauge said goodbye");
                    self.report = None;
                }
            }
            Cmd::Select(n) => {
                self.unload();
                self.ended = false;
                self.error = None;
                info!(item = n, "projector: selected");
            }
            Cmd::Seek(pos) => {
                if let Some(l) = self.loaded.as_mut() {
                    let pos = l.media.duration_s.map_or(pos, |d| pos.min((d - 0.5).max(0.0)));
                    if let Err(e) = seek(l, self.audio.as_ref(), pos) {
                        warn!(error = %e, "projector: seek failed");
                    }
                }
            }
        }
    }

    fn settings(&self) -> ProjectorSettings {
        lock(&self.shared.settings).clone()
    }

    /// The gauge's report, if it is recent.
    fn live_report(&self, now: Instant) -> Option<&StateReport> {
        self.report
            .as_ref()
            .filter(|(_, at)| now.saturating_duration_since(*at).as_secs_f64() < REPORT_TTL_S)
            .map(|(r, _)| r)
    }

    fn unload(&mut self) {
        self.loaded = None;
        if let Some(a) = &self.audio {
            a.set_running(false);
            a.clear();
        }
    }

    /// Opens the output device, at most every [`AUDIO_RETRY`].
    fn ensure_audio(&mut self, now: Instant) {
        if self.audio.as_ref().is_some_and(AudioOut::failed) {
            warn!("projector: audio device lost");
            self.audio = None;
            // Re-open the item at its place, on the new device.
            if let Some(l) = self.loaded.take() {
                let (index, pos) = (l.index, l.pos_s);
                self.open(index, pos);
            }
        }
        if self.audio.is_some()
            || self
                .audio_tried
                .is_some_and(|t| now.saturating_duration_since(t) < AUDIO_RETRY)
        {
            return;
        }
        self.audio_tried = Some(now);
        match AudioOut::open() {
            Ok(a) => {
                info!(device = %a.device, rate = a.rate, channels = a.channels, "projector: audio device open");
                self.audio = Some(a);
                self.audio_error = None;
            }
            Err(e) => {
                if self.audio_error.as_deref() != Some(&e) {
                    warn!(error = %e, "projector: no audio device");
                }
                self.audio_error = Some(e);
            }
        }
    }

    fn open(&mut self, index: usize, at_s: f64) {
        let Some(path) = lock(&self.shared.playlist).items.get(index).cloned() else {
            return;
        };
        let max_width = self.settings().max_width;
        let (rate, channels) = self.audio.as_ref().map_or((48_000, 2), |a| (a.rate, a.channels));
        match media::open(Path::new(&path), max_width, rate, channels) {
            Ok(mut m) => {
                // Without a device there is nothing to hear: play silently.
                if self.audio.is_none() {
                    m.audio = None;
                }
                let resampler = m
                    .audio
                    .as_ref()
                    .map(|a: &AudioReader| Resampler::new(a.rate, a.channels, rate, channels));
                let (w, h) = m.video.size();
                info!(
                    path = %path, width = w, height = h, audio = m.audio.is_some(),
                    duration_s = ?m.duration_s, "projector: opened"
                );
                let mut l = Loaded {
                    index,
                    title: title(&path),
                    path,
                    max_width,
                    wall: m.audio.is_none().then(|| WallClock::at(0.0)),
                    media: m,
                    resampler,
                    audio_end_s: 0.0,
                    skip_until_s: 0.0,
                    next: None,
                    pending: None,
                    pos_s: 0.0,
                };
                if let Some(a) = &self.audio {
                    a.clear();
                }
                if at_s > 0.0
                    && let Err(e) = seek(&mut l, self.audio.as_ref(), at_s)
                {
                    warn!(error = %e, "projector: could not resume at {at_s:.1}s");
                }
                self.loaded = Some(l);
                self.error = None;
                // The new item's first picture replaces the old one's.
                self.last_frame = None;
            }
            Err(e) => {
                warn!(error = %e, path = %path, "projector: cannot play");
                self.error = Some((index, e.to_string()));
                self.loaded = None;
            }
        }
    }

    /// One tick: returns how long to wait for the next.
    fn step(&mut self, now: Instant) -> Duration {
        let settings = self.settings();
        let playlist = lock(&self.shared.playlist).clone();
        let report = self.live_report(now).cloned();
        let power = report.as_ref().is_some_and(|r| r.power);
        let playing = report
            .as_ref()
            .is_some_and(|r| r.power && r.play && !r.sim_paused);

        if (power, playing) != self.was {
            info!(power, playing, "projector: sim state");
            // Play pressed again after the end (or a failure): start over.
            if playing && !self.was.1 && (self.ended || self.error.is_some()) {
                self.ended = false;
                self.error = None;
            }
            self.was = (power, playing);
        }
        if (&playlist.items, playlist.repeat) != (&self.seen.0, self.seen.1) {
            self.seen = (playlist.items.clone(), playlist.repeat);
            self.ended = false;
        }

        // The playlist moved under the loaded item, or the picture size
        // changed: reload (at the same place for a size change).
        if let Some(l) = &self.loaded {
            let same_item = playlist.items.get(playlist.current) == Some(&l.path)
                && playlist.current == l.index;
            if !same_item {
                self.unload();
                self.ended = false;
                self.error = None;
            } else if l.max_width != settings.max_width {
                let (index, pos) = (l.index, l.pos_s);
                self.unload();
                self.open(index, pos);
            }
        }
        if self.error.as_ref().is_some_and(|(i, _)| *i != playlist.current) {
            self.error = None;
        }

        if power {
            self.ensure_audio(now);
            if self.loaded.is_none() && !self.ended && self.error.is_none() && !playlist.items.is_empty() {
                self.open(playlist.current, 0.0);
            }
        }

        let gain = report.as_ref().map_or(0.0, StateReport::gain) as f32 * settings.volume;
        if let Some(a) = &self.audio {
            a.set_running(playing && self.loaded.is_some());
            a.set_gain(gain);
        }

        if let Some(mut l) = self.loaded.take() {
            let result = self.advance(&mut l, &settings, power, playing, now);
            match result {
                Ok(true) => {
                    self.loaded = Some(l);
                }
                Ok(false) => {
                    // The item finished.
                    drop(l);
                    self.finished(&playlist);
                }
                Err(e) => {
                    warn!(error = %e, path = %l.path, "projector: playback failed");
                    self.error = Some((l.index, e.to_string()));
                    self.unload();
                }
            }
        }

        // Paused or holding: keep the screen's picture alive.
        if power
            && let Some(f) = &self.last_frame
            && self
                .last_send
                .is_none_or(|t| now.saturating_duration_since(t) >= KEEPALIVE)
        {
            self.frames.send_replace(Some(Arc::clone(f)));
            self.last_send = Some(now);
        }

        self.publish_status(&playlist, report.as_ref(), gain, power, playing, now);
        if power && self.loaded.is_some() {
            TICK_BUSY
        } else {
            TICK_IDLE
        }
    }

    /// The next item, or the end of the playlist.
    fn finished(&mut self, playlist: &infinity_sim_tools_ipc::projector::Playlist) {
        self.unload();
        let next = playlist.current + 1;
        let next = if next < playlist.items.len() {
            Some(next)
        } else if playlist.repeat && !playlist.items.is_empty() {
            Some(0)
        } else {
            None
        };
        match next {
            Some(n) => {
                self.set_current(n);
                info!(item = n, "projector: next item");
            }
            None => {
                info!("projector: playlist ended");
                self.ended = true;
                // Play again starts from the top.
                self.set_current(0);
                // Nothing more to show: let the screen go to no-signal.
                self.last_frame = None;
            }
        }
    }

    fn set_current(&self, n: usize) {
        let mut p = lock(&self.shared.playlist);
        p.current = n;
        let saved = p.clone();
        drop(p);
        if let Err(e) = crate::settings::save_playlist(&self.shared.app_data, &saved) {
            warn!(error = %e, "projector: playlist not saved");
        }
    }

    /// Feeds the sound and sends the picture due. `Ok(false)` once the
    /// item has played out.
    fn advance(
        &mut self,
        l: &mut Loaded,
        settings: &ProjectorSettings,
        power: bool,
        playing: bool,
        now: Instant,
    ) -> crate::Result<bool> {
        // The sound, kept queued whether playing or not (so play starts at
        // once).
        if let (Some(out), Some(reader)) = (&self.audio, l.media.audio.as_mut()) {
            let ahead = (AUDIO_AHEAD_S * f64::from(out.rate)) as usize;
            while out.queued_frames() < ahead && !reader.ended() {
                let Some(sound) = reader.next()? else { break };
                let src_ch = reader.channels.max(1);
                let src_rate = f64::from(reader.rate.max(1));
                let mut samples = &sound.samples[..];
                let mut pts = sound.pts_s;
                // Before the seek target: drop.
                if pts < l.skip_until_s {
                    let skip = (((l.skip_until_s - pts) * src_rate) as usize).min(samples.len() / src_ch);
                    samples = &samples[skip * src_ch..];
                    pts += skip as f64 / src_rate;
                }
                if samples.is_empty() {
                    continue;
                }
                let n = samples.len() / src_ch;
                let out_samples = match l.resampler.as_mut() {
                    Some(r) => r.process(samples),
                    None => samples.to_vec(),
                };
                out.push(&out_samples);
                l.audio_end_s = pts + n as f64 / src_rate;
            }
        }

        // The clock.
        let audio_live = match (&self.audio, &l.media.audio) {
            (Some(out), Some(reader)) => !(reader.ended() && out.queued_frames() == 0),
            _ => false,
        };
        let pos = if audio_live {
            let out = self.audio.as_ref().map_or(0.0, |o| {
                l.audio_end_s - o.queued_frames() as f64 / f64::from(o.rate.max(1))
            });
            l.wall = None;
            out
        } else {
            let wall = l.wall.get_or_insert_with(|| WallClock::at(l.pos_s));
            wall.set_running(playing, now);
            wall.now(now)
        };
        l.pos_s = pos.max(0.0);

        // A freshly opened item shows its first picture, so a projector
        // switched on paused is not blank.
        if power && self.last_frame.is_none() && l.pending.is_none() {
            if l.next.is_none() {
                l.next = next_picture(l)?;
            }
            if let Some(p) = l.next.clone() {
                self.send(&p, settings, now)?;
            }
        }

        if playing {
            let lead = if settings.auto_sync {
                self.latency.estimate().as_secs_f64()
            } else {
                0.0
            } + f64::from(settings.sync_offset_ms) / 1000.0;
            let due = pos + lead;
            for _ in 0..MAX_DECODES_PER_TICK {
                if l.next.is_none() {
                    l.next = next_picture(l)?;
                }
                match l.next.take() {
                    Some(p) if p.pts_s <= due => l.pending = Some(p),
                    other => {
                        l.next = other;
                        break;
                    }
                }
            }
            let min_gap = Duration::from_secs_f32(1.0 / settings.max_fps.max(1.0));
            let room = self
                .last_send
                .is_none_or(|t| now.saturating_duration_since(t) >= min_gap);
            if room && let Some(p) = l.pending.take() {
                self.send(&p, settings, now)?;
            }
        }

        let video_done = l.media.video.ended() && l.next.is_none() && l.pending.is_none();
        let sound_done = !audio_live;
        Ok(!(video_done && sound_done))
    }

    /// Encodes `p` and makes it the frame to send.
    fn send(&mut self, p: &Picture, settings: &ProjectorSettings, now: Instant) -> crate::Result<()> {
        let frame = Arc::new(encode(p, settings, self.seq)?);
        self.seq += 1;
        self.latency.sent(frame.seq, now);
        *lock(&self.shared.latest) = Some(Arc::clone(&frame));
        self.frames.send_replace(Some(Arc::clone(&frame)));
        self.last_frame = Some(frame);
        self.last_send = Some(now);
        Ok(())
    }

    fn publish_status(
        &mut self,
        playlist: &infinity_sim_tools_ipc::projector::Playlist,
        report: Option<&StateReport>,
        gain: f32,
        power: bool,
        playing: bool,
        now: Instant,
    ) {
        let state = if playlist.items.is_empty() {
            PlayState::Empty
        } else if self.error.is_some() {
            PlayState::Error
        } else if !power {
            PlayState::Off
        } else if self.ended {
            PlayState::Ended
        } else if playing && self.loaded.is_some() {
            PlayState::Playing
        } else {
            PlayState::Paused
        };
        let gauge = self.report.as_ref().map(|(r, at)| GaugeStatus {
            source: r.source.clone(),
            power: r.power,
            play: r.play,
            volume: r.volume,
            sim_paused: r.sim_paused,
            zone: zone_name(r.listener.zone).to_owned(),
            distance_m: r.listener.distance_m,
            age_ms: now.saturating_duration_since(*at).as_millis() as u64,
        });
        let now_playing = self.loaded.as_ref().map(|l| {
            let (width, height) = self.last_frame.as_ref().map_or_else(
                || fit_for(l),
                |f| (f.width, f.height),
            );
            NowPlaying {
                index: l.index,
                title: l.title.clone(),
                path: l.path.clone(),
                position_s: l.pos_s,
                duration_s: l.media.duration_s,
                width,
                height,
                has_audio: l.media.audio.is_some(),
            }
        });
        let mut st = self.shared.status.lock().unwrap_or_else(PoisonError::into_inner);
        let ProjectorStatus {
            frames_sent,
            frames_failed,
            fps,
            wire_kbps,
            ..
        } = *st;
        *st = ProjectorStatus {
            state,
            error: self.error.as_ref().map(|(_, e)| e.clone()),
            gauge: report.and(gauge),
            now: now_playing,
            gain: if playing { gain } else { 0.0 },
            audio_device: self.audio.as_ref().map(|a| a.device.clone()),
            audio_error: self.audio_error.clone(),
            latency_ms: self.latency.estimate().as_secs_f32() * 1000.0,
            fps,
            wire_kbps,
            frames_sent,
            frames_failed,
        };
    }
}

fn fit_for(l: &Loaded) -> (u32, u32) {
    let (w, h) = l.media.video.size();
    fit(w, h, l.max_width)
}

/// The next picture at or after the seek target.
fn next_picture(l: &mut Loaded) -> crate::Result<Option<Picture>> {
    loop {
        let Some(p) = l.media.video.next()? else {
            return Ok(None);
        };
        if p.pts_s + 0.001 >= l.skip_until_s {
            return Ok(Some(p));
        }
    }
}

fn seek(l: &mut Loaded, out: Option<&AudioOut>, pos: f64) -> crate::Result<()> {
    l.media.video.seek(pos)?;
    if let Some(a) = l.media.audio.as_mut() {
        a.seek(pos)?;
    }
    if let Some(out) = out {
        out.clear();
    }
    if let Some(r) = l.resampler.as_mut() {
        r.reset();
    }
    l.skip_until_s = pos;
    l.audio_end_s = pos;
    l.pos_s = pos;
    l.next = None;
    l.pending = None;
    l.wall = l.media.audio.is_none().then(|| WallClock::at(pos));
    Ok(())
}

/// Scales `p` to fit the setting if the decoder did not, and encodes it.
fn encode(p: &Picture, settings: &ProjectorSettings, seq: u64) -> crate::Result<Frame> {
    let (w, h) = fit(p.width, p.height, settings.max_width);
    let scaled;
    let (rgb, w, h) = if (w, h) == (p.width, p.height) {
        (&p.rgb[..], p.width, p.height)
    } else {
        let img = image::RgbImage::from_raw(p.width, p.height, p.rgb.clone())
            .ok_or_else(|| crate::ProjectorError::Encode("picture size mismatch".into()))?;
        scaled = image::imageops::resize(&img, w, h, image::imageops::FilterType::Triangle);
        (scaled.as_raw().as_slice(), w, h)
    };
    let mut jpeg = Vec::with_capacity(32 * 1024);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, settings.jpeg_quality)
        .encode(rgb, w, h, image::ExtendedColorType::Rgb8)
        .map_err(|e| crate::ProjectorError::Encode(e.to_string()))?;
    Ok(Frame {
        seq,
        width: w,
        height: h,
        jpeg,
    })
}

fn title(path: &str) -> String {
    PathBuf::from(path)
        .file_stem()
        .map_or_else(|| path.to_owned(), |s| s.to_string_lossy().into_owned())
}

fn zone_name(z: Zone) -> &'static str {
    match z {
        Zone::Unknown => "unknown",
        Zone::Cabin => "cabin",
        Zone::Cockpit => "cockpit",
        Zone::Outside => "outside",
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn encode_scales_down_and_makes_a_jpeg() {
        let p = Picture {
            pts_s: 0.0,
            width: 1280,
            height: 720,
            rgb: vec![90; 1280 * 720 * 3],
        };
        let f = encode(&p, &ProjectorSettings::default(), 42).unwrap();
        assert_eq!((f.width, f.height, f.seq), (480, 270, 42));
        assert_eq!(&f.jpeg[..2], &[0xFF, 0xD8]);
        // A low-resolution frame is small on the wire.
        assert!(f.jpeg.len() < 40_000, "{}", f.jpeg.len());
    }

    #[test]
    fn titles_are_file_stems() {
        assert_eq!(title("C:\\films\\Airplane!.mp4"), "Airplane!");
    }
}
