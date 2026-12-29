use flock_adapter_pi::{
    PiLayout, PiSessionScanner, PiStreamParser, extract_work_record_from_pi_log,
    parse_pi_log_file,
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner, WorkRecordRequest};
use std::fs;

const USER_LINE: &str = r#"{"type":"message","id":"m1","parentId":null,"timestamp":"2026-12-29T03:00:00Z","message":{"role":"user","content":"任务🙂"}}"#;
const HEADER_LINE: &str = r#"{"type":"session","version":3,"id":"01a2bfc0-c48d-7254-873d-630149cd3e25","timestamp":"2026-12-29T03:00:00Z","cwd":"/repo"}"#;

#[test]
fn corrupt_jsonl_and_invalid_utf8_do_not_panic_or_abort_parse() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("2026-12-29T03-00-00Z_corrupt.jsonl");
    let mut bytes = format!("\u{feff}{HEADER_LINE}\r\n{USER_LINE}\r\n").into_bytes();
    bytes.extend_from_slice(b"\x80\n{\"type\":\n\xf0\x9f\n[]\n42\n");
    bytes.extend_from_slice(
        br#"{"type":"message","id":"m2","parentId":"m1","timestamp":"2026-12-29T03:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"survived"}]}}"#,
    );
    bytes.extend_from_slice(b"\n{\"truncated\":");
    fs::write(&path, bytes).unwrap();

    let log = parse_pi_log_file(&path).unwrap();
    assert_eq!(log.cwd, "/repo");
    assert_eq!(log.turn_count, 1);
    assert_eq!(log.last_assistant_text.as_deref(), Some("survived"));
}

#[test]
fn missing_or_corrupt_session_header_is_handled_safely() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("2026-12-29T03-00-00Z_no-header.jsonl");

    // 1. Missing header entirely (starts directly with message line)
    fs::write(&path, format!("{USER_LINE}\n")).unwrap();
    let parsed = parse_pi_log_file(&path).unwrap();
    assert_eq!(parsed.turn_count, 1);

    // 2. Corrupt first line followed by valid message
    fs::write(&path, format!("{{not-json\n{USER_LINE}\n")).unwrap();
    let parsed_corrupt = parse_pi_log_file(&path).unwrap();
    assert_eq!(parsed_corrupt.turn_count, 1);

    // 3. Empty file and isolated BOM
    for empty in [b"".as_slice(), b"\xef\xbb\xbf".as_slice(), b"\xef\xbb\xbf\r\n"] {
        fs::write(&path, empty).unwrap();
        let parsed_empty = parse_pi_log_file(&path).unwrap();
        assert!(parsed_empty.entries.is_empty());
    }
}

#[test]
fn unicode_line_separators_inside_json_strings_stay_on_single_record() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("2026-12-29T03-00-00Z_unicode-sep.jsonl");
    let content = format!(
        "{HEADER_LINE}\n{{\"type\":\"message\",\"id\":\"m1\",\"parentId\":null,\"timestamp\":\"2026-12-29T03:00:00Z\",\"message\":{{\"role\":\"user\",\"content\":\"a\u{2028}b\u{2029}c\"}}}}\n"
    );
    fs::write(&path, content).unwrap();

    let parsed = parse_pi_log_file(&path).unwrap();
    assert_eq!(parsed.turn_count, 1);
    assert_eq!(parsed.first_user_text.as_deref(), Some("a\u{2028}b\u{2029}c"));

    // Stream parser also preserves U+2028 / U+2029 inside delta strings.
    let mut sp = PiStreamParser::new("pi", "s1", None, None);
    let deltas = sp.parse_line(
        "{\"type\":\"message_update\",\"usage\":{},\"assistantMessageEvent\":{\"type\":\"text_delta\",\"contentIndex\":0,\"delta\":\"x\u{2028}y\u{2029}z\"}}",
    );
    assert_eq!(deltas.len(), 1);
    assert_eq!(deltas[0].delta, "x\u{2028}y\u{2029}z");
}

#[test]
fn stream_parser_ignores_malformed_lines_and_non_objects() {
    let mut parser = PiStreamParser::new("pi", "placeholder", None, None);
    for line in [
        "",
        "   ",
        "not json",
        "{truncated",
        "[]",
        "123",
        "\"string\"",
        "null",
        "true",
        r#"{"type":"session","version":3,"id":"../escape"}"#,
        r#"{"type":"entry_appended","entry":"not-an-object"}"#,
        r#"{"type":"message_update","assistantMessageEvent":null}"#,
        r#"{"type":"message_end","message":[]}"#,
        r#"{"type":"turn_end","toolResults":"oops"}"#,
        r#"{"type":"unknown_future_event","payload":{"nested":true}}"#,
    ] {
        let deltas = parser.parse_line(line);
        assert!(deltas.is_empty(), "unexpected delta for {line:?}: {deltas:?}");
    }
    assert_eq!(parser.discovered_session_id(), None);
    let summary = parser.finish();
    assert!(!summary.is_error);
    assert!(summary.final_response.is_none());
}

#[test]
fn extreme_target_time_does_not_overflow_work_record_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("2026-12-29T03-00-00Z_extreme.jsonl");
    fs::write(
        &path,
        concat!(
            r#"{"type":"session","version":3,"id":"extreme-1","timestamp":"1969-12-31T23:59:59Z","cwd":"/repo"}"#,
            "\n",
            r#"{"type":"message","id":"m1","parentId":null,"timestamp":"1969-12-31T23:59:59Z","message":{"role":"user","content":"hello"}}"#,
            "\n",
            r#"{"type":"message","id":"m2","parentId":"m1","timestamp":"1970-01-01T00:00:01Z","message":{"role":"assistant","content":[{"type":"text","text":"world"}]}}"#,
            "\n"
        ),
    )
    .unwrap();
    for target in [i64::MIN, i64::MAX] {
        let req = WorkRecordRequest {
            target_time_ms: Some(target),
            ..Default::default()
        };
        let record = extract_work_record_from_pi_log(&path, &req)
            .unwrap()
            .unwrap();
        assert!(record.available);
    }
}

#[test]
fn incomplete_discovery_never_authorizes_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let agent_dir = dir.path().join("agent");
    let cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
    let layout = PiLayout::from_roots(dir.path(), &agent_dir);
    let scanner = PiSessionScanner::with_layout(layout);
    let root = scanner.root_path(&cfg).unwrap();

    let missing = scanner.scan_with_health(&cfg);
    assert_eq!(missing.health, ScanHealth::RootMissing);
    assert!(!missing.is_complete());

    fs::create_dir_all(root.parent().unwrap()).unwrap();
    fs::write(&root, b"not-a-dir").unwrap();
    let non_dir = scanner.scan_with_health(&cfg);
    assert_eq!(non_dir.health, ScanHealth::IoError);
    assert!(!non_dir.is_complete());
}
