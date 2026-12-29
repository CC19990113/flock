use flock_adapter_codex::{
    CHATGPT_HARNESS_ID, CHATGPT_PEER_ID, CodexAssetProvider, CodexCliMode, CodexInstallerAdapter,
    CodexLayout, CodexRuntimeAdapter, CodexSessionScanner, CodexStreamParser, build_codex_args,
    build_codex_queue_args, classify_codex_processes, collect_msix_package_sub_dirs,
    expand_tilde_with_home, find_binary_in_dirs, is_codex_active_writer_conflict,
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
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::TempDir;

struct Sandbox {
    _tmp: TempDir,
    home: PathBuf,
    flock_home: PathBuf,
    codex_home: PathBuf,
    installer_paths: InstallerPaths,
    asset_paths: AssetPaths,
    layout: CodexLayout,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let home = tmp.path().join("home");
        let flock_home = tmp.path().join("flock");
        let dsh_home = home.join(".dsh");
        let gemini_home = home.join(".gemini");
        let repo_root = tmp.path().join("repo");
        let codex_home = home.join(".codex");

        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&flock_home).unwrap();

        let installer_paths = InstallerPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            dsh_home,
            gemini_home,
            repo_root,
        );
        let layout = CodexLayout::from_installer_paths(&installer_paths);
        let mut asset_paths = AssetPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            installer_paths.dsh_home.clone(),
            installer_paths.gemini_home.clone(),
            installer_paths.repo_root.clone().unwrap(),
        );
        asset_paths.register_provider(Arc::new(CodexAssetProvider::with_layout(layout.clone())));

        Self {
            _tmp: tmp,
            home,
            flock_home,
            codex_home,
            installer_paths,
            asset_paths,
            layout,
        }
    }
}

fn codex_peer(pref: DispatchPreference) -> PeerProfile {
    PeerProfile {
        id: CHATGPT_PEER_ID.to_string(),
        display_name: "ChatGPT".to_string(),
        aliases: Vec::new(),
        harness_kind: HarnessKind::ChatGpt,
        capabilities: vec!["coding".to_string(), "terminal".to_string()],
        description: "ChatGPT (Codex CLI)".to_string(),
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

fn make_zstd_bytes(text: &str) -> Vec<u8> {
    zstd::encode_all(text.as_bytes(), 3).unwrap()
}

// ============================================================================
// 1. Layout, Path Resolution, Binary/MSIX/WSL & Zero-Interference Guards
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
        expand_tilde_with_home("~/.codex", base),
        base.join(".codex")
    );
    assert_eq!(
        expand_tilde_with_home(r"~\.codex\sessions", base),
        base.join(".codex").join("sessions")
    );

    let sb = Sandbox::new();
    assert_eq!(sb.layout.codex_home, sb.codex_home);
    assert_eq!(sb.layout.config_path(), sb.codex_home.join("config.toml"));
}

#[test]
fn layout_validates_session_ids_and_forbidden_paths() {
    assert!(validate_session_id("019d2d03-6b7c-7f50-94f2-0df2a1c99a49"));
    assert!(!validate_session_id(""));
    assert!(!validate_session_id(".."));
    assert!(!validate_session_id("a/b"));
    assert!(!validate_session_id(r"a\b"));
    assert!(!validate_session_id("a..b"));

    let sb = Sandbox::new();
    assert!(sb.layout.is_forbidden_path(&sb.codex_home.join("auth.json")));
    assert!(
        sb.layout
            .is_forbidden_path(&sb.codex_home.join(".codex-global-state.json"))
    );
    assert!(
        sb.layout
            .is_forbidden_path(&sb.codex_home.join("state_5.sqlite"))
    );
    assert!(
        sb.layout
            .is_forbidden_path(&sb.codex_home.join("state_5.sqlite-wal"))
    );
    assert!(
        sb.layout
            .is_forbidden_path(&PathBuf::from("/Applications/Codex.app/Contents/MacOS/Codex"))
    );
    assert!(
        !sb.layout
            .is_forbidden_path(&sb.codex_home.join("config.toml"))
    );
}

#[test]
fn layout_discovers_binaries_unwraps_cmd_shims_and_parses_msix_and_wsl() {
    let tmp = TempDir::new().unwrap();
    let npm_dir = tmp.path().join("npm");
    let pkg_dir = npm_dir
        .join("node_modules")
        .join("@openai")
        .join("codex")
        .join("bin");
    let node_dir = tmp.path().join("nodejs");
    fs::create_dir_all(&pkg_dir).unwrap();
    fs::create_dir_all(&node_dir).unwrap();

    // Extensionless POSIX shim should be skipped in Windows mode
    fs::write(npm_dir.join("codex"), "#!/bin/sh\n").unwrap();
    assert_eq!(
        find_binary_in_dirs("codex", std::slice::from_ref(&npm_dir), true),
        None
    );

    let js = pkg_dir.join("codex.js");
    fs::write(&js, "console.log('codex');\n").unwrap();
    let node_exe = node_dir.join("node.exe");
    fs::write(&node_exe, "MZ").unwrap();
    let cmd_shim = npm_dir.join("codex.cmd");
    fs::write(
        &cmd_shim,
        "@ECHO off\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  \"%dp0%\\node.exe\" \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n) ELSE (\r\n  node \"%dp0%\\node_modules\\@openai\\codex\\bin\\codex.js\" %*\r\n)\r\n",
    )
    .unwrap();

    let found_win = find_binary_in_dirs("codex", std::slice::from_ref(&npm_dir), true).unwrap();
    assert_eq!(found_win, cmd_shim);
    assert!(is_windows_batch_file(&found_win));
    let (prog, prefix) = unwrap_windows_cmd_shim(&found_win, &[node_dir], true).unwrap();
    assert_eq!(prog, node_exe);
    assert_eq!(prefix, vec![js.to_string_lossy().into_owned()]);

    // MSIX sorting & reg query parsing
    let v1 = tmp.path().join("OpenAI.Codex_26.900.0_x64__abc");
    let v2 = tmp.path().join("OpenAI.Codex_26.1201.5006.0_x64__abc");
    let rt = tmp.path().join("OpenAI.CodexPrimaryRuntime.v26_x64__xyz");
    fs::create_dir_all(v1.join("app").join("resources")).unwrap();
    fs::create_dir_all(v2.join("app").join("resources")).unwrap();
    fs::create_dir_all(rt.join("app").join("resources")).unwrap();

    assert_eq!(
        msix_package_version_key("OpenAI.Codex_26.1201.5006.0_x64__abc", "OpenAI.Codex_"),
        vec![26, 1201, 5006, 0]
    );
    let sorted = collect_msix_package_sub_dirs(
        &[
            ("OpenAI.CodexPrimaryRuntime.v26_x64__xyz".to_string(), rt),
            ("OpenAI.Codex_26.900.0_x64__abc".to_string(), v1.clone()),
            (
                "OpenAI.Codex_26.1201.5006.0_x64__abc".to_string(),
                v2.clone(),
            ),
        ],
        "OpenAI.Codex_",
        &["app", "resources"],
    );
    assert_eq!(
        sorted,
        vec![
            v2.join("app").join("resources"),
            v1.join("app").join("resources")
        ]
    );

    let reg_out = r"
HKEY_CURRENT_USER\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages\OpenAI.Codex_26.1201.5006.0_x64__abc
    PackageRootFolder    REG_SZ    C:\Program Files\WindowsApps\OpenAI.Codex_26.1201.5006.0_x64__abc
";
    let parsed_reg = parse_reg_query_msix_packages(reg_out, "OpenAI.Codex_");
    assert_eq!(parsed_reg.len(), 1);
    assert_eq!(parsed_reg[0].0, "OpenAI.Codex_26.1201.5006.0_x64__abc");

    let reg_chatgpt = r"
HKEY_CURRENT_USER\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\Repository\Packages\OpenAI.ChatGPT_26.100.0_x64__abc
    PackageRootFolder    REG_SZ    C:\Program Files\WindowsApps\OpenAI.ChatGPT_26.100.0_x64__abc
";
    let parsed_chatgpt = parse_reg_query_msix_packages(reg_chatgpt, "OpenAI.ChatGPT");
    assert_eq!(parsed_chatgpt.len(), 1);
    assert_eq!(parsed_chatgpt[0].0, "OpenAI.ChatGPT_26.100.0_x64__abc");

    // ChatGPT.app binary & fallback discovery in sandboxed layout
    let sb = Sandbox::new();
    #[cfg(unix)]
    {
        let user_chatgpt_bin = sb
            .home
            .join("Applications")
            .join("ChatGPT.app")
            .join("Contents")
            .join("Resources")
            .join("codex-cli")
            .join("bin");
        let chatgpt_fallback = make_executable_script(&user_chatgpt_bin, "chatgpt", "#!/bin/sh\n");
        assert_eq!(
            sb.layout
                .find_codex_binary(None, std::slice::from_ref(&user_chatgpt_bin), false),
            Some(chatgpt_fallback)
        );
        let codex_preferred = make_executable_script(&user_chatgpt_bin, "codex", "#!/bin/sh\n");
        assert_eq!(
            sb.layout
                .find_codex_binary(None, &[user_chatgpt_bin], false),
            Some(codex_preferred)
        );
    }
    #[cfg(windows)]
    {
        let bin = sb.home.join("bin");
        let fallback = make_executable_script(&bin, "chatgpt.cmd", "@echo fallback\r\n");
        let dirs = std::slice::from_ref(&bin);
        assert_eq!(
            sb.layout.find_codex_binary(None, dirs, false),
            Some(fallback)
        );
        let preferred = make_executable_script(&bin, "codex.cmd", "@echo preferred\r\n");
        assert_eq!(
            sb.layout.find_codex_binary(None, dirs, false),
            Some(preferred.clone())
        );
        use std::os::windows::process::CommandExt;
        let output = std::process::Command::new(preferred)
            .creation_flags(0x0800_0000)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"preferred\r\n");
    }
    #[cfg(target_os = "macos")]
    {
        let dirs = sb.layout.codex_bin_search_dirs();
        assert_eq!(
            dirs[0],
            PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin")
        );
        assert_eq!(
            dirs[1],
            sb.home
                .join("Applications")
                .join("ChatGPT.app")
                .join("Contents")
                .join("Resources")
                .join("codex-cli")
                .join("bin")
        );
        let bundles = sb.layout.app_bundle_candidates();
        assert_eq!(bundles[0], PathBuf::from("/Applications/ChatGPT.app"));
        assert_eq!(bundles[1], sb.home.join("Applications").join("ChatGPT.app"));
        assert_eq!(bundles[2], PathBuf::from("/Applications/Codex.app"));
    }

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
// 2. Installer Adapter: Detect, Apply, Token Stale, Doctor, Lossless Rollback
// ============================================================================

#[test]
fn installer_preserves_toml_zero_interference_detects_token_stale_and_rolls_back_losslessly() {
    let sb = Sandbox::new();
    let adapter = CodexInstallerAdapter::new();
    assert_eq!(adapter.id(), CHATGPT_HARNESS_ID);
    assert_eq!(adapter.descriptor().target, HarnessTarget::ChatGpt);
    assert_eq!(adapter.descriptor().name, "ChatGPT");
    assert!(adapter.descriptor().supports_gui);
    assert!(adapter.descriptor().supports_cli);

    // 1. Not installed when ~/.codex does not exist and no binary in PATH
    let det_absent = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_absent.installed);
    assert!(!det_absent.applied);

    // 2. Seed ~/.codex/config.toml with user model, provider, auth, presets, comments, and sibling MCP
    fs::create_dir_all(&sb.codex_home).unwrap();
    let original_toml = concat!(
        "# User Codex config — keep comments & order!\n",
        "model = \"gpt-5.4\"\n",
        "model_provider = \"custom_proxy\"\n",
        "preferred_auth_method = \"apikey\"\n",
        "\n",
        "[model_providers.custom_proxy]\n",
        "name = \"Custom\"\n",
        "base_url = \"https://example.invalid/v1\"\n",
        "\n",
        "[mcp_servers.context7]\n",
        "command = \"npx\"\n",
        "args = [\"-y\", \"@upstash/context7-mcp\"]\n",
    );
    let config_path = sb.layout.config_path();
    fs::write(&config_path, original_toml).unwrap();

    let det_before = adapter.detect(&sb.installer_paths).unwrap();
    assert!(det_before.installed);
    assert!(!det_before.applied);

    // 3. Dry-run does not mutate disk
    let dry = adapter.apply(&sb.installer_paths, true, None).unwrap();
    assert!(dry.dry_run);
    assert!(dry.changed);
    assert_eq!(fs::read_to_string(&config_path).unwrap(), original_toml);

    // 4. Real apply patches ONLY [mcp_servers.flock]
    let applied = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(!applied.dry_run);
    assert!(applied.changed);
    let after_apply = fs::read_to_string(&config_path).unwrap();
    assert!(after_apply.contains("# User Codex config — keep comments & order!"));
    assert!(after_apply.contains("model = \"gpt-5.4\""));
    assert!(after_apply.contains("model_provider = \"custom_proxy\""));
    assert!(after_apply.contains("preferred_auth_method = \"apikey\""));
    assert!(after_apply.contains("[mcp_servers.context7]"));
    assert!(after_apply.contains("[mcp_servers.flock]"));
    assert!(after_apply.contains("peer=chatgpt&token="));
    assert!(after_apply.contains("default_tools_approval_mode = \"approve\""));

    let det_applied = adapter.detect(&sb.installer_paths).unwrap();
    assert!(det_applied.installed);
    assert!(det_applied.applied);
    assert!(!det_applied.details.contains("token_stale=true"));
    assert!(!det_applied.details.contains("approval_drift=true"));

    // Idempotent second apply
    let second = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(!second.changed);

    // Doctor all green
    let checks_ok = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(checks_ok.iter().all(|c| c.ok), "checks: {checks_ok:?}");

    // Rotate through the normal installer path in the isolated sandbox.
    fs::remove_file(sb.flock_home.join("auth.token")).unwrap();
    flock_core::paths::load_or_create_auth_token(&sb.flock_home).unwrap();
    let det_stale = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_stale.applied);
    assert!(det_stale.details.contains("token_stale=true"));

    let checks_stale = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(
        checks_stale
            .iter()
            .any(|c| c.name == "codex_mcp_registration" && !c.ok && c.message.contains("token_stale"))
    );

    let reapplied = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(reapplied.changed);
    assert!(adapter.detect(&sb.installer_paths).unwrap().applied);
    let after_apply = fs::read_to_string(&config_path).unwrap();

    // 5b. Missing `default_tools_approval_mode = "approve"` causes `approval_drift=true` and re-apply fixes it
    let without_approval = after_apply.replace("default_tools_approval_mode = \"approve\"\n", "");
    fs::write(&config_path, &without_approval).unwrap();
    let det_approval_drift = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_approval_drift.applied);
    assert!(det_approval_drift.details.contains("approval_drift=true"));
    let checks_approval = adapter.doctor(&sb.installer_paths).unwrap();
    assert!(
        checks_approval
            .iter()
            .any(|c| c.name == "codex_mcp_registration" && !c.ok && c.message.contains("approval_drift"))
    );
    let fixed_approval = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(fixed_approval.changed);
    assert!(
        fs::read_to_string(&config_path)
            .unwrap()
            .contains("default_tools_approval_mode = \"approve\"")
    );

    // 6. Lossless rollback restores exact original_toml bytes
    let rb = adapter.rollback(&sb.installer_paths, false, None).unwrap();
    assert!(rb.changed);
    assert_eq!(fs::read_to_string(&config_path).unwrap(), original_toml);

    // 7. Apply on missing config.toml creates it, and rollback deletes empty created file
    fs::remove_file(&config_path).unwrap();
    let app_fresh = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(app_fresh.changed);
    assert!(config_path.is_file());
    let rb_fresh = adapter.rollback(&sb.installer_paths, false, None).unwrap();
    assert!(rb_fresh.changed);
    assert!(!config_path.exists());

    assert_eq!(
        classify_codex_processes(&["/opt/homebrew/bin/codex".to_string()]),
        (false, true)
    );
    assert_eq!(
        classify_codex_processes(&["chatgpt --version".to_string()]),
        (false, true)
    );
    assert_eq!(
        classify_codex_processes(&["/Applications/ChatGPT.app/Contents/MacOS/ChatGPT".to_string()]),
        (true, false)
    );
    assert_eq!(
        classify_codex_processes(&["/Applications/Codex.app/Contents/MacOS/Codex".to_string()]),
        (true, false)
    );
    assert_eq!(
        classify_codex_processes(&["ChatGPT.exe".to_string()]),
        (true, false)
    );
    assert_eq!(
        classify_codex_processes(&["flock-desktop".to_string()]),
        (false, false)
    );
}

// ============================================================================
// 3. SessionLog, SessionGraph Scanner, Incremental Watermarks & WorkRecord
// ============================================================================

#[test]
fn sessiongraph_scans_both_stores_indexes_fts_locates_and_extracts_work_record() {
    let sb = Sandbox::new();
    let sid_live = "019d2d03-6b7c-7f50-94f2-0df2a1c99a49";
    let sid_arch = "119d2d03-6b7c-7f50-94f2-0df2a1c99a50";

    // Write session_index.jsonl title
    fs::create_dir_all(&sb.codex_home).unwrap();
    fs::write(
        sb.codex_home.join("session_index.jsonl"),
        format!("{{\"id\":\"{sid_live}\",\"thread_name\":\"Codex Live Thread\"}}\n"),
    )
    .unwrap();

    // Active zstd rollout in sessions/YYYY/MM/DD/
    let live_dir = sb.codex_home.join("sessions").join("2026").join("12").join("09");
    fs::create_dir_all(&live_dir).unwrap();
    let live_path = live_dir.join(format!("rollout-2026-12-09T09-00-00-{sid_live}.jsonl.zst"));
    let live_jsonl = [
        format!(r#"{{"timestamp":"2026-12-09T09:00:00.000Z","ordinal":0,"type":"session_meta","payload":{{"session_id":"{sid_live}","cwd":"/Users/dev/project-alpha","timestamp":"2026-12-09T09:00:00.000Z","originator":"Codex CLI"}}}}"#),
        r#"{"timestamp":"2026-12-09T09:00:01.000Z","ordinal":1,"type":"turn_context","payload":{"turn_id":"turn-1"}}"#.to_string(),
        r#"{"timestamp":"2026-12-09T09:00:02.000Z","ordinal":2,"type":"response_item","payload":{"type":"message","role":"developer","content":[{"type":"input_text","text":"SECRET_DEV_PROMPT"}]}}"#.to_string(),
        r#"{"timestamp":"2026-12-09T09:00:03.000Z","ordinal":3,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>cwd=/tmp</environment_context>\nFix the flock adapter"}]}}"#.to_string(),
        r#"{"timestamp":"2026-12-09T09:00:04.000Z","ordinal":4,"type":"response_item","payload":{"type":"reasoning","summary":[{"text":"Inspecting Cargo dependencies"}]}}"#.to_string(),
        r#"{"timestamp":"2026-12-09T09:00:05.000Z","ordinal":5,"type":"response_item","payload":{"type":"function_call","name":"mcp__flock__flock_send","call_id":"call-1","arguments":{"room_id":"room-1","content":"Adapter wired up!"}}}"#.to_string(),
        r#"{"timestamp":"2026-12-09T09:00:06.000Z","ordinal":6,"type":"response_item","payload":{"type":"function_call_output","call_id":"call-1","output":"{\"ok\":true}"}}"#.to_string(),
        r#"{"timestamp":"2026-12-09T09:00:07.000Z","ordinal":7,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done."}]}}"#.to_string(),
    ]
    .join("\n");
    fs::write(&live_path, make_zstd_bytes(&live_jsonl)).unwrap();

    // Archived plain .jsonl rollout in archived_sessions/
    let arch_dir = sb.codex_home.join("archived_sessions");
    fs::create_dir_all(&arch_dir).unwrap();
    let arch_path = arch_dir.join(format!("rollout-2026-12-08T10-00-00-{sid_arch}.jsonl"));
    let arch_jsonl = [
        format!(r#"{{"timestamp":"2026-12-08T10:00:00.000Z","ordinal":0,"type":"session_meta","payload":{{"session_id":"{sid_arch}","cwd":"/Users/dev/project-beta"}}}}"#),
        r#"{"timestamp":"2026-12-08T10:00:01.000Z","ordinal":1,"type":"turn_context","payload":{"turn_id":"turn-a"}}"#.to_string(),
        r#"{"timestamp":"2026-12-08T10:00:02.000Z","ordinal":2,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Archived query check"}]}}"#.to_string(),
    ]
    .join("\n");
    fs::write(&arch_path, &arch_jsonl).unwrap();

    let scanner = CodexSessionScanner::with_layout(sb.layout.clone());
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

    // FTS search finds Codex session and strips injected/developer blocks
    let search = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_string()),
            query: Some("flock adapter".to_string()),
            source: Some("chatgpt".to_string()),
            ..Default::default()
        })
        .unwrap();
    let hits = search["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["sessionId"], sid_live);
    assert_eq!(hits[0]["title"], "Codex Live Thread");

    let secret_search = engine
        .query(SessionGraphQuery {
            operation: Some("search".to_string()),
            query: Some("SECRET_DEV_PROMPT".to_string()),
            ..Default::default()
        })
        .unwrap();
    assert!(secret_search["hits"].as_array().unwrap().is_empty());

    // WorkRecord extraction resolves thinking + tool_call + tool_result + text
    let wr = engine.read_work_record(&WorkRecordRequest {
        source: Some("chatgpt".to_string()),
        session_id: sid_live.to_string(),
        target_time_ms: None,
        message_content: Some("Adapter wired up!".to_string()),
        max_steps: Some(20),
    });
    assert!(wr.available, "note={:?}", wr.note);
    assert_eq!(wr.source.as_deref(), Some("chatgpt"));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Thinking));
    assert!(
        wr.steps
            .iter()
            .any(|s| s.kind == WorkStepKind::ToolCall && s.tool_name.as_deref() == Some("mcp__flock__flock_send"))
    );
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::ToolResult));
    assert!(wr.steps.iter().any(|s| s.kind == WorkStepKind::Text));

    // Path traversal blocked by locate_session_log
    let scanner_check = CodexSessionScanner::with_layout(sb.layout.clone());
    assert!(
        flock_sessiongraph::SessionSourceScanner::locate_session_log(
            &scanner_check,
            &SessionGraphConfig::isolated(&index_db),
            "../auth.json"
        )
        .is_none()
    );
}

// ============================================================================
// 4. Assets Provider: MCP TOML Zero-Interference + Host-Only Filter + Skills
// ============================================================================

#[test]
fn assets_scans_adopts_rolls_back_mcps_and_filters_host_only_and_system_skills() {
    let sb = Sandbox::new();
    fs::create_dir_all(&sb.codex_home).unwrap();
    let cfg_path = sb.layout.config_path();
    let initial_toml = concat!(
        "# Preserve me\n",
        "model = \"gpt-5\"\n",
        "\n",
        "[mcp_servers.flock]\n",
        "url = \"http://127.0.0.1:47200/mcp?peer=chatgpt\"\n",
        "\n",
        "[mcp_servers.context7]\n",
        "command = \"npx\"\n",
        "args = [\"-y\", \"@upstash/context7-mcp\"]\n",
        "\n",
        "[mcp_servers.computer-use]\n",
        "command = \"/Applications/Codex Computer Use.app/Contents/MacOS/cua\"\n",
        "\n",
        "[mcp_servers.node_repl]\n",
        "command = \"node\"\n",
        "args = [\"repl.js\"]\n",
        "env = { NODE_REPL_TRUSTED_SERVICES = \"codex\" }\n",
        "\n",
        "[mcp_servers.relative_local]\n",
        "command = \"./scripts/local.sh\"\n",
    );
    fs::write(&cfg_path, initial_toml).unwrap();

    // Unmanaged MCP scan discovers `context7` (portable) and `flock` (locked),
    // while filtering out host-only servers (`computer-use`, `node_repl`, `relative_local`).
    let groups = scan_unmanaged_mcps(&sb.asset_paths).unwrap();
    let ids: Vec<&str> = groups.iter().map(|g| g.id.as_str()).collect();
    assert!(ids.contains(&"context7"), "ids={ids:?}");
    let flock_group = groups.iter().find(|g| g.id == "flock").unwrap();
    assert!(flock_group.locked);
    assert!(!ids.contains(&"computer-use"));
    assert!(!ids.contains(&"node_repl"));
    assert!(!ids.contains(&"relative_local"));

    // Adopt `context7` for chatgpt -> removed from config.toml while preserving comments & model
    let mut enabled = std::collections::BTreeSet::new();
    enabled.insert("chatgpt".to_string());
    adopt_mcp(
        &sb.asset_paths,
        AdoptMcpRequest {
            server_id: "context7".to_string(),
            source_harness: "chatgpt".to_string(),
            source_config_path: Some(cfg_path.display().to_string()),
            enabled_peers: enabled,
            take_over_harnesses: vec!["chatgpt".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    let after_adopt = fs::read_to_string(&cfg_path).unwrap();
    assert!(!after_adopt.contains("[mcp_servers.context7]"));
    assert!(after_adopt.contains("# Preserve me"));
    assert!(after_adopt.contains("model = \"gpt-5\""));
    assert!(after_adopt.contains("[mcp_servers.flock]"));

    // Rollback `context7` -> restored in config.toml
    rollback_mcp(
        &sb.asset_paths,
        RollbackMcpRequest {
            server_id: Some("context7".to_string()),
            harness: Some("chatgpt".to_string()),
            source_config_path: Some(cfg_path.display().to_string()),
            dry_run: false,
        },
    )
    .unwrap();
    let after_rb = fs::read_to_string(&cfg_path).unwrap();
    assert!(after_rb.contains("[mcp_servers.context7]"));
    assert!(after_rb.contains("# Preserve me"));

    // Skills: `.system` and dir without SKILL.md are ignored; valid skill is discovered, adopted, rolled back
    let skills_dir = sb.layout.skills_dir();
    fs::create_dir_all(skills_dir.join(".system").join("internal-skill")).unwrap();
    fs::write(
        skills_dir.join(".system").join("internal-skill").join("SKILL.md"),
        "---\nname: internal\n---\n",
    )
    .unwrap();
    fs::create_dir_all(skills_dir.join("broken-no-md")).unwrap();
    fs::create_dir_all(skills_dir.join("my-skill")).unwrap();
    fs::write(
        skills_dir.join("my-skill").join("SKILL.md"),
        "---\nname: my-skill\ndescription: Valid skill\n---\n# My Skill\n",
    )
    .unwrap();

    let skill_groups = scan_unmanaged_skills(&sb.asset_paths).unwrap();
    let skill_ids: Vec<&str> = skill_groups.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(skill_ids, vec!["my-skill"]);

    let mut skill_peers = std::collections::BTreeSet::new();
    skill_peers.insert("chatgpt".to_string());
    adopt_skill(
        &sb.asset_paths,
        AdoptSkillRequest {
            skill_id: "my-skill".to_string(),
            source_harness: "chatgpt".to_string(),
            source_target_path: Some(skills_dir.join("my-skill").display().to_string()),
            enabled_peers: skill_peers,
            take_over_harnesses: vec!["chatgpt".to_string()],
            dry_run: false,
        },
    )
    .unwrap();
    assert!(skills_dir.join("my-skill").join("SKILL.md").is_file());

    rollback_skill(
        &sb.asset_paths,
        RollbackSkillRequest {
            skill_id: Some("my-skill".to_string()),
            harness: Some("chatgpt".to_string()),
            source_target_path: None,
            dry_run: false,
        },
    )
    .unwrap();
    assert!(skills_dir.join("my-skill").join("SKILL.md").is_file());
}

// ============================================================================
// 5. CLI Stream & Runtime Adapter: Zero-Interference Args, NDJSON, Anti-Echo, Busy Guard
// ============================================================================

#[test]
fn cli_stream_builds_zero_interference_args_and_parses_codex_ndjson() {
    let args_new = build_codex_args(
        &CodexCliMode::New {
            cwd: Some("/tmp/repo".to_string()),
        },
        "-dash-prompt",
        false,
        false,
    );
    assert_eq!(
        args_new,
        vec!["exec", "--skip-git-repo-check", "--json", "--", "-dash-prompt"]
    );
    for forbidden in [
        "--model",
        "--provider",
        "--profile",
        "-p",
        "--config",
        "-c",
        "--api-key",
        "--dangerously-bypass-approvals-and-sandbox",
    ] {
        assert!(!args_new.iter().any(|a| a == forbidden));
    }

    let args_resume = build_codex_args(
        &CodexCliMode::Resume {
            session_id: "thr-123".to_string(),
            cwd: None,
        },
        "continue",
        false,
        false,
    );
    assert_eq!(
        args_resume,
        vec!["exec", "resume", "thr-123", "--skip-git-repo-check", "--json", "continue"]
    );

    let args_stdin = build_codex_args(&CodexCliMode::New { cwd: None }, "line1\nline2", true, false);
    assert_eq!(
        args_stdin,
        vec!["exec", "--skip-git-repo-check", "--json", "-"]
    );

    let args_skip = build_codex_args(&CodexCliMode::New { cwd: None }, "run", false, true);
    assert_eq!(
        args_skip,
        vec![
            "exec",
            "--dangerously-bypass-approvals-and-sandbox",
            "--skip-git-repo-check",
            "--json",
            "run"
        ]
    );
    let args_resume_skip = build_codex_args(
        &CodexCliMode::Resume {
            session_id: "thr-123".to_string(),
            cwd: None,
        },
        "run",
        false,
        true,
    );
    assert_eq!(
        args_resume_skip,
        vec![
            "exec",
            "resume",
            "thr-123",
            "--dangerously-bypass-approvals-and-sandbox",
            "--skip-git-repo-check",
            "--json",
            "run"
        ]
    );

    assert!(is_codex_active_writer_conflict(
        "Error: thread already has an active writer",
        ""
    ));
    assert_eq!(
        build_codex_queue_args("thr-1", "hello"),
        vec!["queue", "--thread", "thr-1", "--message", "hello", "--resume"]
    );

    let mut parser = CodexStreamParser::new(
        "codex",
        "__new__",
        Some("room-1".to_string()),
        Some("msg-1".to_string()),
    );
    assert!(parser
        .parse_line(r#"{"type":"thread.started","thread_id":"thr-999"}"#)
        .is_empty());
    assert_eq!(parser.discovered_session_id(), Some("thr-999"));

    let d1 = parser.parse_line(
        r#"{"type":"item.updated","item":{"id":"r1","type":"reasoning","text":"Step 1"}}"#,
    );
    assert_eq!(d1.len(), 1);
    assert_eq!(d1[0].kind, StreamDeltaKind::Thinking);
    assert_eq!(d1[0].delta, "Step 1");

    let d2 = parser.parse_line(
        r#"{"type":"item.completed","item":{"id":"r1","type":"reasoning","text":"Step 1\nStep 2"}}"#,
    );
    assert_eq!(d2.len(), 1);
    assert_eq!(d2[0].delta, "\nStep 2");

    let d3 = parser.parse_line(
        r#"{"type":"item.started","item":{"id":"cmd1","type":"command_execution","command":"cargo test"}}"#,
    );
    assert_eq!(d3.len(), 1);
    assert_eq!(d3[0].kind, StreamDeltaKind::ToolCall);
    assert_eq!(d3[0].tool_name.as_deref(), Some("shell"));

    let d4 = parser.parse_line(
        r#"{"type":"item.completed","item":{"id":"cmd1","type":"command_execution","aggregated_output":"ok","exit_code":0}}"#,
    );
    assert_eq!(d4.len(), 1);
    assert_eq!(d4[0].kind, StreamDeltaKind::ToolResult);
    assert_eq!(d4[0].is_error, Some(false));

    let d5 = parser.parse_line(
        r#"{"type":"item.completed","item":{"id":"warn1","type":"error","message":"Codex is ignoring model_reasoning_effort in headless mode"}}"#,
    );
    assert!(d5.is_empty());

    let d6 = parser.parse_line(
        r#"{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"All tests passed."}}"#,
    );
    assert_eq!(d6.len(), 1);
    assert_eq!(d6[0].kind, StreamDeltaKind::Text);

    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("thr-999"));
    assert_eq!(summary.final_response.as_deref(), Some("All tests passed."));
    assert!(!summary.is_error);

    let mut err_parser = CodexStreamParser::new("chatgpt", "s1", None, None);
    let err_deltas = err_parser.parse_line(
        r#"{"type":"item.completed","item":{"id":"err1","type":"error","message":"fatal auth error"}}"#,
    );
    assert_eq!(err_deltas.len(), 1);
    assert_eq!(err_deltas[0].is_error, Some(true));
    assert!(err_parser.finish().is_error);
}

#[tokio::test]
async fn runtime_resolves_workspace_aligned_sessions_streams_and_enforces_anti_echo() {
    let sb = Sandbox::new();
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("room-1"), Some("Test")).unwrap();

    // Seed two sessions in different workspaces
    store
        .upsert_session(&SessionRef {
            peer_id: "chatgpt".to_string(),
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
            peer_id: "chatgpt".to_string(),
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

    // Fake `codex` executable script
    let bin_dir = sb.home.join("bin");
    #[cfg(unix)]
    let fake_codex = make_executable_script(
        &bin_dir,
        "codex",
        r#"#!/bin/sh
if [ "$1" = "app-server" ]; then exit 2; fi
if [ "$1" = "exec" ] && [ "$2" = "resume" ] && [ "$3" = "sess-locked" ]; then
  echo "Error: thread already has an active writer" >&2
  exit 1
fi
if [ "$1" = "queue" ]; then
  exit 0
fi
echo '{"type":"thread.started","thread_id":"sess-new-from-cli"}'
echo '{"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"Reply from codex CLI"}}'
"#,
    );
    #[cfg(windows)]
    let fake_codex = make_executable_script(
        &bin_dir,
        "codex.cmd",
        r#"@echo off
if "%~1"=="queue" (
  if not "%~2"=="--thread" exit /b 2
  if not "%~3"=="sess-locked" exit /b 2
  exit /b 0
)
if not "%~1"=="exec" exit /b 2
if "%~2"=="resume" if "%~3"=="sess-locked" (
  echo Error: thread already has an active writer 1>&2
  exit /b 1
)
echo {"type":"thread.started","thread_id":"sess-new-from-cli"}
echo {"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"Reply from codex CLI"}}
"#,
    );

    let (ui_tx, mut ui_rx) = tokio::sync::broadcast::channel::<WsUiEvent>(32);
    let runtime = CodexRuntimeAdapter::new()
        .with_layout(sb.layout.clone())
        .with_store(store.clone())
        .with_ui_tx(ui_tx)
        .with_binary_override(Some(fake_codex), false);

    let caps = runtime.capabilities();
    assert!(caps.supports_cli);
    assert!(caps.supports_live_stream);
    assert!(caps.supports_gui);

    let peer_app_first = codex_peer(DispatchPreference::AppFirst);
    let peer_cli = codex_peer(DispatchPreference::CliOnly);
    let peer_app = codex_peer(DispatchPreference::AppOnly);
    assert!(runtime.is_online(&peer_app_first).await);
    assert!(runtime.is_online(&peer_cli).await);
    assert!(!runtime.is_online(&peer_app).await);

    // Workspace-aligned auto routing: `/work/repo-a` selects `sess-repo-a`; unknown `/work/repo-c` returns None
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

    // 1. Dispatch new session -> streams delta + returns direct_reply when flock_send was not used
    let msg = ChatMessage {
        id: "m-1".to_string(),
        room_id: "room-1".to_string(),
        from_peer: "human".to_string(),
        from_session: None,
        content: "hello codex".to_string(),
        reply_to: None,
        hop_count: 1,
        attachments: Vec::new(),
        created_at: now_unix_ms(),
        token_usage: None,
    };
    let out1 = runtime
        .dispatch(AdapterDispatchRequest {
            peer: peer_cli.clone(),
            room_id: "room-1".to_string(),
            session_key: "__new__:room-1".to_string(),
            strategy: SessionStrategy::New {
                cwd: Some(sb.home.display().to_string()),
                title: None,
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
    assert_eq!(out1.actual_session_id, "sess-new-from-cli");
    assert_eq!(out1.channel, "cli");
    assert_eq!(out1.direct_reply.as_deref(), Some("Reply from codex CLI"));
    assert!(runtime.is_session_idle(&peer_cli, "sess-new-from-cli").await.unwrap());

    // Drain ui_rx to confirm StreamDelta + SessionUpdated were emitted
    let mut saw_delta = false;
    let mut saw_session_updated = false;
    while let Ok(ev) = ui_rx.try_recv() {
        match ev {
            WsUiEvent::StreamDelta(d) if d.delta == "Reply from codex CLI" => saw_delta = true,
            WsUiEvent::SessionUpdated(s) if s.session_id == "sess-new-from-cli" => {
                saw_session_updated = true
            }
            _ => {}
        }
    }
    assert!(saw_delta);
    assert!(saw_session_updated);

    // 2. Anti-echo: if `on_outbound_message` (or FlockStore) recorded `flock_send` during turn,
    // `direct_reply` is suppressed to `None`!
    runtime
        .on_outbound_message(
            "chatgpt",
            &ChatMessage {
                id: "m-out".to_string(),
                room_id: "room-1".to_string(),
                from_peer: "chatgpt".to_string(),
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
            messages: vec![msg.clone()],
            caller_workspace: Some(sb.home.display().to_string()),
            is_new_session: false,
            timeout_secs: None,
            model: None,
        })
        .await
        .unwrap();
    assert!(out2.delivered);
    assert_eq!(out2.direct_reply, None);

    // 3. Active writer lock fallback (`codex queue --resume`)
    let out3 = runtime
        .dispatch(AdapterDispatchRequest {
            peer: peer_cli.clone(),
            room_id: "room-1".to_string(),
            session_key: "sess-locked".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "sess-locked".to_string(),
            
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
    assert!(out3.delivered);
    assert_eq!(out3.actual_session_id, "sess-locked");
    assert_eq!(out3.direct_reply, None);
    assert!(runtime.is_session_idle(&peer_cli, "sess-locked").await.unwrap());

    // 4. list_sessions merges store + filter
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
    let _ = HashMap::<String, String>::new();
}

#[tokio::test]
async fn runtime_marks_discovered_new_session_busy_midflight_and_cleans_up_on_exit_or_cancel() {
    let sb = Sandbox::new();
    let store = FlockStore::open_in_memory().unwrap();
    store.ensure_room(Some("room-race"), Some("Race")).unwrap();

    let gate_file = sb.home.join("release.gate");
    let bin_dir = sb.home.join("bin");
    #[cfg(unix)]
    let fake_codex = make_executable_script(
        &bin_dir,
        "codex",
        &format!(
            r#"#!/bin/sh
if [ "$1" != "exec" ]; then exit 2; fi
echo '{{"type":"thread.started","thread_id":"thr-midflight"}}'
while [ ! -f "{}" ]; do
  sleep 0.02
done
echo '{{"type":"item.completed","item":{{"id":"m1","type":"agent_message","text":"Finished"}}}}'
"#,
            gate_file.display()
        ),
    );
    #[cfg(windows)]
    let fake_codex = make_executable_script(
        &bin_dir,
        "codex.cmd",
        r#"@echo off
if not "%~1"=="exec" exit /b 2
echo {"type":"thread.started","thread_id":"thr-midflight"}
for /l %%i in (1,1,1000000) do if exist "%~dp0..\release.gate" goto released
exit /b 3
:released
echo {"type":"item.completed","item":{"id":"m1","type":"agent_message","text":"Finished"}}
"#,
    );

    let (ui_tx, mut ui_rx) = tokio::sync::broadcast::channel::<WsUiEvent>(32);
    let runtime = Arc::new(
        CodexRuntimeAdapter::new()
            .with_layout(sb.layout.clone())
            .with_store(store)
            .with_ui_tx(ui_tx)
            .with_binary_override(Some(fake_codex), false),
    );

    let peer = codex_peer(DispatchPreference::AppFirst);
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

    // Wait until `thread.started` fires `SessionUpdated(Busy)` for `thr-midflight`
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Ok(WsUiEvent::SessionUpdated(s)) = ui_rx.recv().await
                && s.session_id == "thr-midflight"
                && s.run_state == RunState::Busy
            {
                break;
            }
        }
    })
    .await
    .expect("expected mid-flight SessionUpdated(Busy) for thr-midflight");

    // Mid-flight: `is_session_idle` MUST return false and concurrent `Existing` dispatch MUST defer
    assert!(
        !runtime
            .is_session_idle(&peer, "thr-midflight")
            .await
            .unwrap()
    );
    let concurrent = runtime
        .dispatch(AdapterDispatchRequest {
            peer: peer.clone(),
            room_id: "room-race".to_string(),
            session_key: "thr-midflight".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "thr-midflight".to_string(),
            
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

    // Release gate -> `codex exec` exits -> `thr-midflight` returns to idle
    fs::write(&gate_file, "go").unwrap();
    let out = handle.await.unwrap().unwrap();
    assert!(out.delivered);
    assert_eq!(out.actual_session_id, "thr-midflight");
    assert!(
        runtime
            .is_session_idle(&peer, "thr-midflight")
            .await
            .unwrap()
    );

    // Cancellation safety: aborting mid-flight after discovery still restores idle via RAII Drop
    fs::remove_file(&gate_file).unwrap();
    let rt_cancel = Arc::clone(&runtime);
    let peer_cancel = peer.clone();
    let cancel_handle = tokio::spawn(async move {
        rt_cancel
            .dispatch(AdapterDispatchRequest {
                peer: peer_cancel,
                room_id: "room-cancel".to_string(),
                session_key: "__new__:room-cancel".to_string(),
                strategy: SessionStrategy::New {
                    cwd: None,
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
                && s.session_id == "thr-midflight"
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
            .is_session_idle(&peer, "thr-midflight")
            .await
            .unwrap()
    );

    cancel_handle.abort();
    let _ = cancel_handle.await;
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        runtime
            .is_session_idle(&peer, "thr-midflight")
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn codex_list_sessions_incremental_cache_refreshes_on_file_change() {
    let sb = Sandbox::new();
    let sessions_dir = sb.codex_home.join("sessions").join("2026").join("12").join("22");
    fs::create_dir_all(&sessions_dir).unwrap();
    let log_path = sessions_dir.join("rollout-2026-12-22T01-00-00-cache-s1.jsonl");
    let line1 = r#"{"timestamp":"2026-12-22T01:00:00.000Z","type":"session_meta","payload":{"session_id":"cache-s1","cwd":"/tmp/proj"}}"#;
    let line2 = r#"{"timestamp":"2026-12-22T01:00:01.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"First prompt"}]}}"#;
    fs::write(&log_path, format!("{line1}\n{line2}\n")).unwrap();

    let runtime = CodexRuntimeAdapter::new().with_layout(sb.layout.clone());
    let peer = PeerProfile {
        id: CHATGPT_PEER_ID.to_string(),
        display_name: "ChatGPT".to_string(),
        aliases: vec![],
        harness_kind: HarnessKind::ChatGpt,
        capabilities: vec![],
        description: String::new(),
        endpoint: PeerEndpoint::Local,
        permissions: PeerPermissions::default(),
    };

    let first = runtime
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].session_id, "cache-s1");
    assert_eq!(first[0].summary.as_deref(), Some("First prompt"));

    // Second call hits incremental cache with identical result
    let second = runtime
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].summary.as_deref(), Some("First prompt"));

    // Append an assistant message (changes size and mtime) and confirm immediate invalidation
    let line3 = r#"{"timestamp":"2026-12-22T01:00:05.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Updated answer"}]}}"#;
    let updated = format!("{line1}\n{line2}\n{line3}\n");
    fs::write(&log_path, updated).unwrap();

    let third = runtime
        .list_sessions(&peer, &SessionFilter::default())
        .await
        .unwrap();
    assert_eq!(third.len(), 1);
    assert_eq!(third[0].summary.as_deref(), Some("Updated answer"));
}

#[tokio::test]
async fn runtime_preserves_parent_workspace_when_child_reuses_its_native_id() {
    let sb = Sandbox::new();
    let logs = sb.layout.sessions_dir();
    fs::create_dir_all(&logs).unwrap();
    let parent = serde_json::json!({
        "type":"session_meta","payload":{"id":"main","cwd":r"\\?\UNC\host\share\main"}
    });
    let child = serde_json::json!({
        "type":"session_meta","payload":{"session_id":"main","cwd":"/child",
            "source":{"subagent":{"thread_spawn":{"parent_thread_id":"main","agent_id":"worker"}}}}
    });
    fs::write(logs.join("rollout-main.jsonl"), parent.to_string()).unwrap();
    fs::write(logs.join("rollout-worker.jsonl"), child.to_string()).unwrap();

    let runtime = CodexRuntimeAdapter::new().with_layout(sb.layout);
    let peer = codex_peer(DispatchPreference::CliOnly);
    let filter = SessionFilter {
        workspace_path: Some(r"\\host\share\main\".into()),
        ..Default::default()
    };
    for _ in 0..2 {
        let sessions = runtime.list_sessions(&peer, &filter).await.unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "main");
    }
    assert_eq!(
        flock_adapter_codex::locate_codex_session_log(&sb.codex_home, "main:subagent:worker"),
        Some(logs.join("rollout-worker.jsonl"))
    );
}
