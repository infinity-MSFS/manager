// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! One pass of holding the wanted set on the aircraft:
//!
//! 1. `mod_hello`: which module answered, its host state, `schema_rev`.
//! 2. `mod_schema`, every page, when the module or `schema_rev` moved.
//! 3. `mod_query`: what the aircraft holds. Mods this manager has a
//!    manifest for count as its own (so one disabled while the manager was
//!    closed is still released); the rest are "other active mods".
//! 4. The [`plan`](crate::plan::plan): releases, then each wanted mod.
//!
//! Generic over [`Aircraft`] so the pass is tested against a fake. A pass
//! stops at the first answer that is not the aircraft's own (a relay
//! timeout, a dropped socket): the next heartbeat tries again, rather than
//! every command of the pass timing out in turn.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use infinity_mod_protocol::manifest::Manifest;
use infinity_mod_protocol::{
    ApplyReply, CMD_APPLY, CMD_HELLO, CMD_QUERY, CMD_RELEASE, CMD_SCHEMA, ErrorCode, Hello,
    HelloReply, HostState, ModRef, ModStatus, QueryReply, ReleaseReply, SchemaReply, SchemaRequest,
    StatusEvent,
};
use infinity_mods_ipc::{AircraftStatus, Answer, Link};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value as Json;

use crate::plan::{Step, evictions, plan};
use crate::validate::Schema;

/// A schema larger than this many pages is not believed (a page is at most
/// 200 entries): it stops a misbehaving aircraft from paging forever.
const MAX_SCHEMA_PAGES: usize = 1_000;
/// Times a schema read starts over because `schema_rev` moved under it.
const MAX_SCHEMA_RESTARTS: usize = 3;

/// Why a command came back without a result.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CallError {
    /// The aircraft refused it with one of the protocol's codes.
    Aircraft { code: ErrorCode, detail: String },
    /// Nothing usable came back: not connected, a relay's own error
    /// (`WASM_TIMEOUT:`, `COMMBUS_NOT_BOUND:`), a reply of the wrong shape.
    Link(String),
}

impl CallError {
    /// Sorts a wire error string: the protocol's codes are the aircraft's;
    /// anything else (a relay's) is "no answer".
    pub(crate) fn from_wire(error: &str) -> Self {
        match ErrorCode::parse(error) {
            Some(code) => Self::Aircraft {
                code,
                detail: detail_of(error),
            },
            None => Self::Link(error.to_owned()),
        }
    }

    fn text(&self) -> String {
        match self {
            Self::Aircraft { code, detail } => format!("{code}: {detail}"),
            Self::Link(e) => e.clone(),
        }
    }
}

fn detail_of(error: &str) -> String {
    error
        .split_once(':')
        .map_or("", |(_, d)| d)
        .trim()
        .to_owned()
}

/// The aircraft's end of the modding API.
pub(crate) trait Aircraft {
    fn call(
        &self,
        name: &'static str,
        payload: Json,
    ) -> impl Future<Output = Result<Json, CallError>> + Send;
}

/// What the manager knows of the aircraft, kept between passes.
#[derive(Debug)]
pub(crate) struct LinkState {
    pub link: Link,
    pub link_error: Option<String>,
    pub aircraft: Option<AircraftStatus>,
    /// The module and `schema_rev` the schema was read for.
    pub schema_for: Option<(String, u32)>,
    pub schema: Schema,
    /// Mods this manager has applied and not released. Kept across
    /// disconnects: a sim that stays up keeps holding them.
    pub applied: BTreeSet<String>,
    /// The aircraft's last answer, by mod id.
    pub answers: BTreeMap<String, Answer>,
    pub others: Vec<ModStatus>,
    pub last_contact: Option<Instant>,
}

impl Default for LinkState {
    fn default() -> Self {
        Self {
            link: Link::Waiting,
            link_error: None,
            aircraft: None,
            schema_for: None,
            schema: Schema::new(),
            applied: BTreeSet::new(),
            answers: BTreeMap::new(),
            others: Vec::new(),
            last_contact: None,
        }
    }
}

impl LinkState {
    /// The bridge lost the sim: nothing is known of an aircraft any more,
    /// except what this manager applied.
    pub(crate) fn disconnected(&mut self) {
        let applied = std::mem::take(&mut self.applied);
        *self = Self {
            applied,
            ..Self::default()
        };
    }

    /// A pushed `mod_status`.
    pub(crate) fn status(&mut self, event: &StatusEvent) {
        self.last_contact = Some(Instant::now());
        if let Some(a) = &mut self.aircraft {
            a.host = event.host;
            a.paid = event.paid;
            a.modded = event.modded;
            a.schema_rev = event.schema_rev;
            a.last_reason = Some(event.reason);
        }
    }
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The wanted set for one pass.
#[derive(Debug, Clone, Default)]
pub(crate) struct Wanted {
    /// The enabled mods, in apply order.
    pub mods: Vec<Manifest>,
    /// The id of every usable manifest found, enabled or not: the mods that
    /// are this manager's to hold or release.
    pub known: BTreeSet<String>,
}

async fn call<A: Aircraft, R: DeserializeOwned>(
    aircraft: &A,
    name: &'static str,
    payload: &impl Serialize,
) -> Result<R, CallError> {
    let payload =
        serde_json::to_value(payload).map_err(|e| CallError::Link(format!("{name}: {e}")))?;
    let reply = aircraft.call(name, payload).await?;
    serde_json::from_value(reply)
        .map_err(|e| CallError::Link(format!("{name}: unexpected reply: {e}")))
}

/// Sends one command, once more if the aircraft was mid-frame (`BUSY`).
async fn call_retrying<A: Aircraft, R: DeserializeOwned>(
    aircraft: &A,
    name: &'static str,
    payload: &impl Serialize,
) -> Result<R, CallError> {
    match call(aircraft, name, payload).await {
        Err(CallError::Aircraft {
            code: ErrorCode::Busy,
            ..
        }) => call(aircraft, name, payload).await,
        other => other,
    }
}

/// One pass. `Err` is a link failure, already recorded in `link`.
pub(crate) async fn pass<A: Aircraft>(
    aircraft: &A,
    hello: &Hello,
    wanted: &Wanted,
    link: &Mutex<LinkState>,
) -> Result<(), CallError> {
    let result = run(aircraft, hello, wanted, link).await;
    if let Err(e) = &result {
        let mut l = lock(link);
        l.link_error = Some(e.text());
        if l.link == Link::Answered && matches!(e, CallError::Link(_)) {
            l.link = Link::Connecting;
        }
    }
    result
}

async fn run<A: Aircraft>(
    aircraft: &A,
    hello: &Hello,
    wanted: &Wanted,
    link: &Mutex<LinkState>,
) -> Result<(), CallError> {
    if lock(link).link != Link::Answered {
        lock(link).link = Link::Connecting;
    }
    let reply: HelloReply = call_retrying(aircraft, CMD_HELLO, hello).await?;
    let module = reply.module.clone();
    let needs_schema = {
        let mut l = lock(link);
        l.link = Link::Answered;
        l.link_error = None;
        l.last_contact = Some(Instant::now());
        let previous = l.aircraft.take().filter(|a| a.module == reply.module);
        l.aircraft = Some(AircraftStatus {
            module: reply.module.clone(),
            variant: reply.variant.clone(),
            host: reply.host,
            paid: reply.paid,
            modded: reply.modded,
            schema_rev: reply.schema_rev,
            api_minor: reply.api_minor,
            last_reason: previous.as_ref().and_then(|p| p.last_reason),
            pending_rebuild: previous.is_some_and(|p| p.pending_rebuild),
        });
        l.schema_for.as_ref() != Some(&(module.clone(), reply.schema_rev))
    };
    // Not taking mods: nothing to send, and the header says why.
    if reply.host != HostState::Ready {
        return Ok(());
    }
    if needs_schema {
        let (rev, schema) = read_schema(aircraft).await?;
        let mut l = lock(link);
        l.schema = schema;
        l.schema_for = Some((module.clone(), rev));
    }

    let query: QueryReply = call_retrying(aircraft, CMD_QUERY, &serde_json::json!({})).await?;
    {
        let mut l = lock(link);
        l.last_contact = Some(Instant::now());
        for held in query
            .mods
            .iter()
            .filter(|m| wanted.known.contains(&m.mod_id))
        {
            l.applied.insert(held.mod_id.clone());
        }
        l.others = query
            .mods
            .into_iter()
            .filter(|m| !wanted.known.contains(&m.mod_id))
            .collect();
        if let Some(a) = &mut l.aircraft {
            a.host = query.host;
            a.paid = query.paid;
            a.modded = query.modded;
            a.pending_rebuild = query.pending_rebuild;
        }
        // Answers only for what is still wanted; a mod for another module
        // says so.
        let wanted_ids: BTreeSet<&str> = wanted.mods.iter().map(|m| m.meta.id.as_str()).collect();
        l.answers.retain(|id, _| wanted_ids.contains(id.as_str()));
        for m in wanted.mods.iter().filter(|m| !m.targets(&module)) {
            l.answers.insert(
                m.meta.id.clone(),
                Answer::NotTargeted {
                    module: module.clone(),
                },
            );
        }
    }

    let manifests: Vec<&Manifest> = wanted.mods.iter().collect();
    let applied = lock(link).applied.clone();
    let order: Vec<String> = wanted
        .mods
        .iter()
        .filter(|m| m.targets(&module))
        .map(|m| m.meta.id.clone())
        .collect();
    for step in plan(&manifests, &applied, &module) {
        let done = match step {
            Step::Release(id) => release(aircraft, &id, link).await?,
            Step::Apply(request) => apply(aircraft, request, &order, link).await?,
        };
        if !done {
            break;
        }
    }
    Ok(())
}

/// Reads every page of the schema. Starts over if `schema_rev` moves
/// between pages.
async fn read_schema<A: Aircraft>(aircraft: &A) -> Result<(u32, Schema), CallError> {
    'restart: for _ in 0..=MAX_SCHEMA_RESTARTS {
        let mut schema = Schema::new();
        let mut rev = None;
        let mut offset: u32 = 0;
        for _ in 0..MAX_SCHEMA_PAGES {
            let request = SchemaRequest {
                offset,
                limit: 0,
                prefix: None,
                class: None,
            };
            let page: SchemaReply = call_retrying(aircraft, CMD_SCHEMA, &request).await?;
            if rev.is_some_and(|r| r != page.schema_rev) {
                continue 'restart;
            }
            rev = Some(page.schema_rev);
            let got = u32::try_from(page.entries.len()).unwrap_or(u32::MAX);
            schema.extend(page.entries.into_iter().map(|e| (e.path.clone(), e)));
            offset = offset.saturating_add(got);
            if got == 0 || offset >= page.total {
                return Ok((page.schema_rev, schema));
            }
        }
        return Err(CallError::Link("mod_schema: the schema never ended".into()));
    }
    Err(CallError::Link(
        "mod_schema: schema_rev kept moving while it was read".into(),
    ))
}

/// `mod_release`. Whether the pass goes on.
async fn release<A: Aircraft>(
    aircraft: &A,
    id: &str,
    link: &Mutex<LinkState>,
) -> Result<bool, CallError> {
    let request = ModRef {
        mod_id: id.to_owned(),
    };
    match call_retrying::<_, ReleaseReply>(aircraft, CMD_RELEASE, &request).await {
        Ok(_) => {
            lock(link).applied.remove(id);
            Ok(true)
        }
        Err(CallError::Aircraft { code, detail }) => {
            tracing::warn!(mod_id = id, %code, detail, "mods: release refused");
            Ok(!stops_the_pass(code))
        }
        Err(e) => Err(e),
    }
}

/// `mod_apply`, making room first where the user's order says this mod
/// holds an entry a later one of ours has. Whether the pass goes on.
async fn apply<A: Aircraft>(
    aircraft: &A,
    request: infinity_mod_protocol::ApplyRequest,
    order: &[String],
    link: &Mutex<LinkState>,
) -> Result<bool, CallError> {
    let id = request.mod_id.clone();
    let mut answer = call_retrying::<_, ApplyReply>(aircraft, CMD_APPLY, &request).await;
    if let Ok(reply) = &answer
        && !reply.accepted
    {
        let evict = evictions(&reply.rejected, &id, order);
        if !evict.is_empty() {
            for holder in &evict {
                tracing::info!(
                    mod_id = id,
                    holder,
                    "mods: releasing a later mod that holds this one's entry"
                );
                if !release(aircraft, holder, link).await? {
                    return Ok(false);
                }
            }
            answer = call_retrying(aircraft, CMD_APPLY, &request).await;
        }
    }
    match answer {
        Ok(reply) => {
            let mut l = lock(link);
            l.applied.insert(id.clone());
            l.answers.insert(id, Answer::Replied { reply });
            Ok(true)
        }
        Err(CallError::Aircraft { code, detail }) => {
            lock(link).answers.insert(
                id,
                Answer::Refused {
                    code: code.code().to_owned(),
                    detail,
                },
            );
            Ok(!stops_the_pass(code))
        }
        Err(e) => Err(e),
    }
}

/// A refusal about the aircraft rather than the mod: every later command
/// would get it too.
fn stops_the_pass(code: ErrorCode) -> bool {
    matches!(
        code,
        ErrorCode::NotReady | ErrorCode::Locked | ErrorCode::Guest | ErrorCode::ApiMismatch
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use infinity_mod_protocol::{
        Apply, ApplyRequest, Class, Entry, Kind, Problem, ProblemCode, Tier,
    };
    use serde_json::json;

    /// An aircraft that holds entries as the real one does: a second mod
    /// writing an entry another holds is refused `CONFLICT`, all or nothing.
    struct Fake {
        module: &'static str,
        host: HostState,
        entries: usize,
        holders: Mutex<BTreeMap<String, String>>,
        log: Mutex<Vec<String>>,
        /// Commands answered with this error instead.
        fail: Mutex<Option<(&'static str, String)>>,
    }

    impl Fake {
        fn new(module: &'static str) -> Self {
            Self {
                module,
                host: HostState::Ready,
                entries: 450,
                holders: Mutex::default(),
                log: Mutex::default(),
                fail: Mutex::default(),
            }
        }

        fn log(&self) -> Vec<String> {
            std::mem::take(&mut *lock(&self.log))
        }

        fn answer(&self, name: &str, payload: &Json) -> Result<Json, CallError> {
            if let Some((cmd, error)) = &*lock(&self.fail)
                && *cmd == name
            {
                return Err(CallError::from_wire(error));
            }
            let mut holders = lock(&self.holders);
            Ok(match name {
                CMD_HELLO => json!({"api": 1, "api_minor": 0, "module": self.module,
                    "variant": "DC-10-30", "host": self.host, "paid": false,
                    "schema_rev": 7, "entries": self.entries, "modded": !holders.is_empty()}),
                CMD_SCHEMA => {
                    let offset = payload["offset"].as_u64().unwrap() as usize;
                    let end = (offset + 200).min(self.entries);
                    let entries: Vec<Entry> = (offset..end).map(entry).collect();
                    json!({"schema_rev": 7, "total": self.entries, "offset": offset, "entries": entries})
                }
                CMD_QUERY => {
                    let mut mods: Vec<&String> = holders.values().collect();
                    mods.sort();
                    mods.dedup();
                    let mods: Vec<Json> = mods
                        .iter()
                        .map(|m| json!({"mod_id": m, "seq": 1, "params": 1, "inputs": 0, "faults": 0, "subscribed": 0}))
                        .collect();
                    json!({"host": "ready", "paid": false, "modded": !mods.is_empty(),
                        "pending_rebuild": false, "mods": mods})
                }
                CMD_RELEASE => {
                    let id = payload["mod_id"].as_str().unwrap().to_owned();
                    let before = holders.len();
                    holders.retain(|_, h| *h != id);
                    json!({"released": before != holders.len(), "restored": before - holders.len()})
                }
                CMD_APPLY => {
                    let req: ApplyRequest = serde_json::from_value(payload.clone()).unwrap();
                    let rejected: Vec<Problem> = req
                        .changeset
                        .params
                        .keys()
                        .filter_map(|p| {
                            let holder = holders.get(p).filter(|h| **h != req.mod_id)?;
                            Some(Problem {
                                path: p.clone(),
                                code: ProblemCode::Conflict,
                                detail: "held".into(),
                                holder: Some(holder.clone()),
                            })
                        })
                        .collect();
                    if rejected.is_empty() {
                        holders.retain(|_, h| *h != req.mod_id);
                        for p in req.changeset.params.keys() {
                            holders.insert(p.clone(), req.mod_id.clone());
                        }
                    }
                    json!({"accepted": rejected.is_empty(), "seq": 1, "rejected": rejected,
                        "withheld": [], "pending_rebuild": []})
                }
                _ => return Err(CallError::from_wire("UNKNOWN_COMMAND: no")),
            })
        }
    }

    fn entry(i: usize) -> Entry {
        Entry {
            id: i as u32,
            path: format!("e.{}", i + 1),
            class: Class::Param,
            kind: Kind::Number,
            unit: None,
            min: Some(0.0),
            max: Some(1.0),
            default: None,
            apply: Apply::Live,
            tier: Tier::Free,
            available: true,
            description: String::new(),
        }
    }

    impl Aircraft for Fake {
        async fn call(&self, name: &'static str, payload: Json) -> Result<Json, CallError> {
            let id = payload.get("mod_id").and_then(Json::as_str).unwrap_or("");
            let line = if matches!(name, CMD_APPLY | CMD_RELEASE) {
                format!("{name} {id}")
            } else {
                name.to_owned()
            };
            lock(&self.log).push(line);
            self.answer(name, &payload)
        }
    }

    fn manifest(id: &str, modules: &str, path: &str) -> Manifest {
        Manifest::parse(&format!(
            "schema = 1\n[mod]\nid = \"{id}\"\nname = \"N\"\nversion = \"1\"\nmodules = [{modules}]\n[params]\n\"{path}\" = 0.5\n"
        ))
        .unwrap()
    }

    fn wanted(mods: Vec<Manifest>, also_known: &[&str]) -> Wanted {
        let known = mods
            .iter()
            .map(|m| m.meta.id.clone())
            .chain(also_known.iter().map(|s| (*s).to_owned()))
            .collect();
        Wanted { mods, known }
    }

    fn hello() -> Hello {
        Hello {
            api: 1,
            mod_id: "com.infinity.manager".into(),
            version: "4".into(),
            client: None,
        }
    }

    fn accepted(link: &Mutex<LinkState>, id: &str) -> Option<bool> {
        match lock(link).answers.get(id)? {
            Answer::Replied { reply } => Some(reply.accepted),
            _ => None,
        }
    }

    #[tokio::test]
    async fn the_order_decides_who_holds_a_shared_entry() {
        let fake = Fake::new("dc10");
        let link = Mutex::new(LinkState::default());
        let a = manifest("com.a", "", "e.1");
        let b = manifest("com.b", "", "e.1");

        pass(
            &fake,
            &hello(),
            &wanted(vec![a.clone(), b.clone()], &[]),
            &link,
        )
        .await
        .unwrap();
        assert_eq!(
            fake.log(),
            [
                "mod_hello",
                "mod_schema",
                "mod_schema",
                "mod_schema",
                "mod_query",
                "mod_apply com.a",
                "mod_apply com.b"
            ]
        );
        assert_eq!(lock(&link).schema.len(), 450, "every page was read");
        assert_eq!(accepted(&link, "com.a"), Some(true));
        assert_eq!(
            accepted(&link, "com.b"),
            Some(false),
            "the later mod gets the conflict"
        );

        // Reordered: b first. a is released to make room, then re-applied
        // and gets the conflict itself.
        pass(&fake, &hello(), &wanted(vec![b, a], &[]), &link)
            .await
            .unwrap();
        assert_eq!(
            fake.log(),
            [
                "mod_hello",
                "mod_query",
                "mod_apply com.b",
                "mod_release com.a",
                "mod_apply com.b",
                "mod_apply com.a"
            ]
        );
        assert_eq!(accepted(&link, "com.b"), Some(true));
        assert_eq!(accepted(&link, "com.a"), Some(false));
        let l = lock(&link);
        let Some(Answer::Replied { reply }) = l.answers.get("com.a") else {
            unreachable!()
        };
        assert_eq!(reply.rejected[0].holder.as_deref(), Some("com.b"));
    }

    #[tokio::test]
    async fn disabled_and_untargeted_mods_are_released_and_others_listed() {
        let fake = Fake::new("md10");
        lock(&fake.holders).insert("e.9".into(), "com.code-mod".into());
        // Applied by an earlier manager run, now disabled.
        lock(&fake.holders).insert("e.3".into(), "com.old".into());
        let link = Mutex::new(LinkState::default());
        let kc = manifest("com.kc", "\"kc10\"", "e.2");
        let md = manifest("com.md", "\"md10\"", "e.1");

        pass(&fake, &hello(), &wanted(vec![kc, md], &["com.old"]), &link)
            .await
            .unwrap();
        let log = fake.log();
        assert_eq!(
            &log[log.len() - 2..],
            ["mod_release com.old", "mod_apply com.md"]
        );
        let l = lock(&link);
        assert_eq!(
            l.answers.get("com.kc"),
            Some(&Answer::NotTargeted {
                module: "md10".into()
            })
        );
        assert_eq!(
            l.others
                .iter()
                .map(|m| m.mod_id.as_str())
                .collect::<Vec<_>>(),
            ["com.code-mod"]
        );
        assert_eq!(
            l.applied.iter().map(String::as_str).collect::<Vec<_>>(),
            ["com.md"]
        );
    }

    #[tokio::test]
    async fn a_relay_timeout_stops_the_pass_and_is_not_an_aircraft_code() {
        let fake = Fake::new("dc10");
        *lock(&fake.fail) = Some((
            CMD_QUERY,
            "WASM_TIMEOUT: no response from WASM gauge".into(),
        ));
        let link = Mutex::new(LinkState::default());
        let err = pass(
            &fake,
            &hello(),
            &wanted(vec![manifest("com.a", "", "e.1")], &[]),
            &link,
        )
        .await;
        assert!(matches!(err, Err(CallError::Link(_))), "{err:?}");
        assert!(!fake.log().iter().any(|c| c.starts_with("mod_apply")));
        let l = lock(&link);
        assert_eq!(l.link, Link::Connecting);
        assert!(
            l.link_error
                .as_deref()
                .is_some_and(|e| e.starts_with("WASM_TIMEOUT"))
        );
    }

    #[tokio::test]
    async fn a_locked_aircraft_is_sent_nothing_and_a_refusal_is_recorded() {
        let mut fake = Fake::new("dc10");
        fake.host = HostState::Locked;
        let link = Mutex::new(LinkState::default());
        pass(
            &fake,
            &hello(),
            &wanted(vec![manifest("com.a", "", "e.1")], &[]),
            &link,
        )
        .await
        .unwrap();
        assert_eq!(fake.log(), ["mod_hello"]);

        fake.host = HostState::Ready;
        *lock(&fake.fail) = Some((CMD_APPLY, "GUEST: the host seat's mods apply".into()));
        let two = vec![manifest("com.a", "", "e.1"), manifest("com.b", "", "e.2")];
        pass(&fake, &hello(), &wanted(two, &[]), &link)
            .await
            .unwrap();
        assert_eq!(
            fake.log().last().map(String::as_str),
            Some("mod_apply com.a"),
            "GUEST stops the pass"
        );
        assert_eq!(
            lock(&link).answers.get("com.a"),
            Some(&Answer::Refused {
                code: "GUEST".into(),
                detail: "the host seat's mods apply".into()
            })
        );
    }

    #[tokio::test]
    async fn the_schema_is_read_again_only_when_it_moves() {
        let fake = Fake::new("dc10");
        let link = Mutex::new(LinkState::default());
        pass(&fake, &hello(), &Wanted::default(), &link)
            .await
            .unwrap();
        assert_eq!(fake.log().iter().filter(|c| *c == "mod_schema").count(), 3);
        pass(&fake, &hello(), &Wanted::default(), &link)
            .await
            .unwrap();
        assert_eq!(fake.log().iter().filter(|c| *c == "mod_schema").count(), 0);
        lock(&link).schema_for = Some(("dc10".into(), 6));
        pass(&fake, &hello(), &Wanted::default(), &link)
            .await
            .unwrap();
        assert_eq!(fake.log().iter().filter(|c| *c == "mod_schema").count(), 3);
    }

    #[test]
    fn wire_errors_sort_into_the_aircrafts_and_the_relays() {
        assert_eq!(
            CallError::from_wire("LOCKED: not verified"),
            CallError::Aircraft {
                code: ErrorCode::Locked,
                detail: "not verified".into()
            }
        );
        assert!(matches!(
            CallError::from_wire("COMMBUS_NOT_BOUND: x"),
            CallError::Link(_)
        ));
    }
}
