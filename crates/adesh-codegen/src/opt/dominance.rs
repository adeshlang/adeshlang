//! Dominator Tree and Dominance Frontier Analysis for Machine IR.
//!
//! Provides immediate dominator (idom) computation using the Lengauer-Tarjan / Cooper algorithm,
//! dominance queries `dominates(a, b)`, and dominance frontier calculation for SSA/Global optimizations.

use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::MachineFunction;

/// Dominator Tree data structure.
#[derive(Debug, Clone)]
pub struct DominatorTree {
    /// Mapping from block ID to its immediate dominator block ID (idom).
    pub idom: HashMap<u32, u32>,
    /// Mapping from block ID to list of blocks it immediately dominates (children in dom tree).
    pub dom_tree_children: HashMap<u32, Vec<u32>>,
    /// Dominance frontier for each block ID.
    pub dominance_frontiers: HashMap<u32, HashSet<u32>>,
    /// Entry block ID.
    pub entry_id: u32,
    /// Where the blocks that a block dominates are in a walk over the tree.
    ranges: HashMap<u32, (usize, usize)>,
}

impl DominatorTree {
    /// Compute the Dominator Tree for a given MachineFunction.
    pub fn compute(func: &MachineFunction) -> Self {
        if func.blocks.is_empty() {
            return Self {
                idom: HashMap::default(),
                dom_tree_children: HashMap::default(),
                dominance_frontiers: HashMap::default(),
                entry_id: 0,
                ranges: HashMap::default(),
            };
        }

        let entry_id = func.blocks[0].id;
        let places: HashMap<u32, usize> = func
            .blocks
            .iter()
            .enumerate()
            .map(|(place, block)| (block.id, place))
            .collect();
        let predecessors: Vec<Vec<usize>> = func
            .blocks
            .iter()
            .map(|block| {
                let known = block.predecessors.iter();
                known.filter_map(|id| places.get(id).copied()).collect()
            })
            .collect();
        let mut successors = vec![Vec::new(); func.blocks.len()];
        for (block, before) in predecessors.iter().enumerate() {
            for &pred in before {
                successors[pred].push(block);
            }
        }

        // Reverse postorder: a block comes after the ones that dominate it.
        const NONE: usize = usize::MAX;
        let mut order = Vec::with_capacity(func.blocks.len());
        let mut seen = vec![false; func.blocks.len()];
        let mut stack = vec![(0, 0)];
        seen[0] = true;
        while let Some((block, next)) = stack.last_mut() {
            match successors[*block].get(*next) {
                Some(&successor) => {
                    *next += 1;
                    if !std::mem::replace(&mut seen[successor], true) {
                        stack.push((successor, 0));
                    }
                }
                None => {
                    order.push(*block);
                    stack.pop();
                }
            }
        }
        order.reverse();
        let mut number = vec![NONE; func.blocks.len()];
        for (at, &block) in order.iter().enumerate() {
            number[block] = at;
        }

        // Cooper, Harvey and Kennedy: go up from both sides until they meet.
        let mut parents = vec![NONE; order.len()];
        parents[0] = 0;
        let mut changed = true;
        while changed {
            changed = false;
            for (at, &block) in order.iter().enumerate().skip(1) {
                let mut parent = NONE;
                for &pred in &predecessors[block] {
                    let mut other = number[pred];
                    if other == NONE || parents[other] == NONE {
                        continue;
                    }
                    if parent == NONE {
                        parent = other;
                        continue;
                    }
                    while parent != other {
                        while parent > other {
                            parent = parents[parent];
                        }
                        while other > parent {
                            other = parents[other];
                        }
                    }
                }
                if parents[at] != parent {
                    parents[at] = parent;
                    changed = true;
                }
            }
        }

        let id = |at: usize| func.blocks[order[at]].id;
        let mut idom: HashMap<u32, u32> =
            HashMap::with_capacity_and_hasher(order.len(), Default::default());
        let mut dom_tree_children: HashMap<u32, Vec<u32>> = HashMap::default();
        idom.insert(entry_id, entry_id);
        for (at, &parent) in parents.iter().enumerate().skip(1) {
            idom.insert(id(at), id(parent));
            dom_tree_children
                .entry(id(parent))
                .or_default()
                .push(id(at));
        }

        // The blocks that one dominates are a range in a walk over the tree.
        // Children have higher numbers than their parents.
        let mut sizes = vec![1; order.len()];
        for at in (1..order.len()).rev() {
            sizes[parents[at]] += sizes[at];
        }
        let mut starts = vec![0; order.len()];
        let mut free = vec![1; order.len()];
        for at in 1..order.len() {
            let parent = parents[at];
            starts[at] = free[parent];
            free[parent] += sizes[at];
            free[at] = starts[at] + 1;
        }
        let ranges = (0..order.len())
            .map(|at| (id(at), (starts[at], starts[at] + sizes[at])))
            .collect();

        // Compute dominance frontiers
        let mut dominance_frontiers: HashMap<u32, HashSet<u32>> = HashMap::default();
        for block in &func.blocks {
            if block.predecessors.len() >= 2 {
                for &pred_id in &block.predecessors {
                    let mut runner = pred_id;
                    while runner != idom.get(&block.id).copied().unwrap_or(runner) {
                        dominance_frontiers
                            .entry(runner)
                            .or_default()
                            .insert(block.id);
                        if let Some(&next_runner) = idom.get(&runner) {
                            if next_runner == runner {
                                break;
                            }
                            runner = next_runner;
                        } else {
                            break;
                        }
                    }
                }
            }
        }

        Self {
            idom,
            dom_tree_children,
            dominance_frontiers,
            entry_id,
            ranges,
        }
    }

    /// Check if block `a` dominates block `b` (every path to `b` passes through `a`).
    pub fn dominates(&self, a: u32, b: u32) -> bool {
        if a == b {
            return true;
        }
        match (self.ranges.get(&a), self.ranges.get(&b)) {
            (Some(&(start, end)), Some(&(at, _))) => (start..end).contains(&at),
            _ => false,
        }
    }

    /// Check if block `a` strictly dominates block `b` (`a != b && dominates(a, b)`).
    pub fn strictly_dominates(&self, a: u32, b: u32) -> bool {
        a != b && self.dominates(a, b)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::MachineBlock;

    /// A block dominates another one if that cannot be reached without it.
    #[test]
    fn dominance_agrees_with_reachability() {
        let mut seed = 0x2545_F491_4F6C_DD1D_u64;
        let mut random = |below: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % below
        };
        for _ in 0..300 {
            let count = 1 + random(12) as u32;
            let mut func = MachineFunction::new("graph");
            func.blocks.clear();
            for id in 0..count {
                func.blocks.push(MachineBlock::new(id, format!("b{id}")));
            }
            for _ in 0..random(2 * u64::from(count) + 1) {
                let from = random(u64::from(count)) as u32;
                let to = random(u64::from(count)) as u32;
                func.blocks[from as usize].successors.push(to);
                func.blocks[to as usize].predecessors.push(from);
            }
            let reach = |without: Option<u32>| {
                let mut seen = HashSet::default();
                let mut open = vec![0];
                while let Some(id) = open.pop() {
                    if Some(id) != without && seen.insert(id) {
                        open.extend(&func.blocks[id as usize].successors);
                    }
                }
                seen
            };
            let tree = DominatorTree::compute(&func);
            let reachable = reach(None);
            for a in 0..count {
                let rest = reach(Some(a));
                for b in 0..count {
                    let expected = a == b
                        || reachable.contains(&a) && reachable.contains(&b) && !rest.contains(&b);
                    assert_eq!(
                        tree.dominates(a, b),
                        expected,
                        "{a} over {b}: {:?}",
                        func.blocks
                    );
                }
                assert_eq!(tree.idom.contains_key(&a), reachable.contains(&a));
            }
        }
    }
}
