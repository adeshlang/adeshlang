//! Specialize calls whose arguments and supported bodies are compile-time values.
//! Unsupported statements, effects, recursion, or exhausted budgets decline folding.
use super::compiler::expr_to_value_env;
use crate::parsing::ast::{Expr, ExprKind, Function, Span, Stmt, StmtKind, TokenKind, Value};
use crate::utils::collections::FastMap;
use std::cell::{Cell, RefCell};

thread_local! {
    static FUNCTIONS: RefCell<FastMap<String, Function>> = RefCell::new(FastMap::default());
    static PARENTS: RefCell<FastMap<String, String>> = RefCell::new(FastMap::default());
    static DEPTH: Cell<u32> = const { Cell::new(0) };
}

pub(super) fn register(stmts: &[Stmt]) {
    FUNCTIONS.with(|cell| {
        let mut functions = cell.borrow_mut();
        functions.clear();
        PARENTS.with(|parents| parents.borrow_mut().clear());
        for stmt in stmts {
            match &stmt.kind {
                StmtKind::Function(f, _) => {
                    functions.insert(f.name.clone(), f.clone());
                }
                StmtKind::Class(class, _) => {
                    if let Some(parent) = &class.extends {
                        PARENTS.with(|parents| {
                            parents
                                .borrow_mut()
                                .insert(class.name.clone(), parent.clone());
                        });
                    }
                    for f in class.methods.iter().chain(&class.static_methods) {
                        functions.insert(format!("{}.{}", class.name, f.name), f.clone());
                    }
                }
                StmtKind::Extend(_, target, _, methods, _) => {
                    for f in methods {
                        functions.insert(format!("{}.{}", target, f.name), f.clone());
                    }
                }
                _ => {}
            }
        }
    });
}

pub(super) fn instance(class: &str) -> Value {
    let mut fields = crate::utils::collections::ObjectMap::default();
    fields.insert("__class".into(), Value::Str(class.into()));
    Value::Object(std::sync::Arc::new(fields))
}

pub(super) fn construct(class: &str, args: &[Expr], env: &FastMap<String, Value>) -> Option<Value> {
    let receiver = literal(instance(class));
    let constructor = Expr {
        kind: ExprKind::Get(Box::new(receiver), "__ctor__".into()),
        span: Span::default(),
    };
    let has_constructor = FUNCTIONS.with(|f| f.borrow().contains_key(&format!("{class}.__ctor__")));
    if has_constructor {
        let (value, prints) = call(&constructor, args, env)?;
        if !prints.is_empty() {
            return None;
        }
        Some(value)
    } else {
        Some(instance(class))
    }
}

pub(super) fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Str(s) => !s.is_empty(),
        v => v.as_f64().map(|n| n != 0.0 && !n.is_nan()).unwrap_or(true),
    }
}

/// Whether the call cannot be lowered to a direct WASM call: rest parameters and
/// spread arguments have no runtime array representation in this backend.
pub(super) fn requires_folding(callee: &Expr, args: &[Expr]) -> bool {
    if args
        .iter()
        .any(|arg| matches!(arg.kind, ExprKind::Spread(_)))
    {
        return true;
    }
    let ExprKind::Variable(name) = &callee.kind else {
        return true;
    };
    FUNCTIONS.with(|functions| {
        functions
            .borrow()
            .get(name)
            .is_some_and(|f| f.params.iter().any(|(p, _, _)| p.starts_with("...")))
    })
}

pub(super) fn function_prints(name: &str) -> bool {
    fn stmt_prints(stmt: &Stmt) -> bool {
        match &stmt.kind {
            StmtKind::ExprStmt(expr) => expr_prints(expr),
            StmtKind::Block(body) => body.iter().any(stmt_prints),
            StmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                stmt_prints(then_branch)
                    || else_branch
                        .as_ref()
                        .is_some_and(|branch| stmt_prints(branch))
            }
            StmtKind::While { body, .. } | StmtKind::ForIn { body, .. } => stmt_prints(body),
            StmtKind::Return(Some(expr)) => expr_prints(expr),
            _ => false,
        }
    }
    fn expr_prints(expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Call(callee, args, _) => {
                matches!(&callee.kind, ExprKind::Variable(name) if name == "print" || name == "println")
                    || args.iter().any(expr_prints)
                    || expr_prints(callee)
            }
            ExprKind::Unary(_, inner) | ExprKind::Cast(inner, _) => expr_prints(inner),
            ExprKind::Binary(left, _, right) => expr_prints(left) || expr_prints(right),
            _ => false,
        }
    }
    FUNCTIONS.with(|functions| {
        functions
            .borrow()
            .get(name)
            .is_some_and(|function| function.body.iter().any(stmt_prints))
    })
}

pub(super) fn function_param_types(name: &str) -> Vec<(String, String)> {
    FUNCTIONS.with(|functions| {
        functions
            .borrow()
            .get(name)
            .map(|function| {
                function
                    .params
                    .iter()
                    .filter_map(|(param, _, ty)| {
                        ty.as_ref()
                            .map(|ty| (param.trim_start_matches("...").to_string(), ty.clone()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    })
}

pub(super) fn call(
    callee: &Expr,
    args: &[Expr],
    caller: &FastMap<String, Value>,
) -> Option<(Value, Vec<Stmt>)> {
    if DEPTH.with(|depth| depth.get()) >= 32 {
        return None;
    }
    let (key, receiver) = match &callee.kind {
        ExprKind::Variable(name) => (name.clone(), None),
        ExprKind::Get(target, method) => {
            if let ExprKind::Variable(class) = &target.kind {
                let key = format!("{class}.{method}");
                let is_static = FUNCTIONS.with(|functions| functions.borrow().contains_key(&key))
                    && !caller.contains_key(class);
                if is_static {
                    (key, None)
                } else {
                    let value = expr_to_value_env(target, caller)?;
                    let Value::Object(fields) = &value else {
                        return None;
                    };
                    let class = match fields.get("__class").or_else(|| fields.get("__struct")) {
                        Some(Value::Str(name)) => name.clone(),
                        _ => return None,
                    };
                    (format!("{class}.{method}"), Some(value))
                }
            } else {
                let value = expr_to_value_env(target, caller)?;
                let Value::Object(fields) = &value else {
                    return None;
                };
                let class = match fields.get("__class").or_else(|| fields.get("__struct")) {
                    Some(Value::Str(name)) => name.clone(),
                    _ => return None,
                };
                (format!("{class}.{method}"), Some(value))
            }
        }
        _ => return None,
    };
    let function = FUNCTIONS.with(|functions| functions.borrow().get(&key).cloned())?;
    let saved_types =
        super::compiler::replace_wasm_fn_types(super::compiler::wasm_function_param_types(&key));
    let folded = fold_registered_call(&key, function, receiver, args, caller);
    super::compiler::replace_wasm_fn_types(saved_types);
    folded
}

fn fold_registered_call(
    key: &str,
    function: Function,
    receiver: Option<Value>,
    args: &[Expr],
    caller: &FastMap<String, Value>,
) -> Option<(Value, Vec<Stmt>)> {
    let mut values = Vec::new();
    for arg in args {
        if let ExprKind::Spread(inner) = &arg.kind {
            let Value::Array(items) = expr_to_value_env(inner, caller)? else {
                return None;
            };
            values.extend(items);
        } else {
            values.push(expr_to_value_env(arg, caller)?);
        }
    }
    // Only parameters and locals are mutable here. Do not silently fold writes
    // to the caller's globals or execute host operations during compilation.
    let mut env = FastMap::default();
    if let Some(receiver) = receiver {
        env.insert("this".into(), receiver.clone());
        env.insert("self".into(), receiver);
    }
    let mut index = 0;
    for (name, default, _) in &function.params {
        if let Some(name) = name.strip_prefix("...") {
            env.insert(name.into(), Value::Array(values[index..].to_vec()));
            index = values.len();
        } else {
            let value = values
                .get(index)
                .cloned()
                .or_else(|| default.as_ref().and_then(|e| expr_to_value_env(e, &env)))
                .unwrap_or(Value::Null);
            env.insert(name.clone(), value);
            index = (index + 1).min(values.len());
        }
    }
    let return_this = function.is_constructor
        || key
            .rsplit_once('.')
            .is_some_and(|(class, name)| class == name);
    invoke(function, env, return_this)
}

/// Call one class method by its registered owner, without virtual redispatch.
fn call_exact(key: &str, receiver: Value, args: &[Expr]) -> Option<(Value, Vec<Stmt>)> {
    let function = FUNCTIONS.with(|functions| functions.borrow().get(key).cloned())?;
    let mut values = Vec::new();
    for arg in args {
        values.push(expr_to_value_env(arg, &FastMap::default())?);
    }
    let mut env = FastMap::default();
    env.insert("this".into(), receiver.clone());
    env.insert("self".into(), receiver);
    let mut index = 0;
    for (name, default, _) in &function.params {
        if name == "this" {
            continue;
        }
        let value = values
            .get(index)
            .cloned()
            .or_else(|| default.as_ref().and_then(|e| expr_to_value_env(e, &env)))
            .unwrap_or(Value::Null);
        env.insert(name.clone(), value);
        index = (index + 1).min(values.len());
    }
    invoke(function, env, false)
}

fn invoke(
    function: Function,
    mut env: FastMap<String, Value>,
    return_this: bool,
) -> Option<(Value, Vec<Stmt>)> {
    DEPTH.with(|depth| depth.set(depth.get() + 1));
    let mut prints = Vec::new();
    let result = run(&function.body, &mut env, &mut prints, &mut 10_000);
    DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    let value = result?.unwrap_or_else(|| {
        if return_this || function.is_constructor {
            env.get("self")
                .or_else(|| env.get("this"))
                .cloned()
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        }
    });
    Some((value, prints))
}

fn run(
    stmts: &[Stmt],
    env: &mut FastMap<String, Value>,
    prints: &mut Vec<Stmt>,
    budget: &mut usize,
) -> Option<Option<Value>> {
    for stmt in stmts {
        *budget = budget.checked_sub(1)?;
        match &stmt.kind {
            StmtKind::Import { path, alias } => {
                if super::compile_eval::is_collections_module_name(path)
                    || super::compile_eval::is_collections_module_name(alias)
                {
                    env.insert(alias.clone(), super::compile_eval::collections_module());
                }
            }
            StmtKind::Let(name, init, ..) => {
                if let Some(e) = init {
                    super::compile_eval::apply_call_effects(e, env);
                }
                let value = match init {
                    Some(e) => expr_to_value_env(e, env)?,
                    None => Value::Null,
                };
                env.insert(name.clone(), value);
            }
            StmtKind::Return(expr) => {
                return Some(Some(match expr {
                    Some(e) => expr_to_value_env(e, env)?,
                    None => Value::Null,
                }));
            }
            StmtKind::Block(body) => {
                if let Some(value) = run(body, env, prints, budget)? {
                    return Some(Some(value));
                }
            }
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let branch = if truthy(&expr_to_value_env(cond, env)?) {
                    Some(then_branch.as_ref())
                } else {
                    else_branch.as_deref()
                };
                if let Some(branch) = branch {
                    if let Some(value) = run(std::slice::from_ref(branch), env, prints, budget)? {
                        return Some(Some(value));
                    }
                }
            }
            StmtKind::While { cond, body } => {
                while truthy(&expr_to_value_env(cond, env)?) {
                    *budget = budget.checked_sub(1)?;
                    if let Some(value) = run(std::slice::from_ref(body), env, prints, budget)? {
                        return Some(Some(value));
                    }
                }
            }
            StmtKind::ForIn { name, iter, body } => {
                let Value::Array(items) = expr_to_value_env(iter, env)? else {
                    return None;
                };
                for item in items {
                    env.insert(name.clone(), item);
                    if let Some(value) = run(std::slice::from_ref(body), env, prints, budget)? {
                        return Some(Some(value));
                    }
                }
            }
            StmtKind::ExprStmt(e) => match &e.kind {
                ExprKind::Assign(name, rhs) if env.contains_key(name) => {
                    super::compile_eval::apply_call_effects(rhs, env);
                    let value = expr_to_value_env(rhs, env)?;
                    env.insert(name.clone(), value);
                }
                ExprKind::AssignOp(lhs, TokenKind::Equal, rhs) => {
                    super::compile_eval::apply_call_effects(rhs, env);
                    let value = expr_to_value_env(rhs, env)?;
                    match &lhs.kind {
                        ExprKind::Variable(name) if env.contains_key(name) => {
                            env.insert(name.clone(), value);
                        }
                        ExprKind::Get(target, field) => {
                            let ExprKind::Variable(name) = &target.kind else {
                                return None;
                            };
                            let Value::Object(fields) = env.get_mut(name)? else {
                                return None;
                            };
                            std::sync::Arc::make_mut(fields).insert(field.clone(), value);
                            if name == "self" || name == "this" {
                                let updated = env.get(name).cloned()?;
                                env.insert("self".into(), updated.clone());
                                env.insert("this".into(), updated);
                            }
                        }
                        ExprKind::Index(target, idx) => {
                            let ExprKind::Variable(name) = &target.kind else {
                                return None;
                            };
                            let idx_val = expr_to_value_env(idx, env)?;
                            match env.get_mut(name)? {
                                Value::Array(items) => {
                                    let i = idx_val.as_f64()? as usize;
                                    if i >= items.len() {
                                        return None;
                                    }
                                    items[i] = value;
                                }
                                Value::Object(fields) => {
                                    let key = match idx_val {
                                        Value::Str(s) => s,
                                        other => {
                                            crate::execution::runtime_core::format::fmt(&other)
                                        }
                                    };
                                    std::sync::Arc::make_mut(fields).insert(key, value);
                                }
                                _ => return None,
                            }
                        }
                        _ => return None,
                    }
                }
                ExprKind::Set(target, field, rhs) => {
                    let value = expr_to_value_env(rhs, env)?;
                    let ExprKind::Variable(name) = &target.kind else {
                        return None;
                    };
                    let Value::Object(fields) = env.get_mut(name)? else {
                        return None;
                    };
                    std::sync::Arc::make_mut(fields).insert(field.clone(), value);
                }
                ExprKind::Call(callee, args, _)
                    if super::compile_eval::eval_call(callee, args, env).is_some() =>
                {
                    super::compile_eval::apply_call_effects(e, env);
                }
                ExprKind::Call(callee, args, _) => {
                    let ExprKind::Variable(name) = &callee.kind else {
                        return None;
                    };
                    if name == "assert" || name == "assert_eq" || name == "assert_ne" {
                        let ok = if name == "assert" {
                            args.first()
                                .and_then(|a| expr_to_value_env(a, env))
                                .map(|v| truthy(&v))
                                .unwrap_or(false)
                        } else {
                            let left = args.first().and_then(|a| expr_to_value_env(a, env))?;
                            let right = args.get(1).and_then(|a| expr_to_value_env(a, env))?;
                            let eq = crate::execution::runtime_core::format::fmt(&left)
                                == crate::execution::runtime_core::format::fmt(&right)
                                || left.as_f64() == right.as_f64() && left.as_f64().is_some();
                            if name == "assert_ne" { !eq } else { eq }
                        };
                        if !ok {
                            return None;
                        }
                    } else if name != "print" && name != "println" {
                        // Nested user calls are allowed when they fold cleanly.
                        expr_to_value_env(e, env)?;
                    } else {
                        let mut literals = Vec::new();
                        for arg in args {
                            // Keep option maps as AST maps so the normal print
                            // emitter still applies separators, styles and endings.
                            let kind = if let ExprKind::Object(entries) = &arg.kind {
                                if entries.iter().any(|(k, _)| k == "file") {
                                    return None;
                                }
                                ExprKind::Object(
                                    entries
                                        .iter()
                                        .map(|(k, v)| {
                                            Some((k.clone(), literal(expr_to_value_env(v, env)?)))
                                        })
                                        .collect::<Option<Vec<_>>>()?,
                                )
                            } else {
                                ExprKind::Literal(expr_to_value_env(arg, env)?)
                            };
                            literals.push(Expr {
                                kind,
                                span: arg.span.clone(),
                            });
                        }
                        prints.push(Stmt {
                            kind: StmtKind::ExprStmt(Expr {
                                kind: ExprKind::Call(callee.clone(), literals, vec![]),
                                span: e.span.clone(),
                            }),
                            span: stmt.span.clone(),
                        });
                    }
                }
                _ => return None,
            },
            _ => return None,
        }
    }
    Some(None)
}

fn class_of(value: &Value) -> Option<String> {
    let Value::Object(fields) = value else {
        return None;
    };
    match fields.get("__class") {
        Some(Value::Str(name)) => Some(name.clone()),
        _ => None,
    }
}

/// Run derived-then-base destructors and destroy nested instance fields.
/// Returns print statements produced by those destructors.
pub(super) fn destroy_instance(value: &Value) -> Option<Vec<Stmt>> {
    let class = class_of(value)?;
    let mut prints = Vec::new();
    let mut current = Some(class);
    let mut guard = 0;
    while let Some(name) = current {
        let key = format!("{name}.drop");
        let has_drop = FUNCTIONS.with(|functions| functions.borrow().contains_key(&key));
        if has_drop {
            let (_, drop_prints) = call_exact(&key, value.clone(), &[])?;
            prints.extend(drop_prints);
        }
        current = PARENTS.with(|parents| parents.borrow().get(&name).cloned());
        guard += 1;
        if guard > 256 {
            break;
        }
    }
    if let Value::Object(fields) = value {
        let mut names: Vec<_> = fields
            .keys()
            .filter(|name| name.as_str() != "__class")
            .cloned()
            .collect();
        names.sort();
        for name in names.into_iter().rev() {
            if let Some(field) = fields.get(&name)
                && class_of(field).is_some()
            {
                prints.extend(destroy_instance(field)?);
            }
        }
    }
    Some(prints)
}

/// Destroy class instances still owned by `env`, in reverse declaration order.
pub(super) fn destroy_env_instances(order: &[String], env: &FastMap<String, Value>) -> Vec<Stmt> {
    let mut prints = Vec::new();
    for name in order.iter().rev() {
        if matches!(name.as_str(), "this" | "self" | "super") {
            continue;
        }
        if let Some(value) = env.get(name)
            && let Some(more) = destroy_instance(value)
        {
            prints.extend(more);
        }
    }
    prints
}

fn literal(value: Value) -> Expr {
    Expr {
        kind: ExprKind::Literal(value),
        span: Span::default(),
    }
}
