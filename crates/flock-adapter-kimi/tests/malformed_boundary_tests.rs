use flock_adapter_kimi::{
    KimiLayout, KimiSessionScanner, extract_work_record_from_kimi_log, parse_kimi_log_file,
    sessiongraph::scan_kimi_registered_workspaces,
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner, WorkRecordRequest};
use std::fs;

const USER: &str = r#"{"role":"user","content":"任务🙂"}"#;

#[test]
fn wire_and_raw_lookup_agree_on_crlf_limit_and_skipped_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wire.jsonl");
    let mut bytes = format!("\u{feff}{USER}\r\n").into_bytes();
    let limit = 4 * 1024 * 1024;
    for n in [limit, limit + 1, limit + 2] {
        bytes.extend(std::iter::repeat_n(b' ', n - USER.len()));
        bytes.extend_from_slice(USER.as_bytes());
        bytes.extend_from_slice(b"\r\n");
    }
    bytes.extend_from_slice(b"\x80\n{\"role\":\n\xf0\x9f\n");
    bytes.extend_from_slice(USER.as_bytes());
    fs::write(&path, bytes).unwrap();
    let log = parse_kimi_log_file(&path).unwrap();
    assert_eq!(
        log.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [1, 2, 8]
    );
    let scanner = KimiSessionScanner::new();
    assert!(scanner.read_raw_event(&path, 3).unwrap().is_none());
    for seq in [1, 8] {
        assert_eq!(
            scanner.read_raw_event(&path, seq).unwrap().unwrap()["seq"],
            seq
        );
    }
    let mut bytes = vec![0x80, b'\n'];
    bytes.extend_from_slice(format!("\u{feff}{USER}\n{USER}\n{{").as_bytes());
    fs::write(&path, bytes).unwrap();
    let log = parse_kimi_log_file(&path).unwrap();
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries[0].seq, 3);
}

#[test]
fn project_keys_preserve_unc_roots_when_resolving_parents() {
    let dir = tempfile::tempdir().unwrap();
    let paths = [
        r"\\?\UNC\server\share\..\项目",
        "//server/share/项目/",
        r"\\?\C:\目录/./a\..\🙂",
        "C:/目录/🙂/",
        "///a//./b/",
        "/a/b",
        "//a/b",
        "../a/b",
    ];
    let projects: serde_json::Map<_, _> = paths
        .iter()
        .enumerate()
        .map(|(i, p)| (i.to_string(), serde_json::json!({"root":p})))
        .collect();
    fs::write(
        dir.path().join("projects.json"),
        serde_json::json!({"projects":projects}).to_string(),
    )
    .unwrap();
    assert_eq!(scan_kimi_registered_workspaces(dir.path()).len(), 5);
}

#[test]
fn extreme_target_time_does_not_overflow_work_record_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("wire.jsonl");
    fs::write(
        &path,
        concat!(
            r#"{"role":"user","timestamp":"1969-12-31T23:59:59Z","content":"hello"}"#,
            "\n",
            r#"{"role":"assistant","timestamp":123,"content":"hello"}"#
        ),
    )
    .unwrap();
    for target in [i64::MIN, i64::MAX] {
        let req = WorkRecordRequest {
            target_time_ms: Some(target),
            ..Default::default()
        };
        let record = extract_work_record_from_kimi_log(&path, &req)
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
    let layout = KimiLayout::from_roots(dir.path(), &home);
    let scanner = KimiSessionScanner::with_layout(layout.clone());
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

    fs::write(home.join("session_index.jsonl"), b"\xff\n{").unwrap();
    fs::write(home.join("projects.json"), b"[").unwrap();
    assert!(scanner.scan_workspaces(&cfg).is_empty());
    let broken = root.join("alpha/broken");
    fs::create_dir_all(&broken).unwrap();
    fs::write(broken.join("state.json"), b"{").unwrap();
    let path = root.join("alpha/sample-entry/wire.jsonl");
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
        parse_kimi_log_file(&path).unwrap().entries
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
