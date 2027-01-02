//! Core lowering infrastructure and main entry point
//!
//! This module contains the main HIR to LIR transformation entry point,
//! context structures, and core initialization logic.

use super::super::{BlockId, LirFunction, LirInst, LirModule, LirType, ValueId};
use crate::backends::common::instance_readers::Readers;
use crate::parsing::drop_insertion::DropPlan;
use crate::parsing::hir::{HirClass, HirExpr, HirFunction, HirMethod, HirModule, HirStmt};
use crate::parsing::hir_passes::plan_function_drops;
use crate::utils::collections::FastSet;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};

use super::functions::{
    Assigned, collect_assigned_from_stmt, lower_class_def, lower_decorator_application,
    lower_hir_function,
};
use super::statements::lower_stmt;

/// Helpers the shipped class stdlibs call by bare name (`path_current`,
/// `envGet`, `io_stdout_write`). Cranelift lowers those calls through
/// `jit_call_builtin`, which already resolves the stdlib registry.
fn registered_stdlib_helper(name: &str) -> bool {
    use std::sync::OnceLock;
    static NAMES: OnceLock<HashSet<String>> = OnceLock::new();
    NAMES
        .get_or_init(|| {
            crate::stdlib::create_stdlib()
                .all_names()
                .into_iter()
                .map(str::to_string)
                .collect()
        })
        .contains(name)
}

/// Global counter for generating unique lambda names
static LAMBDA_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Generate a unique lambda function name
#[inline]
pub(super) fn next_lambda_name() -> String {
    let id = LAMBDA_COUNTER.fetch_add(1, Ordering::SeqCst);
    format!("__lambda_{}", id)
}

fn note_float_fields(
    lir: &mut LirModule,
    name: &str,
    fields: &[(String, crate::parsing::hir::HirType)],
) {
    let floats: Vec<String> = fields
        .iter()
        .filter(|(_, ty)| {
            use crate::parsing::hir::HirType;
            matches!(ty, HirType::Float | HirType::F64 | HirType::F32)
        })
        .map(|(field, _)| field.clone())
        .collect();
    if !floats.is_empty() {
        lir.float_fields.insert(name.to_string(), floats);
    }
}

fn seed_class_metadata(lir: &mut LirModule, class: &HirClass) {
    lir.class_names.insert(class.name.clone());
    if let Some(parent) = &class.extends {
        lir.class_parents.insert(class.name.clone(), parent.clone());
        lir.class_names.insert(parent.clone());
    }
    let methods = class.methods.iter().chain(&class.static_methods);
    let methods = methods.map(|method| method.name.clone()).collect();
    lir.class_methods.insert(class.name.clone(), methods);
    for method in &class.static_methods {
        let symbol = format!("{}__static_{}", class.name, method.name);
        lir.static_methods.insert(symbol);
    }
    note_float_fields(lir, &class.name, &class.field_types);
    let defaults: Vec<_> = class
        .fields
        .iter()
        .filter_map(|(field, value)| Some((field.clone(), value.clone()?)))
        .collect();
    if !defaults.is_empty() {
        lir.field_defaults.insert(class.name.clone(), defaults);
    }
    let has_ctor = class
        .methods
        .iter()
        .any(|m| m.name == "__ctor__" || m.name == "constructor" || m.name == class.name);
    if has_ctor {
        lir.class_ctors.insert(class.name.clone());
    }
}

/// Context for lowering HIR to LIR
pub(super) struct LowerCtx {
    pub(super) current_block: BlockId,
    pub(super) loop_exit: Option<BlockId>,
    pub(super) loop_cond: Option<BlockId>, // Loop condition block for `continue`
    pub(super) loop_idx_var: Option<String>, // Loop index variable for `jump N` in for-in array loops
    pub(super) loop_cond_block: Option<BlockId>, // Condition block for `jump N` in for-in array loops
    pub(super) catch_block: Option<BlockId>,     // For try/catch exception handling
    pub(super) decorated_fn_names: HashSet<String>, // Names of decorated functions (use call_indirect)
    pub(super) enum_variants: std::collections::HashMap<String, (String, String)>,
    pub(super) value_types: std::collections::HashMap<ValueId, LirType>, // Track the type of each value
    pub(super) var_types: std::collections::HashMap<String, LirType>, // Track the type of each variable by name
    pub(super) ptr_elem_sizes: std::collections::HashMap<ValueId, i64>, // Track pointer element sizes by value
    pub(super) var_ptr_elem_sizes: std::collections::HashMap<String, i64>, // Track pointer element sizes per variable
    /// Variables whose value something else keeps: their scope leaves it alone.
    pub(super) kept_locals: HashSet<String>,
    pub(super) drop_kinds: std::collections::HashMap<String, DropLoweringKind>, // Track RC vs Weak for drop lowering
    pub(super) in_unsafe_context: bool, // Track whether we're inside an unsafe block
    /// Stack of defer scopes. Each scope is a list of defer blocks registered in that scope.
    /// Defers execute in LIFO order at scope exit. This is compile-time inlining (zero runtime overhead).
    pub(super) defer_scopes: Vec<Vec<Box<HirStmt>>>,
    /// Parallel to `defer_scopes`: droppable locals bound in each scope (Shared/Weak/Owned).
    /// Used on call-exception edges where DropPlan location events are not available.
    pub(super) drop_scopes: Vec<Vec<String>>,
    /// Records `defer_scopes.len()` at each loop body entry, so `break`/`continue`
    /// know how many scopes to unwind (emit defers) before jumping.
    pub(super) loop_defer_depths: Vec<usize>,
    /// Records `defer_scopes.len()` at each `try` block entry, so `throw` inside
    /// `try` only unwinds defers registered inside that `try` block.
    pub(super) try_defer_depths: Vec<usize>,
    /// When true, `insert_exception_check` is a no-op. Set while inlining defer
    /// bodies during throw/return unwinding so a pending exception does not
    /// abort the remaining LIFO cleanup (Cranelift NJIT previously only ran
    /// the innermost defer after `__throw`).
    pub(super) suppress_exception_checks: bool,
    /// Locals that are both captured by a nested lambda/IIFE and mutated.
    /// Stored as 1-element array "cells" so captures share the binding
    /// (interpreter-style by-reference capture) instead of by-value copies.
    pub(super) boxed_vars: HashSet<String>,
    /// Variables declared with an integer type.
    pub(super) int_vars: std::collections::HashMap<String, LirType>,
    /// Integer type of values that came from a declared variable or from
    /// checked arithmetic. Other values count as `i64`.
    pub(super) int_values: std::collections::HashMap<ValueId, LirType>,
    /// Values and variables that can hold a BigInt instead of a word.
    pub(super) big_values: HashSet<ValueId>,
    pub(super) big_vars: HashSet<String>,
    /// Instances that the expressions being compiled own only while they run.
    pub(super) readers: Readers<ValueId>,
    /// The variables of loops over containers.
    pub(super) loop_vars: HashSet<String>,
}

pub(super) fn default_enum_variants() -> std::collections::HashMap<String, (String, String)> {
    let mut map = std::collections::HashMap::new();
    map.insert(
        "None".to_string(),
        ("Option".to_string(), "None".to_string()),
    );
    map.insert(
        "Option::None".to_string(),
        ("Option".to_string(), "None".to_string()),
    );
    map.insert(
        "Some".to_string(),
        ("Option".to_string(), "Some".to_string()),
    );
    map.insert(
        "Option::Some".to_string(),
        ("Option".to_string(), "Some".to_string()),
    );
    map.insert("Ok".to_string(), ("Result".to_string(), "Ok".to_string()));
    map.insert(
        "Result::Ok".to_string(),
        ("Result".to_string(), "Ok".to_string()),
    );
    map.insert("Err".to_string(), ("Result".to_string(), "Err".to_string()));
    map.insert(
        "Result::Err".to_string(),
        ("Result".to_string(), "Err".to_string()),
    );
    map
}

pub(super) fn collect_enum_variants(
    hir: &HirModule,
) -> std::collections::HashMap<String, (String, String)> {
    let mut map = default_enum_variants();
    for e in &hir.enums {
        for (var_name, _) in &e.variants {
            let qualified = format!("{}::{}", e.name, var_name);
            map.insert(qualified, (e.name.clone(), var_name.clone()));
            map.insert(var_name.clone(), (e.name.clone(), var_name.clone()));
        }
    }
    fn scan_stmts(
        stmts: &[HirStmt],
        map: &mut std::collections::HashMap<String, (String, String)>,
    ) {
        for s in stmts {
            match s {
                HirStmt::Block(inner) => scan_stmts(inner, map),
                _ => {}
            }
        }
    }
    scan_stmts(&hir.statements, &mut map);
    map
}

type StringArgMap = std::collections::HashMap<String, Vec<bool>>;

/// For each called function name, records per argument position whether every
/// call site passes a string. Untyped parameters otherwise lower to a raw word,
/// and backends print the string pointer as a number.
fn collect_string_only_args(hir: &HirModule) -> StringArgMap {
    use crate::parsing::hir::{BinOp, HirExpr, HirLiteral};
    fn is_string(e: &HirExpr) -> bool {
        match e {
            HirExpr::Literal(HirLiteral::String(_)) => true,
            HirExpr::BinaryOp(l, BinOp::Add, r) => is_string(l) || is_string(r),
            _ => false,
        }
    }
    fn expr(e: &HirExpr, out: &mut StringArgMap) {
        match e {
            HirExpr::Call(callee, args, _) => {
                if let HirExpr::LoadVar(name) = callee.as_ref() {
                    let flags = out
                        .entry(name.clone())
                        .or_insert_with(|| vec![true; args.len()]);
                    for (i, a) in args.iter().enumerate() {
                        let s = is_string(a);
                        if i < flags.len() {
                            flags[i] &= s;
                        } else {
                            flags.push(false);
                        }
                    }
                    // A call with fewer args leaves later positions unproven.
                    for f in flags.iter_mut().skip(args.len()) {
                        *f = false;
                    }
                } else {
                    expr(callee, out);
                }
                args.iter().for_each(|a| expr(a, out));
            }
            HirExpr::MethodCall(t, _, args) => {
                expr(t, out);
                args.iter().for_each(|a| expr(a, out));
            }
            HirExpr::BinaryOp(l, _, r) | HirExpr::Index(l, r) | HirExpr::Range(l, r, _) => {
                expr(l, out);
                expr(r, out);
            }
            HirExpr::Conditional(c, a, b) => {
                expr(c, out);
                expr(a, out);
                expr(b, out);
            }
            HirExpr::UnaryOp(_, x)
            | HirExpr::StoreVar(_, x)
            | HirExpr::MemberAccess(x, _)
            | HirExpr::OptionalGet(x, _)
            | HirExpr::NonNull(x)
            | HirExpr::Spread(x)
            | HirExpr::Await(x)
            | HirExpr::Format(x, _) => expr(x, out),
            HirExpr::SetMember(t, _, v) => {
                expr(t, out);
                expr(v, out);
            }
            HirExpr::ArrayLiteral(xs)
            | HirExpr::SetLiteral(xs)
            | HirExpr::TupleLiteral(xs)
            | HirExpr::NewInstance(_, xs) => xs.iter().for_each(|a| expr(a, out)),
            HirExpr::ObjectLiteral(fs) | HirExpr::StructLiteral(_, fs) => {
                fs.iter().for_each(|(_, v)| expr(v, out))
            }
            HirExpr::Lambda(_, body, _) => stmts(body, out),
            _ => {}
        }
    }
    fn stmt(s: &HirStmt, out: &mut StringArgMap) {
        match s {
            HirStmt::Let { init: Some(e), .. }
            | HirStmt::LetTuple { init: Some(e), .. }
            | HirStmt::Expr(e)
            | HirStmt::Return(Some(e))
            | HirStmt::Throw(e) => expr(e, out),
            HirStmt::Assign { target, value, .. } => {
                expr(target, out);
                expr(value, out);
            }
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                expr(cond, out);
                stmt(then_branch, out);
                if let Some(e) = else_branch {
                    stmt(e, out);
                }
            }
            HirStmt::While { cond, body } => {
                expr(cond, out);
                stmt(body, out);
            }
            HirStmt::ForIn { iter, body, .. } => {
                expr(iter, out);
                stmt(body, out);
            }
            HirStmt::Block(b) => stmts(b, out),
            HirStmt::FunctionDef { body, .. } => stmts(body, out),
            HirStmt::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                stmt(try_block, out);
                stmt(catch_block, out);
            }
            HirStmt::Extend { methods, .. } => methods.iter().for_each(|m| stmts(&m.body, out)),
            HirStmt::ClassDef(c) => c.methods.iter().for_each(|m| stmts(&m.body, out)),
            _ => {}
        }
    }
    fn stmts(ss: &[HirStmt], out: &mut StringArgMap) {
        ss.iter().for_each(|s| stmt(s, out));
    }
    let mut out = StringArgMap::new();
    stmts(&hir.statements, &mut out);
    for f in &hir.functions {
        stmts(&f.body, &mut out);
    }
    for c in &hir.classes {
        c.methods.iter().for_each(|m| stmts(&m.body, &mut out));
    }
    out
}

fn infer_string_params(func: &mut HirFunction, string_args: &StringArgMap) {
    let Some(flags) = string_args.get(&func.name) else {
        return;
    };
    for (i, (name, ty, default)) in func.params.iter_mut().enumerate() {
        if ty.is_none()
            && default.is_none()
            && !name.starts_with("...")
            && flags.get(i).copied().unwrap_or(false)
        {
            *ty = Some(crate::parsing::hir::HirType::String);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DropLoweringKind {
    Shared,
    Weak,
    Borrow,
    /// Heap-backed language values (arrays/objects/strings) that need a
    /// runtime drop helper when the lowering plan ends their lifetime.
    Owned,
    /// What a `catch` got. It has no static type: an instance is given up, any
    /// other value is left alone.
    Caught,
    /// An ARC reference or a handle, released by this function.
    Mixed(&'static str),
    Unknown,
}

/// The variables of the module without a declared type that hold floats: those
/// that get nothing else, wherever the program assigns them, and those that
/// start as one. The type checker keeps the latter floats, and a value that it
/// does not know is checked when it is stored.
fn float_globals(hir: &HirModule, results: &FastSet<String>) -> FastSet<String> {
    let mut floats = FastSet::default();
    let mut starts_as_float = FastSet::default();
    for stmt in &hir.statements {
        if let HirStmt::Let {
            name,
            ty: None,
            init: Some(init),
            ..
        } = stmt
        {
            if is_float(init, &starts_as_float, results) {
                starts_as_float.insert(name.clone());
            }
            floats.insert(name.clone());
        }
    }
    let nested_classes = hir.statements.iter().filter_map(|stmt| match stmt {
        HirStmt::ClassDef(class) => Some(class),
        _ => None,
    });
    let methods = hir
        .classes
        .iter()
        .chain(nested_classes)
        .flat_map(|class| &class.methods);
    let functions = hir
        .functions
        .iter()
        .flat_map(|function| function.body.iter())
        .chain(methods.flat_map(|method| method.body.iter()))
        .map(|stmt| (stmt, false));
    let module = hir.statements.iter().map(|stmt| (stmt, true));
    let program: Vec<(&HirStmt, bool)> = functions.chain(module).collect();
    // One that is no float can disprove others.
    loop {
        let before = floats.len();
        for (stmt, in_module) in &program {
            collect_assigned_from_stmt(stmt, &mut |assigned| match assigned {
                // A function has its own variables.
                Assigned::Declared(..) | Assigned::Loop(_) if !in_module => {}
                Assigned::Declared(name, value) | Assigned::Value(name, value) => {
                    if !starts_as_float.contains(name) && !is_float(value, &floats, results) {
                        floats.remove(name);
                    }
                }
                Assigned::Loop(name) | Assigned::Unpacked(name) => {
                    starts_as_float.remove(name);
                    floats.remove(name);
                }
                Assigned::Updated(_) => {}
            });
        }
        if floats.len() == before {
            return floats;
        }
    }
}

/// Whether `expr` is a float for certain, if the variables `floats` and what
/// the functions `results` return are.
fn is_float(expr: &HirExpr, floats: &FastSet<String>, results: &FastSet<String>) -> bool {
    use crate::parsing::hir::{BinOp, HirLiteral, UnaryOp};
    match expr {
        HirExpr::Literal(HirLiteral::Float(_) | HirLiteral::F64(_)) => true,
        HirExpr::LoadVar(name) => floats.contains(name),
        HirExpr::Call(callee, ..) => {
            matches!(callee.as_ref(), HirExpr::LoadVar(name) if results.contains(name))
        }
        HirExpr::UnaryOp(UnaryOp::Neg, inner) => is_float(inner, floats, results),
        HirExpr::BinaryOp(l, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div, r) => {
            let is_number = |expr: &HirExpr| {
                is_float(expr, floats, results)
                    || matches!(
                        expr,
                        HirExpr::Literal(HirLiteral::Int(_) | HirLiteral::I64(_))
                    )
            };
            (is_float(l, floats, results) || is_float(r, floats, results))
                && is_number(l)
                && is_number(r)
        }
        _ => false,
    }
}

/// Main entry point: Convert HIR module to LIR module
/// Whether the program names a field or key like the count of a container, other
/// than by reading it.
fn names_count_field(hir: &HirModule) -> bool {
    /// Looks at the debug form, which has every name in quotes, also in
    /// constructs added later. What it takes for a field only costs time.
    #[derive(Default)]
    struct Names {
        /// The end of what was written before.
        tail: String,
        found: bool,
    }
    impl std::fmt::Write for Names {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            for c in text.chars() {
                if let Some(name) = self.tail.strip_suffix('"')
                    && let Some((before, name)) = name.rsplit_once('"')
                    && matches!(name, "len" | "length" | "capacity" | "metadata_size")
                {
                    // `MemberAccess(target, "length")`
                    self.found |= !(before.ends_with(", ") && c == ')');
                }
                if self.tail.len() >= 40 {
                    let keep = self.tail.char_indices().nth_back(19);
                    self.tail.drain(..keep.map_or(0, |(at, _)| at));
                }
                self.tail.push(c);
            }
            if self.found {
                Err(std::fmt::Error)
            } else {
                Ok(())
            }
        }
    }
    let mut names = Names::default();
    // An error only means that the search is over.
    let _ = std::fmt::write(&mut names, format_args!("{hir:?}"));
    names.found
}

pub fn hir_to_lir(hir: &HirModule) -> Result<LirModule, String> {
    let copying = crate::backends::native::struct_params::copy_changed_structs(hir);
    // A function of this representation has one variable for each name.
    let hir = copying.as_ref().unwrap_or(hir);
    let mut renamed = crate::backends::native::loop_variables::assign_captured(hir)
        .unwrap_or_else(|| hir.clone());
    crate::backends::native::scalar_structs::rename_hiding_in_module(&mut renamed);
    let hir = &renamed;
    let mut lir = LirModule::new();
    lir.has_count_fields = names_count_field(hir);

    // Collect global variables from top-level statements
    // This allows backends (like Native JIT) to allocate storage for them
    for stmt in &hir.statements {
        match stmt {
            // Functions are lowered before the top-level code that imports.
            HirStmt::Import { path, alias } | HirStmt::ImportDefault { path, alias } => {
                lir.imports.insert(alias.clone(), path.clone());
            }
            HirStmt::Let { name, ty, .. } => {
                let lir_type = super::types::hir_type_to_lir(ty.as_ref());
                lir.globals.insert(name.clone(), lir_type);
            }
            HirStmt::LetTuple { names, .. } => {
                for name in names {
                    // Tuples are usually generic, default to I64 (dynamic)
                    lir.globals.insert(name.clone(), LirType::I64);
                }
            }
            HirStmt::ClassDef(class) => {
                // Class objects are handles/pointers
                lir.globals.insert(class.name.clone(), LirType::Ptr);
            }
            _ => {}
        }
    }

    let nested = hir.statements.iter().filter_map(|stmt| match stmt {
        HirStmt::FunctionDef {
            name, decorators, ..
        } if decorators.is_empty() => Some(name),
        _ => None,
    });
    let plain = hir.functions.iter().filter(|f| f.decorators.is_empty());
    let names = plain.map(|function| &function.name).chain(nested);
    lir.function_names = names.cloned().collect();
    let nested = hir.statements.iter().filter_map(|stmt| match stmt {
        HirStmt::FunctionDef { name, ret_type, .. } => Some((name, ret_type)),
        _ => None,
    });
    let plain = hir.functions.iter().map(|f| (&f.name, &f.ret_type));
    lir.joined_results = plain
        .chain(nested)
        .filter(|(_, ty)| super::types::is_joined_by_add(ty.as_ref()))
        .map(|(name, _)| name.clone())
        .collect();
    let nested = hir.statements.iter().filter_map(|stmt| match stmt {
        HirStmt::FunctionDef {
            name,
            ret_type,
            is_async,
            decorators,
            ..
        } => Some((name, ret_type, *is_async || !decorators.is_empty())),
        _ => None,
    });
    let plain = (hir.functions.iter())
        .map(|f| (&f.name, &f.ret_type, f.is_async || !f.decorators.is_empty()));
    use crate::parsing::hir::HirType;
    let (floats, others): (Vec<_>, Vec<_>) = plain.chain(nested).partition(|(_, ty, wrapped)| {
        !wrapped && matches!(ty, Some(HirType::F64 | HirType::Float | HirType::F32))
    });
    lir.float_results = floats.into_iter().map(|(name, ..)| name.clone()).collect();
    for (name, ..) in others {
        lir.float_results.remove(name);
    }
    lir.float_globals = float_globals(hir, &lir.float_results);
    for name in &lir.float_globals {
        lir.globals.insert(name.clone(), LirType::F64);
    }

    for class in &hir.classes {
        lir.globals.insert(class.name.clone(), LirType::Ptr);
        seed_class_metadata(&mut lir, class);
    }
    for declared in &hir.structs {
        let name = crate::parsing::hir_lower::clean_type_name(&declared.name);
        note_float_fields(&mut lir, name, &declared.fields);
    }
    // Also seed inheritance / ctor presence from top-level ClassDef statements
    // so `super` / `new Class` resolve even when `fn main` lowers before class
    // method bodies are appended to `lir.functions`.
    for stmt in &hir.statements {
        if let HirStmt::ClassDef(class) = stmt {
            seed_class_metadata(&mut lir, class);
        }
    }

    let collected_enums = collect_enum_variants(hir);
    for (k, v) in collected_enums {
        lir.enum_variants.insert(k, v);
    }

    let drop_plans = plan_function_drops(hir);
    lir.kept_values = crate::parsing::kept_values::KeptValues::of(hir);
    lir.narrow_fields = crate::parsing::narrow_fields::NarrowFields::of(hir);
    lir.narrow_fields.include_structs(hir);

    // Collect decorated functions - they need special handling
    let mut decorated_functions: Vec<&HirFunction> = Vec::new();

    // Check if user defined a 'main' function
    let has_user_main = hir.functions.iter().any(|f| f.name == "main");

    // Lower all functions - decorated functions get a mangled name
    // Also rename user's main to __user_main if it exists
    let string_args = collect_string_only_args(hir);
    for func in &hir.functions {
        let drop_plan = drop_plans.get(&func.name);
        if !func.decorators.is_empty() {
            decorated_functions.push(func);
            // Lower with mangled name - the real name will be assigned after decorator application
            let mut modified_func = func.clone();
            infer_string_params(&mut modified_func, &string_args);
            modified_func.name = format!("__decorated_original_{}", func.name);
            let lir_func = lower_hir_function(&mut lir, &modified_func, drop_plan)?;
            lir.add_function(lir_func);
        } else {
            let mut modified_func = func.clone();
            infer_string_params(&mut modified_func, &string_args);
            // Rename user's main to __user_main for automatic invocation
            if func.name == "main" {
                modified_func.name = "__user_main".to_string();
            }
            let lir_func = lower_hir_function(&mut lir, &modified_func, drop_plan)?;
            lir.add_function(lir_func);
        }
    }

    let nested = hir.statements.iter().filter_map(|s| match s {
        HirStmt::ClassDef(class) => Some(class),
        _ => None,
    });
    for class in hir.classes.iter().chain(nested) {
        for method in &class.static_methods {
            let function = static_method_function(class, method);
            let lir_func = lower_hir_function(&mut lir, &function, None)?;
            lir.add_function(lir_func);
        }
    }

    let has_content =
        !hir.statements.is_empty() || !hir.classes.is_empty() || !decorated_functions.is_empty();
    if has_content {
        let wrapper_name = "__top_level_wrapper".to_string();
        let drop_plan = drop_plans.get(&wrapper_name);
        let main_func = lower_main(
            &mut lir,
            &hir.statements,
            &hir.classes,
            &decorated_functions,
            wrapper_name,
            drop_plan,
        )?;
        lir.add_function(main_func);
    }

    // Create a new "main" entry point that calls __user_main then __top_level_wrapper (if exists)
    // This provides C/C++/Rust-style automatic main() execution, unless top-level already calls main().
    let top_level_calls_main = hir.statements.iter().any(|stmt| {
        fn expr_calls_main(e: &crate::parsing::hir::HirExpr) -> bool {
            use crate::parsing::hir::HirExpr;
            match e {
                HirExpr::Call(callee, _, _) => {
                    matches!(callee.as_ref(), HirExpr::LoadVar(name) if name == "main")
                }
                HirExpr::Await(inner) => expr_calls_main(inner),
                _ => false,
            }
        }
        match stmt {
            HirStmt::Expr(e) => expr_calls_main(e),
            HirStmt::Let { init: Some(e), .. } => expr_calls_main(e),
            _ => false,
        }
    });
    let entry_main = create_entry_main(
        &mut lir,
        has_user_main && !top_level_calls_main,
        has_content,
    )?;
    lir.add_function(entry_main);

    // Run global and local LIR optimization passes
    let mut optimizer = super::super::optimizer::LirOptimizer::new();
    optimizer.optimize_module(&mut lir);

    Ok(lir)
}

/// A static method has no `this`, so it is a function like any other.
fn static_method_function(class: &HirClass, method: &HirMethod) -> HirFunction {
    let params = method.params.iter();
    HirFunction {
        name: format!("{}__static_{}", class.name, method.name),
        params: params
            .map(|(name, ty)| (name.clone(), ty.clone(), None))
            .collect(),
        body: method.body.clone(),
        ret_type: method.ret_type.clone(),
        is_async: method.is_async,
        decorators: Vec::new(),
        is_exported: false,
        move_params: Vec::new(),
        is_test: false,
        test_ignore: false,
        test_expect_fail: false,
        test_timeout: None,
        is_unsafe: method.is_unsafe,
        generic: None,
    }
}

fn lower_main(
    lir: &mut LirModule,
    stmts: &[HirStmt],
    classes: &[HirClass],
    decorated_functions: &[&HirFunction],
    func_name: String,
    drop_plan: Option<&DropPlan>,
) -> Result<LirFunction, String> {
    let mut func = LirFunction::new(func_name, vec![], LirType::I64);
    let entry_block = func.entry_block;

    // Collect names of decorated functions - these must use call_indirect
    let decorated_fn_names: HashSet<String> =
        decorated_functions.iter().map(|f| f.name.clone()).collect();

    let mut enum_map = default_enum_variants();
    for (k, v) in &lir.enum_variants {
        enum_map.insert(k.clone(), v.clone());
    }

    let mut ctx = LowerCtx {
        current_block: entry_block,
        loop_exit: None,
        loop_cond: None,
        loop_idx_var: None,
        loop_cond_block: None,
        catch_block: None,
        decorated_fn_names,
        enum_variants: enum_map,
        value_types: std::collections::HashMap::new(),
        var_types: std::collections::HashMap::new(),
        ptr_elem_sizes: std::collections::HashMap::new(),
        var_ptr_elem_sizes: std::collections::HashMap::new(),
        drop_kinds: std::collections::HashMap::new(),
        kept_locals: lir.kept_values.locals_of(stmts, &[]),
        in_unsafe_context: false,
        defer_scopes: vec![Vec::new()],
        drop_scopes: vec![Vec::new()],
        loop_defer_depths: Vec::new(),
        try_defer_depths: Vec::new(),
        suppress_exception_checks: false,
        boxed_vars: HashSet::new(),
        int_vars: std::collections::HashMap::new(),
        big_values: std::collections::HashSet::new(),
        big_vars: std::collections::HashSet::new(),
        readers: Readers::default(),
        loop_vars: HashSet::new(),
        int_values: std::collections::HashMap::new(),
    };

    // First, lower class definitions so class variables are available
    for class in classes {
        lower_class_def(lir, &mut func, &mut ctx, class)?;
    }

    // Bind top-level function / decorator definitions before applying `@decorator`
    // so LoadVar("log") (and ConstFunc fallbacks) can resolve callable values.
    // Remaining statements (prints, calls) run after decoration so they see the
    // wrapped function names.
    let mut deferred_stmts: Vec<(usize, &HirStmt)> = Vec::new();
    for (idx, stmt) in stmts.iter().enumerate() {
        match stmt {
            HirStmt::FunctionDef { .. } => {
                let loc = format!("fn.{}", idx);
                lower_stmt(lir, &mut func, &mut ctx, stmt, &loc, drop_plan)?;
            }
            _ => deferred_stmts.push((idx, stmt)),
        }
    }

    // Apply decorators after decorator/function defs are bound, but before
    // other top-level statements that call the decorated names.
    for hir_func in decorated_functions {
        lower_decorator_application(lir, &mut func, &mut ctx, hir_func)?;
    }

    for (idx, stmt) in deferred_stmts {
        let loc = format!("fn.{}", idx);
        lower_stmt(lir, &mut func, &mut ctx, stmt, &loc, drop_plan)?;
    }

    // Add return at the end if not already present
    if !has_return(&func) {
        func.push_to_block(ctx.current_block, LirInst::Return(None));
    }
    func.static_types = ctx.value_types.iter().map(|(id, ty)| (*id, *ty)).collect();

    Ok(func)
}

/// Create the entry point "main" function that orchestrates execution
/// This implements the requested semantics: if the user defines `main`,
/// call `__user_main` first, then run `__top_level_wrapper` (initialization).
fn create_entry_main(
    _lir: &mut LirModule,
    has_user_main: bool,
    has_top_level: bool,
) -> Result<LirFunction, String> {
    let mut func = LirFunction::new("main".to_string(), vec![], LirType::I64);
    let entry_block = func.entry_block;

    let mut return_value = None;

    // First run the top-level initialization wrapper if it exists (to initialize globals)
    if has_top_level {
        let wrapper_result = func.alloc_value();
        func.push_to_block(
            entry_block,
            LirInst::Call(wrapper_result, "__top_level_wrapper".to_string(), vec![]),
        );
        return_value = Some(wrapper_result);
    }

    // Then call __user_main if the user defined a main() function
    if has_user_main {
        let user_main_result = func.alloc_value();
        func.push_to_block(
            entry_block,
            LirInst::Call(user_main_result, "__user_main".to_string(), vec![]),
        );
        return_value = Some(user_main_result);
    }

    // Return the result of the main execution
    func.push_to_block(entry_block, LirInst::Return(return_value));

    Ok(func)
}

pub(super) fn has_return(func: &LirFunction) -> bool {
    func.blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .any(|i| matches!(i, LirInst::Return(_)))
}

/// Check if the current block is already terminated (ends with Return, Jump, or JumpIf).
/// Used to avoid emitting dead code after early exits (return, break, continue).
#[inline]
pub(super) fn is_block_terminated(func: &LirFunction, block: BlockId) -> bool {
    func.get_block(block)
        .and_then(|b| b.instructions.last())
        .map_or(false, |last| {
            matches!(
                last,
                LirInst::Return(_) | LirInst::Jump(_) | LirInst::JumpIf(..)
            )
        })
}

/// Push a new defer scope. Called when entering a block.
#[inline]
pub(super) fn push_defer_scope(ctx: &mut LowerCtx) {
    ctx.defer_scopes.push(Vec::new());
    ctx.drop_scopes.push(Vec::new());
}

/// Pop the current defer scope, returning its defers for inlining.
/// Called at normal block exit. The caller is responsible for emitting the defers.
#[inline]
pub(super) fn pop_defer_scope(ctx: &mut LowerCtx) -> Vec<Box<HirStmt>> {
    let _ = ctx.drop_scopes.pop();
    ctx.defer_scopes.pop().unwrap_or_default()
}

/// Record a local that must be released on exceptional unwind from its scope.
pub(super) fn track_drop_var(ctx: &mut LowerCtx, name: &str) {
    if let Some(top) = ctx.drop_scopes.last_mut() {
        if !top.iter().any(|n| n == name) {
            top.push(name.to_string());
        }
    }
}

/// Remove a local from live drop tracking (e.g. after an explicit move).
pub(super) fn untrack_drop_var(ctx: &mut LowerCtx, name: &str) {
    for scope in ctx.drop_scopes.iter_mut().rev() {
        if let Some(idx) = scope.iter().position(|n| n == name) {
            scope.remove(idx);
            return;
        }
    }
}

pub(super) fn is_builtin(name: &str) -> bool {
    let name = name.strip_prefix("std:").unwrap_or(name);
    if registered_stdlib_helper(name) {
        return true;
    }
    if name.starts_with("fs.")
        || name.starts_with("FS.")
        || name.starts_with("input.")
        || name.starts_with("Input.")
        || name.starts_with("path.")
        || name.starts_with("Path.")
        || name.starts_with("crypto.")
        || name.starts_with("Crypto.")
        || name.starts_with("http.")
        || name.starts_with("HTTP.")
        || name.starts_with("Math.")
        || name.starts_with("JSON.")
        || name.starts_with("Regex.")
    {
        return true;
    }
    matches!(
        name,
        "print" | "len" | "input" | "type" | "str" | "string" | "int" | "float" |
        "concat" |
        "abs" | "sqrt" | "pow" | "min" | "max" | "floor" | "ceil" |
        "push" | "pop" | "range" |
        "clock" | "println" | "bool" | "Promise" | "setTimeout" | "sleep" |
        "Date" | "makeSet" | "typeof" | "sizeof" |
        "Error" | "error" | "assert" | "assert_eq" | "assert_ne" |
        // Array metadata and access functions
        "capacity" | "metadata_size" | "get_index" | "array_get" | "first" | "last" |
        "insert" | "remove" | "reverse" | "hasKey" |
        // Command-line arguments
        "argc" | "argv" | "arg" | "args" | "execName" | "argsCount" |
        "argsSlice" | "argsJoin" | "argsIndexOf" | "parseArgs" | "argGet" | "argHas" |
        // Environment variables
        "env" | "envGet" | "envHas" | "envAll" | "envFromFile" | "envFileGet" |
        "envRuntimeGet" | "envRuntimeHas" | "envRuntimeAll" | "envRuntimeLoad" |
        "envSystemInfo" | "envCount" | "envFilter" | "envGetMany" | "envSetIfAbsent" |
        "envCommandLine" | "envUserInfo" |
        // Memory operations - will be lowered to special LIR instructions
        "alloc" | "free" | "__alloc" | "__free" |
        "__array_init" | "__array_repeat" | "__array_init_raw"
    )
}

pub(super) fn is_namespace(name: &str) -> bool {
    matches!(
        name,
        "input"
            | "Input"
            | "Math"
            | "cmath"
            | "Date"
            | "Time"
            | "time"
            | "JSON"
            | "File"
            | "System"
            | "Promise"
            | "Regex"
            | "Path"
            | "path"
            | "FS"
            | "fs"
            | "thread"
            | "Thread"
            | "Mutex"
            | "Channel"
            | "channel"
            | "Async"
            | "async"
            | "Sync"
            | "sync"
            | "ThreadPool"
            | "Random"
            | "random"
            | "Encoding"
            | "encoding"
            | "Crypto"
            | "crypto"
            | "Compression"
            | "compression"
            | "Process"
            | "process"
            | "Env"
            | "env"
            | "IO"
            | "io"
            | "HTTP"
            | "http"
            | "Parallel"
            | "parallel"
            | "Collections"
            | "collections"
            | "Simd"
            | "simd"
    )
}

impl LowerCtx {
    pub(super) fn arc_kind(&self, name: &str) -> Option<bool> {
        match self.drop_kinds.get(name) {
            Some(DropLoweringKind::Shared) => Some(false),
            Some(DropLoweringKind::Weak) => Some(true),
            _ => None,
        }
    }

    pub(super) fn arc_cell_store(
        &self,
        func: &mut LirFunction,
        name: &str,
        source: &HirExpr,
        cell: ValueId,
        value: ValueId,
    ) -> Result<bool, String> {
        let Some(weak) = self.arc_kind(name) else {
            return Ok(false);
        };
        if !matches!(source, HirExpr::LoadVar(other) if self.arc_kind(other) == Some(weak)) {
            return Err(format!(
                "incompatible assignment to mutable ARC capture '{name}'"
            ));
        }
        let (op, operand) = if let HirExpr::LoadVar(src) = source
            && self.boxed_vars.contains(src)
        {
            let id = func.alloc_value();
            func.push_to_block(self.current_block, LirInst::LoadVar(id, src.clone()));
            ("aot_arc_cell_copy", id)
        } else {
            ("aot_arc_cell_store", value)
        };
        let result = func.alloc_value();
        func.push_to_block(
            self.current_block,
            LirInst::CallBuiltin(result, op.into(), vec![cell, operand]),
        );
        Ok(true)
    }

    pub(super) fn record_arc_captures(
        &self,
        func: &mut LirFunction,
        result: ValueId,
        captures: &[String],
    ) {
        for (index, name) in captures.iter().enumerate() {
            use super::super::ArcCapture;
            let Some(weak) = self.arc_kind(name) else {
                continue;
            };
            let kind = if self.boxed_vars.contains(name) {
                ArcCapture::Cell
            } else if weak {
                ArcCapture::Weak
            } else {
                ArcCapture::Strong
            };
            func.arc_captures
                .entry(result)
                .or_default()
                .push((index, kind));
        }
    }
}
