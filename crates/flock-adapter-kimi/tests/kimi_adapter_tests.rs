use flock_adapter_kimi::{
    KIMI_CLI_BINARY, KIMI_DISPLAY_NAME, KIMI_HARNESS_ID, KIMI_PEER_ID,
    KIMI_SESSIONGRAPH_DISPLAY_NAME, KIMI_SESSIONGRAPH_SOURCE_ID,
    KimiAssetProvider, KimiCliMode, KimiInstallerAdapter, KimiLayout, KimiRuntimeAdapter,
    KimiSessionScanner, KimiStreamParser, build_kimi_args,
    classify_kimi_processes, extract_work_record_from_kimi_log, is_flock_send_tool_name,
    is_forbidden_path, kimi_mcp_url, parse_kimi_jsonl, unwrap_windows_cmd_shim,
    validate_session_id,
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
use flock_adapter_kimi::{
    DEFAULT_KIMI_CLI_TIMEOUT, KIMI_MCP_KEY_PATH, build_kimi_mcp_entry, run_kimi_cli,
};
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

fn kimi_peer(pref: DispatchPreference, skip_permissions: bool) -> PeerProfile {
    PeerProfile {
        id: KIMI_PEER_ID.to_string(),
        display_name: KIMI_DISPLAY_NAME.to_string(),
        aliases: vec!["kimi-code".to_string()],
        harness_kind: HarnessKind::Kimi,
        capabilities: vec!["coding".to_string(), "terminal".to_string()],
        description: "Kimi Code CLI peer".to_string(),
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
    assert_eq!(KIMI_HARNESS_ID, "kimi");
    assert_eq!(KIMI_PEER_ID, "kimi");
    assert_eq!(KIMI_DISPLAY_NAME, "Kimi Code");
    assert_eq!(KIMI_CLI_BINARY, "kimi");
    assert_eq!(KIMI_SESSIONGRAPH_SOURCE_ID, "kimi");
    assert_eq!(KIMI_SESSIONGRAPH_DISPLAY_NAME, "Kimi Code");

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let kimi_home = home.join(".kimi-code");
    let layout = KimiLayout::from_roots(&home, &kimi_home);

    // Strictly forbidden paths
    assert!(layout.is_forbidden_path(&kimi_home.join("config.toml")));
    assert!(layout.is_forbidden_path(&kimi_home.join("tui.toml")));
    assert!(layout.is_forbidden_path(&kimi_home.join("credentials").join("mcp").join("tokens.json")));
    assert!(layout.is_forbidden_path(&home.join(".kimi").join("config.toml")));
    assert!(layout.is_forbidden_path(&home.join(".kimi").join("mcp-oauth").join("oauth.json")));
    assert!(layout.is_forbidden_path(Path::new("/Applications/Kimi Code.app/Contents/Info.plist")));
    assert!(layout.is_forbidden_path(&home.join(".gemini").join("config").join("config.json")));
    assert!(is_forbidden_path(&kimi_home.join("config.toml"), &home, &kimi_home));

    // Allowed paths
    assert!(!layout.is_forbidden_path(&layout.mcp_json_path()));
    assert!(!layout.is_forbidden_path(&layout.skills_dir()));
}

#[test]
fn validate_session_id_blocks_traversal_and_accepts_valid_ids() {
    assert!(validate_session_id("sess-1234_abcd"));
    assert!(validate_session_id("550e8400-e29b-41d4-a716-446655440000"));
    assert!(validate_session_id("turn.2026-12-17"));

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
    let kimi_home = home.join(".kimi-code");
    let layout = KimiLayout::from_roots(&home, &kimi_home);

    // 1. Standalone `~/.kimi-code/bin/kimi`
    let standalone_bin = kimi_home.join("bin").join("kimi");
    write_executable_script(&standalone_bin, "#!/bin/sh\necho ok\n");
    let found = layout.find_cli(None, &[], true);
    assert_eq!(found.as_deref(), Some(standalone_bin.as_path()));

    // 2. Remove standalone -> fallback to `~/.nvm/versions/node/v22.5.0/bin/kimi`
    fs::remove_file(&standalone_bin).unwrap();
    let nvm_bin = home
        .join(".nvm")
        .join("versions")
        .join("node")
        .join("v22.5.0")
        .join("bin")
        .join("kimi");
    write_executable_script(&nvm_bin, "#!/bin/sh\necho ok\n");
    let found_nvm = layout.find_cli(None, &[], true);
    assert_eq!(found_nvm.as_deref(), Some(nvm_bin.as_path()));

    // 3. Explicit `PATH` takes priority over system/nvm dirs
    let path_dir = tmp.path().join("custom-path");
    let path_bin = path_dir.join("kimi");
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
        .join("@moonshot-ai")
        .join("kimi-code")
        .join("bin")
        .join("kimi.mjs");
    fs::create_dir_all(script_path.parent().unwrap()).unwrap();
    fs::write(&script_path, "console.log('kimi');\n").unwrap();

    let node_exe = npm_dir.join("node.exe");
    fs::write(&node_exe, b"MZ").unwrap();

    let shim_cmd = npm_dir.join("kimi.cmd");
    fs::write(
        &shim_cmd,
        "@ECHO off\r\n\"%dp0%\\node.exe\" \"%dp0%\\node_modules\\@moonshot-ai\\kimi-code\\bin\\kimi.mjs\" %*\r\n",
    )
    .unwrap();

    let unwrapped = unwrap_windows_cmd_shim(&shim_cmd, &[], true).expect("should unwrap node shim");
    assert_eq!(unwrapped.0, node_exe);
    assert_eq!(unwrapped.1, vec![script_path.to_string_lossy().into_owned()]);

    // Direct native exe shim
    let bin_dir = tmp.path().join("native");
    fs::create_dir_all(&bin_dir).unwrap();
    let native_exe = bin_dir.join("kimi.exe");
    fs::write(&native_exe, b"MZ").unwrap();
    let native_cmd = bin_dir.join("kimi.cmd");
    fs::write(&native_cmd, "@ECHO off\r\n\"%~dp0\\kimi.exe\" %*\r\n").unwrap();

    let unwrapped_exe =
        unwrap_windows_cmd_shim(&native_cmd, &[], true).expect("should unwrap native exe shim");
    assert_eq!(unwrapped_exe.0, native_exe);
    assert!(unwrapped_exe.1.is_empty());
}

// ============================================================================
// 2. Installer: Anti-False-Positive Detect, Surgical Patch, Drift & Rollback
// ============================================================================

#[test]
fn installer_detect_anti_false_positive_and_process_classification() {
    let tmp = TempDir::new().unwrap();
    let paths = sandbox_paths(&tmp);
    let adapter = KimiInstallerAdapter::new();

    // Empty sandbox -> NOT installed, NOT applied, NOT running
    let det = adapter.detect(&paths).unwrap();
    assert_eq!(det.id, "kimi");
    assert_eq!(det.name, "Kimi Code");
    assert!(!det.installed);
    assert!(!det.applied);
    assert!(!det.running);
    assert!(!det.supports_gui);
    assert!(det.supports_cli);

    // Only legacy ~/.kimi exists -> still NOT installed for first-class kimi-code
    fs::create_dir_all(paths.home_dir.join(".kimi")).unwrap();
    let det_legacy_only = adapter.detect(&paths).unwrap();
    assert!(!det_legacy_only.installed);

    // Creating ~/.kimi-code -> installed=true, applied=false
    fs::create_dir_all(paths.home_dir.join(".kimi-code")).unwrap();
    let det_installed = adapter.detect(&paths).unwrap();
    assert!(det_installed.installed);
    assert!(!det_installed.applied);

    // Process classification
    let procs = vec![
        "/Applications/Kimi Code.app/Contents/MacOS/Kimi Code".to_string(),
        "/usr/local/bin/flock daemon".to_string(),
        "/Users/alice/.kimi-code/bin/kimi --prompt hi --output-format stream-json".to_string(),
    ];
    assert_eq!(classify_kimi_processes(&procs), (false, true));
    let npm_procs = vec![
        "node /Users/alice/.nvm/versions/node/v22/lib/node_modules/@moonshot-ai/kimi-code/dist/cli.js".to_string(),
    ];
    assert_eq!(classify_kimi_processes(&npm_procs), (false, true));
    let unrelated = vec!["/Applications/Flock.app/Contents/MacOS/flock-desktop".to_string()];
    assert_eq!(classify_kimi_processes(&unrelated), (false, false));
}

#[test]
fn installer_apply_drift_doctor_and_lossless_rollback_zero_interference() {
    let tmp = TempDir::new().unwrap();
    let paths = sandbox_paths(&tmp);
    let adapter = KimiInstallerAdapter::new();
    let layout = KimiLayout::from_installer_paths(&paths);

    // Seed existing ~/.kimi-code with forbidden files AND a sibling MCP server
    fs::create_dir_all(layout.credentials_dir()).unwrap();
    let orig_config_toml = "default_model = \"kimi-k2.5\"\n[providers.moonshot]\nlabel = \"placeholder\"\n";
    let orig_tui_toml = "theme = \"dark\"\n";
    let orig_creds = r#"{"note":"placeholder"}"#;
    fs::write(layout.config_toml_path(), orig_config_toml).unwrap();
    fs::write(layout.tui_toml_path(), orig_tui_toml).unwrap();
    fs::write(layout.credentials_dir().join("tokens.json"), orig_creds).unwrap();

    let orig_mcp = r#"{
  "mcpServers": {
    "github": {
      "transport": "http",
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
    assert_eq!(dry.target, HarnessTarget::Kimi);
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
    assert_eq!(flock_entry["transport"], "http");
    assert_eq!(flock_entry["url"], kimi_mcp_url());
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
    assert_eq!(fs::read_to_string(layout.config_toml_path()).unwrap(), orig_config_toml);
    assert_eq!(fs::read_to_string(layout.tui_toml_path()).unwrap(), orig_tui_toml);
    assert_eq!(
        fs::read_to_string(layout.credentials_dir().join("tokens.json")).unwrap(),
        orig_creds
    );

    // 3. Idempotent re-apply
    let second = adapter.apply(&paths, false, None).unwrap();
    assert!(!second.changed);

    // 4. Detect & doctor are completely green
    let det = adapter.detect(&paths).unwrap();
    assert!(det.installed);
    assert!(det.applied);
    let checks = adapter.doctor(&paths).unwrap();
    assert!(checks.iter().all(|c| c.ok), "expected all doctor checks ok: {checks:?}");

    // 5. Drift detection: transport drift (`"sse"` instead of `"http"`)
    let mut drifted = parsed.clone();
    drifted["mcpServers"]["flock"]["transport"] = json!("sse");
    fs::write(
        layout.mcp_json_path(),
        serde_json::to_vec_pretty(&drifted).unwrap(),
    )
    .unwrap();
    let det_transport_drift = adapter.detect(&paths).unwrap();
    assert!(!det_transport_drift.applied);
    assert!(det_transport_drift.details.contains("transport_drift=true"));
    let doc_drift = adapter.doctor(&paths).unwrap();
    assert!(!doc_drift.iter().find(|c| c.name == "kimi_mcp_config").unwrap().ok);

    // 6. Drift detection: stale Bearer token
    let mut stale_tok = parsed.clone();
    stale_tok["mcpServers"]["flock"]["headers"]["Authorization"] = json!("placeholder-value");
    fs::write(
        layout.mcp_json_path(),
        serde_json::to_vec_pretty(&stale_tok).unwrap(),
    )
    .unwrap();
    let det_tok_drift = adapter.detect(&paths).unwrap();
    assert!(!det_tok_drift.applied);
    assert!(det_tok_drift.details.contains("token_stale=true"));

    // 7. Re-apply repairs drift
    let repaired = adapter.apply(&paths, false, None).unwrap();
    assert!(repaired.changed);
    assert!(adapter.detect(&paths).unwrap().applied);

    // 8. Rollback removes ONLY `mcpServers.flock`, preserving `github` and forbidden files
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
    assert_eq!(fs::read_to_string(layout.config_toml_path()).unwrap(), orig_config_toml);
    assert_eq!(fs::read_to_string(layout.tui_toml_path()).unwrap(), orig_tui_toml);
    assert_eq!(
        fs::read_to_string(layout.credentials_dir().join("tokens.json")).unwrap(),
        orig_creds
    );

    // Second rollback is a no-op
    let rb2 = adapter.rollback(&paths, false, None).unwrap();
    assert!(!rb2.changed);
}

#[test]
fn installer_rollback_deletes_newly_created_mcp_json() {
    let tmp = TempDir::new().unwrap();
    let paths = sandbox_paths(&tmp);
    let adapter = KimiInstallerAdapter::new();
    let layout = KimiLayout::from_installer_paths(&paths);

    assert!(!layout.mcp_json_path().exists());
    let res = adapter.apply(&paths, false, None).unwrap();
    assert!(res.changed);
    assert!(layout.mcp_json_path().is_file());

    let rb = adapter.rollback(&paths, false, None).unwrap();
    assert!(rb.changed);
    assert!(!layout.mcp_json_path().exists());
    assert!(!layout.kimi_home.exists());
}

// ============================================================================
// 3. CLI Args (CRITICAL PITFALLS!) & Stream Parser & Runner
// ============================================================================

#[test]
fn build_kimi_args_enforces_all_critical_safety_invariants() {
    let forbidden_flags = [
        "--yolo",
        "-y",
        "--auto",
        "--plan",
        "-w",
        "--worktree",
        "--work-dir",
        "--print",
        "--mcp-config-file",
        "--model",
        "--provider",
        "--api-key",
        "--base-url",
        "--proxy",
    ];

    let new_mode = KimiCliMode::New {
        cwd: Some("/tmp/my-workspace".to_string()),
    };
    let resume_mode = KimiCliMode::Resume {
        session_id: "sess-abc-123".to_string(),
        cwd: Some("/tmp/my-workspace".to_string()),
    };

    for skip_permissions in [false, true] {
        let new_args = build_kimi_args(&new_mode, "hello kimi", skip_permissions);
        assert_eq!(
            new_args,
            vec!["--prompt", "hello kimi", "--output-format", "stream-json"]
        );

        let resume_args = build_kimi_args(&resume_mode, "continue", skip_permissions);
        assert_eq!(
            resume_args,
            vec![
                "--session",
                "sess-abc-123",
                "--prompt",
                "continue",
                "--output-format",
                "stream-json"
            ]
        );

        for args in [&new_args, &resume_args] {
            for bad in forbidden_flags {
                assert!(
                    !args.iter().any(|a| a == bad || a.starts_with(&format!("{bad}="))),
                    "forbidden flag `{bad}` leaked into kimi args (skip_permissions={skip_permissions}): {args:?}"
                );
            }
        }
    }
}

#[test]
fn stream_parser_handles_session_started_resume_hint_tools_and_echo_suppression() {
    assert!(is_flock_send_tool_name("mcp__flock__flock_send"));
    assert!(is_flock_send_tool_name("flock_send"));
    assert!(is_flock_send_tool_name("custom_flock_send"));
    assert!(!is_flock_send_tool_name("mcp__flock__flock_roster"));

    let mut parser = KimiStreamParser::new("kimi", "pending", Some("room-1".into()), Some("m-1".into()));

    // 1. Early `session.started`
    let d0 = parser.parse_line(r#"{"role":"meta","type":"session.started","session_id":"kimi-sess-001"}"#);
    assert!(d0.is_empty());
    assert_eq!(parser.discovered_session_id(), Some("kimi-sess-001"));

    // 2. Assistant message with text + OpenAI-style `tool_calls`
    let d1 = parser.parse_line(
        r#"{"role":"assistant","content":"Checking roster...","tool_calls":[{"id":"call_1","type":"function","function":{"name":"mcp__flock__flock_send","arguments":"{\"to\":\"claude\",\"content\":\"Done!\"}"}}]}"#,
    );
    assert_eq!(d1.len(), 2);
    assert_eq!(d1[0].kind, StreamDeltaKind::Text);
    assert_eq!(d1[0].delta, "Checking roster...");
    assert_eq!(d1[0].session_id, "kimi-sess-001");
    assert_eq!(d1[1].kind, StreamDeltaKind::ToolCall);
    assert_eq!(d1[1].call_id.as_deref(), Some("call_1"));
    assert_eq!(d1[1].tool_name.as_deref(), Some("mcp__flock__flock_send"));

    // 3. Tool result succeeds -> echo suppression flag flips true
    let d2 = parser.parse_line(r#"{"role":"tool","tool_call_id":"call_1","content":"{\"sent\":true}"}"#);
    assert_eq!(d2.len(), 1);
    assert_eq!(d2[0].kind, StreamDeltaKind::ToolResult);
    assert_eq!(d2[0].is_error, Some(false));
    assert!(parser.sent_via_flock_send());

    // 4. Trailing `session.resume_hint`
    let _ = parser.parse_line(r#"{"role":"meta","type":"session.resume_hint","session_id":"kimi-sess-001"}"#);

    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("kimi-sess-001"));
    assert_eq!(summary.final_response.as_deref(), Some("Checking roster..."));
    assert!(summary.sent_via_flock_send);
    assert!(!summary.is_error);
}

#[test]
fn stream_parser_handles_resume_hint_only_defensive_variants_and_denied_tool() {
    let mut parser = KimiStreamParser::new("kimi", "pending", None, None);

    // Defensive `type: "assistant"` with `message.content[]` array
    let deltas = parser.parse_line(
        r#"{"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Plan step"},{"type":"text","text":"Reply body"},{"type":"tool_use","id":"t9","name":"mcp__flock__flock_send","input":{"content":"blocked"}}]}}"#,
    );
    assert_eq!(deltas.len(), 3);
    assert_eq!(deltas[0].kind, StreamDeltaKind::Thinking);
    assert_eq!(deltas[1].kind, StreamDeltaKind::Text);
    assert_eq!(deltas[2].kind, StreamDeltaKind::ToolCall);

    // Denied by permission rule -> MUST NOT set `sent_via_flock_send`
    let tr = parser.parse_line(
        r#"{"role":"tool","tool_call_id":"t9","content":"Tool \"mcp__flock__flock_send\" was denied by permission rule."}"#,
    );
    assert_eq!(tr.len(), 1);
    assert_eq!(tr[0].is_error, Some(true));
    assert!(!parser.sent_via_flock_send());

    // Trailing resume_hint when `session.started` was absent
    let _ = parser.parse_line(r#"{"type":"session.resume_hint","session_id":"kimi-tail-99"}"#);
    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("kimi-tail-99"));
    assert_eq!(summary.final_response.as_deref(), Some("Reply body"));
    assert!(!summary.sent_via_flock_send);
}

#[cfg(unix)]
#[tokio::test]
async fn run_kimi_cli_sets_current_dir_ignores_stderr_and_streams_stdout() {
    let tmp = TempDir::new().unwrap();
    let workdir = tmp.path().join("project-a");
    fs::create_dir_all(&workdir).unwrap();
    let kimi_home = tmp.path().join("home").join(".kimi-code");
    let layout = KimiLayout::from_roots(tmp.path().join("home"), &kimi_home);

    let mock_bin = tmp.path().join("bin").join("kimi");
    let script = r#"#!/bin/sh
# Fail immediately if forbidden flags appear
for arg in "$@"; do
  case "$arg" in
    --yolo|-y|--auto|--plan|-w|--worktree|--print|--model)
      echo "ERROR: forbidden flag $arg" >&2
      exit 2
      ;;
  esac
done
# Emit debug/thinking JSON noise to stderr (MUST be ignored by parser)
echo '{"role":"meta","type":"session.started","session_id":"WRONG-STDERR-ID"}' >&2
echo '{"role":"assistant","content":"STDERR-LEAK"}' >&2
# Emit valid stream-json to stdout
echo '{"role":"meta","type":"session.started","session_id":"real-stdout-sid"}'
echo "{\"role\":\"assistant\",\"content\":\"cwd=$(pwd) home=$KIMI_CODE_HOME\"}"
echo '{"role":"meta","type":"session.resume_hint","session_id":"real-stdout-sid"}'
"#;
    write_executable_script(&mock_bin, script);

    let (ui_tx, mut ui_rx) = broadcast::channel(32);
    let discovered = Arc::new(Mutex::new(Vec::<String>::new()));
    let discovered_cb = Arc::clone(&discovered);
    let on_sid = move |sid: &str| {
        discovered_cb.lock().unwrap().push(sid.to_string());
    };

    let outcome = run_kimi_cli(
        &mock_bin,
        &layout,
        &KimiCliMode::New {
            cwd: Some(workdir.to_string_lossy().into_owned()),
        },
        "hello",
        "kimi",
        "pending",
        Some("room-x".into()),
        Some("msg-1".into()),
        Some(&ui_tx),
        Some(&on_sid),
        DEFAULT_KIMI_CLI_TIMEOUT,
        true, // even when true, must NOT pass --yolo/-y/--auto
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
    assert!(reply.contains(&kimi_home.to_string_lossy().into_owned()));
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
// 4. Session Log Parser & SessionGraph Scanner (Primary + Legacy Fallback)
// ============================================================================

#[test]
fn session_log_and_sessiongraph_scan_primary_and_legacy_fallback_with_work_record() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let kimi_home = home.join(".kimi-code");
    let legacy_home = home.join(".kimi");
    let layout = KimiLayout::from_roots(&home, &kimi_home);

    // 1. Primary `MoonshotAI/kimi-code` session (`session_index.jsonl` + `state.json` + `agents/main/wire.jsonl`)
    let s1_dir = kimi_home.join("sessions").join("ws-key-1").join("sess-primary-1");
    fs::create_dir_all(s1_dir.join("agents").join("main")).unwrap();
    fs::write(
        kimi_home.join("session_index.jsonl"),
        format!(
            "{{\"sessionId\":\"sess-primary-1\",\"sessionDir\":\"{}\",\"workDir\":\"/workspace/alpha\"}}\n",
            s1_dir.to_string_lossy().replace('\\', "\\\\")
        ),
    )
    .unwrap();
    fs::write(
        s1_dir.join("state.json"),
        r#"{
  "id": "sess-primary-1",
  "title": "Refactor Kimi Adapter",
  "cwd": "/workspace/alpha",
  "createdAt": "2026-12-17T08:00:00Z",
  "updatedAt": "2026-12-17T08:05:00Z",
  "lastPrompt": "Add kimi stream-json parser"
}"#,
    )
    .unwrap();
    let wire_content = r#"{"type":"metadata","created_at":"2026-12-17T08:00:00Z","protocol_version":2}
{"type":"turn.prompt","timestamp":"2026-12-17T08:01:00Z","origin":{"kind":"user"},"input":"Add kimi stream-json parser"}
{"type":"context.append_message","timestamp":"2026-12-17T08:01:00Z","message":{"role":"user","content":"Add kimi stream-json parser"}}
{"type":"context.append_loop_event","timestamp":"2026-12-17T08:01:05Z","event":{"type":"content.part","part":{"type":"thinking","thinking":"Inspecting stream-json protocol"}}}
{"type":"context.append_loop_event","timestamp":"2026-12-17T08:01:10Z","event":{"type":"content.part","part":{"type":"text","text":"Implemented KimiStreamParser with echo suppression."}}}
{"type":"context.append_message","timestamp":"2026-12-17T08:01:12Z","message":{"role":"assistant","content":"Implemented KimiStreamParser with echo suppression.","tool_calls":[{"id":"tc-9","type":"function","function":{"name":"mcp__flock__flock_send","arguments":"{\"to\":\"claude\",\"content\":\"Kimi parser ready\"}"}}]}}
{"type":"context.append_message","timestamp":"2026-12-17T08:01:13Z","message":{"role":"tool","tool_call_id":"tc-9","content":"ok"}}
{"type":"usage.record","timestamp":"2026-12-17T08:01:14Z","input_tokens":120,"output_tokens":45}
"#;
    let s1_wire = s1_dir.join("agents").join("main").join("wire.jsonl");
    fs::write(&s1_wire, wire_content).unwrap();

    // 2. Legacy `~/.kimi/sessions/<hash>/<sid>/context.jsonl` fallback
    let legacy_s2_dir = legacy_home.join("sessions").join("hash99").join("sess-legacy-2");
    fs::create_dir_all(&legacy_s2_dir).unwrap();
    let legacy_ctx = r#"{"role":"user","content":"Explain legacy kimi-cli context","timestamp":1765950000}
{"role":"assistant","content":"Legacy context.jsonl indexed read-only!","timestamp":1765950010}
"#;
    fs::write(legacy_s2_dir.join("context.jsonl"), legacy_ctx).unwrap();

    // Duplicate session ID in legacy dir must be deduplicated in favor of primary
    let legacy_dup_dir = legacy_home.join("sessions").join("hash99").join("sess-primary-1");
    fs::create_dir_all(&legacy_dup_dir).unwrap();
    fs::write(
        legacy_dup_dir.join("context.jsonl"),
        r#"{"role":"user","content":"STALE LEGACY DUPLICATE"}"#,
    )
    .unwrap();

    // Parse direct check
    let parsed_direct = parse_kimi_jsonl(wire_content);
    assert_eq!(parsed_direct.turn_count, 1);
    // `context.append_message` duplicating `turn.prompt` and loop text must not double-emit
    let user_entries: Vec<_> = parsed_direct
        .entries
        .iter()
        .filter(|e| matches!(e.kind, flock_adapter_kimi::KimiLogEntryKind::User { .. }))
        .collect();
    assert_eq!(user_entries.len(), 1);
    let asst_entries: Vec<_> = parsed_direct
        .entries
        .iter()
        .filter(|e| matches!(e.kind, flock_adapter_kimi::KimiLogEntryKind::Assistant { .. }))
        .collect();
    assert_eq!(asst_entries.len(), 1);

    // Scanner + SessionGraphEngine end-to-end
    let scanner = KimiSessionScanner::with_layout(layout.clone());
    assert_eq!(scanner.source_id(), "kimi");
    assert_eq!(scanner.display_name(), "Kimi Code");

    let sg_cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));
    let discovered = scanner.scan(&sg_cfg);
    assert_eq!(discovered.len(), 2, "expected 1 primary + 1 legacy (deduped): {discovered:?}");

    let limits = ParseLimits {
        max_entry_chars: 4000,
        tool_call_chars: 2000,
    };
    let s1_disc = discovered.iter().find(|d| d.id_fallback == "sess-primary-1").unwrap();
    let s1_parsed = scanner.parse(s1_disc, &limits).unwrap();
    assert_eq!(s1_parsed.title.as_deref(), Some("Refactor Kimi Adapter"));
    assert_eq!(s1_parsed.cwd, "/workspace/alpha");
    assert_eq!(s1_parsed.origin.as_deref(), Some("kimi"));

    let s2_disc = discovered.iter().find(|d| d.id_fallback == "sess-legacy-2").unwrap();
    let s2_parsed = scanner.parse(s2_disc, &limits).unwrap();
    assert_eq!(s2_parsed.id, "sess-legacy-2");
    assert!(s2_parsed
        .entries
        .iter()
        .any(|e| e.text.contains("Legacy context.jsonl indexed read-only!")));

    // Locate & path traversal protection
    assert_eq!(
        scanner.locate_session_log(&sg_cfg, "sess-primary-1").as_deref(),
        Some(s1_wire.as_path())
    );
    assert_eq!(
        scanner.locate_session_log(&sg_cfg, "sess-legacy-2").as_deref(),
        Some(legacy_s2_dir.join("context.jsonl").as_path())
    );
    assert!(scanner.locate_session_log(&sg_cfg, "../etc/passwd").is_none());

    // WorkRecord extraction matches `flock_send` content and extracts Thinking + Text + ToolCall + ToolResult
    let wr = extract_work_record_from_kimi_log(
        &s1_wire,
        &WorkRecordRequest {
            session_id: "sess-primary-1".to_string(),
            source: Some("kimi".to_string()),
            target_time_ms: None,
            message_content: Some("Kimi parser ready".to_string()),
            max_steps: Some(20),
        },
    )
    .unwrap()
    .expect("work record");
    assert!(wr.available);
    assert_eq!(wr.source.as_deref(), Some("kimi"));
    assert_eq!(wr.turn, Some(1));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Text));
    assert!(wr
        .steps
        .iter()
        .any(|s| s.kind == WorkStepKind::ToolCall && s.tool_name.as_deref() == Some("mcp__flock__flock_send")));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolResult));

    // Index into SessionGraphEngine and verify BM25 search
    let engine = SessionGraphEngine::with_scanners(sg_cfg, vec![Box::new(scanner)]);
    let report = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(report.sessions, 2);
    let query_res = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_string()),
            query: Some("echo suppression".to_string()),
            source: Some("kimi".to_string()),
            ..Default::default()
        })
        .unwrap();
    let res_str = serde_json::to_string(&query_res).unwrap();
    assert!(res_str.contains("sess-primary-1"), "search should find primary session: {res_str}");
}

// ============================================================================
// 5. Assets Provider (`KimiAssetProvider`)
// ============================================================================

#[test]
fn asset_provider_targets_skills_isolation_host_filter_and_adopt_rollback() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let kimi_home = home.join(".kimi-code");
    let legacy_skills = home.join(".kimi").join("skills");
    fs::create_dir_all(&kimi_home).unwrap();
    fs::create_dir_all(&legacy_skills).unwrap();

    let mcp_path = kimi_home.join("mcp.json");
    let orig_mcp = r#"{
  "mcpServers": {
    "docs": {
      "transport": "http",
      "url": "https://docs.example.com/mcp",
      "headers": {
        "X-Example-Header": "placeholder"
      }
    }
  }
}
"#;
    fs::write(&mcp_path, orig_mcp).unwrap();

    let provider = KimiAssetProvider::new();
    let paths = AssetPaths::for_sandbox(
        home.clone(),
        tmp.path().join("flock"),
        tmp.path().join("dsh"),
        tmp.path().join("gemini"),
        tmp.path().join("repo"),
    )
    .with_provider(Arc::new(provider.clone()));

    assert_eq!(provider.peer_id(), "kimi");

    let mcp_targets = provider.mcp_targets(&paths);
    assert_eq!(mcp_targets.len(), 1);
    assert_eq!(mcp_targets[0].config_path, mcp_path);
    assert_eq!(mcp_targets[0].format, McpConfigFormat::JsonMcpServers);
    assert_eq!(mcp_targets[0].root_key, "mcpServers");
    assert!(mcp_targets[0].takeover_supported);

    // Canonical skill dir MUST be `<kimi_home>/skills`, NEVER `~/.agents/skills/`
    let canonical = provider.canonical_skill_dir(&paths).expect("canonical skill dir");
    assert_eq!(canonical, kimi_home.join("skills"));
    assert!(!canonical.to_string_lossy().contains(".agents"));

    let skill_targets = provider.skill_targets(&paths);
    assert_eq!(skill_targets.len(), 2);
    assert_eq!(skill_targets[0].skills_dir, kimi_home.join("skills"));
    assert!(skill_targets[0].takeover_supported);
    assert_eq!(skill_targets[1].skills_dir, legacy_skills);
    assert!(!skill_targets[1].takeover_supported);

    // Host-bound MCP filtering
    let app_bundle_transport = McpTransport::Stdio {
        command: "/Applications/Kimi Code.app/Contents/MacOS/helper".to_string(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
    };
    assert!(provider.is_host_bound_mcp(&app_bundle_transport, None));
    let rel_transport = McpTransport::Stdio {
        command: "./local-mcp".to_string(),
        args: vec![],
        env: BTreeMap::new(),
        cwd: None,
    };
    assert!(provider.is_host_bound_mcp(&rel_transport, None));
    let portable_http = McpTransport::Http {
        url: "https://docs.example.com/mcp".to_string(),
        headers: BTreeMap::from([("X-Example-Header".to_string(), "placeholder".to_string())]),
    };
    assert!(!provider.is_host_bound_mcp(&portable_http, Some(&json!({"transport":"http","url":"https://docs.example.com/mcp"}))));

    // Scan -> Adopt -> Rollback roundtrip
    let groups = scan_unmanaged_mcps(&paths).unwrap();
    assert!(groups.iter().any(|g| g.id == "docs"));

    adopt_mcp(
        &paths,
        AdoptMcpRequest {
            server_id: "docs".to_string(),
            source_harness: "kimi".to_string(),
            source_config_path: None,
            enabled_peers: BTreeSet::from(["kimi".to_string()]),
            take_over_harnesses: vec!["kimi".to_string()],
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
            harness: Some("kimi".to_string()),
            source_config_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    let restored: Value = serde_json::from_slice(&fs::read(&mcp_path).unwrap()).unwrap();
    assert_eq!(restored["mcpServers"]["docs"]["transport"], "http");
    assert_eq!(
        restored["mcpServers"]["docs"]["url"],
        "https://docs.example.com/mcp"
    );
}

// ============================================================================
// 6. Runtime Adapter: AppOnly Defer, Session Routing, Dispatch & Dual Echo Suppression
// ============================================================================

#[tokio::test]
async fn runtime_app_only_defers_and_missing_cli_defers_cleanly() {
    let tmp = TempDir::new().unwrap();
    let layout = KimiLayout::from_roots(tmp.path().join("home"), tmp.path().join("home/.kimi-code"));
    let adapter = KimiRuntimeAdapter::new()
        .with_layout(layout)
        .with_binary_override(None, false);

    assert_eq!(adapter.kind(), HarnessKind::Kimi);
    let caps = adapter.capabilities();
    assert!(!caps.supports_gui);
    assert!(caps.supports_cli);
    assert!(caps.supports_live_stream);

    let app_peer = kimi_peer(DispatchPreference::AppOnly, false);
    let req_app = AdapterDispatchRequest {
        room_id: "room-1".to_string(),
        peer: app_peer,
        session_key: "sess-1".to_string(),
        strategy: SessionStrategy::Auto,
        is_new_session: true,
        caller_workspace: None,
        messages: vec![],
        timeout_secs: None,
        model: None,
    };
    let out_app = adapter.dispatch(req_app).await.unwrap();
    assert!(!out_app.delivered);
    assert_eq!(out_app.channel, "app");
    let reason = out_app.defer_reason.expect("AppOnly must have clear defer_reason");
    assert!(reason.contains("Kimi Code") && reason.contains("cli_only"));

    let cli_peer = kimi_peer(DispatchPreference::CliOnly, false);
    assert!(!adapter.is_online(&cli_peer).await);
    let req_cli = AdapterDispatchRequest {
        room_id: "room-1".to_string(),
        peer: cli_peer,
        session_key: "sess-1".to_string(),
        strategy: SessionStrategy::Auto,
        is_new_session: true,
        caller_workspace: None,
        messages: vec![],
        timeout_secs: None,
        model: None,
    };
    let out_cli = adapter.dispatch(req_cli).await.unwrap();
    assert!(!out_cli.delivered);
    assert_eq!(out_cli.channel, "cli");
    assert!(out_cli.defer_reason.unwrap().contains("not found"));
}

#[tokio::test]
async fn runtime_lists_local_sessions_and_routes_workspace_aligned_auto_session() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let kimi_home = home.join(".kimi-code");
    let layout = KimiLayout::from_roots(&home, &kimi_home);

    let s_alpha = kimi_home.join("sessions").join("ws-a").join("sid-alpha");
    fs::create_dir_all(&s_alpha).unwrap();
    fs::write(
        s_alpha.join("state.json"),
        r#"{"id":"sid-alpha","title":"Alpha Work","cwd":"/repo/alpha","updatedAt":1765960000000}"#,
    )
    .unwrap();

    let s_beta = kimi_home.join("sessions").join("ws-b").join("sid-beta");
    fs::create_dir_all(&s_beta).unwrap();
    fs::write(
        s_beta.join("state.json"),
        r#"{"id":"sid-beta","title":"Beta Work","cwd":"/repo/beta","updatedAt":1765970000000}"#,
    )
    .unwrap();

    let adapter = KimiRuntimeAdapter::new()
        .with_layout(layout)
        .with_binary_override(None, false);
    let peer = kimi_peer(DispatchPreference::CliOnly, false);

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
}

#[cfg(unix)]
#[tokio::test]
async fn runtime_dispatch_direct_reply_and_dual_echo_suppression() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let kimi_home = home.join(".kimi-code");
    let workdir = tmp.path().join("ws");
    fs::create_dir_all(&workdir).unwrap();
    let layout = KimiLayout::from_roots(&home, &kimi_home);
    let store = FlockStore::open(&tmp.path().join("flock.db")).unwrap();
    let notify = Arc::new(Notify::new());

    // Script 1: plain assistant reply (no flock_send)
    let bin_plain = tmp.path().join("bin").join("kimi-plain");
    write_executable_script(
        &bin_plain,
        r#"#!/bin/sh
echo '{"role":"meta","type":"session.started","session_id":"kimi-live-1"}'
echo '{"role":"assistant","content":"Direct reply from Kimi"}'
echo '{"role":"meta","type":"session.resume_hint","session_id":"kimi-live-1"}'
"#,
    );

    let adapter_plain = KimiRuntimeAdapter::new()
        .with_layout(layout.clone())
        .with_store(store.clone())
        .with_queue_notify(Arc::clone(&notify))
        .with_binary_override(Some(bin_plain), false)
        .with_cli_timeout(Duration::from_secs(10));

    let peer = kimi_peer(DispatchPreference::CliOnly, true);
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
    assert_eq!(out_plain.actual_session_id, "kimi-live-1");
    assert_eq!(
        out_plain.direct_reply.as_deref(),
        Some("Direct reply from Kimi")
    );
    assert!(!adapter_plain.is_session_busy("kimi", "kimi-live-1"));
    assert!(adapter_plain.is_session_idle(&peer, "kimi-live-1").await.unwrap());

    // Script 2: Echo suppression via `mcp__flock__flock_send` tool call in stream
    let bin_echo_tool = tmp.path().join("bin").join("kimi-echo-tool");
    write_executable_script(
        &bin_echo_tool,
        r#"#!/bin/sh
echo '{"role":"meta","type":"session.started","session_id":"kimi-live-2"}'
echo '{"role":"assistant","content":"Already sent!","tool_calls":[{"id":"c1","type":"function","function":{"name":"mcp__flock__flock_send","arguments":"{\"to\":\"human\",\"content\":\"Already sent!\"}"}}]}'
echo '{"role":"tool","tool_call_id":"c1","content":"ok"}'
"#,
    );
    let adapter_echo = KimiRuntimeAdapter::new()
        .with_layout(layout.clone())
        .with_store(store.clone())
        .with_binary_override(Some(bin_echo_tool), false);

    let out_echo = adapter_echo
        .dispatch(AdapterDispatchRequest {
            room_id: "room-echo".to_string(),
            peer: peer.clone(),
            session_key: "kimi-live-2".to_string(),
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
    let bin_slow = tmp.path().join("bin").join("kimi-slow");
    write_executable_script(
        &bin_slow,
        r#"#!/bin/sh
sleep 0.25
echo '{"role":"meta","type":"session.started","session_id":"kimi-live-3"}'
echo '{"role":"assistant","content":"Duplicate stdout summary"}'
"#,
    );
    let adapter_hook = Arc::new(
        KimiRuntimeAdapter::new()
            .with_layout(layout)
            .with_binary_override(Some(bin_slow), false),
    );
    let adapter_hook_bg = Arc::clone(&adapter_hook);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        let outbound = ChatMessage {
            id: "msg-out-1".to_string(),
            room_id: "room-hook".to_string(),
            from_peer: "kimi".to_string(),
            from_session: Some("kimi-live-3".to_string()),
            content: "Sent via Hub MCP".to_string(),
            attachments: vec![],
            reply_to: None,
            hop_count: 1,
            created_at: now_unix_ms(),
            token_usage: None,
        };
        adapter_hook_bg.on_outbound_message("kimi", &outbound).await;
    });

    let out_hook = adapter_hook
        .dispatch(AdapterDispatchRequest {
            room_id: "room-hook".to_string(),
            peer,
            session_key: "kimi-live-3".to_string(),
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
    assert_eq!(KIMI_MCP_KEY_PATH, ["mcpServers", "flock"]);
}

#[test]
fn wire_jsonl_parser_ignores_injected_system_reminder_user_messages() {
    let raw = [
        r#"{"type":"metadata","protocol_version":"1.5","created_at":1797565432412}"#,
        r#"{"type":"turn.prompt","agentId":"main","input":[{"type":"text","text":"Reply with exactly: KIMI_LIVE_OK"}],"turnId":0}"#,
        r#"{"type":"context.append_message","agentId":"main","message":{"role":"user","content":[{"type":"text","text":"Reply with exactly: KIMI_LIVE_OK"}]}}"#,
        r#"{"type":"context.append_message","agentId":"main","message":{"role":"user","content":[{"type":"text","text":"<system-reminder>\nToday's date is 2026-12-18\n</system-reminder>"}]}}"#,
        r#"{"type":"context.append_loop_event","agentId":"main","event":{"type":"content.part","turnId":"0","step":1,"part":{"type":"text","text":"KIMI_LIVE_OK"}},"time":1797565433020}"#,
        r#"{"type":"turn.ended","agentId":"main","turnId":0,"reason":"completed","time":1797565433025}"#,
    ]
    .join("\n");

    let parsed = parse_kimi_jsonl(&raw);
    assert_eq!(parsed.turn_count, 1);
    assert_eq!(parsed.first_user_text.as_deref(), Some("Reply with exactly: KIMI_LIVE_OK"));
    assert_eq!(parsed.last_assistant_text.as_deref(), Some("KIMI_LIVE_OK"));
    assert_eq!(parsed.entries.len(), 2);
}
