//! Incremental Compilation Cache Engine for AdeshLang AOT Backend
//!
//! Provides fast hashing, artifact caching (.obj and binaries), and sub-millisecond
//! incremental compilation checks to eliminate redundant compilation and linking steps.

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use super::cranelift::AotOptions;

/// Metadata stored alongside cached compilation outputs
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CacheEntryMeta {
    pub hash: String,
    pub source_path: Option<String>,
    pub output_path: String,
    pub opt_level: u8,
    pub fast_compile: bool,
    pub output_format: String,
    pub target_triple: Option<String>,
    pub debug_info: bool,
    pub timestamp_secs: u64,
    pub output_file_size: u64,
}

/// Result of checking the compilation cache
#[derive(Debug, PartialEq, Eq)]
pub enum CacheLookupResult {
    /// Output file exists and is completely up to date with identical source & options.
    /// Compilation and linking can be completely skipped.
    FullHit {
        output_path: PathBuf,
        cache_hash: String,
    },
    /// The compiled object file is cached, so frontend (parsing/typechecking/IR/codegen)
    /// can be skipped and only linking is required.
    ObjectHit {
        cached_obj_path: PathBuf,
        cache_hash: String,
    },
    /// No cache match; full compilation is needed.
    Miss { cache_hash: String },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub full_hits: usize,
    pub object_hits: usize,
    pub misses: usize,
}

#[derive(Debug, Default)]
struct CacheCounters {
    full_hits: AtomicUsize,
    object_hits: AtomicUsize,
    misses: AtomicUsize,
}

/// Compilation cache manager
#[derive(Debug, Clone)]
pub struct AotCompilationCache {
    cache_dir: PathBuf,
    enabled: bool,
    counters: Arc<CacheCounters>,
}

impl AotCompilationCache {
    /// Create a cache manager for the default project or global cache directory
    pub fn new(custom_dir: Option<PathBuf>, enabled: bool) -> Self {
        let cache_dir = custom_dir.unwrap_or_else(Self::default_cache_dir);
        Self {
            cache_dir,
            enabled,
            counters: Arc::new(CacheCounters::default()),
        }
    }

    /// Compute the default cache directory (prefer `.adesh_cache/aot` in project/cwd)
    pub fn default_cache_dir() -> PathBuf {
        let current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        current.join(".adesh_cache").join("aot")
    }

    /// Check if incremental caching is enabled
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            full_hits: self.counters.full_hits.load(Ordering::Relaxed),
            object_hits: self.counters.object_hits.load(Ordering::Relaxed),
            misses: self.counters.misses.load(Ordering::Relaxed),
        }
    }

    /// Compute a unique hash signature for source code and compilation options
    pub fn compute_hash(src: &str, options: &AotOptions, extra_inputs: Option<&[&str]>) -> String {
        let mut hasher = DefaultHasher::new();

        // 1. Compiler version / build discriminator
        "adeshlang_aot_v0.3.0".hash(&mut hasher);
        if let Ok(exe) = std::env::current_exe() {
            if let Ok(m) = fs::metadata(&exe) {
                if let Ok(modified) = m.modified() {
                    if let Ok(d) = modified.duration_since(SystemTime::UNIX_EPOCH) {
                        d.as_secs().hash(&mut hasher);
                    }
                }
            }
        }

        // 2. Source content
        src.hash(&mut hasher);

        // 3. Any extra inputs (e.g. imported modules)
        if let Some(extras) = extra_inputs {
            for item in extras {
                item.hash(&mut hasher);
            }
        }

        // 4. Compilation options
        options.opt_level.hash(&mut hasher);
        options.fast_compile.hash(&mut hasher);
        format!("{:?}", options.output_format).hash(&mut hasher);
        options.target_triple.hash(&mut hasher);
        options.debug_info.hash(&mut hasher);
        options.library_mode.hash(&mut hasher);
        options.enable_dead_code_elimination.hash(&mut hasher);
        options.enable_lto.hash(&mut hasher);
        options.include_dirs.hash(&mut hasher);
        options.lib_dirs.hash(&mut hasher);
        options.link_libs.hash(&mut hasher);
        options.extra_linker_args.hash(&mut hasher);

        // Key-value flags
        let mut sorted_flags: Vec<_> = options.flags.iter().collect();
        sorted_flags.sort_by_key(|(k, _)| *k);
        for (k, v) in sorted_flags {
            k.hash(&mut hasher);
            v.hash(&mut hasher);
        }

        format!("{:016x}", hasher.finish())
    }

    /// Ensure cache directory exists on disk
    fn ensure_cache_dir(&self) -> std::io::Result<()> {
        if !self.cache_dir.exists() {
            fs::create_dir_all(&self.cache_dir)?;
        }
        Ok(())
    }

    /// Path to cached object file for a hash
    pub fn cached_obj_path(&self, hash: &str) -> PathBuf {
        let ext = if cfg!(windows) { "obj" } else { "o" };
        self.cache_dir.join(format!("{}.{}", hash, ext))
    }

    /// Path to cached metadata JSON for a hash
    pub fn cached_meta_path(&self, hash: &str) -> PathBuf {
        self.cache_dir.join(format!("{}.meta.json", hash))
    }

    fn cached_digest_path(&self, hash: &str) -> PathBuf {
        self.cache_dir.join(format!("{}.obj.digest", hash))
    }

    fn digest(bytes: &[u8]) -> String {
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    /// Lookup cache for given source, options, and desired output path
    pub fn query(
        &self,
        src: &str,
        options: &AotOptions,
        output_path: &Path,
        extra_inputs: Option<&[&str]>,
    ) -> CacheLookupResult {
        let result = self.query_uncounted(src, options, output_path, extra_inputs);
        match result {
            CacheLookupResult::FullHit { .. } => {
                self.counters.full_hits.fetch_add(1, Ordering::Relaxed);
            }
            CacheLookupResult::ObjectHit { .. } => {
                self.counters.object_hits.fetch_add(1, Ordering::Relaxed);
            }
            CacheLookupResult::Miss { .. } => {
                self.counters.misses.fetch_add(1, Ordering::Relaxed);
            }
        }
        result
    }

    fn query_uncounted(
        &self,
        src: &str,
        options: &AotOptions,
        output_path: &Path,
        extra_inputs: Option<&[&str]>,
    ) -> CacheLookupResult {
        if !self.enabled {
            let hash = Self::compute_hash(src, options, extra_inputs);
            return CacheLookupResult::Miss { cache_hash: hash };
        }

        let hash = Self::compute_hash(src, options, extra_inputs);
        let meta_path = self.cached_meta_path(&hash);
        let cached_obj = self.cached_obj_path(&hash);

        // Check if metadata exists
        if let Ok(meta_content) = fs::read_to_string(&meta_path) {
            if let Ok(meta) = serde_json::from_str::<CacheEntryMeta>(&meta_content) {
                // Verify if output artifact exists and is not empty
                if output_path.exists() {
                    if let Ok(file_meta) = fs::metadata(output_path) {
                        if file_meta.len() > 0 && file_meta.len() == meta.output_file_size {
                            return CacheLookupResult::FullHit {
                                output_path: output_path.to_path_buf(),
                                cache_hash: hash,
                            };
                        }
                    }
                }

                // If output file is missing or size mismatch, but cached object exists:
                if let (Ok(obj_bytes), Ok(expected)) = (
                    fs::read(&cached_obj),
                    fs::read_to_string(self.cached_digest_path(&hash)),
                ) {
                    if !obj_bytes.is_empty() && Self::digest(&obj_bytes) == expected {
                        return CacheLookupResult::ObjectHit {
                            cached_obj_path: cached_obj,
                            cache_hash: hash,
                        };
                    }
                }
            }
        }

        // An object may be available before final-link metadata is written.
        // The digest sidecar is required, so a partial or hand-created object
        // is never accepted as a cache hit.
        if let (Ok(obj_bytes), Ok(expected)) = (
            fs::read(&cached_obj),
            fs::read_to_string(self.cached_digest_path(&hash)),
        ) {
            if !obj_bytes.is_empty() && Self::digest(&obj_bytes) == expected {
                return CacheLookupResult::ObjectHit {
                    cached_obj_path: cached_obj,
                    cache_hash: hash,
                };
            }
        }

        CacheLookupResult::Miss { cache_hash: hash }
    }

    /// Save compiled object file into the cache
    pub fn store_object(&self, hash: &str, obj_bytes: &[u8]) -> Result<PathBuf, String> {
        if !self.enabled {
            return Ok(self.cached_obj_path(hash));
        }

        self.ensure_cache_dir()
            .map_err(|e| format!("Failed to create cache directory: {}", e))?;

        let cached_obj = self.cached_obj_path(hash);
        // Publish atomically so an interrupted build can never turn a valid
        // cache key into a truncated native object.
        let temp_obj = cached_obj.with_extension(format!("{}.{}.tmp", std::process::id(), "obj"));
        fs::write(&temp_obj, obj_bytes).map_err(|e| {
            format!(
                "Failed to write cached object file {}: {}",
                temp_obj.display(),
                e
            )
        })?;
        fs::rename(&temp_obj, &cached_obj).map_err(|e| {
            format!(
                "Failed to publish cached object file {}: {}",
                cached_obj.display(),
                e
            )
        })?;
        let digest_path = self.cached_digest_path(hash);
        let temp_digest =
            digest_path.with_extension(format!("{}.{}.tmp", std::process::id(), "digest"));
        fs::write(&temp_digest, Self::digest(obj_bytes)).map_err(|e| {
            format!(
                "Failed to write cached object digest {}: {}",
                temp_digest.display(),
                e
            )
        })?;
        fs::rename(temp_digest, digest_path)
            .map_err(|e| format!("Failed to publish cached object digest: {}", e))?;

        Ok(cached_obj)
    }

    /// Save metadata after successful build and linking
    pub fn store_success(
        &self,
        hash: &str,
        source_path: Option<&Path>,
        output_path: &Path,
        options: &AotOptions,
    ) -> Result<(), String> {
        if !self.enabled {
            return Ok(());
        }

        self.ensure_cache_dir()
            .map_err(|e| format!("Failed to create cache directory: {}", e))?;

        let output_size = fs::metadata(output_path).map(|m| m.len()).unwrap_or(0);

        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        let meta = CacheEntryMeta {
            hash: hash.to_string(),
            source_path: source_path.map(|p| p.to_string_lossy().to_string()),
            output_path: output_path.to_string_lossy().to_string(),
            opt_level: options.opt_level,
            fast_compile: options.fast_compile,
            output_format: format!("{:?}", options.output_format),
            target_triple: options.target_triple.clone(),
            debug_info: options.debug_info,
            timestamp_secs: now,
            output_file_size: output_size,
        };

        if let Ok(json_str) = serde_json::to_string_pretty(&meta) {
            let meta_path = self.cached_meta_path(hash);
            let temp_meta = meta_path.with_extension("meta.json.tmp");
            if fs::write(&temp_meta, json_str).is_ok() {
                let _ = fs::rename(temp_meta, meta_path);
            }
        }

        Ok(())
    }

    /// Clear all cached compilation artifacts
    pub fn clear(&self) -> Result<usize, String> {
        if !self.cache_dir.exists() {
            return Ok(0);
        }

        let mut count = 0;
        if let Ok(entries) = fs::read_dir(&self.cache_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if fs::remove_file(&path).is_ok() {
                        count += 1;
                    }
                }
            }
        }

        Ok(count)
    }
}

impl Default for AotCompilationCache {
    fn default() -> Self {
        Self::new(None, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hash_consistency() {
        let src = "fn main() { return 42; }";
        let opt1 = AotOptions::default();
        let mut opt2 = AotOptions::default();

        let hash1 = AotCompilationCache::compute_hash(src, &opt1, None);
        let hash2 = AotCompilationCache::compute_hash(src, &opt1, None);
        assert_eq!(hash1, hash2);

        // Different opt level produces different hash
        opt2.opt_level = 0;
        let hash3 = AotCompilationCache::compute_hash(src, &opt2, None);
        assert_ne!(hash1, hash3);

        // Different source produces different hash
        let hash4 = AotCompilationCache::compute_hash("fn main() { return 0; }", &opt1, None);
        assert_ne!(hash1, hash4);
    }

    #[test]
    fn test_cache_query_miss_and_store() {
        let temp_dir = std::env::temp_dir().join("adesh_test_cache_1");
        let cache = AotCompilationCache::new(Some(temp_dir.clone()), true);

        let src = "let x = 100;";
        let opt = AotOptions::default();
        let out_path = temp_dir.join("test_out.exe");

        let res = cache.query(src, &opt, &out_path, None);
        match res {
            CacheLookupResult::Miss { cache_hash } => {
                let stored_obj = cache
                    .store_object(&cache_hash, b"dummy object bytes")
                    .unwrap();
                assert!(stored_obj.exists());
            }
            _ => panic!("Expected cache miss"),
        }

        // Now query again: should be ObjectHit
        let res2 = cache.query(src, &opt, &out_path, None);
        match res2 {
            CacheLookupResult::ObjectHit {
                cached_obj_path, ..
            } => {
                assert!(cached_obj_path.exists());
            }
            _ => panic!("Expected ObjectHit"),
        }

        let _ = cache.clear();
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn corrupted_cached_object_is_rejected() {
        let temp_dir = std::env::temp_dir().join("adesh_test_cache_corrupt");
        let cache = AotCompilationCache::new(Some(temp_dir.clone()), true);
        let src = "let x = 100;";
        let opt = AotOptions::default();
        let out_path = temp_dir.join("test_out.exe");
        let hash = AotCompilationCache::compute_hash(src, &opt, None);

        cache.store_object(&hash, b"valid object").unwrap();
        fs::write(cache.cached_obj_path(&hash), b"tampered object").unwrap();

        assert!(matches!(
            cache.query(src, &opt, &out_path, None),
            CacheLookupResult::Miss { .. }
        ));
        let _ = cache.clear();
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn cache_stats_record_miss_and_object_hit() {
        let temp_dir = std::env::temp_dir().join("adesh_test_cache_stats");
        let cache = AotCompilationCache::new(Some(temp_dir.clone()), true);
        let src = "let x = 7;";
        let options = AotOptions::default();
        let output = temp_dir.join("out.exe");

        let first = cache.query(src, &options, &output, None);
        let hash = match first {
            CacheLookupResult::Miss { cache_hash } => cache_hash,
            _ => panic!("expected initial miss"),
        };
        cache.store_object(&hash, b"object").unwrap();
        assert!(matches!(
            cache.query(src, &options, &output, None),
            CacheLookupResult::ObjectHit { .. }
        ));

        let stats = cache.stats();
        assert_eq!(stats.misses, 1);
        assert_eq!(stats.object_hits, 1);
        assert_eq!(stats.full_hits, 0);
        let _ = cache.clear();
        let _ = fs::remove_dir_all(&temp_dir);
    }
}
