//! Endless recursion as an error that a program can catch.
//!
//! Every function that can call itself, directly or through others, gets the
//! statement `__check_stack("name")` in front of the first statement that can
//! lead back to it: what returns before that stays cheap. The compilers turn it
//! into a comparison of the stack pointer with the bounds that the runtime
//! keeps (`adesh_runtime::stack`), and throw when little is left.
//!
//! The analysis goes by name and errs on the side of a check that is not
//! needed: calls of values count as calls of every function that is used as one.

use crate::backends::native::scalar_structs::{Part, each_operand, each_part};
use crate::parsing::hir::{HirClass, HirExpr, HirLiteral, HirModule, HirStmt};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const CHECK_STACK: &str = "__check_stack";
const CONSTRUCTOR: &str = "__ctor__";

/// What the error says for a function of this name.
pub fn overflow_message(function: &str) -> String {
    format!("stack overflow: too many nested calls in {function}")
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Node {
    Function(String),
    /// All methods of one name together.
    Method(String),
    /// The constructor of a class.
    Constructor(String),
    /// What the call of a value can reach.
    Value,
}

#[derive(Default)]
struct Calls {
    functions: HashSet<String>,
    methods: HashSet<String>,
    parents: HashMap<String, Option<String>>,
    edges: HashMap<Node, HashSet<Node>>,
    /// Only look, on a copy of the code.
    is_scan: bool,
}

/// Add the checks to `module`.
pub fn insert(module: &mut HirModule) {
    let mut calls = Calls::default();
    calls
        .functions
        .extend(module.functions.iter().map(|f| f.name.clone()));
    each_class(module, &mut |class| calls.declare(class));
    each_extension(module, &mut |name, _| {
        calls.methods.insert(name.to_string());
    });

    for function in &mut module.functions {
        let node = Node::Function(function.name.clone());
        calls.body(&node, None, &mut function.body);
    }
    each_class(module, &mut |class| {
        let name = class.name.clone();
        let methods = class.methods.iter_mut().chain(&mut class.static_methods);
        for method in methods {
            let node = method_node(&name, &method.name);
            calls.body(&node, Some(&name), &mut method.body);
        }
        for (_, default) in &mut class.fields {
            if let Some(default) = default {
                let node = Node::Constructor(name.clone());
                calls.expression(&node, Some(&name), default);
            }
        }
    });
    each_extension(module, &mut |name, body| {
        calls.body(&Node::Method(name.to_string()), None, body);
    });
    // Code of the module starts once, but its closures can call themselves.
    for statement in &mut module.statements {
        if !matches!(statement, HirStmt::ClassDef(_) | HirStmt::Extend { .. }) {
            calls.statement(&Node::Function(String::new()), None, statement);
        }
    }

    let scan = calls.scan();
    let recursive = calls.in_cycles();
    let add_check = |body: &mut Arc<Vec<HirStmt>>, class: Option<&str>, name: &str| {
        let leads_back = |called: &HashSet<Node>| !called.is_disjoint(&recursive);
        scan.add_check(body, class, name, &leads_back);
    };
    for function in &mut module.functions {
        let node = Node::Function(function.name.clone());
        if recursive.contains(&node) {
            let name = function.name.clone();
            add_check(&mut function.body, None, &name);
        }
    }
    each_class(module, &mut |class| {
        let name = class.name.clone();
        let methods = class.methods.iter_mut().chain(&mut class.static_methods);
        for method in methods {
            if recursive.contains(&method_node(&name, &method.name)) {
                let shown = if method.name == CONSTRUCTOR {
                    "constructor"
                } else {
                    &method.name
                };
                add_check(&mut method.body, Some(&name), shown);
            }
        }
    });
    each_extension(module, &mut |name, body| {
        if recursive.contains(&Node::Method(name.to_string())) {
            add_check(body, None, name);
        }
    });
}

fn method_node(class: &str, method: &str) -> Node {
    if method == CONSTRUCTOR {
        Node::Constructor(class.to_string())
    } else {
        Node::Method(method.to_string())
    }
}

fn each_class(module: &mut HirModule, visit: &mut dyn FnMut(&mut HirClass)) {
    module.classes.iter_mut().for_each(&mut *visit);
    for statement in &mut module.statements {
        if let HirStmt::ClassDef(class) = statement {
            visit(class);
        }
    }
}

fn each_extension(module: &mut HirModule, visit: &mut dyn FnMut(&str, &mut Arc<Vec<HirStmt>>)) {
    for statement in &mut module.statements {
        if let HirStmt::Extend { methods, .. } = statement {
            for method in methods.iter_mut() {
                visit(&method.name, &mut method.body);
            }
        }
    }
}

/// Containers that keep an argument and do not call it.
fn only_keeps(method: &str) -> bool {
    matches!(method, "push" | "append" | "insert" | "add" | "set")
}

impl Calls {
    /// The same names, to look at a part of the code again.
    fn scan(&self) -> Self {
        Self {
            functions: self.functions.clone(),
            methods: self.methods.clone(),
            parents: self.parents.clone(),
            edges: HashMap::new(),
            is_scan: true,
        }
    }

    /// Put the check in front of the first statement whose calls `leads_back`
    /// accepts.
    fn add_check(
        &self,
        body: &mut Arc<Vec<HirStmt>>,
        class: Option<&str>,
        name: &str,
        leads_back: &dyn Fn(&HashSet<Node>) -> bool,
    ) {
        let here = Node::Function(String::new());
        let at = body.iter().position(|statement| {
            let mut scan = self.scan();
            scan.statement(&here, class, &mut statement.clone());
            scan.edges.get(&here).is_some_and(leads_back)
        });
        let name = HirExpr::Literal(HirLiteral::String(name.to_string()));
        let callee = Box::new(HirExpr::LoadVar(CHECK_STACK.to_string()));
        let check = HirStmt::Expr(HirExpr::Call(callee, vec![name], Vec::new()));
        Arc::make_mut(body).insert(at.unwrap_or(0), check);
    }

    fn declare(&mut self, class: &HirClass) {
        self.parents
            .insert(class.name.clone(), class.extends.clone());
        let methods = class.methods.iter().chain(&class.static_methods);
        let names = methods.map(|method| &method.name);
        self.methods
            .extend(names.filter(|name| *name != CONSTRUCTOR).cloned());
    }

    fn call(&mut self, from: &Node, to: Node) {
        self.edges.entry(from.clone()).or_default().insert(to);
    }

    fn body(&mut self, from: &Node, class: Option<&str>, body: &mut Arc<Vec<HirStmt>>) {
        for statement in Arc::make_mut(body) {
            self.statement(from, class, statement);
        }
    }

    fn statement(&mut self, from: &Node, class: Option<&str>, statement: &mut HirStmt) {
        if let HirStmt::FunctionDef { name, body, .. } = statement {
            let name = name.clone();
            self.closure(class, body, &name);
            return;
        }
        each_part(statement, &mut |part| match part {
            Part::Stmt(statement) => self.statement(from, class, statement),
            Part::Expr(expression) => self.expression(from, class, expression),
        });
    }

    /// The code of a closure belongs to [`Node::Value`]. One that calls values
    /// can be in a cycle without another function, and gets a check here.
    fn closure(&mut self, class: Option<&str>, body: &mut Arc<Vec<HirStmt>>, name: &str) {
        // Look at this closure alone, then add what it calls to the others.
        let others = self.edges.remove(&Node::Value).unwrap_or_default();
        self.body(&Node::Value, class, body);
        let called = self.edges.entry(Node::Value).or_default();
        let calls_values = called.contains(&Node::Value);
        called.extend(others);
        if calls_values && !self.is_scan {
            self.add_check(body, class, name, &|_| true);
        }
    }

    fn expression(&mut self, from: &Node, class: Option<&str>, expression: &mut HirExpr) {
        match expression {
            HirExpr::Lambda(_, body, _) => {
                self.closure(class, body, "a closure");
                return;
            }
            // Not as the function that is called: that is handled below.
            HirExpr::LoadVar(name) if self.functions.contains(name) => {
                self.call(&Node::Value, Node::Function(name.clone()));
            }
            HirExpr::Call(callee, args, _) => {
                let is_super = matches!(&**callee, HirExpr::Super)
                    || matches!(&**callee, HirExpr::LoadVar(name) if name == "super");
                let parent = class.and_then(|class| self.parents.get(class)?.clone());
                match &mut **callee {
                    _ if is_super => {
                        self.call(from, Node::Constructor(parent.unwrap_or_default()));
                    }
                    HirExpr::LoadVar(name) if self.functions.contains(name) => {
                        self.call(from, Node::Function(name.clone()));
                    }
                    callee => {
                        self.call(from, Node::Value);
                        self.expression(from, class, callee);
                    }
                }
                for argument in args {
                    self.expression(from, class, argument);
                }
                return;
            }
            HirExpr::MethodCall(_, name, args) => {
                if self.methods.contains(name) {
                    self.call(from, Node::Method(name.clone()));
                } else if !args.is_empty() && !only_keeps(name) {
                    self.call(from, Node::Value);
                }
            }
            HirExpr::NewInstance(name, _) => {
                self.call(from, Node::Constructor(name.clone()));
            }
            // A method that is read without a call becomes a value.
            HirExpr::MemberAccess(_, name) if self.methods.contains(name) => {
                self.call(&Node::Value, Node::Method(name.clone()));
            }
            _ => {}
        }
        each_operand(expression, &mut |operand| {
            self.expression(from, class, operand);
        });
    }

    /// The nodes in cycles, and those on a way from one cycle to another: what
    /// is left when everything without a caller or without a call is taken out.
    fn in_cycles(mut self) -> HashSet<Node> {
        // A class without a constructor runs that of its parent.
        for (class, parent) in std::mem::take(&mut self.parents) {
            if let Some(parent) = parent {
                self.call(&Node::Constructor(class), Node::Constructor(parent));
            }
        }
        loop {
            let callers: HashSet<Node> = self.edges.keys().cloned().collect();
            for called in self.edges.values_mut() {
                called.retain(|node| callers.contains(node));
            }
            self.edges.retain(|_, called| !called.is_empty());
            let called: HashSet<Node> = self.edges.values().flatten().cloned().collect();
            self.edges.retain(|caller, _| called.contains(caller));
            if self.edges.len() == callers.len() {
                return callers;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::hir::HirFunction;

    #[test]
    fn recursive_async_entry_checks_the_worker_stack() {
        let mut module = HirModule::new();
        let call = HirExpr::Call(Box::new(HirExpr::LoadVar("again".into())), vec![], vec![]);
        module.functions.push(HirFunction {
            name: "again".into(),
            params: vec![],
            body: Arc::new(vec![HirStmt::Expr(call)]),
            ret_type: None,
            is_async: true,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        });
        insert(&mut module);
        assert!(matches!(&module.functions[0].body[0],
            HirStmt::Expr(HirExpr::Call(callee, _, _))
            if matches!(callee.as_ref(), HirExpr::LoadVar(name) if name == CHECK_STACK)));
    }
}
