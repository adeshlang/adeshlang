//! Hybrid keyword + vector retrieval over a local SQLite index.

use crate::embeddings::{cosine, decode_vec, embed_local, encode_vec};
use crate::error::Result;
use crate::paths::AdiPaths;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RagHit {
    pub source: String,
    pub snippet: String,
    pub score: f32,
}

pub struct RagIndex {
    conn: Connection,
}

impl RagIndex {
    pub fn open(paths: &AdiPaths) -> Result<Self> {
        paths.ensure()?;
        let conn = Connection::open(&paths.rag_db)?;
        conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS chunks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                source TEXT NOT NULL,
                hash TEXT NOT NULL,
                text TEXT NOT NULL,
                embedding BLOB NOT NULL,
                UNIQUE(source, hash)
            );
            ",
        )?;
        Ok(Self { conn })
    }

    pub fn index_text(&self, source: &str, text: &str) -> Result<usize> {
        let mut inserted = 0;
        for chunk in chunk_text(source, text) {
            let hash = hex_sha256(&chunk);
            let embedding = encode_vec(&embed_local(&chunk));
            let changed = self.conn.execute(
                "INSERT OR IGNORE INTO chunks (source, hash, text, embedding) VALUES (?1, ?2, ?3, ?4)",
                params![source, hash, chunk, embedding],
            )?;
            inserted += changed;
        }
        Ok(inserted)
    }

    pub fn index_path(&self, path: &Path) -> Result<usize> {
        if !path.exists() {
            return Ok(0);
        }
        let mut total = 0;
        if path.is_file() {
            if let Ok(text) = std::fs::read_to_string(path) {
                total += self.index_text(&path.display().to_string(), &text)?;
            }
            return Ok(total);
        }
        for entry in walkdir::WalkDir::new(path)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let p = entry.path();
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !matches!(ext, "md" | "adesh" | "txt" | "toml" | "rs") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(p) {
                total += self.index_text(&p.display().to_string(), &text)?;
            }
        }
        Ok(total)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<RagHit>> {
        let qvec = embed_local(query);
        let mut stmt = self
            .conn
            .prepare("SELECT source, text, embedding FROM chunks")?;
        let rows = stmt.query_map([], |row| {
            let source: String = row.get(0)?;
            let text: String = row.get(1)?;
            let blob: Vec<u8> = row.get(2)?;
            Ok((source, text, blob))
        })?;
        let query_lc = query.to_ascii_lowercase();
        let mut hits = Vec::new();
        for row in rows {
            let (source, text, blob) = row?;
            let vec = decode_vec(&blob);
            let semantic = cosine(&qvec, &vec);
            let keyword = keyword_score(&query_lc, &text.to_ascii_lowercase());
            let score = 0.65 * semantic + 0.35 * keyword;
            if score > 0.05 {
                hits.push(RagHit {
                    source,
                    snippet: snippet(&text),
                    score,
                });
            }
        }
        hits.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        hits.truncate(limit);
        Ok(hits)
    }

    pub fn stats(&self) -> Result<(i64, i64)> {
        let chunks: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))?;
        let sources: i64 =
            self.conn
                .query_row("SELECT COUNT(DISTINCT source) FROM chunks", [], |r| {
                    r.get(0)
                })?;
        Ok((sources, chunks))
    }

    pub fn rebuild(&self) -> Result<()> {
        self.conn.execute("DELETE FROM chunks", [])?;
        Ok(())
    }
}

fn chunk_text(source: &str, text: &str) -> Vec<String> {
    if source.ends_with(".adesh") {
        return chunk_adesh(text);
    }
    text.split("\n\n")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(1200).collect())
        .collect()
}

fn chunk_adesh(text: &str) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if (trimmed.starts_with("fn ")
            || trimmed.starts_with("class ")
            || trimmed.starts_with("struct "))
            && !current.trim().is_empty()
        {
            chunks.push(current.trim().to_string());
            current.clear();
        }
        current.push_str(line);
        current.push('\n');
        if current.len() > 1600 {
            chunks.push(current.trim().to_string());
            current.clear();
        }
    }
    if !current.trim().is_empty() {
        chunks.push(current.trim().to_string());
    }
    chunks
}

fn keyword_score(query: &str, text: &str) -> f32 {
    let tokens: Vec<&str> = query.split_whitespace().filter(|t| t.len() > 2).collect();
    if tokens.is_empty() {
        return 0.0;
    }
    let hits = tokens.iter().filter(|t| text.contains(*t)).count();
    hits as f32 / tokens.len() as f32
}

fn snippet(text: &str) -> String {
    text.chars().take(280).collect()
}

fn hex_sha256(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}
