use crate::{
    StudioError, StudioResult,
    contracts::{DocumentSnapshot, Entry, EntryPage, MAX_DOCUMENT_BYTES, RunMode, SearchMatch, WorkspaceInfo},
    fingerprint,
    storage::Storage,
};
use cap_std::fs::{Dir, OpenOptions};
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::{Component, Path, PathBuf},
};

struct Document {
    snapshot: DocumentSnapshot,
    disk_fingerprint: String,
}

pub struct Workspace {
    id: String,
    root: PathBuf,
    identity: same_file::Handle,
    directory: Dir,
    trusted: bool,
    trust_decided: bool,
    entries: HashMap<String, PathBuf>,
    entry_ids: HashMap<PathBuf, String>,
    documents: HashMap<String, Document>,
}

impl Workspace {
    pub fn open(root: &Path, storage: &Storage) -> StudioResult<Self> {
        let root = root.canonicalize()?;
        let directory = Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        let identity = same_file::Handle::from_path(&root)?;
        let name = root.file_name().unwrap_or(root.as_os_str()).to_string_lossy().to_string();
        let id = storage.remember_workspace(root.to_string_lossy().into(), name)?;
        let decision = storage.trust_decision(id.clone())?;
        Ok(Self { id, root, identity, directory, trusted: decision.unwrap_or(false), trust_decided: decision.is_some(), entries: HashMap::new(), entry_ids: HashMap::new(), documents: HashMap::new() })
    }

    pub fn info(&self) -> WorkspaceInfo {
        WorkspaceInfo {
            workspace_id: self.id.clone(),
            name: self.root.file_name().unwrap_or(self.root.as_os_str()).to_string_lossy().into(),
            root: self.root.to_string_lossy().into(),
            trusted: self.trusted,
            trust_decided: self.trust_decided,
        }
    }

    pub fn root(&self) -> &Path { &self.root }

    pub fn revalidate(&self) -> StudioResult<()> {
        if same_file::Handle::from_path(&self.root)? != self.identity {
            return Err(StudioError::new("workspace_changed", "The workspace directory was replaced. Reopen it before continuing."));
        }
        Ok(())
    }

    pub fn set_trust(&mut self, trusted: bool, storage: &Storage) -> StudioResult<()> {
        self.revalidate()?;
        storage.set_trust_decision(self.id.clone(), trusted)?;
        self.trusted = trusted;
        self.trust_decided = true;
        Ok(())
    }

    pub fn validate_name(name: &str) -> StudioResult<()> {
        let stem = name.split('.').next().unwrap_or("").to_ascii_uppercase();
        if name.is_empty() || name.len() > 240 || name.ends_with(['.', ' ']) || name == "." || name == ".."
            || name.chars().any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
            || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && matches!(stem.as_bytes()[3], b'1'..=b'9')) {
            return Err(StudioError::new("invalid_name", "Use a single file name without reserved names, separators, trailing dots, or trailing spaces."));
        }
        Ok(())
    }

    pub fn create_entry(&mut self, directory: &str, name: &str, is_directory: bool) -> StudioResult<Entry> {
        Self::validate_name(name)?;
        let relative = Self::relative(directory)?;
        let parent = self.safe_directory(&relative)?;
        if is_directory { parent.create_dir(name)?; }
        else { parent.open_with(name, OpenOptions::new().write(true).create_new(true))?.sync_all()?; }
        let mut entry = self.entry_for(&relative.join(name));
        entry.is_directory = is_directory;
        Ok(entry)
    }

    fn mutation_target(&self, entry_id: &str, storage: &Storage) -> StudioResult<PathBuf> {
        let path = self.entries.get(entry_id).ok_or_else(|| StudioError::new("not_found", "Refresh Explorer and select the entry again."))?.clone();
        let parent = self.safe_directory(path.parent().unwrap_or(Path::new("")))?;
        if parent.symlink_metadata(path.file_name().ok_or_else(|| StudioError::new("invalid_request", "The workspace root cannot be changed."))?)?.file_type().is_symlink() {
            return Err(StudioError::new("path_outside_root", "Linked entries cannot be changed."));
        }
        if self.documents.values().any(|d| Path::new(&d.snapshot.relative_path).starts_with(&path)
            && (d.snapshot.version != d.snapshot.saved_version || d.snapshot.recovery_text.is_some())) {
            return Err(StudioError::new("unsaved_changes", "Save or discard edits and resolve recovery in this entry before changing it."));
        }
        storage.check_entry_recovery(self.id.clone(), path.to_string_lossy().replace('\\', "/"))?;
        Ok(path)
    }

    pub fn rename_entry(&mut self, entry_id: &str, name: &str, storage: &Storage) -> StudioResult<Entry> {
        Self::validate_name(name)?;
        let source = self.mutation_target(entry_id, storage)?;
        let parent = self.safe_directory(source.parent().unwrap_or(Path::new("")))?;
        let target = source.with_file_name(name);
        if source != target {
            match parent.symlink_metadata(name) {
                Ok(_) => return Err(StudioError::new("already_exists", "An entry with that name already exists. Case-only renames require an intermediate name.")),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
                Err(error) => return Err(error.into()),
            }
            parent.rename(source.file_name().expect("entry name"), &parent, name)?;
            if let Err(error) = storage.rename_entry(self.id.clone(), source.to_string_lossy().replace('\\', "/"), target.to_string_lossy().replace('\\', "/")) {
                parent.rename(name, &parent, source.file_name().expect("entry name"))
                    .map_err(|_| StudioError::new("storage_error", "Rename metadata failed and rollback failed. Reopen the folder to inspect disk state; recovery has not been deleted."))?;
                return Err(error);
            }
            for path in self.entries.values_mut() {
                if let Ok(suffix) = path.strip_prefix(&source) { *path = target.join(suffix); }
            }
            self.entry_ids = self.entries.iter().map(|(id, path)| (path.clone(), id.clone())).collect();
            for document in self.documents.values_mut() {
                if let Ok(suffix) = Path::new(&document.snapshot.relative_path).strip_prefix(&source) {
                    document.snapshot.relative_path = target.join(suffix).to_string_lossy().replace('\\', "/");
                }
            }
        }
        let is_directory = parent.symlink_metadata(name)?.is_dir();
        let mut entry = self.entry_for(&target);
        entry.is_directory = is_directory;
        Ok(entry)
    }

    pub fn delete_entry(&mut self, entry_id: &str, storage: &Storage) -> StudioResult<()> {
        let path = self.mutation_target(entry_id, storage)?;
        crate::recycle::recycle(&self.root.join(&path))?;
        self.documents.retain(|_, document| !Path::new(&document.snapshot.relative_path).starts_with(&path));
        self.entries.retain(|_, entry| !entry.starts_with(&path));
        self.entry_ids.retain(|entry, _| !entry.starts_with(&path));
        Ok(())
    }

    pub fn require_trust(&self) -> StudioResult<()> {
        self.revalidate()?;
        if !self.trusted {
            return Err(StudioError::new("unauthorized", "Trust this workspace before starting tools or executing code."));
        }
        Ok(())
    }

    fn relative(path: &str) -> StudioResult<PathBuf> {
        if path.contains(['\\', ':', '\0']) {
            return Err(StudioError::new("path_outside_root", "Use a workspace-relative path."));
        }
        let path = PathBuf::from(path);
        if path.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(StudioError::new("path_outside_root", "Path is outside the granted workspace."));
        }
        Ok(path)
    }

    fn safe_directory(&self, relative: &Path) -> StudioResult<Dir> {
        self.revalidate()?;
        let mut current = self.directory.try_clone()?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(StudioError::new("path_outside_root", "Invalid directory."));
            };
            if current.symlink_metadata(name)?.file_type().is_symlink() {
                return Err(StudioError::new("path_outside_root", "Linked directories are not followed."));
            }
            current = current.open_dir(name)?;
        }
        Ok(current)
    }

    pub fn list(&mut self, directory: &str, offset: usize) -> StudioResult<EntryPage> {
        let relative = Self::relative(directory)?;
        let dir = self.safe_directory(&relative)?;
        let mut found = Vec::new();
        for item in dir.entries()? {
            let item = item?;
            if found.len() >= 10_000 {
                return Err(StudioError::new("resource_limit", "This directory exceeds the initial 10,000-entry listing limit. Open a narrower project folder."));
            }
            let kind = item.file_type()?;
            if kind.is_symlink() || (!kind.is_dir() && !kind.is_file()) { continue; }
            let Some(name) = item.file_name().to_str().map(str::to_string) else { continue; };
            if matches!(name.as_str(), ".git" | "node_modules" | "target" | ".adesh_cache" | ".adl") { continue; }
            found.push((name, kind.is_dir()));
        }
        found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase())).then_with(|| a.0.cmp(&b.0)));
        let next_offset = (offset.saturating_add(200) < found.len()).then_some(offset.saturating_add(200));
        let mut entries = Vec::new();
        for (name, is_directory) in found.into_iter().skip(offset).take(200) {
            let path = relative.join(&name);
            let id = self.entry_ids.entry(path.clone()).or_insert_with(|| uuid::Uuid::new_v4().to_string()).clone();
            self.entries.insert(id.clone(), path.clone());
            entries.push(Entry { entry_id: id, name, relative_path: path.to_string_lossy().replace('\\', "/"), is_directory });
        }
        Ok(EntryPage { entries, next_offset })
    }

    fn walk_files(&mut self, mut visit: impl FnMut(&mut Self, &Path) -> StudioResult<bool>) -> StudioResult<()> {
        let mut stack = vec![PathBuf::new()];
        let mut seen = 0usize;
        while let Some(relative) = stack.pop() {
            let Ok(dir) = self.safe_directory(&relative) else { continue; };
            let mut children = Vec::new();
            for item in dir.entries()? {
                let Ok(item) = item else { continue; };
                seen += 1;
                if seen > 50_000 { return Ok(()); }
                let Ok(kind) = item.file_type() else { continue; };
                if kind.is_symlink() { continue; }
                let Some(name) = item.file_name().to_str().map(str::to_string) else { continue; };
                if matches!(name.as_str(), ".git" | "node_modules" | "target" | ".adesh_cache" | ".adl" | "dist") { continue; }
                children.push((relative.join(&name), kind.is_dir(), kind.is_file()));
            }
            children.sort_by(|a, b| b.0.cmp(&a.0));
            for (path, is_dir, is_file) in children {
                if is_dir && path.components().count() < 32 { stack.push(path); }
                else if is_file && !visit(self, &path)? { return Ok(()); }
            }
        }
        Ok(())
    }

    fn entry_for(&mut self, path: &Path) -> Entry {
        let id = self.entry_ids.entry(path.to_path_buf()).or_insert_with(|| uuid::Uuid::new_v4().to_string()).clone();
        self.entries.insert(id.clone(), path.to_path_buf());
        Entry {
            entry_id: id,
            name: path.file_name().map(|n| n.to_string_lossy().into()).unwrap_or_default(),
            relative_path: path.to_string_lossy().replace('\\', "/"),
            is_directory: false,
        }
    }

    /// Fuzzy file lookup: every query character must appear in order in the path.
    pub fn find_files(&mut self, query: &str) -> StudioResult<Vec<Entry>> {
        if query.len() > 256 { return Err(StudioError::new("invalid_request", "Search text is limited to 256 characters.")); }
        let needle: Vec<char> = query.to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
        let mut scored = Vec::new();
        self.walk_files(|_, path| {
            let text = path.to_string_lossy().replace('\\', "/").to_lowercase();
            if let Some(score) = fuzzy_score(&text, &needle) { scored.push((score, path.to_path_buf())); }
            Ok(scored.len() < 5_000)
        })?;
        scored.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Ok(scored.into_iter().take(100).map(|(_, path)| self.entry_for(&path)).collect())
    }

    pub fn search_text(&mut self, query: &str, case_sensitive: bool) -> StudioResult<(Vec<SearchMatch>, bool)> {
        if query.is_empty() || query.len() > 256 { return Err(StudioError::new("invalid_request", "Search text must be 1–256 characters.")); }
        let needle = if case_sensitive { query.to_string() } else { query.to_lowercase() };
        let mut matches = Vec::new();
        let mut files = 0usize;
        let mut truncated = false;
        self.walk_files(|this, path| {
            files += 1;
            if files > 5_000 { truncated = true; return Ok(false); }
            let Ok(bytes) = this.read_file(path) else { return Ok(true); };
            let Ok(text) = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)) else { return Ok(true); };
            if text.contains('\0') { return Ok(true); }
            let mut entry = None;
            for (index, line) in text.lines().enumerate() {
                let haystack = if case_sensitive { line.to_string() } else { line.to_lowercase() };
                let Some(byte) = haystack.find(&needle) else { continue; };
                // Lowercasing can change byte offsets; fall back to the line start for such lines.
                let byte = if haystack.len() == line.len() && line.is_char_boundary(byte) { byte } else { 0 };
                let entry: Entry = entry.get_or_insert_with(|| this.entry_for(path)).clone();
                let preview: String = line.trim_end().chars().take(240).collect();
                matches.push(SearchMatch {
                    entry_id: entry.entry_id, relative_path: entry.relative_path,
                    line: index as u32, character: line[..byte].encode_utf16().count() as u32,
                    length: query.encode_utf16().count() as u32, preview,
                });
                if matches.len() >= 1_000 { truncated = true; return Ok(false); }
            }
            Ok(true)
        })?;
        Ok((matches, truncated))
    }

    fn read_file(&self, relative: &Path) -> StudioResult<Vec<u8>> {
        let parent = self.safe_directory(relative.parent().unwrap_or(Path::new("")))?;
        let name = relative.file_name().ok_or_else(|| StudioError::new("invalid_request", "Select a file."))?;
        if parent.symlink_metadata(name)?.file_type().is_symlink() {
            return Err(StudioError::new("path_outside_root", "Linked files are not followed."));
        }
        let file = parent.open(name)?;
        if !file.metadata()?.is_file() {
            return Err(StudioError::new("invalid_request", "Select a regular file."));
        }
        let mut bytes = Vec::new();
        file.take(MAX_DOCUMENT_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        if bytes.len() > MAX_DOCUMENT_BYTES {
            return Err(StudioError::new("file_too_large", "The initial editor limit is 2 MiB per file."));
        }
        Ok(bytes)
    }

    pub fn open_document(&mut self, entry_id: &str, storage: &Storage) -> StudioResult<DocumentSnapshot> {
        let relative = self.entries.get(entry_id).ok_or_else(|| StudioError::new("not_found", "File entry is no longer available. Refresh Explorer."))?.clone();
        self.open_relative_internal(relative, storage)
    }

    pub fn open_relative(&mut self, relative_path: &str, storage: &Storage) -> StudioResult<DocumentSnapshot> {
        let relative = Self::relative(relative_path)?;
        let _ = self.entry_for(&relative);
        self.open_relative_internal(relative, storage)
    }

    /// The absolute path of a file that need not exist any more.
    pub fn source_path(&self, relative_path: &str) -> StudioResult<PathBuf> {
        Ok(self.root.join(Self::relative(relative_path)?))
    }

    pub fn folder_path(&self, relative_folder: &str) -> StudioResult<(PathBuf, String)> {
        let trimmed = relative_folder.trim().replace('\\', "/");
        if trimmed.is_empty() || trimmed == "." {
            return Ok((self.root.clone(), String::new()));
        }
        let relative = Self::relative(&trimmed)?;
        let parent = self.safe_directory(relative.parent().unwrap_or(Path::new("")))?;
        let name = relative.file_name().ok_or_else(|| StudioError::new("invalid_request", "Select a folder."))?;
        let meta = parent.symlink_metadata(name)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(StudioError::new("path_outside_root", "Select a regular folder inside the workspace."));
        }
        Ok((self.root.join(&relative), relative.to_string_lossy().replace('\\', "/")))
    }

    pub fn adob_path(&self, entry_id: &str) -> StudioResult<(PathBuf, String)> {
        let relative = self.entries.get(entry_id).ok_or_else(|| StudioError::new("not_found", "File entry is no longer available. Refresh Explorer."))?.clone();
        if relative.extension().is_none_or(|ext| ext != "adob") {
            return Err(StudioError::new("unsupported_capability", "ADOB inspection is available for .adob files only."));
        }
        let parent = self.safe_directory(relative.parent().unwrap_or(Path::new("")))?;
        let name = relative.file_name().ok_or_else(|| StudioError::new("invalid_request", "Select a file."))?;
        let meta = parent.symlink_metadata(name)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(StudioError::new("path_outside_root", "Linked or non-regular files cannot be inspected."));
        }
        Ok((self.root.join(&relative), relative.to_string_lossy().replace('\\', "/")))
    }

    pub fn read_adob_hex(&self, entry_id: &str, offset: u64, length: usize) -> StudioResult<crate::contracts::AdobHexPage> {
        use std::io::{Seek, SeekFrom};
        const MAX_HEX_PAGE_BYTES: usize = 4096;
        let relative = self.entries.get(entry_id).ok_or_else(|| StudioError::new("not_found", "File entry is no longer available. Refresh Explorer."))?.clone();
        if relative.extension().is_none_or(|ext| ext != "adob") {
            return Err(StudioError::new("unsupported_capability", "ADOB hex inspection is available for .adob files only."));
        }
        let parent = self.safe_directory(relative.parent().unwrap_or(Path::new("")))?;
        let name = relative.file_name().ok_or_else(|| StudioError::new("invalid_request", "Select a file."))?;
        let meta = parent.symlink_metadata(name)?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(StudioError::new("path_outside_root", "Linked or non-regular files cannot be inspected."));
        }
        let total_bytes = meta.len();
        let req_len = length.clamp(1, MAX_HEX_PAGE_BYTES);
        let start = offset.min(total_bytes);
        let to_read = (total_bytes.saturating_sub(start)).min(req_len as u64) as usize;
        let mut file = parent.open(name)?;
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = vec![0u8; to_read];
        if to_read > 0 {
            file.read_exact(&mut bytes)?;
        }
        let hex_lines = format_hex_lines(start, &bytes);
        let truncated = start.saturating_add(to_read as u64) < total_bytes;
        Ok(crate::contracts::AdobHexPage {
            path: relative.to_string_lossy().replace('\\', "/"),
            total_bytes,
            offset: start,
            length: to_read,
            hex_lines,
            truncated,
        })
    }

    pub fn reload_document(&mut self, id: &str, discard: bool, storage: &Storage) -> StudioResult<DocumentSnapshot> {
        let (relative_text, dirty, has_recovery) = {
            let doc = self.documents.get(id).ok_or_else(|| StudioError::new("not_found", "Document is no longer open."))?;
            (doc.snapshot.relative_path.clone(), doc.snapshot.version != doc.snapshot.saved_version, doc.snapshot.recovery_text.is_some())
        };
        if (dirty || has_recovery) && !discard {
            return Err(StudioError::new("unsaved_changes", "Save or discard unsaved edits before reloading from disk."));
        }
        let relative = Self::relative(&relative_text)?;
        let bytes = self.read_file(&relative)?;
        let has_bom = bytes.starts_with(b"\xef\xbb\xbf");
        let text = std::str::from_utf8(if has_bom { &bytes[3..] } else { &bytes })
            .map_err(|_| StudioError::new("unsupported_encoding", "This editor opens UTF-8 source only."))?;
        if text.contains('\0') {
            return Err(StudioError::new("unsupported_encoding", "Binary files cannot be edited as source."));
        }
        let crlf = text.matches("\r\n").count();
        let lf = text.matches('\n').count();
        if (crlf > 0 && crlf != lf) || text.replace("\r\n", "").contains('\r') {
            return Err(StudioError::new("unsupported_encoding", "Mixed or CR-only line endings are not editable."));
        }
        let newline = if crlf > 0 { "crlf" } else { "lf" }.to_string();
        let doc = self.documents.get_mut(id).expect("document checked");
        let next = doc.snapshot.version.checked_add(1).ok_or_else(|| StudioError::new("resource_limit", "Document version limit reached."))?;
        let new_fp = fingerprint(&bytes);
        storage.saved(id.into(), next, new_fp.clone())?;
        doc.snapshot.version = next;
        doc.snapshot.saved_version = next;
        doc.snapshot.text = text.replace("\r\n", "\n");
        doc.snapshot.newline = newline;
        doc.snapshot.has_bom = has_bom;
        doc.snapshot.recovery_text = None;
        doc.disk_fingerprint = new_fp;
        Ok(doc.snapshot.clone())
    }

    fn open_relative_internal(&mut self, relative: PathBuf, storage: &Storage) -> StudioResult<DocumentSnapshot> {
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        if let Some(document) = self.documents.values().find(|d| d.snapshot.relative_path == relative_text) {
            return Ok(document.snapshot.clone());
        }
        if relative.extension().is_some_and(|ext| ext == "adob") {
            return Err(StudioError::new("unsupported_encoding", "ADOB is a binary object, not source text. Use the ADOB Inspector to view it."));
        }
        let bytes = self.read_file(&relative)?;
        let has_bom = bytes.starts_with(b"\xef\xbb\xbf");
        let text = std::str::from_utf8(if has_bom { &bytes[3..] } else { &bytes })
            .map_err(|_| StudioError::new("unsupported_encoding", "This editor opens UTF-8 source only."))?;
        if text.contains('\0') {
            return Err(StudioError::new("unsupported_encoding", "Binary files cannot be edited as source."));
        }
        let crlf = text.matches("\r\n").count();
        let lf = text.matches('\n').count();
        if (crlf > 0 && crlf != lf) || text.replace("\r\n", "").contains('\r') {
            return Err(StudioError::new("unsupported_encoding", "Mixed or CR-only line endings are not editable in this milestone. No content was changed."));
        }
        let newline = if crlf > 0 { "crlf" } else { "lf" }.to_string();
        let stored = storage.register_document(self.id.clone(), relative_text.clone(), if has_bom { "utf-8-bom" } else { "utf-8" }.into(), newline.clone())?;
        let snapshot = DocumentSnapshot {
            document_id: stored.id, relative_path: relative_text, version: stored.version,
            saved_version: stored.version, text: text.replace("\r\n", "\n"), newline, has_bom,
            recovery_text: stored.recovery,
        };
        self.documents.insert(snapshot.document_id.clone(), Document { snapshot: snapshot.clone(), disk_fingerprint: fingerprint(&bytes) });
        Ok(snapshot)
    }

    pub fn document(&self, id: &str, version: u32) -> StudioResult<DocumentSnapshot> {
        let document = self.documents.get(id).ok_or_else(|| StudioError::new("not_found", "Document is no longer open."))?;
        if document.snapshot.version != version {
            return Err(StudioError::new("version_conflict", "Document changed. Synchronize before continuing."));
        }
        Ok(document.snapshot.clone())
    }

    pub fn documents(&self) -> Vec<DocumentSnapshot> {
        self.documents.values().map(|d| d.snapshot.clone()).collect()
    }

    pub fn has_dirty_documents(&self) -> bool {
        self.documents.values().any(|d| d.snapshot.version != d.snapshot.saved_version)
    }

    pub fn replace_text(&mut self, id: &str, version: u32, text: String, storage: &Storage) -> StudioResult<DocumentSnapshot> {
        self.document(id, version)?;
        if text.len() > MAX_DOCUMENT_BYTES {
            return Err(StudioError::new("file_too_large", "The initial editor limit is 2 MiB per file."));
        }
        if text.contains(['\0', '\r']) {
            return Err(StudioError::new("invalid_request", "Editor changes must use LF-normalized UTF-8 text."));
        }
        let document = self.documents.get_mut(id).expect("document checked");
        if document.snapshot.text == text { return Ok(document.snapshot.clone()); }
        let next = version.checked_add(1).ok_or_else(|| StudioError::new("resource_limit", "Document version limit reached."))?;
        storage.journal(id.into(), next, document.disk_fingerprint.clone(), text.clone())?;
        document.snapshot.text = text;
        document.snapshot.version = next;
        document.snapshot.recovery_text = None;
        Ok(document.snapshot.clone())
    }

    pub fn save(&mut self, id: &str, version: u32, storage: &Storage) -> StudioResult<DocumentSnapshot> {
        let snapshot = self.document(id, version)?;
        let relative = Self::relative(&snapshot.relative_path)?;
        let before = self.read_file(&relative)?;
        if fingerprint(&before) != self.documents[id].disk_fingerprint {
            return Err(StudioError::new("disk_conflict", "File changed on disk. Your edits are preserved in recovery; reopen or compare before saving."));
        }
        let mut bytes = if snapshot.has_bom { b"\xef\xbb\xbf".to_vec() } else { Vec::new() };
        let disk_text = if snapshot.newline == "crlf" { snapshot.text.replace('\n', "\r\n") } else { snapshot.text.clone() };
        bytes.extend_from_slice(disk_text.as_bytes());
        let parent = self.safe_directory(relative.parent().unwrap_or(Path::new("")))?;
        let name = relative.file_name().expect("document file");
        let permissions = parent.metadata(name)?.permissions();
        if permissions.readonly() {
            return Err(StudioError::new("permission_denied", "File is read-only. Your changes remain in recovery."));
        }
        let temporary = format!(".studio-{}.tmp", uuid::Uuid::new_v4());
        let result = (|| -> std::io::Result<()> {
            let mut options = OpenOptions::new();
            options.write(true).create_new(true);
            let mut file = parent.open_with(&temporary, &options)?;
            file.write_all(&bytes)?;
            file.set_permissions(permissions)?;
            file.sync_all()?;
            drop(file);
            parent.rename(&temporary, &parent, name)
        })();
        if result.is_err() { let _ = parent.remove_file(&temporary); }
        result?;
        let new_fingerprint = fingerprint(&bytes);
        storage.saved(id.into(), version, new_fingerprint.clone())?;
        let document = self.documents.get_mut(id).expect("document checked");
        document.disk_fingerprint = new_fingerprint;
        document.snapshot.saved_version = version;
        document.snapshot.recovery_text = None;
        Ok(document.snapshot.clone())
    }

    pub fn recovery(&mut self, id: &str, restore: bool, storage: &Storage) -> StudioResult<DocumentSnapshot> {
        let document = self.documents.get(id).ok_or_else(|| StudioError::new("not_found", "Document is not open."))?;
        let version = document.snapshot.version;
        let recovery = document.snapshot.recovery_text.clone();
        if restore {
            let text = recovery.ok_or_else(|| StudioError::new("not_found", "No recovery snapshot exists."))?;
            self.replace_text(id, version, text, storage)
        } else {
            storage.discard(id.into())?;
            let document = self.documents.get_mut(id).expect("document checked");
            document.snapshot.recovery_text = None;
            Ok(document.snapshot.clone())
        }
    }

    pub fn close_document(&mut self, id: &str, discard: bool, storage: &Storage) -> StudioResult<()> {
        if let Some(document) = self.documents.get(id) {
            if document.snapshot.saved_version != document.snapshot.version && !discard {
                return Err(StudioError::new("unsaved_changes", "Save, discard, or cancel before closing."));
            }
            if discard { storage.discard(id.into())?; }
        }
        self.documents.remove(id);
        Ok(())
    }

    pub fn run_input(&self, id: &str, version: u32) -> StudioResult<PathBuf> {
        self.task_input(id, version, RunMode::Interpreter)
    }

    pub fn task_input(&self, id: &str, version: u32, mode: RunMode) -> StudioResult<PathBuf> {
        let document = self.document(id, version)?;
        if document.version != document.saved_version {
            return Err(StudioError::new("unsaved_changes", "Save the current document before running."));
        }
        let is_adesh = document.relative_path.ends_with(".adesh");
        let is_adl = document.relative_path.ends_with(".adl");
        if !(is_adesh || (mode == RunMode::Check && is_adl)) {
            let msg = if mode == RunMode::Check {
                "Check is available for .adesh and .adl files only."
            } else {
                "Run and Test are available for .adesh source files only."
            };
            return Err(StudioError::new("unsupported_capability", msg));
        }
        let relative = Self::relative(&document.relative_path)?;
        if fingerprint(&self.read_file(&relative)?) != self.documents[id].disk_fingerprint {
            return Err(StudioError::new("disk_conflict", "Source changed on disk. Reopen it before running."));
        }
        Ok(self.root.join(relative))
    }
}

fn fuzzy_score(text: &str, needle: &[char]) -> Option<usize> {
    let name_start = text.rfind('/').map_or(0, |i| i + 1);
    let mut score = 0usize;
    let mut last = None::<usize>;
    let mut chars = text.char_indices();
    for wanted in needle {
        let (index, _) = chars.by_ref().find(|(_, c)| c == wanted)?;
        score += match last { Some(prev) if index == prev + 1 => 0, _ => 10 };
        if index < name_start { score += 3; }
        last = Some(index);
    }
    Some(score * 1000 + text.len())
}

fn format_hex_lines(base_offset: u64, bytes: &[u8]) -> Vec<String> {
    bytes
        .chunks(16)
        .enumerate()
        .map(|(row, chunk)| {
            let addr = base_offset.saturating_add((row * 16) as u64);
            let mut hex = String::with_capacity(16 * 3);
            let mut ascii = String::with_capacity(16);
            for i in 0..16 {
                if let Some(&b) = chunk.get(i) {
                    hex.push_str(&format!("{b:02x} "));
                    ascii.push(if (0x20..=0x7e).contains(&b) { b as char } else { '.' });
                } else {
                    hex.push_str("   ");
                }
                if i == 7 {
                    hex.push(' ');
                }
            }
            format!("{addr:08x}  {hex} |{ascii}|")
        })
        .collect()
}

#[cfg(test)]
mod search_tests {
    use super::{format_hex_lines, fuzzy_score};

    #[test]
    fn fuzzy_prefers_contiguous_file_name_matches() {
        let q: Vec<char> = "main".chars().collect();
        let direct = fuzzy_score("src/main.adesh", &q).unwrap();
        let scattered = fuzzy_score("my/assets/image/n.txt", &q).unwrap();
        assert!(direct < scattered);
        assert!(fuzzy_score("readme.md", &"xyz".chars().collect::<Vec<_>>()).is_none());
    }

    #[test]
    fn formats_bounded_hex_lines_with_offsets_and_ascii() {
        let lines = format_hex_lines(0x10, b"ADOB\x00\x01\x02\x03\x7fhello!__X");
        assert_eq!(lines.len(), 2);
        assert!(lines[0].starts_with("00000010  41 44 4f 42 00 01 02 03  7f 68 65 6c 6c 6f 21 5f "));
        assert!(lines[0].ends_with("|ADOB.....hello!_|"));
        assert!(lines[1].starts_with("00000020  5f 58 "));
        assert!(lines[1].ends_with("|_X|"));
    }
}
