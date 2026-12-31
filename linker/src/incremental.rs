//! Incremental Linking state management.

use crate::cache::LinkCache;
use crate::config::LinkConfig;
use crate::error::LinkResult;
use crate::hash::Sha256;
use crate::target::ObjectFormat;
use std::path::{Path, PathBuf};

/// State for incremental link validation.
#[derive(Debug, Clone)]
pub struct IncrementalState {
    pub config_hash: String,
    pub input_files: Vec<(PathBuf, String)>, // (path, sha256_hash)
}

fn update(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

impl IncrementalState {
    pub fn build(config: &LinkConfig, inputs: &[PathBuf]) -> Self {
        let mut state = Self::for_config(config);
        for inp in inputs {
            if let Ok(bytes) = std::fs::read(inp) {
                state.add_input(inp, &bytes);
            }
        }
        state
    }

    fn for_config(config: &LinkConfig) -> Self {
        // Every option that can change the output is part of the key. The
        // output path matters for names that the output records.
        let mut relevant = config.clone();
        relevant.incremental = false;
        relevant.cache_dir = None;
        relevant.threads = None;
        relevant.verbose = false;
        let mut hasher = Sha256::new();
        update(&mut hasher, format!("{relevant:?}").as_bytes());
        update(&mut hasher, env!("CARGO_PKG_VERSION").as_bytes());
        Self {
            config_hash: crate::hash::to_hex(&hasher.finalize()),
            input_files: Vec::new(),
        }
    }

    fn add_input(&mut self, path: &Path, bytes: &[u8]) {
        self.input_files
            .push((path.to_path_buf(), LinkCache::compute_input_hash(bytes)));
    }

    /// The key under which the output of this link is kept.
    pub fn key(&self) -> String {
        let mut hasher = Sha256::new();
        update(&mut hasher, self.config_hash.as_bytes());
        for (path, hash) in &self.input_files {
            update(&mut hasher, path.as_os_str().as_encoded_bytes());
            update(&mut hasher, hash.as_bytes());
        }
        crate::hash::to_hex(&hasher.finalize())
    }
}

/// The output of an earlier link of the same inputs with the same options.
pub(crate) struct OutputCache {
    store: LinkCache,
    state: IncrementalState,
    key: Option<String>,
}

const MAGIC: &[u8; 8] = b"ADSHLNK1";

/// Read a bounded chunk at a time even when the linker is embedded in
/// the compiler. A read failure must disable cache reuse.
fn image_digest(path: &Path) -> std::io::Result<[u8; 32]> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut buffer = vec![0; 64 * 1024];
    let mut hash = Sha256::new();
    loop {
        match file.read(&mut buffer) {
            Ok(0) => return Ok(hash.finalize()),
            Ok(n) => hash.update(&buffer[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

/// The running image stays the same across links in one process. On Linux
/// follow the loaded executable even after a package update replaces its path.
fn linker_digest() -> Option<[u8; 32]> {
    static DIGEST: std::sync::OnceLock<Option<[u8; 32]>> = std::sync::OnceLock::new();
    *DIGEST.get_or_init(|| {
        #[cfg(target_os = "linux")]
        let path = PathBuf::from("/proc/self/exe");
        #[cfg(not(target_os = "linux"))]
        let path = std::env::current_exe().ok()?;
        image_digest(&path).ok()
    })
}

impl OutputCache {
    pub(crate) fn new(
        config: &LinkConfig,
        inputs: &[(&Path, Vec<u8>)],
        dynamic_if_needed: bool,
    ) -> Option<Self> {
        let supported = matches!(
            config.target.format,
            ObjectFormat::Elf | ObjectFormat::MachO | ObjectFormat::Pe
        ) && !(config.target.format == ObjectFormat::Pe && config.shared);
        // These options ask for output besides the linked file.
        let only_output = config.map_file.is_none()
            && !config.report
            && !config.dependency_graph
            && !config.print_gc_sections
            && !config.print_icf
            && !config.verbose;
        if !config.incremental || !supported || !only_output {
            return None;
        }
        let mut state = IncrementalState::for_config(config);
        let mut hasher = Sha256::new();
        update(&mut hasher, state.config_hash.as_bytes());
        update(&mut hasher, &[u8::from(dynamic_if_needed)]);
        // A changed linker must not reuse what an earlier one made.
        let exe = std::env::current_exe().ok()?;
        update(&mut hasher, exe.as_os_str().as_encoded_bytes());
        update(&mut hasher, &linker_digest()?);
        let deployment = std::env::var_os("MACOSX_DEPLOYMENT_TARGET").unwrap_or_default();
        update(&mut hasher, deployment.as_encoded_bytes());
        state.config_hash = crate::hash::to_hex(&hasher.finalize());
        let hashes =
            crate::parallel::map(inputs, |(_, bytes)| LinkCache::compute_input_hash(bytes));
        for ((path, _), hash) in inputs.iter().zip(hashes) {
            state.input_files.push((path.to_path_buf(), hash));
        }
        Some(Self {
            store: LinkCache::new(config.cache_dir.clone()),
            state,
            key: None,
        })
    }

    pub(crate) fn add_library(&mut self, path: &Path, bytes: &[u8]) {
        self.state.add_input(path, bytes);
    }

    /// Write the kept output, if there is one.
    pub(crate) fn restore(&mut self, config: &LinkConfig) -> LinkResult<bool> {
        let key = self.state.key();
        let kept = self.store.get_cached_file(&key);
        self.key = Some(key);
        let Some((warnings, output)) = kept.as_deref().and_then(decode) else {
            return Ok(false);
        };
        std::fs::write(&config.output_path, output)?;
        #[cfg(unix)]
        if config.target.format != ObjectFormat::Pe {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(
                &config.output_path,
                std::fs::Permissions::from_mode(0o755),
            );
        }
        for warning in warnings.lines() {
            eprintln!("adeshlink: warning: {warning}");
        }
        Ok(true)
    }

    pub(crate) fn save(&self, config: &LinkConfig, warnings: &[String]) {
        let Some(key) = &self.key else {
            return;
        };
        if warnings.iter().any(|w| w.contains('\n')) {
            return;
        }
        let Ok(output) = std::fs::read(&config.output_path) else {
            return;
        };
        let warnings = warnings.join("\n");
        let mut entry = Vec::with_capacity(output.len() + warnings.len() + 48);
        entry.extend_from_slice(MAGIC);
        entry.extend_from_slice(&(warnings.len() as u64).to_le_bytes());
        entry.extend_from_slice(warnings.as_bytes());
        entry.extend_from_slice(&output);
        let digest = Sha256::digest(&entry);
        entry.extend_from_slice(&digest);
        // A cache that cannot be written only costs time later.
        let temporary = format!("{key}.{}.tmp", std::process::id());
        if self.store.put_cached_file(&temporary, &entry).is_ok() {
            let from = self.store.root_dir.join(&temporary);
            if std::fs::rename(&from, self.store.root_dir.join(key)).is_err() {
                let _ = std::fs::remove_file(from);
            }
        }
    }
}

fn decode(entry: &[u8]) -> Option<(&str, &[u8])> {
    let (body, digest) = entry.split_at_checked(entry.len().checked_sub(32)?)?;
    if !body.starts_with(MAGIC) || Sha256::digest(body)[..] != *digest {
        return None;
    }
    let len = usize::try_from(u64::from_le_bytes(body.get(8..16)?.try_into().ok()?)).ok()?;
    let (warnings, output) = body[16..].split_at_checked(len)?;
    Some((std::str::from_utf8(warnings).ok()?, output))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, FileTimes};

    #[test]
    fn same_size_and_timestamp_cannot_hide_changed_linker_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("linker");
        let write = |byte| {
            let mut image = vec![0; 131_073];
            *image.last_mut().unwrap() = byte;
            std::fs::write(&path, image).unwrap();
            let file = File::options().write(true).open(&path).unwrap();
            file.set_times(FileTimes::new().set_modified(
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000),
            ))
            .unwrap();
            let metadata = file.metadata().unwrap();
            (metadata.len(), metadata.modified().unwrap())
        };
        assert!(image_digest(&path).is_err());
        let original = write(1);
        let digest = image_digest(&path).unwrap();
        assert_eq!(image_digest(&path).unwrap(), digest);
        assert_eq!(original, write(2));
        assert_ne!(image_digest(&path).unwrap(), digest);
    }
}
