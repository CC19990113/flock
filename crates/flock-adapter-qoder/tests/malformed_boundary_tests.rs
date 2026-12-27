use flock_adapter_qoder::{
    QoderLayout, QoderSessionScanner,
    session_log::{
        decode_workspace_slug, extract_work_record_from_qoder_log, normalize_workspace_path,
        parse_qoder_log_file, workspace_path_key,
    },
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner, WorkRecordRequest};
use std::fs;

const USER: &str = r#"{"type":"user","content":"中文🙂"}"#;

#[test]
fn exact_mib_overflow_and_valid_suffix_use_physical_line_numbers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample-entry.jsonl");
    let mut data = format!("\u{feff}{USER}\r\n").into_bytes();
    let limit = 1024 * 1024;
    for n in [limit, limit + 1, limit + 2, 3 * limit] {
        data.extend(std::iter::repeat_n(b' ', n - USER.len()));
        data.extend_from_slice(USER.as_bytes());
        data.push(b'\n');
    }
    data.extend_from_slice(b"\x80\n\xf0\x9f\x99\n{\"type\":\r\n");
    data.extend_from_slice(USER.as_bytes());
    fs::write(&path, data).unwrap();
    let parsed = parse_qoder_log_file(&path).unwrap();
    assert_eq!(
        parsed.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [1, 2, 9]
    );
    assert_eq!(parsed.first_user_text.as_deref(), Some("中文🙂"));
    let mut bytes = vec![0xff, b'\n'];
    bytes.extend_from_slice(format!("\u{feff}{USER}\n{USER}\n{{").as_bytes());
    fs::write(&path, bytes).unwrap();
    let log = parse_qoder_log_file(&path).unwrap();
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries[0].seq, 3);
}

#[test]
fn normalized_roots_keep_distinct_path_semantics() {
    for (raw, expected) in [
        (r"\\?\C:\目录/./🙂\", "C:/目录/🙂"),
        (r"\\?\UNC\server\share\dir", "//server/share/dir"),
        ("//server/share/", "//server/share/"),
        ("///a//./b/", "/a/b"),
        ("a/../b", "a/../b"),
        ("C:/", "C:/"),
        ("C:dir", "C:dir"),
    ] {
        assert_eq!(normalize_workspace_path(raw), expected);
    }
    assert_eq!(
        workspace_path_key(r"\\?\UNC\SERVER\share\Dir"),
        workspace_path_key("//server/share/dir")
    );
    assert_ne!(workspace_path_key("/A"), workspace_path_key("/a"));
    for slug in ["../dir", "C:dir", "//host", "."] {
        assert_eq!(decode_workspace_slug(slug), "");
    }
}

#[test]
fn turn_selection_handles_the_full_timestamp_range() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample-entry.jsonl");
    fs::write(&path, r#"{"type":"assistant","timestamp":123,"message":{"content":[{"type":"tool_use","name":"hello"}]}}"#).unwrap();
    for target in [i64::MIN, i64::MAX] {
        let req = WorkRecordRequest {
            target_time_ms: Some(target),
            ..Default::default()
        };
        let record = extract_work_record_from_qoder_log(&path, &req)
            .unwrap()
            .unwrap();
        assert!(record.available);
    }
}

#[test]
fn incomplete_discovery_never_authorizes_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("primary");
    let cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
    let layout = QoderLayout::from_roots(dir.path(), &home);
    let scanner = QoderSessionScanner::with_layout(layout.clone());
    let root = scanner.root_path(&cfg).unwrap();
    let missing = scanner.scan_with_health(&cfg);
    assert_eq!(missing.health, ScanHealth::RootMissing);
    assert!(!missing.is_complete());
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    fs::write(&root, b"sample-entry").unwrap();
    assert_eq!(
        scanner.scan_with_health(&cfg).health,
        ScanHealth::Unverified
    );
    fs::remove_file(&root).unwrap();
    fs::create_dir(&root).unwrap();
    let empty = scanner.scan_with_health(&cfg);
    assert!(empty.items.is_empty());
    assert_eq!(empty.health, ScanHealth::Unverified);

    fs::create_dir(root.join("empty")).unwrap();
    fs::write(root.join("not-a-project"), b"{").unwrap();
    let path = root.join("project/alpha.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, USER).unwrap();
    let partial = scanner.scan_with_health(&cfg);
    assert_eq!(partial.health, ScanHealth::Unverified);
    assert!(!partial.is_complete());
    assert_eq!(partial.items.len(), 1);
    assert_eq!(partial.items[0].file_path, path);
}

#[test]
fn isolated_bom_and_damaged_first_line_do_not_shift_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample-entry.jsonl");
    let parse = |input: &[u8]| {
        fs::write(&path, input).unwrap();
        parse_qoder_log_file(&path).unwrap().entries
    };
    for empty in [b"\xef\xbb\xbf".as_slice(), b"\xef\xbb\xbf\r\n"] {
        assert!(parse(empty).is_empty());
    }
    let record = USER;
    for (prefix, expected) in [(b"".as_slice(), 3), (b"\r\n", 4)] {
        let mut bytes = prefix.to_vec();
        bytes.extend_from_slice(b"\xef\xbb\xbf\xff\r\n");
        bytes.extend_from_slice(format!("\u{feff}{record}\n{record}\n").as_bytes());
        let events = parse(&bytes);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].seq, expected);
    }
}
