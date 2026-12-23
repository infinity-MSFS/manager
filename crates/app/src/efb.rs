// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The EFB mirror server, as the app runs it: always on loopback for the
//! in-sim panel, on the network when the user shares it with tablets.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use infinity_bridge::BridgeManager;
use infinity_efb_server::charts::{
    ChartEntry, ChartImage, ChartProvider, ChartSource, EnrouteSet, SourceState, TileTheme, codes,
};
use infinity_efb_server::sources::{AviationWeather, FileBindStore, FileCtlStore, PublicTiles, navigraph_entries};
use infinity_efb_server::{
    DEFAULT_PORT, EfbApp, EfbConfig, EfbServer, FplProvider, PROTOCOL_VERSION, PairingSecret,
    ProviderError, Providers,
};
use infinity_installer::efb::{self as carried, Mirror};
use infinity_ipc::dto::Preferences;
use infinity_ipc::events::{EfbChanged, PreferencesChanged};
use infinity_ipc::{IpcError, IpcResult};
use infinity_persistence::{InstalledStore, PreferencesStore};
use infinity_simbrief::SimBriefClient;
use infinity_simbrief::wire::{self, Surface, WireError};
use serde_json::Value;
use tauri::Manager;
use tokio::sync::Mutex;

use crate::commands::navigraph::NavigraphState;
use crate::efb_enroute::{enroute_set, faa_chart, faa_night};
use crate::events::emit;

const PAIRING_KEY: &str = "efb-pairing-secret";

/// An aircraft family with a mirror EFB of its own.
struct Family {
    /// Its folder in a package that carries its EFB (`Data/EFB/<id>`), and
    /// under `resources/efb-static`, which `cargo xtask efb` fills.
    id: &'static str,
    name: &'static str,
    /// The bridge only its gauges dial, so a connection there says it is the
    /// aircraft in the sim. Not `t38_terrain`: the 10s dial that one too.
    namespace: &'static str,
}

const FAMILIES: [Family; 2] = [
    Family {
        id: "dc10",
        name: "DC-10 / MD-10 / KC-10",
        namespace: "dc10",
    },
    Family {
        id: "t38",
        name: "T-38 / F-5",
        namespace: "femboysonyourpcuwu",
    },
];

#[derive(Debug)]
pub(crate) struct Efb {
    pub(crate) server: EfbServer,
    /// Serialises restarts, and changes to the EFBs served.
    apply: Mutex<()>,
}

impl Efb {
    pub(crate) fn new() -> Self {
        Self {
            server: EfbServer::new(),
            apply: Mutex::new(()),
        }
    }
}

fn bind(lan: bool) -> SocketAddr {
    let ip = if lan {
        Ipv4Addr::UNSPECIFIED
    } else {
        Ipv4Addr::LOCALHOST
    };
    SocketAddr::from((ip, DEFAULT_PORT))
}

/// Starts the server, or rebinds it when sharing changed. Logs rather than
/// fails: a port in use must not stop the app.
pub(crate) async fn apply(app: &tauri::AppHandle, prefs: &Preferences) {
    if let Err(e) = try_apply(app, prefs).await {
        tracing::warn!(error = %e, "EFB server not started");
    }
    let efb = app.state::<Efb>();
    emit::<EfbChanged>(app, &efb.server.status().await);
}

async fn try_apply(app: &tauri::AppHandle, prefs: &Preferences) -> IpcResult<()> {
    let efb = app.state::<Efb>();
    let _guard = efb.apply.lock().await;
    let wanted = bind(prefs.efb_lan_share);
    if efb.server.bind_addr().await == Some(wanted) {
        return Ok(());
    }
    if efb.server.is_running().await {
        efb.server.stop().await?;
    }
    let mut config = EfbConfig::new(pairing_secret(app)?);
    config.bind = wanted;
    config.apps = apps(app).await;
    config.providers = providers(app)?;
    let addr = efb.server.start(config).await?;
    tracing::info!(%addr, "EFB server listening");
    Ok(())
}

/// The secret pairing tokens are signed with, created on first use. Kept
/// in the OS keyring under the app's identifier, so the official build
/// keeps v3's pairings.
fn pairing_secret(app: &tauri::AppHandle) -> IpcResult<PairingSecret> {
    let entry = keyring_entry(app)?;
    match entry.get_password() {
        Ok(hex) => Ok(PairingSecret::from_hex(&hex)?),
        Err(keyring::Error::NoEntry) => {
            let secret = PairingSecret::generate();
            entry
                .set_password(&secret.to_hex())
                .map_err(|e| IpcError::internal(format!("keyring write: {e}")))?;
            Ok(secret)
        }
        Err(e) => Err(IpcError::internal(format!("keyring read: {e}"))),
    }
}

/// Replaces the secret, so every paired tablet must pair again.
pub(crate) async fn forget_devices(app: &tauri::AppHandle) -> IpcResult<()> {
    let secret = PairingSecret::generate();
    keyring_entry(app)?
        .set_password(&secret.to_hex())
        .map_err(|e| IpcError::internal(format!("keyring write: {e}")))?;
    app.state::<Efb>().server.rotate_secret(secret).await;
    Ok(())
}

fn keyring_entry(app: &tauri::AppHandle) -> IpcResult<keyring::Entry> {
    keyring::Entry::new(&app.config().identifier, PAIRING_KEY)
        .map_err(|e| IpcError::internal(format!("keyring: {e}")))
}

/// Where the user drops their own PDFs for the EFB.
pub(crate) fn user_docs_dir(app_data: &Path) -> PathBuf {
    app_data.join("efb-docs").join("user")
}

/// The mirror EFB to serve for each family: the one its installed package
/// carries, which is the build of the EFB in its cockpit, and failing that
/// the one this build was bundled with ([`infinity_installer::efb`]).
async fn apps(app: &tauri::AppHandle) -> Vec<EfbApp> {
    let bundled = app
        .path()
        .resolve("resources/efb-static", tauri::path::BaseDirectory::Resource)
        .ok();
    let installed = carried_by_installed(app).await;
    FAMILIES
        .iter()
        .filter_map(|f| {
            for (other, _) in &installed {
                if other.id == f.id && other.proto != PROTOCOL_VERSION {
                    tracing::warn!(
                        app = f.id,
                        dir = %other.dir.display(),
                        speaks = other.proto,
                        manager = PROTOCOL_VERSION,
                        "the package's mirror EFB speaks another protocol; not served"
                    );
                }
            }
            let dir = match carried::newest(&installed, f.id, PROTOCOL_VERSION) {
                Some(mirror) => {
                    tracing::info!(app = f.id, "mirror EFB: the installed package's");
                    mirror.dir.clone()
                }
                None => {
                    let dir = bundled.as_ref()?.join(f.id);
                    if !dir.join("index.html").is_file() {
                        tracing::warn!(app = f.id, "no mirror EFB, installed or in this build");
                        return None;
                    }
                    tracing::info!(app = f.id, "mirror EFB: the one bundled with this build");
                    dir
                }
            };
            Some(EfbApp {
                id: f.id.into(),
                name: f.name.into(),
                dir,
            })
        })
        .collect()
}

/// The EFBs the installed packages carry, each with when its package was
/// installed. None when the registry cannot be read: the bundled ones serve.
async fn carried_by_installed(app: &tauri::AppHandle) -> Vec<(Mirror, Option<u64>)> {
    let Some(registry) = app.try_state::<Arc<InstalledStore>>() else {
        return Vec::new();
    };
    let installed = match registry.list().await {
        Ok(installed) => installed,
        Err(e) => {
            tracing::warn!(code = %e.code, "could not read installed products for their EFBs");
            return Vec::new();
        }
    };
    tauri::async_runtime::spawn_blocking(move || {
        let mut found = Vec::new();
        for package in &installed {
            match carried::mirrors(Path::new(&package.path)) {
                Ok(mirrors) => {
                    found.extend(mirrors.into_iter().map(|m| (m, package.installed_at)));
                }
                Err(e) => {
                    tracing::warn!(product = package.product_id, error = %e, "could not read the package's mirror EFB");
                }
            }
        }
        found
    })
    .await
    .unwrap_or_default()
}

/// Looks again at which EFBs to serve: after each job (an install, an update,
/// a repair), a rescan and an uninstall, any of which can bring a package's
/// EFB, change it or take it away. Tablets showing one that changed reload.
pub(crate) fn refresh(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let efb = app.state::<Efb>();
        let _guard = efb.apply.lock().await;
        let apps = apps(&app).await;
        efb.server.set_apps(apps);
    });
}

/// Keeps the EFB server on the aircraft in the sim: the family whose bridge
/// connected last. A disconnect changes nothing, so a tablet keeps its EFB
/// through a reload or after the sim closes.
pub(crate) fn follow_aircraft(app: &tauri::AppHandle) {
    use tokio::sync::broadcast::error::RecvError;

    let bridges = app.state::<BridgeManager>().inner().clone();
    let mut changes = bridges.subscribe_status();
    let app = app.clone();
    let seen = move |namespace: &str| {
        if let Some(f) = FAMILIES.iter().find(|f| f.namespace == namespace) {
            tracing::info!(app = f.id, "EFB: aircraft in the sim");
            app.state::<Efb>().server.set_aircraft(f.id);
        }
    };
    tauri::async_runtime::spawn(async move {
        loop {
            match changes.recv().await {
                Ok(change) if change.connected => seen(&change.namespace),
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => {
                    for b in bridges.statuses().await.iter().filter(|b| b.connected) {
                        seen(&b.namespace);
                    }
                }
                Err(RecvError::Closed) => return,
            }
        }
    });
}

fn providers(app: &tauri::AppHandle) -> IpcResult<Providers> {
    let http = reqwest::Client::builder()
        .user_agent(concat!("infinity-manager/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| IpcError::internal(format!("http client: {e}")))?;
    let app_data = app
        .path()
        .app_data_dir()
        .map_err(|e| IpcError::internal(format!("app data dir: {e}")))?;
    let cache = app
        .path()
        .app_cache_dir()
        .map_err(|e| IpcError::internal(format!("cache dir: {e}")))?;
    let pdfium = app
        .path()
        .resolve("resources", tauri::path::BaseDirectory::Resource)
        .ok();
    let content = app
        .state::<crate::state::AppState>()
        .providers
        .content
        .clone();
    // The Web tab's engine never runs on the user's own browser profile;
    // its profiles live here. Pushes go to every client, which filter on
    // their session id.
    let state = app.state::<Efb>().server.state();
    let browser = crate::efb_browser::EfbBrowser::new(
        Arc::new(move |name, data| state.forward_cmd(name, data, None)),
        app_data.join("efb-browser"),
    );
    Ok(Providers {
        browser: Some(Arc::new(browser)),
        docs: Some(Arc::new(crate::efb_docs::Docs::new(
            content,
            cache.join("efb-docs"),
            user_docs_dir(&app_data),
            pdfium,
        ))),
        fpl: Some(Arc::new(SimBriefPlans(app.clone()))),
        charts: vec![Arc::new(NavigraphCharts(app.clone()))],
        presence: Some(
            app.state::<Arc<crate::efb_presence::ChartsPresence>>()
                .inner()
                .clone(),
        ),
        wx: Some(Arc::new(AviationWeather::new(http.clone()))),
        tiles: Some(Arc::new(PublicTiles::new(http))),
        ctl: Some(Arc::new(FileCtlStore::in_app_data(Path::new(&app_data)))),
        binds: Some(Arc::new(FileBindStore::in_app_data(Path::new(&app_data)))),
    })
}

/// The EFB's flight-plan tab, backed by SimBrief and the saved pilot ID.
struct SimBriefPlans(tauri::AppHandle);

impl SimBriefPlans {
    async fn pilot_id(&self) -> Option<String> {
        let prefs = self.0.state::<PreferencesStore>();
        prefs.load().await.ok().and_then(|p| p.simbrief_pilot_id)
    }
}

fn provider_error(e: WireError) -> ProviderError {
    ProviderError::new(e.code, e.message)
}

#[async_trait]
impl FplProvider for SimBriefPlans {
    async fn status(&self) -> Value {
        wire::efb_status(self.pilot_id().await.as_deref())
    }

    async fn fetch(&self) -> Result<Value, ProviderError> {
        let client = self.0.state::<SimBriefClient>();
        let plan = wire::fetch_plan(&client, self.pilot_id().await.as_deref())
            .await
            .map_err(|e| provider_error(WireError::from_error(&e, Surface::Efb)))?;
        serde_json::to_value(plan).map_err(|e| ProviderError::new("internal", e.to_string()))
    }

    async fn set_pilot_id(&self, pilot_id: Option<String>) -> Result<(), ProviderError> {
        let pilot_id = wire::normalize_pilot_id(pilot_id)
            .map_err(|e| provider_error(WireError::from_error(&e, Surface::Efb)))?;
        let store = self.0.state::<PreferencesStore>();
        let saved = async {
            let mut prefs = store.load().await?;
            prefs.simbrief_pilot_id = pilot_id;
            store.save(&prefs).await?;
            Ok::<_, IpcError>(prefs)
        }
        .await
        .map_err(|e| ProviderError::new("internal", e.message))?;
        emit::<PreferencesChanged>(&self.0, &saved);
        Ok(())
    }
}

/// The EFB's Navigraph charts, from the account linked in the manager. Served
/// only through the server's sim-session lease; nothing here may bypass it.
struct NavigraphCharts(tauri::AppHandle);

/// What the EFB credits under every Navigraph chart.
const NAVIGRAPH_ATTRIBUTION: &str = "Charts \u{a9} Navigraph. Not for real-world navigation.";

/// What the EFB says when the link has airport charts and no enroute ones.
const NAVIGRAPH_RELINK_FOR_ENROUTE: &str = "Enroute charts need a new Navigraph link. Link the \
     account again in Infinity Manager, under Settings > Integrations.";

fn nav_error(e: infinity_navigraph::NavigraphError) -> ProviderError {
    use infinity_navigraph::NavigraphError as E;
    let code = match &e {
        E::Api { status: 429, .. } => codes::RATE_LIMITED,
        E::Api { status: 404, .. } => codes::UNKNOWN_IMAGE,
        E::Api { status, .. } if *status >= 500 => codes::NETWORK,
        // Timeouts and refused connections: the hub retries these once.
        E::Network(_) => codes::NETWORK,
        other => other.reason(),
    };
    ProviderError::new(code, e.to_string())
}

impl NavigraphCharts {
    fn account(&self) -> Result<&infinity_navigraph::Navigraph, ProviderError> {
        self.0
            .state::<NavigraphState>()
            .inner()
            .account()
            .map_err(|e| ProviderError::new(e.code.to_string(), e.message))
    }
}

#[async_trait]
impl ChartProvider for NavigraphCharts {
    fn source(&self) -> ChartSource {
        ChartSource {
            id: "navigraph".into(),
            name: "Navigraph".into(),
            attribution: NAVIGRAPH_ATTRIBUTION.into(),
        }
    }

    async fn status(&self) -> SourceState {
        use infinity_navigraph::NavigraphError as E;
        let Ok(account) = self.account() else {
            return SourceState::Unavailable {
                message: "This build cannot link a Navigraph account.".into(),
            };
        };
        let s = account.status().await;
        if let Some(message) = s.vault_error {
            return SourceState::Unavailable { message };
        }
        if s.relink_required {
            return SourceState::RelinkRequired;
        }
        if !s.linked {
            return SourceState::NotLinked;
        }
        match account.bearer().await {
            Ok(bearer) => match infinity_navigraph::token_subscriptions(&bearer) {
                Some(subs) if !subs.iter().any(|s| s == "charts") => SourceState::NoSubscription,
                _ => SourceState::Ready,
            },
            Err(E::RelinkRequired) => SourceState::RelinkRequired,
            Err(E::NotLinked) => SourceState::NotLinked,
            Err(e) => SourceState::Unavailable {
                message: e.to_string(),
            },
        }
    }

    async fn index(&self, icao: &str) -> Result<Vec<ChartEntry>, ProviderError> {
        let raw = self
            .account()?
            .charts_index(icao)
            .await
            .map_err(nav_error)?;
        Ok(navigraph_entries(&raw))
    }

    async fn image(&self, icao: &str, key: &str) -> Result<ChartImage, ProviderError> {
        let bytes = self
            .account()?
            .chart_bytes(icao, key)
            .await
            .map_err(nav_error)?;
        Ok(ChartImage {
            content_type: sniff_image(&bytes),
            bytes,
        })
    }

    fn enroute(&self) -> Option<EnrouteSet> {
        Some(enroute_set())
    }

    async fn enroute_status(&self) -> SourceState {
        let state = self.status().await;
        if state != SourceState::Ready {
            return state;
        }
        match self.account() {
            Ok(account) => match account.has_tile_access().await {
                Ok(true) => SourceState::Ready,
                Ok(false) => SourceState::Unavailable {
                    message: NAVIGRAPH_RELINK_FOR_ENROUTE.into(),
                },
                Err(e) => SourceState::Unavailable {
                    message: e.to_string(),
                },
            },
            Err(e) => SourceState::Unavailable { message: e.message },
        }
    }

    async fn tile(
        &self,
        layer: &str,
        theme: TileTheme,
        z: u8,
        x: u32,
        y: u32,
    ) -> Result<ChartImage, ProviderError> {
        let account = self.account()?;
        let bytes = match faa_chart(layer) {
            // The FAA prints one chart; its night tile is recoloured here.
            Some(chart) => {
                let day = account
                    .faa_tile_bytes(chart, z, x, y)
                    .await
                    .map_err(nav_error)?;
                match theme {
                    TileTheme::Day => day,
                    TileTheme::Night => tokio::task::spawn_blocking(move || faa_night(chart, day))
                        .await
                        .map_err(|e| ProviderError::new("internal", e.to_string()))?,
                }
            }
            None => account
                .tile_bytes(&format!("{layer}.{}", theme.as_str()), z, x, y)
                .await
                .map_err(nav_error)?,
        };
        Ok(ChartImage {
            content_type: sniff_image(&bytes),
            bytes,
        })
    }
}

/// Navigraph serves PNG; sniffed rather than assumed so a format change
/// cannot hand the panel a body labelled wrongly.
fn sniff_image(bytes: &[u8]) -> &'static str {
    match bytes {
        [0xFF, 0xD8, 0xFF, ..] => "image/jpeg",
        _ => "image/png",
    }
}

/// Relays server changes (start, stop, a tablet joining) to the UI.
pub(crate) fn forward_changes(app: &tauri::AppHandle) {
    let mut changes = app.state::<Efb>().server.subscribe_changes();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        while changes.changed().await.is_ok() {
            let status = app.state::<Efb>().server.status().await;
            emit::<EfbChanged>(&app, &status);
        }
    });
}
