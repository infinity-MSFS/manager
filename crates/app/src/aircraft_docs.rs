// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! An aircraft's own documents, kept between flights: the cargo aboard, an
//! FMS's stored routes, a GPS's user waypoints. Follows two events on any
//! bridge: `docs.state` asks for what was kept, and is answered a piece at a
//! time; `docs.save` is a piece of something to keep, and is acknowledged
//! once it is on disk. What the documents are and how they cross is
//! [`infinity_persistence::docs`]; this module only runs it. `equipment`'s
//! shape, for its reasons: it lives in the backend, so nothing is lost while
//! the manager's window is shut.
//!
//! An aircraft saves nothing until it has been answered, so a manager that
//! CANNOT READ a document says nothing at all: answering "nothing is kept"
//! would have the aircraft replace it.
//!
//! Both event names are dotted, so `forward_bridges` does not pass them to
//! the UI (`BridgeEvent::channel`).
//!
//! # Sharing a saved state
//!
//! Two kinds of key are not on the disk, and are answered from the server
//! through this build's `ContentProvider`:
//!
//! ```text
//! code-state-<…>   shares the document state-<…>   {"code":"7KQ4MP"}
//! from-<CODE>      the state shared as CODE        the state itself
//! either           it could not be done            {"error":"NOT_SIGNED_IN"}
//! ```
//!
//! The aircraft's names for what went wrong are [`why`]'s. Only a `state-…`
//! document can be shared: nothing else an aircraft keeps leaves this
//! computer, whatever an aircraft asks for.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use infinity_bridge::{BridgeError, BridgeManager, DEFAULT_CMD_TIMEOUT};
use infinity_ipc::{IpcErrorCode, IpcResult};
use infinity_persistence::DocStore;
use infinity_persistence::docs::{Assembly, Piece, pieces, wanted};
use infinity_providers::ContentProvider;
use serde_json::json;
use tokio::sync::Mutex;
use tokio::sync::broadcast::error::RecvError;

const STATE_EVENT: &str = "docs.state";
const SAVE_EVENT: &str = "docs.save";
const APPLY: &str = "docs_apply";
const SAVED: &str = "docs_saved";

/// A restore that failed is not tried again sooner than this: the aircraft
/// asks every 2 s.
const RESTORE_RETRY: Duration = Duration::from_secs(6);

/// Before the key of a document to share.
const CODE_OF: &str = "code-";
/// Before the code of a state somebody shared.
const FROM: &str = "from-";
/// The documents that may be shared.
const STATES: &str = "state-";

/// How long the server may take, token refresh and all. The aircraft takes
/// a manager silent for 20 s to be gone.
const SERVER_TIMEOUT: Duration = Duration::from_secs(15);

/// A namespace and a document of its aircraft's.
type Doc = (String, String);

/// Restores on their way (`None`), and when each that has ended may be tried
/// again. A long document takes longer than the aircraft's next asking, and
/// a second one started over it would begin again.
type Restores = Arc<Mutex<HashMap<Doc, Option<Instant>>>>;

/// Starts following `bridges`.
pub(crate) fn start(
    bridges: &BridgeManager,
    store: Arc<DocStore>,
    content: Arc<dyn ContentProvider>,
) {
    let mut events = bridges.subscribe();
    let bridges = bridges.clone();
    let restores = Restores::default();
    tauri::async_runtime::spawn(async move {
        let mut arriving: HashMap<Doc, Assembly> = HashMap::new();
        loop {
            let event = match events.recv().await {
                Ok(e) => e,
                Err(RecvError::Lagged(n)) => {
                    // A piece may be among them; the aircraft sends again.
                    tracing::debug!(skipped = n, "aircraft documents: events lagged");
                    continue;
                }
                Err(RecvError::Closed) => return,
            };
            match event.name.as_str() {
                STATE_EVENT => {
                    for key in wanted(&event.data) {
                        let doc = (event.namespace.clone(), key);
                        if !begin(&restores, &doc).await {
                            continue;
                        }
                        let (bridges, store) = (bridges.clone(), store.clone());
                        let (restores, content) = (restores.clone(), content.clone());
                        tauri::async_runtime::spawn(async move {
                            restore(&bridges, &store, content.as_ref(), &doc).await;
                            let again = Instant::now() + RESTORE_RETRY;
                            restores.lock().await.insert(doc, Some(again));
                        });
                    }
                }
                SAVE_EVENT => {
                    let Some(piece) = Piece::parse(&event.data) else {
                        tracing::warn!(
                            namespace = event.namespace,
                            "aircraft documents: not a piece of one"
                        );
                        continue;
                    };
                    let rev = piece.rev;
                    let doc = (event.namespace, piece.key.clone());
                    let Some(text) = arriving.entry(doc.clone()).or_default().take(piece) else {
                        continue;
                    };
                    let (bridges, store) = (bridges.clone(), store.clone());
                    tauri::async_runtime::spawn(async move {
                        save(&bridges, &store, &doc, rev, &text).await;
                    });
                }
                _ => {}
            }
        }
    });
}

/// Whether `doc` may be sent now; it is then on its way.
async fn begin(restores: &Restores, doc: &Doc) -> bool {
    let mut restores = restores.lock().await;
    let free = match restores.get(doc) {
        None => true,
        Some(None) => false,
        Some(Some(again)) => *again <= Instant::now(),
    };
    if free {
        restores.insert(doc.clone(), None);
    }
    free
}

/// What is kept under `key`, or what the server made of it.
async fn held(
    store: &DocStore,
    content: &dyn ContentProvider,
    ns: &str,
    key: &str,
) -> IpcResult<Option<String>> {
    let answer = if let Some(kept) = key.strip_prefix(CODE_OF) {
        let state = match kept.starts_with(STATES) {
            true => store.load(ns, kept).await?.filter(|text| is_state(text)),
            false => None,
        };
        let Some(state) = state else {
            return Ok(Some(json!({ "error": "GONE" }).to_string()));
        };
        in_time(content.share_state(&state))
            .await
            .map(|code| json!({ "code": code }).to_string())
    } else if let Some(code) = key.strip_prefix(FROM) {
        in_time(content.shared_state(code)).await
    } else {
        return store.load(ns, key).await;
    };
    Ok(Some(answer.unwrap_or_else(|code| {
        tracing::warn!(namespace = ns, key, %code, "aircraft documents: not shared");
        json!({ "error": why(code) }).to_string()
    })))
}

/// The server's answer, or why there is none.
async fn in_time<T>(asked: impl Future<Output = IpcResult<T>>) -> Result<T, IpcErrorCode> {
    match tokio::time::timeout(SERVER_TIMEOUT, asked).await {
        Ok(answer) => answer.map_err(|e| e.code),
        Err(_) => Err(IpcErrorCode::CdnTimeout),
    }
}

/// Whether a state document still holds one: a deleted state's is `{}`.
fn is_state(text: &str) -> bool {
    serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(text)
        .is_ok_and(|state| !state.is_empty())
}

/// The aircraft's word for what went wrong. A word it does not know, it
/// reads as `OFFLINE`.
fn why(code: IpcErrorCode) -> &'static str {
    match code {
        IpcErrorCode::AuthRequired | IpcErrorCode::AuthExpired => "NOT_SIGNED_IN",
        IpcErrorCode::RateLimited => "TOO_MANY",
        IpcErrorCode::ProductUnknown => "NOT_FOUND",
        IpcErrorCode::Unsupported => "UNSUPPORTED",
        _ => "OFFLINE",
    }
}

async fn restore(
    bridges: &BridgeManager,
    store: &DocStore,
    content: &dyn ContentProvider,
    (ns, key): &Doc,
) {
    let text = match held(store, content, ns, key).await {
        Ok(text) => text,
        Err(e) => {
            tracing::warn!(namespace = ns, key, error = %e, "aircraft documents: could not read one; the aircraft keeps nothing this flight");
            return;
        }
    };
    let parts = pieces(text.as_deref().unwrap_or_default());
    match send(bridges, ns, key, &parts).await {
        Ok(()) => tracing::info!(
            namespace = ns,
            key,
            pieces = parts.len(),
            "aircraft documents: restored"
        ),
        Err(e) => {
            tracing::warn!(namespace = ns, key, error = %e, "aircraft documents: not delivered");
        }
    }
}

async fn send(
    bridges: &BridgeManager,
    ns: &str,
    key: &str,
    parts: &[String],
) -> Result<(), BridgeError> {
    let n = parts.len();
    if n == 0 {
        let nothing = json!({ "key": key, "n": 0 });
        bridges
            .command(ns, APPLY, nothing, DEFAULT_CMD_TIMEOUT)
            .await?;
        return Ok(());
    }
    // In turn: the aircraft takes each only after the one before it.
    for (i, d) in parts.iter().enumerate() {
        let piece = json!({ "key": key, "i": i, "n": n, "d": d });
        bridges
            .command(ns, APPLY, piece, DEFAULT_CMD_TIMEOUT)
            .await?;
    }
    Ok(())
}

async fn save(bridges: &BridgeManager, store: &DocStore, (ns, key): &Doc, rev: u64, text: &str) {
    match store.save(ns, key, text).await {
        Ok(true) => tracing::info!(
            namespace = ns,
            key,
            bytes = text.len(),
            "aircraft documents: saved"
        ),
        // The aircraft did not hear the last acknowledgement.
        Ok(false) => {}
        Err(e) => {
            // Not acknowledged, so the aircraft says it is not being kept.
            tracing::warn!(namespace = ns, key, error = %e, "aircraft documents: could not save");
            return;
        }
    }
    let done = json!({ "key": key, "rev": rev });
    if let Err(e) = bridges.command(ns, SAVED, done, DEFAULT_CMD_TIMEOUT).await {
        tracing::warn!(namespace = ns, key, error = %e, "aircraft documents: save not acknowledged");
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use infinity_ipc::IpcError;
    use infinity_ipc::catalog::{Catalog, PresignArtifact, Product};
    use infinity_ipc::dto::Channel;
    use infinity_providers::DownloadUrl;

    use super::*;

    const STATE: &str = "{\"variant\":\"DC30L\",\"title\":\"Gate 4\"}";

    /// One code, and one state; or the same refusal to everything.
    #[derive(Debug)]
    struct Server(Option<IpcErrorCode>);

    #[async_trait]
    impl ContentProvider for Server {
        async fn catalog(&self, _: Channel) -> IpcResult<Catalog> {
            Err(IpcError::unsupported("not asked"))
        }
        async fn resolve_download(
            &self,
            _: &Product,
            _: Channel,
            _: PresignArtifact,
        ) -> IpcResult<DownloadUrl> {
            Err(IpcError::unsupported("not asked"))
        }
        async fn share_state(&self, state: &str) -> IpcResult<String> {
            match self.0 {
                Some(code) => Err(IpcError::new(code, "refused")),
                None if state == STATE => Ok("7KQ4MP".to_owned()),
                None => Err(IpcError::internal("not the state that was saved")),
            }
        }
        async fn shared_state(&self, code: &str) -> IpcResult<String> {
            match self.0 {
                Some(why) => Err(IpcError::new(why, "refused")),
                None if code == "7KQ4MP" => Ok(STATE.to_owned()),
                None => Err(IpcError::new(IpcErrorCode::ProductUnknown, "nobody")),
            }
        }
    }

    async fn told(store: &DocStore, server: &Server, key: &str) -> String {
        match held(store, server, "dc10", key).await {
            Ok(text) => text.unwrap_or_default(),
            Err(e) => e.to_string(),
        }
    }

    #[tokio::test]
    async fn a_saved_state_goes_up_for_a_code_and_comes_down_by_it() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let store = DocStore::new(dir.path());
        let server = Server(None);
        assert!(store.save("dc10", "state-DC30L-3", STATE).await.is_ok());
        assert_eq!(
            told(&store, &server, "code-state-DC30L-3").await,
            "{\"code\":\"7KQ4MP\"}"
        );
        assert_eq!(told(&store, &server, "from-7KQ4MP").await, STATE);
        assert_eq!(
            told(&store, &server, "from-222222").await,
            "{\"error\":\"NOT_FOUND\"}"
        );
        // Everything else is still the disk's.
        assert_eq!(told(&store, &server, "state-DC30L-3").await, STATE);
        assert_eq!(told(&store, &server, "cargo-DC30L").await, "");
    }

    #[tokio::test]
    async fn only_a_saved_state_is_ever_shared() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let store = DocStore::new(dir.path());
        // The server would take any of these.
        for key in ["record-DC30L", "cargo-DC30L"] {
            assert!(store.save("dc10", key, STATE).await.is_ok());
        }
        assert!(store.save("dc10", "state-DC30L-1", "{}").await.is_ok());
        for key in [
            "code-record-DC30L",
            "code-cargo-DC30L",
            "code-state-DC30L-1",
            "code-state-DC30L-2",
        ] {
            assert_eq!(
                told(&store, &Server(None), key).await,
                "{\"error\":\"GONE\"}",
                "{key}"
            );
        }
    }

    #[tokio::test]
    async fn the_aircraft_is_told_why_it_could_not_be_shared() {
        let Ok(dir) = tempfile::tempdir() else {
            return;
        };
        let store = DocStore::new(dir.path());
        assert!(store.save("dc10", "state-DC30L-3", STATE).await.is_ok());
        for (code, word) in [
            (IpcErrorCode::AuthRequired, "NOT_SIGNED_IN"),
            (IpcErrorCode::AuthExpired, "NOT_SIGNED_IN"),
            (IpcErrorCode::RateLimited, "TOO_MANY"),
            (IpcErrorCode::Unsupported, "UNSUPPORTED"),
            (IpcErrorCode::NetworkUnreachable, "OFFLINE"),
            (IpcErrorCode::CdnTimeout, "OFFLINE"),
        ] {
            for key in ["code-state-DC30L-3", "from-7KQ4MP"] {
                assert_eq!(
                    told(&store, &Server(Some(code)), key).await,
                    format!("{{\"error\":\"{word}\"}}"),
                    "{key} {code}"
                );
            }
        }
    }
}
