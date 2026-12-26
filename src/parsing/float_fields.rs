//! Fields of classes that hold a float for the whole program.
//!
//! A field without a declared type can hold anything. If its default value is a
//! float and every write in the program stores a float, it can be compiled like
//! one that is declared as `f64`.
//!
//! The analysis starts with all fields whose default value is a number, and
//! takes out each one that something else is written to, until nothing changes.
//! What it does not know is not a number. A write to a field of an object whose
//! class is not known counts for the fields of that name in all classes.
//!
//! Memory safety does not depend on this: compiled code checks the tag of a
//! field that it reads.

use super::kept_values::{children, expressions_of, statements_of};
use crate::parsing::hir::{
    BinOp, HirClass, HirExpr, HirLiteral, HirModule, HirPattern, HirStmt, HirType, UnaryOp,
};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Number {
    Int,
    Float,
}

/// What is known of the value of a variable.
#[derive(Clone, PartialEq)]
enum Known {
    Number(Number),
    /// An instance of a class of this family.
    Instance(String),
    Nothing,
}

/// The float fields of each class that have no declared type. A class has those
/// of its ancestors too.
pub fn float_fields(module: &HirModule) -> HashMap<String, HashSet<String>> {
    let mut classes: Vec<&HirClass> = module.classes.iter().collect();
    classes.extend(module.statements.iter().filter_map(|s| match s {
        HirStmt::ClassDef(class) => Some(class),
        _ => None,
    }));
    let family_of = families(&classes);
    let mut fields: HashMap<(String, String), Number> = HashMap::new();
    let mut unknown = HashSet::new();
    for class in &classes {
        for (field, default) in &class.fields {
            let key = (family_of[&class.name].clone(), field.clone());
            let mut declared = class.field_types.iter();
            let declared = declared.find(|(name, ty)| name == field && *ty != HirType::Any);
            let number = match (declared, default) {
                (Some((_, ty)), _) => number_of_type(ty),
                (None, Some(HirExpr::Literal(literal))) => number_of_literal(literal),
                _ => None,
            };
            match number {
                Some(number) if *fields.entry(key.clone()).or_insert(number) == number => {}
                _ => {
                    unknown.insert(key);
                }
            }
        }
    }
    fields.retain(|key, _| !unknown.contains(key));

    let functions = module.functions.iter();
    let results =
        functions.filter_map(|f| Some((f.name.clone(), number_of_type(f.ret_type.as_ref()?)?)));
    let mut walk = Walk {
        family_of: &family_of,
        results: results.collect(),
        fields,
        variables: Vec::new(),
        mixed: HashSet::new(),
        this: None,
        changed: true,
    };
    while std::mem::take(&mut walk.changed) {
        walk.module(module, &classes);
    }

    let mut found: HashMap<String, HashSet<String>> = HashMap::new();
    for class in &classes {
        let family = &family_of[&class.name];
        let floats = walk.fields.iter();
        let floats = floats.filter(|((of, _), n)| of == family && **n == Number::Float);
        // Only what the class itself or an ancestor declares.
        let own = |name: &String| {
            let mut next = Some(class.name.as_str());
            let mut seen = HashSet::new();
            while let Some(current) = next.filter(|name| seen.insert(name.to_string())) {
                let Some(class) = classes.iter().find(|c| c.name == current) else {
                    return false;
                };
                if class.fields.iter().any(|(field, _)| field == name) {
                    return true;
                }
                next = class.extends.as_deref();
            }
            false
        };
        let names = floats.map(|((_, name), _)| name.clone()).filter(own);
        found.insert(class.name.clone(), names.collect());
    }
    found
}

/// The first ancestor of each class, which names all classes related to it.
fn families(classes: &[&HirClass]) -> HashMap<String, String> {
    let parents: HashMap<_, _> = classes
        .iter()
        .filter_map(|class| Some((class.name.as_str(), class.extends.as_deref()?)))
        .collect();
    let root = |name: &str| {
        let mut name = name;
        for _ in 0..classes.len() {
            match parents.get(name) {
                Some(parent) => name = parent,
                None => break,
            }
        }
        name.to_string()
    };
    classes
        .iter()
        .map(|class| (class.name.clone(), root(&class.name)))
        .collect()
}

fn number_of_type(ty: &HirType) -> Option<Number> {
    match ty {
        HirType::Float | HirType::F64 => Some(Number::Float),
        HirType::Int | HirType::I64 | HirType::I32 | HirType::I16 | HirType::I8 => {
            Some(Number::Int)
        }
        _ => None,
    }
}

/// Numbers in the source have the smallest type that they fit in.
fn number_of_literal(literal: &HirLiteral) -> Option<Number> {
    use HirLiteral::{F64, Float, I8, I16, I32, I64, Int, U8, U16, U32};
    match literal {
        Float(_) | F64(_) => Some(Number::Float),
        Int(_) | I8(_) | I16(_) | I32(_) | I64(_) | U8(_) | U16(_) | U32(_) => Some(Number::Int),
        _ => None,
    }
}

struct Walk<'a> {
    family_of: &'a HashMap<String, String>,
    /// The numbers that functions return.
    results: HashMap<String, Number>,
    /// What is still possible, by family and name.
    fields: HashMap<(String, String), Number>,
    variables: Vec<(String, Known)>,
    /// Names of variables that get different kinds of values.
    mixed: HashSet<String>,
    /// The family of the class whose method this is.
    this: Option<String>,
    changed: bool,
}

impl Walk<'_> {
    fn module(&mut self, module: &HirModule, classes: &[&HirClass]) {
        self.variables.clear();
        module.statements.iter().for_each(|s| self.statement(s));
        for function in &module.functions {
            let params = function.params.iter();
            let params = params.map(|(name, ty, _)| (name.as_str(), ty.as_ref()));
            self.body(params, &function.body);
            let defaults = function
                .params
                .iter()
                .filter_map(|(_, _, value)| value.as_ref());
            defaults.for_each(|value| self.expression(value));
        }
        for class in classes {
            self.this = self.family_of.get(&class.name).cloned();
            let defaults = class.fields.iter().filter_map(|(_, value)| value.as_ref());
            defaults.for_each(|value| self.expression(value));
            for method in class.methods.iter().chain(&class.static_methods) {
                let params = method.params.iter();
                let params = params.map(|(name, ty)| (name.as_str(), ty.as_ref()));
                self.body(params, &method.body);
                let defaults = method.defaults.iter().flatten();
                defaults.for_each(|value| self.expression(value));
            }
            self.this = None;
        }
    }

    fn body<'p>(
        &mut self,
        params: impl Iterator<Item = (&'p str, Option<&'p HirType>)>,
        body: &[HirStmt],
    ) {
        let mark = self.variables.len();
        for (name, ty) in params {
            // A rest parameter is an array of what its type says.
            let is_rest = name.starts_with("...");
            let known = self.of_type(ty.filter(|_| !is_rest));
            self.bind(name.trim_start_matches('.'), known);
        }
        self.block(body);
        self.variables.truncate(mark);
    }

    fn block(&mut self, statements: &[HirStmt]) {
        let mark = self.variables.len();
        statements.iter().for_each(|s| self.statement(s));
        self.variables.truncate(mark);
    }

    fn bind(&mut self, name: &str, known: Known) {
        let known = if self.mixed.contains(name) {
            Known::Nothing
        } else {
            known
        };
        self.variables.push((name.to_string(), known));
    }

    fn of_type(&self, ty: Option<&HirType>) -> Known {
        match ty {
            Some(HirType::Class(name) | HirType::Instance(name)) => self.instance(name),
            Some(ty) => number_of_type(ty).map_or(Known::Nothing, Known::Number),
            None => Known::Nothing,
        }
    }

    fn instance(&self, class: &str) -> Known {
        let family = self.family_of.get(class);
        family.map_or(Known::Nothing, |family| Known::Instance(family.clone()))
    }

    fn known(&self, expr: &HirExpr) -> Known {
        match expr {
            HirExpr::This => self.this.clone().map_or(Known::Nothing, Known::Instance),
            HirExpr::LoadVar(name) if matches!(name.as_str(), "this" | "self") => {
                self.this.clone().map_or(Known::Nothing, Known::Instance)
            }
            HirExpr::LoadVar(name) => {
                let found = self.variables.iter().rev().find(|(known, _)| known == name);
                found.map_or(Known::Nothing, |(_, known)| known.clone())
            }
            HirExpr::NewInstance(class, _) => self.instance(class),
            _ => self.number(expr).map_or(Known::Nothing, Known::Number),
        }
    }

    fn number(&self, expr: &HirExpr) -> Option<Number> {
        use Number::{Float, Int};
        match expr {
            HirExpr::Literal(literal) => number_of_literal(literal),
            HirExpr::LoadVar(_) => match self.known(expr) {
                Known::Number(number) => Some(number),
                _ => None,
            },
            HirExpr::Cast(_, ty) => number_of_type(ty),
            HirExpr::UnaryOp(UnaryOp::Neg, inner) => self.number(inner),
            HirExpr::Conditional(_, a, b) => {
                let a = self.number(a)?;
                (self.number(b)? == a).then_some(a)
            }
            HirExpr::BinaryOp(a, op, b) => {
                let numbers = (self.number(a)?, self.number(b)?);
                let is_float = numbers.0 == Float || numbers.1 == Float;
                match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul => {
                        Some(if is_float { Float } else { Int })
                    }
                    BinOp::Div | BinOp::Mod => is_float.then_some(Float),
                    _ => None,
                }
            }
            HirExpr::Call(callee, ..) => match &**callee {
                HirExpr::LoadVar(name) if !self.variables.iter().any(|(v, _)| v == name) => {
                    self.results.get(name).copied()
                }
                _ => None,
            },
            HirExpr::MemberAccess(object, field) => match self.known(object) {
                Known::Instance(family) => self.fields.get(&(family, field.clone())).copied(),
                _ => None,
            },
            _ => None,
        }
    }

    /// `object.field` gets a value of which `number` is known.
    fn write(&mut self, object: &HirExpr, field: &str, number: Option<Number>) {
        let family = match self.known(object) {
            Known::Instance(family) => Some(family),
            _ => None,
        };
        let before = self.fields.len();
        self.fields.retain(|(of, name), expected| {
            let is_target = name == field && family.as_ref().is_none_or(|family| family == of);
            !is_target || number == Some(*expected)
        });
        self.changed |= self.fields.len() != before;
    }

    fn statement(&mut self, statement: &HirStmt) {
        // A scope of its own for what is inside of a statement.
        let mark = self.variables.len();
        match statement {
            HirStmt::Let { name, ty, init, .. } => {
                let known = match (ty, init) {
                    (Some(ty), _) => self.of_type(Some(ty)),
                    (None, Some(init)) => self.known(init),
                    (None, None) => Known::Nothing,
                };
                init.iter().for_each(|init| self.expression(init));
                self.bind(name, known);
                return;
            }
            HirStmt::LetTuple { names, init, .. } => {
                init.iter().for_each(|init| self.expression(init));
                names
                    .iter()
                    .for_each(|name| self.bind(name, Known::Nothing));
                return;
            }
            HirStmt::Assign { target, value, .. } => match target {
                HirExpr::MemberAccess(object, field) => {
                    let number = self.number(value);
                    self.write(object, field, number);
                }
                // Not part of the language for instances, but compiled code
                // does it.
                HirExpr::Index(object, key) => {
                    if let HirExpr::Literal(HirLiteral::String(field)) = &**key {
                        self.write(object, field, None);
                    }
                }
                HirExpr::LoadVar(name) => {
                    let known = self.known(value);
                    self.assign(name, &known);
                }
                _ => {}
            },
            HirStmt::ForIn { var, iter, .. } => {
                let is_int = |e: &HirExpr| self.number(e) == Some(Number::Int);
                let known = match iter {
                    HirExpr::Range(from, to, _) if is_int(from) && is_int(to) => {
                        Known::Number(Number::Int)
                    }
                    _ => Known::Nothing,
                };
                self.bind(var, known);
            }
            HirStmt::TryCatch { error_name, .. } => self.bind(error_name, Known::Nothing),
            HirStmt::FunctionDef {
                name, params, body, ..
            } => {
                self.bind(name, Known::Nothing);
                let params = params.iter();
                let params = params.map(|(name, ty, _)| (name.as_str(), ty.as_ref()));
                self.body(params, body);
                return;
            }
            HirStmt::Extend {
                target, methods, ..
            } => {
                let this = self.family_of.get(target.as_str()).cloned();
                let outer = std::mem::replace(&mut self.this, this);
                for method in methods {
                    let params = method.params.iter();
                    let params = params.map(|(name, ty, _)| (name.as_str(), ty.as_ref()));
                    self.body(params, &method.body);
                }
                self.this = outer;
            }
            HirStmt::Block(statements) => {
                self.block(statements);
                return;
            }
            _ => {}
        }
        for expression in expressions_of(statement) {
            self.expression(expression);
        }
        for inner in statements_of(statement) {
            self.block(std::slice::from_ref(inner));
        }
        self.variables.truncate(mark);
    }

    /// The variable `name` gets a value of which `known` is known.
    fn assign(&mut self, name: &str, known: &Known) {
        let variable = self.variables.iter().rev().find(|(v, _)| v == name);
        if variable.is_some_and(|(_, old)| *old != Known::Nothing && old != known) {
            // It can have been read before, in a loop. So look at all again.
            self.changed |= self.mixed.insert(name.to_string());
        }
    }

    fn pattern(&mut self, pattern: &HirPattern) {
        match pattern {
            HirPattern::Variable(name) => self.bind(name, Known::Nothing),
            HirPattern::EnumVariant(_, parts) => parts.iter().for_each(|part| self.pattern(part)),
            HirPattern::Or(a, b) => {
                self.pattern(a);
                self.pattern(b);
            }
            HirPattern::Literal(_) | HirPattern::Wildcard => {}
        }
    }

    fn expression(&mut self, expression: &HirExpr) {
        match expression {
            HirExpr::SetMember(object, field, value) => {
                let number = self.number(value);
                self.write(object, field, number);
            }
            HirExpr::StoreVar(name, value) => {
                let known = self.known(value);
                self.assign(name, &known);
            }
            HirExpr::AssignTuple(names, _) => {
                names
                    .iter()
                    .for_each(|name| self.assign(name, &Known::Nothing));
            }
            HirExpr::AssignObject(names, _) => {
                for (field, name) in names {
                    self.assign(name.as_ref().unwrap_or(field), &Known::Nothing);
                    self.assign(field, &Known::Nothing);
                }
            }
            HirExpr::Match(subject, arms) => {
                self.expression(subject);
                for (pattern, arm) in arms {
                    let mark = self.variables.len();
                    self.pattern(pattern);
                    self.expression(arm);
                    self.variables.truncate(mark);
                }
                return;
            }
            HirExpr::Borrow(inner, _) | HirExpr::BorrowMut(inner) | HirExpr::BorrowImmut(inner) => {
                match &**inner {
                    HirExpr::MemberAccess(object, field) => self.write(object, field, None),
                    // It can be changed through the reference.
                    HirExpr::LoadVar(name) => self.assign(name, &Known::Nothing),
                    _ => {}
                }
            }
            HirExpr::Lambda(params, body, _) => {
                let params = params.iter();
                let params = params.map(|(name, ty)| (name.as_str(), ty.as_ref()));
                self.body(params, body);
            }
            _ => {}
        }
        for child in children(expression) {
            self.expression(child);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::parser::Parser;

    fn floats_of(source: &str, class: &str) -> Vec<String> {
        let tokens = crate::parsing::lexer::Lexer::new(source)
            .tokenize()
            .unwrap();
        let statements = Parser::new(tokens, None).parse_program().unwrap();
        let module = crate::parsing::hir_lower::ast_to_hir(&statements, false).unwrap();
        let mut fields = float_fields(&module).remove(class).unwrap_or_default();
        let mut fields: Vec<_> = fields.drain().collect();
        fields.sort();
        fields
    }

    fn assert_floats(source: &str, expected: &[&str]) {
        assert_eq!(floats_of(source, "A"), expected, "{source}");
    }

    #[test]
    fn a_field_that_only_gets_floats_is_one() {
        let class = "class A { let x = 0.0; let y = 1.5; let n = 0;
            constructor(v: f64) { this.x = v; } ";
        let same = [
            "}",
            "fn f() { this.x = this.x * 2 + this.n; this.y = -this.x; } }",
            "fn f(d: f64) { let k = d * 2; this.x += k; this.y -= 1; } }",
            "fn f(c: bool) { this.x = c ? 1.0 : this.y; this.n = this.n + 1; } }",
            "} fn f(a: A) { a.x = 2.5; } class B { let x = \"s\"; } fn g(b: B) { b.x = \"t\"; }",
            "} fn half(n: int): f64 { return n / 2.0; } let a = new A(1.0); a.x = half(3);",
            "} class B extends A { let z = 0.5; fn f() { this.x = this.z; } }",
        ];
        for rest in same {
            assert_floats(&format!("{class}{rest}"), &["x", "y"]);
        }
    }

    #[test]
    fn a_field_that_gets_something_else_is_not() {
        let class = "class A { let x = 0.0; let y = 1.5; ";
        let other = [
            "fn f() { this.x = 1; } }",
            "fn f(v) { this.x = v; } }",
            "fn f() { this.x = null; } }",
            "fn f() { let g = fn() { this.x = \"s\"; }; g(); } }",
            "fn f(c: bool) { this.x = c ? 1.0 : 2; } }",
            // The variable is something else in the second round.
            "fn f() { let v = 1.0; for (let i = 0; i < 2; i++) { this.x = v; v = 2; } } }",
            "fn f(o) { let v = 1.0; match (o) { v => { this.x = v; } } } }",
            "} fn f(a) { a.x = 1; }",
            "} fn f(l: [A]) { l[0].x = 1; }",
            "} let a = new A(); a[\"x\"] = 1;",
            "} class B extends A { fn f() { this.x = \"s\"; } }",
            "} class B extends A { let x = 1; }",
            "} extend A { fn f() { this.x = 1; } }",
        ];
        for rest in other {
            assert_floats(&format!("{class}{rest}"), &["y"]);
        }
        // What depends on such a field goes with it.
        assert_floats(
            &format!("{class} fn f(v) {{ this.x = v; }} fn g() {{ this.y = this.x; }} }}"),
            &[],
        );
    }
}
