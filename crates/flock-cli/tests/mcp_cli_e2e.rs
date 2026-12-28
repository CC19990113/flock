//! Exercise the actual CLI parser, serialization and exit status. All overrides
//! are scoped to the child so parallel tests cannot share a home or credentials.
use axum::{
    Json, Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use std::{env, fs, path::Path, process::Output, time::Duration};
use tempfile::TempDir;
use tokio::{net::TcpListener, process::Command, sync::mpsc, time::timeout};

fn flock(root: &Path, url: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_flock"));
    cmd.kill_on_drop(true).env_clear().current_dir(root);
    for var in ["SystemRoot", "WINDIR", "ComSpec", "PATHEXT"] {
        if let Some(value) = env::var_os(var) {
            cmd.env(var, value);
        }
    }
    for var in [
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "PATH",
        "FLOCK_REPO_ROOT",
        "TMP",
        "TEMP",
        "TMPDIR",
    ] {
        cmd.env(var, root);
    }
    cmd.env("FLOCK_HOME", root.join("flock"))
        .env("CODEX_HOME", root.join("codex"))
        .env("NO_PROXY", "*")
        .env("TOKIO_WORKER_THREADS", "2")
        .args(["--url", url]);
    cmd
}

async fn run(cmd: &mut Command, code: i32) -> Output {
    let out = timeout(Duration::from_secs(45), cmd.output())
        .await
        .expect("CLI timeout")
        .unwrap();
    assert_eq!(out.status.code(), Some(code), "{cmd:?} {out:?}");
    out
}

fn parse(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{e}: {out:?}"))
}

#[derive(Debug)]
struct Request {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Value,
}

struct Daemon {
    root: TempDir,
    base: String,
    calls: mpsc::UnboundedReceiver<Request>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Daemon {
    async fn new(status: StatusCode, reply: Value) -> Self {
        Self::routed(move |_| {
            (
                Duration::ZERO,
                (status, Json(reply.clone())).into_response(),
            )
        })
        .await
    }

    async fn routed(
        route: impl Fn(&Uri) -> (Duration, Response) + Clone + Send + Sync + 'static,
    ) -> Self {
        let (tx, calls) = mpsc::unbounded_channel();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, bytes: Bytes| {
                let tx = tx.clone();
                let (delay, response) = route(&uri);
                async move {
                    let body = if bytes.is_empty() {
                        Value::Null
                    } else {
                        serde_json::from_slice(&bytes).unwrap()
                    };
                    tx.send(Request {
                        method,
                        uri,
                        headers,
                        body,
                    })
                    .unwrap();
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    response
                }
            },
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            root: tempfile::tempdir().unwrap(),
            base,
            calls,
            server,
        }
    }

    async fn cli(&self, args: &[&str], json: bool, code: i32) -> Output {
        let mut cmd = flock(self.root.path(), &self.base);
        if json {
            cmd.arg("--json");
        }
        run(cmd.arg("sessiongraph").args(args), code).await
    }

    fn take(&mut self, method: Method, suffix: &str) -> Request {
        let request = self.calls.try_recv().expect("expected an HTTP request");
        assert_eq!(request.method, method);
        assert_eq!(request.uri.path(), format!("/api/v1/sessiongraph/{suffix}"));
        request
    }
}

#[tokio::test]
async fn recall_filters_preserve_absent_true_and_false() {
    let reply = json!({"operation":"recall","cards":[],"total":0});
    let mut daemon = Daemon::new(StatusCode::OK, reply.clone()).await;
    for (flag, expected) in [
        (None, Value::Null),
        (Some("--has-errors"), json!(true)),
        (Some("--has-errors=true"), json!(true)),
        (Some("--has-errors=false"), json!(false)),
    ] {
        let mut args = vec!["recall"];
        args.extend(flag);
        args.extend([
            "迁移",
            "--after",
            "100",
            "--before",
            "200",
            "--kinds",
            "user,assistant",
            "--kinds",
            "tool",
            "--dedupe-by-session=false",
            "--window-before",
            "2",
            "--window-after",
            "3",
            "--depth",
            "4",
            "--max-snippet-chars",
            "64",
        ]);
        assert_eq!(parse(&daemon.cli(&args, true, 0).await), reply);
        let req = daemon.take(Method::POST, "query");
        assert_eq!(req.body.get("has_errors"), Some(&expected));
        let fields = json!({"operation":"recall","query":"迁移","since":100,"until":200,
            "kinds":["user","assistant","tool"],"dedupe_by_session":false,
            "window_before":2,"window_after":3,"depth":4,"max_snippet_chars":64});
        for (key, value) in fields.as_object().unwrap() {
            assert_eq!(&req.body[key], value, "{key}");
        }
    }
}

#[tokio::test]
async fn save_setup_reads_before_sync_and_deduplicates_in_order() {
    let mut daemon = Daemon::new(
        StatusCode::OK,
        json!({"enabled_sources":["dsh","claude","dsh"]}),
    )
    .await;
    for (args, sources) in [
        (
            vec!["index", "--save-setup", "--force"],
            json!(["dsh", "claude"]),
        ),
        (
            vec![
                "index",
                "--save-setup",
                "--force",
                "--source",
                "claude,chatgpt",
                "--source",
                "claude",
            ],
            json!(["claude", "chatgpt"]),
        ),
    ] {
        daemon.cli(&args, true, 0).await;
        daemon.take(Method::GET, "setup");
        let sync = daemon.take(Method::POST, "sync");
        assert_eq!(
            sync.body,
            json!({"sources":sources,"save_setup":true,"force":true})
        );
        assert!(daemon.calls.try_recv().is_err());
    }
}

#[tokio::test]
async fn vault_paths_etags_maintenance_and_workspace_output() {
    let mut daemon = Daemon::new(StatusCode::OK, json!({"notes":[],"total":0})).await;
    let out = daemon
        .cli(
            &["vault", "list", "--type", "project", "--query", "中文 &+#"],
            false,
            0,
        )
        .await;
    assert!(String::from_utf8(out.stdout).unwrap().contains("notes: 0"));
    let list = daemon.take(Method::GET, "vault");
    assert_eq!(
        list.uri.query(),
        Some("type=project&query=%E4%B8%AD%E6%96%87+%26%2B%23")
    );

    let id = "笔记 +#%";
    let etag = "\"revision-7\"";
    daemon
        .cli(
            &[
                "vault",
                "save",
                "--id",
                id,
                "--scope",
                "workspace",
                "--workspace",
                "项目",
                "--type",
                "project",
                "--title",
                "计划",
                "--content",
                "中文🪶",
                "--if-match",
                etag,
            ],
            true,
            0,
        )
        .await;
    let save = daemon.take(Method::POST, "vault");
    assert_eq!(save.headers[header::IF_MATCH], etag);
    assert_eq!(
        save.body,
        json!({"id":id,"scope":"workspace","workspace":"项目","type":"project","title":"计划","content":"中文🪶"})
    );
    daemon
        .cli(
            &[
                "vault",
                "consolidate",
                "--scope",
                "workspace",
                "--workspace",
                "项目",
                "--dry-run",
                "--if-match",
                etag,
            ],
            true,
            0,
        )
        .await;
    let plan = daemon.take(Method::POST, "vault/consolidate");
    assert_eq!(plan.headers[header::IF_MATCH], etag);
    assert_eq!(
        plan.body,
        json!({"scope":"workspace","workspace":"项目","dry_run":true})
    );
    daemon
        .cli(
            &[
                "vault",
                "delete",
                id,
                "--scope",
                "workspace",
                "--if-match",
                etag,
            ],
            true,
            0,
        )
        .await;
    let delete = daemon.take(Method::DELETE, "vault/%E7%AC%94%E8%AE%B0%20%2B%23%25");
    assert_eq!(delete.headers[header::IF_MATCH], etag);
    assert_eq!(delete.uri.query(), Some("scope=workspace"));

    for action in ["quick-check", "vacuum", "prune"] {
        daemon
            .cli(
                &[
                    "maintenance",
                    action,
                    "--days",
                    "14",
                    "--max-mb",
                    "5",
                    "--dry-run",
                ],
                true,
                0,
            )
            .await;
        assert_eq!(
            daemon.take(Method::POST, "maintenance").body,
            json!({"action":action.replace('-',"_"),"days":14,"max_mb":5,"dry_run":true})
        );
    }
    let reply = json!({"context":"中文🪶","tokens":10,"truncated":false});
    let mut daemon = Daemon::new(StatusCode::OK, reply.clone()).await;
    let args = [
        "context",
        "--workspace",
        r"C:\项目 &+#",
        "--budget-tokens",
        "8",
    ];
    let out = daemon.cli(&args, false, 0).await;
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        "context tokens=6 truncated=true\n中文"
    );
    assert_eq!(
        daemon.take(Method::GET, "context").uri.query(),
        Some("workspace=C%3A%5C%E9%A1%B9%E7%9B%AE+%26%2B%23&max_tokens=8")
    );
    assert_eq!(parse(&daemon.cli(&args, true, 0).await), reply);
}

#[tokio::test]
async fn http_errors_and_offline_daemon_have_actionable_diagnostics() {
    for (status, detail, hint) in [
        (StatusCode::NOT_FOUND, "missing endpoint", "daemon version"),
        (
            StatusCode::CONFLICT,
            "concurrent update",
            "concurrent update",
        ),
        (
            StatusCode::PRECONDITION_FAILED,
            "If-Match failed",
            "If-Match failed",
        ),
    ] {
        let reply = json!({"status":status.as_u16(),"error":detail});
        let daemon = Daemon::new(status, reply.clone()).await;
        let out = daemon
            .cli(&["vault", "consolidate", "--dry-run"], true, 1)
            .await;
        assert_eq!(parse(&out), reply);
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(
            err.contains(&format!("HTTP {}", status.as_u16())) && err.contains(hint),
            "{err}"
        );
    }
    let root = tempfile::tempdir().unwrap();
    // Reserve the port without listening so another service cannot claim it.
    let socket = tokio::net::TcpSocket::new_v4().unwrap();
    socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let base = format!("http://{}", socket.local_addr().unwrap());
    let report = parse(&run(flock(root.path(), &base).args(["--json", "doctor"]), 0).await);
    assert_eq!(report["daemon_reachable"], false);
    let daemon_health = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == "daemon_health")
        .unwrap();
    assert_eq!(daemon_health["ok"], false);
    let message = daemon_health["message"].as_str().unwrap();
    assert!(message.contains("offline") || message.contains("timed out"), "{daemon_health}");
    let out = run(
        flock(root.path(), &base).args(["sessiongraph", "--op", "status", "--json"]),
        1,
    )
    .await;
    json_error(&out, "daemon offline");
    let out = run(
        flock(root.path(), &base).args(["sessiongraph", "status"]),
        1,
    )
    .await;
    let err = String::from_utf8(out.stderr).unwrap();
    assert!(
        err.contains("daemon offline") && err.contains("--url"),
        "{err}"
    );
}

fn json_error(out: &Output, hint: &str) {
    let doc = parse(out);
    let message = doc["error"].as_str().expect("JSON error object");
    assert!(message.contains(hint), "{doc}");
}

#[tokio::test]
async fn sessiongraph_json_handles_invalid_responses_and_local_errors_once() {
    for (status, hint) in [
        (StatusCode::BAD_GATEWAY, "HTTP 502"),
        (StatusCode::OK, "Invalid JSON"),
    ] {
        let daemon =
            Daemon::routed(move |_| (Duration::ZERO, (status, "not JSON").into_response())).await;
        json_error(&daemon.cli(&["status"], true, 1).await, hint);
    }

    let mut daemon = Daemon::new(StatusCode::OK, json!({})).await;
    for (args, hint) in [
        (vec!["status", "--source", "  "], "--source"),
        (vec!["index", "--save-setup", "--source", ", ,"], "--source"),
        (
            vec!["index", "--source", "grok,dsh", "--node", "all"],
            "node",
        ),
        (vec!["index", "--save-setup", "--offset", "0"], "offset"),
        (vec!["search", "--save-setup"], "index"),
    ] {
        json_error(&daemon.cli(&args, true, 1).await, hint);
    }
    let clap = daemon.cli(&["event", "--seq", "invalid"], true, 2).await;
    assert!(!clap.stderr.is_empty());
    assert!(daemon.calls.try_recv().is_err());
}

#[tokio::test]
async fn sessiongraph_json_wraps_non_object_http_error_documents() {
    for (body, expected_body) in [
        ("null", Value::Null),
        ("[1,2]", json!([1, 2])),
        ("\"upstream\"", json!("upstream")),
        ("7", json!(7)),
    ] {
        let body = body.to_owned();
        let daemon = Daemon::routed(move |_| {
            (
                Duration::ZERO,
                (StatusCode::BAD_GATEWAY, body.clone()).into_response(),
            )
        })
        .await;
        let out = daemon.cli(&["status"], true, 1).await;
        let document = parse(&out);
        assert!(document.is_object());
        assert_eq!(document["status"], 502);
        assert_eq!(document["body"], expected_body);
        assert!(document["error"].as_str().unwrap().contains("HTTP 502"));
    }

    let daemon = Daemon::routed(|_| {
        (
            Duration::ZERO,
            (StatusCode::BAD_GATEWAY, r#"{"error":"upstream"}"#).into_response(),
        )
    })
    .await;
    let out = daemon.cli(&["status"], true, 1).await;
    assert_eq!(parse(&out), json!({"error":"upstream"}));
}

type FileState = (std::time::SystemTime, u64, Vec<u8>);

fn snapshot(dir: &Path) -> std::collections::BTreeMap<std::path::PathBuf, FileState> {
    let mut files = std::collections::BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let meta = path.metadata().unwrap();
        let bytes = if meta.is_dir() {
            files.extend(snapshot(&path));
            vec![]
        } else if meta.len() > 1024 * 1024 {
            // Keep the WAL sparse. Its size and mtime must not change.
            vec![]
        } else {
            fs::read(&path).unwrap()
        };
        files.insert(path, (meta.modified().unwrap(), meta.len(), bytes));
    }
    files
}

async fn doctor(daemon: &Daemon) -> Value {
    let root = daemon.root.path();
    let before = snapshot(root);
    let mut cmd = flock(root, &daemon.base);
    cmd.env("FLOCK_SQLITE3", root.join("missing-sqlite3"));
    // A completed diagnostic is successful even when individual checks warn.
    let report = parse(&run(cmd.args(["--json", "doctor"]), 0).await);
    assert_eq!(report["daemon_reachable"], true);
    let after = snapshot(root);
    assert!(
        before == after,
        "doctor modified the home: {:?} -> {:?}",
        before.keys(),
        after.keys()
    );
    report
}

fn check(report: &Value, name: &str, ok: bool, hint: &str) {
    let row = report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == name)
        .unwrap();
    assert_eq!(row["ok"], ok, "{row}");
    assert!(row["message"].as_str().unwrap().contains(hint), "{row}");
}

#[tokio::test]
async fn doctor_reports_federation_probe_failures_and_valid_module_states() {
    let ok = StatusCode::OK;
    for (status, body, delay, healthy, hint) in [
        (ok, "null", 0, false, "iroh_module_installed"),
        (ok, "invalid", 0, false, "Invalid JSON"),
        (
            ok,
            r#"{"iroh_module_installed":true}"#,
            0,
            false,
            "config.enabled",
        ),
        (
            ok,
            r#"{"iroh_module_installed":"false"}"#,
            0,
            false,
            "iroh_module_installed",
        ),
        (StatusCode::FORBIDDEN, "forbidden", 0, false, "HTTP 403"),
        (ok, "{}", 15, false, "timed out"),
        (
            ok,
            r#"{"iroh_module_installed":false,"config":{"enabled":false,"iroh_enabled":true},"iroh_online":false}"#,
            0,
            true,
            "not installed",
        ),
        (
            ok,
            r#"{"iroh_module_installed":true,"config":{"enabled":true,"iroh_enabled":true},"iroh_online":true}"#,
            0,
            true,
            "online",
        ),
    ] {
        let mut daemon = Daemon::routed(move |uri| match uri.path() {
            "/healthz" => (Duration::ZERO, ok.into_response()),
            "/api/v1/federation/status" => {
                (Duration::from_secs(delay), (status, body).into_response())
            }
            _ => panic!("unexpected probe {uri}"),
        })
        .await;
        let report = timeout(Duration::from_secs(10), doctor(&daemon))
            .await
            .expect("probe hung");
        check(&report, "federation_iroh", healthy, hint);
        for path in ["/healthz", "/api/v1/federation/status"] {
            let request = daemon.calls.try_recv().unwrap();
            assert_eq!(request.method, Method::GET);
            assert_eq!(request.uri.path(), path);
        }
    }
}

#[tokio::test]
async fn doctor_reports_health_failure_in_isolated_unicode_home() {
    let mut daemon = Daemon::new(StatusCode::SERVICE_UNAVAILABLE, json!({})).await;
    let root = daemon.root.path();
    let home = root.join("诊断 数据");
    fs::create_dir_all(home.join("memory")).unwrap();
    fs::write(home.join("memory/MEMORY.md"), "a\n".repeat(201)).unwrap();
    let before = snapshot(root);
    let mut cmd = flock(root, &daemon.base);
    cmd.env("FLOCK_HOME", &home).env("RUST_LOG", "debug");
    let report = parse(&run(cmd.args(["doctor", "--json"]), 0).await);
    assert_eq!(report["daemon_reachable"], false);
    check(&report, "daemon_health", false, "HTTP 503");
    check(&report, "memory_index", false, "201 lines");
    assert!(before == snapshot(root));
    assert_eq!(daemon.calls.try_recv().unwrap().uri.path(), "/healthz");
    assert!(daemon.calls.try_recv().is_err());
}

#[tokio::test]
async fn doctor_distinguishes_fresh_missing_and_unreadable_storage() {
    let daemon = Daemon::new(StatusCode::OK, json!({})).await;
    let home = daemon.root.path().join("flock");
    let report = doctor(&daemon).await;
    check(&report, "federation_iroh", false, "iroh_module_installed");
    check(&report, "sessiongraph_db", true, "sessiongraph.db missing");
    check(&report, "memory_index", true, "missing");
    check(&report, "sessiongraph_sync", true, "unknown");
    assert!(!home.exists());

    let legacy = home.join("sessiongraph");
    fs::create_dir_all(&legacy).unwrap();
    check(
        &doctor(&daemon).await,
        "sessiongraph_db",
        false,
        "index.db missing",
    );
    fs::create_dir(legacy.join("index.db")).unwrap();
    let report = doctor(&daemon).await;
    check(&report, "sessiongraph_db", false, "unreadable");
    check(
        &report,
        "sessiongraph_quick_check",
        true,
        "index.db unavailable",
    );
    check(&report, "sessiongraph_schema", true, "Skipped");
}

#[tokio::test]
async fn doctor_warns_without_sqlite_and_preserves_every_source() {
    let daemon = Daemon::new(StatusCode::OK, json!({})).await;
    let home = daemon.root.path().join("flock");
    fs::create_dir_all(home.join("sessiongraph")).unwrap();
    fs::create_dir_all(home.join("memory")).unwrap();
    fs::write(home.join("sessiongraph.db"), b"unavailable SQL probe").unwrap();
    fs::write(
        home.join("sessiongraph/sync-status.json"),
        br#"{"last_success_at":"2000-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    let index = home.join("memory/MEMORY.md");
    fs::write(&index, "a\n".repeat(201)).unwrap();
    let wal = fs::File::create(home.join("sessiongraph.db-wal")).unwrap();
    wal.set_len(64 * 1024 * 1024 + 1).unwrap();
    let report = doctor(&daemon).await;
    check(&report, "sessiongraph_db", true, "sessiongraph.db readable");
    check(&report, "sessiongraph_wal", false, "sessiongraph.db-wal");
    check(&report, "sessiongraph_wal", false, "> 64 MiB");
    check(&report, "sessiongraph_sync", false, "> 24h");
    check(&report, "memory_index", false, "201 lines");
    for name in ["sessiongraph_schema", "sessiongraph_quick_check"] {
        check(&report, name, false, "sqlite3 unavailable");
    }
    fs::write(&index, "中".repeat(8333) + "ab").unwrap();
    wal.set_len(64 * 1024 * 1024).unwrap();
    let report = doctor(&daemon).await;
    check(&report, "memory_index", false, "25001 bytes");
    check(&report, "sessiongraph_wal", true, "67108864 bytes");
}
