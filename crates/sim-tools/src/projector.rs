// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The bridge to the DC-10 cabin projector's screen gauge.
//!
//! Wire protocol (`projector_stream`, the crate both ends use):
//! - Gauge -> manager: bridge event `projector.state` (`StateReport`) about
//!   10 Hz while the screen gauge is alive: the sim's power, play and volume
//!   variables and where the camera is. `projector.goodbye` as it is killed.
//! - Manager -> gauge: `projector.chunk` commands (`Chunk`), acked, one per
//!   piece of a JPEG frame.
//!
//! The names on the 10-systems side: the projector display crate's wire
//! module (CommBus events) and `coherent/bridge/Main.res` (the relay to
//! `ws://127.0.0.1:9882/dc10_projector`).
//!
//! Pacing as the FLIR's: latest-wins frames from the engine, at most
//! [`FRAMES_IN_FLIGHT`] being delivered at once, one attempt per chunk (a
//! late frame is better dropped than retried: the next is already coming).

use std::sync::Arc;
use std::time::Duration;

use infinity_bridge::{BridgeKind, BridgeManager, BridgeSpec};
use infinity_projector::ProjectorEngine;
use projector_stream::{
    CHUNK_CHARS, CHUNK_COMMAND, GOODBYE_EVENT, Goodbye, NAMESPACE, PORT, STATE_EVENT, StateReport,
};
use tokio::sync::Semaphore;
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, info, warn};

/// Per-chunk ack budget: under the relay's own timeout, so a stalled sim
/// frame costs one frame, not a backlog.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(2);
const FRAMES_IN_FLIGHT: usize = 2;

pub(crate) fn serve(engine: &ProjectorEngine, bridges: &BridgeManager) {
    let spec = BridgeSpec {
        id: "projector".into(),
        kind: BridgeKind::TauriWsBridge,
        port: PORT,
        namespace: NAMESPACE.into(),
    };
    let mgr = bridges.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = mgr.ensure_started(spec).await {
            warn!(error = %e, port = PORT, "projector bridge did not start");
        }
    });

    // State reports drive the player.
    {
        let engine = engine.clone();
        let mut rx = bridges.subscribe();
        tauri::async_runtime::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(evt) if evt.namespace == NAMESPACE && evt.name == STATE_EVENT => {
                        match serde_json::from_value::<StateReport>(evt.data) {
                            Ok(report) => engine.report(report),
                            Err(e) => debug!(error = %e, "projector: bad state report"),
                        }
                    }
                    Ok(evt) if evt.namespace == NAMESPACE && evt.name == GOODBYE_EVENT => {
                        let bye = serde_json::from_value::<Goodbye>(evt.data).unwrap_or_default();
                        info!(source = %bye.source, "projector: gauge said goodbye");
                        engine.goodbye(&bye.source);
                    }
                    Ok(_) => {}
                    Err(RecvError::Lagged(n)) => warn!(dropped = n, "projector handler lagged"),
                    Err(RecvError::Closed) => break,
                }
            }
        });
    }

    // Frames go out as the player picks them.
    let engine = engine.clone();
    let mgr = bridges.clone();
    let mut frames = engine.frames();
    let in_flight = Arc::new(Semaphore::new(FRAMES_IN_FLIGHT));
    tauri::async_runtime::spawn(async move {
        while frames.changed().await.is_ok() {
            if frames.borrow_and_update().is_none() {
                continue;
            }
            // Latest wins: wait for a slot, then send whatever is newest.
            let Ok(permit) = Arc::clone(&in_flight).acquire_owned().await else {
                break;
            };
            let Some(frame) = frames.borrow_and_update().clone() else {
                continue;
            };
            let (mgr, engine) = (mgr.clone(), engine.clone());
            tauri::async_runtime::spawn(async move {
                let _permit = permit;
                let chunks = projector_stream::chunks(&frame, CHUNK_CHARS);
                let wire_bytes: usize = chunks.iter().map(|c| c.data.len()).sum();
                let sends = chunks.into_iter().map(|c| {
                    let mgr = mgr.clone();
                    async move {
                        let payload = serde_json::to_value(&c).unwrap_or_default();
                        mgr.command_with_attempts(
                            NAMESPACE,
                            CHUNK_COMMAND,
                            payload,
                            CHUNK_TIMEOUT,
                            1,
                        )
                        .await
                    }
                });
                let results = futures_util::future::join_all(sends).await;
                let failed = results.iter().find_map(|r| r.as_ref().err());
                if let Some(e) = failed {
                    debug!(error = %e, seq = frame.seq, "projector: frame not delivered");
                }
                engine.note_sent(failed.is_none(), wire_bytes as u64);
            });
        }
    });
}
