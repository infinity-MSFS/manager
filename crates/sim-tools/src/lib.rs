// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The `infinity-sim-tools` Tauri plugin: the custom terrain radar, the
//! MD-10 HUD's FLIR (nose camera), the DC-10 cabin projector and the
//! developer Perf page.
//!
//! Each talks to its gauges over a loopback bridge on the app's
//! [`BridgeManager`], which the community app creates in its own setup.
//! Plugins are set up before that, so the bridges are wired on
//! [`tauri::RunEvent::Ready`].
//!
//! The FLIR is Windows only: its camera is two DLLs injected into the sim.
//! Elsewhere neither the engine nor its pipeline is compiled in, no FLIR
//! bridge is bound, and the FLIR commands answer `Unsupported` (the
//! contract, and so the UI, is the same build on every platform).

#[cfg(windows)]
mod flir;
mod perf;
mod projector;
mod terrain;

#[cfg(windows)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use infinity_bridge::{BridgeKind, BridgeManager, BridgeSpec};
#[cfg(windows)]
use infinity_flir_engine::FlirEngine;
use infinity_ipc::{Command, IpcError, IpcResult};
use infinity_projector::ProjectorEngine;
use infinity_sim_tools_ipc as contract;
use infinity_terrain::{LoadInfo, TerrainEngine};
use tauri::async_runtime::JoinHandle;
use tauri::plugin::TauriPlugin;
use tauri::{AppHandle, Manager, RunEvent, State, Wry};
use tokio::sync::broadcast::error::RecvError;

/// The longest the manager's exit waits for the FLIR DLLs to leave the
/// sim (two ordered unloads, each confirmed).
#[cfg(windows)]
const FLIR_EXIT_UNLOAD: std::time::Duration = std::time::Duration::from_secs(6);

type Out<C> = IpcResult<<C as Command>::Output>;
type Args<C> = <C as Command>::Args;

const DEFAULT_WORKER_BASE_URL: &str = "https://manager.infinity-simulations.com";

#[derive(Debug, Clone)]
pub struct Config {
    /// Base of the Worker the terrain database is served from.
    pub worker_base_url: String,
}

impl Default for Config {
    /// The production Worker; `INFINITY_WORKER_BASE_URL` overrides it, as
    /// as the catalog URLs are overridden.
    fn default() -> Self {
        Self {
            worker_base_url: std::env::var("INFINITY_WORKER_BASE_URL")
                .unwrap_or_else(|_| DEFAULT_WORKER_BASE_URL.to_owned()),
        }
    }
}

pub fn init(config: Config) -> TauriPlugin<Wry> {
    tauri::plugin::Builder::new(contract::PLUGIN)
        .invoke_handler(invoke_handler())
        .setup(move |app, _api| {
            let app_data = app.path().app_data_dir()?;
            let http = reqwest::Client::builder()
                .user_agent(concat!("infinity-manager/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(60))
                .build()?;
            app.manage(SimTools {
                terrain: TerrainEngine::spawn()?,
                #[cfg(windows)]
                flir: FlirEngine::spawn(app_data.clone()),
                projector: ProjectorEngine::spawn(app_data.clone()),
                app_data,
                worker_base: config.worker_base_url,
                http,
                terrain_info: Default::default(),
                terrain_error: Default::default(),
                download: Default::default(),
                prompting: AtomicBool::new(false),
                perf: Arc::default(),
                started: AtomicBool::new(false),
            });
            Ok(())
        })
        .on_event(|app, event| match event {
            RunEvent::Ready => start(app),
            // Leave nothing injected behind: the sim would keep rendering the
            // nose view and hold the DLLs until it exits.
            #[cfg(windows)]
            RunEvent::Exit => {
                if let Some(state) = app.try_state::<SimTools>()
                    && !state.flir.unload_and_wait(FLIR_EXIT_UNLOAD)
                {
                    tracing::warn!("flir: the DLLs did not leave the sim before exit");
                }
            }
            _ => {}
        })
        .build()
}

pub(crate) struct SimTools {
    app_data: PathBuf,
    worker_base: String,
    http: reqwest::Client,
    terrain: TerrainEngine,
    terrain_info: tokio::sync::Mutex<Option<LoadInfo>>,
    terrain_error: tokio::sync::Mutex<Option<String>>,
    download: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    /// A download prompt is on screen.
    prompting: AtomicBool,
    #[cfg(windows)]
    flir: FlirEngine,
    projector: ProjectorEngine,
    perf: Arc<Mutex<perf::Perf>>,
    started: AtomicBool,
}

impl SimTools {
    fn perf(&self) -> MutexGuard<'_, perf::Perf> {
        self.perf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Wires the bridges once the app (and its bridge manager) is up.
fn start(app: &AppHandle) {
    let state = app.state::<SimTools>();
    if state.started.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(bridges) = app.try_state::<BridgeManager>() else {
        tracing::warn!("sim-tools: the app manages no bridge manager; gauges cannot connect");
        return;
    };
    let bridges = bridges.inner().clone();
    terrain::serve(app, &bridges);
    #[cfg(windows)]
    flir::serve(&state.flir, &bridges);
    projector::serve(&state.projector, &bridges);
    serve_perf(&state.perf, &bridges);
    let handle = app.clone();
    tauri::async_runtime::spawn(async move { terrain::load_existing(&handle).await });
    terrain::watch_for_aircraft(app);
}

/// Binds the perf bridge and keeps every sample.
fn serve_perf(store: &Arc<Mutex<perf::Perf>>, bridges: &BridgeManager) {
    let spec = BridgeSpec {
        id: "perf".into(),
        kind: BridgeKind::TauriWsBridge,
        port: perf::PORT,
        namespace: perf::NAMESPACE.into(),
    };
    let mgr = bridges.clone();
    tauri::async_runtime::spawn(async move {
        if let Err(e) = mgr.ensure_started(spec).await {
            tracing::warn!(error = %e, port = perf::PORT, "perf bridge did not start");
        }
    });
    let store = Arc::clone(store);
    let mut rx = bridges.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(evt) if evt.namespace == perf::NAMESPACE && evt.name == perf::SAMPLE_EVENT => {
                    store
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .ingest(evt.data, Instant::now());
                }
                Ok(_) => {}
                Err(RecvError::Lagged(n)) => tracing::warn!(dropped = n, "perf: samples lagged"),
                Err(RecvError::Closed) => break,
            }
        }
    });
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
    terrain_status,
    terrain_download,
    terrain_cancel,
    flir_diag,
    flir_settings_get,
    flir_settings_default,
    flir_settings_set,
    flir_unload,
    flir_preview,
    flir_crashes,
    flir_crash_text,
    flir_crash_dismiss,
    flir_crash_open,
    flir_crash_save,
    flir_dlls_check,
    flir_dll_pick,
    perf_overview,
    perf_view,
    perf_snapshot,
    perf_set_paused,
    perf_reset,
    projector_status,
    projector_settings_get,
    projector_settings_default,
    projector_settings_set,
    projector_playlist_get,
    projector_playlist_set,
    projector_playlist_add,
    projector_select,
    projector_seek,
    projector_preview,
];

fn join_error(e: impl std::fmt::Display) -> IpcError {
    IpcError::internal(format!("background task: {e}"))
}

#[tauri::command]
async fn terrain_status(state: State<'_, SimTools>) -> Out<contract::TerrainStatusGet> {
    Ok(terrain::status(&state).await)
}

#[tauri::command]
async fn terrain_download(
    app: AppHandle,
    args: Args<contract::TerrainDownload>,
) -> Out<contract::TerrainDownload> {
    terrain::start_download(&app, args).await
}

#[tauri::command]
async fn terrain_cancel(app: AppHandle) -> Out<contract::TerrainCancel> {
    terrain::cancel_download(&app).await;
    Ok(())
}

#[cfg(windows)]
#[tauri::command]
async fn flir_diag(state: State<'_, SimTools>) -> Out<contract::FlirDiagGet> {
    Ok(state.flir.diag())
}

#[cfg(windows)]
#[tauri::command]
async fn flir_settings_get(state: State<'_, SimTools>) -> Out<contract::FlirSettingsGet> {
    Ok(state.flir.settings())
}

#[cfg(windows)]
#[tauri::command]
async fn flir_settings_default() -> Out<contract::FlirSettingsDefault> {
    Ok(infinity_flir_engine::settings::defaults())
}

#[cfg(windows)]
#[tauri::command]
async fn flir_settings_set(
    state: State<'_, SimTools>,
    args: Args<contract::FlirSettingsSet>,
) -> Out<contract::FlirSettingsSet> {
    let engine = state.flir.clone();
    tauri::async_runtime::spawn_blocking(move || engine.set_settings(args.settings, args.persist))
        .await
        .map_err(join_error)?
        .map_err(IpcError::from)
}

#[cfg(windows)]
#[tauri::command]
async fn flir_unload(state: State<'_, SimTools>) -> Out<contract::FlirUnload> {
    state.flir.unload();
    Ok(())
}

#[cfg(windows)]
#[tauri::command]
async fn flir_preview(
    state: State<'_, SimTools>,
    args: Args<contract::FlirPreviewGet>,
) -> Out<contract::FlirPreviewGet> {
    let engine = state.flir.clone();
    tauri::async_runtime::spawn_blocking(move || engine.preview_png(args.tinted, args.after_seq))
        .await
        .map_err(join_error)?
        .map_err(IpcError::from)
}

#[cfg(windows)]
#[tauri::command]
async fn flir_crashes(state: State<'_, SimTools>) -> Out<contract::FlirCrashesGet> {
    let engine = state.flir.clone();
    tauri::async_runtime::spawn_blocking(move || engine.crashes())
        .await
        .map_err(join_error)
}

#[cfg(windows)]
fn no_report(id: &str) -> IpcError {
    IpcError::new(
        infinity_ipc::IpcErrorCode::ValidationFailed,
        format!("no crash report {id}"),
    )
}

#[cfg(windows)]
#[tauri::command]
async fn flir_crash_text(
    state: State<'_, SimTools>,
    args: Args<contract::FlirCrashText>,
) -> Out<contract::FlirCrashText> {
    let engine = state.flir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        engine
            .crash_text(&args.id)
            .ok_or_else(|| no_report(&args.id))
    })
    .await
    .map_err(join_error)?
}

#[cfg(windows)]
#[tauri::command]
async fn flir_crash_dismiss(
    state: State<'_, SimTools>,
    args: Args<contract::FlirCrashDismiss>,
) -> Out<contract::FlirCrashDismiss> {
    let engine = state.flir.clone();
    tauri::async_runtime::spawn_blocking(move || engine.dismiss_crash(&args.id))
        .await
        .map_err(join_error)?
        .map_err(IpcError::from)
}

#[cfg(windows)]
#[tauri::command]
async fn flir_crash_open(
    app: AppHandle,
    state: State<'_, SimTools>,
    args: Args<contract::FlirCrashOpen>,
) -> Out<contract::FlirCrashOpen> {
    let folder = state
        .flir
        .crash_folder(&args.id)
        .ok_or_else(|| no_report(&args.id))?;
    use tauri_plugin_opener::OpenerExt;
    // ShellExecute, as the EFB's docs folder: explorer.exe spawned by hand
    // can start and open nothing. It also wants no `\\?\` prefix.
    let shown = folder.display().to_string();
    let path = shown.strip_prefix(r"\\?\").unwrap_or(&shown).to_owned();
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| IpcError::internal(format!("open {shown}: {e}")))
}

#[cfg(windows)]
#[tauri::command]
async fn flir_crash_save(
    app: AppHandle,
    state: State<'_, SimTools>,
    args: Args<contract::FlirCrashSave>,
) -> Out<contract::FlirCrashSave> {
    use tauri_plugin_dialog::DialogExt;
    let engine = state.flir.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let text = engine
            .crash_text(&args.id)
            .ok_or_else(|| no_report(&args.id))?;
        let picked = app
            .dialog()
            .file()
            .set_title("Save the crash report")
            .set_file_name(format!("flir-crash-{}.txt", args.id))
            .add_filter("Text", &["txt"])
            .blocking_save_file();
        let Some(path) = picked.and_then(|p| p.into_path().ok()) else {
            return Ok(None);
        };
        std::fs::write(&path, text)
            .map_err(|e| IpcError::internal(format!("save {}: {e}", path.display())))?;
        Ok(Some(path.display().to_string()))
    })
    .await
    .map_err(join_error)?
}

#[cfg(windows)]
#[tauri::command]
async fn flir_dlls_check(
    state: State<'_, SimTools>,
    args: Args<contract::FlirDllsCheck>,
) -> Out<contract::FlirDllsCheck> {
    let engine = state.flir.clone();
    tauri::async_runtime::spawn_blocking(move || engine.dlls(&args))
        .await
        .map_err(join_error)
}

#[cfg(windows)]
#[tauri::command]
async fn flir_dll_pick(
    app: AppHandle,
    args: Args<contract::FlirDllPick>,
) -> Out<contract::FlirDllPick> {
    use infinity_sim_tools_ipc::flir::DllPick;
    use infinity_flir_engine::dlls::{BRIDGE_DLL, CORE_DLL};
    use tauri_plugin_dialog::DialogExt;
    tauri::async_runtime::spawn_blocking(move || {
        // Open where the current choice is: a file's folder, or the folder.
        let start = args
            .start
            .map(PathBuf::from)
            .map(|p| if p.is_file() { p.parent().map(Path::to_path_buf).unwrap_or(p) } else { p })
            .filter(|p| p.is_dir());
        let mut dialog = app.dialog().file();
        if let Some(start) = start {
            dialog = dialog.set_directory(start);
        }
        let picked = match args.pick {
            DllPick::BuildDir => dialog
                .set_title("Folder with the infinity-viewports DLLs (or the checkout)")
                .blocking_pick_folder(),
            DllPick::Bridge | DllPick::Core => {
                let name = if args.pick == DllPick::Bridge { BRIDGE_DLL } else { CORE_DLL };
                dialog
                    .set_title(format!("Pick {name}"))
                    .set_file_name(name)
                    .add_filter("DLL", &["dll"])
                    .blocking_pick_file()
            }
        };
        picked
            .and_then(|p| p.into_path().ok())
            .map(|p| p.display().to_string())
    })
    .await
    .map_err(join_error)
}

/// The FLIR commands where there is no nose camera to inject. Each answers
/// [`IpcError::unsupported`]: a command that was simply not registered
/// would read to the UI as a broken build.
#[cfg(not(windows))]
macro_rules! flir_unsupported {
    ($($name:ident => $command:ident),* $(,)?) => {$(
        #[tauri::command]
        async fn $name() -> Out<contract::$command> {
            Err(IpcError::unsupported("the FLIR nose camera needs Windows"))
        }
    )*};
}

#[cfg(not(windows))]
flir_unsupported![
    flir_diag => FlirDiagGet,
    flir_settings_get => FlirSettingsGet,
    flir_settings_default => FlirSettingsDefault,
    flir_settings_set => FlirSettingsSet,
    flir_unload => FlirUnload,
    flir_preview => FlirPreviewGet,
    flir_crashes => FlirCrashesGet,
    flir_crash_text => FlirCrashText,
    flir_crash_dismiss => FlirCrashDismiss,
    flir_crash_open => FlirCrashOpen,
    flir_crash_save => FlirCrashSave,
    flir_dlls_check => FlirDllsCheck,
    flir_dll_pick => FlirDllPick,
];

#[tauri::command]
async fn perf_overview(state: State<'_, SimTools>) -> Out<contract::PerfOverviewGet> {
    Ok(state.perf().overview(Instant::now()))
}

#[tauri::command]
async fn perf_view(
    state: State<'_, SimTools>,
    args: Args<contract::PerfViewGet>,
) -> Out<contract::PerfViewGet> {
    Ok(state.perf().view(&args, Instant::now()))
}

#[tauri::command]
async fn perf_snapshot(
    state: State<'_, SimTools>,
    args: Args<contract::PerfSnapshot>,
) -> Out<contract::PerfSnapshot> {
    Ok(state.perf().snapshot(&args))
}

#[tauri::command]
async fn perf_set_paused(
    state: State<'_, SimTools>,
    args: Args<contract::PerfSetPaused>,
) -> Out<contract::PerfSetPaused> {
    state.perf().set_paused(args);
    Ok(())
}

#[tauri::command]
async fn perf_reset(state: State<'_, SimTools>) -> Out<contract::PerfReset> {
    state.perf().reset();
    Ok(())
}

#[tauri::command]
async fn projector_status(state: State<'_, SimTools>) -> Out<contract::ProjectorStatusGet> {
    Ok(state.projector.status())
}

#[tauri::command]
async fn projector_settings_get(state: State<'_, SimTools>) -> Out<contract::ProjectorSettingsGet> {
    Ok(state.projector.settings())
}

#[tauri::command]
async fn projector_settings_default() -> Out<contract::ProjectorSettingsDefault> {
    Ok(infinity_projector::settings::defaults())
}

#[tauri::command]
async fn projector_settings_set(
    state: State<'_, SimTools>,
    args: Args<contract::ProjectorSettingsSet>,
) -> Out<contract::ProjectorSettingsSet> {
    let engine = state.projector.clone();
    tauri::async_runtime::spawn_blocking(move || engine.set_settings(args.settings, args.persist))
        .await
        .map_err(join_error)?
        .map_err(IpcError::from)
}

#[tauri::command]
async fn projector_playlist_get(state: State<'_, SimTools>) -> Out<contract::ProjectorPlaylistGet> {
    Ok(state.projector.playlist())
}

#[tauri::command]
async fn projector_playlist_set(
    state: State<'_, SimTools>,
    args: Args<contract::ProjectorPlaylistSet>,
) -> Out<contract::ProjectorPlaylistSet> {
    let engine = state.projector.clone();
    tauri::async_runtime::spawn_blocking(move || engine.set_playlist(args))
        .await
        .map_err(join_error)?
        .map_err(IpcError::from)
}

/// The video types Media Foundation plays out of the box.
const VIDEO_EXTENSIONS: &[&str] = &["mp4", "m4v", "mov", "mkv", "wmv", "avi", "webm"];

#[tauri::command]
async fn projector_playlist_add(
    app: AppHandle,
    state: State<'_, SimTools>,
) -> Out<contract::ProjectorPlaylistAdd> {
    use tauri_plugin_dialog::DialogExt;
    let engine = state.projector.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let picked = app
            .dialog()
            .file()
            .set_title("Add videos to the projector")
            .add_filter("Video", VIDEO_EXTENSIONS)
            .blocking_pick_files();
        let files: Vec<PathBuf> = picked
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.into_path().ok())
            .collect();
        if files.is_empty() {
            Ok(engine.playlist())
        } else {
            engine.add_files(files)
        }
    })
    .await
    .map_err(join_error)?
    .map_err(IpcError::from)
}

#[tauri::command]
async fn projector_select(
    state: State<'_, SimTools>,
    args: Args<contract::ProjectorSelect>,
) -> Out<contract::ProjectorSelect> {
    state.projector.select(args).map_err(IpcError::from)
}

#[tauri::command]
async fn projector_seek(
    state: State<'_, SimTools>,
    args: Args<contract::ProjectorSeek>,
) -> Out<contract::ProjectorSeek> {
    state.projector.seek(args);
    Ok(())
}

#[tauri::command]
async fn projector_preview(
    state: State<'_, SimTools>,
    args: Args<contract::ProjectorPreviewGet>,
) -> Out<contract::ProjectorPreviewGet> {
    let engine = state.projector.clone();
    tauri::async_runtime::spawn_blocking(move || engine.preview(args.after_seq))
        .await
        .map_err(join_error)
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
