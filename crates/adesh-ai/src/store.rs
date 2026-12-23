//! SQLite-backed memory and usage store.

use crate::error::Result;
use crate::paths::AdiPaths;
use crate::redact::{contains_secret, redact};
use chrono::Utc;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub id: String,
    pub scope: String,
    pub kind: String,
    pub content: String,
    pub provenance: String,
    pub created_at: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub agent_id: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub last_accessed: String,
    #[serde(default)]
    pub importance: f32,
    #[serde(default)]
    pub confidence: f32,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub tags: String,
}

pub struct MemoryStore {
    conn: Connection,
}

impl MemoryStore {
    pub fn open(paths: &AdiPaths) -> Result<Self> {
        paths.ensure()?;
        let conn = Connection::open(&paths.memory_db)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "busy_timeout", 5_000)?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS memory (
                id TEXT PRIMARY KEY,
                scope TEXT NOT NULL,
                kind TEXT NOT NULL,
                content TEXT NOT NULL,
                provenance TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS usage (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                ts TEXT NOT NULL,
                provider TEXT,
                model TEXT,
                request_type TEXT,
                duration_ms INTEGER,
                prompt_tokens INTEGER,
                completion_tokens INTEGER,
                success INTEGER
            );
            ",
        )?;
        crate::schema::migrate(&conn, 2, |conn, version| {
            if version == 2 {
                for statement in [
                    "ALTER TABLE memory ADD COLUMN project_id TEXT NOT NULL DEFAULT ''",
                    "ALTER TABLE memory ADD COLUMN agent_id TEXT NOT NULL DEFAULT ''",
                    "ALTER TABLE memory ADD COLUMN updated_at TEXT NOT NULL DEFAULT ''",
                    "ALTER TABLE memory ADD COLUMN last_accessed TEXT NOT NULL DEFAULT ''",
                    "ALTER TABLE memory ADD COLUMN importance REAL NOT NULL DEFAULT 0.5",
                    "ALTER TABLE memory ADD COLUMN confidence REAL NOT NULL DEFAULT 0.5",
                    "ALTER TABLE memory ADD COLUMN expires_at TEXT",
                    "ALTER TABLE memory ADD COLUMN tags TEXT NOT NULL DEFAULT ''",
                    "CREATE INDEX IF NOT EXISTS memory_scope_idx ON memory(scope)",
                    "CREATE INDEX IF NOT EXISTS memory_project_idx ON memory(project_id)",
                    "CREATE INDEX IF NOT EXISTS memory_kind_idx ON memory(kind)",
                ] {
                    let _ = conn.execute(statement, []);
                }
            }
            Ok(())
        })?;
        Ok(Self { conn })
    }

    pub fn insert(
        &self,
        scope: &str,
        kind: &str,
        content: &str,
        provenance: &str,
    ) -> Result<MemoryRecord> {
        if contains_secret(content) {
            return Err(crate::error::AiError::Guardrail(
                "refusing to persist content that looks like a secret".into(),
            ));
        }
        let now = Utc::now().to_rfc3339();
        let record = MemoryRecord {
            id: uuid::Uuid::new_v4().to_string(),
            scope: scope.to_string(),
            kind: kind.to_string(),
            content: redact(content),
            provenance: provenance.to_string(),
            created_at: now.clone(),
            project_id: String::new(),
            agent_id: String::new(),
            updated_at: now.clone(),
            last_accessed: now,
            importance: 0.5,
            confidence: 0.5,
            expires_at: None,
            tags: String::new(),
        };
        self.conn.execute(
            "INSERT INTO memory (id, scope, kind, content, provenance, created_at, project_id, agent_id, updated_at, last_accessed, importance, confidence, expires_at, tags)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                record.id,
                record.scope,
                record.kind,
                record.content,
                record.provenance,
                record.created_at,
                record.project_id,
                record.agent_id,
                record.updated_at,
                record.last_accessed,
                record.importance,
                record.confidence,
                record.expires_at,
                record.tags
            ],
        )?;
        Ok(record)
    }

    pub fn set_project(&self, id: &str, project_id: &str, agent_id: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE memory SET project_id = ?1, agent_id = ?2, updated_at = ?3 WHERE id = ?4",
            params![project_id, agent_id, Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    pub fn list(&self, scope: Option<&str>) -> Result<Vec<MemoryRecord>> {
        let mut stmt = if scope.is_some() {
            self.conn.prepare(
                "SELECT id, scope, kind, content, provenance, created_at, project_id, agent_id, updated_at, last_accessed, importance, confidence, expires_at, tags FROM memory WHERE scope = ?1 ORDER BY created_at DESC",
            )?
        } else {
            self.conn.prepare(
                "SELECT id, scope, kind, content, provenance, created_at, project_id, agent_id, updated_at, last_accessed, importance, confidence, expires_at, tags FROM memory ORDER BY created_at DESC",
            )?
        };
        let mapper = map_memory_row;
        let rows = if let Some(scope) = scope {
            stmt.query_map(params![scope], mapper)?
        } else {
            stmt.query_map([], mapper)?
        };
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn search(&self, query: &str) -> Result<Vec<MemoryRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, scope, kind, content, provenance, created_at, project_id, agent_id, updated_at, last_accessed, importance, confidence, expires_at, tags FROM memory WHERE content LIKE ?1 ORDER BY created_at DESC",
        )?;
        let like = format!("%{query}%");
        let rows = stmt.query_map(params![like], map_memory_row)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Option<MemoryRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, scope, kind, content, provenance, created_at, project_id, agent_id, updated_at, last_accessed, importance, confidence, expires_at, tags FROM memory WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(map_memory_row(row)?))
        } else {
            Ok(None)
        }
    }

    pub fn update(&self, id: &str, content: &str) -> Result<()> {
        if contains_secret(content) {
            return Err(crate::error::AiError::Guardrail(
                "refusing to persist content that looks like a secret".into(),
            ));
        }
        self.conn.execute(
            "UPDATE memory SET content = ?1, updated_at = ?2 WHERE id = ?3",
            params![redact(content), Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM memory WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn rebuild(&self) -> Result<()> {
        self.conn.execute("DELETE FROM memory", [])?;
        Ok(())
    }

    pub fn set_expiry(&self, id: &str, expires_at: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE memory SET expires_at = ?1, updated_at = ?2 WHERE id = ?3",
            params![expires_at, Utc::now().to_rfc3339(), id],
        )?;
        Ok(())
    }

    pub fn prune_expired(&self) -> Result<usize> {
        let now = Utc::now().to_rfc3339();
        let removed = self.conn.execute(
            "DELETE FROM memory WHERE expires_at IS NOT NULL AND expires_at != '' AND expires_at < ?1",
            params![now],
        )?;
        Ok(removed)
    }

    pub fn backup_to(&self, dest: &std::path::Path) -> Result<()> {
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if dest.exists() {
            std::fs::remove_file(dest)?;
        }
        let dest_text = dest.to_string_lossy().into_owned();
        self.conn
            .execute("VACUUM INTO ?1", params![dest_text])
            .map_err(|err| crate::error::AiError::msg(format!("memory backup failed: {err}")))?;
        Ok(())
    }

    pub fn stats(&self) -> Result<(i64, i64)> {
        let memory: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM memory", [], |r| r.get(0))?;
        let usage: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))?;
        Ok((memory, usage))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_usage(
        &self,
        provider: &str,
        model: &str,
        request_type: &str,
        duration_ms: u64,
        prompt_tokens: Option<u32>,
        completion_tokens: Option<u32>,
        success: bool,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT INTO usage (ts, provider, model, request_type, duration_ms, prompt_tokens, completion_tokens, success)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                Utc::now().to_rfc3339(),
                provider,
                model,
                request_type,
                duration_ms as i64,
                prompt_tokens.map(|n| n as i64),
                completion_tokens.map(|n| n as i64),
                if success { 1 } else { 0 }
            ],
        )?;
        Ok(())
    }
}

fn map_memory_row(row: &rusqlite::Row) -> rusqlite::Result<MemoryRecord> {
    Ok(MemoryRecord {
        id: row.get(0)?,
        scope: row.get(1)?,
        kind: row.get(2)?,
        content: row.get(3)?,
        provenance: row.get(4)?,
        created_at: row.get(5)?,
        project_id: row.get::<_, String>(6).unwrap_or_default(),
        agent_id: row.get::<_, String>(7).unwrap_or_default(),
        updated_at: row.get::<_, String>(8).unwrap_or_default(),
        last_accessed: row.get::<_, String>(9).unwrap_or_default(),
        importance: row.get::<_, f32>(10).unwrap_or(0.5),
        confidence: row.get::<_, f32>(11).unwrap_or(0.5),
        expires_at: row.get(12).ok(),
        tags: row.get::<_, String>(13).unwrap_or_default(),
    })
}
