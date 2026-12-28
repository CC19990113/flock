//! Exercise clap, the real HTTP client and the --json renderer as one process.
//! Cargo only provides CARGO_BIN_EXE_flock to integration tests in this package.
use std::{path::Path, process::Output, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    http::{Method, Uri},
};
use flock_hub::memory_v2::{
    ContextResponse, MaintenanceReport, MaintenanceRequest, MemoryVaultSnapshot,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, process::Command, time::timeout};

#[tokio::test]
async fn sessiongraph_json_preserves_the_http_document_for_every_command_family() {
    let home = tempfile::tempdir().unwrap();
    let cases: &[(&[&str], &str, Value, Value)] = &[
        (
            &["search", "迁移"],
            "query",
            json!({"query":"迁移","source":null}),
            json!({
                "operation":"search","hits":[{"sessionId":"one","snippet":"迁移"}],
                "nodeId":"local","total":1,"truncated":false,"queryTruncated":false,"candidateCapped":false
            }),
        ),
        (
            &["recall", "迁移"],
            "query",
            json!({"query":"迁移","has_errors":null}),
            json!({
                "operation":"recall","cards":[{"sessionId":"one","startSeq":1,"endSeq":3}],
                "total":1,"truncated":false,"degraded":true,"nodeId":"local",
                "vectorStatus":"model_mismatch","degradedReason":"missing or incompatible embedder_dim",
                "candidateCapped":false,"queryTruncated":false
            }),
        ),
        (
            &[
                "session",
                "--session",
                "one",
                "--before-seq",
                "7",
                "--no-fold-tools",
            ],
            "query",
            json!({"session_id":"one","before_seq":7,"fold_tools":false}),
            json!({
                "operation":"session","session":{"sessionId":"one","title":null},
                "entries":[{"seq":6,"text":"中文","toolSummary":{"extra":null}}],
                "nextSeq":null,"future":{"nested":[1,null,false]}
            }),
        ),
        (
            &["event", "--session", "one", "--seq", "2"],
            "query",
            json!({"session_id":"one","seq":2}),
            json!({"operation":"event","event":{"seq":2,"kind":"user","text":"原文"}}),
        ),
        (
            &["trace", "--session", "one", "--depth", "2"],
            "query",
            json!({"session_id":"one","depth":2}),
            json!({"operation":"trace","links":[{"from":"one","to":"two"}]}),
        ),
        (
            &["timeline", "--after", "101", "--limit", "2"],
            "query",
            json!({"since":101,"limit":2}),
            json!({"operation":"timeline","sessions":[],"nextOffset":null}),
        ),
        (
            &["workspaces", "--node", "all"],
            "query",
            json!({"node":"all"}),
            json!({"operation":"workspaces","workspaces":[{"path":"/tmp/中文 项目"}]}),
        ),
        (
            &["touched", "file.rs", "--workspace", "/tmp/中文 项目"],
            "query",
            json!({"query":"file.rs","workspace":"/tmp/中文 项目"}),
            json!({"operation":"touched","files":["file.rs"]}),
        ),
        (
            &["index", "--source", " dsh ", "--force"],
            "query",
            json!({"source":"dsh","force":true}),
            json!({"operation":"index","started":true,"indexed":false}),
        ),
        (
            &["status"],
            "query",
            json!({"query":null,"force":false}),
            json!({
                "operation":"status","indexed":true,"schemaVersion":7,"bySource":[],"sessions":1,"nodeId":"local"
            }),
        ),
        (
            &["vault", "list"],
            "vault",
            Value::Null,
            json!(MemoryVaultSnapshot {
                notes: vec![],
                total: 0,
                etag: "revision".into(),
                index_lines: 0,
                index_bytes: 0,
                staleness_days: 30,
                stale: false,
                memory_md: String::new(),
                warnings: vec![]
            }),
        ),
        (
            &["context", "--workspace", "demo", "--max-tokens", "77"],
            "context",
            json!("workspace=demo&max_tokens=77"),
            json!(ContextResponse {
                context: "中文".into(),
                note_ids: vec!["one".into()],
                tokens: 6,
                truncated: false
            }),
        ),
        (
            &["maintenance", "quick-check", "--dry-run"],
            "maintenance",
            json!({"dry_run":true,"action":"quick_check"}),
            json!(MaintenanceReport {
                ok: true,
                status: "dry_run".into(),
                details: "preview".into(),
                warnings: vec![],
                request: MaintenanceRequest {
                    action: "quick_check".into(),
                    days: None,
                    max_mb: None,
                    dry_run: true
                }
            }),
        ),
    ];

    for &(args, path, ref expected, ref document) in cases {
        let expected = expected.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let response = document.clone();
        let app =
            Router::new().fallback(move |method: Method, uri: Uri, bytes: Bytes| async move {
                assert_eq!(uri.path(), format!("/api/v1/sessiongraph/{path}"));
                match path {
                    "query" | "maintenance" => {
                        assert_eq!(method, Method::POST);
                        let request: Value = serde_json::from_slice(&bytes).unwrap();
                        if path == "query" {
                            assert_eq!(request["operation"], response["operation"]);
                        }
                        for (key, value) in expected.as_object().unwrap() {
                            assert_eq!(request.get(key), Some(value), "{key}");
                        }
                    }
                    "context" | "vault" => {
                        assert_eq!(method, Method::GET);
                        assert_eq!(uri.query(), expected.as_str());
                    }
                    _ => unreachable!(),
                }
                Json(response)
            });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = invoke(home.path(), &url, args, true).await;
        if path == "query" {
            let legacy = [&["--op"][..], args].concat();
            let out = invoke(home.path(), &url, &legacy, true).await;
            assert!(out.status.success(), "{legacy:?} {out:?}");
            assert_eq!(
                serde_json::from_slice::<Value>(&out.stdout).unwrap(),
                *document
            );
        }
        if args[0] == "recall" {
            let out = invoke(home.path(), &url, args, false).await;
            assert!(out.status.success());
            let text = String::from_utf8(out.stdout).unwrap();
            for field in [
                "degradedReason=missing or incompatible embedder_dim",
                "queryTruncated=false",
                "candidateCapped=false",
            ] {
                assert!(text.contains(field), "{text}");
            }
        }
        server.abort();
        assert!(
            result.status.success(),
            "{args:?} {:?} {}",
            result.status.code(),
            String::from_utf8_lossy(&result.stderr)
        );
        let actual: Value =
            serde_json::from_slice(&result.stdout).expect("one JSON document on stdout");
        // Also pin wire names independently of the DTOs used by the stub.
        match args[0] {
            "search" => assert_eq!(actual["hits"][0]["snippet"], "迁移"),
            "recall" => {
                assert_eq!(actual["cards"][0]["startSeq"], 1);
                assert_eq!(actual["vectorStatus"], "model_mismatch");
            }
            "session" => {
                assert_eq!(actual.get("nextSeq"), Some(&Value::Null));
                assert!(actual.get("prevSeq").is_none());
                assert_eq!(actual["future"]["nested"], json!([1, null, false]));
            }
            "event" | "trace" | "timeline" | "workspaces" | "touched" | "index" => {
                assert_eq!(actual["operation"], args[0]);
            }
            "status" => assert_eq!(actual["schemaVersion"], 7),
            "vault" => {
                assert_eq!(actual["indexBytes"], 0);
                assert_eq!(actual["indexLines"], 0);
                assert_eq!(actual["staleness_days"], 30);
            }
            "context" => {
                assert_eq!(actual["note_ids"], json!(["one"]));
                assert_eq!(actual["tokens"], 6);
            }
            "maintenance" => {
                assert_eq!(actual["action"], "quick_check");
                assert_eq!(actual["dry_run"], true);
            }
            _ => unreachable!(),
        }
        assert_eq!(&actual, document, "{args:?}");
    }
}

async fn invoke(home: &Path, url: &str, args: &[&str], json: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_flock"));
    command.env_clear().current_dir(home).kill_on_drop(true);
    for name in ["SystemRoot", "WINDIR", "PATH"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    for name in [
        "HOME",
        "USERPROFILE",
        "FLOCK_HOME",
        "XDG_CONFIG_HOME",
        "LOCALAPPDATA",
        "APPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
    ] {
        command.env(name, home);
    }
    command.args(["--url", url, "sessiongraph"]).args(args);
    if json {
        command.env("RUST_LOG", "debug").arg("--json");
    }
    timeout(Duration::from_secs(15), command.output())
        .await
        .expect("CLI timed out")
        .unwrap()
}
