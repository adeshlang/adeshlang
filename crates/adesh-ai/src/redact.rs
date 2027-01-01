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

/// The end of a text that can become a secret, or a longer one, with what follows.
fn unfinished() -> &'static Regex {
    static UNFINISHED: OnceLock<Regex> = OnceLock::new();
    UNFINISHED.get_or_init(|| {
        Regex::new(
            r"(?ix)(?:
                (?:api[_-]?key|secret|token|password|passwd|authorization)['\x22]?\s*
                    (?:[:=]\s*(?:'[^'\s]*'?|\x22[^\x22\s]*\x22?|[^\s'\x22();,]*)[!-~]*)?
                | bearer\s+[!-~]*
                | [!-~]+
            )$",
        )
        .expect("unfinished secret regex")
    })
}

/// Redacts a text that arrives in pieces. It holds back the last word until the
/// next one begins, because a secret can be split between pieces.
#[derive(Default)]
pub struct StreamRedactor {
    held: String,
}

impl StreamRedactor {
    /// The text that can be shown now.
    pub fn push(&mut self, piece: &str) -> String {
        self.held.push_str(piece);
        let end = unfinished()
            .find(&self.held)
            .map_or(self.held.len(), |found| found.start());
        let rest = self.held.split_off(end);
        redact(&std::mem::replace(&mut self.held, rest))
    }

    /// The rest of a text that is complete.
    pub fn finish(&mut self) -> String {
        redact(&std::mem::take(&mut self.held))
    }

    /// The rest of a text that broke off. The start of a secret is left out.
    pub fn break_off(&mut self) -> String {
        let lower = self.held.to_ascii_lowercase();
        let is_secret = ["sk-", "aiza", "ghp_", "xox", "bearer"]
            .iter()
            .any(|start| lower.contains(start))
            || contains_key_name(&lower);
        let rest = self.finish();
        if is_secret { String::new() } else { rest }
    }
}

fn contains_key_name(lower: &str) -> bool {
    lower.contains([':', '='])
        && ["key", "secret", "token", "passw", "authorization"]
            .iter()
            .any(|name| lower.contains(name))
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
    fn a_secret_that_arrives_in_pieces_is_never_shown() {
        let text = "Use password = \"hunter22\" or sk-proj-abcdefghij_klmnopqrst.\nAuthorization: Bearer abcdef12\nAPI_KEY=abc123 and {\"token\": \"abcdef\"} \u{65e5}\u{672c}\u{8a9e}ghp_abcdefghijklmnopqrstuv done";
        let chars: Vec<char> = text.chars().collect();
        for size in 1..chars.len() {
            let mut stream = StreamRedactor::default();
            let mut shown = String::new();
            for piece in chars.chunks(size) {
                shown += &stream.push(&piece.iter().collect::<String>());
                for secret in ["hunter", "sk-", "abcdef", "abc1", "ghp_"] {
                    assert!(!shown.contains(secret), "{size}: {shown}");
                }
            }
            shown += &stream.finish();
            assert_eq!(shown, redact(text), "{size}");
        }
    }

    #[test]
    fn a_stream_shows_words_as_soon_as_they_are_complete() {
        let mut stream = StreamRedactor::default();
        assert_eq!(stream.push("The to"), "The ");
        assert_eq!(stream.push("ken is"), "token ");
        assert_eq!(stream.push(" \u{65e5}\u{672c}"), "is \u{65e5}\u{672c}");
        assert_eq!(stream.push(" Part"), " ");
        assert_eq!(stream.break_off(), "Part");
        for start in ["sk-proj-abc", "password = \"hun", "Bearer ab", "ghp_ab"] {
            stream.push(start);
            assert_eq!(stream.break_off(), "", "{start}");
        }
    }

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
