//! Minimal Server-Sent Events parser.

pub fn parse_sse_data_lines(buffer: &mut String) -> Vec<String> {
    let mut out = Vec::new();
    while let Some(idx) = buffer.find('\n') {
        let mut line = buffer[..idx].to_string();
        buffer.drain(..=idx);
        if line.ends_with('\r') {
            line.pop();
        }
        if let Some(data) = line.strip_prefix("data:") {
            out.push(data.trim().to_string());
        }
    }
    out
}
