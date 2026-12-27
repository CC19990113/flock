use flock_adapter_claude::{
    ClaudeLayout, ClaudeSessionScanner, parse_claude_jsonl, parse_claude_log_file,
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner};
use std::fs;

const USER: &str = r#"{"type":"user","message":{"role":"user","content":"你好🙂"}}"#;

#[test]
fn discarded_records_still_occupy_one_raw_event_slot() {
    const LIMIT: usize = 8 * 1024 * 1024;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample-entry.jsonl");
    let mut data = format!("\u{feff}{USER}\r\n").into_bytes();
    for len in [LIMIT, LIMIT + 1, LIMIT + 2] {
        data.extend(std::iter::repeat_n(b' ', len - USER.len()));
        data.extend_from_slice(USER.as_bytes());
        data.push(b'\n');
    }
    data.extend_from_slice(b"\x80\r\n{\"type\":\n\xf0\x9f\n");
    data.extend_from_slice(USER.as_bytes());
    fs::write(&path, data).unwrap();
    let parsed = parse_claude_log_file(&path).unwrap();
    assert_eq!(
        parsed.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [1, 2, 8]
    );
    assert_eq!(parsed.first_user_text.as_deref(), Some("你好🙂"));
    let scanner = ClaudeSessionScanner::new();
    for seq in [1, 3, 5, 8] {
        let raw = scanner.read_raw_event(&path, seq).unwrap().unwrap();
        if seq == 3 || seq == 5 {
            assert!(raw.is_null());
        } else {
            assert_eq!(raw["seq"], seq);
        }
    }
}

#[test]
fn bom_does_not_move_to_the_first_decodable_line() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample-entry.jsonl");
    let mut data = vec![0xff, b'\n'];
    data.extend_from_slice(format!("\u{feff}{USER}\n{USER}\n{{").as_bytes());
    fs::write(&path, data).unwrap();
    let log = parse_claude_log_file(&path).unwrap();
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries[0].seq, 3);
}

#[test]
fn workspace_decoding_is_lexical_and_rejects_invalid_local_uris() {
    for (input, expected) in [
        (r"\\?\C:\目录/./子\", "C:/目录/子"),
        (r"\\?\UNC\server\share\dir", "//server/share/dir"),
        ("//server/share/dir/", "//server/share/dir"),
        ("///a//./b/", "/a/b"),
        ("file:///C:/a%20b/🙂", "C:/a b/🙂"),
        ("file:///tmp/%中", ""),
        ("file:///a%2fb", ""),
        ("file://server/share", ""),
        ("a/../b", ""),
        ("/a/../b", "/a/../b"),
    ] {
        let line = serde_json::json!({"type":"user","cwd":input,"message":{"content":"hello"}});
        assert_eq!(
            parse_claude_jsonl(&line.to_string()).cwd,
            expected,
            "{input}"
        );
    }
}

#[test]
fn incomplete_discovery_never_authorizes_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("primary");
    let cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
    let layout = ClaudeLayout::from_roots(dir.path(), &home);
    let scanner = ClaudeSessionScanner::with_layout(layout.clone());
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

    let ide = home.join("ide");
    fs::create_dir(&ide).unwrap();
    fs::write(ide.join("123.lock"), b"{").unwrap();
    assert!(scanner.scan_workspaces(&cfg).is_empty());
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
        parse_claude_log_file(&path).unwrap().entries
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
