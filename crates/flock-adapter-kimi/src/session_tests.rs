//! Hermetic coverage for the Kimi readers and scanner.

use crate::session_io::{MAX_JSON_BYTES, MAX_LINE_BYTES};
use crate::session_log::DEFAULT_PARSE_LIMITS;
use crate::sessiongraph::{read_raw_event_from_source, scan_kimi_registered_workspaces};
use crate::{
    KimiLayout, KimiLogEntryKind, KimiSessionScanner, locate_kimi_session_log, parse_kimi_jsonl,
    parse_kimi_log_file, read_kimi_session_index, read_kimi_session_state,
    read_kimi_session_state_with_limits, scan_kimi_sessions_with_layout,
};
use flock_sessiongraph::{DiscoveredPayload, ParseLimits, SessionSourceScanner, WorkStepKind};
use serde_json::json;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn fixture() -> (TempDir, KimiLayout) {
    let dir = TempDir::new().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap_or_else(|_| dir.path().to_path_buf());
    let layout = KimiLayout::from_roots(&root, root.join("kimi"));
    fs::create_dir_all(&layout.kimi_home).unwrap();
    (dir, layout)
}

fn write_sized_json(path: &Path, text: &str, size: usize) {
    let mut bytes = text.as_bytes().to_vec();
    bytes.resize(size, b' ');
    fs::write(path, bytes).unwrap();
}

#[test]
fn json_accepts_four_mib_but_rejects_one_byte_more() {
    let (_dir, layout) = fixture();
    let session = layout.sessions_dir().join("one");
    fs::create_dir_all(&session).unwrap();
    let state = session.join("state.json");
    let projects = layout.kimi_home.join("projects.json");
    for (size, accepted) in [(MAX_JSON_BYTES, true), (MAX_JSON_BYTES + 1, false)] {
        write_sized_json(
            &state,
            r#"{"id":"one","title":"title","lastPrompt":"prompt"}"#,
            size,
        );
        write_sized_json(&projects, r#"{"projects":{"one":{"root":"/work"}}}"#, size);
        assert_eq!(read_kimi_session_state(&session).is_some(), accepted);
        assert_eq!(
            scan_kimi_sessions_with_layout(&layout).len(),
            usize::from(accepted)
        );
        assert_eq!(
            scan_kimi_registered_workspaces(&layout.kimi_home).len(),
            usize::from(accepted)
        );
        for seq in [0, 1] {
            assert_eq!(
                read_raw_event_from_source(&state, seq).unwrap().is_some(),
                accepted
            );
        }
    }
}

#[test]
fn state_only_respects_custom_utf16_limits_and_prior_clipping() {
    let (_dir, layout) = fixture();
    let session = layout.sessions_dir().join("one");
    fs::create_dir_all(&session).unwrap();
    let long = format!("中😀文{}", "a".repeat(DEFAULT_PARSE_LIMITS.max_entry_chars));
    fs::write(
        session.join("state.json"),
        json!({
            "id": "one", "title": "标😀题", "last_prompt": long
        })
        .to_string(),
    )
    .unwrap();
    let state = read_kimi_session_state(&session).unwrap();
    assert_eq!(
        state.last_prompt.unwrap().encode_utf16().count(),
        DEFAULT_PARSE_LIMITS.max_entry_chars
    );
    let limits = ParseLimits {
        max_entry_chars: 2,
        tool_call_chars: 1,
    };
    let state = read_kimi_session_state_with_limits(&session, &limits).unwrap();
    assert_eq!(state.title.as_deref(), Some("标"));
    assert_eq!(state.last_prompt.as_deref(), Some("中"));

    let mut disc = scan_kimi_sessions_with_layout(&layout).pop().unwrap();
    let scanner = KimiSessionScanner::with_layout(layout);
    let default = scanner.parse(&disc, &DEFAULT_PARSE_LIMITS).unwrap();
    assert!(default.entries[0].clipped);
    assert!(!default.entries[1].clipped);
    let wide = ParseLimits {
        max_entry_chars: long.len(),
        ..limits
    };
    let recovered = scanner.parse(&disc, &wide).unwrap();
    assert_eq!(recovered.entries[0].text, long);
    assert!(!recovered.entries[0].clipped);

    let short = scanner.parse(&disc, &limits).unwrap();
    assert_eq!(short.title.as_deref(), Some("标"));
    assert_eq!(short.entries[0].text, "中");
    assert_eq!(short.entries[1].text, "标");
    assert!(short.entries.iter().all(|entry| entry.clipped));
    let three = ParseLimits {
        max_entry_chars: 3,
        ..limits
    };
    let full_pair = scanner.parse(&disc, &three).unwrap();
    assert_eq!(full_pair.entries[0].text, "中😀");
    assert_eq!(full_pair.title.as_deref(), Some("标😀"));
    let zero = ParseLimits {
        max_entry_chars: 0,
        ..limits
    };
    assert!(
        scanner
            .parse(&disc, &zero)
            .unwrap()
            .entries
            .iter()
            .all(|entry| entry.clipped && entry.text.is_empty())
    );

    disc.payload = DiscoveredPayload::File(disc.file_path.clone());
    let from_file = scanner.parse(&disc, &limits).unwrap();
    assert_eq!(from_file.entries[0].text, "中");
    assert!(from_file.entries[0].clipped);
}

#[test]
fn wire_uses_state_title_and_distinct_message_and_tool_limits() {
    let (_dir, layout) = fixture();
    let session = layout.sessions_dir().join("one");
    fs::create_dir_all(&session).unwrap();
    fs::write(session.join("state.json"), r#"{"title":"标😀题"}"#).unwrap();
    fs::write(session.join("wire.jsonl"), [
        r#"{"role":"user","content":"中😀文"}"#,
        r#"{"role":"assistant","content":"好😀","tool_calls":[{"id":"c1","name":"Run","input":"list"}]}"#,
        r#"{"role":"tool","tool_call_id":"c1","content":"done"}"#,
    ].join("\n")).unwrap();
    let disc = scan_kimi_sessions_with_layout(&layout).pop().unwrap();
    let scanner = KimiSessionScanner::with_layout(layout);
    let limits = ParseLimits {
        max_entry_chars: 3,
        tool_call_chars: 2,
    };
    let parsed = scanner.parse(&disc, &limits).unwrap();
    assert_eq!(parsed.title.as_deref(), Some("标😀"));
    let entries: Vec<_> = parsed
        .entries
        .iter()
        .map(|e| (e.kind, e.text.as_str(), e.clipped))
        .collect();
    assert_eq!(
        entries,
        [
            ("user", "中😀", true),
            ("assistant", "好😀", false),
            ("tool", "Ru", true),
            ("tool_result", "[R", true),
            ("title", "标😀", true)
        ]
    );
}

#[test]
fn jsonl_keeps_physical_positions_and_decodes_lines_independently() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("wire.jsonl");
    let mut bytes = br#"{"role":"user","content":"A"#.to_vec();
    bytes.push(0xff);
    bytes.extend_from_slice("中😀\"}\r\n\r\n".as_bytes());
    // The tail looks like a valid line if the reader forgets to drain the overflow.
    bytes.extend(std::iter::repeat_n(b' ', MAX_LINE_BYTES + 2));
    bytes.extend_from_slice(b"{\"role\":\"user\",\"content\":\"discard\"}\r\n");
    bytes.extend_from_slice("{\"role\":\"assistant\",\"content\":\"中文😀\"}".as_bytes());
    fs::write(&file, bytes).unwrap();
    let log = parse_kimi_log_file(&file).unwrap();
    assert_eq!(log.entries.len(), 2);
    assert_eq!(log.entries[0].seq, 1);
    assert_eq!(log.entries[1].seq, 4);
    assert_eq!(log.first_user_text.as_deref(), Some("A�中😀"));
    assert_eq!(log.last_assistant_text.as_deref(), Some("中文😀"));
    assert_eq!(
        read_raw_event_from_source(&file, 1).unwrap().unwrap()["record"]["content"],
        "A�中😀"
    );
    for seq in [2, 3, 5] {
        assert!(read_raw_event_from_source(&file, seq).unwrap().is_none());
    }
    let last = read_raw_event_from_source(&file, 4).unwrap().unwrap();
    assert_eq!(last["seq"], 4);
    assert_eq!(last["record"]["content"], "中文😀");
}

#[test]
fn index_rejects_missing_root_traversal_siblings_and_root_itself() {
    let (_dir, layout) = fixture();
    let outside = layout.kimi_home.join("sessions-other");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("wire.jsonl"), "{}").unwrap();
    let root = layout.sessions_dir();
    let good = root.join("bucket").join("extra").join("good");
    let rows = [
        json!({"sessionId":"sibling","sessionDir":outside}),
        json!({"sessionId":"escape","sessionDir":"sessions/../sessions-other"}),
        json!({"sessionId":"root","sessionDir":"sessions"}),
        json!({"sessionId":"missing","sessionDir":"sessions/missing"}),
        json!({"sessionId":"blank"}),
        json!({"sessionId":"good","sessionDir":"sessions/bucket/extra/good","workDir":"中文😀"}),
        json!({"sessionId":"good","sessionDir":outside,"workDir":"ignored"}),
    ];
    let index = rows
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join("\r\n");
    fs::write(layout.session_index_path(), &index).unwrap();
    assert!(read_kimi_session_index(&layout.kimi_home).is_empty());
    fs::create_dir_all(&good).unwrap();
    fs::write(root.join("wire.jsonl"), "{}").unwrap();
    fs::write(good.join("wire.jsonl"), "{}").unwrap();
    let entries = read_kimi_session_index(&layout.kimi_home);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries["good"].work_dir, "中文😀");
    assert_eq!(entries["good"].session_dir, good);
    assert_eq!(
        locate_kimi_session_log(&layout, "good"),
        Some(good.join("wire.jsonl"))
    );
    for id in ["escape", "sibling", "root", "blank", "missing"] {
        assert!(locate_kimi_session_log(&layout, id).is_none());
    }
    let found = scan_kimi_sessions_with_layout(&layout);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].session_dir, good);
    assert_eq!(found[0].file_path, good.join("wire.jsonl"));
    assert!(!found[0].source_path.starts_with(r"\\?\"));
}

#[cfg(windows)]
#[test]
fn canonical_paths_strip_verbatim_prefixes_even_with_non_unicode_kimi_home() {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    let (_dir, mut layout) = fixture();
    layout.kimi_home.push(OsString::from_wide(&[0xd800]));
    let dir = layout.sessions_dir().join("bucket/extra/one");
    let wire = dir.join("wire.jsonl");
    fs::create_dir_all(&dir).unwrap();
    fs::write(&wire, "{}").unwrap();
    fs::write(
        layout.session_index_path(),
        r#"{"sessionId":"one","sessionDir":"sessions/bucket/extra/one"}"#,
    )
    .unwrap();
    let index = read_kimi_session_index(&layout.kimi_home);
    assert_eq!(index["one"].session_dir, dir);
    assert_eq!(
        locate_kimi_session_log(&layout, "one").as_deref(),
        Some(wire.as_path())
    );
    let discovered = scan_kimi_sessions_with_layout(&layout).pop().unwrap();
    assert_eq!(discovered.session_dir, dir);
    assert_eq!(discovered.file_path, wire);
}

#[test]
fn index_skips_oversized_rows_and_recovers_lossy_utf8() {
    let (_dir, layout) = fixture();
    let good = layout.sessions_dir().join("good");
    fs::create_dir_all(&good).unwrap();
    let mut bytes = vec![b' '; MAX_LINE_BYTES + 2];
    bytes.extend_from_slice(br#"{"sessionId":"discard","sessionDir":"sessions/good"}"#);
    bytes.extend_from_slice(b"\r\n");
    bytes.extend_from_slice(br#"{"sessionId":"valid","sessionDir":"sessions/good","workDir":"a"#);
    bytes.push(0x80);
    bytes.extend_from_slice(b"b\"}\r\n");
    bytes.extend_from_slice(
        json!({"sessionId":"other","sessionDir":good})
            .to_string()
            .as_bytes(),
    );
    fs::write(layout.session_index_path(), bytes).unwrap();
    let index = read_kimi_session_index(&layout.kimi_home);
    assert_eq!(index.len(), 2);
    assert_eq!(index["valid"].work_dir, "a�b");
    assert_eq!(index["other"].session_dir, good);
}

#[cfg(any(unix, windows))]
#[test]
fn index_and_directory_walk_reject_symlink_escape() {
    let (_dir, layout) = fixture();
    let outside = layout.kimi_home.join("outside");
    let safe = layout.sessions_dir().join("safe");
    fs::create_dir_all(&safe).unwrap();
    fs::create_dir_all(outside.join("main")).unwrap();
    fs::write(outside.join("wire.jsonl"), "{}").unwrap();
    fs::write(outside.join("main/wire.jsonl"), "{}").unwrap();
    let link = layout.sessions_dir().join("escape");
    for relative in ["sessions/escape", "sessions/safe/agents"] {
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, layout.kimi_home.join(relative)).unwrap();
        #[cfg(windows)]
        if let Err(err) =
            std::os::windows::fs::symlink_dir(&outside, layout.kimi_home.join(relative))
        {
            assert!(
                err.raw_os_error() == Some(1314)
                    || err.kind() == std::io::ErrorKind::PermissionDenied,
                "{err}"
            );
            // Junctions exercise the same canonical boundary on Windows hosts
            // where creating symbolic links requires a privilege we do not have.
            eprintln!("Windows denied symlink creation, testing a directory junction: {err}");
            let status = std::process::Command::new("cmd.exe")
                .current_dir(&layout.kimi_home)
                .args([
                    "/D",
                    "/C",
                    "mklink",
                    "/J",
                    &relative.replace('/', "\\"),
                    "outside",
                ])
                .status()
                .unwrap();
            assert!(status.success());
        }
    }
    assert!(link.join("wire.jsonl").is_file());
    assert!(safe.join("agents/main/wire.jsonl").is_file());
    fs::write(
        layout.session_index_path(),
        json!({"sessionId":"escape","sessionDir":link}).to_string(),
    )
    .unwrap();
    assert!(read_kimi_session_index(&layout.kimi_home).is_empty());
    assert!(locate_kimi_session_log(&layout, "escape").is_none());
    assert!(locate_kimi_session_log(&layout, "safe").is_none());
    assert!(scan_kimi_sessions_with_layout(&layout).is_empty());
}

#[test]
fn project_dedup_uses_the_same_workspace_keys_as_routing() {
    let (_dir, layout) = fixture();
    fs::write(
        layout.kimi_home.join("projects.json"),
        json!({"projects":{
            "a":{"root":"///a//./b/"},
            "b":{"root":"/a/b"},
            "c":{"root":"//a/b"},
            "d":{"root":r"\\?\UNC\a\b\dir\.."},
            "e":{"root":"C:/"},
            "f":{"root":r"\\?\C:\foo\..\"},
            "g":{"root":"C:"}
        }})
        .to_string(),
    )
    .unwrap();
    let projects = scan_kimi_registered_workspaces(&layout.kimi_home);
    assert_eq!(projects.len(), 4);
    for expected in ["/a/b", "//a/b", "C:/", "C:"] {
        assert!(
            projects
                .iter()
                .any(|p| crate::workspace::workspace_matches(&p.workspace, expected))
        );
    }
}

#[test]
fn streamed_content_before_first_prompt_reserves_a_distinct_turn() {
    let first = r#"{"type":"context.append_loop_event","time":1,"event":{"type":"content.part","part":{"text":"你"}}}"#;
    let next = r#"{"type":"context.append_loop_event","time":2,"event":{"type":"content.part","part":{"text":"好😀"}}}"#;
    let log = parse_kimi_jsonl(&[first, next].join("\n"));
    assert_eq!(log.turn_count, 1);
    assert_eq!((log.entries[0].seq, log.entries[0].end_seq), (1, 2));
    assert_eq!(log.last_assistant_text.as_deref(), Some("你好😀"));
    let log = parse_kimi_jsonl(&[
        first, next,
        r#"{"type":"context.append_loop_event","time":3,"event":{"type":"content.part","part":{"type":"think","think":"check"}}}"#,
        r#"{"type":"turn.prompt","time":4,"input":"second"}"#,
        r#"{"role":"assistant","time":5,"content":"reply"}"#,
    ].join("\n"));
    assert_eq!(log.turn_count, 2);
    assert_eq!(log.turns.len(), 2);
    let first_turn = &log.turns[0];
    assert_eq!(
        first_turn
            .steps
            .iter()
            .map(|step| step.seq)
            .collect::<Vec<_>>(),
        [1, 3]
    );
    assert_eq!(
        (
            first_turn.turn_index,
            first_turn.start_seq,
            first_turn.end_seq
        ),
        (1, 1, 3)
    );
    assert_eq!((first_turn.start_time, first_turn.end_time), (1000, 3000));
    assert_eq!((log.entries[0].seq, log.entries[0].end_seq), (1, 2));
    assert_eq!(
        (
            log.turns[1].turn_index,
            log.turns[1].start_seq,
            log.turns[1].end_seq
        ),
        (2, 4, 5)
    );
    assert_eq!(
        log.entries.iter().map(|e| e.turn).collect::<Vec<_>>(),
        [1, 2, 2]
    );
}

#[test]
fn legacy_stream_and_tool_result_preserve_owner_even_without_timestamps() {
    let log = parse_kimi_jsonl(&[
        r#"{"message":{"type":"ContentPart","payload":{"text":"before"}}}"#,
        r#"{"type":"TurnBegin","payload":{"user_input":"next"}}"#,
        r#"{"message":{"type":"ToolCall","payload":{"id":"c","name":"Read"}}}"#,
        r#"{"type":"TurnBegin","payload":{"user_input":"again"}}"#,
        r#"{"type":"ToolResult","payload":{"call_id":"c","return_value":{"is_error":true,"output":"failed"}}}"#,
    ].join("\n"));
    assert_eq!(log.turn_count, 3);
    assert_eq!(log.turns[1].end_seq, 5);
    assert_eq!(log.turns[2].end_seq, 4);
    assert_eq!(log.entries.last().unwrap().turn, 2);
    let result = &log.turns[1].steps[1];
    assert_eq!(result.is_error, Some(true));
    assert_eq!(result.tool_name.as_deref(), Some("Read"));
}

#[test]
fn late_results_update_only_the_calling_turn_and_unknown_ids_use_the_active_turn() {
    let log = parse_kimi_jsonl(&[
        r#"{"type":"turn.prompt","input":"first","time":1}"#,
        r#"{"type":"context.append_loop_event","time":2,"event":{"type":"tool.call","call":{"call_id":"c","name":"Run"}}}"#,
        r#"{"type":"turn.prompt","input":"second","time":3}"#,
        r#"{"role":"assistant","time":4,"tool_calls":[{"id":"c","name":"duplicate"}]}"#,
        r#"{"role":"tool","time":5,"tool_call_id":"other","content":"ok","exit_code":0}"#,
        r#"{"type":"context.append_loop_event","time":8,"event":{"type":"tool.result","call_id":"c","result":{"output":"late","status":"FAILED"}}}"#,
        r#"{"role":"assistant","time":7,"content":"current"}"#,
        r#"{"role":"tool","time":9,"tool_call_id":"c","content":"more","isError":false}"#,
    ].join("\n"));
    assert_eq!(log.turn_count, 2);
    let one = &log.turns[0];
    let two = &log.turns[1];
    assert_eq!((one.start_seq, one.end_seq, one.end_time), (1, 8, 9000));
    assert_eq!((two.start_seq, two.end_seq, two.end_time), (3, 7, 7000));
    assert_eq!(one.steps.len(), 3);
    assert_eq!(one.steps[1].kind, WorkStepKind::ToolResult);
    assert_eq!(one.steps[1].tool_name.as_deref(), Some("Run"));
    assert_eq!(one.steps[1].tool_output.as_deref(), Some("late"));
    assert_eq!(one.steps[1].is_error, Some(true));
    assert_eq!(one.steps[2].is_error, Some(false));
    assert_eq!(two.steps.len(), 2);
    assert_eq!(two.steps[0].call_id.as_deref(), Some("other"));
    assert_eq!(two.steps[0].is_error, Some(false));
    assert_eq!(two.assistant_texts, ["current"]);
    let late = log.entries.iter().find(|e| e.seq == 6).unwrap();
    assert_eq!((late.turn, late.end_seq), (1, 6));
    assert!(matches!(&late.kind, KimiLogEntryKind::ToolResult {
        tool_name: Some(name), output, is_error: Some(true)
    } if name == "Run" && output == "late"));
    let parsed = crate::to_parsed_session(&log, "one", "", None, 0, &DEFAULT_PARSE_LIMITS);
    let result = parsed.entries.iter().find(|e| e.seq == 6).unwrap();
    assert_eq!(result.turn, Some(1));
    assert_eq!(result.text, "[Run error] late");
}

#[test]
fn call_id_takes_priority_over_event_id_for_late_results() {
    let log = parse_kimi_jsonl(
        &[
            r#"{"type":"turn.prompt","input":"first"}"#,
            r#"{"type":"tool.call","id":"event","call_id":"c","name":"List"}"#,
            r#"{"type":"turn.prompt","input":"second"}"#,
            r#"{"type":"tool.result","call_id":"c","is_error":false,"output":"ok"}"#,
            r#"{"role":"assistant","content":"current"}"#,
        ]
        .join("\n"),
    );
    let order: Vec<_> = log.entries.iter().map(|e| (e.seq, e.turn)).collect();
    assert_eq!(order, [(1, 1), (2, 1), (3, 2), (4, 1), (5, 2)]);
    assert_eq!(log.turns[0].end_seq, 4);
    assert_eq!(log.turns[1].end_seq, 5);
    let step = &log.turns[0].steps[1];
    assert_eq!(step.tool_name.as_deref(), Some("List"));
    assert_eq!(step.is_error, Some(false));
}

#[test]
fn structured_result_text_is_preserved_in_steps_and_entries() {
    let log = parse_kimi_jsonl(
        &[
            r#"{"type":"tool.call","id":"c","name":"List"}"#,
            r#"{"type":"turn.prompt","input":"second"}"#,
            r#"{"role":"tool","tool_call_id":"c","result":{"text":"ok","exit_code":0}}"#,
        ]
        .join("\n"),
    );
    let step = &log.turns[0].steps[1];
    assert_eq!(step.tool_output.as_deref(), Some("ok"));
    assert_eq!(step.is_error, Some(false));
    let last = log.entries.last().unwrap();
    assert_eq!((last.seq, last.turn), (3, 1));
    assert!(matches!(&last.kind, KimiLogEntryKind::ToolResult {
        output, is_error: Some(false), ..
    } if output == "ok"));
}

#[test]
fn tool_errors_require_structured_evidence() {
    for (mut record, expected) in [
        (json!({"is_error":true}), Some(true)),
        (json!({"isError":true}), Some(true)),
        (json!({"return_value":{"is_error":true}}), Some(true)),
        (json!({"status":" ERROR "}), Some(true)),
        (json!({"status":"Failed"}), Some(true)),
        (json!({"error":"not found"}), Some(true)),
        (json!({"error":{"message":"not found"}}), Some(true)),
        (json!({"exit_code":-1}), Some(true)),
        (json!({"exitCode":1}), Some(true)),
        (json!({"returncode":"2"}), Some(true)),
        (json!({"return_value":{"exitCode":5}}), Some(true)),
        (json!({"is_error":false,"exit_code":2}), Some(true)),
        (json!({"is_error":false}), Some(false)),
        (json!({"isError":false}), Some(false)),
        (json!({"exit_code":0}), Some(false)),
        (json!({"returncode":"0"}), Some(false)),
        (json!({"status":"ok","error":null}), None),
        (json!({"error":""}), None),
        (json!({"error":false}), None),
        (json!({"error":[]}), None),
        (json!({"error":{}}), None),
        (
            json!({"content":"error and failed are ordinary words"}),
            None,
        ),
    ] {
        record["role"] = json!("tool");
        let parsed = parse_kimi_jsonl(&record.to_string());
        assert_eq!(parsed.turns[0].steps[0].is_error, expected, "{record}");
        if expected == Some(true) {
            assert!(matches!(
                parsed.entries[0].kind,
                KimiLogEntryKind::ToolResult {
                    is_error: Some(true),
                    ..
                }
            ));
        }
    }
}

#[test]
fn flat_events_keep_outer_call_ids_and_track_stream_end_at_eof() {
    let log = parse_kimi_jsonl(&[
        r#"{"type":"tool.call","call_id":"one","call":{"name":"List"}}"#,
        r#"{"type":"turn.prompt","input":"second"}"#,
        r#"{"type":"tool.result","call_id":"one","result":{"return_value":{"exitCode":1,"output":"oops"}}}"#,
        r#"{"type":"content.part","part":{"text":"答"}}"#,
        r#"{"type":"content.part","part":{"text":"复"}}"#,
    ].join("\n"));
    assert_eq!(log.turn_count, 2);
    assert_eq!(log.turns[0].end_seq, 3);
    assert_eq!(log.turns[1].end_seq, 5);
    assert_eq!(log.turns[0].steps[1].tool_name.as_deref(), Some("List"));
    assert_eq!(log.turns[0].steps[1].is_error, Some(true));
    let last = log.entries.last().unwrap();
    assert_eq!((last.turn, last.seq, last.end_seq), (2, 4, 5));
    assert_eq!(log.last_assistant_text.as_deref(), Some("答复"));
}

#[test]
fn preparsed_payload_clips_tool_and_title_entries_without_losing_prior_flags() {
    let (_dir, layout) = fixture();
    let dir = layout.sessions_dir().join("session");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("state.json"), r#"{"lastPrompt":"一  二😀三"}"#).unwrap();
    let mut disc = scan_kimi_sessions_with_layout(&layout).pop().unwrap();
    let DiscoveredPayload::Preparsed(ref mut session) = disc.payload else {
        panic!("expected state only")
    };
    assert_eq!(session.title.as_deref(), Some("一 二😀三"));
    session.entries.push(flock_sessiongraph::ParsedEntry {
        seq: 2,
        time: 1,
        turn: Some(1),
        kind: "tool",
        text: "A😀B".to_owned(),
        clipped: false,
    });
    session.entries.push(flock_sessiongraph::ParsedEntry {
        seq: 3,
        time: 1,
        turn: Some(1),
        kind: "tool_result",
        text: "B".to_owned(),
        clipped: true,
    });
    let limits = ParseLimits {
        max_entry_chars: 4,
        tool_call_chars: 2,
    };
    let parsed = KimiSessionScanner::with_layout(layout)
        .parse(&disc, &limits)
        .unwrap();
    assert_eq!(parsed.title.as_deref(), Some("一 二"));
    assert_eq!(parsed.entries[2].text, "A");
    assert_eq!(parsed.entries[3].text, "B");
    assert!(parsed.entries.iter().all(|entry| entry.clipped));
}

#[test]
fn local_list_bounds_log_title_and_summary() {
    let (_dir, layout) = fixture();
    let dir = layout.sessions_dir().join("session");
    fs::create_dir_all(&dir).unwrap();
    let text = "文".repeat(DEFAULT_PARSE_LIMITS.max_entry_chars + 1);
    fs::write(
        dir.join("wire.jsonl"),
        json!({"role":"assistant", "title":text,"content":text}).to_string(),
    )
    .unwrap();
    let local = crate::list_local_kimi_sessions(&layout).pop().unwrap();
    assert_eq!(
        local.title.unwrap().chars().count(),
        DEFAULT_PARSE_LIMITS.max_entry_chars
    );
    assert_eq!(
        local.summary.unwrap().chars().count(),
        DEFAULT_PARSE_LIMITS.max_entry_chars
    );
}
