//! Generic functions in executables: one version for each concrete type.
//!
//! The function that the HIR has works for every type, so it takes its values
//! as words without static type. A call whose arguments have known types gets
//! a function of its own, where the type parameters are those types. The type
//! checker lets a body do nothing with a value of a type parameter that depends
//! on its type, so both do the same.

use super::*;
use std::cell::RefCell;

/// No program needs so many. A function that calls itself with a type made of
/// its own would never end.
const MAX_INSTANCES: usize = 256;

#[derive(Default)]
pub struct Generics {
    /// The generic functions that can have instances, by name.
    templates: HashMap<String, HirFunction>,
    instances: RefCell<Instances>,
}

#[derive(Default)]
struct Instances {
    known: HashSet<String>,
    /// Not lowered yet.
    waiting: Vec<HirFunction>,
}

/// A version of a generic function that a call can use.
pub(super) struct Instance {
    pub(super) name: String,
    pub(super) params: Vec<HirType>,
    pub(super) ret: Option<HirType>,
}

impl Generics {
    pub(super) fn new(functions: &[HirFunction]) -> Self {
        let templates = functions
            .iter()
            .filter(|function| is_template(function))
            .map(|function| (function.name.clone(), function.clone()))
            .collect();
        Self {
            templates,
            instances: RefCell::default(),
        }
    }

    pub(super) fn next(&self) -> Option<HirFunction> {
        self.instances.borrow_mut().waiting.pop()
    }

    /// The version of the generic function `name` for the types in `bound`.
    fn instance(&self, template: &HirFunction, bound: &Bound) -> Option<Instance> {
        let generic = template.generic.as_deref()?;
        let mut name = template.name.clone();
        for param in &generic.type_params {
            name.push_str("__of_");
            name.push_str(&type_label(bound.get(param)?)?);
        }
        let params: Vec<_> = generic
            .params
            .iter()
            .map(|ty| ty.as_ref().map(|ty| substitute(ty, bound)))
            .collect();
        let ret = generic.ret.as_ref().map(|ty| substitute(ty, bound));
        let mut instances = self.instances.borrow_mut();
        if !instances.known.contains(&name) {
            if instances.known.len() == MAX_INSTANCES {
                return None;
            }
            let mut function = template.clone();
            function.name = name.clone();
            function.is_exported = false;
            function.generic = None;
            for (param, ty) in function.params.iter_mut().zip(&params) {
                param.1 = ty.clone();
            }
            function.ret_type = ret.clone();
            let mut body = function.body.to_vec();
            body.iter_mut().for_each(|stmt| declare(stmt, bound));
            function.body = std::sync::Arc::new(body);
            instances.known.insert(name.clone());
            instances.waiting.push(function);
        }
        let params = params.into_iter().map(|ty| ty.unwrap_or(HirType::Unknown));
        Some(Instance {
            name,
            params: params.collect(),
            ret,
        })
    }
}

type Bound = HashMap<String, HirType>;

fn is_template(function: &HirFunction) -> bool {
    let Some(generic) = function.generic.as_deref() else {
        return false;
    };
    let is_plain = !function.is_async
        && !function.is_unsafe
        && function.decorators.is_empty()
        && function.params.len() == generic.params.len()
        && function
            .params
            .iter()
            .all(|(name, _, default)| default.is_none() && !name.starts_with("..."));
    if !is_plain || function.name == "main" {
        return false;
    }
    // Types are replaced in declarations only. A body that names a type
    // parameter anywhere else keeps the general version.
    let nothing: Bound = generic
        .type_params
        .iter()
        .map(|param| (param.clone(), HirType::Any))
        .collect();
    let mut body = function.body.to_vec();
    body.iter_mut().for_each(|stmt| declare(stmt, &nothing));
    let shown = format!("{body:?}");
    let mut words = shown.split(|c: char| !c.is_alphanumeric() && c != '_');
    !words.any(|word| generic.type_params.iter().any(|param| param == word))
}

/// Replace the type parameters in the declarations of `stmt`.
fn declare(stmt: &mut HirStmt, bound: &Bound) {
    match stmt {
        HirStmt::Let { ty: Some(ty), .. } => *ty = substitute(ty, bound),
        HirStmt::If {
            then_branch,
            else_branch,
            ..
        } => {
            declare(then_branch, bound);
            if let Some(stmt) = else_branch {
                declare(stmt, bound);
            }
        }
        HirStmt::While { body, .. } | HirStmt::ForIn { body, .. } => declare(body, bound),
        HirStmt::Block(stmts) => stmts.iter_mut().for_each(|stmt| declare(stmt, bound)),
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            declare(try_block, bound);
            declare(catch_block, bound);
        }
        _ => {}
    }
}

fn substitute(ty: &HirType, bound: &Bound) -> HirType {
    match ty {
        HirType::Class(name) => bound.get(name).cloned().unwrap_or_else(|| ty.clone()),
        HirType::Array(element, kind) => {
            HirType::Array(Box::new(substitute(element, bound)), kind.clone())
        }
        _ => ty.clone(),
    }
}

/// How a type is called in the name of an instance. `None` for a type that has
/// no version of its own.
fn type_label(ty: &HirType) -> Option<String> {
    Some(match ty {
        HirType::Int => "int".to_string(),
        HirType::I64 => "i64".to_string(),
        HirType::Float | HirType::F64 => "f64".to_string(),
        HirType::Bool => "bool".to_string(),
        HirType::String => "string".to_string(),
        HirType::Array(element, _) => format!("array_{}", type_label(element)?),
        _ => return None,
    })
}

/// Find what the type parameters in `ty` are if a value has the type `actual`.
/// False if they cannot be one type each.
fn bind(ty: &HirType, actual: Option<&HirType>, params: &[String], bound: &mut Bound) -> bool {
    match (ty, actual) {
        (HirType::Class(name), actual) if params.contains(name) => {
            let actual = match actual {
                Some(HirType::Float) => HirType::F64,
                Some(ty) if type_label(ty).is_some() => ty.clone(),
                _ => return false,
            };
            match bound.get(name) {
                None => {
                    bound.insert(name.clone(), actual);
                    true
                }
                // A literal takes the type of the other argument.
                Some(HirType::Int) if actual == HirType::I64 => {
                    bound.insert(name.clone(), actual);
                    true
                }
                Some(HirType::I64) if actual == HirType::Int => true,
                Some(known) => *known == actual,
            }
        }
        (HirType::Array(element, _), Some(HirType::Array(actual, _))) => {
            bind(element, Some(actual), params, bound)
        }
        // Nothing here says what the element is.
        (HirType::Array(..), _) => !mentions(ty, params),
        _ => !mentions(ty, params),
    }
}

/// Whether a type parameter is somewhere in `ty`.
fn mentions(ty: &HirType, params: &[String]) -> bool {
    let shown = format!("{ty:?}");
    shown
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| params.iter().any(|param| param == word))
}

impl<'a> FunctionLoweringContext<'a> {
    /// The version of a generic function that `callee(args)` uses.
    pub(super) fn generic_instance(
        &self,
        callee: &HirExpr,
        args: &[HirExpr],
        type_args: &[String],
    ) -> Option<Instance> {
        let HirExpr::LoadVar(name) = callee else {
            return None;
        };
        let template = self.scope.generics.templates.get(name)?;
        let generic = template.generic.as_deref()?;
        if !self.counts_owners() || self.is_value_name(name) || args.len() != template.params.len()
        {
            return None;
        }
        let params = &generic.type_params;
        let mut bound = Bound::new();
        if type_args.is_empty() {
            for (arg, ty) in args.iter().zip(&generic.params) {
                if let Some(ty) = ty
                    && !bind(ty, self.infer_expr_type(arg).as_ref(), params, &mut bound)
                {
                    return None;
                }
            }
        } else if type_args.len() == params.len() {
            for (param, ty) in params.iter().zip(type_args) {
                let ty = crate::parsing::hir_lower::type_from_annotation(ty);
                bound.insert(param.clone(), ty);
            }
        }
        // What is left without a type cannot be named.
        self.scope.generics.instance(template, &bound)
    }
}
