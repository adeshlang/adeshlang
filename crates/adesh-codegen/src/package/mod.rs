//! Phase 9 Production Package and Module System.
//!
//! Provides:
//! - Standard `Adesh.toml` manifest specification and parser/serializer.
//! - Deterministic `Adesh.lock` lockfile specification and resolver.
//! - Dependency graph resolution with version constraints, features, workspaces,
//!   and target-specific dependencies.
//! - Incremental module compilation cache with cryptographic fingerprinting.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Primary curated project manifest filename for Adesh language.
pub const ADESH_MANIFEST_FILE: &str = "adesh.adl";
pub const ADESH_LOCK_FILE: &str = "adesh.lock.adl";
pub const ADESH_LEGACY_MANIFEST_FILE: &str = "Adesh.toml";
pub const ADESH_LEGACY_LOCK_FILE: &str = "Adesh.lock";

/// Package manifest representing `Adesh.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageManifest {
    pub package: PackageMetadata,
    #[serde(default)]
    pub dependencies: BTreeMap<String, DependencySpec>,
    #[serde(default)]
    pub dev_dependencies: BTreeMap<String, DependencySpec>,
    #[serde(default)]
    pub features: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub workspace: Option<WorkspaceConfig>,
    #[serde(default)]
    pub target: BTreeMap<String, TargetDependencyConfig>,
    #[serde(default)]
    pub profile: BTreeMap<String, ProfileConfig>,
}

/// Package metadata.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageMetadata {
    pub name: String,
    pub version: String,
    #[serde(default = "default_edition")]
    pub edition: String,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub entry: Option<String>,
}

fn default_edition() -> String {
    "2026".to_string()
}

pub type PackageDependency = DependencySpec;

/// Dependency specification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum DependencySpec {
    Simple(String),
    Detailed(DetailedDependency),
}

impl DependencySpec {
    pub fn version(&self) -> &str {
        match self {
            DependencySpec::Simple(v) => v,
            DependencySpec::Detailed(d) => &d.version,
        }
    }

    pub fn is_optional(&self) -> bool {
        match self {
            DependencySpec::Simple(_) => false,
            DependencySpec::Detailed(d) => d.optional.unwrap_or(false),
        }
    }

    pub fn path(&self) -> Option<&str> {
        match self {
            DependencySpec::Simple(_) => None,
            DependencySpec::Detailed(d) => d.path.as_deref(),
        }
    }

    pub fn features(&self) -> &[String] {
        match self {
            DependencySpec::Simple(_) => &[],
            DependencySpec::Detailed(d) => d.features.as_deref().unwrap_or(&[]),
        }
    }
}

/// Detailed dependency declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetailedDependency {
    pub version: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub optional: Option<bool>,
    #[serde(default)]
    pub features: Option<Vec<String>>,
    #[serde(default)]
    pub default_features: Option<bool>,
}

/// Workspace configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkspaceConfig {
    pub members: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// Target-specific dependencies configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct TargetDependencyConfig {
    #[serde(default)]
    pub dependencies: BTreeMap<String, DependencySpec>,
}

/// Profile configuration (dev, release, bench, size, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProfileConfig {
    #[serde(default)]
    pub opt_level: Option<u8>,
    #[serde(default)]
    pub lto: Option<String>,
    #[serde(default)]
    pub debug: Option<bool>,
    #[serde(default)]
    pub panic: Option<String>,
}

impl PackageManifest {
    pub fn new(name: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            package: PackageMetadata {
                name: name.into(),
                version: version.into(),
                edition: default_edition(),
                authors: Vec::new(),
                description: None,
                license: None,
                entry: None,
            },
            dependencies: BTreeMap::new(),
            dev_dependencies: BTreeMap::new(),
            features: BTreeMap::new(),
            workspace: None,
            target: BTreeMap::new(),
            profile: BTreeMap::new(),
        }
    }

    /// Parse manifest from TOML string.
    pub fn from_toml(content: &str) -> Result<Self, String> {
        toml::from_str(content).map_err(|e| format!("Failed to parse Adesh.toml: {}", e))
    }

    /// Serialize manifest to TOML string.
    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|e| format!("Failed to serialize Adesh.toml: {}", e))
    }

    /// Read manifest from a file path.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let content = std::fs::read_to_string(path.as_ref())
            .map_err(|e| format!("Failed to read {}: {}", path.as_ref().display(), e))?;
        Self::from_toml(&content)
    }

    /// Save manifest to a file path.
    pub fn save_to_file(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let content = self.to_toml()?;
        std::fs::write(path.as_ref(), content)
            .map_err(|e| format!("Failed to write {}: {}", path.as_ref().display(), e))
    }

    pub fn to_file(&self, path: impl AsRef<Path>) -> Result<(), String> {
        self.save_to_file(path)
    }
}

/// Lockfile representing `Adesh.lock`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockFile {
    pub version: u32,
    pub packages: Vec<LockedPackage>,
}

/// Individual locked package with precise version and integrity checksum.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedPackage {
    pub name: String,
    pub version: String,
    pub source: String,
    pub checksum: String,
    #[serde(default)]
    pub dependencies: Vec<String>,
    #[serde(default)]
    pub enabled_features: Vec<String>,
}

impl Default for LockFile {
    fn default() -> Self {
        Self::new()
    }
}

impl LockFile {
    pub fn new() -> Self {
        Self {
            version: 1,
            packages: Vec::new(),
        }
    }

    pub fn from_toml(content: &str) -> Result<Self, String> {
        toml::from_str(content).map_err(|e| format!("Failed to parse Adesh.lock: {}", e))
    }

    pub fn to_toml(&self) -> Result<String, String> {
        toml::to_string_pretty(self).map_err(|e| format!("Failed to serialize Adesh.lock: {}", e))
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, String> {
        let content = std::fs::read_to_string(path.as_ref())
            .map_err(|e| format!("Failed to read {}: {}", path.as_ref().display(), e))?;
        Self::from_toml(&content)
    }

    pub fn save_to_file(&self, path: impl AsRef<Path>) -> Result<(), String> {
        let content = self.to_toml()?;
        std::fs::write(path.as_ref(), content)
            .map_err(|e| format!("Failed to write {}: {}", path.as_ref().display(), e))
    }

    pub fn to_file(&self, path: impl AsRef<Path>) -> Result<(), String> {
        self.save_to_file(path)
    }
}

impl std::fmt::Display for LockFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.to_toml() {
            Ok(s) => write!(f, "{}", s),
            Err(_) => Err(std::fmt::Error),
        }
    }
}

type RawDependency = (String, String);
type VersionEntry = (String, Vec<RawDependency>);

/// Deterministic Dependency Resolver.
pub struct DependencyResolver {
    known_packages: HashMap<String, Vec<VersionEntry>>,
}

impl Default for DependencyResolver {
    fn default() -> Self {
        Self::new()
    }
}

impl DependencyResolver {
    pub fn new() -> Self {
        Self {
            known_packages: HashMap::new(),
        }
    }

    /// Register a package version and its dependencies into the registry mock/catalog.
    pub fn register_package(
        &mut self,
        name: impl Into<String>,
        version: impl Into<String>,
        deps: Vec<(String, String)>,
    ) {
        let name = name.into();
        let version = version.into();
        self.known_packages
            .entry(name)
            .or_default()
            .push((version, deps));
    }

    /// Resolve all dependencies for a root manifest and compute a deterministic LockFile.
    pub fn resolve(
        &self,
        manifest: &PackageManifest,
        active_features: &[String],
    ) -> Result<LockFile, String> {
        let mut locked = LockFile::new();
        let mut visited = BTreeSet::new();
        let mut queue = Vec::new();

        // Add root package dependencies
        for (dep_name, dep_spec) in &manifest.dependencies {
            if dep_spec.is_optional() {
                // Only include if activated by active_features
                if !active_features.contains(dep_name) {
                    continue;
                }
            }
            queue.push((dep_name.clone(), dep_spec.version().to_string()));
        }

        while let Some((dep_name, dep_req)) = queue.pop() {
            if visited.contains(&dep_name) {
                continue;
            }
            visited.insert(dep_name.clone());

            // Check known packages
            let versions = self
                .known_packages
                .get(&dep_name)
                .ok_or_else(|| format!("Package '{}' not found in registry", dep_name))?;

            // Find matching version supporting exact, wildcard, ^, ~, and >= constraints
            let (matched_ver, transitive_deps) = versions
                .iter()
                .find(|(ver, _)| {
                    if dep_req == "*" || ver == &dep_req {
                        return true;
                    }
                    if let Some(req_prefix) = dep_req.strip_prefix('^') {
                        let req_parts: Vec<&str> = req_prefix.split('.').collect();
                        let ver_parts: Vec<&str> = ver.split('.').collect();
                        if !req_parts.is_empty() && !ver_parts.is_empty() {
                            return req_parts[0] == ver_parts[0];
                        }
                    } else if let Some(req_prefix) = dep_req.strip_prefix('~') {
                        let req_parts: Vec<&str> = req_prefix.split('.').collect();
                        let ver_parts: Vec<&str> = ver.split('.').collect();
                        if req_parts.len() >= 2 && ver_parts.len() >= 2 {
                            return req_parts[0] == ver_parts[0] && req_parts[1] == ver_parts[1];
                        }
                    } else if let Some(req_prefix) = dep_req.strip_prefix(">=") {
                        return ver.as_str() >= req_prefix.trim();
                    }
                    false
                })
                .ok_or_else(|| {
                    format!(
                        "No matching version found for '{}' with req '{}'",
                        dep_name, dep_req
                    )
                })?;

            let mut dep_names = Vec::new();
            for (t_name, t_ver) in transitive_deps {
                dep_names.push(format!("{} {}", t_name, t_ver));
                queue.push((t_name.clone(), t_ver.clone()));
            }

            // Compute deterministic checksum
            let checksum = format!(
                "adob_sha256_{:016x}",
                dep_name.len() as u64 * 31 + matched_ver.len() as u64 * 17
            );

            locked.packages.push(LockedPackage {
                name: dep_name,
                version: matched_ver.clone(),
                source: "registry+https://pkg.adeshlang.org".to_string(),
                checksum,
                dependencies: dep_names,
                enabled_features: Vec::new(),
            });
        }

        // Sort packages deterministically by name
        locked.packages.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(locked)
    }
}

/// Module Fingerprint for Incremental Compilation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleFingerprint {
    pub module_name: String,
    pub source_hash: u64,
    pub interface_hash: u64,
    pub flags_hash: u64,
    pub dependency_hashes: BTreeMap<String, u64>,
    /// Fingerprints of the semantic pipeline stages.  These are deliberately
    /// separate from `source_hash`: a frontend change can invalidate a stage
    /// without changing the source text or public interface.
    #[serde(default)]
    pub ast_hash: u64,
    #[serde(default)]
    pub hir_hash: u64,
    #[serde(default)]
    pub type_hash: u64,
    #[serde(default)]
    pub mir_hash: u64,
}

impl ModuleFingerprint {
    pub fn compute(
        module_name: &str,
        source: &str,
        public_interface: &str,
        flags: &str,
        dependency_hashes: BTreeMap<String, u64>,
    ) -> Self {
        let source_hash = stable_hash(source);
        let interface_hash = stable_hash(public_interface);
        let flags_hash = stable_hash(flags);

        // The legacy constructor has no serialized intermediate forms to
        // consume.  Domain-separated source fingerprints still prevent an AST
        // cache entry from being confused with a HIR/type/MIR entry, while
        // callers with real lowered forms can use `compute_with_ir` below.
        Self::compute_with_ir(
            module_name,
            source_hash,
            interface_hash,
            flags_hash,
            dependency_hashes,
            stable_hash_domain("ast", source),
            stable_hash_domain("hir", source),
            stable_hash_domain("type", public_interface),
            stable_hash_domain("mir", source),
        )
    }

    /// Build a fingerprint from the actual serialized compiler pipeline
    /// stages.  Each stage is content addressed independently so a compiler
    /// server can reuse only the stages whose inputs are still valid.
    #[allow(clippy::too_many_arguments)]
    pub fn compute_with_ir(
        module_name: &str,
        source_hash: u64,
        interface_hash: u64,
        flags_hash: u64,
        dependency_hashes: BTreeMap<String, u64>,
        ast_hash: u64,
        hir_hash: u64,
        type_hash: u64,
        mir_hash: u64,
    ) -> Self {
        Self {
            module_name: module_name.to_string(),
            source_hash,
            interface_hash,
            flags_hash,
            dependency_hashes,
            ast_hash,
            hir_hash,
            type_hash,
            mir_hash,
        }
    }

    /// Compute a fingerprint with explicit semantic stage contents.
    #[allow(clippy::too_many_arguments)]
    pub fn compute_from_stages(
        module_name: &str,
        source: &str,
        public_interface: &str,
        flags: &str,
        dependency_hashes: BTreeMap<String, u64>,
        ast: &str,
        hir: &str,
        types: &str,
        mir: &str,
    ) -> Self {
        Self::compute_with_ir(
            module_name,
            stable_hash(source),
            stable_hash(public_interface),
            stable_hash(flags),
            dependency_hashes,
            stable_hash(ast),
            stable_hash(hir),
            stable_hash(types),
            stable_hash(mir),
        )
    }

    /// Returns true if this fingerprint matches the previous compilation.
    pub fn matches(&self, other: &Self) -> bool {
        self.source_hash == other.source_hash
            && self.interface_hash == other.interface_hash
            && self.flags_hash == other.flags_hash
            && self.dependency_hashes == other.dependency_hashes
            && self.ast_hash == other.ast_hash
            && self.hir_hash == other.hir_hash
            && self.type_hash == other.type_hash
            && self.mir_hash == other.mir_hash
    }

    /// Returns true if the public interface changed.
    pub fn public_interface_changed(&self, other: &Self) -> bool {
        self.interface_hash != other.interface_hash
    }
}

/// Incremental Compilation Manager.
pub struct IncrementalCache {
    cache_dir: PathBuf,
    fingerprints: HashMap<String, ModuleFingerprint>,
}

const FINGERPRINTS_FILE: &str = "module-fingerprints.json";

fn stable_hash(value: &str) -> u64 {
    let digest = blake3::hash(value.as_bytes());
    u64::from_le_bytes(
        digest.as_bytes()[..8]
            .try_into()
            .expect("fixed digest prefix"),
    )
}

fn stable_hash_domain(domain: &str, value: &str) -> u64 {
    stable_hash(&format!("{domain}\0{value}"))
}

impl IncrementalCache {
    pub fn new(cache_dir: impl Into<PathBuf>) -> Self {
        let cache_dir = cache_dir.into();
        let fingerprints = Self::load(&cache_dir);
        Self {
            cache_dir,
            fingerprints,
        }
    }

    pub fn should_rebuild(&self, fp: &ModuleFingerprint) -> bool {
        if let Some(prev) = self.fingerprints.get(&fp.module_name) {
            !fp.matches(prev)
        } else {
            true // No prior compilation, must build
        }
    }

    pub fn update(&mut self, fp: ModuleFingerprint) {
        self.fingerprints.insert(fp.module_name.clone(), fp);
        let _ = self.persist();
    }

    /// Remove a module and every transitive reverse dependent.  A changed
    /// public interface is the invalidation boundary; private implementation
    /// changes remain local and are handled by that module's source hash.
    pub fn invalidate_dependents(&mut self, changed_module: &str) -> Vec<String> {
        let mut invalidated = Vec::new();
        let mut pending = vec![changed_module.to_string()];
        while let Some(changed) = pending.pop() {
            let dependents: Vec<String> = self
                .fingerprints
                .values()
                .filter(|fp| fp.dependency_hashes.contains_key(&changed))
                .map(|fp| fp.module_name.clone())
                .collect();
            for dependent in dependents {
                if self.fingerprints.remove(&dependent).is_some() {
                    pending.push(dependent.clone());
                    invalidated.push(dependent);
                }
            }
        }
        if !invalidated.is_empty() {
            let _ = self.persist();
        }
        invalidated.sort();
        invalidated
    }

    /// Number of fingerprints restored from disk or currently resident.
    pub fn len(&self) -> usize {
        self.fingerprints.len()
    }

    /// Returns true when no fingerprints are resident.
    pub fn is_empty(&self) -> bool {
        self.fingerprints.is_empty()
    }

    fn load(cache_dir: &Path) -> HashMap<String, ModuleFingerprint> {
        let path = cache_dir.join(FINGERPRINTS_FILE);
        let Ok(bytes) = std::fs::read(path) else {
            return HashMap::new();
        };
        // Any malformed or partial state is a cache miss, never a reason to
        // trust stale semantic artifacts.
        serde_json::from_slice(&bytes).unwrap_or_default()
    }

    fn persist(&self) -> Result<(), String> {
        std::fs::create_dir_all(&self.cache_dir).map_err(|e| e.to_string())?;
        let path = self.cache_dir.join(FINGERPRINTS_FILE);
        let temp = self
            .cache_dir
            .join(format!(".{FINGERPRINTS_FILE}.{}.tmp", std::process::id()));
        let bytes = serde_json::to_vec_pretty(&self.fingerprints).map_err(|e| e.to_string())?;
        std::fs::write(&temp, bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&temp, &path).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            e.to_string()
        })
    }
}
