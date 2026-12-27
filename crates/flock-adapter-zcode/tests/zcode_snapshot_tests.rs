use flock_adapter_zcode::{
    ZCodeDbError, ZCodeLayout, ZCodeSessionScanner, load_zcode_session_summaries,
    normalize_epoch_ms, normalize_workspace_path, open_sqlite_read_only,
    read_zcode_db_snapshot_checked, read_zcode_session_data, scan_with_health,
    session_log::read_zcode_raw_event, workspace_path_key, zcode_db_has_session,
};
use flock_sessiongraph::{
    DiscoveredPayload, ParseLimits, SessionGraphConfig, SessionSourceScanner,
};
use rusqlite::{Connection, DatabaseName, config::DbConfig, params};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const SCHEMA: &str = "
    PRAGMA user_version = 27;
    CREATE TABLE session(id TEXT PRIMARY KEY, directory, title, time_created, time_updated);
    CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created, data);
    CREATE TABLE part(message_id TEXT, time_created, data);";

fn sandbox() -> (TempDir, ZCodeLayout, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let layout = ZCodeLayout::from_roots(tmp.path(), tmp.path().join("zcode"));
    let db = layout.cli_db_path();
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    (tmp, layout, db)
}

fn modified_ms(path: &Path) -> i64 {
    fs::metadata(path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn uncheckpointed_wal_is_visible_without_creating_source_shm() {
    let (_tmp, layout, db) = sandbox();
    let wal = db.with_file_name("db.sqlite-wal");
    let shm = db.with_file_name("db.sqlite-shm");
    let writer = Connection::open(&db).unwrap();
    writer
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
        .unwrap();
    writer
        .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
        .unwrap();
    writer.execute_batch(SCHEMA).unwrap();
    writer
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
        .unwrap();
    let checkpoint = fs::read(&db).unwrap();
    writer
        .execute_batch(
            r#"
        BEGIN;
        INSERT INTO session VALUES ('live', '/repo', 'WAL only', 1, 2);
        INSERT INTO message VALUES ('m', 'live', 3, '{"role":"assistant"}');
        INSERT INTO part VALUES ('m', 4, '{"type":"text","text":"committed"}');
        COMMIT;
    "#,
        )
        .unwrap();
    assert!(shm.is_file());
    drop(writer);
    if shm.exists() {
        fs::remove_file(&shm).unwrap();
    }
    assert!(!shm.exists());
    assert_eq!(fs::read(&db).unwrap(), checkpoint);
    let wal_bytes = fs::read(&wal).unwrap();
    assert!(wal_bytes.len() > 32);
    let expected_size = (checkpoint.len() + wal_bytes.len()) as i64;
    // Make the WAL unambiguously newer than the last checkpoint.
    fs::File::options()
        .write(true)
        .open(&db)
        .unwrap()
        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    let wal_ms = modified_ms(&wal);
    assert!(wal_ms > modified_ms(&db));

    let conn: Connection = open_sqlite_read_only(&db).unwrap();
    let copy = PathBuf::from(conn.path().unwrap());
    assert_ne!(copy, db);
    assert!(copy.is_file());
    assert!(conn.is_readonly(DatabaseName::Main).unwrap());
    for (pragma, expected) in [("query_only", 1), ("busy_timeout", 3000)] {
        assert_eq!(
            conn.pragma_query_value(None, pragma, |row| row.get::<_, i64>(0))
                .unwrap(),
            expected
        );
    }
    assert_eq!(
        conn.query_row("SELECT title FROM session", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "WAL only"
    );
    assert!(!shm.exists());
    drop(conn);
    assert!(
        !copy.parent().unwrap().exists(),
        "private copy must be removed on close"
    );

    let snap = read_zcode_db_snapshot_checked(&db).unwrap();
    assert_eq!(snap.sessions[0].id, "live");
    assert_eq!((snap.size_bytes, snap.mtime_ms), (expected_size, wal_ms));
    assert!(zcode_db_has_session(&db, "live"));
    assert_eq!(load_zcode_session_summaries(&db)["live"], "committed");
    assert_eq!(
        read_zcode_raw_event(&db, "live", 1).unwrap().unwrap()["data"]["parts"][0]["text"],
        "committed"
    );
    let report = scan_with_health(&layout);
    assert!(report.is_healthy(), "{:?}", report.diagnostics);
    assert_eq!(report.user_version, Some(27));
    let found = &report.sessions[0];
    assert_eq!((found.size, found.mtime), (expected_size, wal_ms));
    let DiscoveredPayload::Preparsed(ref parsed) = found.payload else {
        panic!()
    };
    assert_eq!(parsed.entries[0].text, "committed");
    assert_eq!(fs::read(&db).unwrap(), checkpoint);
    assert_eq!(fs::read(&wal).unwrap(), wal_bytes);
    assert!(!shm.exists());
}

#[test]
fn workspace_keys_distinguish_unc_drive_and_unix() {
    for (raw, normalized) in [
        ("///a//./b/", "/a/b"),
        (r"\\server\share\dir", "//server/share/dir"),
        (r"\\?\C:\Repo\.\sub\", "C:/Repo/sub"),
        (r"\\.\C:\Repo\\", "C:/Repo"),
        (r"\\?\UNC\Server\Share\", "//Server/Share/"),
        (r"\\.\UNC\Server\Share\Dir", "//Server/Share/Dir"),
        (r"\\?\UNC\server\share\dir", "//server/share/dir"),
        (r"C:\", "C:/"),
        ("C:/", "C:/"),
        ("C:////./", "C:/"),
        ("////", "/"),
        (" /A/./B// ", "/A/B"),
        ("./foo/../bar", "foo/../bar"),
    ] {
        assert_eq!(normalize_workspace_path(raw), normalized);
        assert_eq!(normalize_workspace_path(normalized), normalized);
    }
    assert_eq!(workspace_path_key(r"\\?\C:\Repo\.\sub\"), "c:/repo/sub");
    assert_eq!(
        workspace_path_key(r"\\SERVER\Share\Dir"),
        "//server/share/dir"
    );
    assert_ne!(workspace_path_key("/A/b"), workspace_path_key("/a/b"));
    assert_ne!(workspace_path_key("///A/b"), workspace_path_key("//A/b"));
    assert_ne!(workspace_path_key("C:/Ä"), workspace_path_key("C:/ä"));
}

#[test]
fn missing_optional_columns_and_mixed_times_preserve_order_and_raw_sequences() {
    let (_tmp, layout, db) = sandbox();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute_batch(r#"
        INSERT INTO session VALUES ('mix', '\\?\C:\Repo\.\sub\', 42, '2024-01-01T00:00:00Z', '1704067200.25');
        INSERT INTO session VALUES ('older', NULL, NULL, X'FF', 1704067200.125);
        INSERT INTO message VALUES ('u', 'mix', '2024-01-01T00:00:01.125Z', '{"role":"user"}');
        INSERT INTO message VALUES ('a', 'mix', 1704067202.25, '{"role":"assistant"}');
        INSERT INTO part VALUES ('u', 1704067201125000, CAST('{"type":"text","text":"first"}' AS BLOB));
        INSERT INTO part VALUES ('a', '1704067202.75', '{"type":"text","text":"last"}');
        INSERT INTO part VALUES ('a', '2024-01-01T01:00:02.500+01:00', '{"type":"reasoning","text":"step"}');
        INSERT INTO message VALUES ('b', 'mix', '1704067203000000000', '{"role":"assistant","time":{"created":"2024-01-01T00:00:03.125Z"}}');
        INSERT INTO part VALUES ('b', 'unknown', '{"type":"text","text":"final"}');
    "#).unwrap();
    drop(conn);
    let snap = read_zcode_db_snapshot_checked(&db).unwrap();
    assert_eq!(snap.sessions.len(), 2);
    let first = &snap.sessions[0];
    assert_eq!(first.id, "mix");
    assert_eq!(first.cwd, "C:/Repo/sub");
    assert_eq!(first.title.as_deref(), Some("42"));
    assert_eq!(first.time_created, 1_704_067_200_000);
    assert_eq!(first.time_updated, 1_704_067_200_250);
    assert_eq!(snap.sessions[1].time_created, 0);
    assert_eq!(snap.sessions[1].time_updated, 1_704_067_200_125);
    assert_eq!(normalize_epoch_ms(1_704_067_201_125_000), 1_704_067_201_125);
    assert_eq!(
        normalize_epoch_ms(1_704_067_201_125_000_000),
        1_704_067_201_125
    );
    let parsed = read_zcode_session_data(&db, "mix").unwrap();
    assert_eq!(parsed.first_user_text.as_deref(), Some("first"));
    assert_eq!(parsed.last_at, 1_704_067_203_125);
    for (seq, kind, ts) in [
        (0, "session", 1_704_067_200_250_i64),
        (1, "user_message", 1_704_067_201_125),
        (2, "reasoning", 1_704_067_202_500),
        (3, "assistant_message", 1_704_067_202_250),
        (4, "assistant_message", 1_704_067_203_125),
    ] {
        let event = read_zcode_raw_event(&db, "mix", seq).unwrap().unwrap();
        assert_eq!(event["type"], kind);
        assert_eq!(event["time"], ts);
    }
    let scanner = ZCodeSessionScanner::with_layout(layout);
    let report =
        scanner.scan_with_health(&SessionGraphConfig::isolated(db.with_file_name("index")));
    assert!(report.is_healthy(), "{:?}", report.diagnostics);
    assert_eq!(report.sessions.len(), 2);
    let found = &report.sessions[0];
    assert_eq!(found.workspace_fallback, "C:/Repo/sub");
    // Parsing the payload must not re-open a later revision.
    Connection::open(&db)
        .unwrap()
        .execute("DELETE FROM part", [])
        .unwrap();
    let parsed = scanner
        .parse(
            found,
            &ParseLimits {
                max_entry_chars: 3,
                tool_call_chars: 1,
            },
        )
        .unwrap();
    assert_eq!(parsed.entries[0].text, "fir");
    assert!(parsed.entries[0].clipped);
}

#[test]
fn only_truthy_runtime_metadata_is_hidden_across_readers() {
    let (_tmp, layout, db) = sandbox();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute("INSERT INTO session (id) VALUES ('room')", [])
        .unwrap();
    for (i, flag) in [
        json!(false),
        Value::Null,
        json!(""),
        json!("\""),
        json!(0),
        json!(true),
        json!({}),
        json!({"source":"internal"}),
        json!("active"),
        json!(1),
    ]
    .into_iter()
    .enumerate()
    {
        let data = json!({"role":"assistant", "metadata":{"runtimeMessage":flag}});
        let part = json!({"type":"text", "text":format!("line {i}")});
        let id = format!("m{i}");
        conn.execute(
            "INSERT INTO message VALUES (?1, 'room', ?2, ?3)",
            params![id, i as i64, data.to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES (?1, ?2, ?3)",
            params![id, i as i64, part.to_string()],
        )
        .unwrap();
    }
    conn.execute_batch(
        r#"
        INSERT INTO message VALUES ('hidden', 'room', 10,
            '{"role":"assistant","metadata":{"visibility":"model-only","runtimeMessage":false}}');
        INSERT INTO part VALUES ('hidden', 10, '{"type":"text","text":"hidden"}');
    "#,
    )
    .unwrap();
    drop(conn);
    let report = scan_with_health(&layout);
    assert!(report.is_healthy());
    let DiscoveredPayload::Preparsed(ref parsed) = report.sessions[0].payload else {
        panic!()
    };
    assert_eq!(
        parsed
            .entries
            .iter()
            .map(|e| e.text.as_str())
            .collect::<Vec<_>>(),
        ["line 0", "line 1", "line 2", "line 3", "line 4"]
    );
    assert_eq!(load_zcode_session_summaries(&db)["room"], "line 4");
    assert!(read_zcode_raw_event(&db, "room", 6).unwrap().is_none());
}

#[test]
fn sql_byte_limit_skips_oversized_json_and_marks_partial_messages() {
    let (_tmp, layout, db) = sandbox();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute_batch(
        r#"
        INSERT INTO session (id) VALUES ('bounded');
        INSERT INTO message VALUES ('small', 'bounded', 1, '{"role":"assistant"}');
        INSERT INTO part VALUES ('small', 1, '{"type":"text","text":"kept"}');
        INSERT INTO part VALUES ('large', 3, '{"type":"text","text":"must not appear"}');
    "#,
    )
    .unwrap();
    let padding = "文\u{1f600}".repeat(40_000);
    let large_message = json!({"role":"assistant", "padding":padding}).to_string();
    let large_part = json!({"type":"text", "text":padding}).to_string();
    conn.execute(
        "INSERT INTO message VALUES ('large','bounded',3,?1)",
        [large_message],
    )
    .unwrap();
    conn.execute("INSERT INTO part VALUES ('small',2,?1)", [large_part])
        .unwrap();
    drop(conn);

    let report = scan_with_health(&layout);
    assert_eq!(report.clipped_rows, 2);
    assert!(report.diagnostics.is_empty());
    assert!(!report.is_healthy());
    let DiscoveredPayload::Preparsed(ref parsed) = report.sessions[0].payload else {
        panic!()
    };
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].text, "kept");
    assert!(parsed.entries[0].clipped);
    assert_eq!(load_zcode_session_summaries(&db)["bounded"], "kept");
    assert!(read_zcode_raw_event(&db, "bounded", 2).unwrap().is_none());
    assert_eq!(
        read_zcode_session_data(&db, "bounded")
            .unwrap()
            .clipped_rows,
        2
    );
}

#[test]
fn missing_io_corrupt_schema_and_clean_empty_are_distinct() {
    let (_tmp, layout, db) = sandbox();
    assert_eq!(
        read_zcode_db_snapshot_checked(&db).unwrap_err(),
        ZCodeDbError::Missing
    );
    let report = scan_with_health(&layout);
    assert_eq!(report.diagnostics[0].error, ZCodeDbError::Missing);
    assert!(!report.is_healthy());
    assert!(matches!(
        read_zcode_db_snapshot_checked(db.parent().unwrap()),
        Err(ZCodeDbError::Io(_))
    ));
    fs::write(&db, b"not a sqlite database").unwrap();
    assert!(matches!(
        read_zcode_db_snapshot_checked(&db),
        Err(ZCodeDbError::Corrupt(_))
    ));
    assert!(matches!(
        scan_with_health(&layout).diagnostics[0].error,
        ZCodeDbError::Corrupt(_)
    ));
    fs::remove_file(&db).unwrap();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch("PRAGMA user_version=87; CREATE TABLE session (title TEXT);")
        .unwrap();
    assert!(matches!(
        read_zcode_db_snapshot_checked(&db),
        Err(ZCodeDbError::Schema(_))
    ));
    let report = scan_with_health(&layout);
    assert!(
        matches!(&report.diagnostics[0].error, ZCodeDbError::Schema(e) if e.contains("session.id") && e.contains("87"))
    );
    conn.execute_batch("DROP TABLE session;").unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    let empty = scan_with_health(&layout);
    assert!(empty.is_healthy());
    assert!(empty.sessions.is_empty());
    conn.execute_batch("DROP TABLE part;").unwrap();
    assert!(matches!(
        scan_with_health(&layout).diagnostics[0].error,
        ZCodeDbError::Schema(_)
    ));
}

#[test]
fn per_session_errors_are_reported_and_healthy_neighbors_survive() {
    let (_tmp, layout, db) = sandbox();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute_batch(
        r#"
        INSERT INTO session (id) VALUES ('mixed'), ('valid'), ('fails');
        ALTER TABLE message RENAME TO events;
        CREATE VIEW message AS SELECT id,session_id,time_created,
            CASE WHEN session_id='fails' THEN abs(-9223372036854775808) ELSE data END AS data
            FROM events;
        INSERT INTO events VALUES ('a','mixed',1,'broken');
        INSERT INTO events VALUES ('b','mixed',2,'{"role":"user"}');
        INSERT INTO part VALUES ('b',1,X'FF');
        INSERT INTO part VALUES ('b',2,'{"type":"text","text":"survived"}');
        INSERT INTO events VALUES ('c','valid',3,'{"role":"assistant"}');
        INSERT INTO part VALUES ('c',3,'{"type":"text","text":"healthy"}');
        INSERT INTO events VALUES ('d','fails',4,'{}');
    "#,
    )
    .unwrap();
    drop(conn);
    let report = scan_with_health(&layout);
    assert!(!report.is_healthy());
    assert_eq!(report.sessions.len(), 2, "{:?}", report.diagnostics);
    assert_eq!(report.diagnostics.len(), 2);
    for id in ["mixed", "fails"] {
        assert!(
            report
                .diagnostics
                .iter()
                .any(|d| d.session_id.as_deref() == Some(id)
                    && matches!(d.error, ZCodeDbError::Query(_)))
        );
    }
    let data = read_zcode_session_data(&db, "mixed").unwrap();
    assert_eq!(data.malformed_rows, 2);
    assert_eq!(data.first_user_text.as_deref(), Some("survived"));
    assert!(read_zcode_raw_event(&db, "fails", 1).is_err());
}

#[cfg(windows)]
#[test]
fn exclusive_file_lock_is_reported_and_not_cached_as_empty() {
    use std::os::windows::fs::OpenOptionsExt;
    let (_tmp, layout, db) = sandbox();
    Connection::open(&db)
        .unwrap()
        .execute_batch(SCHEMA)
        .unwrap();
    let lock = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(&db)
        .unwrap();
    assert!(matches!(
        read_zcode_db_snapshot_checked(&db),
        Err(ZCodeDbError::Busy(_))
    ));
    let report = scan_with_health(&layout);
    assert!(matches!(report.diagnostics[0].error, ZCodeDbError::Busy(_)));
    drop(lock);
    assert!(scan_with_health(&layout).is_healthy());
}

#[cfg(windows)]
#[test]
fn standalone_zcode_exe_without_bundle_stays_a_cli() {
    use flock_adapter_zcode::{
        ZCodeCliCommand, ZCodeRuntimeAdapter, is_bundled_electron_executable,
    };
    let (tmp, layout, _) = sandbox();
    let exe = tmp.path().join("ZCode.exe");
    fs::write(&exe, b"").unwrap();
    assert!(!is_bundled_electron_executable(&exe));
    let search = std::env::join_paths([tmp.path()]).unwrap();
    assert!(matches!(layout.find_zcode_cli(Some(&search), &[], false),
        Some(ZCodeCliCommand::Standalone { executable }) if executable.as_os_str().eq_ignore_ascii_case(exe.as_os_str())));
    let adapter = ZCodeRuntimeAdapter::new()
        .with_layout(layout)
        .with_binary_override(Some(exe.clone()), false);
    assert_eq!(
        adapter.resolve_zcode_cli(),
        Some(ZCodeCliCommand::Standalone { executable: exe })
    );
}

#[tokio::test]
async fn runtime_filters_routes_and_refreshes_in_requested_order() {
    use flock_adapter_zcode::ZCodeRuntimeAdapter;
    use flock_core::{
        AdapterRoutingContext, HarnessKind, HarnessRuntimeAdapter, PeerEndpoint, PeerProfile,
        SessionFilter, SessionStrategy,
    };

    let (_tmp, layout, db) = sandbox();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute_batch(
        r#"
        INSERT INTO session VALUES ('win','\\?\C:\Repo\.\sub\',NULL,1,2);
        INSERT INTO session VALUES ('unix','///Repo//./sub/',NULL,1,2);
        INSERT INTO session VALUES ('unc','\\Server\Share\Repo',NULL,1,2);
        INSERT INTO message VALUES ('m','unix',3,'{"role":"assistant"}');
        INSERT INTO part VALUES ('m',4,'{"type":"text","text":"summary"}');
    "#,
    )
    .unwrap();
    drop(conn);
    let adapter = ZCodeRuntimeAdapter::new()
        .with_layout(layout)
        .with_binary_override(None, false);
    let peer = PeerProfile {
        id: "zcode".into(),
        display_name: "ZCode".into(),
        aliases: vec![],
        harness_kind: HarnessKind::ZCode,
        capabilities: vec![],
        description: String::new(),
        endpoint: PeerEndpoint::Local,
        permissions: Default::default(),
    };
    for (path, expected) in [
        ("c:/repo/SUB/", Some("win")),
        ("//server/share/repo", Some("unc")),
        ("/Repo/sub", Some("unix")),
        ("/repo/sub", None),
    ] {
        let matches = adapter
            .list_sessions(
                &peer,
                &SessionFilter {
                    workspace_path: Some(path.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(matches.first().map(|s| s.session_id.as_str()), expected);
        let id = adapter
            .resolve_auto_session(
                &peer,
                &AdapterRoutingContext {
                    caller_workspace: Some(path.into()),
                    room_id: "room".into(),
                    strategy: SessionStrategy::Auto,
                },
            )
            .await
            .unwrap();
        assert_eq!(id.as_deref(), expected);
    }
    let ids = ["unc", "missing", "unix", "win", "unix"].map(str::to_owned);
    let sessions = adapter.refresh_session_states(&peer, &ids).await.unwrap();
    assert_eq!(
        sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect::<Vec<_>>(),
        ["unc", "unix", "win", "unix"]
    );
    assert_eq!(sessions[1].summary.as_deref(), Some("summary"));
    assert_eq!(sessions[2].workspace_path.as_deref(), Some("C:/Repo/sub"));
}

#[test]
fn byte_boundary_and_joined_unicode_parts_preserve_character_limits() {
    let (_tmp, layout, db) = sandbox();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute_batch(
        r#"
        INSERT INTO session (id,time_updated) VALUES ('multi', 4000000000);
        INSERT INTO message VALUES ('m','multi',4000000001,'{"role":"assistant"}');
    "#,
    )
    .unwrap();
    // The index byte budget lands inside a four-byte character after the first one.
    let text = format!("界{}", "\u{1f600}".repeat(20_999));
    let mut part = json!({"type":"text", "text":text}).to_string();
    part.push_str(&" ".repeat(256 * 1024 - part.len()));
    for i in 0..3 {
        conn.execute(
            "INSERT INTO part VALUES ('m',?1,?2)",
            params![4_000_000_002_i64 + i, part],
        )
        .unwrap();
    }
    drop(conn);
    let report = scan_with_health(&layout);
    assert!(report.is_healthy());
    let found = &report.sessions[0];
    assert_eq!(found.mtime, 4_000_000_004_000);
    assert_eq!(found.size, fs::metadata(&db).unwrap().len() as i64);
    let DiscoveredPayload::Preparsed(ref parsed) = found.payload else {
        panic!()
    };
    assert!(parsed.entries[0].clipped);
    assert_eq!(
        parsed.entries[0].text,
        text.chars().take(16_384).collect::<String>()
    );
    let full = read_zcode_session_data(&db, "multi").unwrap();
    assert_eq!(full.last_assistant_text.unwrap().chars().count(), 63_002);
}

#[test]
fn work_record_preserves_hash_in_source_directory() {
    use flock_adapter_zcode::unwrap_zcode_db_path;
    use flock_sessiongraph::WorkRecordRequest;

    let tmp = TempDir::new().unwrap();
    // canonicalize also exercises a verbatim path on Windows.
    let home = tmp.path().canonicalize().unwrap();
    let layout = ZCodeLayout::from_roots(&home, home.join("projects#1").join("z#code"));
    let db = layout.cli_db_path();
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(SCHEMA).unwrap();
    conn.execute_batch(
        r#"
        INSERT INTO session (id) VALUES ('s1');
        INSERT INTO message VALUES ('m','s1',1,'{"role":"assistant"}');
        INSERT INTO part VALUES ('m',2,'{"type":"reasoning","text":"first step"}');
    "#,
    )
    .unwrap();
    drop(conn);

    let scanner = ZCodeSessionScanner::with_layout(layout);
    let config = SessionGraphConfig::isolated(home.join("index"));
    let found = scanner.scan(&config).pop().unwrap();
    let synthetic = Path::new(&found.source_path);
    assert_eq!(unwrap_zcode_db_path(synthetic), db);
    assert_eq!(unwrap_zcode_db_path(&found.file_path), db);
    let event = scanner.read_raw_event(synthetic, 1).unwrap().unwrap();
    assert_eq!(event["data"]["text"], "first step");
    assert!(scanner.read_raw_event(&db, 1).unwrap().is_none());

    let req = WorkRecordRequest {
        source: Some("zcode".into()),
        session_id: "s1".into(),
        target_time_ms: None,
        message_content: None,
        max_steps: None,
    };
    for path in [found.file_path.as_path(), synthetic] {
        let record = scanner.extract_work_record(path, &req).unwrap().unwrap();
        assert!(record.available, "{:?}", record.note);
        assert_eq!(record.steps[0].text.as_deref(), Some("first step"));
    }
}
