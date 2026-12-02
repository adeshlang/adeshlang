//! Special Scheme URL Handlers (file://, data:, mailto:, ws://, wss://) for AdeshLang.

use super::url_object::URL;

mod b64 {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn base64_encode(input: &[u8]) -> String {
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        let mut i = 0;
        while i < input.len() {
            let b0 = input[i] as u32;
            let b1 = if i + 1 < input.len() {
                input[i + 1] as u32
            } else {
                0
            };
            let b2 = if i + 2 < input.len() {
                input[i + 2] as u32
            } else {
                0
            };
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
            out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
            out.push(if i + 1 < input.len() {
                TABLE[((n >> 6) & 0x3F) as usize] as char
            } else {
                '='
            });
            out.push(if i + 2 < input.len() {
                TABLE[(n & 0x3F) as usize] as char
            } else {
                '='
            });
            i += 3;
        }
        out
    }

    pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
        let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        if !clean.len().is_multiple_of(4) {
            return Err("Invalid base64 length".to_string());
        }
        let mut out = Vec::with_capacity(clean.len() / 4 * 3);
        let val = |c: u8| -> Result<u32, String> {
            match c {
                b'A'..=b'Z' => Ok((c - b'A') as u32),
                b'a'..=b'z' => Ok((c - b'a' + 26) as u32),
                b'0'..=b'9' => Ok((c - b'0' + 52) as u32),
                b'+' => Ok(62),
                b'/' => Ok(63),
                _ => Err(format!("Invalid base64 byte: {}", c as char)),
            }
        };
        for chunk in clean.as_chunks::<4>().0 {
            let a = val(chunk[0])?;
            let b = val(chunk[1])?;
            let c = if chunk[2] == b'=' { 0 } else { val(chunk[2])? };
            let d = if chunk[3] == b'=' { 0 } else { val(chunk[3])? };
            let n = (a << 18) | (b << 12) | (c << 6) | d;
            out.push(((n >> 16) & 0xFF) as u8);
            if chunk[2] != b'=' {
                out.push(((n >> 8) & 0xFF) as u8);
            }
            if chunk[3] != b'=' {
                out.push((n & 0xFF) as u8);
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct DataURL {
    pub media_type: String,
    pub is_base64: bool,
    pub raw_data: String,
}

impl DataURL {
    pub fn parse(input: &str) -> Result<Self, String> {
        if !input.starts_with("data:") {
            return Err("Data URL must start with 'data:' scheme".to_string());
        }

        let payload = &input[5..];
        let (metadata, data) = match payload.find(',') {
            Some(pos) => (&payload[..pos], &payload[pos + 1..]),
            None => return Err("Malformed data URL: missing payload comma ','".to_string()),
        };

        let is_base64 = metadata.ends_with(";base64");
        let media_type = if is_base64 {
            let mt = &metadata[..metadata.len() - 7];
            if mt.is_empty() {
                "text/plain;charset=US-ASCII"
            } else {
                mt
            }
        } else if metadata.is_empty() {
            "text/plain;charset=US-ASCII"
        } else {
            metadata
        };

        Ok(Self {
            media_type: media_type.to_string(),
            is_base64,
            raw_data: data.to_string(),
        })
    }

    pub fn decode_bytes(&self) -> Result<Vec<u8>, String> {
        if self.is_base64 {
            b64::base64_decode(&self.raw_data)
        } else {
            Ok(self.raw_data.as_bytes().to_vec())
        }
    }

    pub fn decode_string(&self) -> Result<String, String> {
        let bytes = self.decode_bytes()?;
        String::from_utf8(bytes).map_err(|e| format!("Data URL payload is invalid UTF-8: {}", e))
    }
}

pub fn from_file_path(path_str: &str) -> Result<URL, String> {
    let normalized = path_str.replace('\\', "/");
    let url_str = if normalized.starts_with('/') {
        format!("file://{}", normalized)
    } else {
        format!("file:///{}", normalized)
    };
    URL::parse(&url_str)
}

pub fn to_file_path(url: &URL) -> Result<String, String> {
    if url.scheme() != "file" {
        return Err(format!(
            "Cannot convert non-file URL scheme '{}' to file path",
            url.scheme()
        ));
    }
    let p = url.path();
    if cfg!(windows) && p.starts_with('/') && p.chars().nth(2) == Some(':') {
        Ok(p[1..].replace('/', "\\"))
    } else {
        Ok(p.to_string())
    }
}

pub fn to_web_socket_url(url: &URL) -> Result<URL, String> {
    match url.scheme() {
        "http" => url.with_scheme("ws"),
        "https" => url.with_scheme("wss"),
        "ws" | "wss" => Ok(url.clone()),
        other => Err(format!(
            "Cannot convert scheme '{}' to WebSocket scheme",
            other
        )),
    }
}

pub fn to_http_url(url: &URL) -> Result<URL, String> {
    match url.scheme() {
        "ws" => url.with_scheme("http"),
        "wss" => url.with_scheme("https"),
        "http" | "https" => Ok(url.clone()),
        other => Err(format!("Cannot convert scheme '{}' to HTTP scheme", other)),
    }
}

pub fn create_data_url(media_type: &str, payload: &str, is_base64: bool) -> String {
    if is_base64 {
        let encoded = b64::base64_encode(payload.as_bytes());
        format!("data:{};base64,{}", media_type, encoded)
    } else {
        format!("data:{},{}", media_type, payload)
    }
}
