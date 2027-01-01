use flock_adapter_qoder::{
    QODER_CLI_BINARY, QODER_CLI_BINARY_ALIASES, QODER_DISPLAY_NAME, QODER_FLOCK_MCP_ALLOWED_TOOLS,
    QODER_FLOCK_MCP_TOOLS, QODER_HARNESS_ID, QODER_MACOS_BUNDLE_IDS, QODER_MCP_KEY_PATH,
    QODER_PEER_ID, QODER_SESSIONGRAPH_DISPLAY_NAME, QODER_SESSIONGRAPH_SOURCE_ID,
    QoderAssetProvider, QoderCliMode, QoderInstallerAdapter, QoderLayout, QoderRuntimeAdapter,
    QoderSessionScanner, QoderStreamParser, build_qoder_args, classify_qoder_processes,
    extract_work_record_from_qoder_log, find_binary_in_dirs, is_flock_send_tool_name,
    parse_qoder_jsonl, to_parsed_session, unwrap_windows_cmd_shim, validate_session_id,
    verify_json_zero_interference,
};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{AssetPaths, HarnessAssetProvider, McpTransport};
use flock_core::{
    AdapterRoutingContext, DispatchPreference, HarnessKind, HarnessRuntimeAdapter, PeerEndpoint,
    PeerPermissions, PeerProfile, SessionFilter, SessionStrategy, StreamDeltaKind,
};
#[cfg(unix)]
use flock_core::{AdapterDispatchRequest, ChatMessage, RunState, WsUiEvent, now_unix_ms};
use flock_installer::{HarnessInstallerAdapter, InstallerPaths};
use flock_sessiongraph::{
    ParseLimits, SessionGraphConfig, SessionSourceScanner, WorkRecordRequest, WorkStepKind,
};
#[cfg(unix)]
use flock_store::FlockStore;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::time::Duration;
use tempfile::TempDir;
#[cfg(unix)]
use tokio::sync::broadcast;

fn make_sandbox(tmp: &TempDir) -> InstallerPaths {
    let home = tmp.path().join("home");
    let flock = tmp.path().join("flock");
    let dsh = tmp.path().join("dsh");
    let gemini = tmp.path().join("gemini");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&flock).unwrap();
    InstallerPaths::for_sandbox(home, flock, dsh, gemini, tmp.path().to_path_buf())
}

fn write_executable(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, contents).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }
}

fn make_qoder_peer(skip_permissions: bool, pref: DispatchPreference) -> PeerProfile {
    let permissions = PeerPermissions {
        skip_permissions,
        dispatch_preference: pref,
        ..PeerPermissions::default()
    };
    PeerProfile {
        id: QODER_PEER_ID.to_string(),
        display_name: QODER_DISPLAY_NAME.to_string(),
        aliases: vec!["qodercli".to_string()],
        harness_kind: HarnessKind::Qoder,
        capabilities: vec!["code".to_string()],
        description: "Qoder test peer".to_string(),
        endpoint: PeerEndpoint::default(),
        permissions,
    }
}

#[cfg(unix)]
fn make_chat_msg(id: &str, room_id: &str, from_peer: &str, content: &str, created_at: i64) -> ChatMessage {
    ChatMessage {
        id: id.to_string(),
        room_id: room_id.to_string(),
        from_peer: from_peer.to_string(),
        from_session: None,
        content: content.to_string(),
        reply_to: None,
        hop_count: 0,
        attachments: vec![],
        created_at,
        token_usage: None,
    }
}

// ============================================================================
// 1. Layout, Forbidden Paths, CN Fallback, CLI Discovery & Shim Unwrapping
// ============================================================================

#[test]
fn layout_constants_and_session_id_validation() {
    assert_eq!(QODER_HARNESS_ID, "qoder");
    assert_eq!(QODER_PEER_ID, "qoder");
    assert_eq!(QODER_DISPLAY_NAME, "Qoder");
    assert_eq!(QODER_CLI_BINARY, "qoder");
    assert_eq!(QODER_CLI_BINARY_ALIASES, &["qoder", "qodercli", "qoderclicn"]);
    assert_eq!(QODER_SESSIONGRAPH_SOURCE_ID, "qoder");
    assert_eq!(QODER_SESSIONGRAPH_DISPLAY_NAME, "Qoder");
    assert_eq!(
        QODER_MACOS_BUNDLE_IDS,
        &["com.qoder.qoder", "com.qoder.app", "com.aliyun.lingma.ide"]
    );

    assert!(validate_session_id("sess-1234_abcd"));
    assert!(validate_session_id("550e8400-e29b-41d4-a716-446655440000"));
    assert!(!validate_session_id(""));
    assert!(!validate_session_id("   "));
    assert!(!validate_session_id("."));
    assert!(!validate_session_id(".."));
    assert!(!validate_session_id("../secret"));
    assert!(!validate_session_id("foo/bar"));
    assert!(!validate_session_id("foo\\bar"));
    assert!(!validate_session_id("abc\0def"));
}

#[test]
fn layout_cn_fallback_and_anti_false_positive_detect() {
    let tmp = TempDir::new().unwrap();
    let paths = make_sandbox(&tmp);
    let installer = QoderInstallerAdapter::new();

    // 1. Empty sandbox: no ~/.qoder, no ~/.qoder-cn, no CLI -> installed MUST be false.
    let layout_empty = QoderLayout::from_installer_paths(&paths);
    assert_eq!(layout_empty.qoder_home, paths.home_dir.join(".qoder"));
    assert!(!layout_empty.has_qoder_data_dir());
    let det_empty = installer.detect(&paths).unwrap();
    assert!(!det_empty.installed);
    assert!(!det_empty.applied);
    assert!(!det_empty.running);

    // 2. Only ~/.qoder-cn exists -> gracefully falls back to ~/.qoder-cn.
    fs::create_dir_all(paths.home_dir.join(".qoder-cn")).unwrap();
    let layout_cn = QoderLayout::from_installer_paths(&paths);
    assert_eq!(layout_cn.qoder_home, paths.home_dir.join(".qoder-cn"));
    assert!(layout_cn.has_qoder_data_dir());
    let det_cn = installer.detect(&paths).unwrap();
    assert!(det_cn.installed);
    assert!(!det_cn.applied);

    // 3. When ~/.qoder also exists -> prefers ~/.qoder over ~/.qoder-cn.
    fs::create_dir_all(paths.home_dir.join(".qoder")).unwrap();
    let layout_primary = QoderLayout::from_installer_paths(&paths);
    assert_eq!(layout_primary.qoder_home, paths.home_dir.join(".qoder"));
}

#[test]
fn layout_cn_fallback_when_qoderclicn_matched_without_qoder_dir() {
    let tmp = TempDir::new().unwrap();
    let mut paths = make_sandbox(&tmp);
    let bin_dir = tmp.path().join("bin");
    #[cfg(windows)]
    let bin_name = "qoderclicn.exe";
    #[cfg(not(windows))]
    let bin_name = "qoderclicn";
    write_executable(&bin_dir.join(bin_name), "#!/bin/sh\nexit 0\n");
    paths.extra_bin_dirs = vec![bin_dir];

    let layout = QoderLayout::from_installer_paths(&paths);
    assert_eq!(layout.qoder_home, paths.home_dir.join(".qoder-cn"));

    let det = QoderInstallerAdapter::new().detect(&paths).unwrap();
    assert!(det.installed);
    assert!(det.running_cli);
    assert!(det.running);
}

#[test]
fn layout_forbidden_paths_block_credentials_tokens_dbs_and_app_bundles() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let qoder_home = home.join(".qoder");
    let layout = QoderLayout::from_roots(&home, &qoder_home);

    // Allowed Flock targets
    assert!(!layout.is_forbidden_path(&qoder_home.join("settings.json")));
    assert!(!layout.is_forbidden_path(&qoder_home.join("skills").join("my-skill").join("SKILL.md")));

    // Forbidden Qoder redlines
    assert!(layout.is_forbidden_path(&qoder_home.join("credentials").join("auth.json")));
    assert!(layout.is_forbidden_path(&home.join(".qoder-cn").join("credentials").join("auth.json")));
    assert!(layout.is_forbidden_path(&qoder_home.join(".auth.json.lock")));
    assert!(layout.is_forbidden_path(&qoder_home.join(".shared-login.json.lock")));
    assert!(layout.is_forbidden_path(
        &qoder_home
            .join("shared_client")
            .join("cache")
            .join("machine_token.json")
    ));
    assert!(layout.is_forbidden_path(
        &qoder_home
            .join("shared_client")
            .join("cache")
            .join("db")
            .join("local.db")
    ));
    assert!(layout.is_forbidden_path(
        &qoder_home
            .join("shared_client")
            .join("cache")
            .join("db")
            .join("local.db-wal")
    ));
    assert!(layout.is_forbidden_path(
        &qoder_home
            .join("shared_client")
            .join("bin")
            .join("1.0")
            .join("QoderCN")
    ));
    assert!(layout.is_forbidden_path(Path::new("/Applications/Qoder.app/Contents/Info.plist")));
    assert!(layout.is_forbidden_path(Path::new("/Applications/QoderCN.app/Contents/MacOS/QoderCN")));
}

#[test]
fn layout_cli_discovery_priority_and_windows_cmd_shim_unwrapping() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let bin_a = tmp.path().join("bin_a");
    let bin_b = tmp.path().join("bin_b");
    let override_bin = tmp.path().join("custom").join("my-qoder");

    write_executable(&bin_a.join("qodercli"), "#!/bin/sh\n");
    write_executable(&bin_b.join("qoder"), "#!/bin/sh\n");
    write_executable(&override_bin, "#!/bin/sh\n");

    // Alias priority: `qoder` wins over `qodercli`
    let found = find_binary_in_dirs(&[bin_a.clone(), bin_b.clone()], QODER_CLI_BINARY_ALIASES, false);
    assert_eq!(found, Some(bin_b.join("qoder")));

    // `$QODERCLI_PATH` override takes precedence over PATH/extra dirs
    let layout_override = QoderLayout::from_roots_full(
        &home,
        home.join(".qoder"),
        tmp.path().join("flock"),
        None,
        Some(override_bin.clone()),
    );
    assert_eq!(
        layout_override.find_cli(None, &[bin_a.clone(), bin_b.clone()], false),
        Some(override_bin)
    );

    // Windows `.cmd` shim unwrapping to `node.exe <script.js>`
    let npm_dir = tmp.path().join("npm");
    let pkg_dir = npm_dir
        .join("node_modules")
        .join("@qoder-ai")
        .join("qodercli")
        .join("bin");
    fs::create_dir_all(&pkg_dir).unwrap();
    let script_js = pkg_dir.join("qodercli.js");
    fs::write(&script_js, "console.log('ok');\n").unwrap();
    let node_exe = npm_dir.join("node.exe");
    fs::write(&node_exe, "MZ").unwrap();
    let shim_cmd = npm_dir.join("qodercli.cmd");
    fs::write(
        &shim_cmd,
        "@ECHO off\r\n\"%dp0%\\node.exe\" \"%dp0%\\node_modules\\@qoder-ai\\qodercli\\bin\\qodercli.js\" %*\r\n",
    )
    .unwrap();

    let unwrapped = unwrap_windows_cmd_shim(&shim_cmd, &[npm_dir], true).unwrap();
    assert_eq!(unwrapped.0, node_exe);
    assert_eq!(unwrapped.1, vec![script_js.to_string_lossy().into_owned()]);
}

// ============================================================================
// 2. Installer: Apply, Idempotent, Dry-Run, Drift, Zero-Interference & Rollback
// ============================================================================

#[test]
fn installer_apply_idempotent_dry_run_drift_zero_interference_and_rollback() {
    let tmp = TempDir::new().unwrap();
    let paths = make_sandbox(&tmp);
    let qoder_home = paths.home_dir.join(".qoder");
    let settings_path = qoder_home.join("settings.json");
    fs::create_dir_all(&qoder_home).unwrap();

    let original_json = json!({
        "model": {
            "name": "qwen3-coder-plus",
            "reasoningEffort": "high",
            "contextWindow": 200000
        },
        "general": {
            "defaultPermissionMode": "default",
            "enableAutoUpdate": false
        },
        "permissions": {
            "allow": ["Read", "Glob"],
            "deny": ["Bash(rm -rf *)"]
        },
        "hooks": {
            "preToolUse": [{ "command": "echo hi" }]
        },
        "enabledPlugins": ["my-plugin@1.0.0"],
        "agents": {
            "reviewer": { "model": "fast" }
        },
        "mcpServers": {
            "github": {
                "command": "npx",
                "args": ["-y", "@modelcontextprotocol/server-github"]
            }
        }
    });
    let original_bytes = serde_json::to_vec_pretty(&original_json).unwrap();
    fs::write(&settings_path, &original_bytes).unwrap();

    let installer = QoderInstallerAdapter::new();

    // Dry-run must NOT touch settings.json
    let dry = installer.apply(&paths, true, None).unwrap();
    assert!(dry.dry_run);
    assert!(dry.changed);
    assert!(!dry.diff_preview.is_empty());
    assert_eq!(fs::read(&settings_path).unwrap(), original_bytes);

    // Real apply
    let applied = installer.apply(&paths, false, None).unwrap();
    assert!(!applied.dry_run);
    assert!(applied.changed);
    assert!(applied.backup_path.is_some());

    let patched_bytes = fs::read(&settings_path).unwrap();
    verify_json_zero_interference(&original_bytes, &patched_bytes, &QODER_MCP_KEY_PATH).unwrap();

    let patched: Value = serde_json::from_slice(&patched_bytes).unwrap();
    // Verify all user keys untouched
    assert_eq!(patched["model"], original_json["model"]);
    assert_eq!(patched["general"], original_json["general"]);
    assert_eq!(patched["permissions"], original_json["permissions"]);
    assert_eq!(patched["hooks"], original_json["hooks"]);
    assert_eq!(patched["enabledPlugins"], original_json["enabledPlugins"]);
    assert_eq!(patched["agents"], original_json["agents"]);
    assert_eq!(
        patched["mcpServers"]["github"],
        original_json["mcpServers"]["github"]
    );

    // Verify mcpServers.flock payload
    let token = flock_core::paths::read_auth_token(&paths.flock_home).unwrap();
    let flock_entry = &patched["mcpServers"]["flock"];
    assert_eq!(flock_entry["type"], "http");
    assert_eq!(
        flock_entry["url"],
        format!("{}/mcp?peer=qoder", flock_core::paths::flock_base_url())
    );
    assert_eq!(
        flock_entry["headers"]["Authorization"],
        format!("Bearer {token}")
    );
    let allow: Vec<&str> = flock_entry["alwaysAllow"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(allow.contains(&"flock_memory"));
    assert_eq!(allow.as_slice(), QODER_FLOCK_MCP_TOOLS);

    // Detect & Doctor after apply
    let det = installer.detect(&paths).unwrap();
    assert!(det.installed);
    assert!(det.applied);
    assert!(!det.details.contains("drift"));
    assert!(!det.details.contains("token_stale"));
    let doc = installer.doctor(&paths).unwrap();
    assert!(doc.iter().all(|c| c.ok), "doctor checks: {doc:?}");

    // Idempotent second apply
    let second = installer.apply(&paths, false, None).unwrap();
    assert!(!second.changed);

    // Drift detection: type_drift, url_drift, token_stale, permissions_drift
    let mut drifted = patched.clone();
    drifted["mcpServers"]["flock"]["type"] = json!("sse");
    drifted["mcpServers"]["flock"]["url"] = json!("http://localhost/other");
    drifted["mcpServers"]["flock"]["headers"] = json!({});
    drifted["mcpServers"]["flock"]["alwaysAllow"] = json!(["flock_send"]);
    fs::write(&settings_path, serde_json::to_vec_pretty(&drifted).unwrap()).unwrap();

    let det_drift = installer.detect(&paths).unwrap();
    assert!(!det_drift.applied);
    assert!(det_drift.details.contains("type_drift=true"));
    assert!(det_drift.details.contains("url_drift=true"));
    assert!(det_drift.details.contains("token_stale=true"));
    assert!(det_drift.details.contains("permissions_drift=true"));

    let doc_drift = installer.doctor(&paths).unwrap();
    assert!(
        doc_drift
            .iter()
            .any(|c| c.name == "qoder_mcp_config" && !c.ok)
    );

    // Re-apply heals drift
    let healed = installer.apply(&paths, false, None).unwrap();
    assert!(healed.changed);
    assert!(installer.detect(&paths).unwrap().applied);

    // Rollback restores all user keys and removes ONLY mcpServers.flock
    let rb = installer.rollback(&paths, false, None).unwrap();
    assert!(rb.changed);
    let restored: Value = serde_json::from_slice(&fs::read(&settings_path).unwrap()).unwrap();
    assert_eq!(restored, original_json);
    assert!(!installer.detect(&paths).unwrap().applied);

    // Second rollback is no-op
    let rb2 = installer.rollback(&paths, false, None).unwrap();
    assert!(!rb2.changed);
}

#[test]
fn installer_rollback_removes_newly_created_settings_file_and_empty_dir() {
    let tmp = TempDir::new().unwrap();
    let paths = make_sandbox(&tmp);
    let qoder_home = paths.home_dir.join(".qoder");
    let settings_path = qoder_home.join("settings.json");

    let installer = QoderInstallerAdapter::new();
    let res = installer.apply(&paths, false, None).unwrap();
    assert!(res.changed);
    assert!(settings_path.is_file());

    let rb = installer.rollback(&paths, false, None).unwrap();
    assert!(rb.changed);
    assert!(!settings_path.exists());
    assert!(!qoder_home.exists());
}

#[test]
fn process_classification_distinguishes_gui_cli_and_excludes_helpers() {
    let procs = vec![
        "/Applications/Qoder.app/Contents/MacOS/Qoder --remote-debugging-port=0".to_string(),
        "/Applications/Qoder.app/Contents/Frameworks/Qoder Helper.app/Contents/MacOS/Qoder Helper"
            .to_string(),
        "/Users/admin/.qoder-cn/shared_client/bin/1.0/session-db-doctor".to_string(),
        "/Applications/Flock.app/Contents/MacOS/flock-desktop".to_string(),
    ];
    assert_eq!(classify_qoder_processes(&procs), (true, false));

    let cli_only = vec![
        "/Users/admin/.local/bin/qoder -p hello".to_string(),
        "/usr/local/bin/node /usr/local/lib/node_modules/@qoder-ai/qodercli/bin/qodercli.js"
            .to_string(),
    ];
    assert_eq!(classify_qoder_processes(&cli_only), (false, true));

    let noise = vec![
        "/Applications/Qoder.app/Contents/Helpers/crashpad_handler".to_string(),
        "/Applications/QoderCN.app/Contents/Frameworks/QoderCN Helper.app/Contents/MacOS/QoderCN Helper"
            .to_string(),
        "/Users/admin/.qoder-cn/shared_client/bin/1.0/session-db-doctor".to_string(),
    ];
    assert_eq!(classify_qoder_processes(&noise), (false, false));
}

// ============================================================================
// 3. Session Log, SessionGraph Scanner & WorkRecord Extraction
// ============================================================================

#[test]
fn session_log_parser_sessiongraph_scanner_and_work_record() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let qoder_home = home.join(".qoder");
    let qoder_cn_home = home.join(".qoder-cn");

    let proj_a = qoder_home.join("projects").join("repo-alpha");
    let proj_b = qoder_cn_home.join("projects").join("repo-beta");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b).unwrap();

    let log_a = proj_a.join("qoder-sess-1.jsonl");
    let jsonl_a = [
        json!({"type":"system","subtype":"init","session_id":"qoder-sess-1","cwd":"/work/repo-alpha","timestamp":"2026-12-17T10:00:00Z"}),
        json!({"type":"user","timestamp":"2026-12-17T10:00:01Z","message":{"role":"user","content":"Inspect Cargo.toml and reply in room"}}),
        json!({"type":"assistant","timestamp":"2026-12-17T10:00:02Z","message":{"role":"assistant","content":[
            {"type":"thinking","thinking":"Checking workspace Cargo.toml"},
            {"type":"tool_use","id":"call_1","name":"mcp__flock__flock_send","input":{"room_id":"r1","content":"All crates look healthy."}},
            {"type":"text","text":"All crates look healthy."}
        ]}}),
        json!({"type":"user","timestamp":"2026-12-17T10:00:03Z","message":{"role":"user","content":[
            {"type":"tool_result","tool_use_id":"call_1","content":"{\"ok\":true}"}
        ]}}),
        json!({"type":"result","subtype":"success","timestamp":"2026-12-17T10:00:04Z","result":"All crates look healthy."}),
    ]
    .iter()
    .map(|v| serde_json::to_string(v).unwrap())
    .collect::<Vec<_>>()
    .join("\n");
    fs::write(&log_a, &jsonl_a).unwrap();

    // CN session with plain string content
    let log_b = proj_b.join("qoder-cn-sess-2.jsonl");
    let jsonl_b = [
        json!({"type":"user","session_id":"qoder-cn-sess-2","cwd":"/work/repo-beta","timestamp":1765965600i64,"message":{"content":[{"type":"text","text":"Check CN pipeline"}]}}),
        json!({"type":"assistant","timestamp":1765965605i64,"message":{"content":"CN pipeline is green."}}),
    ]
    .iter()
    .map(|v| serde_json::to_string(v).unwrap())
    .collect::<Vec<_>>()
    .join("\n");
    fs::write(&log_b, &jsonl_b).unwrap();

    // Single-pass parse check
    let parsed_a = parse_qoder_jsonl(&jsonl_a);
    assert_eq!(parsed_a.session_id.as_deref(), Some("qoder-sess-1"));
    assert_eq!(parsed_a.cwd, "/work/repo-alpha");
    assert_eq!(parsed_a.turn_count, 1);
    assert_eq!(
        parsed_a.last_assistant_text.as_deref(),
        Some("All crates look healthy.")
    );

    let session_a = to_parsed_session(
        &parsed_a,
        "fallback",
        "repo-alpha",
        0,
        &ParseLimits {
            max_entry_chars: 16_000,
            tool_call_chars: 4_000,
        },
    );
    assert_eq!(session_a.id, "qoder-sess-1");
    assert_eq!(session_a.origin.as_deref(), Some("qoder"));
    assert_eq!(session_a.turns, 1);

    // Scanner scans BOTH ~/.qoder/projects and ~/.qoder-cn/projects
    let layout = QoderLayout::from_roots(&home, &qoder_home);
    let scanner = QoderSessionScanner::with_layout(layout);
    assert_eq!(scanner.source_id(), "qoder");
    assert_eq!(scanner.display_name(), "Qoder");

    let cfg = SessionGraphConfig::default();
    let discovered = scanner.scan(&cfg);
    assert_eq!(discovered.len(), 2);

    // Locate works across both roots and blocks traversal
    assert_eq!(scanner.locate_session_log(&cfg, "qoder-sess-1"), Some(log_a.clone()));
    assert_eq!(scanner.locate_session_log(&cfg, "qoder-cn-sess-2"), Some(log_b.clone()));
    assert_eq!(scanner.locate_session_log(&cfg, "../qoder-sess-1"), None);

    // WorkRecord extraction
    let wr = extract_work_record_from_qoder_log(
        &log_a,
        &WorkRecordRequest {
            source: Some("qoder".to_string()),
            session_id: "qoder-sess-1".to_string(),
            message_content: Some("All crates look healthy.".to_string()),
            target_time_ms: None,
            max_steps: Some(20),
        },
    )
    .unwrap()
    .unwrap();
    assert!(wr.available);
    assert_eq!(wr.source.as_deref(), Some("qoder"));
    assert_eq!(wr.turn, Some(1));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolCall));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolResult));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Text));
}

// ============================================================================
// 4. Assets Provider & Host-Bound Filtering
// ============================================================================

#[test]
fn assets_provider_targets_and_host_bound_filter() {
    let tmp = TempDir::new().unwrap();
    let installer_paths = make_sandbox(&tmp);
    let asset_paths = AssetPaths::for_sandbox(
        installer_paths.home_dir.clone(),
        installer_paths.flock_home.clone(),
        installer_paths.dsh_home.clone(),
        installer_paths.gemini_home.clone(),
        tmp.path().to_path_buf(),
    );
    let provider = QoderAssetProvider::new();

    assert_eq!(provider.peer_id(), "qoder");
    let mcp_targets = provider.mcp_targets(&asset_paths);
    assert_eq!(mcp_targets.len(), 1);
    assert_eq!(
        mcp_targets[0].config_path,
        installer_paths.home_dir.join(".qoder").join("settings.json")
    );
    assert_eq!(mcp_targets[0].format, McpConfigFormat::JsonMcpServers);
    assert_eq!(mcp_targets[0].root_key, "mcpServers");
    assert!(mcp_targets[0].takeover_supported);

    let skill_targets = provider.skill_targets(&asset_paths);
    assert_eq!(skill_targets.len(), 1);
    assert_eq!(
        skill_targets[0].skills_dir,
        installer_paths.home_dir.join(".qoder").join("skills")
    );
    assert_eq!(
        provider.canonical_skill_dir(&asset_paths),
        Some(installer_paths.home_dir.join(".qoder").join("skills"))
    );

    // Host-bound MCP filtering
    let app_bundle_stdio = McpTransport::Stdio {
        command: "/Applications/Qoder.app/Contents/Resources/bin/mcp-helper".to_string(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
    };
    assert!(provider.is_host_bound_mcp(&app_bundle_stdio, None));

    let relative_stdio = McpTransport::Stdio {
        command: "./scripts/local-mcp.js".to_string(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
    };
    assert!(provider.is_host_bound_mcp(&relative_stdio, None));

    let oauth_without_header = McpTransport::Http {
        url: "https://mcp.example.com".to_string(),
        headers: BTreeMap::new(),
    };
    let oauth_raw = json!({"type": "http", "url": "https://mcp.example.com", "oauth": true});
    assert!(provider.is_host_bound_mcp(&oauth_without_header, Some(&oauth_raw)));

    let mut auth_headers = BTreeMap::new();
    auth_headers.insert("Authorization".to_string(), String::new());
    let portable_http = McpTransport::Http {
        url: "https://mcp.example.com".to_string(),
        headers: auth_headers,
    };
    assert!(!provider.is_host_bound_mcp(&portable_http, Some(&oauth_raw)));
}

// ============================================================================
// 5. CLI Stream: Zero-Interference Args, NDJSON Parser & Echo Suppression
// ============================================================================

#[test]
fn cli_stream_args_zero_interference_and_skip_permissions() {
    let mode_new = QoderCliMode::New {
        cwd: Some("/work/my-repo".to_string()),
    };
    let args_guarded = build_qoder_args(&mode_new, "hello world", false);
    assert_eq!(
        args_guarded,
        vec![
            "-p",
            "hello world",
            "--output-format",
            "stream-json",
            "-w",
            "/work/my-repo",
            "--allowed-tools",
            QODER_FLOCK_MCP_ALLOWED_TOOLS,
        ]
    );
    assert!(!args_guarded.iter().any(|a| a == "--dangerously-skip-permissions"));
    assert!(!args_guarded.iter().any(|a| a == "--yolo"));
    assert!(!args_guarded.iter().any(|a| a == "--allowed-mcp-server-names"));
    for forbidden in ["--model", "--provider", "--api-key", "--base-url", "--proxy"] {
        assert!(
            !args_guarded.iter().any(|a| a.starts_with(forbidden)),
            "forbidden flag {forbidden} leaked into args"
        );
    }

    let mode_resume = QoderCliMode::Resume {
        session_id: "sess-42".to_string(),
        cwd: Some("/work/my-repo".to_string()),
    };
    let args_yolo = build_qoder_args(&mode_resume, "continue", true);
    assert!(args_yolo.contains(&"--dangerously-skip-permissions".to_string()));
    assert!(!args_yolo.contains(&"--yolo".to_string()));
    assert!(args_yolo.windows(2).any(|w| w == ["-r", "sess-42"]));
    assert!(!args_yolo.iter().any(|a| a == "--allowed-mcp-server-names"));
    assert!(!args_yolo.iter().any(|a| a == "--model"));
    assert_eq!(QODER_FLOCK_MCP_ALLOWED_TOOLS.split(',').count(), 12);
}

#[test]
fn cli_stream_parser_handles_all_event_shapes_and_echo_suppression() {
    assert!(is_flock_send_tool_name("flock_send"));
    assert!(is_flock_send_tool_name("mcp__flock__flock_send"));
    assert!(is_flock_send_tool_name("flock_flock_send"));
    assert!(!is_flock_send_tool_name("flock_roster"));

    let mut parser = QoderStreamParser::new("qoder", "pending", Some("room-1".into()), None);

    let d0 = parser.parse_line(
        r#"{"type":"system","subtype":"init","session_id":"qs-999","cwd":"/work/repo"}"#,
    );
    assert!(d0.is_empty());
    assert_eq!(parser.discovered_session_id(), Some("qs-999"));

    let d1 = parser.parse_line(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"planning..."}}}"#,
    );
    assert_eq!(d1.len(), 1);
    assert_eq!(d1[0].kind, StreamDeltaKind::Thinking);
    assert_eq!(d1[0].session_id, "qs-999");

    let d2 = parser.parse_line(
        r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu_1","name":"mcp__flock__flock_send"}}}"#,
    );
    assert_eq!(d2.len(), 1);
    assert_eq!(d2[0].kind, StreamDeltaKind::ToolCall);

    let d3 = parser.parse_line(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"content\":\"hi\"}"}}}"#,
    );
    assert_eq!(d3.len(), 1);
    assert_eq!(d3[0].tool_input.as_deref(), Some("{\"content\":\"hi\"}"));

    // Non-error tool_result triggers sent_via_flock_send
    let d4 = parser.parse_line(
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"tu_1","content":"sent","is_error":false}]}}"#,
    );
    assert_eq!(d4.len(), 1);
    assert_eq!(d4[0].kind, StreamDeltaKind::ToolResult);
    assert!(parser.sent_via_flock_send());

    let d5 = parser.parse_line(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"Done!"}}}"#,
    );
    assert_eq!(d5.len(), 1);
    assert_eq!(d5[0].kind, StreamDeltaKind::Text);

    let _ = parser.parse_line(r#"{"type":"result","subtype":"success","result":"Done!"}"#);
    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("qs-999"));
    assert_eq!(summary.final_response.as_deref(), Some("Done!"));
    assert!(!summary.is_error);
    assert!(summary.sent_via_flock_send);

    // Failed flock_send must NOT set sent_via_flock_send
    let mut err_parser = QoderStreamParser::new("qoder", "s2", None, None);
    err_parser.parse_line(
        r#"{"type":"tool_use","id":"t_err","name":"mcp__flock__flock_send","input":{"content":"x"}}"#,
    );
    err_parser.parse_line(
        r#"{"type":"tool_result","tool_use_id":"t_err","content":"failed","is_error":true}"#,
    );
    assert!(!err_parser.finish().sent_via_flock_send);
}

// ============================================================================
// 6. Runtime Adapter: Routing, Dispatch, Busy Guard & Dual Echo Suppression
// ============================================================================

#[tokio::test]
async fn scanner_and_runtime_agree_on_workspace_identity() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path();
    let root = home.join(".qoder");
    let project = root.join("projects").join("repo-alpha");
    fs::create_dir_all(&project).unwrap();
    for (id, cwd) in [
        ("drive", r"\\?\C:\Repo\.\sub\"),
        ("unix", "///Repo//./sub/"),
        ("unknown", ""),
    ] {
        let row = json!({"type":"user","text":"test","cwd":cwd});
        fs::write(project.join(format!("{id}.jsonl")), row.to_string()).unwrap();
    }

    let layout = QoderLayout::from_roots(home, root);
    let scanner = QoderSessionScanner::with_layout(layout.clone());
    let runtime = QoderRuntimeAdapter::new().with_layout(layout);
    let peer = make_qoder_peer(false, DispatchPreference::AppFirst);
    let limits = ParseLimits {
        max_entry_chars: 100,
        tool_call_chars: 100,
    };
    let discovered = scanner.scan(&SessionGraphConfig::default());
    assert_eq!(discovered.len(), 3);
    for item in discovered {
        let session = scanner.parse(&item, &limits).unwrap();
        let expected = match session.id.as_str() {
            "drive" => "C:/Repo/sub",
            "unix" => "/Repo/sub",
            "unknown" => "",
            id => panic!("unexpected session {id}"),
        };
        assert_eq!(session.cwd, expected);
    }

    for (workspace, expected) in [
        ("c:/REPO//sub/", Some("drive")),
        ("/Repo/sub", Some("unix")),
        ("/repo/sub", None),
        ("repo-alpha", None),
    ] {
        let filter = SessionFilter {
            workspace_path: Some(workspace.to_owned()),
            ..SessionFilter::default()
        };
        let listed = runtime.list_sessions(&peer, &filter).await.unwrap();
        assert_eq!(listed.len(), usize::from(expected.is_some()), "{workspace}");
        assert_eq!(listed.first().map(|s| s.session_id.as_str()), expected);
        let ctx = AdapterRoutingContext {
            caller_workspace: filter.workspace_path,
            room_id: "room-auto".to_owned(),
            strategy: SessionStrategy::Auto,
        };
        let routed = runtime.resolve_auto_session(&peer, &ctx).await.unwrap();
        assert_eq!(routed.as_deref(), expected, "{workspace}");
    }
}

#[tokio::test]
async fn runtime_list_sessions_and_workspace_aligned_auto_routing() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let qoder_home = home.join(".qoder");
    let proj = qoder_home.join("projects").join("ws-a");
    fs::create_dir_all(&proj).unwrap();

    fs::write(
        proj.join("s-alpha.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"type":"user","session_id":"s-alpha","cwd":"/repos/alpha","timestamp":"2026-12-17T10:00:00Z","message":{"content":"Alpha task"}}),
            json!({"type":"assistant","timestamp":"2026-12-17T10:00:05Z","message":{"content":"Alpha done"}}),
        ),
    )
    .unwrap();

    let layout = QoderLayout::from_roots(&home, &qoder_home);
    let runtime = QoderRuntimeAdapter::new()
        .with_layout(layout)
        .with_binary_override(None, false);
    assert_eq!(runtime.kind(), HarnessKind::Qoder);
    assert!(runtime.capabilities().supports_cli);
    assert!(runtime.capabilities().supports_gui);
    assert!(runtime.capabilities().supports_live_stream);

    let peer = make_qoder_peer(false, DispatchPreference::AppFirst);
    let listed = runtime
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].session_id, "s-alpha");

    // Matching workspace resolves `s-alpha`
    let matched = runtime
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                caller_workspace: Some("/repos/alpha".to_string()),
                room_id: "room-auto".to_string(),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(matched.as_deref(), Some("s-alpha"));

    // Different workspace must NEVER hijack `s-alpha`
    let unmatched = runtime
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                caller_workspace: Some("/repos/beta".to_string()),
                room_id: "room-auto".to_string(),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(unmatched, None);

    // Auto with NO caller workspace: must not hijack an unrelated Idle session when new sessions are allowed.
    let mut peer_new_ok = peer.clone();
    peer_new_ok.permissions.allow_new_session = true;
    let no_ws_new = runtime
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
    let no_ws_denied = runtime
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
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_dispatch_streaming_busy_guard_and_native_reply() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let qoder_home = home.join(".qoder");
    let work_dir = tmp.path().join("work_repo");
    fs::create_dir_all(&qoder_home).unwrap();
    fs::create_dir_all(&work_dir).unwrap();

    let store = FlockStore::open(&tmp.path().join("flock.db")).unwrap();
    let (ui_tx, mut ui_rx) = broadcast::channel::<WsUiEvent>(64);

    // Fake qoder CLI script that records argv & pwd and emits stream-json
    let args_log = tmp.path().join("args.log");
    let pwd_log = tmp.path().join("pwd.log");
    let fake_cli = tmp.path().join("fake-qoder");
    write_executable(
        &fake_cli,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{}\"\npwd > \"{}\"\n\
             echo '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"q-live-1\"}}'\n\
             if [ \"$FLOCK_TEST_MODE\" = \"slow\" ]; then sleep 0.4; fi\n\
             if [ \"$FLOCK_TEST_MODE\" = \"flock_send\" ]; then\n\
               echo '{{\"type\":\"tool_use\",\"id\":\"c1\",\"name\":\"mcp__flock__flock_send\",\"input\":{{\"content\":\"sent via mcp\"}}}}'\n\
               echo '{{\"type\":\"tool_result\",\"tool_use_id\":\"c1\",\"content\":\"ok\",\"is_error\":false}}'\n\
             fi\n\
             echo '{{\"type\":\"assistant\",\"message\":{{\"content\":[{{\"type\":\"text\",\"text\":\"Hello from Qoder\"}}]}}}}'\n\
             echo '{{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"Hello from Qoder\"}}'\n",
            args_log.display(),
            pwd_log.display()
        ),
    );

    let layout = QoderLayout::from_roots(&home, &qoder_home);
    let runtime = Arc::new(
        QoderRuntimeAdapter::new()
            .with_layout(layout)
            .with_store(store.clone())
            .with_ui_tx(ui_tx)
            .with_binary_override(Some(fake_cli.clone()), false)
            .with_cli_timeout(Duration::from_secs(10)),
    );

    // AppOnly defers cleanly
    let app_only_peer = make_qoder_peer(false, DispatchPreference::AppOnly);
    assert!(!runtime.is_online(&app_only_peer).await);
    let deferred = runtime
        .dispatch(AdapterDispatchRequest {
            peer: app_only_peer,
            room_id: "room-1".to_string(),
            session_key: "new-1".to_string(),
            is_new_session: true,
            strategy: SessionStrategy::New {
                cwd: Some(work_dir.to_string_lossy().into_owned()),
                title: None,
            },
            messages: vec![make_chat_msg("m1", "room-1", "human", "ping", now_unix_ms())],
            caller_workspace: Some(work_dir.to_string_lossy().into_owned()),
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(!deferred.delivered);
    assert_eq!(deferred.channel, "app");

    // 1. Normal dispatch with skip_permissions=true -> verifies --dangerously-skip-permissions, cwd, stream deltas, direct_reply
    let peer_yolo = make_qoder_peer(true, DispatchPreference::CliOnly);
    assert!(runtime.is_online(&peer_yolo).await);
    let out = runtime
        .dispatch(AdapterDispatchRequest {
            peer: peer_yolo.clone(),
            room_id: "room-1".to_string(),
            session_key: "new-1".to_string(),
            is_new_session: true,
            strategy: SessionStrategy::New {
                cwd: Some(work_dir.to_string_lossy().into_owned()),
                title: None,
            },
            messages: vec![make_chat_msg("m2", "room-1", "human", "say hello", now_unix_ms())],
            caller_workspace: Some(work_dir.to_string_lossy().into_owned()),
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(out.delivered);
    assert_eq!(out.actual_session_id, "q-live-1");
    assert_eq!(out.direct_reply.as_deref(), Some("Hello from Qoder"));

    let recorded_args = fs::read_to_string(&args_log).unwrap();
    assert!(recorded_args.contains("--dangerously-skip-permissions"));
    assert!(!recorded_args.contains("--yolo"));
    assert!(!recorded_args.contains("--allowed-mcp-server-names"));
    let recorded_pwd = fs::canonicalize(fs::read_to_string(&pwd_log).unwrap().trim()).unwrap();
    assert_eq!(recorded_pwd, fs::canonicalize(&work_dir).unwrap());

    // Confirm UI received at least one StreamDelta and SessionUpdated
    let mut saw_delta = false;
    let mut saw_idle = false;
    while let Ok(ev) = ui_rx.try_recv() {
        match ev {
            WsUiEvent::StreamDelta(_) => saw_delta = true,
            WsUiEvent::SessionUpdated(s) if s.session_id == "q-live-1" && s.run_state == RunState::Idle => {
                saw_idle = true;
            }
            _ => {}
        }
    }
    assert!(saw_delta);
    assert!(saw_idle);

    // 2. Preserve final text after `on_outbound_message`
    let future_msg = make_chat_msg("m-out", "room-echo", "qoder", "already posted", now_unix_ms() + 60_000);
    runtime.on_outbound_message("qoder", &future_msg).await;
    let suppressed = runtime
        .dispatch(AdapterDispatchRequest {
            peer: make_qoder_peer(false, DispatchPreference::CliOnly),
            room_id: "room-echo".to_string(),
            session_key: "q-live-1".to_string(),
            is_new_session: false,
            strategy: SessionStrategy::Existing {
                session_id: "q-live-1".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![make_chat_msg("m3", "room-echo", "human", "reply via mcp", now_unix_ms())],
            caller_workspace: Some(work_dir.to_string_lossy().into_owned()),
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(suppressed.delivered);
    assert_eq!(suppressed.direct_reply.as_deref(), Some("Hello from Qoder"));

    // 3. Preserve final text after stream `flock_send` tool call & BusySessionGuard concurrency
    let fake_cli_flock_send = tmp.path().join("fake-qoder-send");
    write_executable(
        &fake_cli_flock_send,
        "#!/bin/sh\n\
         echo '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"q-live-2\"}'\n\
         sleep 0.25\n\
         echo '{\"type\":\"tool_use\",\"id\":\"c1\",\"name\":\"mcp__flock__flock_send\",\"input\":{\"content\":\"sent\"}}'\n\
         echo '{\"type\":\"tool_result\",\"tool_use_id\":\"c1\",\"content\":\"ok\",\"is_error\":false}'\n\
         echo '{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"redundant stdout\"}'\n",
    );
    let runtime_send = Arc::new(
        QoderRuntimeAdapter::new()
            .with_layout(QoderLayout::from_roots(&home, &qoder_home))
            .with_binary_override(Some(fake_cli_flock_send), false)
            .with_cli_timeout(Duration::from_secs(10)),
    );

    let r1 = Arc::clone(&runtime_send);
    let ws_str = work_dir.to_string_lossy().into_owned();
    let req_template = |msg_id: &str| AdapterDispatchRequest {
        peer: make_qoder_peer(false, DispatchPreference::CliOnly),
        room_id: "room-busy".to_string(),
        session_key: "q-live-2".to_string(),
        is_new_session: false,
        strategy: SessionStrategy::Existing {
            session_id: "q-live-2".to_string(),
        
            fallback_to_new: false,
        },
        messages: vec![make_chat_msg(msg_id, "room-busy", "human", "go", now_unix_ms())],
        caller_workspace: Some(ws_str.clone()),
        timeout_secs: None,
        model: None,
    };

    let req1 = req_template("m-busy-1");
    let h1 = tokio::spawn(async move { r1.dispatch(req1).await.unwrap() });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!runtime_send.is_session_idle(&make_qoder_peer(false, DispatchPreference::CliOnly), "q-live-2").await.unwrap());

    let out2 = runtime_send.dispatch(req_template("m-busy-2")).await.unwrap();
    assert!(!out2.delivered);
    assert!(out2.defer_reason.unwrap_or_default().contains("busy"));

    let out1 = h1.await.unwrap();
    assert!(out1.delivered);
    assert_eq!(out1.direct_reply.as_deref(), Some("redundant stdout"));
    assert!(runtime_send.is_session_idle(&make_qoder_peer(false, DispatchPreference::CliOnly), "q-live-2").await.unwrap());
}

#[cfg(target_os = "macos")]
#[test]
fn bundled_qoder_app_worker_discovery_and_standalone_precedence() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let qoder_home = home.join(".qoder");
    let app = tmp.path().join("Qoder.app");
    let exe = app.join("Contents").join("MacOS").join("Qoder");
    let worker = app
        .join("Contents")
        .join("Resources")
        .join("app.asar.unpacked")
        .join("node_modules")
        .join("@qoder-ai")
        .join("qoder-agent-sdk")
        .join("dist")
        .join("_worker")
        .join("qoder-worker-runtime.obf.mjs");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::create_dir_all(worker.parent().unwrap()).unwrap();
    write_executable(&exe, "#!/bin/sh\necho bundled\n");
    fs::write(&worker, "// bundled worker").unwrap();

    let mut layout = QoderLayout::from_roots(&home, &qoder_home);
    layout.app_bundle_dir = Some(app.clone());

    assert_eq!(
        layout.find_qoder_cli(None, &[], true),
        Some(flock_adapter_qoder::QoderCliCommand::BundledElectron {
            executable: exe.clone(),
            worker_mjs: worker.clone(),
        })
    );

    // Standalone CLI takes precedence over BundledElectron
    let bin_dir = tmp.path().join("bin");
    let standalone = bin_dir.join("qoder");
    write_executable(&standalone, "#!/bin/sh\necho standalone\n");
    assert_eq!(
        layout.find_qoder_cli(None, &[bin_dir], true),
        Some(flock_adapter_qoder::QoderCliCommand::Standalone {
            executable: standalone,
        })
    );
}
