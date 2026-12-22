//! Phase 10 Incremental Compilation Cache E2E Test Suite.
//!
//! Validates:
//! - Module fingerprinting across source and public interface signatures.
//! - Accurate cache hit vs rebuild decisions.

#![allow(dead_code, unused_imports)]

use adesh_codegen::package::{IncrementalCache, ModuleFingerprint};
use std::collections::BTreeMap;
use tempfile::tempdir;

#[test]
fn test_incremental_cache_invalidation() {
    let dir = tempdir().expect("tempdir");
    let mut cache = IncrementalCache::new(dir.path());

    let fp1 = ModuleFingerprint::compute(
        "parser",
        "fn parse() -> i32 { 1 }",
        "fn parse() -> i32;",
        "-O2",
        BTreeMap::new(),
    );

    assert!(cache.should_rebuild(&fp1));
    cache.update(fp1.clone());
    assert!(!cache.should_rebuild(&fp1));

    // Internal change only
    let fp2 = ModuleFingerprint::compute(
        "parser",
        "fn parse() -> i32 { 2 }",
        "fn parse() -> i32;",
        "-O2",
        BTreeMap::new(),
    );

    assert!(cache.should_rebuild(&fp2));
    assert!(!fp1.public_interface_changed(&fp2));
}

#[test]
fn test_incremental_cache_persists_stage_fingerprints_across_process_state() {
    let dir = tempdir().expect("tempdir");
    let fp = ModuleFingerprint::compute_from_stages(
        "parser",
        "source",
        "pub parse",
        "debug",
        BTreeMap::new(),
        "ast-v1",
        "hir-v1",
        "types-v1",
        "mir-v1",
    );

    let mut first = IncrementalCache::new(dir.path());
    first.update(fp.clone());
    drop(first);

    let restored = IncrementalCache::new(dir.path());
    assert_eq!(restored.len(), 1);
    assert!(!restored.should_rebuild(&fp));

    let changed_mir = ModuleFingerprint::compute_from_stages(
        "parser",
        "source",
        "pub parse",
        "debug",
        BTreeMap::new(),
        "ast-v1",
        "hir-v1",
        "types-v1",
        "mir-v2",
    );
    assert!(restored.should_rebuild(&changed_mir));
}

#[test]
fn test_incremental_cache_invalidates_transitive_dependents_and_rejects_corruption() {
    let dir = tempdir().expect("tempdir");
    let mut cache = IncrementalCache::new(dir.path());

    let core = ModuleFingerprint::compute("core", "core-v1", "pub core", "debug", BTreeMap::new());
    let mut app_deps = BTreeMap::new();
    app_deps.insert("core".to_string(), core.interface_hash);
    let app = ModuleFingerprint::compute("app", "app-v1", "pub app", "debug", app_deps);
    let mut bin_deps = BTreeMap::new();
    bin_deps.insert("app".to_string(), app.interface_hash);
    let bin = ModuleFingerprint::compute("bin", "bin-v1", "pub bin", "debug", bin_deps);
    cache.update(core);
    cache.update(app);
    cache.update(bin);

    let invalidated = cache.invalidate_dependents("core");
    assert_eq!(invalidated, vec!["app", "bin"]);
    assert_eq!(cache.len(), 1);

    std::fs::write(dir.path().join("module-fingerprints.json"), b"not-json")
        .expect("corrupt cache index");
    let recovered = IncrementalCache::new(dir.path());
    assert_eq!(recovered.len(), 0);
    assert!(recovered.should_rebuild(&ModuleFingerprint::compute(
        "core",
        "core-v1",
        "pub core",
        "debug",
        BTreeMap::new(),
    )));
}
