// Copyright (c) 2026 Infinity Simulations LLC.
// SPDX-License-Identifier: MIT

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::*;
use crate::pairing::sign_pairing_token;
use crate::protocol::PROTOCOL_VERSION;
use crate::providers::{
    DocBox, DocHit, DocHits, DocLink, DocMeta, DocProvider, LinkTarget, MAX_VIEWPORT, MIN_VIEWPORT,
    OutlineEntry, ProviderError, TileSource, WxProvider,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{self, protocol::frame::coding::CloseCode};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Ws = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

fn test_secret() -> PairingSecret {
    PairingSecret::new(b"sufficiently-long-test-secret-bytes".to_vec()).unwrap()
}

fn config(loopback_bypass: bool, providers: Providers) -> EfbConfig {
    EfbConfig {
        bind: "127.0.0.1:0".parse().unwrap(),
        loopback_bypass,
        providers,
        ..EfbConfig::new(test_secret())
    }
}

async fn start_with(cfg: EfbConfig) -> (EfbServer, SocketAddr) {
    let srv = EfbServer::new();
    let bind = srv.start(cfg).await.unwrap();
    (srv, bind)
}

async fn start_server() -> (EfbServer, SocketAddr, String) {
    let (srv, bind) = start_with(config(false, Providers::default())).await;
    let token = sign_pairing_token(&test_secret(), "test", 2_000_000_000).unwrap();
    (srv, bind, token)
}

async fn open_ws(bind: SocketAddr, token: &str) -> Ws {
    let (ws, _) = connect_async(format!("ws://{bind}/ws?token={token}"))
        .await
        .unwrap();
    ws
}

async fn next_json(ws: &mut Ws) -> Value {
    loop {
        match tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("frame in time")
            .unwrap()
            .unwrap()
        {
            tungstenite::Message::Text(t) => return serde_json::from_str(&t).unwrap(),
            tungstenite::Message::Close(c) => panic!("closed: {c:?}"),
            _ => {}
        }
    }
}

async fn send_text(ws: &mut Ws, text: &str) {
    ws.send(tungstenite::Message::text(text)).await.unwrap();
}

async fn close_code_of(ws: &mut Ws) -> Option<CloseCode> {
    loop {
        match tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("close in time")
        {
            Some(Ok(tungstenite::Message::Close(c))) => return c.map(|c| c.code),
            Some(Ok(_)) => {}
            None | Some(Err(_)) => return None,
        }
    }
}

#[tokio::test]
async fn health_open() {
    let (_srv, bind, _) = start_server().await;
    let r = reqwest::get(format!("http://{bind}/health")).await.unwrap();
    assert!(r.status().is_success());
    assert_eq!(r.json::<Value>().await.unwrap(), json!({ "status": "ok" }));
}

#[tokio::test]
async fn ws_rejects_missing_or_bad_token() {
    let (_srv, bind, _) = start_server().await;
    assert!(connect_async(format!("ws://{bind}/ws")).await.is_err());
    assert!(
        connect_async(format!("ws://{bind}/ws?token=x|1|00"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn ws_sends_snapshot_on_connect() {
    let (srv, bind, token) = start_server().await;
    srv.state()
        .apply_sim_delta(serde_json::from_str(r#"{"ALT_FT":12345}"#).unwrap())
        .await;
    let mut ws = open_ws(bind, &token).await;
    let v = next_json(&mut ws).await;
    assert_eq!(v["t"], "snapshot");
    assert_eq!(v["proto"], PROTOCOL_VERSION);
    assert_eq!(v["sim"]["ALT_FT"], 12345);
    let clients = srv.connected_clients().await;
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].device, "test");
}

#[tokio::test]
async fn ui_writes_round_trip() {
    let (_srv, bind, token) = start_server().await;
    let mut a = open_ws(bind, &token).await;
    let mut b = open_ws(bind, &token).await;
    next_json(&mut a).await;
    next_json(&mut b).await;

    send_text(&mut a, r#"{"t":"ui","data":{"page":"home"}}"#).await;
    // Both, originator included: clients commit on the rebroadcast.
    for ws in [&mut a, &mut b] {
        let v = next_json(ws).await;
        assert_eq!(v["t"], "ui");
        assert_eq!(v["seq"], 1);
        assert_eq!(v["data"]["page"], "home");
    }
}

#[tokio::test]
async fn cmd_does_not_echo_to_originator() {
    let (_srv, bind, token) = start_server().await;
    let mut a = open_ws(bind, &token).await;
    let mut b = open_ws(bind, &token).await;
    next_json(&mut a).await;
    next_json(&mut b).await;

    send_text(&mut a, r#"{"t":"cmd","name":"refresh","data":null}"#).await;
    let v = next_json(&mut b).await;
    assert_eq!(v["t"], "cmd");
    assert_eq!(v["name"], "refresh");
    let r = tokio::time::timeout(Duration::from_millis(100), a.next()).await;
    assert!(r.is_err(), "originator should not receive its own cmd");
}

#[tokio::test]
async fn ping_pong_and_resync() {
    let (srv, bind, token) = start_server().await;
    let mut ws = open_ws(bind, &token).await;
    next_json(&mut ws).await;
    send_text(&mut ws, r#"{"t":"ping"}"#).await;
    assert_eq!(next_json(&mut ws).await["t"], "pong");

    srv.state()
        .apply_ui_delta(serde_json::from_str(r#"{"k":1}"#).unwrap(), None)
        .await;
    assert_eq!(next_json(&mut ws).await["t"], "ui");
    send_text(&mut ws, r#"{"t":"resync"}"#).await;
    let snap = next_json(&mut ws).await;
    assert_eq!(snap["t"], "snapshot");
    assert_eq!(snap["ui"]["k"], 1);
    assert_eq!(snap["ui_seq"], 1);
}

#[tokio::test]
async fn loopback_bypass_accepts_tokenless_localhost() {
    let (srv, bind) = start_with(config(true, Providers::default())).await;
    let (mut ws, _) = connect_async(format!("ws://{bind}/ws")).await.unwrap();
    assert_eq!(next_json(&mut ws).await["t"], "snapshot");
    let clients = srv.connected_clients().await;
    assert_eq!(clients.len(), 1);
    assert!(clients[0].loopback);
    assert_eq!(clients[0].device, "loopback");

    // A rejected token is never shown as the device name.
    let (mut ws, _) = connect_async(format!("ws://{bind}/ws?token=dev|1|abcd"))
        .await
        .unwrap();
    next_json(&mut ws).await;
    assert!(
        srv.connected_clients()
            .await
            .iter()
            .all(|c| c.device == "loopback")
    );
}

#[tokio::test]
async fn mint_token_round_trip() {
    let srv = EfbServer::new();
    srv.set_secret(test_secret()).await;
    let token = srv.mint_token("tablet-001", 86_400).await.unwrap();
    let parts: Vec<&str> = token.split('|').collect();
    assert_eq!(parts.len(), 3);
    assert_eq!(parts[0], "tablet-001");
}

#[tokio::test]
async fn mint_token_needs_a_secret() {
    let srv = EfbServer::new();
    assert!(matches!(
        srv.mint_token("tablet", 60).await,
        Err(EfbError::NoSecret)
    ));
}

#[tokio::test]
async fn pairing_code_redeems_once_for_a_working_token() {
    let (srv, bind, _) = start_server().await;
    let code = srv.mint_pairing_code("ipad", 3600).await.unwrap();
    let url = format!("http://{bind}/pair?code={}", code.to_lowercase());
    let r = reqwest::get(&url).await.unwrap();
    assert!(r.status().is_success());
    let token = r.json::<Value>().await.unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(reqwest::get(&url).await.unwrap().status(), 404);
    assert_eq!(
        reqwest::get(format!("http://{bind}/pair"))
            .await
            .unwrap()
            .status(),
        400
    );

    let mut ws = open_ws(bind, &token).await;
    next_json(&mut ws).await;
    assert_eq!(srv.connected_clients().await[0].device, "ipad");
}

#[tokio::test]
async fn rotating_the_secret_invalidates_old_tokens_on_a_running_server() {
    let (srv, bind, token) = start_server().await;
    let mut ws = open_ws(bind, &token).await;
    next_json(&mut ws).await;
    srv.rotate_secret(PairingSecret::generate()).await;
    assert!(
        connect_async(format!("ws://{bind}/ws?token={token}"))
            .await
            .is_err()
    );
    // Loopback sockets are left alone.
    send_text(&mut ws, r#"{"t":"ping"}"#).await;
    assert_eq!(next_json(&mut ws).await["t"], "pong");
    let fresh = srv.mint_token("tablet", 60).await.unwrap();
    let mut ws = open_ws(bind, &fresh).await;
    next_json(&mut ws).await;
}

#[tokio::test]
async fn disconnect_client_closes_with_forgotten() {
    let (srv, bind, token) = start_server().await;
    let mut ws = open_ws(bind, &token).await;
    next_json(&mut ws).await;
    let id = srv.connected_clients().await[0].client_id;
    assert!(srv.disconnect_client(id).await);
    assert_eq!(close_code_of(&mut ws).await, Some(CloseCode::from(4001)));
    assert!(!srv.disconnect_client(999).await);
}

#[tokio::test]
async fn idle_clients_are_closed() {
    let (_srv, bind) = start_with(EfbConfig {
        idle_timeout: Duration::from_millis(100),
        ..config(true, Providers::default())
    })
    .await;
    let (mut ws, _) = connect_async(format!("ws://{bind}/ws")).await.unwrap();
    next_json(&mut ws).await;
    assert_eq!(close_code_of(&mut ws).await, Some(CloseCode::from(4408)));
}

#[tokio::test]
async fn stop_closes_clients_and_frees_the_port() {
    let (srv, bind, token) = start_server().await;
    let changes = srv.subscribe_changes();
    let mut ws = open_ws(bind, &token).await;
    next_json(&mut ws).await;
    srv.stop().await.unwrap();
    assert_eq!(close_code_of(&mut ws).await, Some(CloseCode::Away));
    assert!(changes.has_changed().unwrap());
    assert!(!srv.is_running().await);
    assert!(matches!(srv.stop().await, Err(EfbError::NotRunning)));

    let again = srv
        .start(EfbConfig {
            bind,
            ..config(false, Providers::default())
        })
        .await
        .unwrap();
    assert_eq!(again, bind);
    assert!(matches!(
        srv.start(config(false, Providers::default())).await,
        Err(EfbError::AlreadyRunning)
    ));
}

struct FakeWx;

#[async_trait]
impl WxProvider for FakeWx {
    async fn fetch(&self, ids: Vec<String>) -> Result<Value, ProviderError> {
        if ids == ["FAIL"] {
            return Err(ProviderError::new("network", "down"));
        }
        Ok(json!(
            ids.iter()
                .map(|id| json!({ "icaoId": id }))
                .collect::<Vec<_>>()
        ))
    }
}

#[tokio::test]
async fn wx_fetch_publishes_wx_data_and_reports() {
    let providers = Providers {
        wx: Some(Arc::new(FakeWx)),
        ..Providers::default()
    };
    let (_srv, bind) = start_with(config(true, providers)).await;
    let (mut ws, _) = connect_async(format!("ws://{bind}/ws")).await.unwrap();
    next_json(&mut ws).await;

    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"wx.fetch","data":{"ids":[" kedw "]}}"#,
    )
    .await;
    let ui = next_json(&mut ws).await;
    assert_eq!(ui["t"], "ui");
    assert_eq!(ui["data"]["wxData"]["ids"], json!(["KEDW"]));
    assert_eq!(ui["data"]["wxData"]["stations"][0]["icaoId"], "KEDW");
    assert!(ui["data"]["wxData"]["fetched_at"].is_u64());
    let result = next_json(&mut ws).await;
    assert_eq!(result["name"], "wx.result");
    assert_eq!(result["data"], json!({ "ok": true, "error": null }));

    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"wx.fetch","data":{"ids":["FAIL"]}}"#,
    )
    .await;
    let result = next_json(&mut ws).await;
    assert_eq!(result["data"]["error"]["code"], "network");

    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"wx.fetch","data":{"ids":[]}}"#,
    )
    .await;
    let result = next_json(&mut ws).await;
    assert_eq!(result["data"]["error"]["code"], "no_stations");
}

struct FakeTiles;

#[async_trait]
impl TileSource for FakeTiles {
    async fn tile(&self, layer: &str, z: u8, x: u32, y: u32) -> Result<Vec<u8>, ProviderError> {
        Ok(format!("{layer}/{z}/{x}/{y}").into_bytes())
    }
}

#[tokio::test]
async fn image_routes_need_a_token_off_loopback_bypass() {
    let providers = Providers {
        tiles: Some(Arc::new(FakeTiles)),
        ..Providers::default()
    };
    let (_srv, bind) = start_with(config(false, providers)).await;
    let token = sign_pairing_token(&test_secret(), "t", 2_000_000_000).unwrap();
    let base = format!("http://{bind}/efb/nav/tile");

    let r = reqwest::get(format!("{base}/dark/3/1/2.png"))
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = reqwest::get(format!("{base}/dark/3/1/2.png?token={token}"))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "image/png");
    assert_eq!(r.bytes().await.unwrap().as_ref(), b"dark/3/1/2");

    for bad in ["nope/3/1/2.png", "dark/19/1/2.png", "dark/x/1/2.png"] {
        let r = reqwest::get(format!("{base}/{bad}?token={token}"))
            .await
            .unwrap();
        assert_eq!(r.status(), 400, "{bad}");
    }
    let r = reqwest::get(format!("http://{bind}/efb/doc/a/page/1.jpg?token={token}"))
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "no doc provider");
}

struct FakeDocs;

#[async_trait]
impl DocProvider for FakeDocs {
    async fn list(&self) -> Result<Vec<DocMeta>, ProviderError> {
        Ok(Vec::new())
    }

    async fn ensure(&self, _id: &str) -> Result<usize, ProviderError> {
        Ok(3)
    }

    async fn page(&self, _id: &str, _page: usize) -> Result<std::path::PathBuf, ProviderError> {
        Err(ProviderError::new("render", "no pages here"))
    }

    async fn links(&self, _id: &str, page: usize) -> Result<Vec<DocLink>, ProviderError> {
        // 0-based here, 1-based on the wire.
        if page != 1 {
            return Err(ProviderError::new("render", "no such page"));
        }
        let boxed = |y, target| DocLink {
            x: 0.25,
            y,
            w: 0.5,
            h: 0.125,
            target,
        };
        Ok(vec![
            boxed(0.5, LinkTarget::Page(3)),
            boxed(0.75, LinkTarget::Url("https://example.com/a".into())),
        ])
    }

    async fn outline(&self, _id: &str) -> Result<Vec<OutlineEntry>, ProviderError> {
        let entry = |title: &str, depth, page| OutlineEntry {
            title: title.into(),
            depth,
            page,
        };
        Ok(vec![
            entry("Engines", 0, None),
            entry("Starting", 1, Some(2)),
        ])
    }

    async fn search(&self, _id: &str, query: &str, from: usize) -> Result<DocHits, ProviderError> {
        if query == "broken" {
            return Err(ProviderError::new("render", "no text here"));
        }
        Ok(DocHits {
            total: 7,
            searchable: true,
            hits: vec![DocHit {
                page: 3,
                nth: from,
                before: "the ".into(),
                text: query.into(),
                after: " pump".into(),
            }],
        })
    }

    async fn marks(
        &self,
        _id: &str,
        page: usize,
        _query: &str,
    ) -> Result<Vec<Vec<DocBox>>, ProviderError> {
        if page != 2 {
            return Err(ProviderError::new("render", "no such page"));
        }
        let line = |y| DocBox {
            x: 0.25,
            y,
            w: 0.5,
            h: 0.125,
        };
        Ok(vec![vec![line(0.5), line(0.75)], Vec::new()])
    }
}

#[tokio::test]
async fn doc_search_is_answered() {
    let providers = Providers {
        docs: Some(Arc::new(FakeDocs)),
        ..Providers::default()
    };
    let (_srv, bind) = start_with(config(true, providers)).await;
    let (mut ws, _) = connect_async(format!("ws://{bind}/ws")).await.unwrap();
    next_json(&mut ws).await;

    let mut asked = async |name: &str, data: serde_json::Value| {
        let frame = json!({ "t": "cmd", "name": name, "data": data }).to_string();
        send_text(&mut ws, &frame).await;
        next_json(&mut ws).await
    };

    let reply = asked("doc.search", json!({ "id": "a", "query": " fuel " })).await;
    assert_eq!(reply["name"], "doc.results");
    assert_eq!(
        reply["data"],
        json!({
            "id": "a", "query": "fuel", "from": 0, "total": 7, "searchable": true,
            "hits": [{ "page": 3, "nth": 0, "before": "the ", "text": "fuel", "after": " pump" }],
        })
    );
    let reply = asked(
        "doc.search",
        json!({ "id": "a", "query": "fuel", "from": 5 }),
    )
    .await;
    assert_eq!(reply["data"]["from"], 5);
    assert_eq!(reply["data"]["hits"][0]["nth"], 5);
    let reply = asked("doc.search", json!({ "id": "a", "query": "broken" })).await;
    assert_eq!(
        reply["data"],
        json!({ "id": "a", "query": "broken", "from": 0, "error": true })
    );

    let reply = asked(
        "doc.marks",
        json!({ "id": "a", "page": 3, "query": "fuel" }),
    )
    .await;
    assert_eq!(reply["name"], "doc.pageMarks");
    assert_eq!(
        reply["data"],
        json!({ "id": "a", "page": 3, "query": "fuel", "marks": [
            [
                { "x": 0.25, "y": 0.5, "w": 0.5, "h": 0.125 },
                { "x": 0.25, "y": 0.75, "w": 0.5, "h": 0.125 },
            ],
            [],
        ] })
    );
    let reply = asked(
        "doc.marks",
        json!({ "id": "a", "page": 1, "query": "fuel" }),
    )
    .await;
    assert_eq!(reply["data"]["marks"], json!([]));
}

#[tokio::test]
async fn doc_links_and_outline_are_answered() {
    let providers = Providers {
        docs: Some(Arc::new(FakeDocs)),
        ..Providers::default()
    };
    let (_srv, bind) = start_with(config(true, providers)).await;
    let (mut ws, _) = connect_async(format!("ws://{bind}/ws")).await.unwrap();
    next_json(&mut ws).await;

    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"doc.links","data":{"id":"a","page":2}}"#,
    )
    .await;
    let reply = next_json(&mut ws).await;
    assert_eq!(reply["name"], "doc.pageLinks");
    assert_eq!(
        reply["data"],
        json!({ "id": "a", "page": 2, "links": [
            { "x": 0.25, "y": 0.5, "w": 0.5, "h": 0.125, "page": 3 },
            { "x": 0.25, "y": 0.75, "w": 0.5, "h": 0.125, "url": "https://example.com/a" },
        ] })
    );

    // Page 0 is not a page and is not answered; a page that fails has no links.
    for page in [0, 9] {
        send_text(
            &mut ws,
            &format!(r#"{{"t":"cmd","name":"doc.links","data":{{"id":"a","page":{page}}}}}"#),
        )
        .await;
    }
    let reply = next_json(&mut ws).await;
    assert_eq!(reply["data"], json!({ "id": "a", "page": 9, "links": [] }));

    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"doc.outline","data":{"id":"a"}}"#,
    )
    .await;
    let reply = next_json(&mut ws).await;
    assert_eq!(reply["name"], "doc.contents");
    assert_eq!(
        reply["data"],
        json!({ "id": "a", "entries": [
            { "title": "Engines", "depth": 0, "page": null },
            { "title": "Starting", "depth": 1, "page": 2 },
        ] })
    );
}

/// Records the calls a browser provider receives.
#[derive(Default)]
struct FakeBrowser {
    calls: std::sync::Mutex<Vec<String>>,
}

impl FakeBrowser {
    fn record(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl crate::providers::BrowserProvider for FakeBrowser {
    async fn open(&self, session: &str, url: &str, width: u32, height: u32) {
        self.record(format!("open {session} {url} {width}x{height}"));
    }
    async fn navigate(&self, session: &str, url: &str) {
        self.record(format!("nav {session} {url}"));
    }
    async fn action(&self, session: &str, action: &str) {
        self.record(format!("action {session} {action}"));
    }
    fn input(&self, session: &str, event: Value) {
        self.record(format!("input {session} {}", event["n"]));
    }
    async fn close(&self, session: &str) {
        self.record(format!("close {session}"));
    }
    async fn frame(&self, session: &str, seq: u64) -> Option<Vec<u8>> {
        (session == "s1").then(|| format!("jpeg {seq}").into_bytes())
    }
    async fn shutdown(&self) {
        self.record("shutdown".into());
    }
}

async fn wait_for_calls(fake: &FakeBrowser, n: usize) -> Vec<String> {
    for _ in 0..100 {
        let calls = fake.calls();
        if calls.len() >= n {
            return calls;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    fake.calls()
}

#[tokio::test]
async fn browser_cmds_reach_the_provider_with_input_in_order() {
    let fake = Arc::new(FakeBrowser::default());
    let providers = Providers {
        browser: Some(fake.clone()),
        ..Providers::default()
    };
    let (srv, bind) = start_with(config(true, providers)).await;
    let (mut ws, _) = connect_async(format!("ws://{bind}/ws")).await.unwrap();
    next_json(&mut ws).await;

    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"browser.open","data":{"session":"s1","url":"https://e.com","w":10,"h":9000}}"#,
    )
    .await;
    assert_eq!(
        wait_for_calls(&fake, 1).await,
        [format!(
            "open s1 https://e.com {MIN_VIEWPORT}x{MAX_VIEWPORT}"
        )]
    );

    // Inline, never spawned: a burst arrives exactly in the order sent.
    for n in 0..50 {
        let frame =
            json!({ "t": "cmd", "name": "browser.input", "data": { "session": "s1", "n": n } });
        send_text(&mut ws, &frame.to_string()).await;
    }
    // No session, so dropped rather than guessed at.
    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"browser.input","data":{"n":99}}"#,
    )
    .await;
    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"browser.nav","data":{"session":"s1","url":"https://f.com","action":"back"}}"#,
    )
    .await;
    let calls = wait_for_calls(&fake, 52).await;
    let inputs: Vec<String> = (0..50).map(|n| format!("input s1 {n}")).collect();
    assert_eq!(calls[1..51], inputs[..]);
    assert_eq!(calls[51], "nav s1 https://f.com", "url wins over action");
    assert_eq!(calls.len(), 52);

    let r = reqwest::get(format!("http://{bind}/efb/browser/s1/frame.jpg?seq=7"))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "image/jpeg");
    assert_eq!(r.headers()["cache-control"], "no-store");
    assert_eq!(r.bytes().await.unwrap().as_ref(), b"jpeg 7");
    let r = reqwest::get(format!("http://{bind}/efb/browser/s1/frame.jpg"))
        .await
        .unwrap();
    assert_eq!(r.status(), 400, "seq is required");
    let r = reqwest::get(format!("http://{bind}/efb/browser/s2/frame.jpg?seq=1"))
        .await
        .unwrap();
    assert_eq!(r.status(), 404);

    srv.stop().await.unwrap();
    assert_eq!(fake.calls().last().map(String::as_str), Some("shutdown"));
}

#[tokio::test]
async fn unwired_provider_cmds_are_relayed() {
    let (_srv, bind, token) = start_server().await;
    let mut a = open_ws(bind, &token).await;
    let mut b = open_ws(bind, &token).await;
    next_json(&mut a).await;
    next_json(&mut b).await;
    send_text(&mut a, r#"{"t":"cmd","name":"fpl.fetch","data":{}}"#).await;
    assert_eq!(next_json(&mut b).await["name"], "fpl.fetch");
}

/// A mirror build: its own index and one hashed asset.
fn spa(root: &std::path::Path, id: &str) -> EfbApp {
    let dir = root.join(id);
    std::fs::create_dir_all(dir.join("assets")).unwrap();
    std::fs::write(
        dir.join("index.html"),
        format!("<head></head><h1>{id} efb</h1>"),
    )
    .unwrap();
    std::fs::write(dir.join("assets").join(format!("{id}.js")), id).unwrap();
    EfbApp {
        id: id.into(),
        name: format!("The {id}"),
        dir,
    }
}

async fn start_spas(root: &std::path::Path, ids: &[&str]) -> (EfbServer, SocketAddr) {
    start_with(EfbConfig {
        apps: ids.iter().map(|id| spa(root, id)).collect(),
        ..config(false, Providers::default())
    })
    .await
}

/// `/efb/app` with no aircraft, or none this server has an EFB for.
const NO_APP: &str = r#"{"build":null,"id":null}"#;

async fn current_app(bind: SocketAddr) -> serde_json::Value {
    serde_json::from_str(&get_text(bind, "/efb/app").await).unwrap()
}

async fn get_text(bind: SocketAddr, path: &str) -> String {
    let r = reqwest::get(format!("http://{bind}{path}")).await.unwrap();
    assert!(r.status().is_success(), "{path}: {}", r.status());
    r.text().await.unwrap()
}

#[tokio::test]
async fn static_spa_falls_back_to_index() {
    let root = tempfile::tempdir().unwrap();
    let (_srv, bind) = start_spas(root.path(), &["t38"]).await;
    for path in ["/", "/index.html", "/assets", "/some/client/route"] {
        assert!(get_text(bind, path).await.contains("t38 efb"), "{path}");
    }
}

#[tokio::test]
async fn no_spa_is_not_found() {
    let (_srv, bind, _) = start_server().await;
    let r = reqwest::get(format!("http://{bind}/")).await.unwrap();
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn spa_follows_the_aircraft() {
    let root = tempfile::tempdir().unwrap();
    let (srv, bind) = start_spas(root.path(), &["dc10", "t38"]).await;

    // Nothing in the sim: the tablet chooses, and the choice is honoured.
    let chooser = get_text(bind, "/").await;
    assert!(chooser.contains("The dc10") && chooser.contains("The t38"));
    assert!(chooser.contains("served=null"));
    assert!(get_text(bind, "/?efb=t38").await.contains("t38 efb"));
    assert_eq!(get_text(bind, "/efb/app").await, NO_APP);

    for id in ["dc10", "t38"] {
        srv.set_aircraft(id);
        // The aircraft beats an old choice still in the address bar.
        for path in ["/", "/?efb=t38", "/?efb=dc10"] {
            let r = reqwest::get(format!("http://{bind}{path}")).await.unwrap();
            assert_eq!(r.headers()["cache-control"], "no-store");
            let body = r.text().await.unwrap();
            assert!(body.contains(&format!("{id} efb")), "{path}: {body}");
            assert!(body.contains(&format!("served=\"{id}\"")), "{body}");
        }
        assert_eq!(current_app(bind).await["id"], id);
        // Either page's files stay reachable across the change.
        assert_eq!(get_text(bind, "/assets/dc10.js").await, "dc10");
        assert_eq!(get_text(bind, "/assets/t38.js").await, "t38");
    }

    // An aircraft this build has no EFB for must not send pages reloading.
    srv.set_aircraft("other");
    assert_eq!(get_text(bind, "/efb/app").await, NO_APP);
}

/// The EFB a package carries replaces the one first served, and a page that
/// is open learns of it from the stamp, in the page and at `/efb/app` alike.
#[tokio::test]
async fn a_replaced_bundle_is_served_and_sends_open_pages_reloading() {
    let root = tempfile::tempdir().unwrap();
    let (srv, bind) = start_spas(root.path(), &["dc10", "t38"]).await;
    srv.set_aircraft("dc10");
    let first = current_app(bind).await["build"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!first.is_empty());
    assert!(
        get_text(bind, "/")
            .await
            .contains(&format!("build=\"{first}\""))
    );

    // A build changing on disk under the server is not yet a new one to
    // reload into: a package is written file by file.
    let package = spa(&root.path().join("package"), "dc10");
    let index = package.dir.join("index.html");
    std::fs::write(&index, "<head></head><h1>dc10 efb, from its package</h1>").unwrap();
    std::fs::write(
        root.path().join("dc10").join("index.html"),
        "<head></head>half",
    )
    .unwrap();
    assert_eq!(current_app(bind).await["build"], first.as_str());

    srv.set_apps(vec![package, spa(root.path(), "t38")]);
    let second = current_app(bind).await["build"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(second, first, "an open page must see the build change");
    let page = get_text(bind, "/").await;
    assert!(page.contains("from its package"), "{page}");
    assert!(page.contains(&format!("build=\"{second}\"")), "{page}");
    // The other aircraft's EFB is as it was.
    srv.set_aircraft("t38");
    assert!(get_text(bind, "/").await.contains("t38 efb"));

    // The same build set again changes nothing for an open page.
    let again = EfbApp {
        id: "dc10".into(),
        name: "The dc10".into(),
        dir: index.parent().unwrap().to_owned(),
    };
    srv.set_aircraft("dc10");
    srv.set_apps(vec![again]);
    assert_eq!(current_app(bind).await["build"], second.as_str());

    // And with none left the server is WS-only again.
    srv.set_apps(Vec::new());
    let r = reqwest::get(format!("http://{bind}/")).await.unwrap();
    assert_eq!(r.status(), 404);
}

#[tokio::test]
async fn aircraft_survives_a_restart() {
    let root = tempfile::tempdir().unwrap();
    let (srv, _) = start_spas(root.path(), &["dc10", "t38"]).await;
    srv.set_aircraft("dc10");
    srv.stop().await.unwrap();
    let bind = srv
        .start(EfbConfig {
            apps: vec![spa(root.path(), "dc10"), spa(root.path(), "t38")],
            ..config(false, Providers::default())
        })
        .await
        .unwrap();
    assert!(get_text(bind, "/").await.contains("dc10 efb"));
}

mod charts_lease {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::charts::{
        ChartCategory, ChartEntry, ChartImage, ChartProvider, ChartSource, EnrouteLayer,
        EnrouteSet, SimPresence, SourceState, TileTheme,
    };

    #[derive(Default)]
    struct Presence {
        sim: AtomicBool,
        aircraft: AtomicBool,
    }

    impl SimPresence for Presence {
        fn sim_running(&self) -> bool {
            self.sim.load(Ordering::SeqCst)
        }
        fn aircraft_connected(&self) -> bool {
            self.aircraft.load(Ordering::SeqCst)
        }
    }

    struct OneChart;

    #[async_trait]
    impl ChartProvider for OneChart {
        fn source(&self) -> ChartSource {
            ChartSource {
                id: "navigraph".into(),
                name: "Navigraph".into(),
                attribution: "Navigraph".into(),
            }
        }
        async fn status(&self) -> SourceState {
            SourceState::Ready
        }
        async fn index(&self, _icao: &str) -> Result<Vec<ChartEntry>, ProviderError> {
            Ok(vec![ChartEntry {
                id: "c1".into(),
                index: "10-9".into(),
                name: "AIRPORT".into(),
                category: ChartCategory::Airport,
                runways: vec![],
                procedures: vec![],
                day: Some("d.png".into()),
                night: None,
                width: None,
                height: None,
                georef: None,
            }])
        }
        async fn image(&self, _icao: &str, key: &str) -> Result<ChartImage, ProviderError> {
            Ok(ChartImage {
                bytes: key.as_bytes().to_vec(),
                content_type: "image/png",
            })
        }
        fn enroute(&self) -> Option<EnrouteSet> {
            Some(EnrouteSet {
                layers: vec![EnrouteLayer::new("ifr.lo", "IFR Low")],
                max_zoom: 12,
            })
        }
        async fn enroute_status(&self) -> SourceState {
            SourceState::Ready
        }
        async fn tile(
            &self,
            layer: &str,
            theme: TileTheme,
            z: u8,
            x: u32,
            y: u32,
        ) -> Result<ChartImage, ProviderError> {
            Ok(ChartImage {
                bytes: format!("{layer}.{}/{z}/{x}/{y}", theme.as_str()).into_bytes(),
                content_type: "image/png",
            })
        }
    }

    async fn start() -> (EfbServer, SocketAddr, String, Arc<Presence>) {
        let presence = Arc::new(Presence::default());
        let providers = Providers {
            charts: vec![Arc::new(OneChart)],
            presence: Some(presence.clone()),
            ..Providers::default()
        };
        let (srv, bind) = start_with(config(true, providers)).await;
        let token = sign_pairing_token(&test_secret(), "tablet", 2_000_000_000).unwrap();
        (srv, bind, token, presence)
    }

    async fn cmd_reply(ws: &mut Ws, name: &str) -> Value {
        loop {
            let v = next_json(ws).await;
            if v["t"] == "cmd" && v["name"] == name {
                return v["data"].clone();
            }
        }
    }

    async fn get(url: String) -> reqwest::Response {
        reqwest::get(url).await.unwrap()
    }

    #[tokio::test]
    async fn charts_follow_the_sim_session() {
        let (_srv, bind, token, presence) = start().await;
        let image = format!("http://{bind}/efb/charts/navigraph/KSFO/d.png?token={token}");
        let legacy = format!("http://{bind}/efb/nav/chart/KSFO/d.png?token={token}");

        // Sim closed: the token is valid, the lease is not.
        let r = get(image.clone()).await;
        assert_eq!(r.status(), 403);
        assert_eq!(r.json::<Value>().await.unwrap()["code"], "charts_locked");
        assert_eq!(get(legacy.clone()).await.status(), 403);

        let mut panel = open_ws(bind, "insim").await;
        next_json(&mut panel).await;
        send_text(&mut panel, r#"{"t":"cmd","name":"charts.status"}"#).await;
        let info = cmd_reply(&mut panel, "charts.info").await;
        assert_eq!(info["access"]["reason"], "sim_not_running");
        assert_eq!(info["sources"][0]["id"], "navigraph");

        presence.sim.store(true, Ordering::SeqCst);
        presence.aircraft.store(true, Ordering::SeqCst);
        assert_eq!(
            get(image.clone()).await.status(),
            403,
            "panel not checked in"
        );

        send_text(&mut panel, r#"{"t":"cmd","name":"charts.alive"}"#).await;
        let access = cmd_reply(&mut panel, "charts.access").await;
        assert_eq!(access, json!({ "live": true, "reason": null }));

        send_text(
            &mut panel,
            r#"{"t":"cmd","name":"charts.index","data":{"source":"navigraph","icao":"ksfo"}}"#,
        )
        .await;
        let index = cmd_reply(&mut panel, "charts.indexResult").await;
        assert_eq!(index["ok"], true);
        assert_eq!(index["icao"], "KSFO");
        assert_eq!(index["charts"][0]["day"], "d.png");
        assert_eq!(index["charts"][0]["category"], "APT");

        let r = get(image.clone()).await;
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["cache-control"], "no-store, private");
        assert_eq!(r.bytes().await.unwrap().as_ref(), b"d.png");
        assert_eq!(get(legacy).await.status(), 200);
        let unlisted = format!("http://{bind}/efb/charts/navigraph/KSFO/x.png?token={token}");
        assert_eq!(get(unlisted).await.status(), 404);
        assert_eq!(
            get(format!("http://{bind}/efb/charts/navigraph/KSFO/d.png"))
                .await
                .status(),
            200,
            "loopback bypass still applies to the panel itself"
        );

        // The aircraft unloads: revoked, and every EFB is told.
        presence.aircraft.store(false, Ordering::SeqCst);
        let access = cmd_reply(&mut panel, "charts.access").await;
        assert_eq!(access["reason"], "aircraft_not_loaded");
        assert_eq!(get(image).await.status(), 403);
    }

    #[tokio::test]
    async fn enroute_tiles_follow_the_sim_session() {
        let (_srv, bind, token, presence) = start().await;
        let tile = |path: &str| format!("http://{bind}/efb/enroute/navigraph/{path}?token={token}");

        let r = get(tile("ifr.lo/day/5/9/12.png")).await;
        assert_eq!(r.status(), 403);
        assert_eq!(r.json::<Value>().await.unwrap()["code"], "charts_locked");

        let mut panel = open_ws(bind, "insim").await;
        next_json(&mut panel).await;
        send_text(&mut panel, r#"{"t":"cmd","name":"charts.status"}"#).await;
        let info = cmd_reply(&mut panel, "charts.info").await;
        assert_eq!(info["sources"][0]["enroute"]["layers"][0]["id"], "ifr.lo");
        assert_eq!(info["sources"][0]["enroute"]["max_zoom"], 12);
        assert_eq!(info["sources"][0]["enroute"]["state"], "ready");

        presence.sim.store(true, Ordering::SeqCst);
        presence.aircraft.store(true, Ordering::SeqCst);
        send_text(&mut panel, r#"{"t":"cmd","name":"charts.alive"}"#).await;
        cmd_reply(&mut panel, "charts.access").await;

        let r = get(tile("ifr.lo/night/5/9/12.png")).await;
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["cache-control"], "no-store, private");
        assert_eq!(r.bytes().await.unwrap().as_ref(), b"ifr.lo.night/5/9/12");
        for (path, status) in [
            ("vfr/day/5/9/12.png", 404),
            ("ifr.lo/dusk/5/9/12.png", 404),
            ("ifr.lo/day/5/32/0.png", 400),
            ("ifr.lo/day/13/0/0.png", 400),
            ("ifr.lo/day/z/0/0.png", 400),
        ] {
            assert_eq!(get(tile(path)).await.status(), status, "{path}");
        }
        assert_eq!(
            get(tile("ifr.lo/day/5/9/12.png").replace("navigraph", "other"))
                .await
                .status(),
            404
        );

        presence.aircraft.store(false, Ordering::SeqCst);
        cmd_reply(&mut panel, "charts.access").await;
        assert_eq!(get(tile("ifr.lo/night/5/9/12.png")).await.status(), 403);
    }

    #[tokio::test]
    async fn no_presence_fails_closed() {
        let providers = Providers {
            charts: vec![Arc::new(OneChart)],
            ..Providers::default()
        };
        let (_srv, bind) = start_with(config(true, providers)).await;
        let mut panel = open_ws(bind, "insim").await;
        next_json(&mut panel).await;
        send_text(&mut panel, r#"{"t":"cmd","name":"charts.alive"}"#).await;
        let r = get(format!("http://{bind}/efb/charts/navigraph/KSFO/d.png")).await;
        assert_eq!(r.status(), 403);
    }
}

#[tokio::test]
async fn binds_save_then_load_round_trips_under_its_key() {
    let dir = tempfile::tempdir().unwrap();
    let providers = Providers {
        binds: Some(Arc::new(crate::sources::FileBindStore::in_app_data(
            dir.path(),
        ))),
        ..Providers::default()
    };
    let (_srv, bind) = start_with(config(true, providers)).await;
    let (mut ws, _) = connect_async(format!("ws://{bind}/ws")).await.unwrap();
    next_json(&mut ws).await;

    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"binds.save","data":{"key":"dc10","blob":{"version":1,"bindings":[{"id":"a"}]}}}"#,
    )
    .await;
    let saved = next_json(&mut ws).await;
    assert_eq!(saved["name"], "binds.result");
    assert_eq!(saved["data"]["ok"], true);
    assert_eq!(saved["data"]["key"], "dc10");

    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"binds.load","data":{"key":"dc10"}}"#,
    )
    .await;
    let stored = next_json(&mut ws).await;
    assert_eq!(stored["name"], "binds.stored");
    assert_eq!(stored["data"]["key"], "dc10");
    assert_eq!(stored["data"]["blob"]["bindings"][0]["id"], "a");

    // Another module's key has nothing; a bad key answers Null, not an error.
    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"binds.load","data":{"key":"kc10"}}"#,
    )
    .await;
    assert_eq!(next_json(&mut ws).await["data"]["blob"], Value::Null);
    send_text(
        &mut ws,
        r#"{"t":"cmd","name":"binds.load","data":{"key":"../x"}}"#,
    )
    .await;
    assert_eq!(next_json(&mut ws).await["data"]["blob"], Value::Null);
}
