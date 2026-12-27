//! HTTP boundary tests with an isolated Hub, SQLite index and temporary source trees.
use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use axum::extract::ConnectInfo;
use flock_adapter_antigravity::{AntigravitySessionScanner, layout::AntigravityLayout};
use flock_adapter_dsh::sessiongraph::{
    DshSessionScanner, locate_dsh_session_log, scan_dsh_sessions_with_health as adapter_scan_dsh,
};
use flock_assets::AssetPaths;
use flock_hub::{HubState, build_router, state::LiveHarnessManager};
use flock_sessiongraph::{
    SessionGraphConfig, SessionGraphEngine, SessionSourceScanner, WorkRecordRequest,
    antigravity::{
        antigravity_session_fingerprint, read_antigravity_raw_event,
        scan_antigravity_registered_workspaces, scan_antigravity_sessions_with_health,
    },
    read_work_record_with_config,
    scan::scan_dsh_sessions_with_health,
    vault::{MemoryScope, MemoryType, MemoryVault, VaultError},
};
use flock_store::FlockStore;
use reqwest::{Client, Method, RequestBuilder, StatusCode};
use serde_json::{Value, json};
use tempfile::TempDir;

const LOCAL: &str = "127.0.0.1:47200";
const ROUTES: &[(Method, &str)] = &[
    (Method::GET, "vault"),
    (Method::GET, "context"),
    (Method::POST, "sync"),
    (Method::POST, "sync/cancel"),
    (Method::GET, "discover"),
    (Method::POST, "query"),
    (Method::GET, "/ws/ui"),
];

struct Hub {
    server: tokio::task::JoinHandle<()>,
    client: Client,
    addr: SocketAddr,
    root: TempDir,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn config(root: &Path) -> SessionGraphConfig {
    let mut cfg = SessionGraphConfig::isolated(root.join("index.db"));
    cfg.antigravity_root = Some(root.join("brain"));
    cfg
}

fn transcript(root: &Path, id: &str, content: &str) -> PathBuf {
    let logs = root.join(id).join(".system_generated/logs");
    fs::create_dir_all(&logs).unwrap();
    let input = json!({"type":"USER_INPUT","step_index":1,"time":1,"content":content});
    let answer = json!({"type":"PLANNER_RESPONSE","step_index":2,"time":2,"thinking":content});
    fs::write(
        logs.join("transcript.jsonl"),
        format!("{input}\n{answer}\n"),
    )
    .unwrap();
    logs
}

impl Hub {
    async fn new() -> Self {
        Self::with_connection(Some(LOCAL), false).await
    }

    async fn indexed() -> Self {
        Self::with_connection(Some(LOCAL), true).await
    }

    async fn with_connection(peer: Option<&str>, indexed: bool) -> Self {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let mut engine = SessionGraphEngine::new(config(dir));
        engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));
        if indexed {
            transcript(&dir.join("brain"), "visible", "orchard 苹果果园");
            transcript(&dir.join("brain"), "excluded", "orchard hillside");
            engine.index(Default::default()).unwrap();
        }
        let assets = AssetPaths::for_sandbox(
            dir.join("home"),
            dir.join("hub"),
            dir.join("dsh"),
            dir.join("gemini"),
            dir.join("repo"),
        );
        let state = HubState::with_all_options_and_assets(
            FlockStore::open(dir).unwrap(),
            None,
            Arc::new(engine),
            dir.join("setup.json"),
            Arc::new(LiveHarnessManager),
            assets,
        );
        let mut router = build_router(state);
        // No implicit ConnectInfo. The outer layer simulates transport identity independently of headers.
        if let Some(peer) = peer {
            router = router.layer(axum::Extension(ConnectInfo(
                peer.parse::<SocketAddr>().unwrap(),
            )));
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        Self {
            server,
            client,
            addr,
            root,
        }
    }

    fn request(&self, method: Method, route: &str) -> RequestBuilder {
        let prefix = if route.starts_with('/') {
            ""
        } else {
            "/api/v1/sessiongraph/"
        };
        self.client
            .request(method, format!("http://{}{prefix}{route}", self.addr))
    }

    fn get(&self, route: &str) -> RequestBuilder {
        self.request(Method::GET, route)
    }

    fn post(&self, route: &str, body: Value) -> RequestBuilder {
        self.request(Method::POST, route).json(&body)
    }

    fn vault(&self) -> PathBuf {
        self.root.path().join("hub/memory")
    }
}

async fn status(req: RequestBuilder, expected: StatusCode) -> reqwest::Response {
    let resp = req.send().await.unwrap();
    assert_eq!(resp.status(), expected, "{}", resp.url().path());
    resp
}

async fn ok(req: RequestBuilder) -> Value {
    status(req, StatusCode::OK).await.json().await.unwrap()
}

fn note(id: &str) -> Value {
    json!({"id":id,"scope":"global","type":"project","title":"topic","content":"short text"})
}

#[tokio::test]
async fn transport_is_required_even_with_local_authority_and_proxy_headers() {
    for peer in [Some("192.0.2.20:31200"), Some("[2001:db8::1]:31000"), None] {
        let hub = Hub::with_connection(peer, false).await;
        for (method, route) in ROUTES {
            for host in [LOCAL, "localhost:47200", "[::1]:47200"] {
                for forwarded in [false, true] {
                    let mut req = hub
                        .request(method.clone(), route)
                        .header("Host", host)
                        .json(&json!({}));
                    if forwarded {
                        req = req
                            .header("X-Forwarded-For", "127.0.0.1")
                            .header("X-Real-IP", "127.0.0.1")
                            .header("Forwarded", "for=127.0.0.1");
                    }
                    status(req, StatusCode::FORBIDDEN).await;
                }
            }
        }
    }
}

#[tokio::test]
async fn local_transport_still_requires_safe_host_and_origin() {
    let hub = Hub::new().await;
    ok(hub
        .get("vault")
        .header("Host", LOCAL)
        .header("Origin", "http://localhost:47200"))
    .await;
    for (method, route) in ROUTES {
        for (name, value) in [
            ("Host", "evil.example"),
            ("Origin", "https://evil.example"),
            ("Origin", "http://localhost.evil.example"),
            ("Origin", "null"),
        ] {
            status(
                hub.request(method.clone(), route)
                    .header(name, value)
                    .json(&json!({})),
                StatusCode::FORBIDDEN,
            )
            .await;
        }
    }
}

#[tokio::test]
async fn host_and_origin_must_be_single_valid_values() {
    let hub = Hub::new().await;
    let origin = "http://localhost:47200";
    for path in ["status", "/ws/ui"] {
        for (name, first, second) in [
            ("Host", LOCAL, "evil.example"),
            ("Host", LOCAL, LOCAL),
            ("Origin", origin, "https://evil.example"),
            ("Origin", origin, origin),
        ] {
            let expected = if name == "Host" {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::FORBIDDEN
            };
            status(hub.get(path).header(name, first).header(name, second), expected).await;
        }
        for value in [
            &b"local host:47200"[..],
            b"user@localhost:47200",
            b"localhost:\xff",
            b"localhost,localhost",
        ] {
            status(hub.get(path).header("Host", value), StatusCode::FORBIDDEN).await;
        }
    }
    for host in [LOCAL, "LOCALHOST:47200", "[::1]:47200"] {
        ok(hub
            .get("status")
            .header("Host", host)
            .header("Origin", origin))
        .await;
    }
}

#[tokio::test]
async fn peer_can_read_but_cannot_modify_index_read_raw_or_open_admin_ws() {
    let hub = Hub::new().await;
    // In an isolated hub without configured credentials, the peer identity selects AuthRole::Peer.
    let peer = |req: RequestBuilder| req.header("x-flock-peer", "reader");
    ok(peer(hub.get("vault"))).await;
    ok(peer(hub.get("status"))).await;
    for req in [
        hub.post("sync", json!({"sources":["antigravity"]})),
        hub.post("sync/cancel", json!({})),
        hub.get("discover"),
        hub.post("vault", note("one")),
        hub.request(Method::DELETE, "vault/one"),
        hub.post("vault/consolidate", json!({"dry_run":true})),
        hub.post("maintenance", json!({"action":"prune","dry_run":true})),
        hub.get("/ws/ui"),
    ] {
        status(peer(req), StatusCode::FORBIDDEN).await;
    }
    for op in [
        "index", "rebuild", "delete", "event", "raw", " EvEnT ", "sync", "cancel", "discover",
    ] {
        status(
            peer(hub.post("query", json!({"operation":op}))),
            StatusCode::FORBIDDEN,
        )
        .await;
    }
    status(
        peer(hub.post("query", json!({"operation":"session","mode":" RaW "}))),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(!hub.vault().exists());
    assert!(!hub.root.path().join("setup.json").exists());
}

const INVALID: &[&str] = &[
    "..",
    "../outside",
    r"..\outside",
    r"x/..\outside",
    "x\0y",
    "x\ty",
    "x\u{7f}y",
    r"\\server\share",
    r"\\?\UNC\server\share",
    r"C:\outside",
    "C:relative",
    "/outside",
    "CON",
    "prn",
    "AUX",
    "NUL",
    "COM1",
    "LPT1",
    "Con.txt",
    "nul .md",
    "note.",
    "note ",
    "COM¹.txt",
    "lpt²",
    "CONIN$",
    "CONOUT$",
];

#[tokio::test]
async fn http_vault_rejects_unsafe_components_after_url_decoding() {
    let hub = Hub::new().await;
    for &bad in INVALID {
        status(hub.post("vault", note(bad)), StatusCode::BAD_REQUEST).await;
        status(
            hub.get("vault").query(&[("workspace", bad)]),
            StatusCode::BAD_REQUEST,
        )
        .await;
        status(
            hub.get("context").query(&[("agent", bad)]),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    for encoded in [
        "%2e%2e%2f",
        "CON.md",
        "CON%2Emd",
        "note.",
        "note%2e",
        "%2e%2e%2foutside",
        "%2e%2e%5coutside",
        "a%5C..%2fb",
        "bad%00id",
        "x%0ay",
        "note%20",
    ] {
        status(
            hub.request(Method::DELETE, &format!("vault/{encoded}")),
            StatusCode::BAD_REQUEST,
        )
        .await;
        status(
            hub.get(&format!("vault?workspace={encoded}")),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    assert!(!hub.vault().exists());
    ok(hub.post("vault", note("COM10"))).await;
}

#[tokio::test]
async fn delete_encoded_parent_is_rejected_by_the_vault_handler() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // A URL builder normalizes a standalone encoded parent before routing.
    let hub = Hub::new().await;
    let mut stream = tokio::net::TcpStream::connect(hub.addr).await.unwrap();
    stream.write_all(
        b"DELETE /api/v1/sessiongraph/vault/%2e%2e HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n",
    ).await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 400 "));
    assert!(response.contains("invalid id path component"));
    assert!(!hub.vault().exists());
}

#[test]
fn direct_vault_rejects_unsafe_ids_and_named_scopes() {
    let dir = tempfile::tempdir().unwrap();
    let vault = MemoryVault::new(dir.path()).unwrap();
    for &bad in INVALID {
        assert!(
            matches!(
                vault.note_path(MemoryScope::Global, None, MemoryType::User, bad),
                Err(VaultError::InvalidPath(_))
            ),
            "{bad:?}"
        );
        for scope in [MemoryScope::Workspace, MemoryScope::Agent] {
            assert!(
                matches!(
                    vault.scope_dir(scope, Some(bad)),
                    Err(VaultError::InvalidPath(_))
                ),
                "{bad:?}"
            );
        }
    }
    assert!(vault.scope_dir(MemoryScope::Agent, Some("COM10")).is_ok());
}

#[test]
fn work_record_ids_are_validated_before_filesystem_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(dir.path());
    transcript(&dir.path().join("brain"), "note", "sample");
    for &id in INVALID
        .iter()
        .chain(["%2e%2e%2foutside", "%2e%2e%5coutside"].iter())
    {
        assert!(AntigravityLayout::transcript_path_in(dir.path(), id).is_none());
        let record = read_work_record_with_config(
            &cfg,
            &WorkRecordRequest {
                source: Some("antigravity".into()),
                session_id: id.into(),
                ..Default::default()
            },
        );
        assert!(!record.available && record.steps.is_empty(), "{id:?}");
        if !id.contains('%') {
            assert!(
                record.note.unwrap().contains("invalid session_id"),
                "{id:?}"
            );
        }
    }
}

#[cfg(windows)]
fn link_dir(target: &Path, link: &Path) {
    // Junctions do not require Developer Mode or elevation. Pass paths as data.
    let result = std::process::Command::new("powershell.exe")
        .args(["-NoProfile","-NonInteractive","-Command",
            "New-Item -ItemType Junction -Path $env:LINK_PATH -Target $env:LINK_TARGET -ErrorAction Stop | Out-Null"])
        .env("LINK_PATH",link).env("LINK_TARGET",target).output().unwrap();
    assert!(
        result.status.success(),
        "junction creation failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[cfg(unix)]
fn link_dir(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[cfg(any(windows, unix))]
#[tokio::test]
async fn junction_cannot_redirect_vault_read_write_or_delete() {
    let hub = Hub::new().await;
    let outside = hub.root.path().join("outside");
    fs::create_dir_all(&outside).unwrap();
    let vault = MemoryVault::new(hub.vault()).unwrap();
    link_dir(&outside, &hub.vault().join("global"));
    assert!(
        vault
            .note_path(MemoryScope::Global, None, MemoryType::Project, "new")
            .is_err()
    );
    for req in [
        hub.get("vault"),
        hub.post("vault", note("new")),
        hub.request(Method::DELETE, "vault/new"),
    ] {
        status(req, StatusCode::CONFLICT).await;
    }
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

#[cfg(any(windows, unix))]
#[test]
fn scanning_rejects_nested_junctions_without_losing_regular_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("brain");
    transcript(&root, "good", "sample");
    let outside = transcript(dir.path(), "outside", "outside");
    let linked = root.join("linked/.system_generated");
    fs::create_dir_all(&linked).unwrap();
    link_dir(&outside, &linked.join("logs"));
    let scan = scan_antigravity_sessions_with_health(&root);
    assert_eq!(scan.items.len(), 1);
    assert_eq!(scan.items[0].id_fallback, "good");
    assert!(!scan.is_complete());
    let adapter = AntigravitySessionScanner::new();
    let cfg = config(dir.path());
    let actual = adapter.scan_with_health(&cfg);
    assert_eq!(actual.sessions.len(), 1);
    assert_eq!(actual.sessions[0].id_fallback, "good");
    assert!(!actual.failures.is_empty());
    assert!(adapter.locate_session_log(&cfg, "linked").is_none());
    assert!(
        adapter
            .read_raw_event(&linked.join("logs/transcript.jsonl"), 1)
            .unwrap()
            .is_none()
    );
    let record = read_work_record_with_config(
        &cfg,
        &WorkRecordRequest {
            session_id: "linked".into(),
            ..Default::default()
        },
    );
    assert!(!record.available && record.steps.is_empty());
    assert!(antigravity_session_fingerprint(&root.join("linked")).is_err());
    assert!(
        read_antigravity_raw_event(&linked.join("logs/transcript.jsonl"), 1)
            .unwrap()
            .is_none()
    );

    let projects = dir.path().join("projects");
    fs::write(
        outside.join("example.json"),
        r#"{"workspacePath":"/outside"}"#,
    )
    .unwrap();
    link_dir(&outside, &projects);
    assert!(scan_antigravity_registered_workspaces(&projects).is_empty());

    fs::create_dir_all(outside.join("workspace/session")).unwrap();
    fs::write(outside.join("workspace/session/session.v4.jsonl.zstd"), b"").unwrap();
    let scan = scan_dsh_sessions_with_health(&projects);
    assert!(scan.items.is_empty() && !scan.is_complete());
    assert!(adapter_scan_dsh(&projects).sessions.is_empty());
    assert!(locate_dsh_session_log(&projects, "session").is_none());
}

#[cfg(any(windows, unix))]
#[tokio::test]
async fn replacing_indexed_logs_with_a_junction_cannot_redirect_event_or_work_record() {
    let hub = Hub::indexed().await;
    let root = hub.root.path();
    let logs = root.join("brain/visible/.system_generated/logs");
    let outside = transcript(root, "outside", "outside");
    let event = json!({"operation":"event","sessionId":"visible","seq":1});
    for operation in ["event", "trace"] {
        let result = ok(hub.post(
            "query",
            json!({
                "operation":operation, "sessionId":"visible", "seq":1
            }),
        ))
        .await;
        assert_eq!(result["operation"], operation);
        assert_eq!(result["event"]["seq"], 1);
    }
    let cfg = config(root);
    let request = WorkRecordRequest {
        session_id: "visible".into(),
        ..Default::default()
    };
    assert!(read_work_record_with_config(&cfg, &request).available);
    fs::rename(&logs, logs.with_file_name("original")).unwrap();
    link_dir(&outside, &logs);
    let record = read_work_record_with_config(&cfg, &request);
    assert!(!record.available && record.steps.is_empty());
    status(hub.post("query", event), StatusCode::NOT_FOUND).await;
    status(
        hub.post(
            "query",
            json!({"operation":"trace","sessionId":"visible","seq":1}),
        ),
        StatusCode::NOT_FOUND,
    )
    .await;
}

#[tokio::test]
async fn pagination_and_query_limits_use_bytes_and_pre_dedup_counts() {
    let hub = Hub::indexed().await;
    for n in [json!(-1), json!(201), json!(u64::MAX)] {
        status(
            hub.post("query", json!({"limit":n})),
            StatusCode::BAD_REQUEST,
        )
        .await;
        for route in ["vault", "context"] {
            status(
                hub.get(&format!("{route}?limit={n}")),
                StatusCode::BAD_REQUEST,
            )
            .await;
        }
    }
    for body in [
        json!({"max_chars":0}),
        json!({"maxChars":200001}),
        json!({"max_chars":u64::MAX}),
        json!({"offset":-1}),
        json!({"query":"x ".repeat(49)}),
        json!({"query":"果".repeat(50)}),
        json!({"kinds":vec!["user";33]}),
        json!({"source":"antigravity","sources":["antigravity"]}),
    ] {
        status(hub.post("query", body), StatusCode::BAD_REQUEST).await;
    }
    for sources in [
        json!(vec!["antigravity"; 33]),
        json!(["unknown"]),
        json!([]),
    ] {
        for route in ["query", "sync"] {
            let response = status(
                hub.post(route, json!({"sources":sources})),
                StatusCode::BAD_REQUEST,
            )
            .await;
            assert!(response.json::<Value>().await.unwrap()["error"].is_string());
        }
        status(
            hub.post("query", json!({"operation":"index","sources":sources})),
            StatusCode::BAD_REQUEST,
        )
        .await;
    }
    assert!(!hub.root.path().join("setup.json").exists());
    for q in [
        "a".repeat(4097),
        format!("{}中", "a".repeat(4094)),
        "中文abc".repeat(1024),
    ] {
        status(
            hub.post("query", json!({"query":q})),
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
    }
    for q in [
        format!("{}中", "a".repeat(4093)),
        "x ".repeat(48),
        "果".repeat(49),
    ] {
        ok(hub.post(
            "query",
            json!({"query":q,"limit":200,"max_chars":200000,"kinds":vec!["user";32]}),
        ))
        .await;
    }
    let result = ok(hub.post(
        "query",
        json!({"query":"orchard","sources":vec![" antigravity ";32]}),
    ))
    .await;
    assert_eq!(result["total"], 2);
    let last = ok(hub.post("query", json!({"query":"orchard","offset":usize::MAX}))).await;
    assert_eq!(last["hits"], json!([]));
}

#[tokio::test]
async fn zero_and_extreme_pages_preserve_counts_and_cursor_direction() {
    let hub = Hub::indexed().await;
    ok(hub.post("vault", note("one"))).await;
    for limit in [0, 201, usize::MAX] {
        let invalid = status(
            hub.post("query", json!({"query":"orchard", "limit":limit, "offset":0})),
            StatusCode::BAD_REQUEST,
        )
        .await;
        let error: Value = invalid.json().await.unwrap();
        assert_eq!(error["code"], "SESSIONGRAPH_INVALID_REQUEST");
        assert_eq!(error["retryable"], false);
    }
    for limit in [1, 200] {
        let result = ok(hub.post(
            "query",
            json!({"query":"orchard", "limit":limit, "offset":usize::MAX}),
        ))
        .await;
        assert_eq!(result["total"], 2);
        assert_eq!(result["hits"], json!([]));
    }
    for (limit, offset) in [(0, 0), (1, usize::MAX)] {
        let vault = ok(hub.get(&format!("vault?limit={limit}&offset={offset}"))).await;
        assert_eq!(vault["total"], 1);
        assert_eq!(vault["notes"], json!([]));
    }
    let context = ok(hub.get("context?limit=0")).await;
    assert_eq!(context["context"], "");
    assert_eq!(context["truncated"], true);

    let page = |params: Value| {
        let mut body = json!({"operation":"session", "sessionId":"visible"});
        body.as_object_mut()
            .unwrap()
            .extend(params.as_object().unwrap().clone());
        hub.post("query", body)
    };
    let first = ok(page(json!({"limit":1}))).await;
    assert_eq!(first["entries"].as_array().unwrap().len(), 1);
    for cursor in [
        json!({"beforeSeq":0}),
        json!({"startSeq":i64::MAX}),
        json!({"offset":usize::MAX}),
    ] {
        let result = ok(page(cursor)).await;
        assert_eq!(result["entries"], json!([]));
        assert!(result["prevSeq"].is_null());
    }
    let seq = first["entries"][0]["seq"].as_i64().unwrap();
    let next = ok(page(json!({"startSeq":seq}))).await;
    assert_eq!(next["entries"][0]["seq"], seq);
    for invalid in [
        json!({"limit":0}),
        json!({"limit":201}),
        json!({"limit":"0"}),
        json!({"offset":"1"}),
        json!({"beforeSeq":-1}),
        json!({"afterSeq":-1}),
        json!({"beforeSeq":"0"}),
        json!({"afterSeq":"1"}),
        json!({"beforeSeq":u64::MAX}),
        json!({"afterSeq":u64::MAX}),
        json!({"afterSeq":1}),
        json!({"after_seq":1}),
    ] {
        status(page(invalid), StatusCode::BAD_REQUEST).await;
    }
    for path in [
        "vault?offset=-1",
        "vault?offset=text",
        "vault?limit=text",
        "context?limit=text",
    ] {
        status(hub.get(path), StatusCode::BAD_REQUEST).await;
    }
}

#[tokio::test]
async fn local_session_page_uses_exclusive_signed_cursors() {
    use flock_sessiongraph::{SessionPageRequest, query::session_page};
    use rusqlite::{Connection, OpenFlags};

    let hub = Hub::indexed().await;
    let db = Connection::open_with_flags(
        hub.root.path().join("index.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let page = |cursor: &str, seq: i64| {
        let request: SessionPageRequest = serde_json::from_value(json!({
            "sessionId":"visible", (cursor):seq
        }))
        .unwrap();
        session_page(&db, &request).unwrap()
    };
    for result in [page("beforeSeq", 0), page("afterSeq", i64::MAX)] {
        assert_eq!(result["entries"], json!([]));
        assert!(result["prevCursor"].is_null() && result["nextCursor"].is_null());
    }
    let next = page("afterSeq", 0);
    assert!(next["entries"][0]["seq"].as_i64().unwrap() > 0);
    assert!(
        serde_json::from_value::<SessionPageRequest>(json!({
            "sessionId":"visible", "afterSeq":u64::MAX
        }))
        .is_err()
    );
}

#[tokio::test]
async fn fts_expressions_do_not_escape_the_bound_session_filter() {
    let hub = Hub::indexed().await;
    let search = |q: &str| {
        hub.post(
            "query",
            json!({
                "operation":"search","sessionId":"visible","query":q,"node":"local"
            }),
        )
        .header("x-flock-peer", "reader")
    };
    let positive = ok(hub.post("query", json!({"query":"hillside"}))).await;
    assert_eq!(positive["hits"][0]["sessionId"], "excluded");
    for q in [
        "'",
        "\"",
        "'orchard",
        "\"orchard",
        "orchard' OR 1=1; --",
        "orchard\" OR hillside --",
        "orchard; DROP TABLE session; /*",
        "OR AND NOT NEAR",
        "NEAR(orchard hillside,1)",
        "orchard OR hillside",
        "orchard NOT orchard",
        "orchard AND (hillside OR *)",
        "*",
        "^",
        ":",
        "content:foo",
        "title:*",
        "((((a))))",
        "orchard\0hillside",
        "\u{1f}orchard",
        "苹果果园 OR \"hillside\"",
        "果园果园果园果园果园果园果园果园果园果园果园果园 abc",
    ] {
        let result = ok(search(q)).await;
        assert!(
            result["hits"]
                .as_array()
                .unwrap()
                .iter()
                .all(|h| h["sessionId"] == "visible"),
            "{q:?}"
        );
        assert!(!result.to_string().contains("hillside"));
    }
    for q in ["orchard", "苹果"] {
        let result = ok(search(q)).await;
        assert_eq!(result["total"], 1);
        assert_eq!(result["hits"][0]["sessionId"], "visible");
    }
}

#[tokio::test]
async fn json_body_over_two_mib_is_rejected_before_execution() {
    let hub = Hub::new().await;
    let large = "a".repeat(2 * 1024 * 1024 + 1);
    for route in ["query", "sync", "vault", "vault/consolidate", "maintenance"] {
        status(
            hub.post(route, json!({"query":large})),
            StatusCode::PAYLOAD_TOO_LARGE,
        )
        .await;
    }
    assert!(!hub.vault().exists());
    ok(hub.get("vault")).await;
}

#[tokio::test]
async fn status_defaults_to_local_and_context_stays_on_utf8_boundaries() {
    let hub = Hub::new().await;
    for suffix in ["", "?node=", "?node=%20%20", "?node=local"] {
        let body = ok(hub.get(&format!("status{suffix}"))).await;
        assert_eq!(body["nodeId"], "local");
        assert!(body.get("nodes").is_none());
    }
    let mut n = note("one");
    n["content"] = json!("中文🌱".repeat(200));
    ok(hub.post("vault", n)).await;
    let full = format!("[global] topic\n{}\n", "中文🌱".repeat(200));
    for budget in [0, 1, 16, 17, 18, 22, 999, 1000, 1001, usize::MAX] {
        let result = ok(hub.get(&format!("context?max_tokens={budget}"))).await;
        let end = full.floor_char_boundary(budget.min(1000));
        assert_eq!(result["tokens"], end);
        assert_eq!(result["context"], full[..end]);
        assert_eq!(result["truncated"], true);
    }
}

fn snapshot(dir: &Path) -> BTreeMap<PathBuf, (std::time::SystemTime, Vec<u8>)> {
    let mut tree = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let metadata = fs::symlink_metadata(&path).unwrap();
        let bytes = if metadata.is_dir() {
            tree.extend(snapshot(&path));
            Vec::new()
        } else {
            fs::read(&path).unwrap()
        };
        tree.insert(path, (metadata.modified().unwrap(), bytes));
    }
    tree
}

#[tokio::test]
async fn previews_leave_files_indexes_and_sidecars_unchanged_even_at_integer_limits() {
    let hub = Hub::indexed().await;
    ok(hub.post("vault/consolidate", json!({"dry_run":true}))).await;
    assert!(!hub.vault().exists());
    for id in ["one", "two"] {
        ok(hub.post("vault", note(id))).await;
    }
    let mut draft = note("three");
    draft["draft"] = json!(true);
    ok(hub.post("vault", draft)).await;
    let before = snapshot(hub.root.path());
    let report = ok(hub.post("vault/consolidate", json!({"dry_run":true}))).await;
    assert_eq!(report["duplicates"], 1);
    assert_eq!(report["dry_run"], true);
    assert!(
        before == snapshot(hub.root.path()),
        "dry run changed the file tree"
    );
    for action in ["prune_drafts", "prune", "vacuum", "quick_check"] {
        for days in [0, u64::MAX] {
            let report = ok(hub.post(
                "maintenance",
                json!({
                    "dry_run":true,"action":action,"days":days,"max_mb":u64::MAX
                }),
            ))
            .await;
            assert_eq!(report["status"], "dry_run");
            assert_eq!(report["ok"], true);
            assert!(
                before == snapshot(hub.root.path()),
                "dry run changed the file tree"
            );
        }
    }
}

#[cfg(any(windows, unix))]
#[test]
fn workspace_inference_checks_directory_components_and_git_marker() {
    use flock_adapter_antigravity::transcript::infer_workspace_from_paths;
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let regular = repo.join("new.txt").to_string_lossy().into_owned();
    assert_eq!(
        infer_workspace_from_paths(&[regular]).as_deref(),
        repo.to_str()
    );
    let linked = dir.path().join("linked");
    link_dir(&repo, &linked);
    let hint = linked.join("new.txt").to_string_lossy().into_owned();
    assert_eq!(infer_workspace_from_paths(&[hint]), None);
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    link_dir(&repo.join(".git"), &other.join(".git"));
    assert_eq!(
        infer_workspace_from_paths(&[other.to_string_lossy().into_owned()]),
        None
    );
}

#[cfg(any(windows, unix))]
#[test]
fn encoded_dsh_work_record_works_until_the_directory_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("sessions");
    let session = root.join("workspace/chat~003Aroom");
    fs::create_dir_all(&session).unwrap();
    let log = session.join("session.v4.jsonl.zstd");
    let rows = [
        json!({"type":"session","version":4,"id":"chat:room","cwd":"/repo"}),
        json!({"type":"turn/start","seq":1,"time":1,"data":{"turn":1}}),
        json!({"type":"assistant/message","seq":2,"time":2,"data":{"turn":1,
            "message":{"content":[{"type":"reasoning","text":"review notes"}]}}}),
    ];
    let text = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&log, zstd::encode_all(text.as_bytes(), 1).unwrap()).unwrap();
    let mut cfg = config(dir.path());
    cfg.dsh_sessions_root = Some(root.clone());
    let request = WorkRecordRequest {
        session_id: "chat:room".into(),
        source: Some("dsh".into()),
        ..Default::default()
    };
    let scanner = DshSessionScanner::new();
    assert_eq!(
        scanner.locate_session_log(&cfg, "chat:room"),
        Some(log.clone())
    );
    let record = read_work_record_with_config(&cfg, &request);
    assert!(record.available);
    assert_eq!(record.steps[0].text.as_deref(), Some("review notes"));
    assert!(
        scanner
            .extract_work_record(&log, &request)
            .unwrap()
            .unwrap()
            .available
    );

    let archive = dir.path().join("archive");
    fs::rename(&session, &archive).unwrap();
    link_dir(&archive, &session);
    assert!(scanner.locate_session_log(&cfg, "chat:room").is_none());
    assert!(
        scanner
            .extract_work_record(&log, &request)
            .unwrap()
            .is_none()
    );
    assert!(!read_work_record_with_config(&cfg, &request).available);
    assert!(adapter_scan_dsh(&root).sessions.is_empty());
    assert!(!scan_dsh_sessions_with_health(&root).is_complete());
}

#[test]
fn windows_workspace_probes_ignore_remote_paths_and_dsh_keeps_encoded_ids() {
    use flock_sessiongraph::scan::is_local_workspace_hint;
    for value in [
        r"\\server\share",
        r"\\?\UNC\server\share",
        "//server/share",
        r"/\server/share",
        "C:/project/../other",
        "C:/CON.txt",
        "/foo\0bar",
    ] {
        assert!(!is_local_workspace_hint(value));
    }
    assert!(is_local_workspace_hint("D:/project/local"));
    let dir = tempfile::tempdir().unwrap();
    let session = dir.path().join("workspace/chat~003Aroom");
    fs::create_dir_all(&session).unwrap();
    let log = session.join("session.v4.jsonl.zstd");
    fs::write(&log, b"").unwrap();
    assert_eq!(locate_dsh_session_log(dir.path(), "chat:room"), Some(log));
}
