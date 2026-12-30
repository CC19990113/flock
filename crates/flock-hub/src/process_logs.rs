//! Observe owned children at their existing spawn/wait sites. Never read
//! protocol stdout, argv or environment variables for diagnostics.
use flock_store::{Diagnostic, LogLevel, record_diagnostic};
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn huge_or_invalid_stderr_does_not_swallow_the_next_line() {
        let mut input = vec![0xff; 256 * 1024];
        input.extend_from_slice(b"\npermission denied\nprivate paragraph\nlast");
        let mut stream = tokio::io::BufReader::with_capacity(7, &input[..]);
        assert_eq!(
            stderr_summary(&mut stream).await,
            Some("stderr (truncated)")
        );
        assert_eq!(
            stderr_summary(&mut stream).await,
            Some("stderr: permission denied")
        );
        assert_eq!(stderr_summary(&mut stream).await, Some("stderr output"));
        assert_eq!(stderr_summary(&mut stream).await, Some("stderr output"));
        assert_eq!(stderr_summary(&mut stream).await, None);
    }
}

pub fn process(component: &str, pid: u32, level: LogLevel, message: &str) {
    record_diagnostic(Diagnostic::process(component, pid, level, message));
}

/// External tools can echo prompts and configuration. Classify known failures
/// and discard everything else, including the remainder of oversized lines.
pub async fn stderr_summary(input: &mut (impl AsyncBufRead + Unpin)) -> Option<&'static str> {
    let mut prefix = Vec::with_capacity(1024);
    let mut truncated = false;
    loop {
        let chunk = input.fill_buf().await.ok()?;
        if chunk.is_empty() {
            if prefix.is_empty() {
                return None;
            }
            break;
        }
        let end = chunk.iter().position(|b| *b == b'\n');
        let len = end.unwrap_or(chunk.len());
        let keep = len.min(1024 - prefix.len());
        prefix.extend_from_slice(&chunk[..keep]);
        truncated |= len > keep;
        input.consume(len + usize::from(end.is_some()));
        if end.is_some() {
            break;
        }
    }
    let text = String::from_utf8_lossy(&prefix).to_ascii_lowercase();
    Some(if truncated {
        "stderr (truncated)"
    } else if text.contains("permission denied") {
        "stderr: permission denied"
    } else if text.contains("not found") {
        "stderr: not found"
    } else if text.contains("timed out") {
        "stderr: timed out"
    } else if text.contains("connection refused") {
        "stderr: connection refused"
    } else if text.contains("panic") {
        "stderr: panic"
    } else if text.contains("error") {
        "stderr: error"
    } else {
        "stderr output"
    })
}
