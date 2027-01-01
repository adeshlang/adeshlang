//! Splits a streamed body into lines and Server-Sent Events.

use crate::error::{AiError, Result};
use crate::redact::redact;
use serde_json::Value;

/// Bytes received so far. A network read can end inside a character, so text
/// is decoded one whole line at a time.
#[derive(Default)]
pub struct LineBuffer(Vec<u8>);

impl LineBuffer {
    pub fn push(&mut self, bytes: &[u8]) {
        self.0.extend_from_slice(bytes);
    }

    /// The complete lines received, without their line ends.
    pub fn lines(&mut self) -> Vec<String> {
        let Some(end) = self.0.iter().rposition(|byte| *byte == b'\n') else {
            return Vec::new();
        };
        let complete: Vec<u8> = self.0.drain(..=end).collect();
        String::from_utf8_lossy(&complete)
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The `data:` payloads of the complete lines received.
    pub fn sse_data(&mut self) -> Vec<String> {
        self.lines()
            .iter()
            .filter_map(|line| line.strip_prefix("data:"))
            .map(|data| data.trim().to_string())
            .collect()
    }
}

/// Providers report a failure part-way through a stream as an `error` object.
pub fn stream_error(provider: &str, value: &Value) -> Result<()> {
    let Some(error) = value.get("error").filter(|error| !error.is_null()) else {
        return Ok(());
    };
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| error.as_str())
        .unwrap_or("the stream stopped with an error");
    Err(AiError::provider(provider, redact(message)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_split_between_reads_survive() {
        let mut buffer = LineBuffer::default();
        let line = "data: नमस्ते\r\n".as_bytes();
        buffer.push(&line[..8]);
        assert!(buffer.sse_data().is_empty());
        buffer.push(&line[8..]);
        assert_eq!(buffer.sse_data(), ["नमस्ते"]);
    }
}
