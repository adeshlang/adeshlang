//! Functions of a program that share their name with a built-in one.
//!
//! The backends recognize built-in functions by name, in many places. A program
//! can define a function called `min` or `len` itself, and then that one is
//! meant everywhere. So it gets a name of its own before any backend sees it.

use super::error_classes;
use crate::parsing::hir::{
    HirClass, HirExpr, HirFunction, HirModule, HirPattern, HirStmt, HirType,
};
use std::collections::HashSet;
use std::sync::Arc;

/// Names that a backend gives a meaning when they are called, sorted.
#[rustfmt::skip]
const BUILT_IN: &[&str] = &[
    "Array",
    "BigInt",
    "Boolean",
    "Date",
    "Dict",
    "Err",
    "Error",
    "List",
    "Map",
    "Number",
    "Object",
    "Ok",
    "Promise",
    "Set",
    "Some",
    "String",
    "acos",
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
    "asin",
    "assert",
    "assert_eq",
    "assert_ne",
    "atan",
    "atomic_fetch_add",
    "bigint",
    "bool",
    "capacity",
    "ceil",
    "clock",
    "concat",
    "containsKey",
    "cos",
    "dict",
    "env",
    "envAll",
    "envCommandLine",
    "envCount",
    "envFileGet",
    "envFilter",
    "envFromFile",
    "envGet",
    "envGetMany",
    "envHas",
    "envRuntimeAll",
    "envRuntimeGet",
    "envRuntimeHas",
    "envRuntimeLoad",
    "envSetIfAbsent",
    "envSystemInfo",
    "envUserInfo",
    "error",
    "execName",
    "exp",
    "f32",
    "f64",
    "fabs",
    "first",
    "float",
    "floor",
    "get_index",
    "hasKey",
    "i16",
    "i32",
    "i64",
    "i8",
    "input",
    "insert",
    "int",
    "last",
    "len",
    "length",
    "list",
    "log",
    "log10",
    "makeDict",
    "makeSet",
    "make_array",
    "make_dict",
    "make_set",
    "map",
    "max",
    "metadata_size",
    "min",
    "number",
    "parseArgs",
    "pop",
    "pow",
    "println",
    "push",
    "range",
    "remove",
    "reverse",
    "round",
    "setTimeout",
    "sin",
    "sizeOf",
    "sizeof",
    "sleep",
    "sqrt",
    "str",
    "str_concat",
    "string",
    "tan",
    "type",
    "typeOf",
    "u16",
    "u32",
    "u64",
    "u8",
];

fn new_name(name: &str) -> String {
    format!("{name}__user")
}

pub(crate) fn is_built_in(name: &str) -> bool {
    BUILT_IN.binary_search(&name).is_ok()
}

/// Whether a parameter can be a function.
fn can_be_called(ty: Option<&HirType>) -> bool {
    matches!(
        ty,
        None | Some(HirType::Any | HirType::Unknown | HirType::Function(..))
    )
}

fn can_be_forwarded_to(function: &HirFunction) -> bool {
    !function.is_async
        && !function
            .params
            .iter()
            .any(|(name, ..)| name.starts_with("..."))
}

/// What others see of an exported function, under the name that they know.
fn forwarder(function: &HirFunction, target: &str) -> HirFunction {
    let args = function
        .params
        .iter()
        .map(|(name, ..)| HirExpr::LoadVar(name.clone()));
    let callee = HirExpr::LoadVar(target.to_string());
    let call = HirExpr::Call(Box::new(callee), args.collect(), Vec::new());
    HirFunction {
        body: Arc::new(vec![HirStmt::Return(Some(call))]),
        ..function.clone()
    }
}

/// Give the functions of `module` that hide a built-in one their own names.
pub(super) fn rename(module: &mut HirModule) {
    let functions = module
        .functions
        .iter()
        .filter(|f| !f.is_test && f.decorators.is_empty())
        .filter(|f| !f.is_exported || can_be_forwarded_to(f))
        .filter(|f| is_built_in(&f.name))
        .map(|f| f.name.clone())
        .collect();
    let mut pass = Rename {
        functions,
        uses: 0,
        variables: Vec::new(),
        errors: None,
        classes: HashSet::new(),
        called_class: None,
    };
    pass.module(module);
}

/// The built-in classes of errors that `module` uses. `Error(x)` and `error(x)`
/// become `new`, unless the program has something else of that name.
///
/// Fails if the program calls one of its classes.
pub(super) fn use_error_classes(module: &mut HirModule) -> Result<HashSet<&'static str>, String> {
    let functions = module.functions.iter().map(|f| &f.name);
    let classes = module.classes.iter().map(|c| &c.name);
    let nested = module.statements.iter().filter_map(|s| match s {
        HirStmt::ClassDef(class) => Some(&class.name),
        _ => None,
    });
    let structs = module.structs.iter().map(|s| &s.name);
    let enums = module.enums.iter().map(|e| &e.name);
    let names = functions.chain(classes).chain(nested);
    let mut pass = Rename {
        functions: names.chain(structs).chain(enums).cloned().collect(),
        uses: 0,
        variables: Vec::new(),
        errors: Some(HashSet::new()),
        classes: module.classes.iter().map(|c| c.name.clone()).collect(),
        called_class: None,
    };
    pass.module(module);
    match pass.called_class {
        Some(class) => Err(format!(
            "cannot call class '{class}' as a function; use 'new' for classes"
        )),
        None => Ok(pass.errors.unwrap_or_default()),
    }
}

/// The function that runs when the module itself is done.
const MAIN: &str = "main";

fn calls_main(stmt: &HirStmt) -> bool {
    matches!(stmt, HirStmt::Expr(HirExpr::Call(callee, args, _))
        if args.is_empty()
            && matches!(&**callee, HirExpr::LoadVar(name) if name == MAIN))
}

/// Make `main` a function like any other if the module uses it like one, for a
/// backend that otherwise puts the code of the module in front of its body.
/// That is the same only if the one call of `main` comes last.
///
/// Returns `None` if nothing has to change.
pub(crate) fn separate_main(module: &HirModule) -> Option<HirModule> {
    let function = module.functions.iter().find(|f| f.name == MAIN)?;
    if function.is_async {
        return None;
    }
    let mut module = module.clone();
    // The entry point of the program is not for others to call.
    for function in module.functions.iter_mut().filter(|f| f.name == MAIN) {
        function.is_exported = false;
    }
    let is_called = module.statements.iter().any(calls_main);
    let was_last = module.statements.last().is_some_and(calls_main);
    if was_last {
        module.statements.pop();
    }
    let mut pass = Rename {
        functions: HashSet::from([MAIN.to_string()]),
        variables: Vec::new(),
        uses: 0,
        errors: None,
        classes: HashSet::new(),
        called_class: None,
    };
    pass.module(&mut module);
    if pass.uses == 0 {
        return None;
    }
    // Without a call in the module `main` runs at its end.
    if was_last || !is_called {
        let callee = Box::new(HirExpr::LoadVar(new_name(MAIN)));
        let call = HirExpr::Call(callee, Vec::new(), Vec::new());
        module.statements.push(HirStmt::Expr(call));
    }
    Some(module)
}

struct Rename {
    functions: HashSet<String>,
    /// How often one of the functions was mentioned.
    uses: usize,
    /// Variables in scope, and whether they have a new name. They hide
    /// functions, and earlier variables, of the same name.
    variables: Vec<(String, bool)>,
    /// If set, nothing gets a new name. Instead this collects the built-in
    /// classes of errors in use, and `functions` has every name of the module.
    errors: Option<HashSet<&'static str>>,
    /// With `errors`: the classes of the module, and one that it calls.
    classes: HashSet<String>,
    called_class: Option<String>,
}

type Parameter = (String, Option<HirType>, Option<HirExpr>);

impl Rename {
    /// The built-in class of errors that `name` means here.
    fn error_class(&mut self, name: &str) -> Option<&'static str> {
        let class = match name {
            "error" => "Error",
            _ => name,
        };
        let errors = self.errors.as_mut()?;
        let is_hidden =
            self.functions.contains(name) || self.variables.iter().any(|(v, _)| v == name);
        let class = error_classes::find(class).filter(|_| !is_hidden)?;
        errors.insert(class);
        Some(class)
    }

    fn module(&mut self, module: &mut HirModule) {
        // Variables of the module are visible in all of it.
        for stmt in &mut module.statements {
            if let HirStmt::Let { name, init, .. } = stmt {
                self.bind(name, matches!(init, Some(HirExpr::Lambda(..))));
            }
        }
        self.block(&mut module.statements);
        let mut exported = Vec::new();
        for function in &mut module.functions {
            self.function(&mut function.params, &mut function.body);
            if self.errors.is_none() && self.functions.contains(&function.name) {
                let name = new_name(&function.name);
                if function.is_exported {
                    exported.push(forwarder(function, &name));
                    function.is_exported = false;
                }
                function.name = name;
            }
        }
        module.functions.extend(exported);
        for class in &mut module.classes {
            self.class(class);
        }
    }

    fn class(&mut self, class: &mut HirClass) {
        if let Some(parent) = &class.extends {
            self.error_class(parent);
        }
        for (_, default) in &mut class.fields {
            if let Some(default) = default {
                self.expr(default);
            }
        }
        for method in class.methods.iter_mut().chain(&mut class.static_methods) {
            self.body(&mut method.params, &mut method.body);
        }
    }

    fn name(&mut self, name: &mut String) {
        if self.errors.is_some() {
            return;
        }
        let variable = self.variables.iter().rev().find(|(v, _)| v == name);
        let is_renamed = match variable {
            Some((_, is_renamed)) => *is_renamed,
            None => self.functions.contains(name),
        };
        if is_renamed {
            self.uses += 1;
            *name = new_name(name);
        }
    }

    /// Declare a variable, which gets a new name if it holds a function.
    fn bind(&mut self, name: &mut String, may_be_function: bool) {
        let is_renamed = self.errors.is_none() && may_be_function && is_built_in(name);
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
                let HirExpr::LoadVar(name) = &**callee else {
                    return;
                };
                if self.classes.contains(name) && !self.variables.iter().any(|(v, _)| v == name) {
                    self.called_class = Some(name.clone());
                }
                if let Some(mut class) = self.error_class(name) {
                    if class == "Error" {
                        class = error_classes::CALLED;
                        self.error_class(class);
                    }
                    *expr = HirExpr::NewInstance(class.to_string(), std::mem::take(args));
                }
            }
            HirExpr::NewInstance(class, args) => {
                self.error_class(class);
                self.exprs(args);
            }
            HirExpr::MethodCall(target, _, args) => {
                self.expr(target);
                self.exprs(args);
            }
            HirExpr::ArrayLiteral(items)
            | HirExpr::SetLiteral(items)
            | HirExpr::TupleLiteral(items) => self.exprs(items),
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
