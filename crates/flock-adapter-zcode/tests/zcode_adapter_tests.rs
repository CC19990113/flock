use flock_adapter_zcode::{
    ZCODE_HARNESS_ID, ZCODE_MCP_KEY_PATH, ZCODE_PEER_ID, ZCODE_SESSIONGRAPH_SOURCE_ID,
    ZCodeAssetProvider, ZCodeCliCommand, ZCodeCliMode, ZCodeInstallerAdapter, ZCodeLayout,
    ZCodeRuntimeAdapter, ZCodeSessionScanner, ZCodeStreamParser, build_zcode_args,
    classify_zcode_processes, is_bundled_electron_executable, read_zcode_db_snapshot,
    read_zcode_session_data, resolve_bundle_resources_from_root, run_zcode_cli,
};
use flock_assets::{AssetPaths, HarnessAssetProvider, McpTransport};
use flock_core::{
    AdapterDispatchRequest, AdapterRoutingContext, DispatchPreference, HarnessRuntimeAdapter,
    HarnessTarget, PeerEndpoint, PeerPermissions, PeerProfile, RunState, SessionFilter,
    SessionStrategy, StreamDeltaKind,
};
use flock_installer::{HarnessInstallerAdapter, InstallerPaths};
use flock_sessiongraph::{
    DiscoveredPayload, ParseLimits, SessionGraphConfig, SessionSourceScanner, WorkRecordRequest,
    WorkStepKind,
};
use flock_store::FlockStore;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use tempfile::TempDir;

struct Sandbox {
    _tmp: TempDir,
    layout: ZCodeLayout,
    installer: InstallerPaths,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let zcode_home = home.join(".zcode");
        let flock_home = home.join(".config").join("flock");
        let dsh_home = home.join(".dsh");
        let gemini_home = home.join(".gemini");
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&flock_home).unwrap();
        fs::create_dir_all(&dsh_home).unwrap();
        fs::create_dir_all(&gemini_home).unwrap();
        fs::create_dir_all(&repo_root).unwrap();

        let installer = InstallerPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            dsh_home,
            gemini_home,
            repo_root,
        );
        let layout = ZCodeLayout::from_roots_full(home, zcode_home, flock_home, None);
        Self {
            _tmp: tmp,
            layout,
            installer,
        }
    }
}

fn write_test_executable(path: &Path, contents: impl AsRef<[u8]>) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn seed_sample_zcode_db(db_path: &Path) {
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE session (
            id TEXT PRIMARY KEY,
            project_id TEXT NOT NULL,
            workspace_id TEXT,
            parent_id TEXT,
            slug TEXT NOT NULL,
            directory TEXT NOT NULL,
            path TEXT,
            title TEXT NOT NULL,
            version TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            time_deleted INTEGER,
            task_type TEXT NOT NULL DEFAULT 'interactive',
            owner_project_path TEXT
        );
        CREATE TABLE message (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT NOT NULL,
            sequence INTEGER
        );
        CREATE TABLE part (
            id TEXT PRIMARY KEY,
            message_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT NOT NULL,
            sequence INTEGER
        );
        "#,
    )
    .unwrap();

    // Active session
    conn.execute(
        "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated, time_deleted)
         VALUES (?1, 'proj1', 'slug1', '/tmp/ws-alpha', 'Fix ZCode parser', '1', 1797217000000, 1797217050000, NULL)",
        ["sess_active_1"],
    )
    .unwrap();

    // Deleted session (must be excluded)
    conn.execute(
        "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated, time_deleted)
         VALUES (?1, 'proj1', 'slug2', '/tmp/ws-alpha', 'Deleted Session', '1', 1797216000000, 1797216000000, 1797216999000)",
        ["sess_deleted_1"],
    )
    .unwrap();

    // Hidden model-only runtime message (must be excluded)
    conn.execute(
        "INSERT INTO message VALUES ('msg_hidden', 'sess_active_1', 1797217000500, 1797217000500, ?1, 0)",
        [r#"{"role":"user","metadata":{"visibility":"model-only","runtimeMessage":{"source":"model"}}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p_hidden', 'msg_hidden', 'sess_active_1', 1797217000500, 1797217000500, ?1, 0)",
        [r#"{"type":"text","text":"INTERNAL MODEL PROMPT DO NOT INDEX"}"#],
    )
    .unwrap();

    // Real user message with one real text part and one synthetic text part
    conn.execute(
        "INSERT INTO message VALUES ('msg_u1', 'sess_active_1', 1797217001000, 1797217001000, ?1, 1)",
        [r#"{"role":"user","time":{"created":1797217001000}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p_u1_syn', 'msg_u1', 'sess_active_1', 1797217001000, 1797217001000, ?1, 0)",
        [r#"{"type":"text","synthetic":true,"text":"SYNTHETIC CONTEXT"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p_u1_real', 'msg_u1', 'sess_active_1', 1797217001100, 1797217001100, ?1, 1)",
        [r#"{"type":"text","text":"Please inspect Cargo.toml"}"#],
    )
    .unwrap();

    // Assistant message with step-start, reasoning, tool call+result, text, step-finish
    conn.execute(
        "INSERT INTO message VALUES ('msg_a1', 'sess_active_1', 1797217002000, 1797217010000, ?1, 2)",
        [r#"{"role":"assistant","time":{"created":1797217002000}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p_a1_s', 'msg_a1', 'sess_active_1', 1797217002000, 1797217002000, ?1, 0)",
        [r#"{"type":"step-start"}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p_a1_r', 'msg_a1', 'sess_active_1', 1797217002100, 1797217002100, ?1, 1)",
        [r#"{"type":"reasoning","text":"Checking Cargo.toml first."}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p_a1_t', 'msg_a1', 'sess_active_1', 1797217003000, 1797217004000, ?1, 2)",
        [r#"{"type":"tool","callId":"call_read_1","tool":"Read","state":{"status":"completed","input":{"file_path":"Cargo.toml"},"output":"[workspace]"}}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p_a1_txt', 'msg_a1', 'sess_active_1', 1797217005000, 1797217005000, ?1, 3)",
        [r#"{"type":"text","text":"Looks valid."}"#],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO part VALUES ('p_a1_f', 'msg_a1', 'sess_active_1', 1797217006000, 1797217006000, ?1, 4)",
        [r#"{"type":"step-finish","reason":"stop","cost":0,"tokens":{}}"#],
    )
    .unwrap();
}

#[test]
fn layout_forbidden_paths_and_writable_builtin_config_resolution() {
    let sb = Sandbox::new();
    let zh = &sb.layout.zcode_home;

    for forbidden in [
        zh.join("v2/credentials.json"),
        zh.join("v2/provider_config.json"),
        zh.join("v2/setting.json"),
        zh.join("v2/credential-source"),
        zh.join("v2/certs/ca.pem"),
        zh.join("v2/tasks-index.sqlite"),
        zh.join("cli/db/db.sqlite"),
        zh.join("cli/db/db.sqlite-wal"),
        zh.join("v2/credential-secret"),
        zh.join("v2/tasks-index.sqlite-wal"),
        sb.layout.home_dir.join(".gemini/config/config.json"),
        sb._tmp.path().join("ZCode.app/Contents/Resources/glm/zcode.cjs"),
    ] {
        assert!(
            sb.layout.is_forbidden_path(&forbidden),
            "expected {} to be forbidden",
            forbidden.display()
        );
    }

    assert!(!sb.layout.is_forbidden_path(&sb.layout.cli_config_path()));
    assert!(!sb.layout.is_forbidden_path(&sb.layout.skills_dir().join("my-skill")));

    // Writable builtin provider config copies bundled JSON into flock_home/runtime/zcode/
    let bundled = sb._tmp.path().join("readonly-app/zcode-builtin.json");
    fs::create_dir_all(bundled.parent().unwrap()).unwrap();
    fs::write(&bundled, br#"{"providers":[]}"#).unwrap();

    let writable = sb
        .layout
        .resolve_writable_builtin_provider_config(&bundled)
        .expect("should copy bundled config into writable flock_home");
    assert_eq!(
        writable,
        sb.layout.flock_home.join("runtime/zcode/zcode-builtin.json")
    );
    assert_eq!(fs::read(&writable).unwrap(), br#"{"providers":[]}"#);

    // If runtime/provider/**/zcode-builtin.json exists, prefer it directly
    let runtime_builtin = zh.join("v2/runtime/provider/darwin/1.0/endpoint-cn/zcode-builtin.json");
    fs::create_dir_all(runtime_builtin.parent().unwrap()).unwrap();
    fs::write(&runtime_builtin, br#"{"cached":true}"#).unwrap();
    let preferred = sb
        .layout
        .resolve_writable_builtin_provider_config(&bundled)
        .unwrap();
    assert_eq!(preferred, runtime_builtin);

    // Bundled ZCode.app prefers LSUIElement `ZCode Helper` over foreground `Contents/MacOS/ZCode`
    let app_root = sb
        ._tmp
        .path()
        .join("Applications")
        .join("ZCode.app");
    let contents = app_root.join("Contents");
    let cjs = contents.join("Resources").join("glm").join("zcode.cjs");
    let main_exe = contents.join("MacOS").join("ZCode");
    let helper_exe = contents
        .join("Frameworks")
        .join("ZCode Helper.app")
        .join("Contents")
        .join("MacOS")
        .join("ZCode Helper");
    fs::create_dir_all(cjs.parent().unwrap()).unwrap();
    fs::write(&cjs, b"// js").unwrap();
    write_test_executable(&main_exe, b"#!/bin/sh\n");
    let (res_fallback, _, _) = resolve_bundle_resources_from_root(&app_root).unwrap();
    assert_eq!(res_fallback, main_exe);

    write_test_executable(&helper_exe, b"#!/bin/sh\n");
    let (res_helper, _, _) = resolve_bundle_resources_from_root(&app_root).unwrap();
    assert_eq!(res_helper, helper_exe);
}

#[test]
fn installer_apply_strict_schema_drift_rollback_and_doctor() {
    let sb = Sandbox::new();
    let adapter = ZCodeInstallerAdapter::new();
    assert_eq!(adapter.id(), ZCODE_HARNESS_ID);
    assert_eq!(adapter.descriptor().target, HarnessTarget::ZCode);

    // Absent directory -> not installed, not applied
    let det_empty = adapter.detect(&sb.installer).unwrap();
    assert!(!det_empty.installed);
    assert!(!det_empty.applied);

    // Seed existing ZCode config with unrelated keys & sibling server
    let cfg_path = sb.layout.cli_config_path();
    fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    fs::write(
        &cfg_path,
        r#"{
  "theme": "dark",
  "approvalMode": "auto",
  "mcp": {
    "servers": {
      "github": {
        "type": "http",
        "url": "https://api.githubcopilot.com/mcp/",
        "enabled": true
      }
    }
  }
}
"#,
    )
    .unwrap();

    // Dry-run does not mutate disk
    let dry = adapter.apply(&sb.installer, true, None).unwrap();
    assert!(dry.changed);
    assert!(dry.diff_preview.contains("flock"));

    // Apply writes ONLY mcp.servers.flock with strict canonical keys
    let applied = adapter.apply(&sb.installer, false, None).unwrap();
    assert!(applied.changed);

    let after: Value = serde_json::from_slice(&fs::read(&cfg_path).unwrap()).unwrap();
    assert_eq!(after["theme"], "dark");
    assert_eq!(after["approvalMode"], "auto");
    assert_eq!(
        after["mcp"]["servers"]["github"]["url"],
        "https://api.githubcopilot.com/mcp/"
    );

    let flock_obj = after["mcp"]["servers"]["flock"].as_object().unwrap();
    assert_eq!(flock_obj.len(), 3, "strict ZCode schema allows no unknown keys");
    assert_eq!(flock_obj["type"], "http");
    assert_eq!(flock_obj["enabled"], true);
    let url = flock_obj["url"].as_str().unwrap();
    assert!(url.contains("peer=zcode"));
    assert!(url.contains("token="));

    // Idempotent re-apply
    let second = adapter.apply(&sb.installer, false, None).unwrap();
    assert!(!second.changed);

    let det = adapter.detect(&sb.installer).unwrap();
    assert!(det.installed);
    assert!(det.applied);

    // Doctor passes even without BYOK credentials (auth check is informational ok=true)
    let checks = adapter.doctor(&sb.installer).unwrap();
    assert!(checks.iter().all(|c| c.ok), "unexpected failed checks: {checks:?}");

    // Token drift detected cleanly
    let mut drifted = after.clone();
    drifted["mcp"]["servers"]["flock"]["url"] =
        json!("http://127.0.0.1:47200/mcp?peer=zcode&token=wrong");
    drifted["mcp"]["servers"]["flock"]["enabled"] = json!(false);
    fs::write(&cfg_path, serde_json::to_vec_pretty(&drifted).unwrap()).unwrap();
    let det_drift = adapter.detect(&sb.installer).unwrap();
    assert!(!det_drift.applied);
    assert!(det_drift.details.contains("token_stale=true"));
    assert!(det_drift.details.contains("enabled_drift=true"));

    // Rollback removes only mcp.servers.flock and preserves sibling + settings
    let rb = adapter.rollback(&sb.installer, false, None).unwrap();
    assert!(rb.changed);
    let after_rb: Value = serde_json::from_slice(&fs::read(&cfg_path).unwrap()).unwrap();
    assert_eq!(after_rb["theme"], "dark");
    assert!(after_rb["mcp"]["servers"].get("flock").is_none());
    assert_eq!(
        after_rb["mcp"]["servers"]["github"]["url"],
        "https://api.githubcopilot.com/mcp/"
    );
}

#[test]
fn assets_provider_discovers_nested_mcp_targets_and_filters_host_bound() {
    let sb = Sandbox::new();
    let provider = ZCodeAssetProvider::with_layout(sb.layout.clone());
    let paths = AssetPaths::for_sandbox(
        sb.layout.home_dir.clone(),
        sb.layout.flock_home.clone(),
        sb.layout.home_dir.join(".dsh"),
        sb.layout.home_dir.join(".gemini"),
        sb._tmp.path().join("repo"),
    );

    let mcp_targets = provider.mcp_targets(&paths);
    assert_eq!(mcp_targets.len(), 1);
    assert_eq!(mcp_targets[0].root_key, "mcp.servers");
    assert!(mcp_targets[0].takeover_supported);

    assert_eq!(
        provider.canonical_skill_dir(&paths),
        Some(sb.layout.skills_dir())
    );

    let host_bound = McpTransport::Stdio {
        command: "/Applications/ZCode.app/Contents/MacOS/ZCode".to_string(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
    };
    assert!(provider.is_host_bound_mcp(&host_bound, None));

    let portable = McpTransport::Stdio {
        command: "npx".to_string(),
        args: vec!["-y".to_string(), "modelcontextprotocol-server".to_string()],
        env: BTreeMap::new(),
        cwd: None,
    };
    assert!(!provider.is_host_bound_mcp(&portable, None));
}

#[test]
fn session_log_and_scanner_read_sqlite_read_only_and_filter_hidden_messages() {
    let sb = Sandbox::new();
    let db_path = sb.layout.cli_db_path();

    // Missing DB tolerance
    assert!(read_zcode_db_snapshot(&db_path).sessions.is_empty());

    // Corrupt DB tolerance
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    fs::write(&db_path, b"not-a-sqlite-db").unwrap();
    assert!(read_zcode_db_snapshot(&db_path).sessions.is_empty());

    // Valid DB with active, deleted, model-only, synthetic, reasoning, and tool rows
    fs::remove_file(&db_path).unwrap();
    seed_sample_zcode_db(&db_path);

    let snap = read_zcode_db_snapshot(&db_path);
    assert_eq!(snap.sessions.len(), 1);
    assert_eq!(snap.sessions[0].id, "sess_active_1");

    let parsed_data = read_zcode_session_data(&db_path, "sess_active_1").unwrap();
    assert_eq!(parsed_data.cwd, "/tmp/ws-alpha");
    assert_eq!(parsed_data.title.as_deref(), Some("Fix ZCode parser"));
    assert_eq!(
        parsed_data.first_user_text.as_deref(),
        Some("Please inspect Cargo.toml")
    );
    assert_eq!(
        parsed_data.last_assistant_text.as_deref(),
        Some("Looks valid.")
    );

    let scanner = ZCodeSessionScanner::with_layout(sb.layout.clone());
    assert_eq!(scanner.source_id(), ZCODE_SESSIONGRAPH_SOURCE_ID);
    let cfg = SessionGraphConfig::default();
    let discovered = scanner.scan(&cfg);
    assert_eq!(discovered.len(), 1);
    let DiscoveredPayload::Preparsed(ref ps) = discovered[0].payload else {
        panic!("expected Preparsed payload");
    };
    assert!(ps.entries.iter().all(|e| !e.text.contains("INTERNAL MODEL PROMPT")));
    assert!(ps.entries.iter().all(|e| !e.text.contains("SYNTHETIC CONTEXT")));
    assert!(ps.entries.iter().any(|e| e.text.contains("Please inspect Cargo.toml")));
    assert!(ps.entries.iter().any(|e| e.text.contains("Looks valid.")));

    let limits = ParseLimits {
        max_entry_chars: 16_384,
        tool_call_chars: 1_024,
    };
    let reparsed = scanner.parse(&discovered[0], &limits).unwrap();
    assert_eq!(reparsed.id, "sess_active_1");

    let wr = scanner
        .extract_work_record(
            &discovered[0].file_path,
            &WorkRecordRequest {
                source: Some("zcode".to_string()),
                session_id: "sess_active_1".to_string(),
                target_time_ms: None,
                message_content: Some("Looks valid.".to_string()),
                max_steps: None,
            },
        )
        .unwrap()
        .unwrap();
    assert!(wr.available);
    assert_eq!(wr.steps.len(), 3);
    assert_eq!(wr.steps[0].kind, WorkStepKind::Thinking);
    assert_eq!(wr.steps[1].kind, WorkStepKind::ToolCall);
    assert_eq!(wr.steps[1].tool_name.as_deref(), Some("Read"));
    assert_eq!(wr.steps[2].kind, WorkStepKind::ToolResult);
}

#[test]
fn cli_args_zero_interference_and_stream_parser() {
    let args_guarded = build_zcode_args(
        &ZCodeCliMode::Resume {
            session_id: "sess_abc".to_string(),
            cwd: Some("/tmp/repo".to_string()),
        },
        "hello world",
        false,
    );
    assert_eq!(
        args_guarded,
        vec![
            "--cwd",
            "/tmp/repo",
            "--resume",
            "sess_abc",
            "--mode",
            "guarded",
            "--output-format",
            "stream-json",
            "-p",
            "hello world",
        ]
    );
    let args = build_zcode_args(
        &ZCodeCliMode::Resume {
            session_id: "sess_abc".to_string(),
            cwd: Some("/tmp/repo".to_string()),
        },
        "hello world",
        true,
    );
    assert_eq!(
        args,
        vec![
            "--cwd",
            "/tmp/repo",
            "--resume",
            "sess_abc",
            "--mode",
            "yolo",
            "--output-format",
            "stream-json",
            "-p",
            "hello world",
        ]
    );
    assert!(!args.iter().any(|a| a == "--model" || a == "--api-key"));

    let mut parser = ZCodeStreamParser::new("zcode", "pending-1", Some("room-1".into()), None);
    let d1 = parser.parse_line(
        r#"{"sessionId":"sess_real_99","type":"session.titleUpdated","payload":{"title":"hi"},"timestamp":1}"#,
    );
    assert!(d1.is_empty());
    assert_eq!(parser.discovered_session_id(), Some("sess_real_99"));

    let d2 = parser.parse_line(
        r#"{"sessionId":"sess_real_99","type":"model.streaming","payload":{"kind":"reasoning_delta","delta":"thinking..."},"timestamp":2}"#,
    );
    assert_eq!(d2.len(), 1);
    assert_eq!(d2[0].kind, StreamDeltaKind::Thinking);

    let d3 = parser.parse_line(
        r#"{"sessionId":"sess_real_99","type":"tool.updated","payload":{"kind":"scheduled","toolCallId":"tc1","toolName":"mcp__flock__flock_send","input":{"content":"hi"}},"timestamp":3}"#,
    );
    assert_eq!(d3.len(), 1);
    assert_eq!(d3[0].kind, StreamDeltaKind::ToolCall);

    // Duplicate started event for same toolCallId is deduplicated
    let d3_dup = parser.parse_line(
        r#"{"sessionId":"sess_real_99","type":"tool.updated","payload":{"kind":"started","toolCallId":"tc1","toolName":"mcp__flock__flock_send"},"timestamp":4}"#,
    );
    assert!(d3_dup.is_empty());

    let d4 = parser.parse_line(
        r#"{"sessionId":"sess_real_99","type":"tool.updated","payload":{"kind":"result","toolCallId":"tc1","result":{"ok":true}},"timestamp":5}"#,
    );
    assert_eq!(d4.len(), 1);
    assert_eq!(d4[0].kind, StreamDeltaKind::ToolResult);
    assert!(parser.sent_via_flock_send());

    let d5 = parser.parse_line(
        r#"{"sessionId":"sess_real_99","type":"permission.requested","payload":{"toolCallId":"tc2","toolName":"Bash","reason":"confirm command"},"timestamp":6}"#,
    );
    assert_eq!(d5.len(), 1);
    assert_eq!(d5[0].kind, StreamDeltaKind::Status);
    assert!(d5[0].delta.contains("approval requested"));

    let d6 = parser.parse_line(
        r#"{"sessionId":"sess_real_99","type":"turn.completed","payload":{"response":"OK-ZCODE-BIDIR","tokenCount":10,"toolCallCount":1,"duration":100},"timestamp":7}"#,
    );
    assert_eq!(d6.len(), 1);
    assert_eq!(d6[0].kind, StreamDeltaKind::Text);

    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("sess_real_99"));
    assert_eq!(summary.final_response.as_deref(), Some("OK-ZCODE-BIDIR"));
    assert!(!summary.is_error);
    assert!(summary.sent_via_flock_send);
}

#[tokio::test]
async fn runtime_adapter_dispatch_anti_echo_and_workspace_routing() {
    let sb = Sandbox::new();
    seed_sample_zcode_db(&sb.layout.cli_db_path());

    let store_dir = sb._tmp.path().join("store");
    let store = FlockStore::open(&store_dir).unwrap();

    #[cfg(unix)]
    let fake_cli = {
        let p = sb._tmp.path().join("bin").join("zcode");
        let script = r#"#!/bin/sh
echo '{"sessionId":"sess_fake_100","type":"session.titleUpdated","payload":{"title":"Test"},"timestamp":1}'
echo '{"sessionId":"sess_fake_100","type":"model.streaming","payload":{"kind":"text_delta","delta":"Hello "},"timestamp":2}'
echo '{"sessionId":"sess_fake_100","type":"model.streaming","payload":{"kind":"text_delta","delta":"World"},"timestamp":3}'
echo '{"sessionId":"sess_fake_100","type":"turn.completed","payload":{"response":"Hello World","tokenCount":5,"toolCallCount":0,"duration":5},"timestamp":4}'
"#;
        write_test_executable(&p, script);
        p
    };

    #[cfg(windows)]
    let fake_cli = {
        let p = sb._tmp.path().join("bin").join("zcode.cmd");
        let script = "@echo off\r\necho {\"sessionId\":\"sess_fake_100\",\"type\":\"session.titleUpdated\",\"payload\":{\"title\":\"Test\"},\"timestamp\":1}\r\necho {\"sessionId\":\"sess_fake_100\",\"type\":\"model.streaming\",\"payload\":{\"kind\":\"text_delta\",\"delta\":\"Hello \"},\"timestamp\":2}\r\necho {\"sessionId\":\"sess_fake_100\",\"type\":\"model.streaming\",\"payload\":{\"kind\":\"text_delta\",\"delta\":\"World\"},\"timestamp\":3}\r\necho {\"sessionId\":\"sess_fake_100\",\"type\":\"turn.completed\",\"payload\":{\"response\":\"Hello World\",\"tokenCount\":5,\"toolCallCount\":0,\"duration\":5},\"timestamp\":4}\r\n";
        write_test_executable(&p, script);
        p
    };

    let mut peer = PeerProfile {
        id: ZCODE_PEER_ID.to_string(),
        display_name: "ZCode".to_string(),
        aliases: vec!["zc".to_string()],
        harness_kind: flock_core::HarnessKind::ZCode,
        capabilities: vec!["coding".to_string()],
        description: "ZCode".to_string(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions::default(),
    };

    let adapter = ZCodeRuntimeAdapter::new()
        .with_layout(sb.layout.clone())
        .with_store(store.clone())
        .with_binary_override(Some(fake_cli.clone()), false);

    assert!(adapter.is_online(&peer).await);
    assert!(adapter.can_push_inbound(&peer).await);

    // Lists DB sessions + workspace-aligned auto session selection
    let sessions = adapter
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].session_id, "sess_active_1");

    let auto_match = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                caller_workspace: Some("/tmp/ws-alpha".to_string()),
                room_id: "room-auto-1".to_string(),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(auto_match.as_deref(), Some("sess_active_1"));

    let auto_other = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                caller_workspace: Some("/tmp/ws-beta".to_string()),
                room_id: "room-auto-2".to_string(),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(auto_other, None);

    // Auto with NO caller workspace: must not hijack an unrelated Idle session when new sessions are allowed.
    let mut peer_new_ok = peer.clone();
    peer_new_ok.permissions.allow_new_session = true;
    let no_ws_new = adapter
        .resolve_auto_session(
            &peer_new_ok,
            &AdapterRoutingContext {
                room_id: "room-no-ws".to_string(),
                caller_workspace: None,
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(no_ws_new, None);

    // ...but when new sessions are disallowed it falls back to an existing idle/available session.
    let mut peer_new_denied = peer.clone();
    peer_new_denied.permissions.allow_new_session = false;
    let no_ws_denied = adapter
        .resolve_auto_session(
            &peer_new_denied,
            &AdapterRoutingContext {
                room_id: "room-no-ws".to_string(),
                caller_workspace: None,
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert!(no_ws_denied.is_some());

    // AppOnly defers cleanly
    peer.permissions.dispatch_preference = DispatchPreference::AppOnly;
    let app_only_outcome = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-z1".to_string(),
            session_key: "sess_active_1".to_string(),
            strategy: SessionStrategy::Auto,
            caller_workspace: Some("/tmp/ws-alpha".to_string()),
            messages: vec![],
            is_new_session: false,
            timeout_secs: None,
        })
        .await
        .unwrap();
    assert!(!app_only_outcome.delivered);
    assert!(app_only_outcome.defer_reason.is_some());

    {
        peer.permissions.dispatch_preference = DispatchPreference::AppFirst;
        let out = adapter
            .dispatch(AdapterDispatchRequest {
                peer: peer.clone(),
                room_id: "room-z2".to_string(),
                session_key: "pending-new".to_string(),
                strategy: SessionStrategy::New {
                    title: Some("Test".to_string()),
                    cwd: Some(sb._tmp.path().to_string_lossy().into_owned()),
                },
                caller_workspace: None,
                messages: vec![],
                is_new_session: true,
                timeout_secs: None,
            })
            .await
            .unwrap();
        assert!(out.delivered);
        assert_eq!(out.actual_session_id, "sess_fake_100");
        assert_eq!(out.direct_reply.as_deref(), Some("Hello World"));
        assert!(!adapter.is_session_busy("zcode", "sess_fake_100"));

        // Verify anti-echo: when CLI executes mcp__flock__flock_send tool result, direct_reply is suppressed
        #[cfg(unix)]
        let anti_echo_cli = {
            let p = sb._tmp.path().join("bin").join("zcode-anticho");
            let script = r#"#!/bin/sh
echo '{"sessionId":"sess_fake_200","type":"tool.updated","payload":{"kind":"scheduled","toolCallId":"tc_fs","toolName":"mcp__flock__flock_send","input":{"content":"sent"}},"timestamp":1}'
echo '{"sessionId":"sess_fake_200","type":"tool.updated","payload":{"kind":"result","toolCallId":"tc_fs","result":{"ok":true}},"timestamp":2}'
echo '{"sessionId":"sess_fake_200","type":"turn.completed","payload":{"response":"duplicate stdout reply","tokenCount":5,"toolCallCount":1,"duration":5},"timestamp":3}'
"#;
            write_test_executable(&p, script);
            p
        };
        #[cfg(windows)]
        let anti_echo_cli = {
            let p = sb._tmp.path().join("bin").join("zcode-anticho.cmd");
            let script = "@echo off\r\necho {\"sessionId\":\"sess_fake_200\",\"type\":\"tool.updated\",\"payload\":{\"kind\":\"scheduled\",\"toolCallId\":\"tc_fs\",\"toolName\":\"mcp__flock__flock_send\",\"input\":{\"content\":\"sent\"}},\"timestamp\":1}\r\necho {\"sessionId\":\"sess_fake_200\",\"type\":\"tool.updated\",\"payload\":{\"kind\":\"result\",\"toolCallId\":\"tc_fs\",\"result\":{\"ok\":true}},\"timestamp\":2}\r\necho {\"sessionId\":\"sess_fake_200\",\"type\":\"turn.completed\",\"payload\":{\"response\":\"duplicate stdout reply\",\"tokenCount\":5,\"toolCallCount\":1,\"duration\":5},\"timestamp\":3}\r\n";
            write_test_executable(&p, script);
            p
        };
        let anti_echo_adapter = ZCodeRuntimeAdapter::new()
            .with_layout(sb.layout.clone())
            .with_store(store.clone())
            .with_binary_override(Some(anti_echo_cli), false);
        let anti_echo_out = anti_echo_adapter
            .dispatch(AdapterDispatchRequest {
                peer: peer.clone(),
                room_id: "room-z3".to_string(),
                session_key: "pending-anticho".to_string(),
                strategy: SessionStrategy::New {
                    title: Some("AntiEcho".to_string()),
                    cwd: Some(sb._tmp.path().to_string_lossy().into_owned()),
                },
                caller_workspace: None,
                messages: vec![],
                is_new_session: true,
                timeout_secs: None,
            })
            .await
            .unwrap();
        assert!(anti_echo_out.delivered);
        assert_eq!(anti_echo_out.direct_reply, None);

        // Verify Idle restored in store
        let stored = store.get_session("zcode", "sess_fake_100").unwrap().unwrap();
        assert_eq!(stored.run_state, RunState::Idle);
    }

    // Verify unused imports / public helpers stay clean
    let _ = (ZCODE_MCP_KEY_PATH, ZCodeCliCommand::Standalone { executable: fake_cli }, classify_zcode_processes(&[]), HashMap::<String, String>::new());
}

#[cfg(windows)]
#[test]
fn windows_bundled_zcode_exe_is_not_misclassified_as_standalone() {
    let sb = Sandbox::new();
    let bundle_dir = sb._tmp.path().join("Programs/ZCode");
    let exe = bundle_dir.join("ZCode.exe");
    let cjs = bundle_dir.join("resources/glm/zcode.cjs");
    let builtin = bundle_dir.join("resources/config/provider/zcode-builtin.json");
    fs::create_dir_all(cjs.parent().unwrap()).unwrap();
    fs::create_dir_all(builtin.parent().unwrap()).unwrap();
    fs::write(&exe, b"MZ-fake").unwrap();
    fs::write(&cjs, b"// zcode.cjs").unwrap();
    fs::write(&builtin, br#"{"providers":[]}"#).unwrap();

    // Even when the desktop app directory is in PATH / extra_bin_dirs, ZCode.exe
    // must resolve as BundledElectron (never Standalone).
    assert!(is_bundled_electron_executable(&exe));
    let mut layout = sb.layout.clone();
    layout.app_bundle_dir = Some(bundle_dir.clone());
    let path_os = std::env::join_paths([bundle_dir.clone()]).unwrap();
    let resolved = layout
        .find_zcode_cli(Some(&path_os), std::slice::from_ref(&bundle_dir), false)
        .expect("should resolve BundledElectron");
    match resolved {
        ZCodeCliCommand::BundledElectron {
            executable,
            zcode_cjs,
            bundled_builtin_config,
        } => {
            assert_eq!(executable, exe);
            assert_eq!(zcode_cjs, cjs);
            assert_eq!(bundled_builtin_config, Some(builtin));
        }
        other => panic!("expected BundledElectron, got {other:?}"),
    }

    // Even without app_bundle_dir set, discovering ZCode.exe on PATH promotes it to BundledElectron.
    let layout_no_bundle = sb.layout.clone();
    let resolved_from_path = layout_no_bundle
        .find_zcode_cli(Some(&path_os), &[], false)
        .expect("should promote bundled ZCode.exe on PATH to BundledElectron");
    assert!(matches!(
        resolved_from_path,
        ZCodeCliCommand::BundledElectron { .. }
    ));

    // binary_override pointing to a bundled ZCode.exe must also resolve as BundledElectron.
    let adapter_override = ZCodeRuntimeAdapter::new()
        .with_layout(layout.clone())
        .with_binary_override(Some(exe.clone()), false);
    assert!(matches!(
        adapter_override.resolve_zcode_cli(),
        Some(ZCodeCliCommand::BundledElectron { .. })
    ));

    // A genuine standalone wrapper (e.g. zcode.cmd / zcode) in another dir still takes precedence.
    let standalone_dir = sb._tmp.path().join("local-bin");
    let standalone_bin = standalone_dir.join("zcode.cmd");
    write_test_executable(&standalone_bin, b"@echo off\n");
    assert!(!is_bundled_electron_executable(&standalone_bin));
    let both_paths = std::env::join_paths([bundle_dir, standalone_dir]).unwrap();
    assert_eq!(
        layout.find_zcode_cli(Some(&both_paths), &[], false),
        Some(ZCodeCliCommand::Standalone {
            executable: standalone_bin
        })
    );

}

#[test]
fn stream_parser_accepts_top_level_result_fallback() {
    let mut parser = ZCodeStreamParser::new("zcode", "pending-1", None, None);
    let deltas = parser.parse_line(
        r#"{"type":"result","sessionId":"sess_res_1","response":"OK"}"#,
    );
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].kind, StreamDeltaKind::Text);
    assert_eq!(deltas[0].delta, "OK");
    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("sess_res_1"));
    assert_eq!(summary.final_response.as_deref(), Some("OK"));
}

#[tokio::test]
async fn run_zcode_cli_rejects_non_json_startup_logs_even_on_exit_zero() {
    let sb = Sandbox::new();
    #[cfg(windows)]
    let fake_cli = {
        let p = sb._tmp.path().join("bin").join("fake-electron-log.cmd");
        write_test_executable(
            &p,
            "@echo off\r\necho [2026-12-27 09:59:10.916] [pid:29348] [main] [crash-capture] configured\r\necho [2026-12-27 09:59:11.035] [pid:29348] [main] [arms] electron initialized env=prod version=4.2.1\r\n",
        );
        p
    };
    #[cfg(unix)]
    let fake_cli = {
        let p = sb._tmp.path().join("bin").join("fake-electron-log");
        write_test_executable(
            &p,
            "#!/bin/sh\necho '[2026-12-27 09:59:10.916] [pid:29348] [main] [crash-capture] configured'\necho '[2026-12-27 09:59:11.035] [pid:29348] [main] [arms] electron initialized env=prod version=4.2.1'\n",
        );
        p
    };

    let cmd = ZCodeCliCommand::Standalone {
        executable: fake_cli,
    };
    let err = run_zcode_cli(
        &cmd,
        &sb.layout,
        &ZCodeCliMode::New {
            cwd: Some(sb._tmp.path().to_string_lossy().into_owned()),
        },
        "只回复 OK",
        "zcode",
        "pending-1",
        None,
        None,
        None,
        None,
        std::time::Duration::from_secs(15),
        true,
    )
    .await
    .expect_err("non-JSON startup logs must not be returned as assistant reply");

    let msg = err.to_string();
    assert!(
        msg.contains("without valid stream-json output") && msg.contains("[crash-capture]"),
        "unexpected error: {msg}"
    );
}

#[cfg(unix)]
#[test]
fn unix_cli_discovery_uses_matching_alias_and_executable_bit() {
    let sb = Sandbox::new();
    let bin_dir = sb._tmp.path().join("local-bin");
    let cli = bin_dir.join("zcode");
    write_test_executable(&cli, "#!/bin/sh\nexit 0\n");

    let path_os = std::env::join_paths([&bin_dir]).unwrap();
    assert_eq!(
        sb.layout.find_zcode_cli(Some(&path_os), &[], false),
        Some(ZCodeCliCommand::Standalone { executable: cli })
    );
}

#[test]
fn macos_app_bundle_reverse_resolves_main_and_helper_executables() {
    let sb = Sandbox::new();
    let app_root = sb
        ._tmp
        .path()
        .join("Applications")
        .join("ZCode.app");
    let contents = app_root.join("Contents");
    let cjs = contents.join("Resources").join("glm").join("zcode.cjs");
    let builtin = contents
        .join("Resources")
        .join("config")
        .join("provider")
        .join("zcode-builtin.json");
    fs::create_dir_all(cjs.parent().unwrap()).unwrap();
    fs::create_dir_all(builtin.parent().unwrap()).unwrap();
    fs::write(&cjs, b"// zcode.cjs").unwrap();
    fs::write(&builtin, br#"{"providers":[]}"#).unwrap();

    let main_exe = contents.join("MacOS").join("ZCode");
    write_test_executable(&main_exe, b"#!/bin/sh\n");
    assert!(is_bundled_electron_executable(&main_exe));
    let (resolved_exe, resolved_cjs, resolved_builtin) =
        resolve_bundle_resources_from_root(&main_exe).expect("main executable should resolve .app");
    assert_eq!(resolved_exe, main_exe);
    assert_eq!(resolved_cjs, cjs);
    assert_eq!(resolved_builtin.as_deref(), Some(builtin.as_path()));

    let helper_exe = contents
        .join("Frameworks")
        .join("ZCode Helper.app")
        .join("Contents")
        .join("MacOS")
        .join("ZCode Helper");
    write_test_executable(&helper_exe, b"#!/bin/sh\n");
    assert!(is_bundled_electron_executable(&helper_exe));
    let (resolved_exe, resolved_cjs, resolved_builtin) = resolve_bundle_resources_from_root(&helper_exe)
        .expect("helper executable should resolve its outer .app");
    assert_eq!(resolved_exe, helper_exe);
    assert_eq!(resolved_cjs, cjs);
    assert_eq!(resolved_builtin.as_deref(), Some(builtin.as_path()));

    let renderer_app = sb._tmp.path().join("Applications").join("Renderer.app");
    let renderer_cjs = renderer_app
        .join("Contents")
        .join("Resources")
        .join("glm")
        .join("zcode.cjs");
    fs::create_dir_all(renderer_cjs.parent().unwrap()).unwrap();
    fs::write(&renderer_cjs, b"// zcode.cjs").unwrap();
    let renderer_exe = renderer_app
        .join("Contents")
        .join("Frameworks")
        .join("ZCode Helper (Renderer).app")
        .join("Contents")
        .join("MacOS")
        .join("ZCode Helper (Renderer)");
    write_test_executable(&renderer_exe, b"#!/bin/sh\n");
    assert!(is_bundled_electron_executable(&renderer_exe));
    let (resolved_exe, resolved_cjs, _) = resolve_bundle_resources_from_root(&renderer_exe)
        .expect("non-standard helper executable should resolve its outer .app");
    assert_eq!(resolved_exe, renderer_exe);
    assert_eq!(resolved_cjs, renderer_cjs);

    let adapter = ZCodeRuntimeAdapter::new()
        .with_layout(sb.layout.clone())
        .with_binary_override(Some(main_exe.clone()), false);
    assert!(adapter.layout().app_bundle_dir.is_none());
    match adapter.resolve_zcode_cli() {
        Some(ZCodeCliCommand::BundledElectron {
            executable,
            zcode_cjs,
            bundled_builtin_config,
        }) => {
            assert_eq!(executable, helper_exe);
            assert_eq!(zcode_cjs, cjs);
            assert_eq!(bundled_builtin_config.as_deref(), Some(builtin.as_path()));
        }
        other => panic!("expected bundled Electron resolution without app_bundle_dir, got {other:?}"),
    }

    #[cfg(unix)]
    {
        let path_os = std::env::join_paths([main_exe.parent().unwrap()]).unwrap();
        let resolved = sb
            .layout
            .find_zcode_cli(Some(&path_os), &[], false)
            .expect("discovering ZCode in Contents/MacOS must not depend on app_bundle_dir");
        match resolved {
            ZCodeCliCommand::BundledElectron {
                executable,
                zcode_cjs,
                ..
            } => {
                assert_eq!(executable, helper_exe);
                assert_eq!(zcode_cjs, cjs);
            }
            other => panic!("expected BundledElectron, got {other:?}"),
        }
    }
}

#[test]
fn stream_parser_requires_recognized_stream_events() {
    let mut parser = ZCodeStreamParser::new("zcode", "pending-1", None, None);
    assert!(!parser.recognized_stream_event());

    assert!(parser.parse_line("{}").is_empty());
    assert!(parser.parse_line(r#"{"status":"ok"}"#).is_empty());
    assert!(parser.parse_line(r#"{"type":"unrelated.event"}"#).is_empty());
    assert!(!parser.recognized_stream_event());

    assert!(
        parser
            .parse_line(
                r#"{"sessionId":"sess_1","type":"session.titleUpdated","payload":{"title":"ok"}}"#,
            )
            .is_empty()
    );
    assert!(parser.recognized_stream_event());

    let mut terminal_parser = ZCodeStreamParser::new("zcode", "pending-2", None, None);
    assert!(!terminal_parser.recognized_stream_event());
    let deltas = terminal_parser.parse_line(r#"{"type":"result","response":"OK"}"#);
    assert_eq!(deltas.len(), 1);
    assert!(terminal_parser.recognized_stream_event());
}

#[tokio::test]
async fn run_zcode_cli_rejects_unrecognized_json_objects_on_exit_zero() {
    let sb = Sandbox::new();
    #[cfg(windows)]
    let fake_cli = {
        let p = sb._tmp.path().join("bin").join("fake-unrecognized-json.cmd");
        write_test_executable(
            &p,
            "@echo off\r\necho {}\r\necho {\"kind\":\"noise\",\"message\":\"not-zcode\"}\r\n",
        );
        p
    };
    #[cfg(unix)]
    let fake_cli = {
        let p = sb._tmp.path().join("bin").join("fake-unrecognized-json");
        write_test_executable(
            &p,
            "#!/bin/sh\necho '{}'\necho '{\"kind\":\"noise\",\"message\":\"not-zcode\"}'\n",
        );
        p
    };

    let cmd = ZCodeCliCommand::Standalone {
        executable: fake_cli,
    };
    let err = run_zcode_cli(
        &cmd,
        &sb.layout,
        &ZCodeCliMode::New {
            cwd: Some(sb._tmp.path().to_string_lossy().into_owned()),
        },
        "only OK",
        "zcode",
        "pending-1",
        None,
        None,
        None,
        None,
        std::time::Duration::from_secs(15),
        true,
    )
    .await
    .expect_err("unrecognized JSON objects must not count as stream-json output");

    let msg = err.to_string();
    assert!(
        msg.contains("without valid stream-json output") && msg.contains("\"kind\":\"noise\""),
        "unexpected error: {msg}"
    );
}

fn selected_runtime_provider_version(versions: &[&str]) -> Option<String> {
    let sb = Sandbox::new();
    let bundled = sb._tmp.path().join("bundle").join("zcode-builtin.json");
    fs::create_dir_all(bundled.parent().unwrap()).unwrap();
    fs::write(&bundled, br#"{"providers":[]}"#).unwrap();
    let platform_dir = sb.layout.runtime_provider_dir().join("windows-x86_64");
    for version in versions {
        let candidate = platform_dir
            .join(version)
            .join("endpoint-a")
            .join("zcode-builtin.json");
        fs::create_dir_all(candidate.parent().unwrap()).unwrap();
        fs::write(&candidate, format!(r#"{{"version":"{version}"}}"#)).unwrap();
    }
    let picked = sb
        .layout
        .resolve_writable_builtin_provider_config(&bundled)?;
    Some(
        picked
            .parent()?
            .parent()?
            .file_name()?
            .to_string_lossy()
            .into_owned(),
    )
}

#[test]
fn runtime_provider_versions_sort_by_semver_descending() {
    assert_eq!(
        selected_runtime_provider_version(&["1.2.0", "1.10.0"]).as_deref(),
        Some("1.10.0")
    );
    assert_eq!(
        selected_runtime_provider_version(&["9.0.0", "10.0.0"]).as_deref(),
        Some("10.0.0")
    );
    assert_eq!(
        selected_runtime_provider_version(&["1.2.0-rc.1", "1.2.0"]).as_deref(),
        Some("1.2.0")
    );
    assert_eq!(
        selected_runtime_provider_version(&["1.0.0-alpha.1", "1.0.0-alpha.beta"]).as_deref(),
        Some("1.0.0-alpha.beta")
    );
    assert_eq!(
        selected_runtime_provider_version(&["1.0.0-rc.2", "1.0.0-rc.10"]).as_deref(),
        Some("1.0.0-rc.10")
    );
    assert_eq!(
        selected_runtime_provider_version(&["v1.2.0", "v1.10.0"]).as_deref(),
        Some("v1.10.0")
    );
    assert_eq!(
        selected_runtime_provider_version(&["v0.9.0", "1.0"]).as_deref(),
        Some("1.0")
    );
    assert_eq!(
        selected_runtime_provider_version(&["1.2.0", "zzzz-not-a-version"]).as_deref(),
        Some("1.2.0")
    );
}

#[test]
fn electron_detection_handles_case_canonical_symlink_and_hardlink_paths() {
    let sb = Sandbox::new();
    let app_root = sb._tmp.path().join("CaseFixture.app");
    let contents = app_root.join("Contents");
    let cjs = contents.join("Resources").join("glm").join("zcode.cjs");
    fs::create_dir_all(cjs.parent().unwrap()).unwrap();
    fs::write(&cjs, b"// zcode.cjs").unwrap();

    let mixed_case_main = contents.join("macOS").join("ZCode");
    write_test_executable(&mixed_case_main, b"#!/bin/sh\n");
    assert!(
        is_bundled_electron_executable(&mixed_case_main),
        "MacOS component matching should be case-insensitive"
    );
    let mixed_case_helper = contents
        .join("frameworks")
        .join("ZCode Helper.app")
        .join("Contents")
        .join("macOS")
        .join("ZCode Helper");
    write_test_executable(&mixed_case_helper, b"#!/bin/sh\n");
    assert!(
        is_bundled_electron_executable(&mixed_case_helper),
        "Frameworks and MacOS components should be matched case-insensitively"
    );

    let flat_dir = sb._tmp.path().join("Programs").join("ZCode");
    let exe = flat_dir.join("ZCode.exe");
    let flat_cjs = flat_dir.join("resources").join("glm").join("zcode.cjs");
    fs::create_dir_all(flat_cjs.parent().unwrap()).unwrap();
    fs::write(&flat_cjs, b"// zcode.cjs").unwrap();
    write_test_executable(&exe, b"MZ-fake");
    assert!(is_bundled_electron_executable(&exe));
    let (resolved_exe, resolved_cjs, _) = resolve_bundle_resources_from_root(&exe).unwrap();
    assert_eq!(resolved_exe, exe);
    assert_eq!(resolved_cjs, flat_cjs);

    let hardlink_dir = sb._tmp.path().join("Programs").join("ZCodeHardlink");
    let hardlink_cjs = hardlink_dir
        .join("resources")
        .join("glm")
        .join("zcode.cjs");
    fs::create_dir_all(hardlink_cjs.parent().unwrap()).unwrap();
    fs::write(&hardlink_cjs, b"// zcode.cjs").unwrap();
    let hardlink_exe = hardlink_dir.join("ZCode.exe");
    fs::hard_link(&exe, &hardlink_exe).unwrap();
    assert!(
        is_bundled_electron_executable(&hardlink_exe),
        "a hardlink with the canonical ZCode.exe name should still be detected"
    );

    #[cfg(unix)]
    {
        let external_dir = sb._tmp.path().join("external-bin");
        fs::create_dir_all(&external_dir).unwrap();
        let symlink_alias = external_dir.join("renamed-symlink.exe");
        std::os::unix::fs::symlink(&exe, &symlink_alias).unwrap();
        assert!(
            is_bundled_electron_executable(&symlink_alias),
            "canonicalize should resolve an external symlink to the bundled executable"
        );
    }

    #[cfg(windows)]
    {
        let canonical = fs::canonicalize(&exe).unwrap();
        assert!(
            canonical.to_string_lossy().starts_with(r"\\?\"),
            "Windows canonicalize is expected to return a verbatim path"
        );
        assert!(is_bundled_electron_executable(&canonical));
    }

    assert!(!is_bundled_electron_executable(
        &flat_dir.join("does-not-exist.exe")
    ));
}

#[test]
fn stream_parser_terminal_events_emit_text_once_in_any_order() {
    let result_line = r#"{"sessionId":"sess_term","type":"result","response":"OK ONCE"}"#;
    let completed_line = r#"{"sessionId":"sess_term","type":"turn.completed","payload":{"response":"OK ONCE"}}"#;

    let mut result_then_completed = ZCodeStreamParser::new("zcode", "pending-1", None, None);
    let first = result_then_completed.parse_line(result_line);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].delta, "OK ONCE");
    assert!(result_then_completed.parse_line(completed_line).is_empty());
    let summary = result_then_completed.finish();
    assert_eq!(summary.final_response.as_deref(), Some("OK ONCE"));

    let mut completed_then_result = ZCodeStreamParser::new("zcode", "pending-1", None, None);
    let first = completed_then_result.parse_line(completed_line);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].delta, "OK ONCE");
    assert!(completed_then_result.parse_line(result_line).is_empty());
    let summary = completed_then_result.finish();
    assert_eq!(summary.final_response.as_deref(), Some("OK ONCE"));

    let mut streamed = ZCodeStreamParser::new("zcode", "pending-1", None, None);
    let hello = streamed.parse_line(
        r#"{"sessionId":"sess_term","type":"model.streaming","payload":{"kind":"text_delta","delta":"OK "}}"#,
    );
    let once = streamed.parse_line(
        r#"{"sessionId":"sess_term","type":"model.streaming","payload":{"kind":"text_delta","delta":"ONCE"}}"#,
    );
    assert_eq!(hello.len(), 1);
    assert_eq!(once.len(), 1);
    assert!(streamed.parse_line(result_line).is_empty());
    assert!(streamed.parse_line(completed_line).is_empty());
    let summary = streamed.finish();
    assert_eq!(summary.final_response.as_deref(), Some("OK ONCE"));

    let mut metadata_then_result = ZCodeStreamParser::new("zcode", "pending-1", None, None);
    assert!(
        metadata_then_result
            .parse_line(
                r#"{"sessionId":"sess_term","type":"turn.completed","payload":{"tokenCount":1}}"#,
            )
            .is_empty()
    );
    let fallback = metadata_then_result.parse_line(result_line);
    assert_eq!(fallback.len(), 1);
    assert_eq!(fallback[0].delta, "OK ONCE");
}
