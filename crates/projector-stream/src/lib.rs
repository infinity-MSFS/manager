// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The DC-10 cabin projector's wire between the Infinity Manager and the
//! in-sim screen gauge.
//!
//! The manager plays a local video file: it decodes it, plays the sound on
//! the PC's own audio device and sends the picture to the gauge as small
//! JPEG frames. The gauge draws them on the cabin screen. They talk over an
//! `infinity-bridge` CommBus⇄WebSocket relay, which carries JSON:
//!
//! ```text
//! gauge   ──event  STATE_EVENT  (StateReport, ~10 Hz)───────────►  manager
//! gauge   ──event  GOODBYE_EVENT (Goodbye, as the gauge is killed)─►  manager
//! manager ──command CHUNK_COMMAND (Chunk, acked, one per piece)───►  gauge
//! ```
//!
//! * The sim controls the projector through three local variables, which
//!   the gauge reads and reports: [`LVAR_POWER`], [`LVAR_PLAY`] and
//!   [`LVAR_VOLUME`]. The manager never writes them.
//! * The gauge also reports where the listener is ([`Listener`]), so the
//!   manager can scale the sound by it ([`listener_gain`]): full in the
//!   cabin near the screen, faint in the cockpit, silent outside.
//! * Silence from the gauge (no report for [`REPORT_TTL_S`]) counts as the
//!   projector being off.
//! * A frame is a baseline JPEG, at most [`MAX_WIDTH`] × [`MAX_HEIGHT`],
//!   cut into base64 pieces small enough for the CommBus hop
//!   ([`CHUNK_CHARS`]). Every piece carries the frame header, so any piece
//!   can start a frame.
//! * The gauge reassembles ([`Reassembler`]) with hard limits, so garbage
//!   can never exhaust the WASM module, and decodes with the `decode`
//!   feature ([`decode_rgba`]).
//!
//! Both ends depend on THIS crate, so the names and shapes cannot drift.
//! No panics, no `unsafe`, no OS calls: it builds for `wasm32-wasip1`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

/// Gauge → manager, fire-and-forget: a [`StateReport`].
pub const STATE_EVENT: &str = "projector.state";
/// Gauge → manager, fire-and-forget, sent once as the gauge is killed: a
/// [`Goodbye`].
pub const GOODBYE_EVENT: &str = "projector.goodbye";
/// Manager → gauge, acked: one [`Chunk`].
pub const CHUNK_COMMAND: &str = "projector.chunk";

/// The relay's WebSocket port and namespace (`10-systems`,
/// `coherent/bridge/Main.res`).
pub const PORT: u16 = 9882;
pub const NAMESPACE: &str = "dc10_projector";

/// Projector power, 0/1. Off: no picture, no sound.
pub const LVAR_POWER: &str = "L:AD_PROJECTOR_POWER";
/// Play (1) or pause (0) while powered.
pub const LVAR_PLAY: &str = "L:AD_PROJECTOR_PLAY";
/// The projector's own volume, 0–100. Multiplies the manager's volume
/// setting and the listener's gain.
pub const LVAR_VOLUME: &str = "L:AD_PROJECTOR_VOLUME";

/// How often the gauge reports, seconds.
pub const REPORT_PERIOD_S: f64 = 0.1;
/// A gauge silent this long is treated as gone (projector off).
pub const REPORT_TTL_S: f64 = 3.0;

/// Base64 characters per chunk, as every manager→gauge stream uses.
pub const CHUNK_CHARS: usize = 6 * 1024;
/// Largest frame either end accepts.
pub const MAX_WIDTH: u32 = 1024;
pub const MAX_HEIGHT: u32 = 1024;
/// Most chunks a frame may claim (~768 KB of base64).
pub const MAX_CHUNKS: u32 = 128;
/// The highest frame rate the manager sends.
pub const MAX_FPS: f32 = 24.0;
/// A frame `seq` this far BELOW the last completed one means the sender
/// restarted (it counts from the wall clock, so it never goes backwards on
/// its own); the receiver resets rather than ignoring it forever.
pub const RESTART_GAP: u64 = 100_000;

// ---------------------------------------------------------------------------
// State report
// ---------------------------------------------------------------------------

/// What the gauge tells the manager every [`REPORT_PERIOD_S`] while it is
/// up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StateReport {
    /// [`LVAR_POWER`] is set.
    pub power: bool,
    /// [`LVAR_PLAY`] is set.
    pub play: bool,
    /// [`LVAR_VOLUME`], 0–100.
    pub volume: f64,
    /// The sim is paused (or in a menu): playback holds.
    #[serde(default)]
    pub sim_paused: bool,
    /// Where the listener is, for the sound.
    #[serde(default)]
    pub listener: Listener,
    /// The `seq` of the frame on the screen now, so the manager can measure
    /// how late the picture is and delay the sound to match.
    #[serde(default)]
    pub shown_seq: Option<u64>,
    /// Which gauge is reporting; unique among the gauges up at once.
    #[serde(default)]
    pub source: String,
}

/// A gauge leaving: it will send no more reports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goodbye {
    #[serde(default)]
    pub source: String,
}

/// Where the camera is, as the gauge can tell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Listener {
    pub zone: Zone,
    /// Distance from the camera to the screen, metres, when the gauge knows
    /// it (in the cabin).
    #[serde(default)]
    pub distance_m: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Zone {
    /// The gauge cannot tell: played at full level rather than muted.
    #[default]
    Unknown,
    /// In the passenger cabin, with the screen.
    Cabin,
    /// On the flight deck, behind the cockpit door.
    Cockpit,
    /// Any outside or free camera.
    Outside,
}

/// Inside this distance the sound is at full level.
pub const FULL_LEVEL_M: f64 = 3.0;
/// The quietest the cabin gets, however far from the screen.
pub const CABIN_FLOOR: f64 = 0.2;
/// Through the cockpit door.
pub const COCKPIT_GAIN: f64 = 0.06;

/// The listener's gain, 0–1: full in the cabin within [`FULL_LEVEL_M`] of
/// the screen, falling as 1/distance beyond it to [`CABIN_FLOOR`]; faint in
/// the cockpit; silent outside.
pub fn listener_gain(l: &Listener) -> f64 {
    match l.zone {
        Zone::Unknown => 1.0,
        Zone::Outside => 0.0,
        Zone::Cockpit => COCKPIT_GAIN,
        Zone::Cabin => match l.distance_m {
            Some(d) if d.is_finite() && d > FULL_LEVEL_M => (FULL_LEVEL_M / d).max(CABIN_FLOOR),
            _ => 1.0,
        },
    }
}

impl StateReport {
    /// The report's part of the sound level, 0–1: the projector's own
    /// volume times the listener's gain. Zero when off or paused.
    pub fn gain(&self) -> f64 {
        if !self.power || !self.play || self.sim_paused {
            return 0.0;
        }
        let vol = if self.volume.is_finite() {
            (self.volume / 100.0).clamp(0.0, 1.0)
        } else {
            0.0
        };
        vol * listener_gain(&self.listener)
    }
}

// ---------------------------------------------------------------------------
// Frames and chunks
// ---------------------------------------------------------------------------

/// A JPEG-encoded picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    /// The JPEG bytes.
    pub jpeg: Vec<u8>,
}

/// One piece of a frame, as the [`CHUNK_COMMAND`] payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chunk {
    pub seq: u64,
    pub idx: u32,
    pub total: u32,
    pub w: u32,
    pub h: u32,
    /// This piece of the frame's base64.
    pub data: String,
}

/// Cut `frame` into chunks of at most `chunk_chars` base64 characters.
pub fn chunks(frame: &Frame, chunk_chars: usize) -> Vec<Chunk> {
    let b64 = B64.encode(&frame.jpeg);
    let size = chunk_chars.max(4);
    let total = b64.len().div_ceil(size).max(1) as u32;
    let pieces: Vec<&str> = if b64.is_empty() {
        vec![""]
    } else {
        b64.as_bytes()
            .chunks(size)
            // base64 is ASCII, so every split is on a char boundary.
            .map(|c| std::str::from_utf8(c).unwrap_or(""))
            .collect()
    };
    pieces
        .into_iter()
        .enumerate()
        .map(|(idx, data)| Chunk {
            seq: frame.seq,
            idx: idx as u32,
            total,
            w: frame.width,
            h: frame.height,
            data: data.to_owned(),
        })
        .collect()
}

/// Collects chunks back into frames. Keeps at most one frame in progress —
/// the newest `seq` seen — and never goes backwards (an older frame's late
/// chunk is dropped), except across a sender restart ([`RESTART_GAP`]).
#[derive(Debug, Default)]
pub struct Reassembler {
    building: Option<Building>,
    last_done: Option<u64>,
}

#[derive(Debug)]
struct Building {
    seq: u64,
    total: u32,
    w: u32,
    h: u32,
    parts: Vec<Option<String>>,
    have: u32,
}

impl Reassembler {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget everything, as after the screen was blanked.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feed one chunk. `None` while a frame is incomplete (or the chunk was
    /// stale), `Some(Ok(frame))` when one completes, `Some(Err(..))` for a
    /// chunk or frame that is refused.
    pub fn push(&mut self, c: Chunk) -> Option<Result<Frame, String>> {
        if c.total == 0 || c.total > MAX_CHUNKS || c.idx >= c.total {
            return Some(Err(format!("chunk {}/{} refused", c.idx, c.total)));
        }
        if c.w == 0 || c.h == 0 || c.w > MAX_WIDTH || c.h > MAX_HEIGHT {
            return Some(Err(format!("frame {}x{} refused", c.w, c.h)));
        }
        if c.data.len() > CHUNK_CHARS * 2 {
            return Some(Err(format!("chunk of {} chars refused", c.data.len())));
        }
        if let Some(last) = self.last_done {
            if c.seq.saturating_add(RESTART_GAP) < last {
                self.last_done = None;
                self.building = None;
            } else if c.seq <= last {
                return None;
            }
        }
        let fresh = match &self.building {
            Some(b) => c.seq > b.seq,
            None => true,
        };
        if fresh {
            self.building = Some(Building {
                seq: c.seq,
                total: c.total,
                w: c.w,
                h: c.h,
                parts: vec![None; c.total as usize],
                have: 0,
            });
        }
        let b = self.building.as_mut()?;
        if c.seq != b.seq {
            return None; // an older frame's straggler
        }
        if c.total != b.total || c.w != b.w || c.h != b.h {
            self.building = None;
            return Some(Err(format!("frame {} header changed mid-frame", c.seq)));
        }
        let slot = b.parts.get_mut(c.idx as usize)?;
        if slot.is_none() {
            *slot = Some(c.data);
            b.have += 1;
        }
        if b.have < b.total {
            return None;
        }
        let b = self.building.take()?;
        self.last_done = Some(b.seq);
        let joined: String = b.parts.into_iter().map(Option::unwrap_or_default).collect();
        let result = B64
            .decode(joined.as_bytes())
            .map_err(|e| format!("frame {}: bad base64: {e}", b.seq))
            .and_then(|jpeg| {
                if jpeg.starts_with(&[0xFF, 0xD8]) {
                    Ok(Frame {
                        seq: b.seq,
                        width: b.w,
                        height: b.h,
                        jpeg,
                    })
                } else {
                    Err(format!("frame {}: not a JPEG", b.seq))
                }
            });
        Some(result)
    }
}

/// Decode a frame to `width × height` RGBA (alpha 255), refusing one whose
/// JPEG does not match its header.
#[cfg(feature = "decode")]
pub fn decode_rgba(frame: &Frame) -> Result<Vec<u8>, String> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;

    let opts = DecoderOptions::default()
        .set_max_width(MAX_WIDTH as usize)
        .set_max_height(MAX_HEIGHT as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(&frame.jpeg[..]), opts);
    let pixels = dec.decode().map_err(|e| format!("frame {}: {e:?}", frame.seq))?;
    let (w, h) = dec
        .dimensions()
        .ok_or_else(|| format!("frame {}: no dimensions", frame.seq))?;
    if w as u32 != frame.width || h as u32 != frame.height {
        return Err(format!(
            "frame {}: JPEG is {w}x{h}, header says {}x{}",
            frame.seq, frame.width, frame.height
        ));
    }
    if pixels.len() != w * h * 4 {
        return Err(format!("frame {}: decoded {} bytes", frame.seq, pixels.len()));
    }
    Ok(pixels)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// Not a real picture: a JPEG marker and filler, enough for the wire.
    fn frame(seq: u64, n: usize) -> Frame {
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend((0..n).map(|i| (i * 7) as u8));
        Frame {
            seq,
            width: 320,
            height: 180,
            jpeg,
        }
    }

    fn deliver(r: &mut Reassembler, cs: Vec<Chunk>) -> Option<Result<Frame, String>> {
        let mut out = None;
        for c in cs {
            if let Some(x) = r.push(c) {
                out = Some(x);
            }
        }
        out
    }

    #[test]
    fn round_trip_and_out_of_order() {
        let f = frame(7, 20_000);
        let mut cs = chunks(&f, 1000);
        assert!(cs.len() > 3);
        cs.reverse();
        let mut r = Reassembler::new();
        assert_eq!(deliver(&mut r, cs), Some(Ok(f)));
    }

    #[test]
    fn a_newer_frame_supersedes_and_stale_chunks_are_dropped() {
        let (a, b) = (frame(10, 5000), frame(11, 5000));
        let ca = chunks(&a, 1000);
        let mut r = Reassembler::new();
        assert_eq!(r.push(ca[0].clone()), None);
        assert_eq!(deliver(&mut r, chunks(&b, 1000)), Some(Ok(b)));
        assert_eq!(deliver(&mut r, ca[1..].to_vec()), None);
    }

    #[test]
    fn a_restarted_sender_is_accepted() {
        let mut r = Reassembler::new();
        assert!(matches!(
            deliver(&mut r, chunks(&frame(1_000_000, 10), 4096)),
            Some(Ok(_))
        ));
        let small = frame(5, 10);
        assert_eq!(deliver(&mut r, chunks(&small, 4096)), Some(Ok(small)));
    }

    #[test]
    fn garbage_is_refused() {
        let mut r = Reassembler::new();
        let mut c = chunks(&frame(1, 10), 4096).remove(0);
        c.total = 1_000_000;
        assert!(matches!(r.push(c), Some(Err(_))));
        let mut c = chunks(&frame(1, 10), 4096).remove(0);
        c.w = 50_000;
        assert!(matches!(r.push(c), Some(Err(_))));
        let not_jpeg = Chunk {
            seq: 2,
            idx: 0,
            total: 1,
            w: 8,
            h: 8,
            data: "AAAA".into(),
        };
        assert!(matches!(r.push(not_jpeg), Some(Err(_))));
    }

    #[test]
    fn gain_follows_power_play_volume_and_place() {
        let mut s = StateReport {
            power: true,
            play: true,
            volume: 50.0,
            sim_paused: false,
            listener: Listener::default(),
            shown_seq: None,
            source: String::new(),
        };
        assert_eq!(s.gain(), 0.5);
        s.listener = Listener {
            zone: Zone::Cabin,
            distance_m: Some(1.0),
        };
        assert_eq!(s.gain(), 0.5);
        s.listener.distance_m = Some(6.0);
        assert_eq!(s.gain(), 0.25);
        s.listener.distance_m = Some(100.0);
        assert!((s.gain() - 0.5 * CABIN_FLOOR).abs() < 1e-9);
        s.listener.zone = Zone::Cockpit;
        assert!((s.gain() - 0.5 * COCKPIT_GAIN).abs() < 1e-9);
        s.listener.zone = Zone::Outside;
        assert_eq!(s.gain(), 0.0);
        s.listener.zone = Zone::Unknown;
        s.volume = 400.0;
        assert_eq!(s.gain(), 1.0);
        for off in [
            |s: &mut StateReport| s.power = false,
            |s: &mut StateReport| s.play = false,
            |s: &mut StateReport| s.sim_paused = true,
        ] {
            let mut t = s.clone();
            off(&mut t);
            assert_eq!(t.gain(), 0.0);
        }
    }

    #[test]
    fn json_shapes_are_stable() {
        let v = serde_json::json!({
            "power": true, "play": false, "volume": 80,
            "listener": { "zone": "cabin", "distance_m": 4.5 },
            "shown_seq": 12, "source": "screen"
        });
        let s: StateReport = serde_json::from_value(v).unwrap();
        assert_eq!(s.listener.zone, Zone::Cabin);
        assert!(!s.sim_paused);
        // Minimal report from a gauge that knows nothing about the listener.
        let s: StateReport =
            serde_json::from_value(serde_json::json!({ "power": false, "play": false, "volume": 0 }))
                .unwrap();
        assert_eq!(s.listener, Listener::default());
        let c = &chunks(&frame(9, 4), CHUNK_CHARS)[0];
        let v = serde_json::to_value(c).unwrap();
        assert_eq!(v["seq"], 9);
        assert_eq!(v["w"], 320);
    }

    #[cfg(feature = "decode")]
    #[test]
    fn decodes_a_real_jpeg() {
        // A 16x8 baseline JPEG made by the `image` crate, mid-gray.
        let (w, h) = (16u32, 8u32);
        let rgb = vec![128u8; (w * h * 3) as usize];
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
            .encode(&rgb, w, h, image::ExtendedColorType::Rgb8)
            .unwrap();
        let f = Frame {
            seq: 1,
            width: w,
            height: h,
            jpeg,
        };
        let px = decode_rgba(&f).unwrap();
        assert_eq!(px.len(), (w * h * 4) as usize);
        assert!(px.chunks(4).all(|p| p[3] == 255 && p[0].abs_diff(128) < 4));
        let wrong = Frame { width: 8, ..f };
        assert!(decode_rgba(&wrong).is_err());
    }
}
