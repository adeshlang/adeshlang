//! Structured multi-file change sets with preview, approval, apply, and rollback.

use crate::error::{AiError, Result};
use crate::fs_sandbox::FsSandbox;
use crate::patches::{FilePatch, PatchSet, apply_patch_set, rollback, unified_diff};
use crate::paths::AdiPaths;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalState {
    Proposed,
    Approved,
    Rejected,
    Applied,
    RolledBack,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileChange {
    pub path: String,
    pub original: String,
    pub proposed: String,
    pub diff: String,
    pub reason: String,
    pub original_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangeSet {
    pub id: String,
    pub task_id: String,
    pub agent_id: String,
    pub created_at: String,
    pub approval: ApprovalState,
    pub files: Vec<FileChange>,
}

impl ChangeSet {
    pub fn preview(&self) -> String {
        let mut out = format!(
            "change {} ({:?}) agent={} task={}\n",
            self.id, self.approval, self.agent_id, self.task_id
        );
        for file in &self.files {
            out.push_str(&format!(
                "# {} — {}\n{}\n",
                file.path, file.reason, file.diff
            ));
        }
        out
    }

    pub fn patch_set(&self) -> PatchSet {
        PatchSet {
            id: self.id.clone(),
            files: self
                .files
                .iter()
                .map(|file| FilePatch {
                    path: file.path.clone(),
                    original: file.original.clone(),
                    updated: file.proposed.clone(),
                })
                .collect(),
        }
    }
}

pub fn hash_text(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

pub fn change_path(paths: &AdiPaths, id: &str) -> Result<PathBuf> {
    crate::sessions::safe_id(id)?;
    Ok(paths.changes_dir.join(format!("{id}.json")))
}

pub fn save_change(paths: &AdiPaths, change: &ChangeSet) -> Result<()> {
    paths.ensure()?;
    std::fs::write(
        change_path(paths, &change.id)?,
        serde_json::to_vec_pretty(change)?,
    )?;
    Ok(())
}

pub fn load_change(paths: &AdiPaths, id: &str) -> Result<ChangeSet> {
    let path = change_path(paths, id)?;
    if !path.exists() {
        return Err(AiError::msg(format!("change `{id}` was not found")));
    }
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

pub fn list_changes(paths: &AdiPaths) -> Result<Vec<ChangeSet>> {
    paths.ensure()?;
    let mut out = Vec::new();
    if !paths.changes_dir.exists() {
        return Ok(out);
    }
    for entry in std::fs::read_dir(&paths.changes_dir)? {
        let path = entry?.path();
        if path.extension().and_then(|e| e.to_str()) == Some("json") {
            out.push(serde_json::from_slice(&std::fs::read(path)?)?);
        }
    }
    out.sort_by(|a, b| a.created_at.cmp(&b.created_at));
    Ok(out)
}

pub fn propose(
    paths: &AdiPaths,
    sandbox: &FsSandbox,
    agent_id: &str,
    task_id: &str,
    path: &str,
    proposed: &str,
    reason: &str,
) -> Result<ChangeSet> {
    let original = if sandbox.resolve(path)?.exists() {
        sandbox.read_file(path)?
    } else {
        String::new()
    };
    if original == proposed {
        return Err(AiError::msg("proposed content matches the current file"));
    }
    let change = ChangeSet {
        id: uuid::Uuid::new_v4().to_string(),
        task_id: task_id.to_string(),
        agent_id: agent_id.to_string(),
        created_at: Utc::now().to_rfc3339(),
        approval: ApprovalState::Proposed,
        files: vec![FileChange {
            path: path.to_string(),
            original: original.clone(),
            proposed: proposed.to_string(),
            diff: unified_diff(path, &original, proposed),
            reason: reason.to_string(),
            original_hash: hash_text(&original),
        }],
    };
    save_change(paths, &change)?;
    Ok(change)
}

pub fn approve(paths: &AdiPaths, id: &str) -> Result<ChangeSet> {
    let mut change = load_change(paths, id)?;
    if change.approval == ApprovalState::Rejected {
        return Err(AiError::msg("rejected changes cannot be approved"));
    }
    change.approval = ApprovalState::Approved;
    save_change(paths, &change)?;
    Ok(change)
}

pub fn reject(paths: &AdiPaths, id: &str) -> Result<ChangeSet> {
    let mut change = load_change(paths, id)?;
    if change.approval == ApprovalState::Applied {
        return Err(AiError::msg(
            "applied changes must be rolled back, not rejected",
        ));
    }
    change.approval = ApprovalState::Rejected;
    save_change(paths, &change)?;
    Ok(change)
}

pub fn apply(
    paths: &AdiPaths,
    sandbox: &FsSandbox,
    id: &str,
    assume_yes: bool,
) -> Result<ChangeSet> {
    if !assume_yes {
        return Err(AiError::ApprovalRequired(
            "applying a change set requires --yes".into(),
        ));
    }
    let mut change = load_change(paths, id)?;
    if change.approval == ApprovalState::Rejected {
        return Err(AiError::msg("rejected changes cannot be applied"));
    }
    if change.approval == ApprovalState::Applied {
        return Err(AiError::msg("change set is already applied"));
    }
    for file in &change.files {
        let current = if sandbox.resolve(&file.path)?.exists() {
            sandbox.read_file(&file.path).unwrap_or_default()
        } else {
            String::new()
        };
        if hash_text(&current) != file.original_hash {
            return Err(AiError::msg(format!(
                "conflict: `{}` changed since the proposal was created",
                file.path
            )));
        }
    }
    match apply_patch_set(sandbox, &change.patch_set()) {
        Ok(_) => {
            change.approval = ApprovalState::Applied;
            save_change(paths, &change)?;
            Ok(change)
        }
        Err(err) => {
            let _ = rollback(sandbox, &change.patch_set());
            Err(err)
        }
    }
}

pub fn rollback_change(
    paths: &AdiPaths,
    sandbox: &FsSandbox,
    id: &str,
    assume_yes: bool,
) -> Result<ChangeSet> {
    if !assume_yes {
        return Err(AiError::ApprovalRequired(
            "rolling back a change set requires --yes".into(),
        ));
    }
    let mut change = load_change(paths, id)?;
    if change.approval != ApprovalState::Applied {
        return Err(AiError::msg("only applied change sets can be rolled back"));
    }
    rollback(sandbox, &change.patch_set())?;
    change.approval = ApprovalState::RolledBack;
    save_change(paths, &change)?;
    Ok(change)
}

pub fn detect_conflicts(sandbox: &FsSandbox, change: &ChangeSet) -> Result<Vec<String>> {
    let mut conflicts = Vec::new();
    for file in &change.files {
        let current = if sandbox.resolve(&file.path)?.exists() {
            sandbox.read_file(&file.path).unwrap_or_default()
        } else {
            String::new()
        };
        if hash_text(&current) != file.original_hash {
            conflicts.push(file.path.clone());
        }
    }
    Ok(conflicts)
}
