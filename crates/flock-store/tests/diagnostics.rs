use flock_store::{CommandLogStore, Diagnostic, LogLevel, LogSource, TimelineQuery};

#[test]
fn mirrored_daemon_outputs_merge_but_distinct_occurrences_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("logs.db");
    let store = CommandLogStore::open_at(path.clone()).unwrap();
    let event = Diagnostic::new(LogSource::Daemon, LogLevel::Error, "hub", "bind failed");
    let mut repeated = Diagnostic::new(LogSource::Daemon, LogLevel::Error, "hub", "bind failed");
    repeated.timestamp_ms = event.timestamp_ms;
    store
        .append_diagnostics(&[event.clone(), repeated])
        .unwrap();
    let reopened = CommandLogStore::open_at(path).unwrap();
    reopened.append_diagnostics(&[event]).unwrap();
    let page = reopened.timeline(&TimelineQuery::default()).unwrap();
    assert_eq!(page.entries.len(), 2);
    assert_ne!(page.entries[0].id, page.entries[1].id);
    assert!(page.entries.iter().all(|e| e.message == "bind failed"));
}

fn command(id: &str, timestamp_ms: i64) -> flock_core::CommandLogEntry {
    flock_core::CommandLogEntry {
        seq: 0,
        id: id.into(),
        timestamp_ms,
        command: "send".into(),
        argv: vec![],
        command_line: "send private paragraph".into(),
        cwd: None,
        source: "cli".into(),
        pid: 120,
        exit_code: 1,
        ok: false,
        duration_ms: 1,
        output: "private paragraph".into(),
        error: None,
    }
}

#[test]
fn command_summary_backfills_and_tracks_old_writers_without_copying_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let store = CommandLogStore::open_at(dir.path().join("logs.db")).unwrap();
    let now = flock_core::now_unix_ms();
    store.append(&command("first", now), 500).unwrap();
    let page = store.timeline(&TimelineQuery::default()).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].source, "command");
    assert_eq!(page.entries[0].level, "ERROR");
    assert!(
        !serde_json::to_string(&page)
            .unwrap()
            .contains("private paragraph")
    );
    store.append(&command("second", now), 500).unwrap();
    assert_eq!(
        store
            .timeline(&TimelineQuery::default())
            .unwrap()
            .entries
            .len(),
        2
    );
    store.clear().unwrap();
    assert!(
        store
            .timeline(&TimelineQuery::default())
            .unwrap()
            .entries
            .is_empty()
    );
}

#[test]
fn time_pages_and_sequence_replay_cover_ties_late_events_and_scoped_clear() {
    let dir = tempfile::tempdir().unwrap();
    let store = CommandLogStore::open_at(dir.path().join("logs.db")).unwrap();
    let now = flock_core::now_unix_ms();
    store.append(&command("keep", now), 500).unwrap();
    let event = |time| {
        let mut e = Diagnostic::new(LogSource::Process, LogLevel::Warn, "module", "100% offline");
        e.pid = 414;
        e.timestamp_ms = time;
        e
    };
    store
        .append_diagnostics(&[event(now), event(now), event(now - 10)])
        .unwrap();
    let mut filter = TimelineQuery {
        source: Some("process".into()),
        level: Some("WARN".into()),
        pid: Some(414),
        from_ms: Some(now),
        to_ms: Some(now + 1),
        query: Some("100% OFF".into()),
        limit: Some(1),
        ..Default::default()
    };
    let page = store.timeline(&filter).unwrap();
    assert!(page.has_more);
    let first = &page.entries[0];
    filter.before_ms = Some(first.timestamp_ms);
    filter.before_seq = Some(first.seq);
    let older = store.timeline(&filter).unwrap();
    assert!(!older.has_more);
    assert_ne!(first.id, older.entries[0].id);
    store
        .append_diagnostics(&[event(now - 100), event(now + 1)])
        .unwrap();
    let mut live = TimelineQuery {
        after_seq: Some(page.cursor),
        limit: Some(1),
        ..Default::default()
    };
    let next = store.timeline(&live).unwrap();
    assert!(next.has_more);
    assert_eq!(next.entries[0].timestamp_ms, now - 100);
    live.after_seq = Some(next.cursor);
    let last = store.timeline(&live).unwrap();
    assert!(!last.has_more);
    assert_eq!(last.entries[0].timestamp_ms, now + 1);
    store.clear_diagnostics().unwrap();
    let cleared = store.timeline(&TimelineQuery::default()).unwrap();
    assert!(cleared.generation > page.generation);
    assert_eq!(cleared.entries.len(), 1);
    assert_eq!(store.max_seq().unwrap(), 1);
    store.clear().unwrap();
    assert!(store.timeline(&live).unwrap().generation > cleared.generation);
}

#[test]
fn storage_bounds_every_field_masks_sensitive_lines_and_prunes_old_diagnostics() {
    let dir = tempfile::tempdir().unwrap();
    let store = CommandLogStore::open_at(dir.path().join("logs.db")).unwrap();
    let mut event = Diagnostic::new(
        LogSource::Native,
        LogLevel::Error,
        "updater",
        "startup failed",
    );
    event.component = "请求".repeat(500);
    event.message = "startup failed\nrequest_body=private paragraph\nnext frame".to_owned();
    event.error = Some(format!("failed\n  at worker\n{}", "界".repeat(20000)));
    let mut old = event.clone();
    old.id = uuid::Uuid::new_v4();
    old.timestamp_ms -= 4 * 86_400_000;
    store.append_diagnostics(&[old, event]).unwrap();
    let page = store.timeline(&TimelineQuery::default()).unwrap();
    let entry = &page.entries[0];
    assert!(!entry.message.contains("private paragraph"));
    assert!(entry.message.contains("next frame"));
    assert!(entry.component.len() <= 128);
    let stack = entry.error.as_deref().unwrap();
    assert!(stack.starts_with("failed\n  at worker") && stack.len() <= 4096);
    assert_eq!(page.entries.len(), 1);
    assert!(
        !std::fs::read(store.path())
            .unwrap()
            .windows(17)
            .any(|w| w == b"private paragraph")
    );
}

#[test]
fn a_blocked_database_does_not_block_producers_and_drops_are_counted() {
    use std::time::{Duration, Instant};
    let dir = tempfile::tempdir().unwrap();
    let store = CommandLogStore::open_at(dir.path().join("logs.db")).unwrap();
    store.timeline(&TimelineQuery::default()).unwrap();
    let conn = rusqlite::Connection::open(store.path()).unwrap();
    conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    let sink = flock_store::DiagnosticSink::start(store.clone()).unwrap();
    let start = Instant::now();
    for _ in 0..1600 {
        sink.record(Diagnostic::new(
            LogSource::Process,
            LogLevel::Warn,
            "module",
            "busy",
        ));
    }
    assert!(start.elapsed() < Duration::from_millis(250));
    assert!(sink.dropped() > 0);
    conn.execute_batch("ROLLBACK").unwrap();
    assert!(sink.flush(Duration::from_secs(4)));
    let page = store
        .timeline(&TimelineQuery {
            source: Some("native".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(
        page.entries
            .iter()
            .any(|e| e.component == "diagnostics" && e.message.contains("dropped"))
    );
}

#[test]
fn frontend_accepts_only_classified_failures_and_numeric_frames() {
    use flock_store::FrontendReport;
    let report: FrontendReport = serde_json::from_value(serde_json::json!({
        "kind":"render", "category":"TypeError", "frames":[[21,15],[19,8]]
    }))
    .unwrap();
    let event = report.into_diagnostic();
    assert_eq!(event.component, "render");
    assert_eq!(event.message, "TypeError");
    assert!(event.error.unwrap().contains("21:15\n"));
    assert!(
        serde_json::from_value::<FrontendReport>(serde_json::json!({
            "kind":"render", "category":"Error", "body":"private paragraph"
        }))
        .is_err()
    );
}

#[cfg(unix)]
#[test]
fn process_exit_preserves_exit_code_and_abnormal_signal() {
    for (script, code) in [("exit 9", Some(9)), ("kill -TERM $$", None)] {
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .spawn()
            .unwrap();
        let event = Diagnostic::exited("test-child", child.id(), child.wait().unwrap());
        assert_eq!(event.exit_code, code);
        assert!(matches!(event.level, LogLevel::Error));
        assert_eq!(event.pid, child.id());
        if code.is_none() {
            assert!(event.message.contains("signal"));
        }
    }
}

#[cfg(unix)]
#[test]
fn read_only_storage_reports_loss_and_recovers() {
    use std::{fs, os::unix::fs::PermissionsExt, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    let store = CommandLogStore::open_at_lazy(dir.path().join("logs/logs.db"));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
    let sink = flock_store::DiagnosticSink::start(store.clone()).unwrap();
    sink.record(Diagnostic::new(
        LogSource::Native,
        LogLevel::Info,
        "desktop",
        "starting",
    ));
    let result = sink.flush(Duration::from_secs(3));
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(!result);
    assert_eq!(sink.dropped(), 1);
    assert!(sink.flush(Duration::from_secs(3)));
    assert!(
        store.timeline(&TimelineQuery::default()).unwrap().entries[0]
            .message
            .contains("1 events dropped")
    );
}

#[test]
fn concurrent_processes_share_the_log_without_affecting_command_retention() {
    if let Some(path) = std::env::var_os("FLOCK_DIAGNOSTICS_TEST_DB") {
        let store = CommandLogStore::open_at(path.into()).unwrap();
        let events = (0..80)
            .map(|_| Diagnostic::new(LogSource::Daemon, LogLevel::Info, "hub", "ready"))
            .collect::<Vec<_>>();
        store.append_diagnostics(&events).unwrap();
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("logs.db");
    let store = CommandLogStore::open_at(path.clone()).unwrap();
    store
        .append(&command("keep", flock_core::now_unix_ms()), 500)
        .unwrap();
    let mut children = (0..4)
        .map(|_| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "concurrent_processes_share_the_log_without_affecting_command_retention",
                ])
                .env("FLOCK_DIAGNOSTICS_TEST_DB", &path)
                .spawn()
                .unwrap()
        })
        .collect::<Vec<_>>();
    for child in &mut children {
        assert!(child.wait().unwrap().success());
    }
    let first = store
        .timeline(&TimelineQuery {
            limit: Some(250),
            ..Default::default()
        })
        .unwrap();
    let last = first.entries.last().unwrap();
    let older = store
        .timeline(&TimelineQuery {
            before_ms: Some(last.timestamp_ms),
            before_seq: Some(last.seq),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(first.entries.len() + older.entries.len(), 321);
    let events = (0..flock_store::DIAGNOSTIC_LIMIT)
        .map(|_| Diagnostic::new(LogSource::Process, LogLevel::Info, "module", "ready"))
        .collect::<Vec<_>>();
    store.append_diagnostics(&events).unwrap();
    assert!(
        store
            .timeline(&TimelineQuery {
                source: Some("daemon".into()),
                ..Default::default()
            })
            .unwrap()
            .entries
            .is_empty()
    );
    assert_eq!(store.max_seq().unwrap(), 1);
    assert!(!dir.path().join("flock.db").exists());
}

#[test]
fn clear_fences_diagnostics_still_in_another_process_queue() {
    let dir = tempfile::tempdir().unwrap();
    let store = CommandLogStore::open_at(dir.path().join("logs.db")).unwrap();
    let delayed = Diagnostic::new(LogSource::Process, LogLevel::Warn, "module", "stale");
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.clear_diagnostics().unwrap();
    let new = Diagnostic::new(LogSource::Process, LogLevel::Warn, "module", "fresh");
    store.append_diagnostics(&[delayed, new]).unwrap();
    let page = store.timeline(&TimelineQuery::default()).unwrap();
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].message, "fresh");
}
