use flock_adapter_claude::{
    ClaudeLayout, ClaudeSessionScanner, ClaudeStreamParser, extract_work_record_from_claude_log,
    fallback_title_from_text, locate_claude_session_log, parse_claude_jsonl, parse_claude_log_file,
    scan_claude_sessions, to_parsed_session,
};
use flock_sessiongraph::{
    ParseLimits, SessionGraphConfig, SessionGraphEngine, SessionGraphQuery, SessionSourceScanner,
    WorkRecordRequest, WorkStepKind,
};
use serde_json::json;
use std::fs;
use tempfile::tempdir;

const LIMITS: ParseLimits = ParseLimits {
    max_entry_chars: 4000,
    tool_call_chars: 2000,
};

#[test]
fn corrupt_lines_are_local_and_physical_sequences_survive_recovery() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("strict.jsonl");
    let mut bytes = "{\"type\":\"user\",\"message\":{\"content\":\"你好🙂\"}}\r\n"
        .as_bytes()
        .to_vec();
    // This line would parse successfully if invalid bytes were replaced.
    bytes.extend_from_slice(b"{\"type\":\"user\",\"message\":{\"content\":\"\xff\"}}\n");
    bytes.extend(std::iter::repeat_n(b' ', 8 * 1024 * 1024 + 1));
    bytes.extend_from_slice(b"{\"type\":\"user\",\"message\":{\"content\":\"oversize\"}}\n");
    bytes.extend_from_slice(b"not-json\n");
    bytes.extend_from_slice(
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"完成🚀"}]}}"#
            .as_bytes(),
    );
    for tail in [b"".as_slice(), b"\r\n{\"type\":", b"\n{\"type\":\"\xf0\x9f"] {
        let len = bytes.len();
        bytes.extend_from_slice(tail);
        fs::write(&path, &bytes).unwrap();
        bytes.truncate(len);
        let parsed = parse_claude_log_file(&path).unwrap();
        assert_eq!(parsed.first_user_text.as_deref(), Some("你好🙂"));
        assert_eq!(parsed.last_assistant_text.as_deref(), Some("完成🚀"));
        assert_eq!(parsed.turn_count, 1);
        assert_eq!(parsed.entries.len(), 2);
        assert_eq!(parsed.entries[1].seq, 5);
        assert_eq!(parsed.turns[0].steps[0].seq, 5);
    }
}

#[test]
fn work_record_never_uses_distant_content_or_an_undated_turn() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("time.jsonl");
    let lines = [
        r#"{"type":"assistant","message":{"content":[{"type":"text","text":"undated"}]}}"#,
        r#"{"type":"user","timestamp":"2026-01-01T00:00:00Z","message":{"content":"first"}}"#,
        r#"{"type":"assistant","timestamp":"2026-01-01T00:00:00Z","message":{"content":[{"type":"tool_use","id":"one","name":"flock_send","input":{"content":"match me"}}]}}"#,
        r#"{"type":"user","timestamp":"2026-01-01T01:00:00Z","message":{"content":"second"}}"#,
        r#"{"type":"assistant","timestamp":"2026-01-01T01:00:00Z","message":{"content":[{"type":"text","text":"nearby"}]}}"#,
    ];
    fs::write(&path, lines.join("\n")).unwrap();
    let select = |ms, text: &str| {
        let result = extract_work_record_from_claude_log(
            &path,
            &WorkRecordRequest {
                target_time_ms: ms,
                message_content: Some(text.to_owned()),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.available, result.turn.is_some());
        result.turn
    };
    let start = 1_767_225_600_000_i64;
    assert_eq!(select(None, "match me"), Some(2));
    assert_eq!(select(Some(start + 600_000), "match me"), Some(2));
    assert_eq!(select(Some(start + 600_001), "match me"), None);
    assert_eq!(select(Some(start + 600_001), "undated"), None);
    assert_eq!(select(Some(start + 600_001), ""), None);
    assert_eq!(select(Some(start + 3_600_000), "match me"), Some(3));
    assert_eq!(select(Some(i64::MIN), "match me"), None);
    assert_eq!(select(Some(i64::MAX), "match me"), None);
}

#[test]
fn delayed_results_and_empty_failures_are_linked_to_their_calls() {
    let parsed = parse_claude_jsonl(
        r#"
{"type":"user","message":{"content":"check build"}}
{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Build","id":"a"},{"type":"tool_use","name":"Test","id":"b"}]}}
{"type":"user","message":{"content":"next question"}}
{"type":"assistant","message":{"content":[{"type":"tool_use","name":"List","id":"c"}]}}
{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","content":"failed","is_error":true},{"type":"tool_result","tool_use_id":"c","content":"done","is_error":false}]}}
{"type":"user","sourceToolUseID":"a","toolUseResult":{"isError":true},"message":{"content":[{"type":"tool_result","content":[]}]}}
"#,
    );
    assert_eq!(parsed.turn_count, 2);
    let first = &parsed.turns[0].steps;
    assert_eq!(first.len(), 4);
    assert!(first.iter().all(|step| step.is_error == Some(true)));
    assert_eq!(first[2].tool_name.as_deref(), Some("Test"));
    assert_eq!(first[3].call_id.as_deref(), Some("a"));
    assert_eq!(first[3].kind, WorkStepKind::ToolResult);
    let second = &parsed.turns[1].steps;
    assert_eq!(second.len(), 2);
    assert!(second.iter().all(|s| s.is_error == Some(false)));
    let session = to_parsed_session(&parsed, "calls", "", 0, &LIMITS);
    let results: Vec<_> = session
        .entries
        .iter()
        .filter(|e| e.kind == "tool_result")
        .map(|e| (e.turn, e.text.as_str()))
        .collect();
    assert_eq!(
        results,
        [
            (Some(1), "[Test error] failed"),
            (Some(2), "[List] done"),
            (Some(1), "[Build error] [no output]"),
        ]
    );
}

#[test]
fn stream_and_work_record_preserve_nested_text_without_binary_expansion() {
    let padding = "A".repeat(128 * 1024);
    let line = json!({
        "type":"user", "is_error":true, "sourceToolUseID":"read",
        "message":{"content":[{"type":"tool_result","content":[
            {"type":"text","text":"结果🎯"},
            {"type":"image","source":{"type":"base64","data":padding}},
            {"content":[{"text":"more"},{"type":"base64","data":padding}]},
            {"output":{"stdout":"ok","stderr":"warning"}},
            {"type":"text","text":format!("before data:image/png;base64,{padding} after")},
            {"resource":{"mimeType":"application/octet-stream","blob":padding}},
            padding
        ]}]}
    })
    .to_string();
    let parsed = parse_claude_jsonl(&line);
    let step = &parsed.turns[0].steps[0];
    let text = step.tool_output.as_deref().unwrap();
    assert!(text.len() < 200);
    for part in [
        "结果🎯",
        "[image omitted]",
        "more",
        "ok",
        "warning",
        "before",
        "after",
    ] {
        assert!(text.contains(part), "missing {part}");
    }
    assert!(!text.contains("AAAA"));
    assert!(!text.contains("base64"));
    assert_eq!(parsed.first_user_text, None);
    assert_eq!(parsed.title, None);
    let mut parser = ClaudeStreamParser::new("claude", "current", None, None);
    let deltas = parser.parse_line(&line);
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].tool_output.as_deref(), Some(text));
    assert_eq!(deltas[0].call_id.as_deref(), Some("read"));
    assert_eq!(deltas[0].is_error, Some(true));
    assert!(!parser.finish().is_error);
    let indexed = to_parsed_session(&parsed, "read", "", 0, &LIMITS);
    assert_eq!(indexed.entries.len(), 1);
    assert!(indexed.entries[0].text.ends_with(text));
}

#[test]
fn scanner_indexes_children_separately_and_locates_the_right_work_record() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join(".claude");
    let project = home.join("projects").join("-Users-repo");
    let children = project.join("parent").join("subagents");
    fs::create_dir_all(&children).unwrap();
    let root_path = project.join("parent.jsonl");
    let child_path = children.join("agent-a.jsonl");
    fs::write(&root_path, r#"
{"type":"user","isSidechain":true,"sessionId":"parent","agentId":"a","message":{"content":"inline"}}
{"type":"user","isSidechain":false,"sessionId":"parent","message":{"content":"parenttask"}}
{"type":"assistant","isSidechain":true,"agentId":"b","message":{"content":[{"type":"text","text":"inline"}]}}
"#).unwrap();
    fs::write(&child_path, r#"
{"type":"user","sessionId":"parent","isSidechain":true,"agentId":"a","parentUuid":"previous","sourceToolUseID":"delegate","message":{"content":"childtask"}}
{"type":"assistant","agentId":"b","message":{"content":[{"type":"text","text":"sibling"}]}}
{"type":"assistant","message":{"content":[{"type":"text","text":"childreply"}]}}
"#).unwrap();
    fs::write(
        children.join("agent-b.jsonl"),
        r#"{"type":"user","message":{"content":"othertask"}}"#,
    )
    .unwrap();
    fs::write(children.join("metadata.jsonl"), "{}").unwrap();
    let scanner = ClaudeSessionScanner::with_layout(ClaudeLayout::from_claude_home(&home));
    let discovered = scan_claude_sessions(&home);
    assert_eq!(discovered.len(), 3);
    for file in &discovered {
        assert!(file.workspace_fallback.is_empty());
        let session = scanner.parse(file, &LIMITS).unwrap();
        assert_eq!(file.id_fallback, session.id);
        assert!(session.cwd.is_empty());
        assert_eq!(
            locate_claude_session_log(&home, &session.id).as_ref(),
            Some(&file.file_path)
        );
        match session.id.as_str() {
            "parent" => {
                assert_eq!(session.parent_session, None);
                assert_eq!(session.title.as_deref(), Some("parenttask"));
            }
            "parent:subagent:a" | "parent:subagent:b" => {
                assert_eq!(session.parent_session.as_deref(), Some("parent"));
                assert_eq!(session.origin.as_deref(), Some("subagent"));
            }
            other => panic!("unexpected session {other}"),
        }
        assert!(
            !session
                .entries
                .iter()
                .any(|e| matches!(e.text.as_str(), "inline" | "sibling"))
        );
    }
    assert!(locate_claude_session_log(&home, "agent-a").is_none());
    assert!(locate_claude_session_log(&home, "parent:subagent:../a").is_none());
    let child = parse_claude_log_file(&child_path).unwrap();
    assert_eq!(child.agent_id.as_deref(), Some("a"));
    assert_eq!(child.parent_uuid.as_deref(), Some("previous"));
    assert_eq!(child.source_tool_use_id.as_deref(), Some("delegate"));

    let engine = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(tmp.path().join("index.db")),
        vec![Box::new(scanner)],
    );
    let report = engine.index(Default::default()).unwrap();
    assert_eq!(report.added, 3, "{:?}", report.failed);
    let record = engine.read_work_record(&WorkRecordRequest {
        source: Some("claude".to_owned()),
        session_id: "parent:subagent:a".to_owned(),
        ..Default::default()
    });
    assert!(record.available, "{:?}", record.note);
    assert_eq!(record.steps.len(), 1);
    assert_eq!(record.steps[0].text.as_deref(), Some("childreply"));
}

#[test]
fn malformed_agent_ids_cannot_inherit_parent_or_sibling_ownership() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().join("main/subagents");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("agent-a.jsonl");
    let lines = r#"
{"type":"user","agentId":"a:subagent:b","message":{"content":"unrelated"}}
{"type":"user","agentId":"a/b","message":{"content":"unrelated"}}
{"type":"user","agentId":"a\\b","message":{"content":"unrelated"}}
{"type":"user","agentId":"A","message":{"content":"different case"}}
{"type":"user","agentId":"a","message":{"content":"child"}}
"#;
    fs::write(&path, lines).unwrap();
    let child = parse_claude_log_file(&path).unwrap();
    assert_eq!(child.session_id.as_deref(), Some("main:subagent:a"));
    assert_eq!(child.turn_count, 1);
    assert_eq!(child.title.as_deref(), Some("child"));
    let main = parse_claude_jsonl(&format!(
        "{{\"type\":\"user\",\"sessionId\":\"main\",\"message\":{{\"content\":\"parent\"}}}}\n{lines}"
    ));
    assert_eq!(main.turn_count, 1);
}

#[test]
fn sidechain_metadata_alone_identifies_the_child_without_using_message_ids() {
    let parsed = parse_claude_jsonl(
        r#"{"type":"user","isSidechain":true,"agentId":"child","sessionId":"main","parentUuid":"msg","sourceToolUseID":"use","message":{"content":"work"}}"#,
    );
    assert_eq!(parsed.session_id.as_deref(), Some("main:subagent:child"));
    assert_eq!(parsed.parent_session.as_deref(), Some("main"));
    assert_eq!(parsed.parent_uuid.as_deref(), Some("msg"));
    assert_eq!(parsed.source_tool_use_id.as_deref(), Some("use"));
    let incomplete = parse_claude_jsonl(
        r#"{"type":"user","sessionId":"main","isSidechain":true,"message":{"content":"partial"}}"#,
    );
    assert_ne!(
        to_parsed_session(&incomplete, "main", "", 0, &LIMITS).id,
        "main"
    );
}

#[test]
fn workspace_discovery_deduplicates_real_paths_and_never_invents_a_slug_path() {
    let tmp = tempdir().unwrap();
    let home = tmp.path().join(".claude");
    fs::create_dir_all(home.join("ide")).unwrap();
    fs::write(
        home.join("ide/window.lock"),
        json!({"workspaceFolders": [
            r"\\?\UNC\Server\Share\项目\", "//server/share/项目", r"\\?\C:\Work\Repo",
            "c:/work//repo/", "-Users-dev", r"C:dir", "../relative", "/", "/var/lib"
        ]})
        .to_string(),
    )
    .unwrap();
    let scanner = ClaudeSessionScanner::with_layout(ClaudeLayout::from_claude_home(&home));
    let folders =
        scanner.scan_workspaces(&SessionGraphConfig::isolated(tmp.path().join("index.db")));
    let paths: Vec<_> = folders.iter().map(|ws| ws.workspace.as_str()).collect();
    assert_eq!(
        paths,
        ["/", "//Server/Share/项目", "/var/lib", "C:/Work/Repo"]
    );
    let parsed =
        parse_claude_jsonl(r#"{"type":"user","cwd":"../relative","message":{"content":"work"}}"#);
    assert_eq!(
        to_parsed_session(&parsed, "log", "C--Work-Repo", 0, &LIMITS).cwd,
        ""
    );
    assert_eq!(
        to_parsed_session(&parsed, "log", r"\\?\C:\Real\", 0, &LIMITS).cwd,
        "C:/Real"
    );
}

#[test]
fn noise_is_absent_from_turns_summary_stream_and_full_text_search() {
    let log = r#"
{"type":"user","message":{"content":"<command-name>/compact</command-name><command-args>discarded</command-args>"}}
{"type":"user","isSynthetic":true,"message":{"content":"discarded"}}
{"type":"user","isCompactSummary":true,"message":{"content":"discarded"}}
{"type":"user","message":{"content":"This session is being continued from a previous conversation that ran out of context. discarded"}}
{"type":"user","message":{"content":"<local-command-stdout>discarded</local-command-stdout>"}}
{"type":"user","message":{"content":[{"type":"text","text":"真实标题"},{"type":"text","isSynthetic":true,"text":"discarded"}]}}
{"type":"assistant","message":{"content":[{"type":"text","text":"real reply"}]}}
{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":"discarded"}]}}
{"type":"assistant","message":{"isSynthetic":true,"content":[{"type":"text","text":"discarded"}]}}
{"type":"assistant","message":{"content":[{"type":"text","isSynthetic":true,"text":"discarded"}]}}
{"type":"system","subtype":"compact_boundary","content":"discarded"}
{"type":"summary","isCompactSummary":true,"summary":"discarded"}
{"type":"custom-title","customTitle":"<command-message>discarded</command-message>"}
{"type":"ai-title","isSynthetic":true,"aiTitle":"discarded"}
{"type":"result","subtype":"compact_summary","result":"discarded"}
"#;
    let parsed = parse_claude_jsonl(log);
    assert_eq!(parsed.title.as_deref(), Some("真实标题"));
    assert_eq!(parsed.first_user_text, parsed.title);
    assert_eq!(parsed.last_assistant_text.as_deref(), Some("real reply"));
    assert_eq!(parsed.turn_count, 1);
    assert_eq!(parsed.turns[0].steps.len(), 1);
    assert_eq!(parsed.entries.len(), 2);
    let mut stream = ClaudeStreamParser::new("claude", "session", None, None);
    for line in log.lines() {
        assert!(
            stream
                .parse_line(line)
                .iter()
                .all(|d| !d.delta.contains("discarded"))
        );
    }
    assert_eq!(
        stream.finish().final_response.as_deref(),
        Some("real reply")
    );

    let tmp = tempdir().unwrap();
    let layout = ClaudeLayout::from_claude_home(tmp.path().join(".claude"));
    let dir = layout.projects_dir().join("slug");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("noise.jsonl"), log).unwrap();
    let engine = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(tmp.path().join("index.db")),
        vec![Box::new(ClaudeSessionScanner::with_layout(layout))],
    );
    assert_eq!(engine.index(Default::default()).unwrap().added, 1);
    for (word, count) in [("discarded", 0), ("reply", 1)] {
        let result = engine
            .query(SessionGraphQuery {
                operation: Some("search".to_owned()),
                query: Some(word.to_owned()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(result["hits"].as_array().unwrap().len(), count);
    }
}

#[test]
fn titles_respect_explicit_priority_and_ignore_command_and_tool_wrappers() {
    let mut log = String::from(
        r#"
{"type":"user","toolUseResult":{"stdout":"output"},"message":{"content":"output"}}
{"type":"user","message":{"content":"<command-name>/run</command-name>Real question\nmore"}}
{"type":"summary","summary":"summary"}
"#,
    );
    assert_eq!(
        parse_claude_jsonl(&log).title.as_deref(),
        Some("Real question")
    );
    log.push_str(r#"{"type":"ai-title","aiTitle":"generated"}"#);
    assert_eq!(parse_claude_jsonl(&log).title.as_deref(), Some("generated"));
    log.push_str(
        r#"
{"type":"custom-title","customTitle":"custom"}
{"type":"ai-title","aiTitle":"later"}
{"type":"custom-title","customTitle":"<local-command-stdout>output</local-command-stdout>"}
"#,
    );
    assert_eq!(parse_claude_jsonl(&log).title.as_deref(), Some("custom"));
    assert_eq!(
        fallback_title_from_text("<task-notification>\nnoise\n</task-notification>"),
        None
    );
}

#[test]
fn event_lookup_uses_physical_lines_without_lossy_decode_or_binary_copies() {
    let tmp = tempdir().unwrap();
    let layout = ClaudeLayout::from_claude_home(tmp.path().join(".claude"));
    let project = layout.projects_dir().join("slug");
    fs::create_dir_all(&project).unwrap();
    let path = project.join("event-log.jsonl");
    let mut bytes = b"{\"type\":\"user\",\"message\":{\"content\":\"\xff\"}}\n".to_vec();
    bytes.extend_from_slice(b"{\"type\":\"user\",\"isSynthetic\":true}\n");
    bytes.extend_from_slice(r#"{"type":"user","message":{"content":[{"type":"tool_result","content":[{"type":"text","text":"输出"},{"type":"image","source":{"type":"base64","data":"omitted bytes"}}]}]}}"#.as_bytes());
    bytes.extend_from_slice(b"\n{\"type\":");
    fs::write(&path, bytes).unwrap();
    let scanner = ClaudeSessionScanner::with_layout(layout);
    assert!(scanner.read_raw_event(&path, 5).unwrap().is_none());
    let engine = SessionGraphEngine::with_scanners(
        SessionGraphConfig::isolated(tmp.path().join("graph.db")),
        vec![Box::new(scanner)],
    );
    assert_eq!(engine.index(Default::default()).unwrap().added, 1);
    let lookup = |seq| {
        engine
            .query(SessionGraphQuery {
                operation: Some("event".to_owned()),
                session_id: Some("event-log".to_owned()),
                seq: Some(seq),
                ..Default::default()
            })
            .unwrap()
    };
    for seq in [1, 2, 4] {
        assert_eq!(lookup(seq).get("event"), Some(&serde_json::Value::Null));
    }
    let found = lookup(3);
    assert_eq!(found["event"]["seq"], 3);
    assert_eq!(
        found["event"]["record"]["message"]["content"][0]["content"],
        "输出\n[image omitted]"
    );
}

#[test]
fn top_level_and_metadata_only_results_share_the_original_call_and_stream_shape() {
    let lines = [
        r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"early","name":"Check"}]}}"#,
        r#"{"type":"user","message":{"content":"another turn"}}"#,
        r#"{"type":"tool_result","call_id":"early","output":{"data":{"text":"failed"}},"status":"failed"}"#,
        r#"{"type":"user","sourceToolUseID":"early","toolUseResult":{"stdout":"recovered","isError":false}}"#,
    ];
    let parsed = parse_claude_jsonl(&lines.join("\n"));
    let steps = &parsed.turns[0].steps;
    assert_eq!(steps.len(), 3);
    assert!(parsed.turns[1].steps.is_empty());
    assert_eq!(steps[0].is_error, Some(true));
    assert_eq!(steps[1].tool_output.as_deref(), Some("failed"));
    assert_eq!(steps[2].tool_output.as_deref(), Some("recovered"));
    let mut parser = ClaudeStreamParser::new("claude", "current", None, None);
    for (line, step) in lines[2..].iter().zip(&steps[1..]) {
        let deltas = parser.parse_line(line);
        assert_eq!(deltas.len(), 1);
        assert_eq!(deltas[0].call_id, step.call_id);
        assert_eq!(deltas[0].tool_output, step.tool_output);
        assert_eq!(deltas[0].is_error, step.is_error);
    }
    assert!(!parser.finish().is_error);
}

#[test]
fn child_and_synthetic_stream_events_cannot_rebind_the_parent_or_replace_its_reply() {
    let mut parser = ClaudeStreamParser::new("claude", "pending", None, None);
    parser.parse_line(r#"{"type":"system","subtype":"init","session_id":"parent"}"#);
    let answer = r#"{"type":"assistant","message":{"content":"正常回答"}}"#;
    assert_eq!(parser.parse_line(answer)[0].delta, "正常回答");
    assert_eq!(
        parse_claude_jsonl(answer).last_assistant_text.as_deref(),
        Some("正常回答")
    );
    for line in [
        r#"{"type":"assistant","session_id":"child","isSidechain":true,"message":{"content":"other"}}"#,
        r#"{"type":"result","session_id":"child","agentId":"child","result":"other"}"#,
        r#"{"type":"result","session_id":"noise","isSynthetic":true,"is_error":true}"#,
    ] {
        assert!(parser.parse_line(line).is_empty());
    }
    let summary = parser.finish();
    assert_eq!(summary.session_id.as_deref(), Some("parent"));
    assert_eq!(summary.final_response.as_deref(), Some("正常回答"));
    assert!(!summary.is_error);
}
