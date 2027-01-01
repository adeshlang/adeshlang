//! Secret detection and redaction.

use regex::Regex;
use std::sync::OnceLock;

fn patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            // A quoted value, or an unspaced `KEY=value` holding a digit. Anything
            // looser also matches code such as `token: string` or `token = next()`.
            r"(?i)(api[_-]?key|secret|token|password|passwd|authorization)['\x22]?\s*[:=]\s*(?:'[^'\s]{4,}'|\x22[^\x22\s]{4,}\x22)",
            r"(?i)(api[_-]?key|secret|token|password|passwd)=[^\s'\x22();,.]*[0-9][^\s'\x22();,]*",
            r"(?i)bearer\s+[a-z0-9\-\._~\+\/]+=*",
            r"\bsk-[A-Za-z0-9\-_]{16,}",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_go_and_code_stays() {
        for secret in [
            "password = \"hunter22\"",
            "API_KEY=abc123",
            "{\"token\": \"abcdef\"}",
            "Authorization: Bearer abcdef",
            "sk-proj-abcdefghij_klmnopqrst",
        ] {
            assert!(redact(secret).contains("[REDACTED]"), "{secret}");
        }
        for code in [
            "fn login(user: string, password: string): bool",
            "let token = lexer.next();",
            "token=next();",
            "print(\"Password: \");",
        ] {
            assert_eq!(redact(code), code);
        }
    }
}
