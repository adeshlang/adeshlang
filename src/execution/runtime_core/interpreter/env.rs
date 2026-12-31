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
    /// Union of names for scopes captured exclusively by analyzed lambdas.
    pub(crate) captured_names: Option<Box<rustc_hash::FxHashSet<String>>>,
    /// Whether this is the outermost scope of a function call.
    pub(crate) is_call: bool,
    binding_order: Vec<String>,
    /// Parameters that name an array or dictionary of the caller.
    aliases: Vec<(String, Binding)>,
    /// Variables of `let` that got an array, a dictionary or the like. A
    /// parameter or a loop variable can hold a container of somebody else.
    containers: Vec<String>,
}

/// A variable: the scope that holds it and its name there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    pub env: usize,
    pub name: String,
}

impl Env {
    /// The caller's variable that `name` stands for in this scope.
    #[inline]
    pub(crate) fn alias_of(&self, name: &str) -> Option<&Binding> {
        if self.aliases.is_empty() {
            return None;
        }
        self.aliases
            .iter()
            .find_map(|(alias, target)| (alias == name).then_some(target))
    }

    /// Make `name` stand for the caller's variable `target`.
    ///
    /// `target` must hold a value, not be an alias itself, and belong to a
    /// scope that outlives this one or its next `reset`.
    pub(crate) fn alias(&mut self, name: String, target: Binding) {
        self.values.remove(&name);
        self.aliases.retain(|(alias, _)| *alias != name);
        self.aliases.push((name, target));
    }

    /// Every parameter that stands for a variable of the caller.
    pub(crate) fn aliases(&self) -> &[(String, Binding)] {
        &self.aliases
    }
}

impl Env {
    /// Note that `let` declared `name`, so that instances in its value end with
    /// this scope.
    pub(crate) fn note_container(&mut self, name: &str) {
        let is_container = matches!(
            self.values.get(name),
            Some(
                Value::Array(_)
                    | Value::RawArray(..)
                    | Value::DynArray(_)
                    | Value::Tuple(_)
                    | Value::Object(_)
                    | Value::Set(_)
            )
        );
        if is_container && !self.is_container(name) {
            self.containers.push(name.to_string());
        }
    }

    pub(crate) fn is_container(&self, name: &str) -> bool {
        self.containers.iter().any(|container| container == name)
    }

    /// Declaration order of currently tracked bindings.
    pub(crate) fn binding_order_snapshot(&self) -> Vec<String> {
        self.binding_order.clone()
    }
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
            captured_names: None,
            is_call: false,
            binding_order: Vec::new(),
            aliases: Vec::new(),
            containers: Vec::new(),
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
            captured_names: None,
            is_call: false,
            binding_order: Vec::with_capacity(cap),
            aliases: Vec::new(),
            containers: Vec::new(),
        }
    }

    /// Store a binding, recording its declaration order for scope teardown.
    /// Overwriting a live binding does not change its position.
    pub fn insert_value(&mut self, name: String, value: Value) -> Option<Value> {
        use std::collections::hash_map::Entry;
        if !self.aliases.is_empty() {
            // The name now has a value of its own.
            self.aliases.retain(|(alias, _)| *alias != name);
        }
        match self.values.entry(name) {
            Entry::Occupied(mut slot) => Some(slot.insert(value)),
            Entry::Vacant(slot) => {
                self.binding_order.push(slot.key().clone());
                slot.insert(value);
                None
            }
        }
    }

    /// Forget the previous iteration without accumulating stale drop-order keys.
    pub(crate) fn clear_tail_bindings(&mut self) {
        self.values.clear();
        self.type_ann.clear();
        self.binding_order.clear();
        self.aliases.clear();
        self.containers.clear();
    }

    /// Reset the environment for reuse (scope recycling).
    ///
    /// This allows environments to be pooled and reused for performance,
    /// while reclaiming pathological high-watermark memory allocations.
    #[inline]
    pub fn reset(&mut self, enclosing: Option<usize>) {
        // Release declared bindings in reverse order. Some legacy snapshot
        // paths populate the map directly and are cleared afterwards.
        let already_unwinding = std::thread::panicking();
        let mut first_panic = None;
        for name in self.binding_order.drain(..).rev() {
            let value = self.values.remove(&name);
            if let Err(payload) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(value)))
            {
                if first_panic.is_none() {
                    first_panic = Some(payload);
                }
            }
        }
        self.aliases.clear();
        self.containers.clear();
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
        self.captured_names = None;
        self.is_call = false;
        if let Some(payload) = first_panic {
            if !already_unwinding {
                std::panic::resume_unwind(payload);
            }
        }
    }
}

/// Conservative names read by an anonymous function, including nested
/// closures. Unknown forms require the full environment. Over-capturing a
/// shadowed name is preferable to losing a reference on an unvisited path.
pub(crate) fn closure_names(
    params: &[(String, Option<crate::parsing::ast::Expr>, Option<String>)],
    body: &[Stmt],
) -> Option<rustc_hash::FxHashSet<String>> {
    use crate::parsing::ast::{Expr, ExprKind as E, StmtKind as S};
    type Names = rustc_hash::FxHashSet<String>;
    fn expr(e: &Expr, names: &mut Names) -> bool {
        match &e.kind {
            E::Variable(name) => {
                names.insert(name.clone());
                true
            }
            E::Literal(_) => true,
            E::Assign(name, rhs) => {
                names.insert(name.clone());
                expr(rhs, names)
            }
            E::Unary(_, x)
            | E::Get(x, _)
            | E::OptGet(x, _)
            | E::Grouping(x)
            | E::NonNull(x)
            | E::Update(_, _, x)
            | E::Cast(x, _)
            | E::Format(x, _)
            | E::Try(x)
            | E::Throw(x)
            | E::Spread(x)
            | E::Await(x)
            | E::Spawn(x) => expr(x, names),
            E::Index(x, y)
            | E::Binary(x, _, y)
            | E::Logical(x, _, y)
            | E::Set(x, _, y)
            | E::AssignOp(x, _, y)
            | E::Range(x, y, _) => expr(x, names) && expr(y, names),
            E::Conditional(c, x, y) => expr(c, names) && expr(x, names) && expr(y, names),
            E::Call(f, args, _) | E::OptCall(f, args, _) | E::New(f, args) => {
                expr(f, names) && args.iter().all(|v| expr(v, names))
            }
            E::Array(v) | E::Tuple(v) | E::SetLiteral(v) => v.iter().all(|x| expr(x, names)),
            E::Object(v) => v.iter().all(|(_, x)| expr(x, names)),
            E::Fn(params, body, _) => {
                let Some(inner) = closure_names(params, body) else {
                    return false;
                };
                names.extend(inner);
                true
            }
            _ => false,
        }
    }
    fn stmt(s: &Stmt, names: &mut Names) -> bool {
        match &s.kind {
            S::Return(e) | S::Let(_, e, ..) => e.as_ref().is_none_or(|x| expr(x, names)),
            S::ExprStmt(e) => expr(e, names),
            S::Block(body) => body.iter().all(|s| stmt(s, names)),
            S::If {
                cond,
                then_branch,
                else_branch,
            } => {
                expr(cond, names)
                    && stmt(then_branch, names)
                    && else_branch.as_ref().is_none_or(|s| stmt(s, names))
            }
            S::While { cond, body } => expr(cond, names) && stmt(body, names),
            S::Defer(body) | S::UnsafeBlock(body) => stmt(body, names),
            S::TryCatch {
                try_block,
                catch_block,
                ..
            } => stmt(try_block, names) && stmt(catch_block, names),
            _ => false,
        }
    }
    let mut names = Names::default();
    let known = params
        .iter()
        .all(|(_, e, _)| e.as_ref().is_none_or(|x| expr(x, &mut names)))
        && body.iter().all(|s| stmt(s, &mut names));
    known.then_some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_releases_bindings_in_reverse_declaration_order() {
        use crate::parsing::ast::NativeFn;
        use std::sync::Mutex;
        struct Record(usize, Arc<Mutex<Vec<usize>>>);
        impl Drop for Record {
            fn drop(&mut self) {
                self.1.lock().unwrap().push(self.0);
            }
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut scope = Env::new(None);
        for index in 0..8 {
            let record = Record(index, Arc::clone(&log));
            scope.insert_value(
                format!("binding{index}"),
                Value::Function(NativeFn(Arc::new(move |_, _| {
                    let _ = &record;
                    Ok(Value::Null)
                }))),
            );
        }
        scope.reset(None);
        assert_eq!(*log.lock().unwrap(), (0..8).rev().collect::<Vec<_>>());
    }

    #[test]
    fn reset_clears_large_scopes() {
        let mut scope = Env::new(Some(1));
        for i in 0..1100 {
            let name = i.to_string();
            scope.values.insert(name.clone(), Value::Bool(true));
            scope.exports.insert(name.clone(), Value::Bool(true));
            scope.consts.insert(name.clone(), true);
            scope.type_ann.insert(name.clone(), Some("bool".into()));
            scope
                .ownership
                .insert(name, Arc::new(OwnershipTracker::new_unique()));
        }
        scope.reset(None);
        assert!(scope.values.is_empty() && scope.exports.is_empty());
        assert!(scope.consts.is_empty() && scope.type_ann.is_empty());
        assert!(scope.ownership.is_empty() && scope.enclosing.is_none());
    }
}
