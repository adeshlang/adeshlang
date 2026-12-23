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
    pub system_chars: usize,
    pub retrieval_chars: usize,
    pub history_chars: usize,
    pub user_chars: usize,
}

impl ContextBudget {
    pub fn from_chars(total: usize) -> Self {
        let total = total.max(2_000);
        Self {
            total_chars: total,
            system_chars: total * 35 / 100,
            retrieval_chars: total * 30 / 100,
            history_chars: total * 25 / 100,
            user_chars: total * 10 / 100,
        }
    }

    pub fn estimate_tokens(text: &str) -> usize {
        let words = text.split_whitespace().count();
        let chars = text.chars().count().div_ceil(CHARS_PER_TOKEN);
        words.max(chars)
    }

    pub fn from_model_window(window: Option<u32>, fallback_chars: usize) -> Self {
        if let Some(tokens) = window {
            Self::from_chars((tokens as usize).saturating_mul(CHARS_PER_TOKEN).max(2_000))
        } else {
            Self::from_chars(fallback_chars)
        }
    }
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
        if system.chars().count() >= budget.system_chars {
            break;
        }
        let remain = budget.system_chars.saturating_sub(system.chars().count());
        if !system.is_empty() {
            system.push_str("\n\n");
        }
        system.push_str(&clip(part, remain));
    }
    let mut retrieval = String::new();
    for part in retrieval_parts {
        if retrieval.chars().count() >= budget.retrieval_chars {
            break;
        }
        let remain = budget
            .retrieval_chars
            .saturating_sub(retrieval.chars().count());
        retrieval.push_str(&clip(part, remain));
        retrieval.push('\n');
    }
    if !retrieval.trim().is_empty() {
        system.push_str("\n\nRetrieved context:\n");
        system.push_str(&wrap_untrusted("retrieval", retrieval.trim()));
    }
    let (summary, history) = compact_history(history, budget.history_chars);
    if let Some(summary) = &summary {
        system.push_str("\n\nEarlier conversation summary:\n");
        system.push_str(summary);
    }
    let _ = clip(user, budget.user_chars.max(user.chars().count()));
    ContextPacket {
        system,
        history,
        summary,
    }
}
