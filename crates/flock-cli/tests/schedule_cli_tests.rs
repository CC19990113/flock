//! Exercise the real CLI against an isolated Hub and home directory.
use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, Method, StatusCode, Uri, header},
};
use serde_json::{Value, json};
use std::{env, process::Output, time::Duration};
use tempfile::TempDir;
use tokio::{net::TcpListener, process::Command, sync::mpsc, time::timeout};

#[derive(Debug)]
struct Request {
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
}

struct Hub {
    root: TempDir,
    url: String,
    requests: mpsc::UnboundedReceiver<Request>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Hub {
    async fn new(payload: &Value) -> Self {
        Self::respond(StatusCode::OK, payload.to_string()).await
    }

    async fn respond(status: StatusCode, response: String) -> Self {
        let (tx, requests) = mpsc::unbounded_channel();
        let app = Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| async move {
                tx.send(Request {
                    method,
                    uri,
                    headers,
                    body,
                })
                .unwrap();
                let mut headers = HeaderMap::new();
                if status.is_redirection() {
                    headers.insert(header::LOCATION, "/redirected".parse().unwrap());
                }
                (status, headers, response)
            },
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            root: tempfile::tempdir().unwrap(),
            url,
            requests,
            server,
        }
    }

    fn command(&self, args: &[&str], json: bool) -> Command {
        let root = self.root.path();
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
            .args(["--url", &self.url]);
        if json {
            cmd.arg("--json");
        }
        cmd.arg("schedule").args(args);
        cmd
    }

    fn take(&mut self, method: Method, suffix: &str, body: Option<Value>) -> HeaderMap {
        let req = self.requests.try_recv().expect("missing HTTP request");
        assert_eq!(req.method, method);
        assert_eq!(req.uri.to_string(), format!("/api/v1/schedules{suffix}"));
        if let Some(expected) = body {
            assert_eq!(req.headers[header::CONTENT_TYPE], "application/json");
            assert_eq!(
                serde_json::from_slice::<Value>(&req.body).unwrap(),
                expected
            );
        } else {
            assert!(req.body.is_empty());
        }
        assert!(self.requests.is_empty());
        req.headers
    }
}

async fn run(cmd: &mut Command) -> Output {
    timeout(Duration::from_secs(30), cmd.output())
        .await
        .expect("CLI timeout")
        .unwrap()
}

async fn expect_json(cmd: &mut Command, expected: &Value) {
    let out = run(cmd).await;
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim_end(),
        serde_json::to_string_pretty(expected).unwrap()
    );
}

#[tokio::test]
async fn list_preserves_wrapped_and_bare_json_with_unknown_fields() {
    for reply in [
        json!({"schedules": [], "revision": 7}),
        json!([{"future": true}]),
    ] {
        let mut hub = Hub::new(&reply).await;
        expect_json(&mut hub.command(&["list"], true), &reply).await;
        let headers = hub.take(Method::GET, "", None);
        assert!(!headers.contains_key(header::AUTHORIZATION));
    }
}

#[tokio::test]
async fn id_commands_use_exact_methods_bodies_and_query_strings() {
    for (args, method, suffix, body, reply) in [
        (
            vec!["get", "s/1 ?#%"],
            Method::GET,
            "/s%2F1%20%3F%23%25",
            None,
            json!({"schedule": {"id":"s/1 ?#%"}, "recent_runs": []}),
        ),
        (
            vec!["enable", "s1"],
            Method::PATCH,
            "/s1",
            Some(json!({"enabled":true})),
            json!({"id":"s1", "enabled": true}),
        ),
        (
            vec!["disable", "s1"],
            Method::PATCH,
            "/s1",
            Some(json!({"enabled":false})),
            json!({"id":"s1", "enabled": false}),
        ),
        (
            vec!["delete", "s1"],
            Method::DELETE,
            "/s1",
            None,
            json!({"deleted":true,"id":"s1"}),
        ),
        (
            vec!["run", "s1"],
            Method::POST,
            "/s1/run",
            None,
            json!({"schedule":{"id":"s1"}, "run":{"status":"succeeded"}}),
        ),
        (
            vec!["runs", "s1"],
            Method::GET,
            "/s1/runs?limit=50",
            None,
            json!({"runs":[]}),
        ),
        (
            vec!["runs", "s1", "--limit", "7"],
            Method::GET,
            "/s1/runs?limit=7",
            None,
            json!({"runs":[{"id":"r1"}]}),
        ),
    ] {
        let mut hub = Hub::new(&reply).await;
        expect_json(&mut hub.command(&args, true), &reply).await;
        hub.take(method, suffix, body);
    }
}

#[tokio::test]
async fn auth_uses_home_file_with_environment_override() {
    let reply = json!({"schedules":[]});
    let mut hub = Hub::new(&reply).await;
    let home = hub.root.path().join("flock");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("admin.token"), "dummy-cli-file-auth\n").unwrap();

    expect_json(&mut hub.command(&["list"], true), &reply).await;
    let headers = hub.take(Method::GET, "", None);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer dummy-cli-file-auth");

    expect_json(
        hub.command(&["list"], true)
            .env("FLOCK_ADMIN_TOKEN", "dummy-cli-test-auth"),
        &reply,
    )
    .await;
    let headers = hub.take(Method::GET, "", None);
    assert_eq!(headers[header::AUTHORIZATION], "Bearer dummy-cli-test-auth");
}

#[tokio::test]
async fn create_preserves_route_order_strategies_and_cwd() {
    use flock_core::{SessionStrategy, TargetRoute};

    let reply = json!({"id":"daily","enabled":false});
    let mut hub = Hub::new(&reply).await;
    let args = [
        "create",
        "--name",
        "Morning",
        "--prompt",
        "Review the queue",
        "--cron",
        "0 9 * * *",
        "--tz",
        "-05:00",
        "--target",
        "chatgpt:auto",
        "--target",
        "antigravity:new:/repo",
        "--target",
        "chatgpt:existing:sid-1",
        "--target",
        "chatgpt:existing:team:sid-2:fallback",
        "--target",
        "antigravity:new",
        "--target",
        r"chatgpt:new:C:\repo",
        "--target",
        "win:chatgpt:existing:org:sid:fallback",
        "--target",
        "chong-macbook-pro:chatgpt:auto",
        "--room-mode",
        "new-room-per-run",
        "--room-id",
        "r1",
        "--cwd",
        "/repo",
        "--disabled",
    ];
    expect_json(&mut hub.command(&args, true), &reply).await;

    let route = |peer: &str, session_strategy| TargetRoute {
        peer_id: peer.into(),
        session_strategy,
        model: None,
    };
    let targets = [
        route("chatgpt", SessionStrategy::Auto),
        route(
            "antigravity",
            SessionStrategy::New {
                title: None,
                cwd: Some("/repo".into()),
            },
        ),
        route(
            "chatgpt",
            SessionStrategy::Existing {
                session_id: "sid-1".into(),
                fallback_to_new: false,
            },
        ),
        route(
            "chatgpt",
            SessionStrategy::Existing {
                session_id: "team:sid-2".into(),
                fallback_to_new: true,
            },
        ),
        route(
            "antigravity",
            SessionStrategy::New {
                title: None,
                cwd: None,
            },
        ),
        route(
            "chatgpt",
            SessionStrategy::New {
                title: None,
                cwd: Some(r"C:\repo".into()),
            },
        ),
        route(
            "win:chatgpt",
            SessionStrategy::Existing {
                session_id: "org:sid".into(),
                fallback_to_new: true,
            },
        ),
        route("chong-macbook-pro:chatgpt", SessionStrategy::Auto),
    ];
    hub.take(
        Method::POST,
        "",
        Some(json!({
            "name":"Morning","prompt":"Review the queue","enabled":false,
            "trigger":{"kind":"cron","expr":"0 9 * * *","timezone":"-05:00"},
            "targets":targets,"room_mode":"new_room_per_run","room_id":"r1","default_cwd":"/repo"
        })),
    );
}

#[tokio::test]
async fn create_defaults_to_enabled_and_converts_once_to_milliseconds() {
    let reply = json!({"id":"once"});
    let mut hub = Hub::new(&reply).await;
    for when in ["1735689600000", "2025-01-01T08:00:00+08:00"] {
        let args = [
            "create",
            "--name",
            "Once",
            "--prompt",
            "Check",
            "--target",
            "chatgpt:auto",
            "--at",
            when,
        ];
        expect_json(&mut hub.command(&args, true), &reply).await;
        hub.take(Method::POST, "", Some(json!({
            "name":"Once","prompt":"Check","enabled":true,
            "trigger":{"kind":"once","run_at_ms":1735689600000_i64},
            "targets":[{"peer_id":"chatgpt", "session_strategy":flock_core::SessionStrategy::Auto}],
            "room_mode":"reuse_bound_room","room_id":null,"default_cwd":null
        })));
    }
}

#[tokio::test]
async fn update_replaces_targets_and_only_sends_changed_fields() {
    let reply = json!({"id":"s1","revision":2});
    let mut hub = Hub::new(&reply).await;
    let args = [
        "update",
        "s1",
        "--name",
        "Renamed",
        "--prompt",
        "Retry",
        "--disabled",
        "--target",
        "a:auto",
        "--target",
        "b:auto",
        "--every-secs",
        "10",
        "--room-mode",
        "reuse_bound_room",
        "--clear-room-id",
        "--clear-cwd",
    ];
    expect_json(&mut hub.command(&args, true), &reply).await;
    hub.take(
        Method::PATCH,
        "/s1",
        Some(json!({
            "name":"Renamed","prompt":"Retry","enabled":false,
            "targets":[
                {"peer_id":"a", "session_strategy":flock_core::SessionStrategy::Auto},
                {"peer_id":"b", "session_strategy":flock_core::SessionStrategy::Auto}
            ],
            "trigger":{"kind":"interval","every_secs":10},
            "room_mode":"reuse_bound_room","clear_room_id":true,"clear_default_cwd":true
        })),
    );

    let args = [
        "update",
        "s1",
        "--enabled",
        "--room-id",
        "r2",
        "--cwd",
        "/new",
        "--room-mode",
        "new_room_per_run",
    ];
    expect_json(&mut hub.command(&args, true), &reply).await;
    hub.take(
        Method::PATCH,
        "/s1",
        Some(json!({
            "enabled":true,"room_id":"r2","default_cwd":"/new","room_mode":"new_room_per_run"
        })),
    );

    let args = ["update", "s1", "--cron", "15 2 * * *", "--tz", "UTC"];
    expect_json(&mut hub.command(&args, true), &reply).await;
    hub.take(
        Method::PATCH,
        "/s1",
        Some(json!({"trigger":{"kind":"cron","expr":"15 2 * * *","timezone":"UTC"}})),
    );

    let args = ["update", "s1", "--cron", "15 2 * * *", "--tz", "-05:00"];
    expect_json(&mut hub.command(&args, true), &reply).await;
    hub.take(
        Method::PATCH,
        "/s1",
        Some(json!({"trigger":{"kind":"cron","expr":"15 2 * * *","timezone":"-05:00"}})),
    );
}

#[tokio::test]
async fn invalid_arguments_never_contact_the_hub() {
    let hub = Hub::new(&json!({})).await;
    let create = ["create", "--name", "N", "--prompt", "P"];
    for (prefix, extra, hint) in [
        (&create[..], vec!["--every-secs", "10"], "--target"),
        (&create[..], vec!["--target", "a:auto"], "--cron"),
        (
            &create[..],
            vec!["--target", "a:other", "--at", "0"],
            "peer:auto",
        ),
        (
            &create[..],
            vec!["--target", "a:auto", "--at", ""],
            "RFC3339",
        ),
        (
            &create[..],
            vec!["--target", "a:auto", "--at", "-1"],
            "timestamp",
        ),
        (
            &create[..],
            vec!["--target", "a:auto", "--every-secs", "5"],
            "at least 10",
        ),
        (
            &create[..],
            vec!["--target", "a:auto", "--at", "0", "--cron", "0 9 * * *"],
            "--cron",
        ),
        (
            &create[..],
            vec!["--target", "a:auto", "--every-secs", "10", "--tz", "UTC"],
            "--cron",
        ),
        (&["update", "s1"][..], vec![], "at least one field"),
        (&["update", "s1"][..], vec!["--tz", "UTC"], "--cron"),
        (
            &["update", "s1"][..],
            vec!["--at", "0", "--tz", "-05:00"],
            "--cron",
        ),
        (
            &["update", "s1"][..],
            vec!["--room-id", "r", "--clear-room-id"],
            "--clear-room-id",
        ),
        (
            &["update", "s1"][..],
            vec!["--cwd", "/repo", "--clear-cwd"],
            "--clear-cwd",
        ),
        (
            &["update", "s1"][..],
            vec!["--enabled", "--disabled"],
            "--disabled",
        ),
        (
            &["update", "s1"][..],
            vec!["--every-secs", "10", "--at", "1"],
            "--at",
        ),
        (
            &["update", "s1"][..],
            vec!["--every-secs", "5"],
            "at least 10",
        ),
        (&["update", "s1"][..], vec!["--prompt", " "], "prompt"),
        (
            &["update", "s1"][..],
            vec!["--target", "a:existing::fallback"],
            "session ID",
        ),
        (&["update", "s1"][..], vec!["--target", "a:new:"], "cwd"),
        (
            &["update", "s1"][..],
            vec!["--room-mode", "invalid"],
            "reuse_bound_room",
        ),
        (&["runs", "s1"][..], vec!["--limit", "0"], "--limit"),
        (&["get", ".."][..], vec![], "invalid schedule ID"),
    ] {
        let args = [prefix, &extra].concat();
        let out = run(&mut hub.command(&args, true)).await;
        assert!(!out.status.success(), "{args:?} {out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(hint),
            "{args:?} {out:?}"
        );
        assert!(hub.requests.is_empty(), "{args:?}");
    }
}

#[tokio::test]
async fn hub_errors_preserve_status_body_and_hints() {
    for (status, body, hint) in [
        (
            StatusCode::TEMPORARY_REDIRECT,
            "do not follow",
            "Hub schedule API",
        ),
        (
            StatusCode::UNAUTHORIZED,
            r#"{"error":"login required"}"#,
            "FLOCK_ADMIN_TOKEN",
        ),
        (StatusCode::FORBIDDEN, "denied", "admin.token"),
        (StatusCode::NOT_FOUND, "missing id", "flock schedule list"),
        (StatusCode::BAD_REQUEST, "bad task", "validation"),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "bad trigger",
            "validation",
        ),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "upstream unavailable",
            "Hub schedule API",
        ),
    ] {
        let mut hub = Hub::respond(status, body.into()).await;
        let out = run(&mut hub.command(&["get", "s1"], true)).await;
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        let stderr = String::from_utf8(out.stderr).unwrap();
        for expected in [status.as_str(), body, hint] {
            assert!(
                stderr.contains(expected),
                "missing {expected:?} in {stderr:?}"
            );
        }
        hub.take(Method::GET, "/s1", None);
    }
}

#[tokio::test]
async fn error_body_cap_does_not_split_utf8() {
    let prefix = "x".repeat(4095);
    let hub = Hub::respond(StatusCode::BAD_GATEWAY, format!("{prefix}日truncated")).await;
    let out = run(&mut hub.command(&["list"], false)).await;
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("502") && stderr.contains(&prefix));
    assert!(!stderr.contains(['日', '\u{fffd}']) && !stderr.contains("truncated"));
}

#[tokio::test]
async fn human_output_shows_schedule_and_run_details() {
    let task = json!({
        "id":"s1","name":"Daily review","prompt":"Review the queue","enabled":true,
        "trigger":{"kind":"interval","every_secs":60},
        "targets":[{"peer_id":"chatgpt","session_strategy":flock_core::SessionStrategy::Existing {
            session_id:"sid-1".into(),fallback_to_new:true
        }}],
        "room_mode":"reuse_bound_room","room_id":"room-1","default_cwd":"/repo",
        "next_run_at":1735689600000_i64,"last_run_status":"partial","run_count":4,
        "created_at":1,"updated_at":2
    });
    let record = json!({
        "id":"r1","schedule_id":"s1","triggered_at":1735689600000_i64,"manual":true,
        "status":"partial","target_count":2,"dispatched_count":1,
        "room_id":"room-1","error":"one peer offline"
    });
    let mut last_task = task.clone();
    last_task["last_room_id"] = json!("last-room");
    last_task["last_message_id"] = json!("last-message");
    for (args, reply, fragments) in [
        (
            vec!["list"],
            json!({"schedules":[task]}),
            vec![
                "ID",
                "Daily review",
                "60s",
                "reuse_bound_room",
                "2025-01-01",
                "partial",
                "4",
            ],
        ),
        (vec!["list"], json!([task]), vec!["Daily review", "TARGETS"]),
        (vec!["list"], json!({"schedules":[]}), vec!["No schedules"]),
        (
            vec!["get", "s1"],
            json!({"schedule":last_task,"recent_runs":[record]}),
            vec![
                "Daily review",
                "Review the queue",
                "chatgpt:existing:sid-1:fallback",
                "/repo",
                "Last room  last-room",
                "Last msg   last-message",
                "Recent runs",
                "r1",
                "partial",
                "one peer offline",
            ],
        ),
        (
            vec!["run", "s1"],
            json!({"schedule":task,"run":record}),
            vec!["Daily review", "r1", "partial", "1/2", "room-1"],
        ),
        (
            vec!["runs", "s1"],
            json!({"runs":[record]}),
            vec!["2025-01-01", "manual", "partial", "1/2", "one peer offline"],
        ),
        (vec!["runs", "s1"], json!({"runs":[]}), vec!["No runs"]),
        (
            vec!["enable", "s1"],
            task.clone(),
            vec!["Enabled", "Daily review", "60s", "partial"],
        ),
        (
            vec!["delete", "s1"],
            json!({"deleted":true,"id":"s1"}),
            vec!["Deleted", "s1"],
        ),
    ] {
        let hub = Hub::new(&reply).await;
        let out = run(&mut hub.command(&args, false)).await;
        assert!(out.status.success(), "{args:?} {out:?}");
        let stdout = String::from_utf8(out.stdout).unwrap();
        for fragment in fragments {
            assert!(
                stdout.contains(fragment),
                "missing {fragment:?} in {stdout:?}"
            );
        }
    }
}
