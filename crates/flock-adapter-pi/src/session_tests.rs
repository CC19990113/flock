//! Hermetic unit tests for Pi Coding Agent JSONL v3 parsing, CWD encoding/decoding,
//! scanner discovery, symlink safety, raw event reads, and WorkRecord extraction.

use crate::session_io::MAX_LINE_BYTES;
use crate::session_log::{
    DEFAULT_PARSE_LIMITS, decode_cwd_dir, encode_cwd_dir, extract_work_record_from_pi_log,
    parse_pi_jsonl, parse_pi_log_file, pi_fallback_id, read_pi_session_header, to_parsed_session,
};
use crate::sessiongraph::{
    PiSessionScanner, list_local_pi_sessions, locate_pi_session_log, pick_session_log_file,
    read_raw_event_from_source, scan_pi_sessions_with_layout,
    scan_pi_sessions_with_layout_health,
};
use crate::{PiLayout, PiLogEntryKind};
use flock_sessiongraph::{
    ParseLimits, ScanHealth, SessionGraphConfig, SessionSourceScanner, WorkRecordRequest,
    WorkStepKind,
};
use serde_json::json;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn fixture() -> (TempDir, PiLayout) {
    let dir = TempDir::new().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap_or_else(|_| dir.path().to_path_buf());
    let layout = PiLayout::from_roots(&root, root.join(".pi").join("agent"));
    fs::create_dir_all(layout.sessions_dir()).unwrap();
    (dir, layout)
}

#[test]
fn cwd_dir_encoding_and_decoding() {
    assert_eq!(encode_cwd_dir("/Users/admin"), "--Users-admin--");
    assert_eq!(encode_cwd_dir("/Users/admin/www/flock"), "--Users-admin-www-flock--");
    assert_eq!(encode_cwd_dir(r"C:\Users\dev\repo"), "--C--Users-dev-repo--");
    assert_eq!(encode_cwd_dir(r"\\server\share"), "--server-share--");

    assert_eq!(decode_cwd_dir("--Users-admin--").as_deref(), Some("/Users/admin"));
    assert_eq!(
        decode_cwd_dir("--C--Users-dev-repo--").as_deref(),
        Some("C:/Users/dev/repo")
    );
    assert_eq!(decode_cwd_dir("----"), None);
    assert_eq!(decode_cwd_dir("not-wrapped"), None);
}

#[test]
fn fallback_id_extracts_uuid_after_last_underscore() {
    assert_eq!(
        pi_fallback_id(Path::new(
            "/sessions/--Users-admin--/2026-12-29T03-03-31-215Z_01a2bfc0-c48d-7254-873d-630149cd3e25.jsonl"
        )),
        "01a2bfc0-c48d-7254-873d-630149cd3e25"
    );
    assert_eq!(pi_fallback_id(Path::new("/sessions/simple-id.jsonl")), "simple-id");
}

#[test]
fn parses_pi_v3_header_messages_metadata_and_latest_session_info_title() {
    let lines = [
        json!({
            "type": "session",
            "version": 3,
            "id": "01a2bfc0-c48d-7254-873d-630149cd3e25",
            "timestamp": "2026-12-29T03:03:31.215Z",
            "cwd": "/Users/admin/www/flock",
            "parentSession": "parent-uuid-1"
        })
        .to_string(),
        json!({"type": "model_change", "provider": "anthropic", "model": "claude"}).to_string(),
        json!({"type": "thinking_level_change", "thinkingLevel": "high"}).to_string(),
        json!({"type": "session_info", "id": "si1", "timestamp": "2026-12-29T03:03:32Z", "name": "Draft Title"}).to_string(),
        json!({"type": "session_info", "id": "si2", "timestamp": "2026-12-29T03:03:33Z", "name": "   "}).to_string(),
        json!({"type": "message", "id": "sys", "timestamp": "2026-12-29T03:03:34Z", "message": {"role": "system", "content": "hidden system prompt"}}).to_string(),
        json!({"type": "message", "id": "u1", "timestamp": "2026-12-29T03:03:35Z", "message": {"role": "user", "content": "Check repo status"}}).to_string(),
        json!({"type": "compaction", "summary": "ignored"}).to_string(),
        json!({"type": "branch_summary", "summary": "ignored"}).to_string(),
        json!({"type": "custom", "customType": "ext", "data": {}}).to_string(),
        json!({"type": "label", "targetId": "u1", "label": "pin"}).to_string(),
        json!({"type": "usage", "input": 100, "output": 50}).to_string(),
        json!({"type": "custom_message", "customType": "note", "content": "ignored"}).to_string(),
        json!({
            "type": "message",
            "id": "a1",
            "timestamp": "2026-12-29T03:03:36Z",
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "thinking", "thinking": "Inspect git status first"},
                    {"type": "toolCall", "id": "tc1", "name": "bash", "arguments": {"command": "git status"}},
                    {"type": "text", "text": "Running status check."}
                ],
                "stopReason": "toolUse",
                "usage": {"input": 10, "output": 20},
                "durationMs": 420
            }
        })
        .to_string(),
        json!({
            "type": "message",
            "id": "tr1",
            "timestamp": "2026-12-29T03:03:37Z",
            "message": {
                "role": "toolResult",
                "toolCallId": "tc1",
                "toolName": "bash",
                "content": [{"type": "text", "text": "clean tree"}],
                "isError": false,
                "durationMs": 50
            }
        })
        .to_string(),
        json!({
            "type": "message",
            "id": "u2",
            "timestamp": "2026-12-29T03:03:38Z",
            "message": {
                "role": "user",
                "content": [
                    {"type": "text", "text": "Inspect screenshot"},
                    {"type": "image", "data": "base64..."}
                ]
            }
        })
        .to_string(),
        json!({"type": "session_info", "id": "si3", "timestamp": "2026-12-29T03:03:39Z", "name": "Final Session Title"}).to_string(),
    ];

    let parsed = parse_pi_jsonl(&lines.join("\n"));
    assert_eq!(parsed.session_id.as_deref(), Some("01a2bfc0-c48d-7254-873d-630149cd3e25"));
    assert_eq!(parsed.version, Some(3));
    assert_eq!(parsed.cwd, "/Users/admin/www/flock");
    assert_eq!(parsed.parent_session.as_deref(), Some("parent-uuid-1"));
    assert_eq!(parsed.title.as_deref(), Some("Final Session Title"));
    assert_eq!(parsed.turn_count, 2);
    assert_eq!(parsed.first_user_text.as_deref(), Some("Check repo status"));
    assert_eq!(parsed.last_assistant_text.as_deref(), Some("Running status check."));
    assert_eq!(parsed.entries.len(), 5);

    assert!(matches!(&parsed.entries[0].kind, PiLogEntryKind::User { text } if text == "Check repo status"));
    assert!(matches!(&parsed.entries[1].kind, PiLogEntryKind::Tool { text } if text.contains("bash") && text.contains("git status")));
    assert!(matches!(&parsed.entries[2].kind, PiLogEntryKind::Assistant { text } if text == "Running status check."));
    assert!(matches!(&parsed.entries[3].kind, PiLogEntryKind::ToolResult { tool_name: Some(name), output, is_error: Some(false) } if name == "bash" && output == "clean tree"));
    assert!(matches!(&parsed.entries[4].kind, PiLogEntryKind::User { text } if text == "Inspect screenshot"));

    let session = to_parsed_session(&parsed, "fallback", "/fallback", None, 0, &DEFAULT_PARSE_LIMITS);
    assert_eq!(session.origin.as_deref(), Some("pi"));
    assert_eq!(session.parent_session.as_deref(), Some("parent-uuid-1"));
    assert_eq!(session.title.as_deref(), Some("Final Session Title"));
    assert!(session.entries.iter().any(|e| e.kind == "title" && e.text == "Final Session Title"));
    assert!(session.entries.iter().any(|e| e.kind == "tool_result" && e.text == "[bash] clean tree"));
}

#[test]
fn empty_session_info_does_not_clear_previous_title() {
    let parsed = parse_pi_jsonl(
        &[
            json!({"type": "session", "version": 3, "id": "s1", "cwd": "/repo"}).to_string(),
            json!({"type": "session_info", "name": "Keep Me"}).to_string(),
            json!({"type": "session_info", "name": ""}).to_string(),
            json!({"type": "session_info", "name": null}).to_string(),
            json!({"type": "session_info"}).to_string(),
        ]
        .join("\n"),
    );
    assert_eq!(parsed.title.as_deref(), Some("Keep Me"));
}

#[test]
fn malformed_and_oversized_lines_preserve_physical_seq_numbers() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("s.jsonl");
    let mut bytes = br#"{"type":"session","version":3,"id":"s1","cwd":"/repo"}"#.to_vec();
    bytes.extend_from_slice(b"\r\nnot-valid-json\r\n");
    bytes.extend(std::iter::repeat_n(b' ', MAX_LINE_BYTES + 2));
    bytes.extend_from_slice(b"{\"type\":\"message\",\"message\":{\"role\":\"user\",\"content\":\"skip\"}}\r\n");
    bytes.extend_from_slice(
        br#"{"type":"message","message":{"role":"user","content":"kept"}}"#,
    );
    fs::write(&file, bytes).unwrap();

    let log = parse_pi_log_file(&file).unwrap();
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries[0].seq, 4);
    assert_eq!(log.first_user_text.as_deref(), Some("kept"));

    let raw = read_raw_event_from_source(&file, 4).unwrap().unwrap();
    assert_eq!(raw["seq"], 4);
    assert_eq!(raw["type"], "message");
    assert!(read_raw_event_from_source(&file, 2).unwrap().is_none());
    assert!(read_raw_event_from_source(&file, 0).unwrap().is_none());
    assert!(read_raw_event_from_source(&file, -1).unwrap().is_none());
}

#[test]
fn late_tool_result_attaches_to_calling_turn_and_tracks_errors() {
    let log = parse_pi_jsonl(
        &[
            json!({"type": "message", "timestamp": "2026-12-29T03:00:01Z", "message": {"role": "user", "content": "first"}}).to_string(),
            json!({"type": "message", "timestamp": "2026-12-29T03:00:02Z", "message": {"role": "assistant", "content": [{"type": "toolCall", "id": "c1", "name": "read", "arguments": {"path": "a"}}]}}).to_string(),
            json!({"type": "message", "timestamp": "2026-12-29T03:00:03Z", "message": {"role": "user", "content": "second"}}).to_string(),
            json!({"type": "message", "timestamp": "2026-12-29T03:00:04Z", "message": {"role": "toolResult", "toolCallId": "c1", "content": "ENOENT", "isError": true}}).to_string(),
        ]
        .join("\n"),
    );

    assert_eq!(log.turn_count, 2);
    assert_eq!(log.turns[0].steps.len(), 2);
    let tr = &log.turns[0].steps[1];
    assert_eq!(tr.kind, WorkStepKind::ToolResult);
    assert_eq!(tr.tool_name.as_deref(), Some("read"));
    assert_eq!(tr.tool_output.as_deref(), Some("ENOENT"));
    assert_eq!(tr.is_error, Some(true));
    assert_eq!(log.entries.last().unwrap().turn, 1);
}

#[test]
fn scanner_discovers_locates_lists_and_extracts_work_record() {
    let (_dir, layout) = fixture();
    let ws = "/Users/admin/myrepo";
    let bucket = layout.sessions_dir().join(encode_cwd_dir(ws));
    fs::create_dir_all(&bucket).unwrap();
    let sid = "01a2bfc0-c48d-7254-873d-630149cd3e25";
    let log_path = bucket.join(format!("2026-12-29T03-03-31-215Z_{sid}.jsonl"));

    let content = [
        json!({"type": "session", "version": 3, "id": sid, "timestamp": "2026-12-29T03:03:31.215Z", "cwd": ws}).to_string(),
        json!({"type": "session_info", "timestamp": "2026-12-29T03:03:32Z", "name": "Fix bug"}).to_string(),
        json!({"type": "message", "timestamp": "2026-12-29T03:03:33Z", "message": {"role": "user", "content": "fix it"}}).to_string(),
        json!({"type": "message", "timestamp": "2026-12-29T03:03:34Z", "message": {"role": "assistant", "content": [
            {"type": "thinking", "thinking": "check lib.rs"},
            {"type": "toolCall", "id": "call-flock", "name": "mcp__flock__flock_send", "arguments": {"content": "Bug fixed cleanly."}},
            {"type": "text", "text": "Done."}
        ]}}).to_string(),
        json!({"type": "message", "timestamp": "2026-12-29T03:03:35Z", "message": {"role": "toolResult", "toolCallId": "call-flock", "toolName": "mcp__flock__flock_send", "content": "sent", "isError": false}}).to_string(),
    ]
    .join("\n");
    fs::write(&log_path, format!("{content}\n")).unwrap();

    let header = read_pi_session_header(&log_path).unwrap();
    assert_eq!(header.id, sid);
    assert_eq!(header.version, Some(3));
    assert_eq!(header.cwd, ws);

    assert_eq!(pick_session_log_file(&bucket).as_deref(), Some(log_path.as_path()));

    let found = scan_pi_sessions_with_layout(&layout);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].source, "pi");
    assert_eq!(found[0].id_fallback, sid);
    assert_eq!(found[0].workspace_fallback, ws);

    let located = locate_pi_session_log(&layout, sid);
    assert_eq!(located.as_deref(), Some(log_path.as_path()));
    assert!(locate_pi_session_log(&layout, "../escape").is_none());

    let local = list_local_pi_sessions(&layout);
    assert_eq!(local.len(), 1);
    assert_eq!(local[0].session_id, sid);
    assert_eq!(local[0].title.as_deref(), Some("Fix bug"));
    assert_eq!(local[0].workspace_path.as_deref(), Some(ws));
    assert_eq!(local[0].summary.as_deref(), Some("Done."));

    let scanner = PiSessionScanner::with_layout(layout.clone());
    let cfg = SessionGraphConfig::isolated(_dir.path().join("index.db"));
    assert_eq!(scanner.scan_with_health(&cfg).health, ScanHealth::Ok);
    let parsed = scanner
        .parse(
            &found[0],
            &ParseLimits {
                max_entry_chars: 500,
                tool_call_chars: 500,
            },
        )
        .unwrap();
    assert_eq!(parsed.title.as_deref(), Some("Fix bug"));
    assert_eq!(parsed.cwd, ws);

    let wr = extract_work_record_from_pi_log(
        &log_path,
        &WorkRecordRequest {
            source: Some("pi".to_owned()),
            session_id: sid.to_owned(),
            target_time_ms: None,
            message_content: Some("Bug fixed cleanly.".to_owned()),
            max_steps: None,
        },
    )
    .unwrap()
    .unwrap();
    assert!(wr.available);
    assert_eq!(wr.source.as_deref(), Some("pi"));
    assert_eq!(wr.turn, Some(1));
    assert_eq!(wr.steps.len(), 4);
    assert_eq!(wr.steps[0].kind, WorkStepKind::Thinking);
    assert_eq!(wr.steps[1].tool_name.as_deref(), Some("mcp__flock__flock_send"));
    assert_eq!(wr.steps[3].kind, WorkStepKind::ToolResult);
    assert_eq!(wr.steps[3].tool_output.as_deref(), Some("sent"));
}

#[test]
fn flat_headless_session_uses_header_cwd_through_sessiongraph() {
    let (_dir, layout) = fixture();
    let sid = "01a2bfc0-c48d-7254-873d-630149cd3e25";
    let cwd = "/workspace/my-repo";
    let root = layout.sessions_dir();
    let path = root.join(format!("2026-12-29T03-03-31-215Z_{sid}.jsonl"));
    let header = json!({
        "type": "session", "version": 3, "id": sid,
        "timestamp": "2026-12-29T03:03:31.215Z", "cwd": cwd
    });
    fs::write(&path, format!("{header}\n")).unwrap();

    let scan = scan_pi_sessions_with_layout_health(&layout);
    assert_eq!(scan.health, ScanHealth::Ok);
    assert!(scan.is_complete());
    assert_eq!(scan.items.len(), 1);
    let found = &scan.items[0];
    assert_eq!(fs::canonicalize(&found.file_path).unwrap(), path);
    assert_eq!(fs::canonicalize(&found.session_dir).unwrap(), root);
    assert_eq!(found.id_fallback, sid);
    assert_eq!(found.workspace_fallback, cwd);
    assert_eq!(locate_pi_session_log(&layout, sid).unwrap(), found.file_path);
    assert_eq!(parse_pi_log_file(&path).unwrap().cwd, cwd);

    let local = list_local_pi_sessions(&layout);
    assert_eq!(local.len(), 1);
    assert_eq!(local[0].session_id, sid);
    assert_eq!(local[0].workspace_path.as_deref(), Some(cwd));

    let scanner = PiSessionScanner::with_layout(layout);
    let parsed = scanner.parse(found, &DEFAULT_PARSE_LIMITS).unwrap();
    assert_eq!(parsed.cwd, cwd);
}

#[test]
fn only_nested_sessions_infer_missing_cwd_from_a_bucket_name() {
    let (_dir, mut layout) = fixture();
    layout.sessions_dir = layout.agent_dir.join("--work-repo--");
    let bucket = layout.sessions_dir.join("--real-project--");
    fs::create_dir_all(&bucket).unwrap();
    for (dir, sid) in [(&layout.sessions_dir, "flat"), (&bucket, "nested")] {
        let path = dir.join(format!("2026-12-29T03-03-31-215Z_{sid}.jsonl"));
        let header = json!({"type": "session", "version": 3, "id": sid});
        fs::write(path, header.to_string()).unwrap();
    }

    let local = list_local_pi_sessions(&layout);
    let flat = local.iter().find(|s| s.session_id == "flat").unwrap();
    let nested = local.iter().find(|s| s.session_id == "nested").unwrap();
    assert_eq!(flat.workspace_path, None);
    assert_eq!(nested.workspace_path.as_deref(), Some("/real/project"));
}

#[test]
fn scan_health_reports_missing_and_empty_roots() {
    let dir = TempDir::new().unwrap();
    let layout = PiLayout::from_roots(dir.path(), dir.path().join(".pi").join("agent"));
    assert_eq!(
        scan_pi_sessions_with_layout_health(&layout).health,
        ScanHealth::RootMissing
    );
    fs::create_dir_all(layout.sessions_dir()).unwrap();
    assert_eq!(
        scan_pi_sessions_with_layout_health(&layout).health,
        ScanHealth::Empty
    );
}

#[cfg(unix)]
#[test]
fn flat_jsonl_metadata_error_marks_scan_incomplete() {
    let (_dir, layout) = fixture();
    let root = layout.sessions_dir();
    let broken = root.join("2026-12-29T03-03-31-215Z_missing.jsonl");
    std::os::unix::fs::symlink(root.join("missing"), &broken).unwrap();

    let scan = scan_pi_sessions_with_layout_health(&layout);
    assert!(!scan.is_complete());
    assert!(scan.items.is_empty());
    assert_eq!(scan.issues.len(), 1);
    assert_eq!(scan.issues[0].path, broken);
}

#[cfg(unix)]
#[test]
fn scanner_ignores_symlinks_escaping_sessions_root() {
    let (dir, layout) = fixture();
    let outside = dir.path().join("outside.jsonl");
    fs::write(
        &outside,
        json!({"type": "session", "version": 3, "id": "escape", "cwd": "/outside"}).to_string(),
    )
    .unwrap();
    let bucket = layout.sessions_dir().join("--outside--");
    fs::create_dir_all(&bucket).unwrap();
    std::os::unix::fs::symlink(&outside, bucket.join("escape.jsonl")).unwrap();

    assert!(scan_pi_sessions_with_layout(&layout).is_empty());
    assert!(locate_pi_session_log(&layout, "escape").is_none());
}
