use flock_adapter_codebuddy::{
    CodeBuddyLayout, CodeBuddySessionScanner,
    session_log::{
        BoundedJsonlLines, parse_codebuddy_log_file, parse_file_uri, read_codebuddy_db_snapshot,
    },
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner};
use std::{fs, io::BufReader};

const USER: &str = r#"{"type":"user","message":{"content":"你好🙂"}}"#;

#[test]
fn chunked_reader_counts_corruption_separately_from_overflow() {
    let limit = 1024 * 1024;
    let mut bytes = format!("\u{feff}{USER}\r\n").into_bytes();
    for n in [limit, limit + 1, limit + 2] {
        bytes.extend(std::iter::repeat_n(b' ', n - USER.len()));
        bytes.extend_from_slice(USER.as_bytes());
        bytes.extend_from_slice(b"\r\n");
    }
    bytes.extend_from_slice(b"\x80\n\xf0\x9f\n{\n\n");
    bytes.extend_from_slice(USER.as_bytes());
    let mut reader =
        BoundedJsonlLines::with_limit(BufReader::with_capacity(4093, bytes.as_slice()), limit);
    let mut records = Vec::new();
    while let Some((seq, record)) = reader.next_line().unwrap() {
        if let Some(value) = record {
            assert_eq!(value["message"]["content"], "你好🙂");
            records.push(seq);
        }
    }
    assert_eq!(records, [1, 2, 9]);
    assert_eq!(
        (
            reader.line_number(),
            reader.skipped_lines(),
            reader.corrupt_lines()
        ),
        (9, 6, 3)
    );
    let mut bytes = vec![0xff, b'\n'];
    bytes.extend_from_slice(format!("\u{feff}{USER}\n{USER}\n{{").as_bytes());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample-entry.jsonl");
    fs::write(&path, bytes).unwrap();
    let parsed = parse_codebuddy_log_file(&path).unwrap();
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].seq, 3);
}

#[test]
fn uri_authority_and_windows_drives_remain_distinct() {
    for (uri, expected) in [
        (r"\\?\C:\项目", r"C:\项目"),
        (r"\\?\UNC\server\share\dir", r"\\server\share\dir"),
        ("file://server/share/dir", "//server/share/dir"),
        ("file:///C:/hello%20世界", "C:/hello 世界"),
        ("file://localhost/C:/🙂", "C:/🙂"),
    ] {
        assert_eq!(parse_file_uri(uri).as_deref(), Some(expected));
    }
    assert!(parse_file_uri("../dir").is_none());
}

#[test]
fn incomplete_discovery_never_authorizes_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("primary");
    let cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
    let layout = CodeBuddyLayout::from_roots(dir.path(), &home, dir.path().join("secondary"));
    let scanner = CodeBuddySessionScanner::with_layout(layout.clone());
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

    fs::write(layout.db_path(), b"damaged").unwrap();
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
fn wal_snapshot_sees_only_commits_and_leaves_source_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    fs::create_dir(&live).unwrap();
    let writer = rusqlite::Connection::open(live.join("codebuddy.db")).unwrap();
    writer
        .execute_batch(
            r#"PRAGMA journal_mode=WAL;
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE conversations(id, workspace, title, created_at, last_message_at);
        INSERT INTO conversations VALUES ('alpha','C:/项目','hello',1,2);
        BEGIN IMMEDIATE;
        DELETE FROM conversations;
    "#,
        )
        .unwrap();
    let db = dir.path().join("codebuddy.db");
    let wal = dir.path().join("codebuddy.db-wal");
    let read = |db: &std::path::Path| read_codebuddy_db_snapshot(db).conversations;
    let committed = read(&live.join("codebuddy.db"));
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].cwd, "C:/项目");
    fs::copy(live.join("codebuddy.db"), &db).unwrap();
    fs::copy(live.join("codebuddy.db-wal"), &wal).unwrap();
    let before = (fs::read(&db).unwrap(), fs::read(&wal).unwrap());
    let committed = read(&db);
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].cwd, "C:/项目");
    assert_eq!((fs::read(&db).unwrap(), fs::read(&wal).unwrap()), before);
    assert!(!dir.path().join("codebuddy.db-shm").exists());
    assert!(!dir.path().join("codebuddy.db-journal").exists());

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let lock = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&db)
            .unwrap();
        let unavailable = read(&db);
        assert!(unavailable.is_empty());
        drop(lock);
        let committed = read(&db);
        assert_eq!(committed.len(), 1);
        assert_eq!(committed[0].cwd, "C:/项目");
    }
    fs::write(&wal, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(unavailable.is_empty());
    assert_eq!(fs::read(&wal).unwrap(), b"damaged");
    assert!(!dir.path().join("codebuddy.db-shm").exists());
    fs::write(&db, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(unavailable.is_empty());
}

#[test]
fn isolated_bom_and_damaged_first_line_do_not_shift_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample-entry.jsonl");
    let parse = |input: &[u8]| {
        fs::write(&path, input).unwrap();
        parse_codebuddy_log_file(&path).unwrap().entries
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
