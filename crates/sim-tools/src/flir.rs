// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The bridge to the MD-10 HUD's FLIR gauge.
//!
//! Wire protocol (`flir_stream`, the crate both ends use):
//! - Gauge -> manager: bridge event `flir.state` (`StateReport`) about 15 Hz
//!   while the HUD gauge is alive. `active: true` keeps the engine
//!   developing; `active: false` stops it. Silence, `flir.goodbye` (sent as
//!   the gauge is killed) or a long `active: false` takes the DLLs out of
//!   the sim (`infinity_flir_engine::demand`).
//! - Manager -> gauge, to gauges that report `PROTO_EVENTS`: `flir.frame`
//!   events (`Piece`), NOT acked, several per frame, packed against the
//!   previous frame. The gauge answers each frame it completes with one
//!   `flir.rx` event (`RxReport`), which is what bounds the frames in flight
//!   ([`Window`]) and asks for a key frame when it has lost the thread.
//! - Manager -> gauge, to a gauge that predates that: `flir.chunk` commands
//!   (`Chunk`), acked, one per piece of a gray frame packed with the delta +
//!   deflate codec.
//!
//! The names on the 10-systems side: `display-md-hud`'s `wire` (CommBus
//! events) and `coherent/bridge/Main.res` (the relay to
//! `ws://127.0.0.1:9878/md10_flir`).
//!
//! Pacing: latest-wins frames from the engine. On the event stream at most
//! [`WINDOW`] frames are unanswered at once; on the older one at most
//! [`FRAMES_IN_FLIGHT`] are being delivered, one attempt per chunk (a late
//! frame is better dropped than retried: the next is already coming).
//!
//! The engine's picture is clean, with its sensor noise as a number
//! (`infinity_flir_engine::Developed`). The event stream sends it that way,
//! at half the quantisation step the setting asks for (the noise the gauge
//! adds hides a step that fine, and without noise in it the picture packs to
//! less than half even so); the older stream gets the noise baked in, as it
//! always was.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flir_stream::{
    CHUNK_CHARS, CHUNK_COMMAND, Codec, Encoder, FRAME_EVENT, GOODBYE_EVENT, Goodbye, PIECE_BYTES,
    PROTO_EVENTS, Packed, RX_EVENT, RxReport, STATE_EVENT, StateReport,
};
use infinity_bridge::{BridgeKind, BridgeManager, BridgeSpec};
use infinity_flir_engine::{Developed, FlirEngine};
use serde_json::Value;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::{Notify, Semaphore};
use tracing::{debug, info, warn};

/// Must match the relay in `10-systems/coherent/bridge/Main.res`.
const PORT: u16 = 9878;
const NAMESPACE: &str = "md10_flir";

/// Per-chunk ack budget: under the relay's own timeout, so a stalled sim
/// frame costs one frame, not a backlog.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(2);
const FRAMES_IN_FLIGHT: usize = 2;

/// Event-stream frames sent and not yet answered. An answer takes a sim
/// frame or two to come back, so at a frame per sim frame two or three are
/// normally out; this is the bound when the sim stops taking them.
const WINDOW: usize = 4;
/// A full window this old means the answers are not coming (the sim paused,
/// the relay reconnected): start over with a key frame.
const STALL: Duration = Duration::from_millis(500);
/// Deflate's level for the event stream: the knee, measured Dec 2026 on
/// 512² frames (level 1 is a third larger; level 3 is 7 % smaller for
/// twice the time).
const DEFLATE_LEVEL: u8 = 2;

/// The quantisation step a frame is sent with on the event stream.
fn wire_quant(setting: u8, grain: u16) -> u8 {
    let q = setting.max(1);
    if grain > 0 { (q / 2).max(1) } else { q }
}

/// What the gauge last said about the event stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Rx {
    /// The newest frame it has completed.
    seq: u64,
    /// It asked for a key frame, having completed this frame.
    key_asked_at: Option<u64>,
}

impl Rx {
    fn note(&mut self, report: &RxReport) {
        self.seq = self.seq.max(report.seq);
        if report.key {
            self.key_asked_at = Some(self.key_asked_at.map_or(report.seq, |s| s.max(report.seq)));
        }
    }
}

/// The event stream's flow control: which frames are out, unanswered.
#[derive(Debug, Default)]
struct Window {
    out: VecDeque<(u64, Instant)>,
    /// The last key frame sent.
    last_key: u64,
    /// When a frame was last sent.
    last_sent: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Go {
    /// The window is full: wait for an answer or the next frame.
    Wait,
    /// Send, as a key frame or not.
    Send { key: bool },
}

impl Window {
    fn clear(&mut self) {
        self.out.clear();
    }

    /// Whether a frame may be sent at `now`, given the gauge's last word.
    fn decide(&mut self, rx: Rx, now: Instant) -> Go {
        while self.out.front().is_some_and(|(seq, _)| *seq <= rx.seq) {
            self.out.pop_front();
        }
        if self.out.len() >= WINDOW {
            let stalled = self
                .out
                .front()
                .is_some_and(|(_, at)| now.saturating_duration_since(*at) >= STALL);
            if !stalled {
                return Go::Wait;
            }
            // Nothing sent is known to have arrived: begin again.
            self.out.clear();
            return Go::Send { key: true };
        }
        // A request made before the last key frame arrived is answered by
        // it; one made after completing it (or a later frame) is new.
        let asked = rx.key_asked_at.is_some_and(|at| at >= self.last_key);
        // After a pause in the stream (the HUD stowed and lowered again) the
        // gauge has stopped following it: do not make it ask.
        let resumed = self
            .last_sent
            .is_none_or(|at| now.saturating_duration_since(at) >= STALL);
        Go::Send {
            key: asked || resumed,
        }
    }

    fn sent(&mut self, seq: u64, key: bool, now: Instant) {
        self.last_sent = Some(now);
        self.out.push_back((seq, now));
        if key {
            self.last_key = seq;
        }
    }
}

/// The gauge's answers, from the bridge's event task to the sender.
#[derive(Default)]
struct Link {
    rx: Mutex<Rx>,
    changed: Notify,
}

impl Link {
    fn rx(&self) -> Rx {
        *self
            .rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn note(&self, report: &RxReport) {
        self.rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .note(report);
        self.changed.notify_one();
    }
}

/// Packs `developed` for the event stream: its pieces as event payloads,
/// whether it is a key frame, and its size on the wire (base64 characters).
/// `None` for a frame the wire cannot carry.
fn pack(
    encoder: &mut Encoder,
    developed: &Developed,
    quant: u8,
    key: bool,
) -> Option<(Vec<Value>, bool, usize)> {
    let packed = encoder.encode(&developed.frame, quant, DEFLATE_LEVEL, key)?;
    let packed = Packed {
        grain: developed.grain,
        ..packed
    };
    let mut pieces = Vec::with_capacity(packed.piece_count(PIECE_BYTES) as usize);
    let (mut chars, mut ok) = (0, true);
    packed.for_each_piece(PIECE_BYTES, |piece| {
        chars += piece.data.len();
        match serde_json::to_value(piece) {
            Ok(v) => pieces.push(v),
            Err(_) => ok = false,
        }
    });
    ok.then_some((pieces, packed.base == 0, chars))
}

pub(crate) fn serve(engine: &FlirEngine, bridges: &BridgeManager) {
    let spec = BridgeSpec {
        id: "flir".into(),
        kind: BridgeKind::TauriWsBridge,
        port: PORT,
        namespace: NAMESPACE.into(),
    };
    let mgr = bridges.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = mgr.ensure_started(spec).await {
            warn!(error = %e, port = PORT, "flir bridge did not start");
        }
    });

    let link = Arc::new(Link::default());

    // State reports drive the engine; frame answers drive the sender.
    {
        let engine = engine.clone();
        let link = Arc::clone(&link);
        let mut rx = bridges.subscribe();
        tauri::async_runtime::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(evt) if evt.name == STATE_EVENT => {
                        match serde_json::from_value::<StateReport>(evt.data) {
                            Ok(report) => engine.report(report),
                            Err(e) => debug!(error = %e, "flir: bad state report"),
                        }
                    }
                    Ok(evt) if evt.name == RX_EVENT => {
                        match serde_json::from_value::<RxReport>(evt.data) {
                            Ok(report) => link.note(&report),
                            Err(e) => debug!(error = %e, "flir: bad rx report"),
                        }
                    }
                    Ok(evt) if evt.name == GOODBYE_EVENT => {
                        let bye = serde_json::from_value::<Goodbye>(evt.data).unwrap_or_default();
                        info!(source = %bye.source, "flir: gauge said goodbye");
                        engine.goodbye(&bye.source);
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(n)) => warn!(dropped = n, "flir handler lagged"),
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    // Frames go out as they are developed.
    let engine = engine.clone();
    let mgr = bridges.clone();
    let mut frames = engine.frames();
    let in_flight = Arc::new(Semaphore::new(FRAMES_IN_FLIGHT));
    tauri::async_runtime::spawn(async move {
        let mut encoder = Encoder::new();
        let mut window = Window::default();
        let mut last_seq = 0u64;
        loop {
            // A new frame, an answer that may have opened the window, or
            // long enough for a full window to count as stalled.
            tokio::select! {
                changed = frames.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                () = link.changed.notified() => {}
                () = tokio::time::sleep(STALL) => {}
            }
            // Latest wins: whatever is newest now.
            let Some(developed) = frames.borrow_and_update().clone() else {
                continue;
            };
            if developed.frame.seq == last_seq {
                continue;
            }
            let quant = engine.settings().quant;

            if developed.proto < PROTO_EVENTS {
                // A gauge that predates the event stream is asking.
                encoder.reset();
                window.clear();
                let Ok(permit) = Arc::clone(&in_flight).try_acquire_owned() else {
                    continue;
                };
                last_seq = developed.frame.seq;
                let (mgr, engine) = (mgr.clone(), engine.clone());
                tauri::async_runtime::spawn(async move {
                    let _permit = permit;
                    send_chunks(&mgr, &engine, &developed, quant).await;
                });
                continue;
            }

            let Go::Send { key } = window.decide(link.rx(), Instant::now()) else {
                continue;
            };
            last_seq = developed.frame.seq;
            // Packing is a millisecond of CPU: off the async threads.
            let quant = wire_quant(quant, developed.grain);
            let job = tauri::async_runtime::spawn_blocking(move || {
                let packed = pack(&mut encoder, &developed, quant, key);
                (encoder, packed)
            });
            let packed = match job.await {
                Ok((back, packed)) => {
                    encoder = back;
                    packed
                }
                Err(e) => {
                    warn!(error = %e, "flir: the packing task failed");
                    encoder = Encoder::new();
                    None
                }
            };
            let Some((pieces, was_key, chars)) = packed else {
                engine.note_sent(false, 0);
                continue;
            };
            let mut failed = None;
            for piece in pieces {
                if let Err(e) = mgr.emit(NAMESPACE, FRAME_EVENT, piece).await {
                    failed = Some(e);
                    break;
                }
            }
            match &failed {
                None => window.sent(last_seq, was_key, Instant::now()),
                Some(e) => {
                    // Part of a frame went, or none: the next needs no other.
                    debug!(error = %e, seq = last_seq, "flir: frame not sent");
                    encoder.reset();
                    window.clear();
                }
            }
            engine.note_sent(failed.is_none(), chars as u64);
        }
    });
}

/// One frame over the older stream: acked chunks, the noise baked in.
async fn send_chunks(mgr: &BridgeManager, engine: &FlirEngine, developed: &Developed, quant: u8) {
    let frame = developed.baked();
    let chunks = flir_stream::chunks(&frame, Codec::Gray8Delta, quant, CHUNK_CHARS);
    let wire_bytes: usize = chunks.iter().map(|c| c.data.len()).sum();
    let sends = chunks.into_iter().map(|c| {
        let mgr = mgr.clone();
        async move {
            let payload = serde_json::to_value(&c).unwrap_or_default();
            mgr.command_with_attempts(NAMESPACE, CHUNK_COMMAND, payload, CHUNK_TIMEOUT, 1)
                .await
        }
    });
    let results = futures_util::future::join_all(sends).await;
    let failed = results.iter().find_map(|r| r.as_ref().err());
    if let Some(e) = failed {
        debug!(error = %e, seq = frame.seq, "flir: frame not delivered");
    }
    engine.note_sent(failed.is_none(), wire_bytes as u64);
}

#[cfg(test)]
mod tests {
    use super::*;
    use flir_stream::{Decoder, Frame, Piece, Push};
    use serde::Deserialize;

    fn rx(seq: u64, key: Option<u64>) -> Rx {
        Rx {
            seq,
            key_asked_at: key,
        }
    }

    /// At most `WINDOW` frames are out unanswered, and an answer for a frame
    /// answers every frame before it.
    #[test]
    fn the_window_holds_frames_until_they_are_answered() {
        let t = Instant::now();
        let mut w = Window::default();
        for seq in 1..=WINDOW as u64 {
            assert_eq!(w.decide(rx(0, None), t), Go::Send { key: seq == 1 });
            w.sent(seq, seq == 1, t);
        }
        assert_eq!(w.decide(rx(0, None), t), Go::Wait);
        // One answer, for the third frame, opens three slots.
        assert_eq!(w.decide(rx(3, None), t), Go::Send { key: false });
        assert_eq!(w.out.len(), WINDOW - 3);
    }

    /// A window nobody answers is started over with a key frame, once.
    #[test]
    fn a_stalled_window_starts_over_with_a_key_frame() {
        let t = Instant::now();
        let mut w = Window::default();
        for seq in 1..=WINDOW as u64 {
            w.sent(seq, false, t);
        }
        assert_eq!(w.decide(rx(0, None), t + STALL / 2), Go::Wait);
        assert_eq!(w.decide(rx(0, None), t + STALL), Go::Send { key: true });
        assert!(w.out.is_empty());
    }

    /// The gauge repeats its request until a key frame reaches it; only a
    /// request made after the last key frame arrived earns another.
    #[test]
    fn a_key_request_is_answered_once() {
        let t = Instant::now();
        let mut w = Window::default();
        w.sent(10, true, t);
        w.sent(11, false, t);
        // The gauge could not use 11 and says so.
        assert_eq!(w.decide(rx(11, Some(11)), t), Go::Send { key: true });
        w.sent(12, true, t);
        // Its repeats, sent before 12 arrived, do not earn a second one.
        assert_eq!(w.decide(rx(11, Some(11)), t), Go::Send { key: false });
        w.sent(13, false, t);
        // But 12 itself failing does.
        assert_eq!(w.decide(rx(13, Some(12)), t), Go::Send { key: true });
    }

    /// The first frame, and the first after the stream paused, stand alone.
    #[test]
    fn a_stream_that_resumes_starts_with_a_key_frame() {
        let t = Instant::now();
        let mut w = Window::default();
        assert_eq!(w.decide(rx(0, None), t), Go::Send { key: true });
        w.sent(1, true, t);
        assert_eq!(
            w.decide(rx(1, None), t + STALL / 4),
            Go::Send { key: false }
        );
        w.sent(2, false, t + STALL / 4);
        assert_eq!(
            w.decide(rx(2, None), t + STALL / 4 + STALL),
            Go::Send { key: true }
        );
    }

    #[test]
    fn answers_only_move_forward() {
        let mut r = Rx::default();
        let report = |seq, key| RxReport {
            seq,
            key,
            source: "capt".into(),
        };
        r.note(&report(5, false));
        r.note(&report(3, true));
        r.note(&report(4, true));
        assert_eq!(r, rx(5, Some(4)));
    }

    #[test]
    fn noise_halves_the_quantisation_step_sent() {
        assert_eq!(wire_quant(4, 0), 4);
        assert_eq!(wire_quant(4, 71), 2);
        assert_eq!(wire_quant(1, 71), 1);
        assert_eq!(wire_quant(0, 0), 1);
    }

    /// What is packed here is what a gauge's decoder shows: the picture
    /// quantised, its noise as a number, frame after frame.
    #[test]
    fn packed_frames_decode_at_the_gauge() {
        let developed = |seq: u64| Developed {
            frame: Frame {
                seq,
                width: 96,
                height: 96,
                data: (0..96u32 * 96)
                    .map(|i| ((i % 96) * 2 + (i / 96) + seq as u32 * 3) as u8)
                    .collect(),
            },
            grain: 71,
            proto: PROTO_EVENTS,
        };
        let (mut encoder, mut decoder) = (Encoder::new(), Decoder::new());
        for seq in 1..=3u64 {
            let d = developed(seq);
            let packed = pack(&mut encoder, &d, 2, false);
            assert!(packed.is_some(), "frame {seq} packs");
            let (pieces, key, chars) = packed.unwrap_or_default();
            assert_eq!(key, seq == 1, "only the first needs no other");
            assert!(chars > 0 && !pieces.is_empty());
            let mut last = Push::Pending;
            for piece in &pieces {
                let piece = Piece::deserialize(piece);
                assert!(piece.is_ok());
                if let Ok(piece) = piece {
                    last = decoder.push(&piece);
                }
            }
            assert_eq!(last, Push::Frame);
            let picture = decoder.picture();
            assert!(picture.is_some());
            if let Some(p) = picture {
                assert_eq!((p.seq, p.grain), (seq, 71));
                assert!(
                    p.data
                        .iter()
                        .zip(&d.frame.data)
                        .all(|(a, b)| a.abs_diff(*b) <= 1)
                );
            }
        }
    }
}
