//! Messages of the Debug Adapter Protocol: JSON with a `Content-Length` header.

use serde_json::{Value as Json, json};
use std::io::{self, BufRead, Write};
use std::sync::Mutex;

/// A client never sends more than this.
const MAX_MESSAGE: usize = 16 * 1024 * 1024;

/// The next message, or `None` at the end of the stream.
pub fn read(input: &mut impl BufRead) -> io::Result<Option<Json>> {
    let invalid = |text: String| io::Error::new(io::ErrorKind::InvalidData, text);
    let mut length = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse::<usize>().ok();
        }
    }
    let length = length
        .filter(|length| *length <= MAX_MESSAGE)
        .ok_or_else(|| invalid("a message needs a valid Content-Length".into()))?;
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    serde_json::from_slice(&body)
        .map(Some)
        .map_err(|error| invalid(error.to_string()))
}

fn write_to(output: &mut impl Write, message: &Json) {
    let body = message.to_string();
    // If the other side is gone, its reader notices.
    let _ = write!(output, "Content-Length: {}\r\n\r\n{body}", body.len());
    let _ = output.flush();
}

/// Sends messages and numbers them.
pub struct Sender {
    output: Mutex<(Box<dyn Write + Send>, u64)>,
}

impl Sender {
    pub fn new(output: impl Write + Send + 'static) -> Self {
        Self {
            output: Mutex::new((Box::new(output), 0)),
        }
    }

    pub fn send(&self, mut message: Json) {
        let mut output = self
            .output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        output.1 += 1;
        message["seq"] = json!(output.1);
        write_to(&mut output.0, &message);
    }

    /// Passes on a request with its own number, which the answer repeats.
    pub fn send_as_is(&self, message: &Json) {
        let mut output = self
            .output
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        write_to(&mut output.0, message);
    }

    pub fn event(&self, name: &str, body: Json) {
        self.send(json!({ "type": "event", "event": name, "body": body }));
    }

    pub fn reply(&self, request: &Json, result: Result<Json, String>) {
        let mut message = json!({
            "type": "response",
            "request_seq": request["seq"],
            "command": request["command"],
            "success": result.is_ok(),
        });
        match result {
            Ok(Json::Null) => {}
            Ok(body) => message["body"] = body,
            Err(text) => {
                message["message"] = json!(text);
                message["body"] =
                    json!({ "error": { "id": 1, "format": text.replace('{', "{{") } });
            }
        }
        self.send(message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_it_sends() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let sender = Sender::new(file.reopen().unwrap());
        sender.event("output", json!({ "output": "é\n" }));
        sender.reply(&json!({"seq": 7, "command": "next"}), Err("no".into()));
        let mut input = io::BufReader::new(file.reopen().unwrap());
        let first = read(&mut input).unwrap().unwrap();
        assert_eq!(first["body"]["output"], "é\n");
        let second = read(&mut input).unwrap().unwrap();
        assert_eq!(
            (&second["seq"], &second["request_seq"]),
            (&json!(2), &json!(7))
        );
        assert_eq!(second["success"], false);
        assert!(read(&mut input).unwrap().is_none());
    }

    #[test]
    fn refuses_a_message_without_a_length() {
        assert!(read(&mut &b"Other: 1\r\n\r\n{}"[..]).is_err());
        assert!(read(&mut &b"Content-Length: 99999999999\r\n\r\n"[..]).is_err());
    }
}
