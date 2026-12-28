//! Constructors of classes that do not declare one.
//!
//! `new` runs the constructor of the class that the class extends then. The
//! backends look for a constructor of the class itself, so it gets one that
//! passes its arguments on.

use crate::parsing::hir::{HirClass, HirExpr, HirMethod, HirModule, HirStmt};
use std::collections::HashMap;
use std::sync::Arc;

/// The name of every constructor after parsing.
pub(super) const CONSTRUCTOR: &str = "__ctor__";

fn constructor(class: &HirClass) -> Option<&HirMethod> {
    class.methods.iter().find(|m| m.name == CONSTRUCTOR)
}

pub(super) fn add(module: &mut HirModule) {
    let nested = module.statements.iter_mut().filter_map(|s| match s {
        HirStmt::ClassDef(class) => Some(class),
        _ => None,
    });
    let mut classes: Vec<_> = module.classes.iter_mut().chain(nested).collect();
    let by_name = classes.iter().enumerate();
    let by_name: HashMap<_, _> = by_name.map(|(i, class)| (class.name.clone(), i)).collect();
    let parent = |class: &HirClass| by_name.get(class.extends.as_ref()?).copied();
    for i in 0..classes.len() {
        // The classes without a constructor up to one that has it.
        let mut without = Vec::new();
        let mut at = Some(i);
        while let Some(class) = at.filter(|class| !without.contains(class))
            && constructor(classes[class]).is_none()
        {
            without.push(class);
            at = parent(classes[class]);
        }
        let Some(inherited) = at.and_then(|class| constructor(classes[class])).cloned() else {
            continue;
        };
        let forwarded = HirMethod {
            body: Arc::new(vec![HirStmt::Expr(forward(&inherited))]),
            ..inherited
        };
        for class in without {
            classes[class].methods.push(forwarded.clone());
        }
    }
}

/// `super(...)` with the parameters of `constructor`.
fn forward(constructor: &HirMethod) -> HirExpr {
    let args = constructor.params.iter().map(|(name, _)| {
        let value = |name: &str| HirExpr::LoadVar(name.to_string());
        match name.strip_prefix("...") {
            Some(rest) => HirExpr::Spread(Box::new(value(rest))),
            None => value(name),
        }
    });
    let callee = Box::new(HirExpr::LoadVar("super".to_string()));
    HirExpr::Call(callee, args.collect(), Vec::new())
}
