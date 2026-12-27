use flock_adapter_codex::{
    CodexLayout, CodexLogEntryKind, CodexSessionScanner, ParsedCodexLog, codex_fallback_id,
    extract_work_record_from_codex_log, is_absolute_workspace, locate_codex_session_log,
    normalize_workspace_key, parse_codex_jsonl, parse_codex_log_bytes, parse_codex_log_file,
    read_codex_titles, scan_codex_sessions, to_parsed_session,
};
use flock_sessiongraph::{ParseLimits, SessionSourceScanner, WorkRecordRequest, WorkStepKind};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const LIMITS: ParseLimits = ParseLimits {
    max_entry_chars: 4096,
    tool_call_chars: 512,
};

fn record(kind: &str, payload: Value) -> Value {
    json!({"type":kind, "payload":payload})
}

fn event(payload: Value) -> Value {
    record("event_msg", payload)
}

fn response(payload: Value) -> Value {
    record("response_item", payload)
}

fn message(role: &str, text: &str) -> Value {
    response(json!({"type":"message", "role":role, "content":[{"type":"input_text", "text":text}]}))
}

fn lines(records: &[Value]) -> String {
    records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse(records: &[Value]) -> ParsedCodexLog {
    parse_codex_jsonl(&lines(records))
}

fn compressed(bytes: &[u8]) -> Vec<u8> {
    zstd::encode_all(bytes, 1).unwrap()
}

#[test]
fn non_ascii_rollout_names_never_slice_a_utf8_codepoint() {
    // Construct exactly 36 trailing bytes, crossing the first group boundary.
    for letter in ["é", "中"] {
        let suffix = format!("1234567{letter}{}", "0".repeat(29 - letter.len()));
        let stem = format!("rollout-{suffix}");
        assert_eq!(codex_fallback_id(Path::new(&format!("{stem}.jsonl"))), stem);
    }
    let uuid = "019d2d03-6b7c-7f50-94f2-0df2a1c99a49";
    assert_eq!(
        codex_fallback_id(Path::new(&format!("rollout-é中文-{uuid}.jsonl.zst"))),
        uuid
    );
    for invalid in [uuid.replace('-', "_"), uuid.replace('a', "g")] {
        let stem = format!("rollout-{invalid}");
        assert_eq!(codex_fallback_id(Path::new(&format!("{stem}.jsonl"))), stem);
    }
}

#[test]
fn preserves_a_hundred_records_before_broken_utf8_in_plain_and_multiframe_logs() {
    let mut valid = "\n \r\n\u{feff}".to_owned();
    for n in 0..100 {
        valid.push_str(&message("assistant", &format!("记录 {n}")).to_string());
        valid.push_str("\r\n");
    }
    // Invalid bytes inside a quoted JSON string would be accepted after lossy conversion.
    let mut damage = message("assistant", "é").to_string().into_bytes();
    let index = damage.iter().position(|b| *b == 0xc3).unwrap();
    damage[index] = 0xff;
    damage.extend_from_slice(b"\n{\"type\":\"response_item\",\"payload\":\"\xe4\xb8");
    let raw = [valid.as_bytes(), &damage].concat();
    let frames = [compressed(&raw[..10]), compressed(&raw[10..])].concat();
    for log in [
        parse_codex_log_bytes(&raw, true).unwrap(),
        parse_codex_log_bytes(&frames, false).unwrap(),
    ] {
        assert_eq!(log.entries.len(), 100);
        assert_eq!(log.entries[0].seq, 3);
        assert_eq!(log.last_assistant_text.as_deref(), Some("记录 99"));
    }
}

#[test]
fn bom_is_consumed_once_even_if_the_first_nonblank_physical_line_is_invalid() {
    let dir = tempdir().unwrap();
    let index = dir.path().join("session_index.jsonl");
    let user = message("user", "late");
    let assistant = message("assistant", "kept");
    for first in [b"\xff\n".as_slice(), b"bad json\n"] {
        let mut bytes = b" \r\n".to_vec();
        bytes.extend_from_slice(first);
        bytes.extend_from_slice(format!("\u{feff}{user}\n{assistant}").as_bytes());
        let log = parse_codex_log_bytes(&bytes, true).unwrap();
        assert!(log.first_user_text.is_none());
        assert_eq!(log.entries.len(), 1);
        assert_eq!(log.entries[0].seq, 4);

        let mut data = first.to_vec();
        data.extend_from_slice("\u{feff}{\"id\":\"a\",\"thread_name\":\"late\"}\n{\"id\":\"b\",\"thread_name\":\"kept\"}".as_bytes());
        fs::write(&index, data).unwrap();
        let titles = read_codex_titles(dir.path());
        assert_eq!(titles.len(), 1);
        assert_eq!(titles["b"], "kept");
    }
    let mut data = "\r\n  \n\u{feff}{\"id\":\"a\",\"thread_name\":\"  中文  \"}\r\n"
        .as_bytes()
        .to_vec();
    data.extend_from_slice(b"{\"id\":\"a\",\"thread_name\":\"\xff\"}\n\xe4\xb8");
    fs::write(index, data).unwrap();
    assert_eq!(read_codex_titles(dir.path())["a"], "中文");
}

#[test]
fn exact_session_lookup_distinguishes_parent_delegates_and_forks() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let live = root.join("sessions/2026/12/27");
    let archive = root.join("archived_sessions");
    fs::create_dir_all(&live).unwrap();
    fs::create_dir_all(&archive).unwrap();
    let uuid = "019d2d03-6b7c-7f50-94f2-0df2a1c99a49";
    let main = archive.join("rollout-main.jsonl");
    let child = live.join("rollout-child.jsonl.zst");
    let fork = live.join(format!("rollout-é-{uuid}.jsonl"));
    let sibling = live.join("rollout-sibling.jsonl");
    let metadata = |m| format!("\n\u{feff}{}\n", record("session_meta", m));
    fs::write(&main, metadata(json!({"id":"parent","originator":"CLI"}))).unwrap();
    fs::write(
        &child,
        compressed(
            metadata(json!({
            "session_id":"parent", "source":{"subagent":{"thread_spawn":{
                "parent_thread_id":"parent","agent_nickname":"alice","agent_role":"reviewer"
            }}}}))
            .as_bytes(),
        ),
    )
    .unwrap();
    fs::write(
        &sibling,
        metadata(json!({"session_id":"worker", "parent_session_id":"parent",
        "agent_nickname":"bob"})),
    )
    .unwrap();
    fs::write(
        &fork,
        metadata(json!({"id":"forked", "forked_from_id":"parent"})),
    )
    .unwrap();
    let scanner = CodexSessionScanner::with_layout(CodexLayout::from_codex_home(root));
    let discovered = scan_codex_sessions(root);
    assert_eq!(discovered.len(), 4);
    let mut sessions = std::collections::HashMap::new();
    for file in discovered {
        assert!(file.workspace_fallback.is_empty());
        let session = scanner.parse(&file, &LIMITS).unwrap();
        assert_eq!(
            locate_codex_session_log(root, &session.id),
            Some(file.file_path)
        );
        assert!(session.cwd.is_empty());
        assert!(sessions.insert(session.id.clone(), session).is_none());
    }
    let alice = &sessions["parent:subagent:alice"];
    assert_eq!(alice.origin.as_deref(), Some("subagent"));
    assert_eq!(alice.parent_session.as_deref(), Some("parent"));
    assert_eq!(alice.agent_preset.as_deref(), Some("reviewer"));
    assert_eq!(
        sessions["parent:subagent:worker"].agent_preset.as_deref(),
        Some("bob")
    );
    assert_eq!(
        sessions["parent:fork:forked"].origin.as_deref(),
        Some("fork")
    );
    assert_eq!(
        sessions["parent:fork:forked"].parent_session.as_deref(),
        Some("parent")
    );
    assert_eq!(sessions["parent"].origin.as_deref(), Some("CLI"));
    assert_eq!(locate_codex_session_log(root, "parent"), Some(main));
    assert_eq!(locate_codex_session_log(root, "worker"), Some(sibling));
    assert_eq!(locate_codex_session_log(root, "rollout-child"), Some(child));
    assert_eq!(locate_codex_session_log(root, uuid), Some(fork.clone()));
    assert_eq!(
        locate_codex_session_log(root, &format!("rollout-é-{uuid}")),
        Some(fork)
    );
    for miss in [
        "child",
        "par",
        "alice",
        "parent:subagent:ali",
        &uuid[1..],
        "../main",
    ] {
        assert!(locate_codex_session_log(root, miss).is_none());
    }
}

#[test]
fn workspace_registry_and_turn_context_agree_on_absolute_paths() {
    let unc = r"\\server\share\项目";
    let verbatim = r"\\?\UnC\server\share\项目\";
    let drive = r"\\?\C:\repo\";
    for path in [unc, verbatim, drive, "/repo", "D:/repo", r"\\server\share"] {
        assert!(is_absolute_workspace(path), "{path}");
    }
    for path in [
        "",
        "chatgpt",
        "relative",
        "C:foo",
        "3:/bad",
        r"\rooted",
        r"\\server",
        r"\\?\UNC\bad",
    ] {
        assert!(!is_absolute_workspace(path), "{path}");
    }
    assert_eq!(
        normalize_workspace_key(unc),
        normalize_workspace_key(verbatim)
    );
    assert_eq!(
        normalize_workspace_key(drive),
        normalize_workspace_key("C:/repo")
    );
    assert_ne!(normalize_workspace_key("/"), normalize_workspace_key(""));
    #[cfg(windows)]
    assert_eq!(
        normalize_workspace_key(unc),
        normalize_workspace_key(r"\\SERVER\SHARE\项目")
    );
    let log = parse(&[
        record("session_meta", json!({"cwd":"/old"})),
        record("turn_context", json!({"cwd":verbatim})),
        record("turn_context", json!({"cwd":"relative"})),
        record("turn_context", json!({"cwd":" "})),
    ]);
    assert_eq!(log.cwd, verbatim);
    let root = tempdir().unwrap();
    fs::write(root.path().join(".codex-global-state.json"),json!({
        "electron-owner-value:active-workspace-roots:local":[unc,verbatim,drive,"C:/repo","chatgpt"]
    }).to_string()).unwrap();
    assert_eq!(
        flock_adapter_codex::sessiongraph::scan_codex_registered_workspaces(root.path()).len(),
        2
    );
}

#[test]
fn task_boundaries_and_message_mirrors_do_not_duplicate_turns() {
    let log = parse(&[
        event(json!({"type":"task_started","turn_id":"first"})),
        record("turn_context", json!({"turn_id":"first"})),
        event(json!({"type":"user_message","message":"one"})),
        message("user", "one"),
        event(json!({"type":"agent_message","message":"reply"})),
        message("assistant", "reply"),
        event(json!({"type":"task_complete","last_agent_message":"reply"})),
        event(json!({"type":"task_started"})),
        message("user", "two"),
        event(json!({"type":"user_message","message":"two"})),
        event(json!({"type":"error","message":"failure"})),
        event(json!({"type":"turn_aborted","reason":"stopped"})),
        event(json!({"type":"task_started"})),
        event(json!({"type":"task_complete","last_agent_message":"final"})),
    ]);
    assert_eq!(log.turn_count, 3);
    assert_eq!(log.first_user_text.as_deref(), Some("one"));
    assert_eq!(log.last_assistant_text.as_deref(), Some("final"));
    assert_eq!(
        log.entries
            .iter()
            .filter(|e| matches!(e.kind, CodexLogEntryKind::User { .. }))
            .count(),
        2
    );
    assert_eq!(log.turns[0].steps.len(), 1);
    let errors = &log.turns[1].steps;
    assert_eq!(errors.len(), 2);
    assert!(errors.iter().all(|s| s.is_error == Some(true)));
    assert_eq!(errors[0].text.as_deref(), Some("failure"));
    assert_eq!(errors[1].text.as_deref(), Some("stopped"));
    assert_eq!(log.turns[2].steps.len(), 1);
}

#[test]
fn user_boundaries_route_late_results_to_the_invoking_turn_once() {
    let log = parse(&[
        message("user", "start"),
        response(
            json!({"type":"local_shell_call","call_id":"local","status":"failed",
            "action":{"type":"exec","command":["cargo","check"]}}),
        ),
        response(
            json!({"type":"custom_tool_call","name":"edit","call_id":"edit","input":"changes"}),
        ),
        message("user", "next"),
        response(
            json!({"type":"function_call_output","call_id":"local","name":"wrong","output":"done"}),
        ),
        response(json!({"type":"function_call_output","call_id":"local","output":"duplicate"})),
        response(json!({"type":"custom_tool_call_output","call_id":"edit","output":"applied"})),
        response(json!({"type":"tool_result","call_id":"orphan","output":"standalone"})),
        message("assistant", "answer"),
    ]);
    assert_eq!(log.turn_count, 2);
    let first = &log.turns[0].steps;
    assert_eq!(first.len(), 4);
    assert_eq!(first[0].tool_input.as_deref(), Some("cargo check"));
    assert_eq!(first[0].is_error, Some(true));
    assert_eq!(first[2].call_id.as_deref(), Some("local"));
    assert_eq!(first[2].tool_name.as_deref(), Some("local_shell"));
    assert_eq!(first[2].tool_output.as_deref(), Some("done"));
    assert_eq!(first[3].tool_name.as_deref(), Some("edit"));
    let second = &log.turns[1].steps;
    assert_eq!(second.len(), 2);
    assert_eq!(second[0].tool_name, None);
    assert_eq!(second[0].tool_output.as_deref(), Some("standalone"));
    let turns: Vec<_> = log
        .entries
        .iter()
        .filter(|e| matches!(e.kind, CodexLogEntryKind::ToolResult { .. }))
        .map(|e| e.turn)
        .collect();
    assert_eq!(turns, [1, 1, 2]);
}

#[test]
fn tool_errors_survive_empty_outputs_and_nested_status_formats() {
    let log = parse(&[
        response(json!({"type":"function_call_output","is_error":true,"output":""})),
        response(json!({"type":"function_call_output","exit_code":1,"output":"failed"})),
        response(
            json!({"type":"function_call_output","output":{"metadata":{"exit_code":-1},"stdout":"details"}}),
        ),
        response(json!({"type":"tool_result","status":"FAILED"})),
        response(json!({"type":"tool_result","output":{"stderr":"warning"}})),
        response(json!({"type":"tool_result","stderr":"detail","is_error":false})),
        response(
            json!({"type":"tool_result","output":"Process exited with code 2\nOutput:\nfailed"}),
        ),
        response(
            json!({"type":"tool_result","exitCode":0,"is_error":false,"stderr":"","output":"ok"}),
        ),
    ]);
    let steps = &log.turns[0].steps;
    assert_eq!(steps.len(), 8);
    assert!(
        steps[..7]
            .iter()
            .all(|s| s.kind == WorkStepKind::ToolResult && s.is_error == Some(true))
    );
    assert_eq!(steps[0].tool_output.as_deref(), Some("[tool error]"));
    assert_eq!(steps[2].tool_output.as_deref(), Some("details"));
    assert_eq!(steps[4].tool_output.as_deref(), Some("warning"));
    assert_eq!(steps[7].is_error, Some(false));
    let session = to_parsed_session(&log, "test", "chatgpt", 0, &Default::default(), &LIMITS);
    assert!(session.cwd.is_empty());
    assert_eq!(session.entries[0].text, "[tool error]");
}

#[test]
fn result_blocks_render_only_bounded_text_and_media_descriptions() {
    let data = "A".repeat(256 * 1024);
    let log = parse(&[
        response(json!({"type":"function_call_output","output":[
            {"type":"text","text":"before"},
            {"type":"image","source":{"media_type":"image/png","data":data}},
            {"type":"document","mimeType":"application/pdf","data":data},
            {"type":"binary","bytes":data},
            {"type":"input_image","image_url":format!("data:image/webp;base64,{data}")},
            {"type":"output_text","text":"after"}
        ]})),
        response(
            json!({"type":"tool_result","content":{"content":[{"text":"界".repeat(7999)},{"text":"too long"}]}}),
        ),
        response(json!({"type":"custom_tool_call_output","output":{"text":"😀".repeat(9000)}})),
    ]);
    let steps = &log.turns[0].steps;
    assert_eq!(steps.len(), 3);
    let output = steps[0].tool_output.as_deref().unwrap();
    assert!(output.starts_with("before\n[image image/png ~196608 bytes]"));
    assert!(output.contains("[document application/pdf ~196608 bytes]"));
    assert!(output.contains("[binary application/octet-stream ~196608 bytes]"));
    assert!(output.ends_with("[image image/webp ~196608 bytes]\nafter"));
    assert!(output.len() < 256);
    for step in &steps[1..] {
        assert_eq!(
            step.tool_output.as_ref().unwrap().encode_utf16().count(),
            8000
        );
    }
    let session = to_parsed_session(&log, "test", "", 0, &Default::default(), &LIMITS);
    assert_eq!(session.entries[0].text, output);
    assert!(session.entries[1].clipped);
    for entry in log.entries {
        let CodexLogEntryKind::ToolResult { output, .. } = entry.kind else {
            panic!()
        };
        assert!(!output.contains(&data[..40]));
    }
}

#[test]
fn work_record_uses_latest_ties_and_a_strict_time_window_without_overflow() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("rollout-turns.jsonl");
    let timed = |id: &str, time: &str| json!({"type":"turn_context","timestamp":time,"payload":{"turn_id":id}});
    let input = lines(&[
        timed("first", "2026-01-01T00:00:00Z"),
        message("assistant", "same answer"),
        timed("second", "2026-01-01T00:02:00Z"),
        message("assistant", "same answer"),
        timed("empty", "2026-01-01T00:03:00Z"),
    ]);
    fs::write(&path, input).unwrap();
    let t0 = parse_codex_log_file(&path).unwrap().turns[0].start_time;
    let select = |ts, content: Option<&str>| {
        extract_work_record_from_codex_log(
            &path,
            &WorkRecordRequest {
                session_id: "test".into(),
                target_time_ms: ts,
                message_content: content.map(str::to_owned),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap()
        .turn
    };
    assert_eq!(select(None, None), Some(2));
    assert_eq!(select(None, Some("miss")), Some(2));
    assert_eq!(select(None, Some("same answer")), Some(2));
    assert_eq!(select(Some(t0 + 10), Some("same answer")), Some(1));
    assert_eq!(select(Some(t0 + 60_000), None), Some(2));
    assert_eq!(select(Some(t0 - 600_000), None), Some(1));
    assert_eq!(select(Some(t0 - 600_001), Some("miss")), None);
    assert_eq!(select(Some(i64::MIN), None), None);
    assert_eq!(select(Some(i64::MAX), None), None);
    assert_eq!(select(Some(i64::MIN), Some("same answer")), Some(1));
}

#[test]
fn repeated_prompts_are_distinct_even_when_events_mirror_the_same_text() {
    let log = parse(&[
        event(json!({"type":"user_message","message":"again"})),
        message("user", "again"),
        message("assistant", "working"),
        event(json!({"type":"agent_message","message":"working"})),
        event(json!({"type":"user_message","message":"again"})),
        message("user", "again"),
        message("assistant", "working"),
        message("assistant", "working"),
    ]);
    assert_eq!(log.turn_count, 2);
    assert_eq!(log.entries.len(), 5);
    assert_eq!(log.turns[0].steps.len(), 1);
    assert_eq!(log.turns[1].steps.len(), 2);
}

#[test]
fn shell_failure_and_encoded_result_envelopes_retain_status_without_media() {
    let encoded = json!({"metadata":{"exit_code":1},"output":[
        {"type":"image","mime_type":"image/png","data":"A".repeat(4000)},
        {"type":"text","text":"details"}
    ]})
    .to_string();
    let log = parse(&[
        response(
            json!({"type":"local_shell_call","id":"call","command":"check","status":"failed"}),
        ),
        response(json!({"type":"local_shell_call_output","call_id":"call","output":""})),
        response(json!({"type":"function_call_output","output":encoded})),
        response(json!({"type":"tool_result","output":"{\"ok\":true}"})),
    ]);
    let steps = &log.turns[0].steps;
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[1].tool_name.as_deref(), Some("local_shell"));
    assert_eq!(steps[1].tool_output.as_deref(), Some("[tool error]"));
    assert_eq!(steps[2].is_error, Some(true));
    assert_eq!(
        steps[2].tool_output.as_deref(),
        Some("[image image/png ~3000 bytes]\ndetails")
    );
    assert_eq!(steps[3].tool_output.as_deref(), Some("{\"ok\":true}"));
}

#[test]
fn explicit_time_prefers_proximity_and_no_time_prefers_send_content() {
    let tmp = tempdir().unwrap();
    let path = tmp.path().join("rollout-ranked.jsonl");
    fs::write(&path,lines(&[
        json!({"type":"turn_context","timestamp":"2026-01-01T00:00:00Z","payload":{"turn_id":"a"}}),
        response(json!({"type":"function_call","name":"flock_send","arguments":{"content":"hello"}})),
        json!({"type":"turn_context","timestamp":"2026-01-01T00:01:00Z","payload":{"turn_id":"b"}}),
        message("assistant","hello"),
    ])).unwrap();
    let second = parse_codex_log_file(&path).unwrap().turns[1].start_time;
    for (target, expected) in [(None, 1), (Some(second - 30_000), 2), (Some(second), 2)] {
        let record = extract_work_record_from_codex_log(
            &path,
            &WorkRecordRequest {
                session_id: "ranked".into(),
                target_time_ms: target,
                message_content: Some("hello".into()),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(record.turn, Some(expected));
    }
}
