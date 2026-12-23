//! Secret detection and redaction.

use regex::Regex;
use std::sync::OnceLock;

fn patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            r"(?i)(api[_-]?key|secret|token|password|passwd|authorization)\s*[:=]\s*['\x22]?[^\s'\x22]+",
            r"(?i)bearer\s+[a-z0-9\-\._~\+\/]+=*",
            r"sk-[A-Za-z0-9]{16,}",
            r"sk-ant-[A-Za-z0-9\-_]{16,}",
            r"AIza[0-9A-Za-z\-_]{20,}",
            r"ghp_[A-Za-z0-9]{20,}",
            r"xox[baprs]-[A-Za-z0-9-]{10,}",
        ]
        .into_iter()
        .map(|p| Regex::new(p).expect("secret regex"))
        .collect()
    })
}

pub fn redact(input: &str) -> String {
    let mut out = input.to_string();
    for re in patterns() {
        out = re.replace_all(&out, "[REDACTED]").into_owned();
    }
    out
}

pub fn contains_secret(input: &str) -> bool {
    patterns().iter().any(|re| re.is_match(input))
}

pub fn looks_like_env_assignment(input: &str) -> bool {
    let lower = input.to_ascii_lowercase();
    lower.contains("api_key=")
        || lower.contains("secret=")
        || lower.contains("token=")
        || lower.contains("password=")
}
