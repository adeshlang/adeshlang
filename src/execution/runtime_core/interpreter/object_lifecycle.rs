//! Interpreter-side class construction, constructor-failure cleanup, and
//! exactly-once destruction with derived-then-base destructor order.

use super::class_access::CONSTRUCTOR_SLOT;
use super::construction_helpers::err;
use crate::execution::runtime_core::interpreter_core::Interpreter;
use crate::parsing::ast::{UserClass, UserFn, UserInstance, Value};
use std::cell::Cell;

thread_local! {
    static RETAINED_LIFETIME: Cell<Option<u64>> = const { Cell::new(None) };
}

const BORROWED_RECEIVERS: &[&str] = &["this", "self", "super"];

pub fn retain_returned_instance(value: &Value) {
    if let Value::Instance(inst) = value {
        RETAINED_LIFETIME.with(|slot| slot.set(Some(inst.lifetime.id)));
    }
}

pub fn clear_retained_instance() {
    RETAINED_LIFETIME.with(|slot| slot.set(None));
}

fn retained_id() -> Option<u64> {
    RETAINED_LIFETIME.with(|slot| slot.get())
}

pub fn ordered_field_initializers(class: &UserClass) -> Vec<(String, crate::parsing::ast::Expr)> {
    let mut out = Vec::new();
    for name in class.declared_field_order() {
        if let Some(expr) = class.field_initializers.get(&name) {
            out.push((name, expr.clone()));
        }
    }
    out
}

fn own_drop_method(class: &UserClass) -> Option<UserFn> {
    class.methods.get("drop").and_then(|methods| {
        methods
            .iter()
            .find(|method| {
                method
                    .defining_class
                    .as_deref()
                    .map(|owner| owner == class.name)
                    .unwrap_or(true)
            })
            .cloned()
    })
}

fn destructor_classes(class: &UserClass) -> Vec<UserClass> {
    let mut classes = Vec::new();
    let mut current = Some(class.clone());
    let mut guard = 0;
    while let Some(cls) = current {
        current = cls.parent.as_deref().cloned();
        classes.push(cls);
        guard += 1;
        if guard > 256 {
            break;
        }
    }
    classes
}

impl Interpreter {
    pub(crate) fn construct_class_instance(
        &mut self,
        cls: UserClass,
        args: Vec<Value>,
        env: usize,
        loader: &mut super::module_loader::ModuleLoader,
    ) -> Result<Value, String> {
        if cls.is_abstract {
            return Err(err(format!(
                "Cannot instantiate abstract class '{}'",
                cls.name
            )));
        }
        for (name, fns) in &cls.methods {
            if !fns.is_empty() && fns.iter().all(|f| f.is_abstract) {
                return Err(err(format!(
                    "Cannot instantiate class '{}' because abstract method '{}' is not implemented",
                    cls.name, name
                )));
            }
        }

        let mut inst = UserInstance::allocate(cls);
        for (fname, init_expr) in ordered_field_initializers(&inst.class) {
            match self.eval_expr(&init_expr, env, loader) {
                Ok(val) => {
                    inst.set_field(&fname, val)?;
                }
                Err(error) => {
                    self.abort_construction(&inst)?;
                    return Err(error);
                }
            }
        }

        if let Some(ctors) = inst.class.methods.get(CONSTRUCTOR_SLOT).cloned() {
            if let Some(sel) = ctors
                .iter()
                .find(|c| c.matches_signature(args.len()))
                .or_else(|| ctors.first())
            {
                let selected = if ctors.len() > 1 {
                    super::class_access::select_best_overload(&ctors, &args).unwrap_or(sel.clone())
                } else {
                    sel.clone()
                };
                match self.call_user_function_with_this(
                    &selected,
                    args.clone(),
                    Value::Instance(inst.clone()),
                ) {
                    Ok((_ret, updated_inst)) => {
                        if let Value::Instance(up_inst) = updated_inst {
                            inst = up_inst;
                        }
                    }
                    Err(error) => {
                        self.abort_construction(&inst)?;
                        return Err(error);
                    }
                }
            }
        }

        if !args.is_empty()
            && inst.class_name.ends_with("Error")
            && inst.get_field("name").is_none()
        {
            let _ = inst.set_field("name", args[0].clone());
        }
        inst.lifetime.mark_construction_complete();
        if inst.layout.is_none() {
            self.auto_initialize_instance_layout(&mut inst);
        }
        Ok(Value::Instance(inst))
    }

    pub(crate) fn abort_construction(&mut self, inst: &UserInstance) -> Result<(), String> {
        // Incomplete construction never runs the failing class destructor.
        // Completed parent construction may still run base destructors.
        if inst.lifetime.parent_complete() {
            if let Some(parent) = inst.class.parent.as_deref() {
                self.run_destructor_chain(inst, parent)?;
            }
        }
        self.destroy_initialized_fields(inst);
        inst.lifetime.finish_destroy();
        Ok(())
    }

    pub(crate) fn destroy_instance(&mut self, inst: &UserInstance) -> Result<(), String> {
        if inst.class_name == "<no class>" || inst.lifetime.is_destroyed() {
            return Ok(());
        }
        if !inst.lifetime.begin_destroy() {
            return Ok(());
        }
        let destructor_result = if inst.lifetime.construction_complete() {
            self.run_destructor_chain(inst, inst.class.as_ref())
        } else if inst.lifetime.parent_complete() {
            if let Some(parent) = inst.class.parent.as_deref() {
                self.run_destructor_chain(inst, parent)
            } else {
                Ok(())
            }
        } else {
            Ok(())
        };
        self.destroy_initialized_fields(inst);
        inst.lifetime.finish_destroy();
        destructor_result
    }

    fn run_destructor_chain(
        &mut self,
        inst: &UserInstance,
        start: &UserClass,
    ) -> Result<(), String> {
        for class in destructor_classes(start) {
            if let Some(method) = own_drop_method(&class) {
                let _ = self.call_user_function_with_this(
                    &method,
                    Vec::new(),
                    Value::Instance(inst.clone()),
                )?;
            }
        }
        Ok(())
    }

    fn destroy_initialized_fields(&mut self, inst: &UserInstance) {
        for name in inst.lifetime.take_initialized_lifo_names() {
            let value = inst.get_field(&name);
            if let Ok(mut fields) = inst.fields.write() {
                fields.remove(&name);
            }
            self.destroy_owned_value(value);
        }
    }

    fn destroy_owned_value(&mut self, value: Option<Value>) {
        match value {
            Some(Value::Instance(child)) => {
                let _ = self.destroy_instance(&child);
            }
            Some(Value::Array(items)) | Some(Value::Tuple(items)) => {
                for item in items.into_iter().rev() {
                    self.destroy_owned_value(Some(item));
                }
            }
            Some(Value::Object(map)) => {
                let mut entries: Vec<_> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                for (_, item) in entries.into_iter().rev() {
                    self.destroy_owned_value(Some(item));
                }
            }
            _ => {}
        }
    }

    pub(crate) fn destroy_scope_instances(&mut self, idx: usize) {
        if idx >= self.envs.len() {
            return;
        }
        let retained = retained_id();
        let names: Vec<String> = self.envs[idx]
            .binding_order_snapshot()
            .into_iter()
            .rev()
            .collect();
        for name in names {
            if BORROWED_RECEIVERS.contains(&name.as_str()) {
                continue;
            }
            if let Some(tracker) = self.envs[idx].ownership.get(&name) {
                if tracker.is_moved() {
                    continue;
                }
            }
            let value = self.envs[idx].values.get(&name).cloned();
            if let Some(Value::Instance(inst)) = value {
                if retained == Some(inst.lifetime.id) {
                    continue;
                }
                let _ = self.destroy_instance(&inst);
            }
        }
        clear_retained_instance();
    }
}

/// Payload-only cleanup used when a language destructor cannot run.
pub fn destroy_payload_only(inst: &UserInstance) {
    if inst.lifetime.is_destroyed() || !inst.lifetime.begin_destroy() {
        return;
    }
    for name in inst.lifetime.take_initialized_lifo_names() {
        let value = inst.get_field(&name);
        if let Ok(mut fields) = inst.fields.write() {
            fields.remove(&name);
        }
        if let Some(Value::Instance(child)) = value {
            destroy_payload_only(&child);
        }
    }
    inst.lifetime.finish_destroy();
}
