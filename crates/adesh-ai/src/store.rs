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
}

pub struct MemoryStore {
    conn: Connection,
}

impl MemoryStore {
    pub fn open(paths: &AdiPaths) -> Result<Self> {
        paths.ensure()?;
        let conn = Connection::open(&paths.memory_db)?;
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
        let record = MemoryRecord {
            id: uuid::Uuid::new_v4().to_string(),
            scope: scope.to_string(),
            kind: kind.to_string(),
            content: redact(content),
            provenance: provenance.to_string(),
            created_at: Utc::now().to_rfc3339(),
        };
        self.conn.execute(
            "INSERT INTO memory (id, scope, kind, content, provenance, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                record.id,
                record.scope,
                record.kind,
                record.content,
                record.provenance,
                record.created_at
            ],
        )?;
        Ok(record)
    }

    pub fn list(&self, scope: Option<&str>) -> Result<Vec<MemoryRecord>> {
        let mut stmt = if scope.is_some() {
            self.conn.prepare(
                "SELECT id, scope, kind, content, provenance, created_at FROM memory WHERE scope = ?1 ORDER BY created_at DESC",
            )?
        } else {
            self.conn.prepare(
                "SELECT id, scope, kind, content, provenance, created_at FROM memory ORDER BY created_at DESC",
            )?
        };
        let mapper = |row: &rusqlite::Row| {
            Ok(MemoryRecord {
                id: row.get(0)?,
                scope: row.get(1)?,
                kind: row.get(2)?,
                content: row.get(3)?,
                provenance: row.get(4)?,
                created_at: row.get(5)?,
            })
        };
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
            "SELECT id, scope, kind, content, provenance, created_at FROM memory WHERE content LIKE ?1 ORDER BY created_at DESC",
        )?;
        let like = format!("%{query}%");
        let rows = stmt.query_map(params![like], |row| {
            Ok(MemoryRecord {
                id: row.get(0)?,
                scope: row.get(1)?,
                kind: row.get(2)?,
                content: row.get(3)?,
                provenance: row.get(4)?,
                created_at: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Option<MemoryRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, scope, kind, content, provenance, created_at FROM memory WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(MemoryRecord {
                id: row.get(0)?,
                scope: row.get(1)?,
                kind: row.get(2)?,
                content: row.get(3)?,
                provenance: row.get(4)?,
                created_at: row.get(5)?,
            }))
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
            "UPDATE memory SET content = ?1 WHERE id = ?2",
            params![redact(content), id],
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
