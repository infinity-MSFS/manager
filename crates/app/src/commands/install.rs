// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

use std::sync::Arc;

use infinity_installer::{
    ArchiveSource, DepotSource, Installer, Interrupted, KEEP_INTERRUPTED_FOR, PackUrls, Plan,
    Shared, Source, Wanted,
};
use infinity_ipc::catalog::{ArchiveFormat, Livery, PresignArtifact, Product};
use infinity_ipc::commands as cmd;
use infinity_ipc::dto::{Channel, InstallRequest, ProductRef, livery_job_id, parse_livery_job_id};
use infinity_ipc::events::InstalledChanged;
use infinity_ipc::{IpcError, IpcErrorCode, IpcResult};
use infinity_persistence::{InstalledStore, PreferencesStore};
use infinity_providers::ContentProvider;
use tauri::{Manager, State};

use super::{Args, Out};
use crate::events::emit;
use crate::paths;
use crate::state::AppState;

#[tauri::command]
pub(crate) async fn installed_list(
    registry: State<'_, Arc<InstalledStore>>,
) -> Out<cmd::InstalledList> {
    registry.list().await
}

#[tauri::command]
pub(crate) async fn installed_rescan(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    prefs: State<'_, PreferencesStore>,
    registry: State<'_, Arc<InstalledStore>>,
    args: Args<cmd::InstalledRescan>,
) -> Out<cmd::InstalledRescan> {
    let channel = args;
    let prefs = prefs.load().await?;
    let locator = paths::locate(&prefs).await?;
    let dir = paths::require_install_dir(&prefs, &locator)?;
    let catalog = state.fetch_catalog(channel).await?;
    let wanted: Vec<Wanted> = catalog
        .products
        .iter()
        .filter_map(|p| {
            Some(Wanted {
                product_id: p.id.clone(),
                package_dir_name: p.package.package_dir_name()?.to_owned(),
            })
        })
        .collect();
    let known = registry.list().await?;
    let found = tauri::async_runtime::spawn_blocking(move || {
        infinity_installer::rescan(known, &dir, &wanted, infinity_installer::unix_now())
    })
    .await
    .map_err(|e| IpcError::internal(format!("rescan: {e}")))?;
    registry.replace_all(found.clone()).await?;
    crate::efb::refresh(&app);
    emit::<InstalledChanged>(&app, &found);
    Ok(found)
}

#[tauri::command]
pub(crate) async fn installed_uninstall(
    app: tauri::AppHandle,
    installer: State<'_, Installer>,
    registry: State<'_, Arc<InstalledStore>>,
    args: Args<cmd::InstalledUninstall>,
) -> Out<cmd::InstalledUninstall> {
    let package = registry.get(&args).await?.ok_or_else(|| {
        IpcError::new(
            IpcErrorCode::ProductUnknown,
            format!("{args} is not installed"),
        )
    })?;
    let scripts = crate::gsx::before_uninstall(&package).await;
    installer.uninstall(&package).await?;
    crate::gsx::after_uninstall(&app, scripts).await;
    crate::efb::refresh(&app);
    emit::<InstalledChanged>(&app, &registry.list().await?);
    Ok(())
}

#[tauri::command]
pub(crate) async fn installed_size(
    registry: State<'_, Arc<InstalledStore>>,
    args: Args<cmd::InstalledSize>,
) -> Out<cmd::InstalledSize> {
    let Some(package) = registry.get(&args).await? else {
        return Ok(None);
    };
    tauri::async_runtime::spawn_blocking(move || infinity_installer::package_size(&package))
        .await
        .map_err(|e| IpcError::internal(format!("size: {e}")))
}

#[tauri::command]
pub(crate) async fn install_start(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    prefs: State<'_, PreferencesStore>,
    installer: State<'_, Installer>,
    args: Args<cmd::InstallStart>,
) -> Out<cmd::InstallStart> {
    let plan = request_plan_rechecked(&app, &state, &prefs, &args).await?;
    installer.start(plan)
}

/// Checks an installed product file by file and repairs it.
#[tauri::command]
pub(crate) async fn install_verify(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    prefs: State<'_, PreferencesStore>,
    installer: State<'_, Installer>,
    args: Args<cmd::InstallVerify>,
) -> Out<cmd::InstallVerify> {
    let plan = request_plan_rechecked(&app, &state, &prefs, &args).await?;
    installer.verify(plan)
}

/// A download refused as not owned may be a purchase or role newer than
/// the session's token: renew it once and ask again before failing.
async fn request_plan_rechecked(
    app: &tauri::AppHandle,
    state: &AppState,
    prefs: &PreferencesStore,
    args: &InstallRequest,
) -> IpcResult<Plan> {
    match request_plan(state, prefs, args).await {
        Err(e) if e.code == IpcErrorCode::NotOwned => {
            match crate::recheck::if_due(app, crate::recheck::ON_DEMAND).await {
                Some(Ok(_)) => {
                    tracing::info!(product = args.product_id, "not owned: retrying with a renewed token");
                    request_plan(state, prefs, args).await
                }
                Some(Err(renew)) => {
                    tracing::warn!(code = %renew.code, "entitlement recheck failed");
                    Err(e)
                }
                None => Err(e),
            }
        }
        result => result,
    }
}

async fn request_plan(
    state: &AppState,
    prefs: &PreferencesStore,
    args: &InstallRequest,
) -> IpcResult<Plan> {
    if let Some((aircraft, livery)) = parse_livery_job_id(&args.product_id) {
        return livery_plan(state, prefs, aircraft, livery, args.channel).await;
    }
    // Fresh, so an update installs the version the user was just shown.
    state.fetch_catalog(args.channel).await?;
    let product = state
        .product(&ProductRef {
            product_id: args.product_id.clone(),
            channel: args.channel,
        })
        .await?;
    plan(state, prefs, product, args.channel).await
}

/// A livery installs like a product, from the presigned URLs in the
/// aircraft's livery catalog, into the livery folder if one is chosen: as
/// a folder of its own, or into the aircraft's shared livery folder when
/// the catalog names one.
async fn livery_plan(
    state: &AppState,
    prefs: &PreferencesStore,
    aircraft: &str,
    livery_id: &str,
    channel: Channel,
) -> IpcResult<Plan> {
    let catalog = state.providers.content.liveries(aircraft).await?;
    let shared_folder = catalog.shared_folder;
    let livery = catalog
        .liveries
        .into_iter()
        .find(|l| l.id == livery_id)
        .ok_or_else(|| {
            IpcError::new(
                IpcErrorCode::ProductUnknown,
                format!("{aircraft} has no livery {livery_id}"),
            )
        })?;
    let source = livery_source(&state.providers.content, aircraft, &livery)?;
    if let Some(folder) = &shared_folder
        && !matches!(source, Source::Depot(_))
    {
        return Err(IpcError::unsupported(format!(
            "{} goes into the shared folder {}, and this manager cannot read its chunked release; update the manager, or ask the developer to upload its package folder again",
            livery.name, folder.package_dir_name
        )));
    }
    let prefs = prefs.load().await?;
    let install_dir = match prefs
        .livery_install_dir
        .as_deref()
        .filter(|p| !p.trim().is_empty())
    {
        Some(dir) => {
            let dir = std::path::PathBuf::from(dir);
            if !dir.is_dir() {
                return Err(IpcError::new(
                    IpcErrorCode::PackageDirNotFound,
                    format!("the livery folder {} does not exist", dir.display()),
                ));
            }
            dir
        }
        None => {
            let locator = paths::locate(&prefs).await?;
            paths::require_install_dir(&prefs, &locator)?
        }
    };
    let (package_dir_name, shared) = match shared_folder {
        Some(folder) => (
            folder.package_dir_name,
            Some(Shared {
                title: folder.title,
            }),
        ),
        None => (livery.package_dir_name, None),
    };
    Ok(Plan {
        product_id: livery_job_id(aircraft, &livery.id),
        name: livery.name,
        version: livery.version,
        channel,
        package_dir_name,
        install_dir,
        source,
        shared,
    })
}

/// The livery's chunked release when this build can read it, else its zip.
fn livery_source(
    content: &Arc<dyn ContentProvider>,
    aircraft: &str,
    livery: &Livery,
) -> IpcResult<Source> {
    let parse = |url: &str| {
        url::Url::parse(url)
            .map_err(|e| IpcError::new(IpcErrorCode::PresignFailed, format!("livery url: {e}")))
    };
    if let Some(depot) = &livery.depot
        && let Some(manifest_hash) =
            readable_manifest(&livery.id, depot.schema, &depot.manifest_hash)
    {
        return Ok(Source::Depot(DepotSource {
            depot_id: infinity_depot::keys::livery_depot(aircraft),
            manifest_url: parse(&depot.manifest_url)?,
            manifest_hash,
            packs: Arc::new(LiveryPacks {
                content: content.clone(),
                aircraft: aircraft.to_owned(),
            }),
        }));
    }
    Ok(Source::Archive(ArchiveSource {
        url: parse(&livery.archive_url)?,
        key: livery.archive_key.clone(),
        // The livery catalog has no format field; liveries are zips. A
        // file that is not one fails clearly at extraction.
        format: ArchiveFormat::Zip,
        manifest_url: None,
    }))
}

#[tauri::command]
pub(crate) async fn install_pause(
    installer: State<'_, Installer>,
    args: Args<cmd::InstallPause>,
) -> Out<cmd::InstallPause> {
    installer.pause(&args)
}

#[tauri::command]
pub(crate) async fn install_cancel(
    installer: State<'_, Installer>,
    args: Args<cmd::InstallCancel>,
) -> Out<cmd::InstallCancel> {
    installer.cancel(&args).await
}

#[tauri::command]
pub(crate) async fn jobs_list(installer: State<'_, Installer>) -> Out<cmd::JobsList> {
    Ok(installer.jobs())
}

/// Everything about the install decided up front, so a job never starts
/// for something it cannot finish.
async fn plan(
    state: &AppState,
    prefs: &PreferencesStore,
    product: Product,
    channel: Channel,
) -> IpcResult<Plan> {
    if product.coming_soon {
        return Err(IpcError::new(
            IpcErrorCode::ProductUnknown,
            format!("{} is not released yet", product.name),
        ));
    }
    let package_dir_name = product
        .package
        .package_dir_name()
        .ok_or_else(|| {
            IpcError::unsupported(format!(
                "{} cannot be installed by this version",
                product.name
            ))
        })?
        .to_owned();
    let prefs = prefs.load().await?;
    let locator = paths::locate(&prefs).await?;
    let install_dir = paths::require_install_dir(&prefs, &locator)?;

    let content = &state.providers.content;
    let source = match depot_release(&product) {
        Some(manifest_hash) => {
            let manifest_url = content
                .resolve_download(&product, channel, PresignArtifact::DepotManifest)
                .await?
                .url;
            Source::Depot(DepotSource {
                depot_id: product.id.clone(),
                manifest_url,
                manifest_hash,
                packs: Arc::new(ProviderPacks {
                    content: content.clone(),
                    product: product.clone(),
                    channel,
                }),
            })
        }
        None => Source::Archive(archive_source(content.as_ref(), &product, channel).await?),
    };
    Ok(Plan {
        product_id: product.id,
        name: product.name,
        version: product.version,
        channel,
        package_dir_name,
        install_dir,
        source,
        shared: None,
    })
}

/// The depot manifest hash, when the product has a chunked release this
/// build can read. Otherwise the archive is used.
fn depot_release(product: &Product) -> Option<infinity_depot::Hash> {
    let depot = product.package.depot()?;
    readable_manifest(&product.id, depot.schema, &depot.manifest_hash)
}

/// The hash to check a depot manifest against, or `None` when this build
/// cannot read it. `id` is for the log.
fn readable_manifest(id: &str, schema: u32, manifest_hash: &str) -> Option<infinity_depot::Hash> {
    if schema > infinity_depot::manifest::SCHEMA_VERSION {
        tracing::info!(
            id,
            schema,
            "depot release too new for this build; using the archive"
        );
        return None;
    }
    let hash = infinity_depot::Hash::from_hex(manifest_hash);
    if hash.is_none() {
        tracing::warn!(
            id,
            "depot release has a malformed manifest hash; using the archive"
        );
    }
    hash
}

async fn archive_source(
    content: &dyn ContentProvider,
    product: &Product,
    channel: Channel,
) -> IpcResult<ArchiveSource> {
    let archive = product.package.archive().clone();
    if archive.format == ArchiveFormat::Unknown {
        return Err(IpcError::unsupported(format!(
            "{} uses an archive format this version cannot install; update the manager",
            product.name
        )));
    }
    let url = content
        .resolve_download(product, channel, PresignArtifact::Archive)
        .await?
        .url;
    // A declared manifest is required: installing unchecked because it
    // could not be fetched would defeat the point of shipping one.
    let manifest_url = match product.package.manifest_key() {
        Some(_) => Some(
            content
                .resolve_download(product, channel, PresignArtifact::Manifest)
                .await?
                .url,
        ),
        None => None,
    };
    Ok(ArchiveSource {
        url,
        key: archive.key,
        format: archive.format,
        manifest_url,
    })
}

/// Pack URLs from the content provider: presigned by the Worker in the
/// official build, under the public artifact base otherwise.
#[derive(Debug)]
struct ProviderPacks {
    content: Arc<dyn ContentProvider>,
    product: Product,
    channel: Channel,
}

#[async_trait::async_trait]
impl PackUrls for ProviderPacks {
    async fn resolve(&self, keys: &[String]) -> IpcResult<Vec<url::Url>> {
        Ok(self
            .content
            .resolve_depot_packs(&self.product, self.channel, keys)
            .await?
            .into_iter()
            .map(|d| d.url)
            .collect())
    }
}

/// Pack URLs of the depot an aircraft's liveries share.
#[derive(Debug)]
struct LiveryPacks {
    content: Arc<dyn ContentProvider>,
    aircraft: String,
}

#[async_trait::async_trait]
impl PackUrls for LiveryPacks {
    async fn resolve(&self, keys: &[String]) -> IpcResult<Vec<url::Url>> {
        Ok(self
            .content
            .resolve_livery_packs(&self.aircraft, keys)
            .await?
            .into_iter()
            .map(|d| d.url)
            .collect())
    }
}

/// Lists downloads a previous run left unfinished as paused jobs. The
/// installer broadcasts each one, so the UI hears of it as a job change,
/// and `jobs_list` includes it for a UI that loads later.
///
/// A download of a version its product has moved on from is deleted.
/// When the catalog cannot be reached the download is kept: resuming
/// plans afresh, and a version change then starts the download over.
pub(crate) fn restore_interrupted(app: &tauri::AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let installer = app.state::<Installer>().inner().clone();
        let dirs = staging_candidates(&app).await;
        let found = installer.find_interrupted(dirs, KEEP_INTERRUPTED_FOR).await;
        let state = app.state::<AppState>();
        for found in found {
            match latest_version(&state, &found).await {
                Ok(Some(latest)) if latest != found.version() => installer.discard(found).await,
                Ok(_) => {
                    installer.restore(found);
                }
                Err(e) => {
                    tracing::debug!(product = found.product_id(), error = %e, "could not check an interrupted download's version");
                    installer.restore(found);
                }
            }
        }
    });
}

/// Every folder an install may have gone into: the install folder, each
/// sim's Community folder and the livery folder.
async fn staging_candidates(app: &tauri::AppHandle) -> Vec<std::path::PathBuf> {
    let prefs = match app.state::<PreferencesStore>().load().await {
        Ok(prefs) => prefs,
        Err(e) => {
            tracing::warn!(error = %e, "preferences unreadable; not looking for interrupted downloads");
            return Vec::new();
        }
    };
    let mut dirs: Vec<std::path::PathBuf> = prefs
        .livery_install_dir
        .iter()
        .chain(prefs.install_dir.iter())
        .filter(|p| !p.trim().is_empty())
        .map(std::path::PathBuf::from)
        .collect();
    match paths::locate(&prefs).await {
        Ok(locator) => {
            dirs.extend(
                locator
                    .installs()
                    .iter()
                    .filter_map(|i| i.community.clone()),
            );
        }
        Err(e) => tracing::debug!(error = %e, "sim discovery for interrupted downloads"),
    }
    dirs.retain(|d| d.is_absolute());
    dirs
}

/// The version an install of the found product would get now, if it is
/// still offered.
async fn latest_version(state: &AppState, found: &Interrupted) -> IpcResult<Option<String>> {
    if let Some((aircraft, livery)) = parse_livery_job_id(found.product_id()) {
        let catalog = state.providers.content.liveries(aircraft).await?;
        return Ok(catalog
            .liveries
            .into_iter()
            .find(|l| l.id == livery)
            .map(|l| l.version));
    }
    let catalog = state.catalog(found.channel()).await?;
    Ok(catalog
        .products
        .iter()
        .find(|p| p.id == found.product_id())
        .map(|p| p.version.clone()))
}

#[cfg(test)]
mod tests {
    use infinity_ipc::catalog::Catalog;
    use infinity_providers::DownloadUrl;

    use super::*;

    #[derive(Debug)]
    struct Content;

    #[async_trait::async_trait]
    impl ContentProvider for Content {
        async fn catalog(&self, _: Channel) -> IpcResult<Catalog> {
            Err(IpcError::unsupported("not here"))
        }

        async fn resolve_download(
            &self,
            _: &Product,
            _: Channel,
            _: PresignArtifact,
        ) -> IpcResult<DownloadUrl> {
            Err(IpcError::unsupported("not here"))
        }
    }

    fn source(depot: serde_json::Value) -> Source {
        let mut livery = serde_json::json!({
            "id": "beale", "name": "Beale", "creator": "c", "version": "1.0.0",
            "description": "", "archiveUrl": "https://r2.test/beale.zip",
            "archiveKey": "liveries/t38/beale.zip", "previewUrl": "https://r2.test/a.png",
            "packageDirName": "beale"
        });
        if !depot.is_null() {
            livery["depot"] = depot;
        }
        let livery: Livery = serde_json::from_value(livery).unwrap();
        let content: Arc<dyn ContentProvider> = Arc::new(Content);
        livery_source(&content, "t38", &livery).unwrap()
    }

    #[test]
    fn a_livery_prefers_its_chunked_release() {
        let hash = "ab".repeat(32);
        let url = "https://r2.test/m.manifest.zst";
        let Source::Depot(depot) =
            source(serde_json::json!({ "manifestUrl": url, "manifestHash": hash }))
        else {
            panic!("expected the depot");
        };
        assert_eq!(depot.depot_id, "t38.liveries");
        assert_eq!(depot.manifest_url.as_str(), url);
        assert_eq!(depot.manifest_hash.to_hex(), hash);
    }

    #[test]
    fn a_livery_this_build_cannot_read_in_chunks_installs_from_its_zip() {
        let url = "https://r2.test/m.manifest.zst";
        for depot in [
            serde_json::Value::Null,
            serde_json::json!({ "manifestUrl": url, "manifestHash": "ab".repeat(32), "schema": 99 }),
            serde_json::json!({ "manifestUrl": url, "manifestHash": "short" }),
        ] {
            let Source::Archive(archive) = source(depot) else {
                panic!("expected the zip");
            };
            assert_eq!(archive.url.as_str(), "https://r2.test/beale.zip");
        }
    }
}
