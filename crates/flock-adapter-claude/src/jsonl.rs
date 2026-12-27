//! Physical line framing shared by transcript files and live CLI stdout.
use std::io::{self, BufRead};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

pub(crate) const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct LineBuffer {
    bytes: Vec<u8>,
    oversized: bool,
    started: bool,
}

impl LineBuffer {
    // Once the limit is reached keep draining through the same LF. A suffix of
    // a discarded record must never be interpreted as another JSON object.
    fn append(&mut self, chunk: &[u8]) -> (usize, bool) {
        let lf = chunk.iter().position(|&b| b == b'\n');
        let n = lf.unwrap_or(chunk.len());
        if n > MAX_LINE_BYTES - self.bytes.len() {
            self.oversized = true;
        }
        if !self.oversized {
            self.bytes.extend_from_slice(&chunk[..n]);
        }
        (
            n + usize::from(lf.is_some()),
            lf.is_some() || chunk.is_empty(),
        )
    }

    // Return an empty line for bad records so callers can count physical lines.
    fn finish(&mut self, eof: bool) -> Option<&str> {
        let first = !std::mem::replace(&mut self.started, true);
        if self.oversized {
            return Some("");
        }
        if eof && self.bytes.is_empty() {
            return None;
        }
        let bytes = if first {
            self.bytes
                .strip_prefix(b"\xef\xbb\xbf")
                .unwrap_or(&self.bytes)
        } else {
            &self.bytes
        };
        let line = std::str::from_utf8(bytes).unwrap_or_default();
        Some(line.strip_suffix('\r').unwrap_or(line))
    }

    pub(crate) fn read(&mut self, reader: &mut impl BufRead) -> io::Result<Option<&str>> {
        self.bytes.clear();
        self.oversized = false;
        loop {
            let (used, done) = self.append(reader.fill_buf()?);
            reader.consume(used);
            if done {
                return Ok(self.finish(used == 0));
            }
        }
    }

    pub(crate) async fn read_async(
        &mut self,
        reader: &mut (impl AsyncBufRead + Unpin),
    ) -> io::Result<Option<&str>> {
        self.bytes.clear();
        self.oversized = false;
        loop {
            let (used, done) = self.append(reader.fill_buf().await?);
            reader.consume(used);
            if done {
                return Ok(self.finish(used == 0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sync_and_async_skip_whole_bad_lines_and_keep_valid_eof() {
        let mut bytes = "头🙂\r\n".as_bytes().to_vec();
        bytes.extend_from_slice(b"bad\xff\n");
        bytes.extend(std::iter::repeat_n(b'x', MAX_LINE_BYTES + 1));
        bytes.extend_from_slice(b"{\"suffix\":true}\n\n");
        bytes.extend_from_slice("尾".as_bytes());

        let mut sync = std::io::BufReader::with_capacity(4097, bytes.as_slice());
        let mut stream = tokio::io::BufReader::with_capacity(8193, bytes.as_slice());
        let mut line = LineBuffer::default();
        for expected in [Some("头🙂"), Some(""), Some(""), Some(""), Some("尾"), None] {
            assert_eq!(line.read(&mut sync).unwrap(), expected);
            assert_eq!(line.read_async(&mut stream).await.unwrap(), expected);
        }
        assert!(line.bytes.len() <= MAX_LINE_BYTES);
    }
}
