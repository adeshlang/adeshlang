//! Token-budgeted context assembly, summarization, and session retrieval.

use crate::error::Result;
use crate::guardrails::wrap_untrusted;
use crate::paths::AdiPaths;
use crate::sessions::{self, Session};
use crate::types::{ChatMessage, Role};

const CHARS_PER_TOKEN: usize = 4;

#[derive(Debug, Clone)]
pub struct ContextBudget {
    pub total_chars: usize,
    pub total_tokens: usize,
    pub system_chars: usize,
    pub retrieval_chars: usize,
    pub history_chars: usize,
    pub user_chars: usize,
    pub system_tokens: usize,
    pub retrieval_tokens: usize,
    pub history_tokens: usize,
    pub user_tokens: usize,
}

impl ContextBudget {
    pub fn from_chars(total: usize) -> Self {
        let total = total.max(2_000);
        Self::split(total, total.div_ceil(CHARS_PER_TOKEN).max(500))
    }

    pub fn from_tokens(tokens: usize) -> Self {
        let tokens = tokens.max(256);
        Self::split(tokens.saturating_mul(CHARS_PER_TOKEN).max(2_000), tokens)
    }

    fn split(total_chars: usize, total_tokens: usize) -> Self {
        Self {
            total_chars,
            total_tokens,
            system_chars: total_chars * 35 / 100,
            retrieval_chars: total_chars * 30 / 100,
            history_chars: total_chars * 25 / 100,
            user_chars: total_chars * 10 / 100,
            system_tokens: total_tokens * 35 / 100,
            retrieval_tokens: total_tokens * 30 / 100,
            history_tokens: total_tokens * 25 / 100,
            user_tokens: total_tokens * 10 / 100,
        }
    }

    /// Makes room for text that goes with the question, such as attached files.
    /// What was looked up gives way before the conversation does.
    pub fn reserve(&mut self, tokens: usize) {
        let from_retrieval = tokens.min(self.retrieval_tokens);
        self.retrieval_tokens -= from_retrieval;
        self.history_tokens = self.history_tokens.saturating_sub(tokens - from_retrieval);
    }

    pub fn estimate_tokens(text: &str) -> usize {
        let words = text.split_whitespace().count();
        let chars = text.chars().count().div_ceil(CHARS_PER_TOKEN);
        words.max(chars)
    }

    pub fn from_model_window(window: Option<u32>, fallback_tokens: usize) -> Self {
        if let Some(tokens) = window {
            Self::from_tokens(tokens as usize)
        } else {
            Self::from_tokens(fallback_tokens)
        }
    }
}

pub fn clip_tokens(text: &str, max_tokens: usize) -> String {
    if ContextBudget::estimate_tokens(text) <= max_tokens {
        return text.to_string();
    }
    let mut out = String::new();
    for ch in text.chars() {
        out.push(ch);
        if ContextBudget::estimate_tokens(&out) >= max_tokens.saturating_sub(1) {
            break;
        }
    }
    out.push('…');
    out
}

#[derive(Debug, Clone)]
pub struct ContextPacket {
    pub system: String,
    pub history: Vec<ChatMessage>,
    pub summary: Option<String>,
}

pub fn clip(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars()
        .take(max_chars.saturating_sub(1))
        .collect::<String>()
        + "…"
}

pub fn summarize_messages(messages: &[ChatMessage], max_chars: usize) -> String {
    let mut lines = Vec::new();
    for message in messages {
        if message.role == Role::System {
            continue;
        }
        let role = match message.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
            Role::System => "system",
        };
        let snippet: String = message.content.chars().take(160).collect();
        lines.push(format!("{role}: {snippet}"));
    }
    clip(&lines.join("\n"), max_chars)
}

pub fn compact_history(
    history: &[ChatMessage],
    budget_chars: usize,
) -> (Option<String>, Vec<ChatMessage>) {
    let mut kept = Vec::new();
    let mut used = 0;
    for message in history.iter().rev() {
        if message.role == Role::System {
            continue;
        }
        let critical = message.role == Role::Tool
            || message.content.contains("needs approval")
            || message.content.contains("pending approval");
        let len = ContextBudget::estimate_tokens(&message.content).max(1);
        if used + len > budget_chars && !kept.is_empty() && !critical {
            break;
        }
        kept.push(message.clone());
        used += len;
    }
    kept.reverse();
    let dropped = history.len().saturating_sub(kept.len());
    if dropped == 0 {
        (None, kept)
    } else {
        let summary = summarize_messages(&history[..dropped.min(history.len())], budget_chars / 2);
        (Some(summary), kept)
    }
}

pub fn relevant_prior_sessions(paths: &AdiPaths, query: &str, limit: usize) -> Result<Vec<String>> {
    let query_lc = query.to_ascii_lowercase();
    let tokens: Vec<&str> = query_lc
        .split_whitespace()
        .filter(|t| t.len() > 2)
        .collect();
    if tokens.is_empty() {
        return Ok(Vec::new());
    }
    let mut scored = Vec::new();
    for session in sessions::list(paths)? {
        let blob = session_blob(&session).to_ascii_lowercase();
        let hits = tokens.iter().filter(|t| blob.contains(*t)).count();
        if hits > 0 {
            scored.push((hits, session));
        }
    }
    scored.sort_by_key(|a| std::cmp::Reverse(a.0));
    Ok(scored
        .into_iter()
        .take(limit)
        .map(|(_, session)| {
            format!(
                "session {}:\n{}",
                session.id,
                summarize_messages(&session.messages, 600)
            )
        })
        .collect())
}

fn session_blob(session: &Session) -> String {
    session
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn assemble(
    system_parts: &[String],
    retrieval_parts: &[String],
    history: &[ChatMessage],
    user: &str,
    budget: &ContextBudget,
) -> ContextPacket {
    let mut system = String::new();
    for part in system_parts {
        if ContextBudget::estimate_tokens(&system) >= budget.system_tokens {
            break;
        }
        let remain = budget
            .system_tokens
            .saturating_sub(ContextBudget::estimate_tokens(&system));
        if !system.is_empty() {
            system.push_str("\n\n");
        }
        system.push_str(&clip_tokens(part, remain.max(1)));
    }
    let mut retrieval = String::new();
    for part in retrieval_parts {
        if ContextBudget::estimate_tokens(&retrieval) >= budget.retrieval_tokens {
            break;
        }
        let remain = budget
            .retrieval_tokens
            .saturating_sub(ContextBudget::estimate_tokens(&retrieval));
        retrieval.push_str(&clip_tokens(part, remain.max(1)));
        retrieval.push('\n');
    }
    if !retrieval.trim().is_empty() {
        system.push_str("\n\nRetrieved context:\n");
        system.push_str(&wrap_untrusted("retrieval", retrieval.trim()));
    }
    let (summary, history) = compact_history(history, budget.history_tokens);
    if let Some(summary) = &summary {
        system.push_str("\n\nEarlier conversation summary:\n");
        system.push_str(summary);
    }
    let _ = clip_tokens(
        user,
        budget.user_tokens.max(ContextBudget::estimate_tokens(user)),
    );
    ContextPacket {
        system,
        history,
        summary,
    }
}
