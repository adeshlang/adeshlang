//! Core struct definition and scope management utilities for the Exec runtime.
//!
//! This module contains the main `Exec` struct and fundamental operations for
//! scope lifecycle management including acquisition, release, and defer handling.

use rustc_hash::FxHashMap;
use std::sync::{Arc, Mutex};

use crate::execution::runtime_core::{Env, flow::ExecFlow};
use crate::parsing::ast::{NativeEffect, Stmt, UserFn};

/// The main execution context for the language runtime.
///
/// Manages environment scopes, native side effects, and class context for visibility checking.
pub struct Exec {
    pub(in crate::execution::runtime_core) envs: Vec<Env>,
    pub(in crate::execution::runtime_core) current: usize,
    pub(in crate::execution::runtime_core) free_envs: Vec<usize>, // Free list for scope recycling (memory safety)
    pub(in crate::execution::runtime_core) native_side_effects:
        Option<Arc<Mutex<Vec<NativeEffect>>>>,
    // Track current class context for visibility checking
    pub(in crate::execution::runtime_core) current_class_context: Option<String>,
    // Optional method cache for extended methods on enums/structs
    pub(in crate::execution::runtime_core) method_cache:
        Option<FxHashMap<(std::sync::Arc<str>, std::sync::Arc<str>), UserFn>>,
    // Memoization cache for pure recursive numeric function evaluations
    pub(in crate::execution::runtime_core) recursion_memo:
        FxHashMap<(String, i64), crate::parsing::ast::Value>,
    // Purity status cache for user functions
    pub(in crate::execution::runtime_core) pure_fn_cache: FxHashMap<String, bool>,
}

impl Exec {
    /// Acquire a scope - either recycle from free list or create new (Rust-like memory safety)
    #[inline]
    pub(in crate::execution::runtime_core) fn acquire_scope(
        &mut self,
        enclosing: Option<usize>,
    ) -> usize {
        if let Some(idx) = self.free_envs.pop() {
            if idx < self.envs.len() {
                self.envs[idx].reset(enclosing);
                return idx;
            }
        }
        self.envs.push(Env::new(enclosing));
        self.envs.len() - 1
    }

    /// Release a scope back to free list (like Rust's drop - deterministic cleanup)
    #[inline]
    pub(in crate::execution::runtime_core) fn release_scope(&mut self, idx: usize) {
        if idx > 0 && idx < self.envs.len() {
            // Clear immediately to release owned values (deterministic drop)
            self.envs[idx].reset(None);
            self.free_envs.push(idx);
        }
    }

    /// Execute a block of statements with proper flow control and defer handling.
    pub(in crate::execution::runtime_core) fn exec_block(
        &mut self,
        stmts: &Vec<Stmt>,
    ) -> Result<ExecFlow, String> {
        let mut flow = Ok(ExecFlow::Next);
        for s in stmts {
            flow = self.exec_stmt(s);
            if !matches!(flow, Ok(ExecFlow::Next)) {
                break;
            }
        }
        // An error of a deferred block replaces any other way to leave.
        self.exec_defers()?;
        flow
    }

    /// Runs the deferred blocks of the scope, the last one first. All of them
    /// run. If one lets an error out, that is the result, the last one if there
    /// are more.
    pub(in crate::execution::runtime_core) fn exec_defers(&mut self) -> Result<(), String> {
        let mut result = Ok(());
        while let Some(block) = self.envs[self.current].defers.pop() {
            if let Err(error) = self.exec_stmt(&block) {
                result = Err(error);
            }
        }
        result
    }
}
