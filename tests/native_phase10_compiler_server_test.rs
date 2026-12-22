//! Phase 10 Compiler Server Daemon Persistence E2E Test Suite.
//!
//! Validates:
//! - Persistent compiler cache survival across successive valid and failed compilations.

#![allow(dead_code, unused_imports)]

use adesh_codegen::compiler_server::CompilerServer;
use tempfile::tempdir;

#[test]
fn test_compiler_server_persistence_and_recovery() {
    let mut server = CompilerServer::new();

    // 1. Initial valid compile
    assert!(server.compile_module("mod_a", "fn a() {}").is_ok());
    assert_eq!(server.cached_modules_count(), 1);
    assert_eq!(server.cached_mir_modules_count(), 1);

    // 2. Syntax error compile — must fail without wiping existing cache
    assert!(
        server
            .compile_module("mod_bad", "syntax_error_intentional")
            .is_err()
    );
    assert_eq!(server.cached_modules_count(), 1);

    // 3. Second valid compile
    assert!(server.compile_module("mod_b", "fn b() {}").is_ok());
    assert_eq!(server.cached_modules_count(), 2);
    assert_eq!(server.total_compilations(), 3);
}

#[test]
fn test_compiler_server_persists_and_reuses_semantic_artifacts() {
    let dir = tempdir().expect("tempdir");
    let source = "fn cached() {}";

    let mut first = CompilerServer::with_cache_dir(dir.path());
    assert!(first.compile_module("cached", source).is_ok());
    assert_eq!(first.cached_mir_modules_count(), 1);
    drop(first);

    let mut restored = CompilerServer::with_cache_dir(dir.path());
    assert_eq!(restored.cached_modules_count(), 1);
    assert_eq!(restored.cached_mir_modules_count(), 1);
    assert!(restored.compile_module("cached", source).is_ok());
    assert_eq!(restored.total_compilations(), 1);

    // A failed request must not overwrite the valid persisted entry.
    assert!(
        restored
            .compile_module("cached", "syntax_error_intentional")
            .is_err()
    );
    drop(restored);
    let recovered = CompilerServer::with_cache_dir(dir.path());
    assert_eq!(recovered.cached_modules_count(), 1);
}
