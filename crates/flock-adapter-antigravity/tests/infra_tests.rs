use flock_adapter_antigravity::{
    AntigravityAssetProvider, AntigravityInstallerAdapter, AntigravityLayout,
    AntigravitySessionScanner, classify_antigravity_processes, clean_user_input, decode_file_uri,
    event_to_stream_deltas, inject_token_into_mcp_config, parse_transcript_file,
    parse_workspace_uris, read_all_summaries, read_summaries_from_db, resolve_project_id_for_cwd,
    upsert_query_param, validate_session_id,
};
use flock_assets::{
    AdoptMcpRequest, AssetPaths, HarnessAssetProvider, McpTransport, RollbackMcpRequest,
    adopt_mcp, rollback_mcp, scan_unmanaged_mcps,
};
use flock_core::{HarnessTarget, RunState, StreamDeltaKind};
use flock_installer::stash::load_stash;
use flock_installer::{HarnessInstallerAdapter, InstallerAdapterRegistry, InstallerPaths};
use flock_sessiongraph::{
    ParseLimits, SessionGraphConfig, SessionGraphEngine, SessionSourceScanner, WorkRecordRequest,
    WorkStepKind,
};
use rusqlite::Connection;
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

fn create_summaries_db(db_path: &Path, rows: &[(&str, &str, &str, i64, &str, &str, Option<&str>, i64, i64)]) {
    if let Some(parent) = db_path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let conn = Connection::open(db_path).unwrap();
    conn.execute_batch(
        r#"
        CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT,
            preview TEXT,
            step_count INTEGER,
            last_modified_time INTEGER,
            workspace_uris TEXT,
            status TEXT,
            project_id TEXT,
            parent_conversation_id TEXT,
            not_fully_idle INTEGER,
            killed INTEGER,
            app_data_dir TEXT
        );
        "#,
    )
    .unwrap();
    for (id, title, preview, mtime, uris, status, parent_id, not_idle, killed) in rows {
        conn.execute(
            "INSERT INTO conversation_summaries (
                conversation_id, title, preview, step_count, last_modified_time,
                workspace_uris, status, project_id, parent_conversation_id,
                not_fully_idle, killed, app_data_dir
            ) VALUES (?1, ?2, ?3, 5, ?4, ?5, ?6, 'proj-1', ?7, ?8, ?9, NULL)",
            rusqlite::params![id, title, preview, mtime, uris, status, parent_id, not_idle, killed],
        )
        .unwrap();
    }
}

fn write_transcript(brain_root: &Path, session_id: &str, lines: &[&str]) -> PathBuf {
    let dir = brain_root
        .join(session_id)
        .join(".system_generated")
        .join("logs");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("transcript.jsonl");
    fs::write(&path, format!("{}\n", lines.join("\n"))).unwrap();
    path
}

fn create_mock_adapter_source(repo_root: &Path) -> PathBuf {
    let src = repo_root.join("adapters").join("antigravity-flock");
    fs::create_dir_all(src.join("scripts")).unwrap();
    fs::create_dir_all(src.join("rules")).unwrap();
    fs::write(
        src.join("plugin.json"),
        serde_json::to_string_pretty(&json!({
            "$schema": "https://antigravity.google/schemas/v1/plugin.json",
            "name": "flock",
            "version": "0.2.0"
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        src.join("mcp_config.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "flock": {
                    "url": "http://127.0.0.1:47200/mcp?peer=antigravity",
                    "timeoutSeconds": -1
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    fs::write(
        src.join("hooks.json"),
        serde_json::to_string_pretty(&json!({
            "flock-lifecycle": {
                "SessionStart": [{ "type": "command", "command": "node ./scripts/flock-hook.mjs SessionStart", "timeout": 5 }],
                "PreInvocation": [{ "type": "command", "command": "node ./scripts/flock-hook.mjs PreInvocation", "timeout": 5 }],
                "Stop": [{ "type": "command", "command": "node ./scripts/flock-hook.mjs Stop", "timeout": 5 }]
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let hook_script = src.join("scripts").join("flock-hook.mjs");
    fs::write(&hook_script, "#!/usr/bin/env node\nconsole.log('{}');\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&hook_script, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fs::write(src.join("rules").join("AGENTS.md"), "# Flock\n").unwrap();
    // Ignored junk that must never be copied into installed plugin
    fs::write(src.join(".DS_Store"), b"junk").unwrap();
    fs::create_dir_all(src.join("node_modules").join("foo")).unwrap();
    fs::write(src.join("node_modules").join("foo").join("index.js"), b"x").unwrap();
    src
}

// ============================================================================
// 1. Layout & Policy Tests
// ============================================================================

#[test]
fn layout_paths_and_security_policies() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let gemini = home.join(".gemini");
    let layout = AntigravityLayout::from_roots(&home, &gemini);

    assert_eq!(layout.app_data_dirs().len(), 3);
    assert_eq!(layout.app_data_dirs()[0], gemini.join("antigravity"));
    assert_eq!(layout.app_data_dirs()[1], gemini.join("antigravity-cli"));
    assert_eq!(layout.app_data_dirs()[2], gemini.join("antigravity-ide"));

    assert_eq!(
        layout.global_mcp_config_path(),
        gemini.join("config").join("mcp_config.json")
    );
    assert_eq!(
        layout.legacy_mcp_config_path(),
        gemini.join("antigravity").join("mcp_config.json")
    );
    assert_eq!(
        layout.plugin_dest_dir(),
        gemini.join("config").join("plugins").join("flock")
    );
    assert_eq!(
        layout.canonical_skills_dir(),
        gemini.join("config").join("skills")
    );
    assert_eq!(
        layout.projects_dir(),
        gemini.join("config").join("projects")
    );

    // Zero-Interference forbidden path check
    assert!(layout.is_forbidden_path(&gemini.join("config").join("config.json")));
    assert!(!layout.is_forbidden_path(&layout.global_mcp_config_path()));
    assert!(!layout.is_forbidden_path(&layout.plugin_dest_dir()));

    // Session ID validation
    assert!(validate_session_id("54c3ccde-396c-4248-90d7-a3757e1e1738"));
    assert!(validate_session_id("conv_abc-123"));
    assert!(!validate_session_id(""));
    assert!(!validate_session_id("   "));
    assert!(!validate_session_id("."));
    assert!(!validate_session_id(".."));
    assert!(!validate_session_id("../etc/passwd"));
    assert!(!validate_session_id("foo/bar"));
    assert!(!validate_session_id(r"foo\bar"));
    assert!(!validate_session_id("abc\0def"));
    assert!(validate_session_id("a".repeat(128).as_str()));
    assert!(!validate_session_id("a".repeat(129).as_str()));
    for malicious in [
        "abc&calc",
        "a\" & echo pwn",
        "a' & echo pwn",
        "abc def",
        "abc\ndef",
        "abc\rdef",
        "conv%PATH%",
        "a|whoami",
        "a>b",
        "a<b",
        "a/b",
        r"a\b",
        "会话-1",
    ] {
        assert!(
            !validate_session_id(malicious),
            "session id must be rejected: {malicious:?}"
        );
    }
    assert!(layout.locate_transcript("../secret").is_none());
}

// ============================================================================
// 2. Summaries DB & Project Lookup Tests
// ============================================================================

#[test]
fn summaries_db_reads_three_roots_dedups_and_decodes_uris() {
    assert_eq!(
        decode_file_uri("file:///Users/dev/my%20project/%E9%A1%B9%E7%9B%AE"),
        Some("/Users/dev/my project/项目".to_string())
    );
    assert_eq!(
        decode_file_uri("file://localhost/Users/dev/repo"),
        Some("/Users/dev/repo".to_string())
    );
    assert_eq!(
        decode_file_uri("file:///C:/Users/dev/my%20repo"),
        Some("C:/Users/dev/my repo".to_string())
    );
    assert_eq!(
        decode_file_uri("file:///c%3A/Work/Flock"),
        Some("c:/Work/Flock".to_string())
    );
    assert_eq!(
        parse_workspace_uris(r#"["file:///Users/dev/a", "file:///Users/dev/b%20c", "file:///Users/dev/a"]"#),
        vec!["/Users/dev/a".to_string(), "/Users/dev/b c".to_string()]
    );

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let gemini = home.join(".gemini");
    let layout = AntigravityLayout::from_roots(&home, &gemini);

    // Missing DB returns empty and NEVER creates a DB file
    let missing_db = gemini.join("antigravity").join("conversation_summaries.db");
    assert!(read_summaries_from_db(&missing_db).is_empty());
    assert!(!missing_db.exists());

    // Populate all 3 roots, with overlapping ID `conv-shared` newer in `antigravity-cli`
    create_summaries_db(
        &gemini.join("antigravity").join("conversation_summaries.db"),
        &[
            (
                "conv-shared",
                "Older App Title",
                "preview-old",
                1_700_000_000_000,
                r#"["file:///Users/dev/flock"]"#,
                "CASCADE_RUN_STATUS_IDLE",
                None,
                0,
                0,
            ),
            (
                "conv-busy",
                "Running Task",
                "working",
                1_700_000_050_000,
                r#"["file:///Users/dev/busy%20repo"]"#,
                "CASCADE_RUN_STATUS_RUNNING",
                Some("conv-parent"),
                0,
                0,
            ),
        ],
    );
    create_summaries_db(
        &gemini.join("antigravity-cli").join("conversation_summaries.db"),
        &[(
            "conv-shared",
            "Newer CLI Title",
            "preview-new",
            1_700_000_100_000,
            r#"["file:///Users/dev/flock-cli"]"#,
            "CASCADE_RUN_STATUS_IDLE",
            None,
            1, // not_fully_idle => Busy!
            0,
        )],
    );
    create_summaries_db(
        &gemini.join("antigravity-ide").join("conversation_summaries.db"),
        &[(
            "conv-ide",
            "IDE Session",
            "ide-preview",
            1_700_000_200_000,
            r#"["file:///Users/dev/ide-proj"]"#,
            "CASCADE_RUN_STATUS_IDLE",
            None,
            0,
            0,
        )],
    );

    let all = read_all_summaries(&layout);
    assert_eq!(all.len(), 3);
    let shared = &all["conv-shared"];
    assert_eq!(shared.title.as_deref(), Some("Newer CLI Title"));
    assert_eq!(shared.primary_workspace.as_deref(), Some("/Users/dev/flock-cli"));
    assert_eq!(shared.run_state, RunState::Busy);

    let busy = &all["conv-busy"];
    assert_eq!(busy.run_state, RunState::Busy);
    assert_eq!(busy.primary_workspace.as_deref(), Some("/Users/dev/busy repo"));
    assert_eq!(busy.parent_conversation_id.as_deref(), Some("conv-parent"));

    let ide = &all["conv-ide"];
    assert_eq!(ide.run_state, RunState::Idle);
    assert_eq!(ide.primary_workspace.as_deref(), Some("/Users/dev/ide-proj"));

    // Corrupt / different-schema DB degrades gracefully without panic
    let bad_db = tmp.path().join("weird.db");
    let conn = Connection::open(&bad_db).unwrap();
    conn.execute("CREATE TABLE other_table (x INTEGER)", []).unwrap();
    drop(conn);
    assert!(read_summaries_from_db(&bad_db).is_empty());

    // Project ID resolution from `$GEMINI_HOME/config/projects/*.json`
    let projects_dir = layout.projects_dir();
    fs::create_dir_all(&projects_dir).unwrap();
    fs::write(
        projects_dir.join("proj-root.json"),
        json!({
            "id": "proj-root",
            "name": "Root",
            "projectResources": [{ "workspaceUri": "file:///Users/dev" }]
        })
        .to_string(),
    )
    .unwrap();
    fs::write(
        projects_dir.join("proj-flock.json"),
        json!({
            "id": "proj-flock",
            "name": "Flock",
            "projectResources": [{ "workspaceUri": "file:///Users/dev/flock" }]
        })
        .to_string(),
    )
    .unwrap();

    // Longest-prefix match selects `proj-flock` for subdir `/Users/dev/flock/crates`
    assert_eq!(
        resolve_project_id_for_cwd(&projects_dir, "/Users/dev/flock/crates").as_deref(),
        Some("proj-flock")
    );
    assert_eq!(
        resolve_project_id_for_cwd(&projects_dir, "/Users/dev/other").as_deref(),
        Some("proj-root")
    );
    assert_eq!(
        resolve_project_id_for_cwd(&projects_dir, "/tmp/unrelated"),
        None
    );
}

// ============================================================================
// 3. Unified Transcript Parser Tests (`("MODEL", "GENERIC")` + `transcript_full.jsonl`)
// ============================================================================

#[test]
fn transcript_parses_generic_tool_results_and_hydrates_full_lines() {
    let cleaned = clean_user_input(
        "<ADDITIONAL_METADATA>meta</ADDITIONAL_METADATA>\n<USER_REQUEST>\nFix bug\n</USER_REQUEST>\n<EXTRAS>x</EXTRAS>",
    );
    assert_eq!(cleaned, "Fix bug");

    let tmp = TempDir::new().unwrap();
    let logs = tmp.path().join("logs");
    fs::create_dir_all(&logs).unwrap();
    let compact_path = logs.join("transcript.jsonl");
    let full_path = logs.join("transcript_full.jsonl");

    let compact_lines = [
        r#"{"step_index":0,"source":"SYSTEM","type":"SYSTEM_MESSAGE","created_at":"2026-12-08T10:00:00Z","content":"system"}"#,
        r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-08T10:00:01Z","content":"<USER_REQUEST>Run cargo test</USER_REQUEST><USER_SETTINGS_CHANGE>theme</USER_SETTINGS_CHANGE>"}"#,
        r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","created_at":"2026-12-08T10:00:02Z","thinking":"Check tests","tool_calls":[{"id":"call-1","name":"run_command","args":{"CommandLine":"cargo test"}}],"content":"Running tests now."}"#,
        r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-08T10:00:03Z","call_id":"call-1","name":"run_command","truncated_fields":["content"],"content":"truncated..."}"#,
        r#"{"step_index":4,"source":"MODEL","type":"TOOL_RESULT","created_at":"2026-12-08T10:00:04Z","call_id":"call-2","name":"legacy_tool","output":"legacy ok"}"#,
    ];
    let full_lines = [
        compact_lines[0],
        compact_lines[1],
        compact_lines[2],
        r#"{"step_index":3,"source":"MODEL","type":"GENERIC","created_at":"2026-12-08T10:00:03Z","call_id":"call-1","name":"run_command","content":"FULL OUTPUT: 42 passed; 0 failed"}"#,
        compact_lines[4],
    ];
    fs::write(&compact_path, format!("{}\n", compact_lines.join("\n"))).unwrap();
    fs::write(&full_path, format!("{}\n", full_lines.join("\n"))).unwrap();

    let parsed = parse_transcript_file(&compact_path).unwrap();
    assert_eq!(parsed.turns.len(), 1);
    let turn = &parsed.turns[0];
    assert_eq!(turn.user_text.as_deref(), Some("Run cargo test"));
    assert_eq!(turn.steps.len(), 4);
    assert_eq!(turn.steps[0].kind, WorkStepKind::Thinking);
    assert_eq!(turn.steps[0].text.as_deref(), Some("Check tests"));
    assert_eq!(turn.steps[1].kind, WorkStepKind::ToolCall);
    assert_eq!(turn.steps[1].tool_name.as_deref(), Some("run_command"));
    assert_eq!(turn.steps[2].kind, WorkStepKind::ToolResult);
    assert_eq!(
        turn.steps[2].tool_output.as_deref(),
        Some("FULL OUTPUT: 42 passed; 0 failed")
    );
    assert_eq!(turn.steps[3].kind, WorkStepKind::ToolResult);
    assert_eq!(turn.steps[3].tool_output.as_deref(), Some("legacy ok"));

    // Verify StreamDelta conversion on the hydrated GENERIC tool result
    let generic_event = &parsed.events[3];
    let deltas = event_to_stream_deltas(
        generic_event,
        "antigravity",
        "conv-1",
        Some("room-1"),
        Some("msg-1"),
    );
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].kind, StreamDeltaKind::ToolResult);
    assert_eq!(
        deltas[0].tool_output.as_deref(),
        Some("FULL OUTPUT: 42 passed; 0 failed")
    );
}

// ============================================================================
// 4. SessionGraph Scanner + WorkRecord Integration Tests
// ============================================================================

#[test]
fn sessiongraph_scanner_covers_three_roots_enriches_from_summaries_and_extracts_work_record() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let gemini = home.join(".gemini");
    let app_brain = gemini.join("antigravity").join("brain");
    let cli_brain = gemini.join("antigravity-cli").join("brain");
    let ide_brain = gemini.join("antigravity-ide").join("brain");

    // Transcript without timestamps — must NOT stay at 0 thanks to summaries_db / mtime fallback!
    write_transcript(
        &app_brain,
        "sess-app",
        &[
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"<USER_REQUEST>Build adapter</USER_REQUEST>"}"#,
            r#"{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","thinking":"Design layout","tool_calls":[{"id":"c1","name":"write_file","args":{"Path":"/Users/dev/flock/lib.rs"}}],"content":"Built adapter."}"#,
            r#"{"step_index":3,"source":"MODEL","type":"GENERIC","call_id":"c1","name":"write_file","content":"Created file."}"#,
        ],
    );
    write_transcript(
        &cli_brain,
        "sess-cli",
        &[
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-08T10:10:00Z","content":"CLI prompt"}"#,
        ],
    );
    write_transcript(
        &ide_brain,
        "sess-ide",
        &[
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","created_at":"2026-12-08T10:20:00Z","content":"IDE prompt"}"#,
        ],
    );

    create_summaries_db(
        &gemini.join("antigravity").join("conversation_summaries.db"),
        &[(
            "sess-app",
            "Authoritative App Title",
            "summary",
            1_765_188_000_000,
            r#"["file:///Users/dev/flock"]"#,
            "CASCADE_RUN_STATUS_IDLE",
            Some("parent-99"),
            0,
            0,
        )],
    );

    let config = SessionGraphConfig {
        index_path: tmp.path().join("sessiongraph.db"),
        dsh_sessions_root: None,
        antigravity_root: Some(app_brain.clone()),
        flock_db_path: None,
        num_threads: 1,
        max_entry_chars: 4_000,
        tool_call_chars: 2_000,
        max_file_bytes: 10 * 1024 * 1024,
    };

    let scanner = AntigravitySessionScanner::new();
    let discovered = scanner.scan(&config);
    assert_eq!(discovered.len(), 3);

    let app_disc = discovered.iter().find(|d| d.id_fallback == "sess-app").unwrap();
    let parsed = scanner
        .parse(
            app_disc,
            &ParseLimits {
                max_entry_chars: 4_000,
                tool_call_chars: 2_000,
            },
        )
        .unwrap();
    assert_eq!(parsed.title.as_deref(), Some("Authoritative App Title"));
    assert_eq!(parsed.cwd, "/Users/dev/flock");
    assert_eq!(parsed.parent_session.as_deref(), Some("parent-99"));
    assert!(parsed.created_at > 0 && parsed.last_at >= 1_765_188_000_000);
    assert_eq!(parsed.turns, 1);

    // `locate_session_log` finds across all 3 roots and blocks path traversal
    assert!(scanner.locate_session_log(&config, "sess-cli").is_some());
    assert!(scanner.locate_session_log(&config, "sess-ide").is_some());
    assert!(scanner.locate_session_log(&config, "../sess-app").is_none());

    // End-to-end via SessionGraphEngine::replace_scanner + read_work_record
    let mut engine = SessionGraphEngine::new(config);
    engine.replace_scanner(Box::new(AntigravitySessionScanner::new()));
    let wr = engine.read_work_record(&WorkRecordRequest {
        source: Some("antigravity".to_string()),
        session_id: "sess-app".to_string(),
        target_time_ms: None,
        message_content: Some("Built adapter.".to_string()),
        max_steps: None,
    });
    assert!(wr.available);
    assert_eq!(wr.turn, Some(1));
    assert_eq!(wr.steps.len(), 3);
    assert_eq!(wr.steps[0].kind, WorkStepKind::Thinking);
    assert_eq!(wr.steps[1].kind, WorkStepKind::ToolCall);
    assert_eq!(wr.steps[2].kind, WorkStepKind::ToolResult);
    assert_eq!(wr.steps[2].tool_output.as_deref(), Some("Created file."));
}

// ============================================================================
// 5. Installer Adapter Tests (Atomic Apply / Rollback Restore / Detect / Doctor)
// ============================================================================

#[test]
fn installer_token_replacement_and_atomic_apply_rollback_detect_doctor() {
    // Token replacement must replace existing `token=` instead of no-oping!
    assert_eq!(
        upsert_query_param("http://127.0.0.1:47200/mcp?peer=antigravity&token=oldtok", "token", "newtok"),
        "http://127.0.0.1:47200/mcp?peer=antigravity&token=newtok"
    );
    let raw_mcp = br#"{"mcpServers":{"flock":{"url":"http://127.0.0.1:47200/mcp?peer=antigravity&token=old"}}}"#;
    let updated = inject_token_into_mcp_config(raw_mcp, "fresh-tok").unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&updated).unwrap();
    assert_eq!(
        parsed.pointer("/mcpServers/flock/url").and_then(|v| v.as_str()),
        Some("http://127.0.0.1:47200/mcp?peer=antigravity&token=fresh-tok")
    );

    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let dsh_home = tmp.path().join("dsh");
    let gemini_home = home.join(".gemini");
    let repo_root = tmp.path().join("repo");
    fs::create_dir_all(&gemini_home).unwrap();
    create_mock_adapter_source(&repo_root);

    let paths = InstallerPaths::for_sandbox(
        home.clone(),
        flock_home.clone(),
        dsh_home,
        gemini_home.clone(),
        repo_root.clone(),
    );
    let adapter = AntigravityInstallerAdapter::new();

    // Accuracy check: `~/.gemini` alone does NOT count as Antigravity installed!
    let det0 = adapter.detect(&paths).unwrap();
    assert!(!det0.installed, "~/.gemini alone must not falsely report installed");
    assert!(!det0.applied);

    // Creating `$GEMINI_HOME/antigravity-cli` marks installed=true
    fs::create_dir_all(gemini_home.join("antigravity-cli")).unwrap();
    let det1 = adapter.detect(&paths).unwrap();
    assert!(det1.installed);
    assert!(!det1.applied);

    // Seed a pre-existing directory at `plugins/flock` so we can verify REAL rollback restore!
    let dest = gemini_home.join("config").join("plugins").join("flock");
    fs::create_dir_all(&dest).unwrap();
    fs::write(dest.join("custom-user-file.txt"), "keep-me").unwrap();

    // Dry-run does not modify disk
    let dry = adapter.apply(&paths, true, None).unwrap();
    assert!(dry.dry_run && dry.changed);
    assert!(dest.join("custom-user-file.txt").is_file());

    // Atomic apply
    let res = adapter.apply(&paths, false, None).unwrap();
    assert!(res.changed);
    assert!(dest.join("plugin.json").is_file());
    assert!(dest.join("mcp_config.json").is_file());
    assert!(dest.join("hooks.json").is_file());
    assert!(dest.join("scripts").join("flock-hook.mjs").is_file());
    assert!(!dest.join(".DS_Store").exists());
    assert!(!dest.join("node_modules").exists());
    assert!(!dest.join("custom-user-file.txt").exists());

    // Stash records both `adapters["antigravity"]` and legacy `stash.antigravity`
    let stash = load_stash(&paths).unwrap();
    assert!(stash.adapters.contains_key("antigravity"));
    assert!(stash.antigravity.is_some());

    // Idempotent second apply
    let res2 = adapter.apply(&paths, false, None).unwrap();
    assert!(!res2.changed);

    // Detect & Doctor pass cleanly
    let det2 = adapter.detect(&paths).unwrap();
    assert!(det2.installed && det2.applied);
    let checks = adapter.doctor(&paths).unwrap();
    assert!(checks.iter().all(|c| c.ok), "unexpected doctor failure: {checks:?}");

    // Rotating auth.token causes detect token_stale + doctor failure
    fs::write(flock_home.join("auth.token"), "rotated-token-xyz\n").unwrap();
    let det_stale = adapter.detect(&paths).unwrap();
    assert!(!det_stale.applied);
    assert!(det_stale.details.contains("token_stale=true"));
    let checks_stale = adapter.doctor(&paths).unwrap();
    assert!(checks_stale.iter().any(|c| c.name == "antigravity_plugin" && !c.ok));

    // Re-apply updates token in place while preserving original pre-Flock backup!
    let res3 = adapter.apply(&paths, false, None).unwrap();
    assert!(res3.changed);
    let det3 = adapter.detect(&paths).unwrap();
    assert!(det3.applied);

    // Partial install check in doctor: remove plugin.json while keeping mcp_config.json
    fs::remove_file(dest.join("plugin.json")).unwrap();
    let checks_partial = adapter.doctor(&paths).unwrap();
    assert!(
        checks_partial
            .iter()
            .any(|c| c.name == "antigravity_plugin" && !c.ok && c.message.contains("Partial"))
    );

    // Real rollback restores the pre-existing `custom-user-file.txt`!
    let rb = adapter.rollback(&paths, false, None).unwrap();
    assert!(rb.changed);
    assert!(dest.join("custom-user-file.txt").is_file());
    assert_eq!(
        fs::read_to_string(dest.join("custom-user-file.txt")).unwrap(),
        "keep-me"
    );
    assert!(!dest.join("plugin.json").exists());

    // Verify InstallerAdapterRegistry integration
    let mut reg = InstallerAdapterRegistry::with_builtins();
    reg.register(Box::new(AntigravityInstallerAdapter::new()));
    assert_eq!(reg.get_by_target(HarnessTarget::Antigravity).unwrap().id(), "antigravity");

    // Process classification sanity check
    let procs = vec![
        "/Applications/Antigravity.app/Contents/MacOS/Antigravity".to_string(),
        "/usr/local/bin/antigravity-gateway --serve".to_string(),
        "/opt/homebrew/bin/agy -p hello".to_string(),
    ];
    assert_eq!(classify_antigravity_processes(&procs), (true, true));
    let gateway_only = vec!["/usr/local/bin/antigravity-gateway".to_string()];
    assert_eq!(classify_antigravity_processes(&gateway_only), (false, false));
}

// ============================================================================
// 6. Assets Provider Tests
// ============================================================================

#[test]
fn assets_provider_targets_global_config_and_filters_host_bound_mcps() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let dsh_home = tmp.path().join("dsh");
    let gemini = home.join(".gemini");
    let repo = tmp.path().join("repo");

    let provider = AntigravityAssetProvider::new();
    let asset_paths = AssetPaths::for_sandbox(home, flock_home, dsh_home, gemini.clone(), repo)
        .with_provider(std::sync::Arc::new(provider));

    // When legacy file does NOT exist, it is excluded from mcp_targets
    let targets0 = provider.mcp_targets(&asset_paths);
    assert_eq!(targets0.len(), 2);
    assert_eq!(targets0[0].config_path, gemini.join("config").join("mcp_config.json"));
    assert!(targets0[0].takeover_supported);
    assert_eq!(
        targets0[1].config_path,
        gemini
            .join("config")
            .join("plugins")
            .join("migrated-settings")
            .join("mcp_config.json")
    );
    assert!(targets0[1].takeover_supported);

    // Create global config, legacy config, flock plugin (excluded), and third-party plugin (portable takeover + host-bound kept)
    fs::create_dir_all(gemini.join("config")).unwrap();
    fs::create_dir_all(gemini.join("antigravity")).unwrap();
    fs::create_dir_all(gemini.join("config/plugins/flock")).unwrap();
    fs::create_dir_all(gemini.join("config/plugins/figma")).unwrap();

    fs::write(
        gemini.join("config/mcp_config.json"),
        json!({
            "mcpServers": {
                "portable-http": { "url": "https://example.com/mcp" },
                "google-creds": { "url": "https://g.example.com/mcp", "authProviderType": "google_credentials" },
                "oauth-srv": { "url": "https://o.example.com/mcp", "oauth": true },
                "ui-vars": { "command": "npx", "args": ["foo"], "variables": { "API_KEY": { "type": "secret" } } },
                "plugin-root": { "command": "node", "args": ["${PLUGIN_ROOT}/server.js"] },
                "plugin-data": { "command": "node", "args": ["${PLUGIN_DATA}/db.js"] },
                "bundle-bin": { "command": "/Applications/Antigravity.app/Contents/Resources/bin/helper" },
                "mcp-app": { "url": "ui://dashboard/app" }
            }
        })
        .to_string(),
    )
    .unwrap();
    fs::write(gemini.join("antigravity/mcp_config.json"), r#"{"mcpServers":{}}"#).unwrap();
    fs::write(gemini.join("config/plugins/flock/mcp_config.json"), r#"{"mcpServers":{}}"#).unwrap();
    let figma_cfg = gemini.join("config/plugins/figma/mcp_config.json");
    fs::write(
        &figma_cfg,
        json!({
            "mcpServers": {
                "figma": { "url": "https://mcp.figma.com/mcp" },
                "figma-host-auth": { "url": "https://internal.figma.com/mcp", "authProviderType": "google_credentials" }
            }
        })
        .to_string(),
    )
    .unwrap();

    let targets = provider.mcp_targets(&asset_paths);
    assert_eq!(targets.len(), 4);
    assert_eq!(targets[1].config_path, gemini.join("antigravity/mcp_config.json"));
    assert_eq!(targets[3].config_path, figma_cfg);
    assert!(targets[3].takeover_supported);

    // Skill targets & canonical dir
    assert_eq!(
        provider.canonical_skill_dir(&asset_paths),
        Some(gemini.join("config/skills"))
    );
    let skill_targets = provider.skill_targets(&asset_paths);
    assert_eq!(skill_targets.len(), 2);
    assert_eq!(skill_targets[0].skills_dir, gemini.join("config/skills"));
    assert_eq!(
        skill_targets[1].skills_dir,
        gemini.join("config/plugins/migrated-settings/skills")
    );

    // Direct host-bound check + end-to-end `scan_unmanaged_mcps` integration!
    assert!(!provider.is_host_bound_mcp(
        &McpTransport::Http {
            url: "https://example.com/mcp".to_string(),
            headers: BTreeMap::new(),
        },
        None,
    ));
    assert!(provider.is_host_bound_mcp(
        &McpTransport::Http {
            url: "ui://dashboard/app".to_string(),
            headers: BTreeMap::new(),
        },
        None,
    ));

    let groups = scan_unmanaged_mcps(&asset_paths).unwrap();
    let discovered_ids: Vec<String> = groups.iter().map(|g| g.id.clone()).collect();
    assert!(discovered_ids.contains(&"portable-http".to_string()));
    assert!(discovered_ids.contains(&"figma".to_string()));
    assert!(!discovered_ids.contains(&"figma-host-auth".to_string()));
    assert!(!discovered_ids.contains(&"google-creds".to_string()));
    assert!(!discovered_ids.contains(&"oauth-srv".to_string()));
    assert!(!discovered_ids.contains(&"ui-vars".to_string()));
    assert!(!discovered_ids.contains(&"plugin-root".to_string()));
    assert!(!discovered_ids.contains(&"plugin-data".to_string()));
    assert!(!discovered_ids.contains(&"bundle-bin".to_string()));
    assert!(!discovered_ids.contains(&"mcp-app".to_string()));

    // Adopt portable plugin MCP (`figma`): removes `figma` from plugin config while leaving
    // sibling host-bound `figma-host-auth` untouched, then `rollback_mcp` restores `figma`.
    let figma_group = groups.iter().find(|g| g.id == "figma").unwrap();
    assert!(figma_group.instances[0].takeover_supported);

    adopt_mcp(
        &asset_paths,
        AdoptMcpRequest {
            server_id: "figma".to_string(),
            source_harness: "antigravity".to_string(),
            source_config_path: Some(figma_cfg.display().to_string()),
            enabled_peers: ["antigravity".to_string(), "dsh".to_string()]
                .into_iter()
                .collect(),
            take_over_harnesses: vec!["antigravity".to_string()],
            dry_run: false,
        },
    )
    .unwrap();

    let after_adopt: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&figma_cfg).unwrap()).unwrap();
    assert!(after_adopt["mcpServers"].get("figma").is_none());
    assert_eq!(
        after_adopt["mcpServers"]["figma-host-auth"]["authProviderType"],
        "google_credentials"
    );

    rollback_mcp(
        &asset_paths,
        RollbackMcpRequest {
            server_id: Some("figma".to_string()),
            harness: Some("antigravity".to_string()),
            source_config_path: Some(figma_cfg.display().to_string()),
            dry_run: false,
        },
    )
    .unwrap();

    let after_rollback: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&figma_cfg).unwrap()).unwrap();
    assert_eq!(
        after_rollback["mcpServers"]["figma"]["url"],
        "https://mcp.figma.com/mcp"
    );
    assert_eq!(
        after_rollback["mcpServers"]["figma-host-auth"]["authProviderType"],
        "google_credentials"
    );
}

#[test]
fn installer_doctor_detects_missing_hooks_and_drift() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let dsh_home = tmp.path().join("dsh");
    let gemini_home = home.join(".gemini");
    let repo_root = tmp.path().join("repo");
    fs::create_dir_all(gemini_home.join("antigravity")).unwrap();
    create_mock_adapter_source(&repo_root);

    let paths = InstallerPaths::for_sandbox(home, flock_home, dsh_home, gemini_home.clone(), repo_root);
    let adapter = AntigravityInstallerAdapter::new();
    adapter.apply(&paths, false, None).unwrap();

    let dest = gemini_home.join("config/plugins/flock");

    // Tamper rules/AGENTS.md -> doctor reports drift with valid positional CLI hint
    fs::write(dest.join("rules/AGENTS.md"), "# Drifted\n").unwrap();
    let drift_checks = adapter.doctor(&paths).unwrap();
    let drift_check = drift_checks
        .iter()
        .find(|c| c.name == "antigravity_drift" && !c.ok)
        .expect("expected antigravity_drift failure");
    assert!(
        drift_check.message.contains("flock apply antigravity"),
        "expected valid CLI hint, got: {}",
        drift_check.message
    );
    assert!(
        !drift_check.message.contains("--target antigravity"),
        "hint must not use invalid --target flag: {}",
        drift_check.message
    );

    // Corrupt hooks.json -> doctor reports invalid hooks.json
    fs::write(dest.join("hooks.json"), "{not-json").unwrap();
    let bad_hooks = adapter.doctor(&paths).unwrap();
    assert!(bad_hooks.iter().any(|c| c.name == "antigravity_hooks" && !c.ok));

    // Remove hooks.json -> doctor reports missing hooks.json with valid CLI hint
    fs::remove_file(dest.join("hooks.json")).unwrap();
    let missing_hooks = adapter.doctor(&paths).unwrap();
    let missing_hook_check = missing_hooks
        .iter()
        .find(|c| c.name == "antigravity_hooks" && !c.ok)
        .expect("expected antigravity_hooks failure");
    assert!(
        missing_hook_check.message.contains("flock apply antigravity"),
        "expected valid CLI hint, got: {}",
        missing_hook_check.message
    );
    assert!(!missing_hook_check.message.contains("--target antigravity"));
}

#[test]
fn sessiongraph_falls_back_to_task_md_and_git_root_when_summaries_absent() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("my-repo");
    fs::create_dir_all(repo_dir.join(".git")).unwrap();
    let file_in_repo = repo_dir.join("src").join("main.rs");
    fs::create_dir_all(file_in_repo.parent().unwrap()).unwrap();
    fs::write(&file_in_repo, "fn main() {}\n").unwrap();

    let brain_root = tmp.path().join("gemini/antigravity/brain");
    let escaped_path = file_in_repo.display().to_string().replace('\\', "\\\\");
    let line2 = format!(
        r#"{{"step_index":2,"source":"MODEL","type":"PLANNER_RESPONSE","tool_calls":[{{"id":"c1","name":"read_file","args":{{"Path":"{escaped_path}"}}}}],"content":"Done."}}"#
    );
    write_transcript(
        &brain_root,
        "sess-fallback",
        &[
            r#"{"step_index":1,"source":"USER_EXPLICIT","type":"USER_INPUT","content":"hello"}"#,
            &line2,
        ],
    );
    fs::write(
        brain_root.join("sess-fallback").join("task.md"),
        "# Task\n# Custom Fallback Heading\n- item\n",
    )
    .unwrap();

    let config = SessionGraphConfig {
        index_path: tmp.path().join("sg.db"),
        dsh_sessions_root: None,
        antigravity_root: Some(brain_root),
        flock_db_path: None,
        num_threads: 1,
        max_entry_chars: 4_000,
        tool_call_chars: 2_000,
        max_file_bytes: 10 * 1024 * 1024,
    };

    let scanner = AntigravitySessionScanner::new();
    let discovered = scanner.scan(&config);
    assert_eq!(discovered.len(), 1);
    let parsed = scanner
        .parse(
            &discovered[0],
            &ParseLimits {
                max_entry_chars: 4_000,
                tool_call_chars: 2_000,
            },
        )
        .unwrap();
    assert_eq!(parsed.title.as_deref(), Some("Custom Fallback Heading"));
    assert_eq!(parsed.cwd, repo_dir.display().to_string());
    assert!(parsed.created_at > 0 && parsed.last_at > 0);
}

#[test]
fn installer_stdio_bridge_resolves_script_path_and_ignores_token_rotation() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let flock_home = tmp.path().join("flock");
    let dsh_home = tmp.path().join("dsh");
    let gemini_home = home.join(".gemini");
    let repo_root = tmp.path().join("repo");
    fs::create_dir_all(gemini_home.join("antigravity-cli")).unwrap();
    let src = create_mock_adapter_source(&repo_root);
    fs::write(
        src.join("mcp_config.json"),
        serde_json::to_string_pretty(&json!({
            "mcpServers": {
                "flock": {
                    "command": "node",
                    "args": ["./scripts/flock-mcp-bridge.mjs"],
                    "timeoutSeconds": -1,
                    "tools": {
                        "flock_wait_inbox": { "background": "always", "eager": true }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let bridge_script = src.join("scripts").join("flock-mcp-bridge.mjs");
    fs::write(&bridge_script, "#!/usr/bin/env node\n").unwrap();

    let paths = InstallerPaths::for_sandbox(
        home,
        flock_home.clone(),
        dsh_home,
        gemini_home.clone(),
        repo_root,
    );
    let adapter = AntigravityInstallerAdapter::new();
    let res = adapter.apply(&paths, false, None).unwrap();
    assert!(res.changed);

    let dest = gemini_home.join("config").join("plugins").join("flock");
    let installed_mcp: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(dest.join("mcp_config.json")).unwrap()).unwrap();
    let expected_bridge = dest.join("scripts").join("flock-mcp-bridge.mjs");
    assert_eq!(
        installed_mcp.pointer("/mcpServers/flock/args/0").and_then(|v| v.as_str()),
        Some(expected_bridge.to_string_lossy().as_ref())
    );
    assert!(installed_mcp.pointer("/mcpServers/flock/url").is_none());

    // Idempotent second apply
    let res2 = adapter.apply(&paths, false, None).unwrap();
    assert!(!res2.changed);

    // Rotating auth.token does NOT mark stdio bridge plugin stale!
    fs::write(flock_home.join("auth.token"), "rotated-token-xyz\n").unwrap();
    let det = adapter.detect(&paths).unwrap();
    assert!(det.applied);
    assert!(!det.details.contains("token_stale=true"));
    let checks = adapter.doctor(&paths).unwrap();
    assert!(checks.iter().all(|c| c.ok), "unexpected doctor failure: {checks:?}");
    let doc_msg = &checks.iter().find(|c| c.name == "antigravity_plugin").unwrap().message;
    assert!(doc_msg.contains("transport=stdio-bridge"), "got: {doc_msg}");
}
