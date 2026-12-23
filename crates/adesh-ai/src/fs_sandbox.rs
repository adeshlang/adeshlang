//! Workspace-confined filesystem access with revalidation at the point of use.

use crate::error::{AiError, Result};
use crate::permissions::{ApprovalDecision, PermissionLevel, PermissionProfile, decide};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};

const MAX_READ_BYTES: u64 = 2 * 1024 * 1024;
const MAX_WRITE_BYTES: u64 = 2 * 1024 * 1024;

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
        reject_unsafe_path_text(user_path)?;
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
        self.confine(&normalized, user_path)
    }

    fn confine(&self, normalized: &Path, user_path: &str) -> Result<PathBuf> {
        let canonical = if normalized.exists() {
            reject_escaping_symlink(normalized, &self.root, user_path)?;
            normalized.canonicalize()?
        } else if let Some(parent) = normalized.parent() {
            if parent.exists() {
                reject_escaping_symlink(parent, &self.root, user_path)?;
                parent.canonicalize()?.join(
                    normalized
                        .file_name()
                        .ok_or_else(|| AiError::PathEscape(user_path.to_string()))?,
                )
            } else {
                normalized.to_path_buf()
            }
        } else {
            normalized.to_path_buf()
        };
        if !canonical.starts_with(&self.root) {
            return Err(AiError::PathEscape(user_path.to_string()));
        }
        if is_sensitive(&canonical) {
            return Err(AiError::SensitivePath(user_path.to_string()));
        }
        Ok(canonical)
    }

    fn revalidate(&self, path: &Path, user_path: &str) -> Result<PathBuf> {
        let again = self.resolve(user_path)?;
        if again != path && path.exists() {
            let current = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
            if current != again {
                return Err(AiError::msg(format!(
                    "path `{user_path}` changed during the filesystem operation"
                )));
            }
        }
        if !again.starts_with(&self.root) {
            return Err(AiError::PathEscape(user_path.to_string()));
        }
        Ok(again)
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
        let resolved = self.revalidate(&resolved, path)?;
        let mut file = open_read(&resolved)?;
        verify_opened(&file, &self.root, path)?;
        let meta = file.metadata()?;
        if meta.len() > MAX_READ_BYTES {
            return Err(AiError::msg(format!(
                "file exceeds {MAX_READ_BYTES} byte read limit"
            )));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if bytes.contains(&0) {
            return Err(AiError::msg("binary files cannot be read as text"));
        }
        String::from_utf8(bytes).map_err(|_| AiError::msg("file is not valid UTF-8 text"))
    }

    pub fn write_file(&self, path: &str, contents: &str) -> Result<()> {
        self.authorize("write_file")?;
        self.write_authorized(path, contents, None)
    }

    pub fn write_file_if_hash(
        &self,
        path: &str,
        contents: &str,
        expected_hash: &str,
    ) -> Result<()> {
        self.authorize("write_file")?;
        self.write_authorized(path, contents, Some(expected_hash))
    }

    pub fn create_file(&self, path: &str, contents: &str) -> Result<()> {
        self.authorize("create_file")?;
        let resolved = self.resolve(path)?;
        if resolved.exists() {
            return Err(AiError::msg(format!("file already exists: {path}")));
        }
        self.write_authorized(path, contents, Some(&crate::changes::hash_text("")))
    }

    pub fn create_directory(&self, path: &str) -> Result<()> {
        self.authorize("create_directory")?;
        let resolved = self.resolve(path)?;
        let resolved = self.revalidate(&resolved, path)?;
        if resolved.exists() {
            return Err(AiError::msg(format!("path already exists: {path}")));
        }
        fs::create_dir(&resolved)?;
        let created = self.revalidate(&resolved, path)?;
        if !created.starts_with(&self.root) {
            let _ = fs::remove_dir(&created);
            return Err(AiError::PathEscape(path.to_string()));
        }
        Ok(())
    }

    fn write_authorized(
        &self,
        path: &str,
        contents: &str,
        expected_hash: Option<&str>,
    ) -> Result<()> {
        if contents.len() as u64 > MAX_WRITE_BYTES {
            return Err(AiError::msg(format!(
                "write exceeds {MAX_WRITE_BYTES} byte limit"
            )));
        }
        if contents.contains('\0') {
            return Err(AiError::msg("binary content cannot be written as text"));
        }
        let resolved = self.resolve(path)?;
        let resolved = self.revalidate(&resolved, path)?;
        if resolved.exists() {
            let meta = fs::symlink_metadata(&resolved)?;
            if meta.file_type().is_symlink() {
                return Err(AiError::PathEscape(path.to_string()));
            }
            if let Some(expected) = expected_hash {
                let current = self.read_existing_for_hash(&resolved, path)?;
                if crate::changes::hash_text(&current) != expected {
                    return Err(AiError::msg(format!(
                        "conflict: `{path}` changed since it was read"
                    )));
                }
            }
        } else if let Some(expected) = expected_hash
            && expected != crate::changes::hash_text("")
        {
            return Err(AiError::msg(format!(
                "conflict: `{path}` is missing but a prior hash was required"
            )));
        }
        if let Some(parent) = resolved.parent() {
            if !parent.starts_with(&self.root) {
                return Err(AiError::PathEscape(path.to_string()));
            }
            fs::create_dir_all(parent)?;
        }
        atomic_write(&resolved, contents.as_bytes())?;
        let written = self.revalidate(&resolved, path)?;
        if !written.starts_with(&self.root) {
            return Err(AiError::PathEscape(path.to_string()));
        }
        Ok(())
    }

    fn read_existing_for_hash(&self, resolved: &Path, user_path: &str) -> Result<String> {
        let mut file = open_read(resolved)?;
        verify_opened(&file, &self.root, user_path)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        String::from_utf8(bytes).map_err(|_| AiError::msg("file is not valid UTF-8 text"))
    }

    pub fn delete_file(&self, path: &str) -> Result<()> {
        self.authorize("delete_file")?;
        let resolved = self.resolve(path)?;
        let resolved = self.revalidate(&resolved, path)?;
        let meta = fs::symlink_metadata(&resolved)?;
        if meta.file_type().is_symlink() {
            return Err(AiError::PathEscape(path.to_string()));
        }
        fs::remove_file(&resolved)?;
        Ok(())
    }

    pub fn rename_file(&self, from: &str, to: &str) -> Result<()> {
        self.authorize("rename_file")?;
        let src = self.resolve(from)?;
        let src = self.revalidate(&src, from)?;
        let dst = self.resolve(to)?;
        if dst.exists() {
            return Err(AiError::msg(format!("destination already exists: {to}")));
        }
        let meta = fs::symlink_metadata(&src)?;
        if meta.file_type().is_symlink() {
            return Err(AiError::PathEscape(from.to_string()));
        }
        fs::rename(&src, &dst)?;
        let moved = self.resolve(to)?;
        if !moved.starts_with(&self.root) {
            return Err(AiError::PathEscape(to.to_string()));
        }
        Ok(())
    }

    pub fn list_directory(&self, path: &str) -> Result<Vec<String>> {
        self.authorize("list_directory")?;
        let resolved = self.resolve(path)?;
        let resolved = self.revalidate(&resolved, path)?;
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
        let resolved = self.revalidate(&resolved, path)?;
        let meta = fs::symlink_metadata(&resolved)?;
        Ok(format!(
            "path={} bytes={} dir={} symlink={}",
            resolved.display(),
            meta.len(),
            meta.is_dir(),
            meta.file_type().is_symlink()
        ))
    }

    pub fn search_files(&self, pattern: &str) -> Result<Vec<String>> {
        self.authorize("search_files")?;
        let needle = pattern.to_ascii_lowercase();
        let mut hits = Vec::new();
        for entry in walkdir::WalkDir::new(&self.root)
            .follow_links(false)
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
            .follow_links(false)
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
            let Ok(rel) = path.strip_prefix(&self.root) else {
                continue;
            };
            let rel_text = rel.display().to_string();
            match self.read_file(&rel_text) {
                Ok(text) if text.contains(needle) => hits.push(rel_text),
                Ok(_) | Err(_) => {}
            }
            if hits.len() >= 100 {
                break;
            }
        }
        Ok(hits)
    }

    fn confined_file(&self, path: &Path) -> bool {
        let Ok(meta) = fs::symlink_metadata(path) else {
            return false;
        };
        if meta.file_type().is_symlink() {
            return false;
        }
        let Ok(canonical) = path.canonicalize() else {
            return false;
        };
        canonical.starts_with(&self.root)
    }
}

fn reject_unsafe_path_text(user_path: &str) -> Result<()> {
    if user_path.contains('\0') {
        return Err(AiError::PathEscape(user_path.to_string()));
    }
    let lowered = user_path.to_ascii_lowercase();
    if lowered.contains("%2e")
        || lowered.contains("%2f")
        || lowered.contains("%5c")
        || lowered.contains("%00")
        || user_path.contains('\\')
    {
        return Err(AiError::PathEscape(user_path.to_string()));
    }
    Ok(())
}

fn reject_escaping_symlink(path: &Path, root: &Path, user_path: &str) -> Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        let target = path.canonicalize()?;
        if !target.starts_with(root) {
            return Err(AiError::PathEscape(user_path.to_string()));
        }
    }
    Ok(())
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
    let sensitive_name = matches!(
        name.as_str(),
        ".env"
            | ".env.local"
            | ".env.production"
            | "credentials"
            | "credentials.json"
            | "id_rsa"
            | "id_ed25519"
            | "id_ecdsa"
            | ".npmrc"
            | ".pypirc"
            | "secrets.json"
            | "token"
            | "tokens.json"
    ) || name.starts_with(".env.")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx");
    sensitive_name
        || path.components().any(|c| {
            c.as_os_str()
                .to_str()
                .map(|s| {
                    let s = s.to_ascii_lowercase();
                    s == ".ssh" || s == "credentials" || s == ".gnupg"
                })
                .unwrap_or(false)
        })
}

fn open_read(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(o_nofollow());
    }
    options.open(path).map_err(Into::into)
}

fn verify_opened(file: &File, root: &Path, user_path: &str) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        let link = format!("/proc/self/fd/{}", file.as_raw_fd());
        if let Ok(opened) = fs::read_link(link) {
            let opened = if opened.is_absolute() {
                opened
            } else {
                root.join(opened)
            };
            if !opened.starts_with(root) {
                return Err(AiError::PathEscape(user_path.to_string()));
            }
        }
    }
    let _ = (file, root, user_path);
    Ok(())
}

#[cfg(unix)]
fn o_nofollow() -> i32 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        0o400000
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        0x0100
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios"
    )))]
    {
        0
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| AiError::msg("write path has no parent directory"))?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = parent.join(format!(
        ".{name}.adi-{}-{}.tmp",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let write_result = (|| -> Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

pub fn permission_denied_outside() -> PermissionLevel {
    PermissionLevel::Deny
}
