use flock_adapter_antigravity::{
    AntigravityHookPayload, AntigravityLayout, AntigravityRuntimeAdapter, parse_transcript_file,
    read_registered_workspaces, resolve_project_id_for_cwd,
    sessiongraph::read_raw_event_from_source,
};
use flock_core::{
    AdapterDispatchRequest, ChatMessage, DispatchPreference, HarnessRuntimeAdapter, RunState,
    SessionStrategy, default_peers, now_unix_secs,
};
use std::fs::{self, File, FileTimes};
use std::io::{Seek, SeekFrom, Write};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const SID: &str = "hook-session";

fn adapter(dir: &TempDir) -> AntigravityRuntimeAdapter {
    AntigravityRuntimeAdapter::with_layout(AntigravityLayout::from_gemini_home(dir.path()))
        .without_system_agy_probe()
}

fn payload() -> AntigravityHookPayload {
    AntigravityHookPayload {
        conversation_id: Some(SID.into()),
        fully_idle: Some(true),
        ..Default::default()
    }
}

fn request() -> AdapterDispatchRequest {
    let mut peer = default_peers()
        .into_iter()
        .find(|p| p.id == "antigravity")
        .unwrap();
    peer.permissions.dispatch_preference = DispatchPreference::AppOnly;
    AdapterDispatchRequest {
        peer,
        room_id: "room".into(),
        session_key: SID.into(),
        strategy: SessionStrategy::Existing {
            session_id: SID.into(),
            fallback_to_new: false,
        },
        messages: vec![ChatMessage {
            id: "incoming".into(),
            room_id: "room".into(),
            from_peer: "human".into(),
            from_session: None,
            content: "check delivery".into(),
            reply_to: None,
            hop_count: 0,
            attachments: vec![],
            created_at: 1,
            token_usage: None,
        }],
        caller_workspace: None,
        is_new_session: false,
        timeout_secs: None,
        model: None,
    }
}

#[tokio::test]
async fn app_hook_racing_stop_only_acknowledges_messages_in_the_response() {
    let dir = TempDir::new().unwrap();
    let adapter = adapter(&dir);
    let payload = payload();
    let req = request();
    let mut delivered = 0;
    let mut deferred = 0;
    // Poll each side first and vary which lock acquisition makes it yield.
    // The other side must be able to run even if the first spent the budget.
    for trial in 0..320 {
        adapter
            .handle_hook("PreInvocation", &payload, None)
            .await
            .unwrap();
        tokio::task::yield_now().await;
        for _ in 0..trial / 2 {
            tokio::task::consume_budget().await;
        }
        let send = adapter.dispatch(req.clone());
        let stop = adapter.handle_hook("Stop", &payload, None);
        let (sent, stopped) = if trial % 2 == 0 {
            tokio::join!(biased; send, tokio::task::unconstrained(stop))
        } else {
            let (stopped, sent) = tokio::join!(biased; stop, tokio::task::unconstrained(send));
            (sent, stopped)
        };
        let sent = sent.unwrap();
        let stopped = stopped.unwrap();
        if sent.delivered {
            delivered += 1;
            assert_eq!(sent.channel, "app_hook");
            assert_eq!(stopped.decision.as_deref(), Some("continue"));
            assert!(stopped.reason.unwrap().contains("message_id=incoming"));
        } else {
            deferred += 1;
            assert!(stopped.decision.is_none());
            assert!(!adapter.registry().is_active_hook_turn(SID).await);
        }
        assert_eq!(adapter.inbox().pending_count(SID).await, 0);
    }
    assert!(delivered > 0 && deferred > 0, "both lock orders must run");
}

#[tokio::test]
async fn terminal_stop_drains_unread_messages_even_in_a_continuation() {
    let dir = TempDir::new().unwrap();
    let adapter = adapter(&dir);
    let mut hook = payload();
    adapter
        .handle_hook("PreInvocation", &hook, None)
        .await
        .unwrap();
    assert!(adapter.dispatch(request()).await.unwrap().delivered);
    hook.continuation_active = Some(true);
    hook.fully_idle = Some(false);
    let intermediate = adapter.handle_hook("Stop", &hook, None).await.unwrap();
    assert!(intermediate.decision.is_none());
    assert_eq!(adapter.inbox().pending_count(SID).await, 1);

    hook.fully_idle = Some(true);
    let terminal = adapter.handle_hook("Stop", &hook, None).await.unwrap();
    assert_eq!(terminal.decision.as_deref(), Some("continue"));
    assert!(terminal.reason.unwrap().contains("message_id=incoming"));
    assert_eq!(adapter.inbox().pending_count(SID).await, 0);
    let last = adapter.handle_hook("Stop", &hook, None).await.unwrap();
    assert!(last.decision.is_none());
    assert!(!adapter.registry().is_active_hook_turn(SID).await);
    assert!(!adapter.dispatch(request()).await.unwrap().delivered);
    assert_eq!(adapter.inbox().pending_count(SID).await, 0);
}

#[tokio::test]
async fn ls_reconciliation_waits_for_unread_hook_messages() {
    let dir = TempDir::new().unwrap();
    let adapter = adapter(&dir);
    let hook = payload();
    adapter
        .handle_hook("PreInvocation", &hook, None)
        .await
        .unwrap();
    assert!(adapter.dispatch(request()).await.unwrap().delivered);
    let registry = adapter.registry();
    assert!(
        registry
            .reconcile_with_ls(SID, RunState::Idle, now_unix_secs())
            .await
            .is_none()
    );
    assert!(registry.is_active_hook_turn(SID).await);
    let stop = adapter.handle_hook("Stop", &hook, None).await.unwrap();
    assert!(stop.reason.unwrap().contains("message_id=incoming"));
    let updated = registry
        .reconcile_with_ls(SID, RunState::Idle, now_unix_secs())
        .await
        .unwrap();
    assert_eq!(updated.run_state, RunState::Idle);
    assert!(!adapter.dispatch(request()).await.unwrap().delivered);
    assert_eq!(adapter.inbox().pending_count(SID).await, 0);
}

#[test]
fn empty_truncation_markers_leave_the_full_transcript_unread() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("transcript.jsonl");
    fs::write(&path, concat!(
        r#"{"type":"USER_INPUT","content":"compact","truncated_fields":[]}"#, "\n",
        r#"{"type":"USER_INPUT","content":"truncated_fields","nested":{"truncated_fields":true}}"#, "\n",
        r#"{"truncated_fields":["content"]"#, "\n",
    )).unwrap();
    let full = File::create(dir.path().join("transcript_full.jsonl")).unwrap();
    full.set_len(8 * 1024 * 1024).unwrap();
    // Check actual I/O as well as content. Merely preferring the compact
    // record would still allow eagerly loading the entire sibling.
    full.set_times(
        FileTimes::new().set_accessed(SystemTime::UNIX_EPOCH + Duration::from_secs(86400)),
    )
    .unwrap();
    let before = full.metadata().unwrap().accessed().unwrap();
    let parsed = parse_transcript_file(&path).unwrap();
    assert_eq!(parsed.first_user_text.as_deref(), Some("compact"));
    assert_eq!(parsed.events.len(), 2);
    let raw = read_raw_event_from_source(&path, 1).unwrap().unwrap();
    assert_eq!(raw["record"]["content"], "compact");
    assert_eq!(full.metadata().unwrap().accessed().unwrap(), before);
}

#[test]
fn oversized_lines_are_discarded_without_shifting_fallback_or_step_matches() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let mut compact = File::create(&path).unwrap();
    let mut full = File::create(dir.path().join("transcript_full.jsonl")).unwrap();
    let padding = vec![b' '; 4 * 1024 * 1024 + 1];
    for file in [&mut compact, &mut full] {
        file.write_all(&padding).unwrap();
        file.write_all(b"{\"type\":\"USER_INPUT\",\"content\":\"oversized\"}\n")
            .unwrap();
    }
    compact.write_all(concat!(
        r#"{"type":"USER_INPUT","content":"short","truncated_fields":true}"#, "\r\n",
        r#"{"step_index":42,"type":"USER_INPUT","content":"short","truncated_fields":["content"]}"#, "\n",
    ).as_bytes()).unwrap();
    full.write_all(
        concat!(
            r#"{"type":"USER_INPUT","content":"physical line"}"#,
            "\n",
            r#"{"type":"USER_INPUT","content":"wrong step"}"#,
            "\n",
            r#"{"type":"USER_INPUT","step_index":42,"content":"step match"}"#,
            "\n",
        )
        .as_bytes(),
    )
    .unwrap();
    let parsed = parse_transcript_file(&path).unwrap();
    assert_eq!(parsed.events.len(), 2);
    assert!(read_raw_event_from_source(&path, 1).unwrap().is_none());
    for (idx, (seq, content)) in [(2, "physical line"), (42, "step match")]
        .into_iter()
        .enumerate()
    {
        assert_eq!(parsed.events[idx].step_index, seq);
        assert_eq!(parsed.turns[idx].user_text.as_deref(), Some(content));
        let raw = read_raw_event_from_source(&path, seq).unwrap().unwrap();
        assert_eq!(raw["record"]["content"], content);
    }
}

#[test]
fn large_full_transcript_only_hydrates_matches_in_the_byte_budget() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("transcript.jsonl");
    fs::write(
        &path,
        concat!(
            r#"{"step_index":10,"type":"USER_INPUT","content":"first","truncated_fields":true}"#,
            "\n",
            r#"{"step_index":20,"type":"USER_INPUT","content":"second","truncated_fields":true}"#,
            "\n",
        ),
    )
    .unwrap();
    let mut full = File::create(dir.path().join("transcript_full.jsonl")).unwrap();
    writeln!(
        full,
        r#"{{"step_index":10,"type":"USER_INPUT","content":"hydrated"}}"#
    )
    .unwrap();
    full.seek(SeekFrom::Start(flock_sessiongraph::DEFAULT_MAX_FILE_BYTES))
        .unwrap();
    writeln!(
        full,
        "\n{}",
        r#"{"step_index":20,"type":"USER_INPUT","content":"too far"}"#
    )
    .unwrap();

    let parsed = parse_transcript_file(&path).unwrap();
    assert_eq!(parsed.turns[0].user_text.as_deref(), Some("hydrated"));
    assert_eq!(parsed.turns[1].user_text.as_deref(), Some("second"));
    let raw = read_raw_event_from_source(&path, 20).unwrap().unwrap();
    assert_eq!(raw["record"]["content"], "second");
}

#[test]
fn oversized_project_json_is_ignored_by_both_lookups() {
    let dir = TempDir::new().unwrap();
    let mut file = File::create(dir.path().join("large.json")).unwrap();
    file.write_all(br#"{"id":"large","cwd":"/work/sub"}"#)
        .unwrap();
    file.write_all(&vec![b' '; 2 * 1024 * 1024]).unwrap();
    fs::write(
        dir.path().join("small.json"),
        br#"{"id":"small","cwd":"/work"}"#,
    )
    .unwrap();
    let workspaces = read_registered_workspaces(dir.path());
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].project_id, "small");
    assert_eq!(
        resolve_project_id_for_cwd(dir.path(), "/work/sub").as_deref(),
        Some("small")
    );
}

#[test]
fn dense_tool_calls_cannot_bypass_the_transcript_record_limit() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("transcript.jsonl");
    // A single 300 KiB line would create over 100,000 calls and work steps.
    let dense = format!(
        "{{\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{}{{}}]}}\n",
        "{},".repeat(100_000)
    );
    fs::write(&path, &dense).unwrap();
    assert!(parse_transcript_file(&path).is_err());

    // An oversized expansion in the optional sibling keeps the compact event.
    fs::write(
        &path,
        b"{\"type\":\"USER_INPUT\",\"content\":\"compact\",\"truncated_fields\":true}\n",
    )
    .unwrap();
    fs::write(dir.path().join("transcript_full.jsonl"), dense).unwrap();
    let parsed = parse_transcript_file(&path).unwrap();
    assert_eq!(parsed.first_user_text.as_deref(), Some("compact"));
}

#[test]
fn oversized_compact_transcript_is_not_indexed_as_a_complete_session() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("transcript.jsonl");
    let mut file = File::create(&path).unwrap();
    file.write_all(b"{\"type\":\"USER_INPUT\",\"content\":\"first\"}\n")
        .unwrap();
    file.set_len(flock_sessiongraph::DEFAULT_MAX_FILE_BYTES + 1)
        .unwrap();
    assert!(parse_transcript_file(&path).is_err());
    // A targeted raw lookup may still return a complete record in the prefix.
    let raw = read_raw_event_from_source(&path, 1).unwrap().unwrap();
    assert_eq!(raw["record"]["content"], "first");
}

#[test]
fn title_scan_stops_at_the_budget_and_tries_the_next_document() {
    use flock_adapter_antigravity::AntigravitySessionScanner;
    use flock_sessiongraph::{ParseLimits, SessionGraphConfig, SessionSourceScanner};

    let dir = TempDir::new().unwrap();
    let root = dir.path().join("antigravity/brain");
    let session = root.join(SID);
    let path = AntigravityLayout::transcript_path_in(&root, SID).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, b"{\"type\":\"USER_INPUT\",\"content\":\"first\"}\n").unwrap();
    let mut task = File::create(session.join("task.md")).unwrap();
    // A heading split at the byte limit is not a complete title.
    task.write_all(&vec![b' '; 256 * 1024 - 8]).unwrap();
    task.write_all(b"\n# Partial heading\n# Too late\n")
        .unwrap();
    fs::write(session.join("implementation_plan.md"), "# Plan heading").unwrap();
    let mut config = SessionGraphConfig::isolated(dir.path().join("index.db"));
    config.antigravity_root = Some(root);
    let scanner = AntigravitySessionScanner::new();
    let sessions = scanner.scan(&config);
    let parsed = scanner
        .parse(
            &sessions[0],
            &ParseLimits {
                max_entry_chars: 4000,
                tool_call_chars: 2000,
            },
        )
        .unwrap();
    assert_eq!(parsed.title.as_deref(), Some("Plan heading"));
}
