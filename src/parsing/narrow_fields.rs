//! Checked integer fields, including the full signed and unsigned word widths.
//!
//! The interpreter checks a number stored in such a field against the class of
//! the instance at run time. Compiled engines use this table to do the same.

use super::kept_values::{children, expressions_of, statements_of};
use crate::parsing::hir::{HirClass, HirExpr, HirModule, HirStmt, HirType};
use adesh_runtime::words::kind;
use std::collections::{BTreeMap, HashMap, HashSet};

/// The narrow integer type that `annotation` names, as the interpreter reads
/// the declared type of a class field.
pub fn narrow_annotation(annotation: &str) -> Option<HirType> {
    Some(match annotation.trim().to_ascii_lowercase().as_str() {
        "i8" => HirType::I8,
        "i16" => HirType::I16,
        "i32" => HirType::I32,
        "i64" => HirType::I64,
        "u64" => HirType::U64,
        "u8" => HirType::U8,
        "u16" => HirType::U16,
        "u32" => HirType::U32,
        "i128" => HirType::I128,
        "u128" => HirType::U128,
        _ => return None,
    })
}

/// The [`kind`] of a narrow integer type.
pub fn narrow_kind(ty: &HirType) -> Option<u64> {
    Some(match ty {
        HirType::I8 => kind::I8,
        HirType::I16 => kind::I16,
        HirType::I32 => kind::I32,
        HirType::I64 => kind::I64,
        HirType::U64 => kind::U64,
        HirType::U8 => kind::U8,
        HirType::U16 => kind::U16,
        HirType::U32 => kind::U32,
        HirType::I128 => kind::I128,
        HirType::U128 => kind::U128,
        _ => return None,
    })
}

/// For each field name, the classes whose instances hold a narrow integer in
/// that field, with its [`kind`]. Inherited fields are included.
#[derive(Debug, Clone, Default)]
pub struct NarrowFields {
    fields: BTreeMap<String, BTreeMap<String, u64>>,
}

impl NarrowFields {
    pub fn of(module: &HirModule) -> Self {
        let mut classes: HashMap<&str, &HirClass> = HashMap::new();
        let mut pending: Vec<&HirClass> = module.classes.iter().collect();
        for statement in &module.statements {
            find_classes(statement, &mut pending);
        }
        for function in &module.functions {
            for statement in function.body.iter() {
                find_classes(statement, &mut pending);
            }
        }
        while let Some(class) = pending.pop() {
            if classes.insert(&class.name, class).is_some() {
                continue;
            }
            for method in class.methods.iter().chain(&class.static_methods) {
                for statement in method.body.iter() {
                    find_classes(statement, &mut pending);
                }
            }
        }

        let mut fields: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
        for (name, class) in &classes {
            let mut seen = HashSet::new();
            let mut next = Some(*class);
            // A class that extends itself is an error found elsewhere.
            for _ in 0..=classes.len() {
                let Some(class) = next else { break };
                for (field, _) in &class.fields {
                    if !seen.insert(field.as_str()) {
                        continue;
                    }
                    let narrow = class.narrow_fields.iter().find(|(n, _)| n == field);
                    if let Some(number) = narrow.and_then(|(_, ty)| narrow_kind(ty)) {
                        let owners = fields.entry(field.clone()).or_default();
                        owners.insert(name.to_string(), number);
                    }
                }
                next = class
                    .extends
                    .as_deref()
                    .and_then(|parent| classes.get(parent).copied());
            }
        }
        Self { fields }
    }

    /// The LIR bridge also dispatches struct stores through field_value.
    /// Keep struct tags separate from class names.
    pub fn include_structs(&mut self, module: &HirModule) {
        for item in &module.structs {
            let name = crate::parsing::hir_lower::clean_type_name(&item.name);
            for (field, ty) in &item.fields {
                if let Some(kind) = narrow_kind(ty) {
                    self.fields
                        .entry(field.clone())
                        .or_default()
                        .insert(format!("struct:{name}"), kind);
                }
            }
        }
    }

    /// The classes that declare `field` as a narrow integer.
    pub fn owners(&self, field: &str) -> Option<&BTreeMap<String, u64>> {
        self.fields.get(field)
    }

    /// The kind of `field` in instances of `class`.
    pub fn kind_in(&self, class: &str, field: &str) -> Option<u64> {
        self.fields.get(field)?.get(class).copied()
    }
}

fn find_classes<'a>(statement: &'a HirStmt, found: &mut Vec<&'a HirClass>) {
    match statement {
        HirStmt::ClassDef(class) => found.push(class),
        HirStmt::Extend { methods, .. } => {
            for method in methods {
                for inner in method.body.iter() {
                    find_classes(inner, found);
                }
            }
        }
        _ => {}
    }
    for inner in statements_of(statement) {
        find_classes(inner, found);
    }
    for expression in expressions_of(statement) {
        find_in_expression(expression, found);
    }
}

fn find_in_expression<'a>(expression: &'a HirExpr, found: &mut Vec<&'a HirClass>) {
    if let HirExpr::Lambda(_, body, _) = expression {
        for statement in body.iter() {
            find_classes(statement, found);
        }
    }
    for child in children(expression) {
        find_in_expression(child, found);
    }
}
