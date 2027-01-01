//! Session persistence.

use crate::context::clip;
use crate::error::{AiError, Result};
use crate::paths::{AdiPaths, restrict_file};
use crate::types::{ChatMessage, Role};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub agent: Option<String>,
    pub model: Option<String>,
    /// The folder the conversation is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub messages: Vec<ChatMessage>,
    pub created_at: String,
    pub updated_at: String,
}

impl Session {
    pub fn new(agent: Option<String>, model: Option<String>) -> Self {
        let now = chrono::Utc::now().to_rfc3339();
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            agent,
            model,
            project: None,
            messages: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        }
    }

    /// The first question, cut to one short line.
    pub fn title(&self) -> String {
        let first = self.messages.iter().find(|m| m.role == Role::User);
        let line = first.and_then(|m| m.content.lines().find(|line| !line.trim().is_empty()));
        clip(line.map_or("New chat", str::trim), 60)
    }
}

pub fn save(paths: &AdiPaths, session: &Session) -> Result<()> {
    safe_id(&session.id)?;
    paths.ensure()?;
    let path = paths.sessions_dir.join(format!("{}.json", session.id));
    // A program that is stopped while it saves must not leave half a file.
    let partial = path.with_extension("tmp");
    std::fs::write(&partial, serde_json::to_vec_pretty(session)?)?;
    restrict_file(&partial)?;
    std::fs::rename(partial, path)?;
    Ok(())
}

pub fn safe_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || id.contains('\0')
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(AiError::msg(format!("invalid id `{id}`")));
    }
    Ok(())
}

pub fn load(paths: &AdiPaths, id: &str) -> Result<Session> {
    safe_id(id)?;
    let path = paths.sessions_dir.join(format!("{id}.json"));
    if !path.exists() {
        return Err(AiError::msg(format!("session `{id}` was not found")));
    }
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

pub fn list(paths: &AdiPaths) -> Result<Vec<Session>> {
    paths.ensure()?;
    let mut sessions = Vec::new();
    for entry in std::fs::read_dir(&paths.sessions_dir)? {
        let entry = entry?;
        if entry.path().extension().and_then(|e| e.to_str()) == Some("json")
            && let Ok(session) = serde_json::from_slice::<Session>(&std::fs::read(entry.path())?)
        {
            sessions.push(session);
        }
    }
    sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(sessions)
}

pub fn delete(paths: &AdiPaths, id: &str) -> Result<()> {
    safe_id(id)?;
    let path = paths.sessions_dir.join(format!("{id}.json"));
    if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}
