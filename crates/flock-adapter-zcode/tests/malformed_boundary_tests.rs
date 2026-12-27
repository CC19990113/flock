use flock_adapter_zcode::{
    ZCodeLayout, ZCodeSessionScanner,
    layout::{normalize_workspace_path, workspace_path_key},
    session_log::{ZCodeDbError, read_zcode_db_snapshot_checked},
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner};
use std::fs;

#[test]
fn comparison_keys_preserve_roots_and_relative_components() {
    for (raw, expected) in [
        (r"\\?\C:\目录/./🙂\", "C:/目录/🙂"),
        (r"\\?\UNC\server\share\dir", "//server/share/dir"),
        ("//server/share", "//server/share/"),
        ("///a//./b/", "/a/b"),
        ("a/../b", "a/../b"),
        ("C:/", "C:/"),
        ("C:dir", "C:dir"),
    ] {
        assert_eq!(normalize_workspace_path(raw), expected);
    }
    assert_eq!(
        workspace_path_key(r"\\?\UNC\SERVER\Share\Dir"),
        workspace_path_key("//server/share/dir/")
    );
    assert_ne!(workspace_path_key("C:/"), workspace_path_key("C:"));
    assert_ne!(workspace_path_key("/A"), workspace_path_key("/a"));
}

#[test]
fn missing_corrupt_and_incomplete_schemas_cannot_report_empty() {
    let dir = tempfile::tempdir().unwrap();
    let layout = ZCodeLayout::from_roots(dir.path(), dir.path());
    let db = layout.cli_db_path();
    let scanner = ZCodeSessionScanner::with_layout(layout);
    let cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
    let scan = || SessionSourceScanner::scan_with_health(&scanner, &cfg);
    assert!(matches!(
        read_zcode_db_snapshot_checked(&db),
        Err(ZCodeDbError::Missing)
    ));
    assert!(!scan().is_complete());
    fs::create_dir_all(&db).unwrap();
    assert!(!scan().is_complete());
    fs::remove_dir(&db).unwrap();
    fs::write(&db, b"damaged").unwrap();
    assert!(matches!(
        read_zcode_db_snapshot_checked(&db),
        Err(ZCodeDbError::Corrupt(_))
    ));
    assert!(!scan().is_complete());
    fs::remove_file(&db).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch("CREATE TABLE session(id);").unwrap();
    assert!(!scan().is_complete());
    conn.execute_batch(
        "CREATE TABLE message(id,session_id,data); CREATE TABLE part(message_id,data);",
    )
    .unwrap();
    assert_eq!(scan().health, ScanHealth::Empty);
}

#[test]
fn malformed_and_oversized_message_rows_are_not_silent() {
    let dir = tempfile::tempdir().unwrap();
    let layout = ZCodeLayout::from_roots(dir.path(), dir.path());
    let db = layout.cli_db_path();
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        r#"CREATE TABLE session(id TEXT,directory TEXT);
        CREATE TABLE message(id TEXT,session_id TEXT,data BLOB);
        CREATE TABLE part(message_id TEXT,data BLOB);
        INSERT INTO session VALUES ('alpha','C:/项目/🙂');
        INSERT INTO message VALUES ('a','alpha',x'F09F'),('b','alpha','{'),
            ('c','alpha','{"role":"user"}');
        INSERT INTO part VALUES ('c','{"type":"text","text":"hello"}');"#,
    )
    .unwrap();
    let header = r#"{"role":"user"}"#;
    for (id, len) in [("d", 262144), ("e", 262145), ("f", 1048578)] {
        let data = format!("{header}{}", " ".repeat(len - header.len()));
        conn.execute("INSERT INTO message VALUES (?1,'alpha',?2)", (id, data))
            .unwrap();
    }
    let scanner = ZCodeSessionScanner::with_layout(layout);
    let cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
    let report = scanner.scan_with_health(&cfg);
    assert_eq!(report.clipped_rows, 2);
    assert_eq!(report.diagnostics.len(), 1);
    assert_eq!(report.sessions.len(), 1);
    assert_eq!(report.sessions[0].workspace_fallback, "C:/项目/🙂");
    let partial = SessionSourceScanner::scan_with_health(&scanner, &cfg);
    assert_eq!(partial.health, ScanHealth::Partial);
    assert!(!partial.is_complete());
}

#[test]
fn wal_snapshot_sees_only_commits_and_leaves_source_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let live = dir.path().join("live");
    fs::create_dir(&live).unwrap();
    let writer = rusqlite::Connection::open(live.join("db.sqlite")).unwrap();
    writer
        .execute_batch(
            r#"PRAGMA journal_mode=WAL;
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE session(id TEXT, directory TEXT);
        INSERT INTO session VALUES ('alpha','C:/项目');
        BEGIN IMMEDIATE;
        DELETE FROM session;
    "#,
        )
        .unwrap();
    let db = dir.path().join("db.sqlite");
    let wal = dir.path().join("db.sqlite-wal");
    let read = |db: &std::path::Path| read_zcode_db_snapshot_checked(db);
    let committed = read(&live.join("db.sqlite"));
    assert_eq!(committed.unwrap().sessions[0].cwd, "C:/项目");
    fs::copy(live.join("db.sqlite"), &db).unwrap();
    fs::copy(live.join("db.sqlite-wal"), &wal).unwrap();
    let before = (fs::read(&db).unwrap(), fs::read(&wal).unwrap());
    let committed = read(&db);
    assert_eq!(committed.unwrap().sessions[0].cwd, "C:/项目");
    assert_eq!((fs::read(&db).unwrap(), fs::read(&wal).unwrap()), before);
    assert!(!dir.path().join("db.sqlite-shm").exists());
    assert!(!dir.path().join("db.sqlite-journal").exists());

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let lock = fs::File::options()
            .read(true)
            .share_mode(0)
            .open(&db)
            .unwrap();
        let unavailable = read(&db);
        assert!(unavailable.is_err());
        drop(lock);
        let committed = read(&db);
        assert_eq!(committed.unwrap().sessions[0].cwd, "C:/项目");
    }
    fs::write(&wal, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(unavailable.is_err());
    assert_eq!(fs::read(&wal).unwrap(), b"damaged");
    assert!(!dir.path().join("db.sqlite-shm").exists());
    fs::write(&db, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(unavailable.is_err());
}
