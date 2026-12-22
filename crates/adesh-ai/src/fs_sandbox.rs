//! Workspace-confined filesystem access.

use crate::error::{AiError, Result};
use crate::permissions::{ApprovalDecision, PermissionLevel, PermissionProfile, decide};
use std::fs;
use std::path::{Component, Path, PathBuf};

const MAX_READ_BYTES: u64 = 2 * 1024 * 1024;

pub struct FsSandbox {
    root: PathBuf,
    permissions: PermissionProfile,
    interactive: bool,
    assume_yes: bool,
}

impl FsSandbox {
    pub fn new(
        root: PathBuf,
        permissions: PermissionProfile,
        interactive: bool,
        assume_yes: bool,
    ) -> Result<Self> {
        let root = root.canonicalize().unwrap_or(root);
        Ok(Self {
            root,
            permissions,
            interactive,
            assume_yes,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn resolve(&self, user_path: &str) -> Result<PathBuf> {
        if user_path.contains('\0') {
            return Err(AiError::PathEscape(user_path.to_string()));
        }
        let raw = PathBuf::from(user_path);
        let joined = if raw.is_absolute() {
            raw
        } else {
            self.root.join(raw)
        };
        let normalized = normalize(&joined);
        if is_sensitive(&normalized) {
            return Err(AiError::SensitivePath(user_path.to_string()));
        }
        let canonical = if normalized.exists() {
            normalized.canonicalize()?
        } else if let Some(parent) = normalized.parent() {
            if parent.exists() {
                parent.canonicalize()?.join(
                    normalized
                        .file_name()
                        .ok_or_else(|| AiError::PathEscape(user_path.to_string()))?,
                )
            } else {
                normalized.clone()
            }
        } else {
            normalized.clone()
        };
        if !canonical.starts_with(&self.root) {
            return Err(AiError::PathEscape(user_path.to_string()));
        }
        if canonical.exists() {
            let meta = fs::symlink_metadata(&canonical)?;
            if meta.file_type().is_symlink() {
                let target = canonical.canonicalize()?;
                if !target.starts_with(&self.root) {
                    return Err(AiError::PathEscape(user_path.to_string()));
                }
            }
        }
        Ok(canonical)
    }

    fn authorize(&self, operation: &str) -> Result<()> {
        match decide(
            self.permissions.level_for(operation),
            self.interactive,
            self.assume_yes,
        ) {
            ApprovalDecision::Granted => Ok(()),
            ApprovalDecision::Denied => Err(AiError::Permission(format!(
                "`{operation}` is denied by policy"
            ))),
            ApprovalDecision::Required => Err(AiError::ApprovalRequired(format!(
                "`{operation}` requires approval; re-run with --yes in a trusted session"
            ))),
        }
    }

    pub fn read_file(&self, path: &str) -> Result<String> {
        self.authorize("read_file")?;
        let resolved = self.resolve(path)?;
        let meta = fs::metadata(&resolved)?;
        if meta.len() > MAX_READ_BYTES {
            return Err(AiError::msg(format!(
                "file exceeds {MAX_READ_BYTES} byte read limit"
            )));
        }
        let bytes = fs::read(&resolved)?;
        if bytes.contains(&0) {
            return Err(AiError::msg("binary files cannot be read as text"));
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub fn write_file(&self, path: &str, contents: &str) -> Result<()> {
        self.authorize("write_file")?;
        let resolved = self.resolve(path)?;
        if let Some(parent) = resolved.parent() {
            fs::create_dir_all(parent)?;
        }
        atomic_write(&resolved, contents.as_bytes())
    }

    pub fn create_file(&self, path: &str, contents: &str) -> Result<()> {
        self.authorize("create_file")?;
        let resolved = self.resolve(path)?;
        if resolved.exists() {
            return Err(AiError::msg(format!("file already exists: {path}")));
        }
        self.write_file(path, contents)
    }

    pub fn delete_file(&self, path: &str) -> Result<()> {
        self.authorize("delete_file")?;
        let resolved = self.resolve(path)?;
        fs::remove_file(resolved)?;
        Ok(())
    }

    pub fn rename_file(&self, from: &str, to: &str) -> Result<()> {
        self.authorize("rename_file")?;
        let src = self.resolve(from)?;
        let dst = self.resolve(to)?;
        fs::rename(src, dst)?;
        Ok(())
    }

    pub fn list_directory(&self, path: &str) -> Result<Vec<String>> {
        self.authorize("list_directory")?;
        let resolved = self.resolve(path)?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(resolved)? {
            let entry = entry?;
            entries.push(entry.file_name().to_string_lossy().into_owned());
        }
        entries.sort();
        Ok(entries)
    }

    pub fn file_metadata(&self, path: &str) -> Result<String> {
        self.authorize("file_metadata")?;
        let resolved = self.resolve(path)?;
        let meta = fs::metadata(&resolved)?;
        Ok(format!(
            "path={} bytes={} dir={}",
            resolved.display(),
            meta.len(),
            meta.is_dir()
        ))
    }

    pub fn search_files(&self, pattern: &str) -> Result<Vec<String>> {
        self.authorize("search_files")?;
        let needle = pattern.to_ascii_lowercase();
        let mut hits = Vec::new();
        for entry in walkdir::WalkDir::new(&self.root)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if is_sensitive(path) || !self.confined_file(path) {
                continue;
            }
            if let Ok(rel) = path.strip_prefix(&self.root) {
                let name = rel.display().to_string();
                if needle.is_empty() || name.to_ascii_lowercase().contains(&needle) {
                    hits.push(name);
                }
            }
            if hits.len() >= 100 {
                break;
            }
        }
        Ok(hits)
    }

    pub fn search_content(&self, needle: &str) -> Result<Vec<String>> {
        self.authorize("search_content")?;
        let mut hits = Vec::new();
        for entry in walkdir::WalkDir::new(&self.root)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.path();
            if is_sensitive(path) || !self.confined_file(path) {
                continue;
            }
            if let Ok(text) = fs::read_to_string(path)
                && text.contains(needle)
                && let Ok(rel) = path.strip_prefix(&self.root)
            {
                hits.push(rel.display().to_string());
            }
            if hits.len() >= 100 {
                break;
            }
        }
        Ok(hits)
    }

    fn confined_file(&self, path: &Path) -> bool {
        let Ok(canonical) = path.canonicalize() else {
            return false;
        };
        canonical.starts_with(&self.root)
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn is_sensitive(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        name.as_str(),
        ".env"
            | ".env.local"
            | "credentials"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | ".npmrc"
            | ".pypirc"
    ) || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || path.components().any(|c| {
            c.as_os_str()
                .to_str()
                .map(|s| s == ".ssh" || s == "credentials")
                .unwrap_or(false)
        })
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("adi-tmp");
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn permission_denied_outside() -> PermissionLevel {
    PermissionLevel::Deny
}
