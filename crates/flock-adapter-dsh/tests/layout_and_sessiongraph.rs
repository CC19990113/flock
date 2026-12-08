use flock_adapter_dsh::{
    DSH_HARNESS_ID, DSH_PEER_ID, DSH_PLUGIN_NAME, DSH_PROFILE_DESKTOP, DshLayout,
    DshSessionScanner, decode_dsh_escapes, decode_dsh_workspace_dir, encode_dsh_session_dir_name,
    extract_work_record_from_dsh_log, log_version, validate_session_id,
};
use flock_installer::InstallerPaths;
use flock_sessiongraph::{
    IndexRequest, ParseLimits, SessionGraphConfig, SessionGraphEngine, SessionSourceScanner,
    WorkRecordRequest, WorkStepKind,
};
use std::fs;
use std::path::Path;
use tempfile::TempDir;

const LIMITS: ParseLimits = ParseLimits {
    max_entry_chars: 4_000,
    tool_call_chars: 2_000,
};

fn zstd_multi_frame(chunks: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for chunk in chunks {
        let frame = zstd::encode_all(chunk.as_bytes(), 3).expect("zstd encode");
        out.extend_from_slice(&frame);
    }
    out
}

#[test]
fn layout_paths_encoding_decoding_and_redlines() {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let dsh_home = tmp.path().join("custom-dsh");
    fs::create_dir_all(dsh_home.join("profiles").join("desktop")).unwrap();
    fs::create_dir_all(dsh_home.join("sessiongraph")).unwrap();

    let layout = DshLayout::from_roots(&home, &dsh_home);
    assert_eq!(DSH_HARNESS_ID, "dsh_desktop");
    assert_eq!(DSH_PEER_ID, "dsh");
    assert_eq!(DSH_PLUGIN_NAME, "dsh-plugin-flock");
    assert_eq!(DSH_PROFILE_DESKTOP, "desktop");

    assert_eq!(layout.profile_dir(), dsh_home.join("profiles/desktop"));
    assert_eq!(
        layout.node_modules_link(),
        dsh_home.join("profiles/desktop/node_modules/dsh-plugin-flock")
    );
    assert_eq!(
        layout.cordis_patch_path(),
        dsh_home.join("profiles/desktop/cordis.patch.yml")
    );
    assert_eq!(
        layout.cordis_root_path(),
        dsh_home.join("profiles/desktop/cordis.yml")
    );
    assert_eq!(layout.sessions_dir(), dsh_home.join("sessions"));
    assert_eq!(
        layout.dsh_sessiongraph_index_path(),
        dsh_home.join("sessiongraph/index.db")
    );
    assert_eq!(layout.global_mcp_path(), dsh_home.join("mcp.json"));
    assert_eq!(
        layout.profile_mcp_path(),
        dsh_home.join("profiles/desktop/mcp.json")
    );
    assert_eq!(layout.canonical_skills_dir(), dsh_home.join("skills"));

    // InstallerPaths constructor matches roots
    let ipaths = InstallerPaths::for_sandbox(
        home.clone(),
        tmp.path().join("flock"),
        dsh_home.clone(),
        home.join(".gemini"),
        tmp.path().join("repo"),
    );
    assert_eq!(DshLayout::from_installer_paths(&ipaths), layout);

    // from_dsh_home derives home_dir from parent
    let derived = DshLayout::from_dsh_home(&dsh_home);
    assert_eq!(derived.dsh_home, dsh_home);
    assert_eq!(derived.home_dir, tmp.path());

    // Session ID validation: allows colons, rejects traversal & separators
    assert!(validate_session_id("session-1234"));
    assert!(validate_session_id("lark-link:dm:oc_abc123:0"));
    assert!(!validate_session_id(""));
    assert!(!validate_session_id("   "));
    assert!(!validate_session_id("."));
    assert!(!validate_session_id(".."));
    assert!(!validate_session_id("a..b"));
    assert!(!validate_session_id("foo/bar"));
    assert!(!validate_session_id("foo\\bar"));
    assert!(!validate_session_id("foo\0bar"));

    // `~XXXX` UTF-16 encoding & roundtrip decoding
    assert_eq!(
        encode_dsh_session_dir_name("lark-link:dm:oc_1:0"),
        "lark-link~003Adm~003Aoc_1~003A0"
    );
    assert_eq!(
        decode_dsh_escapes("lark-link~003Adm~003Aoc_1~003A0"),
        "lark-link:dm:oc_1:0"
    );
    assert_eq!(
        encode_dsh_session_dir_name("sess-中文"),
        "sess-~4E2D~6587"
    );
    assert_eq!(decode_dsh_escapes("sess-~4E2D~6587"), "sess-中文");

    // Workspace dir decoding
    assert_eq!(decode_dsh_workspace_dir("_no-cwd"), None);
    assert_eq!(decode_dsh_workspace_dir(""), None);
    assert_eq!(
        decode_dsh_workspace_dir("--Users-admin-www-flock--").as_deref(),
        Some("/Users/admin/www/flock")
    );
    assert_eq!(
        decode_dsh_workspace_dir("--Users-admin-my~0020app--").as_deref(),
        Some("/Users/admin/my app")
    );
    assert_eq!(
        decode_dsh_workspace_dir("--C~003A-Users-dev-flock--").as_deref(),
        Some("C:/Users/dev/flock")
    );

    // Zero-Interference forbidden path checks
    assert!(layout.is_forbidden_path(Path::new(
        "/Applications/DeepSeek Harness.app/Contents/Info.plist"
    )));
    assert!(layout.is_forbidden_path(&layout.dsh_sessiongraph_index_path()));
    assert!(layout.is_forbidden_path(&dsh_home.join("sessiongraph/index.db-wal")));
    assert!(layout.is_forbidden_path(&layout.cordis_root_path()));
    assert!(layout.is_forbidden_path(&dsh_home.join("profiles/headless/cordis.yml")));
    assert!(layout.is_forbidden_path(&home.join(".gemini/config/config.json")));
    // Allowed paths
    assert!(!layout.is_forbidden_path(&layout.cordis_patch_path()));
    assert!(!layout.is_forbidden_path(&layout.node_modules_link()));
}

#[test]
fn scanner_handles_v0_v3_v4_multiframe_zstd_encoded_ids_and_work_records() {
    let tmp = TempDir::new().unwrap();
    let dsh_home = tmp.path().join("dsh");
    let sessions_root = dsh_home.join("sessions");

    assert_eq!(log_version("session.jsonl.zstd"), Some(0));
    assert_eq!(log_version("session.v3.jsonl.zstd"), Some(3));
    assert_eq!(log_version("session.v4.jsonl.zstd"), Some(4));
    assert_eq!(log_version("session.lock"), None);
    assert_eq!(log_version("session.v.jsonl.zstd"), None);

    // 1. Legacy v0 session (no explicit session/title, no createdAt -> falls back to first user msg + mtime)
    let v0_dir = sessions_root
        .join("--Users-admin-legacy--")
        .join("legacy-session-0");
    fs::create_dir_all(&v0_dir).unwrap();
    let v0_log = [
        r#"{"type":"session","id":"legacy-session-0"}"#,
        r#"{"type":"user/message","seq":1,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"Audit legacy v0 pipeline\nwith details"}]}}"#,
        r#"{"type":"assistant/message","seq":2,"data":{"message":{"content":[{"type":"text","text":"Checked v0 pipeline."}]}}}"#,
    ]
    .join("\n");
    fs::write(
        v0_dir.join("session.jsonl.zstd"),
        zstd_multi_frame(&[&v0_log]),
    )
    .unwrap();

    // 2. Session with both v3 and v4 logs -> must pick v4 (multi-frame zstd)
    let v4_dir = sessions_root
        .join("--Users-admin-www-flock--")
        .join("session-v4-multi");
    fs::create_dir_all(&v4_dir).unwrap();
    let v3_old = r#"{"type":"session","version":3,"id":"session-v4-multi","createdAt":500,"cwd":"/Users/admin/www/flock"}"#;
    fs::write(
        v4_dir.join("session.v3.jsonl.zstd"),
        zstd_multi_frame(&[v3_old]),
    )
    .unwrap();

    let frame1 = concat!(
        r#"{"type":"session","version":4,"id":"session-v4-multi","createdAt":1000,"cwd":"/Users/admin/www/flock","origin":"subagent","parentSession":"parent-1","agentPreset":"reviewer","delegationDepth":1}"#,
        "\n",
        r#"{"type":"turn/start","seq":1,"time":1000,"data":{"turn":1}}"#,
        "\n",
        r#"{"type":"session/title","seq":2,"time":1050,"data":{"title":"Build DSH Adapter"}}"#,
        "\n",
    );
    let frame2 = concat!(
        r#"{"type":"user/message","seq":3,"time":1100,"data":{"turn":1,"source":{"kind":"runtime-context"},"content":[{"type":"text","text":"ignored system context"}]}}"#,
        "\n",
        r#"{"type":"user/message","seq":4,"time":1150,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"Please inspect Cargo.toml"}]}}"#,
        "\n",
        r#"{"type":"assistant/message","seq":5,"time":1200,"data":{"turn":1,"message":{"content":[{"type":"reasoning","text":"Checking workspace Cargo.toml"},{"type":"text","text":"Looking at Cargo.toml now."}]}}}"#,
        "\n",
        r#"{"type":"tool/call","seq":6,"time":1250,"data":{"turn":1,"callId":"call-1","name":"read_file","arguments":{"path":"Cargo.toml"}}}"#,
        "\n",
        r#"{"type":"tool/result","seq":7,"time":1300,"data":{"turn":1,"message":{"toolCallId":"call-1","content":[{"type":"text","text":"[workspace]"}]}}}"#,
        "\n",
        r#"{"type":"tool/call","seq":8,"time":1350,"data":{"turn":1,"callId":"call-2","name":"flock_send","arguments":"{\"targets\":[{\"peer_id\":\"human\"}],\"content\":\"All checks green.\"}"}}"#,
        "\n",
    );
    fs::write(
        v4_dir.join("session.v4.jsonl.zstd"),
        zstd_multi_frame(&[frame1, frame2]),
    )
    .unwrap();

    // 3. Real colon-containing session ID encoded on disk as `~003A`
    let colon_id = "lark-link:dm:oc_room42:0";
    let encoded_dir_name = encode_dsh_session_dir_name(colon_id);
    let colon_dir = sessions_root.join("_no-cwd").join(&encoded_dir_name);
    fs::create_dir_all(&colon_dir).unwrap();
    let colon_log = [
        r#"{"type":"session","version":4,"id":"lark-link:dm:oc_room42:0","createdAt":2000}"#,
        r#"{"type":"turn/start","seq":1,"time":2000,"data":{"turn":1}}"#,
        r#"{"type":"user/message","seq":2,"time":2010,"data":{"turn":1,"source":{"kind":"user"},"content":[{"type":"text","text":"Ping from Lark"}]}}"#,
    ]
    .join("\n");
    fs::write(
        colon_dir.join("session.v4.jsonl.zstd"),
        zstd_multi_frame(&[&colon_log]),
    )
    .unwrap();

    let layout = DshLayout::from_dsh_home(&dsh_home);
    let scanner = DshSessionScanner::with_layout(layout);
    let cfg = SessionGraphConfig::isolated(tmp.path().join("sg.db"));

    assert_eq!(scanner.source_id(), "dsh");
    assert_eq!(scanner.display_name(), "DSH Desktop");

    let discovered = scanner.scan(&cfg);
    assert_eq!(discovered.len(), 3);

    // Check legacy v0 parsed session
    let v0_disc = discovered
        .iter()
        .find(|d| d.id_fallback == "legacy-session-0")
        .expect("v0 discovered");
    assert_eq!(v0_disc.workspace_fallback, "/Users/admin/legacy");
    let v0_parsed = scanner.parse(v0_disc, &LIMITS).unwrap();
    assert_eq!(v0_parsed.cwd, "/Users/admin/legacy");
    assert_eq!(
        v0_parsed.title.as_deref(),
        Some("Audit legacy v0 pipeline")
    );
    assert!(v0_parsed.created_at > 0, "should fall back to file mtime");
    assert!(v0_parsed.last_at >= v0_parsed.created_at);

    // Check v4 multi-frame parsed session
    let v4_disc = discovered
        .iter()
        .find(|d| d.id_fallback == "session-v4-multi")
        .expect("v4 discovered");
    assert!(
        v4_disc.file_path.ends_with("session.v4.jsonl.zstd"),
        "must pick highest version v4 over v3"
    );
    let v4_parsed = scanner.parse(v4_disc, &LIMITS).unwrap();
    assert_eq!(v4_parsed.id, "session-v4-multi");
    assert_eq!(v4_parsed.title.as_deref(), Some("Build DSH Adapter"));
    assert_eq!(v4_parsed.origin.as_deref(), Some("subagent"));
    assert_eq!(v4_parsed.parent_session.as_deref(), Some("parent-1"));
    assert_eq!(v4_parsed.agent_preset.as_deref(), Some("reviewer"));
    assert_eq!(v4_parsed.turns, 1);
    // Ensure runtime-context user message and reasoning block are excluded from search entries
    assert!(
        !v4_parsed
            .entries
            .iter()
            .any(|e| e.text.contains("ignored system context"))
    );
    assert!(
        !v4_parsed
            .entries
            .iter()
            .any(|e| e.text.contains("Checking workspace Cargo.toml"))
    );
    assert!(
        v4_parsed
            .entries
            .iter()
            .any(|e| e.kind == "user" && e.text == "Please inspect Cargo.toml")
    );
    assert!(
        v4_parsed
            .entries
            .iter()
            .any(|e| e.kind == "assistant" && e.text == "Looking at Cargo.toml now.")
    );
    assert!(
        v4_parsed
            .entries
            .iter()
            .any(|e| e.kind == "title" && e.text == "Build DSH Adapter")
    );

    // Locate session logs: raw v0, v4, and `~003A`-encoded colon ID
    let located_v0 = scanner
        .locate_session_log(&cfg, "legacy-session-0")
        .expect("locate v0");
    assert!(located_v0.ends_with("session.jsonl.zstd"));

    let located_v4 = scanner
        .locate_session_log(&cfg, "session-v4-multi")
        .expect("locate v4");
    assert!(located_v4.ends_with("session.v4.jsonl.zstd"));

    let located_colon = scanner
        .locate_session_log(&cfg, colon_id)
        .expect("locate ~003A encoded session id");
    assert_eq!(located_colon, colon_dir.join("session.v4.jsonl.zstd"));

    // Invalid traversal session IDs must return None
    assert_eq!(scanner.locate_session_log(&cfg, "../etc/passwd"), None);

    // WorkRecord extraction directly from v4 multi-frame zstd
    let wr = extract_work_record_from_dsh_log(
        &located_v4,
        &WorkRecordRequest {
            source: Some("dsh".to_string()),
            session_id: "session-v4-multi".to_string(),
            target_time_ms: Some(1400),
            message_content: Some("All checks green.".to_string()),
            max_steps: None,
        },
    )
    .unwrap()
    .expect("work record returned");
    assert!(wr.available);
    assert_eq!(wr.source.as_deref(), Some("dsh"));
    assert_eq!(wr.turn, Some(1));
    assert_eq!(wr.steps.len(), 4);
    assert_eq!(wr.steps[0].kind, WorkStepKind::Thinking);
    assert_eq!(
        wr.steps[0].text.as_deref(),
        Some("Checking workspace Cargo.toml")
    );
    assert_eq!(wr.steps[1].kind, WorkStepKind::ToolCall);
    assert_eq!(wr.steps[1].tool_name.as_deref(), Some("read_file"));
    assert_eq!(wr.steps[2].kind, WorkStepKind::ToolResult);
    assert_eq!(wr.steps[2].tool_output.as_deref(), Some("[workspace]"));
    assert_eq!(wr.steps[3].tool_name.as_deref(), Some("flock_send"));

    // End-to-end SessionGraphEngine integration with DshSessionScanner plugged in
    let engine = SessionGraphEngine::with_scanners(cfg.clone(), vec![Box::new(scanner)]);
    let report = engine
        .index(IndexRequest {
            force: true,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(report.added, 3);
    let wr_via_engine = engine.read_work_record(&WorkRecordRequest {
        source: Some("dsh".to_string()),
        session_id: "session-v4-multi".to_string(),
        target_time_ms: Some(1400),
        message_content: Some("All checks green.".to_string()),
        max_steps: None,
    });
    assert!(wr_via_engine.available);
    assert_eq!(wr_via_engine.steps.len(), 4);
}
