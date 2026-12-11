use flock_adapter_codebuddy::{
    CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES, CODEBUDDY_SESSIONGRAPH_SOURCE_ID,
    CodeBuddyAssetProvider, CodeBuddyCliCapability, CodeBuddyCliMode, CodeBuddyInstallerAdapter,
    CodeBuddyLayout, CodeBuddyRuntimeAdapter, CodeBuddySessionScanner, CodeBuddyStreamParser,
    CodeBuddyVariant, TempMcpConfigGuard, build_codebuddy_args, build_temp_mcp_config_json,
    classify_codebuddy_processes, decode_workspace_slug, discover_valid_skill_dirs,
    expand_tilde_with_home, find_binary_in_dirs, is_supported_codebuddy_mcp_transport,
    is_valid_codebuddy_mcp_server_id, is_windows_batch_file, parse_file_uri, probe_cli_capability,
    resolve_home_dir_from_env, should_omit_temp_mcp_config, unwrap_windows_cmd_shim,
    validate_codebuddy_mcp_server_id, validate_session_id,
    verify_json_allowlist_zero_interference, verify_json_zero_interference,
};
use flock_assets::{
    AssetPaths, HarnessAssetProvider, McpTransport, list_external_sources, scan_unmanaged_mcps,
    scan_unmanaged_skills,
};
use flock_core::{
    AdapterDispatchRequest, AdapterRoutingContext, ChatMessage, DispatchPreference, HarnessKind,
    HarnessRuntimeAdapter, HarnessTarget, PeerEndpoint, PeerPermissions, PeerProfile, RunState,
    SessionFilter, SessionStrategy, StreamDeltaKind, WsUiEvent, now_unix_ms,
};
use flock_installer::{HarnessInstallerAdapter, InstallerPaths};
use flock_sessiongraph::{
    SessionGraphConfig, SessionGraphEngine, SessionGraphQuery, SessionSourceScanner,
    WorkRecordRequest, WorkStepKind,
};
use flock_store::FlockStore;
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

struct Sandbox {
    _tmp: TempDir,
    home: PathBuf,
    flock_home: PathBuf,
    codebuddy_home: PathBuf,
    codebuddy_cn_home: PathBuf,
    installer_paths: InstallerPaths,
    asset_paths: AssetPaths,
    layout: CodeBuddyLayout,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let flock_home = tmp.path().join("flock");
        let dsh_home = home.join(".dsh");
        let gemini_home = home.join(".gemini");
        let repo_root = tmp.path().join("repo");

        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&flock_home).unwrap();

        let installer_paths = InstallerPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            dsh_home,
            gemini_home,
            repo_root,
        );
        let layout = CodeBuddyLayout::from_installer_paths(&installer_paths);
        let codebuddy_home = layout.codebuddy_home.clone();
        let codebuddy_cn_home = layout.codebuddy_cn_home.clone();

        let asset_paths_base = AssetPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            installer_paths.dsh_home.clone(),
            installer_paths.gemini_home.clone(),
            installer_paths.repo_root.clone().unwrap(),
        );
        let asset_paths = CodeBuddyAssetProvider::register_all(asset_paths_base);

        Self {
            _tmp: tmp,
            home,
            flock_home,
            codebuddy_home,
            codebuddy_cn_home,
            installer_paths,
            asset_paths,
            layout,
        }
    }
}

fn peer_profile(variant: CodeBuddyVariant, pref: DispatchPreference) -> PeerProfile {
    PeerProfile {
        id: variant.peer_id().to_string(),
        display_name: variant.display_name().to_string(),
        aliases: Vec::new(),
        harness_kind: variant.harness_kind(),
        capabilities: vec![
            "coding".to_string(),
            "ide".to_string(),
            "terminal".to_string(),
            "workspace".to_string(),
            "sessions".to_string(),
        ],
        description: format!("{} peer", variant.display_name()),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions {
            dispatch_preference: pref,
            ..Default::default()
        },
    }
}

#[cfg(unix)]
fn write_exec_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

// ============================================================================
// 1. Parameterized 2-Peer Engine, Layout & Zero-Interference Guards
// ============================================================================

#[test]
fn two_peer_parameterized_engine_contracts_match() {
    assert_eq!(CodeBuddyVariant::ALL.len(), 2);
    let expected = [
        (
            CodeBuddyVariant::Cn,
            "codebuddy_cn",
            "CodeBuddy CN",
            HarnessKind::CodeBuddyCn,
            HarnessTarget::CodeBuddyCn,
            Some("buddycn"),
            true,
            true,
        ),
        (
            CodeBuddyVariant::International,
            "codebuddy",
            "CodeBuddy",
            HarnessKind::CodeBuddy,
            HarnessTarget::CodeBuddy,
            Some("buddy"),
            true,
            true,
        ),
    ];

    for (variant, id, name, kind, target, cli_bin, gui, cli) in expected {
        assert_eq!(variant.peer_id(), id);
        assert_eq!(variant.display_name(), name);
        assert_eq!(variant.harness_kind(), kind);
        assert_eq!(variant.harness_target(), target);
        assert_eq!(variant.cli_binary(), cli_bin);
        assert_eq!(variant.supports_gui(), gui);
        assert_eq!(variant.supports_cli(), cli);
        assert_eq!(CodeBuddyVariant::from_peer_id(id), Some(variant));
        assert_eq!(CodeBuddyVariant::from_harness_kind(kind), Some(variant));
        assert_eq!(CodeBuddyVariant::from_harness_target(target), Some(variant));
        let desc = variant.harness_descriptor();
        assert_eq!(
            (desc.id, desc.cli_binary, desc.supports_gui, desc.supports_cli),
            (id, cli_bin, gui, cli)
        );
    }
    assert_eq!(CodeBuddyVariant::from_peer_id("codebuddy_cn_cli"), None);
    assert_eq!(CodeBuddyVariant::from_peer_id("codebuddy_cli"), None);
}

#[test]
fn layout_hermetic_and_zero_interference_forbidden_paths() {
    let sb = Sandbox::new();
    assert_eq!(sb.layout.codebuddy_home, sb.home.join(".codebuddy"));
    assert_eq!(sb.layout.codebuddy_cn_home, sb.home.join(".codebuddycn"));

    // Allowed shared extension paths
    assert!(!sb.layout.is_forbidden_path(&sb.layout.mcp_json_path()));
    assert!(!sb.layout.is_forbidden_path(&sb.layout.settings_path()));
    assert!(!sb.layout.is_forbidden_path(&sb.layout.skills_dir()));

    // Forbidden paths (SQLite DB, IDE shells, auth, .app bundles)
    for forbidden in [
        sb.codebuddy_home.join("codebuddy.db"),
        sb.codebuddy_home.join("codebuddy.db-wal"),
        sb.codebuddy_home.join("codebuddy.db-shm"),
        sb.codebuddy_home.join("codebuddy.db-journal"),
        sb.codebuddy_home.join("ide-acp").join("session.json"),
        sb.codebuddy_home.join("ide-runs").join("run-1"),
        sb.codebuddy_cn_home.join("ide-runs").join("run-2"),
        sb.codebuddy_home
            .join("CodeBuddyExtension")
            .join("Data")
            .join("Public")
            .join("auth"),
        sb.layout
            .app_data_dir_cn
            .join("Data")
            .join("Public")
            .join("auth")
            .join("token.json"),
        sb.layout
            .app_data_dir_intl
            .join("Data")
            .join("Public")
            .join("auth")
            .join("token.json"),
        PathBuf::from("/Applications/CodeBuddy CN.app/Contents/Resources/app/out/cli.js"),
        PathBuf::from("/Applications/CodeBuddy.app/Contents/Info.plist"),
    ] {
        assert!(
            sb.layout.is_forbidden_path(&forbidden),
            "expected {} to be forbidden",
            forbidden.display()
        );
    }

    assert!(validate_session_id("f5401a2a-7294-4926-8101-0a808cbfbab9"));
    assert!(!validate_session_id("../etc/passwd"));
    assert!(!validate_session_id("a/b"));
    assert!(!validate_session_id("a\\b"));
    assert!(!validate_session_id(""));

    assert_eq!(
        expand_tilde_with_home("~/work/codebuddy", &sb.home),
        sb.home.join("work").join("codebuddy")
    );
    assert_eq!(
        resolve_home_dir_from_env(
            true,
            Some(OsString::from("/unix/home")),
            Some(OsString::from(r"C:\Users\Alice")),
            None,
            None,
        ),
        PathBuf::from(r"C:\Users\Alice")
    );
    assert_eq!(
        parse_file_uri("file:///Users/admin/My%20Repo").as_deref(),
        Some("/Users/admin/My Repo")
    );
}

#[test]
fn windows_cmd_shim_unwrapping_and_binary_discovery() {
    let tmp = TempDir::new().unwrap();
    let bin_dir = tmp.path().join("bin");
    let pkg_dir = bin_dir.join("node_modules").join("@tencent-ai").join("codebuddy");
    fs::create_dir_all(&pkg_dir).unwrap();
    let entry_js = pkg_dir.join("cli.js");
    fs::write(&entry_js, "console.log('ok');").unwrap();

    let node_exe = bin_dir.join("node.exe");
    fs::write(&node_exe, b"").unwrap();
    let cmd_path = bin_dir.join("codebuddy.cmd");
    fs::write(
        &cmd_path,
        "@ECHO off\r\n\"%dp0%\\node.exe\" \"%dp0%\\node_modules\\@tencent-ai\\codebuddy\\cli.js\" %*\r\n",
    )
    .unwrap();

    assert!(is_windows_batch_file(&cmd_path));
    assert_eq!(
        find_binary_in_dirs("codebuddy", std::slice::from_ref(&bin_dir), true),
        Some(cmd_path.clone())
    );
    let unwrapped = unwrap_windows_cmd_shim(&cmd_path, &[bin_dir], true).unwrap();
    assert_eq!(unwrapped.0, node_exe);
    assert_eq!(unwrapped.1, vec![entry_js.to_string_lossy().into_owned()]);
}

// ============================================================================
// 2. Dynamic `--cli` Capability Probe (CN 5.0.0 vs Legacy Intl 1.106.1 vs Standalone)
// ============================================================================

#[test]
fn dynamic_cli_capability_probe_handles_app_out_cli_js_and_help_output() {
    let tmp = TempDir::new().unwrap();

    // Case A: CN 5.0.0-style `<app>/Contents/Resources/app/out/cli.js` with `--cli`
    let cn_app_bin = tmp
        .path()
        .join("CodeBuddy CN.app/Contents/Resources/app/bin");
    let cn_app_out = tmp
        .path()
        .join("CodeBuddy CN.app/Contents/Resources/app/out");
    fs::create_dir_all(&cn_app_bin).unwrap();
    fs::create_dir_all(&cn_app_out).unwrap();
    fs::write(cn_app_out.join("cli.js"), "const flag='--cli';").unwrap();
    let cn_code = cn_app_bin.join("code");
    fs::write(&cn_code, "#!/bin/sh\n").unwrap();
    assert_eq!(
        probe_cli_capability(&cn_code),
        CodeBuddyCliCapability::IdeWrapperWithCliFlag
    );

    // Case B: Legacy CodeBuddy.app 1.106.1 `<app>/Contents/Resources/app/out/cli.js` lacking `--cli`
    let intl_app_bin = tmp
        .path()
        .join("CodeBuddy.app/Contents/Resources/app/bin");
    let intl_app_out = tmp
        .path()
        .join("CodeBuddy.app/Contents/Resources/app/out");
    fs::create_dir_all(&intl_app_bin).unwrap();
    fs::create_dir_all(&intl_app_out).unwrap();
    fs::write(intl_app_out.join("cli.js"), "console.log('chat only');").unwrap();
    let intl_code = intl_app_bin.join("code");
    fs::write(&intl_code, "#!/bin/sh\n").unwrap();
    assert_eq!(
        probe_cli_capability(&intl_code),
        CodeBuddyCliCapability::UnsupportedIdeWrapper
    );

    #[cfg(unix)]
    {
        // Case C: Executable `buddy` printing 1.106.1 help without `--cli`
        let legacy_buddy = tmp.path().join("bin/buddy");
        write_exec_script(
            &legacy_buddy,
            "#!/bin/sh\necho 'CodeBuddy 1.106.1'\necho 'Usage: buddy [options]'\necho 'Subcommands'\necho '  chat'\n",
        );
        assert_eq!(
            probe_cli_capability(&legacy_buddy),
            CodeBuddyCliCapability::UnsupportedIdeWrapper
        );

        // Case D: Executable `buddycn` printing `--cli -- -p --output-format`
        let modern_buddycn = tmp.path().join("bin/buddycn");
        write_exec_script(
            &modern_buddycn,
            "#!/bin/sh\necho 'CodeBuddy CN 5.0.0'\necho 'Usage: buddycn --cli -- [options]'\necho '  -p, --print'\necho '  --output-format <format>'\n",
        );
        assert_eq!(
            probe_cli_capability(&modern_buddycn),
            CodeBuddyCliCapability::IdeWrapperWithCliFlag
        );

        // Case E: Standalone `cbc` printing `-p` & `--output-format` without `--cli`
        let standalone_cbc = tmp.path().join("bin/cbc");
        write_exec_script(
            &standalone_cbc,
            "#!/bin/sh\necho 'Usage: cbc [options]'\necho '  -p, --print'\necho '  --output-format <format>'\n",
        );
        assert_eq!(
            probe_cli_capability(&standalone_cbc),
            CodeBuddyCliCapability::StandaloneDirectCli
        );
    }
}

// ============================================================================
// 3. Shared 2-Peer Installer, Rollback Coordination & Zero-Interference
// ============================================================================

#[test]
fn installer_detect_empty_sandbox_and_marks_legacy_buddy_installed() {
    let sb = Sandbox::new();
    for adapter in CodeBuddyInstallerAdapter::all() {
        let det = adapter.detect(&sb.installer_paths).unwrap();
        assert!(!det.installed, "{} should not be installed", det.id);
        assert!(!det.applied);
        assert!(!det.running);
        assert!(!det.running_gui);
        assert!(!det.running_cli);
        assert_eq!((det.supports_gui, det.supports_cli), (true, true));
    }

    #[cfg(unix)]
    {
        let bin_dir = sb.home.join(".codebuddy").join("bin");
        let legacy_buddy = bin_dir.join("buddy");
        write_exec_script(
            &legacy_buddy,
            "#!/bin/sh\necho 'CodeBuddy 1.106.1'\necho 'Usage: buddy [options]'\necho 'Subcommands'\necho '  chat'\n",
        );
        let mut paths_with_bin = sb.installer_paths.clone();
        paths_with_bin.extra_bin_dirs = vec![bin_dir.clone()];

        let det = CodeBuddyInstallerAdapter::international()
            .detect(&paths_with_bin)
            .unwrap();
        assert!(det.installed, "legacy buddy must still report installed=true");
        assert!(det.details.contains("cli_headless=false"));
        assert!(!det.running_cli, "legacy buddy without --cli must not report running_cli=true");

        let modern_buddycn = bin_dir.join("buddycn");
        write_exec_script(
            &modern_buddycn,
            "#!/bin/sh\necho 'CodeBuddy CN 5.0.0'\necho 'Usage: buddycn --cli -- [options]'\necho '  -p, --print'\necho '  --output-format <format>'\n",
        );
        let det_cn = CodeBuddyInstallerAdapter::cn()
            .detect(&paths_with_bin)
            .unwrap();
        assert!(det_cn.installed);
        assert!(det_cn.details.contains("cli_headless=true"));
        assert!(det_cn.running_cli, "headless buddycn should report running_cli=true");
    }
}

#[test]
fn installer_shared_2_peer_apply_sibling_rollback_and_exact_restore_zero_interference() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.codebuddy_home).unwrap();
    fs::create_dir_all(&sb.codebuddy_cn_home).unwrap();

    // Seed realistic CodeBuddy mcp.json and settings.json with unrelated keys & specific key order
    let orig_mcp = br#"{
  "mcpServers": {
    "context7": {
      "command": "npx",
      "args": ["-y", "@upstash/context7-mcp"]
    }
  },
  "customMeta": {
    "keepOrder": true,
    "zFirst": 1,
    "aSecond": 2
  }
}
"#;
    let orig_settings = br#"{
  "enableModelOptimization": {
    "enabled": true
  },
  "language": "zh-CN",
  "http.proxySupport": "on",
  "env": {
    "CODEBUDDY_PASSTHROUGH_HEADER_PREFIXES": "x-device-token"
  },
  "enabledPlugins": {
    "pptx@codebuddy-plugins-official": true
  },
  "permissions": {
    "allow": ["Read", "Bash(git status)"]
  }
}
"#;
    fs::write(sb.layout.mcp_json_path(), orig_mcp).unwrap();
    fs::write(sb.layout.settings_path(), orig_settings).unwrap();

    // Dry-run leaves disk untouched and does not create auth.token
    let dry = CodeBuddyInstallerAdapter::cn()
        .apply(&sb.installer_paths, true, None)
        .unwrap();
    assert!(dry.dry_run && dry.changed);
    assert!(!sb.flock_home.join("auth.token").exists());
    assert_eq!(fs::read(sb.layout.mcp_json_path()).unwrap(), orig_mcp);

    // 1. Apply codebuddy_cn
    let res1 = CodeBuddyInstallerAdapter::cn()
        .apply(&sb.installer_paths, false, None)
        .unwrap();
    assert!(res1.changed);

    // 2. Apply codebuddy
    let res2 = CodeBuddyInstallerAdapter::international()
        .apply(&sb.installer_paths, false, None)
        .unwrap();
    assert!(res2.changed);

    let after_mcp = fs::read(sb.layout.mcp_json_path()).unwrap();
    let after_settings = fs::read(sb.layout.settings_path()).unwrap();

    // Verify Zero-Interference guards on both shared files
    verify_json_zero_interference(orig_mcp, &after_mcp, &["mcpServers", "flock"]).unwrap();
    verify_json_allowlist_zero_interference(
        orig_settings,
        &after_settings,
        &["permissions", "allow"],
        CODEBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
    )
    .unwrap();

    let settings_val: serde_json::Value = serde_json::from_slice(&after_settings).unwrap();
    assert_eq!(settings_val["language"], "zh-CN");
    assert_eq!(settings_val["http.proxySupport"], "on");
    assert_eq!(
        settings_val["env"]["CODEBUDDY_PASSTHROUGH_HEADER_PREFIXES"],
        "x-device-token"
    );
    assert_eq!(settings_val["enableModelOptimization"]["enabled"], true);
    assert_eq!(
        settings_val["enabledPlugins"]["pptx@codebuddy-plugins-official"],
        true
    );

    // Both enrolled peers detect as applied
    assert!(
        CodeBuddyInstallerAdapter::cn()
            .detect(&sb.installer_paths)
            .unwrap()
            .applied
    );
    let checks_applied = CodeBuddyInstallerAdapter::cn()
        .doctor(&sb.installer_paths)
        .unwrap();
    assert!(
        checks_applied.iter().all(|c| c.ok),
        "expected all doctor checks ok while applied: {checks_applied:?}"
    );
    assert!(
        CodeBuddyInstallerAdapter::international()
            .detect(&sb.installer_paths)
            .unwrap()
            .applied
    );

    // 3. Roll back codebuddy while codebuddy_cn remains applied -> shared files MUST stay intact!
    let rb_intl = CodeBuddyInstallerAdapter::international()
        .rollback(&sb.installer_paths, false, None)
        .unwrap();
    assert!(rb_intl.changed);
    let mid_mcp = fs::read(sb.layout.mcp_json_path()).unwrap();
    let mid_settings = fs::read(sb.layout.settings_path()).unwrap();
    let mid_mcp_val: serde_json::Value = serde_json::from_slice(&mid_mcp).unwrap();
    assert!(
        mid_mcp_val["mcpServers"]["flock"]["url"]
            .as_str()
            .unwrap()
            .contains("peer=codebuddy_cn")
    );
    assert_eq!(mid_settings, after_settings);
    assert!(
        CodeBuddyInstallerAdapter::cn()
            .detect(&sb.installer_paths)
            .unwrap()
            .applied
    );
    assert!(
        !CodeBuddyInstallerAdapter::international()
            .detect(&sb.installer_paths)
            .unwrap()
            .applied
    );

    // 4. Rolling back an unenrolled sibling (codebuddy) is a no-op!
    let rb_unapplied = CodeBuddyInstallerAdapter::international()
        .rollback(&sb.installer_paths, false, None)
        .unwrap();
    assert!(!rb_unapplied.changed);
    assert!(
        CodeBuddyInstallerAdapter::cn()
            .detect(&sb.installer_paths)
            .unwrap()
            .applied
    );

    // 5. Roll back codebuddy_cn (LAST applied peer) -> restores EXACT original bytes!
    let rb_last = CodeBuddyInstallerAdapter::cn()
        .rollback(&sb.installer_paths, false, None)
        .unwrap();
    assert!(rb_last.changed);
    assert_eq!(fs::read(sb.layout.mcp_json_path()).unwrap(), orig_mcp);
    assert_eq!(fs::read(sb.layout.settings_path()).unwrap(), orig_settings);

    // Doctor check after rollback reports stash consistent and flags missing Flock entries
    let checks_after = CodeBuddyInstallerAdapter::cn()
        .doctor(&sb.installer_paths)
        .unwrap();
    assert!(
        checks_after
            .iter()
            .any(|c| c.name == "codebuddy_cn_stash_consistency" && c.ok)
    );
    assert!(
        checks_after
            .iter()
            .any(|c| c.name == "codebuddy_cn_mcp_json" && !c.ok)
    );
}

#[test]
fn installer_rollback_removes_newly_created_files_and_empty_dir() {
    let sb = Sandbox::new();
    assert!(!sb.codebuddy_home.exists());

    CodeBuddyInstallerAdapter::international()
        .apply(&sb.installer_paths, false, None)
        .unwrap();
    assert!(sb.layout.mcp_json_path().is_file());
    assert!(sb.layout.settings_path().is_file());

    let checks = CodeBuddyInstallerAdapter::international()
        .doctor(&sb.installer_paths)
        .unwrap();
    assert!(
        checks
            .iter()
            .filter(|c| c.name != "codebuddy_install")
            .all(|c| c.ok),
        "expected mcp/settings/stash doctor checks ok: {checks:?}"
    );

    CodeBuddyInstallerAdapter::international()
        .rollback(&sb.installer_paths, false, None)
        .unwrap();
    assert!(!sb.layout.mcp_json_path().exists());
    assert!(!sb.layout.settings_path().exists());
    assert!(!sb.codebuddy_home.exists());
}

#[test]
fn process_classification_separates_cn_and_international_modes() {
    let entries = vec![
        (
            "??".to_string(),
            "/Applications/CodeBuddy CN.app/Contents/MacOS/Electron".to_string(),
        ),
        (
            "??".to_string(),
            "/Applications/CodeBuddy CN.app/Contents/Frameworks/CodeBuddy CN Helper (Renderer).app/Contents/MacOS/CodeBuddy CN Helper (Renderer) --type=renderer".to_string(),
        ),
        ("ttys001".to_string(), "buddycn --cli -- -p hi".to_string()),
        ("ttys002".to_string(), "cbc -p hi".to_string()),
    ];
    assert_eq!(
        classify_codebuddy_processes(&entries, CodeBuddyVariant::Cn),
        (true, true)
    );
    assert_eq!(
        classify_codebuddy_processes(&entries, CodeBuddyVariant::International),
        (false, true)
    );

    // Electron/extensionHost processes in CodeBuddy.app must classify as proc_gui=true, proc_cli=false
    let gui_only_entries = vec![
        (
            "ttys001".to_string(),
            "/Applications/CodeBuddy.app/Contents/Frameworks/CodeBuddy Helper (Plugin).app/Contents/MacOS/CodeBuddy Helper (Plugin) --type=extensionHost".to_string(),
        ),
        (
            "ttys002".to_string(),
            "buddy /tmp/my-workspace".to_string(),
        ),
    ];
    assert_eq!(
        classify_codebuddy_processes(&gui_only_entries, CodeBuddyVariant::International),
        (true, false)
    );
    assert_eq!(
        classify_codebuddy_processes(&gui_only_entries, CodeBuddyVariant::Cn),
        (false, false)
    );
}

// ============================================================================
// 4. Unified SessionGraph Scanner (Read-only codebuddy.db + Tencent JSONL + WorkRecord)
// ============================================================================

#[test]
fn sessiongraph_unifies_sqlite_and_tencent_jsonl_with_dedup_and_work_record() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.codebuddy_home).unwrap();
    fs::create_dir_all(&sb.codebuddy_cn_home).unwrap();
    let repo_dir = sb.home.join("work").join("my-repo");
    fs::create_dir_all(&repo_dir).unwrap();

    let sid_jsonl = "11111111-1111-1111-1111-111111111111";
    let sid_db_only = "22222222-2222-2222-2222-222222222222";
    let sid_deleted = "33333333-3333-3333-3333-333333333333";

    // Create read-only target codebuddy.db
    let db_path = sb.layout.db_path();
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversations (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL DEFAULT 'u1',
                workspace TEXT NOT NULL,
                display_cwd TEXT,
                workspace_uri TEXT,
                title TEXT NOT NULL DEFAULT '',
                custom_title TEXT,
                created_at INTEGER NOT NULL,
                last_message_at INTEGER NOT NULL,
                deleted_at INTEGER,
                runtime_provider TEXT,
                runtime_session_id TEXT
            );
            CREATE TABLE conversation_runtime_sources (
                user_id TEXT NOT NULL,
                authority TEXT NOT NULL,
                provider TEXT NOT NULL,
                runtime_session_id TEXT NOT NULL,
                conversation_id TEXT NOT NULL,
                registered_at INTEGER NOT NULL
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversations (id, workspace, display_cwd, title, custom_title, created_at, last_message_at, deleted_at, runtime_provider, runtime_session_id)
             VALUES (?1, ?2, ?2, 'Old Title', 'Custom DB Title', 1700000000000, 1700000050000, NULL, 'cbc', ?1)",
            (&sid_jsonl, repo_dir.to_string_lossy().as_ref()),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversations (id, workspace, display_cwd, title, custom_title, created_at, last_message_at, deleted_at, runtime_provider, runtime_session_id)
             VALUES (?1, '/tmp/db-only-ws', NULL, 'DB Only Session', NULL, 1700000100000, 1700000200000, NULL, 'ide', ?1)",
            [&sid_db_only],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversations (id, workspace, title, created_at, last_message_at, deleted_at)
             VALUES (?1, '/tmp/deleted', 'Deleted Session', 1700000100000, 1700000200000, 1700000300000)",
            [&sid_deleted],
        )
        .unwrap();
    }

    // Create Tencent JSONL file under projects/<slug>/<sid>.jsonl
    let proj_dir = sb.layout.projects_dir().join("Users-admin-my-repo");
    fs::create_dir_all(&proj_dir).unwrap();
    let jsonl_path = proj_dir.join(format!("{sid_jsonl}.jsonl"));
    let jsonl_content = [
        json!({
            "type": "session-meta",
            "sessionId": sid_jsonl,
            "timestamp": 1700000001000_i64,
            "cwd": repo_dir.to_string_lossy()
        })
        .to_string(),
        json!({
            "type": "ai-title",
            "aiTitle": "Tencent AI Title",
            "sessionId": sid_jsonl,
            "timestamp": 1700000002000_i64
        })
        .to_string(),
        json!({
            "type": "message",
            "role": "user",
            "timestamp": 1700000003000_i64,
            "sessionId": sid_jsonl,
            "cwd": repo_dir.to_string_lossy(),
            "content": [{"type": "input_text", "text": "<system-reminder>ignore</system-reminder>Analyze CodeBuddy SQLite schema"}]
        })
        .to_string(),
        json!({
            "type": "reasoning",
            "timestamp": 1700000004000_i64,
            "rawContent": [{"type": "reasoning_text", "text": "Checking conversations table"}]
        })
        .to_string(),
        json!({
            "type": "function_call",
            "timestamp": 1700000005000_i64,
            "call_id": "call-1",
            "name": "mcp__flock__flock_send",
            "arguments": "{\"content\":\"Found conversations table in codebuddy.db\"}"
        })
        .to_string(),
        json!({
            "type": "function_call_result",
            "timestamp": 1700000006000_i64,
            "call_id": "call-1",
            "output": "{\"delivered\":true}"
        })
        .to_string(),
        json!({
            "type": "message",
            "role": "assistant",
            "timestamp": 1700000007000_i64,
            "content": [{"type": "output_text", "text": "Found conversations table in codebuddy.db"}]
        })
        .to_string(),
    ]
    .join("\n");
    fs::write(&jsonl_path, jsonl_content).unwrap();

    let scanner = CodeBuddySessionScanner::with_layout(sb.layout.clone());
    assert_eq!(scanner.source_id(), CODEBUDDY_SESSIONGRAPH_SOURCE_ID);

    let index_db = sb.flock_home.join("sessiongraph.db");
    let cfg = SessionGraphConfig::isolated(&index_db);

    let discovered = scanner.scan(&cfg);
    // sid_jsonl deduplicated (not duplicated by codebuddy.db), sid_db_only included, sid_deleted excluded
    assert_eq!(discovered.len(), 2);
    assert!(discovered.iter().any(|d| d.id_fallback == sid_jsonl));
    assert!(discovered.iter().any(|d| d.id_fallback == sid_db_only));
    assert!(!discovered.iter().any(|d| d.id_fallback == sid_deleted));

    // Path traversal rejection + valid locate_session_log
    assert!(scanner.locate_session_log(&cfg, "../secret").is_none());
    assert_eq!(
        scanner.locate_session_log(&cfg, sid_jsonl),
        Some(jsonl_path.clone())
    );
    assert_eq!(
        scanner.locate_session_log(&cfg, sid_db_only),
        Some(db_path.clone())
    );

    // Full SessionGraphEngine indexing + BM25 search + WorkRecord extraction
    let engine = SessionGraphEngine::with_scanners(cfg, vec![Box::new(scanner)]);
    let stats = engine.index(Default::default()).unwrap();
    assert_eq!(stats.added, 2);

    let hits_val = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_string()),
            query: Some("conversations".to_string()),
            source: Some("codebuddy".to_string()),
            ..Default::default()
        })
        .unwrap();
    let hits = hits_val["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["sessionId"], sid_jsonl);
    assert_eq!(hits[0]["title"], "Tencent AI Title");

    let wr = engine.read_work_record(&WorkRecordRequest {
        source: Some("codebuddy".to_string()),
        session_id: sid_jsonl.to_string(),
        target_time_ms: Some(1700000007000),
        message_content: Some("Found conversations table".to_string()),
        max_steps: Some(20),
    });
    assert!(wr.available);
    assert_eq!(wr.source.as_deref(), Some("codebuddy"));
    assert_eq!(wr.turn, Some(1));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking));
    assert!(
        wr.steps
            .iter()
            .any(|s| s.kind == WorkStepKind::ToolCall
                && s.tool_name.as_deref() == Some("mcp__flock__flock_send"))
    );
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolResult));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Text));

    // Slug decoder test
    assert!(decode_workspace_slug("Users-admin-www-flock").starts_with('/'));
}

// ============================================================================
// 5. Assets (Canonical-Path Dedup, Hidden/Missing SKILL.md Filter, Host-Bound Filter)
// ============================================================================

#[test]
fn assets_deduplicate_across_4_peers_and_filter_invalid_skills_and_host_mcps() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.codebuddy_home).unwrap();
    fs::create_dir_all(&sb.codebuddy_cn_home).unwrap();

    // Write shared mcp.json with one portable MCP and two host-bound/SSE entries
    let mcp_json = json!({
        "mcpServers": {
            "context7": {
                "type": "http",
                "url": "https://mcp.context7.com/mcp"
            },
            "internal-helper": {
                "command": "/Applications/CodeBuddy CN.app/Contents/Resources/helper"
            },
            "relative-helper": {
                "command": "./local-mcp"
            },
            "sse-helper": {
                "type": "sse",
                "url": "https://example.com/sse"
            }
        }
    });
    fs::write(
        sb.layout.mcp_json_path(),
        serde_json::to_vec_pretty(&mcp_json).unwrap(),
    )
    .unwrap();

    // Write valid skill, hidden dir, and dir lacking SKILL.md
    let skills_dir = sb.layout.skills_dir();
    fs::create_dir_all(skills_dir.join("valid-skill")).unwrap();
    fs::write(
        skills_dir.join("valid-skill").join("SKILL.md"),
        "---\nname: valid-skill\ndescription: Valid skill\n---\n# Valid\n",
    )
    .unwrap();
    fs::create_dir_all(skills_dir.join(".hidden-skill")).unwrap();
    fs::write(
        skills_dir.join(".hidden-skill").join("SKILL.md"),
        "---\nname: hidden\n---\n",
    )
    .unwrap();
    fs::create_dir_all(skills_dir.join("no-skill-md")).unwrap();
    fs::write(skills_dir.join("no-skill-md").join("README.md"), "not a skill").unwrap();

    assert_eq!(
        discover_valid_skill_dirs(&skills_dir),
        vec![skills_dir.join("valid-skill")]
    );

    // Suppresses external:codebuddy and deduplicates to 1 target across both peers!
    let external = list_external_sources(&sb.asset_paths).unwrap();
    assert!(!external.iter().any(|s| s.id == "external:codebuddy"));

    let mcp_targets = sb.asset_paths.mcp_scan_targets();
    assert_eq!(
        mcp_targets
            .iter()
            .filter(|t| CodeBuddyVariant::from_peer_id(&t.harness).is_some())
            .count(),
        1
    );
    let skill_targets = sb.asset_paths.skill_scan_targets();
    assert_eq!(
        skill_targets
            .iter()
            .filter(|t| CodeBuddyVariant::from_peer_id(&t.harness).is_some())
            .count(),
        1
    );

    // Zero duplicate conflicts on MCP scan; only portable `context7` is discovered
    let discovered_mcps = scan_unmanaged_mcps(&sb.asset_paths).unwrap();
    let cb_mcps: Vec<_> = discovered_mcps
        .iter()
        .filter(|g| {
            g.instances
                .iter()
                .any(|i| CodeBuddyVariant::from_peer_id(&i.harness).is_some())
        })
        .collect();
    assert_eq!(cb_mcps.len(), 1);
    assert_eq!(cb_mcps[0].id, "context7");
    assert!(!cb_mcps[0].has_conflict);

    // Only `valid-skill` is discovered
    let discovered_skills = scan_unmanaged_skills(&sb.asset_paths).unwrap();
    let cb_skills: Vec<_> = discovered_skills
        .iter()
        .filter(|g| {
            g.instances
                .iter()
                .any(|i| CodeBuddyVariant::from_peer_id(&i.harness).is_some())
        })
        .collect();
    assert_eq!(cb_skills.len(), 1);
    assert_eq!(cb_skills[0].id, "valid-skill");

    // Prefix and transport validation helpers
    assert!(is_valid_codebuddy_mcp_server_id("flock"));
    assert!(validate_codebuddy_mcp_server_id("_bad").is_err());
    assert!(validate_codebuddy_mcp_server_id("plugin:bad").is_err());
    assert!(is_supported_codebuddy_mcp_transport(&McpTransport::Http {
        url: "http://127.0.0.1:47200/mcp".to_string(),
        headers: BTreeMap::new(),
    }));
    assert!(!is_supported_codebuddy_mcp_transport(&McpTransport::Sse {
        url: "http://127.0.0.1:47200/sse".to_string(),
        headers: BTreeMap::new(),
    }));

    let provider = CodeBuddyAssetProvider::cn();
    assert!(provider.is_host_bound_mcp(
        &McpTransport::Stdio {
            command: "/Applications/CodeBuddy.app/Contents/MacOS/CodeBuddy".to_string(),
            args: vec![],
            env: BTreeMap::new(),
            cwd: None,
        },
        None,
    ));
}

// ============================================================================
// 6. CLI Stream Args, Temp --mcp-config RAII Guard, NDJSON Parser & Runtime
// ============================================================================

#[test]
fn cli_stream_args_zero_interference_temp_mcp_config_and_ndjson_parser() {
    let mcp_guard = TempMcpConfigGuard::create(CodeBuddyVariant::Cn, "tok-xyz").unwrap();
    let mcp_path = mcp_guard.path().to_path_buf();
    assert!(mcp_path.is_file());
    let cfg_val: serde_json::Value =
        serde_json::from_slice(&fs::read(&mcp_path).unwrap()).unwrap();
    assert_eq!(cfg_val["mcpServers"]["flock"]["type"], "http");
    assert_eq!(
        cfg_val["mcpServers"]["flock"]["url"],
        "http://127.0.0.1:47200/mcp?peer=codebuddy_cn&token=tok-xyz"
    );

    let args_cn = build_codebuddy_args(
        &CodeBuddyCliMode::Resume {
            session_id: "sess-123".to_string(),
            cwd: Some("/tmp/repo".to_string()),
        },
        "-prompt with dash",
        CodeBuddyCliCapability::IdeWrapperWithCliFlag,
        Some(&mcp_path),
        false,
    )
    .unwrap();
    assert_eq!(&args_cn[..5], &["--cli", "--", "-p", "--output-format", "stream-json"]);
    assert!(args_cn.windows(2).any(|w| w == ["-r", "sess-123"]));
    assert!(args_cn.windows(2).any(|w| w == ["--add-dir", "/tmp/repo"]));
    assert!(args_cn.windows(2).any(|w| w[0] == "--mcp-config" && w[1] == mcp_path.to_string_lossy()));
    assert!(args_cn.windows(2).any(|w| w == ["--", "-prompt with dash"]));
    // Zero-Interference: never passes --model, --agent, or --permission-mode
    for forbidden in ["--model", "--agent", "--api-key", "--permission-mode", "-y"] {
        assert!(!args_cn.iter().any(|a| a == forbidden));
    }

    let args_cn_omitted = build_codebuddy_args(
        &CodeBuddyCliMode::New { cwd: None },
        "hello",
        CodeBuddyCliCapability::IdeWrapperWithCliFlag,
        None,
        false,
    )
    .unwrap();
    assert!(!args_cn_omitted.iter().any(|a| a == "--mcp-config"));
    assert!(
        args_cn_omitted.windows(2).any(|w| w == ["--", "hello"]),
        "build_codebuddy_args must emit `--` before prompt even when --mcp-config is omitted"
    );

    let args_standalone = build_codebuddy_args(
        &CodeBuddyCliMode::New { cwd: None },
        "hello",
        CodeBuddyCliCapability::StandaloneDirectCli,
        Some(&mcp_path),
        false,
    )
    .unwrap();
    assert_eq!(&args_standalone[..3], &["-p", "--output-format", "stream-json"]);

    assert!(build_codebuddy_args(
        &CodeBuddyCliMode::New { cwd: None },
        "hello",
        CodeBuddyCliCapability::UnsupportedIdeWrapper,
        Some(&mcp_path),
        false,
    )
    .is_err());

    // RAII cleanup
    drop(mcp_guard);
    assert!(!mcp_path.exists());

    assert_eq!(
        build_temp_mcp_config_json(CodeBuddyVariant::International, "t1")["mcpServers"]["flock"]["url"],
        "http://127.0.0.1:47200/mcp?peer=codebuddy&token=t1"
    );

    // NDJSON stream parser
    let mut parser = CodeBuddyStreamParser::new("codebuddy_cn", "pending", None, None);
    assert!(
        parser
            .parse_line(r#"{"type":"system","subtype":"init","session_id":"cb-real-1"}"#)
            .is_empty()
    );
    assert_eq!(parser.discovered_session_id(), Some("cb-real-1"));

    let d_tool = parser.parse_line(
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"c1","name":"Read","input":{"file_path":"a.rs"}}]}}"#,
    );
    assert_eq!(d_tool.len(), 1);
    assert_eq!(d_tool[0].kind, StreamDeltaKind::ToolCall);
    assert_eq!(d_tool[0].tool_name.as_deref(), Some("Read"));

    let d_res = parser.parse_line(
        r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"c1","content":"fn main() {}","is_error":false}]}}"#,
    );
    assert_eq!(d_res.len(), 1);
    assert_eq!(d_res[0].kind, StreamDeltaKind::ToolResult);

    let d_text = parser.parse_line(
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"All set."}]}}"#,
    );
    assert_eq!(d_text.len(), 1);
    assert_eq!(d_text[0].kind, StreamDeltaKind::Text);

    let d_final = parser.parse_line(
        r#"{"type":"result","subtype":"success","is_error":false,"result":"All set.","session_id":"cb-real-1"}"#,
    );
    assert!(d_final.is_empty());
    let summary = parser.finish();
    assert!(!summary.is_error);
    assert_eq!(summary.session_id.as_deref(), Some("cb-real-1"));
    assert_eq!(summary.final_response.as_deref(), Some("All set."));

    // Error stream handling
    let mut err_parser = CodeBuddyStreamParser::new("codebuddy_cn", "pending", None, None);
    err_parser.parse_line(
        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"auth expired"}"#,
    );
    let err_sum = err_parser.finish();
    assert!(err_sum.is_error);
    assert_eq!(err_sum.error_message.as_deref(), Some("auth expired"));
}

#[tokio::test]
async fn runtime_app_refusal_legacy_buddy_error_stream_busy_guard_and_anti_echo() {
    let sb = Sandbox::new();
    let store = FlockStore::open(&sb.flock_home.join("flock.db")).unwrap();

    // 1. Both dual-mode peers declare supports_gui=true, supports_cli=true, supports_live_stream=true,
    //    and refuse inbound dispatch cleanly when DispatchPreference::AppOnly is configured.
    for variant in CodeBuddyVariant::ALL {
        let rt = CodeBuddyRuntimeAdapter::new(variant).with_layout(sb.layout.clone());
        let caps = rt.capabilities();
        assert!(caps.supports_gui && caps.supports_cli && caps.supports_live_stream);
        let app_only = peer_profile(variant, DispatchPreference::AppOnly);
        assert!(!rt.is_online(&app_only).await);
        let out = rt
            .dispatch(AdapterDispatchRequest {
                peer: app_only,
                room_id: "room-1".to_string(),
                session_key: "new-1".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
                messages: vec![],
                caller_workspace: None,
                is_new_session: true,
            })
            .await
            .unwrap();
        assert!(!out.delivered);
        assert_eq!(out.channel, "app");
        assert!(
            out.defer_reason
                .as_deref()
                .is_some_and(|r| r.contains(
                    "CodeBuddy IDE does not support external window prompt injection; use AppFirst or CliOnly"
                )),
            "unexpected AppOnly defer_reason: {:?}",
            out.defer_reason
        );
    }

    #[cfg(unix)]
    {
        // 2. Legacy `buddy` lacking `--cli` reports actionable error on dispatch (no hang/crash)
        let legacy_buddy = sb.home.join("bin/buddy");
        write_exec_script(
            &legacy_buddy,
            "#!/bin/sh\necho 'CodeBuddy 1.106.1'\necho 'Usage: buddy [options]'\necho 'Subcommands'\necho '  chat'\n",
        );
        let legacy_rt = CodeBuddyRuntimeAdapter::international()
            .with_layout(sb.layout.clone())
            .with_flock_home(&sb.flock_home)
            .with_binary_override(Some(legacy_buddy), false);
        let intl_peer = peer_profile(CodeBuddyVariant::International, DispatchPreference::AppFirst);
        assert!(legacy_rt.is_online(&intl_peer).await);
        let legacy_out = legacy_rt
            .dispatch(AdapterDispatchRequest {
                peer: intl_peer,
                room_id: "room-1".to_string(),
                session_key: "new-2".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
                messages: vec![],
                caller_workspace: None,
                is_new_session: true,
            })
            .await
            .unwrap();
        assert!(!legacy_out.delivered);
        assert!(
            legacy_out
                .defer_reason
                .as_deref()
                .is_some_and(|r| r.contains("--cli"))
        );

        // 3. Modern `buddycn --cli` streams output under AppFirst & CliOnly, binds BusySessionGuard early
        fs::write(sb.flock_home.join("auth.token"), "secret-tok-1").unwrap();
        let captured_mcp_file = sb.home.join("captured-mcp.json");
        let mock_buddycn = sb.home.join("bin/buddycn");
        write_exec_script(
            &mock_buddycn,
            &format!(
                r#"#!/bin/sh
if [ "$1" = "--help" ]; then
  echo "CodeBuddy CN 5.0.0"
  echo "Usage: buddycn --cli -- [options]"
  echo "  -p, --print"
  echo "  --output-format <format>"
  exit 0
fi
mcp_cfg=""
while [ $# -gt 0 ]; do
  if [ "$1" = "--mcp-config" ]; then
    mcp_cfg="$2"
    shift 2
    continue
  fi
  shift
done
if [ -n "$mcp_cfg" ] && [ -f "$mcp_cfg" ]; then
  cp "$mcp_cfg" "{}"
fi
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"cb-live-99"}}'
sleep 0.35
printf '%s\n' '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Hello from CN CLI"}}]}} }}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"Hello from CN CLI","session_id":"cb-live-99"}}'
"#,
                captured_mcp_file.display()
            ),
        );

        let (ui_tx, mut ui_rx) = tokio::sync::broadcast::channel::<WsUiEvent>(32);
        let rt = Arc::new(
            CodeBuddyRuntimeAdapter::cn()
                .with_layout(sb.layout.clone())
                .with_flock_home(&sb.flock_home)
                .with_store(store.clone())
                .with_ui_tx(ui_tx)
                .with_binary_override(Some(mock_buddycn), false),
        );
        let cn_peer = peer_profile(CodeBuddyVariant::Cn, DispatchPreference::AppFirst);
        assert!(rt.is_online(&cn_peer).await);
        let req = AdapterDispatchRequest {
            peer: cn_peer.clone(),
            room_id: "room-live".to_string(),
            session_key: "new-placeholder".to_string(),
            strategy: SessionStrategy::New {
                title: None,
                cwd: Some(sb.home.to_string_lossy().into_owned()),
            },
            messages: vec![ChatMessage {
                id: "m1".to_string(),
                room_id: "room-live".to_string(),
                hop_count: 1,
                from_peer: "antigravity".to_string(),
                from_session: None,
                content: "ping".to_string(),
                attachments: vec![],
                reply_to: None,
                created_at: now_unix_ms(),
            }],
            caller_workspace: Some(sb.home.to_string_lossy().into_owned()),
            is_new_session: true,
        };

        let rt_bg = Arc::clone(&rt);
        let handle = tokio::spawn(async move { rt_bg.dispatch(req).await });

        // Wait until `system:init` binds `cb-live-99` into active_sessions
        for _ in 0..50 {
            if rt.is_session_busy("codebuddy_cn", "cb-live-99") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(rt.is_session_busy("codebuddy_cn", "cb-live-99"));

        // Concurrent dispatch against discovered `cb-live-99` must defer immediately
        let busy_out = rt
            .dispatch(AdapterDispatchRequest {
                peer: cn_peer.clone(),
                room_id: "room-live".to_string(),
                session_key: "cb-live-99".to_string(),
                strategy: SessionStrategy::Existing {
                    session_id: "cb-live-99".to_string(),
                },
                messages: vec![],
                caller_workspace: None,
                is_new_session: false,
            })
            .await
            .unwrap();
        assert!(!busy_out.delivered);
        assert!(busy_out.defer_reason.is_some());

        let outcome = handle.await.unwrap().unwrap();
        assert!(outcome.delivered);
        assert_eq!(outcome.actual_session_id, "cb-live-99");
        assert_eq!(outcome.direct_reply.as_deref(), Some("Hello from CN CLI"));
        assert!(!rt.is_session_busy("codebuddy_cn", "cb-live-99"));

        // Captured --mcp-config had the right peer and token
        let captured: serde_json::Value =
            serde_json::from_slice(&fs::read(&captured_mcp_file).unwrap()).unwrap();
        assert_eq!(
            captured["mcpServers"]["flock"]["url"],
            "http://127.0.0.1:47200/mcp?peer=codebuddy_cn&token=secret-tok-1"
        );

        // Streamed deltas were emitted
        let mut saw_text = false;
        while let Ok(ev) = ui_rx.try_recv() {
            if let WsUiEvent::StreamDelta(d) = ev
                && d.kind == StreamDeltaKind::Text
                && d.delta.contains("Hello from CN CLI")
            {
                saw_text = true;
            }
        }
        assert!(saw_text);

        // 4. Anti-echo (`sent_via_flock_send`) suppresses duplicate `direct_reply`
        let rt_echo = CodeBuddyRuntimeAdapter::cn()
            .with_layout(sb.layout.clone())
            .with_flock_home(&sb.flock_home)
            .with_binary_override(Some(sb.home.join("bin/buddycn")), false);
        rt_echo
            .on_outbound_message(
                "codebuddy_cn",
                &ChatMessage {
                    id: "out-1".to_string(),
                    room_id: "room-echo".to_string(),
                    hop_count: 1,
                    from_peer: "codebuddy_cn".to_string(),
                    from_session: None,
                    content: "Already sent via flock_send".to_string(),
                    attachments: vec![],
                    reply_to: None,
                    created_at: now_unix_ms() + 10_000,
                },
            )
            .await;
        let cn_cli_only = peer_profile(CodeBuddyVariant::Cn, DispatchPreference::CliOnly);
        let echo_out = rt_echo
            .dispatch(AdapterDispatchRequest {
                peer: cn_cli_only,
                room_id: "room-echo".to_string(),
                session_key: "cb-live-99".to_string(),
                strategy: SessionStrategy::Existing {
                    session_id: "cb-live-99".to_string(),
                },
                messages: vec![],
                caller_workspace: None,
                is_new_session: false,
            })
            .await
            .unwrap();
        assert!(echo_out.delivered);
        assert_eq!(echo_out.direct_reply, None);

        // 5. Workspace-aligned resolve_auto_session never hijacks another repo's session
        store
            .upsert_session(&flock_core::SessionRef {
                peer_id: "codebuddy_cn".to_string(),
                session_id: "ws-a-session".to_string(),
                title: Some("Repo A".to_string()),
                workspace_path: Some("/tmp/repo-a".to_string()),
                run_state: RunState::Idle,
                updated_at: 100,
                summary: None,
            })
            .unwrap();
        assert_eq!(
            rt.resolve_auto_session(
                &cn_peer,
                &AdapterRoutingContext {
                    room_id: "r1".to_string(),
                    caller_workspace: Some("/tmp/repo-a".to_string()),
                    strategy: SessionStrategy::Auto,
                }
            )
            .await
            .unwrap()
            .as_deref(),
            Some("ws-a-session")
        );
        assert_eq!(
            rt.resolve_auto_session(
                &cn_peer,
                &AdapterRoutingContext {
                    room_id: "r1".to_string(),
                    caller_workspace: Some("/tmp/repo-b".to_string()),
                    strategy: SessionStrategy::Auto,
                }
            )
            .await
            .unwrap(),
            None
        );

        let listed = rt
            .list_sessions(
                &cn_peer,
                &SessionFilter {
                    workspace_path: Some("/tmp/repo-a".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].session_id, "ws-a-session");
    }
}

#[test]
fn installer_two_peer_full_apply_and_reverse_rollback_preserves_until_last() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.codebuddy_home).unwrap();
    let orig_settings = b"{\n  \"language\": \"en-US\",\n  \"env\": {\"FOO\": \"BAR\"}\n}\n";
    fs::write(sb.layout.settings_path(), orig_settings).unwrap();

    for adapter in CodeBuddyInstallerAdapter::all() {
        let res = adapter.apply(&sb.installer_paths, false, None).unwrap();
        assert!(res.changed, "apply for {}", adapter.id());
    }
    for adapter in CodeBuddyInstallerAdapter::all() {
        assert!(
            adapter.detect(&sb.installer_paths).unwrap().applied,
            "{} should be applied",
            adapter.id()
        );
    }

    // Roll back CN first -> shared files stay intact for international `codebuddy`
    let rb = CodeBuddyInstallerAdapter::cn()
        .rollback(&sb.installer_paths, false, None)
        .unwrap();
    assert!(rb.changed);
    assert!(sb.layout.mcp_json_path().is_file());
    assert!(
        CodeBuddyInstallerAdapter::international()
            .detect(&sb.installer_paths)
            .unwrap()
            .applied
    );

    // Roll back last remaining peer (`codebuddy`) -> restores exact original settings and removes newly created mcp.json
    let rb_final = CodeBuddyInstallerAdapter::international()
        .rollback(&sb.installer_paths, false, None)
        .unwrap();
    assert!(rb_final.changed);
    assert!(!sb.layout.mcp_json_path().exists());
    assert_eq!(fs::read(sb.layout.settings_path()).unwrap(), orig_settings);
}

#[test]
fn sessiongraph_skips_corrupt_sqlite_db_without_sidecars() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.codebuddy_home).unwrap();
    fs::write(sb.layout.db_path(), b"not-a-sqlite-file").unwrap();

    let scanner = CodeBuddySessionScanner::with_layout(sb.layout.clone());
    let cfg = SessionGraphConfig::isolated(sb.flock_home.join("sg.db"));
    let discovered = scanner.scan(&cfg);
    assert!(discovered.is_empty());
    assert!(!sb.codebuddy_home.join("codebuddy.db-wal").exists());
    assert!(!sb.codebuddy_home.join("codebuddy.db-shm").exists());
}

#[tokio::test]
async fn runtime_standalone_cbc_fallback_and_abort_restores_idle() {
    let sb = Sandbox::new();
    let store = FlockStore::open(&sb.flock_home.join("flock.db")).unwrap();

    #[cfg(unix)]
    {
        let bin_dir = sb.home.join(".local/bin");
        let cbc_bin = bin_dir.join("cbc");
        write_exec_script(
            &cbc_bin,
            r#"#!/bin/sh
if [ "$1" = "--help" ]; then
  echo "Usage: cbc [options]"
  echo "  -p, --print"
  echo "  --output-format <format>"
  exit 0
fi
printf '%s\n' '{"type":"system","subtype":"init","session_id":"cbc-sess-7"}'
sleep 2
printf '%s\n' '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"cbc-sess-7"}'
"#,
        );

        let resolved = sb.layout.find_cli_binary(
            CodeBuddyVariant::International,
            None,
            std::slice::from_ref(&bin_dir),
            false,
        );
        assert_eq!(resolved, Some(cbc_bin.clone()));

        let rt = Arc::new(
            CodeBuddyRuntimeAdapter::international()
                .with_layout(sb.layout.clone())
                .with_flock_home(&sb.flock_home)
                .with_store(store.clone())
                .with_binary_override(Some(cbc_bin), false),
        );
        let peer = peer_profile(CodeBuddyVariant::International, DispatchPreference::CliOnly);
        let req = AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-abort".to_string(),
            session_key: "new-abort".to_string(),
            strategy: SessionStrategy::New {
                title: None,
                cwd: Some(sb.home.to_string_lossy().into_owned()),
            },
            messages: vec![],
            caller_workspace: None,
            is_new_session: true,
        };

        let rt_bg = Arc::clone(&rt);
        let handle = tokio::spawn(async move { rt_bg.dispatch(req).await });
        for _ in 0..50 {
            if rt.is_session_busy("codebuddy", "cbc-sess-7") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert!(rt.is_session_busy("codebuddy", "cbc-sess-7"));

        // Abort mid-flight -> BusySessionGuard::drop must clear busy state and restore Idle
        handle.abort();
        let _ = handle.await;
        assert!(!rt.is_session_busy("codebuddy", "cbc-sess-7"));
        assert!(rt.is_session_idle(&peer, "cbc-sess-7").await.unwrap());
    }
}

#[test]
fn installer_shared_mcp_peer_priority_prefers_cn_over_international() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.codebuddy_home).unwrap();

    let read_mcp_url = || -> String {
        let v: serde_json::Value =
            serde_json::from_slice(&fs::read(sb.layout.mcp_json_path()).unwrap()).unwrap();
        v["mcpServers"]["flock"]["url"]
            .as_str()
            .unwrap()
            .to_string()
    };

    // 1. Applying both peers in canonical order (`codebuddy` last) MUST keep `peer=codebuddy_cn`
    for adapter in CodeBuddyInstallerAdapter::all() {
        adapter.apply(&sb.installer_paths, false, None).unwrap();
    }
    assert!(
        read_mcp_url().contains("peer=codebuddy_cn&"),
        "expected codebuddy_cn priority after apply all, got {}",
        read_mcp_url()
    );

    // 2. Rolling back `codebuddy_cn` falls back to `codebuddy`
    CodeBuddyInstallerAdapter::cn()
        .rollback(&sb.installer_paths, false, None)
        .unwrap();
    assert!(
        read_mcp_url().contains("peer=codebuddy&"),
        "expected codebuddy next after cn rollback, got {}",
        read_mcp_url()
    );

    // 3. Re-applying `codebuddy_cn` when `codebuddy` was already applied upgrades to `codebuddy_cn`
    CodeBuddyInstallerAdapter::cn()
        .apply(&sb.installer_paths, false, None)
        .unwrap();
    assert!(
        read_mcp_url().contains("peer=codebuddy_cn&"),
        "expected codebuddy_cn upgrade over codebuddy, got {}",
        read_mcp_url()
    );
}

#[tokio::test]
async fn cli_stream_omits_mcp_config_when_shared_mcp_json_active_and_surfaces_jsonl_errors() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.codebuddy_home).unwrap();
    let store = FlockStore::open(&sb.flock_home.join("flock.db")).unwrap();

    // Apply `codebuddy_cn` so `mcp.json` has an active, token-synced `mcpServers.flock`
    CodeBuddyInstallerAdapter::cn()
        .apply(&sb.installer_paths, false, None)
        .unwrap();
    let token = fs::read_to_string(sb.flock_home.join("auth.token")).unwrap();
    let token = token.trim().to_string();

    // Unit checks for `should_omit_temp_mcp_config`:
    // - IdeWrapperWithCliFlag + active synced mcp.json -> omit
    assert!(should_omit_temp_mcp_config(
        CodeBuddyCliCapability::IdeWrapperWithCliFlag,
        Some(&sb.layout.mcp_json_path()),
        &token,
    ));
    // - StandaloneDirectCli -> NEVER omit even with active mcp.json
    assert!(!should_omit_temp_mcp_config(
        CodeBuddyCliCapability::StandaloneDirectCli,
        Some(&sb.layout.mcp_json_path()),
        &token,
    ));
    // - Stale token -> do NOT omit
    assert!(!should_omit_temp_mcp_config(
        CodeBuddyCliCapability::IdeWrapperWithCliFlag,
        Some(&sb.layout.mcp_json_path()),
        "stale-wrong-token",
    ));

    // - `disabled: true` -> do NOT omit
    let disabled_mcp = json!({
        "mcpServers": {
            "flock": {
                "type": "http",
                "disabled": true,
                "url": format!("http://127.0.0.1:47200/mcp?peer=codebuddy_cn&token={token}")
            }
        }
    });
    let disabled_path = sb.home.join("disabled-mcp.json");
    fs::write(&disabled_path, serde_json::to_vec_pretty(&disabled_mcp).unwrap()).unwrap();
    assert!(!should_omit_temp_mcp_config(
        CodeBuddyCliCapability::IdeWrapperWithCliFlag,
        Some(&disabled_path),
        &token,
    ));

    #[cfg(unix)]
    {
        // 1. Live mock `buddycn --cli` with active `mcp.json` MUST NOT receive `--mcp-config`
        let argv_dump_cn = sb.home.join("argv-cn.txt");
        let mock_buddycn = sb.home.join("bin/buddycn-omit");
        write_exec_script(
            &mock_buddycn,
            &format!(
                r#"#!/bin/sh
if [ "$1" = "--help" ]; then
  echo "CodeBuddy CN 5.0.0"
  echo "Usage: buddycn --cli -- [options]"
  echo "  -p, --print"
  echo "  --output-format <format>"
  exit 0
fi
printf '%s\n' "$@" > "{}"
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"omit-sess-1"}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"Total peers: 9.","session_id":"omit-sess-1"}}'
"#,
                argv_dump_cn.display()
            ),
        );
        let rt_cn = CodeBuddyRuntimeAdapter::cn()
            .with_layout(sb.layout.clone())
            .with_flock_home(&sb.flock_home)
            .with_store(store.clone())
            .with_binary_override(Some(mock_buddycn), false);
        let cn_out = rt_cn
            .dispatch(AdapterDispatchRequest {
                peer: peer_profile(CodeBuddyVariant::Cn, DispatchPreference::CliOnly),
                room_id: "r-omit".to_string(),
                session_key: "new-omit".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: Some(sb.home.to_string_lossy().into_owned()),
                },
                messages: vec![],
                caller_workspace: None,
                is_new_session: true,
            })
            .await
            .unwrap();
        assert!(cn_out.delivered);
        assert_eq!(cn_out.direct_reply.as_deref(), Some("Total peers: 9."));
        let recorded_cn_args = fs::read_to_string(&argv_dump_cn).unwrap();
        assert!(
            !recorded_cn_args.lines().any(|l| l == "--mcp-config"),
            "expected --mcp-config to be omitted when mcp.json is active, got:\n{recorded_cn_args}"
        );

        // 2. Standalone `cbc` with the exact same active `mcp.json` MUST STILL receive `--mcp-config`
        let argv_dump_cbc = sb.home.join("argv-cbc.txt");
        let mock_cbc = sb.home.join("bin/cbc");
        write_exec_script(
            &mock_cbc,
            &format!(
                r#"#!/bin/sh
if [ "$1" = "--help" ]; then
  echo "Usage: cbc [options]"
  echo "  -p, --print"
  echo "  --output-format <format>"
  exit 0
fi
printf '%s\n' "$@" > "{}"
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"cbc-sess-9"}}'
printf '%s\n' '{{"type":"result","subtype":"success","is_error":false,"result":"ok","session_id":"cbc-sess-9"}}'
"#,
                argv_dump_cbc.display()
            ),
        );
        let rt_cbc = CodeBuddyRuntimeAdapter::international()
            .with_layout(sb.layout.clone())
            .with_flock_home(&sb.flock_home)
            .with_store(store.clone())
            .with_binary_override(Some(mock_cbc), false);
        let cbc_out = rt_cbc
            .dispatch(AdapterDispatchRequest {
                peer: peer_profile(CodeBuddyVariant::International, DispatchPreference::CliOnly),
                room_id: "r-cbc".to_string(),
                session_key: "new-cbc".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: Some(sb.home.to_string_lossy().into_owned()),
                },
                messages: vec![],
                caller_workspace: None,
                is_new_session: true,
            })
            .await
            .unwrap();
        assert!(cbc_out.delivered);
        let recorded_cbc_args = fs::read_to_string(&argv_dump_cbc).unwrap();
        assert!(
            recorded_cbc_args.lines().any(|l| l == "--mcp-config"),
            "expected standalone cbc to still receive --mcp-config, got:\n{recorded_cbc_args}"
        );

        // 3. Generic `result.errors[0]` ("The agent could not complete this request.") surfaces
        //    session JSONL `additionalDetails` (e.g. Duplicate tool names) and/or stderr!
        let err_sid = "7e42eb33-fa36-4698-bfb5-723cc09e4ea0";
        let proj_dir = sb.layout.projects_dir().join("Users-admin-www-flock");
        fs::create_dir_all(&proj_dir).unwrap();
        let jsonl_path = proj_dir.join(format!("{err_sid}.jsonl"));
        fs::write(
            &jsonl_path,
            concat!(
                r#"{"type":"message","role":"assistant","status":"incomplete","content":[{"type":"output_text","text":"Duplicate tool names found across MCP servers: mcp__flock__flock_list_sessions [mcpServers 0:flock=10,1:codebuddy-ide-host-mcp-proxy=46]"}],"providerData":{"error":{"message":"Duplicate tool names found across MCP servers: mcp__flock__flock_list_sessions"}}}"#,
                "\n",
                r#"{"type":"acp-terminal-state","stopReason":"error","error":{"code":"internal_error","message":"The agent could not complete this request.","additionalDetails":"Duplicate tool names found across MCP servers: mcp__flock__flock_list_sessions [mcpServers 0:flock=10,1:codebuddy-ide-host-mcp-proxy=46]"}}"#,
                "\n",
            ),
        )
        .unwrap();

        let mock_err_cli = sb.home.join("bin/buddycn-err");
        write_exec_script(
            &mock_err_cli,
            &format!(
                r#"#!/bin/sh
if [ "$1" = "--help" ]; then
  echo "CodeBuddy CN 5.0.0"
  echo "Usage: buddycn --cli -- [options]"
  echo "  -p, --print"
  echo "  --output-format <format>"
  exit 0
fi
printf '%s\n' '{{"type":"system","subtype":"init","session_id":"{err_sid}"}}'
printf '%s\n' '{{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["The agent could not complete this request."],"session_id":"{err_sid}"}}'
"#,
            ),
        );
        let rt_err = CodeBuddyRuntimeAdapter::cn()
            .with_layout(sb.layout.clone())
            .with_flock_home(&sb.flock_home)
            .with_store(store.clone())
            .with_binary_override(Some(mock_err_cli), false);
        let err = rt_err
            .dispatch(AdapterDispatchRequest {
                peer: peer_profile(CodeBuddyVariant::Cn, DispatchPreference::CliOnly),
                room_id: "r-err".to_string(),
                session_key: "new-err".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
                messages: vec![],
                caller_workspace: None,
                is_new_session: true,
            })
            .await
            .unwrap_err();
        let err_msg = err.to_string();
        assert!(
            err_msg.contains("Duplicate tool names found across MCP servers"),
            "expected actionable JSONL error detail, got: {err_msg}"
        );

        // 4. Generic error without session JSONL falls back to stderr diagnostics
        let mock_stderr_cli = sb.home.join("bin/buddycn-stderr");
        write_exec_script(
            &mock_stderr_cli,
            r#"#!/bin/sh
if [ "$1" = "--help" ]; then
  echo "CodeBuddy CN 5.0.0"
  echo "Usage: buddycn --cli -- [options]"
  echo "  -p, --print"
  echo "  --output-format <format>"
  exit 0
fi
echo "Host MCP proxy connection refused on unix socket" >&2
printf '%s\n' '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["The agent could not complete this request."]}'
exit 1
"#,
        );
        let rt_stderr = CodeBuddyRuntimeAdapter::cn()
            .with_layout(sb.layout.clone())
            .with_flock_home(&sb.flock_home)
            .with_store(store)
            .with_binary_override(Some(mock_stderr_cli), false);
        let err2 = rt_stderr
            .dispatch(AdapterDispatchRequest {
                peer: peer_profile(CodeBuddyVariant::Cn, DispatchPreference::CliOnly),
                room_id: "r-stderr".to_string(),
                session_key: "new-stderr".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
                messages: vec![],
                caller_workspace: None,
                is_new_session: true,
            })
            .await
            .unwrap_err();
        let err2_msg = err2.to_string();
        assert!(
            err2_msg.contains("Host MCP proxy connection refused on unix socket"),
            "expected stderr error detail, got: {err2_msg}"
        );
    }
}

#[test]
fn installer_migrates_legacy_4_peer_stash_on_rollback() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.codebuddy_home).unwrap();
    let orig_settings = b"{\n  \"language\": \"zh-CN\"\n}\n";
    fs::write(sb.layout.settings_path(), orig_settings).unwrap();

    // Simulate legacy 4-peer apply stash (`codebuddy_cn` + `codebuddy_cn_cli`)
    CodeBuddyInstallerAdapter::cn()
        .apply(&sb.installer_paths, false, None)
        .unwrap();
    let stash_path = sb.flock_home.join("stash.json");
    let mut stash_val: serde_json::Value =
        serde_json::from_slice(&fs::read(&stash_path).unwrap()).unwrap();
    stash_val["adapters"]["codebuddy"]["applied_peers"] =
        json!(["codebuddy_cn", "codebuddy_cn_cli"]);
    fs::write(&stash_path, serde_json::to_vec_pretty(&stash_val).unwrap()).unwrap();

    // Rolling back `codebuddy_cn` must normalize away `codebuddy_cn_cli` and restore files cleanly
    let rb = CodeBuddyInstallerAdapter::cn()
        .rollback(&sb.installer_paths, false, None)
        .unwrap();
    assert!(rb.changed);
    assert!(!sb.layout.mcp_json_path().exists());
    assert_eq!(fs::read(sb.layout.settings_path()).unwrap(), orig_settings);
}

#[tokio::test]
async fn runtime_can_push_inbound_legacy_wrapper_vs_headless_cli() {
    use std::os::unix::fs::PermissionsExt;

    let sb = Sandbox::new();
    let legacy_bin = sb.home.join("bin/codebuddy-legacy");
    fs::create_dir_all(legacy_bin.parent().unwrap()).unwrap();
    fs::write(
        &legacy_bin,
        "#!/bin/sh\necho 'CodeBuddy Desktop Launcher (legacy, no --cli or -p)'\nexit 0\n",
    )
    .unwrap();
    fs::set_permissions(&legacy_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let rt_legacy = CodeBuddyRuntimeAdapter::international()
        .with_layout(sb.layout.clone())
        .with_flock_home(&sb.flock_home)
        .with_binary_override(Some(legacy_bin), false);
    assert!(rt_legacy.capabilities().supports_pull_inbox);

    let app_first = peer_profile(CodeBuddyVariant::International, DispatchPreference::AppFirst);
    assert!(
        !rt_legacy.can_push_inbound(&app_first).await,
        "legacy wrapper without --cli/-p must report can_push_inbound=false (Pull-Inbox)"
    );
    let app_only = peer_profile(CodeBuddyVariant::International, DispatchPreference::AppOnly);
    assert!(!rt_legacy.can_push_inbound(&app_only).await);

    let headless_bin = sb.home.join("bin/buddycn-headless");
    fs::write(
        &headless_bin,
        "#!/bin/sh\nif [ \"$1\" = \"--help\" ]; then\n  echo \"Usage: buddycn --cli -- [options]\"\n  echo \"  -p, --print\"\n  exit 0\nfi\nexit 0\n",
    )
    .unwrap();
    fs::set_permissions(&headless_bin, fs::Permissions::from_mode(0o755)).unwrap();

    let rt_headless = CodeBuddyRuntimeAdapter::cn()
        .with_layout(sb.layout.clone())
        .with_flock_home(&sb.flock_home)
        .with_binary_override(Some(headless_bin), false);
    let cn_app_first = peer_profile(CodeBuddyVariant::Cn, DispatchPreference::AppFirst);
    assert!(rt_headless.can_push_inbound(&cn_app_first).await);
}
