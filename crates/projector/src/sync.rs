// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The pure parts of playback, kept apart so they can be tested without a
//! video or a sound card: the picture's size, the sound's resampling, the
//! picture's measured delay and the clock used when there is no sound.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// The picture size for a `src_w × src_h` video: its aspect, inside a
/// 16:9 box `max_w` wide, even on both sides (JPEG and the scaler like
/// that), never below 2.
pub fn fit(src_w: u32, src_h: u32, max_w: u32) -> (u32, u32) {
    let max_w = max_w.max(2);
    let max_h = (max_w * 9 / 16).max(2);
    if src_w == 0 || src_h == 0 {
        return (max_w & !1, max_h & !1);
    }
    let aspect = f64::from(src_w) / f64::from(src_h);
    let (mut w, mut h) = if aspect >= f64::from(max_w) / f64::from(max_h) {
        (f64::from(max_w), f64::from(max_w) / aspect)
    } else {
        (f64::from(max_h) * aspect, f64::from(max_h))
    };
    // Never upscale a small video.
    if src_w < w as u32 {
        (w, h) = (f64::from(src_w), f64::from(src_h));
    }
    let even = |v: f64| ((v.round() as u32) & !1).max(2);
    (even(w), even(h))
}

/// Converts interleaved float audio between rates and channel counts:
/// linear interpolation, which is plenty for a cabin projector, and a
/// plain channel map (mono to every channel; otherwise the first channels
/// in order, with any extra output channels silent).
#[derive(Debug, Clone)]
pub struct Resampler {
    src_rate: u32,
    src_ch: usize,
    dst_rate: u32,
    dst_ch: usize,
    /// Position of the next output frame, in source frames counted from
    /// `prev` (the previous input's last frame) at 0.
    pos: f64,
    /// The last source frame of the previous input, for interpolating
    /// across inputs.
    prev: Vec<f32>,
}

impl Resampler {
    pub fn new(src_rate: u32, src_ch: usize, dst_rate: u32, dst_ch: usize) -> Self {
        Self {
            src_rate: src_rate.max(1),
            src_ch: src_ch.max(1),
            dst_rate: dst_rate.max(1),
            dst_ch: dst_ch.max(1),
            pos: 1.0,
            prev: vec![0.0; src_ch.max(1)],
        }
    }

    pub fn is_identity(&self) -> bool {
        self.src_rate == self.dst_rate && self.src_ch == self.dst_ch
    }

    /// Forget the history, as after a seek.
    pub fn reset(&mut self) {
        self.pos = 1.0;
        self.prev.iter_mut().for_each(|v| *v = 0.0);
    }

    /// One source frame to the output's channels.
    fn map(&self, frame: &[f32], out: &mut Vec<f32>) {
        for c in 0..self.dst_ch {
            out.push(if self.src_ch == 1 {
                frame[0]
            } else {
                frame.get(c).copied().unwrap_or(0.0)
            });
        }
    }

    pub fn process(&mut self, input: &[f32]) -> Vec<f32> {
        if self.is_identity() {
            return input.to_vec();
        }
        let n = input.len() / self.src_ch;
        if n == 0 {
            return Vec::new();
        }
        if self.src_rate == self.dst_rate {
            let mut out = Vec::with_capacity(n * self.dst_ch);
            for f in input.chunks_exact(self.src_ch) {
                self.map(f, &mut out);
            }
            return out;
        }
        let step = f64::from(self.src_rate) / f64::from(self.dst_rate);
        // Source frame `i` (i = -1 is `prev`).
        let frame = |i: isize| -> &[f32] {
            if i < 0 {
                &self.prev
            } else {
                let i = i as usize;
                &input[i * self.src_ch..(i + 1) * self.src_ch]
            }
        };
        let mut out = Vec::with_capacity(((n as f64 / step) as usize + 2) * self.dst_ch);
        let mut mixed = vec![0.0f32; self.src_ch];
        // `pos` counts from `prev` (index -1).
        while self.pos < n as f64 {
            let i = self.pos.floor() as isize - 1;
            let t = (self.pos - self.pos.floor()) as f32;
            let (a, b) = (frame(i), frame(i + 1));
            for c in 0..self.src_ch {
                mixed[c] = a[c] + (b[c] - a[c]) * t;
            }
            self.map(&mixed, &mut out);
            self.pos += step;
        }
        self.pos -= n as f64;
        let last = (n - 1) * self.src_ch;
        self.prev.copy_from_slice(&input[last..last + self.src_ch]);
        out
    }
}

/// The picture's delay from being sent to being on the screen, measured
/// from the gauge's `shown_seq`.
#[derive(Debug)]
pub struct LatencyMeter {
    sent: VecDeque<(u64, Instant)>,
    last_shown: Option<u64>,
    estimate: Duration,
}

/// Before anything is measured: one sim frame there, one back.
pub const INITIAL_LATENCY: Duration = Duration::from_millis(80);
/// The most the measurement is trusted to.
pub const MAX_LATENCY: Duration = Duration::from_millis(600);
const KEEP: usize = 128;

impl Default for LatencyMeter {
    fn default() -> Self {
        Self {
            sent: VecDeque::with_capacity(KEEP),
            last_shown: None,
            estimate: INITIAL_LATENCY,
        }
    }
}

impl LatencyMeter {
    pub fn sent(&mut self, seq: u64, at: Instant) {
        if self.sent.len() == KEEP {
            self.sent.pop_front();
        }
        self.sent.push_back((seq, at));
    }

    /// The gauge reports `seq` on the screen at `now`. Only a newly shown
    /// frame is a measurement.
    pub fn shown(&mut self, seq: u64, now: Instant) {
        if self.last_shown == Some(seq) {
            return;
        }
        self.last_shown = Some(seq);
        let Some(&(_, at)) = self.sent.iter().find(|(s, _)| *s == seq) else {
            return;
        };
        let sample = now.saturating_duration_since(at).min(MAX_LATENCY);
        // A slow average: one late report must not jerk the picture.
        let est = self.estimate.as_secs_f64() * 0.9 + sample.as_secs_f64() * 0.1;
        self.estimate = Duration::from_secs_f64(est);
    }

    pub fn estimate(&self) -> Duration {
        self.estimate
    }
}

/// A media clock from the wall clock, for a video without sound (or once
/// its sound has ended): runs only while started.
#[derive(Debug, Clone, Copy, Default)]
pub struct WallClock {
    base_s: f64,
    since: Option<Instant>,
}

impl WallClock {
    pub fn at(pos_s: f64) -> Self {
        Self {
            base_s: pos_s,
            since: None,
        }
    }

    pub fn now(&self, now: Instant) -> f64 {
        self.base_s + self.since.map_or(0.0, |s| now.saturating_duration_since(s).as_secs_f64())
    }

    pub fn set_running(&mut self, running: bool, now: Instant) {
        match (running, self.since) {
            (true, None) => self.since = Some(now),
            (false, Some(_)) => {
                self.base_s = self.now(now);
                self.since = None;
            }
            _ => {}
        }
    }
}

/// Per-second counters for the status.
#[derive(Debug)]
pub struct Rate {
    window: Instant,
    count: f64,
    last: f32,
}

impl Rate {
    pub fn new(now: Instant) -> Self {
        Self {
            window: now,
            count: 0.0,
            last: 0.0,
        }
    }

    pub fn add(&mut self, n: f64, now: Instant) {
        self.roll(now);
        self.count += n;
    }

    pub fn per_second(&mut self, now: Instant) -> f32 {
        self.roll(now);
        self.last
    }

    fn roll(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.window).as_secs_f64();
        if dt >= 1.0 {
            // A window with nothing in it for over two seconds reads zero.
            self.last = if dt < 2.0 { (self.count / dt) as f32 } else { 0.0 };
            self.count = 0.0;
            self.window = now;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn fit_keeps_aspect_inside_the_box() {
        assert_eq!(fit(1920, 1080, 480), (480, 270));
        // Scope: wider than 16:9, limited by width.
        assert_eq!(fit(2390, 1000, 480), (480, 200));
        // 4:3: limited by the box's height.
        assert_eq!(fit(1440, 1080, 480), (360, 270));
        // Small videos are not upscaled.
        assert_eq!(fit(320, 240, 480), (320, 240));
        // Odd sizes come out even.
        let (w, h) = fit(1001, 563, 481);
        assert_eq!((w % 2, h % 2), (0, 0));
        assert_eq!(fit(0, 0, 480), (480, 270));
    }

    #[test]
    fn identity_passes_through() {
        let mut r = Resampler::new(48_000, 2, 48_000, 2);
        assert_eq!(r.process(&[0.1, 0.2, 0.3, 0.4]), vec![0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn resampling_keeps_length_and_continuity_across_inputs() {
        let mut r = Resampler::new(44_100, 1, 48_000, 2);
        // A ramp, fed in uneven pieces.
        let src: Vec<f32> = (0..44_100).map(|i| i as f32 / 44_100.0).collect();
        let mut out = Vec::new();
        for piece in src.chunks(997) {
            out.extend(r.process(piece));
        }
        let frames = out.len() / 2;
        assert!((frames as i64 - 48_000).abs() <= 2, "{frames}");
        // Mono went to both channels; the ramp stays monotonic (no jumps
        // at the piece boundaries).
        for f in out.chunks(2) {
            assert_eq!(f[0], f[1]);
        }
        for w in out.chunks(2).collect::<Vec<_>>().windows(2) {
            assert!(w[1][0] >= w[0][0] - 1e-6);
            assert!(w[1][0] - w[0][0] < 0.001);
        }
    }

    #[test]
    fn channels_map_down_and_up() {
        let mut down = Resampler::new(48_000, 6, 48_000, 2);
        assert_eq!(down.process(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]), vec![1.0, 2.0]);
        let mut up = Resampler::new(48_000, 2, 48_000, 4);
        assert_eq!(up.process(&[1.0, 2.0]), vec![1.0, 2.0, 0.0, 0.0]);
    }

    #[test]
    fn latency_is_measured_from_newly_shown_frames() {
        let t0 = Instant::now();
        let mut m = LatencyMeter::default();
        for seq in 0..100u64 {
            m.sent(seq, t0 + Duration::from_millis(seq * 40));
        }
        for seq in 0..100u64 {
            m.shown(seq, t0 + Duration::from_millis(seq * 40 + 200));
            // Repeats of the same frame are not new measurements.
            m.shown(seq, t0 + Duration::from_millis(seq * 40 + 900));
        }
        let ms = m.estimate().as_millis();
        assert!((190..=210).contains(&ms), "{ms}");
        // An unknown seq changes nothing.
        m.shown(10_000, t0);
        assert_eq!(m.estimate().as_millis(), ms);
    }

    #[test]
    fn wall_clock_runs_only_while_started() {
        let t0 = Instant::now();
        let mut c = WallClock::at(10.0);
        assert_eq!(c.now(t0 + Duration::from_secs(5)), 10.0);
        c.set_running(true, t0);
        assert_eq!(c.now(t0 + Duration::from_secs(2)), 12.0);
        c.set_running(false, t0 + Duration::from_secs(2));
        assert_eq!(c.now(t0 + Duration::from_secs(9)), 12.0);
    }

    #[test]
    fn rate_reads_per_second() {
        let t0 = Instant::now();
        let mut r = Rate::new(t0);
        for i in 0..24 {
            r.add(1.0, t0 + Duration::from_millis(i * 40));
        }
        let fps = r.per_second(t0 + Duration::from_millis(1000));
        assert!((23.0..=25.0).contains(&fps), "{fps}");
        assert_eq!(r.per_second(t0 + Duration::from_secs(5)), 0.0);
    }
}
