//! Drop Insertion
//!
//! Inserts explicit drop calls for values that need cleanup:
//! 1. On re-assignment of an already-initialized owned local.
//! 2. At function exit (`MirTerminator::Return`), dropping all live owned locals
//!    in reverse initialization order (LIFO), excluding the returned value and
//!    caller-owned parameters.
//! 3. Partial field moves: track `MirProjection::Field` moves and emit
//!    `DropField` as **moved-out bookkeeping** (not a free). Residual
//!    `Drop(local)` still releases the aggregate; VIR must not turn
//!    `DropField` into a second whole-local Drop.

use super::{
    DropFlags, LocalId, MirBlock, MirFunction, MirLocal, MirModule, MirOperand, MirPlace,
    MirProjection, MirRvalue, MirStatement, MirTerminator, OwnershipKind,
};
use std::collections::{HashMap, HashSet};

/// Drop insertion pass
pub struct DropInsertion;

impl DropInsertion {
    /// Collect ownership transfers in evaluation order, including aggregate
    /// construction and non-Use expressions.
    fn moved_places(value: &MirRvalue) -> Vec<&MirPlace> {
        fn add<'a>(operand: &'a MirOperand, places: &mut Vec<&'a MirPlace>) {
            if let MirOperand::Move(place) = operand {
                places.push(place);
            }
        }
        let mut places = Vec::new();
        match value {
            MirRvalue::Use(op) | MirRvalue::UnaryOp(_, op) | MirRvalue::Cast(op, _) => {
                add(op, &mut places)
            }
            MirRvalue::BinaryOp(_, a, b) => {
                add(a, &mut places);
                add(b, &mut places);
            }
            MirRvalue::Aggregate(_, operands) => {
                for op in operands {
                    add(op, &mut places);
                }
            }
            _ => {}
        }
        places
    }

    /// Insert drops for a module
    pub fn insert_drops(module: &mut MirModule) -> Result<(), String> {
        for func in &mut module.functions {
            Self::insert_drops_function(func)?;
        }
        Ok(())
    }

    /// Insert drops for a function
    fn insert_drops_function(func: &mut MirFunction) -> Result<(), String> {
        // Collect caller-borrowed parameter local IDs so they are NEVER dropped
        let borrowed_params: HashSet<LocalId> = func
            .params
            .iter()
            .enumerate()
            .filter_map(|(idx, p)| {
                if p.ownership == OwnershipKind::Borrowed
                    || p.ownership == OwnershipKind::BorrowedMut
                {
                    Some(idx as LocalId)
                } else {
                    None
                }
            })
            .collect();

        let incoming = Self::initialized_at_entry(func);
        let incoming_fields = Self::moved_fields_at_entry(func);
        for block in &mut func.body {
            let Some(initialized) = incoming.get(&block.id) else {
                continue;
            };
            Self::insert_drops_block(
                block,
                &func.locals,
                &borrowed_params,
                initialized.clone(),
                incoming_fields.get(&block.id).cloned().unwrap_or_default(),
            )?;
        }
        Ok(())
    }

    /// Track projections that are moved on every path into a block.  The
    /// intersection is intentional: a static cleanup may omit a field only
    /// when it is definitely absent on all incoming paths.  Path-specific
    /// flags remain represented by `DropField` on the originating path.
    fn moved_fields_at_entry(
        func: &MirFunction,
    ) -> HashMap<super::BlockId, HashMap<LocalId, HashSet<usize>>> {
        let Some(entry) = func.body.first() else {
            return HashMap::new();
        };
        let mut incoming: HashMap<super::BlockId, HashMap<LocalId, HashSet<usize>>> =
            HashMap::from([(entry.id, HashMap::new())]);
        let mut pending = vec![entry.id];
        while let Some(id) = pending.pop() {
            let Some(block) = func.body.iter().find(|b| b.id == id) else {
                continue;
            };
            let mut state = incoming.get(&id).cloned().unwrap_or_default();
            for stmt in &block.statements {
                match stmt {
                    MirStatement::Assign(dest, value) => {
                        state.remove(dest);
                        for place in Self::moved_places(value) {
                            if let Some(MirProjection::Field(field)) = place.projection.first() {
                                state.entry(place.local).or_default().insert(*field);
                            } else if place.projection.is_empty() {
                                state.remove(&place.local);
                            }
                        }
                    }
                    MirStatement::StorageDead(local)
                    | MirStatement::Drop(local)
                    | MirStatement::ArcDrop(local) => {
                        state.remove(local);
                    }
                    MirStatement::DropField { local, field } => {
                        state.entry(*local).or_default().insert(*field);
                    }
                    _ => {}
                }
            }
            let mut edges = Vec::new();
            match &block.terminator {
                MirTerminator::Goto(target) => edges.push(*target),
                MirTerminator::SwitchInt {
                    targets, otherwise, ..
                } => {
                    edges.extend(targets.iter().map(|(_, t)| *t));
                    edges.push(*otherwise);
                }
                MirTerminator::Call {
                    destination,
                    cleanup,
                    ..
                } => {
                    if let Some((_, target)) = destination {
                        edges.push(*target);
                    }
                    if let Some(target) = cleanup {
                        edges.push(*target);
                    }
                }
                _ => {}
            }
            for target in edges {
                match incoming.entry(target) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(state.clone());
                        pending.push(target);
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        let previous = slot.get_mut();
                        let keys: Vec<_> = previous.keys().copied().collect();
                        let mut changed = false;
                        for local in keys {
                            if let Some(fields) = previous.get_mut(&local) {
                                let before = fields.len();
                                if let Some(next) = state.get(&local) {
                                    fields.retain(|f| next.contains(f));
                                } else {
                                    fields.clear();
                                }
                                changed |= before != fields.len();
                            }
                        }
                        if changed {
                            pending.push(target);
                        }
                    }
                }
            }
        }
        incoming
    }

    /// Definite initialization is the intersection of reachable predecessors.
    /// This never licenses a drop of a value initialized on only some paths.
    fn initialized_at_entry(func: &MirFunction) -> HashMap<super::BlockId, HashSet<LocalId>> {
        let Some(entry) = func.body.first() else {
            return HashMap::new();
        };
        let mut incoming = HashMap::from([(
            entry.id,
            (0..func.params.len() as LocalId).collect::<HashSet<_>>(),
        )]);
        let mut pending = vec![entry.id];
        while let Some(id) = pending.pop() {
            let Some(block) = func.body.iter().find(|b| b.id == id) else {
                continue;
            };
            let mut state = incoming[&id].clone();
            for stmt in &block.statements {
                Self::transfer_initialization(stmt, &mut state);
            }
            let mut edges = Vec::new();
            match &block.terminator {
                MirTerminator::Goto(target) => edges.push((*target, state)),
                MirTerminator::SwitchInt {
                    targets, otherwise, ..
                } => {
                    edges.extend(targets.iter().map(|(_, target)| (*target, state.clone())));
                    edges.push((*otherwise, state));
                }
                MirTerminator::Call {
                    func,
                    args,
                    destination,
                    cleanup,
                } => {
                    for operand in std::iter::once(func).chain(args) {
                        Self::consume_operand(operand, &mut state);
                    }
                    if let Some(target) = cleanup {
                        edges.push((*target, state.clone()));
                    }
                    if let Some((place, target)) = destination {
                        if place.projection.is_empty() {
                            state.insert(place.local);
                        }
                        edges.push((*target, state));
                    }
                }
                MirTerminator::Drop {
                    place,
                    target,
                    unwind,
                } => {
                    if place.projection.is_empty() {
                        state.remove(&place.local);
                    }
                    if let Some(unwind) = unwind {
                        edges.push((*unwind, state.clone()));
                    }
                    edges.push((*target, state));
                }
                _ => {}
            }
            for (target, state) in edges {
                match incoming.entry(target) {
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(state);
                        pending.push(target);
                    }
                    std::collections::hash_map::Entry::Occupied(mut slot) => {
                        let previous = slot.get_mut();
                        let length = previous.len();
                        previous.retain(|local| state.contains(local));
                        if previous.len() != length {
                            pending.push(target);
                        }
                    }
                }
            }
        }
        incoming
    }

    fn consume_operand(operand: &MirOperand, state: &mut HashSet<LocalId>) {
        if let MirOperand::Move(place) = operand {
            if place.projection.is_empty() {
                state.remove(&place.local);
            }
        }
    }

    fn transfer_initialization(stmt: &MirStatement, state: &mut HashSet<LocalId>) {
        match stmt {
            MirStatement::Assign(dest, value) => {
                for place in Self::moved_places(value) {
                    if place.projection.is_empty() {
                        state.remove(&place.local);
                    }
                }
                state.insert(*dest);
            }
            MirStatement::Call { dest, func, args } => {
                for operand in std::iter::once(func).chain(args) {
                    Self::consume_operand(operand, state);
                }
                state.insert(*dest);
            }
            MirStatement::StorageLive(local)
            | MirStatement::StorageDead(local)
            | MirStatement::Drop(local)
            | MirStatement::ArcDrop(local) => {
                state.remove(local);
            }
            MirStatement::ArcClone(dest, _) => {
                state.insert(*dest);
            }
            _ => {}
        }
    }

    fn record_drop_flags(
        local: LocalId,
        rvalue: &MirRvalue,
        drop_flags: &mut HashMap<LocalId, DropFlags>,
    ) {
        match rvalue {
            MirRvalue::Aggregate(_, operands) => {
                let mut flags = DropFlags::new(operands.len());
                for (idx, _) in operands.iter().enumerate() {
                    flags.initialize(idx);
                }
                drop_flags.insert(local, flags);
            }
            MirRvalue::Use(MirOperand::Move(place) | MirOperand::Copy(place)) => {
                if let Some(MirProjection::Field(field)) = place.projection.first() {
                    let flags = drop_flags
                        .entry(place.local)
                        .or_insert_with(|| DropFlags::new(field.saturating_add(1)));
                    if flags.len() <= *field {
                        let mut next = DropFlags::new(field + 1);
                        for idx in flags.initialized_fields() {
                            next.initialize(idx);
                        }
                        *flags = next;
                    }
                    flags.move_out(*field);
                }
            }
            _ => {}
        }
    }

    fn emit_flagged_drop(
        local: LocalId,
        moved_fields: Option<&HashSet<usize>>,
        flags: Option<&mut DropFlags>,
        new_statements: &mut Vec<MirStatement>,
    ) {
        let mut fields: HashSet<usize> = moved_fields.cloned().unwrap_or_default();
        if let Some(flags) = flags {
            // Only initialized fields are eligible for destruction. Moved-out
            // fields stay as bookkeeping DropField markers; remaining initialized
            // fields are consumed exactly once in reverse declaration order.
            for field in flags.take_initialized_lifo() {
                fields.insert(field);
            }
        }
        let mut ordered: Vec<_> = fields.into_iter().collect();
        ordered.sort_unstable();
        ordered.reverse();
        for field in ordered {
            new_statements.push(MirStatement::DropField { local, field });
        }
        new_statements.push(MirStatement::Drop(local));
    }

    fn needs_cleanup(local: &MirLocal) -> bool {
        matches!(
            local.ownership,
            OwnershipKind::Owned | OwnershipKind::Shared
        ) && local.ty.needs_drop()
    }

    /// Insert drops for a block
    fn insert_drops_block(
        block: &mut MirBlock,
        locals: &[MirLocal],
        borrowed_params: &HashSet<LocalId>,
        mut assigned_in_block: HashSet<LocalId>,
        initial_moved_fields: HashMap<LocalId, HashSet<usize>>,
    ) -> Result<(), String> {
        let mut new_statements = Vec::new();
        let mut moved_fields = initial_moved_fields;
        let mut drop_flags: HashMap<LocalId, DropFlags> = HashMap::new();

        for stmt in &block.statements {
            match stmt {
                MirStatement::Assign(local, rvalue) => {
                    if assigned_in_block.contains(local)
                        && matches!(rvalue, MirRvalue::Use(MirOperand::Copy(place))
                        if place.local == *local && place.projection.is_empty())
                    {
                        new_statements.push(stmt.clone());
                        continue;
                    }
                    // A whole-value move clears the source's drop obligation.
                    // A self move transfers it back to the same destination.
                    let moved_places = Self::moved_places(rvalue);
                    let self_move = moved_places
                        .iter()
                        .any(|p| p.local == *local && p.projection.is_empty());
                    for place in &moved_places {
                        if place.projection.is_empty() && place.local != *local {
                            assigned_in_block.remove(&place.local);
                            moved_fields.remove(&place.local);
                        }
                    }
                    // If this local was already assigned earlier in the block,
                    // drop the previous value before overwriting it.
                    if assigned_in_block.contains(local)
                        && !borrowed_params.contains(local)
                        && !self_move
                    {
                        if let Some(local_info) = locals.get(*local as usize) {
                            if Self::needs_cleanup(local_info) {
                                // Record which fields were already moved out
                                // (bookkeeping). Do not free those fields here.
                                Self::emit_flagged_drop(
                                    *local,
                                    moved_fields.get(local),
                                    drop_flags.get_mut(local),
                                    &mut new_statements,
                                );
                                moved_fields.remove(local);
                                drop_flags.remove(local);
                            }
                        }
                    }
                    // Field moves belong to the old value until an overwrite
                    // has been processed. A new whole value has no moved fields.
                    moved_fields.remove(local);
                    for place in &moved_places {
                        if let Some(MirProjection::Field(field)) = place.projection.first() {
                            moved_fields.entry(place.local).or_default().insert(*field);
                        }
                    }
                    assigned_in_block.insert(*local);
                    new_statements.push(stmt.clone());
                    Self::record_drop_flags(*local, rvalue, &mut drop_flags);
                }
                MirStatement::StorageDead(local) => {
                    // When a local's storage dies, drop it if owned
                    if assigned_in_block.contains(local) && !borrowed_params.contains(local) {
                        if let Some(local_info) = locals.get(*local as usize) {
                            if Self::needs_cleanup(local_info) {
                                Self::emit_flagged_drop(
                                    *local,
                                    moved_fields.get(local),
                                    drop_flags.get_mut(local),
                                    &mut new_statements,
                                );
                                moved_fields.remove(local);
                                drop_flags.remove(local);
                            }
                        }
                    }
                    assigned_in_block.remove(local);
                    moved_fields.remove(local);
                    new_statements.push(stmt.clone());
                }
                _ => {
                    Self::transfer_initialization(stmt, &mut assigned_in_block);
                    new_statements.push(stmt.clone());
                }
            }
        }

        // At function return, drop all initialized owned locals in LIFO order,
        // excluding the returned local (if any) and borrowed parameters.
        if let MirTerminator::Return(ref ret_op) = block.terminator {
            let ret_local = match ret_op {
                Some(MirOperand::Move(MirPlace { local, .. }))
                | Some(MirOperand::Copy(MirPlace { local, .. })) => Some(*local),
                _ => None,
            };

            // Drop in reverse allocation order (LIFO)
            for (idx, local_info) in locals.iter().enumerate().rev() {
                let local_id = idx as LocalId;
                if Some(local_id) == ret_local {
                    continue; // Do not drop returned value
                }
                if borrowed_params.contains(&local_id) {
                    continue; // Caller owns parameters
                }
                if Self::needs_cleanup(local_info) {
                    // Only drop if it was assigned/initialized
                    if assigned_in_block.contains(&local_id) {
                        Self::emit_flagged_drop(
                            local_id,
                            moved_fields.get(&local_id),
                            drop_flags.get_mut(&local_id),
                            &mut new_statements,
                        );
                    }
                }
            }
        }

        block.statements = new_statements;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::mir::{MirBlock, MirFunction, MirLocal, MirType, OwnershipGraph, OwnershipKind};

    #[test]
    fn initialized_arc_survives_branch_and_releases_on_return() {
        let local = MirLocal {
            name: Some("shared".into()),
            ty: MirType::Arc(Box::new(MirType::I64)),
            ownership: OwnershipKind::Shared,
        };
        let mut func = MirFunction {
            name: "branch".into(),
            params: vec![],
            return_type: MirType::Unit,
            locals: vec![local],
            body: vec![
                MirBlock {
                    id: 0,
                    statements: vec![MirStatement::Assign(
                        0,
                        MirRvalue::Use(MirOperand::Constant(super::super::MirConstant::Null)),
                    )],
                    terminator: MirTerminator::SwitchInt {
                        discriminant: MirOperand::Constant(super::super::MirConstant::Bool(true)),
                        targets: vec![(1, 1)],
                        otherwise: 2,
                    },
                },
                MirBlock {
                    id: 1,
                    statements: vec![],
                    terminator: MirTerminator::Goto(3),
                },
                MirBlock {
                    id: 2,
                    statements: vec![],
                    terminator: MirTerminator::Goto(3),
                },
                MirBlock {
                    id: 3,
                    statements: vec![],
                    terminator: MirTerminator::Return(None),
                },
            ],
            captures: vec![],
            is_async: false,
            ownership: OwnershipGraph::new(),
        };
        DropInsertion::insert_drops_function(&mut func).unwrap();
        let mut module = MirModule {
            name: "module".into(),
            functions: vec![func],
            globals: vec![],
            types: vec![],
            ownership: OwnershipGraph::new(),
        };
        super::super::ArcInsertion::insert_arc_ops(&mut module).unwrap();
        let body = &module.functions[0].body;
        for block in &body[..3] {
            assert!(
                !block
                    .statements
                    .iter()
                    .any(|stmt| matches!(stmt, MirStatement::ArcDrop(_)))
            );
        }
        assert!(matches!(
            body[3].statements.as_slice(),
            [MirStatement::ArcDrop(0)]
        ));
    }

    #[test]
    fn generated_move_chains_drop_only_the_final_owner() {
        for length in 1..64u32 {
            let locals = (0..length)
                .map(|i| MirLocal {
                    name: Some(format!("v{i}")),
                    ty: MirType::Struct("S".into()),
                    ownership: OwnershipKind::Owned,
                })
                .collect();
            let mut statements = vec![MirStatement::Assign(
                0,
                MirRvalue::Use(MirOperand::Constant(super::super::MirConstant::Null)),
            )];
            for i in 1..length {
                statements.push(MirStatement::Assign(
                    i,
                    MirRvalue::Use(MirOperand::Move(MirPlace {
                        local: i - 1,
                        projection: vec![],
                    })),
                ));
            }
            let mut func = MirFunction {
                name: "chain".into(),
                params: vec![],
                return_type: MirType::Unit,
                locals,
                body: vec![MirBlock {
                    id: 0,
                    statements,
                    terminator: MirTerminator::Return(None),
                }],
                captures: vec![],
                is_async: false,
                ownership: OwnershipGraph::new(),
            };
            DropInsertion::insert_drops_function(&mut func).unwrap();
            let drops: Vec<_> = func.body[0]
                .statements
                .iter()
                .filter_map(|s| match s {
                    MirStatement::Drop(local) => Some(*local),
                    _ => None,
                })
                .collect();
            assert_eq!(drops, vec![length - 1], "chain length {length}");
        }
    }

    #[test]
    fn field_move_emits_moved_out_drop_field_then_residual_drop() {
        let mut func = MirFunction {
            name: "f".into(),
            params: vec![],
            return_type: MirType::Unit,
            locals: vec![MirLocal {
                name: Some("s".into()),
                ty: MirType::Struct("S".into()),
                ownership: OwnershipKind::Owned,
            }],
            body: vec![MirBlock {
                id: 0,
                statements: vec![
                    MirStatement::Assign(
                        0,
                        MirRvalue::Use(MirOperand::Copy(MirPlace {
                            local: 0,
                            projection: vec![],
                        })),
                    ),
                    MirStatement::Assign(
                        0,
                        MirRvalue::Use(MirOperand::Move(MirPlace {
                            local: 0,
                            projection: vec![MirProjection::Field(2)],
                        })),
                    ),
                ],
                terminator: MirTerminator::Return(None),
            }],
            captures: vec![],
            is_async: false,
            ownership: OwnershipGraph::new(),
        };
        DropInsertion::insert_drops_function(&mut func).expect("insert");
        let stmts = &func.body[0].statements;
        assert!(
            stmts
                .iter()
                .any(|s| matches!(s, MirStatement::DropField { local: 0, field: 2 })),
            "expected DropField for moved field; stmts={stmts:?}"
        );
        assert!(
            stmts.iter().any(|s| matches!(s, MirStatement::Drop(0))),
            "expected residual Drop; stmts={stmts:?}"
        );
    }
}
