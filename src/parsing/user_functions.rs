//! Functions of a program that share their name with a built-in one.
//!
//! The backends recognize built-in functions by name, in many places. A program
//! can define a function called `min` or `len` itself, and then that one is
//! meant everywhere. So it gets a name of its own before any backend sees it.

use crate::parsing::hir::{HirClass, HirExpr, HirModule, HirPattern, HirStmt, HirType};
use std::collections::HashSet;
use std::sync::Arc;

/// Names that a backend gives a meaning when they are called, sorted.
#[rustfmt::skip]
const BUILT_IN: &[&str] = &[
    "Array",
    "BigInt",
    "Boolean",
    "Channel",
    "Collections",
    "Compression",
    "Crypto",
    "Date",
    "Dict",
    "Encoding",
    "Env",
    "Err",
    "Error",
    "FS",
    "File",
    "HTTP",
    "IO",
    "Input",
    "JSON",
    "List",
    "Map",
    "Math",
    "Mutex",
    "None",
    "Number",
    "Object",
    "Ok",
    "Parallel",
    "Path",
    "Process",
    "Promise",
    "Random",
    "Regex",
    "STD",
    "Set",
    "Simd",
    "Some",
    "Std",
    "String",
    "System",
    "Thread",
    "ThreadPool",
    "Time",
    "abs",
    "acos",
    "add",
    "alloc",
    "append",
    "arg",
    "argGet",
    "argHas",
    "argc",
    "args",
    "argsCount",
    "argsIndexOf",
    "argsJoin",
    "argsSlice",
    "argv",
    "array",
    "array_from",
    "array_get",
    "array_to_dynamic",
    "array_to_fixed",
    "array_to_fixed_raw",
    "array_to_raw",
    "asin",
    "assert",
    "assert_eq",
    "assert_ne",
    "atan",
    "atan2",
    "atomic_fetch_add",
    "background",
    "bigint",
    "bold",
    "bool",
    "borrow_immut",
    "borrow_mut",
    "borrow_release",
    "call_indirect",
    "capacity",
    "ceil",
    "char",
    "clear",
    "clock",
    "cmath",
    "collections",
    "color",
    "compression",
    "concat",
    "containsKey",
    "cos",
    "count",
    "cpu_count",
    "crypto",
    "cryptoHash",
    "cryptoMd5",
    "cryptoSha256",
    "dict",
    "dict_set",
    "distinct",
    "div",
    "encoding",
    "end",
    "env",
    "envAll",
    "envClear",
    "envCommandLine",
    "envCount",
    "envFileGet",
    "envFilter",
    "envFromFile",
    "envGet",
    "envGetMany",
    "envHas",
    "envKeys",
    "envPlatformInfo",
    "envRemove",
    "envRuntimeAll",
    "envRuntimeGet",
    "envRuntimeHas",
    "envRuntimeLoad",
    "envSet",
    "envSetCurrentDir",
    "envSetIfAbsent",
    "envSystemInfo",
    "envUnset",
    "envUserDir",
    "envUserInfo",
    "eq",
    "error",
    "execName",
    "exp",
    "extend",
    "f32",
    "f64",
    "fabs",
    "file",
    "fileOpen",
    "fileRelease",
    "first",
    "float",
    "floor",
    "flush",
    "fmod",
    "format",
    "free",
    "fs",
    "ge",
    "get_field",
    "get_index",
    "gt",
    "hasKey",
    "http",
    "i128",
    "i16",
    "i32",
    "i64",
    "i8",
    "input",
    "insert",
    "instanceof",
    "int",
    "int_div",
    "io",
    "io_pack_number",
    "io_stderr_write",
    "io_stdin_readchar",
    "io_stdin_readline",
    "io_stdout_write",
    "io_unpack_number",
    "is_alive",
    "is_null",
    "italic",
    "json_parse",
    "json_stringify",
    "last",
    "le",
    "len",
    "length",
    "list",
    "log",
    "log10",
    "log2",
    "lt",
    "makeDict",
    "makeSet",
    "make_array",
    "make_array_spread",
    "make_cell",
    "make_dict",
    "make_object",
    "make_set",
    "make_set_from",
    "make_tuple",
    "map",
    "max",
    "metadata_size",
    "min",
    "mul",
    "ne",
    "nonnull",
    "null_coalesce",
    "number",
    "optional_get",
    "parallel",
    "parseArgs",
    "path",
    "pathBasename",
    "pathDirname",
    "pathJoin",
    "pathResolve",
    "path_sep",
    "pop",
    "pow",
    "pow_operator",
    "pretty",
    "print",
    "println",
    "process",
    "promise_catch",
    "promise_fulfill",
    "promise_reject_internal",
    "promise_then",
    "push",
    "random",
    "range",
    "remove",
    "reverse",
    "round",
    "sep",
    "setTimeout",
    "set_field",
    "set_index",
    "shift",
    "sign",
    "simd",
    "sin",
    "sizeOf",
    "sizeof",
    "sleep",
    "slice",
    "sort",
    "spawn",
    "spread",
    "spread_object",
    "sqrt",
    "std",
    "str",
    "str_concat",
    "strict_eq",
    "strict_ne",
    "strikethrough",
    "string",
    "strlen",
    "strong_count",
    "sub",
    "substr",
    "sum",
    "tan",
    "thread",
    "time",
    "toSet",
    "toTuple",
    "trunc",
    "type",
    "typeOf",
    "typeof",
    "u128",
    "u16",
    "u32",
    "u64",
    "u8",
    "underline",
    "unshift",
    "unwrap_f64",
    "unwrap_i64",
    "upgrade",
    "value_drop",
    "weak_count",
];

fn new_name(name: &str) -> String {
    format!("{name}__user")
}

fn is_built_in(name: &str) -> bool {
    BUILT_IN.binary_search(&name).is_ok()
}

/// Whether a parameter can be a function.
fn can_be_called(ty: Option<&HirType>) -> bool {
    matches!(
        ty,
        None | Some(HirType::Any | HirType::Unknown | HirType::Function(..))
    )
}

/// Give the functions of `module` that hide a built-in one their own names.
pub(super) fn rename(module: &mut HirModule) {
    let functions = module
        .functions
        .iter()
        // Others know these by their names.
        .filter(|f| !f.is_exported && !f.is_test && f.decorators.is_empty())
        .filter(|f| is_built_in(&f.name))
        .map(|f| f.name.clone())
        .collect();
    let mut pass = Rename {
        functions,
        variables: Vec::new(),
    };
    // Variables of the module are visible in all of it.
    for stmt in &mut module.statements {
        if let HirStmt::Let { name, init, .. } = stmt {
            pass.bind(name, matches!(init, Some(HirExpr::Lambda(..))));
        }
    }
    pass.block(&mut module.statements);
    for function in &mut module.functions {
        pass.function(&mut function.params, &mut function.body);
        if pass.functions.contains(&function.name) {
            function.name = new_name(&function.name);
        }
    }
    for class in &mut module.classes {
        pass.class(class);
    }
}

struct Rename {
    functions: HashSet<String>,
    /// Variables in scope, and whether they have a new name. They hide
    /// functions, and earlier variables, of the same name.
    variables: Vec<(String, bool)>,
}

type Parameter = (String, Option<HirType>, Option<HirExpr>);

impl Rename {
    fn class(&mut self, class: &mut HirClass) {
        for (_, default) in &mut class.fields {
            if let Some(default) = default {
                self.expr(default);
            }
        }
        for method in class.methods.iter_mut().chain(&mut class.static_methods) {
            self.body(&mut method.params, &mut method.body);
        }
    }

    fn name(&self, name: &mut String) {
        let variable = self.variables.iter().rev().find(|(v, _)| v == name);
        let is_renamed = match variable {
            Some((_, is_renamed)) => *is_renamed,
            None => self.functions.contains(name),
        };
        if is_renamed {
            *name = new_name(name);
        }
    }

    /// Declare a variable, which gets a new name if it holds a function.
    fn bind(&mut self, name: &mut String, may_be_function: bool) {
        let is_renamed = may_be_function && is_built_in(name);
        self.variables.push((name.clone(), is_renamed));
        if is_renamed {
            *name = new_name(name);
        }
    }

    fn bind_value(&mut self, name: &str) {
        self.variables.push((name.to_string(), false));
    }

    fn function(&mut self, params: &mut [Parameter], body: &mut Arc<Vec<HirStmt>>) {
        let mark = self.variables.len();
        for (name, ty, default) in params {
            if let Some(default) = default {
                self.expr(default);
            }
            match name.strip_prefix("...") {
                Some(rest) => self.variables.push((rest.to_string(), false)),
                None => self.bind(name, can_be_called(ty.as_ref())),
            }
        }
        self.block(Arc::make_mut(body).as_mut_slice());
        self.variables.truncate(mark);
    }

    /// A method or lambda.
    fn body(&mut self, params: &mut [(String, Option<HirType>)], body: &mut Arc<Vec<HirStmt>>) {
        let mark = self.variables.len();
        for (name, ty) in params {
            self.bind(name, can_be_called(ty.as_ref()));
        }
        self.block(Arc::make_mut(body).as_mut_slice());
        self.variables.truncate(mark);
    }

    fn block(&mut self, stmts: &mut [HirStmt]) {
        let mark = self.variables.len();
        for stmt in stmts {
            self.stmt(stmt);
        }
        self.variables.truncate(mark);
    }

    /// A statement that is a scope of its own.
    fn scoped(&mut self, stmt: &mut HirStmt) {
        self.block(std::slice::from_mut(stmt));
    }

    fn stmt(&mut self, stmt: &mut HirStmt) {
        match stmt {
            HirStmt::Let { name, init, .. } => {
                if let Some(init) = init {
                    self.expr(init);
                }
                self.bind(name, matches!(init, Some(HirExpr::Lambda(..))));
            }
            HirStmt::LetTuple { names, init, .. } => {
                if let Some(init) = init {
                    self.expr(init);
                }
                names.iter().for_each(|name| self.bind_value(name));
            }
            HirStmt::Assign { target, value, .. } => {
                self.expr(target);
                self.expr(value);
            }
            HirStmt::Expr(e) | HirStmt::Return(Some(e)) | HirStmt::Jump(e) | HirStmt::Throw(e) => {
                self.expr(e);
            }
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.expr(cond);
                self.scoped(then_branch);
                if let Some(else_branch) = else_branch {
                    self.scoped(else_branch);
                }
            }
            HirStmt::While { cond, body } => {
                self.expr(cond);
                self.scoped(body);
            }
            HirStmt::ForIn { var, iter, body } => {
                self.expr(iter);
                let mark = self.variables.len();
                self.bind_value(var);
                self.scoped(body);
                self.variables.truncate(mark);
            }
            HirStmt::Block(stmts) => self.block(stmts),
            HirStmt::FunctionDef {
                name,
                params,
                body,
                decorators,
                ..
            } => {
                let is_plain = decorators.is_empty();
                self.exprs(decorators);
                self.bind(name, is_plain);
                self.function(params, body);
            }
            HirStmt::ClassDef(class) => self.class(class),
            HirStmt::TryCatch {
                try_block,
                error_name,
                catch_block,
            } => {
                self.scoped(try_block);
                let mark = self.variables.len();
                self.bind_value(error_name);
                self.scoped(catch_block);
                self.variables.truncate(mark);
            }
            HirStmt::Extend { methods, .. } => {
                for method in methods {
                    self.function(&mut method.params, &mut method.body);
                }
            }
            HirStmt::Region { body, .. } | HirStmt::Defer(body) | HirStmt::Unsafe(body) => {
                self.scoped(body);
            }
            HirStmt::Return(None)
            | HirStmt::Break
            | HirStmt::Continue
            | HirStmt::Import { .. }
            | HirStmt::ImportDefault { .. }
            | HirStmt::ImportNames { .. } => {}
        }
    }

    fn exprs(&mut self, exprs: &mut [HirExpr]) {
        for expr in exprs {
            self.expr(expr);
        }
    }

    fn expr(&mut self, expr: &mut HirExpr) {
        match expr {
            HirExpr::Literal(_) | HirExpr::This | HirExpr::Super => {}
            HirExpr::LoadVar(name) => self.name(name),
            HirExpr::StoreVar(name, value) => {
                self.expr(value);
                self.name(name);
            }
            HirExpr::BinaryOp(a, _, b)
            | HirExpr::Index(a, b)
            | HirExpr::Range(a, b, _)
            | HirExpr::SetMember(a, _, b) => {
                self.expr(a);
                self.expr(b);
            }
            HirExpr::Call(callee, args, _) => {
                self.expr(callee);
                self.exprs(args);
            }
            HirExpr::MethodCall(target, _, args) => {
                self.expr(target);
                self.exprs(args);
            }
            HirExpr::ArrayLiteral(items)
            | HirExpr::SetLiteral(items)
            | HirExpr::TupleLiteral(items)
            | HirExpr::NewInstance(_, items) => self.exprs(items),
            HirExpr::DictLiteral(entries) => {
                for (key, value) in entries {
                    self.expr(key);
                    self.expr(value);
                }
            }
            HirExpr::ObjectLiteral(fields) | HirExpr::StructLiteral(_, fields) => {
                for (_, value) in fields {
                    self.expr(value);
                }
            }
            HirExpr::Conditional(a, b, c) => {
                self.expr(a);
                self.expr(b);
                self.expr(c);
            }
            HirExpr::Lambda(params, body, _) => self.body(params, body),
            HirExpr::Match(target, arms) => {
                self.expr(target);
                for (pattern, arm) in arms {
                    let mark = self.variables.len();
                    self.pattern(pattern);
                    self.expr(arm);
                    self.variables.truncate(mark);
                }
            }
            HirExpr::AssignTuple(names, e) => {
                self.expr(e);
                names.iter_mut().for_each(|name| self.name(name));
            }
            HirExpr::AssignObject(fields, e) => {
                self.expr(e);
                for (field, variable) in fields {
                    let mut name = variable.as_ref().unwrap_or(field).clone();
                    self.name(&mut name);
                    if variable.is_some() || name != *field {
                        *variable = Some(name);
                    }
                }
            }
            HirExpr::UnaryOp(_, e)
            | HirExpr::MemberAccess(e, _)
            | HirExpr::Await(e)
            | HirExpr::Spawn(e)
            | HirExpr::Spread(e)
            | HirExpr::OptionalGet(e, _)
            | HirExpr::NonNull(e)
            | HirExpr::Update(e, ..)
            | HirExpr::Format(e, _)
            | HirExpr::Borrow(e, _)
            | HirExpr::BorrowImmut(e)
            | HirExpr::BorrowMut(e)
            | HirExpr::Deref(e)
            | HirExpr::Share(e)
            | HirExpr::Downgrade(e)
            | HirExpr::Alloc(_, e)
            | HirExpr::Free(e)
            | HirExpr::Move(e)
            | HirExpr::Cast(e, _) => self.expr(e),
        }
    }

    fn pattern(&mut self, pattern: &HirPattern) {
        match pattern {
            HirPattern::Variable(name) => self.bind_value(name),
            HirPattern::EnumVariant(_, parts) => parts.iter().for_each(|part| self.pattern(part)),
            HirPattern::Or(a, b) => {
                self.pattern(a);
                self.pattern(b);
            }
            HirPattern::Literal(_) | HirPattern::Wildcard => {}
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn built_in_names_are_sorted() {
        assert!(super::BUILT_IN.is_sorted());
    }
}
