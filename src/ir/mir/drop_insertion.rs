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
    LocalId, MirBlock, MirFunction, MirLocal, MirModule, MirOperand, MirPlace, MirProjection,
    MirRvalue, MirStatement, MirTerminator, OwnershipKind,
};
use std::collections::{HashMap, HashSet};

/// Drop insertion pass
pub struct DropInsertion;

impl DropInsertion {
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

        for block in &mut func.body {
            Self::insert_drops_block(block, &func.locals, &borrowed_params)?;
        }
        Ok(())
    }

    fn record_field_move(rvalue: &MirRvalue, moved_fields: &mut HashMap<LocalId, HashSet<usize>>) {
        let MirRvalue::Use(MirOperand::Move(MirPlace { local, projection })) = rvalue else {
            return;
        };
        for proj in projection {
            if let MirProjection::Field(idx) = proj {
                moved_fields.entry(*local).or_default().insert(*idx);
            }
        }
    }

    /// Insert drops for a block
    fn insert_drops_block(
        block: &mut MirBlock,
        locals: &[MirLocal],
        borrowed_params: &HashSet<LocalId>,
    ) -> Result<(), String> {
        let mut new_statements = Vec::new();
        let mut assigned_in_block = HashSet::new();
        let mut moved_fields: HashMap<LocalId, HashSet<usize>> = HashMap::new();

        for stmt in &block.statements {
            match stmt {
                MirStatement::Assign(local, rvalue) => {
                    Self::record_field_move(rvalue, &mut moved_fields);
                    // If this local was already assigned earlier in the block,
                    // drop the previous value before overwriting it.
                    if assigned_in_block.contains(local) && !borrowed_params.contains(local) {
                        if let Some(local_info) = locals.get(*local as usize) {
                            if local_info.ownership == OwnershipKind::Owned
                                && local_info.ty.needs_drop()
                            {
                                // Record which fields were already moved out
                                // (bookkeeping). Do not free those fields here.
                                if let Some(fields) = moved_fields.get(local) {
                                    let mut ordered: Vec<_> = fields.iter().copied().collect();
                                    ordered.sort_unstable();
                                    for field in ordered {
                                        new_statements.push(MirStatement::DropField {
                                            local: *local,
                                            field,
                                        });
                                    }
                                }
                                // Residual aggregate drop (runtime drops remaining).
                                new_statements.push(MirStatement::Drop(*local));
                                moved_fields.remove(local);
                            }
                        }
                    }
                    assigned_in_block.insert(*local);
                    new_statements.push(stmt.clone());
                }
                MirStatement::StorageDead(local) => {
                    // When a local's storage dies, drop it if owned
                    if !borrowed_params.contains(local) {
                        if let Some(local_info) = locals.get(*local as usize) {
                            if local_info.ownership == OwnershipKind::Owned
                                && local_info.ty.needs_drop()
                            {
                                if let Some(fields) = moved_fields.get(local) {
                                    let mut ordered: Vec<_> = fields.iter().copied().collect();
                                    ordered.sort_unstable();
                                    for field in ordered {
                                        new_statements.push(MirStatement::DropField {
                                            local: *local,
                                            field,
                                        });
                                    }
                                }
                                new_statements.push(MirStatement::Drop(*local));
                                moved_fields.remove(local);
                            }
                        }
                    }
                    new_statements.push(stmt.clone());
                }
                _ => {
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
                if local_info.ownership == OwnershipKind::Owned && local_info.ty.needs_drop() {
                    // Only drop if it was assigned/initialized
                    if assigned_in_block.contains(&local_id) {
                        if let Some(fields) = moved_fields.get(&local_id) {
                            let mut ordered: Vec<_> = fields.iter().copied().collect();
                            ordered.sort_unstable();
                            for field in ordered {
                                new_statements.push(MirStatement::DropField {
                                    local: local_id,
                                    field,
                                });
                            }
                        }
                        new_statements.push(MirStatement::Drop(local_id));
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
