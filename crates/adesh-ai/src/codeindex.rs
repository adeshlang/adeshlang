//! Incremental symbol, import, and call indexing from source text.

use crate::error::Result;
use crate::paths::AdiPaths;
use crate::schema;
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const INDEX_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct SymbolHit {
    pub name: String,
    pub kind: String,
    pub path: String,
    pub line: usize,
    pub signature: String,
}

pub struct CodeIndex {
    conn: Connection,
}

impl CodeIndex {
    pub fn open(paths: &AdiPaths) -> Result<Self> {
        paths.ensure()?;
        let conn = Connection::open(&paths.index_db)?;
        schema::migrate(&conn, INDEX_VERSION, |conn, version| {
            if version == 1 {
                conn.execute_batch(
                    "
                    CREATE TABLE IF NOT EXISTS files (
                        path TEXT PRIMARY KEY,
                        hash TEXT NOT NULL,
                        indexed_at TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS symbols (
                        name TEXT NOT NULL,
                        kind TEXT NOT NULL,
                        path TEXT NOT NULL,
                        line INTEGER NOT NULL,
                        signature TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS refs (
                        path TEXT NOT NULL,
                        caller TEXT NOT NULL,
                        callee TEXT NOT NULL,
                        line INTEGER NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS imports (
                        path TEXT NOT NULL,
                        target TEXT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS symbols_name ON symbols(name);
                    ",
                )?;
            }
            Ok(())
        })?;
        Ok(Self { conn })
    }

    pub fn index_tree(&self, root: &Path) -> Result<usize> {
        let mut updated = 0;
        if !root.exists() {
            return Ok(0);
        }
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if should_skip(path) {
                continue;
            }
            if let (Ok(canonical), Ok(root_c)) = (path.canonicalize(), root.canonicalize())
                && !canonical.starts_with(&root_c)
            {
                continue;
            }
            if self.index_file(path)? {
                updated += 1;
            }
        }
        Ok(updated)
    }

    pub fn index_file(&self, path: &Path) -> Result<bool> {
        let Ok(meta) = std::fs::metadata(path) else {
            return Ok(false);
        };
        if meta.len() > 1_000_000 {
            return Ok(false);
        }
        let Ok(text) = std::fs::read_to_string(path) else {
            return Ok(false);
        };
        let hash = hex_sha256(&text);
        let key = path.display().to_string();
        let existing: Option<String> = self
            .conn
            .query_row(
                "SELECT hash FROM files WHERE path = ?1",
                params![key],
                |row| row.get(0),
            )
            .ok();
        if existing.as_deref() == Some(hash.as_str()) {
            return Ok(false);
        }
        self.conn
            .execute("DELETE FROM symbols WHERE path = ?1", params![key])?;
        self.conn
            .execute("DELETE FROM refs WHERE path = ?1", params![key])?;
        self.conn
            .execute("DELETE FROM imports WHERE path = ?1", params![key])?;
        let parsed = parse_source(path, &text);
        for symbol in &parsed.symbols {
            self.conn.execute(
                "INSERT INTO symbols (name, kind, path, line, signature) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![symbol.name, symbol.kind, key, symbol.line as i64, symbol.signature],
            )?;
        }
        for (caller, callee, line) in &parsed.refs {
            self.conn.execute(
                "INSERT INTO refs (path, caller, callee, line) VALUES (?1, ?2, ?3, ?4)",
                params![key, caller, callee, *line as i64],
            )?;
        }
        for target in &parsed.imports {
            self.conn.execute(
                "INSERT INTO imports (path, target) VALUES (?1, ?2)",
                params![key, target],
            )?;
        }
        self.conn.execute(
            "INSERT OR REPLACE INTO files (path, hash, indexed_at) VALUES (?1, ?2, ?3)",
            params![key, hash, chrono::Utc::now().to_rfc3339()],
        )?;
        Ok(true)
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<SymbolHit>> {
        let tokens: Vec<String> = query
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
            .filter(|t| t.len() > 1)
            .map(|t| t.to_ascii_lowercase())
            .collect();
        let needle = if tokens.is_empty() {
            query.to_ascii_lowercase()
        } else {
            tokens[0].clone()
        };
        let like = format!("%{needle}%");
        let mut stmt = self.conn.prepare(
            "SELECT name, kind, path, line, signature FROM symbols
             WHERE lower(name) LIKE ?1 OR lower(signature) LIKE ?1 OR lower(path) LIKE ?1
             ORDER BY name LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![like, (limit.max(1) * 4) as i64], |row| {
            Ok(SymbolHit {
                name: row.get(0)?,
                kind: row.get(1)?,
                path: row.get(2)?,
                line: row.get::<_, i64>(3)? as usize,
                signature: row.get(4)?,
            })
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let hit = row?;
            if tokens.len() <= 1
                || tokens.iter().any(|token| {
                    hit.name.to_ascii_lowercase().contains(token)
                        || hit.signature.to_ascii_lowercase().contains(token)
                        || hit.path.to_ascii_lowercase().contains(token)
                })
            {
                hits.push(hit);
            }
            if hits.len() >= limit {
                break;
            }
        }
        Ok(hits)
    }

    pub fn deps(&self, path_substr: &str) -> Result<Vec<(String, String)>> {
        let like = format!("%{path_substr}%");
        let mut stmt = self
            .conn
            .prepare("SELECT path, target FROM imports WHERE path LIKE ?1 ORDER BY path, target")?;
        let rows = stmt.query_map(params![like], |row| Ok((row.get(0)?, row.get(1)?)))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn calls(&self, name: &str) -> Result<Vec<(String, String, String, usize)>> {
        let mut stmt = self.conn.prepare(
            "SELECT path, caller, callee, line FROM refs WHERE caller = ?1 OR callee = ?1 ORDER BY path, line",
        )?;
        let rows = stmt.query_map(params![name], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, i64>(3)? as usize,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn stats(&self) -> Result<(i64, i64, i64)> {
        let files: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))?;
        let symbols: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM symbols", [], |r| r.get(0))?;
        let refs: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM refs", [], |r| r.get(0))?;
        Ok((files, symbols, refs))
    }
}

struct ParsedFile {
    symbols: Vec<SymbolHit>,
    refs: Vec<(String, String, usize)>,
    imports: Vec<String>,
}

fn parse_source(path: &Path, text: &str) -> ParsedFile {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    match ext {
        "adesh" => parse_adesh(path, text),
        "rs" => parse_rust(path, text),
        _ => ParsedFile {
            symbols: Vec::new(),
            refs: Vec::new(),
            imports: Vec::new(),
        },
    }
}

fn parse_adesh(path: &Path, text: &str) -> ParsedFile {
    let mut symbols = Vec::new();
    let mut refs = Vec::new();
    let mut imports = Vec::new();
    let mut current = String::from("<file>");
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(name) = ident_after(trimmed, "fn ") {
            current = name.clone();
            symbols.push(symbol(path, "function", &name, idx + 1, trimmed));
        } else if let Some(name) = ident_after(trimmed, "class ") {
            current = name.clone();
            symbols.push(symbol(path, "class", &name, idx + 1, trimmed));
        } else if let Some(name) = ident_after(trimmed, "struct ") {
            current = name.clone();
            symbols.push(symbol(path, "struct", &name, idx + 1, trimmed));
        }
        if trimmed.starts_with("import ") {
            imports.push(trimmed.trim_end_matches(';').to_string());
        }
        for callee in callees(trimmed) {
            if callee != current {
                refs.push((current.clone(), callee, idx + 1));
            }
        }
    }
    ParsedFile {
        symbols,
        refs,
        imports,
    }
}

fn parse_rust(path: &Path, text: &str) -> ParsedFile {
    let mut symbols = Vec::new();
    let mut refs = Vec::new();
    let mut imports = Vec::new();
    let mut current = String::from("<file>");
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if let Some(name) = ident_after(trimmed, "fn ") {
            current = name.clone();
            symbols.push(symbol(path, "function", &name, idx + 1, trimmed));
        } else if let Some(name) = ident_after(trimmed, "struct ") {
            symbols.push(symbol(path, "struct", &name, idx + 1, trimmed));
        } else if let Some(name) = ident_after(trimmed, "enum ") {
            symbols.push(symbol(path, "enum", &name, idx + 1, trimmed));
        } else if let Some(name) = ident_after(trimmed, "trait ") {
            symbols.push(symbol(path, "trait", &name, idx + 1, trimmed));
        }
        if trimmed.starts_with("use ") || trimmed.starts_with("mod ") {
            imports.push(trimmed.trim_end_matches(';').to_string());
        }
        for callee in callees(trimmed) {
            refs.push((current.clone(), callee, idx + 1));
        }
    }
    ParsedFile {
        symbols,
        refs,
        imports,
    }
}

fn ident_after(line: &str, prefix: &str) -> Option<String> {
    let rest = line.strip_prefix(prefix)?;
    let name: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    if name.is_empty() { None } else { Some(name) }
}

fn callees(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_alphabetic() || chars[i] == '_' {
            let start = i;
            i += 1;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            if i < chars.len() && chars[i] == '(' {
                let name: String = chars[start..i].iter().collect();
                if !matches!(
                    name.as_str(),
                    "if" | "while" | "for" | "fn" | "return" | "print" | "match"
                ) {
                    out.push(name);
                }
            }
        } else {
            i += 1;
        }
    }
    out
}

fn symbol(path: &Path, kind: &str, name: &str, line: usize, signature: &str) -> SymbolHit {
    SymbolHit {
        name: name.to_string(),
        kind: kind.to_string(),
        path: path.display().to_string(),
        line,
        signature: signature.to_string(),
    }
}

fn should_skip(path: &Path) -> bool {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if !matches!(ext, "adesh" | "rs") {
        return true;
    }
    path.components().any(|c| {
        matches!(
            c.as_os_str().to_str(),
            Some("target" | ".git" | "node_modules" | "dist")
        )
    })
}

fn hex_sha256(text: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    hex::encode(hasher.finalize())
}

pub fn default_roots(project_root: &Path) -> Vec<PathBuf> {
    let mut roots = vec![project_root.to_path_buf()];
    let src = project_root.join("src");
    if src.exists() {
        roots.push(src);
    }
    roots
}
