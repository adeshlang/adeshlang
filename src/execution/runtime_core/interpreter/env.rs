//! Environment (scope) management for the interpreter.
//!
//! This module defines the `Env` structure used for variable scoping
//! with support for exports, constants, ownership tracking, and defer statements.

use crate::parsing::ast::{Stmt, Value};
use crate::utils::memory::OwnershipTracker;
use rustc_hash::FxHashMap as HashMap;
use std::sync::Arc;

/// Environment for variable scopes - optimized with FxHashMap.
///
/// Most scopes only use values + enclosing; other fields use lazy initialization.
/// Supports:
/// - Variable storage with fast lookup
/// - Module exports
/// - Constant tracking
/// - Type annotations
/// - Ownership tracking
/// - Defer statements (LIFO execution)
pub struct Env {
    pub values: HashMap<String, Value>,
    pub enclosing: Option<usize>,
    pub exports: HashMap<String, Value>,
    pub consts: HashMap<String, bool>,
    pub type_ann: HashMap<String, Option<String>>,
    pub ownership: HashMap<String, Arc<OwnershipTracker>>,
    pub defers: Vec<Box<Stmt>>, // Defer stack for LIFO execution
    pub is_captured: bool,
}

impl Env {
    /// Create a new environment with optional enclosing scope.
    #[inline]
    pub fn new(enclosing: Option<usize>) -> Self {
        Self {
            values: HashMap::default(),
            enclosing,
            exports: HashMap::default(),
            consts: HashMap::default(),
            type_ann: HashMap::default(),
            ownership: HashMap::default(),
            defers: Vec::new(),
            is_captured: false,
        }
    }

    /// Create a new environment with pre-allocated capacity for values.
    #[inline]
    pub fn with_capacity(enclosing: Option<usize>, cap: usize) -> Self {
        Self {
            values: HashMap::with_capacity_and_hasher(cap, Default::default()),
            enclosing,
            exports: HashMap::default(),
            consts: HashMap::default(),
            type_ann: HashMap::default(),
            ownership: HashMap::default(),
            defers: Vec::new(),
            is_captured: false,
        }
    }

    /// Reset the environment for reuse (scope recycling).
    ///
    /// This allows environments to be pooled and reused for performance,
    /// while reclaiming pathological high-watermark memory allocations.
    #[inline]
    pub fn reset(&mut self, enclosing: Option<usize>) {
        self.values.clear();
        if self.values.capacity() > 1024 {
            self.values.shrink_to(64);
        }
        self.enclosing = enclosing;
        self.exports.clear();
        if self.exports.capacity() > 256 {
            self.exports.shrink_to_fit();
        }
        self.consts.clear();
        if self.consts.capacity() > 256 {
            self.consts.shrink_to_fit();
        }
        self.type_ann.clear();
        if self.type_ann.capacity() > 256 {
            self.type_ann.shrink_to_fit();
        }
        self.ownership.clear();
        if self.ownership.capacity() > 256 {
            self.ownership.shrink_to_fit();
        }
        self.defers.clear();
        if self.defers.capacity() > 64 {
            self.defers.shrink_to_fit();
        }
        self.is_captured = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_clears_large_scopes() {
        let mut scope = Env::new(Some(1));
        for i in 0..1100 {
            let name = i.to_string();
            scope.values.insert(name.clone(), Value::Bool(true));
            scope.exports.insert(name.clone(), Value::Bool(true));
            scope.consts.insert(name.clone(), true);
            scope.type_ann.insert(name.clone(), Some("bool".into()));
            scope.ownership.insert(name, Arc::new(OwnershipTracker::new_unique()));
        }
        scope.reset(None);
        assert!(scope.values.is_empty() && scope.exports.is_empty());
        assert!(scope.consts.is_empty() && scope.type_ann.is_empty());
        assert!(scope.ownership.is_empty() && scope.enclosing.is_none());
    }
}
