//! Session persistence.

use crate::error::{AiError, Result};
use crate::paths::AdiPaths;
use crate::types::ChatMessage;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub agent: Option<String>,
    pub model: Option<String>,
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
            messages: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        }
    }
}

pub fn save(paths: &AdiPaths, session: &Session) -> Result<()> {
    safe_id(&session.id)?;
    paths.ensure()?;
    let path = paths.sessions_dir.join(format!("{}.json", session.id));
    std::fs::write(path, serde_json::to_vec_pretty(session)?)?;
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
