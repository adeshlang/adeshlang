//! Errors that nothing can catch.
//!
//! An overflow throws an exception, and an exception needs the values, the
//! unwinder and the text formatting of the runtime. Where a program neither
//! catches nor cleans up anything, all that is left of the exception is its
//! message. A few lines of C write that, and the linker leaves out the rest.

use adesh_codegen::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, NativeModule,
    PhysicalRegister,
};
use adesh_object::{Architecture, OperatingSystem, TargetDescriptor};
use std::collections::HashSet;

const THROW: &str = "adesh_rt_unwind_throw";
const REPORT: &str = "aot_report_uncaught_text";
/// The check of the stack, and what does the same for the only thread there is.
const STACK_CHECK: [(&str, &str); 2] = [
    ("adesh_rt_stack_limit", "aot_main_stack_limit"),
    ("adesh_rt_stack_is_low", "aot_main_stack_is_low"),
];
/// Tells the runtime how to read words that only the rest of it looks at.
const WORDS_ARE_VALUES: &str = "aot_words_are_values";

/// `rdi`.
const SYSTEM_V_FIRST_ARGUMENT: PhysicalRegister = PhysicalRegister(7);

/// Functions of the runtime that call nothing back, catch nothing and leave no
/// output in a buffer. A program that calls others has the rest of the runtime
/// anyway.
const SELF_CONTAINED: &[&str] = &[
    WORDS_ARE_VALUES,
    "aot_print_i64",
    "aot_print_u64",
    "aot_print_bool",
    "aot_print_space",
    "aot_print_newline",
    "aot_print_cstr",
];

/// Report errors at once where `module`, which must be a whole program, has no
/// code that an exception could run on its way out.
pub fn use_only_output(module: &mut NativeModule, target: &TargetDescriptor) {
    if target.operating_system != OperatingSystem::Linux
        || target.architecture != Architecture::X86_64
    {
        return;
    }
    let argument = MachineRegister::Physical(SYSTEM_V_FIRST_ARGUMENT);
    let own: HashSet<&str> = module.functions.iter().map(|f| f.name.as_str()).collect();
    let is_known = |name: &str| {
        own.contains(name)
            || SELF_CONTAINED.contains(&name)
            || STACK_CHECK.iter().any(|(old, _)| *old == name)
    };
    let mut throws = Vec::new();
    for (index, func) in module.functions.iter().enumerate() {
        if func.blocks.iter().any(|b| b.is_landing_pad) {
            return;
        }
        for (block, insts) in func.blocks.iter().map(|b| &b.instructions).enumerate() {
            for (at, inst) in insts.iter().enumerate() {
                let MachineInstruction::Call { target, .. } = inst else {
                    continue;
                };
                match target {
                    MachineOperand::Symbol(name) if name == THROW => {
                        if !throws_text(func, &insts[..at], argument, &module.string_pool) {
                            return;
                        }
                        throws.push((index, block, at));
                    }
                    MachineOperand::Symbol(name) if is_known(name) => {}
                    _ => return,
                }
            }
        }
    }
    let has_throws = !throws.is_empty();
    for (index, block, at) in throws {
        let func: &mut MachineFunction = &mut module.functions[index];
        if let MachineInstruction::Call { target, .. } = &mut func.blocks[block].instructions[at] {
            *target = MachineOperand::Symbol(REPORT.to_string());
        }
    }
    // An import that is only listed would still bring its part of the runtime.
    module
        .imports
        .retain(|name| name != THROW && name != WORDS_ARE_VALUES);
    if has_throws {
        module.imports.push(REPORT.to_string());
    }
    let rename = |name: &mut String| {
        if let Some((_, new)) = STACK_CHECK.iter().find(|(old, _)| *old == name.as_str()) {
            *name = (*new).to_string();
        }
    };
    module.imports.iter_mut().for_each(rename);
    for block in module.functions.iter_mut().flat_map(|f| &mut f.blocks) {
        for inst in &mut block.instructions {
            match inst {
                MachineInstruction::Call {
                    target: MachineOperand::Symbol(name),
                    ..
                } => rename(name),
                MachineInstruction::Custom { operands, .. } => {
                    for operand in operands {
                        if let MachineOperand::Symbol(name) = operand {
                            rename(name);
                        }
                    }
                }
                _ => {}
            }
        }
        block.instructions.retain(|inst| {
            !matches!(inst, MachineInstruction::Call { target: MachineOperand::Symbol(name), .. }
                if name == WORDS_ARE_VALUES)
        });
    }
}

/// Whether `argument` holds a text of `strings` after `insts` of `func`.
fn throws_text(
    func: &MachineFunction,
    insts: &[MachineInstruction],
    argument: MachineRegister,
    strings: &[String],
) -> bool {
    let argument = MachineOperand::Register(argument);
    let mut value = None;
    for inst in insts.iter().rev() {
        value = match inst {
            MachineInstruction::ParallelMove { moves } => (moves.iter())
                .find(|m| m.dst.to_operand() == argument)
                .map(|m| m.src.to_operand()),
            MachineInstruction::Move { dst, src } if *dst == argument => Some(src.clone()),
            MachineInstruction::Move { .. } => None,
            _ => return false,
        };
        if value.is_some() {
            break;
        }
    }
    // A register with one definition holds the same everywhere.
    while let Some(MachineOperand::Register(MachineRegister::Virtual(reg))) = value {
        let mut definitions = (func.blocks.iter().flat_map(|b| &b.instructions))
            .filter(|inst| inst.clobbered_vregs().contains(&reg));
        value = match (definitions.next(), definitions.next()) {
            (Some(MachineInstruction::Move { src, .. }), None) => Some(src.clone()),
            _ => return false,
        };
    }
    let Some(MachineOperand::Symbol(name)) = value else {
        return false;
    };
    (name.strip_prefix("__str_"))
        .and_then(|index| strings.get(index.parse::<usize>().ok()?))
        .is_some_and(|text| !text.contains('\0'))
}
