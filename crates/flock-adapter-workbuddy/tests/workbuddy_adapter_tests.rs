use flock_adapter_workbuddy::{
    WORKBUDDY_AUTH_REQUIRED_MARKER, WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES,
    WorkBuddyAssetProvider, WorkBuddyCliMode, WorkBuddyInstallerAdapter, WorkBuddyLayout,
    WorkBuddyRuntimeAdapter, WorkBuddySessionScanner, WorkBuddyStreamParser, WorkBuddyVariant,
    build_workbuddy_args, build_workbuddy_env, classify_workbuddy_processes,
    compute_workbuddy_mcp_approval_key, parse_workbuddy_jsonl, scan_valid_skill_dirs,
    verify_json_allowlist_zero_interference,
};
use flock_assets::{
    AssetPaths, HarnessAssetProvider, McpTransport, create_or_update_skill, list_external_sources,
    scan_unmanaged_mcps, scan_unmanaged_skills,
};
use flock_core::{
    AdapterDispatchRequest, AdapterRoutingContext, Attachment, ChatMessage, DispatchPreference,
    HarnessKind, HarnessRuntimeAdapter, HarnessTarget, PeerPermissions, PeerProfile, RunState,
    SessionFilter, SessionStrategy, StreamDeltaKind, WsUiEvent,
};
use flock_installer::{
    HarnessInstallerAdapter, InstallerAdapterRegistry, InstallerPaths,
    stash::{load_stash, save_stash},
};
use flock_sessiongraph::{
    IndexRequest, SessionGraphConfig, SessionGraphEngine, SessionSourceScanner, WorkRecordRequest,
    WorkStepKind,
};
use rusqlite::Connection;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;
use tokio::sync::broadcast;

struct Sandbox {
    _tmp: TempDir,
    home: PathBuf,
    flock_home: PathBuf,
    dsh_home: PathBuf,
    gemini_home: PathBuf,
    repo_root: PathBuf,
    installer_paths: InstallerPaths,
}

impl Sandbox {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        let flock_home = tmp.path().join("flock");
        let dsh_home = tmp.path().join("dsh");
        let gemini_home = tmp.path().join("gemini");
        let repo_root = tmp.path().join("repo");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&flock_home).unwrap();
        fs::create_dir_all(&dsh_home).unwrap();
        fs::create_dir_all(&gemini_home).unwrap();
        fs::create_dir_all(&repo_root).unwrap();

        let installer_paths = InstallerPaths::for_sandbox(
            home.clone(),
            flock_home.clone(),
            dsh_home.clone(),
            gemini_home.clone(),
            repo_root.clone(),
        );
        Self {
            _tmp: tmp,
            home,
            flock_home,
            dsh_home,
            gemini_home,
            repo_root,
            installer_paths,
        }
    }

    fn wb_home(&self, variant: WorkBuddyVariant) -> PathBuf {
        self.home.join(variant.home_dir_name())
    }

    fn layout(&self, variant: WorkBuddyVariant) -> WorkBuddyLayout {
        WorkBuddyLayout::from_installer_paths(variant, &self.installer_paths)
    }

    fn asset_paths(&self) -> AssetPaths {
        AssetPaths::for_sandbox(
            self.home.clone(),
            self.flock_home.clone(),
            self.dsh_home.clone(),
            self.gemini_home.clone(),
            self.repo_root.clone(),
        )
    }
}

fn make_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

fn peer_profile(variant: WorkBuddyVariant, pref: DispatchPreference) -> PeerProfile {
    PeerProfile {
        id: variant.peer_id().to_string(),
        display_name: variant.display_name().to_string(),
        aliases: Vec::new(),
        harness_kind: variant.harness_kind(),
        capabilities: Vec::new(),
        description: String::new(),
        endpoint: Default::default(),
        permissions: PeerPermissions {
            dispatch_preference: pref,
            allow_new_session: true,
            ..Default::default()
        },
    }
}

#[test]
fn layout_variants_launcher_snapshots_and_redlines() {
    assert_eq!(WorkBuddyVariant::ALL.len(), 2);
    assert_eq!(WorkBuddyVariant::Domestic.id(), "workbuddy");
    assert_eq!(WorkBuddyVariant::Domestic.display_name(), "WorkBuddy");
    assert_eq!(WorkBuddyVariant::Domestic.harness_kind(), HarnessKind::WorkBuddy);
    assert_eq!(WorkBuddyVariant::International.id(), "workbuddy_ai");
    assert_eq!(WorkBuddyVariant::International.display_name(), "WorkBuddy AI");
    assert_eq!(WorkBuddyVariant::International.harness_kind(), HarnessKind::WorkBuddyAi);
    for variant in WorkBuddyVariant::ALL {
        assert!(variant.supports_gui());
        assert!(variant.supports_cli());
        assert_eq!(variant.cli_binary(), Some("codebuddy"));
    }

    let sb = Sandbox::new();
    let dom = sb.layout(WorkBuddyVariant::Domestic);
    let intl = sb.layout(WorkBuddyVariant::International);

    assert_eq!(dom.workbuddy_home, sb.home.join(".workbuddy"));
    assert_eq!(intl.workbuddy_home, sb.home.join(".workbuddy-ai"));
    assert_eq!(dom.mcp_json_path(), sb.home.join(".workbuddy/mcp.json"));
    assert_eq!(intl.mcp_json_path(), sb.home.join(".workbuddy-ai/mcp.json"));

    // Create mock macOS .app bundle with Contents/MacOS/Electron + cli/bin/codebuddy + product.json
    let app_bundle = sb.home.join("Applications").join("WorkBuddy.app");
    let electron = app_bundle.join("Contents/MacOS/Electron");
    let cli_script = app_bundle.join("Contents/Resources/app.asar.unpacked/cli/bin/codebuddy");
    let fallback_prod = app_bundle.join("Contents/Resources/app.asar.unpacked/cli/product.json");
    make_executable(&electron, "#!/bin/sh\necho ok\n");
    make_executable(&cli_script, "// cli\n");
    fs::write(&fallback_prod, "{}").unwrap();

    let launcher = dom.resolve_cli_launcher(None, false).expect("launcher found");
    assert_eq!(launcher.executable, electron);
    assert_eq!(launcher.cli_script, cli_script);
    assert!(launcher.is_electron);

    // Without snapshots, falls back to app.asar.unpacked/cli/product.json
    assert_eq!(
        dom.resolve_acc_product_config_path(Some(&launcher.resources_dir)),
        Some(fallback_prod)
    );

    // With snapshots, newest acc-product-config-v3-*.json wins
    let snap_dir = dom.product_snapshots_dir();
    fs::create_dir_all(&snap_dir).unwrap();
    let older = snap_dir.join("acc-product-config-v3-1000-a.json");
    fs::write(&older, "{\"v\":1}").unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let newer = snap_dir.join("acc-product-config-v3-2000-b.json");
    fs::write(&newer, "{\"v\":2}").unwrap();
    assert_eq!(
        dom.resolve_acc_product_config_path(Some(&launcher.resources_dir)),
        Some(newer)
    );

    // Redline write checks
    assert!(!dom.is_forbidden_path(&dom.mcp_json_path()));
    assert!(!dom.is_forbidden_path(&dom.settings_path()));
    assert!(!dom.is_forbidden_path(&dom.skills_dir().join("my-skill")));
    assert!(dom.is_forbidden_path(&dom.workbuddy_home.join("keyblob")));
    assert!(dom.is_forbidden_path(&dom.workbuddy_home.join("wbipc/sock")));
    assert!(dom.is_forbidden_path(&dom.workbuddy_home.join("workbuddy.db")));
    assert!(dom.is_forbidden_path(&dom.workbuddy_home.join("workbuddy.db-wal")));
    assert!(dom.is_forbidden_path(&dom.workbuddy_home.join("security/token.json")));
    assert!(dom.is_forbidden_path(&dom.workbuddy_home.join("CodeBuddyExtension/auth.json")));
    assert!(dom.is_forbidden_path(&app_bundle.join("Contents/Resources/app.asar")));
    assert!(intl.is_forbidden_path(&intl.workbuddy_home.join("keyblob")));
}

#[test]
fn installer_zero_interference_legacy_stash_migration_and_rollback() {
    let sb = Sandbox::new();

    let adapters = WorkBuddyInstallerAdapter::all();
    assert_eq!(adapters.len(), 2);
    for adapter in &adapters {
        let desc = adapter.descriptor();
        assert_eq!(adapter.id(), adapter.variant().id());
        assert!(desc.supports_gui);
        assert!(desc.supports_cli);
        assert_eq!(desc.cli_binary, Some("codebuddy"));
        let det = adapter.detect(&sb.installer_paths).unwrap();
        assert!(!det.installed, "must not false-positive when absent: {}", desc.id);
        assert!(!det.applied);
        assert!(det.supports_gui);
        assert!(det.supports_cli);
        assert!(!det.running_cli);
    }

    // Seed pre-existing Domestic mcp.json & settings.json with custom keys & order
    let dom_home = sb.wb_home(WorkBuddyVariant::Domestic);
    fs::create_dir_all(&dom_home).unwrap();
    let orig_mcp = b"{\n  \"mcpServers\": {\n    \"my_custom_tool\": {\n      \"command\": \"npx\",\n      \"args\": [\"-y\", \"demo\"]\n    }\n  }\n}\n";
    let orig_settings = b"{\n  \"sandbox\": {\n    \"enabled\": true\n  },\n  \"claw\": {\n    \"mode\": \"local\"\n  },\n  \"enabledPlugins\": {\n    \"foo\": true\n  },\n  \"skillOverrides\": {\n    \"s1\": false\n  },\n  \"pluginConfigs\": {\n    \"p1\": {\n      \"x\": 1\n    }\n  },\n  \"permissions\": {\n    \"allow\": [\n      \"Read\"\n    ],\n    \"deny\": [\n      \"Bash(rm:*)\"\n    ]\n  }\n}\n";
    fs::write(dom_home.join("mcp.json"), orig_mcp).unwrap();
    fs::write(dom_home.join("settings.json"), orig_settings).unwrap();

    // Create mock WorkBuddy.app so CLI launcher is detected too
    let app_bundle = sb.home.join("Applications").join("WorkBuddy.app");
    make_executable(&app_bundle.join("Contents/MacOS/Electron"), "#!/bin/sh\n");
    make_executable(
        &app_bundle.join("Contents/Resources/app.asar.unpacked/cli/bin/codebuddy"),
        "// cli\n",
    );

    let wb = WorkBuddyInstallerAdapter::workbuddy();

    // Apply unified Domestic peer
    let res = wb.apply(&sb.installer_paths, false, None).unwrap();
    assert!(res.changed);
    let res_idem = wb.apply(&sb.installer_paths, false, None).unwrap();
    assert!(!res_idem.changed);

    // Detects as installed + applied + dual-mode running_cli
    let det = wb.detect(&sb.installer_paths).unwrap();
    assert!(det.installed && det.applied && det.running_cli);
    assert!(det.supports_gui && det.supports_cli);

    // mcp.json points directly to peer=workbuddy
    let patched_mcp: serde_json::Value =
        serde_json::from_slice(&fs::read(dom_home.join("mcp.json")).unwrap()).unwrap();
    let flock_url = patched_mcp["mcpServers"]["flock"]["url"].as_str().unwrap();
    assert!(flock_url.contains("peer=workbuddy"));
    assert!(!flock_url.contains("peer=workbuddy_cli"));

    // Verify settings.json preserved all non-flock fields + user allowlist entry
    let patched_settings: serde_json::Value =
        serde_json::from_slice(&fs::read(dom_home.join("settings.json")).unwrap()).unwrap();
    assert_eq!(patched_settings["sandbox"]["enabled"], json!(true));
    assert_eq!(patched_settings["claw"]["mode"], json!("local"));
    assert_eq!(patched_settings["enabledPlugins"]["foo"], json!(true));
    assert_eq!(patched_settings["skillOverrides"]["s1"], json!(false));
    assert_eq!(patched_settings["pluginConfigs"]["p1"]["x"], json!(1));
    assert_eq!(patched_settings["permissions"]["deny"], json!(["Bash(rm:*)"]));
    let allow = patched_settings["permissions"]["allow"].as_array().unwrap();
    assert_eq!(allow[0], json!("Read"));
    for entry in WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES {
        assert!(allow.iter().any(|v| v.as_str() == Some(*entry)));
    }

    // Doctor passes
    assert!(wb.doctor(&sb.installer_paths).unwrap().iter().all(|c| c.ok));

    // Simulate legacy stash with `applied_peers: ["workbuddy", "workbuddy_cli"]` -> re-apply
    // cleanly migrates it without `applied_peers`, and rollback restores exact pre-Flock bytes.
    let mut stash = load_stash(&sb.installer_paths).unwrap();
    let cur_entry = stash.adapters.get("workbuddy").unwrap().clone();
    let mut legacy_obj = cur_entry.as_object().unwrap().clone();
    legacy_obj.insert(
        "applied_peers".to_string(),
        json!(["workbuddy", "workbuddy_cli"]),
    );
    stash
        .adapters
        .insert("workbuddy".to_string(), serde_json::Value::Object(legacy_obj));
    save_stash(&sb.installer_paths, &stash).unwrap();

    let res_mig = wb.apply(&sb.installer_paths, false, None).unwrap();
    assert!(!res_mig.changed);
    let migrated_stash = load_stash(&sb.installer_paths).unwrap();
    assert!(
        migrated_stash.adapters["workbuddy"]
            .get("applied_peers")
            .is_none(),
        "re-apply must strip legacy applied_peers field"
    );

    let rb = wb.rollback(&sb.installer_paths, false, None).unwrap();
    assert!(rb.changed);
    assert_eq!(fs::read(dom_home.join("mcp.json")).unwrap(), orig_mcp);
    assert_eq!(fs::read(dom_home.join("settings.json")).unwrap(), orig_settings);
    assert!(!wb.detect(&sb.installer_paths).unwrap().applied);

    // Legacy `workbuddy_cli` stash key + stale `peer=workbuddy_cli` URL is flagged as url_drift
    // and cleanly migrated on apply/rollback.
    fs::write(
        dom_home.join("mcp.json"),
        serde_json::to_vec_pretty(&json!({
            "mcpServers": {
                "flock": { "type": "http", "url": "http://127.0.0.1:47200/mcp?peer=workbuddy_cli&token=old" }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let mut legacy_cli_stash = load_stash(&sb.installer_paths).unwrap();
    legacy_cli_stash.adapters.insert(
        "workbuddy_cli".to_string(),
        json!({
            "applied_at": 1,
            "mcp_json": { "path": dom_home.join("mcp.json").display().to_string(), "existed_before": true, "parent_existed_before": true },
            "settings_json": { "path": dom_home.join("settings.json").display().to_string(), "existed_before": true, "parent_existed_before": true }
        }),
    );
    save_stash(&sb.installer_paths, &legacy_cli_stash).unwrap();

    let det_legacy = wb.detect(&sb.installer_paths).unwrap();
    assert!(!det_legacy.applied);
    assert!(det_legacy.details.contains("url_drift=true"));

    wb.apply(&sb.installer_paths, false, None).unwrap();
    let after_mig = load_stash(&sb.installer_paths).unwrap();
    assert!(!after_mig.adapters.contains_key("workbuddy_cli"));
    assert!(after_mig.adapters.contains_key("workbuddy"));
    assert!(wb.detect(&sb.installer_paths).unwrap().applied);
}

#[test]
fn registry_apply_all_and_rollback_all_international_from_scratch() {
    let sb = Sandbox::new();
    let intl_home = sb.wb_home(WorkBuddyVariant::International);
    fs::create_dir_all(&intl_home).unwrap();
    let app_bundle = sb.home.join("Applications").join("WorkBuddy AI.app");
    make_executable(&app_bundle.join("Contents/MacOS/Electron"), "#!/bin/sh\n");
    make_executable(
        &app_bundle.join("Contents/Resources/app.asar.unpacked/cli/bin/codebuddy"),
        "// cli\n",
    );

    let mut reg = InstallerAdapterRegistry::new();
    for adapter in WorkBuddyInstallerAdapter::all_boxed() {
        reg.register(adapter);
    }

    let apply_all = reg
        .apply_target(&sb.installer_paths, HarnessTarget::All, false)
        .unwrap();
    assert!(apply_all.changed);
    assert!(intl_home.join("mcp.json").is_file());
    assert!(intl_home.join("mcp-approvals.json").is_file());
    assert!(intl_home.join("settings.json").is_file());

    // Rollback All removes newly-created empty mcp.json, mcp-approvals.json, and settings.json cleanly
    let rb_all = reg
        .rollback_target(&sb.installer_paths, HarnessTarget::All, false)
        .unwrap();
    assert!(rb_all.changed);
    assert!(!intl_home.join("mcp.json").exists());
    assert!(!intl_home.join("mcp-approvals.json").exists());
    assert!(!intl_home.join("settings.json").exists());
}

#[test]
fn process_classification_separates_variants_helpers_sidecars_and_cli() {
    // 1. Electron GUI main + helpers + --serve / --prewarm sidecars classify as (true, false)
    let gui_sidecar_procs = vec![
        "/Applications/WorkBuddy.app/Contents/MacOS/Electron --flag".to_string(),
        "/Applications/WorkBuddy.app/Contents/Frameworks/WorkBuddy Helper.app/Contents/MacOS/WorkBuddy Helper --type=renderer".to_string(),
        "/Applications/WorkBuddy.app/Contents/MacOS/Electron /Applications/WorkBuddy.app/Contents/Resources/app.asar.unpacked/cli/bin/codebuddy --serve --port 9123".to_string(),
        "/Applications/WorkBuddy.app/Contents/MacOS/Electron /Applications/WorkBuddy.app/Contents/Resources/app.asar.unpacked/cli/bin/codebuddy --prewarm".to_string(),
    ];
    assert_eq!(
        classify_workbuddy_processes(WorkBuddyVariant::Domestic, &gui_sidecar_procs),
        (true, false)
    );
    assert_eq!(
        classify_workbuddy_processes(WorkBuddyVariant::International, &gui_sidecar_procs),
        (false, false)
    );

    // Helper / --serve / --prewarm alone still classify as GUI only, never CLI
    for single in &gui_sidecar_procs[1..] {
        assert_eq!(
            classify_workbuddy_processes(WorkBuddyVariant::Domestic, std::slice::from_ref(single)),
            (true, false),
            "expected (true, false) for {single}"
        );
    }

    // 2. Standalone -p (even if prompt mentions --serve) and interactive CLI classify as (false, true)
    let cli_only_procs = vec![
        "/Applications/WorkBuddy.app/Contents/MacOS/Electron /Applications/WorkBuddy.app/Contents/Resources/app.asar.unpacked/cli/bin/codebuddy -p check --serve".to_string(),
    ];
    assert_eq!(
        classify_workbuddy_processes(WorkBuddyVariant::Domestic, &cli_only_procs),
        (false, true)
    );
    let interactive_cli = vec![
        "/Applications/WorkBuddy.app/Contents/MacOS/Electron /Applications/WorkBuddy.app/Contents/Resources/app.asar.unpacked/cli/bin/codebuddy".to_string(),
    ];
    assert_eq!(
        classify_workbuddy_processes(WorkBuddyVariant::Domestic, &interactive_cli),
        (false, true)
    );

    // 3. International helpers/sidecars stay isolated from Domestic
    let intl_procs = vec![
        "/Applications/WorkBuddy AI.app/Contents/Frameworks/WorkBuddy AI Helper.app/Contents/MacOS/WorkBuddy AI Helper".to_string(),
        "/Applications/WorkBuddy AI.app/Contents/MacOS/Electron /Applications/WorkBuddy AI.app/Contents/Resources/app.asar.unpacked/cli/bin/codebuddy --serve".to_string(),
    ];
    assert_eq!(
        classify_workbuddy_processes(WorkBuddyVariant::Domestic, &intl_procs),
        (false, false)
    );
    assert_eq!(
        classify_workbuddy_processes(WorkBuddyVariant::International, &intl_procs),
        (true, false)
    );

    // 4. Simultaneous GUI + standalone CLI yields (true, true)
    let both = vec![
        gui_sidecar_procs[0].clone(),
        cli_only_procs[0].clone(),
    ];
    assert_eq!(
        classify_workbuddy_processes(WorkBuddyVariant::Domestic, &both),
        (true, true)
    );
}

#[test]
fn sessiongraph_tencent_jsonl_and_readonly_workbuddy_db() {
    let sb = Sandbox::new();

    for (variant, sid, cwd, title, custom_title) in [
        (
            WorkBuddyVariant::Domestic,
            "wb-sess-1",
            "/tmp/repo-dom",
            "Auto Title",
            Some("Custom Domestic Title"),
        ),
        (
            WorkBuddyVariant::International,
            "wbai-sess-1",
            "/tmp/repo-intl",
            "Intl Title",
            None,
        ),
    ] {
        let root = sb.wb_home(variant);
        let proj_dir = root.join("projects").join("tmp-repo");
        fs::create_dir_all(&proj_dir).unwrap();

        let jsonl = [
            json!({
                "type": "session-meta",
                "id": "meta-1",
                "sessionId": sid,
                "timestamp": 1790526613000i64,
                "meta": { "codebuddy.ai/hostKind": "workbuddy" }
            }),
            json!({
                "type": "message",
                "role": "user",
                "timestamp": 1790526614000i64,
                "sessionId": sid,
                "cwd": cwd,
                "content": [{ "type": "input_text", "text": "Inspect the build error" }]
            }),
            json!({
                "type": "reasoning",
                "timestamp": 1790526615000i64,
                "sessionId": sid,
                "content": [],
                "rawContent": [{ "type": "reasoning_text", "text": "Checking Cargo.toml dependencies" }]
            }),
            json!({
                "type": "function_call",
                "timestamp": 1790526616000i64,
                "sessionId": sid,
                "callId": "call_1",
                "name": "Bash",
                "arguments": "{\"command\":\"cargo check\"}"
            }),
            json!({
                "type": "function_call_result",
                "timestamp": 1790526617000i64,
                "sessionId": sid,
                "callId": "call_1",
                "name": "Bash",
                "status": "completed",
                "output": { "type": "text", "text": "Finished dev profile" }
            }),
            json!({
                "type": "message",
                "role": "assistant",
                "timestamp": 1790526618000i64,
                "sessionId": sid,
                "content": [{ "type": "output_text", "text": "Build succeeded cleanly." }]
            }),
            json!({
                "type": "ai-title",
                "timestamp": 1790526619000i64,
                "sessionId": sid,
                "aiTitle": "AI Generated Title"
            }),
        ]
        .iter()
        .map(|v| serde_json::to_string(v).unwrap())
        .collect::<Vec<_>>()
        .join("\n");

        fs::write(proj_dir.join(format!("{sid}.jsonl")), format!("{jsonl}\n")).unwrap();

        // Populate workbuddy.db including a DB-only session and a deleted session
        let conn = Connection::open(root.join("workbuddy.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                cwd TEXT NOT NULL,
                title TEXT,
                custom_title TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                deleted_at INTEGER
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, cwd, title, custom_title, created_at, updated_at, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL)",
            rusqlite::params![sid, cwd, title, custom_title, 1790526613000i64, 1790526620000i64],
        )
        .unwrap();
        let db_only_id = format!("{sid}-db-only");
        conn.execute(
            "INSERT INTO sessions (id, cwd, title, custom_title, created_at, updated_at, deleted_at)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, -1)",
            rusqlite::params![db_only_id, cwd, "DB Only Session", 1790526621000i64, 1790526622000i64],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, cwd, title, custom_title, created_at, updated_at, deleted_at)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5, 1790526625000)",
            rusqlite::params!["deleted-sess", cwd, "Deleted", 1790526621000i64, 1790526622000i64],
        )
        .unwrap();
    }

    let dom_scanner = WorkBuddySessionScanner::with_layout(sb.layout(WorkBuddyVariant::Domestic));
    let intl_scanner =
        WorkBuddySessionScanner::with_layout(sb.layout(WorkBuddyVariant::International));

    let cfg = SessionGraphConfig::isolated(sb.flock_home.join("sg.db"));
    // Path traversal rejection on locate_session_log
    assert!(dom_scanner.locate_session_log(&cfg, "../secret").is_none());
    assert!(dom_scanner.locate_session_log(&cfg, "wb-sess-1").is_some());

    let engine = SessionGraphEngine::with_scanners(
        cfg,
        vec![Box::new(dom_scanner), Box::new(intl_scanner)],
    );
    let report = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(report.sessions, 4); // 2 JSONL + 2 DB-only (deleted-sess excluded)

    // Verify work record extraction on Domestic JSONL
    let wr = engine.read_work_record(&WorkRecordRequest {
        source: Some("workbuddy".to_string()),
        session_id: "wb-sess-1".to_string(),
        target_time_ms: Some(1790526618000),
        message_content: Some("Build succeeded cleanly.".to_string()),
        max_steps: None,
    });
    assert!(wr.available);
    assert_eq!(wr.source.as_deref(), Some("workbuddy"));
    assert_eq!(wr.steps.len(), 4);
    assert_eq!(wr.steps[0].kind, WorkStepKind::Thinking);
    assert_eq!(wr.steps[1].kind, WorkStepKind::ToolCall);
    assert_eq!(wr.steps[2].kind, WorkStepKind::ToolResult);
    assert_eq!(wr.steps[3].kind, WorkStepKind::Text);

    // Direct parse_workbuddy_jsonl check on custom_title precedence verified via DB-enriched parse
    let parsed_only = parse_workbuddy_jsonl(
        &fs::read_to_string(sb.wb_home(WorkBuddyVariant::Domestic).join("projects/tmp-repo/wb-sess-1.jsonl")).unwrap(),
    );
    assert_eq!(parsed_only.title.as_deref(), Some("AI Generated Title"));
    assert_eq!(parsed_only.turn_count, 1);
}

#[test]
fn assets_deduplication_skill_filters_and_host_bound_mcp() {
    let sb = Sandbox::new();
    let dom_home = sb.wb_home(WorkBuddyVariant::Domestic);
    let intl_home = sb.wb_home(WorkBuddyVariant::International);
    fs::create_dir_all(dom_home.join("skills")).unwrap();
    fs::create_dir_all(intl_home.join("skills")).unwrap();

    fs::write(
        dom_home.join("mcp.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "context7": { "command": "npx", "args": ["-y", "@upstash/context7-mcp"] },
                "weixinpay_internal": { "command": "/Applications/WorkBuddy.app/Contents/Resources/weixinpay-mcp" },
                "sheetagent_internal": { "command": "node", "args": ["sheetagent/server.js"] }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        intl_home.join("mcp.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "fetch": { "type": "http", "url": "https://example.com/mcp" }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // Valid skill, hidden dir, and dir without SKILL.md
    let valid_skill = dom_home.join("skills/good-skill");
    fs::create_dir_all(&valid_skill).unwrap();
    fs::write(
        valid_skill.join("SKILL.md"),
        "---\nname: good-skill\ndescription: Valid skill\n---\n# Good\n",
    )
    .unwrap();
    let hidden_skill = dom_home.join("skills/.hidden-skill");
    fs::create_dir_all(&hidden_skill).unwrap();
    fs::write(hidden_skill.join("SKILL.md"), "# Hidden\n").unwrap();
    let invalid_skill = dom_home.join("skills/no-manifest");
    fs::create_dir_all(&invalid_skill).unwrap();
    fs::write(invalid_skill.join("README.md"), "# Missing SKILL.md\n").unwrap();

    assert_eq!(
        scan_valid_skill_dirs(&dom_home.join("skills")),
        vec![valid_skill]
    );

    let mut paths = sb.asset_paths();
    let providers = WorkBuddyAssetProvider::all_arcs();
    assert_eq!(providers.len(), 2);
    assert_eq!(providers[0].peer_id(), "workbuddy");
    assert_eq!(providers[1].peer_id(), "workbuddy_ai");
    for provider in providers {
        paths.register_provider(provider);
    }

    // External probes suppressed and 2 canonical targets yielded (workbuddy + workbuddy_ai)
    let ext = list_external_sources(&paths).unwrap();
    assert!(!ext.iter().any(|s| s.id == "external:workbuddy"));
    assert!(!ext.iter().any(|s| s.id == "external:workbuddy-ai"));

    let mcp_targets = paths.mcp_scan_targets();
    assert_eq!(
        mcp_targets
            .iter()
            .filter(|t| t.harness.starts_with("workbuddy"))
            .count(),
        2
    );
    let skill_targets = paths.skill_scan_targets();
    assert_eq!(
        skill_targets
            .iter()
            .filter(|t| t.harness.starts_with("workbuddy"))
            .count(),
        2
    );

    // Host-bound MCPs excluded from scan_unmanaged_mcps while portable ones are discovered without duplicates
    let scanned_mcp = scan_unmanaged_mcps(&paths).unwrap();
    let mcp_ids: Vec<&str> = scanned_mcp.iter().map(|g| g.id.as_str()).collect();
    assert!(mcp_ids.contains(&"context7"));
    assert!(mcp_ids.contains(&"fetch"));
    assert!(!mcp_ids.contains(&"weixinpay_internal"));
    assert!(!mcp_ids.contains(&"sheetagent_internal"));
    assert!(scanned_mcp.iter().all(|g| g.instances.len() == 1));

    // Skill scan finds only good-skill without duplicates
    let scanned_skills = scan_unmanaged_skills(&paths).unwrap();
    let skill_ids: Vec<&str> = scanned_skills.iter().map(|g| g.id.as_str()).collect();
    assert_eq!(skill_ids, vec!["good-skill"]);
    assert!(!scanned_skills[0].has_conflict);
    assert_eq!(scanned_skills[0].instances.len(), 1);

    // Enabling `workbuddy` links into ~/.workbuddy/skills/ without touching ~/.workbuddy-ai/
    create_or_update_skill(
        &paths,
        "shared-wb-skill",
        "---\nname: shared-wb-skill\ndescription: Shared\n---\n# Shared\n",
        BTreeSet::from(["workbuddy".to_string()]),
    )
    .unwrap();
    assert!(dom_home.join("skills/shared-wb-skill").exists());
    assert!(!intl_home.join("skills/shared-wb-skill").exists());

    // Direct provider host-bound checks
    let provider = WorkBuddyAssetProvider::workbuddy();
    assert!(provider.is_host_bound_mcp(
        &McpTransport::Stdio {
            command: "/Applications/WorkBuddy AI.app/Contents/Resources/helper".to_string(),
            args: vec![],
            env: BTreeMap::new(),
            cwd: None,
        },
        None,
    ));
    assert!(provider.is_host_bound_mcp(
        &McpTransport::Http {
            url: "https://internal.example/weixinpay".to_string(),
            headers: BTreeMap::new(),
        },
        None,
    ));
    assert!(provider.is_host_bound_mcp(
        &McpTransport::Stdio {
            command: "node".to_string(),
            args: vec!["sheetagent.js".to_string()],
            env: BTreeMap::new(),
            cwd: None,
        },
        None,
    ));
}

#[test]
fn cli_stream_args_env_and_ndjson_parser() {
    let sb = Sandbox::new();
    let dom = sb.layout(WorkBuddyVariant::Domestic);
    let snap_dir = dom.product_snapshots_dir();
    fs::create_dir_all(&snap_dir).unwrap();
    let snap = snap_dir.join("acc-product-config-v3-999-test.json");
    fs::write(&snap, "{}").unwrap();

    let env_vars = build_workbuddy_env(&dom, None);
    let env_map: BTreeMap<&str, String> = env_vars.into_iter().collect();
    assert_eq!(env_map.get("ELECTRON_RUN_AS_NODE").map(String::as_str), Some("1"));
    assert_eq!(
        env_map
            .get("CODEBUDDY_FORCE_LITE_WB_BUNDLE")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        env_map.get("CODEBUDDY_CONFIG_DIR").map(String::as_str),
        Some(dom.workbuddy_home.to_string_lossy().as_ref())
    );
    assert_eq!(
        env_map.get("ACC_PRODUCT_CONFIG_PATH").map(String::as_str),
        Some(snap.to_string_lossy().as_ref())
    );

    let args = build_workbuddy_args(
        &WorkBuddyCliMode::Resume {
            session_id: "wb-1".to_string(),
            cwd: Some("/tmp/ws".to_string()),
        },
        "hello",
    );
    assert!(args.windows(2).any(|w| w == ["--output-format", "stream-json"]));
    assert!(args.windows(2).any(|w| w == ["--resume", "wb-1"]));
    assert!(args.windows(2).any(|w| w == ["--add-dir", "/tmp/ws"]));
    assert!(
        args.windows(2).any(|w| w == ["--", "hello"]),
        "build_workbuddy_args must emit `--` before prompt so variadic --allowedTools cannot swallow it"
    );
    assert!(
        !args.iter().any(|a| a == "--mcp-config"),
        "built-in CLI must share mcp.json directly via CODEBUDDY_CONFIG_DIR without --mcp-config"
    );
    assert!(!args.iter().any(|a| a == "--model" || a == "--provider"));

    let mut parser = WorkBuddyStreamParser::new("workbuddy", "pending", None, None);
    let d1 = parser.parse_line(r#"{"type":"system","subtype":"init","session_id":"wb-real-9"}"#);
    assert!(d1.is_empty());
    assert_eq!(parser.discovered_session_id(), Some("wb-real-9"));

    let d2 = parser.parse_line(
        r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi "}}}"#,
    );
    assert_eq!(d2.len(), 1);
    assert_eq!(d2[0].kind, StreamDeltaKind::Text);
    assert_eq!(d2[0].session_id, "wb-real-9");

    let _ = parser.parse_line(r#"{"type":"result","subtype":"success","result":"Hi there"}"#);
    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("wb-real-9"));
    assert_eq!(summary.final_response.as_deref(), Some("Hi there"));
    assert!(!summary.is_error);
}

#[tokio::test]
async fn runtime_dispatch_preference_cli_dispatch_anti_echo_and_auth_error() {
    let sb = Sandbox::new();
    let dom = sb.layout(WorkBuddyVariant::Domestic);
    fs::create_dir_all(&dom.workbuddy_home).unwrap();

    // 1. Setup mock Electron + cli/bin/codebuddy bundle
    let app_bundle = sb.home.join("Applications").join("WorkBuddy.app");
    let electron = app_bundle.join("Contents/MacOS/Electron");
    let cli_script = app_bundle.join("Contents/Resources/app.asar.unpacked/cli/bin/codebuddy");
    let fallback_prod = app_bundle.join("Contents/Resources/app.asar.unpacked/cli/product.json");
    fs::create_dir_all(fallback_prod.parent().unwrap()).unwrap();
    fs::write(&fallback_prod, "{}").unwrap();
    make_executable(&cli_script, "// entry\n");

    let captured_args_log = sb._tmp.path().join("captured-args.txt");
    let captured_env_log = sb._tmp.path().join("captured-env.txt");
    let script_body = format!(
        r#"#!/bin/sh
set -eu
SCRIPT_ARG="$1"
shift
printf "%s\n" "$*" > "{args_log}"
printf "%s|%s|%s|%s|%s\n" "$SCRIPT_ARG" "${{ELECTRON_RUN_AS_NODE:-}}" "${{CODEBUDDY_FORCE_LITE_WB_BUNDLE:-}}" "${{CODEBUDDY_CONFIG_DIR:-}}" "${{ACC_PRODUCT_CONFIG_PATH:-}}" > "{env_log}"
printf '{{"type":"system","subtype":"init","session_id":"wb-live-42"}}\n'
printf '{{"type":"assistant","message":{{"content":[{{"type":"text","text":"Reply from WorkBuddy CLI"}}]}}}}\n'
printf '{{"type":"result","subtype":"success","session_id":"wb-live-42","result":"Reply from WorkBuddy CLI"}}\n'
"#,
        args_log = captured_args_log.display(),
        env_log = captured_env_log.display(),
    );
    make_executable(&electron, &script_body);

    // AppOnly refuses inbound dispatch cleanly for both variants (even when CLI launcher exists)
    for variant in WorkBuddyVariant::ALL {
        let rt_app_only = WorkBuddyRuntimeAdapter::for_variant(variant)
            .with_layout(sb.layout(variant))
            .with_app_bundle_override(Some(app_bundle.clone()), false);
        let caps = rt_app_only.capabilities();
        assert!(caps.supports_gui);
        assert!(caps.supports_cli);
        assert!(caps.supports_live_stream);
        assert_eq!(rt_app_only.kind(), variant.harness_kind());

        let profile_app_only = peer_profile(variant, DispatchPreference::AppOnly);
        assert!(!rt_app_only.is_online(&profile_app_only).await);
        let outcome = rt_app_only
            .dispatch(AdapterDispatchRequest {
                peer: profile_app_only,
                room_id: "room-1".to_string(),
                session_key: "new-1".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: None,
                },
                messages: vec![ChatMessage {
                    id: "m1".to_string(),
                    room_id: "room-1".to_string(),
                    from_peer: "user".to_string(),
                    from_session: None,
                    content: "ping".to_string(),
                    reply_to: None,
                    hop_count: 0,
                    attachments: vec![],
                    created_at: 1000,
                }],
                caller_workspace: None,
                is_new_session: true,
            })
            .await
            .unwrap();
        assert!(!outcome.delivered);
        assert!(
            outcome
                .defer_reason
                .as_deref()
                .is_some_and(|r| r.contains("GUI does not support external window prompt injection; use AppFirst or CliOnly"))
        );
    }

    // 2. AppFirst and CliOnly both dispatch via headless built-in CLI without --mcp-config
    let (ui_tx, mut ui_rx) = broadcast::channel(32);
    let rt = WorkBuddyRuntimeAdapter::workbuddy()
        .with_layout(dom.clone())
        .with_app_bundle_override(Some(app_bundle.clone()), false)
        .with_ui_tx(ui_tx);

    for pref in [DispatchPreference::AppFirst, DispatchPreference::CliOnly] {
        let profile = peer_profile(WorkBuddyVariant::Domestic, pref);
        assert!(rt.is_online(&profile).await);
        let out = rt
            .dispatch(AdapterDispatchRequest {
                peer: profile,
                room_id: "room-1".to_string(),
                session_key: "new-key".to_string(),
                strategy: SessionStrategy::New {
                    title: None,
                    cwd: Some(sb.home.to_string_lossy().into_owned()),
                },
                messages: vec![ChatMessage {
                    id: "m1".to_string(),
                    room_id: "room-1".to_string(),
                    from_peer: "user".to_string(),
                    from_session: None,
                    content: "hello".to_string(),
                    reply_to: None,
                    hop_count: 0,
                    attachments: vec![Attachment {
                        name: "note.txt".to_string(),
                        uri: None,
                        mime_type: None,
                        text: None,
                    }],
                    created_at: 2000,
                }],
                caller_workspace: Some(sb.home.to_string_lossy().into_owned()),
                is_new_session: true,
            })
            .await
            .unwrap();

        assert!(out.delivered);
        assert_eq!(out.actual_session_id, "wb-live-42");
        assert_eq!(out.direct_reply.as_deref(), Some("Reply from WorkBuddy CLI"));
        assert!(!rt.is_session_busy("workbuddy", "wb-live-42"));
    }

    let captured_args = fs::read_to_string(&captured_args_log).unwrap();
    assert!(!captured_args.contains("--mcp-config"));
    assert!(captured_args.contains("--output-format stream-json"));
    let captured_env = fs::read_to_string(&captured_env_log).unwrap();
    assert!(captured_env.contains(&format!(
        "{}|1|1|{}|{}",
        cli_script.display(),
        dom.workbuddy_home.display(),
        fallback_prod.display()
    )));

    // Confirm system:init bound BusySessionGuard / SessionUpdated event early
    let mut saw_busy_discovered = false;
    while let Ok(ev) = ui_rx.try_recv() {
        if let WsUiEvent::SessionUpdated(s) = ev
            && s.session_id == "wb-live-42"
            && s.run_state == RunState::Busy
        {
            saw_busy_discovered = true;
        }
    }
    assert!(saw_busy_discovered);

    // 3. Anti-echo suppresses direct_reply when sent_via_flock_send fires during turn
    let anti_echo_bin = sb._tmp.path().join("stub-anti-echo.sh");
    make_executable(
        &anti_echo_bin,
        r#"#!/bin/sh
printf '{"type":"system","subtype":"init","session_id":"wb-live-42"}\n'
printf '{"type":"result","subtype":"success","session_id":"wb-live-42","result":"duplicate"}\n'
"#,
    );
    let rt_echo = WorkBuddyRuntimeAdapter::workbuddy()
        .with_layout(dom.clone())
        .with_binary_override(Some(anti_echo_bin), false);
    rt_echo
        .on_outbound_message(
            "workbuddy",
            &ChatMessage {
                id: "out-1".to_string(),
                room_id: "room-2".to_string(),
                from_peer: "workbuddy".to_string(),
                from_session: Some("wb-live-42".to_string()),
                content: "already sent".to_string(),
                reply_to: None,
                hop_count: 0,
                attachments: vec![],
                created_at: flock_core::now_unix_ms() + 60_000,
            },
        )
        .await;
    let app_first_profile = peer_profile(WorkBuddyVariant::Domestic, DispatchPreference::AppFirst);
    let echo_out = rt_echo
        .dispatch(AdapterDispatchRequest {
            peer: app_first_profile.clone(),
            room_id: "room-2".to_string(),
            session_key: "wb-live-42".to_string(),
            strategy: SessionStrategy::Existing {
                session_id: "wb-live-42".to_string(),
            },
            messages: vec![],
            caller_workspace: None,
            is_new_session: false,
        })
        .await
        .unwrap();
    assert!(echo_out.delivered);
    assert_eq!(echo_out.direct_reply, None);

    // 4. "Authentication required. Please use /login" surfaces actionable PermissionDenied error
    let auth_fail_bin = sb._tmp.path().join("stub-auth-fail.sh");
    make_executable(
        &auth_fail_bin,
        &format!(
            "#!/bin/sh\necho '{WORKBUDDY_AUTH_REQUIRED_MARKER}' >&2\nexit 1\n"
        ),
    );
    let rt_auth = WorkBuddyRuntimeAdapter::workbuddy_ai()
        .with_layout(sb.layout(WorkBuddyVariant::International))
        .with_binary_override(Some(auth_fail_bin), false);
    let err = rt_auth
        .dispatch(AdapterDispatchRequest {
            peer: peer_profile(WorkBuddyVariant::International, DispatchPreference::CliOnly),
            room_id: "room-3".to_string(),
            session_key: "new-auth".to_string(),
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
    let msg = err.to_string();
    assert!(msg.contains(WORKBUDDY_AUTH_REQUIRED_MARKER));
    assert!(msg.contains("keyblob"));

    // 5. list_sessions and resolve_auto_session workspace alignment
    let proj_dir = dom.projects_dir().join("tmp-ws");
    fs::create_dir_all(&proj_dir).unwrap();
    fs::write(
        proj_dir.join("wb-auto-1.jsonl"),
        format!(
            "{}\n{}\n",
            json!({"type":"message","role":"user","timestamp":1790526614000i64,"sessionId":"wb-auto-1","cwd":"/tmp/ws-a","content":[{"type":"input_text","text":"Work on A"}]}),
            json!({"type":"message","role":"assistant","timestamp":1790526615000i64,"sessionId":"wb-auto-1","content":[{"type":"output_text","text":"Done A"}]})
        ),
    )
    .unwrap();
    let listed = rt
        .list_sessions(&app_first_profile, &SessionFilter::default())
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].session_id, "wb-auto-1");

    let matched = rt
        .resolve_auto_session(
            &app_first_profile,
            &AdapterRoutingContext {
                room_id: "r1".to_string(),
                caller_workspace: Some("/tmp/ws-a".to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(matched.as_deref(), Some("wb-auto-1"));

    let mismatched = rt
        .resolve_auto_session(
            &app_first_profile,
            &AdapterRoutingContext {
                room_id: "r1".to_string(),
                caller_workspace: Some("/tmp/ws-other".to_string()),
                strategy: SessionStrategy::Auto,
            },
        )
        .await
        .unwrap();
    assert_eq!(mismatched, None);
}

#[test]
fn windows_unpacked_launcher_and_allowlist_guard_rejection() {
    let sb = Sandbox::new();
    let dom = sb.layout(WorkBuddyVariant::Domestic);

    // Windows unpacked app dir with WorkBuddy.exe and resources/app.asar.unpacked/cli/bin/codebuddy
    let win_dir = sb._tmp.path().join("Programs").join("WorkBuddy");
    let win_exe = win_dir.join("WorkBuddy.exe");
    let win_cli = win_dir.join("resources/app.asar.unpacked/cli/bin/codebuddy");
    make_executable(&win_exe, "exe");
    make_executable(&win_cli, "// cli");
    let launcher_exe = dom
        .resolve_cli_launcher(Some(&win_exe), false)
        .expect("Windows exe launcher");
    assert_eq!(launcher_exe.executable, win_exe);
    assert_eq!(launcher_exe.cli_script, win_cli);
    assert!(launcher_exe.is_electron);

    // When node.exe is alongside WorkBuddy.exe, node.exe is preferred with is_electron=false
    let node_exe = win_dir.join("node.exe");
    make_executable(&node_exe, "node");
    let launcher_node = dom
        .resolve_cli_launcher(Some(&win_exe), false)
        .expect("Windows node launcher");
    assert_eq!(launcher_node.executable, node_exe);
    assert!(!launcher_node.is_electron);

    // verify_json_allowlist_zero_interference rejects tampering with sandbox/claw/enabledPlugins
    let orig = br#"{"sandbox":{"enabled":true},"claw":{"mode":"local"},"enabledPlugins":{"a":true},"permissions":{"allow":["Read"]}}"#;
    let tampered = br#"{"sandbox":{"enabled":false},"claw":{"mode":"local"},"enabledPlugins":{"a":true},"permissions":{"allow":["Read","mcp__flock__flock_send"]}}"#;
    assert!(
        verify_json_allowlist_zero_interference(
            orig,
            tampered,
            &["permissions", "allow"],
            WORKBUDDY_FLOCK_MCP_PERMISSION_ENTRIES
        )
        .is_err()
    );
}

#[test]
fn installer_detects_token_stale_and_permissions_drift_and_corrupt_db_gracefully() {
    let sb = Sandbox::new();
    let dom_home = sb.wb_home(WorkBuddyVariant::Domestic);
    fs::create_dir_all(&dom_home).unwrap();

    let adapter = WorkBuddyInstallerAdapter::workbuddy();
    adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(adapter.detect(&sb.installer_paths).unwrap().applied);

    // Rotate auth.token -> token_stale=true
    fs::write(sb.flock_home.join("auth.token"), "rotated-token\n").unwrap();
    let det_stale = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_stale.applied);
    assert!(det_stale.details.contains("token_stale=true"));

    // Re-apply syncs token, then strip one permission -> permissions_drift=true
    adapter.apply(&sb.installer_paths, false, None).unwrap();
    let mut settings: serde_json::Value =
        serde_json::from_slice(&fs::read(dom_home.join("settings.json")).unwrap()).unwrap();
    settings["permissions"]["allow"]
        .as_array_mut()
        .unwrap()
        .pop();
    fs::write(
        dom_home.join("settings.json"),
        serde_json::to_vec_pretty(&settings).unwrap(),
    )
    .unwrap();
    let det_drift = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det_drift.applied);
    assert!(det_drift.details.contains("permissions_drift=true"));

    // Corrupt workbuddy.db is skipped gracefully while JSONL still indexes & extracts error WorkRecord
    fs::write(dom_home.join("workbuddy.db"), b"not a sqlite file").unwrap();
    let proj = dom_home.join("projects").join("tmp-proj");
    fs::create_dir_all(&proj).unwrap();
    let log_path = proj.join("wb-err-1.jsonl");
    fs::write(
        &log_path,
        format!(
            "{}\n{}\n{}\n",
            json!({"type":"message","role":"user","timestamp":1790526700000i64,"sessionId":"wb-err-1","cwd":"/tmp/proj","content":[{"type":"input_text","text":"Send update"}]}),
            json!({"type":"function_call","timestamp":1790526701000i64,"sessionId":"wb-err-1","callId":"c1","name":"mcp__flock__flock_send","arguments":{"content":"hello room"}}),
            json!({"type":"function_call_result","timestamp":1790526702000i64,"sessionId":"wb-err-1","callId":"c1","name":"mcp__flock__flock_send","status":"error","output":"network error"})
        ),
    )
    .unwrap();

    let scanner = WorkBuddySessionScanner::with_layout(sb.layout(WorkBuddyVariant::Domestic));
    let engine = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(sb.flock_home.join("sg-corrupt.db")),
        vec![Box::new(scanner)],
    );
    let r1 = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(r1.sessions, 1);

    let wr = engine.read_work_record(&WorkRecordRequest {
        source: Some("workbuddy".to_string()),
        session_id: "wb-err-1".to_string(),
        target_time_ms: None,
        message_content: Some("hello room".to_string()),
        max_steps: None,
    });
    assert!(wr.available);
    assert_eq!(wr.steps.len(), 2);
    assert_eq!(wr.steps[0].kind, WorkStepKind::ToolCall);
    assert_eq!(wr.steps[1].kind, WorkStepKind::ToolResult);
    assert_eq!(wr.steps[1].is_error, Some(true));

    // Incremental re-index picks up appended JSONL line
    std::thread::sleep(Duration::from_millis(20));
    let mut existing = fs::read_to_string(&log_path).unwrap();
    existing.push_str(&format!(
        "{}\n",
        json!({"type":"message","role":"assistant","timestamp":1790526705000i64,"sessionId":"wb-err-1","content":[{"type":"output_text","text":"Retried and done."}]})
    ));
    fs::write(&log_path, existing).unwrap();
    let r2 = engine.index(IndexRequest::default()).unwrap();
    assert_eq!(r2.sessions, 1);
    assert_eq!(r2.updated, 1);
}

#[tokio::test]
async fn runtime_international_cli_routing_and_concurrent_busy_guard() {
    let sb = Sandbox::new();
    let intl = sb.layout(WorkBuddyVariant::International);
    fs::create_dir_all(&intl.workbuddy_home).unwrap();

    let captured_args = sb._tmp.path().join("intl-args.txt");
    let captured_cfg_dir = sb._tmp.path().join("intl-cfg.txt");
    let stub = sb._tmp.path().join("intl-cli-stub.sh");
    make_executable(
        &stub,
        &format!(
            r#"#!/bin/sh
set -eu
printf "%s" "$*" > "{args_out}"
printf "%s" "${{CODEBUDDY_CONFIG_DIR:-}}" > "{cfg_out}"
printf '{{"type":"system","subtype":"init","session_id":"wbai-busy-1"}}\n'
sleep 0.35
printf '{{"type":"result","subtype":"success","session_id":"wbai-busy-1","result":"Intl done"}}\n'
"#,
            args_out = captured_args.display(),
            cfg_out = captured_cfg_dir.display(),
        ),
    );

    let rt = Arc::new(
        WorkBuddyRuntimeAdapter::workbuddy_ai()
            .with_layout(intl.clone())
            .with_binary_override(Some(stub), false),
    );
    let profile = peer_profile(WorkBuddyVariant::International, DispatchPreference::AppFirst);

    let req1 = AdapterDispatchRequest {
        peer: profile.clone(),
        room_id: "room-intl".to_string(),
        session_key: "wbai-busy-1".to_string(),
        strategy: SessionStrategy::Existing {
            session_id: "wbai-busy-1".to_string(),
        },
        messages: vec![],
        caller_workspace: None,
        is_new_session: false,
    };
    let req2 = req1.clone();

    let rt1 = Arc::clone(&rt);
    let h1 = tokio::spawn(async move { rt1.dispatch(req1).await.unwrap() });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(!rt.is_session_idle(&profile, "wbai-busy-1").await.unwrap());
    let out2 = rt.dispatch(req2).await.unwrap();
    assert!(!out2.delivered);
    assert!(out2.defer_reason.as_deref().is_some_and(|r| r.contains("busy")));

    let out1 = h1.await.unwrap();
    assert!(out1.delivered);
    assert_eq!(out1.direct_reply.as_deref(), Some("Intl done"));
    assert!(rt.is_session_idle(&profile, "wbai-busy-1").await.unwrap());

    assert!(
        !fs::read_to_string(&captured_args)
            .unwrap()
            .contains("--mcp-config")
    );
    assert_eq!(
        fs::read_to_string(&captured_cfg_dir).unwrap(),
        intl.workbuddy_home.to_string_lossy()
    );
}

#[test]
fn mcp_approvals_trust_store_zero_interference_drift_and_rollback() {
    let sb = Sandbox::new();
    let expected_key = compute_workbuddy_mcp_approval_key(
        "http://127.0.0.1:47200/mcp?peer=workbuddy_ai&token=abc",
    );
    // sha256("http://127.0.0.1:47200")::flock matching WorkBuddy's McpTrustStore
    assert_eq!(
        expected_key,
        "924f0fd32a9c077620886e80f50de306a68527155867ea51dca09482c33a630b::flock"
    );

    let intl_home = sb.wb_home(WorkBuddyVariant::International);
    fs::create_dir_all(&intl_home).unwrap();
    let orig_approvals = b"{\n  \"deadbeef::custom_other\": 1700000000000\n}\n";
    fs::write(intl_home.join("mcp-approvals.json"), orig_approvals).unwrap();

    let adapter = WorkBuddyInstallerAdapter::workbuddy_ai();
    let res = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(res.changed);
    assert!(res.needs_restart);

    let after: serde_json::Value =
        serde_json::from_slice(&fs::read(intl_home.join("mcp-approvals.json")).unwrap()).unwrap();
    assert_eq!(after["deadbeef::custom_other"], json!(1700000000000_i64));
    assert!(after[&expected_key].as_i64().is_some_and(|v| v > 0));

    // Idempotent re-apply keeps the existing timestamp untouched and reports changed=false
    let ts_before = after[&expected_key].as_i64().unwrap();
    let idem = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(!idem.changed);
    let after_idem: serde_json::Value =
        serde_json::from_slice(&fs::read(intl_home.join("mcp-approvals.json")).unwrap()).unwrap();
    assert_eq!(after_idem[&expected_key], json!(ts_before));

    // Deleting the flock approval key triggers detect drift + doctor failure
    fs::write(intl_home.join("mcp-approvals.json"), orig_approvals).unwrap();
    let det = adapter.detect(&sb.installer_paths).unwrap();
    assert!(!det.applied);
    assert!(det.details.contains("approval_missing=true"));
    let docs = adapter.doctor(&sb.installer_paths).unwrap();
    let approval_doc = docs
        .iter()
        .find(|c| c.name == "workbuddy_ai_mcp_approvals")
        .unwrap();
    assert!(!approval_doc.ok);

    // Re-applying repairs only mcp-approvals.json
    let repair = adapter.apply(&sb.installer_paths, false, None).unwrap();
    assert!(repair.changed);
    assert!(repair.needs_restart);
    assert!(adapter.detect(&sb.installer_paths).unwrap().applied);
    assert!(adapter.doctor(&sb.installer_paths).unwrap().iter().all(|c| c.ok));

    // Rollback restores exact pre-Flock mcp-approvals.json bytes
    let rb = adapter.rollback(&sb.installer_paths, false, None).unwrap();
    assert!(rb.changed);
    assert_eq!(
        fs::read(intl_home.join("mcp-approvals.json")).unwrap(),
        orig_approvals
    );
}

#[tokio::test]
async fn runtime_can_push_inbound_respects_app_only_cli_only_and_binary_override() {
    let sb = Sandbox::new();
    let intl = sb.layout(WorkBuddyVariant::International);
    fs::create_dir_all(&intl.workbuddy_home).unwrap();

    let stub = sb._tmp.path().join("wb-cli-stub.sh");
    make_executable(&stub, "#!/bin/sh\nexit 0\n");

    let rt = WorkBuddyRuntimeAdapter::workbuddy_ai()
        .with_layout(intl)
        .with_binary_override(Some(stub), false);
    assert!(rt.capabilities().supports_pull_inbox);

    let app_first = peer_profile(WorkBuddyVariant::International, DispatchPreference::AppFirst);
    assert!(rt.can_push_inbound(&app_first).await);

    let app_only = peer_profile(WorkBuddyVariant::International, DispatchPreference::AppOnly);
    assert!(!rt.can_push_inbound(&app_only).await);

    let cli_only = peer_profile(WorkBuddyVariant::International, DispatchPreference::CliOnly);
    assert!(rt.can_push_inbound(&cli_only).await);
}
