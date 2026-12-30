//! `adesh build --emit-boxing-report`: where compiled code leaves registers
//! and typed memory for the values of the runtime, and why.

use adesh_codegen::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, NativeModule,
};
use std::collections::BTreeMap;
use std::fmt::Write;

/// Why code calls `function`, or `None` if that has nothing to do with boxed
/// values. A new function of the runtime is in the first group of its name.
fn reason(function: &str) -> Option<&'static str> {
    Some(match function {
        "aot_wrap_ptr" | "aot_word_of_kind" => "a value without static type",
        "aot_unbox"
        | "aot_unbox_untyped"
        | "aot_unbox_caught"
        | "aot_unbox_int"
        | "aot_to_int"
        | "aot_to_float"
        | "aot_operand_to_float"
        | "aot_operand_to_int"
        | "aot_to_number"
        | "aot_value_bitwise"
        | "aot_to_bool"
        | "aot_word_to_declared" => "a value without static type is used as a number",
        "aot_make_enum" | "aot_enum_is" | "aot_enum_load" => "an enum value",
        "aot_make_string" | "aot_make_string_lit" => "a string",
        "aot_new_instance" => "a class instance",
        "aot_new_struct" => "a struct that leaves its function",
        "aot_make_object" | "aot_make_dict" | "aot_object_spread" => "an object or a dictionary",
        "aot_make_array" | "aot_make_plain_array" | "aot_make_range" => "an array",
        "aot_make_function"
        | "aot_own_closure"
        | "aot_arc_cell_new"
        | "aot_own_arc_closure"
        | "aot_own_wide_closure"
        | "adesh_rt_alloc_closure"
        | "aot_register_closure" => "a closure",
        "aot_struct_copy" => "a struct argument that its function changes",
        "aot_release_handle"
        | "aot_retain_handle"
        | "aot_release_replaced"
        | "aot_release_upgraded"
        | "aot_retain_upgraded"
        | "aot_release_weak"
        | "aot_retain_weak"
        | "aot_replace_global" => "counting the owners of a value",
        "aot_words_equal" | "aot_words_compare" | "aot_type_eq" | "aot_instanceof"
        | "aot_instanceof_at" => "comparing values",
        "aot_call_indirect" | "aot_closure_of" | "aot_call_method" => {
            "a call of an unknown function"
        }
        _ if function.starts_with("aot_make_") => "a value without static type",
        "aot_words_arith" => "an operator on values without static type",
        _ if function.starts_with("aot_value_") => "an operator on values without static type",
        _ if function.contains("field") => "a field of an object",
        _ if function.contains("index") || function.starts_with("aot_array_") => {
            "an element of a container without typed storage"
        }
        "aot_append_to_global" => "a string",
        _ if function.contains("string") => "a string",
        _ => return None,
    })
}

/// For each block, whether control can come back to it.
fn in_loop(function: &MachineFunction) -> Vec<bool> {
    let blocks = &function.blocks;
    let position: BTreeMap<&str, usize> = blocks
        .iter()
        .enumerate()
        .map(|(at, block)| (block.label.as_str(), at))
        .collect();
    let successors: Vec<Vec<usize>> = blocks
        .iter()
        .enumerate()
        .map(|(at, block)| {
            let mut next: Vec<usize> = block
                .instructions
                .iter()
                .filter_map(|inst| match inst {
                    MachineInstruction::Branch { target }
                    | MachineInstruction::BranchCc { target, .. } => {
                        position.get(target.as_str()).copied()
                    }
                    _ => None,
                })
                .collect();
            let falls_through = !matches!(
                block.instructions.last(),
                Some(MachineInstruction::Branch { .. } | MachineInstruction::Return)
            );
            if falls_through && at + 1 < blocks.len() {
                next.push(at + 1);
            }
            next
        })
        .collect();
    let comes_back = |start: usize| {
        let mut seen = vec![false; blocks.len()];
        let mut open = successors[start].clone();
        while let Some(at) = open.pop() {
            if at == start {
                return true;
            }
            if !std::mem::replace(&mut seen[at], true) {
                open.extend(&successors[at]);
            }
        }
        false
    };
    (0..blocks.len()).map(comes_back).collect()
}

/// The report about all functions of the program.
pub fn boxing_report(module: &NativeModule) -> String {
    let mut report = String::new();
    for function in &module.functions {
        // By place and reason: the functions that are called, and how often
        // the code does so.
        let mut sites: BTreeMap<(bool, &str), BTreeMap<&str, usize>> = BTreeMap::new();
        for (block, in_loop) in function.blocks.iter().zip(in_loop(function)) {
            for inst in &block.instructions {
                if let MachineInstruction::Call {
                    target: MachineOperand::Symbol(name),
                    ..
                } = inst
                    && let Some(reason) = reason(name)
                {
                    let calls = sites.entry((!in_loop, reason)).or_default();
                    *calls.entry(name).or_default() += 1;
                }
            }
        }
        if sites.is_empty() {
            continue;
        }
        let _ = writeln!(report, "{}:", function.name);
        for ((outside, reason), calls) in sites {
            let place = if outside { "" } else { " in a loop" };
            let total: usize = calls.values().sum();
            let names: Vec<_> = calls
                .iter()
                .map(|(name, count)| format!("{name} x{count}"))
                .collect();
            let _ = writeln!(report, "  {total}{place}: {reason} ({})", names.join(", "));
        }
    }
    if report.is_empty() {
        report.push_str("no boxed values\n");
    }
    report
}
