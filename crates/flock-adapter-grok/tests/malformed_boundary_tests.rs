use flock_adapter_grok::{
    GrokLayout, GrokSessionScanner,
    session_log::{global_vscdb_has_composer, parse_file_uri, parse_grok_log_file},
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner};
use std::fs;

const USER: &str = r#"{"role":"user","content":"你好🙂"}"#;

#[test]
fn transcript_and_raw_event_share_the_same_limit_and_bom_position() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let scanner =
        GrokSessionScanner::with_layout(GrokLayout::from_roots_full(home, home, home, home));
    let path = home.join("alpha.jsonl");
    let mut bytes = format!("\u{feff}{USER}\r\n").into_bytes();
    let limit = 1024 * 1024;
    for n in [limit, limit + 1, limit + 2] {
        bytes.extend(std::iter::repeat_n(b' ', n - USER.len()));
        bytes.extend_from_slice(USER.as_bytes());
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(b"\xff\n\xf0\x9f\n{\r\n");
    bytes.extend_from_slice(USER.as_bytes());
    fs::write(&path, bytes).unwrap();
    let log = parse_grok_log_file(&path).unwrap();
    assert_eq!(
        log.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [1, 2, 8]
    );
    for seq in 1..=8 {
        let event = scanner.read_raw_event(&path, seq).unwrap();
        if [1, 2, 8].contains(&seq) {
            assert_eq!(event.unwrap()["record"]["content"], "你好🙂");
        } else {
            assert!(event.is_none());
        }
    }
    let mut bytes = vec![0x80, b'\n'];
    bytes.extend_from_slice(format!("\u{feff}{USER}\n{USER}\n{{").as_bytes());
    fs::write(&path, bytes).unwrap();
    let log = parse_grok_log_file(&path).unwrap();
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries[0].seq, 3);
}

#[test]
fn local_remote_and_verbatim_workspace_uris() {
    for (uri, expected) in [
        (r"\\?\C:\项目/🙂", "C:/项目/🙂"),
        (r"\\?\unc\Server\share\dir", "//Server/share/dir"),
        ("file://Server/share/dir", "//Server/share/dir"),
        ("file:///C%3A/hello%20世界", "C:/hello 世界"),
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
    let layout = GrokLayout::from_roots_full(
        dir.path(),
        &home,
        dir.path().join("grok"),
        dir.path().join("user-data"),
    );
    let scanner = GrokSessionScanner::with_layout(layout.clone());
    let root = scanner.root_path(&cfg).unwrap();
    let missing = scanner.scan_with_health(&cfg);
    assert_eq!(missing.health, ScanHealth::RootMissing);
    assert!(!missing.is_complete());
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    fs::write(&root, b"sample-entry").unwrap();
    let blocked = scanner.scan_with_health(&cfg);
    assert_eq!(blocked.health, ScanHealth::IoError);
    assert!(!blocked.is_complete());
    fs::remove_file(&root).unwrap();
    fs::create_dir(&root).unwrap();
    let empty = scanner.scan_with_health(&cfg);
    assert!(empty.items.is_empty());
    assert_eq!(empty.health, ScanHealth::Empty);
    assert!(empty.is_complete());

    let acp = home.join("acp-sessions/alpha");
    fs::create_dir_all(&acp).unwrap();
    fs::write(acp.join("meta.json"), b"{").unwrap();
    fs::create_dir_all(layout.global_storage_dir()).unwrap();
    fs::write(layout.global_state_db_path(), b"damaged").unwrap();
    let path = root.join("project/agent-transcripts/alpha.jsonl");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, USER).unwrap();
    let partial = scanner.scan_with_health(&cfg);
    assert_eq!(partial.health, ScanHealth::Partial);
    assert!(
        partial
            .issues
            .iter()
            .any(|issue| issue.path == layout.global_state_db_path())
    );
    assert!(!partial.is_complete());
    assert_eq!(partial.items.len(), 1);
    assert_eq!(partial.items[0].file_path, path);
}
#[test]
fn wal_snapshot_sees_only_commits_and_leaves_source_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    fs::create_dir(&live).unwrap();
    let writer = rusqlite::Connection::open(live.join("state.vscdb")).unwrap();
    writer
        .execute_batch(
            r#"PRAGMA journal_mode=WAL;
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE cursorDiskKV(key TEXT, value TEXT);
        INSERT INTO cursorDiskKV VALUES ('composerData:alpha','{"name":"hello"}');
        BEGIN IMMEDIATE;
        DELETE FROM cursorDiskKV;
    "#,
        )
        .unwrap();
    let db = dir.path().join("state.vscdb");
    let wal = dir.path().join("state.vscdb-wal");
    let read = |db: &std::path::Path| global_vscdb_has_composer(db, "alpha");
    let committed = read(&live.join("state.vscdb"));
    assert!(committed);
    fs::copy(live.join("state.vscdb"), &db).unwrap();
    fs::copy(live.join("state.vscdb-wal"), &wal).unwrap();
    let before = (fs::read(&db).unwrap(), fs::read(&wal).unwrap());
    let committed = read(&db);
    assert!(committed);
    assert_eq!((fs::read(&db).unwrap(), fs::read(&wal).unwrap()), before);
    assert!(!dir.path().join("state.vscdb-shm").exists());
    assert!(!dir.path().join("state.vscdb-journal").exists());

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let lock = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&db)
            .unwrap();
        let unavailable = read(&db);
        assert!(!unavailable);
        drop(lock);
        let committed = read(&db);
        assert!(committed);
    }
    fs::write(&wal, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(!unavailable);
    assert_eq!(fs::read(&wal).unwrap(), b"damaged");
    assert!(!dir.path().join("state.vscdb-shm").exists());
    fs::write(&db, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(!unavailable);
}

#[test]
fn isolated_bom_and_damaged_first_line_do_not_shift_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample-entry.jsonl");
    let parse = |input: &[u8]| {
        fs::write(&path, input).unwrap();
        parse_grok_log_file(&path).unwrap().entries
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
