use flock_adapter_dsh::{
    DshLayout, DshSessionScanner,
    layout::{
        decode_dsh_escapes, decode_dsh_workspace_dir, encode_dsh_session_dir_name,
        validate_session_id,
    },
    session_log::{
        decompress_dsh_zstd_bytes_with_limit, parse_dsh_jsonl_bytes, parse_dsh_log_file_with_limit,
    },
};
use flock_sessiongraph::{ScanHealth, SessionGraphConfig, SessionSourceScanner};
use std::fs;

#[test]
fn frame_walker_rejects_truncation_and_honors_one_output_budget() {
    let decode = |data: &[u8], max| decompress_dsh_zstd_bytes_with_limit(data, data.len(), max);
    let frame = zstd::stream::encode_all(b"hello".as_slice(), 1).unwrap();
    let skip = b"\x5f\x2a\x4d\x18\x04\0\0\0\x28\xb5\x2f\xfd";
    let mixed = [frame.as_slice(), skip, &frame].concat();
    assert_eq!(decode(&mixed, 10).unwrap(), b"hellohello");
    assert!(decode(&mixed, 9).unwrap_err().contains("limit"));
    assert!(decompress_dsh_zstd_bytes_with_limit(&mixed, mixed.len() - 1, 10).is_err());
    let collision = [b"prefix\x28\xb5\x2f\xfd\x08junk".as_slice(), &frame].concat();
    assert_eq!(decode(&collision, 5).unwrap(), b"hello");
    for n in 1..frame.len() {
        assert!(decode(&frame[..n], 16).is_err(), "cut {n}");
        assert!(decode(&[frame.as_slice(), &frame[..n]].concat(), 16).is_err());
    }
    for bad in [
        b"garbage".as_slice(),
        b"",
        &skip[..7],
        &skip[..11],
        b"\x50\x2a\x4d\x18\xff\xff\xff\xff",
    ] {
        assert!(decode(bad, 16).is_err());
    }
    // Single segment, 8-byte declared size of 4 GiB, last empty raw block.
    let huge = b"\x28\xb5\x2f\xfd\xe0\x00\x00\x00\x00\x01\x00\x00\x00\x01\x00\x00";
    assert!(decode(huge, 16).unwrap_err().contains("limit"));
}

#[test]
fn bom_header_and_large_lines_keep_physical_fallback_and_explicit_seq() {
    let event = r#"{"type":"turn/start"}"#;
    let mut bytes = "\u{feff}{\"type\":\"session\",\"cwd\":\"C:/项目🙂\"}\r\n"
        .as_bytes()
        .to_vec();
    for n in [1_048_576, 1_048_577, 1_048_578] {
        bytes.extend(std::iter::repeat_n(b' ', n - event.len()));
        bytes.extend_from_slice(event.as_bytes());
        bytes.push(b'\n');
    }
    bytes.extend_from_slice(b"\xff\n{\n\xf0\x9f\n{\"type\":\"turn/start\",\"seq\":42}\n");
    bytes.extend_from_slice(event.as_bytes());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl.zstd");
    let frame = zstd::stream::encode_all(bytes.as_slice(), 1).unwrap();
    fs::write(&path, &frame).unwrap();
    let parsed = parse_dsh_log_file_with_limit(&path, frame.len(), bytes.len()).unwrap();
    assert_eq!(parsed.header.cwd.as_deref(), Some("C:/项目🙂"));
    assert_eq!(
        parsed.events.iter().map(|e| e.seq).collect::<Vec<_>>(),
        [2, 3, 4, 42, 9]
    );
    assert!(parse_dsh_log_file_with_limit(&path, frame.len(), bytes.len() - 1).is_err());
    let mut corrupt = vec![0xff, b'\n'];
    corrupt.extend_from_slice(format!("\u{feff}{event}\n{event}\n{{").as_bytes());
    let parsed = parse_dsh_jsonl_bytes(&corrupt);
    assert_eq!(parsed.events.len(), 1);
    assert_eq!(parsed.events[0].seq, 3);
}

#[test]
fn escaped_utf16_decoding_does_not_slice_unicode_or_accept_traversal() {
    for name in ["中文🙂", "alpha:note", "~中🙂", "𠀋"] {
        assert_eq!(decode_dsh_escapes(&encode_dsh_session_dir_name(name)), name);
    }
    assert_eq!(decode_dsh_escapes("~D83D~DE42~D83D"), "🙂�");
    assert_eq!(decode_dsh_escapes("~12中🙂"), "~12中🙂");
    assert_eq!(
        decode_dsh_workspace_dir("--C~003A-项目-~D83D~DE42--").as_deref(),
        Some("C:/项目/🙂")
    );
    for id in [".", "..", "../dir", r"..\dir", "a\0b"] {
        assert!(!validate_session_id(id));
    }
}

#[test]
fn root_errors_are_distinct_from_an_empty_directory_and_parse_errors() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = SessionGraphConfig::isolated(dir.path().join("index.db"));
    let layout = DshLayout::from_roots(dir.path(), dir.path());
    let root = layout.sessions_dir();
    let scanner = DshSessionScanner::with_layout(layout);
    let scan = || SessionSourceScanner::scan_with_health(&scanner, &cfg);
    assert_eq!(scan().health, ScanHealth::RootMissing);
    fs::create_dir_all(root.parent().unwrap()).unwrap();
    fs::write(&root, b"hello").unwrap();
    assert!(!scan().is_complete());
    fs::remove_file(&root).unwrap();
    fs::create_dir(&root).unwrap();
    assert_eq!(scan().health, ScanHealth::Empty);
    let session = root.join("project/alpha");
    fs::create_dir_all(&session).unwrap();
    fs::write(session.join("session.v1.jsonl.zstd"), b"damaged").unwrap();
    let result = scan();
    assert_eq!(result.items.len(), 1);
    assert!(
        scanner
            .parse(
                &result.items[0],
                &flock_sessiongraph::ParseLimits {
                    max_entry_chars: 200,
                    tool_call_chars: 100
                }
            )
            .is_err()
    );
}

#[test]
fn isolated_bom_and_damaged_first_line_do_not_shift_records() {
    let parse = |input: &[u8]| parse_dsh_jsonl_bytes(input).events;
    for empty in [b"\xef\xbb\xbf".as_slice(), b"\xef\xbb\xbf\r\n"] {
        assert!(parse(empty).is_empty());
    }
    let record = r#"{"type":"turn/start"}"#;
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
fn exact_plain_file_limit_accepts_eof_and_rejects_one_more_byte() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sample-entry.jsonl");
    let line = br#"{"type":"turn/start"}"#;
    fs::write(&path, line).unwrap();
    assert_eq!(
        parse_dsh_log_file_with_limit(&path, line.len(), line.len())
            .unwrap()
            .events
            .len(),
        1
    );
    assert!(
        parse_dsh_log_file_with_limit(&path, line.len() - 1, line.len())
            .unwrap_err()
            .contains("input exceeds limit")
    );
    assert_eq!(
        parse_dsh_log_file_with_limit(&path, usize::MAX, usize::MAX)
            .unwrap()
            .events
            .len(),
        1
    );
}

#[test]
fn single_segment_two_byte_size_includes_the_256_byte_bias() {
    // Raw 256-byte block. The encoded frame content size is zero.
    let mut frame = b"\x28\xb5\x2f\xfd\x60\x00\x00\x01\x08\x00".to_vec();
    frame.extend_from_slice(&[b'x'; 256]);
    assert_eq!(
        decompress_dsh_zstd_bytes_with_limit(&frame, frame.len(), 256).unwrap(),
        vec![b'x'; 256]
    );
    let err = decompress_dsh_zstd_bytes_with_limit(&frame, frame.len(), 255).unwrap_err();
    assert!(err.contains("declared 256 bytes"), "{err}");
}
