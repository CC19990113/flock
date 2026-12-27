use flock_adapter_antigravity::{
    AntigravityLayout, AntigravitySessionScanner,
    summaries_db::{decode_file_uri, read_summaries_from_db},
    transcript::{parse_transcript, parse_transcript_bytes},
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner};
use std::fs;

#[test]
fn compact_and_full_transcripts_keep_physical_positions_and_tail_policy() {
    let user = r#"{"type":"USER_INPUT","content":"hello"}"#;
    let mut data = format!("\u{feff}{user}\r\n").into_bytes();
    for n in [1_048_576, 1_048_577, 1_048_578] {
        data.extend(std::iter::repeat_n(b' ', n - user.len()));
        data.extend_from_slice(user.as_bytes());
        data.push(b'\n');
    }
    data.extend_from_slice(b"\xff\n\xf0\x9f\n{\r\n");
    data.extend_from_slice(format!("{user}\n{user}").as_bytes());
    let log = parse_transcript_bytes(&data, None);
    assert_eq!(
        log.events.iter().map(|e| e.step_index).collect::<Vec<_>>(),
        [1, 2, 3, 4, 8]
    );
    assert_eq!(parse_transcript(user, None).events.len(), 1);
    let mut corrupt = vec![0x80, b'\n'];
    corrupt.extend_from_slice(format!("\u{feff}{user}\n{user}\n{{").as_bytes());
    let parsed = parse_transcript_bytes(&corrupt, None);
    assert_eq!(parsed.events.len(), 1);
    assert_eq!(parsed.events[0].step_index, 3);
    let compact =
        br#"{"step_index":7,"type":"USER_INPUT","content":"short","truncated_fields":["content"]}
"#;
    let full = "\u{feff}{\"step_index\":7,\"type\":\"USER_INPUT\",\"content\":\"完整🙂\"}\r\n";
    let hydrated = parse_transcript_bytes(compact, Some(full.as_bytes()));
    assert_eq!(hydrated.first_user_text.as_deref(), Some("完整🙂"));
}

#[test]
fn file_uris_keep_authorities_and_do_not_alias_invalid_utf8() {
    for (uri, expected) in [
        ("file:///C%3A/hello%20世界", "C:/hello 世界"),
        ("file://server/share/dir", "//server/share/dir"),
        ("file://localhost/C:/🙂", "C:/🙂"),
        (r"\\?\UNC\server\share\dir", r"\\?\UNC\server\share\dir"),
    ] {
        assert_eq!(decode_file_uri(uri).as_deref(), Some(expected));
    }
    for invalid in ["relative", "../dir", "file:///C:/%00", "file:///tmp/%f0%9f"] {
        assert!(decode_file_uri(invalid).is_none(), "{invalid}");
    }
}

#[test]
fn optional_roots_and_bad_summaries_never_hide_a_readable_transcript() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
    let layout = AntigravityLayout::from_roots(dir.path(), dir.path());
    let scanner = AntigravitySessionScanner::with_layout(layout.clone());
    let scan = || SessionSourceScanner::scan_with_health(&scanner, &cfg);
    let roots = layout.brain_dirs();
    assert_eq!(scan().health, ScanHealth::RootMissing);
    fs::create_dir_all(roots[0].parent().unwrap()).unwrap();
    fs::write(&roots[0], b"hello").unwrap();
    assert!(!scan().is_complete());
    fs::remove_file(&roots[0]).unwrap();
    fs::create_dir(&roots[0]).unwrap();
    assert_eq!(scan().health, ScanHealth::Partial);
    for root in &roots[1..] {
        fs::create_dir_all(root).unwrap();
    }
    assert_eq!(scan().health, ScanHealth::Empty);
    let db = &layout.summaries_db_paths()[0];
    fs::write(db, b"damaged").unwrap();
    let failed = scan();
    assert!(!failed.is_complete());
    assert_eq!(failed.issues[0].path, *db);
    let log = AntigravityLayout::transcript_path_in(&roots[0], "alpha").unwrap();
    fs::create_dir_all(log.parent().unwrap()).unwrap();
    fs::write(&log, b"{}\n").unwrap();
    let partial = scan();
    assert_eq!(partial.items.len(), 1);
    assert_eq!(partial.health, ScanHealth::Partial);
}

#[test]
fn wal_snapshot_sees_only_commits_and_leaves_source_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    fs::create_dir(&live).unwrap();
    let writer = rusqlite::Connection::open(live.join("conversation_summaries.db")).unwrap();
    writer
        .execute_batch(
            r#"PRAGMA journal_mode=WAL;
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE conversation_summaries(conversation_id TEXT, title TEXT);
        INSERT INTO conversation_summaries VALUES ('alpha','标题🙂');
        BEGIN IMMEDIATE;
        DELETE FROM conversation_summaries;
    "#,
        )
        .unwrap();
    let db = dir.path().join("conversation_summaries.db");
    let wal = dir.path().join("conversation_summaries.db-wal");
    let read = |db: &std::path::Path| read_summaries_from_db(db);
    let committed = read(&live.join("conversation_summaries.db"));
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].title.as_deref(), Some("标题🙂"));
    fs::copy(live.join("conversation_summaries.db"), &db).unwrap();
    fs::copy(live.join("conversation_summaries.db-wal"), &wal).unwrap();
    let before = (fs::read(&db).unwrap(), fs::read(&wal).unwrap());
    let committed = read(&db);
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].title.as_deref(), Some("标题🙂"));
    assert_eq!((fs::read(&db).unwrap(), fs::read(&wal).unwrap()), before);
    assert!(!dir.path().join("conversation_summaries.db-shm").exists());
    assert!(
        !dir.path()
            .join("conversation_summaries.db-journal")
            .exists()
    );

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
        assert_eq!(committed[0].title.as_deref(), Some("标题🙂"));
    }
    fs::write(&wal, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(unavailable.is_empty());
    assert_eq!(fs::read(&wal).unwrap(), b"damaged");
    assert!(!dir.path().join("conversation_summaries.db-shm").exists());
    fs::write(&db, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(unavailable.is_empty());
}

#[test]
fn isolated_bom_and_damaged_first_line_do_not_shift_records() {
    let parse = |input: &[u8]| parse_transcript_bytes(input, None).events;
    for empty in [b"\xef\xbb\xbf".as_slice(), b"\xef\xbb\xbf\r\n"] {
        assert!(parse(empty).is_empty());
    }
    let record = r#"{"type":"USER_INPUT","content":"hello"}"#;
    for (prefix, expected) in [(b"".as_slice(), 3), (b"\r\n", 4)] {
        let mut bytes = prefix.to_vec();
        bytes.extend_from_slice(b"\xef\xbb\xbf\xff\r\n");
        bytes.extend_from_slice(format!("\u{feff}{record}\n{record}\n").as_bytes());
        let events = parse(&bytes);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].step_index, expected);
    }
}

#[test]
fn pre_epoch_turn_does_not_overflow_timestamp_distance() {
    use flock_adapter_antigravity::transcript::extract_work_record_from_transcript;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.jsonl");
    fs::write(
        &path,
        concat!(
            r#"{"type":"USER_INPUT","created_at":"1969-12-31T23:59:59Z","content":"hello"}"#,
            "\n",
            r#"{"type":"PLANNER_RESPONSE","time":1,"thinking":"alpha-note"}"#,
            "\n",
        ),
    )
    .unwrap();
    for target in [i64::MIN, i64::MAX] {
        let req = flock_sessiongraph::WorkRecordRequest {
            target_time_ms: Some(target),
            ..Default::default()
        };
        let result = extract_work_record_from_transcript(&path, &req)
            .unwrap()
            .unwrap();
        assert_eq!(result.steps[0].text.as_deref(), Some("alpha-note"));
    }
}
