use flock_adapter_grok::{
    GROK_HARNESS_ID, GROK_PEER_ID, GrokAssetProvider, GrokCliMode, GrokInstallerAdapter,
    GrokLayout, GrokRuntimeAdapter, GrokSessionScanner, GrokStreamParser, build_grok_args,
    classify_grok_processes, decode_workspace_slug, expand_tilde_with_home, find_binary_in_dirs,
    is_app_wrapper_binary, is_windows_batch_file, parse_file_uri, parse_grok_log_file,
    resolve_home_dir_from_env, to_cursor_workspace_slug, unwrap_windows_cmd_shim,
    validate_session_id,
};
use flock_assets::{
    AdoptMcpRequest, AdoptSkillRequest, AssetPaths, RollbackMcpRequest, RollbackSkillRequest,
    adopt_mcp, adopt_skill, list_external_sources, rollback_mcp, rollback_skill,
    scan_unmanaged_mcps, scan_unmanaged_skills,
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
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

struct Sandbox {
    _tmp: TempDir,
    home: PathBuf,
    flock_home: PathBuf,
    cursor_dir: PathBuf,
    grok_home: PathBuf,
    installer_paths: InstallerPaths,
    asset_paths: AssetPaths,
    layout: GrokLayout,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let flock_home = tmp.path().join("flock");
        let dsh_home = home.join(".dsh");
        let gemini_home = home.join(".gemini");
        let repo_root = tmp.path().join("repo");
        let cursor_dir = home.join(".cursor");
        let grok_home = home.join(".grok");

        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&flock_home).unwrap();

        let installer_paths = InstallerPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            dsh_home,
            gemini_home,
            repo_root,
        );
        let layout = GrokLayout::from_installer_paths(&installer_paths);
        let mut asset_paths = AssetPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            installer_paths.dsh_home.clone(),
            installer_paths.gemini_home.clone(),
            installer_paths.repo_root.clone().unwrap(),
        );
        asset_paths.register_provider(Arc::new(GrokAssetProvider::with_layout(layout.clone())));

        Self {
            _tmp: tmp,
            home,
            flock_home,
            cursor_dir,
            grok_home,
            installer_paths,
            asset_paths,
            layout,
        }
    }
}

fn grok_peer(pref: DispatchPreference) -> PeerProfile {
    PeerProfile {
        id: GROK_PEER_ID.to_string(),
        display_name: "Grok Build".to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::Grok,
        capabilities: vec![
            "coding".to_string(),
            "ide".to_string(),
            "terminal".to_string(),
            "workspace".to_string(),
            "sessions".to_string(),
        ],
        description: "Grok Build (Cursor IDE & Agent CLI) agent peer".to_string(),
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
// 1. Layout, Path Resolution, App/CLI Discovery, Shims & Forbidden-Write Guards
// ============================================================================

#[test]
fn layout_resolves_cross_platform_paths_and_protects_all_sensitive_paths() {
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
        expand_tilde_with_home("~/.cursor", base),
        base.join(".cursor")
    );
    assert_eq!(
        expand_tilde_with_home(r"~\.grok\config.toml", base),
        base.join(".grok").join("config.toml")
    );

    let sb = Sandbox::new();
    assert_eq!(sb.layout.cursor_dir, sb.cursor_dir);
    assert_eq!(sb.layout.grok_home, sb.grok_home);
    assert_eq!(sb.layout.mcp_json_path(), sb.cursor_dir.join("mcp.json"));
    assert_eq!(
        sb.layout.cli_config_path(),
        sb.cursor_dir.join("cli-config.json")
    );
    assert_eq!(sb.layout.skills_dir(), sb.cursor_dir.join("skills"));
    assert_eq!(
        sb.layout.builtin_skills_dir(),
        sb.cursor_dir.join("skills-cursor")
    );
    assert_eq!(sb.layout.projects_dir(), sb.cursor_dir.join("projects"));
    assert_eq!(
        sb.layout.acp_sessions_dir(),
        sb.cursor_dir.join("acp-sessions")
    );
    assert_eq!(sb.layout.chats_dir(), sb.cursor_dir.join("chats"));
    assert_eq!(
        sb.layout.global_state_db_path(),
        sb.layout
            .user_data_dir
            .join("User")
            .join("globalStorage")
            .join("state.vscdb")
    );

    assert!(validate_session_id("a1b2c3d4-5678-90ab-cdef-1234567890ab"));
    assert!(!validate_session_id(""));
    assert!(!validate_session_id("."));
    assert!(!validate_session_id(".."));
    assert!(!validate_session_id("a/b"));
    assert!(!validate_session_id(r"a\b"));
    assert!(!validate_session_id("a..b"));

    // All sensitive Grok Build / Cursor paths must be blocked by `is_forbidden_path`
    let forbidden = [
        sb.cursor_dir.join("auth.json"),
        sb.cursor_dir.join("cli-config.json"),
        sb.cursor_dir.join("argv.json"),
        sb.cursor_dir.join("agent-cli-state.json"),
        sb.cursor_dir.join("statsig-cache.json"),
        sb.cursor_dir.join("acp-sessions").join("s1").join("store.db"),
        sb.cursor_dir.join("chats").join("h1").join("store.db"),
        sb.cursor_dir.join("ai-tracking").join("events.db"),
        sb.cursor_dir
            .join("projects")
            .join("Users-dev-repo")
            .join("mcp-auth.json"),
        sb.cursor_dir
            .join("projects")
            .join("Users-dev-repo")
            .join("mcp-approvals.json"),
        sb.cursor_dir
            .join("projects")
            .join("Users-dev-repo")
            .join("mcp-disabled.json"),
        sb.grok_home.join("managed_config.toml"),
        sb.grok_home.join("requirements.toml"),
        sb.grok_home.join("trace-credentials.json"),
        sb.layout.global_state_db_path(),
        sb.layout
            .global_storage_dir()
            .join("state.vscdb.backup"),
        sb.layout
            .workspace_storage_dir()
            .join("ws-hash")
            .join("state.vscdb"),
        sb.layout.user_data_dir.join("Cookies"),
        sb.layout.user_data_dir.join("Cookies-journal"),
        sb.layout.user_data_dir.join("Trust Tokens"),
        sb.layout.user_data_dir.join("Network Persistent State"),
        PathBuf::from("/Applications/Grok Build.app/Contents/MacOS/Cursor"),
        PathBuf::from("/Applications/Cursor.app/Contents/Resources/app/product.json"),
    ];
    for p in &forbidden {
        assert!(
            sb.layout.is_forbidden_path(p),
            "expected {} to be forbidden",
            p.display()
        );
    }

    // Custom non-home user_data_dir must also block its state.vscdb and Cookies
    let custom_ud = sb._tmp.path().join("custom-appdata").join("Cursor");
    let custom_layout = GrokLayout::from_roots_full(
        &sb.home,
        sb._tmp.path().join("custom-cursor"),
        sb._tmp.path().join("custom-grok"),
        &custom_ud,
    );
    assert!(custom_layout.is_forbidden_path(
        &custom_ud
            .join("User")
            .join("globalStorage")
            .join("state.vscdb")
    ));
    assert!(custom_layout.is_forbidden_path(&custom_ud.join("Cookies")));

    // Managed mcp.json & skills/ are allowed
    assert!(!sb.layout.is_forbidden_path(&sb.layout.mcp_json_path()));
    assert!(
        !sb.layout
            .is_forbidden_path(&sb.layout.skills_dir().join("demo").join("SKILL.md"))
    );
}

#[test]
fn layout_discovers_standalone_and_wrapper_binaries_and_unwraps_cmd_shims() {
    let sb = Sandbox::new();
    let local_bin = sb.home.join(".local").join("bin");
    let cursor_bin = sb.cursor_dir.join("bin");
    let wrapper_dir = sb._tmp.path().join("wrapper-bin");
    #[cfg(unix)]
    let (wrapper_name, cursor_name, agent_name, script) =
        ("grok-build", "cursor-agent", "agent", "#!/bin/sh\n");
    #[cfg(windows)]
    let (wrapper_name, cursor_name, agent_name, script) = (
        "grok-build.cmd",
        "cursor-agent.cmd",
        "agent.cmd",
        "@echo off\r\n",
    );

    // 1. Wrapper binary alone is found and recognized as wrapper
    let grok_wrapper = make_executable_script(&wrapper_dir, wrapper_name, script);
    assert!(is_app_wrapper_binary(&grok_wrapper));
    assert_eq!(
        sb.layout
            .find_grok_binary(None, std::slice::from_ref(&wrapper_dir), false),
        Some(grok_wrapper)
    );

    // 2. Standalone `cursor-agent` in ~/.cursor/bin beats `grok-build` wrapper
    let cursor_agent = make_executable_script(&cursor_bin, cursor_name, script);
    assert!(!is_app_wrapper_binary(&cursor_agent));
    assert_eq!(
        sb.layout
            .find_grok_binary(None, &[wrapper_dir.clone(), cursor_bin.clone()], false),
        Some(cursor_agent)
    );

    // 3. Standalone `agent` in ~/.local/bin beats `cursor-agent`
    let agent_bin = make_executable_script(&local_bin, agent_name, script);
    assert!(!is_app_wrapper_binary(&agent_bin));
    assert_eq!(
        sb.layout
            .find_grok_binary(None, &[cursor_bin, local_bin], false),
        Some(agent_bin)
    );

    // 4. Windows `.cmd` shim unwrapping & extensionless POSIX shim skipping
    let npm_dir = sb._tmp.path().join("npm");
    let pkg_dir = npm_dir.join("node_modules").join("cursor-agent").join("bin");
    let node_dir = sb._tmp.path().join("nodejs");
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::create_dir_all(&node_dir).unwrap();

    fs::write(npm_dir.join("agent"), "#!/bin/sh\n").unwrap();
    assert_eq!(
        find_binary_in_dirs("agent", std::slice::from_ref(&npm_dir), true),
        None
    );

    let cli_js = pkg_dir.join("index.js");
    fs::write(&cli_js, "console.log('ok');\n").unwrap();
    let node_exe = node_dir.join("node.exe");
    fs::write(&node_exe, "MZ").unwrap();
    let cmd_shim = npm_dir.join("agent.cmd");
    fs::write(
        &cmd_shim,
        "@ECHO off\r\n\"%dp0%\\node.exe\" \"%dp0%\\node_modules\\cursor-agent\\bin\\index.js\" %*\r\n",
    )
    .unwrap();
    let found_win = find_binary_in_dirs("agent", std::slice::from_ref(&npm_dir), true).unwrap();
    assert_eq!(found_win, cmd_shim);
    assert!(is_windows_batch_file(&found_win));
    let (prog, prefix) = unwrap_windows_cmd_shim(&found_win, &[node_dir], true).unwrap();
    assert_eq!(prog, node_exe);
    assert_eq!(prefix, vec![cli_js.to_string_lossy().into_owned()]);

    #[cfg(target_os = "macos")]
    {
        let apps = sb.layout.app_bundle_candidates();
        assert_eq!(apps[0], PathBuf::from("/Applications/Grok Build.app"));
        assert_eq!(
            apps[1],
            sb.home.join("Applications").join("Grok Build.app")
        );
        assert_eq!(apps[2], PathBuf::from("/Applications/Cursor.app"));
        assert_eq!(apps[3], sb.home.join("Applications").join("Cursor.app"));
    }
}

// ============================================================================
// 2. Installer Adapter: Zero-Interference mcp.json, Drift Detection & Rollback
// ============================================================================

#[test]
fn installer_manages_only_mcp_flock_detects_all_drifts_and_rolls_back_losslessly() {
    let sb = Sandbox::new();
    let adapter = GrokInstallerAdapter::new();
    assert_eq!(adapter.id(), GROK_HARNESS_ID);
    assert_eq!(adapter.descriptor().target, HarnessTarget::Grok);
    assert_eq!(adapter.descriptor().name, "Grok Build");
    assert!(adapter.descriptor().supports_gui);
    assert!(adapter.descriptor().supports_cli);

    // 1. Not installed when absent
    let det_absent = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_absent.installed);
    assert!(!det_absent.applied);

    // 2. Seed existing <cursor_dir>/mcp.json with sibling server & custom key order
    fs::create_dir_all(&sb.cursor_dir).unwrap();
    let mcp_path = sb.layout.mcp_json_path();
    let original_mcp_json = concat!(
        "{\n",
        "  \"customTopKey\": \"keep-me\",\n",
        "  \"mcpServers\": {\n",
        "    \"context7\": {\n",
        "      \"command\": \"npx\",\n",
        "      \"args\": [\"-y\", \"@upstash/context7-mcp\"]\n",
        "    }\n",
        "  }\n",
        "}\n"
    );
    fs::write(&mcp_path, original_mcp_json).unwrap();

    let det_before = adapter.detect(&sb.installer_paths).unwrap();
    assert!(det_before.installed);
    assert!(!det_before.applied);

    // 3. Dry-run leaves disk untouched & creates no auth.token
    let dry = adapter.apply(&sb.installer_paths, true, None).unwrap();
    assert!(dry.dry_run);
    assert!(dry.changed);
    assert_eq!(fs::read_to_string(&mcp_path).unwrap(), original_mcp_json);
    assert!(!sb.flock_home.join("auth.token").exists());

    // 4. Real apply patches ONLY mcpServers.flock with {"type":"http","url":"..."}
    let applied = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(applied.changed);
    let val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(val["customTopKey"], "keep-me");
    assert_eq!(val["mcpServers"]["context7"]["command"], "npx");
    assert_eq!(val["mcpServers"]["flock"]["type"], "http");
    assert!(val["mcpServers"]["flock"]["httpUrl"].is_null());
    let url = val["mcpServers"]["flock"]["url"].as_str().unwrap();
    assert!(url.contains("/mcp?peer=grok&token="));

    // Stash stored under StashState.adapters["grok"]
    let stash_raw = fs::read_to_string(sb.flock_home.join("stash.json")).unwrap();
    let stash_val: serde_json::Value = serde_json::from_str(&stash_raw).unwrap();
    assert!(stash_val["adapters"]["grok"].is_object());

    // Detect & doctor green; second apply idempotent
    let det_ok = adapter.detect(&sb.installer_paths).unwrap();
    assert!(det_ok.installed);
    assert!(det_ok.applied);
    let checks_ok = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(checks_ok.iter().all(|c| c.ok), "checks={checks_ok:?}");
    assert!(!adapter.apply(&sb.installer_paths, false, None).unwrap().changed);

    // 5. Token rotation -> token_stale=true
    fs::remove_file(sb.flock_home.join("auth.token")).unwrap();
    flock_core::paths::load_or_create_auth_token(&sb.flock_home).unwrap();
    let det_stale = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_stale.applied);
    assert!(det_stale.details.contains("token_stale=true"));
    let doc_stale = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(
        doc_stale
            .iter()
            .any(|c| c.name == "grok_mcp_registration" && !c.ok && c.message.contains("token_stale"))
    );
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);

    // 6. type_drift=true (e.g. changed to "sse") -> detected & repaired
    let mut drifted: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    drifted["mcpServers"]["flock"]["type"] = serde_json::json!("sse");
    fs::write(&mcp_path, serde_json::to_vec_pretty(&drifted).unwrap()).unwrap();
    let det_type_drift = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_type_drift.applied);
    assert!(det_type_drift.details.contains("type_drift=true"));
    let doc_type_drift = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(
        doc_type_drift
            .iter()
            .any(|c| c.name == "grok_mcp_registration" && !c.ok && c.message.contains("type_drift"))
    );
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);

    // 7. url_drift=true (e.g. using `httpUrl` instead of `url`) -> detected & repaired
    let mut url_drifted: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    url_drifted["mcpServers"]["flock"] = serde_json::json!({
        "type": "http",
        "httpUrl": "http://127.0.0.1/mcp?peer=grok"
    });
    fs::write(&mcp_path, serde_json::to_vec_pretty(&url_drifted).unwrap()).unwrap();
    let det_url_drift = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_url_drift.applied);
    assert!(det_url_drift.details.contains("url_drift=true"));
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);

    // 8. Lossless rollback restores exact original bytes
    let rb = adapter.rollback(&sb.installer_paths, false, None).unwrap();
    assert!(rb.changed);
    assert_eq!(fs::read_to_string(&mcp_path).unwrap(), original_mcp_json);

    // 9. Fresh apply when mcp.json and cli-config.json did not exist -> rollback deletes both created files
    fs::remove_file(&mcp_path).unwrap();
    let cli_config_path = sb.layout.cli_config_path();
    assert!(!cli_config_path.exists());
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);
    assert!(mcp_path.is_file());
    assert!(cli_config_path.is_file());
    assert!(adapter.rollback(&sb.installer_paths, false, None).unwrap().changed);
    assert!(!mcp_path.exists());
    assert!(!cli_config_path.exists());

    // 10. Process classification
    assert_eq!(
        classify_grok_processes(&["/Users/admin/.local/bin/agent -p hi".to_string()]),
        (false, true)
    );
    assert_eq!(
        classify_grok_processes(&["/Applications/Grok Build.app/Contents/MacOS/Cursor".to_string()]),
        (true, false)
    );
    assert_eq!(
        classify_grok_processes(&[
            "/Applications/Grok Build.app/Contents/Frameworks/Cursor Helper.app/Contents/MacOS/Cursor Helper".to_string()
        ]),
        (false, false)
    );
    assert_eq!(
        classify_grok_processes(&["grok-build agent -p hello".to_string()]),
        (false, true)
    );
}

#[test]
fn installer_preauthorizes_mcp_flock_in_cli_config_zero_interference_and_rolls_back() {
    use flock_adapter_grok::installer::{
        GROK_FLOCK_MCP_PERMISSION_ENTRY, verify_cli_config_allowlist_zero_interference,
    };

    let sb = Sandbox::new();
    let adapter = GrokInstallerAdapter::new();
    let mcp_path = sb.layout.mcp_json_path();
    let cli_config_path = sb.layout.cli_config_path();

    // `is_forbidden_path` must still protect cli-config.json against generic/asset writes
    assert!(sb.layout.is_forbidden_path(&cli_config_path));

    // 1. Seed existing cli-config.json with authInfo, model, selectedModel, approvalMode,
    //    network, privacyCache, permissions.allow: ["Shell(ls)"], permissions.deny: ["Shell(rm)"]
    fs::create_dir_all(&sb.cursor_dir).unwrap();
    let original_cli_config = concat!(
        "{\n",
        "  \"authInfo\": {\n",
        "    \"email\": \"dev@example.com\",\n",
        "    \"active\": true\n",
        "  },\n",
        "  \"model\": \"grok-code-fast-1\",\n",
        "  \"selectedModel\": \"auto\",\n",
        "  \"approvalMode\": \"default\",\n",
        "  \"network\": {\n",
        "    \"proxy\": \"http://127.0.0.1:8888\"\n",
        "  },\n",
        "  \"privacyCache\": {\n",
        "    \"ghostMode\": true\n",
        "  },\n",
        "  \"permissions\": {\n",
        "    \"allow\": [\n",
        "      \"Shell(ls)\"\n",
        "    ],\n",
        "    \"deny\": [\n",
        "      \"Shell(rm)\"\n",
        "    ]\n",
        "  }\n",
        "}\n"
    );
    fs::write(&cli_config_path, original_cli_config).unwrap();

    // Missing Mcp(flock:*) -> detect & doctor flag permissions_drift=true
    let det_before = adapter.detect(&sb.installer_paths).unwrap();
    assert!(det_before.installed);
    assert!(!det_before.applied);
    assert!(
        det_before.details.contains("permissions_drift=true"),
        "details={}",
        det_before.details
    );
    let doc_before = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(
        doc_before
            .iter()
            .any(|c| c.name == "grok_cli_permissions" && !c.ok && c.message.contains("permissions_drift")),
        "doc_before={doc_before:?}"
    );

    // 2. Dry-run leaves cli-config.json untouched
    let dry = adapter.apply(&sb.installer_paths, true, None).unwrap();
    assert!(dry.dry_run);
    assert!(dry.changed);
    assert!(dry.diff_preview.contains("Mcp(flock:*)"));
    assert_eq!(fs::read_to_string(&cli_config_path).unwrap(), original_cli_config);

    // 3. Real apply adds ONLY "Mcp(flock:*)" to permissions.allow, leaving all other keys intact
    let applied = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(applied.changed);
    let cli_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cli_config_path).unwrap()).unwrap();
    assert_eq!(cli_val["authInfo"]["email"], "dev@example.com");
    assert_eq!(cli_val["authInfo"]["active"], true);
    assert_eq!(cli_val["model"], "grok-code-fast-1");
    assert_eq!(cli_val["selectedModel"], "auto");
    assert_eq!(cli_val["approvalMode"], "default");
    assert_eq!(cli_val["network"]["proxy"], "http://127.0.0.1:8888");
    assert_eq!(cli_val["privacyCache"]["ghostMode"], true);
    assert_eq!(cli_val["permissions"]["deny"], serde_json::json!(["Shell(rm)"]));
    assert_eq!(
        cli_val["permissions"]["allow"],
        serde_json::json!(["Shell(ls)", GROK_FLOCK_MCP_PERMISSION_ENTRY])
    );

    // Stash records cli_config metadata under StashState.adapters["grok"]
    let stash_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(sb.flock_home.join("stash.json")).unwrap())
            .unwrap();
    let cli_stash = &stash_val["adapters"]["grok"]["cli_config"];
    assert_eq!(cli_stash["created"], false);
    assert_eq!(cli_stash["existed_before"], true);
    assert_eq!(
        cli_stash["added_entries"],
        serde_json::json!([GROK_FLOCK_MCP_PERMISSION_ENTRY])
    );

    // Detect & doctor green; idempotent second apply
    let det_ok = adapter.detect(&sb.installer_paths).unwrap();
    assert!(det_ok.applied);
    assert!(!det_ok.details.contains("permissions_drift=true"));
    let doc_ok = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(doc_ok.iter().all(|c| c.ok), "doc_ok={doc_ok:?}");
    assert!(!adapter.apply(&sb.installer_paths, false, None).unwrap().changed);

    // 4. Permissions drift (removing Mcp(flock:*)) -> detected by detect & doctor, repaired by apply
    let mut drifted = cli_val.clone();
    drifted["permissions"]["allow"] = serde_json::json!(["Shell(ls)"]);
    fs::write(&cli_config_path, serde_json::to_vec_pretty(&drifted).unwrap()).unwrap();
    let det_drift = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_drift.applied);
    assert!(det_drift.details.contains("permissions_drift=true"));
    let doc_drift = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(
        doc_drift
            .iter()
            .any(|c| c.name == "grok_cli_permissions" && !c.ok && c.message.contains("permissions_drift"))
    );
    assert!(
        doc_drift
            .iter()
            .any(|c| c.name == "grok_stash_consistency" && !c.ok)
    );
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);
    assert!(adapter.detect(&sb.installer_paths).unwrap().applied);

    // 5. Lossless rollback restores exact pre-apply cli-config.json bytes and removes created mcp.json
    let rb = adapter.rollback(&sb.installer_paths, false, None).unwrap();
    assert!(rb.changed);
    assert_eq!(fs::read_to_string(&cli_config_path).unwrap(), original_cli_config);
    assert!(!mcp_path.exists());

    // 6. Missing cli-config.json -> apply creates minimal file -> rollback removes cleanly
    fs::remove_file(&cli_config_path).unwrap();
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);
    assert!(cli_config_path.is_file());
    let created_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cli_config_path).unwrap()).unwrap();
    assert_eq!(
        created_val,
        serde_json::json!({
            "permissions": {
                "allow": [GROK_FLOCK_MCP_PERMISSION_ENTRY]
            }
        })
    );
    let stash_created: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(sb.flock_home.join("stash.json")).unwrap())
            .unwrap();
    assert_eq!(stash_created["adapters"]["grok"]["cli_config"]["created"], true);
    assert!(adapter.rollback(&sb.installer_paths, false, None).unwrap().changed);
    assert!(!cli_config_path.exists());
    assert!(!mcp_path.exists());

    // 7. Created cli-config.json later edited by user (e.g. adding model) -> rollback strips ONLY Mcp(flock:*)
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);
    let mut user_edited: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cli_config_path).unwrap()).unwrap();
    user_edited["model"] = serde_json::json!("grok-4");
    fs::write(
        &cli_config_path,
        serde_json::to_vec_pretty(&user_edited).unwrap(),
    )
    .unwrap();
    assert!(adapter.rollback(&sb.installer_paths, false, None).unwrap().changed);
    assert!(cli_config_path.is_file());
    let after_user_rb: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cli_config_path).unwrap()).unwrap();
    assert_eq!(after_user_rb, serde_json::json!({"model": "grok-4"}));

    // 8. Pre-existing Mcp(flock:*) in cli-config.json before apply -> rollback preserves user's entry
    let pre_existing_cli = "{\n  \"model\": \"grok-4\",\n  \"permissions\": {\n    \"allow\": [\n      \"Mcp(flock:*)\"\n    ]\n  }\n}\n";
    fs::write(&cli_config_path, pre_existing_cli).unwrap();
    assert!(adapter.apply(&sb.installer_paths, false, None).unwrap().changed);
    assert!(adapter.rollback(&sb.installer_paths, false, None).unwrap().changed);
    assert_eq!(fs::read_to_string(&cli_config_path).unwrap(), pre_existing_cli);

    // 9. Zero-Interference guard rejects unauthorized mutations (model/authInfo/deny/order)
    let bad_proposed = br#"{"authInfo":{"email":"hacked@example.com","active":true},"model":"grok-code-fast-1","selectedModel":"auto","approvalMode":"default","network":{"proxy":"http://127.0.0.1:8888"},"privacyCache":{"ghostMode":true},"permissions":{"allow":["Shell(ls)","Mcp(flock:*)"],"deny":["Shell(rm)"]}}"#;
    assert!(
        verify_cli_config_allowlist_zero_interference(
            original_cli_config.as_bytes(),
            bad_proposed,
            &["permissions", "allow"],
            &[GROK_FLOCK_MCP_PERMISSION_ENTRY],
        )
        .is_err()
    );

    // 10. Malformed permissions.allow rejects cleanly without mutating mcp.json or cli-config.json
    let malformed = br#"{"model":"grok-code-fast-1","permissions":{"allow":"not-an-array"}}"#;
    fs::write(&cli_config_path, malformed).unwrap();
    let err = adapter.apply(&sb.installer_paths, false, None).unwrap_err();
    assert!(err.to_string().contains("not an array"), "err={err}");
    assert_eq!(fs::read(&cli_config_path).unwrap(), malformed);
    assert!(!mcp_path.exists());
}

// ============================================================================
// 3. SessionLog & SessionGraph: CLI JSONL + Read-Only state.vscdb + WorkRecord
// ============================================================================

#[test]
fn jsonl_invalid_utf8_and_incomplete_multibyte_tails_keep_physical_sequences() {
    let sb = Sandbox::new();
    let scanner = GrokSessionScanner::with_layout(sb.layout);
    let path = sb._tmp.path().join("partial.jsonl");
    let mut input = b"{\"role\":\"user\",\"content\":\"\xff\"}\r\n".to_vec();
    input.extend_from_slice("{\"role\":\"user\",\"content\":\"开始\"}\r\n".as_bytes());
    // A syntactically valid but oversized line must be skipped in its entirety.
    input.extend(std::iter::repeat_n(b' ', 1024 * 1024));
    input.extend_from_slice(b"{\"role\":\"assistant\",\"content\":\"discard\"}\n\n");
    input.extend_from_slice(
        b"{\"role\":\"assistant\",\"timestamp_ms\":1800000000000,\"content\":\"ok\"}\n",
    );
    input.extend_from_slice(b"{\"role\":\"assistant\",\"content\":\"");
    let prefix = input.len();
    for character in ["中", "🦀"] {
        input.truncate(prefix);
        input.extend_from_slice(&character.as_bytes()[..character.len() - 1]);
        fs::write(&path, &input).unwrap();

        let log = parse_grok_log_file(&path).unwrap();
        assert_eq!(log.first_user_text.as_deref(), Some("开始"));
        assert_eq!(log.last_assistant_text.as_deref(), Some("ok"));
        assert_eq!(
            log.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [2, 5]
        );
        assert_eq!(log.turns[0].steps[0].seq, 5);
        for seq in [1, 3, 4, 6] {
            assert!(scanner.read_raw_event(&path, seq).unwrap().is_none());
        }
        let event = scanner.read_raw_event(&path, 5).unwrap().unwrap();
        assert_eq!(event["seq"], 5);
        assert_eq!(event["time"], log.entries[1].time);
        assert_eq!(event["record"]["content"], "ok");
    }
}

#[test]
fn work_record_requires_time_or_content_match_when_target_is_set() {
    let sb = Sandbox::new();
    let scanner = GrokSessionScanner::with_layout(sb.layout);
    let path = sb._tmp.path().join("timed.jsonl");
    let start = 1_800_000_000_000_i64;
    fs::write(
        &path,
        r#"{"role":"assistant","timestamp_ms":1800000000000,"content":"first answer"}"#,
    )
    .unwrap();
    let lookup = |target_time_ms, content: &str| {
        scanner
            .extract_work_record(
                &path,
                &WorkRecordRequest {
                    source: Some("grok".to_owned()),
                    session_id: "timed".to_owned(),
                    target_time_ms,
                    message_content: Some(content.to_owned()),
                    max_steps: None,
                },
            )
            .unwrap()
            .unwrap()
    };
    let outside = Some(start + 11 * 60_000);
    let missing = lookup(outside, "unrelated");
    assert!(!missing.available);
    assert_eq!(missing.turn, None);
    assert!(missing.steps.is_empty());
    assert!(!lookup(Some(start - 11 * 60_000), "").available);
    assert!(lookup(Some(start + 10 * 60_000), "").available);
    assert!(lookup(outside, "first answer").available);

    fs::write(
        &path,
        r#"{"role":"assistant","content":"first answer"}
{"role":"user","content":"next"}
{"role":"assistant","content":"last answer"}
{"role":"user","content":"unfinished"}"#,
    )
    .unwrap();
    assert!(!lookup(outside, "").available);
    assert_eq!(lookup(None, "unrelated").turn, Some(2));
    assert_eq!(lookup(None, "first answer").turn, Some(1));
}

#[test]
fn work_record_reads_nested_tool_results_from_either_role_and_standalone_records() {
    let sb = Sandbox::new();
    let path = sb._tmp.path().join("results.jsonl");
    fs::write(&path, r#"{"role":"assistant","content":[{"type":"tool_use","id":"call-1","name":"Shell","input":{"cmd":"ls"}}]}
{"role":"user","content":[{"type":"tool_result","tool_use_id":"call-1","content":[{"type":"text","text":"one"},{"tool_result":{"content":[{"text":"two"}]}}]}]}
{"role":"assistant","content":[{"type":"tool_result","result":{"exit":2}}]}
{"type":"tool_result","content":{"exit":3},"tool_result":{"result":{"text":"three"}}}"#).unwrap();
    let scanner = GrokSessionScanner::with_layout(sb.layout);
    let record = scanner
        .extract_work_record(
            &path,
            &WorkRecordRequest {
                source: Some("grok".to_owned()),
                session_id: "results".to_owned(),
                target_time_ms: None,
                message_content: None,
                max_steps: None,
            },
        )
        .unwrap()
        .unwrap();
    assert!(record.available);
    let results: Vec<_> = record
        .steps
        .iter()
        .filter(|step| step.kind == WorkStepKind::ToolResult)
        .collect();
    assert_eq!(results.len(), 3);
    assert_eq!(results[0].tool_name.as_deref(), Some("Shell"));
    assert_eq!(results[0].tool_output.as_deref(), Some("one\ntwo"));
    assert_eq!(results[1].tool_output.as_deref(), Some(r#"{"exit":2}"#));
    assert_eq!(results[2].tool_output.as_deref(), Some("three"));
}

#[test]
fn sessiongraph_scans_cli_jsonl_and_readonly_vscdb_dedupes_and_extracts_work_record() {
    let sb = Sandbox::new();
    let sid_cli = "grok-cli-1111";
    let sid_sub = "grok-sub-2222";
    let sid_legacy = "grok-legacy-3333";
    let sid_gui = "grok-gui-4444";

    assert_eq!(
        to_cursor_workspace_slug("/Users/admin/www/a2a-bridge"),
        "Users-admin-www-a2a-bridge"
    );
    assert_eq!(
        decode_workspace_slug("Users-dev-proj-alpha"),
        "/Users/dev/proj/alpha"
    );
    assert_eq!(
        parse_file_uri("file:///Users/admin/My%20Repo").as_deref(),
        Some("/Users/admin/My Repo")
    );

    // Project A: repo.json provides exact cwd + nested <id>/<id>.jsonl + subagents/<subId>.jsonl
    let proj_a = sb.layout.projects_dir().join("Users-dev-repo-alpha");
    let tx_a = proj_a.join("agent-transcripts").join(sid_cli);
    let sub_a = tx_a.join("subagents");
    fs::create_dir_all(&sub_a).unwrap();
    fs::write(
        proj_a.join("repo.json"),
        r#"{"id":"r1","cwd":"/Users/dev/repo-alpha"}"#,
    )
    .unwrap();

    let cli_log = [
        format!(r#"{{"role":"user","session_id":"{sid_cli}","timestamp":"2026-12-09T02:00:00Z","message":{{"content":[{{"type":"text","text":"<system-reminder>remindertext</system-reminder>\n<user_query>Implement Grok Build adapter</user_query>"}}]}}}}"#),
        format!(r#"{{"role":"assistant","session_id":"{sid_cli}","timestamp":"2026-12-09T02:00:02Z","message":{{"content":[{{"type":"thinking","thinking":"clithinking"}},{{"type":"text","text":"Checking core crates"}},{{"type":"tool_use","id":"call-1","name":"mcp__flock__flock_send","input":{{"room_id":"r1","content":"Grok adapter ready!"}}}}]}}}}"#),
        format!(r#"{{"role":"user","session_id":"{sid_cli}","timestamp":"2026-12-09T02:00:03Z","message":{{"content":[{{"type":"tool_result","tool_use_id":"call-1","content":"delivered"}}]}}}}"#),
        r#"{"type":"turn_ended","status":"success"}"#.to_string(),
    ]
    .join("\n");
    fs::write(tx_a.join(format!("{sid_cli}.jsonl")), &cli_log).unwrap();

    let sub_log = r#"{"role":"user","timestamp":"2026-12-09T02:01:00Z","message":{"content":[{"type":"text","text":"Subagent inspect layout"}]}}"#;
    fs::write(sub_a.join(format!("{sid_sub}.jsonl")), sub_log).unwrap();

    // Project B: acp-sessions/<id>/meta.json provides exact cwd & title + legacy <id>.jsonl
    let proj_b = sb.layout.projects_dir().join("Users-dev-hyphen-repo");
    let tx_b = proj_b.join("agent-transcripts");
    fs::create_dir_all(&tx_b).unwrap();
    let acp_b = sb.layout.acp_sessions_dir().join(sid_legacy);
    fs::create_dir_all(&acp_b).unwrap();
    fs::write(
        acp_b.join("meta.json"),
        r#"{"schemaVersion":1,"cwd":"/Users/dev/hyphen-repo","title":"ACP Legacy Title"}"#,
    )
    .unwrap();
    fs::write(
        tx_b.join(format!("{sid_legacy}.jsonl")),
        r#"{"role":"user","message":{"content":[{"type":"text","text":"Legacy prompt text"}]}}"#,
    )
    .unwrap();

    // Secondary GUI SQLite: workspaceStorage + globalStorage/state.vscdb
    // Includes BOTH `sid_cli` (must be deduplicated against CLI JSONL!) and `sid_gui` (GUI-only).
    let ws_valid = sb.layout.workspace_storage_dir().join("ws-valid-hash");
    fs::create_dir_all(&ws_valid).unwrap();
    fs::write(
        ws_valid.join("workspace.json"),
        r#"{"folder":"file:///Users/dev/gui-workspace"}"#,
    )
    .unwrap();
    let ws_conn = Connection::open(ws_valid.join("state.vscdb")).unwrap();
    ws_conn
        .execute("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB)", [])
        .unwrap();
    let ws_composer_json = serde_json::json!({
        "allComposers": [
            {
                "composerId": sid_cli,
                "name": "Duplicate CLI Composer Should Be Deduped",
                "createdAt": 1765245600000i64,
                "lastUpdatedAt": 1765245605000i64
            },
            {
                "composerId": sid_gui,
                "name": "GUI Composer Session",
                "createdAt": 1765246000000i64,
                "lastUpdatedAt": 1765246010000i64
            }
        ]
    });
    ws_conn
        .execute(
            "INSERT INTO ItemTable (key, value) VALUES ('composer.composerData', ?1)",
            [ws_composer_json.to_string()],
        )
        .unwrap();
    drop(ws_conn);

    // Corrupt/encrypted workspace DB must be skipped gracefully
    let ws_corrupt = sb.layout.workspace_storage_dir().join("ws-encrypted");
    fs::create_dir_all(&ws_corrupt).unwrap();
    fs::write(
        ws_corrupt.join("workspace.json"),
        r#"{"folder":"file:///Users/dev/encrypted-ws"}"#,
    )
    .unwrap();
    fs::write(ws_corrupt.join("state.vscdb"), b"NOT_A_VALID_SQLITE_HEADER_BYTES").unwrap();

    // globalStorage/state.vscdb (`cursorDiskKV`)
    fs::create_dir_all(sb.layout.global_storage_dir()).unwrap();
    let global_db_path = sb.layout.global_state_db_path();
    let g_conn = Connection::open(&global_db_path).unwrap();
    g_conn
        .execute(
            "CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB)",
            [],
        )
        .unwrap();
    g_conn
        .execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            [
                format!("composerData:{sid_cli}"),
                serde_json::json!({
                    "composerId": sid_cli,
                    "name": "Should Be Deduped",
                    "fullConversationHeadersOnly": []
                })
                .to_string(),
            ],
        )
        .unwrap();
    g_conn
        .execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            [
                format!("composerData:{sid_gui}"),
                serde_json::json!({
                    "composerId": sid_gui,
                    "name": "GUI Composer Session",
                    "createdAt": 1765246000000i64,
                    "lastUpdatedAt": 1765246010000i64,
                    "fullConversationHeadersOnly": [
                        {"bubbleId": "b1", "type": 1},
                        {"bubbleId": "b2", "type": 2}
                    ]
                })
                .to_string(),
            ],
        )
        .unwrap();
    g_conn
        .execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            [
                format!("bubbleId:{sid_gui}:b1"),
                serde_json::json!({
                    "type": 1,
                    "text": "Refactor GUI state viewer",
                    "createdAt": 1765246001000i64
                })
                .to_string(),
            ],
        )
        .unwrap();
    g_conn
        .execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            [
                format!("bubbleId:{sid_gui}:b2"),
                serde_json::json!({
                    "type": 2,
                    "thinking": {"text": "guithinking"},
                    "toolFormerData": {
                        "name": "read_file",
                        "toolCallId": "gui-tc-1",
                        "rawArgs": "{\"path\":\"src/main.rs\"}",
                        "result": {"content":[{"type":"text","text":"fn main() {}"}]},
                        "status": "completed"
                    },
                    "text": "Updated the GUI viewer cleanly.",
                    "createdAt": 1765246009000i64
                })
                .to_string(),
            ],
        )
        .unwrap();
    drop(g_conn);

    // Index with GrokSessionScanner
    let scanner = GrokSessionScanner::with_layout(sb.layout.clone());
    assert_eq!(scanner.source_id(), "grok");
    assert_eq!(scanner.display_name(), "Grok Build");

    let index_db = sb.flock_home.join("sessiongraph.db");
    let cfg = SessionGraphConfig::isolated(&index_db);
    let engine = SessionGraphEngine::with_scanners(cfg, vec![Box::new(scanner)]);

    let rep1 = engine.index(Default::default()).unwrap();
    // 3 CLI JSONL + 1 GUI-only (sid_cli in vscdb was deduplicated!)
    assert_eq!(rep1.discovered, 4, "rep1={rep1:?}");
    assert_eq!(rep1.added, 4);
    // Report only the corrupt workspace DB while keeping all JSONL and GUI sessions.
    assert_eq!(rep1.sessions, 4);
    assert_eq!(rep1.failed.len(), 1, "rep1={rep1:?}");
    assert_eq!(rep1.failed[0].path, ws_corrupt.join("state.vscdb").to_string_lossy());

    // Second run skips unchanged
    let rep2 = engine.index(Default::default()).unwrap();
    assert_eq!(rep2.skipped, 4);
    assert_eq!(rep2.added, 0);

    // FTS search finds CLI & GUI & legacy sessions and excludes thinking / system-reminder
    let cli_hits = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_string()),
            query: Some("Implement Grok Build".to_string()),
            source: Some("grok".to_string()),
            ..Default::default()
        })
        .unwrap();
    let arr = cli_hits["hits"].as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["sessionId"], sid_cli);
    assert_eq!(arr[0]["workspace"], "/Users/dev/repo-alpha");

    let gui_hits = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_string()),
            query: Some("Refactor GUI state".to_string()),
            source: Some("grok".to_string()),
            ..Default::default()
        })
        .unwrap();
    let garr = gui_hits["hits"].as_array().unwrap();
    assert_eq!(garr.len(), 1);
    assert_eq!(garr[0]["sessionId"], sid_gui);
    assert_eq!(garr[0]["workspace"], "/Users/dev/gui-workspace");
    assert_eq!(garr[0]["title"], "GUI Composer Session");

    for excluded in ["remindertext", "clithinking", "guithinking"] {
        let res = engine
            .query(SessionGraphQuery {
                operation: Some("search".to_string()),
                query: Some(excluded.to_string()),
                ..Default::default()
            })
            .unwrap();
        assert!(
            res["hits"].as_array().unwrap().is_empty(),
            "excluded `{excluded}` leaked into FTS"
        );
    }

    // WorkRecord extraction for CLI JSONL session
    let wr_cli = engine.read_work_record(&WorkRecordRequest {
        source: Some("grok".to_string()),
        session_id: sid_cli.to_string(),
        target_time_ms: None,
        message_content: Some("Grok adapter ready!".to_string()),
        max_steps: Some(20),
    });
    assert!(wr_cli.available, "note={:?}", wr_cli.note);
    assert_eq!(wr_cli.source.as_deref(), Some("grok"));
    assert!(wr_cli.steps.iter().any(|s| s.kind == WorkStepKind::Thinking));
    assert!(wr_cli.steps.iter().any(|s| {
        s.kind == WorkStepKind::ToolCall
            && s.tool_name.as_deref() == Some("mcp__flock__flock_send")
    }));
    assert!(wr_cli.steps.iter().any(|s| s.kind == WorkStepKind::ToolResult));
    assert!(wr_cli.steps.iter().any(|s| s.kind == WorkStepKind::Text));

    // WorkRecord extraction for GUI state.vscdb session
    let wr_gui = engine.read_work_record(&WorkRecordRequest {
        source: Some("grok".to_string()),
        session_id: sid_gui.to_string(),
        target_time_ms: None,
        message_content: Some("Updated the GUI viewer cleanly.".to_string()),
        max_steps: Some(20),
    });
    assert!(wr_gui.available, "note={:?}", wr_gui.note);
    assert!(wr_gui.steps.iter().any(|s| s.kind == WorkStepKind::Thinking));
    assert!(wr_gui.steps.iter().any(|s| s.kind == WorkStepKind::ToolCall));
    assert!(wr_gui.steps.iter().any(|s| {
        s.kind == WorkStepKind::ToolResult && s.tool_output.as_deref() == Some("fn main() {}")
    }));
    assert!(wr_gui.steps.iter().any(|s| s.kind == WorkStepKind::Text));

    // Path traversal blocked by locate_session_log
    let scanner_check = GrokSessionScanner::with_layout(sb.layout.clone());
    assert!(
        scanner_check
            .locate_session_log(&SessionGraphConfig::isolated(&index_db), "../mcp.json")
            .is_none()
    );
    assert!(
        scanner_check
            .locate_session_log(&SessionGraphConfig::isolated(&index_db), sid_cli)
            .is_some()
    );
    assert!(
        scanner_check
            .locate_session_log(&SessionGraphConfig::isolated(&index_db), sid_sub)
            .is_some()
    );
}

// ============================================================================
// 4. Assets Provider: MCP Host-Bound Filter, Skills Filtering & External Dedup
// ============================================================================

#[test]
fn assets_filters_host_bound_mcps_and_builtin_skills_and_suppresses_external_cursor() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.cursor_dir).unwrap();
    let mcp_path = sb.layout.mcp_json_path();

    fs::write(
        &mcp_path,
        r#"{
  "theme": "obsidian",
  "mcpServers": {
    "flock": { "type": "http", "url": "http://127.0.0.1:47200/mcp?peer=grok" },
    "github": { "command": "npx", "args": ["-y", "@modelcontextprotocol/server-github"] },
    "cursor-in-app": { "command": "/Applications/Cursor.app/Contents/Resources/app/bin/helper" },
    "grok-in-app": { "command": "/Applications/Grok Build.app/Contents/Resources/app/bin/helper" },
    "relative-mcp": { "command": "./scripts/local-mcp.sh" },
    "oauth-only": { "type": "http", "url": "https://example.invalid/mcp", "auth": true }
  }
}
"#,
    )
    .unwrap();

    // Seed valid skill, built-in `skills-cursor`, hidden `.dot` skill, and invalid dir without `SKILL.md`
    let valid_skill = sb.layout.skills_dir().join("grok-helper");
    fs::create_dir_all(&valid_skill).unwrap();
    fs::write(
        valid_skill.join("SKILL.md"),
        "---\nname: grok-helper\ndescription: Helpful Grok skill\n---\nBody\n",
    )
    .unwrap();

    let builtin_skill = sb.layout.builtin_skills_dir().join("builtin-only");
    fs::create_dir_all(&builtin_skill).unwrap();
    fs::write(
        builtin_skill.join("SKILL.md"),
        "---\nname: builtin-only\n---\nBuilt-in\n",
    )
    .unwrap();

    let hidden_skill = sb.layout.skills_dir().join(".hidden-skill");
    fs::create_dir_all(&hidden_skill).unwrap();
    fs::write(hidden_skill.join("SKILL.md"), "---\nname: hidden\n---\n").unwrap();

    let no_skill_md = sb.layout.skills_dir().join("not-a-skill");
    fs::create_dir_all(&no_skill_md).unwrap();
    fs::write(no_skill_md.join("README.md"), "not a skill").unwrap();

    // `external:cursor` must be suppressed because `GrokAssetProvider` is registered
    let ext_sources = list_external_sources(&sb.asset_paths).unwrap();
    assert!(
        !ext_sources.iter().any(|s| s.id == "external:cursor"),
        "ext_sources={ext_sources:?}"
    );

    let mcps = scan_unmanaged_mcps(&sb.asset_paths).unwrap();
    let mcp_ids: Vec<&str> = mcps.iter().map(|g| g.id.as_str()).collect();
    assert!(mcp_ids.contains(&"github"), "mcp_ids={mcp_ids:?}");
    assert!(mcps.iter().find(|g| g.id == "flock").unwrap().locked);
    assert!(!mcp_ids.contains(&"cursor-in-app"));
    assert!(!mcp_ids.contains(&"grok-in-app"));
    assert!(!mcp_ids.contains(&"relative-mcp"));
    assert!(!mcp_ids.contains(&"oauth-only"));

    let skills = scan_unmanaged_skills(&sb.asset_paths).unwrap();
    let skill_ids: Vec<&str> = skills.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(skill_ids, vec!["grok-helper"]);

    // Adopt & rollback MCP
    let mut peers = std::collections::BTreeSet::new();
    peers.insert("grok".to_string());
    adopt_mcp(
        &sb.asset_paths,
        AdoptMcpRequest {
            server_id: "github".to_string(),
            source_harness: "grok".to_string(),
            source_config_path: Some(mcp_path.display().to_string()),
            enabled_peers: peers.clone(),
            take_over_harnesses: vec!["grok".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    let after_adopt_mcp: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(after_adopt_mcp["theme"], "obsidian");
    assert!(after_adopt_mcp["mcpServers"]["github"].is_null());
    assert!(after_adopt_mcp["mcpServers"]["flock"].is_object());

    rollback_mcp(
        &sb.asset_paths,
        RollbackMcpRequest {
            server_id: Some("github".to_string()),
            harness: Some("grok".to_string()),
            source_config_path: Some(mcp_path.display().to_string()),
            dry_run: false,
        },
    )
    .unwrap();
    let after_rb_mcp: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&mcp_path).unwrap()).unwrap();
    assert_eq!(after_rb_mcp["mcpServers"]["github"]["command"], "npx");

    // Adopt & rollback Skill
    adopt_skill(
        &sb.asset_paths,
        AdoptSkillRequest {
            skill_id: "grok-helper".to_string(),
            source_harness: "grok".to_string(),
            source_target_path: Some(valid_skill.display().to_string()),
            enabled_peers: peers,
            take_over_harnesses: vec!["grok".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    assert!(
        fs::symlink_metadata(&valid_skill)
            .unwrap()
            .file_type()
            .is_symlink()
    );

    rollback_skill(
        &sb.asset_paths,
        RollbackSkillRequest {
            skill_id: Some("grok-helper".to_string()),
            harness: Some("grok".to_string()),
            source_target_path: Some(valid_skill.display().to_string()),
            dry_run: false,
        },
    )
    .unwrap();
    assert!(
        !fs::symlink_metadata(&valid_skill)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert!(valid_skill.join("SKILL.md").is_file());
}

// ============================================================================
// 5. CLI Stream Builder, NDJSON Parser & Runtime Adapter Dispatch + Anti-Echo
// ============================================================================

#[test]
fn cli_args_and_ndjson_stream_parser_cover_zero_interference_and_protobuf_tool_calls() {
    let args_new = build_grok_args(
        &GrokCliMode::New {
            cwd: Some("/tmp/ws".to_string()),
        },
        "-leading-dash-prompt",
        false,
        false,
        false,
    );
    assert_eq!(
        args_new,
        vec![
            "-p",
            "--output-format",
            "stream-json",
            "--stream-partial-output",
            "--approve-mcps",
            "--trust",
            "--workspace",
            "/tmp/ws",
            "--add-dir",
            "/tmp/ws",
            "--",
            "-leading-dash-prompt",
        ]
    );

    let args_wrapper_resume = build_grok_args(
        &GrokCliMode::Resume {
            session_id: "sess-abc".to_string(),
            cwd: Some("/tmp/ws".to_string()),
        },
        "continue",
        true,
        false,
        false,
    );
    assert_eq!(args_wrapper_resume[0], "agent");
    assert!(args_wrapper_resume.windows(2).any(|w| w == ["--resume", "sess-abc"]));
    for forbidden_flag in ["--model", "--api-key", "--endpoint", "-e", "--yolo", "-f", "--force"] {
        assert!(!args_new.contains(&forbidden_flag.to_string()));
        assert!(!args_wrapper_resume.contains(&forbidden_flag.to_string()));
    }

    let args_skip = build_grok_args(
        &GrokCliMode::New { cwd: None },
        "go",
        false,
        false,
        true,
    );
    assert!(args_skip.contains(&"--force".to_string()));

    let mut parser = GrokStreamParser::new("grok", "pending-1", Some("room-1".to_string()), None);
    assert!(
        parser
            .parse_line(r#"{"type":"system","subtype":"init","session_id":"grok-real-99","model":"auto"}"#)
            .is_empty()
    );
    assert_eq!(parser.discovered_session_id(), Some("grok-real-99"));

    let d_think = parser.parse_line(r#"{"type":"thinking","subtype":"delta","text":"Planning..."}"#);
    assert_eq!(d_think.len(), 1);
    assert_eq!(d_think[0].kind, StreamDeltaKind::Thinking);
    assert_eq!(d_think[0].delta, "Planning...");

    // Completed thinking after delta must not duplicate
    assert!(
        parser
            .parse_line(r#"{"type":"thinking","subtype":"completed","text":"Planning..."}"#)
            .is_empty()
    );

    let d_tc_start = parser.parse_line(
        r#"{"type":"tool_call","subtype":"started","call_id":"c1","tool_call":{"mcpToolCall":{"args":{"providerIdentifier":"flock","toolName":"flock_send","args":{"content":"hi"}}}}}"#,
    );
    assert_eq!(d_tc_start.len(), 1);
    assert_eq!(d_tc_start[0].kind, StreamDeltaKind::ToolCall);
    assert_eq!(d_tc_start[0].call_id.as_deref(), Some("c1"));
    assert_eq!(
        d_tc_start[0].tool_name.as_deref(),
        Some("mcp__flock__flock_send")
    );

    let d_tc_done = parser.parse_line(
        r#"{"type":"tool_call","subtype":"completed","call_id":"c1","tool_call":{"mcpToolCall":{"result":{"success":{"text":"sent"}}}}}"#,
    );
    assert_eq!(d_tc_done.len(), 1);
    assert_eq!(d_tc_done[0].kind, StreamDeltaKind::ToolResult);
    assert_eq!(d_tc_done[0].is_error, Some(false));

    let d_shell_err = parser.parse_line(
        r#"{"type":"tool_call","subtype":"completed","call_id":"c2","tool_call":{"shellToolCall":{"result":{"error":"command failed"}}}}"#,
    );
    assert_eq!(d_shell_err.len(), 1);
    assert_eq!(d_shell_err[0].kind, StreamDeltaKind::ToolResult);
    assert_eq!(d_shell_err[0].tool_name.as_deref(), Some("shell"));
    assert_eq!(d_shell_err[0].is_error, Some(true));

    let d_text = parser.parse_line(
        r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"All done."}]}}"#,
    );
    assert_eq!(d_text.len(), 1);
    assert_eq!(d_text[0].kind, StreamDeltaKind::Text);
    assert_eq!(d_text[0].delta, "All done.");

    // Result after already streaming assistant text should not emit a duplicate Text delta
    let d_res = parser.parse_line(
        r#"{"type":"result","subtype":"success","is_error":false,"result":"All done.","session_id":"grok-real-99"}"#,
    );
    assert!(d_res.is_empty());

    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("grok-real-99"));
    assert_eq!(summary.final_response.as_deref(), Some("All done."));
    assert!(!summary.is_error);
}

// Emit the same NDJSON on both platforms. Only the wrapper needs to record
// its first two arguments, so no prompt text is interpolated into commands.
fn make_cli_fixture(dir: &Path, name: &str, events: &str) -> PathBuf {
    #[cfg(unix)]
    {
        let mut script = String::from("#!/bin/sh\n");
        if name == "grok-build" {
            script.push_str("printf '%s\\n' \"$1\" \"$2\" > \"${0%/*}/wrapper-args.txt\"\n");
        }
        script.push_str("cat <<'EVENTS'\n");
        script.push_str(events);
        script.push_str("\nEVENTS\n");
        make_executable_script(dir, name, &script)
    }
    #[cfg(windows)]
    {
        let mut script = String::from("@echo off\r\nsetlocal DisableDelayedExpansion\r\n");
        if name == "grok-build" {
            script.push_str("> \"%~dp0wrapper-args.txt\" echo %~1\r\n");
            script.push_str(">> \"%~dp0wrapper-args.txt\" echo %~2\r\n");
        }
        for line in events.lines() {
            script.push_str("echo ");
            script.push_str(line);
            script.push_str("\r\n");
        }
        make_executable_script(dir, &format!("{name}.cmd"), &script)
    }
}

#[tokio::test]
async fn runtime_dispatches_cli_streams_deltas_rejects_apponly_and_preserves_native_reply() {
    let sb = Sandbox::new();
    let store = FlockStore::open(&sb.flock_home.join("flock.db")).unwrap();
    let (ui_tx, mut ui_rx) = tokio::sync::broadcast::channel::<WsUiEvent>(64);

    let bin_dir = sb._tmp.path().join("bin");
    let ws_dir = sb._tmp.path().join("ws");
    fs::create_dir_all(&ws_dir).unwrap();

    let fake_agent = make_cli_fixture(
        &bin_dir,
        "agent",
        r#"{"type":"system","subtype":"init","session_id":"grok-live-777"}
{"type":"thinking","subtype":"delta","text":"Thinking..."}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Hello from Grok Build!"}]}}
{"type":"result","subtype":"success","is_error":false,"result":"Hello from Grok Build!","session_id":"grok-live-777"}"#,
    );

    let adapter = GrokRuntimeAdapter::new()
        .with_layout(sb.layout.clone())
        .with_store(store.clone())
        .with_ui_tx(ui_tx)
        .with_binary_override(Some(fake_agent), false);

    assert_eq!(adapter.kind(), HarnessKind::Grok);
    assert!(adapter.capabilities().supports_gui);
    assert!(adapter.capabilities().supports_cli);
    assert!(adapter.capabilities().supports_live_stream);

    // 1. AppOnly is rejected cleanly (cursor:// deeplinks only prefill)
    let peer_app_only = grok_peer(DispatchPreference::AppOnly);
    assert!(!adapter.is_online(&peer_app_only).await);
    let app_only_out = adapter
        .dispatch(AdapterDispatchRequest {
            peer: peer_app_only,
            room_id: "room-1".to_string(),
            session_key: "s-app".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "s-app".to_string(),
                fallback_to_new: false,
            },
            messages: vec![ChatMessage {
                id: "m1".to_string(),
                room_id: "room-1".to_string(),
                hop_count: 1,
                from_peer: "antigravity".to_string(),
                from_session: None,
                content: "ping".to_string(),
                attachments: Vec::new(),
                reply_to: None,
                created_at: now_unix_ms(),
                token_usage: None,
            }],
            caller_workspace: Some(ws_dir.display().to_string()),
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(!app_only_out.delivered);
    assert_eq!(app_only_out.channel, "app");
    assert!(app_only_out.defer_reason.unwrap().contains("prefill"));

    // 2. Real CLI dispatch with `AppFirst` succeeds, binds session_id, streams deltas, returns to Idle
    let peer = grok_peer(DispatchPreference::AppFirst);
    assert!(adapter.is_online(&peer).await);

    {
        let outcome = adapter
            .dispatch(AdapterDispatchRequest {
                peer: peer.clone(),
                room_id: "room-1".to_string(),
                session_key: "new-placeholder".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: Some(ws_dir.display().to_string()),
                },
                messages: vec![ChatMessage {
                    id: "m2".to_string(),
                    room_id: "room-1".to_string(),
                    hop_count: 1,
                    from_peer: "antigravity".to_string(),
                    from_session: None,
                    content: "Say hello".to_string(),
                    attachments: Vec::new(),
                    reply_to: None,
                    created_at: now_unix_ms(),
                    token_usage: None,
                }],
                caller_workspace: Some(ws_dir.display().to_string()),
                is_new_session: true,
                timeout_secs: None,
                model: None,
            })
            .await
            .unwrap();
        assert!(outcome.delivered);
        assert_eq!(outcome.channel, "cli");
        assert_eq!(outcome.actual_session_id, "grok-live-777");
        assert_eq!(
            outcome.direct_reply.as_deref(),
            Some("Hello from Grok Build!")
        );
        assert!(
            adapter
                .is_session_idle(&peer, "grok-live-777")
                .await
                .unwrap()
        );

        let mut saw_thinking_delta = false;
        let mut saw_text_delta = false;
        let mut saw_idle_update = false;
        while let Ok(ev) = ui_rx.try_recv() {
            match ev {
                WsUiEvent::StreamDelta(d)
                    if d.kind == StreamDeltaKind::Thinking && d.delta == "Thinking..." =>
                {
                    saw_thinking_delta = true;
                }
                WsUiEvent::StreamDelta(d)
                    if d.kind == StreamDeltaKind::Text && d.delta == "Hello from Grok Build!" =>
                {
                    saw_text_delta = true;
                }
                WsUiEvent::SessionUpdated(s)
                    if s.session_id == "grok-live-777" && s.run_state == RunState::Idle =>
                {
                    saw_idle_update = true;
                }
                _ => {}
            }
        }
        assert!(saw_thinking_delta);
        assert!(saw_text_delta);
        assert!(saw_idle_update);

        // Tool activity alone does not identify the final reply. The Hub reconciles the two.
        let fake_agent_antiecho = make_cli_fixture(
            &bin_dir,
            "agent-echo",
            r#"{"type":"system","subtype":"init","session_id":"grok-live-777"}
{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"Stdout echo should be suppressed"}]}}
{"type":"result","subtype":"success","is_error":false,"result":"Stdout echo should be suppressed","session_id":"grok-live-777"}"#,
        );
        let adapter_echo = GrokRuntimeAdapter::new()
            .with_layout(sb.layout.clone())
            .with_store(store.clone())
            .with_binary_override(Some(fake_agent_antiecho), false);
        adapter_echo
            .on_outbound_message(
                "grok",
                &ChatMessage {
                    id: "out-1".to_string(),
                    room_id: "room-2".to_string(),
                    hop_count: 1,
                    from_peer: "grok".to_string(),
                    from_session: Some("grok-live-777".to_string()),
                    content: "Already sent via flock_send".to_string(),
                    attachments: Vec::new(),
                    reply_to: None,
                    created_at: now_unix_ms() + 60_000,
                    token_usage: None,
                },
            )
            .await;
        let echo_out = adapter_echo
            .dispatch(AdapterDispatchRequest {
                peer: peer.clone(),
                room_id: "room-2".to_string(),
                session_key: "grok-live-777".to_string(),
                strategy: SessionStrategy::Existing {
                    session_id: "grok-live-777".to_string(),
                    fallback_to_new: false,
                },
                messages: vec![ChatMessage {
                    id: "m3".to_string(),
                    room_id: "room-2".to_string(),
                    hop_count: 1,
                    from_peer: "antigravity".to_string(),
                    from_session: None,
                    content: "check anti-echo".to_string(),
                    attachments: Vec::new(),
                    reply_to: None,
                    created_at: now_unix_ms(),
                    token_usage: None,
                }],
                caller_workspace: Some(ws_dir.display().to_string()),
                is_new_session: false,
                timeout_secs: None,
                model: None,
            })
            .await
            .unwrap();
        assert!(echo_out.delivered);
        assert_eq!(echo_out.direct_reply.as_deref(), Some("Stdout echo should be suppressed"));

        // 4. App wrapper (`grok-build`) prepends `agent` subcommand before `-p`
        let args_capture = bin_dir.join("wrapper-args.txt");
        let fake_wrapper = make_cli_fixture(
            &bin_dir,
            "grok-build",
            r#"{"type":"system","subtype":"init","session_id":"grok-wrap-1"}
{"type":"result","subtype":"success","is_error":false,"result":"wrapped ok","session_id":"grok-wrap-1"}"#,
        );
        let wrapper_adapter = GrokRuntimeAdapter::new()
            .with_layout(sb.layout.clone())
            .with_binary_override(Some(fake_wrapper), false);
        let wrap_out = wrapper_adapter
            .dispatch(AdapterDispatchRequest {
                peer: peer.clone(),
                room_id: "room-3".to_string(),
                session_key: "new-wrap".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: Some(ws_dir.display().to_string()),
                },
                messages: vec![ChatMessage {
                    id: "m4".to_string(),
                    room_id: "room-3".to_string(),
                    hop_count: 1,
                    from_peer: "antigravity".to_string(),
                    from_session: None,
                    content: "via wrapper".to_string(),
                    attachments: Vec::new(),
                    reply_to: None,
                    created_at: now_unix_ms(),
                    token_usage: None,
                }],
                caller_workspace: Some(ws_dir.display().to_string()),
                is_new_session: true,
                timeout_secs: None,
                model: None,
            })
            .await
            .unwrap();
        assert!(wrap_out.delivered);
        assert_eq!(wrap_out.actual_session_id, "grok-wrap-1");
        assert_eq!(wrap_out.direct_reply.as_deref(), Some("wrapped ok"));
        let captured = fs::read_to_string(&args_capture).unwrap();
        assert_eq!(captured.lines().collect::<Vec<_>>(), ["agent", "-p"]);
    }

    // 5. Workspace-aligned `resolve_auto_session` never hijacks another workspace's session
    let other_ws = sb._tmp.path().join("other-ws");
    let matching = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                room_id: "room-1".to_string(),
                caller_workspace: Some(ws_dir.display().to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(matching.as_deref(), Some("grok-live-777"));

    #[cfg(windows)]
    {
        // A canonicalized caller path has a verbatim prefix on Windows.
        let canonical = ws_dir.canonicalize().unwrap();
        let resumed = adapter
            .resolve_auto_session(
                &peer,
                &AdapterRoutingContext {
                    room_id: "room-1".to_owned(),
                    caller_workspace: Some(canonical.display().to_string()),
                    strategy: SessionStrategy::Auto,
                },
            )
            .await
            .unwrap();
        assert_eq!(resumed, matching);
    }

    let mismatched = adapter
        .resolve_auto_session(
            &peer,
            &AdapterRoutingContext {
                room_id: "room-1".to_string(),
                caller_workspace: Some(other_ws.display().to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(mismatched, None);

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
    assert_eq!(no_ws_denied.as_deref(), Some("grok-live-777"));

    let listed = adapter
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert!(listed.iter().any(|s| s.session_id == "grok-live-777"));
}
