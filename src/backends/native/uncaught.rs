//! Programs that need little of the runtime.
//!
//! An overflow throws an exception, and an exception needs the values, the
//! unwinder and the text formatting of the runtime. Where a program catches
//! nothing, all that is left of the exception is its message: the unwinder finds
//! no handler and ends the process before any cleanup runs. A few lines of C
//! write that (`native_output.c`), a few more keep arrays of numbers
//! (`native_arrays.c`), and the linker leaves out the rest.

use adesh_codegen::machine_ir::{
    MachineEhKind, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    NativeModule, PhysicalRegister,
};
use adesh_object::{Architecture, OperatingSystem, TargetDescriptor};
use adesh_runtime::words::{form, kind};
use std::collections::{HashMap, HashSet};

type Inst = MachineInstruction;
type Op = MachineOperand;

const THROW: &str = "adesh_rt_unwind_throw";
/// Tells the runtime how to read words that only the rest of it looks at.
const WORDS_ARE_VALUES: &str = "aot_words_are_values";

/// `rbp`.
const FRAME: MachineRegister = MachineRegister::Physical(PhysicalRegister(5));
/// `rdi`, `rsi`, `rdx` and `rcx`.
const SYSTEM_V_ARGUMENTS: [PhysicalRegister; 4] = [
    PhysicalRegister(7),
    PhysicalRegister(6),
    PhysicalRegister(2),
    PhysicalRegister(1),
];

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

/// What the code that an exception runs on its way out calls.
const CLEANUP: &[&str] = &[
    "adesh_rt_unwind_cleanup_enter",
    "adesh_rt_unwind_cleanup_exit",
    "adesh_rt_unwind_resume",
];

/// Functions of the runtime, and those that do the same in a program that
/// starts no thread, catches nothing, and has no values but numbers, booleans,
/// literals and arrays of numbers or booleans. [`Calls::is_plain`] says which
/// arguments they take.
const PLAIN: &[(&str, &str)] = &[
    (THROW, "aot_report_uncaught_text"),
    ("adesh_rt_stack_limit", "aot_main_stack_limit"),
    ("adesh_rt_stack_is_low", "aot_main_stack_is_low"),
    ("adesh_rt_unwind_throw_pending", "aot_plain_throw_pending"),
    ("aot_has_exception", "aot_plain_has_exception"),
    ("aot_print_f64", "aot_print_f64_narrow"),
    ("aot_make_array_of", "aot_plain_make_array"),
    ("aot_array_to_dynamic", "aot_plain_array_to_dynamic"),
    ("adesh_rt_array_view", "aot_plain_array_view"),
    ("adesh_rt_array_grow", "aot_plain_array_grow"),
    ("aot_len", "aot_plain_array_len"),
    ("aot_array_push", "aot_plain_array_push"),
    ("aot_array_pop", "aot_plain_array_pop"),
    ("aot_index_load", "aot_plain_index_load"),
    ("aot_index_store", "aot_plain_index_store"),
    ("aot_retain_handle", "aot_plain_retain"),
    ("aot_release_handle", "aot_plain_release"),
    ("aot_release_replaced", "aot_plain_release_replaced"),
];

fn plain(name: &str) -> Option<&'static str> {
    PLAIN
        .iter()
        .find(|(old, _)| *old == name)
        .map(|(_, new)| *new)
}

/// Use the small functions instead of the runtime if `module`, which must be a
/// whole program, calls nothing else.
pub fn use_only_output(module: &mut NativeModule, target: &TargetDescriptor) {
    if target.operating_system != OperatingSystem::Linux
        || target.architecture != Architecture::X86_64
    {
        return;
    }
    let catches = |func: &MachineFunction| {
        (func.eh_landing_pads.values()).any(|kind| *kind == MachineEhKind::Catch)
    };
    if module.functions.iter().any(catches) {
        return;
    }
    let own: HashSet<&str> = module.functions.iter().map(|f| f.name.as_str()).collect();
    let is_known =
        |name: &str| own.contains(name) || SELF_CONTAINED.contains(&name) || plain(name).is_some();
    // Most programs end here, before anything is copied.
    let insts = (module.functions.iter().flat_map(|f| &f.blocks)).flat_map(|b| &b.instructions);
    for inst in insts {
        if let Inst::Call { target, .. } = inst
            && !matches!(target, Op::Symbol(name) if is_known(name) || CLEANUP.contains(&name.as_str()))
        {
            return;
        }
    }
    let mut functions = module.functions.clone();
    functions.iter_mut().for_each(drop_cleanups);
    let mut called = HashSet::new();
    for func in &functions {
        let calls = Calls::new(func, &module.string_pool);
        for insts in func.blocks.iter().map(|b| &b.instructions) {
            for (at, inst) in insts.iter().enumerate() {
                let name = match inst {
                    Inst::Call {
                        target: Op::Symbol(name),
                        ..
                    } => name.as_str(),
                    Inst::Call { .. } => return,
                    Inst::Custom { operands, .. } => {
                        called.extend(operands.iter().filter_map(|operand| match operand {
                            Op::Symbol(name) => Some(name.clone()),
                            _ => None,
                        }));
                        continue;
                    }
                    _ => continue,
                };
                let is_small = match plain(name) {
                    Some(_) => calls.is_plain(name, &insts[..at]),
                    None => is_known(name),
                };
                if !is_small {
                    return;
                }
                called.insert(name.to_string());
            }
        }
    }
    for block in functions.iter_mut().flat_map(|f| &mut f.blocks) {
        block.instructions.retain(|inst| {
            !matches!(inst, Inst::Call { target: Op::Symbol(name), .. } if name == WORDS_ARE_VALUES)
        });
        for inst in &mut block.instructions {
            let names = match inst {
                Inst::Call { target, .. } => std::slice::from_mut(target),
                Inst::Custom { operands, .. } => &mut operands[..],
                _ => continue,
            };
            for name in names {
                if let Op::Symbol(name) = name
                    && let Some(new) = plain(name)
                {
                    *name = new.to_string();
                }
            }
        }
    }
    module.functions = functions;
    // An import that is only listed would still bring its part of the runtime.
    module
        .imports
        .retain(|name| called.contains(name) && name != WORDS_ARE_VALUES);
    for name in &mut module.imports {
        if let Some(new) = plain(name) {
            *name = new.to_string();
        }
    }
}

/// Remove what runs only while an exception passes.
fn drop_cleanups(func: &mut MachineFunction) {
    if func.eh_landing_pads.is_empty() {
        return;
    }
    func.eh_landing_pads.clear();
    for block in &mut func.blocks {
        block.eh_landing_pad = None;
        block.is_landing_pad = false;
    }
    func.rebuild_cfg();
    let position: HashMap<u32, usize> = (func
        .blocks
        .iter()
        .enumerate()
        .map(|(at, block)| (block.id, at)))
    .collect();
    let mut is_reached = vec![false; func.blocks.len()];
    let mut next = vec![0];
    while let Some(at) = next.pop() {
        if !std::mem::replace(&mut is_reached[at], true) {
            next.extend(func.blocks[at].successors.iter().map(|id| position[id]));
        }
    }
    let mut is_reached = is_reached.into_iter();
    func.blocks.retain(|_| is_reached.next().unwrap_or(true));
    func.rebuild_cfg();
}

/// What is known about the arguments of the calls in a function.
struct Calls<'a> {
    strings: &'a [String],
    /// The value of each register that is set once, if it is moved there.
    values: HashMap<u32, Option<&'a Op>>,
    /// The distance from the frame pointer, for addresses in the frame.
    below: HashMap<u32, i64>,
    /// The family of the kinds that are stored at each place of the frame, if
    /// there is only one.
    stored: HashMap<i64, Option<u64>>,
}

impl<'a> Calls<'a> {
    fn new(func: &'a MachineFunction, strings: &'a [String]) -> Self {
        let mut values: HashMap<u32, Option<&Op>> = HashMap::new();
        let mut below = HashMap::new();
        for inst in func.blocks.iter().flat_map(|b| &b.instructions) {
            let defined = inst.clobbered_vregs();
            for reg in &defined {
                below.remove(&reg.0);
            }
            if let Inst::Sub {
                dst: Op::Register(MachineRegister::Virtual(reg)),
                src: Op::Immediate(by),
            } = inst
                && values.get(&reg.0) == Some(&Some(&Op::Register(FRAME)))
            {
                below.insert(reg.0, *by);
            }
            for reg in defined {
                let value = match inst {
                    Inst::Move { src, .. } => Some(src),
                    _ => None,
                };
                // A register with one definition holds the same everywhere.
                let value = value.filter(|_| !values.contains_key(&reg.0));
                values.insert(reg.0, value);
            }
        }
        let mut calls = Self {
            strings,
            values,
            below,
            stored: HashMap::new(),
        };
        for inst in func.blocks.iter().flat_map(|b| &b.instructions) {
            if let Inst::Store {
                dst:
                    Op::Memory {
                        base: FRAME,
                        offset,
                        index: None,
                    },
                src,
                ..
            } = inst
            {
                let family = match calls.resolve(src.clone()) {
                    Op::Immediate(kind) => family(kind as u64),
                    _ => None,
                };
                (calls.stored.entry(i64::from(*offset)))
                    .and_modify(|known| *known = known.filter(|_| *known == family))
                    .or_insert(family);
            }
        }
        calls
    }

    /// What the register of `operand` always holds.
    fn resolve(&self, mut operand: Op) -> Op {
        while let Op::Register(MachineRegister::Virtual(reg)) = &operand
            && let Some(Some(value)) = self.values.get(&reg.0)
        {
            operand = (*value).clone();
        }
        operand
    }

    /// The argument `index` of the call that follows `insts`.
    fn argument(&self, insts: &[Inst], index: usize) -> Option<Op> {
        let register = Op::Register(MachineRegister::Physical(SYSTEM_V_ARGUMENTS[index]));
        for inst in insts.iter().rev() {
            match inst {
                Inst::ParallelMove { moves } => {
                    let found = moves.iter().find(|m| m.dst.to_operand() == register);
                    if let Some(found) = found {
                        return Some(found.src.to_operand());
                    }
                }
                Inst::Move { dst, src } if *dst == register => return Some(src.clone()),
                Inst::Move { .. } => {}
                _ => return None,
            }
        }
        None
    }

    fn number(&self, insts: &[Inst], index: usize) -> Option<i64> {
        match self.resolve(self.argument(insts, index)?) {
            Op::Immediate(number) => Some(number),
            _ => None,
        }
    }

    fn text(&self, insts: &[Inst], index: usize) -> Option<&'a str> {
        let Op::Symbol(name) = self.resolve(self.argument(insts, index)?) else {
            return None;
        };
        let index = name.strip_prefix("__str_")?.parse::<usize>().ok()?;
        Some(self.strings.get(index)?.as_str())
    }

    /// Whether the small function does what `name` does with the arguments that
    /// `insts` give it.
    fn is_plain(&self, name: &str, insts: &[Inst]) -> bool {
        let is_kind = |kind: Option<i64>| kind.is_some_and(|kind| family(kind as u64).is_some());
        let is_form = |form: Option<i64>| {
            form.is_some_and(|form| matches!(form as u64, form::WORD | form::F64_BITS | form::INT))
        };
        match name {
            THROW => self.text(insts, 0).is_some_and(|text| !text.contains('\0')),
            "aot_array_to_dynamic" => {
                matches!(self.text(insts, 1), Some("i64" | "f64" | "bool"))
            }
            "adesh_rt_array_view" | "adesh_rt_array_grow" => {
                // The codes of 64-bit integers, doubles and booleans.
                (self.number(insts, 1))
                    .is_some_and(|code| matches!(code as u64, 0 | 1 | kind::BOOL))
            }
            "aot_array_push" => is_kind(self.number(insts, 2)),
            "aot_index_store" => is_kind(self.number(insts, 3)),
            "aot_index_load" => is_form(self.number(insts, 2)),
            "aot_array_pop" => is_form(self.number(insts, 1)),
            "aot_make_array_of" => self.has_one_family(insts),
            _ => true,
        }
    }

    /// Whether all elements of the new array have the same type. They are on the
    /// stack, each with its kind behind it, and nothing else is ever stored there.
    fn has_one_family(&self, insts: &[Inst]) -> bool {
        let Some(len) = self.number(insts, 1) else {
            return false;
        };
        let Some(Op::Register(MachineRegister::Virtual(address))) = self.argument(insts, 0) else {
            return false;
        };
        let Some(below) = self.below.get(&address.0) else {
            return false;
        };
        let kinds: Option<Vec<_>> = (0..len)
            .map(|index| {
                let place = index * 16 + 8 - below;
                *self.stored.get(&place)?
            })
            .collect();
        kinds.is_some_and(|kinds| kinds.windows(2).all(|pair| pair[0] == pair[1]))
    }
}

/// Words of kinds of one family mean the same.
fn family(word_kind: u64) -> Option<u64> {
    match word_kind {
        kind::INT | kind::I64 => Some(kind::I64),
        kind::F64 | kind::DECLARED_F64 => Some(kind::F64),
        kind::BOOL => Some(kind::BOOL),
        _ => None,
    }
}
