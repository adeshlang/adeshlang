//! Runs machine code of each backend and compares it with a Machine IR
//! evaluator that has the register width of the target.
//!
//! x86-64 runs directly on an x86-64 Linux host; AArch64, RISC-V and i686 run
//! under QEMU's user-mode emulator. A target whose emulator is missing is only
//! lowered and encoded, and the test says so.
#![cfg(target_os = "linux")]

use adesh_codegen::backend::CodegenBackend;
use adesh_codegen::machine_ir::{
    ConditionCode as Cc, MachineFunction, MachineInstruction as I, MachineOperand as Op,
    MachineRegister, NativeModule, VirtualRegister,
};
use adesh_codegen::targets::{
    aarch64::AArch64Backend, i686::I686Backend, riscv::RiscVBackend, x86_64::X86_64Backend,
};
use adesh_object::TargetDescriptor;
use std::process::Command;

const CCS: [Cc; 12] = [
    Cc::Equal,
    Cc::NotEqual,
    Cc::LessThan,
    Cc::LessOrEqual,
    Cc::GreaterThan,
    Cc::GreaterOrEqual,
    Cc::Below,
    Cc::BelowOrEqual,
    Cc::Above,
    Cc::AboveOrEqual,
    Cc::Zero,
    Cc::NotZero,
];

fn v(id: u32) -> Op {
    Op::Register(MachineRegister::Virtual(VirtualRegister(id)))
}

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) % n
    }
}

/// A function over `vregs` integer registers, ending in one of its blocks.
fn random_function(seed: u64, target: &Target) -> MachineFunction {
    let (result, bits) = (target.result_register, target.bits);
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    // Sometimes more values than any target has registers.
    let vregs = [4, 6, 12, 34][r.below(4) as usize];
    let reg = |r: &mut Rng| v(r.below(vregs) as u32);
    let value = |r: &mut Rng| {
        let n = [
            0,
            1,
            -1,
            2,
            7,
            100,
            5000,
            -5000,
            0x7FFF_FFFF,
            -0x8000_0000,
            0x1234_5678_9ABC_DEF0,
            i64::MIN,
        ];
        Op::Immediate(n[r.below(if bits == 64 { 12 } else { 10 }) as usize])
    };
    let word = (bits / 8) as u8;
    // Some slots are beyond the reach of a load's or store's offset field.
    let near = [-8, -16, -24, -32];
    let far = [-2048, -2056, -4096, -40000];
    let slots = if r.below(4) == 0 { far } else { near };
    // The same slots, directly or through a pointer to the frame, with one word
    // of the offset in an index register where the target has those.
    let (pointer, one) = (vregs as u32, vregs as u32 + 1);
    let slot = |r: &mut Rng| {
        let offset = slots[r.below(4) as usize];
        let register = |id| MachineRegister::Virtual(VirtualRegister(id));
        match r.below(3) {
            0 if target.frame_pointer.is_some() => Op::Memory {
                base: register(pointer),
                offset,
                index: None,
            },
            1 if target.indexed => Op::Memory {
                base: register(pointer),
                offset: offset - i32::from(word),
                index: Some((register(one), word)),
            },
            _ => Op::StackSlot(offset),
        }
    };
    let n = 1 + r.below(5) as usize;
    let mut f = MachineFunction::new(format!("f{seed}"));
    f.is_exported = true;
    f.blocks.clear();
    for b in 0..n {
        let id = f.create_block(format!("f{seed}_b{b}"));
        let mut out = Vec::new();
        if b == 0 {
            for x in 0..vregs {
                let src = value(&mut r);
                out.push(I::Move {
                    dst: v(x as u32),
                    src,
                });
            }
            out.push(I::Move {
                dst: v(pointer),
                src: target.frame_pointer.map_or(Op::Immediate(0), Op::phys),
            });
            out.push(I::Move {
                dst: v(one),
                src: Op::Immediate(1),
            });
            for s in slots {
                out.push(I::Store {
                    dst: Op::StackSlot(s),
                    src: v(1),
                    size: word,
                });
            }
        }
        for _ in 0..1 + r.below(10) {
            let dst = reg(&mut r);
            let src = if r.below(3) == 0 {
                value(&mut r)
            } else {
                reg(&mut r)
            };
            match r.below(20) {
                0 if target.indexed => out.push(I::Add {
                    dst,
                    src: slot(&mut r),
                }),
                0 | 1 => out.push(I::Add { dst, src }),
                2 | 3 => out.push(I::Sub { dst, src }),
                4 => out.push(I::And {
                    dst,
                    src: reg(&mut r),
                }),
                5 => out.push(I::Or {
                    dst,
                    src: reg(&mut r),
                }),
                6 => out.push(I::Xor {
                    dst,
                    src: reg(&mut r),
                }),
                7 => out.push(I::Mul {
                    dst,
                    src: reg(&mut r),
                }),
                8 => out.push(I::Shl {
                    dst,
                    src: Op::Immediate(1 + r.below(31) as i64),
                }),
                9 => out.push(I::Move { dst, src }),
                10 => out.push(I::Shr {
                    dst,
                    src: Op::Immediate(1 + r.below(31) as i64),
                }),
                11 => out.push(I::Sar {
                    dst,
                    src: Op::Immediate(1 + r.below(31) as i64),
                }),
                12 => out.push(I::Neg { dst }),
                13 => out.push(I::Not { dst }),
                14 => out.push(I::Load {
                    dst,
                    src: slot(&mut r),
                    size: word,
                }),
                15 => out.push(I::Store {
                    dst: slot(&mut r),
                    src: if r.below(2) == 0 && target.indexed {
                        value(&mut r)
                    } else {
                        reg(&mut r)
                    },
                    size: word,
                }),
                16 => {
                    let divisor = reg(&mut r);
                    if divisor != dst {
                        out.push(I::Move {
                            dst: divisor.clone(),
                            src: Op::Immediate([3, 7, 1000, -5][r.below(4) as usize]),
                        });
                        out.push(I::Div { dst, src: divisor });
                    }
                }
                17 if bits == 64 => out.push(I::AtomicFetchAdd {
                    dst: Op::StackSlot(slots[r.below(4) as usize]),
                    src: dst,
                    size: 8,
                }),
                // One comparison, read several times while its operands change.
                _ => {
                    out.push(I::Compare { lhs: dst, rhs: src });
                    for _ in 0..1 + r.below(3) {
                        if r.below(2) == 0 {
                            let src = if r.below(2) == 0 {
                                reg(&mut r)
                            } else {
                                value(&mut r)
                            };
                            out.push(I::Move {
                                dst: reg(&mut r),
                                src,
                            });
                        }
                        let cc = CCS[r.below(12) as usize];
                        out.push(I::SetCc {
                            dst: reg(&mut r),
                            cc,
                        });
                    }
                }
            }
        }
        if b + 1 < n {
            let forward =
                |r: &mut Rng| format!("f{seed}_b{}", b + 1 + r.below((n - b - 1) as u64) as usize);
            let rhs = if r.below(2) == 0 {
                reg(&mut r)
            } else {
                value(&mut r)
            };
            out.push(I::Compare {
                lhs: reg(&mut r),
                rhs,
            });
            for _ in 0..r.below(3) {
                if r.below(2) == 0 {
                    out.push(I::Move {
                        dst: reg(&mut r),
                        src: reg(&mut r),
                    });
                }
                let cc = CCS[r.below(12) as usize];
                out.push(I::BranchCc {
                    cc,
                    target: forward(&mut r),
                });
            }
            out.push(I::Branch {
                target: forward(&mut r),
            });
        } else {
            // Every register contributes to the result.
            for x in 1..vregs {
                out.push(I::Add {
                    dst: v(0),
                    src: v(0),
                });
                out.push(I::Xor {
                    dst: v(0),
                    src: v(x as u32),
                });
            }
            out.push(I::Move {
                dst: Op::phys(result),
                src: v(0),
            });
            out.push(I::Return);
        }
        f.blocks[id as usize].instructions = out;
    }
    for _ in 0..vregs + 2 {
        f.alloc_vreg();
    }
    f.stack_size = slots.iter().map(|s| s.unsigned_abs().into()).max().unwrap();
    f.rebuild_cfg();
    f
}

/// The result of `f` with registers of `bits` bits, or `None` if it reads
/// something it never wrote. All branches go forward.
fn evaluate(f: &MachineFunction, bits: u32) -> Option<i64> {
    let wrap = |n: i64| n << (64 - bits) >> (64 - bits);
    let mut regs = std::collections::HashMap::new();
    let mut memory = std::collections::HashMap::new();
    let mut compared = None;
    let holds = |cc: Cc, a: i64, b: i64| {
        let mask = u64::MAX >> (64 - bits);
        let (ua, ub) = (a as u64 & mask, b as u64 & mask);
        match cc {
            Cc::Equal | Cc::Zero => a == b,
            Cc::NotEqual | Cc::NotZero => a != b,
            Cc::LessThan => a < b,
            Cc::LessOrEqual => a <= b,
            Cc::GreaterThan => a > b,
            Cc::GreaterOrEqual => a >= b,
            Cc::Below => ua < ub,
            Cc::BelowOrEqual => ua <= ub,
            Cc::Above => ua > ub,
            Cc::AboveOrEqual => ua >= ub,
            other => panic!("{other:?} is not generated"),
        }
    };
    let mut b = 0;
    'blocks: loop {
        for inst in &f.blocks[b].instructions {
            let register = |r: &MachineRegister| match regs.get(r) {
                // The frame pointer: addresses are relative to it.
                None if r.is_physical() => Some(0),
                value => value.copied(),
            };
            let address = |op: &Op| match op {
                Op::StackSlot(s) => Some(i64::from(*s)),
                Op::Memory {
                    base,
                    offset,
                    index,
                } => {
                    let index = match index {
                        Some((r, scale)) => register(r)? * i64::from(*scale),
                        None => 0,
                    };
                    Some(register(base)? + i64::from(*offset) + index)
                }
                other => panic!("{other:?} is not an address"),
            };
            let read = |op: &Op| match op {
                Op::Immediate(n) => Some(wrap(*n)),
                Op::Register(r) => register(r),
                memory_operand => memory.get(&address(memory_operand)?).copied(),
            };
            let label = |target: &String| {
                f.blocks
                    .iter()
                    .position(|b| b.label == *target)
                    .expect("label")
            };
            let (dst, value) = match inst {
                I::Move { dst, src } => (dst, read(src)?),
                I::Add { dst, src } => (dst, read(dst)?.wrapping_add(read(src)?)),
                I::Sub { dst, src } => (dst, read(dst)?.wrapping_sub(read(src)?)),
                I::Mul { dst, src } => (dst, read(dst)?.wrapping_mul(read(src)?)),
                I::And { dst, src } => (dst, read(dst)? & read(src)?),
                I::Or { dst, src } => (dst, read(dst)? | read(src)?),
                I::Xor { dst, src } => (dst, read(dst)? ^ read(src)?),
                I::Shl { dst, src } => (dst, read(dst)? << read(src)?),
                I::Shr { dst, src } => {
                    let unsigned = read(dst)? as u64 & u64::MAX >> (64 - bits);
                    (dst, (unsigned >> read(src)?) as i64)
                }
                I::Sar { dst, src } => (dst, read(dst)? >> read(src)?),
                I::Neg { dst } => (dst, read(dst)?.wrapping_neg()),
                I::Not { dst } => (dst, !read(dst)?),
                I::Div { dst, src } => (dst, read(dst)? / read(src)?),
                I::Load { dst, src, .. } => (dst, *memory.get(&address(src)?)?),
                I::Store { dst, src, .. } => {
                    let value = read(src)?;
                    memory.insert(address(dst)?, value);
                    continue;
                }
                I::AtomicFetchAdd { dst, src, .. } => {
                    let old = *memory.get(&address(dst)?)?;
                    memory.insert(address(dst)?, old.wrapping_add(read(src)?));
                    (src, old)
                }
                I::SetCc { dst, cc } => {
                    let (a, b) = compared?;
                    (dst, holds(*cc, a, b).into())
                }
                I::Compare { lhs: l, rhs: r } => {
                    compared = Some((read(l)?, read(r)?));
                    continue;
                }
                I::BranchCc { cc, target } => {
                    let (l, r) = compared?;
                    if holds(*cc, l, r) {
                        b = label(target);
                        continue 'blocks;
                    }
                    continue;
                }
                I::Branch { target } => {
                    b = label(target);
                    continue 'blocks;
                }
                I::Return => {
                    let result = f.blocks[b].instructions.iter().rev().nth(1);
                    let Some(I::Move {
                        dst: Op::Register(r),
                        ..
                    }) = result
                    else {
                        panic!("the result is moved right before returning");
                    };
                    return regs.get(r).copied();
                }
                other => panic!("{other:?} is not generated"),
            };
            let Op::Register(dst) = dst else {
                panic!("{dst:?} is not generated");
            };
            let value = wrap(value);
            regs.insert(*dst, value);
        }
        b += 1;
    }
}

struct Target {
    triple: &'static str,
    bits: u32,
    elf_machine: u16,
    result_register: u8,
    /// What stack slots are relative to, if that is one register.
    frame_pointer: Option<u8>,
    /// Whether memory operands may have an index, and stores an immediate.
    indexed: bool,
    emulator: Option<&'static str>,
    backend: fn(TargetDescriptor) -> Box<dyn CodegenBackend>,
    /// Code that calls every function, given the address of each, then writes
    /// `results` 64-bit words from `buffer` to standard output and exits.
    driver: fn(at: u64, functions: &[u64], buffer: u64) -> Vec<u8>,
}

fn x86_64_driver(at: u64, functions: &[u64], buffer: u64) -> Vec<u8> {
    let mut c = vec![0x48, 0xBB]; // mov rbx, buffer
    c.extend(buffer.to_le_bytes());
    for f in functions {
        c.push(0xE8); // call f
        let next = at + c.len() as u64 + 4;
        c.extend((f.wrapping_sub(next) as u32).to_le_bytes());
        c.extend([0x48, 0x89, 0x03]); // mov [rbx], rax
        c.extend([0x48, 0x83, 0xC3, 8]); // add rbx, 8
    }
    c.extend([0xBF, 1, 0, 0, 0, 0x48, 0xBE]); // mov edi, 1; mov rsi, buffer
    c.extend(buffer.to_le_bytes());
    c.push(0xBA); // mov edx, size
    c.extend((functions.len() as u32 * 8).to_le_bytes());
    c.extend([0xB8, 1, 0, 0, 0, 0x0F, 0x05]); // write
    c.extend([0x31, 0xFF, 0xB8, 60, 0, 0, 0, 0x0F, 0x05]); // exit(0)
    c
}

fn i686_driver(at: u64, functions: &[u64], buffer: u64) -> Vec<u8> {
    let mut c = Vec::new();
    for (i, f) in functions.iter().enumerate() {
        c.push(0xE8); // call f
        let next = at + c.len() as u64 + 4;
        c.extend((f.wrapping_sub(next) as u32).to_le_bytes());
        c.push(0xA3); // mov [buffer + 8 i], eax
        c.extend((buffer as u32 + 8 * i as u32).to_le_bytes());
    }
    c.extend([0xBB, 1, 0, 0, 0, 0xB9]); // mov ebx, 1; mov ecx, buffer
    c.extend((buffer as u32).to_le_bytes());
    c.push(0xBA); // mov edx, size
    c.extend((functions.len() as u32 * 8).to_le_bytes());
    c.extend([0xB8, 4, 0, 0, 0, 0xCD, 0x80]); // write
    c.extend([0x31, 0xDB, 0xB8, 1, 0, 0, 0, 0xCD, 0x80]); // exit(0)
    c
}

fn aarch64_driver(at: u64, functions: &[u64], buffer: u64) -> Vec<u8> {
    let mut c: Vec<u32> = Vec::new();
    let wide = |c: &mut Vec<u32>, reg: u32, n: u64| {
        c.push(0xD280_0000 | ((n as u32 & 0xFFFF) << 5) | reg); // movz
        c.push(0xF2A0_0000 | (((n >> 16) as u32 & 0xFFFF) << 5) | reg); // movk lsl 16
    };
    wide(&mut c, 19, buffer);
    for f in functions {
        let here = at + 4 * c.len() as u64;
        c.push(0x9400_0000 | ((f.wrapping_sub(here) >> 2) as u32 & 0x03FF_FFFF)); // bl f
        c.push(0xF800_8660); // str x0, [x19], #8
    }
    wide(&mut c, 0, 1);
    wide(&mut c, 1, buffer);
    wide(&mut c, 2, functions.len() as u64 * 8);
    wide(&mut c, 8, 64);
    c.push(0xD400_0001); // write
    wide(&mut c, 0, 0);
    wide(&mut c, 8, 93);
    c.push(0xD400_0001); // exit(0)
    c.into_iter().flat_map(u32::to_le_bytes).collect()
}

fn riscv64_driver(at: u64, functions: &[u64], buffer: u64) -> Vec<u8> {
    let mut c: Vec<u32> = Vec::new();
    let wide = |c: &mut Vec<u32>, reg: u32, n: u64| {
        let n = n as u32;
        c.push((n.wrapping_add(0x800) & 0xFFFF_F000) | (reg << 7) | 0x37); // lui
        c.push(((n & 0xFFF) << 20) | (reg << 15) | (reg << 7) | 0x1B); // addiw
    };
    wide(&mut c, 9, buffer); // s1
    for f in functions {
        let offset = f.wrapping_sub(at + 4 * c.len() as u64) as u32;
        c.push((offset.wrapping_add(0x800) & 0xFFFF_F000) | (1 << 7) | 0x17); // auipc ra
        c.push(((offset & 0xFFF) << 20) | (1 << 15) | (1 << 7) | 0x67); // jalr ra, ra
        c.push((10 << 20) | (9 << 15) | (3 << 12) | 0x23); // sd a0, 0(s1)
        c.push((8 << 20) | (9 << 15) | (9 << 7) | 0x13); // addi s1, s1, 8
    }
    wide(&mut c, 10, 1);
    wide(&mut c, 11, buffer);
    wide(&mut c, 12, functions.len() as u64 * 8);
    wide(&mut c, 17, 64);
    c.push(0x73); // write
    wide(&mut c, 10, 0);
    wide(&mut c, 17, 93);
    c.push(0x73); // exit(0)
    c.into_iter().flat_map(u32::to_le_bytes).collect()
}

/// An ELF executable that is one readable, writable and executable segment.
fn elf(target: &Target, base: u64, image: &[u8], memory: u64) -> Vec<u8> {
    let wide = target.bits == 64;
    let mut out = vec![0x7F, b'E', b'L', b'F', if wide { 2 } else { 1 }, 1, 1, 0];
    out.extend([0; 8]);
    out.extend(2u16.to_le_bytes());
    out.extend(target.elf_machine.to_le_bytes());
    out.extend(1u32.to_le_bytes());
    let word = |out: &mut Vec<u8>, n: u64| {
        out.extend(&n.to_le_bytes()[..if wide { 8 } else { 4 }]);
    };
    let (header, segment) = if wide { (64u16, 56u16) } else { (52, 32) };
    word(&mut out, base + 0x1000);
    word(&mut out, header.into());
    word(&mut out, 0);
    // EF_RISCV_FLOAT_ABI_DOUBLE | EF_RISCV_RVC
    let flags = if target.elf_machine == 243 { 5u32 } else { 0 };
    out.extend(flags.to_le_bytes());
    for n in [header, segment, 1, 0, 0, 0] {
        out.extend(n.to_le_bytes());
    }
    out.extend(1u32.to_le_bytes()); // PT_LOAD
    if wide {
        out.extend(7u32.to_le_bytes());
    }
    for n in [0, base, base, 0x1000 + image.len() as u64, 0x1000 + memory] {
        word(&mut out, n);
    }
    if !wide {
        out.extend(7u32.to_le_bytes());
    }
    word(&mut out, 0x1000);
    out.resize(0x1000, 0);
    out.extend(image);
    out
}

const BASE: u64 = 0x40_0000;

/// Compile the functions for `target`, run them, and return their results, with
/// `None` for one that crashes. `None` if this host has nothing to run them with.
fn execute(target: &Target, program: &[MachineFunction]) -> Option<Vec<Option<i64>>> {
    if program.is_empty() {
        return Some(Vec::new());
    }
    let descriptor = TargetDescriptor::from_triple(target.triple).expect("triple");
    let mut backend = (target.backend)(descriptor);
    let mut code = Vec::new();
    let mut functions = Vec::new();
    for f in program {
        let mut module = NativeModule::new("m");
        module.functions.push(f.clone());
        let what = format!("{} {}", target.triple, f.name);
        let lowered = backend.lower_module(&module).expect(&what);
        let bytes = backend
            .generate_function(&lowered.functions[0])
            .expect(&what);
        code.resize(code.len().next_multiple_of(16), 0);
        functions.push(code.len() as u64);
        code.extend(bytes);
    }
    let can_run = match target.emulator {
        Some(name) => Command::new(name).arg("--version").output().is_ok(),
        None => cfg!(target_arch = "x86_64"),
    };
    if !can_run {
        return None;
    }
    let place = |driver_size: u64| -> (Vec<u64>, u64) {
        let start = (BASE + 0x1000 + driver_size).next_multiple_of(16);
        let buffer = (start + code.len() as u64).next_multiple_of(16);
        (functions.iter().map(|f| start + f).collect(), buffer)
    };
    let (addresses, buffer) = place(0);
    let size = (target.driver)(BASE + 0x1000, &addresses, buffer).len() as u64;
    let (addresses, buffer) = place(size);
    let mut image = (target.driver)(BASE + 0x1000, &addresses, buffer);
    image.resize(
        place(size).0.first().map_or(0, |a| a - BASE - 0x1000) as usize,
        0,
    );
    image.extend(&code);
    let memory = buffer - BASE - 0x1000 + 8 * functions.len() as u64;
    static RUNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "adesh_exec_{}_{}_{}",
        std::process::id(),
        target.elf_machine,
        RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::write(&path, elf(target, BASE, &image, memory)).expect("write program");
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    let output = match target.emulator {
        Some(name) => Command::new(name).arg(&path).output(),
        None => Command::new(&path).output(),
    }
    .expect("run program");
    let _ = std::fs::remove_file(&path);
    if !output.status.success() {
        if program.len() == 1 {
            return Some(vec![None]);
        }
        let (first, second) = program.split_at(program.len() / 2);
        let mut results = execute(target, first)?;
        results.extend(execute(target, second)?);
        return Some(results);
    }
    let results: Vec<Option<i64>> = output
        .stdout
        .chunks(8)
        .map(|b| i64::from_le_bytes(b.try_into().expect("whole word")))
        .map(|n| {
            if target.bits == 32 {
                i64::from(n as i32)
            } else {
                n
            }
        })
        .map(Some)
        .collect();
    assert_eq!(results.len(), program.len(), "{}", target.triple);
    Some(results)
}

/// Remove instructions from a wrongly compiled function while it stays wrong.
fn shrink(target: &Target, mut f: MachineFunction) -> MachineFunction {
    let mut chunk = 64;
    loop {
        let removable: Vec<(usize, usize)> = f
            .blocks
            .iter()
            .enumerate()
            .flat_map(|(b, block)| {
                let end = block.instructions.len();
                let last = &block.instructions[end - 1];
                // Keep the final branch, or the move of the result and the return.
                let kept = if *last == I::Return { 2 } else { 1 };
                (0..end - kept).map(move |i| (b, i))
            })
            .collect();
        let smaller: Vec<_> = removable
            .chunks(chunk)
            .map(|remove| {
                let mut candidate = f.clone();
                for &(b, i) in remove.iter().rev() {
                    candidate.blocks[b].instructions.remove(i);
                }
                candidate
            })
            .filter(|f| evaluate(f, target.bits).is_some())
            .collect();
        let results = execute(target, &smaller).expect("it ran before");
        let wrong = smaller
            .into_iter()
            .zip(results)
            .find(|(f, got)| evaluate(f, target.bits) != *got);
        match wrong {
            Some((smaller, _)) => f = smaller,
            None if chunk == 1 => return f,
            None => chunk /= 2,
        }
    }
}

fn check(target: &Target, seeds: std::ops::Range<u64>) {
    // `ADESH_EXEC_SEEDS=from..to` runs other seeds.
    let from_env = std::env::var("ADESH_EXEC_SEEDS").ok().and_then(|range| {
        let (from, to) = range.split_once("..")?;
        Some(from.parse().ok()?..to.parse().ok()?)
    });
    let program: Vec<_> = from_env
        .unwrap_or(seeds)
        .map(|seed| random_function(seed, target))
        .collect();
    let Some(results) = execute(target, &program) else {
        eprintln!(
            "{}: encoded only, there is nothing to run it with",
            target.triple
        );
        return;
    };
    let wrong: Vec<_> = program
        .iter()
        .zip(results)
        .filter(|(f, got)| evaluate(f, target.bits) != *got)
        .collect();
    let size = |f: &MachineFunction| f.blocks.iter().map(|b| b.instructions.len()).sum::<usize>();
    let Some((first, _)) = wrong.iter().min_by_key(|(f, _)| size(f)) else {
        return;
    };
    let small = shrink(target, (*first).clone());
    let got = execute(target, std::slice::from_ref(&small));
    let mut text = String::new();
    for block in &small.blocks {
        text += &format!("{}:\n", block.label);
        for inst in &block.instructions {
            text += &format!("    {inst:?}\n");
        }
    }
    if std::env::var_os("ADESH_EXEC_DUMP").is_some() {
        let mut backend = (target.backend)(TargetDescriptor::from_triple(target.triple).unwrap());
        let mut module = NativeModule::new("m");
        module.functions.push(small.clone());
        let lowered = backend.lower_module(&module).unwrap();
        let code = backend.generate_function(&lowered.functions[0]).unwrap();
        text += &format!("code: {code:#04x?}").replace(['\n', ',', '[', ']'], " ");
    }
    panic!(
        "{}: {} of {} functions are wrong. {} reduces to this, which gives {:?} instead of {:?} (`None` is a crash):\n{}",
        target.triple,
        wrong.len(),
        program.len(),
        first.name,
        got.expect("it ran before")[0],
        evaluate(&small, target.bits),
        text
    );
}

#[test]
fn x86_64_code_computes_what_the_machine_ir_says() {
    check(
        &Target {
            triple: "x86_64-unknown-linux-gnu",
            bits: 64,
            elf_machine: 62,
            result_register: 0,
            frame_pointer: Some(5),
            indexed: true,
            emulator: None,
            backend: |t| Box::new(X86_64Backend::new(t)),
            driver: x86_64_driver,
        },
        1..3000,
    );
}

#[test]
fn i686_code_computes_what_the_machine_ir_says() {
    check(
        &Target {
            triple: "i686-unknown-linux-gnu",
            bits: 32,
            elf_machine: 3,
            result_register: 0,
            frame_pointer: Some(5),
            indexed: true,
            emulator: Some("qemu-i386"),
            backend: |t| Box::new(I686Backend::new(t)),
            driver: i686_driver,
        },
        1..3000,
    );
}

#[test]
fn aarch64_code_computes_what_the_machine_ir_says() {
    check(
        &Target {
            triple: "aarch64-unknown-linux-gnu",
            bits: 64,
            elf_machine: 183,
            result_register: 0,
            frame_pointer: None,
            indexed: false,
            emulator: Some("qemu-aarch64"),
            backend: |t| Box::new(AArch64Backend::new(t)),
            driver: aarch64_driver,
        },
        1..3000,
    );
}

#[test]
fn riscv64_code_computes_what_the_machine_ir_says() {
    check(
        &Target {
            triple: "riscv64gc-unknown-linux-gnu",
            bits: 64,
            elf_machine: 243,
            result_register: 10,
            frame_pointer: Some(8),
            indexed: false,
            emulator: Some("qemu-riscv64"),
            backend: |t| Box::new(RiscVBackend::new(t)),
            driver: riscv64_driver,
        },
        1..3000,
    );
}

/// Builds a function that computes one float result and returns its bits.
struct FloatCase {
    f: MachineFunction,
    size: u8,
    /// Floats that stay alive, so that some of the operands are spilled.
    ballast: Vec<Op>,
}

impl FloatCase {
    fn new(name: String, size: u8, pressure: bool) -> Self {
        let mut f = MachineFunction::new(name);
        f.is_exported = true;
        f.stack_size = 16;
        let mut case = FloatCase {
            f,
            size,
            ballast: Vec::new(),
        };
        if pressure {
            for i in 0..40 {
                let r = case.float(i as f64 + 0.5);
                case.ballast.push(r);
            }
        }
        case
    }

    fn push(&mut self, inst: I) {
        self.f.blocks.last_mut().unwrap().instructions.push(inst);
    }

    fn fp(&mut self) -> Op {
        let r = self.f.alloc_fp_vreg();
        self.f.set_vreg_width(r, self.size);
        v(r.0)
    }

    fn int(&mut self) -> Op {
        v(self.f.alloc_vreg().0)
    }

    fn float(&mut self, x: f64) -> Op {
        let r = self.fp();
        let src = if self.size == 4 {
            Op::Immediate(i64::from((x as f32).to_bits()))
        } else {
            Op::FloatImmediate(x)
        };
        self.push(I::Move {
            dst: r.clone(),
            src,
        });
        r
    }

    fn integer(&mut self, n: i64) -> Op {
        let r = self.int();
        self.push(I::Move {
            dst: r.clone(),
            src: Op::Immediate(n),
        });
        r
    }

    fn finish(mut self, target: &Target, result: Op, float_size: Option<u8>) -> MachineFunction {
        let out = self.int();
        self.push(I::Move {
            dst: out.clone(),
            src: result,
        });
        if float_size == Some(4) {
            self.push(I::Shl {
                dst: out.clone(),
                src: Op::Immediate(32),
            });
            self.push(I::Shr {
                dst: out.clone(),
                src: Op::Immediate(32),
            });
        }
        for r in std::mem::take(&mut self.ballast) {
            self.push(I::Store {
                dst: Op::StackSlot(-16),
                src: r,
                size: self.size,
            });
        }
        self.push(I::Move {
            dst: Op::phys(target.result_register),
            src: out,
        });
        self.push(I::Return);
        self.f.rebuild_cfg();
        self.f
    }
}

fn float_bits(x: f64, size: u8) -> i64 {
    if size == 4 {
        i64::from((x as f32).to_bits())
    } else {
        x.to_bits() as i64
    }
}

/// What `cc` means after a float comparison: the flags of x86's `ucomisd`.
fn float_condition(cc: Cc, a: f64, b: f64) -> bool {
    let unordered = a.is_nan() || b.is_nan();
    let zero = unordered || a == b;
    let carry = unordered || a < b;
    match cc {
        Cc::Equal | Cc::Zero | Cc::LessOrEqual => zero,
        Cc::NotEqual | Cc::NotZero | Cc::GreaterThan => !zero,
        Cc::Below => carry,
        Cc::AboveOrEqual => !carry,
        Cc::BelowOrEqual => carry || zero,
        Cc::Above => !carry && !zero,
        Cc::LessThan | Cc::Overflow => false,
        Cc::GreaterOrEqual | Cc::NoOverflow => true,
        Cc::Parity => unordered,
        Cc::NotParity => !unordered,
    }
}

fn float_program(target: &Target) -> Vec<(MachineFunction, i64)> {
    let mut program = Vec::new();
    for size in [8u8, 4] {
        for pressure in [false, true] {
            let is_f64 = size == 8;
            let mut n = 0;
            let mut case = |what: &str| {
                n += 1;
                FloatCase::new(format!("{what}_{size}_{pressure}_{n}"), size, pressure)
            };
            let round = |x: f64| if is_f64 { x } else { f64::from(x as f32) };

            // Moves of the bits.
            let mut c = case("literal");
            let a = c.float(-3.25);
            program.push((c.finish(target, a, Some(size)), float_bits(-3.25, size)));

            let mut c = case("from_integer_bits");
            let bits = c.integer(float_bits(6.5, size));
            let a = c.fp();
            c.push(I::Move {
                dst: a.clone(),
                src: bits,
            });
            let b = c.fp();
            c.push(I::Move {
                dst: b.clone(),
                src: a,
            });
            program.push((c.finish(target, b, Some(size)), float_bits(6.5, size)));

            let mut c = case("through_memory");
            let a = c.float(1.75);
            c.push(I::Store {
                dst: Op::StackSlot(-8),
                src: a,
                size,
            });
            let b = c.fp();
            c.push(I::Load {
                dst: b.clone(),
                src: Op::StackSlot(-8),
                size,
            });
            program.push((c.finish(target, b, Some(size)), float_bits(1.75, size)));

            if is_f64 {
                let mut c = case("literal_into_integer");
                let r = c.int();
                c.push(I::Move {
                    dst: r.clone(),
                    src: Op::FloatImmediate(2.5),
                });
                program.push((c.finish(target, r, None), float_bits(2.5, 8)));
            }

            // Arithmetic.
            type Make = fn(Op, Op, u8) -> I;
            let ops: [(&str, Make, f64); 4] = [
                ("add", |dst, src, size| I::FAdd { dst, src, size }, 8.5),
                ("sub", |dst, src, size| I::FSub { dst, src, size }, 5.0),
                ("mul", |dst, src, size| I::FMul { dst, src, size }, 11.8125),
                (
                    "div",
                    |dst, src, size| I::FDiv { dst, src, size },
                    6.75 / 1.75,
                ),
            ];
            for (name, make, want) in ops {
                let mut c = case(name);
                let a = c.float(6.75);
                let b = c.float(1.75);
                c.push(make(a.clone(), b, size));
                program.push((c.finish(target, a, Some(size)), float_bits(want, size)));
            }
            let mut c = case("neg");
            let a = c.float(0.0);
            c.push(I::FNeg {
                dst: a.clone(),
                size,
            });
            program.push((c.finish(target, a, Some(size)), float_bits(-0.0, size)));

            // Conversions.
            for (n, is_signed) in [
                (-7, true),
                (1 << 40, true),
                (i64::MIN, false),
                (-1, false),
                (12, false),
            ] {
                let mut c = case("int_to_float");
                let src = c.integer(n);
                let dst = c.fp();
                c.push(I::FCvtIntToFloat {
                    dst: dst.clone(),
                    src,
                    is_f64,
                    is_signed,
                });
                let want = match (is_f64, is_signed) {
                    (true, true) => n as f64,
                    (true, false) => n as u64 as f64,
                    (false, true) => f64::from(n as f32),
                    (false, false) => f64::from(n as u64 as f32),
                };
                program.push((c.finish(target, dst, Some(size)), float_bits(want, size)));
            }
            for (x, is_signed, want) in [
                (2.75, true, 2),
                (-2.75, true, -2),
                (1e12, true, round(1e12) as i64),
                (9.5, false, 9),
                (1.2e19, false, round(1.2e19) as u64 as i64),
            ] {
                // x86-64 converts a single-precision float as a signed number.
                if !is_f64 && !is_signed && x > 1e18 {
                    continue;
                }
                let mut c = case("float_to_int");
                let src = c.float(x);
                let dst = c.int();
                c.push(I::FCvtFloatToInt {
                    dst: dst.clone(),
                    src,
                    is_f64,
                    is_signed,
                });
                program.push((c.finish(target, dst, None), want));
            }
            let mut c = case("float_to_float");
            let src = c.float(0.1);
            let other = if is_f64 { 4 } else { 8 };
            let dst = c.f.alloc_fp_vreg();
            c.f.set_vreg_width(dst, other);
            let dst = v(dst.0);
            c.push(I::FCvtFloatToFloat {
                dst: dst.clone(),
                src,
                to_f64: !is_f64,
            });
            let want = float_bits(f64::from(0.1f32), other);
            program.push((c.finish(target, dst, Some(other)), want));

            // Comparisons.
            let pairs = [
                (1.0, 2.0),
                (2.0, 1.0),
                (2.0, 2.0),
                (0.0, -0.0),
                (f64::NAN, 1.0),
                (1.0, f64::NAN),
            ];
            for (x, y) in pairs {
                let mut c = case("setcc");
                let a = c.float(x);
                let b = c.float(y);
                let ccs: Vec<Cc> = CCS
                    .iter()
                    .copied()
                    .chain([Cc::Parity, Cc::NotParity])
                    .collect();
                let results: Vec<Op> = ccs.iter().map(|_| c.int()).collect();
                c.push(I::FCmp {
                    lhs: a,
                    rhs: b.clone(),
                    size,
                });
                for (cc, r) in ccs.iter().zip(&results) {
                    c.push(I::SetCc {
                        dst: r.clone(),
                        cc: *cc,
                    });
                }
                // Overwriting an operand before the last reader.
                c.push(I::Move {
                    dst: b,
                    src: Op::Immediate(float_bits(100.0, size)),
                });
                let late = c.int();
                c.push(I::SetCc {
                    dst: late.clone(),
                    cc: Cc::BelowOrEqual,
                });
                let total = c.integer(0);
                let mut want = 0;
                for (i, (cc, r)) in ccs.iter().zip(results).enumerate() {
                    c.push(I::Shl {
                        dst: r.clone(),
                        src: Op::Immediate(i as i64),
                    });
                    c.push(I::Or {
                        dst: total.clone(),
                        src: r,
                    });
                    want |= i64::from(float_condition(*cc, x, y)) << i;
                }
                c.push(I::Shl {
                    dst: late.clone(),
                    src: Op::Immediate(20),
                });
                c.push(I::Or {
                    dst: total.clone(),
                    src: late,
                });
                want |= i64::from(float_condition(Cc::BelowOrEqual, x, y)) << 20;
                program.push((c.finish(target, total, None), want));

                for cc in ccs {
                    let mut c = case("branchcc");
                    let a = c.float(x);
                    let b = c.float(y);
                    let r = c.integer(0);
                    let taken = format!("{}_taken", c.f.name);
                    c.push(I::FCmp {
                        lhs: a,
                        rhs: b,
                        size,
                    });
                    c.push(I::BranchCc {
                        cc,
                        target: taken.clone(),
                    });
                    let done = format!("{}_done", c.f.name);
                    c.push(I::Branch {
                        target: done.clone(),
                    });
                    c.f.create_block(taken);
                    c.push(I::Move {
                        dst: r.clone(),
                        src: Op::Immediate(1),
                    });
                    c.push(I::Branch {
                        target: done.clone(),
                    });
                    c.f.create_block(done);
                    let want = i64::from(float_condition(cc, x, y));
                    program.push((c.finish(target, r, None), want));
                }
            }
        }
    }
    program
}

fn check_floats(target: &Target) {
    let (program, want): (Vec<_>, Vec<_>) = float_program(target).into_iter().unzip();
    let Some(results) = execute(target, &program) else {
        eprintln!(
            "{}: encoded only, there is nothing to run it with",
            target.triple
        );
        return;
    };
    let wrong: Vec<String> = program
        .iter()
        .zip(results)
        .zip(want)
        .filter(|((_, got), want)| *got != Some(*want))
        .map(|((f, got), want)| format!("{}: {got:x?} instead of {want:x}", f.name))
        .collect();
    assert!(
        wrong.is_empty(),
        "{}: {} of {} float functions are wrong:\n{}",
        target.triple,
        wrong.len(),
        program.len(),
        wrong.join("\n")
    );
}

#[test]
fn x86_64_floats_compute_what_the_machine_ir_says() {
    check_floats(&Target {
        triple: "x86_64-unknown-linux-gnu",
        bits: 64,
        elf_machine: 62,
        result_register: 0,
        frame_pointer: Some(5),
        indexed: true,
        emulator: None,
        backend: |t| Box::new(X86_64Backend::new(t)),
        driver: x86_64_driver,
    });
}

#[test]
fn aarch64_floats_compute_what_the_machine_ir_says() {
    check_floats(&aarch64_target());
}

fn aarch64_target() -> Target {
    Target {
        triple: "aarch64-unknown-linux-gnu",
        bits: 64,
        elf_machine: 183,
        result_register: 0,
        frame_pointer: None,
        indexed: false,
        emulator: Some("qemu-aarch64"),
        backend: |t| Box::new(AArch64Backend::new(t)),
        driver: aarch64_driver,
    }
}

#[test]
fn riscv64_floats_compute_what_the_machine_ir_says() {
    check_floats(&riscv64_target());
}

fn riscv64_target() -> Target {
    Target {
        triple: "riscv64gc-unknown-linux-gnu",
        bits: 64,
        elf_machine: 243,
        result_register: 10,
        frame_pointer: Some(8),
        indexed: false,
        emulator: Some("qemu-riscv64"),
        backend: |t| Box::new(RiscVBackend::new(t)),
        driver: riscv64_driver,
    }
}

#[test]
fn aarch64_remainders_and_bit_constants_execute() {
    let target = aarch64_target();
    let mut program = Vec::new();
    let mut expected = Vec::new();
    for (a, b) in [
        (-17i64, 5i64),
        (17, -5),
        (i64::MIN, -1),
        (-1, 0x1234_5678_9abc_def0),
        (42, 1),
    ] {
        for op in 0..5 {
            let mut c = FloatCase::new(format!("integer_{}", program.len()), 8, false);
            let dst = c.integer(a);
            let src = if op < 2 {
                c.integer(b)
            } else {
                Op::Immediate(b)
            };
            let result = dst.clone();
            let (instruction, answer) = match op {
                0 => (I::Mod { dst, src }, a.wrapping_rem(b)),
                1 => (I::UMod { dst, src }, ((a as u64) % (b as u64)) as i64),
                2 => (I::And { dst, src }, a & b),
                3 => (I::Or { dst, src }, a | b),
                _ => (I::Xor { dst, src }, a ^ b),
            };
            c.push(instruction);
            program.push(c.finish(&target, result, None));
            expected.push(Some(answer));
        }
    }
    if let Some(results) = execute(&target, &program) {
        assert_eq!(results, expected);
    }
}

#[test]
fn riscv64_distant_condition_executes_both_paths() {
    let target = riscv64_target();
    let mut program = Vec::new();
    for n in [0, 1] {
        let mut f = MachineFunction::new(format!("far_{n}"));
        f.is_exported = true;
        let b = f.entry_block_mut();
        b.push(I::Move {
            dst: Op::phys(10),
            src: Op::Immediate(n),
        });
        b.push(I::Compare {
            lhs: Op::phys(10),
            rhs: Op::Immediate(0),
        });
        b.push(I::BranchCc {
            cc: Cc::Equal,
            target: "far".into(),
        });
        f.create_block("near");
        let b = f.blocks.last_mut().unwrap();
        for _ in 0..1100 {
            b.push(I::Nop);
        }
        b.push(I::Move {
            dst: Op::phys(10),
            src: Op::Immediate(17),
        });
        b.push(I::Return);
        f.create_block("far");
        let b = f.blocks.last_mut().unwrap();
        b.push(I::Move {
            dst: Op::phys(10),
            src: Op::Immediate(42),
        });
        b.push(I::Return);
        f.rebuild_cfg();
        program.push(f);
    }
    if let Some(results) = execute(&target, &program) {
        assert_eq!(results, vec![Some(42), Some(17)]);
    }
}

#[test]
fn riscv64_flags_cross_edges_and_survive_overwritten_operands() {
    let mut programs = Vec::new();
    for n in [0, 1] {
        let mut f = MachineFunction::new(format!("flags_{n}"));
        f.is_exported = true;
        let b = f.entry_block_mut();
        b.push(I::Move {
            dst: Op::phys(10),
            src: Op::Immediate(n),
        });
        b.push(I::Compare {
            lhs: Op::phys(10),
            rhs: Op::Immediate(0),
        });
        b.push(I::BranchCc {
            cc: Cc::Equal,
            target: "left".into(),
        });
        f.create_block("right");
        let b = f.blocks.last_mut().unwrap();
        b.push(I::Compare {
            lhs: Op::phys(10),
            rhs: Op::Immediate(2),
        });
        b.push(I::Branch {
            target: "join".into(),
        });
        f.create_block("left");
        let b = f.blocks.last_mut().unwrap();
        b.push(I::Move {
            dst: Op::phys(10),
            src: Op::Immediate(9),
        });
        f.create_block("join");
        let b = f.blocks.last_mut().unwrap();
        b.push(I::SetCc {
            dst: Op::phys(10),
            cc: Cc::Equal,
        });
        f.create_block("repeat");
        let b = f.blocks.last_mut().unwrap();
        b.push(I::SetCc {
            dst: Op::phys(10),
            cc: Cc::Equal,
        });
        b.push(I::BranchCc {
            cc: Cc::LessThan,
            target: "less".into(),
        });
        b.push(I::Return);
        f.create_block("less");
        let b = f.blocks.last_mut().unwrap();
        b.push(I::Move {
            dst: Op::phys(10),
            src: Op::Immediate(42),
        });
        b.push(I::Return);
        f.rebuild_cfg();
        programs.push(f);
    }
    if let Some(results) = execute(&riscv64_target(), &programs) {
        assert_eq!(results, vec![Some(1), Some(42)]);
    }
}

#[test]
fn optimized_targets_omit_direct_jumps_to_the_next_block() {
    use adesh_codegen::opt::OptLevel;
    for triple in [
        "i686-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "riscv64gc-unknown-linux-gnu",
    ] {
        let mut backend =
            adesh_codegen::targets::create_backend(TargetDescriptor::from_triple(triple).unwrap())
                .unwrap();
        let mut module = NativeModule::new("fallthrough");
        let mut f = MachineFunction::new("test");
        f.entry_block_mut().push(I::Branch {
            target: "exit".into(),
        });
        f.create_block("exit");
        f.blocks[1].push(I::Return);
        module.functions.push(f);
        let mut emit = |level| {
            backend.set_opt_level(level);
            let lowered = backend.lower_module(&module).unwrap();
            backend
                .generate_function(&lowered.functions[0])
                .unwrap()
                .len()
        };
        let full = emit(OptLevel::O0);
        for level in [
            OptLevel::O1,
            OptLevel::O2,
            OptLevel::O3,
            OptLevel::Os,
            OptLevel::Oz,
        ] {
            assert!(emit(level) < full, "{triple} {level:?}");
        }
    }
}
