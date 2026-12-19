//! ARC Insertion
//!
//! Inserts ARC clone and drop operations where needed for shared ownership.

use super::{MirFunction, MirModule, MirOperand, MirRvalue, MirStatement, MirType};

/// ARC insertion pass
pub struct ArcInsertion;

impl ArcInsertion {
    /// Insert ARC operations for a module
    pub fn insert_arc_ops(module: &mut MirModule) -> Result<(), String> {
        for func in &mut module.functions {
            Self::insert_arc_ops_function(func)?;
        }
        Ok(())
    }

    /// Insert ARC operations for a function
    fn insert_arc_ops_function(func: &mut MirFunction) -> Result<(), String> {
        // Find locals that need ARC
        let arc_locals: Vec<_> = func
            .locals
            .iter()
            .enumerate()
            .filter(|(_, local)| matches!(local.ty, MirType::Arc(_)))
            .map(|(i, _)| i as super::LocalId)
            .collect();

        if arc_locals.is_empty() {
            return Ok(());
        }

        // Insert ARC operations in blocks
        for block in &mut func.body {
            let mut new_statements = Vec::new();

            for stmt in &block.statements {
                match stmt {
                    MirStatement::Assign(dest, MirRvalue::Use(MirOperand::Copy(place)))
                        if arc_locals.contains(dest)
                            && arc_locals.contains(&place.local)
                            && place.projection.is_empty() =>
                    {
                        if *dest != place.local {
                            // ArcClone defines its destination. A following
                            // assignment would overwrite that result.
                            new_statements.push(MirStatement::ArcClone(*dest, place.local));
                        }
                    }
                    MirStatement::Drop(local) if arc_locals.contains(local) => {
                        new_statements.push(MirStatement::ArcDrop(*local));
                    }
                    _ => new_statements.push(stmt.clone()),
                }
            }

            block.statements = new_statements;
        }

        Ok(())
    }
}
