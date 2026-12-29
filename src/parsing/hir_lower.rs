//! AST to HIR transformation pass
//!
//! This module provides the `ast_to_hir` function that transforms
//! the AST into HIR representation.

use super::index_once::{self, StatementList};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use super::ast::{
    ClassDecl, Expr, ExprKind, ExternFunctionDecl, Function, Pattern, Stmt, StmtKind, TokenKind,
    Value,
};
use super::hir::{
    ArrayKind, BinOp, HirClass, HirEnum, HirExpr, HirExternFunction, HirFunction, HirLiteral,
    HirMethod, HirModule, HirPattern, HirStmt, HirStruct, HirTlsVariable, HirType, UnaryOp,
};
use crate::backends::native::scalar_structs::pattern_names;

thread_local! {
    pub(crate) static KNOWN_STRUCTS: RefCell<HashMap<String, Vec<(String, String)>>> = RefCell::new(HashMap::new());
    pub(crate) static KNOWN_TYPE_ALIASES: RefCell<HashMap<String, (Vec<(String, bool, String)>, Vec<(String, Expr)>)>> = RefCell::new(HashMap::new());
    /// Annotated parameter types, for typing integer literals at call sites.
    static KNOWN_FN_PARAM_TYPES: RefCell<HashMap<String, Vec<Option<HirType>>>> = RefCell::new(HashMap::new());
}

/// Number literals of one array have one type: with a float among them, the
/// integers are floats too, as in the interpreter.
fn widen_number_literals(mut elements: Vec<HirExpr>) -> Vec<HirExpr> {
    fn is_float(element: &HirExpr) -> Option<bool> {
        match element {
            HirExpr::Literal(HirLiteral::Float(_) | HirLiteral::F64(_)) => Some(true),
            HirExpr::Literal(HirLiteral::Int(_)) => Some(false),
            HirExpr::UnaryOp(UnaryOp::Neg, inner) => is_float(inner),
            _ => None,
        }
    }
    fn widen(element: &mut HirExpr) {
        match element {
            HirExpr::Literal(literal) => {
                if let HirLiteral::Int(n) = literal {
                    *literal = HirLiteral::Float(*n as f64);
                }
            }
            HirExpr::UnaryOp(_, inner) => widen(inner),
            _ => {}
        }
    }
    let kinds: Option<Vec<bool>> = elements.iter().map(is_float).collect();
    if kinds.is_some_and(|kinds| kinds.contains(&true)) {
        elements.iter_mut().for_each(widen);
    }
    elements
}

/// The value of a sum, difference or product of integer literals, and whether
/// one of them is kept in arbitrary precision.
fn big_constant(expr: &HirExpr) -> Option<(num_bigint::BigInt, bool)> {
    match expr {
        HirExpr::Literal(HirLiteral::BigInt(n)) => Some((n.clone(), true)),
        HirExpr::Literal(HirLiteral::Int(n)) => Some(((*n).into(), false)),
        HirExpr::UnaryOp(UnaryOp::Neg, inner) => big_constant(inner).map(|(n, big)| (-n, big)),
        HirExpr::BinaryOp(left, op @ (BinOp::Add | BinOp::Sub | BinOp::Mul), right) => {
            let ((l, l_big), (r, r_big)) = (big_constant(left)?, big_constant(right)?);
            let value = match op {
                BinOp::Add => l + r,
                BinOp::Sub => l - r,
                _ => l * r,
            };
            Some((value, l_big || r_big))
        }
        _ => None,
    }
}

/// Give a large integer constant the type of the place it initializes.
///
/// The parser keeps literals above 2^53 in arbitrary precision. Where the
/// destination is `i64` or `u64` the value is an ordinary machine integer, and
/// leaving it boxed would hand compiled code a pointer in place of a number.
/// Values that do not fit are left alone for the type checker to reject.
pub(super) fn literal_of_type(ty: Option<&HirType>, expr: HirExpr) -> HirExpr {
    use num_traits::ToPrimitive;
    let Some((value, true)) = big_constant(&expr) else {
        return expr;
    };
    let literal = match ty {
        Some(HirType::Int | HirType::I64) => value.to_i64().map(HirLiteral::I64),
        Some(HirType::U64) => value.to_u64().map(HirLiteral::U64),
        _ => None,
    };
    literal.map_or(expr, HirExpr::Literal)
}

/// Apply [`literal_of_type`] to every `return` of a function body.
fn type_returned_literals(ty: Option<&HirType>, stmts: &mut [HirStmt]) {
    for stmt in stmts {
        match stmt {
            HirStmt::Return(value) => {
                *value = value.take().map(|e| literal_of_type(ty, e));
            }
            HirStmt::If {
                then_branch,
                else_branch,
                ..
            } => {
                type_returned_literals(ty, std::slice::from_mut(then_branch));
                if let Some(branch) = else_branch {
                    type_returned_literals(ty, std::slice::from_mut(branch));
                }
            }
            HirStmt::While { body, .. }
            | HirStmt::ForIn { body, .. }
            | HirStmt::Region { body, .. }
            | HirStmt::Unsafe(body) => type_returned_literals(ty, std::slice::from_mut(body)),
            HirStmt::Block(inner) => type_returned_literals(ty, inner),
            HirStmt::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                type_returned_literals(ty, std::slice::from_mut(try_block));
                type_returned_literals(ty, std::slice::from_mut(catch_block));
            }
            _ => {}
        }
    }
}

fn collect_struct_decls(stmts: &[Stmt], map: &mut HashMap<String, Vec<(String, String)>>) {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Struct(decl, _) => {
                map.insert(decl.name.clone(), decl.fields.clone());
            }
            StmtKind::Block(inner) => {
                collect_struct_decls(inner, map);
            }
            _ => {}
        }
    }
}

pub(crate) fn clean_type_name(name: &str) -> &str {
    if let Some(pos) = name.rfind("__module_") {
        if let Some(rest) = name[pos..].strip_prefix("__module_") {
            if let Some(under_idx) = rest.find('_') {
                return &rest[under_idx + 1..];
            }
        }
    }
    if let Some(pos) = name.rfind("::") {
        return &name[pos + 2..];
    }
    name
}

fn collect_type_alias_and_fn_decls(
    stmts: &[Stmt],
    type_aliases: &mut HashMap<String, (Vec<(String, bool, String)>, Vec<(String, Expr)>)>,
) {
    for stmt in stmts {
        match &stmt.kind {
            StmtKind::TypeAlias(decl, _) => {
                let clean = clean_type_name(&decl.name).to_string();
                type_aliases.insert(
                    decl.name.clone(),
                    (decl.fields.clone(), decl.defaults.clone()),
                );
                if clean != decl.name {
                    type_aliases
                        .entry(clean)
                        .or_insert_with(|| (decl.fields.clone(), decl.defaults.clone()));
                }
            }
            StmtKind::Function(f, _) => {
                let types = f
                    .params
                    .iter()
                    .map(|(_, _, ty)| ty.as_ref().map(|t| type_from_annotation(t)))
                    .collect();
                KNOWN_FN_PARAM_TYPES.with(|cell| cell.borrow_mut().insert(f.name.clone(), types));
                collect_type_alias_and_fn_decls(&f.body, type_aliases);
            }
            StmtKind::Block(inner) => {
                collect_type_alias_and_fn_decls(inner, type_aliases);
            }
            _ => {}
        }
    }
}

/// Transform an AST program into an HIR module
///
/// # Parameters
/// * `stmts` - The AST statements to transform
/// * `include_tests` - Whether to include test functions (false for production builds)
pub fn ast_to_hir(stmts: &[Stmt], include_tests: bool) -> Result<HirModule, String> {
    let mut structs = HashMap::new();
    collect_struct_decls(stmts, &mut structs);
    KNOWN_STRUCTS.with(|cell| {
        *cell.borrow_mut() = structs;
    });

    KNOWN_FN_PARAM_TYPES.with(|cell| cell.borrow_mut().clear());
    let mut type_aliases = HashMap::new();
    collect_type_alias_and_fn_decls(stmts, &mut type_aliases);
    KNOWN_TYPE_ALIASES.with(|cell| {
        *cell.borrow_mut() = type_aliases;
    });
    super::missing_arguments::start_module();
    super::weak_instances::start_module();

    let mut module = HirModule::new();

    let optimized = super::recurrence::optimize(stmts, None);
    let stmts = optimized.as_deref().unwrap_or(stmts);
    let list = StatementList::start();
    for stmt in stmts {
        match lower_stmt(stmt, include_tests)? {
            LoweredStmt::Stmt(s) => list.push(&mut module.statements, s),
            LoweredStmt::Function(f) => module.functions.push(f),
            LoweredStmt::Class(c) => module.classes.push(c),
            LoweredStmt::Enum(e) => module.enums.push(e),
            LoweredStmt::Extern(exts) => module.externs.extend(exts),
            LoweredStmt::Struct(s) => module.structs.push(s),
            LoweredStmt::Tls(v) => module.tls_vars.push(v),
            LoweredStmt::Skip => {} // Skip test functions in production builds
        }
    }

    // In front, because a backend may set up the classes in this order.
    for (at, declaration) in super::error_classes::take_used(&mut module)?
        .into_iter()
        .enumerate()
    {
        if let LoweredStmt::Class(class) = lower_stmt(declaration, include_tests)? {
            module.classes.insert(at, class);
        }
    }

    // Expand `@decorator` applications into top-level lets so every backend
    // (interpreter already does this at runtime; Cranelift LIR and Adesh NJIT
    // need the binding in HIR) shares one semantic: `name` holds the wrapped
    // callable, `__decorated_original_name` is the undecorated body.
    rewrite_runtime_decorators(&mut module);
    validate_extend_stmts(stmts, &mut module);
    let overloaded = super::overloads::separate(&mut module);
    super::inherited_constructors::add(&mut module);
    super::missing_arguments::complete(&mut module, overloaded)?;
    super::weak_instances::rewrite(&mut module);
    super::user_functions::rename(&mut module);
    super::copied_assignments::mark(&mut module);
    crate::backends::common::stack_checks::insert(&mut module);

    Ok(module)
}

fn validate_extend_stmts(stmts: &[Stmt], module: &mut HirModule) {
    use std::collections::HashSet;
    let mut no_extend_types: HashSet<String> = HashSet::new();
    let mut interfaces: HashMap<String, Vec<(String, usize)>> = HashMap::new();
    let mut existing_methods: HashMap<String, HashMap<String, usize>> = HashMap::new();

    for stmt in stmts {
        match &stmt.kind {
            StmtKind::Class(c, _) | StmtKind::ExportDefaultClass(c) => {
                if super::ast::has_no_extend_attr(&c.decorators) {
                    no_extend_types.insert(c.name.clone());
                }
                let map = existing_methods.entry(c.name.clone()).or_default();
                for m in &c.methods {
                    map.insert(m.name.clone(), m.params.len());
                }
            }
            StmtKind::Struct(s, _) => {
                if super::ast::has_no_extend_attr(&s.decorators) {
                    no_extend_types.insert(s.name.clone());
                }
            }
            StmtKind::Enum(e, _) => {
                if super::ast::has_no_extend_attr(&e.decorators) {
                    no_extend_types.insert(e.name.clone());
                }
            }
            StmtKind::Interface(i, _) => {
                if super::ast::has_no_extend_attr(&i.decorators) {
                    no_extend_types.insert(i.name.clone());
                }
                let reqs = i
                    .methods
                    .iter()
                    .map(|m| (m.name.clone(), m.params.len()))
                    .collect();
                interfaces.insert(i.name.clone(), reqs);
            }
            _ => {}
        }
    }

    fn rewrite_stmt(
        stmt: &mut HirStmt,
        no_extend_types: &HashSet<String>,
        interfaces: &HashMap<String, Vec<(String, usize)>>,
        existing_methods: &HashMap<String, HashMap<String, usize>>,
    ) {
        match stmt {
            HirStmt::Extend {
                target,
                implements,
                methods,
            } => {
                if no_extend_types.contains(target) {
                    *stmt = HirStmt::Throw(HirExpr::Literal(HirLiteral::String(format!(
                        "Cannot extend '{}': type is marked with #[no_extend]",
                        target
                    ))));
                    return;
                }
                for iface_name in implements.iter() {
                    let Some(reqs) = interfaces.get(iface_name) else {
                        *stmt = HirStmt::Throw(HirExpr::Literal(HirLiteral::String(format!(
                            "Interface '{}' not found",
                            iface_name
                        ))));
                        return;
                    };
                    for (req_name, req_arity) in reqs {
                        let found_in_ext = methods.iter().find(|m| m.name == *req_name);
                        let found_in_existing = existing_methods
                            .get(target)
                            .and_then(|m| m.get(req_name).copied());
                        if let Some(ext_m) = found_in_ext {
                            if ext_m.params.len() != *req_arity {
                                *stmt = HirStmt::Throw(HirExpr::Literal(HirLiteral::String(
                                    format!(
                                        "Method '{}' on '{}' does not match signature of interface '{}' (expected {} parameters, got {})",
                                        req_name,
                                        target,
                                        iface_name,
                                        req_arity,
                                        ext_m.params.len()
                                    ),
                                )));
                                return;
                            }
                        } else if let Some(existing_len) = found_in_existing {
                            if existing_len != *req_arity {
                                *stmt = HirStmt::Throw(HirExpr::Literal(HirLiteral::String(
                                    format!(
                                        "Method '{}' on '{}' does not match signature of interface '{}' (expected {} parameters, got {})",
                                        req_name, target, iface_name, req_arity, existing_len
                                    ),
                                )));
                                return;
                            }
                        } else {
                            *stmt = HirStmt::Throw(HirExpr::Literal(HirLiteral::String(format!(
                                "Target '{}' does not implement required interface method '{}' from interface '{}'",
                                target, req_name, iface_name
                            ))));
                            return;
                        }
                    }
                }
            }
            HirStmt::Block(stmts) => {
                for s in stmts {
                    rewrite_stmt(s, no_extend_types, interfaces, existing_methods);
                }
            }
            HirStmt::If {
                then_branch,
                else_branch,
                ..
            } => {
                rewrite_stmt(then_branch, no_extend_types, interfaces, existing_methods);
                if let Some(eb) = else_branch {
                    rewrite_stmt(eb, no_extend_types, interfaces, existing_methods);
                }
            }
            HirStmt::While { body, .. }
            | HirStmt::ForIn { body, .. }
            | HirStmt::Region { body, .. }
            | HirStmt::Defer(body)
            | HirStmt::Unsafe(body) => {
                rewrite_stmt(body, no_extend_types, interfaces, existing_methods);
            }
            HirStmt::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                rewrite_stmt(try_block, no_extend_types, interfaces, existing_methods);
                rewrite_stmt(catch_block, no_extend_types, interfaces, existing_methods);
            }
            _ => {}
        }
    }

    for stmt in &mut module.statements {
        rewrite_stmt(stmt, &no_extend_types, &interfaces, &existing_methods);
    }
}

/// Rewrite decorated `HirFunction`s into mangled originals + binding statements.
fn rewrite_runtime_decorators(module: &mut HirModule) {
    let mut bind_stmts: Vec<HirStmt> = Vec::new();
    for func in &mut module.functions {
        if func.decorators.is_empty() {
            continue;
        }
        let original_name = func.name.clone();
        let mangled = format!("__decorated_original_{original_name}");
        let decorators = std::mem::take(&mut func.decorators);
        func.name = mangled.clone();

        let param_literals: Vec<HirExpr> = func
            .params
            .iter()
            .map(|(pname, pty, _)| {
                let label = match pty {
                    Some(ty) => format!("{pname}: {ty:?}"),
                    None => pname.clone(),
                };
                HirExpr::Literal(HirLiteral::String(label))
            })
            .collect();
        let meta = HirExpr::ObjectLiteral(vec![
            (
                "name".into(),
                HirExpr::Literal(HirLiteral::String(original_name.clone())),
            ),
            (
                "type".into(),
                HirExpr::Literal(HirLiteral::String("function".into())),
            ),
            ("params".into(), HirExpr::ArrayLiteral(param_literals)),
        ]);

        // Apply decorators innermost-first (nearest to the function).
        let mut current = HirExpr::LoadVar(mangled);
        for decorator in decorators.iter().rev() {
            current = HirExpr::Call(
                Box::new(decorator.clone()),
                vec![current, meta.clone()],
                vec![],
            );
        }
        bind_stmts.push(HirStmt::Let {
            name: original_name,
            ty: None,
            init: Some(current),
            is_const: false,
            is_borrowed: None,
            is_atomic: false,
        });
    }
    if bind_stmts.is_empty() {
        return;
    }
    // Prefer injecting into `fn main` so decorated names are bound before any
    // call inside main. Top-level-only programs keep the binds as statements
    // (executed by `__top_level_wrapper` / Adesh synthetic main).
    if let Some(main_fn) = module.functions.iter_mut().find(|f| f.name == "main") {
        let mut body = bind_stmts;
        body.extend(main_fn.body.iter().cloned());
        main_fn.body = Arc::new(body);
    } else {
        let mut stmts = bind_stmts;
        stmts.append(&mut module.statements);
        module.statements = stmts;
    }
}

enum LoweredStmt {
    Stmt(HirStmt),
    Function(HirFunction),
    Class(HirClass),
    Enum(HirEnum),
    Extern(Vec<HirExternFunction>),
    Struct(HirStruct),
    Tls(HirTlsVariable),
    Skip, // For test functions that should be excluded
}

fn lower_extern_function(decl: &ExternFunctionDecl) -> Result<HirExternFunction, String> {
    let abi = decl.abi.trim();
    if abi.is_empty() {
        return Err("extern declaration requires a non-empty ABI string".into());
    }
    let params = decl
        .params
        .iter()
        .map(|(name, ty)| (name.clone(), type_from_annotation(ty)))
        .collect();
    let ret_type = type_from_annotation(&decl.ret_type);
    Ok(HirExternFunction {
        name: decl.name.clone(),
        abi: abi.to_string(),
        params,
        ret_type,
        is_variadic: decl.is_variadic,
    })
}

fn lower_stmt(stmt: &Stmt, include_tests: bool) -> Result<LoweredStmt, String> {
    index_once::start_statement(matches!(
        stmt.kind,
        StmtKind::ExprStmt(_) | StmtKind::Let(..) | StmtKind::Return(_)
    ));
    match &stmt.kind {
        StmtKind::ShareDeclaration(decl, _) => {
            let inner_expr = lower_expr(&decl.expr)?;
            // Wrap in Share so the ownership checker knows this is an ARC
            // initialisation — the source value is NOT moved.
            let init_expr = HirExpr::Share(Box::new(inner_expr));
            let ty = decl.type_ann.as_ref().map(|t| type_from_annotation(t));
            Ok(LoweredStmt::Stmt(HirStmt::Let {
                name: decl.name.clone(),
                ty,
                init: Some(init_expr),
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            }))
        }
        StmtKind::StrongDeclaration(decl, _) => {
            let inner_expr = lower_expr(&decl.expr)?;
            // Creating a strong ARC ref clones/retains the ARC handle
            let init_expr = HirExpr::Share(Box::new(inner_expr));
            let ty = decl.type_ann.as_ref().map(|t| type_from_annotation(t));
            Ok(LoweredStmt::Stmt(HirStmt::Let {
                name: decl.name.clone(),
                ty,
                init: Some(init_expr),
                is_const: false,
                is_borrowed: Some(false),
                is_atomic: false,
            }))
        }
        StmtKind::WeakDeclaration(decl, _) => {
            super::weak_instances::note();
            let inner_expr = lower_expr(&decl.expr)?;
            // Creating a weak ARC ref downgrades the strong reference to a weak handle
            let init_expr = HirExpr::Downgrade(Box::new(inner_expr));
            let ty = decl.type_ann.as_ref().map(|t| type_from_annotation(t));
            Ok(LoweredStmt::Stmt(HirStmt::Let {
                name: decl.name.clone(),
                ty,
                init: Some(init_expr),
                is_const: false,
                is_borrowed: Some(false),
                is_atomic: false,
            }))
        }
        StmtKind::ThreadLocalLet(name, init, ty_ann, _export) => {
            let init_expr = init.as_ref().map(|e| lower_expr(e)).transpose()?;
            let ty = ty_ann.as_ref().map(|t| type_from_annotation(t));
            Ok(LoweredStmt::Tls(HirTlsVariable {
                name: name.clone(),
                ty,
                init: init_expr,
            }))
        }
        StmtKind::AtomicLet(name, init, ty_ann, _export) => {
            let init_expr = init.as_ref().map(|e| lower_expr(e)).transpose()?;
            let ty = ty_ann.as_ref().map(|t| type_from_annotation(t));
            Ok(LoweredStmt::Stmt(HirStmt::Let {
                name: name.clone(),
                ty,
                init: init_expr,
                is_const: false,
                is_borrowed: None,
                is_atomic: true,
            }))
        }
        StmtKind::Let(name, init, ty_ann, _export, is_const, _is_readonly) => {
            let mut init_expr = init.as_ref().map(|e| lower_expr(e)).transpose()?;
            // If the variable has a type alias annotation and the initializer is an ObjectLiteral,
            // populate any missing default fields and optional null fields defined on the type alias.
            if let Some(ann) = ty_ann {
                let base_type = if let Some(idx) = ann.find('<') {
                    &ann[..idx]
                } else {
                    ann.as_str()
                };
                let alias_info = KNOWN_TYPE_ALIASES.with(|cell| {
                    let map = cell.borrow();
                    map.get(base_type)
                        .cloned()
                        .or_else(|| map.get(clean_type_name(base_type)).cloned())
                });
                if let Some((fields, defaults)) = alias_info {
                    if let Some(HirExpr::ObjectLiteral(ref mut obj_fields)) = init_expr {
                        for (def_name, def_expr) in defaults {
                            if !obj_fields.iter().any(|(k, _)| k == &def_name) {
                                obj_fields.push((def_name, lower_expr(&def_expr)?));
                            }
                        }
                        for (fname, optional, _) in fields {
                            if optional && !obj_fields.iter().any(|(k, _)| k == &fname) {
                                obj_fields.push((fname, HirExpr::Literal(HirLiteral::Null)));
                            }
                        }
                        if !obj_fields.iter().any(|(k, _)| k == "__type__") {
                            let clean_name = clean_type_name(base_type);
                            obj_fields.push((
                                "__type__".to_string(),
                                HirExpr::Literal(HirLiteral::String(clean_name.to_string())),
                            ));
                        }
                    }
                }
            }
            let ty = ty_ann.as_ref().map(|t| type_from_annotation(t));
            let init_expr = init_expr.map(|e| literal_of_type(ty.as_ref(), e));
            Ok(LoweredStmt::Stmt(HirStmt::Let {
                name: name.clone(),
                ty,
                init: init_expr,
                is_const: *is_const,
                is_borrowed: None,
                is_atomic: false,
            }))
        }

        StmtKind::LetTuple(names, _type_anns, init, _export, is_const, _is_readonly) => {
            let init_expr = init.as_ref().map(|e| lower_expr(e)).transpose()?;
            Ok(LoweredStmt::Stmt(HirStmt::LetTuple {
                names: names.clone(),
                init: init_expr,
                is_const: *is_const,
            }))
        }

        StmtKind::ExprStmt(Expr {
            kind: ExprKind::Match(value, arms),
            ..
        }) if stmt.leaves_block() => {
            lower_leaving_match(value, arms, &stmt.span, include_tests).map(LoweredStmt::Stmt)
        }

        StmtKind::ExprStmt(expr) => {
            if let Some((target, value)) = assign_with_names(expr)? {
                return Ok(LoweredStmt::Stmt(match target {
                    HirExpr::MemberAccess(object, field) => {
                        HirStmt::Expr(HirExpr::SetMember(object, field, Box::new(value)))
                    }
                    target => HirStmt::Assign {
                        target,
                        value,
                        is_move: true,
                    },
                }));
            }
            let hir_expr = lower_expr(expr)?;
            // Check if it's a throw expression - convert to Throw statement
            if let ExprKind::Throw(inner) = &expr.kind {
                let hir_inner = lower_expr(inner)?;
                Ok(LoweredStmt::Stmt(HirStmt::Throw(hir_inner)))
            // Check if it's an assignment expression
            } else if let ExprKind::Assign(name, value) = &expr.kind {
                let hir_value = lower_expr(value)?;
                Ok(LoweredStmt::Stmt(HirStmt::Assign {
                    target: HirExpr::LoadVar(name.clone()),
                    value: hir_value,
                    is_move: true,
                }))
            } else if let ExprKind::AssignOp(target, op, value) = &expr.kind {
                // Handle assignment expressions.
                // For ??= (nullish coalescing assignment), we need conditional logic.
                // Compound ops (`+=`, `&=`, …) are NOT expanded by the parser — expand
                // them here to `target = target <op> value` so native JIT matches the
                // interpreter.
                let hir_rhs = lower_expr(value)?;

                // Handle ??= specially - only assign if target is null
                if matches!(op, TokenKind::NullCoalesceEqual) {
                    if let ExprKind::Variable(name) = &target.kind {
                        // Generate: if target == null { target = value }
                        let load_target = HirExpr::LoadVar(name.clone());
                        let null_check = HirExpr::BinaryOp(
                            Box::new(load_target),
                            BinOp::Eq,
                            Box::new(HirExpr::Literal(HirLiteral::Null)),
                        );
                        let assign_stmt = HirStmt::Assign {
                            target: HirExpr::LoadVar(name.clone()),
                            value: hir_rhs,
                            is_move: true,
                        };
                        Ok(LoweredStmt::Stmt(HirStmt::If {
                            cond: null_check,
                            then_branch: Box::new(HirStmt::Block(vec![assign_stmt])),
                            else_branch: None,
                        }))
                    } else if let ExprKind::Get(obj, field) = &target.kind {
                        // Generate: if obj.field == null { obj.field = value }
                        let hir_obj = lower_expr(obj)?;
                        let load_member =
                            HirExpr::MemberAccess(Box::new(hir_obj.clone()), field.clone());
                        let null_check = HirExpr::BinaryOp(
                            Box::new(load_member),
                            BinOp::Eq,
                            Box::new(HirExpr::Literal(HirLiteral::Null)),
                        );
                        let set_member = HirStmt::Expr(HirExpr::SetMember(
                            Box::new(hir_obj),
                            field.clone(),
                            Box::new(hir_rhs),
                        ));
                        Ok(LoweredStmt::Stmt(HirStmt::If {
                            cond: null_check,
                            then_branch: Box::new(HirStmt::Block(vec![set_member])),
                            else_branch: None,
                        }))
                    } else {
                        Ok(LoweredStmt::Stmt(HirStmt::Expr(hir_expr)))
                    }
                } else {
                    let bin = compound_operator(op);
                    let expanded_value = if let Some(binop) = bin {
                        let lhs = lower_expr(target)?;
                        HirExpr::BinaryOp(Box::new(lhs), binop, Box::new(hir_rhs))
                    } else {
                        hir_rhs
                    };
                    if let ExprKind::Variable(name) = &target.kind {
                        Ok(LoweredStmt::Stmt(HirStmt::Assign {
                            target: HirExpr::LoadVar(name.clone()),
                            value: expanded_value,
                            is_move: true,
                        }))
                    } else if let ExprKind::Get(obj, field) = &target.kind {
                        // Handle property assignment: obj.field = value
                        let hir_obj = lower_expr(obj)?;
                        Ok(LoweredStmt::Stmt(HirStmt::Expr(HirExpr::SetMember(
                            Box::new(hir_obj),
                            field.clone(),
                            Box::new(expanded_value),
                        ))))
                    } else if let ExprKind::Index(obj, idx) = &target.kind {
                        // Handle index assignment: obj[idx] = value
                        let hir_obj = lower_expr(obj)?;
                        let hir_idx = lower_expr(idx)?;
                        Ok(LoweredStmt::Stmt(HirStmt::Assign {
                            target: HirExpr::Index(Box::new(hir_obj), Box::new(hir_idx)),
                            value: expanded_value,
                            is_move: true,
                        }))
                    } else if let ExprKind::Unary(TokenKind::Star, ptr_expr) = &target.kind {
                        // Handle pointer dereference assignment: *ptr = value
                        let hir_ptr = lower_expr(ptr_expr)?;
                        Ok(LoweredStmt::Stmt(HirStmt::Assign {
                            target: HirExpr::Deref(Box::new(hir_ptr)),
                            value: expanded_value,
                            is_move: true,
                        }))
                    } else {
                        Ok(LoweredStmt::Stmt(HirStmt::Expr(hir_expr)))
                    }
                }
            } else {
                Ok(LoweredStmt::Stmt(HirStmt::Expr(hir_expr)))
            }
        }

        StmtKind::Block(stmts) => {
            let mut hir_stmts = Vec::new();
            let list = StatementList::start();
            for s in stmts {
                match lower_stmt(s, include_tests)? {
                    LoweredStmt::Stmt(hs) => list.push(&mut hir_stmts, hs),
                    LoweredStmt::Function(f) => {
                        // Inline function definition as a statement
                        hir_stmts.push(HirStmt::FunctionDef {
                            name: f.name,
                            params: f.params,
                            body: f.body,
                            ret_type: f.ret_type,
                            is_async: f.is_async,
                            decorators: f.decorators,
                            move_params: f.move_params,
                            is_unsafe: f.is_unsafe,
                        });
                    }
                    LoweredStmt::Class(c) => {
                        hir_stmts.push(HirStmt::ClassDef(c));
                    }
                    LoweredStmt::Enum(_) => {}
                    LoweredStmt::Struct(_) => {}
                    LoweredStmt::Extern(_) => {
                        return Err("extern declarations must be at module scope".into());
                    }
                    LoweredStmt::Tls(_) => {
                        return Err("thread_local declarations must be at module scope".into());
                    }
                    LoweredStmt::Skip => {} // Skip test functions
                }
            }
            Ok(LoweredStmt::Stmt(HirStmt::Block(hir_stmts)))
        }

        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            let hir_cond = lower_expr(cond)?;
            let hir_then = match lower_stmt(then_branch, include_tests)? {
                LoweredStmt::Stmt(s) => s,
                LoweredStmt::Function(_) => return Err("Function not allowed as if branch".into()),
                LoweredStmt::Class(_) => return Err("Class not allowed as if branch".into()),
                LoweredStmt::Enum(_) => return Err("Enum not allowed as if branch".into()),
                LoweredStmt::Struct(_) => return Err("struct not allowed as if branch".into()),
                LoweredStmt::Extern(_) => return Err("extern not allowed as if branch".into()),
                LoweredStmt::Tls(_) => return Err("thread_local not allowed as if branch".into()),
                LoweredStmt::Skip => return Err("Test function not allowed as if branch".into()),
            };
            let hir_else = else_branch
                .as_ref()
                .map(|e| lower_stmt(e, include_tests))
                .transpose()?
                .map(|ls| match ls {
                    LoweredStmt::Stmt(s) => Ok(s),
                    LoweredStmt::Function(_) => Err("Function not allowed as else branch"),
                    LoweredStmt::Class(_) => Err("Class not allowed as else branch"),
                    LoweredStmt::Enum(_) => Err("Enum not allowed as else branch"),
                    LoweredStmt::Struct(_) => Err("struct not allowed as else branch"),
                    LoweredStmt::Extern(_) => Err("extern not allowed as else branch"),
                    LoweredStmt::Tls(_) => Err("thread_local not allowed as else branch"),
                    LoweredStmt::Skip => Err("Test function not allowed as else branch"),
                })
                .transpose()?;

            Ok(LoweredStmt::Stmt(HirStmt::If {
                cond: hir_cond,
                then_branch: Box::new(hir_then),
                else_branch: hir_else.map(Box::new),
            }))
        }

        StmtKind::While { cond, body } => {
            let hir_cond = lower_expr(cond)?;
            let hir_body = match lower_stmt(body, include_tests)? {
                LoweredStmt::Stmt(s) => s,
                LoweredStmt::Function(_) => return Err("Function not allowed as while body".into()),
                LoweredStmt::Class(_) => return Err("Class not allowed as while body".into()),
                LoweredStmt::Enum(_) => return Err("Enum not allowed as while body".into()),
                LoweredStmt::Struct(_) => return Err("struct not allowed as while body".into()),
                LoweredStmt::Extern(_) => return Err("extern not allowed as while body".into()),
                LoweredStmt::Tls(_) => return Err("thread_local not allowed as while body".into()),
                LoweredStmt::Skip => return Err("Test function not allowed as while body".into()),
            };
            Ok(LoweredStmt::Stmt(HirStmt::While {
                cond: hir_cond,
                body: Box::new(hir_body),
            }))
        }

        StmtKind::ForIn { name, iter, body } => {
            let hir_iter = lower_expr(iter)?;
            let hir_body = match lower_stmt(body, include_tests)? {
                LoweredStmt::Stmt(s) => s,
                LoweredStmt::Function(_) => return Err("Function not allowed as for body".into()),
                LoweredStmt::Class(_) => return Err("Class not allowed as for body".into()),
                LoweredStmt::Enum(_) => return Err("Enum not allowed as for body".into()),
                LoweredStmt::Struct(_) => return Err("struct not allowed as for body".into()),
                LoweredStmt::Extern(_) => return Err("extern not allowed as for body".into()),
                LoweredStmt::Tls(_) => return Err("thread_local not allowed as for body".into()),
                LoweredStmt::Skip => return Err("Test function not allowed as for body".into()),
            };
            Ok(LoweredStmt::Stmt(HirStmt::ForIn {
                var: name.clone(),
                iter: hir_iter,
                body: Box::new(hir_body),
            }))
        }

        StmtKind::Function(func, export) => {
            // Skip test functions in production builds (like Rust)
            if func.is_test && !include_tests {
                return Ok(LoweredStmt::Skip);
            }
            lower_function_with_export(func, *export).map(LoweredStmt::Function)
        }

        StmtKind::Return(expr) => {
            let hir_expr = expr.as_ref().map(|e| lower_expr(e)).transpose()?;
            Ok(LoweredStmt::Stmt(HirStmt::Return(hir_expr)))
        }

        StmtKind::Break => Ok(LoweredStmt::Stmt(HirStmt::Break)),
        StmtKind::Continue => Ok(LoweredStmt::Stmt(HirStmt::Continue)),
        StmtKind::Jump(expr) => Ok(LoweredStmt::Stmt(HirStmt::Jump(lower_expr(expr)?))),

        // Handle class declarations
        StmtKind::Class(class_decl, _export) => lower_class(class_decl).map(LoweredStmt::Class),

        // Handle try-catch
        StmtKind::TryCatch {
            try_block,
            err_name,
            catch_block,
        } => {
            let hir_try = match lower_stmt(try_block, include_tests)? {
                LoweredStmt::Stmt(s) => s,
                _ => return Err("Invalid try block".into()),
            };
            let hir_catch = match lower_stmt(catch_block, include_tests)? {
                LoweredStmt::Stmt(s) => s,
                _ => return Err("Invalid catch block".into()),
            };
            Ok(LoweredStmt::Stmt(HirStmt::TryCatch {
                try_block: Box::new(hir_try),
                error_name: err_name.clone(),
                catch_block: Box::new(hir_catch),
            }))
        }

        // Handle throw (throw is an expression in AST, wrapped in ExprStmt)
        // No separate StmtKind::Throw - it's handled through ExprKind::Throw

        // Handle imports - now properly lowered to HIR
        StmtKind::Import { path, alias } => Ok(LoweredStmt::Stmt(HirStmt::Import {
            path: path.clone(),
            alias: alias.clone(),
        })),
        StmtKind::ImportDefault { path, alias } => Ok(LoweredStmt::Stmt(HirStmt::ImportDefault {
            path: path.clone(),
            alias: alias.clone(),
        })),
        StmtKind::ImportNames { path, names } => Ok(LoweredStmt::Stmt(HirStmt::ImportNames {
            path: path.clone(),
            names: names.clone(),
        })),

        // Handle extend statement
        StmtKind::Extend(_name, target, implements, methods, _export) => {
            let hir_methods: Result<Vec<HirFunction>, String> =
                methods.iter().map(|m| lower_function(m)).collect();
            Ok(LoweredStmt::Stmt(HirStmt::Extend {
                target: target.clone(),
                implements: implements.clone(),
                methods: hir_methods?,
            }))
        }

        // Unsafe block: lower inner statement and wrap in HirStmt::Unsafe
        StmtKind::UnsafeBlock(body) => match lower_stmt(body, include_tests)? {
            LoweredStmt::Stmt(inner) => Ok(LoweredStmt::Stmt(HirStmt::Unsafe(Box::new(inner)))),
            LoweredStmt::Function(_) => {
                Err("Function not allowed directly inside unsafe block".into())
            }
            LoweredStmt::Class(_) => Err("Class not allowed directly inside unsafe block".into()),
            LoweredStmt::Enum(_) => Err("Enum not allowed directly inside unsafe block".into()),
            LoweredStmt::Struct(_) => Err("struct not allowed inside unsafe block".into()),
            LoweredStmt::Extern(_) => Err("extern not allowed inside unsafe block".into()),
            LoweredStmt::Tls(_) => Err("thread_local not allowed inside unsafe block".into()),
            LoweredStmt::Skip => {
                Err("Test function not allowed directly inside unsafe block".into())
            }
        },

        // Defer block: lower inner statement and wrap in HirStmt::Defer
        StmtKind::Defer(block) => match lower_stmt(block, include_tests)? {
            LoweredStmt::Stmt(inner) => Ok(LoweredStmt::Stmt(HirStmt::Defer(Box::new(inner)))),
            LoweredStmt::Function(_) => Err("Function not allowed inside defer block".into()),
            LoweredStmt::Class(_) => Err("Class not allowed inside defer block".into()),
            LoweredStmt::Enum(_) => Err("Enum not allowed inside defer block".into()),
            LoweredStmt::Struct(_) => Err("struct not allowed inside defer block".into()),
            LoweredStmt::Extern(_) => Err("extern not allowed inside defer block".into()),
            LoweredStmt::Tls(_) => Err("thread_local not allowed inside defer block".into()),
            LoweredStmt::Skip => Err("Test function not allowed inside defer block".into()),
        },

        StmtKind::Region { name, body } => match lower_stmt(body, include_tests)? {
            LoweredStmt::Stmt(inner) => Ok(LoweredStmt::Stmt(HirStmt::Region {
                name: name.clone().unwrap_or_else(|| "_".to_string()),
                body: Box::new(inner),
            })),
            _ => Err("Function, class, or test not allowed directly inside region block".into()),
        },

        StmtKind::ExportDefaultFunction(func) => {
            lower_function_with_export(func, true).map(LoweredStmt::Function)
        }
        StmtKind::ExportDefaultClass(class_decl) => lower_class(class_decl).map(LoweredStmt::Class),

        StmtKind::LetObject(..) => {
            Err("object destructuring (`let { .. } = ..`) is not supported in compiled code".into())
        }

        StmtKind::Enum(enum_decl, _) => Ok(LoweredStmt::Enum(HirEnum {
            name: enum_decl.name.clone(),
            variants: enum_decl.variants.clone(),
        })),

        // Struct layouts survive for Phase 18 C-ABI POD returns; other
        // type-level decls still carry no runtime statements.
        StmtKind::Struct(decl, _) => {
            let fields = decl
                .fields
                .iter()
                .map(|(n, ty)| (n.clone(), type_from_annotation(ty)))
                .collect();
            Ok(LoweredStmt::Struct(HirStruct {
                name: decl.name.clone(),
                fields,
            }))
        }
        StmtKind::TypeAlias(..)
        | StmtKind::Interface(..)
        | StmtKind::ExportDefault(_)
        | StmtKind::HeaderImport { .. } => Ok(LoweredStmt::Stmt(HirStmt::Block(Vec::new()))),

        // Runtime decorator defs become ordinary functions so LIR/Adesh can
        // apply `@name` via call_indirect(decorator, target, meta). Compile/
        // typecheck/emit phases stay in decorator_compile; without a Runtime
        // body there is nothing to bind at execution time.
        StmtKind::Decorator(def, export) => {
            use super::ast::DecoratorPhase;
            let runtime_body = def.phases.iter().find_map(|phase| match phase {
                DecoratorPhase::Runtime(body) => Some(Arc::clone(body)),
                _ => None,
            });
            let Some(body) = runtime_body else {
                return Ok(LoweredStmt::Stmt(HirStmt::Block(Vec::new())));
            };
            let func = Function {
                name: def.name.clone(),
                type_params: Vec::new(),
                params: def.params.clone(),
                body,
                visibility: None,
                ret_type: None,
                is_async: false,
                is_static: false,
                is_abstract: false,
                is_constructor: false,
                is_getter: false,
                is_setter: false,
                is_operator: false,
                operator_symbol: None,
                decorators: Vec::new(),
                is_test: false,
                test_ignore: false,
                test_expect_fail: false,
                test_timeout: None,
                is_unsafe: def.requires_unsafe,
            };
            lower_function_with_export(&func, *export).map(LoweredStmt::Function)
        }

        // Linkage declarations become `HirModule.externs` (Phase 18).
        StmtKind::ExternFunction(decl) => {
            Ok(LoweredStmt::Extern(vec![lower_extern_function(decl)?]))
        }
        StmtKind::ExternBlock { functions, .. } => {
            // ABI is per-decl in the AST (`ExternFunctionDecl.abi`); the block
            // string is already applied by the parser when building each decl.
            let mut out = Vec::with_capacity(functions.len());
            for decl in functions {
                out.push(lower_extern_function(decl)?);
            }
            Ok(LoweredStmt::Extern(out))
        }
    }
}

fn lower_class(class_decl: &ClassDecl) -> Result<HirClass, String> {
    let mut methods = Vec::new();
    let mut static_methods = Vec::new();

    // Lower instance methods
    for method in &class_decl.methods {
        let hir_method = lower_method(method, false)?;
        methods.push(hir_method);
    }

    // Lower static methods
    for method in &class_decl.static_methods {
        let hir_method = lower_method(method, true)?;
        static_methods.push(hir_method);
    }

    // Lower decorators
    let decorators: Result<Vec<_>, _> = class_decl.decorators.iter().map(lower_expr).collect();

    // ClassDecl fields: (name, type, visibility, decorators, optional init)
    let mut fields = Vec::with_capacity(class_decl.fields.len());
    let mut field_types = Vec::new();
    let mut narrow_fields = Vec::new();
    for (fname, ty, _vis, _decs, init) in &class_decl.fields {
        if !ty.trim().is_empty() {
            field_types.push((fname.clone(), type_from_annotation(ty)));
        }
        if let Some(narrow) = super::narrow_fields::narrow_annotation(ty) {
            narrow_fields.push((fname.clone(), narrow));
        }
        let hir_init = match init {
            Some(e) => Some(lower_expr(e)?),
            None => None,
        };
        fields.push((fname.clone(), hir_init));
    }

    Ok(HirClass {
        name: class_decl.name.clone(),
        extends: class_decl.extends.clone(),
        methods,
        static_methods,
        decorators: decorators?,
        fields,
        field_types,
        narrow_fields,
    })
}

fn lower_method(func: &Function, is_static: bool) -> Result<HirMethod, String> {
    let params: Vec<(String, Option<HirType>)> = func
        .params
        .iter()
        .map(|(name, _default, ty)| (name.clone(), ty.as_ref().map(|t| type_from_annotation(t))))
        .collect();

    let defaults = func.params.iter().map(|(_, default, _)| default);
    let defaults: Result<Vec<_>, _> = defaults
        .map(|default| default.as_ref().map(lower_expr).transpose())
        .collect();

    let mut body_stmts = Vec::new();
    // For methods, always include all code (not top-level)
    let include_tests = true;
    let list = StatementList::start();
    for s in func.body.iter() {
        match lower_stmt(s, include_tests)? {
            LoweredStmt::Stmt(hs) => list.push(&mut body_stmts, hs),
            LoweredStmt::Function(f) => {
                body_stmts.push(HirStmt::FunctionDef {
                    name: f.name,
                    params: f.params,
                    body: f.body,
                    ret_type: f.ret_type,
                    is_async: f.is_async,
                    decorators: f.decorators,
                    move_params: f.move_params,
                    is_unsafe: f.is_unsafe,
                });
            }
            LoweredStmt::Class(c) => {
                body_stmts.push(HirStmt::ClassDef(c));
            }
            LoweredStmt::Enum(_) => {}
            LoweredStmt::Struct(_) => {
                return Err("struct declarations must be at module scope".into());
            }
            LoweredStmt::Extern(_) => {
                return Err("extern declarations must be at module scope".into());
            }
            LoweredStmt::Tls(_) => {
                return Err("thread_local declarations must be at module scope".into());
            }
            LoweredStmt::Skip => {} // Won't happen since include_tests=true
        }
    }

    let ret_ty = func.ret_type.as_ref().map(|t| type_from_annotation(t));
    type_returned_literals(ret_ty.as_ref(), &mut body_stmts);

    Ok(HirMethod {
        name: func.name.clone(),
        params,
        defaults: defaults?,
        body: Arc::new(body_stmts),
        ret_type: func.ret_type.as_ref().map(|t| type_from_annotation(t)),
        is_static,
        is_async: func.is_async,
        is_unsafe: func.is_unsafe,
    })
}

fn lower_function(func: &Function) -> Result<HirFunction, String> {
    lower_function_with_export(func, false)
}

fn function_type_from_annotation(func: &Function, annotation: &str) -> HirType {
    if func.type_params.is_empty() {
        return type_from_annotation(annotation);
    }
    // Unspecialized generic functions use the dynamic ABI, not concrete class types.
    let mut erased = String::with_capacity(annotation.len());
    let mut token = String::new();
    for ch in annotation.chars().chain(std::iter::once(' ')) {
        if ch.is_alphanumeric() || ch == '_' {
            token.push(ch);
        } else {
            if func.type_params.contains(&token) {
                erased.push_str("any");
            } else {
                erased.push_str(&token);
            }
            token.clear();
            erased.push(ch);
        }
    }
    type_from_annotation(erased.trim())
}

/// Turn scalar self recursion into ordinary control flow before backend selection.
/// Only accept decision trees with explicit exits. A fallthrough path would
/// otherwise silently start another iteration, and cleanup needs a real frame.
fn loopify_self_calls(func: &Function, body: &mut Vec<HirStmt>) {
    if func.is_async
        || !func.decorators.is_empty()
        || !func.type_params.is_empty()
        || !matches!(func.ret_type.as_deref(), Some("int" | "i64"))
        || func.params.iter().any(|(name, default, ty)| {
            default.is_some()
                || name == &func.name
                || name.starts_with("...")
                || ty != &func.ret_type
        })
    {
        return;
    }

    fn scalar(expr: &HirExpr, f: &Function) -> bool {
        match expr {
            HirExpr::Literal(HirLiteral::Int(_) | HirLiteral::I64(_)) => true,
            HirExpr::LoadVar(name) => f.params.iter().any(|p| &p.0 == name),
            HirExpr::BinaryOp(
                a,
                BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Mod
                | BinOp::BitAnd
                | BinOp::BitOr
                | BinOp::BitXor,
                b,
            ) => scalar(a, f) && scalar(b, f),
            _ => false,
        }
    }

    // None rejects the whole function. Some(true) means all paths exit.
    fn check(stmt: &HirStmt, f: &Function, found: &mut bool) -> Option<bool> {
        match stmt {
            HirStmt::Block(stmts) => {
                let mut exits = false;
                for s in stmts {
                    exits |= check(s, f, found)?;
                }
                Some(exits)
            }
            HirStmt::If {
                cond:
                    HirExpr::BinaryOp(
                        a,
                        BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne,
                        b,
                    ),
                then_branch,
                else_branch,
            } if scalar(a, f) && scalar(b, f) => {
                let yes = check(then_branch, f, found)?;
                let no = match else_branch {
                    Some(s) => check(s, f, found)?,
                    None => false,
                };
                Some(yes && no)
            }
            HirStmt::Return(Some(HirExpr::Call(target, args, types)))
                if matches!(target.as_ref(), HirExpr::LoadVar(n) if n == &f.name)
                    && types.is_empty()
                    && args.len() == f.params.len()
                    && args.iter().all(|a| scalar(a, f)) =>
            {
                *found = true;
                Some(true)
            }
            HirStmt::Return(Some(e)) if scalar(e, f) => Some(true),
            _ => None,
        }
    }

    fn rewrite(stmt: &mut HirStmt, f: &Function) {
        match stmt {
            HirStmt::Block(stmts) => {
                for s in stmts {
                    rewrite(s, f);
                }
            }
            HirStmt::If {
                then_branch,
                else_branch,
                ..
            } => {
                rewrite(then_branch, f);
                if let Some(s) = else_branch {
                    rewrite(s, f);
                }
            }
            HirStmt::Return(Some(HirExpr::Call(_, args, _))) => {
                // Stage every argument before overwriting any parameter (swaps).
                let mut steps = Vec::new();
                let mut stores = Vec::new();
                for (i, (arg, (param, _, _))) in args.drain(..).zip(&f.params).enumerate() {
                    if matches!(&arg, HirExpr::LoadVar(n) if n == param) {
                        continue;
                    }
                    let name = format!("$tail{i}");
                    steps.push(HirStmt::Let {
                        name: name.clone(),
                        init: Some(arg),
                        ty: None,
                        is_const: false,
                        is_borrowed: None,
                        is_atomic: false,
                    });
                    stores.push(HirStmt::Assign {
                        target: HirExpr::LoadVar(param.clone()),
                        value: HirExpr::LoadVar(name),
                        is_move: false,
                    });
                }
                steps.extend(stores);
                steps.push(HirStmt::Continue);
                *stmt = HirStmt::Block(steps);
            }
            _ => {}
        }
    }

    let mut found = false;
    let mut exits = false;
    for stmt in body.iter() {
        let Some(exit) = check(stmt, func, &mut found) else {
            return;
        };
        exits |= exit;
    }
    if found && exits {
        let mut block = HirStmt::Block(std::mem::take(body));
        rewrite(&mut block, func);
        body.push(HirStmt::While {
            cond: HirExpr::Literal(HirLiteral::Bool(true)),
            body: Box::new(block),
        });
    }
}

fn lower_function_with_export(func: &Function, is_exported: bool) -> Result<HirFunction, String> {
    // For function bodies, always include all code (not top-level)
    let include_tests = true;
    // FFI: Exported functions can optionally have type annotations.
    // If omitted, parameters default to Any (dynamic) and return type defaults to Any.
    // Type annotations are only required when generating C FFI headers (--emit-header).

    let params: Result<Vec<(String, Option<HirType>, Option<HirExpr>)>, String> = func
        .params
        .iter()
        .map(|(name, default, ty)| {
            let hir_default = default.as_ref().map(|d| lower_expr(d)).transpose()?;
            Ok((
                name.clone(),
                ty.as_ref().map(|t| function_type_from_annotation(func, t)),
                hir_default,
            ))
        })
        .collect();
    let params = params?;

    let mut body_stmts = Vec::new();
    let list = StatementList::start();
    for s in func.body.iter() {
        match lower_stmt(s, include_tests)? {
            LoweredStmt::Stmt(hs) => list.push(&mut body_stmts, hs),
            LoweredStmt::Function(f) => {
                body_stmts.push(HirStmt::FunctionDef {
                    name: f.name,
                    params: f.params,
                    body: f.body,
                    ret_type: f.ret_type,
                    is_async: f.is_async,
                    decorators: f.decorators,
                    move_params: f.move_params,
                    is_unsafe: f.is_unsafe,
                });
            }
            LoweredStmt::Class(c) => {
                body_stmts.push(HirStmt::ClassDef(c));
            }
            LoweredStmt::Enum(_) => {}
            LoweredStmt::Struct(_) => {
                return Err("struct declarations must be at module scope".into());
            }
            LoweredStmt::Extern(_) => {
                return Err("extern declarations must be at module scope".into());
            }
            LoweredStmt::Tls(_) => {
                return Err("thread_local declarations must be at module scope".into());
            }
            LoweredStmt::Skip => {} // Won't happen since include_tests=true
        }
    }

    loopify_self_calls(func, &mut body_stmts);
    let ret_ty = func.ret_type.as_ref().map(|t| type_from_annotation(t));
    type_returned_literals(ret_ty.as_ref(), &mut body_stmts);

    // Lower decorators
    let decorators: Result<Vec<_>, _> = func.decorators.iter().map(lower_expr).collect();

    Ok(HirFunction {
        name: func.name.clone(),
        params,
        body: Arc::new(body_stmts),
        ret_type: func
            .ret_type
            .as_ref()
            .map(|t| function_type_from_annotation(func, t)),
        is_async: func.is_async,
        decorators: decorators?,
        is_exported,
        move_params: Vec::new(),
        is_test: func.is_test,
        test_ignore: func.test_ignore,
        test_expect_fail: func.test_expect_fail,
        test_timeout: func.test_timeout,
        is_unsafe: func.is_unsafe,
        generic: (!func.type_params.is_empty()).then(|| {
            Arc::new(crate::parsing::hir::HirGeneric {
                type_params: func.type_params.clone(),
                params: func
                    .params
                    .iter()
                    .map(|(_, _, ty)| ty.as_deref().map(type_from_annotation))
                    .collect(),
                ret: func.ret_type.as_deref().map(type_from_annotation),
            })
        }),
    })
}

fn resolve_hir_typeof(arg: &Expr) -> Option<HirExpr> {
    match &arg.kind {
        ExprKind::Variable(name) => {
            let clean = clean_type_name(name);
            if KNOWN_TYPE_ALIASES.with(|cell| {
                let map = cell.borrow();
                map.contains_key(name) || map.contains_key(clean)
            }) {
                return Some(HirExpr::Literal(HirLiteral::String(clean.to_string())));
            }
            None
        }
        ExprKind::Get(target, field) => {
            if let ExprKind::Variable(tname) = &target.kind {
                let resolved = KNOWN_TYPE_ALIASES.with(|cell| {
                    let map = cell.borrow();
                    let entry = map.get(tname).or_else(|| map.get(clean_type_name(tname)));
                    if let Some((fields, _)) = entry {
                        for (fname, _, ftype) in fields {
                            if fname == field {
                                return Some(ftype.clone());
                            }
                        }
                    }
                    None
                });
                if let Some(target_type) = resolved {
                    let clean = clean_type_name(target_type.trim_start_matches('?'));
                    return Some(HirExpr::Literal(HirLiteral::String(clean.to_string())));
                }
            }
            None
        }
        _ => None,
    }
}

/// The operator of `op`, unless it only assigns.
fn compound_operator(op: &TokenKind) -> Option<BinOp> {
    match op {
        TokenKind::Equal => None,
        TokenKind::PlusEqual => Some(BinOp::Add),
        TokenKind::MinusEqual => Some(BinOp::Sub),
        TokenKind::StarEqual => Some(BinOp::Mul),
        TokenKind::SlashEqual => Some(BinOp::Div),
        TokenKind::PercentEqual => Some(BinOp::Mod),
        TokenKind::AmpersandEqual => Some(BinOp::BitAnd),
        TokenKind::PipeEqual => Some(BinOp::BitOr),
        TokenKind::CaretEqual => Some(BinOp::BitXor),
        TokenKind::ShiftLeftEqual => Some(BinOp::ShiftLeft),
        TokenKind::ShiftRightEqual => Some(BinOp::ShiftRight),
        TokenKind::StarStarEqual => Some(BinOp::Pow),
        TokenKind::NullCoalesceEqual => Some(BinOp::NullCoalesce),
        _ => None,
    }
}

/// The target and the new value of an assignment to a place that needs names
/// for its indexes. The target can be evaluated again.
fn assign_with_names(assignment: &Expr) -> Result<Option<(HirExpr, HirExpr)>, String> {
    let ExprKind::AssignOp(target, op, value) = &assignment.kind else {
        return Ok(None);
    };
    let changed = match &target.kind {
        // The element itself is evaluated once.
        ExprKind::Index(object, _) | ExprKind::Get(object, _) if *op == TokenKind::Equal => object,
        _ => target,
    };
    if !index_once::needs_names(changed) {
        return Ok(None);
    }
    let value = index_once::lower_value(value, &lower_expr)?;
    let place = |place: &Expr| index_once::lower_place(place, &lower_expr);
    let target = place(target)?;
    let value = match compound_operator(op) {
        Some(op) => HirExpr::BinaryOp(Box::new(target.clone()), op, Box::new(value)),
        None => value,
    };
    Ok(Some((target, value)))
}

fn lower_expr(expr: &Expr) -> Result<HirExpr, String> {
    let changed = match &expr.kind {
        ExprKind::Call(callee, ..) => match &callee.kind {
            ExprKind::Get(object, method) if index_once::changes_receiver(method) => Some(object),
            _ => None,
        },
        ExprKind::AssignOp(place, ..) | ExprKind::Set(place, ..) | ExprKind::Update(.., place) => {
            Some(place)
        }
        _ => None,
    };
    let lowered = match changed {
        Some(place) => index_once::with_names(place, || lower_expr_kind(expr))?,
        None => lower_expr_kind(expr)?,
    };
    if !matches!(lowered, HirExpr::Literal(_)) {
        index_once::evaluated();
    }
    Ok(lowered)
}

fn lower_expr_kind(expr: &Expr) -> Result<HirExpr, String> {
    match &expr.kind {
        ExprKind::Literal(val) => Ok(HirExpr::Literal(value_to_hir_literal(val))),

        ExprKind::Variable(name) => {
            let clean = clean_type_name(name);
            if KNOWN_TYPE_ALIASES.with(|cell| {
                let map = cell.borrow();
                map.contains_key(name) || map.contains_key(clean)
            }) {
                return Ok(HirExpr::Literal(HirLiteral::String(clean.to_string())));
            }
            Ok(HirExpr::LoadVar(name.clone()))
        }

        ExprKind::Assign(name, value) => {
            let hir_value = lower_expr(value)?;
            Ok(HirExpr::StoreVar(name.clone(), Box::new(hir_value)))
        }

        ExprKind::AssignOp(target, op, value) => {
            if let Some((target, value)) = assign_with_names(expr)? {
                return Ok(match target {
                    HirExpr::MemberAccess(object, field) => {
                        HirExpr::SetMember(object, field, Box::new(value))
                    }
                    HirExpr::Index(container, index) => HirExpr::Call(
                        Box::new(HirExpr::LoadVar("set_index".to_string())),
                        vec![*container, *index, value],
                        vec![],
                    ),
                    _ => unreachable!("only a part of a variable gets names"),
                });
            }
            // Compound ops are not expanded by the parser; expand here so
            // expression-position assigns (`x &= y`) match the interpreter.
            let hir_rhs = lower_expr(value)?;
            let bin = compound_operator(op);
            let hir_value = if let Some(binop) = bin {
                let lhs = lower_expr(target)?;
                HirExpr::BinaryOp(Box::new(lhs), binop, Box::new(hir_rhs))
            } else {
                hir_rhs
            };
            if let ExprKind::Variable(name) = &target.kind {
                Ok(HirExpr::StoreVar(name.clone(), Box::new(hir_value)))
            } else if let ExprKind::Get(obj, field) = &target.kind {
                // Handle property assignment: obj.field = value
                let hir_obj = lower_expr(obj)?;
                Ok(HirExpr::SetMember(
                    Box::new(hir_obj),
                    field.clone(),
                    Box::new(hir_value),
                ))
            } else if let ExprKind::Index(container, idx_expr) = &target.kind {
                // Lower index assignment to builtin set_index(container, index, value)
                let hir_container = lower_expr(container)?;
                let hir_index = lower_expr(idx_expr)?;
                Ok(HirExpr::Call(
                    Box::new(HirExpr::LoadVar("set_index".to_string())),
                    vec![hir_container, hir_index, hir_value],
                    vec![],
                ))
            } else {
                // For complex targets, evaluate the (possibly expanded) value
                Ok(hir_value)
            }
        }

        ExprKind::Binary(left, op, right) => {
            let hir_left = lower_expr(left)?;
            let hir_right = lower_expr(right)?;
            let bin_op = token_to_binop(op)?;
            Ok(HirExpr::BinaryOp(
                Box::new(hir_left),
                bin_op,
                Box::new(hir_right),
            ))
        }

        ExprKind::Unary(op, operand) => {
            if *op == TokenKind::Typeof {
                if let Some(hir_type_str) = resolve_hir_typeof(operand) {
                    return Ok(hir_type_str);
                }
            }

            // Special case: fold unary minus on numeric literals into signed literals
            if *op == TokenKind::Minus {
                if let ExprKind::Literal(val) = &operand.kind {
                    match val {
                        Value::Number(n) => {
                            let neg = -(*n);
                            let is_integer = neg.fract().abs() < 1e-12;
                            if is_integer {
                                return Ok(HirExpr::Literal(HirLiteral::Int(neg as i64)));
                            } else {
                                return Ok(HirExpr::Literal(HirLiteral::Float(neg)));
                            }
                        }
                        Value::U8(n) => return Ok(HirExpr::Literal(HirLiteral::I8(-(*n as i8)))),
                        Value::U16(n) => {
                            return Ok(HirExpr::Literal(HirLiteral::I16(-(*n as i16))));
                        }
                        Value::U32(n) => {
                            return Ok(HirExpr::Literal(HirLiteral::I32(-(*n as i32))));
                        }
                        Value::U64(n) => {
                            return Ok(HirExpr::Literal(HirLiteral::I64(-(*n as i64))));
                        }
                        Value::I8(n) => return Ok(HirExpr::Literal(HirLiteral::I8(-*n))),
                        Value::I16(n) => return Ok(HirExpr::Literal(HirLiteral::I16(-*n))),
                        Value::I32(n) => return Ok(HirExpr::Literal(HirLiteral::I32(-*n))),
                        Value::I64(n) => return Ok(HirExpr::Literal(HirLiteral::I64(-*n))),
                        Value::I128(n) => return Ok(HirExpr::Literal(HirLiteral::I128(-*n))),
                        Value::F32(n) => return Ok(HirExpr::Literal(HirLiteral::F32(-*n))),
                        Value::F64(n) => return Ok(HirExpr::Literal(HirLiteral::F64(-*n))),
                        _ => {}
                    }
                }
            }

            // Handle borrow/unary operators that map directly to HIR borrow/deref
            if *op == TokenKind::Ampersand {
                let hir_operand = lower_expr(operand)?;
                return Ok(HirExpr::Borrow(Box::new(hir_operand), false));
            }
            if *op == TokenKind::BangEqual {
                // Parser uses BangEqual as a marker for `&mut` (legacy); lower to BorrowMut
                let hir_operand = lower_expr(operand)?;
                return Ok(HirExpr::BorrowMut(Box::new(hir_operand)));
            }
            if *op == TokenKind::Star {
                let hir_operand = lower_expr(operand)?;
                return Ok(HirExpr::Deref(Box::new(hir_operand)));
            }

            let hir_operand = lower_expr(operand)?;
            let unary_op = token_to_unaryop(op)?;
            Ok(HirExpr::UnaryOp(unary_op, Box::new(hir_operand)))
        }

        ExprKind::Logical(left, op, right) => {
            let hir_left = lower_expr(left)?;
            let hir_right = lower_expr(right)?;
            let bin_op = match op {
                TokenKind::And | TokenKind::AndAnd => BinOp::And,
                TokenKind::Or | TokenKind::OrOr => BinOp::Or,
                _ => return Err(format!("Unknown logical operator: {:?}", op)),
            };
            Ok(HirExpr::BinaryOp(
                Box::new(hir_left),
                bin_op,
                Box::new(hir_right),
            ))
        }

        ExprKind::Grouping(inner) => lower_expr(inner),

        ExprKind::Call(callee, args, type_args) => {
            // Check if this is a typeof / type builtin call
            if let ExprKind::Variable(fn_name) = &callee.kind {
                if (fn_name == "type" || fn_name == "typeof") && args.len() == 1 {
                    if let Some(hir_type_str) = resolve_hir_typeof(&args[0]) {
                        return Ok(hir_type_str);
                    }
                }
            }

            // Check if this is a method call
            if let ExprKind::Get(obj, method_name) = &callee.kind {
                let hir_obj = if index_once::changes_receiver(method_name) {
                    index_once::lower_place(obj, &lower_expr)?
                } else {
                    lower_expr(obj)?
                };
                let hir_args: Result<Vec<_>, _> = args.iter().map(lower_expr).collect();
                Ok(HirExpr::MethodCall(
                    Box::new(hir_obj),
                    method_name.clone(),
                    hir_args?,
                ))
            } else if let ExprKind::Variable(fn_name) = &callee.kind {
                // The parser desugars `free(p)` to a `__free(p)` call.
                // Normalize it to the dedicated HIR node so the memory-safety
                // analyses (CFG borrow dataflow: double-free, use-after-free,
                // free-while-borrowed; unsafe-pointer tracking) actually see
                // frees. `__alloc` stays a call: its argument is a raw byte
                // size, while the Alloc node means element-count * elem_size.
                if fn_name == "__weak" {
                    super::weak_instances::note();
                }
                if fn_name == "__free" && args.len() == 1 {
                    let hir_ptr = lower_expr(&args[0])?;
                    return Ok(HirExpr::Free(Box::new(hir_ptr)));
                }

                // `alloc<T>(count)` is element-count based.  Preserve the
                // type argument as the dedicated HIR allocation node so LIR
                // and AOT/JIT lowering can retain the element width.  The
                // untyped `alloc(count)` form intentionally remains a raw
                // byte allocation for compatibility.
                if fn_name == "__alloc"
                    && (args.len() == 1 || args.len() == 2)
                    && type_args.len() == 1
                {
                    let elem_type = type_from_annotation(&type_args[0]);
                    let count = lower_expr(&args[0])?;
                    // As many bytes as elements: the same as `alloc(count)`.
                    if matches!(elem_type, HirType::U8) {
                        let callee = Box::new(lower_expr(callee)?);
                        return Ok(HirExpr::Call(callee, vec![count], Vec::new()));
                    }
                    return Ok(HirExpr::Alloc(Box::new(elem_type), Box::new(count)));
                }

                let hir_callee = lower_expr(callee)?;
                let mut hir_args = args.iter().map(lower_expr).collect::<Result<Vec<_>, _>>()?;
                let types = KNOWN_FN_PARAM_TYPES.with(|cell| cell.borrow().get(fn_name).cloned());
                for (arg, ty) in hir_args.iter_mut().zip(types.iter().flatten()) {
                    let value = std::mem::replace(arg, HirExpr::Literal(HirLiteral::Null));
                    *arg = literal_of_type(ty.as_ref(), value);
                }
                let hir_args: Result<Vec<_>, String> = Ok(hir_args);
                Ok(HirExpr::Call(
                    Box::new(hir_callee),
                    hir_args?,
                    type_args.clone(),
                ))
            } else {
                let hir_callee = lower_expr(callee)?;
                let hir_args: Result<Vec<_>, _> = args.iter().map(lower_expr).collect();
                Ok(HirExpr::Call(
                    Box::new(hir_callee),
                    hir_args?,
                    type_args.clone(),
                ))
            }
        }

        ExprKind::Array(elements) => {
            let hir_elements: Result<Vec<_>, _> = elements.iter().map(lower_expr).collect();
            Ok(HirExpr::ArrayLiteral(widen_number_literals(hir_elements?)))
        }

        ExprKind::Tuple(elements) => {
            let hir_elements: Result<Vec<_>, _> = elements.iter().map(lower_expr).collect();
            Ok(HirExpr::TupleLiteral(hir_elements?))
        }

        ExprKind::SetLiteral(elements) => {
            let hir_elements: Result<Vec<_>, _> = elements.iter().map(lower_expr).collect();
            Ok(HirExpr::SetLiteral(hir_elements?))
        }

        ExprKind::Object(fields) => {
            let hir_fields: Result<Vec<_>, _> = fields
                .iter()
                .map(|(k, v)| lower_expr(v).map(|hv| (k.clone(), hv)))
                .collect();
            Ok(HirExpr::ObjectLiteral(hir_fields?))
        }

        ExprKind::StructLiteral(name, fields) => {
            let hir_fields: Result<Vec<_>, _> = fields
                .iter()
                .map(|(k, v)| lower_expr(v).map(|hv| (k.clone(), hv)))
                .collect();
            Ok(HirExpr::StructLiteral(name.clone(), hir_fields?))
        }

        ExprKind::Index(target, index) => {
            let hir_target = lower_expr(target)?;
            let hir_index = lower_expr(index)?;
            Ok(HirExpr::Index(Box::new(hir_target), Box::new(hir_index)))
        }

        ExprKind::Get(target, field) => {
            if let ExprKind::Variable(tname) = &target.kind {
                let resolved = KNOWN_TYPE_ALIASES.with(|cell| {
                    let map = cell.borrow();
                    if let Some((fields, _)) = map.get(tname) {
                        for (fname, _, ftype) in fields {
                            if fname == field {
                                return Some(ftype.clone());
                            }
                        }
                    }
                    None
                });
                if let Some(target_type) = resolved {
                    let clean = target_type.trim_start_matches('?').to_string();
                    return Ok(HirExpr::Literal(HirLiteral::String(clean)));
                }
            }
            let hir_target = lower_expr(target)?;
            Ok(HirExpr::MemberAccess(Box::new(hir_target), field.clone()))
        }

        ExprKind::Set(target, field, value) => {
            let (hir_value, hir_target) = if index_once::needs_names(target) {
                let value = index_once::lower_value(value, &lower_expr)?;
                (value, index_once::lower_place(target, &lower_expr)?)
            } else {
                let target = lower_expr(target)?;
                (lower_expr(value)?, target)
            };
            Ok(HirExpr::SetMember(
                Box::new(hir_target),
                field.clone(),
                Box::new(hir_value),
            ))
        }

        ExprKind::Conditional(cond, then_expr, else_expr) => {
            let hir_cond = lower_expr(cond)?;
            let hir_then = lower_expr(then_expr)?;
            let hir_else = lower_expr(else_expr)?;
            Ok(HirExpr::Conditional(
                Box::new(hir_cond),
                Box::new(hir_then),
                Box::new(hir_else),
            ))
        }

        ExprKind::Fn(params, body, is_async) => {
            let hir_params: Vec<(String, Option<HirType>)> = params
                .iter()
                .map(|(name, _default, ty)| {
                    (name.clone(), ty.as_ref().map(|t| type_from_annotation(t)))
                })
                .collect();

            let mut hir_body = Vec::new();
            // For lambda/closure bodies, always include all code
            let include_tests = true;
            // Dereference Arc to iterate
            let list = StatementList::start();
            for s in body.as_ref() {
                match lower_stmt(s, include_tests)? {
                    LoweredStmt::Stmt(hs) => list.push(&mut hir_body, hs),
                    LoweredStmt::Function(f) => {
                        hir_body.push(HirStmt::FunctionDef {
                            name: f.name,
                            params: f.params,
                            body: f.body,
                            ret_type: f.ret_type,
                            is_async: f.is_async,
                            decorators: f.decorators,
                            move_params: f.move_params,
                            is_unsafe: f.is_unsafe,
                        });
                    }
                    LoweredStmt::Class(c) => {
                        hir_body.push(HirStmt::ClassDef(c));
                    }
                    LoweredStmt::Enum(_) => {}
                    LoweredStmt::Struct(_) => {
                        return Err("struct declarations must be at module scope".into());
                    }
                    LoweredStmt::Extern(_) => {
                        return Err("extern declarations must be at module scope".into());
                    }
                    LoweredStmt::Tls(_) => {
                        return Err("thread_local declarations must be at module scope".into());
                    }
                    LoweredStmt::Skip => {} // Won't happen in lambda body
                }
            }
            let defaults: Result<Vec<_>, _> = params
                .iter()
                .map(|(_, default, _)| default.as_ref().map(lower_expr).transpose())
                .collect();
            let hir_body = Arc::new(hir_body);
            super::missing_arguments::note_closure(&hir_body, defaults?);
            Ok(HirExpr::Lambda(hir_params, hir_body, *is_async))
        }

        ExprKind::New(class_expr, args) => {
            fn extract_new_class_name(expr: &Expr) -> String {
                match &expr.kind {
                    ExprKind::Variable(name) => name.clone(),
                    ExprKind::Get(obj, field) => {
                        let base = extract_new_class_name(obj);
                        if base == "__dynamic_class__" {
                            base
                        } else {
                            format!("{base}.{field}")
                        }
                    }
                    _ => "__dynamic_class__".to_string(),
                }
            }
            let class_name = extract_new_class_name(class_expr);

            let struct_fields_opt =
                KNOWN_STRUCTS.with(|cell| cell.borrow().get(&class_name).cloned());
            if let Some(struct_fields) = struct_fields_opt {
                if args.len() == 1 {
                    if let ExprKind::Object(kvs) = &args[0].kind {
                        let hir_fields: Result<Vec<_>, _> = kvs
                            .iter()
                            .map(|(k, v)| lower_expr(v).map(|hv| (k.clone(), hv)))
                            .collect();
                        return Ok(HirExpr::StructLiteral(class_name, hir_fields?));
                    }
                }
                let hir_args: Result<Vec<_>, _> = args.iter().map(lower_expr).collect();
                let hir_args = hir_args?;
                let mut hir_fields = Vec::with_capacity(hir_args.len());
                for (i, arg_expr) in hir_args.into_iter().enumerate() {
                    let field_name = struct_fields
                        .get(i)
                        .map(|(fname, _)| fname.clone())
                        .unwrap_or_else(|| format!("field_{}", i));
                    hir_fields.push((field_name, arg_expr));
                }
                return Ok(HirExpr::StructLiteral(class_name, hir_fields));
            }

            let hir_args: Result<Vec<_>, _> = args.iter().map(lower_expr).collect();
            Ok(HirExpr::NewInstance(class_name, hir_args?))
        }

        ExprKind::Await(inner) => {
            let hir_inner = lower_expr(inner)?;
            Ok(HirExpr::Await(Box::new(hir_inner)))
        }

        ExprKind::Spawn(inner) => {
            let hir_inner = lower_expr(inner)?;
            Ok(HirExpr::Spawn(Box::new(hir_inner)))
        }

        ExprKind::Throw(inner) => {
            // Throw as an expression - wrap in a throw HIR stmt pattern
            let hir_inner = lower_expr(inner)?;
            // For now, just evaluate the expression (throw is usually statement-level)
            Ok(hir_inner)
        }

        ExprKind::Range(start, end, inclusive) => {
            let hir_start = literal_of_type(Some(&HirType::I64), lower_expr(start)?);
            let hir_end = literal_of_type(Some(&HirType::I64), lower_expr(end)?);
            Ok(HirExpr::Range(
                Box::new(hir_start),
                Box::new(hir_end),
                *inclusive,
            ))
        }

        ExprKind::Spread(inner) => {
            let hir_inner = lower_expr(inner)?;
            Ok(HirExpr::Spread(Box::new(hir_inner)))
        }

        ExprKind::OptGet(inner, member) => {
            let hir_inner = lower_expr(inner)?;
            Ok(HirExpr::OptionalGet(Box::new(hir_inner), member.clone()))
        }

        ExprKind::NonNull(inner) => {
            let hir_inner = lower_expr(inner)?;
            Ok(HirExpr::NonNull(Box::new(hir_inner)))
        }

        ExprKind::Try(inner) => lower_expr(inner),

        ExprKind::Update(is_increment, is_postfix, target) => {
            let hir_target = index_once::lower_place(target, &lower_expr)?;
            Ok(HirExpr::Update(
                Box::new(hir_target),
                *is_increment,
                !*is_postfix,
            ))
        }

        ExprKind::Match(scrutinee, arms) => {
            let hir_scrutinee = lower_expr(scrutinee)?;
            let hir_arms: Result<Vec<(HirPattern, HirExpr)>, String> = arms
                .iter()
                .map(|(pat, expr)| {
                    let hir_pattern = lower_pattern(pat)?;
                    let hir_expr = lower_expr(expr)?;
                    Ok((hir_pattern, hir_expr))
                })
                .collect();
            Ok(HirExpr::Match(Box::new(hir_scrutinee), hir_arms?))
        }

        ExprKind::Format(inner, spec) => {
            let hir_inner = lower_expr(inner)?;
            Ok(HirExpr::Format(Box::new(hir_inner), spec.clone()))
        }

        ExprKind::Cast(inner, target_ty_ann) => {
            let hir_inner = lower_expr(inner)?;
            let target_ty = type_from_annotation(target_ty_ann);
            Ok(HirExpr::Cast(Box::new(hir_inner), target_ty))
        }

        ExprKind::AssignTuple(names, value) => {
            let hir_value = lower_expr(value)?;
            let wrapped_value = match hir_value {
                HirExpr::LoadVar(name) => HirExpr::Move(Box::new(HirExpr::LoadVar(name))),
                other => other,
            };
            Ok(HirExpr::AssignTuple(names.clone(), Box::new(wrapped_value)))
        }

        ExprKind::AssignObject(properties, value) => {
            let hir_value = lower_expr(value)?;
            let wrapped_value = match hir_value {
                HirExpr::LoadVar(name) => HirExpr::Move(Box::new(HirExpr::LoadVar(name))),
                other => other,
            };
            Ok(HirExpr::AssignObject(
                properties.clone(),
                Box::new(wrapped_value),
            ))
        }

        // Handle other expression types with fallback
        _ => Ok(HirExpr::Literal(HirLiteral::Null)),
    }
}

fn value_to_hir_literal(val: &Value) -> HirLiteral {
    match val {
        Value::Number(n) => {
            let is_integer = n.fract().abs() < 1e-12;
            if is_integer {
                HirLiteral::Int(*n as i64)
            } else {
                HirLiteral::Float(*n)
            }
        }
        Value::Bool(b) => HirLiteral::Bool(*b),
        Value::Str(s) => HirLiteral::String(s.clone()),
        Value::Char(c) => HirLiteral::Char(*c),
        Value::BigInt(bi) => HirLiteral::BigInt((*bi).clone()),
        Value::Null => HirLiteral::Null,
        // Fixed-width integer types (unsigned)
        Value::U8(n) => HirLiteral::U8(*n),
        Value::U16(n) => HirLiteral::U16(*n),
        Value::U32(n) => HirLiteral::U32(*n),
        Value::U64(n) => HirLiteral::U64(*n),
        Value::U128(n) => HirLiteral::U128(*n),
        // Fixed-width integer types (signed)
        Value::I8(n) => HirLiteral::I8(*n),
        Value::I16(n) => HirLiteral::I16(*n),
        Value::I32(n) => HirLiteral::I32(*n),
        Value::I64(n) => HirLiteral::I64(*n),
        Value::I128(n) => HirLiteral::I128(*n),
        // Fixed-width float types
        Value::F32(n) => HirLiteral::F32(*n),
        Value::F64(n) => HirLiteral::F64(*n),
        _ => HirLiteral::Null,
    }
}

fn token_to_binop(tok: &TokenKind) -> Result<BinOp, String> {
    match tok {
        TokenKind::Plus => Ok(BinOp::Add),
        TokenKind::Minus => Ok(BinOp::Sub),
        TokenKind::Star => Ok(BinOp::Mul),
        TokenKind::Slash => Ok(BinOp::Div),
        TokenKind::Percent => Ok(BinOp::Mod),
        TokenKind::StarStar => Ok(BinOp::Pow),
        TokenKind::TildeSlash => Ok(BinOp::IntDiv),
        TokenKind::Less => Ok(BinOp::Lt),
        TokenKind::LessEqual => Ok(BinOp::Le),
        TokenKind::Greater => Ok(BinOp::Gt),
        TokenKind::GreaterEqual => Ok(BinOp::Ge),
        TokenKind::EqualEqual => Ok(BinOp::Eq),
        TokenKind::BangEqual => Ok(BinOp::Ne),
        TokenKind::StrictEqual => Ok(BinOp::StrictEq),
        TokenKind::StrictNotEqual => Ok(BinOp::StrictNe),
        TokenKind::Ampersand => Ok(BinOp::BitAnd),
        TokenKind::Pipe => Ok(BinOp::BitOr),
        TokenKind::Caret => Ok(BinOp::BitXor),
        TokenKind::ShiftLeft => Ok(BinOp::ShiftLeft),
        TokenKind::ShiftRight => Ok(BinOp::ShiftRight),
        TokenKind::NullCoalesce => Ok(BinOp::NullCoalesce),
        TokenKind::In => Ok(BinOp::In),
        TokenKind::Instanceof => Ok(BinOp::Instanceof),
        _ => Err(format!("Unknown binary operator: {:?}", tok)),
    }
}

fn token_to_unaryop(tok: &TokenKind) -> Result<UnaryOp, String> {
    match tok {
        TokenKind::Minus => Ok(UnaryOp::Neg),
        TokenKind::Bang => Ok(UnaryOp::Not),
        TokenKind::Tilde => Ok(UnaryOp::BitNot),
        TokenKind::Typeof => Ok(UnaryOp::Typeof),
        _ => Err(format!("Unknown unary operator: {:?}", tok)),
    }
}

pub(crate) fn type_from_annotation(ann: &str) -> HirType {
    let mut ann = ann.trim();
    if let Some(stripped) = ann.strip_suffix("readonly") {
        ann = stripped.trim();
    }
    if let Some(stripped) = ann.strip_prefix("readonly") {
        ann = stripped.trim();
    }
    let ann_lower = ann.to_ascii_lowercase();

    match ann_lower.as_str() {
        "int" | "number" => HirType::Int,
        "array" => HirType::Array(Box::new(HirType::Any), ArrayKind::Dynamic),
        "set" => HirType::Set(Box::new(HirType::Any)),
        "float" => HirType::Float,
        "f32" => HirType::F32,
        "f64" => HirType::F64,
        "u8" => HirType::U8,
        "u16" => HirType::U16,
        "u32" => HirType::U32,
        "u64" | "uint" => HirType::U64,
        "u128" => HirType::U128,
        "i8" => HirType::I8,
        "i16" => HirType::I16,
        "i32" => HirType::I32,
        "i64" => HirType::I64,
        "i128" => HirType::I128,
        "bool" | "boolean" | "Boolean" => HirType::Bool,
        "string" | "str" | "String" => HirType::String,
        "char" => HirType::Char,
        "null" | "void" => HirType::Null,
        // C pointer forms used by `extern` decls. Native lowering treats these
        // (and `HirType::String`) as pointer/cstr arguments at foreign calls.
        "void*" | "ptr" | "pointer" => HirType::Borrow(Box::new(HirType::U8), false),
        "any" => HirType::Any,
        _ if ann.starts_with("Shared<") && ann.ends_with('>') => {
            let inner = ann["Shared<".len()..ann.len() - 1].trim();
            HirType::Shared(Box::new(type_from_annotation(inner)))
        }
        _ if ann.starts_with("Weak<") && ann.ends_with('>') => {
            let inner = ann["Weak<".len()..ann.len() - 1].trim();
            HirType::Weak(Box::new(type_from_annotation(inner)))
        }
        _ if ann.contains('|') => {
            let mut depth_sq = 0;
            let mut depth_angle = 0;
            let mut depth_paren = 0;
            let mut depth_brace = 0;
            let mut parts = Vec::new();
            let mut last_idx = 0;
            for (i, ch) in ann.char_indices() {
                match ch {
                    '[' => depth_sq += 1,
                    ']' => depth_sq -= 1,
                    '<' => depth_angle += 1,
                    '>' => depth_angle -= 1,
                    '(' => depth_paren += 1,
                    ')' => depth_paren -= 1,
                    '{' => depth_brace += 1,
                    '}' => depth_brace -= 1,
                    '|' if depth_sq == 0
                        && depth_angle == 0
                        && depth_paren == 0
                        && depth_brace == 0 =>
                    {
                        parts.push(ann[last_idx..i].trim());
                        last_idx = i + 1;
                    }
                    _ => {}
                }
            }
            if last_idx < ann.len() {
                parts.push(ann[last_idx..].trim());
            }
            if parts.len() > 1 {
                if let Some(primary) = parts.iter().find(|p| {
                    let p_lower = p.to_ascii_lowercase();
                    p_lower != "null" && p_lower != "void" && p_lower != "undefined"
                }) {
                    type_from_annotation(primary)
                } else {
                    HirType::Unknown
                }
            } else {
                HirType::Class(ann.to_string())
            }
        }
        _ if ann.starts_with('(') && ann.ends_with(')') => {
            // Tuple type: `(u8, i32, f64, string)` / `()`.
            let inner = &ann[1..ann.len() - 1].trim();
            if inner.is_empty() {
                HirType::Tuple(Vec::new())
            } else {
                let mut depth_sq = 0i32;
                let mut depth_angle = 0i32;
                let mut depth_paren = 0i32;
                let mut depth_brace = 0i32;
                let mut parts = Vec::new();
                let mut last_idx = 0usize;
                for (i, ch) in inner.char_indices() {
                    match ch {
                        '[' => depth_sq += 1,
                        ']' => depth_sq -= 1,
                        '<' => depth_angle += 1,
                        '>' => depth_angle -= 1,
                        '(' => depth_paren += 1,
                        ')' => depth_paren -= 1,
                        '{' => depth_brace += 1,
                        '}' => depth_brace -= 1,
                        ',' if depth_sq == 0
                            && depth_angle == 0
                            && depth_paren == 0
                            && depth_brace == 0 =>
                        {
                            parts.push(inner[last_idx..i].trim());
                            last_idx = i + 1;
                        }
                        _ => {}
                    }
                }
                if last_idx < inner.len() {
                    parts.push(inner[last_idx..].trim());
                }
                // Single `(T)` is a parenthesized type, not a 1-tuple.
                if parts.len() == 1 {
                    type_from_annotation(parts[0])
                } else {
                    HirType::Tuple(parts.into_iter().map(type_from_annotation).collect())
                }
            }
        }
        _ if ann.starts_with('[') && ann.ends_with(']') => {
            // Parse [T], [T;N], [T;raw], [T;N;raw] and nested array/matrix forms
            let inner = &ann[1..ann.len() - 1];
            let mut depth_inner: i32 = 0;
            let mut angle_depth: i32 = 0;
            let mut paren_depth: i32 = 0;
            let mut semi_idx: Option<usize> = None;
            for (i, ch) in inner.char_indices() {
                if ch == '[' {
                    depth_inner += 1;
                } else if ch == ']' {
                    depth_inner -= 1;
                } else if ch == '<' {
                    angle_depth += 1;
                } else if ch == '>' {
                    angle_depth -= 1;
                } else if ch == '(' {
                    paren_depth += 1;
                } else if ch == ')' {
                    paren_depth -= 1;
                } else if ch == ';' && depth_inner == 0 && angle_depth == 0 && paren_depth == 0 {
                    semi_idx = Some(i);
                    break;
                }
            }
            if let Some(semicolon_pos) = semi_idx {
                let elem_type_str = &inner[..semicolon_pos];
                let rest = &inner[semicolon_pos + 1..];
                let elem_type = type_from_annotation(elem_type_str);
                if rest == "raw" {
                    HirType::Array(Box::new(elem_type), ArrayKind::Raw)
                } else if let Ok(size) = rest.parse::<usize>() {
                    HirType::Array(Box::new(elem_type), ArrayKind::Fixed(size))
                } else if let Some(second_semicolon) = rest.find(';') {
                    let size_str = &rest[..second_semicolon];
                    let after = &rest[second_semicolon + 1..];
                    if after == "raw" {
                        if let Ok(size) = size_str.parse::<usize>() {
                            HirType::Array(Box::new(elem_type), ArrayKind::FixedRaw(size))
                        } else {
                            HirType::Array(Box::new(elem_type), ArrayKind::Raw)
                        }
                    } else {
                        HirType::Array(Box::new(elem_type), ArrayKind::Dynamic)
                    }
                } else {
                    HirType::Array(Box::new(elem_type), ArrayKind::Dynamic)
                }
            } else {
                // [T] - dynamic array
                let elem_type = type_from_annotation(inner);
                HirType::Array(Box::new(elem_type), ArrayKind::Dynamic)
            }
        }
        _ if (ann_lower.starts_with("dict<") || ann_lower.starts_with("map<"))
            && ann.ends_with('>') =>
        {
            // Simple parsing for Dict<K, V>
            HirType::Object
        }
        _ if ann_lower.starts_with("ptr<") && ann.ends_with('>') => {
            let inner = &ann[4..ann.len() - 1];
            HirType::Borrow(Box::new(type_from_annotation(inner)), false)
        }
        _ if ann_lower.starts_with("set<") && ann.ends_with('>') => {
            let inner = &ann[4..ann.len() - 1];
            HirType::Set(Box::new(type_from_annotation(inner)))
        }
        _ if ann_lower.starts_with("promise<") && ann.ends_with('>') => {
            let inner = &ann[8..ann.len() - 1];
            HirType::Promise(Box::new(type_from_annotation(inner)))
        }
        _ if ann_lower.starts_with("array<") && ann.ends_with('>') => HirType::Unknown,
        _ if ann.contains('.') => {
            let parts: Vec<&str> = ann.split('.').collect();
            let mut cur_target: Option<String> = None;
            for (i, &part) in parts.iter().enumerate() {
                if i == 0 {
                    cur_target = Some(part.to_string());
                } else if let Some(parent) = cur_target {
                    let next = KNOWN_TYPE_ALIASES.with(|cell| {
                        let map = cell.borrow();
                        let entry = map
                            .get(&parent)
                            .or_else(|| map.get(clean_type_name(&parent)));
                        if let Some((fields, _)) = entry {
                            for (fname, _, ftype) in fields {
                                if fname == part {
                                    return Some(ftype.clone());
                                }
                            }
                        }
                        None
                    });
                    cur_target = next;
                } else {
                    break;
                }
            }
            if let Some(target) = cur_target {
                return type_from_annotation(&target);
            }
            HirType::Class(ann.to_string())
        }
        _ => {
            // Check if this is a scalar type alias (e.g. type Port = u8;)
            let scalar_target = KNOWN_TYPE_ALIASES.with(|cell| {
                let map = cell.borrow();
                let entry = map.get(ann).or_else(|| map.get(clean_type_name(ann)));
                if let Some((fields, _)) = entry {
                    if fields.len() == 1 && fields[0].0 == "__alias_target__" {
                        return Some(fields[0].2.clone());
                    }
                }
                None
            });
            if let Some(target) = scalar_target {
                return type_from_annotation(&target);
            }
            // Preserve named user types (struct/class/interface) as class-like references.
            // Keeping this as Unknown loses type intent and degrades backend lowering.
            HirType::Class(ann.to_string())
        }
    }
}

fn lower_pattern(pat: &Pattern) -> Result<HirPattern, String> {
    match pat {
        Pattern::Literal(val) => Ok(HirPattern::Literal(value_to_hir_literal(val))),
        Pattern::Variable(name) => Ok(HirPattern::Variable(name.clone())),
        Pattern::Wildcard => Ok(HirPattern::Wildcard),
        Pattern::Or(left, right) => {
            let hir_left = lower_pattern(left)?;
            let hir_right = lower_pattern(right)?;
            Ok(HirPattern::Or(Box::new(hir_left), Box::new(hir_right)))
        }
        Pattern::EnumVariant(name, subpats) => {
            let hir_subpats: Result<Vec<HirPattern>, String> =
                subpats.iter().map(lower_pattern).collect();
            Ok(HirPattern::EnumVariant(name.clone(), hir_subpats?))
        }
    }
}

/// Lower a `match` that is a statement and has an arm that leaves the function
/// or a loop around it. Each arm becomes a branch of an `if`, so that every
/// analysis sees where it goes:
///
/// ```text
/// if match value { Some(_) => true, _ => false } {
///     let v = match value { Some(v) => v, _ => null };
///     ...
/// } else ...
/// ```
fn lower_leaving_match(
    value: &Expr,
    arms: &[(Pattern, Expr)],
    span: &super::ast::Span,
    include_tests: bool,
) -> Result<HirStmt, String> {
    let mut stmts = Vec::new();
    let value = match lower_expr(value)? {
        HirExpr::LoadVar(name) => HirExpr::LoadVar(name),
        value => {
            // No name of a program has a dot.
            let name = format!("match.{}.{}", span.line, span.col);
            stmts.push(HirStmt::Let {
                name: name.clone(),
                ty: None,
                init: Some(value),
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            });
            HirExpr::LoadVar(name)
        }
    };
    let choose = |pattern, yes, no| {
        let arms = vec![(pattern, yes), (HirPattern::Wildcard, no)];
        HirExpr::Match(Box::new(value.clone()), arms)
    };

    // The branches, and the condition of each but the last one.
    let mut branches = Vec::new();
    for (pattern, arm) in arms {
        let pattern = lower_pattern(pattern)?;
        let mut names = Vec::new();
        pattern_names(&pattern, &mut names);
        let mut body: Vec<_> = names
            .iter()
            .map(|name| {
                let load = HirExpr::LoadVar(name.clone());
                let only = keep_names(&pattern, Some(name));
                let init = if matches!(only, HirPattern::Variable(_)) {
                    HirExpr::Match(Box::new(value.clone()), vec![(only, load)])
                } else {
                    let nothing = HirExpr::Literal(HirLiteral::Null);
                    let other = HirPattern::Variable(UNREACHED.into());
                    HirExpr::Match(
                        Box::new(value.clone()),
                        vec![(only, load), (other, nothing)],
                    )
                };
                HirStmt::Let {
                    name: name.clone(),
                    ty: None,
                    init: Some(init),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                }
            })
            .collect();
        match arm.arm_block() {
            Some(block) => {
                let block = Stmt {
                    kind: StmtKind::Block(block.as_ref().clone()),
                    span: arm.span.clone(),
                };
                match lower_stmt(&block, include_tests)? {
                    LoweredStmt::Stmt(HirStmt::Block(stmts)) => body.extend(stmts),
                    _ => return Err("a block did not lower to a block".into()),
                }
            }
            None => body.push(HirStmt::Expr(lower_expr(arm)?)),
        }
        let condition = match keep_names(&pattern, None) {
            HirPattern::Wildcard => None,
            pattern => Some(choose(
                pattern,
                HirExpr::Literal(HirLiteral::Bool(true)),
                HirExpr::Literal(HirLiteral::Bool(false)),
            )),
        };
        let is_last = condition.is_none();
        branches.push((condition, HirStmt::Block(body)));
        if is_last {
            break;
        }
    }
    let mut rest = None;
    for (condition, body) in branches.into_iter().rev() {
        rest = Some(match condition {
            None => body,
            Some(cond) => HirStmt::If {
                cond,
                then_branch: Box::new(body),
                else_branch: rest.map(Box::new),
            },
        });
    }
    stmts.extend(rest);
    Ok(HirStmt::Block(stmts))
}

/// The pattern of an arm that is never taken. No name of a program has a dot.
pub(crate) const UNREACHED: &str = "match.unreached";

/// `pattern` with `_` in place of every name but `kept`.
fn keep_names(pattern: &HirPattern, kept: Option<&String>) -> HirPattern {
    match pattern {
        HirPattern::Variable(name) if Some(name) != kept => HirPattern::Wildcard,
        HirPattern::Or(a, b) => {
            HirPattern::Or(Box::new(keep_names(a, kept)), Box::new(keep_names(b, kept)))
        }
        HirPattern::EnumVariant(name, parts) => HirPattern::EnumVariant(
            name.clone(),
            parts.iter().map(|part| keep_names(part, kept)).collect(),
        ),
        pattern => pattern.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::lexer::Lexer;
    use crate::parsing::parser::Parser;

    fn parse_to_hir(src: &str) -> Result<HirModule, String> {
        let mut lexer = Lexer::new(src);
        let tokens = lexer.tokenize().map_err(|e| e.to_string())?;
        let mut parser = Parser::new(tokens, None);
        let ast = parser.parse_program().map_err(|e| e.to_string())?;
        ast_to_hir(&ast, true)
    }

    #[test]
    fn test_simple_let() {
        let hir = parse_to_hir("let x = 42;").unwrap();
        assert_eq!(hir.statements.len(), 1);
        match &hir.statements[0] {
            HirStmt::Let { name, init, .. } => {
                assert_eq!(name, "x");
                assert!(init.is_some());
            }
            _ => panic!("Expected Let statement"),
        }
    }

    #[test]
    fn unsuffixed_integer_literals_preserve_precision_past_f64_range() {
        let hir = parse_to_hir(
            "let exact = 9007199254740992; let next = 9007199254740993; \
             let huge = 1234567890123456789012345678901234567890; \
             let negative = -9223372036854775807; \
             let minimum = -9223372036854775808;",
        )
        .expect("integer literals should lower");

        let HirStmt::Let {
            init: Some(HirExpr::Literal(HirLiteral::Int(exact))),
            ..
        } = &hir.statements[0]
        else {
            panic!("2^53 should remain an exact neutral integer");
        };
        assert_eq!(*exact, 9_007_199_254_740_992);

        let HirStmt::Let {
            init: Some(HirExpr::Literal(HirLiteral::BigInt(next))),
            ..
        } = &hir.statements[1]
        else {
            panic!("the first inexact f64 integer should remain a BigInt");
        };
        assert_eq!(next.to_string(), "9007199254740993");

        let HirStmt::Let {
            init: Some(HirExpr::Literal(HirLiteral::BigInt(huge))),
            ..
        } = &hir.statements[2]
        else {
            panic!("large unsuffixed integer should not fall back to f64");
        };
        assert_eq!(huge.to_string(), "1234567890123456789012345678901234567890");

        let HirStmt::Let {
            init: Some(HirExpr::UnaryOp(UnaryOp::Neg, inner)),
            ..
        } = &hir.statements[3]
        else {
            panic!("negative large integer should retain unary negation");
        };
        let HirExpr::Literal(HirLiteral::BigInt(magnitude)) = inner.as_ref() else {
            panic!("negative large integer magnitude should remain exact");
        };
        assert_eq!(magnitude.to_string(), "9223372036854775807");

        let HirStmt::Let {
            init: Some(HirExpr::UnaryOp(UnaryOp::Neg, inner)),
            ..
        } = &hir.statements[4]
        else {
            panic!("i64::MIN should retain unary negation");
        };
        let HirExpr::Literal(HirLiteral::BigInt(magnitude)) = inner.as_ref() else {
            panic!("i64::MIN magnitude should remain exact");
        };
        assert_eq!(magnitude.to_string(), "9223372036854775808");
    }

    #[test]
    fn test_function_def() {
        let hir = parse_to_hir("fn add(a, b) { return a + b; }").unwrap();
        assert_eq!(hir.functions.len(), 1);
        assert_eq!(hir.functions[0].name, "add");
        assert_eq!(hir.functions[0].params.len(), 2);
    }

    #[test]
    fn test_if_statement() {
        let hir = parse_to_hir("if (x > 0) { print(x); }").unwrap();
        assert_eq!(hir.statements.len(), 1);
        match &hir.statements[0] {
            HirStmt::If { cond, .. } => match cond {
                HirExpr::BinaryOp(_, BinOp::Gt, _) => {}
                _ => panic!("Expected > comparison"),
            },
            _ => panic!("Expected If statement"),
        }
    }

    #[test]
    fn test_while_loop() {
        let hir = parse_to_hir("while (i < 10) { i = i + 1; }").unwrap();
        assert_eq!(hir.statements.len(), 1);
        match &hir.statements[0] {
            HirStmt::While { .. } => {}
            _ => panic!("Expected While statement"),
        }
    }

    #[test]
    fn test_type_annotation_no_legacy_aliases() {
        assert_eq!(type_from_annotation("u8"), HirType::U8);
        assert_eq!(type_from_annotation("i32"), HirType::I32);
        assert_eq!(type_from_annotation("f32"), HirType::F32);
        assert_eq!(
            type_from_annotation("[u8]"),
            HirType::Array(Box::new(HirType::U8), ArrayKind::Dynamic)
        );
        assert_eq!(type_from_annotation("int"), HirType::Int);
        assert_eq!(type_from_annotation("float"), HirType::Float);
        assert_eq!(type_from_annotation("array<u8>"), HirType::Unknown);
    }
}
