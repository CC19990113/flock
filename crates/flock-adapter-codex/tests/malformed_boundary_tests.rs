use flock_adapter_codex::{
    CodexLayout, CodexSessionScanner,
    layout::{is_absolute_workspace, normalize_workspace_key},
    session_log::{parse_codex_log_bytes, parse_codex_log_file},
    sessiongraph::scan_codex_registered_workspaces,
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner};
use std::fs;

const USER: &str = r#"{"type":"event_msg","payload":{"type":"user_message","message":"你好🙂"}}"#;

fn encode(bytes: &[u8]) -> Vec<u8> {
    zstd::stream::encode_all(bytes, 1).unwrap()
}

#[test]
fn physical_sequences_survive_zstd_frames_splitting_a_scalar() {
    let mut data = format!("\u{feff}{USER}\r\n").into_bytes();
    let limit = 1024 * 1024;
    for n in [limit, limit + 1, limit + 2] {
        data.extend(std::iter::repeat_n(b' ', n - USER.len()));
        data.extend_from_slice(USER.as_bytes());
        data.push(b'\n');
    }
    data.extend_from_slice(b"\x80\n\xf0\x9f\n{\"type\":\n");
    data.extend_from_slice(USER.as_bytes());
    let cut = data.iter().position(|&c| c == 0xf0).unwrap() + 1;
    let compressed = [encode(&data[..cut]), encode(&data[cut..])].concat();
    for (input, plain) in [(&data, true), (&compressed, false)] {
        let log = parse_codex_log_bytes(input, plain).unwrap();
        assert_eq!(log.first_user_text.as_deref(), Some("你好🙂"));
        assert_eq!(
            log.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            [1, 2, 3, 4, 8]
        );
    }
    let mut corrupt = vec![0xff, b'\n'];
    corrupt.extend_from_slice(format!("\u{feff}{USER}\n{USER}\n{{").as_bytes());
    let log = parse_codex_log_bytes(&encode(&corrupt), false).unwrap();
    assert_eq!(log.entries.len(), 1);
    assert_eq!(log.entries[0].seq, 3);
}

#[test]
fn compressed_rollouts_validate_the_entire_stream() {
    let frame = encode(USER.as_bytes());
    let skip = b"\x50\x2a\x4d\x18\x04\0\0\0\x28\xb5\x2f\xfd";
    let joined = [skip.as_slice(), &frame].concat();
    assert_eq!(
        parse_codex_log_bytes(&joined, false).unwrap().entries.len(),
        1
    );
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-alpha.jsonl");
    fs::write(&path, joined).unwrap();
    assert_eq!(parse_codex_log_file(&path).unwrap().entries.len(), 1);
    for cut in [1, 3, 4, 5, frame.len() - 1] {
        assert!(parse_codex_log_bytes(&frame[..cut], false).is_err());
        assert!(parse_codex_log_bytes(&[frame.as_slice(), &frame[..cut]].concat(), false).is_err());
    }
    let huge = b"\x28\xb5\x2f\xfd\xe0\x00\x00\x00\x00\x01\x00\x00\x00\x01\x00\x00";
    for bad in [
        b"garbage".as_slice(),
        b"\x28\xb5\x2f\xfd\xff",
        &skip[..10],
        huge,
    ] {
        assert!(parse_codex_log_bytes(bad, false).is_err());
    }
}

#[test]
fn comparison_keys_distinguish_unc_from_repeated_posix_slashes() {
    for (a, b) in [
        (r"\\?\C:\项目/🙂\", "C:/项目/🙂"),
        (r"\\?\UNC\server\share\dir", "//server/share/dir/"),
        ("///a//./b/", "/a/b"),
        ("////", "/"),
        ("////目录/./a//b/", "/目录/a/b"),
    ] {
        assert!(is_absolute_workspace(a), "{a}");
        assert_eq!(normalize_workspace_key(a), normalize_workspace_key(b));
    }
    assert_ne!(
        normalize_workspace_key("//a/b"),
        normalize_workspace_key("/a/b")
    );
    assert_ne!(
        normalize_workspace_key("C:"),
        normalize_workspace_key("C:/")
    );
    assert_ne!(
        normalize_workspace_key("/a/../b"),
        normalize_workspace_key("/b")
    );
    for invalid in [
        "../dir",
        "C:dir",
        "//host",
        "//../dir",
        "file:///C:/dir",
        r"\dir",
    ] {
        assert!(!is_absolute_workspace(invalid));
    }
}

#[test]
fn incomplete_discovery_never_authorizes_pruning() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("primary");
    let cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
    let layout = CodexLayout::from_roots(dir.path(), &home);
    let scanner = CodexSessionScanner::with_layout(layout.clone());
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
    fs::write(home.join(".codex-global-state.json"), b"{").unwrap();
    assert!(scanner.scan_workspaces(&cfg).is_empty());
    let path = root.join("sessions/rollout-alpha.jsonl");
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
    let writer = rusqlite::Connection::open(live.join(".codex-global-state.sqlite")).unwrap();
    writer.execute_batch(r#"PRAGMA journal_mode=WAL;
        PRAGMA wal_autocheckpoint=0;
        CREATE TABLE settings(scope, key, value);
        INSERT INTO settings VALUES ('global','local-projects','{"alpha":{"rootPaths":["C:/项目"]}}');
        BEGIN IMMEDIATE;
        DELETE FROM settings;
    "#).unwrap();
    let db = dir.path().join(".codex-global-state.sqlite");
    let wal = dir.path().join(".codex-global-state.sqlite-wal");
    let read = |db: &std::path::Path| scan_codex_registered_workspaces(db.parent().unwrap());
    let committed = read(&live.join(".codex-global-state.sqlite"));
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].workspace, "C:/项目");
    fs::copy(live.join(".codex-global-state.sqlite"), &db).unwrap();
    fs::copy(live.join(".codex-global-state.sqlite-wal"), &wal).unwrap();
    let before = (fs::read(&db).unwrap(), fs::read(&wal).unwrap());
    let committed = read(&db);
    assert_eq!(committed.len(), 1);
    assert_eq!(committed[0].workspace, "C:/项目");
    assert_eq!((fs::read(&db).unwrap(), fs::read(&wal).unwrap()), before);
    assert!(!dir.path().join(".codex-global-state.sqlite-shm").exists());
    assert!(
        !dir.path()
            .join(".codex-global-state.sqlite-journal")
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
        assert_eq!(committed[0].workspace, "C:/项目");
    }
    fs::write(&wal, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(unavailable.is_empty());
    assert_eq!(fs::read(&wal).unwrap(), b"damaged");
    assert!(!dir.path().join(".codex-global-state.sqlite-shm").exists());
    fs::write(&db, b"damaged").unwrap();
    let unavailable = read(&db);
    assert!(unavailable.is_empty());
}

#[test]
fn isolated_bom_and_damaged_first_line_do_not_shift_records() {
    let parse = |input: &[u8]| parse_codex_log_bytes(input, true).unwrap().entries;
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

#[test]
fn maximal_skippable_frame_length_never_accepts_a_partial_rollout() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("rollout-alpha.jsonl");
    let frame = encode(USER.as_bytes());
    for magic in [0x50, 0x5f] {
        let mut skip = vec![magic, 0x2a, 0x4d, 0x18];
        skip.extend_from_slice(&u32::MAX.to_le_bytes());
        for bytes in [
            [skip.as_slice(), &frame].concat(),
            [frame.as_slice(), &skip].concat(),
        ] {
            assert!(parse_codex_log_bytes(&bytes, false).is_err());
            fs::write(&path, bytes).unwrap();
            assert!(parse_codex_log_file(&path).is_err());
        }
        skip[4..].fill(0);
        fs::write(&path, [skip.as_slice(), &frame].concat()).unwrap();
        assert_eq!(parse_codex_log_file(&path).unwrap().entries.len(), 1);
    }
}
