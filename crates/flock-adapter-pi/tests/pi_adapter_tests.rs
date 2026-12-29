use flock_adapter_pi::{
    PI_CLI_BINARY, PI_DISPLAY_NAME, PI_HARNESS_ID, PI_MCP_KEY_PATH, PI_PEER_ID,
    PI_SESSIONGRAPH_DISPLAY_NAME, PI_SESSIONGRAPH_SOURCE_ID, PiAssetProvider, PiCliMode,
    PiInstallerAdapter, PiLayout, PiRuntimeAdapter, PiSessionScanner, PiStreamParser,
    build_pi_args, classify_pi_processes, encode_cwd_dir, extract_work_record_from_pi_log,
    is_flock_send_tool_name, is_forbidden_path, parse_pi_jsonl, pi_mcp_url,
    unwrap_windows_cmd_shim, validate_session_id,
};
use flock_assets::paths::McpConfigFormat;
use flock_assets::{
    AdoptMcpRequest, AssetPaths, HarnessAssetProvider, McpTransport, RollbackMcpRequest,
    adopt_mcp, rollback_mcp, scan_unmanaged_mcps,
};
use flock_core::{
    AdapterDispatchRequest, AdapterRoutingContext, DispatchPreference, HarnessKind,
    HarnessRuntimeAdapter, HarnessTarget, PeerEndpoint, PeerPermissions, PeerProfile,
    SessionFilter, SessionStrategy, StreamDeltaKind,
};
use flock_installer::{HarnessInstallerAdapter, InstallerPaths};
use flock_sessiongraph::{
    IndexRequest, ParseLimits, SessionGraphConfig, SessionGraphEngine, SessionGraphQuery,
    SessionSourceScanner, WorkRecordRequest, WorkStepKind,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use tempfile::TempDir;

#[cfg(unix)]
use flock_adapter_pi::{DEFAULT_PI_CLI_TIMEOUT, run_pi_cli};
#[cfg(unix)]
use flock_core::{ChatMessage, WsUiEvent, now_unix_ms};
#[cfg(unix)]
use flock_store::FlockStore;
#[cfg(unix)]
use std::{ffi::OsString, sync::Mutex, time::Duration};
#[cfg(unix)]
use tokio::sync::{Notify, broadcast};

fn sandbox_paths(tmp: &TempDir) -> InstallerPaths {
    InstallerPaths::for_sandbox(
        tmp.path().join("home"),
        tmp.path().join("flock"),
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        tmp.path().join("repo"),
    )
}

fn pi_peer(pref: DispatchPreference, skip_permissions: bool) -> PeerProfile {
    PeerProfile {
        id: PI_PEER_ID.to_string(),
        display_name: PI_DISPLAY_NAME.to_string(),
        aliases: vec![
            "pi-code".to_string(),
            "pi-agent".to_string(),
            "pi-coding-agent".to_string(),
        ],
        harness_kind: HarnessKind::Pi,
        capabilities: vec!["coding".to_string(), "terminal".to_string()],
        description: "Pi Coding Agent CLI peer".to_string(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions {
            dispatch_preference: pref,
            skip_permissions,
            ..PeerPermissions::default()
        },
    }
}

#[cfg(unix)]
fn write_executable_script(path: &Path, script: &str) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, script).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

// ============================================================================
// 1. Layout, Binary Discovery, Shim Unwrapping & Zero-Interference Redlines
// ============================================================================

#[test]
fn layout_constants_and_zero_interference_forbidden_paths() {
    assert_eq!(PI_HARNESS_ID, "pi");
    assert_eq!(PI_PEER_ID, "pi");
    assert_eq!(PI_DISPLAY_NAME, "Pi");
    assert_eq!(PI_CLI_BINARY, "pi");
    assert_eq!(PI_SESSIONGRAPH_SOURCE_ID, "pi");
    assert_eq!(PI_SESSIONGRAPH_DISPLAY_NAME, "Pi");

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let agent_dir = home.join(".pi").join("agent");
    let layout = PiLayout::from_roots(&home, &agent_dir);

    // Strictly forbidden paths
    assert!(layout.is_forbidden_path(&agent_dir.join("auth.json")));
    assert!(layout.is_forbidden_path(&agent_dir.join("settings.json")));
    assert!(layout.is_forbidden_path(&agent_dir.join("models-store.json")));
    assert!(layout.is_forbidden_path(&agent_dir.join("models.json")));
    assert!(layout.is_forbidden_path(&agent_dir.join("install").join("managed-install.json")));
    assert!(layout.is_forbidden_path(&home.join(".agents").join("skills").join("shared")));
    assert!(layout.is_forbidden_path(&home.join(".gemini").join("config").join("config.json")));
    assert!(is_forbidden_path(&agent_dir.join("auth.json"), &home, &agent_dir));

    // Allowed paths
    assert!(!layout.is_forbidden_path(&layout.mcp_json_path()));
    assert!(!layout.is_forbidden_path(&layout.skills_dir()));
}

#[test]
fn validate_session_id_blocks_traversal_and_accepts_valid_ids() {
    assert!(validate_session_id("01a2bfc0-c48d-7254-873d-630149cd3e25"));
    assert!(validate_session_id("sess-1234_abcd"));
    assert!(validate_session_id("turn.2026-12-29"));

    assert!(!validate_session_id(""));
    assert!(!validate_session_id("   "));
    assert!(!validate_session_id("."));
    assert!(!validate_session_id(".."));
    assert!(!validate_session_id("../secret"));
    assert!(!validate_session_id("a/b"));
    assert!(!validate_session_id(r"a\b"));
    assert!(!validate_session_id("bad\0id"));
    assert!(!validate_session_id("has space"));
}

#[cfg(unix)]
#[test]
fn layout_find_cli_probes_standard_and_nvm_dirs() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let agent_dir = home.join(".pi").join("agent");
    let layout = PiLayout::from_roots(&home, &agent_dir);

    // 1. Standalone `~/.pi/agent/bin/pi`
    let standalone_bin = agent_dir.join("bin").join("pi");
    write_executable_script(&standalone_bin, "#!/bin/sh\necho ok\n");
    let found = layout.find_cli(None, &[], true);
    assert_eq!(found.as_deref(), Some(standalone_bin.as_path()));

    // 2. Remove standalone -> fallback to `~/.nvm/versions/node/v22.5.0/bin/pi`
    fs::remove_file(&standalone_bin).unwrap();
    let nvm_bin = home
        .join(".nvm")
        .join("versions")
        .join("node")
        .join("v22.5.0")
        .join("bin")
        .join("pi");
    write_executable_script(&nvm_bin, "#!/bin/sh\necho ok\n");
    let found_nvm = layout.find_cli(None, &[], true);
    assert_eq!(found_nvm.as_deref(), Some(nvm_bin.as_path()));

    // 3. Explicit `PATH` takes priority over system/nvm dirs
    let path_dir = tmp.path().join("custom-path");
    let path_bin = path_dir.join("pi");
    write_executable_script(&path_bin, "#!/bin/sh\necho ok\n");
    let path_env = OsString::from(&path_dir);
    let found_path = layout.find_cli(Some(&path_env), &[], true);
    assert_eq!(found_path.as_deref(), Some(path_bin.as_path()));
}

#[test]
fn windows_cmd_shim_unwraps_npm_node_script_and_native_exe() {
    let tmp = TempDir::new().unwrap();
    let npm_dir = tmp.path().join("npm");
    let script_path = npm_dir
        .join("node_modules")
        .join("@earendil-works")
        .join("pi-coding-agent")
        .join("dist")
        .join("cli.js");
    fs::create_dir_all(script_path.parent().unwrap()).unwrap();
    fs::write(&script_path, "console.log('pi');\n").unwrap();

    let node_exe = npm_dir.join("node.exe");
    fs::write(&node_exe, b"MZ").unwrap();

    let shim_cmd = npm_dir.join("pi.cmd");
    fs::write(
        &shim_cmd,
        "@ECHO off\r\n\"%dp0%\\node.exe\" \"%dp0%\\node_modules\\@earendil-works\\pi-coding-agent\\dist\\cli.js\" %*\r\n",
    )
    .unwrap();

    let unwrapped = unwrap_windows_cmd_shim(&shim_cmd, &[], true).expect("should unwrap node shim");
    assert_eq!(unwrapped.0, node_exe);
    assert_eq!(unwrapped.1, vec![script_path.to_string_lossy().into_owned()]);

    // Direct native exe shim
    let bin_dir = tmp.path().join("native");
    fs::create_dir_all(&bin_dir).unwrap();
    let native_exe = bin_dir.join("pi.exe");
    fs::write(&native_exe, b"MZ").unwrap();
    let native_cmd = bin_dir.join("pi.cmd");
    fs::write(&native_cmd, "@ECHO off\r\n\"%~dp0\\pi.exe\" %*\r\n").unwrap();

    let unwrapped_exe =
        unwrap_windows_cmd_shim(&native_cmd, &[], true).expect("should unwrap native exe shim");
    assert_eq!(unwrapped_exe.0, native_exe);
    assert!(unwrapped_exe.1.is_empty());
}

// ============================================================================
// 2. Installer: Detect, Surgical Patch (`exposure: "direct"`), Rollback
// ============================================================================

#[test]
fn installer_detect_anti_false_positive_and_process_classification() {
    let tmp = TempDir::new().unwrap();
    let paths = sandbox_paths(&tmp);
    let adapter = PiInstallerAdapter::new();

    // Empty sandbox -> NOT installed, NOT applied, NOT running
    let det = adapter.detect(&paths).unwrap();
    assert_eq!(det.id, "pi");
    assert_eq!(det.name, "Pi");
    assert!(!det.installed);
    assert!(!det.applied);
    assert!(!det.running);
    assert!(!det.supports_gui);
    assert!(det.supports_cli);

    // Creating ~/.pi/agent -> installed=true, applied=false
    fs::create_dir_all(paths.home_dir.join(".pi").join("agent")).unwrap();
    let det_installed = adapter.detect(&paths).unwrap();
    assert!(det_installed.installed);
    assert!(!det_installed.applied);

    // Process classification
    let procs = vec![
        "/usr/local/bin/flock daemon".to_string(),
        "/Users/alice/.pi/agent/bin/pi -p --mode json -- hi".to_string(),
    ];
    assert_eq!(classify_pi_processes(&procs), (false, true));
    let npm_procs = vec![
        "node /Users/alice/.nvm/versions/node/v22/lib/node_modules/@earendil-works/pi-coding-agent/dist/cli.js".to_string(),
    ];
    assert_eq!(classify_pi_processes(&npm_procs), (false, true));
    let unrelated = vec!["/Applications/Flock.app/Contents/MacOS/flock-desktop".to_string()];
    assert_eq!(classify_pi_processes(&unrelated), (false, false));
}

#[test]
fn doctor_suggests_positional_apply_for_missing_pi_mcp_config() {
    let tmp = TempDir::new().unwrap();
    let paths = sandbox_paths(&tmp);
    fs::create_dir_all(PiLayout::from_installer_paths(&paths).agent_dir).unwrap();

    let checks = PiInstallerAdapter::new().doctor(&paths).unwrap();
    let check = checks.iter().find(|c| c.name == "pi_mcp_config").unwrap();
    assert!(!check.ok);
    let message = &check.message;
    assert!(message.contains("run `flock apply pi`"), "{message}");
    assert!(!message.contains("--target pi"), "{message}");
}

#[test]
fn installer_apply_exposure_direct_sibling_preservation_and_lossless_rollback() {
    let tmp = TempDir::new().unwrap();
    let paths = sandbox_paths(&tmp);
    let adapter = PiInstallerAdapter::new();
    let layout = PiLayout::from_installer_paths(&paths);

    // Seed existing ~/.pi/agent with forbidden files AND a sibling MCP server
    fs::create_dir_all(layout.agent_dir.join("install")).unwrap();
    let orig_auth = r#"{"openai":{"key":"placeholder"}}"#;
    let orig_settings = r#"{"theme":"dark","defaultProvider":"anthropic"}"#;
    let orig_models_store = r#"{"models":[]}"#;
    let orig_models = r#"{"custom":[]}"#;
    let orig_install = r#"{"version":"1.12.0"}"#;
    fs::write(layout.agent_dir.join("auth.json"), orig_auth).unwrap();
    fs::write(layout.agent_dir.join("settings.json"), orig_settings).unwrap();
    fs::write(layout.agent_dir.join("models-store.json"), orig_models_store).unwrap();
    fs::write(layout.agent_dir.join("models.json"), orig_models).unwrap();
    fs::write(
        layout.agent_dir.join("install").join("managed-install.json"),
        orig_install,
    )
    .unwrap();

    // Shared ~/.agents/skills/ must stay untouched
    let shared_skill = paths.home_dir.join(".agents").join("skills").join("shared.md");
    fs::create_dir_all(shared_skill.parent().unwrap()).unwrap();
    fs::write(&shared_skill, "shared skill").unwrap();

    let orig_mcp = r#"{
  "mcpServers": {
    "github": {
      "url": "https://api.githubcopilot.com/mcp/",
      "headers": {
        "X-Example-Header": "placeholder"
      }
    }
  }
}
"#;
    fs::write(layout.mcp_json_path(), orig_mcp).unwrap();

    // 1. Dry-run apply does NOT write to disk
    let dry = adapter.apply(&paths, true, None).unwrap();
    assert_eq!(dry.target, HarnessTarget::Pi);
    assert!(dry.dry_run);
    assert!(dry.changed);
    assert!(!dry.diff_preview.is_empty());
    assert_eq!(fs::read_to_string(layout.mcp_json_path()).unwrap(), orig_mcp);

    // 2. Real apply
    let applied = adapter.apply(&paths, false, None).unwrap();
    assert!(!applied.dry_run);
    assert!(applied.changed);
    assert!(applied.backup_path.is_some());

    let parsed: Value = serde_json::from_slice(&fs::read(layout.mcp_json_path()).unwrap()).unwrap();
    let flock_entry = &parsed["mcpServers"]["flock"];
    assert_eq!(flock_entry["url"], pi_mcp_url());
    assert_eq!(
        flock_entry["exposure"], "direct",
        "Pi mcp.json MUST set exposure: \"direct\" so mcp__flock__* tools are not hidden behind codemode"
    );
    let auth_header = flock_entry["headers"]["Authorization"]
        .as_str()
        .expect("Authorization header present");
    assert!(auth_header.starts_with("Bearer "));
    assert!(auth_header.len() > 20);
    // Sibling MCP server preserved verbatim
    assert_eq!(
        parsed["mcpServers"]["github"]["url"],
        "https://api.githubcopilot.com/mcp/"
    );
    // Forbidden files 100% untouched byte-for-byte
    assert_eq!(fs::read_to_string(layout.agent_dir.join("auth.json")).unwrap(), orig_auth);
    assert_eq!(fs::read_to_string(layout.agent_dir.join("settings.json")).unwrap(), orig_settings);
    assert_eq!(
        fs::read_to_string(layout.agent_dir.join("models-store.json")).unwrap(),
        orig_models_store
    );
    assert_eq!(fs::read_to_string(layout.agent_dir.join("models.json")).unwrap(), orig_models);
    assert_eq!(
        fs::read_to_string(layout.agent_dir.join("install").join("managed-install.json")).unwrap(),
        orig_install
    );
    assert_eq!(fs::read_to_string(&shared_skill).unwrap(), "shared skill");

    // 3. Idempotent re-apply
    let second = adapter.apply(&paths, false, None).unwrap();
    assert!(!second.changed);

    // 4. Detect & doctor are green
    let det = adapter.detect(&paths).unwrap();
    assert!(det.installed);
    assert!(det.applied);
    let checks = adapter.doctor(&paths).unwrap();
    assert!(
        checks.iter().all(|c| c.ok),
        "expected all doctor checks ok: {checks:?}"
    );

    // 5. Drift detection: exposure changed from "direct" to "codemode"
    let mut drifted = parsed.clone();
    drifted["mcpServers"]["flock"]["exposure"] = json!("codemode");
    fs::write(
        layout.mcp_json_path(),
        serde_json::to_vec_pretty(&drifted).unwrap(),
    )
    .unwrap();
    let det_drift = adapter.detect(&paths).unwrap();
    assert!(!det_drift.applied);
    let repaired = adapter.apply(&paths, false, None).unwrap();
    assert!(repaired.changed);
    assert!(adapter.detect(&paths).unwrap().applied);

    // 6. Rollback removes ONLY `mcpServers.flock`, preserving `github` and forbidden files
    let rb_dry = adapter.rollback(&paths, true, None).unwrap();
    assert!(rb_dry.dry_run);
    assert!(rb_dry.changed);

    let rb = adapter.rollback(&paths, false, None).unwrap();
    assert!(!rb.dry_run);
    assert!(rb.changed);
    let after_rb: Value = serde_json::from_slice(&fs::read(layout.mcp_json_path()).unwrap()).unwrap();
    assert!(after_rb["mcpServers"].get("flock").is_none());
    assert_eq!(
        after_rb["mcpServers"]["github"]["url"],
        "https://api.githubcopilot.com/mcp/"
    );
    assert_eq!(fs::read_to_string(layout.agent_dir.join("auth.json")).unwrap(), orig_auth);
    assert_eq!(fs::read_to_string(layout.agent_dir.join("settings.json")).unwrap(), orig_settings);
    assert_eq!(
        fs::read_to_string(layout.agent_dir.join("models-store.json")).unwrap(),
        orig_models_store
    );
    assert_eq!(fs::read_to_string(layout.agent_dir.join("models.json")).unwrap(), orig_models);
    assert_eq!(fs::read_to_string(&shared_skill).unwrap(), "shared skill");

    // 7. Rollback is idempotent
    let rb2 = adapter.rollback(&paths, false, None).unwrap();
    assert!(!rb2.changed);
}

#[test]
fn installer_rollback_deletes_newly_created_mcp_json() {
    let tmp = TempDir::new().unwrap();
    let paths = sandbox_paths(&tmp);
    let adapter = PiInstallerAdapter::new();
    let layout = PiLayout::from_installer_paths(&paths);

    assert!(!layout.mcp_json_path().exists());
    let res = adapter.apply(&paths, false, None).unwrap();
    assert!(res.changed);
    assert!(layout.mcp_json_path().is_file());

    let rb = adapter.rollback(&paths, false, None).unwrap();
    assert!(rb.changed);
    assert!(!layout.mcp_json_path().exists());
}

// ============================================================================
// 3. CLI Args (Zero-Interference Redlines) & Stream Parser & Runner
// ============================================================================

#[test]
fn build_pi_args_enforces_all_zero_interference_invariants() {
    let forbidden_flags = [
        "--model",
        "--provider",
        "--api-key",
        "--no-mcp",
        "--no-session",
        "--yolo",
        "-y",
        "--auto",
        "--plan",
        "--base-url",
        "--proxy",
    ];

    let new_minimal = PiCliMode::New {
        cwd: Some("/tmp/my-workspace".to_string()),
        name: None,
        append_system_prompt: None,
    };
    let new_full = PiCliMode::New {
        cwd: Some("/tmp/my-workspace".to_string()),
        name: Some("Refactor Auth".to_string()),
        append_system_prompt: Some("Reply via flock_send".to_string()),
    };
    let resume_mode = PiCliMode::Resume {
        session_id: "01a2bfc0-c48d-7254-873d-630149cd3e25".to_string(),
        cwd: Some("/tmp/my-workspace".to_string()),
        append_system_prompt: Some("Context note".to_string()),
    };

    for skip_permissions in [false, true] {
        let a_min = build_pi_args(&new_minimal, "- dash prompt", skip_permissions);
        assert_eq!(a_min, vec!["-p", "--mode", "json", "--", "- dash prompt"]);

        let a_full = build_pi_args(&new_full, "hello pi", skip_permissions);
        assert_eq!(
            a_full,
            vec![
                "-p",
                "--mode",
                "json",
                "--name",
                "Refactor Auth",
                "--append-system-prompt",
                "Reply via flock_send",
                "--",
                "hello pi"
            ]
        );

        let a_res = build_pi_args(&resume_mode, "continue", skip_permissions);
        assert_eq!(
            a_res,
            vec![
                "-p",
                "--mode",
                "json",
                "--session-id",
                "01a2bfc0-c48d-7254-873d-630149cd3e25",
                "--append-system-prompt",
                "Context note",
                "--",
                "continue"
            ]
        );

        for args in [&a_min, &a_full, &a_res] {
            for bad in forbidden_flags {
                assert!(
                    !args
                        .iter()
                        .any(|a| a == bad || a.starts_with(&format!("{bad}="))),
                    "forbidden flag `{bad}` leaked into pi args (skip_permissions={skip_permissions}): {args:?}"
                );
            }
        }
    }
}

#[test]
fn stream_parser_handles_json_agent_session_events_and_echo_suppression() {
    assert!(is_flock_send_tool_name("mcp__flock__flock_send"));
    assert!(is_flock_send_tool_name("MCP__FLOCK__FLOCK_SEND"));
    assert!(is_flock_send_tool_name("flock_send"));
    assert!(is_flock_send_tool_name("custom_flock_send"));
    assert!(!is_flock_send_tool_name("mcp__flock__flock_roster"));

    let mut parser =
        PiStreamParser::new("pi", "pending", Some("room-1".into()), Some("m-1".into()));

    // 1. Bare session header (Line 1 of `pi --mode json`)
    let _ = parser.parse_line(
        r#"{"type":"session","version":3,"id":"01a2bfc0-c48d-7254-873d-630149cd3e25","timestamp":"2026-12-29T03:03:31.215Z","cwd":"/workspace/demo"}"#,
    );
    assert_eq!(
        parser.discovered_session_id(),
        Some("01a2bfc0-c48d-7254-873d-630149cd3e25")
    );
    assert_eq!(parser.discovered_cwd(), Some("/workspace/demo"));

    // 2. Session name updates via `entry_appended` and `session_info_changed`
    let _ = parser.parse_line(
        r#"{"type":"entry_appended","entry":{"type":"session_info","name":"Initial Title"}}"#,
    );
    assert_eq!(parser.session_name(), Some("Initial Title"));
    let _ = parser.parse_line(r#"{"type":"session_info_changed","name":"Updated Title"}"#);
    assert_eq!(parser.session_name(), Some("Updated Title"));

    // 3. Agent / turn / message lifecycle
    let _ = parser.parse_line(r#"{"type":"agent_start"}"#);
    let _ = parser.parse_line(r#"{"type":"turn_start"}"#);
    let _ = parser.parse_line(
        r#"{"type":"message_start","message":{"role":"assistant","content":[],"stopReason":"pending"}}"#,
    );

    // Thinking delta
    let d_think = parser.parse_line(
        r#"{"type":"message_update","usage":{"input":10,"output":2},"assistantMessageEvent":{"type":"thinking_delta","contentIndex":0,"delta":"Planning reply..."}}"#,
    );
    assert_eq!(d_think.len(), 1);
    assert_eq!(d_think[0].kind, StreamDeltaKind::Thinking);
    assert_eq!(d_think[0].delta, "Planning reply...");

    // Text delta + usage capture
    let d_text = parser.parse_line(
        r#"{"type":"message_update","usage":{"input":100,"output":12,"totalTokens":112},"assistantMessageEvent":{"type":"text_delta","contentIndex":1,"delta":"Checking roster..."}}"#,
    );
    assert_eq!(d_text.len(), 1);
    assert_eq!(d_text[0].kind, StreamDeltaKind::Text);
    assert_eq!(d_text[0].delta, "Checking roster...");
    assert_eq!(
        parser.latest_usage().and_then(|u| u.get("totalTokens")).and_then(Value::as_i64),
        Some(112)
    );

    // Tool call start
    let d_tc = parser.parse_line(
        r#"{"type":"message_update","usage":{"input":100,"output":20},"assistantMessageEvent":{"type":"toolcall_start","contentIndex":2,"id":"call_1","toolName":"mcp__flock__flock_send"}}"#,
    );
    assert_eq!(d_tc.len(), 1);
    assert_eq!(d_tc[0].kind, StreamDeltaKind::ToolCall);
    assert_eq!(d_tc[0].call_id.as_deref(), Some("call_1"));
    assert_eq!(d_tc[0].tool_name.as_deref(), Some("mcp__flock__flock_send"));

    // Duplicate `tool_execution_start` with same id should not double-emit ToolCall
    let d_tc_dup = parser.parse_line(
        r#"{"type":"tool_execution_start","toolCallId":"call_1","toolName":"mcp__flock__flock_send","args":{"content":"Done!"}}"#,
    );
    assert!(d_tc_dup.is_empty());

    // `tool_execution_update` is ignored without flooding
    let d_tu = parser.parse_line(
        r#"{"type":"tool_execution_update","toolCallId":"call_1","toolName":"mcp__flock__flock_send","args":{},"partialResult":{"content":[{"type":"text","text":"sending..."}]}}"#,
    );
    assert!(d_tu.is_empty());

    // `tool_execution_end` succeeds -> flips echo suppression
    let d_te = parser.parse_line(
        r#"{"type":"tool_execution_end","toolCallId":"call_1","toolName":"mcp__flock__flock_send","result":{"content":[{"type":"text","text":"{\"sent\":true}"}]},"isError":false,"durationMs":42}"#,
    );
    assert_eq!(d_te.len(), 1);
    assert_eq!(d_te[0].kind, StreamDeltaKind::ToolResult);
    assert_eq!(d_te[0].is_error, Some(false));
    assert!(parser.sent_via_flock_send());

    // Authoritative `message_end` does not duplicate already-streamed text
    let d_me = parser.parse_line(
        r#"{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Checking roster..."}],"stopReason":"toolUse"}}"#,
    );
    assert!(d_me.is_empty());

    let _ = parser.parse_line(
        r#"{"type":"turn_end","message":{"role":"assistant","content":[{"type":"text","text":"Checking roster..."}]},"toolResults":[{"role":"toolResult","toolCallId":"call_1","toolName":"mcp__flock__flock_send","content":"ok","isError":false}]}"#,
    );
    let _ = parser.parse_line(r#"{"type":"agent_end","messages":[],"willRetry":false}"#);
    let _ = parser.parse_line(r#"{"type":"agent_settled","aborted":false}"#);

    let summary = parser.finish();
    assert_eq!(
        summary.session_id.as_deref(),
        Some("01a2bfc0-c48d-7254-873d-630149cd3e25")
    );
    assert_eq!(summary.session_cwd.as_deref(), Some("/workspace/demo"));
    assert_eq!(summary.session_name.as_deref(), Some("Updated Title"));
    assert_eq!(summary.final_response.as_deref(), Some("Checking roster..."));
    assert!(summary.sent_via_flock_send);
    assert!(!summary.is_error);
    assert!(!summary.aborted);
}

#[test]
fn stream_parser_handles_bare_flock_send_denied_tool_and_abort() {
    let mut parser = PiStreamParser::new("pi", "pending", None, None);
    let _ = parser.parse_line(
        r#"{"type":"entry_appended","entry":{"type":"session","id":"pi-entry-99","cwd":"/repo"}}"#,
    );
    assert_eq!(parser.discovered_session_id(), Some("pi-entry-99"));

    // Denied by permission rule -> MUST NOT flip `sent_via_flock_send`
    let tr = parser.parse_line(
        r#"{"type":"tool_execution_end","toolCallId":"t9","toolName":"flock_send","result":{"content":[{"type":"text","text":"Tool \"flock_send\" was denied by permission rule."}]},"isError":false}"#,
    );
    assert_eq!(tr.len(), 1);
    assert_eq!(tr[0].is_error, Some(true));
    assert!(!parser.sent_via_flock_send());

    // Bare `flock_send` success via `turn_end.toolResults` flips flag
    let _ = parser.parse_line(
        r#"{"type":"turn_end","message":{"role":"assistant","content":[]},"toolResults":[{"toolCallId":"t10","toolName":"flock_send","content":"sent","isError":false}]}"#,
    );
    assert!(parser.sent_via_flock_send());

    // `agent_settled` aborted=true sets aborted & is_error
    let ab = parser.parse_line(r#"{"type":"agent_settled","aborted":true}"#);
    assert_eq!(ab.len(), 1);
    assert_eq!(ab[0].is_error, Some(true));

    let summary = parser.finish();
    assert!(summary.aborted);
    assert!(summary.is_error);
}

#[cfg(unix)]
#[tokio::test]
async fn run_pi_cli_sets_current_dir_ignores_stderr_and_streams_stdout() {
    let tmp = TempDir::new().unwrap();
    let workdir = tmp.path().join("project-a");
    fs::create_dir_all(&workdir).unwrap();
    let agent_dir = tmp.path().join("home").join(".pi").join("agent");
    let layout = PiLayout::from_roots(tmp.path().join("home"), &agent_dir);

    let mock_bin = tmp.path().join("bin").join("pi");
    let script = r#"#!/bin/sh
for arg in "$@"; do
  case "$arg" in
    --model|--provider|--api-key|--no-mcp|--no-session|--yolo|-y|--auto)
      echo "ERROR: forbidden flag $arg" >&2
      exit 2
      ;;
  esac
done
# Emit misleading JSON noise to stderr (MUST be ignored by parser)
echo '{"type":"session","version":3,"id":"WRONG-STDERR-ID"}' >&2
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"STDERR-LEAK"}]}}' >&2
# Emit valid --mode json to stdout
echo '{"type":"session","version":3,"id":"real-stdout-sid","cwd":"'"$(pwd)"'"}'
echo '{"type":"message_update","usage":{},"assistantMessageEvent":{"type":"text_delta","contentIndex":0,"delta":"cwd='"$(pwd)"' agent='"$PI_CODING_AGENT_DIR"'"}}'
echo '{"type":"agent_settled","aborted":false}'
"#;
    write_executable_script(&mock_bin, script);

    let (ui_tx, mut ui_rx) = broadcast::channel(32);
    let discovered = Arc::new(Mutex::new(Vec::<String>::new()));
    let discovered_cb = Arc::clone(&discovered);
    let on_sid = move |sid: &str| {
        discovered_cb.lock().unwrap().push(sid.to_string());
    };

    let outcome = run_pi_cli(
        &mock_bin,
        &layout,
        &PiCliMode::New {
            cwd: Some(workdir.to_string_lossy().into_owned()),
            name: Some("Smoke Test".to_string()),
            append_system_prompt: None,
        },
        "- dash prompt",
        "pi",
        "pending",
        Some("room-x".into()),
        Some("msg-1".into()),
        Some(&ui_tx),
        Some(&on_sid),
        DEFAULT_PI_CLI_TIMEOUT,
        true,
        None,
    )
    .await
    .unwrap();

    assert_eq!(outcome.session_id.as_deref(), Some("real-stdout-sid"));
    let reply = outcome.reply_text.expect("reply text");
    assert!(!reply.contains("STDERR-LEAK"));
    assert!(
        reply.contains("project-a"),
        "expected current_dir to be project-a, got: {reply}"
    );
    assert!(reply.contains(&agent_dir.to_string_lossy().into_owned()));
    assert!(!outcome.sent_via_flock_send);
    assert_eq!(
        *discovered.lock().unwrap(),
        vec!["real-stdout-sid".to_string()]
    );

    let mut received_text = false;
    while let Ok(ev) = ui_rx.try_recv() {
        if let WsUiEvent::StreamDelta(d) = ev
            && d.kind == StreamDeltaKind::Text
        {
            received_text = true;
            assert_eq!(d.session_id, "real-stdout-sid");
        }
    }
    assert!(received_text);
}

// ============================================================================
// 4. Session Log Parser (JSONL v3) & SessionGraph Scanner
// ============================================================================

#[test]
fn session_log_and_sessiongraph_scan_jsonl_v3_with_work_record() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let agent_dir = home.join(".pi").join("agent");
    let layout = PiLayout::from_roots(&home, &agent_dir);

    let cwd_dir_name = encode_cwd_dir("/workspace/alpha");
    assert_eq!(cwd_dir_name, "--workspace-alpha--");

    let s1_path = layout
        .sessions_dir()
        .join(&cwd_dir_name)
        .join("2026-12-29T03-03-31-215Z_01a2bfc0-c48d-7254-873d-630149cd3e25.jsonl");
    fs::create_dir_all(s1_path.parent().unwrap()).unwrap();

    let jsonl_v3 = r#"{"type":"session","version":3,"id":"01a2bfc0-c48d-7254-873d-630149cd3e25","timestamp":"2026-12-29T03:03:31.215Z","cwd":"/workspace/alpha"}
{"type":"session_info","id":"info-1","parentId":null,"timestamp":"2026-12-29T03:03:32.000Z","name":"Refactor Pi Adapter"}
{"type":"model_change","id":"mc-1","parentId":"info-1","timestamp":"2026-12-29T03:03:32.100Z","model":"anthropic/claude-sonnet-4"}
{"type":"message","id":"m1","parentId":"mc-1","timestamp":"2026-12-29T03:03:33.000Z","message":{"role":"system","content":"system prompt ignored"}}
{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-12-29T03:03:34.000Z","message":{"role":"user","content":"Add pi json stream parser"}}
{"type":"message","id":"m3","parentId":"m2","timestamp":"2026-12-29T03:03:35.000Z","message":{"role":"assistant","content":[{"type":"thinking","thinking":"Inspecting json.md protocol"},{"type":"text","text":"Implemented PiStreamParser with echo suppression."},{"type":"toolCall","id":"tc-9","name":"mcp__flock__flock_send","arguments":{"to":"claude","content":"Pi parser ready"}}],"stopReason":"toolUse"}}
{"type":"message","id":"m4","parentId":"m3","timestamp":"2026-12-29T03:03:36.000Z","message":{"role":"toolResult","toolCallId":"tc-9","toolName":"mcp__flock__flock_send","content":[{"type":"text","text":"ok"}],"isError":false,"durationMs":15}}
"#;
    fs::write(&s1_path, jsonl_v3).unwrap();

    let parsed_direct = parse_pi_jsonl(jsonl_v3);
    assert_eq!(parsed_direct.turn_count, 1);
    assert_eq!(parsed_direct.title.as_deref(), Some("Refactor Pi Adapter"));
    assert_eq!(parsed_direct.cwd, "/workspace/alpha");

    let scanner = PiSessionScanner::with_layout(layout.clone());
    assert_eq!(scanner.source_id(), "pi");
    assert_eq!(scanner.display_name(), "Pi");

    let sg_cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));
    let discovered = scanner.scan(&sg_cfg);
    assert_eq!(discovered.len(), 1);

    let limits = ParseLimits {
        max_entry_chars: 4000,
        tool_call_chars: 2000,
    };
    let s1_parsed = scanner.parse(&discovered[0], &limits).unwrap();
    assert_eq!(s1_parsed.title.as_deref(), Some("Refactor Pi Adapter"));
    assert_eq!(s1_parsed.cwd, "/workspace/alpha");
    assert_eq!(s1_parsed.origin.as_deref(), Some("pi"));

    // Locate & path traversal protection (canonicalize on macOS where /var -> /private/var)
    let located = scanner
        .locate_session_log(&sg_cfg, "01a2bfc0-c48d-7254-873d-630149cd3e25")
        .expect("should locate pi session log");
    assert_eq!(
        fs::canonicalize(&located).unwrap(),
        fs::canonicalize(&s1_path).unwrap()
    );
    assert!(scanner.locate_session_log(&sg_cfg, "../etc/passwd").is_none());

    // WorkRecord extraction
    let wr = extract_work_record_from_pi_log(
        &s1_path,
        &WorkRecordRequest {
            session_id: "01a2bfc0-c48d-7254-873d-630149cd3e25".to_string(),
            source: Some("pi".to_string()),
            target_time_ms: None,
            message_content: Some("Pi parser ready".to_string()),
            max_steps: Some(20),
        },
    )
    .unwrap()
    .expect("work record");
    assert!(wr.available);
    assert_eq!(wr.source.as_deref(), Some("pi"));
    assert_eq!(wr.turn, Some(1));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Text));
    assert!(wr.steps.iter().any(|s| {
        s.kind == WorkStepKind::ToolCall && s.tool_name.as_deref() == Some("mcp__flock__flock_send")
    }));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolResult));

    // Index into SessionGraphEngine and verify BM25 search
    let engine = SessionGraphEngine::with_scanners(sg_cfg, vec![Box::new(scanner)]);
    let report = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(report.sessions, 1);
    let query_res = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_string()),
            query: Some("echo suppression".to_string()),
            source: Some("pi".to_string()),
            ..Default::default()
        })
        .unwrap();
    let res_str = serde_json::to_string(&query_res).unwrap();
    assert!(
        res_str.contains("01a2bfc0-c48d-7254-873d-630149cd3e25"),
        "search should find pi session: {res_str}"
    );
}

// ============================================================================
// 5. Assets Provider (`PiAssetProvider`)
// ============================================================================

#[test]
fn asset_provider_targets_skills_isolation_and_adopt_rollback() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let agent_dir = home.join(".pi").join("agent");
    fs::create_dir_all(&agent_dir).unwrap();

    let mcp_path = agent_dir.join("mcp.json");
    let orig_mcp = r#"{
  "mcpServers": {
    "docs": {
      "url": "https://docs.example.com/mcp",
      "headers": {
        "X-Example-Header": "placeholder"
      }
    }
  }
}
"#;
    fs::write(&mcp_path, orig_mcp).unwrap();

    let provider = PiAssetProvider::new();
    let paths = AssetPaths::for_sandbox(
        home.clone(),
        tmp.path().join("flock"),
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        tmp.path().join("repo"),
    )
    .with_provider(Arc::new(provider.clone()));

    assert_eq!(provider.peer_id(), "pi");

    let mcp_targets = provider.mcp_targets(&paths);
    assert_eq!(mcp_targets.len(), 1);
    assert_eq!(mcp_targets[0].config_path, mcp_path);
    assert_eq!(mcp_targets[0].format, McpConfigFormat::JsonMcpServers);
    assert_eq!(mcp_targets[0].root_key, "mcpServers");
    assert!(mcp_targets[0].takeover_supported);

    // Canonical skill dir MUST be `<agent_dir>/skills`, NEVER `~/.agents/skills/`
    let canonical = provider
        .canonical_skill_dir(&paths)
        .expect("canonical skill dir");
    assert_eq!(canonical, agent_dir.join("skills"));
    assert!(!canonical.to_string_lossy().contains(".agents"));

    let skill_targets = provider.skill_targets(&paths);
    assert_eq!(skill_targets[0].skills_dir, agent_dir.join("skills"));
    assert!(skill_targets[0].takeover_supported);

    // Portable HTTP server not host-bound
    let portable_http = McpTransport::Http {
        url: "https://docs.example.com/mcp".to_string(),
        headers: BTreeMap::from([("X-Example-Header".to_string(), "placeholder".to_string())]),
    };
    assert!(!provider.is_host_bound_mcp(
        &portable_http,
        Some(&json!({"url":"https://docs.example.com/mcp"}))
    ));

    // Scan -> Adopt -> Rollback roundtrip
    let groups = scan_unmanaged_mcps(&paths).unwrap();
    assert!(groups.iter().any(|g| g.id == "docs"));

    adopt_mcp(
        &paths,
        AdoptMcpRequest {
            server_id: "docs".to_string(),
            source_harness: "pi".to_string(),
            source_config_path: None,
            enabled_peers: BTreeSet::from(["pi".to_string()]),
            take_over_harnesses: vec!["pi".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    let after_adopt: Value = serde_json::from_slice(&fs::read(&mcp_path).unwrap()).unwrap();
    assert!(after_adopt["mcpServers"].get("docs").is_none());

    rollback_mcp(
        &paths,
        RollbackMcpRequest {
            server_id: Some("docs".to_string()),
            harness: Some("pi".to_string()),
            source_config_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    let restored: Value = serde_json::from_slice(&fs::read(&mcp_path).unwrap()).unwrap();
    assert_eq!(
        restored["mcpServers"]["docs"]["url"],
        "https://docs.example.com/mcp"
    );
}

// ============================================================================
// 6. Runtime Adapter: AppOnly Defer, Session Routing, Dual Echo Suppression
// ============================================================================

#[tokio::test]
async fn runtime_app_only_defers_and_missing_cli_defers_cleanly() {
    let tmp = TempDir::new().unwrap();
    let layout = PiLayout::from_roots(
        tmp.path().join("home"),
        tmp.path().join("home/.pi/agent"),
    );
    let adapter = PiRuntimeAdapter::new()
        .with_layout(layout)
        .with_binary_override(None, false);

    assert_eq!(adapter.kind(), HarnessKind::Pi);
    let caps = adapter.capabilities();
    assert!(!caps.supports_gui);
    assert!(caps.supports_cli);
    assert!(caps.supports_live_stream);

    let app_peer = pi_peer(DispatchPreference::AppOnly, false);
    let out_app = adapter
        .dispatch(AdapterDispatchRequest {
            room_id: "room-1".to_string(),
            peer: app_peer,
            session_key: "sess-1".to_string(),
            strategy: SessionStrategy::Auto,
            is_new_session: true,
            caller_workspace: None,
            messages: vec![],
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(!out_app.delivered);
    assert_eq!(out_app.channel, "app");
    let reason = out_app
        .defer_reason
        .expect("AppOnly must have clear defer_reason");
    assert!(reason.contains("Pi") && reason.contains("cli_only"));

    let cli_peer = pi_peer(DispatchPreference::CliOnly, false);
    assert!(!adapter.is_online(&cli_peer).await);
    let out_cli = adapter
        .dispatch(AdapterDispatchRequest {
            room_id: "room-1".to_string(),
            peer: cli_peer,
            session_key: "sess-1".to_string(),
            strategy: SessionStrategy::Auto,
            is_new_session: true,
            caller_workspace: None,
            messages: vec![],
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(!out_cli.delivered);
    assert_eq!(out_cli.channel, "cli");
    assert!(out_cli.defer_reason.unwrap().contains("not found"));
}

#[tokio::test]
async fn runtime_lists_local_sessions_and_routes_workspace_aligned_auto_session() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let agent_dir = home.join(".pi").join("agent");
    let layout = PiLayout::from_roots(&home, &agent_dir);

    let alpha_dir = layout.sessions_dir().join(encode_cwd_dir("/repo/alpha"));
    fs::create_dir_all(&alpha_dir).unwrap();
    fs::write(
        alpha_dir.join("2026-12-29T01-00-00-000Z_sid-alpha.jsonl"),
        concat!(
            r#"{"type":"session","version":3,"id":"sid-alpha","timestamp":"2026-12-29T01:00:00Z","cwd":"/repo/alpha"}"#,
            "\n",
            r#"{"type":"session_info","id":"i1","parentId":null,"timestamp":"2026-12-29T01:00:01Z","name":"Alpha Work"}"#,
            "\n",
            r#"{"type":"message","id":"m1","parentId":"i1","timestamp":"2026-12-29T01:00:02Z","message":{"role":"user","content":"hi"}}"#,
            "\n"
        ),
    )
    .unwrap();

    let beta_dir = layout.sessions_dir().join(encode_cwd_dir("/repo/beta"));
    fs::create_dir_all(&beta_dir).unwrap();
    fs::write(
        beta_dir.join("2026-12-29T02-00-00-000Z_sid-beta.jsonl"),
        concat!(
            r#"{"type":"session","version":3,"id":"sid-beta","timestamp":"2026-12-29T02:00:00Z","cwd":"/repo/beta"}"#,
            "\n",
            r#"{"type":"session_info","id":"i1","parentId":null,"timestamp":"2026-12-29T02:00:01Z","name":"Beta Work"}"#,
            "\n",
            r#"{"type":"message","id":"m1","parentId":"i1","timestamp":"2026-12-29T02:00:02Z","message":{"role":"user","content":"hi"}}"#,
            "\n"
        ),
    )
    .unwrap();

    let adapter = PiRuntimeAdapter::new()
        .with_layout(layout)
        .with_binary_override(None, false);
    let peer = pi_peer(DispatchPreference::CliOnly, false);

    let sessions = adapter
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert_eq!(sessions.len(), 2);
    assert_eq!(sessions[0].session_id, "sid-beta");
    assert_eq!(sessions[1].session_id, "sid-alpha");

    // Workspace-aligned auto routing picks matching workspace even if another is newer
    let routed_alpha = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                caller_workspace: Some("/repo/alpha".to_string()),
                room_id: "room-route".to_string(),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(routed_alpha.as_deref(), Some("sid-alpha"));

    // Unmatched workspace returns None (never hijacks another workspace's session)
    let routed_gamma = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                caller_workspace: Some("/repo/gamma".to_string()),
                room_id: "room-route".to_string(),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert!(routed_gamma.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_dispatch_direct_reply_and_dual_echo_suppression() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let agent_dir = home.join(".pi").join("agent");
    let workdir = tmp.path().join("ws");
    fs::create_dir_all(&workdir).unwrap();
    let layout = PiLayout::from_roots(&home, &agent_dir);
    let store = FlockStore::open(&tmp.path().join("flock.db")).unwrap();
    let notify = Arc::new(Notify::new());

    // Script 1: plain assistant reply (no flock_send)
    let bin_plain = tmp.path().join("bin").join("pi-plain");
    write_executable_script(
        &bin_plain,
        r#"#!/bin/sh
echo '{"type":"session","version":3,"id":"pi-live-1","cwd":"/ws"}'
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Direct reply from Pi"}],"stopReason":"stop"}}'
echo '{"type":"agent_settled","aborted":false}'
"#,
    );

    let adapter_plain = PiRuntimeAdapter::new()
        .with_layout(layout.clone())
        .with_store(store.clone())
        .with_queue_notify(Arc::clone(&notify))
        .with_binary_override(Some(bin_plain), false)
        .with_cli_timeout(Duration::from_secs(10));

    let peer = pi_peer(DispatchPreference::CliOnly, true);
    assert!(adapter_plain.is_online(&peer).await);
    assert!(adapter_plain.can_push_inbound(&peer).await);

    let msg = ChatMessage {
        id: "msg-100".to_string(),
        room_id: "room-echo".to_string(),
        from_peer: "human".to_string(),
        from_session: None,
        content: "Say hello".to_string(),
        attachments: vec![],
        reply_to: None,
        hop_count: 0,
        created_at: now_unix_ms(),
        token_usage: None,
    };

    let out_plain = adapter_plain
        .dispatch(AdapterDispatchRequest {
            room_id: "room-echo".to_string(),
            peer: peer.clone(),
            session_key: "new-placeholder".to_string(),
            strategy: SessionStrategy::New {
                cwd: Some(workdir.to_string_lossy().into_owned()),
                title: None,
            },
            is_new_session: true,
            caller_workspace: Some(workdir.to_string_lossy().into_owned()),
            messages: vec![msg.clone()],
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();

    assert!(out_plain.delivered);
    assert_eq!(out_plain.channel, "cli");
    assert_eq!(out_plain.actual_session_id, "pi-live-1");
    assert_eq!(
        out_plain.direct_reply.as_deref(),
        Some("Direct reply from Pi")
    );
    assert!(!adapter_plain.is_session_busy("pi", "pi-live-1"));
    assert!(
        adapter_plain
            .is_session_idle(&peer, "pi-live-1")
            .await
            .unwrap()
    );

    // Script 2: Echo suppression via `mcp__flock__flock_send` tool call in stream
    let bin_echo_tool = tmp.path().join("bin").join("pi-echo-tool");
    write_executable_script(
        &bin_echo_tool,
        r#"#!/bin/sh
echo '{"type":"session","version":3,"id":"pi-live-2"}'
echo '{"type":"tool_execution_start","toolCallId":"c1","toolName":"mcp__flock__flock_send","args":{"content":"Already sent!"}}'
echo '{"type":"tool_execution_end","toolCallId":"c1","toolName":"mcp__flock__flock_send","result":{"content":[{"type":"text","text":"ok"}]},"isError":false}'
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Already sent!"}],"stopReason":"stop"}}'
echo '{"type":"agent_settled","aborted":false}'
"#,
    );
    let adapter_echo = PiRuntimeAdapter::new()
        .with_layout(layout.clone())
        .with_store(store.clone())
        .with_binary_override(Some(bin_echo_tool), false);

    let out_echo = adapter_echo
        .dispatch(AdapterDispatchRequest {
            room_id: "room-echo".to_string(),
            peer: peer.clone(),
            session_key: "pi-live-2".to_string(),
            strategy: SessionStrategy::Auto,
            is_new_session: false,
            caller_workspace: Some(workdir.to_string_lossy().into_owned()),
            messages: vec![msg.clone()],
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(out_echo.delivered);
    assert!(
        out_echo.direct_reply.is_none(),
        "direct_reply must be suppressed when mcp__flock__flock_send succeeded"
    );

    // Script 3: Echo suppression via `on_outbound_message` hook during turn
    let bin_slow = tmp.path().join("bin").join("pi-slow");
    write_executable_script(
        &bin_slow,
        r#"#!/bin/sh
sleep 0.25
echo '{"type":"session","version":3,"id":"pi-live-3"}'
echo '{"type":"message_end","message":{"role":"assistant","content":[{"type":"text","text":"Duplicate stdout summary"}],"stopReason":"stop"}}'
echo '{"type":"agent_settled","aborted":false}'
"#,
    );
    let adapter_hook = Arc::new(
        PiRuntimeAdapter::new()
            .with_layout(layout)
            .with_binary_override(Some(bin_slow), false),
    );
    let adapter_hook_bg = Arc::clone(&adapter_hook);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let outbound = ChatMessage {
            id: "msg-out-1".to_string(),
            room_id: "room-hook".to_string(),
            from_peer: "pi".to_string(),
            from_session: Some("pi-live-3".to_string()),
            content: "Sent via Hub MCP".to_string(),
            attachments: vec![],
            reply_to: None,
            hop_count: 1,
            created_at: now_unix_ms(),
            token_usage: None,
        };
        adapter_hook_bg.on_outbound_message("pi", &outbound).await;
    });

    let out_hook = adapter_hook
        .dispatch(AdapterDispatchRequest {
            room_id: "room-hook".to_string(),
            peer,
            session_key: "pi-live-3".to_string(),
            strategy: SessionStrategy::Auto,
            is_new_session: false,
            caller_workspace: Some(workdir.to_string_lossy().into_owned()),
            messages: vec![msg],
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(out_hook.delivered);
    assert!(
        out_hook.direct_reply.is_none(),
        "direct_reply must be suppressed when on_outbound_message fired during dispatch"
    );
    assert_eq!(PI_MCP_KEY_PATH, ["mcpServers", "flock"]);
}
