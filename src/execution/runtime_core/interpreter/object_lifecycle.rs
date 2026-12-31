//! Interpreter-side class construction, constructor-failure cleanup, and
//! exactly-once destruction with derived-then-base destructor order.

use super::class_access::CONSTRUCTOR_SLOT;
use super::construction_helpers::err;
use crate::execution::runtime_core::flow::SharedArgs;
use crate::execution::runtime_core::interpreter_core::Interpreter;
use crate::parsing::ast::{UserClass, UserFn, UserInstance, Value};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;

thread_local! {
    static RETAINED_LIFETIMES: RefCell<HashSet<u64>> = RefCell::new(HashSet::new());
}

thread_local! {
    static HAS_DESTRUCTORS: Cell<bool> = const { Cell::new(false) };
}

/// Whether this thread made an instance whose class has a destructor. Without
/// one, a program cannot see when the instances in a container end.
pub fn has_destructors() -> bool {
    HAS_DESTRUCTORS.with(Cell::get)
}

const BORROWED_RECEIVERS: &[&str] = &["this", "self", "super"];

/// Keep every instance reachable from a value that is leaving its scope.
/// A bare instance return is not the only case: a returned object or array can
/// still hold instances that locals in the finishing scope also reference.
pub fn retain_returned_instance(value: &Value) {
    let mut ids = HashSet::new();
    collect_instance_ids(value, &mut ids, &mut HashSet::new(), &HashSet::new());
    if ids.is_empty() {
        return;
    }
    RETAINED_LIFETIMES.with(|slot| slot.borrow_mut().extend(ids));
}

pub fn clear_retained_instance() {
    RETAINED_LIFETIMES.with(|slot| slot.borrow_mut().clear());
}

fn retained_ids() -> HashSet<u64> {
    RETAINED_LIFETIMES.with(|slot| slot.borrow().clone())
}

fn collect_instance_ids(
    value: &Value,
    out: &mut HashSet<u64>,
    seen: &mut HashSet<u64>,
    exclude: &HashSet<u64>,
) {
    match value {
        Value::Instance(inst) => {
            let id = inst.lifetime.id;
            if exclude.contains(&id) || !seen.insert(id) {
                return;
            }
            out.insert(id);
            if let Ok(fields) = inst.fields.read() {
                for field in fields.values() {
                    collect_instance_ids(field, out, seen, exclude);
                }
            }
        }
        Value::Array(items) | Value::Tuple(items) | Value::Set(items) => {
            for item in items {
                collect_instance_ids(item, out, seen, exclude);
            }
        }
        Value::RawArray(_, items) => {
            for item in items {
                collect_instance_ids(item, out, seen, exclude);
            }
        }
        Value::DynArray(array) => {
            for item in &array.data {
                collect_instance_ids(item, out, seen, exclude);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                collect_instance_ids(item, out, seen, exclude);
            }
        }
        Value::Share(share) => {
            collect_instance_ids(&share.snapshot(), out, seen, exclude);
        }
        Value::Ref(inner, _) => collect_instance_ids(inner, out, seen, exclude),
        Value::BoundMethod(_, inst) | Value::Super(_, inst) => {
            collect_instance_ids(&Value::Instance((**inst).clone()), out, seen, exclude);
        }
        Value::BoundNative(_, inner) => collect_instance_ids(inner, out, seen, exclude),
        _ => {}
    }
}

/// The instances that `value` holds itself, not through another instance.
fn contained_instances(value: &Value, out: &mut Vec<UserInstance>) {
    match value {
        Value::Instance(instance) => out.push(instance.clone()),
        Value::Array(items)
        | Value::Tuple(items)
        | Value::Set(items)
        | Value::RawArray(_, items) => {
            items.iter().for_each(|item| contained_instances(item, out));
        }
        Value::DynArray(array) => {
            array
                .data
                .iter()
                .for_each(|item| contained_instances(item, out));
        }
        Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for (_, item) in entries {
                contained_instances(item, out);
            }
        }
        _ => {}
    }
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
        shared: SharedArgs,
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

        if !has_destructors()
            && destructor_classes(&cls)
                .iter()
                .any(|class| own_drop_method(class).is_some())
        {
            HAS_DESTRUCTORS.with(|flag| flag.set(true));
        }

        let mut inst = UserInstance::allocate(cls);
        for (fname, init_expr) in ordered_field_initializers(&inst.class) {
            match self.eval_expr(&init_expr, env, loader) {
                Ok(val) => {
                    crate::execution::runtime_core::interpreter::store_field(&inst, &fname, val)?;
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
                self.shared_args = shared;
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
        self.destroy_instance_excluding(inst, &HashSet::new())
    }

    fn destroy_instance_excluding(
        &mut self,
        inst: &UserInstance,
        exclude: &HashSet<u64>,
    ) -> Result<(), String> {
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
        let mut child_exclude = exclude.clone();
        child_exclude.insert(inst.lifetime.id);
        self.destroy_initialized_fields_excluding(inst, &child_exclude);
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
        self.destroy_initialized_fields_excluding(inst, &HashSet::new());
    }

    fn destroy_initialized_fields_excluding(
        &mut self,
        inst: &UserInstance,
        exclude: &HashSet<u64>,
    ) {
        for name in inst.lifetime.take_initialized_lifo_names() {
            let value = inst.get_field(&name);
            if let Ok(mut fields) = inst.fields.write() {
                fields.remove(&name);
            }
            self.destroy_owned_value_excluding(value, exclude);
        }
    }

    fn instance_referenced_elsewhere(
        &self,
        id: u64,
        skip_binding: Option<(usize, &str)>,
        exclude_instances: &HashSet<u64>,
    ) -> bool {
        if retained_ids().contains(&id) {
            return true;
        }
        if let Some(thrown) = self.thrown_value() {
            let mut ids = HashSet::new();
            collect_instance_ids(thrown, &mut ids, &mut HashSet::new(), exclude_instances);
            if ids.contains(&id) {
                return true;
            }
        }
        for (env_idx, env) in self.envs.iter().enumerate() {
            for (name, value) in &env.values {
                // Moving a catch variable into the nested handler leaves
                // its old slot populated for diagnostics. It no longer owns
                // the instance. Keep captured slots and borrowed receivers
                // conservative, and still check every other live alias.
                if matches!(value, Value::Instance(_))
                    && !env.is_captured
                    && !BORROWED_RECEIVERS.contains(&name.as_str())
                    && env
                        .ownership
                        .get(name)
                        .is_some_and(|owner| owner.is_moved())
                {
                    continue;
                }
                if let Some((skip_env, skip_name)) = skip_binding {
                    if env_idx == skip_env && name == skip_name {
                        continue;
                    }
                    // Other locals in the finishing scope are destroyed with it,
                    // so an alias among them is not a surviving reference.
                    // Borrowed receivers still belong to the caller.
                    if env_idx == skip_env && !BORROWED_RECEIVERS.contains(&name.as_str()) {
                        continue;
                    }
                }
                let mut ids = HashSet::new();
                collect_instance_ids(value, &mut ids, &mut HashSet::new(), exclude_instances);
                if ids.contains(&id) {
                    return true;
                }
            }
        }
        false
    }

    fn destroy_owned_value_excluding(&mut self, value: Option<Value>, exclude: &HashSet<u64>) {
        match value {
            Some(Value::Instance(child)) => {
                if self.instance_referenced_elsewhere(child.lifetime.id, None, exclude) {
                    return;
                }
                let _ = self.destroy_instance_excluding(&child, exclude);
            }
            Some(Value::Array(items)) | Some(Value::Tuple(items)) => {
                for item in items.into_iter().rev() {
                    self.destroy_owned_value_excluding(Some(item), exclude);
                }
            }
            Some(Value::Object(map)) => {
                let mut entries: Vec<_> = map.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                for (_, item) in entries.into_iter().rev() {
                    self.destroy_owned_value_excluding(Some(item), exclude);
                }
            }
            _ => {}
        }
    }

    /// The instances that something outside of the locals of scope `idx` holds.
    fn instances_held_outside(&self, idx: usize) -> HashSet<u64> {
        let mut held = retained_ids();
        let mut seen = HashSet::new();
        let none = HashSet::new();
        if let Some(thrown) = self.thrown_value() {
            collect_instance_ids(thrown, &mut held, &mut seen, &none);
        }
        for (env_idx, env) in self.envs.iter().enumerate() {
            for (name, value) in &env.values {
                let ends = env_idx == idx
                    && !BORROWED_RECEIVERS.contains(&name.as_str())
                    && (env.is_container(name) || matches!(value, Value::Instance(_)));
                if !ends {
                    collect_instance_ids(value, &mut held, &mut seen, &none);
                }
            }
        }
        held
    }

    /// Destroy the instances in a container that ends with scope `idx`, the
    /// last one first.
    fn destroy_contained_instances(&mut self, idx: usize, container: &Value) {
        let mut instances = Vec::new();
        contained_instances(container, &mut instances);
        if instances.is_empty() {
            return;
        }
        let mut held = self.instances_held_outside(idx);
        for instance in instances.into_iter().rev() {
            if held.contains(&instance.lifetime.id) || instance.lifetime.is_destroyed() {
                continue;
            }
            let mut reachable = HashSet::new();
            collect_instance_ids(
                &Value::Instance(instance.clone()),
                &mut reachable,
                &mut HashSet::new(),
                &HashSet::new(),
            );
            let _ = self.destroy_instance(&instance);
            // The destructor can have stored what it reached.
            if reachable.len() > 1 {
                held = self.instances_held_outside(idx);
            }
        }
    }

    pub(crate) fn discard_popped_instance(
        &mut self,
        instance: &UserInstance,
    ) -> Result<(), String> {
        if !self.instance_referenced_elsewhere(instance.lifetime.id, None, &HashSet::new()) {
            self.destroy_instance(instance)?;
        }
        Ok(())
    }

    pub(crate) fn destroy_scope_instances(&mut self, idx: usize) {
        if idx >= self.envs.len() {
            return;
        }
        let names: Vec<String> = self.envs[idx]
            .binding_order_snapshot()
            .into_iter()
            .rev()
            .collect();
        for name in names {
            if self.envs[idx].captured_names.as_ref().is_some_and(|names| {
                names.contains(&name)
                    || !matches!(self.envs[idx].values.get(&name), Some(Value::Instance(_)))
            }) {
                continue;
            }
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
                // Parameters, stored fields, and returned containers alias the
                // caller's instance. Destroy it only when this scope holds the
                // last surviving reference.
                if self.instance_referenced_elsewhere(
                    inst.lifetime.id,
                    Some((idx, name.as_str())),
                    &HashSet::new(),
                ) {
                    continue;
                }
                let _ = self.destroy_instance(&inst);
            } else if let Some(container) = value
                && self.envs[idx].is_container(&name)
            {
                self.destroy_contained_instances(idx, &container);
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
