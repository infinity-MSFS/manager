// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

//! The mirror SPAs. Each aircraft's EFB is its own build, and a tablet opens
//! one address for all of them, so the server picks.
//!
//! Only `index.html` is picked. Every other file is looked up in all the
//! bundles (their asset names carry a content hash), so a page loaded just
//! before the aircraft changed still gets the rest of its files.
//!
//! The bundles can be replaced while the server runs
//! ([`EfbServer::set_apps`](crate::EfbServer::set_apps)): an aircraft's
//! package carries its own, and an update to the package brings a new one.
//! Each is stamped when it is set, and an open page reloads once the stamp of
//! the EFB it was served no longer matches.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{Html, IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tower_http::services::ServeDir;
use tracing::warn;

use crate::server::Ctx;

/// One aircraft family's mirror EFB, as built by its repository.
#[derive(Debug, Clone)]
pub struct EfbApp {
    /// What [`EfbServer::set_aircraft`](crate::EfbServer::set_aircraft) names.
    pub id: String,
    /// Shown when the tablet has to choose.
    pub name: String,
    /// Holds its `index.html`.
    pub dir: PathBuf,
}

/// An [`EfbApp`] as it is served.
#[derive(Debug, Clone)]
pub(crate) struct Served {
    pub(crate) app: EfbApp,
    /// What its `index.html` held when it was set: the page names its hashed
    /// assets, so the stamp moves with any change to the build. Taken once and
    /// not per request, so a package that is half-way through an update does
    /// not send open pages reloading into it.
    pub(crate) build: String,
}

impl Served {
    pub(crate) fn new(app: EfbApp) -> Self {
        let build = stamp(&app.dir);
        Self { app, build }
    }
}

/// Short, and empty for a folder without an index: such an app serves
/// nothing, and an empty stamp never differs from itself.
fn stamp(dir: &Path) -> String {
    std::fs::read(dir.join("index.html"))
        .map(|index| hex::encode(&Sha256::digest(&index)[..8]))
        .unwrap_or_default()
}

/// Reloads the page once the aircraft in the sim has another EFB, or the same
/// EFB in another build. `null` marks the chooser, which any aircraft
/// replaces. Polled, so it works for a build that knows nothing about the
/// others, paired or not.
const FOLLOW_AIRCRAFT: &str = r#"<script>(function(){var served=__SERVED__,build=__BUILD__;setInterval(function(){fetch("/efb/app",{cache:"no-store"}).then(function(r){return r.json()}).then(function(a){if(a.id&&(a.id!==served||a.build!==build))location.reload()}).catch(function(){})},3000)})()</script>"#;

/// No aircraft yet and several EFBs to choose from. The links keep the query:
/// it can carry a pairing code.
const CHOOSER: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="UTF-8">
<meta name="viewport" content="width=device-width, initial-scale=1.0, viewport-fit=cover">
<title>Infinity EFB</title>
<style>
body{margin:0;min-height:100vh;display:flex;flex-direction:column;align-items:center;justify-content:center;background:#000;color:#f1f5f9;font-family:-apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,Helvetica,Arial,sans-serif;text-align:center}
h1{font-weight:300;margin:0 0 8px}
p{color:#94a3b8;margin:0 24px 32px}
a{display:block;min-width:220px;margin:6px;padding:16px 24px;border:1px solid #334155;border-radius:12px;color:inherit;text-decoration:none}
</style>
__FOLLOW__
</head>
<body>
<h1>Waiting for an aircraft</h1>
<p>Its EFB opens here once it is loaded in the simulator. You can also open one now.</p>
__LINKS__
<script>document.querySelectorAll("a").forEach(function(a){var q=new URLSearchParams(location.search);q.set("efb",a.dataset.efb);a.href="/?"+q})</script>
</body>
</html>"#;

#[derive(Deserialize)]
pub(crate) struct IndexParams {
    /// The chooser's pick. The aircraft in the sim overrides it.
    efb: Option<String>,
}

fn find<'a>(apps: &'a [Served], id: Option<&str>) -> Option<&'a Served> {
    let id = id?;
    apps.iter().find(|a| a.app.id == id)
}

/// `GET /efb/app`: the EFB of the aircraft in the sim and the stamp of its
/// build, `null` when none has been seen or there is no EFB for it.
pub(crate) async fn current(State(ctx): State<Ctx>) -> Response {
    let aircraft = ctx.shared.aircraft();
    let apps = ctx.shared.apps();
    let served = find(&apps, aircraft.as_deref());
    (
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(json!({
            "id": served.map(|a| a.app.id.as_str()),
            "build": served.map(|a| a.build.as_str()),
        })),
    )
        .into_response()
}

/// Everything no other route takes. Unknown paths get the index: the SPAs
/// route client-side.
pub(crate) async fn serve(
    State(ctx): State<Ctx>,
    Query(params): Query<IndexParams>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let apps = ctx.shared.apps();
    if apps.is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !matches!(method, Method::GET | Method::HEAD) {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    if !matches!(uri.path(), "/" | "/index.html")
        && let Some(file) = asset(&apps, &method, &uri, &headers).await
    {
        return file;
    }
    index(&ctx, &apps, params.efb.as_deref()).await
}

async fn asset(
    apps: &[Served],
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
) -> Option<Response> {
    for app in apps.iter().map(|a| &a.app) {
        let mut attempt = Request::new(Body::empty());
        *attempt.method_mut() = method.clone();
        *attempt.uri_mut() = uri.clone();
        *attempt.headers_mut() = headers.clone();
        let served = ServeDir::new(&app.dir)
            .append_index_html_on_directories(false)
            .try_call(attempt)
            .await;
        match served {
            Ok(r) if r.status() == StatusCode::NOT_FOUND => {}
            Ok(r) => return Some(r.map(Body::new)),
            Err(e) => warn!(app = app.id, error = %e, "efb-server: static file"),
        }
    }
    None
}

async fn index(ctx: &Ctx, apps: &[Served], picked: Option<&str>) -> Response {
    let aircraft = ctx.shared.aircraft();
    let served = find(apps, aircraft.as_deref())
        .or_else(|| find(apps, picked))
        .or(match apps {
            [only] => Some(only),
            _ => None,
        });
    let page = match served {
        Some(Served { app, build }) => {
            match tokio::fs::read_to_string(app.dir.join("index.html")).await {
                Ok(html) => {
                    html.replacen("</head>", &(follow(Some((&app.id, build))) + "</head>"), 1)
                }
                Err(e) => {
                    warn!(app = app.id, error = %e, "efb-server: index.html");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            }
        }
        None => chooser(apps),
    };
    // One address, several pages: a cached one would be another aircraft's.
    ([(header::CACHE_CONTROL, "no-store")], Html(page)).into_response()
}

/// `served`: the EFB the page is, and its stamp.
fn follow(served: Option<(&str, &str)>) -> String {
    FOLLOW_AIRCRAFT
        .replace("__SERVED__", &json!(served.map(|s| s.0)).to_string())
        .replace("__BUILD__", &json!(served.map(|s| s.1)).to_string())
}

fn chooser(apps: &[Served]) -> String {
    let links: String = apps
        .iter()
        .map(|a| &a.app)
        .map(|a| {
            format!(
                "<a data-efb=\"{id}\" href=\"/?efb={id}\">{name}</a>\n",
                id = a.id,
                name = a.name
            )
        })
        .collect();
    CHOOSER
        .replace("__FOLLOW__", &follow(None))
        .replace("__LINKS__", &links)
}
