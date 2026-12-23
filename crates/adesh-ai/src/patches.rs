//! Unified-diff patch engine with preview and rollback.

use crate::error::{AiError, Result};
use crate::fs_sandbox::FsSandbox;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilePatch {
    pub path: String,
    pub original: String,
    pub updated: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatchSet {
    pub id: String,
    pub files: Vec<FilePatch>,
}

impl PatchSet {
    pub fn preview(&self) -> String {
        let mut out = String::new();
        for file in &self.files {
            out.push_str(&unified_diff(&file.path, &file.original, &file.updated));
            out.push('\n');
        }
        out
    }
}

pub fn unified_diff(path: &str, original: &str, updated: &str) -> String {
    let mut out = format!("--- a/{path}\n+++ b/{path}\n");
    let old: Vec<&str> = original.lines().collect();
    let new: Vec<&str> = updated.lines().collect();
    let max = old.len().max(new.len());
    out.push_str(&format!("@@ -1,{} +1,{} @@\n", old.len(), new.len()));
    for i in 0..max {
        match (old.get(i), new.get(i)) {
            (Some(a), Some(b)) if a == b => {
                out.push(' ');
                out.push_str(a);
                out.push('\n');
            }
            (Some(a), Some(b)) => {
                out.push('-');
                out.push_str(a);
                out.push('\n');
                out.push('+');
                out.push_str(b);
                out.push('\n');
            }
            (Some(a), None) => {
                out.push('-');
                out.push_str(a);
                out.push('\n');
            }
            (None, Some(b)) => {
                out.push('+');
                out.push_str(b);
                out.push('\n');
            }
            (None, None) => {}
        }
    }
    out
}

pub fn apply_patch_set(sandbox: &FsSandbox, patch: &PatchSet) -> Result<Vec<PathBuf>> {
    let mut written = Vec::new();
    for file in &patch.files {
        let exists = sandbox.resolve(&file.path)?.exists();
        let current = if exists {
            sandbox.read_file(&file.path)?
        } else {
            String::new()
        };
        if current != file.original {
            return Err(AiError::msg(format!(
                "conflict: `{}` changed since the patch was generated",
                file.path
            )));
        }
        if exists {
            sandbox.write_file_if_hash(
                &file.path,
                &file.updated,
                &crate::changes::hash_text(&file.original),
            )?;
        } else {
            sandbox.create_file(&file.path, &file.updated)?;
        }
        written.push(PathBuf::from(&file.path));
    }
    Ok(written)
}

pub fn rollback(sandbox: &FsSandbox, patch: &PatchSet) -> Result<()> {
    for file in patch.files.iter().rev() {
        if file.original.is_empty() && !file.updated.is_empty() {
            if sandbox.resolve(&file.path)?.exists() {
                sandbox.delete_file(&file.path)?;
            }
        } else if sandbox.resolve(&file.path)?.exists() {
            sandbox.write_file(&file.path, &file.original)?;
        } else {
            sandbox.create_file(&file.path, &file.original)?;
        }
    }
    Ok(())
}

pub fn extract_code_block(text: &str) -> Option<String> {
    let start = text.find("```")?;
    let rest = &text[start + 3..];
    let rest = rest
        .strip_prefix("adesh")
        .or_else(|| rest.strip_prefix("rust"))
        .unwrap_or(rest);
    let rest = rest.strip_prefix('\n').unwrap_or(rest);
    let end = rest.find("```")?;
    Some(rest[..end].trim_end().to_string())
}
