// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The `infinity-mods` Tauri plugin: the Mod Manager.
//!
//! Finds `mod.toml` mods ([`scan`]) in every sim's Community folder and in
//! `<app data>/mods`, keeps which are enabled and in what order
//! ([`state`]), and holds that set on the aircraft over the modding API
//! ([`sync`]): the MANAGER holds the wanted set, not the aircraft, and sends
//! it whole whenever the bridge comes up, the aircraft pushes `mod_status`,
//! the user changes something, and on a heartbeat.
//!
//! The aircraft is reached through its own relay in the sim's bridge gauge,
//! `ws://127.0.0.1:9883/mods` ↔ CommBus `infinity.mod/mod_call` /
//! `infinity.mod/mod_response` — never the equipment socket. Plugins are set
//! up before the app's [`BridgeManager`] exists, so the bridge is wired on
//! [`RunEvent::Ready`], as the sim-tools plugin's are.
//!
//! No account is needed for any of it: freeware users mod too. The manager
//! never decides what a user may change; the aircraft does, and says so.

mod plan;
mod scan;
mod state;
mod sync;
#[cfg(test)]
mod testing;
mod validate;
mod view;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use infinity_bridge::{
    BridgeError, BridgeKind, BridgeManager, BridgeSpec, DEFAULT_CMD_TIMEOUT, ErrorKind,
};
use infinity_ipc::dto::Preferences;
use infinity_ipc::{Command, IpcError, IpcErrorCode, IpcResult};
use infinity_mod_protocol::{API_MAJOR, EVT_STATUS, Hello, StatusEvent};
use infinity_mods_ipc::{self as contract, Link, ModsView, Source};
use infinity_persistence::PreferencesStore;
use infinity_sim_paths::{Locator, Overrides};
use serde_json::Value as Json;
use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Manager, RunEvent, State, Wry};
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;

use crate::scan::FoundMod;
use crate::state::UserState;
use crate::sync::{Aircraft, CallError, LinkState, Wanted, lock};

/// The bridge the aircraft's mods relay dials: `ws://127.0.0.1:9883/mods`.
pub const PORT: u16 = 9883;
pub const NAMESPACE: &str = "mods";
/// The id the manager says `mod_hello` with. Each mod it applies goes under
/// that mod's own id.
pub const MANAGER_MOD_ID: &str = "com.infinity.manager";
/// The wanted set is sent again at least this often while the aircraft is
/// connected: it renews nothing the aircraft needs (manifests carry no
/// leased inputs) but heals a dropped message and a missed `mod_status`.
const HEARTBEAT: Duration = Duration::from_secs(10);
/// How often the bridge is looked at for the aircraft becoming ready.
const TICK: Duration = Duration::from_secs(1);
/// `<app data>/<this>`: the manager's own mods, and `state.json`.
const MODS_DIR: &str = "mods";

type Out<C> = IpcResult<<C as Command>::Output>;
type Args<C> = <C as Command>::Args;

pub fn init() -> TauriPlugin<Wry> {
    tauri::plugin::Builder::new(contract::PLUGIN)
        .invoke_handler(invoke_handler())
        .setup(|app, _api| {
            let dir = app.path().app_data_dir()?.join(MODS_DIR);
            if let Err(e) = std::fs::create_dir_all(&dir) {
                tracing::warn!(dir = %dir.display(), error = %e, "mods: cannot create the mods folder");
            }
            let state = UserState::load(&dir);
            let version = app.package_info().version.to_string();
            app.manage(Mods::new(dir, state, version));
            Ok(())
        })
        .on_event(|app, event| {
            if let RunEvent::Ready = event {
                start(app);
            }
        })
        .build()
}

#[derive(Debug, Default)]
struct User {
    found: Vec<FoundMod>,
    roots: Vec<PathBuf>,
    state: UserState,
}

#[derive(Debug)]
struct Inner {
    dir: PathBuf,
    user: Mutex<User>,
    /// Locked after `user` where both are held, never before.
    link: Mutex<LinkState>,
    wake: Notify,
    started: AtomicBool,
    version: String,
}

/// The plugin's state. Cheap to clone.
#[derive(Debug, Clone)]
pub(crate) struct Mods {
    inner: Arc<Inner>,
}

impl Mods {
    fn new(dir: PathBuf, state: UserState, version: String) -> Self {
        Self {
            inner: Arc::new(Inner {
                dir,
                user: Mutex::new(User {
                    state,
                    ..User::default()
                }),
                link: Mutex::new(LinkState::default()),
                wake: Notify::new(),
                started: AtomicBool::new(false),
                version,
            }),
        }
    }

    /// Asks for a pass now.
    fn wake(&self) {
        self.inner.wake.notify_one();
    }

    fn view(&self) -> ModsView {
        let user = lock(&self.inner.user);
        let link = lock(&self.inner.link);
        view::build(
            &user.found,
            &user.state,
            &user.roots,
            &link,
            &self.inner.dir,
        )
    }

    fn wanted(&self) -> Wanted {
        let user = lock(&self.inner.user);
        Wanted {
            mods: user
                .state
                .wanted(&user.found)
                .into_iter()
                .filter_map(|f| f.manifest.as_ref().ok().cloned())
                .collect(),
            known: user
                .found
                .iter()
                .filter_map(FoundMod::id)
                .map(str::to_owned)
                .collect(),
        }
    }

    fn hello(&self) -> Hello {
        Hello {
            api: API_MAJOR,
            mod_id: MANAGER_MOD_ID.to_owned(),
            version: self.inner.version.clone(),
            client: Some(format!("infinity-manager/{}", self.inner.version)),
        }
    }

    /// Changes what the user chose, saves it, and sends the result.
    fn edit(&self, f: impl FnOnce(&mut User) -> Result<(), String>) -> IpcResult<()> {
        {
            let mut user = lock(&self.inner.user);
            f(&mut user).map_err(|e| IpcError::new(IpcErrorCode::ValidationFailed, e))?;
            user.state
                .save(&self.inner.dir)
                .map_err(|e| IpcError::new(IpcErrorCode::IoError, e))?;
        }
        self.wake();
        Ok(())
    }
}

/// Scans once and wires the bridge, once the app (and its bridge manager)
/// is up.
fn start(app: &AppHandle) {
    let Some(mods) = app.try_state::<Mods>() else {
        return;
    };
    let mods = mods.inner().clone();
    if mods.inner.started.swap(true, Ordering::AcqRel) {
        return;
    }
    let (handle, m) = (app.clone(), mods.clone());
    tauri::async_runtime::spawn(async move {
        if let Err(e) = rescan(&handle, &m).await {
            tracing::warn!(error = %e, "mods: first scan failed");
        }
    });
    let Some(bridges) = app.try_state::<BridgeManager>() else {
        tracing::warn!("mods: the app manages no bridge manager; the aircraft cannot be reached");
        return;
    };
    serve(&mods, bridges.inner());
}

fn serve(mods: &Mods, bridges: &BridgeManager) {
    let spec = BridgeSpec {
        id: NAMESPACE.into(),
        kind: BridgeKind::TauriWsBridge,
        port: PORT,
        namespace: NAMESPACE.into(),
    };
    let (m, b) = (mods.clone(), bridges.clone());
    tauri::async_runtime::spawn(async move {
        if let Err(e) = b.ensure_started(spec).await {
            tracing::warn!(error = %e, port = PORT, "mods bridge did not start");
            let mut l = lock(&m.inner.link);
            l.link = Link::Down;
            l.link_error = Some(format!("the mods bridge could not start: {e}"));
        }
    });

    // What the aircraft pushes. A `mod_status` of any reason sends the set
    // again: `adopted` (a new aircraft), `rebuilt`, `verdict` above all.
    let mut events = bridges.subscribe();
    let m = mods.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match events.recv().await {
                Ok(e) if e.namespace == NAMESPACE && e.name == EVT_STATUS => {
                    match serde_json::from_value::<StatusEvent>(e.data) {
                        Ok(status) => {
                            tracing::debug!(reason = ?status.reason, "mods: aircraft status");
                            lock(&m.inner.link).status(&status);
                            m.wake();
                        }
                        Err(err) => tracing::debug!(error = %err, "mods: unreadable mod_status"),
                    }
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    });

    let mut connections = bridges.subscribe_status();
    let m = mods.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            match connections.recv().await {
                Ok(c) if c.namespace == NAMESPACE => {
                    if c.connected {
                        {
                            let mut l = lock(&m.inner.link);
                            if l.link == Link::Waiting {
                                l.link = Link::Connecting;
                            }
                        }
                        m.wake();
                    } else {
                        lock(&m.inner.link).disconnected();
                    }
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    });

    tauri::async_runtime::spawn(hold(mods.clone(), bridges.clone()));
}

/// The aircraft's end, over the mods bridge.
struct Bridge(BridgeManager);

impl Aircraft for Bridge {
    /// One attempt: a pass that cannot get through is tried again on the
    /// next heartbeat rather than replayed here.
    async fn call(&self, name: &'static str, payload: Json) -> Result<Json, CallError> {
        self.0
            .command_with_attempts(NAMESPACE, name, payload, DEFAULT_CMD_TIMEOUT, 1)
            .await
            .map_err(|e| match e {
                // The relay's own errors land here too; `from_wire` keeps
                // them apart from the aircraft's codes.
                BridgeError::Command {
                    kind: ErrorKind::Application,
                    message,
                } => CallError::from_wire(&message),
                other => CallError::Link(other.to_string()),
            })
    }
}

/// Runs a pass when asked, when the relay becomes ready, and on the
/// heartbeat, while something is connected. Passes never overlap.
async fn hold(mods: Mods, bridges: BridgeManager) {
    let aircraft = Bridge(bridges.clone());
    let mut last_pass: Option<Instant> = None;
    let mut was_ready = false;
    loop {
        let woken = tokio::select! {
            () = mods.inner.wake.notified() => true,
            () = tokio::time::sleep(TICK) => false,
        };
        let (connected, ready) = bridges
            .statuses()
            .await
            .into_iter()
            .find(|s| s.namespace == NAMESPACE)
            .map_or((false, false), |s| (s.connected, s.ready));
        let became_ready = ready && !was_ready;
        was_ready = ready;
        if !connected {
            let mut l = lock(&mods.inner.link);
            if matches!(l.link, Link::Connecting | Link::Answered) {
                l.disconnected();
            }
            continue;
        }
        let due = last_pass.is_none_or(|t| t.elapsed() >= HEARTBEAT);
        if !(woken || became_ready || due) {
            continue;
        }
        last_pass = Some(Instant::now());
        let (hello, wanted) = (mods.hello(), mods.wanted());
        if let Err(e) = sync::pass(&aircraft, &hello, &wanted, &mods.inner.link).await {
            tracing::debug!(error = ?e, "mods: pass did not reach the aircraft");
        }
    }
}

/// Scans the mod folders again and sends the result.
async fn rescan(app: &AppHandle, mods: &Mods) -> IpcResult<()> {
    let prefs = match app.try_state::<PreferencesStore>() {
        Some(store) => store.load().await.unwrap_or_default(),
        None => Preferences::default(),
    };
    let dir = mods.inner.dir.clone();
    let (roots, found) = tauri::async_runtime::spawn_blocking(move || {
        let roots = roots(&prefs, &dir);
        let found = scan::scan(&roots);
        (roots, found)
    })
    .await
    .map_err(|e| IpcError::internal(format!("mods scan: {e}")))?;
    tracing::debug!(mods = found.len(), roots = roots.len(), "mods: scanned");
    {
        let mut user = lock(&mods.inner.user);
        let User {
            found: kept,
            roots: kept_roots,
            state,
        } = &mut *user;
        *kept = found;
        *kept_roots = roots.into_iter().map(|(_, p)| p).collect();
        if state.adopt(kept.as_slice())
            && let Err(e) = state.save(&mods.inner.dir)
        {
            tracing::warn!(error = %e, "mods: could not save the mod list");
        }
    }
    mods.wake();
    Ok(())
}

/// The folders to scan: the chosen install folder and every sim's Community
/// folder (each once), then the manager's own. Blocking.
fn roots(prefs: &Preferences, manager_dir: &Path) -> Vec<(Source, PathBuf)> {
    let overrides = Overrides {
        wine_prefix: prefs.wine_prefix.as_deref().map(PathBuf::from),
        work_root: prefs.msfs_work_root.as_deref().map(PathBuf::from),
    };
    let locator = Locator::discover(&overrides);
    let chosen = prefs
        .install_dir
        .as_deref()
        .filter(|p| !p.trim().is_empty())
        .map(PathBuf::from);
    let mut out: Vec<(Source, PathBuf)> = Vec::new();
    let communities = chosen.into_iter().chain(
        locator
            .installs()
            .iter()
            .filter_map(|i| i.community.clone()),
    );
    for dir in communities {
        if !out.iter().any(|(_, seen)| same_dir(seen, &dir)) {
            out.push((Source::Community, dir));
        }
    }
    if let Err(e) = std::fs::create_dir_all(manager_dir) {
        tracing::warn!(dir = %manager_dir.display(), error = %e, "mods: cannot create the mods folder");
    }
    out.push((Source::Manager, manager_dir.to_path_buf()));
    out
}

fn same_dir(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// Generates the handler and the list of names it registers from one list.
macro_rules! handlers {
    ($($name:ident),* $(,)?) => {
        #[cfg(test)]
        const REGISTERED: &[&str] = &[$(stringify!($name)),*];

        fn invoke_handler() -> impl Fn(tauri::ipc::Invoke<Wry>) -> bool + Send + Sync + 'static {
            tauri::generate_handler![$($name),*]
        }
    };
}

handlers![
    mods_view,
    mods_rescan,
    mods_set_enabled,
    mods_set_order,
    mods_open_folder
];

#[tauri::command]
async fn mods_view(state: State<'_, Mods>) -> Out<contract::ModsViewGet> {
    Ok(state.view())
}

#[tauri::command]
async fn mods_rescan(app: AppHandle, state: State<'_, Mods>) -> Out<contract::ModsRescan> {
    rescan(&app, &state).await?;
    Ok(state.view())
}

#[tauri::command]
async fn mods_set_enabled(
    state: State<'_, Mods>,
    args: Args<contract::ModsSetEnabled>,
) -> Out<contract::ModsSetEnabled> {
    state.edit(|user| user.state.set_enabled(&user.found, &args.key, args.enabled))?;
    Ok(state.view())
}

#[tauri::command]
async fn mods_set_order(
    state: State<'_, Mods>,
    args: Args<contract::ModsSetOrder>,
) -> Out<contract::ModsSetOrder> {
    state.edit(|user| {
        user.state.set_order(args);
        Ok(())
    })?;
    Ok(state.view())
}

#[tauri::command]
async fn mods_open_folder(
    app: AppHandle,
    state: State<'_, Mods>,
    args: Args<contract::ModsOpenFolder>,
) -> Out<contract::ModsOpenFolder> {
    use tauri_plugin_opener::OpenerExt;
    let folder = match args {
        None => {
            let dir = state.inner.dir.clone();
            std::fs::create_dir_all(&dir).map_err(|e| {
                IpcError::new(IpcErrorCode::IoError, format!("{}: {e}", dir.display()))
            })?;
            dir
        }
        // Only a folder a mod was found in: the page cannot open anything
        // else by naming it.
        Some(key) => lock(&state.inner.user)
            .found
            .iter()
            .find(|f| f.key == key)
            .map(|f| f.folder.clone())
            .ok_or_else(|| {
                IpcError::new(
                    IpcErrorCode::ValidationFailed,
                    "that mod is no longer there; rescan",
                )
            })?,
    };
    // ShellExecute wants no `\\?\` prefix.
    let shown = folder.display().to_string();
    let path = shown.strip_prefix(r"\\?\").unwrap_or(&shown).to_owned();
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| IpcError::internal(format!("open {shown}: {e}")))
}

#[cfg(test)]
mod tests {
    #[test]
    fn handlers_match_the_contract() {
        let mut registered = super::REGISTERED.to_vec();
        let mut contract = super::contract::ALL.to_vec();
        registered.sort_unstable();
        contract.sort_unstable();
        assert_eq!(registered, contract);
    }
}
