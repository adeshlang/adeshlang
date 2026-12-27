//! Several methods or constructors of a class with one name.
//!
//! The number of arguments of a call selects one, so each needs a number of
//! its own:
//!
//! - Of the methods, the one with the most parameters keeps the name. The
//!   others get the names that `missing_arguments` gives to the versions of a
//!   method for calls with fewer arguments. It then calls them by these names,
//!   and an object of a class that extends the class finds its own.
//! - A class has one constructor in compiled code. It gets the number of
//!   arguments as its first parameter, and runs the body that belongs to it.
//!
//! Methods with parameters of different types but as many of them stay as they
//! are, and the backends report them as an error.

use crate::parsing::hir::{BinOp, HirClass, HirExpr, HirLiteral, HirMethod, HirModule, HirStmt};
use crate::parsing::inherited_constructors::CONSTRUCTOR;
use crate::parsing::missing_arguments::{parameters, short_body, short_name};
use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::sync::Arc;

/// The first parameter of a constructor that stands for several. No name in a
/// program looks like that.
pub(super) const COUNT: &str = "count$";

/// Give the overloads of each class names of their own. Returns the names of
/// the methods that have some.
pub(super) fn separate(module: &mut HirModule) -> HashSet<String> {
    let nested = module.statements.iter_mut().filter_map(|s| match s {
        HirStmt::ClassDef(class) => Some(class),
        _ => None,
    });
    let mut names = HashSet::new();
    for class in module.classes.iter_mut().chain(nested) {
        separate_methods(&mut class.methods, &mut names);
        separate_methods(&mut class.static_methods, &mut names);
        merge_constructors(class);
    }
    names
}

/// How many arguments a call of `method` can have. `None` if there is no limit.
fn counts(method: &HirMethod) -> Option<RangeInclusive<usize>> {
    if method
        .params
        .iter()
        .any(|(name, _)| name.starts_with("..."))
    {
        return None;
    }
    let all = method.params.len();
    let has_default = |i: &usize| method.defaults.get(*i).is_some_and(Option::is_some);
    let optional = (0..all).rev().take_while(has_default).count();
    Some(all - optional..=all)
}

/// The places of the methods called `name`, the one with the most parameters
/// first. `None` if there is one at most, or if a number of arguments fits two.
fn overloads(methods: &[HirMethod], name: &str) -> Option<Vec<usize>> {
    let places = methods.iter().enumerate().filter(|(_, m)| m.name == name);
    let mut places: Vec<_> = places.map(|(i, _)| i).collect();
    if places.len() < 2 {
        return None;
    }
    let mut taken = HashSet::new();
    for &i in &places {
        if !counts(&methods[i])?.all(|count| taken.insert(count)) {
            return None;
        }
    }
    places.sort_by_key(|&i| std::cmp::Reverse(methods[i].params.len()));
    Some(places)
}

fn separate_methods(methods: &mut Vec<HirMethod>, names: &mut HashSet<String>) {
    let all: HashSet<_> = methods.iter().map(|m| m.name.clone()).collect();
    for name in all.into_iter().filter(|name| name != CONSTRUCTOR) {
        let Some(places) = overloads(methods, &name) else {
            continue;
        };
        let mut added = Vec::new();
        for &i in &places[1..] {
            let method = &mut methods[i];
            let Some(counts) = counts(method) else {
                continue;
            };
            for count in counts.filter(|count| *count < method.params.len()) {
                let mut shorter = method.clone();
                shorter.name = short_name(&name, count);
                shorter.body = short_body(&parameters(method), count, &method.body);
                shorter.params.truncate(count);
                shorter.defaults.truncate(count);
                added.push(shorter);
            }
            method.name = short_name(&name, method.params.len());
        }
        // A number of arguments that fits none is an error, as far as the
        // longest one does not have default values for the rest.
        let longest = &methods[places[0]];
        let fits: HashSet<_> = places
            .iter()
            .filter_map(|&i| counts(&methods[i]))
            .flatten()
            .collect();
        for count in (0..longest.params.len()).filter(|count| !fits.contains(count)) {
            let mut wrong = longest.clone();
            wrong.name = short_name(&name, count);
            wrong.body = Arc::new(vec![no_overload(count.to_string())]);
            wrong.params.truncate(count);
            wrong.defaults.truncate(count);
            added.push(wrong);
        }
        methods.extend(added);
        names.insert(name);
    }
}

fn no_overload(count: String) -> HirStmt {
    let text = format!("No overload matches {count} arguments");
    HirStmt::Throw(HirExpr::Literal(HirLiteral::String(text)))
}

fn merge_constructors(class: &mut HirClass) {
    let Some(places) = overloads(&class.methods, CONSTRUCTOR) else {
        return;
    };
    let longest = class.methods[places[0]].params.len();
    let slot = |i: usize| format!("argument{i}$");
    let mut params = vec![(COUNT.to_string(), Some(crate::parsing::hir::HirType::Int))];
    for i in 0..longest {
        // A type that all of them have at this place, or none.
        let mut types = places
            .iter()
            .filter_map(|&at| class.methods[at].params.get(i).map(|(_, ty)| ty));
        let first = types.next().cloned().flatten();
        let ty = first.filter(|first| types.all(|ty| ty.as_ref() == Some(first)));
        params.push((slot(i), ty));
    }
    let mut body = no_overload("so many".to_string());
    for &at in &places {
        let method = &class.methods[at];
        for count in counts(method).into_iter().flatten() {
            let given = method.params[..count].iter().enumerate();
            let given = given.map(|(i, (name, ty))| HirStmt::Let {
                name: name.clone(),
                ty: ty.clone(),
                init: Some(HirExpr::LoadVar(slot(i))),
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            });
            let mut statements: Vec<_> = given.collect();
            let rest = short_body(&parameters(method), count, &method.body);
            // The body may declare a variable with the name of a parameter.
            statements.push(HirStmt::Block(rest.to_vec()));
            let is_it = HirExpr::BinaryOp(
                Box::new(HirExpr::LoadVar(COUNT.to_string())),
                BinOp::Eq,
                Box::new(HirExpr::Literal(HirLiteral::Int(count as i64))),
            );
            body = HirStmt::If {
                cond: is_it,
                then_branch: Box::new(HirStmt::Block(statements)),
                else_branch: Some(Box::new(body)),
            };
        }
    }
    let mut merged = class.methods[places[0]].clone();
    merged.defaults = vec![None; params.len()];
    merged.params = params;
    merged.body = Arc::new(vec![body]);
    class.methods.retain(|method| method.name != CONSTRUCTOR);
    class.methods.push(merged);
}
