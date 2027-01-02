use flock_adapter_claude::{
    CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES, CLAUDE_HARNESS_ID, CLAUDE_PEER_ID, ClaudeAssetProvider,
    ClaudeCliMode, ClaudeInstallerAdapter, ClaudeLayout, ClaudeRuntimeAdapter,
    ClaudeSessionScanner, ClaudeStreamParser, build_claude_args, classify_claude_processes,
    claude_headless_allowed_tools, collect_msix_package_sub_dirs,
    collect_vscode_claude_extension_bin_dirs, expand_tilde_with_home, find_binary_in_dirs,
    is_windows_batch_file, msix_package_version_key, parse_reg_query_msix_packages,
    parse_wsl_list_output, resolve_home_dir_from_env, should_probe_wsl, unwrap_windows_cmd_shim,
    validate_session_id,
};
use flock_assets::{
    AdoptMcpRequest, AdoptSkillRequest, AssetPaths, RollbackMcpRequest, RollbackSkillRequest,
    adopt_mcp, adopt_skill, rollback_mcp, rollback_skill, scan_unmanaged_mcps,
    scan_unmanaged_skills,
};
use flock_core::{
    AdapterDispatchRequest, AdapterRoutingContext, ChatMessage, DispatchPreference, HarnessKind,
    HarnessRuntimeAdapter, HarnessTarget, PeerEndpoint, PeerPermissions, PeerProfile, RunState,
    SessionFilter, SessionRef, SessionStrategy, StreamDeltaKind, WsUiEvent, now_unix_ms,
};
use flock_installer::{HarnessInstallerAdapter, InstallerPaths};
use flock_sessiongraph::{
    SessionGraphConfig, SessionGraphEngine, SessionGraphQuery, WorkRecordRequest, WorkStepKind,
};
use flock_store::FlockStore;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

struct Sandbox {
    _tmp: TempDir,
    home: PathBuf,
    flock_home: PathBuf,
    claude_home: PathBuf,
    installer_paths: InstallerPaths,
    asset_paths: AssetPaths,
    layout: ClaudeLayout,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let flock_home = tmp.path().join("flock");
        let dsh_home = home.join(".dsh");
        let gemini_home = home.join(".gemini");
        let repo_root = tmp.path().join("repo");
        let claude_home = home.join(".claude");

        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&flock_home).unwrap();

        let installer_paths = InstallerPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            dsh_home,
            gemini_home,
            repo_root,
        );
        let layout = ClaudeLayout::from_installer_paths(&installer_paths);
        let mut asset_paths = AssetPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            installer_paths.dsh_home.clone(),
            installer_paths.gemini_home.clone(),
            installer_paths.repo_root.clone().unwrap(),
        );
        asset_paths.register_provider(Arc::new(ClaudeAssetProvider::with_layout(layout.clone())));

        Self {
            _tmp: tmp,
            home,
            flock_home,
            claude_home,
            installer_paths,
            asset_paths,
            layout,
        }
    }
}

fn claude_peer(pref: DispatchPreference) -> PeerProfile {
    PeerProfile {
        id: CLAUDE_PEER_ID.to_string(),
        display_name: "Claude".to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::Claude,
        capabilities: vec![
            "coding".to_string(),
            "terminal".to_string(),
            "workspace".to_string(),
            "sessions".to_string(),
        ],
        description: "Claude (Claude.app + Claude Code CLI)".to_string(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions {
            dispatch_preference: pref,
            ..PeerPermissions::default()
        },
    }
}

fn make_executable_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    fs::write(&path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

// ============================================================================
// 1. Layout, Path Resolution, Binary/Shim/VSCode/WSL & Zero-Interference Guards
// ============================================================================

#[test]
fn layout_resolves_cross_platform_homes_tildes_and_sandbox_isolation() {
    assert_eq!(
        resolve_home_dir_from_env(
            true,
            Some(OsString::from("/unix/home")),
            Some(OsString::from(r"C:\Users\alice")),
            Some(OsString::from("D:")),
            Some(OsString::from(r"\Users\fallback")),
        ),
        PathBuf::from(r"C:\Users\alice")
    );
    assert_eq!(
        resolve_home_dir_from_env(
            true,
            None,
            None,
            Some(OsString::from("D:")),
            Some(OsString::from(r"\Users\bob")),
        ),
        PathBuf::from(r"D:\Users\bob")
    );
    assert_eq!(
        resolve_home_dir_from_env(
            false,
            Some(OsString::from("/home/dev")),
            Some(OsString::from(r"C:\Users\dev")),
            None,
            None,
        ),
        PathBuf::from("/home/dev")
    );

    let base = Path::new("/tmp/test-home");
    assert_eq!(expand_tilde_with_home("~", base), base);
    assert_eq!(
        expand_tilde_with_home("~/.claude", base),
        base.join(".claude")
    );
    assert_eq!(
        expand_tilde_with_home(r"~\.claude\projects", base),
        base.join(".claude").join("projects")
    );

    let sb = Sandbox::new();
    assert_eq!(sb.layout.claude_home, sb.claude_home);
    assert_eq!(sb.layout.claude_json_path(), sb.home.join(".claude.json"));
    assert_eq!(
        sb.layout.settings_path(),
        sb.claude_home.join("settings.json")
    );
    assert_eq!(sb.layout.projects_dir(), sb.claude_home.join("projects"));
    assert_eq!(sb.layout.skills_dir(), sb.claude_home.join("skills"));
    assert!(
        sb.layout
            .desktop_config_path()
            .starts_with(&sb.home)
    );
    assert_eq!(
        sb.layout.desktop_config_path().file_name().and_then(|n| n.to_str()),
        Some("claude_desktop_config.json")
    );

    let custom_layout = ClaudeLayout::from_roots(&sb.home, sb.home.join("custom-claude"));
    assert_eq!(
        custom_layout.claude_json_path(),
        sb.home.join("custom-claude").join(".claude.json")
    );
}

#[test]
fn layout_validates_session_ids_and_protects_sensitive_paths() {
    assert!(validate_session_id("a1b2c3d4-5678-90ab-cdef-1234567890ab"));
    assert!(!validate_session_id(""));
    assert!(!validate_session_id(".."));
    assert!(!validate_session_id("a/b"));
    assert!(!validate_session_id(r"a\b"));
    assert!(!validate_session_id("a..b"));

    let sb = Sandbox::new();
    // Sensitive Claude Code & Claude Desktop paths must be rejected
    assert!(sb.layout.is_forbidden_path(&sb.claude_home.join("security")));
    assert!(
        sb.layout
            .is_forbidden_path(&sb.claude_home.join("security").join("session.key"))
    );
    assert!(
        sb.layout
            .is_forbidden_path(&sb.claude_home.join(".credentials.json"))
    );
    let desktop_dir = sb.layout.desktop_data_dir().unwrap();
    assert!(sb.layout.is_forbidden_path(&desktop_dir.join("Cookies")));
    assert!(
        sb.layout
            .is_forbidden_path(&desktop_dir.join("Local Storage").join("leveldb"))
    );
    assert!(
        sb.layout
            .is_forbidden_path(&desktop_dir.join("Session Storage"))
    );
    assert!(
        sb.layout
            .is_forbidden_path(&PathBuf::from("/Applications/Claude.app/Contents/MacOS/Claude"))
    );

    // Explicitly managed config files are allowed
    assert!(!sb.layout.is_forbidden_path(sb.layout.claude_json_path()));
    assert!(!sb.layout.is_forbidden_path(&sb.layout.settings_path()));
    assert!(!sb.layout.is_forbidden_path(sb.layout.desktop_config_path()));
}

#[test]
fn layout_discovers_binaries_unwraps_cmd_shims_vscode_native_and_wsl() {
    let tmp = TempDir::new().unwrap();
    let npm_dir = tmp.path().join("npm");
    let pkg_dir = npm_dir
        .join("node_modules")
        .join("@anthropic-ai")
        .join("claude-code");
    let node_dir = tmp.path().join("nodejs");
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::create_dir_all(&node_dir).unwrap();

    // Extensionless POSIX shim skipped in Windows mode
    fs::write(npm_dir.join("claude"), "#!/bin/sh\n").unwrap();
    assert_eq!(
        find_binary_in_dirs("claude", std::slice::from_ref(&npm_dir), true),
        None
    );

    let cli_js = pkg_dir.join("cli.js");
    fs::write(&cli_js, "console.log('claude');\n").unwrap();
    let node_exe = node_dir.join("node.exe");
    fs::write(&node_exe, "MZ").unwrap();
    let cmd_shim = npm_dir.join("claude.cmd");
    fs::write(
        &cmd_shim,
        "@ECHO off\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  \"%dp0%\\node.exe\" \"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\cli.js\" %*\r\n) ELSE (\r\n  node \"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\cli.js\" %*\r\n)\r\n",
    )
    .unwrap();

    let found_win = find_binary_in_dirs("claude", std::slice::from_ref(&npm_dir), true).unwrap();
    assert_eq!(found_win, cmd_shim);
    assert!(is_windows_batch_file(&found_win));
    let (prog, prefix) = unwrap_windows_cmd_shim(&found_win, &[node_dir], true).unwrap();
    assert_eq!(prog, node_exe);
    assert_eq!(prefix, vec![cli_js.to_string_lossy().into_owned()]);

    // Native `.exe` shim unwrap (e.g. Claude Code 2.x)
    let native_dir = tmp.path().join("native");
    let native_bin = native_dir.join("bin");
    fs::create_dir_all(&native_bin).unwrap();
    let target_exe = native_bin.join("claude-native.exe");
    fs::write(&target_exe, "MZ").unwrap();
    let native_cmd = native_dir.join("claude.cmd");
    fs::write(&native_cmd, "@echo off\r\n\"%dp0%\\bin\\claude-native.exe\" %*\r\n").unwrap();
    let (exe_prog, exe_prefix) = unwrap_windows_cmd_shim(&native_cmd, &[], true).unwrap();
    assert_eq!(exe_prog, target_exe);
    assert!(exe_prefix.is_empty());

    // VS Code Claude Code extension native-binary discovery sorted newest-first
    let sb = Sandbox::new();
    let v1 = sb
        .home
        .join(".vscode")
        .join("extensions")
        .join("anthropic.claude-code-2.0.10-darwin-arm64")
        .join("resources")
        .join("native-binary");
    let v2 = sb
        .home
        .join(".vscode")
        .join("extensions")
        .join("anthropic.claude-code-2.1.5-darwin-arm64")
        .join("resources")
        .join("native-binary");
    fs::create_dir_all(&v1).unwrap();
    fs::create_dir_all(&v2).unwrap();
    let vscode_dirs = collect_vscode_claude_extension_bin_dirs(&sb.home);
    assert_eq!(vscode_dirs, vec![v2.clone(), v1]);
    #[cfg(unix)]
    let claude_in_vscode = make_executable_script(&v2, "claude", "#!/bin/sh\n");
    #[cfg(windows)]
    let claude_in_vscode = make_claude_cmd(&v2, "exit /b 0");
    assert_eq!(
        sb.layout
            .find_claude_binary(None, &[v2], false),
        Some(claude_in_vscode)
    );

    #[cfg(target_os = "macos")]
    {
        let bundles = sb.layout.app_bundle_candidates();
        assert_eq!(bundles[0], PathBuf::from("/Applications/Claude.app"));
        assert_eq!(
            bundles[1],
            sb.home.join("Applications").join("Claude.app")
        );
    }

    // MSIX sorting & reg query parsing
    let m1 = tmp.path().join("Claude_1.0.100.0_x64__abc");
    let m2 = tmp.path().join("Claude_1.2.500.0_x64__abc");
    fs::create_dir_all(m1.join("app")).unwrap();
    fs::create_dir_all(m2.join("app")).unwrap();
    assert_eq!(
        msix_package_version_key("Claude_1.2.500.0_x64__abc", "Claude_"),
        vec![1, 2, 500, 0]
    );
    let sorted = collect_msix_package_sub_dirs(
        &[
            ("Claude_1.0.100.0_x64__abc".to_string(), m1.clone()),
            ("Claude_1.2.500.0_x64__abc".to_string(), m2.clone()),
        ],
        "Claude_",
        &["app"],
    );
    assert_eq!(sorted, vec![m2.join("app"), m1.join("app")]);
    let reg_out = r"
HKEY_CURRENT_USER\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages\Claude_1.2.500.0_x64__abc
    PackageRootFolder    REG_SZ    C:\Program Files\WindowsApps\Claude_1.2.500.0_x64__abc
";
    let parsed_reg = parse_reg_query_msix_packages(reg_out, "Claude_");
    assert_eq!(parsed_reg.len(), 1);
    assert_eq!(parsed_reg[0].0, "Claude_1.2.500.0_x64__abc");

    // WSL UTF-16LE BOM + UTF-8 parsing + TempDir hermetic guard
    let mut utf16_bom = vec![0xFFu8, 0xFE];
    for unit in "Ubuntu-24.04\r\nDebian\r\n".encode_utf16() {
        utf16_bom.extend_from_slice(&unit.to_le_bytes());
    }
    assert_eq!(
        parse_wsl_list_output(&utf16_bom),
        vec!["Ubuntu-24.04", "Debian"]
    );
    assert_eq!(parse_wsl_list_output(b"Ubuntu\n"), vec!["Ubuntu"]);
    assert!(!should_probe_wsl(tmp.path()));
}

// ============================================================================
// 2. Installer Adapter: 3-File Zero-Interference, Drift Detection & Lossless Rollback
// ============================================================================

#[test]
fn large_minified_json_previews_keep_managed_changes_and_round_trip_the_entire_file() {
    let sb = Sandbox::new();
    let adapter = ClaudeInstallerAdapter::new();
    let path = sb.layout.claude_json_path();
    let original = serde_json::to_vec(&serde_json::json!({
        "history": vec!["private-history-数据"; 50_000],
        "mcpServers": {"other": {"command": "private-command"}}
    }))
    .unwrap();
    assert!(original.len() > 1_000_000);
    fs::write(path, &original).unwrap();
    let check = |preview: &str, sign: char| {
        assert!(preview.contains("--- a/.claude.json"));
        assert!(preview.contains(&format!("{sign}mcpServers.flock")));
        assert!(preview.contains(&format!("{sign}permissions.allow: mcp__flock__flock_send")));
        assert!(preview.contains("preview truncated"));
        assert!(preview.len() < 8192);
        assert!(!preview.contains("private-"));
        assert!(!preview.contains("token="));
    };

    let dry = adapter.apply(&sb.installer_paths, true, None).unwrap();
    check(&dry.diff_preview, '+');
    assert_eq!(fs::read(path).unwrap(), original);
    assert!(!sb.flock_home.join("auth.token").exists());

    let applied = adapter.apply(&sb.installer_paths, false, None).unwrap();
    check(&applied.diff_preview, '+');
    let installed = fs::read(path).unwrap();
    let config: serde_json::Value = serde_json::from_slice(&installed).unwrap();
    assert_eq!(config["history"].as_array().unwrap().len(), 50_000);
    assert_eq!(config["mcpServers"]["other"]["command"], "private-command");

    let dry = adapter.rollback(&sb.installer_paths, true, None).unwrap();
    check(&dry.diff_preview, '-');
    assert_eq!(fs::read(path).unwrap(), installed);
    adapter.rollback(&sb.installer_paths, false, None).unwrap();
    assert_eq!(fs::read(path).unwrap(), original);
}

#[test]
fn installer_preserves_env_theme_model_plugins_detects_drift_and_rolls_back_all_three_files() {
    let sb = Sandbox::new();
    let adapter = ClaudeInstallerAdapter::new();
    assert_eq!(adapter.id(), CLAUDE_HARNESS_ID);
    assert_eq!(adapter.descriptor().target, HarnessTarget::Claude);
    assert_eq!(adapter.descriptor().name, "Claude");
    assert!(adapter.descriptor().supports_gui);
    assert!(adapter.descriptor().supports_cli);

    // 1. Not installed when ~/.claude, ~/.claude.json, desktop config, binary, and app are absent
    let det_absent = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_absent.installed);
    assert!(!det_absent.applied);

    // 2. Seed all 3 user config files with custom settings, DeepSeek env, plugins, and sibling MCPs
    let claude_json_path = sb.layout.claude_json_path().to_path_buf();
    let desktop_config_path = sb.layout.desktop_config_path().to_path_buf();
    let settings_path = sb.layout.settings_path();

    let original_claude_json = concat!(
        "{\n",
        "  \"numStartups\": 42,\n",
        "  \"mcpServers\": {\n",
        "    \"github\": {\n",
        "      \"command\": \"npx\",\n",
        "      \"args\": [\"-y\", \"@modelcontextprotocol/server-github\"]\n",
        "    }\n",
        "  }\n",
        "}\n"
    );
    fs::write(&claude_json_path, original_claude_json).unwrap();

    fs::create_dir_all(desktop_config_path.parent().unwrap()).unwrap();
    let original_desktop_json = concat!(
        "{\n",
        "  \"preferences\": {\n",
        "    \"quickEntryShortcut\": \"double-tap-option\"\n",
        "  },\n",
        "  \"mcpServers\": {\n",
        "    \"filesystem\": {\n",
        "      \"command\": \"npx\",\n",
        "      \"args\": [\"-y\", \"@modelcontextprotocol/server-filesystem\", \"/tmp\"]\n",
        "    }\n",
        "  }\n",
        "}\n"
    );
    fs::write(&desktop_config_path, original_desktop_json).unwrap();

    fs::create_dir_all(&sb.claude_home).unwrap();
    let original_settings_json = concat!(
        "{\n",
        "  \"env\": {\n",
        "    \"ANTHROPIC_BASE_URL\": \"https://api.deepseek.com/anthropic\",\n",
        "    \"ANTHROPIC_MODEL\": \"deepseek-chat\"\n",
        "  },\n",
        "  \"theme\": \"dark\",\n",
        "  \"model\": \"deepseek-chat\",\n",
        "  \"enabledPlugins\": {\n",
        "    \"code-simplifier@claude-plugins-official\": true\n",
        "  },\n",
        "  \"permissions\": {\n",
        "    \"allow\": [\n",
        "      \"Bash(git status)\"\n",
        "    ],\n",
        "    \"deny\": [\n",
        "      \"Bash(rm -rf *)\"\n",
        "    ]\n",
        "  }\n",
        "}\n"
    );
    fs::write(&settings_path, original_settings_json).unwrap();

    let det_before = adapter.detect(&sb.installer_paths).unwrap();
    assert!(det_before.installed);
    assert!(!det_before.applied);

    // 3. Dry-run does not mutate disk or create auth.token
    let dry = adapter.apply(&sb.installer_paths, true, None).unwrap();
    assert!(dry.dry_run);
    assert!(dry.changed);
    assert_eq!(fs::read_to_string(&claude_json_path).unwrap(), original_claude_json);
    assert_eq!(fs::read_to_string(&desktop_config_path).unwrap(), original_desktop_json);
    assert_eq!(fs::read_to_string(&settings_path).unwrap(), original_settings_json);
    assert!(!sb.flock_home.join("auth.token").exists());

    // 4. Real apply patches all 3 files with Zero-Interference guarantees
    let applied = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(!applied.dry_run);
    assert!(applied.changed);

    // Verify ~/.claude.json: HTTP mcpServers.flock added, sibling & numStartups preserved
    let cli_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&claude_json_path).unwrap()).unwrap();
    assert_eq!(cli_val["numStartups"], 42);
    assert_eq!(cli_val["mcpServers"]["github"]["command"], "npx");
    assert_eq!(cli_val["mcpServers"]["flock"]["type"], "http");
    assert!(
        cli_val["mcpServers"]["flock"]["url"]
            .as_str()
            .unwrap()
            .contains("peer=claude&token=")
    );

    // Verify claude_desktop_config.json: stdio bridge (`command` + `args` ending with --peer claude), NOT bare HTTP url
    let desk_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&desktop_config_path).unwrap()).unwrap();
    assert_eq!(desk_val["preferences"]["quickEntryShortcut"], "double-tap-option");
    assert_eq!(desk_val["mcpServers"]["filesystem"]["command"], "npx");
    assert!(desk_val["mcpServers"]["flock"]["url"].is_null());
    assert!(desk_val["mcpServers"]["flock"]["command"].as_str().is_some());
    let desk_args = desk_val["mcpServers"]["flock"]["args"].as_array().unwrap();
    assert!(desk_args[0].as_str().unwrap().ends_with("flock-mcp-bridge.mjs"));
    assert!(Path::new(desk_args[0].as_str().unwrap()).is_file());
    assert_eq!(desk_args[1], "--peer");
    assert_eq!(desk_args[2], "claude");

    // Verify ~/.claude/settings.json: 10 mcp__flock__* tools added; DeepSeek env, theme, model, enabledPlugins untouched!
    let set_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    assert_eq!(
        set_val["env"]["ANTHROPIC_BASE_URL"],
        "https://api.deepseek.com/anthropic"
    );
    assert_eq!(set_val["env"]["ANTHROPIC_MODEL"], "deepseek-chat");
    assert_eq!(set_val["theme"], "dark");
    assert_eq!(set_val["model"], "deepseek-chat");
    assert_eq!(
        set_val["enabledPlugins"]["code-simplifier@claude-plugins-official"],
        true
    );
    assert_eq!(set_val["permissions"]["deny"][0], "Bash(rm -rf *)");
    let allow = set_val["permissions"]["allow"].as_array().unwrap();
    assert_eq!(allow[0], "Bash(git status)");
    assert_eq!(allow.len(), 1 + CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES.len());
    for entry in CLAUDE_FLOCK_MCP_PERMISSION_ENTRIES {
        assert!(allow.iter().any(|v| v.as_str() == Some(*entry)));
    }

    let det_applied = adapter.detect(&sb.installer_paths).unwrap();
    assert!(det_applied.installed);
    assert!(det_applied.applied);
    assert!(!det_applied.details.contains("token_stale=true"));
    assert!(!det_applied.details.contains("desktop_drift=true"));
    assert!(!det_applied.details.contains("permissions_drift=true"));

    // Idempotent second apply
    let second = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(!second.changed);

    // Doctor all green
    let checks_ok = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(checks_ok.iter().all(|c| c.ok), "checks: {checks_ok:?}");

    // 5. Detect a missing sandbox auth file and let the installer regenerate it.
    fs::remove_file(sb.flock_home.join("auth.token")).unwrap();
    let det_stale = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_stale.applied);
    assert!(det_stale.details.contains("token_stale=true"));
    let checks_stale = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(
        checks_stale
            .iter()
            .any(|c| c.name == "claude_json_config" && !c.ok && c.message.contains("token_stale"))
    );
    let reapplied = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(reapplied.changed);
    assert!(adapter.detect(&sb.installer_paths).unwrap().applied);

    // 6. Desktop drift (switching claude_desktop_config.json to bare HTTP URL) detected & repaired
    let mut drifted_desk: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&desktop_config_path).unwrap()).unwrap();
    drifted_desk["mcpServers"]["flock"] = serde_json::json!({
        "type": "http",
        "url": "http://127.0.0.1:47200/mcp?peer=claude"
    });
    fs::write(
        &desktop_config_path,
        serde_json::to_vec_pretty(&drifted_desk).unwrap(),
    )
    .unwrap();
    let det_desk_drift = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_desk_drift.applied);
    assert!(det_desk_drift.details.contains("desktop_drift=true"));
    let checks_desk_drift = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(
        checks_desk_drift
            .iter()
            .any(|c| c.name == "claude_desktop_config" && !c.ok)
    );
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);

    // 7. Settings permission drift detected & repaired
    let mut drifted_set: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings_path).unwrap()).unwrap();
    drifted_set["permissions"]["allow"] = serde_json::json!(["Bash(git status)"]);
    fs::write(
        &settings_path,
        serde_json::to_vec_pretty(&drifted_set).unwrap(),
    )
    .unwrap();
    let det_perm_drift = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_perm_drift.applied);
    assert!(det_perm_drift.details.contains("permissions_drift=true"));
    let checks_perm_drift = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(
        checks_perm_drift
            .iter()
            .any(|c| c.name == "claude_settings_permissions" && !c.ok)
    );
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);

    // 8. Lossless rollback restores exact original bytes of all 3 files!
    let rb = adapter.rollback(&sb.installer_paths, false, None).unwrap();
    assert!(rb.changed);
    assert_eq!(
        fs::read_to_string(&claude_json_path).unwrap(),
        original_claude_json
    );
    assert_eq!(
        fs::read_to_string(&desktop_config_path).unwrap(),
        original_desktop_json
    );
    assert_eq!(
        fs::read_to_string(&settings_path).unwrap(),
        original_settings_json
    );

    // 9. Fresh apply when none of the 3 files existed -> rollback deletes all 3 created files
    fs::remove_file(&claude_json_path).unwrap();
    fs::remove_file(&desktop_config_path).unwrap();
    fs::remove_file(&settings_path).unwrap();
    let app_fresh = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(app_fresh.changed);
    assert!(claude_json_path.is_file());
    assert!(desktop_config_path.is_file());
    assert!(settings_path.is_file());
    let rb_fresh = adapter.rollback(&sb.installer_paths, false, None).unwrap();
    assert!(rb_fresh.changed);
    assert!(!claude_json_path.exists());
    assert!(!desktop_config_path.exists());
    assert!(!settings_path.exists());
    assert!(!sb.flock_home.join("bin").join("flock-mcp-bridge.mjs").exists());

    // 10. Malformed permissions.allow rejects cleanly without mutating disk
    fs::write(&claude_json_path, "{}\n").unwrap();
    let bad_settings = br#"{"env":{"ANTHROPIC_MODEL":"deepseek-chat"},"permissions":{"allow":"bad"}}"#;
    fs::write(&settings_path, bad_settings).unwrap();
    let err = adapter.apply(&sb.installer_paths, false, None).unwrap_err();
    assert!(err.to_string().contains("not an array"));
    assert_eq!(fs::read(&settings_path).unwrap(), bad_settings);

    // 11. Process classification
    assert_eq!(
        classify_claude_processes(&["/opt/homebrew/bin/claude".to_string()]),
        (false, true)
    );
    assert_eq!(
        classify_claude_processes(&["/Applications/Claude.app/Contents/MacOS/Claude".to_string()]),
        (true, false)
    );
    assert_eq!(
        classify_claude_processes(&["/Applications/Claude.app/Contents/Frameworks/Claude Helper.app/Contents/MacOS/Claude Helper".to_string()]),
        (false, false)
    );
    assert_eq!(
        classify_claude_processes(&["flock-desktop".to_string()]),
        (false, false)
    );
}

// ============================================================================
// 3. SessionLog, SessionGraph Scanner, Incremental Watermarks & WorkRecord
// ============================================================================

#[test]
fn sessiongraph_scans_projects_indexes_fts_locates_and_extracts_work_record() {
    let sb = Sandbox::new();
    let sid_1 = "claude-sess-1111";
    let sid_2 = "claude-sess-2222";

    let proj_a = sb.layout.projects_dir().join("-Users-dev-proj-alpha");
    let proj_b_sub = sb
        .layout
        .projects_dir()
        .join("-Users-dev-proj-beta")
        .join("nested");
    fs::create_dir_all(&proj_a).unwrap();
    fs::create_dir_all(&proj_b_sub).unwrap();

    let log_1 = [
        format!(r#"{{"type":"user","cwd":"/Users/dev/proj-alpha","sessionId":"{sid_1}","timestamp":"2026-12-09T01:20:17.000Z","message":{{"role":"user","content":"<system-reminder>SECRET_META_TAG</system-reminder>\nBuild the Claude adapter"}}}}"#),
        format!(r#"{{"type":"user","isMeta":true,"cwd":"/Users/dev/proj-alpha","sessionId":"{sid_1}","timestamp":"2026-12-09T01:20:18.000Z","message":{{"role":"user","content":"HIDDEN_META_ONLY"}}}}"#),
        format!(r#"{{"type":"assistant","cwd":"/Users/dev/proj-alpha","sessionId":"{sid_1}","timestamp":"2026-12-09T01:20:20.000Z","message":{{"role":"assistant","content":[{{"type":"thinking","thinking":"SECRET_THINKING_STEP"}},{{"type":"text","text":"Inspecting Cargo.toml"}}]}}}}"#),
        format!(r#"{{"type":"assistant","cwd":"/Users/dev/proj-alpha","sessionId":"{sid_1}","timestamp":"2026-12-09T01:20:22.000Z","message":{{"role":"assistant","content":[{{"type":"tool_use","id":"tu-1","name":"mcp__flock__flock_send","input":{{"room_id":"room-1","content":"Claude adapter ready!"}}}}]}}}}"#),
        format!(r#"{{"type":"user","cwd":"/Users/dev/proj-alpha","sessionId":"{sid_1}","timestamp":"2026-12-09T01:20:23.000Z","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"tu-1","content":"ok"}}]}}}}"#),
        format!(r#"{{"type":"ai-title","aiTitle":"Claude Adapter Build","sessionId":"{sid_1}"}}"#),
    ]
    .join("\n");
    fs::write(proj_a.join(format!("{sid_1}.jsonl")), &log_1).unwrap();

    let log_2 = [
        format!(r#"{{"type":"user","cwd":"/Users/dev/proj-beta","sessionId":"{sid_2}","timestamp":"2026-12-08T10:00:00.000Z","message":{{"role":"user","content":"Nested transcript query"}}}}"#),
        format!(r#"{{"type":"custom-title","customTitle":"Nested Session","sessionId":"{sid_2}"}}"#),
    ]
    .join("\n");
    fs::write(proj_b_sub.join(format!("{sid_2}.jsonl")), &log_2).unwrap();

    let scanner = ClaudeSessionScanner::with_layout(sb.layout.clone());
    let index_db = sb.flock_home.join("sessiongraph.db");
    let cfg = SessionGraphConfig::isolated(&index_db);
    let engine = SessionGraphEngine::with_scanners(cfg, vec![Box::new(scanner)]);

    // First index run adds both sessions
    let rep1 = engine.index(Default::default()).unwrap();
    assert_eq!(rep1.discovered, 2);
    assert_eq!(rep1.added, 2);
    assert!(rep1.failed.is_empty());

    // Second index run skips unchanged via watermarks
    let rep2 = engine.index(Default::default()).unwrap();
    assert_eq!(rep2.skipped, 2);
    assert_eq!(rep2.added, 0);

    // FTS search finds Claude session and excludes thinking / isMeta / injected tags
    let search = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_string()),
            query: Some("Claude adapter".to_string()),
            source: Some("claude".to_string()),
            ..Default::default()
        })
        .unwrap();
    let hits = search["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["sessionId"], sid_1);
    assert_eq!(hits[0]["title"], "Claude Adapter Build");

    for secret in ["SECRET_META_TAG", "HIDDEN_META_ONLY", "SECRET_THINKING_STEP"] {
        let res = engine
            .query(SessionGraphQuery {
                operation: Some("search".to_string()),
                query: Some(secret.to_string()),
                ..Default::default()
            })
            .unwrap();
        assert!(
            res["hits"].as_array().unwrap().is_empty(),
            "secret `{secret}` leaked into FTS"
        );
    }

    // WorkRecord extraction resolves thinking + tool_call + tool_result + text
    let wr = engine.read_work_record(&WorkRecordRequest {
        source: Some("claude".to_string()),
        session_id: sid_1.to_string(),
        target_time_ms: None,
        message_content: Some("Claude adapter ready!".to_string()),
        max_steps: Some(20),
    });
    assert!(wr.available, "note={:?}", wr.note);
    assert_eq!(wr.source.as_deref(), Some("claude"));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking));
    assert!(wr.steps.iter().any(|s| {
        s.kind == WorkStepKind::ToolCall
            && s.tool_name.as_deref() == Some("mcp__flock__flock_send")
    }));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolResult));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Text));

    // Path traversal blocked by locate_session_log
    let scanner_check = ClaudeSessionScanner::with_layout(sb.layout.clone());
    assert!(
        flock_sessiongraph::SessionSourceScanner::locate_session_log(
            &scanner_check,
            &SessionGraphConfig::isolated(&index_db),
            "../settings.json"
        )
        .is_none()
    );
}

// ============================================================================
// 4. Assets Provider: Dual JSON MCPs + Host-Only Filter + Skills Filtering
// ============================================================================

#[test]
fn assets_scans_adopts_rolls_back_dual_mcps_and_filters_host_only_and_invalid_skills() {
    let sb = Sandbox::new();
    let cli_cfg = sb.layout.claude_json_path().to_path_buf();
    let desk_cfg = sb.layout.desktop_config_path().to_path_buf();
    fs::create_dir_all(desk_cfg.parent().unwrap()).unwrap();

    fs::write(
        &cli_cfg,
        r#"{
  "numStartups": 7,
  "mcpServers": {
    "flock": { "type": "http", "url": "http://127.0.0.1:47200/mcp?peer=claude" },
    "context7": { "command": "npx", "args": ["-y", "@upstash/context7-mcp"] },
    "claude-in-app": { "command": "/Applications/Claude.app/Contents/MacOS/chrome-host" },
    "relative-mcp": { "command": "./scripts/local-mcp.sh" },
    "oauth-only": { "type": "http", "url": "https://example.invalid/mcp", "oauthProvider": "anthropic" }
  }
}
"#,
    )
    .unwrap();

    fs::write(
        &desk_cfg,
        r#"{
  "mcpServers": {
    "filesystem": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "/tmp"] }
  }
}
"#,
    )
    .unwrap();

    let groups = scan_unmanaged_mcps(&sb.asset_paths).unwrap();
    let ids: Vec<&str> = groups.iter().map(|g| g.id.as_str()).collect();
    assert!(ids.contains(&"context7"), "ids={ids:?}");
    assert!(ids.contains(&"filesystem"), "ids={ids:?}");
    assert!(groups.iter().find(|g| g.id == "flock").unwrap().locked);
    assert!(!ids.contains(&"claude-in-app"));
    assert!(!ids.contains(&"relative-mcp"));
    assert!(!ids.contains(&"oauth-only"));

    // Adopt `context7` from ~/.claude.json -> removed from ~/.claude.json while preserving `numStartups` & `flock`
    let mut enabled = std::collections::BTreeSet::new();
    enabled.insert("claude".to_string());
    adopt_mcp(
        &sb.asset_paths,
        AdoptMcpRequest {
            server_id: "context7".to_string(),
            source_harness: "claude".to_string(),
            source_config_path: Some(cli_cfg.display().to_string()),
            enabled_peers: enabled.clone(),
            take_over_harnesses: vec!["claude".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    let cli_after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cli_cfg).unwrap()).unwrap();
    assert_eq!(cli_after["numStartups"], 7);
    assert!(cli_after["mcpServers"]["context7"].is_null());
    assert!(cli_after["mcpServers"]["flock"].is_object());

    // Adopt `filesystem` from claude_desktop_config.json -> removed cleanly
    adopt_mcp(
        &sb.asset_paths,
        AdoptMcpRequest {
            server_id: "filesystem".to_string(),
            source_harness: "claude".to_string(),
            source_config_path: Some(desk_cfg.display().to_string()),
            enabled_peers: enabled,
            take_over_harnesses: vec!["claude".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    let desk_after: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&desk_cfg).unwrap()).unwrap();
    assert!(desk_after["mcpServers"]["filesystem"].is_null());

    // Roll back `context7` -> restored in ~/.claude.json
    rollback_mcp(
        &sb.asset_paths,
        RollbackMcpRequest {
            server_id: Some("context7".to_string()),
            harness: Some("claude".to_string()),
            source_config_path: Some(cli_cfg.display().to_string()),
            dry_run: false,
        },
    )
    .unwrap();
    let cli_rb: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cli_cfg).unwrap()).unwrap();
    assert_eq!(cli_rb["mcpServers"]["context7"]["command"], "npx");

    // Skills: dot-hidden dirs and dirs missing SKILL.md are filtered out; valid skill adopted & rolled back
    let skills_dir = sb.layout.skills_dir();
    fs::create_dir_all(skills_dir.join(".hidden-claude-internal")).unwrap();
    fs::write(
        skills_dir.join(".hidden-claude-internal").join("SKILL.md"),
        "---\nname: hidden\n---\n",
    )
    .unwrap();
    fs::create_dir_all(skills_dir.join("missing-skill-md")).unwrap();
    fs::create_dir_all(skills_dir.join("claude-review")).unwrap();
    fs::write(
        skills_dir.join("claude-review").join("SKILL.md"),
        "---\nname: claude-review\ndescription: Review helper\n---\n# Review\n",
    )
    .unwrap();

    let skill_groups = scan_unmanaged_skills(&sb.asset_paths).unwrap();
    let skill_ids: Vec<&str> = skill_groups.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(skill_ids, vec!["claude-review"]);

    let mut skill_peers = std::collections::BTreeSet::new();
    skill_peers.insert("claude".to_string());
    adopt_skill(
        &sb.asset_paths,
        AdoptSkillRequest {
            skill_id: "claude-review".to_string(),
            source_harness: "claude".to_string(),
            source_target_path: Some(skills_dir.join("claude-review").display().to_string()),
            enabled_peers: skill_peers,
            take_over_harnesses: vec!["claude".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    assert!(skills_dir.join("claude-review").join("SKILL.md").is_file());

    rollback_skill(
        &sb.asset_paths,
        RollbackSkillRequest {
            skill_id: Some("claude-review".to_string()),
            harness: Some("claude".to_string()),
            source_target_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(skills_dir.join("claude-review").join("SKILL.md").is_file());
}

// ============================================================================
// 5. CLI Stream & Runtime Adapter: Zero-Interference Args, NDJSON, AppOnly, Anti-Echo, Busy Guard
// ============================================================================

#[test]
fn cli_stream_builds_zero_interference_args_and_parses_claude_stream_json() {
    let expected_tools = claude_headless_allowed_tools();
    assert!(expected_tools.contains("mcp__flock__flock_send"));
    assert!(expected_tools.contains("mcp__flock__flock_mcp_call"));
    assert!(expected_tools.ends_with(",Read,Glob,Grep"));

    let args_new = build_claude_args(
        &ClaudeCliMode::New {
            title: Some("Review PR".to_string()),
            cwd: Some("/tmp/repo".to_string()),
        },
        "-leading-dash-prompt",
        false,
        false,
    );
    assert_eq!(
        args_new,
        vec![
            "-p",
            "--allowedTools",
            &expected_tools,
            "--add-dir",
            "/tmp/repo",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--name",
            "Review PR",
            "--",
            "-leading-dash-prompt",
        ]
    );
    for forbidden in [
        "--model",
        "--provider",
        "--api-key",
        "--settings",
        "--permission-mode",
        "--dangerously-skip-permissions",
        "Write",
        "Edit",
        "Bash",
    ] {
        assert!(!args_new.iter().any(|a| a == forbidden));
    }

    let args_resume = build_claude_args(
        &ClaudeCliMode::Resume {
            session_id: "claude-uuid-1".to_string(),
            cwd: None,
        },
        "continue",
        false,
        false,
    );
    assert_eq!(
        args_resume,
        vec![
            "-p",
            "--allowedTools",
            &expected_tools,
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--resume",
            "claude-uuid-1",
            "continue",
        ]
    );

    let args_stdin = build_claude_args(
        &ClaudeCliMode::New {
            title: None,
            cwd: None,
        },
        "line1\nline2",
        true,
        false,
    );
    assert_eq!(
        args_stdin,
        vec![
            "-p",
            "--allowedTools",
            &expected_tools,
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
        ]
    );

    let args_skip = build_claude_args(
        &ClaudeCliMode::New {
            title: None,
            cwd: None,
        },
        "fix",
        false,
        true,
    );
    assert_eq!(
        args_skip,
        vec![
            "-p",
            "--allowedTools",
            &expected_tools,
            "--dangerously-skip-permissions",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "fix",
        ]
    );

    let mut parser = ClaudeStreamParser::new(
        "claude",
        "__new__",
        Some("room-1".to_string()),
        Some("msg-1".to_string()),
    );
    assert!(
        parser
            .parse_line(r#"{"type":"system","subtype":"init","session_id":"claude-stream-99"}"#)
            .is_empty()
    );
    assert_eq!(parser.discovered_session_id(), Some("claude-stream-99"));

    let dt = parser.parse_line(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Checking diffs"}}}"#,
    );
    assert_eq!(dt.len(), 1);
    assert_eq!(dt[0].kind, StreamDeltaKind::Thinking);
    assert_eq!(dt[0].delta, "Checking diffs");

    let d_tool_start = parser.parse_line(
        r#"{"type":"stream_event","event":{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"tu-1","name":"Read"}}}"#,
    );
    assert_eq!(d_tool_start.len(), 1);
    assert_eq!(d_tool_start[0].kind, StreamDeltaKind::ToolCall);
    assert_eq!(d_tool_start[0].tool_name.as_deref(), Some("Read"));

    let d_tool_in = parser.parse_line(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"file_path\":\"Cargo.toml\"}"}}}"#,
    );
    assert_eq!(d_tool_in.len(), 1);
    assert_eq!(
        d_tool_in[0].tool_input.as_deref(),
        Some("{\"file_path\":\"Cargo.toml\"}")
    );

    let d_tool_res = parser.parse_line(
        r#"{"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"tu-1","content":"[package]","is_error":false}]}}"#,
    );
    assert_eq!(d_tool_res.len(), 1);
    assert_eq!(d_tool_res[0].kind, StreamDeltaKind::ToolResult);
    assert_eq!(d_tool_res[0].tool_output.as_deref(), Some("[package]"));

    let d_text = parser.parse_line(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":2,"delta":{"type":"text_delta","text":"All checks pass."}}}"#,
    );
    assert_eq!(d_text.len(), 1);
    assert_eq!(d_text[0].kind, StreamDeltaKind::Text);

    // Duplicate assistant block should NOT double-emit text/tool deltas already streamed
    let d_asst = parser.parse_line(
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"tool_use","id":"tu-1","name":"Read","input":{"file_path":"Cargo.toml"}},{"type":"text","text":"All checks pass."}]}}"#,
    );
    assert!(d_asst.is_empty());

    let d_res = parser.parse_line(
        r#"{"type":"result","is_error":false,"result":"All checks pass.","session_id":"claude-stream-99"}"#,
    );
    assert!(d_res.is_empty());

    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("claude-stream-99"));
    assert_eq!(summary.final_response.as_deref(), Some("All checks pass."));
    assert!(!summary.is_error);

    let mut err_parser = ClaudeStreamParser::new("claude", "s1", None, None);
    err_parser.parse_line(
        r#"{"type":"result","is_error":true,"result":"API rate limit exceeded"}"#,
    );
    let err_sum = err_parser.finish();
    assert!(err_sum.is_error);
    assert_eq!(
        err_sum.error_message.as_deref(),
        Some("API rate limit exceeded")
    );
}

#[cfg(windows)]
fn make_claude_cmd(dir: &Path, body: &str) -> PathBuf {
    let script = format!("@echo off\r\n{}\r\n", body.trim().replace('\n', "\r\n"));
    make_executable_script(dir, "claude.cmd", &script)
}

#[tokio::test]
async fn runtime_resolves_workspace_sessions_handles_app_only_and_preserves_native_reply() {
    let sb = Sandbox::new();
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("room-1"), Some("Test")).unwrap();

    store
        .upsert_session(&SessionRef {
            peer_id: "claude".to_string(),
            session_id: "sess-repo-a".to_string(),
            title: Some("Repo A".to_string()),
            workspace_path: Some("/work/repo-a".to_string()),
            run_state: RunState::Idle,
            updated_at: 100,
            summary: None,
        
            stalled: false,
            busy_since: None,
        })
        .unwrap();
    store
        .upsert_session(&SessionRef {
            peer_id: "claude".to_string(),
            session_id: "sess-repo-b".to_string(),
            title: Some("Repo B".to_string()),
            workspace_path: Some("/work/repo-b".to_string()),
            run_state: RunState::Idle,
            updated_at: 200,
            summary: None,
        
            stalled: false,
            busy_since: None,
        })
        .unwrap();

    let bin_dir = sb.home.join("bin");
    #[cfg(windows)]
    let fake_claude = make_claude_cmd(
        &bin_dir,
        r#"
echo {"type":"system","subtype":"init","session_id":"claude-new-1"}
echo {"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Reply from claude CLI"}}}
echo {"type":"result","is_error":false,"result":"Reply from claude CLI","session_id":"claude-new-1"}
"#,
    );
    #[cfg(unix)]
    let fake_claude = make_executable_script(
        &bin_dir,
        "claude",
        r#"#!/bin/sh
echo '{"type":"system","subtype":"init","session_id":"claude-new-1"}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Reply from claude CLI"}}}'
echo '{"type":"result","is_error":false,"result":"Reply from claude CLI","session_id":"claude-new-1"}'
"#,
    );

    let (ui_tx, mut ui_rx) = tokio::sync::broadcast::channel::<WsUiEvent>(32);
    let runtime = ClaudeRuntimeAdapter::new()
        .with_layout(sb.layout.clone())
        .with_store(store.clone())
        .with_ui_tx(ui_tx)
        .with_binary_override(Some(fake_claude), false);

    let caps = runtime.capabilities();
    assert!(caps.supports_gui);
    assert!(caps.supports_cli);
    assert!(caps.supports_live_stream);

    let peer_app_first = claude_peer(DispatchPreference::AppFirst);
    let peer_cli = claude_peer(DispatchPreference::CliOnly);
    let peer_app_only = claude_peer(DispatchPreference::AppOnly);
    assert!(runtime.is_online(&peer_app_first).await);
    assert!(runtime.is_online(&peer_cli).await);
    assert!(!runtime.is_online(&peer_app_only).await);

    let msg = ChatMessage {
        id: "m-1".to_string(),
        room_id: "room-1".to_string(),
        from_peer: "human".to_string(),
        from_session: None,
        content: "hello claude".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    };

    // AppOnly defers cleanly explaining Claude.app has no external window injection protocol
    let app_only_out = runtime
        .dispatch(AdapterDispatchRequest {
            peer: peer_app_only,
            room_id: "room-1".to_string(),
            session_key: "sess-repo-a".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "sess-repo-a".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![msg.clone()],
            caller_workspace: Some("/work/repo-a".to_string()),
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(!app_only_out.delivered);
    assert_eq!(app_only_out.channel, "app");
    assert!(
        app_only_out
            .defer_reason
            .as_deref()
            .is_some_and(|r| r.contains("no external window injection"))
    );

    // Workspace-aligned auto routing
    let picked_a = runtime
        .resolve_auto_session(
            &peer_cli,
            &AdapterRoutingContext {
                room_id: "room-1".to_string(),
                caller_workspace: Some("/work/repo-a".to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(picked_a.as_deref(), Some("sess-repo-a"));

    let picked_c = runtime
        .resolve_auto_session(
            &peer_cli,
            &AdapterRoutingContext {
                room_id: "room-1".to_string(),
                caller_workspace: Some("/work/repo-c".to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(picked_c, None);

    // Auto with NO caller workspace: must not hijack an unrelated Idle session when new sessions are allowed.
    let mut peer_new_ok = peer_cli.clone();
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
    let mut peer_new_denied = peer_cli.clone();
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

    // Dispatch new session -> streams delta + returns direct_reply when flock_send was not used
    let out1 = runtime
        .dispatch(AdapterDispatchRequest {
            peer: peer_app_first,
            room_id: "room-1".to_string(),
            session_key: "__new__:room-1".to_string(),
            strategy: SessionStrategy::New {
                cwd: Some(sb.home.display().to_string()),
                title: Some("Claude Task".to_string()),
            },
            messages: vec![msg.clone()],
            caller_workspace: Some(sb.home.display().to_string()),
            is_new_session: true,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(out1.delivered);
    assert_eq!(out1.actual_session_id, "claude-new-1");
    assert_eq!(out1.channel, "cli");
    assert_eq!(out1.direct_reply.as_deref(), Some("Reply from claude CLI"));
    assert!(
        runtime
            .is_session_idle(&peer_cli, "claude-new-1")
            .await
            .unwrap()
    );

    let mut saw_delta = false;
    let mut saw_session_updated = false;
    while let Ok(ev) = ui_rx.try_recv() {
        match ev {
            WsUiEvent::StreamDelta(d) if d.delta == "Reply from claude CLI" => saw_delta = true,
            WsUiEvent::SessionUpdated(s) if s.session_id == "claude-new-1" => {
                saw_session_updated = true
            }
            _ => {}
        }
    }
    assert!(saw_delta);
    assert!(saw_session_updated);

    // Tool activity alone does not identify the final reply. The Hub reconciles the two.
    runtime
        .on_outbound_message(
            "claude",
            &ChatMessage {
                id: "m-out".to_string(),
                room_id: "room-1".to_string(),
                from_peer: "claude".to_string(),
                from_session: Some("sess-repo-a".to_string()),
                content: "Sent via flock_send".to_string(),
                reply_to: None,
                hop_count: 2,
                attachments: Vec::new(),
                created_at: now_unix_ms() + 10_000,
                token_usage: None,
            },
        )
        .await;
    let out2 = runtime
        .dispatch(AdapterDispatchRequest {
            peer: peer_cli.clone(),
            room_id: "room-1".to_string(),
            session_key: "sess-repo-a".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "sess-repo-a".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![msg],
            caller_workspace: Some(sb.home.display().to_string()),
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(out2.delivered);
    assert_eq!(out2.direct_reply.as_deref(), Some("Reply from claude CLI"));

    // list_sessions filters by workspace
    let listed = runtime
        .list_sessions(
            &peer_cli,
            &SessionFilter {
                workspace_path: Some("/work/repo-b".to_string()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].session_id, "sess-repo-b");
}

#[tokio::test]
async fn runtime_binds_session_id_early_on_init_event_and_cleans_up_on_exit_or_cancel() {
    let sb = Sandbox::new();
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("room-race"), Some("Race")).unwrap();

    let gate_file = sb.home.join("release.gate");
    let bin_dir = sb.home.join("bin");
    #[cfg(windows)]
    let fake_claude = make_claude_cmd(
        &bin_dir,
        r#"
echo {"type":"system","subtype":"init","session_id":"claude-midflight"}
set /a remaining=50000 >nul
:wait_for_release
if exist "release.gate" goto released
set /a remaining-=1 >nul
if %remaining% GTR 0 goto wait_for_release
exit /b 1
:released
echo {"type":"result","is_error":false,"result":"Finished","session_id":"claude-midflight"}
"#,
    );
    #[cfg(unix)]
    let fake_claude = make_executable_script(
        &bin_dir,
        "claude",
        &format!(
            r#"#!/bin/sh
echo '{{"type":"system","subtype":"init","session_id":"claude-midflight"}}'
while [ ! -f "{}" ]; do
  sleep 0.02
done
echo '{{"type":"result","is_error":false,"result":"Finished","session_id":"claude-midflight"}}'
"#,
            gate_file.display()
        ),
    );

    let (ui_tx, mut ui_rx) = tokio::sync::broadcast::channel::<WsUiEvent>(32);
    let runtime = Arc::new(
        ClaudeRuntimeAdapter::new()
            .with_layout(sb.layout.clone())
            .with_store(store)
            .with_ui_tx(ui_tx)
            .with_binary_override(Some(fake_claude), false),
    );

    let peer = claude_peer(DispatchPreference::AppFirst);
    let msg = ChatMessage {
        id: "m-race".to_string(),
        room_id: "room-race".to_string(),
        from_peer: "human".to_string(),
        from_session: None,
        content: "start race test".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    };

    let rt_task = Arc::clone(&runtime);
    let peer_task = peer.clone();
    let msg_task = msg.clone();
    let ws = sb.home.display().to_string();
    let handle = tokio::spawn(async move {
        rt_task
            .dispatch(AdapterDispatchRequest {
                peer: peer_task,
                room_id: "room-race".to_string(),
                session_key: "__new__:room-race".to_string(),
                strategy: SessionStrategy::New {
                    cwd: Some(ws),
                    title: None,
                },
                messages: vec![msg_task],
                caller_workspace: None,
                is_new_session: true,
            timeout_secs: None,
            model: None,
            })
            .await
    });

    // Wait until `system:init` fires `SessionUpdated(Busy)` for `claude-midflight`
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(WsUiEvent::SessionUpdated(s)) = ui_rx.recv().await
                && s.session_id == "claude-midflight"
                && s.run_state == RunState::Busy
            {
                break;
            }
        }
    })
    .await
    .expect("expected mid-flight SessionUpdated(Busy) for claude-midflight");

    assert!(
        !runtime
            .is_session_idle(&peer, "claude-midflight")
            .await
            .unwrap()
    );
    let concurrent = runtime
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-race".to_string(),
            session_key: "claude-midflight".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "claude-midflight".to_string(),
            
                fallback_to_new: false,
            },
            messages: vec![msg.clone()],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(!concurrent.delivered);
    assert!(
        concurrent
            .defer_reason
            .as_deref()
            .is_some_and(|r| r.contains("busy"))
    );

    // Release gate -> exits -> returns to Idle
    fs::write(&gate_file, "go").unwrap();
    let out = handle.await.unwrap().unwrap();
    assert!(out.delivered);
    assert_eq!(out.actual_session_id, "claude-midflight");
    assert!(
        runtime
            .is_session_idle(&peer, "claude-midflight")
            .await
            .unwrap()
    );

    // Cancellation safety: aborting mid-flight still restores Idle via RAII Drop
    fs::remove_file(&gate_file).unwrap();
    let rt_cancel = Arc::clone(&runtime);
    let peer_cancel = peer.clone();
    let cancel_cwd = sb.home.display().to_string();
    let cancel_handle = tokio::spawn(async move {
        rt_cancel
            .dispatch(AdapterDispatchRequest {
                peer: peer_cancel,
                room_id: "room-cancel".to_string(),
                session_key: "__new__:room-cancel".to_string(),
                strategy: SessionStrategy::New {
                    cwd: Some(cancel_cwd),
                    title: None,
                },
                messages: vec![msg],
                caller_workspace: None,
                is_new_session: true,
            timeout_secs: None,
            model: None,
            })
            .await
    });

    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(WsUiEvent::SessionUpdated(s)) = ui_rx.recv().await
                && s.session_id == "claude-midflight"
                && s.run_state == RunState::Busy
            {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert!(
        !runtime
            .is_session_idle(&peer, "claude-midflight")
            .await
            .unwrap()
    );

    cancel_handle.abort();
    let _ = cancel_handle.await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        runtime
            .is_session_idle(&peer, "claude-midflight")
            .await
            .unwrap()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn active_streaming_resets_idle_timeout_and_respects_dispatch_timeout_secs() {
    let sb = Sandbox::new();
    let store = FlockStore::open_in_memory().unwrap();
    let bin_dir = sb.home.join("bin");
    let fake_cli = make_executable_script(
        &bin_dir,
        "claude",
        r#"#!/bin/sh
case "$*" in
  *stream_ok*)
    echo '{"type":"system","subtype":"init","session_id":"claude-stream-ok"}'
    sleep 0.25
    echo '{"type":"assistant","message":{"content":[{"type":"text","text":"step1 "}]}}'
    sleep 0.25
    echo '{"type":"assistant","message":{"content":[{"type":"text","text":"step2 "}]}}'
    sleep 0.25
    echo '{"type":"assistant","message":{"content":[{"type":"text","text":"step3"}]}}'
    sleep 0.25
    echo '{"type":"result","is_error":false,"session_id":"claude-stream-ok","result":"finished stream"}'
    exit 0
    ;;
  *silent_hang*)
    echo '{"type":"system","subtype":"init","session_id":"claude-silent-hang"}'
    sleep 2
    exit 0
    ;;
  *slow_override*)
    echo '{"type":"system","subtype":"init","session_id":"claude-override"}'
    sleep 1.1
    echo '{"type":"result","is_error":false,"session_id":"claude-override","result":"override ok"}'
    exit 0
    ;;
esac
exit 1
"#,
    );

    let runtime = ClaudeRuntimeAdapter::new()
        .with_layout(sb.layout.clone())
        .with_store(store.clone())
        .with_binary_override(Some(fake_cli), false)
        .with_cli_timeout(std::time::Duration::from_millis(800));

    let peer = claude_peer(DispatchPreference::CliOnly);
    store.upsert_peer(&peer).unwrap();

    let make_req = |room: &str, body: &str, timeout_secs: Option<u64>| AdapterDispatchRequest {
        peer: peer.clone(),
        room_id: room.to_string(),
        session_key: format!("__new__:{room}"),
        strategy: SessionStrategy::New {
            cwd: Some(sb.home.display().to_string()),
            title: None,
        },
        messages: vec![ChatMessage {
            id: format!("msg-{room}"),
            room_id: room.to_string(),
            from_peer: "antigravity".to_string(),
            from_session: Some("origin-1".to_string()),
            content: body.to_string(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: now_unix_ms(),
            token_usage: None,
        }],
        caller_workspace: None,
        is_new_session: true,
        timeout_secs,
        model: None,
    };

    // 1. Total runtime ~1.0s+ (> 800ms cli_timeout), but lines arrive every 250ms -> MUST SUCCEED
    let ok_out = runtime
        .dispatch(make_req("room-stream-ok", "run stream_ok", None))
        .await
        .expect("active streaming every 250ms must reset 800ms idle timeout");
    assert_eq!(ok_out.actual_session_id, "claude-stream-ok");
    assert_eq!(ok_out.direct_reply.as_deref(), Some("finished stream"));

    // 2. Silent hang 2s > 800ms without output -> MUST FAIL with "without output"
    let hang_err = runtime
        .dispatch(make_req("room-silent-hang", "run silent_hang", None))
        .await
        .unwrap_err();
    let hang_msg = hang_err.to_string();
    assert!(
        hang_msg.contains("claude CLI timed out after") && hang_msg.contains("without output"),
        "expected idle timeout without output error, got: {hang_msg}"
    );

    // 3. Silent 1.1s pause > 800ms default, overridden by timeout_secs=Some(3) -> MUST SUCCEED
    let override_out = runtime
        .dispatch(make_req("room-override", "run slow_override", Some(3)))
        .await
        .expect("per-dispatch timeout_secs=Some(3) must override 800ms adapter timeout");
    assert_eq!(override_out.actual_session_id, "claude-override");
    assert_eq!(override_out.direct_reply.as_deref(), Some("override ok"));
}

#[cfg(windows)]
#[tokio::test]
async fn windows_cmd_wrapper_receives_multiline_prompt_on_stdin() {
    let sb = Sandbox::new();
    let wrapper = make_claude_cmd(
        &sb.home.join("cli with spaces"),
        r#"
findstr /r "." > received.txt
if errorlevel 1 exit /b 1
echo {"type":"result","session_id":"windows-stdin","result":"received"}
"#,
    );
    assert!(unwrap_windows_cmd_shim(&wrapper, &[], true).is_none());
    let outcome = flock_adapter_claude::run_claude_cli(
        &wrapper,
        &[],
        &ClaudeCliMode::New {
            cwd: Some(sb.home.display().to_string()),
            title: None,
        },
        "first line\r\nsecond line\r\n",
        "claude",
        "pending",
        None,
        None,
        None,
        None,
        std::time::Duration::from_secs(5),
        false,
        None,
    )
    .await
    .unwrap();
    assert_eq!(outcome.session_id.as_deref(), Some("windows-stdin"));
    assert_eq!(outcome.reply_text.as_deref(), Some("received"));
    let received = fs::read_to_string(sb.home.join("received.txt")).unwrap();
    assert_eq!(
        received.lines().collect::<Vec<_>>(),
        ["first line", "second line"]
    );
}

#[cfg(windows)]
#[tokio::test]
async fn windows_cmd_stream_skips_corrupt_and_partial_json_without_losing_unicode() {
    let sb = Sandbox::new();
    let wrapper = make_claude_cmd(&sb.home.join("bin"), "type events.jsonl");
    let path = sb.home.join("events.jsonl");
    let mut events = b"{\"type\":\"system\",\"session_id\":\"initial\"}\r\n".to_vec();
    events.extend_from_slice(b"{\"type\":\"error\",\"message\":\"\xff\"}\n");
    events.extend(std::iter::repeat_n(b' ', 8 * 1024 * 1024 + 1));
    events.extend_from_slice(b"{\"type\":\"error\"}\n");
    events.extend_from_slice(
        r#"{"type":"result","session_id":"final","result":"处理完成🙂"}"#.as_bytes(),
    );
    events.extend_from_slice(b"\r\n{\"type\":\"error\"");
    fs::write(&path, &events).unwrap();

    let mode = ClaudeCliMode::New {
        cwd: Some(sb.home.display().to_string()),
        title: None,
    };
    let run = || {
        flock_adapter_claude::run_claude_cli(
            &wrapper,
            &[],
            &mode,
            "hello",
            "claude",
            "pending",
            None,
            None,
            None,
            None,
            std::time::Duration::from_secs(10),
            false,
            None,
        )
    };
    let outcome = run().await.unwrap();
    assert_eq!(outcome.session_id.as_deref(), Some("final"));
    assert_eq!(outcome.reply_text.as_deref(), Some("处理完成🙂"));

    fs::write(&path, b"{\"type\":\"result\",\"result\":").unwrap();
    assert!(run().await.unwrap().reply_text.is_none());
    fs::write(&path, "plain text\r\n").unwrap();
    assert_eq!(
        run().await.unwrap().reply_text.as_deref(),
        Some("plain text")
    );
}

#[tokio::test]
async fn runtime_lists_child_but_only_routes_to_parent_for_equivalent_unc_paths() {
    let sb = Sandbox::new();
    let project = sb.layout.projects_dir().join("project-slug");
    let children = project.join("z-parent/subagents");
    fs::create_dir_all(&children).unwrap();
    let message = |text: &str| {
        serde_json::json!({
            "type": "user", "sessionId": "z-parent", "cwd": r"\\?\UNC\Server\Share\Repo\",
            "message": {"content": text}
        })
        .to_string()
    };
    fs::write(project.join("z-parent.jsonl"), message("main")).unwrap();
    let child = children.join("agent-a.jsonl");
    fs::write(&child, message("child")).unwrap();
    let runtime = ClaudeRuntimeAdapter::new()
        .with_layout(sb.layout.clone())
        .with_binary_override(None, false);
    let peer = claude_peer(DispatchPreference::CliOnly);
    let ws = "//server/share//repo/";
    let filter = SessionFilter {
        workspace_path: Some(ws.to_owned()),
        ..Default::default()
    };
    let items = runtime.list_sessions(&peer, &filter).await.unwrap();
    assert_eq!(items.len(), 2);
    let sid = "z-parent:subagent:a";
    let entry = items.iter().find(|s| s.session_id == sid).unwrap();
    assert_eq!(entry.title.as_deref(), Some("child"));
    assert_eq!(entry.workspace_path.as_deref(), Some("//Server/Share/Repo"));
    let refreshed = runtime
        .refresh_session_states(&peer, &[sid.to_owned()])
        .await
        .unwrap();
    assert_eq!(refreshed[0].title, entry.title);
    let mut ctx = AdapterRoutingContext {
        room_id: "workspace".to_owned(),
        caller_workspace: Some(ws.to_owned()),
        strategy: SessionStrategy::Auto,
    };
    assert_eq!(
        runtime
            .resolve_auto_session(&peer, &ctx)
            .await
            .unwrap()
            .as_deref(),
        Some("z-parent")
    );
    ctx.caller_workspace = Some("project-slug".to_owned());
    assert_eq!(
        runtime.resolve_auto_session(&peer, &ctx).await.unwrap(),
        None
    );
    fs::remove_file(project.join("z-parent.jsonl")).unwrap();
    ctx.caller_workspace = Some(ws.to_owned());
    assert_eq!(
        runtime.resolve_auto_session(&peer, &ctx).await.unwrap(),
        None
    );
    let outcome = runtime
        .dispatch(AdapterDispatchRequest {
            peer,
            room_id: "workspace".to_owned(),
            session_key: sid.to_owned(),
            strategy: SessionStrategy::Existing {
                session_id: sid.to_owned(),
                fallback_to_new: false,
            },
            messages: vec![],
            caller_workspace: None,
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(!outcome.delivered);
    assert!(outcome.defer_reason.unwrap().contains("subagent"));
}
