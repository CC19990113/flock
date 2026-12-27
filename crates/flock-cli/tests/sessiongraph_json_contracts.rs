//! Exercise clap, the real HTTP client and the --json renderer as one process.
//! Cargo only provides CARGO_BIN_EXE_flock to integration tests in this package.
use std::time::Duration;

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
    let cases: &[(&[&str], &str, Value)] = &[
        (
            &["search", "迁移"],
            "query",
            json!({
                "operation":"search","hits":[{"sessionId":"one","snippet":"迁移"}],
                "nodeId":"local","total":1,"truncated":false,"queryTruncated":false,"candidateCapped":false
            }),
        ),
        (
            &["recall", "迁移"],
            "query",
            json!({
                "operation":"recall","cards":[{"sessionId":"one","startSeq":1,"endSeq":3}],
                "total":1,"truncated":false,"degraded":true,"nodeId":"local",
                "vectorStatus":"model_mismatch","degradedReason":"missing or incompatible embedder_dim",
                "candidateCapped":false,"queryTruncated":false
            }),
        ),
        (
            &["status"],
            "query",
            json!({
                "operation":"status","indexed":true,"schemaVersion":7,"bySource":[],"sessions":1,"nodeId":"local"
            }),
        ),
        (
            &["vault", "list"],
            "vault",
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

    for &(args, path, ref document) in cases {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let response = document.clone();
        let app =
            Router::new().fallback(move |method: Method, uri: Uri, bytes: Bytes| async move {
                assert_eq!(uri.path(), format!("/api/v1/sessiongraph/{path}"));
                match path {
                    "query" => {
                        assert_eq!(method, Method::POST);
                        let request: Value = serde_json::from_slice(&bytes).unwrap();
                        assert_eq!(request["operation"], response["operation"]);
                        if request["operation"] != "status" {
                            assert_eq!(request["query"], "迁移");
                        }
                    }
                    "maintenance" => {
                        assert_eq!(method, Method::POST);
                        let request: Value = serde_json::from_slice(&bytes).unwrap();
                        assert_eq!(request["dry_run"], true);
                        assert_eq!(request["action"], "quick_check");
                    }
                    "context" => {
                        assert_eq!(method, Method::GET);
                        assert_eq!(uri.query(), Some("workspace=demo&max_tokens=77"));
                    }
                    "vault" => assert_eq!(method, Method::GET),
                    _ => unreachable!(),
                }
                Json(response)
            });
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut command = Command::new(env!("CARGO_BIN_EXE_flock"));
        command
            .env_clear()
            .current_dir(home.path())
            .kill_on_drop(true);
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
            command.env(name, home.path());
        }
        let result = timeout(
            Duration::from_secs(15),
            command
                .args(["--url", &url, "sessiongraph"])
                .args(args)
                .arg("--json")
                .output(),
        )
        .await
        .expect("CLI timed out")
        .unwrap();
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
