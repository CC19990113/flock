//! Shared byte budgets for Kimi metadata and physical JSONL records.

use serde_json::Value;
use std::borrow::Cow;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Take};
use std::path::Path;

pub(crate) const MAX_JSON_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
const MAX_JSONL_BYTES: u64 = 64 * 1024 * 1024;

pub(crate) fn read_json(path: &Path) -> io::Result<Option<Value>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_JSON_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_JSON_BYTES {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&bytes).ok())
}

pub(crate) struct JsonlReader<R> {
    reader: BufReader<Take<R>>,
    line: Vec<u8>,
    line_limit: usize,
    seq: i64,
    skipped_oversized: bool,
}

impl<R: Read> JsonlReader<R> {
    pub(crate) fn new(input: R) -> Self {
        Self::with_limits(input, MAX_JSONL_BYTES, MAX_LINE_BYTES)
    }

    fn with_limits(input: R, total: u64, line_limit: usize) -> Self {
        Self {
            // One lookahead byte distinguishes a final unterminated record from
            // an incomplete prefix at the file budget, even with buffered reads.
            reader: BufReader::new(input.take(total + 1)),
            line: Vec::new(),
            line_limit,
            seq: 0,
            skipped_oversized: false,
        }
    }

    /// After EOF, distinguish a complete scan from a file or line budget cutoff.
    pub(crate) fn is_complete(&self) -> bool {
        !self.skipped_oversized && self.reader.get_ref().limit() > 0
    }

    pub(crate) fn next_line(&mut self) -> io::Result<Option<(i64, Cow<'_, str>)>> {
        loop {
            self.line.clear();
            // Allow a full payload plus CRLF. Never buffer the rest of an oversized line.
            let n = self
                .reader
                .by_ref()
                .take(self.line_limit as u64 + 2)
                .read_until(b'\n', &mut self.line)?;
            if n == 0 || (self.reader.get_ref().limit() == 0 && self.reader.buffer().is_empty()) {
                return Ok(None);
            }
            self.seq += 1;
            if self.line.last() == Some(&b'\n') {
                self.line.pop();
            } else if n == self.line_limit + 2 {
                self.skipped_oversized = true;
                self.reader.skip_until(b'\n')?;
                continue;
            }
            if self.line.last() == Some(&b'\r') {
                self.line.pop();
            }
            if self.line.len() <= self.line_limit {
                let bytes = if self.seq == 1 {
                    self.line
                        .strip_prefix(b"\xef\xbb\xbf")
                        .unwrap_or(&self.line)
                } else {
                    &self.line
                };
                return Ok(Some((self.seq, String::from_utf8_lossy(bytes))));
            }
            self.skipped_oversized = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn total_limit_never_returns_a_truncated_record() {
        let mut exact = JsonlReader::with_limits(&b"ab\ncd"[..], 5, 2);
        assert_eq!(exact.next_line().unwrap().unwrap().1, "ab");
        assert_eq!(exact.next_line().unwrap().unwrap().1, "cd");
        assert!(exact.next_line().unwrap().is_none());
        assert!(exact.is_complete());
        let mut truncated = JsonlReader::with_limits(&b"ab\ncdX\nmore"[..], 5, 8);
        assert_eq!(truncated.next_line().unwrap().unwrap().1, "ab");
        assert!(truncated.next_line().unwrap().is_none());
        assert!(!truncated.is_complete());
        let mut full = JsonlReader::with_limits(&b"ab\ncd\nmore"[..], 6, 2);
        assert_eq!(full.next_line().unwrap().unwrap().1, "ab");
        assert_eq!(full.next_line().unwrap().unwrap().1, "cd");
        assert!(full.next_line().unwrap().is_none());
        assert!(!full.is_complete());
    }

    #[test]
    fn skips_one_physical_line_per_overflow_and_strips_terminators() {
        let bytes = b"ab\r\nabc\nabcdefghi\n\r\nxy\r";
        let mut lines = JsonlReader::with_limits(&bytes[..], 100, 2);
        for (expected, text) in [(1, "ab"), (4, ""), (5, "xy")] {
            let (seq, line) = lines.next_line().unwrap().unwrap();
            assert_eq!((seq, line.as_ref()), (expected, text));
        }
        assert!(lines.next_line().unwrap().is_none());
        assert!(!lines.is_complete());
        let mut cut = JsonlReader::with_limits(&b"very long\nok\n"[..], 8, 2);
        assert!(cut.next_line().unwrap().is_none());
        assert!(!cut.is_complete());
    }
}
