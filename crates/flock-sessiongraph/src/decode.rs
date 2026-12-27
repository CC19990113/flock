//! Multi-frame zstd session log decompressor.
//!
//! Session logs are appended one complete zstd frame per write. Walking RFC 8878 frame and block
//! headers handles multi-frame logs cleanly without splitting on incidental magic byte sequences
//! inside compressed blocks; a magic-byte scan serves as fallback when a file does not start at a
//! frame boundary.

/// zstd frame magic, as read little-endian from the first four bytes.
const ZSTD_MAGIC: u32 = 0xfd2f_b528;

const ZSTD_SKIPPABLE_MASK: u32 = 0xffff_fff0;
const ZSTD_SKIPPABLE_MAGIC: u32 = 0x184d_2a50;

/// Total uncompressed bytes across all frames, including any leading BOM.
pub const DEFAULT_MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// Remove one leading UTF-8 signature, preserving any embedded signatures.
pub fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)
}

/// Decompress a session log using the default output budget.
pub fn decompress_session_log(buffer: &[u8]) -> Result<Vec<u8>, String> {
    decompress_session_log_bounded(buffer, DEFAULT_MAX_DECOMPRESSED_BYTES)
}

pub use decompress_session_log_bounded as decompress_session_log_with_limit;

/// Decode whole frames. Only a non-frame prefix permits searching for a starting boundary.
/// Once synchronized, any malformed or incomplete frame invalidates the entire log.
/// The byte budget includes a leading BOM, removed only after decoding succeeds.
pub fn decompress_session_log_bounded(buffer: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let mut at = first_frame(buffer)?;
    let mut out = Vec::with_capacity(buffer.len().saturating_mul(4).min(limit));
    while at < buffer.len() {
        let (end, skippable) = frame_end(buffer, at)?;
        if !skippable {
            decode_frame(&buffer[at..end], &mut out, limit)?;
        }
        at = end;
    }
    let bom_len = out.len() - strip_utf8_bom(&out).len();
    if bom_len > 0 {
        out.drain(..bom_len);
    }
    Ok(out)
}

fn is_frame_magic(bytes: &[u8]) -> bool {
    let Some(header) = bytes.first_chunk::<4>() else {
        return false;
    };
    let magic = u32::from_le_bytes(*header);
    magic == ZSTD_MAGIC || magic & ZSTD_SKIPPABLE_MASK == ZSTD_SKIPPABLE_MAGIC
}

fn first_frame(buffer: &[u8]) -> Result<usize, String> {
    // A recognized header at zero commits us to strict frame walking, including
    // errors. Searching a damaged frame's payload could return an unrelated log.
    if is_frame_magic(buffer) {
        return Ok(0);
    }
    let mut from = 0;
    let mut error = None;
    while let Some(offset) = buffer[from..].windows(4).position(is_frame_magic) {
        let at = from + offset;
        match frame_end(buffer, at) {
            Ok((end, _)) if end == buffer.len() || is_frame_magic(&buffer[end..]) => {
                return Ok(at);
            }
            Ok((end, _)) => {
                // This candidate ends in junk. Skip the entire known payload
                // rather than treating its contents as potential boundaries.
                error = Some(format!("unexpected data after zstd frame at byte {end}"));
                from = end;
            }
            Err(e) => {
                // Never scan inside a truncated skippable frame.
                if !buffer[at..].starts_with(&ZSTD_MAGIC.to_le_bytes()) {
                    return Err(e);
                }
                error = Some(e);
                from = at + 1;
            }
        }
    }
    Err(error.unwrap_or_else(|| "session log is not a zstd stream".to_owned()))
}

fn frame_end(buffer: &[u8], start: usize) -> Result<(usize, bool), String> {
    let bytes = &buffer[start..];
    let magic = bytes
        .get(..4)
        .ok_or_else(|| format!("truncated zstd header at byte {start}"))?;
    let magic = u32::from_le_bytes(magic.try_into().unwrap());
    if magic & ZSTD_SKIPPABLE_MASK == ZSTD_SKIPPABLE_MAGIC {
        let truncated = || format!("truncated zstd skippable frame at byte {start}");
        let payload =
            u32::from_le_bytes(bytes.get(4..8).ok_or_else(truncated)?.try_into().unwrap());
        let len = 8usize
            .checked_add(payload as usize)
            .filter(|&len| len <= bytes.len())
            .ok_or_else(truncated)?;
        return Ok((start + len, true));
    }
    if magic != ZSTD_MAGIC {
        return Err(format!("unexpected zstd magic at byte {start}"));
    }
    // Let zstd walk block headers and the optional checksum without allocating the output.
    let len = zstd::zstd_safe::find_frame_compressed_size(bytes)
        .map_err(|_| format!("truncated or invalid zstd frame at byte {start}"))?;
    Ok((start + len, false))
}

fn decode_frame(frame: &[u8], out: &mut Vec<u8>, limit: usize) -> Result<(), String> {
    use std::io::Read;

    let zstd_error = |error| format!("zstd: {error}");
    let mut decoder = zstd::stream::read::Decoder::with_buffer(frame).map_err(zstd_error)?;
    // Bound the history window independently of the caller's output limit.
    decoder.window_log_max(26).map_err(zstd_error)?;
    let mut chunk = [0u8; 16 * 1024];
    loop {
        let remaining = limit - out.len();
        let read_len = remaining.saturating_add(1).min(chunk.len());
        let n = decoder.read(&mut chunk[..read_len]).map_err(zstd_error)?;
        if n == 0 {
            return Ok(());
        }
        if n > remaining {
            return Err(format!(
                "zstd decompressed output exceeds {limit} byte limit"
            ));
        }
        out.extend_from_slice(&chunk[..n]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(payload: &[u8]) -> Vec<u8> {
        zstd::encode_all(payload, 3).expect("compress")
    }

    #[test]
    fn decodes_one_frame() {
        let raw = frame(b"hello world");
        assert_eq!(decompress_session_log(&raw).unwrap(), b"hello world");
    }

    #[test]
    fn decodes_many_frames_appended() {
        let mut log = Vec::new();
        log.extend_from_slice(&frame(b"first\n"));
        log.extend_from_slice(&frame(b"second\n"));
        log.extend_from_slice(&frame(b"third\n"));
        assert_eq!(
            decompress_session_log(&log).unwrap(),
            b"first\nsecond\nthird\n"
        );
    }

    #[test]
    fn rejects_non_zstd_input() {
        assert!(decompress_session_log(b"not zstd at all").is_err());
    }

    #[test]
    fn enforces_one_output_budget_across_high_ratio_frames() {
        let compressed = frame(&vec![b'a'; 256 * 1024]);
        let log = compressed.repeat(3);
        let exact = 3 * 256 * 1024;
        assert_eq!(
            decompress_session_log_with_limit(&log, exact)
                .unwrap()
                .len(),
            exact
        );
        assert!(
            decompress_session_log_bounded(&log, exact - 1)
                .unwrap_err()
                .contains("limit")
        );
        assert!(decompress_session_log_bounded(&compressed, 0).is_err());
        assert!(
            decompress_session_log_bounded(&frame(b""), 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rejects_truncated_tail_and_skippable_frames() {
        let mut log = frame(b"first");
        log.extend(frame(b"second"));
        log.pop();
        assert!(
            decompress_session_log(&log)
                .unwrap_err()
                .contains("truncated")
        );
        let mut skip = ZSTD_SKIPPABLE_MAGIC.to_le_bytes().to_vec();
        assert!(
            decompress_session_log(&skip)
                .unwrap_err()
                .contains("skippable")
        );
        skip.extend(100u32.to_le_bytes());
        skip.extend(frame(b"inside"));
        let mut multi = b"prefix".to_vec();
        multi.extend(frame(b"first"));
        multi.extend(frame(b"second"));
        for mut prefix in [Vec::new(), frame(b"before"), b"prefix".to_vec(), multi] {
            prefix.extend(&skip);
            assert!(
                decompress_session_log(&prefix)
                    .unwrap_err()
                    .contains("skippable")
            );
        }
    }

    #[test]
    fn respects_frame_boundaries_even_after_garbage_prefix() {
        let payload = frame(b"inside");
        // Single-segment frame with a final raw block containing a complete frame.
        let mut raw = ZSTD_MAGIC.to_le_bytes().to_vec();
        raw.extend([0x20, payload.len() as u8]);
        raw.extend(&((payload.len() as u32) * 8 + 1).to_le_bytes()[..3]);
        raw.extend(&payload);
        let mut skip = ZSTD_SKIPPABLE_MAGIC.to_le_bytes().to_vec();
        skip.extend((payload.len() as u32).to_le_bytes());
        skip.extend(&payload);
        let mut prefix = b"prefix".to_vec();
        prefix.extend(ZSTD_MAGIC.to_le_bytes());
        prefix.extend([0xff; 8]);
        for mut log in [Vec::new(), skip, prefix] {
            log.extend(&raw);
            assert_eq!(decompress_session_log(&log).unwrap(), payload);
            log.push(0);
            assert!(decompress_session_log(&log).is_err());
        }
    }

    #[test]
    fn prefix_candidates_must_end_at_a_frame_boundary() {
        let mut log = b"junk".to_vec();
        log.extend(frame(b"placeholder_value"));
        log.extend(b"gap");
        let inner = frame(b"hidden_note");
        log.extend((ZSTD_SKIPPABLE_MAGIC | 15).to_le_bytes());
        log.extend((inner.len() as u32).to_le_bytes());
        log.extend(inner);
        log.extend(b"gap");
        log.extend(frame(b"actual"));
        log.extend(frame(b" log"));
        assert_eq!(decompress_session_log(&log).unwrap(), b"actual log");

        // With the same frame at offset zero the gap must be fatal.
        assert!(decompress_session_log(&log[4..]).is_err());
    }

    #[test]
    fn rejects_damaged_outer_frame_with_a_valid_inner_frame() {
        let payload = frame(b"inside");
        let mut raw = ZSTD_MAGIC.to_le_bytes().to_vec();
        raw.extend([0x20, payload.len() as u8 + 1]);
        raw.extend(&((payload.len() as u32) * 8 + 9).to_le_bytes()[..3]);
        raw.extend(payload);
        assert!(
            decompress_session_log(&raw)
                .unwrap_err()
                .contains("truncated")
        );

        let mut prefixed = b"prefix".to_vec();
        prefixed.extend(frame(b"first"));
        prefixed.extend(raw);
        assert!(decompress_session_log(&prefixed).is_err());
    }

    #[test]
    fn strips_only_one_initial_bom() {
        assert_eq!(strip_utf8_bom(b""), b"");
        assert_eq!(strip_utf8_bom(b"abc"), b"abc");
        assert_eq!(strip_utf8_bom(b"\xef\xbb\xbf"), b"");
        assert_eq!(strip_utf8_bom(b"\xef\xbb\xbf\xef\xbb\xbf"), b"\xef\xbb\xbf");
        let data = b"\xef\xbb\xbfabc\xef\xbb\xbf";
        assert_eq!(strip_utf8_bom(data), &data[3..]);
        assert_eq!(decompress_session_log(&frame(data)).unwrap(), &data[3..]);
        assert_eq!(strip_utf8_bom(b"\xef\xbb"), b"\xef\xbb");
        let split = [frame(&data[..2]), frame(&data[2..])].concat();
        assert_eq!(
            decompress_session_log_bounded(&split, data.len()).unwrap(),
            &data[3..]
        );
        assert!(decompress_session_log_bounded(&split, data.len() - 1).is_err());
    }
}
