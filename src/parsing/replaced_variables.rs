//! Which variables of a module can get another value after their declaration.

use super::kept_values::{children, expressions_of, statements_of};
use crate::parsing::hir::{HirClass, HirExpr, HirModule, HirStmt};
use std::collections::HashSet;

/// Goes by name, so a local variable can add one of the same name. A variable
/// that something borrows is left out: its value can also be replaced through
/// the borrow, which does not say whose value it is.
pub fn replaced_variables(module: &HirModule) -> HashSet<String> {
    let mut walk = Walk::default();
    let functions = module.functions.iter().map(|function| &function.body);
    functions.for_each(|body| walk.statements(body));
    module.classes.iter().for_each(|class| walk.class(class));
    walk.statements(&module.statements);
    walk.replaced.retain(|name| !walk.borrowed.contains(name));
    walk.replaced
}

#[derive(Default)]
struct Walk {
    replaced: HashSet<String>,
    borrowed: HashSet<String>,
}

impl Walk {
    fn statements(&mut self, statements: &[HirStmt]) {
        statements.iter().for_each(|s| self.statement(s));
    }

    fn class(&mut self, class: &HirClass) {
        for method in class.methods.iter().chain(&class.static_methods) {
            self.statements(&method.body);
        }
        let values = class.fields.iter().filter_map(|(_, value)| value.as_ref());
        values.for_each(|value| self.expression(value));
    }

    fn statement(&mut self, statement: &HirStmt) {
        match statement {
            HirStmt::Assign {
                target: HirExpr::LoadVar(name),
                ..
            } => {
                self.replaced.insert(name.clone());
            }
            HirStmt::ClassDef(class) => self.class(class),
            HirStmt::Extend { methods, .. } => {
                methods.iter().for_each(|m| self.statements(&m.body));
            }
            _ => {}
        }
        for expression in expressions_of(statement) {
            self.expression(expression);
        }
        for inner in statements_of(statement) {
            self.statement(inner);
        }
    }

    fn expression(&mut self, expression: &HirExpr) {
        match expression {
            HirExpr::StoreVar(name, _) => {
                self.replaced.insert(name.clone());
            }
            HirExpr::Update(target, ..) => {
                if let HirExpr::LoadVar(name) = &**target {
                    self.replaced.insert(name.clone());
                }
            }
            HirExpr::Borrow(inner, _) | HirExpr::BorrowImmut(inner) | HirExpr::BorrowMut(inner) => {
                if let HirExpr::LoadVar(name) = &**inner {
                    self.borrowed.insert(name.clone());
                }
            }
            HirExpr::Lambda(_, body, _) => self.statements(body),
            _ => {}
        }
        for child in children(expression) {
            self.expression(child);
        }
    }
}
