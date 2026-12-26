//! Soundness tests for the Machine IR optimizer.
//!
//! Two layers:
//! 1. Hand-written reproductions of miscompiles, one per defect.
//! 2. A small Machine IR evaluator plus a seeded program generator. Each random
//!    function is executed before and after every pass, and the observable
//!    behaviour (return register, stack contents seen by calls) must match.

use adesh_codegen::machine_ir::{
    ConditionCode as Cc, MachineEhKind, MachineFunction, MachineInstruction as I,
    MachineOperand as Op, MachineRegister, NativeModule, PhysicalRegister, RegisterClass,
    VirtualRegister,
};
use adesh_codegen::opt::{
    ArrayOptimizer, BasicBlockScheduler, BranchOptimizationPass, ConditionalMovePass,
    ConstantFoldingPass, CopyPropagationPass, DeadCodeElimination, DeadStoreEliminationPass,
    GVNPass, InductionVariablePass, LICMPass, LoadStoreForwardingPass, LocalCSEPass, LtoConfig,
    LtoEngine, MachineIRVerifier, MachinePass, MoveCoalescingPass, OptLevel, OptimizationPipeline,
    OptimizationPipelineConfig, PeepholeOptimizer, SCCPPass, StrengthReductionPass,
    TailCallOptimizationPass,
};
use std::collections::HashMap;

fn v(id: u32) -> Op {
    Op::reg(id)
}
fn imm(n: i64) -> Op {
    Op::Immediate(n)
}
fn slot(n: i32) -> Op {
    Op::StackSlot(n)
}
fn mov(dst: Op, src: Op) -> I {
    I::Move { dst, src }
}
fn add(dst: Op, src: Op) -> I {
    I::Add { dst, src }
}
fn load(dst: Op, src: Op) -> I {
    I::Load { dst, src, size: 8 }
}
fn store(dst: Op, src: Op) -> I {
    I::Store { dst, src, size: 8 }
}
fn cmp(lhs: Op, rhs: Op) -> I {
    I::Compare { lhs, rhs }
}
fn bcc(cc: Cc, target: &str) -> I {
    I::BranchCc {
        cc,
        target: target.into(),
    }
}
fn br(target: &str) -> I {
    I::Branch {
        target: target.into(),
    }
}
fn ret(value: Op) -> Vec<I> {
    vec![mov(Op::phys(0), value), I::Return]
}

fn func(vregs: u32, blocks: Vec<(&str, Vec<I>)>) -> MachineFunction {
    let mut f = MachineFunction::new("t");
    f.blocks.clear();
    for (label, insts) in blocks {
        let id = f.create_block(label);
        f.blocks[id as usize].instructions = insts;
    }
    for _ in 0..vregs {
        f.alloc_vreg();
    }
    f.stack_size = 64;
    f.rebuild_cfg();
    f
}

// ------------------------------------------------------------------ Evaluator

#[derive(Clone, Copy, Debug)]
struct Flags {
    zf: bool,
    sf: bool,
    cf: bool,
    of: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Outcome {
    result: i64,
    /// Stack contents visible to each call, in execution order.
    trace: Vec<Vec<(i32, i64)>>,
}

struct Machine {
    regs: HashMap<MachineRegister, i64>,
    /// Byte-addressed, so partially overlapping accesses are modelled. The frame
    /// has negative addresses; [`HEAP`] is what the two pointers point to.
    mem: HashMap<i64, u8>,
    flags: Option<Flags>,
    trace: Vec<Vec<(i32, i64)>>,
}

const TRACED_SLOTS: [i32; 4] = [-8, -16, -24, -32];
const HEAP: i64 = 1 << 20;
/// The result of a function that an exception leaves.
const THROWN: i64 = -0x7777;
/// Frame slots that hold pointers when the function starts. They overlap: the
/// second points into the object of the first.
const POINTER_SLOTS: [(i32, i64); 2] = [(-48, HEAP), (-56, HEAP + 4)];

impl Machine {
    fn new() -> Self {
        let mut machine = Self {
            regs: HashMap::new(),
            mem: HashMap::new(),
            flags: None,
            trace: Vec::new(),
        };
        for (slot, pointer) in POINTER_SLOTS {
            machine.store(slot.into(), pointer, 8);
        }
        machine
    }
    /// The address of a memory operand, if it is one.
    fn address(&self, op: &Op) -> Result<Option<i64>, String> {
        Ok(match op {
            Op::StackSlot(s) => Some((*s).into()),
            Op::Memory {
                base,
                offset,
                index,
            } => {
                let register = |r: &MachineRegister| self.read(&Op::Register(*r));
                let mut at = register(base)?.wrapping_add((*offset).into());
                if let Some((index, scale)) = index {
                    at = at.wrapping_add(register(index)?.wrapping_mul((*scale).into()));
                }
                Some(at)
            }
            _ => None,
        })
    }
    fn load(&self, at: i64, size: u8) -> i64 {
        let mut out = 0u64;
        for i in 0..i64::from(size) {
            out |= u64::from(self.mem.get(&(at + i)).copied().unwrap_or(0)) << (8 * i);
        }
        out as i64
    }
    fn store(&mut self, at: i64, value: i64, size: u8) {
        for i in 0..i64::from(size) {
            self.mem.insert(at + i, (value as u64 >> (8 * i)) as u8);
        }
    }
    fn read(&self, op: &Op) -> Result<i64, String> {
        match op {
            Op::Immediate(n) => Ok(*n),
            Op::Register(r) => self
                .regs
                .get(r)
                .copied()
                .ok_or_else(|| format!("read of undefined register {r:?}")),
            other => match self.address(other)? {
                Some(at) => Ok(self.load(at, 8)),
                None => Err(format!("unsupported operand {other:?}")),
            },
        }
    }
    fn write(&mut self, op: &Op, value: i64) -> Result<(), String> {
        match op {
            Op::Register(r) => {
                self.regs.insert(*r, value);
            }
            other => match self.address(other)? {
                Some(at) => self.store(at, value, 8),
                None => return Err(format!("unsupported destination {other:?}")),
            },
        }
        Ok(())
    }
    fn logic(&mut self, value: i64) {
        self.flags = Some(Flags {
            zf: value == 0,
            sf: value < 0,
            cf: false,
            of: false,
        });
    }
    fn sub_flags(&mut self, a: i64, b: i64) {
        let (r, of) = a.overflowing_sub(b);
        self.flags = Some(Flags {
            zf: r == 0,
            sf: r < 0,
            cf: (a as u64) < (b as u64),
            of,
        });
    }
    fn cond(&self, cc: Cc) -> Result<bool, String> {
        let f = self.flags.ok_or("flags read while undefined")?;
        Ok(match cc {
            Cc::Equal | Cc::Zero => f.zf,
            Cc::NotEqual | Cc::NotZero => !f.zf,
            Cc::LessThan => f.sf != f.of,
            Cc::GreaterOrEqual => f.sf == f.of,
            Cc::LessOrEqual => f.zf || f.sf != f.of,
            Cc::GreaterThan => !f.zf && f.sf == f.of,
            Cc::Below => f.cf,
            Cc::AboveOrEqual => !f.cf,
            Cc::BelowOrEqual => f.cf || f.zf,
            Cc::Above => !f.cf && !f.zf,
            other => return Err(format!("unsupported condition {other:?}")),
        })
    }
}

/// Run `f`; `Ok(None)` means the step budget ran out (treated as "no verdict").
fn run(f: &MachineFunction) -> Result<Option<Outcome>, String> {
    let labels: HashMap<&str, usize> = f
        .blocks
        .iter()
        .enumerate()
        .map(|(i, b)| (b.label.as_str(), i))
        .collect();
    let mut m = Machine::new();
    let (mut b, mut i) = (0usize, 0usize);
    for _ in 0..4000 {
        let Some(block) = f.blocks.get(b) else {
            return Err("fell off the end of the function".into());
        };
        let Some(inst) = block.instructions.get(i) else {
            b += 1;
            i = 0;
            continue;
        };
        i += 1;
        let jump = |t: &String| {
            labels
                .get(t.as_str())
                .copied()
                .ok_or_else(|| format!("missing label {t}"))
        };
        match inst {
            I::Nop => {}
            I::Move { dst, src } => {
                let x = m.read(src)?;
                m.write(dst, x)?;
            }
            I::Load {
                dst,
                src: src @ (Op::StackSlot(_) | Op::Memory { .. }),
                size,
            } => {
                let at = m.address(src)?.expect("memory operand");
                let x = m.load(at, *size);
                m.write(dst, x)?;
            }
            I::Store {
                dst: dst @ (Op::StackSlot(_) | Op::Memory { .. }),
                src,
                size,
            } => {
                let x = m.read(src)?;
                let at = m.address(dst)?.expect("memory operand");
                m.store(at, x, *size);
            }
            I::Add { dst, src } => {
                let (a, c) = (m.read(dst)?, m.read(src)?);
                let (r, of) = a.overflowing_add(c);
                m.write(dst, r)?;
                m.flags = Some(Flags {
                    zf: r == 0,
                    sf: r < 0,
                    cf: (a as u64).overflowing_add(c as u64).1,
                    of,
                });
            }
            I::AddWithCarry { dst, src } => {
                let (a, c) = (m.read(dst)?, m.read(src)?);
                let carry = i64::from(m.flags.ok_or("carry read while undefined")?.cf);
                m.write(dst, a.wrapping_add(c).wrapping_add(carry))?;
                m.flags = None;
            }
            I::Sub { dst, src } => {
                let (a, c) = (m.read(dst)?, m.read(src)?);
                m.write(dst, a.wrapping_sub(c))?;
                m.sub_flags(a, c);
            }
            I::SubWithBorrow { dst, src } => {
                let (a, c) = (m.read(dst)?, m.read(src)?);
                let borrow = i64::from(m.flags.ok_or("borrow read while undefined")?.cf);
                m.write(dst, a.wrapping_sub(c).wrapping_sub(borrow))?;
                m.flags = None;
            }
            I::Mul { dst, src } => {
                let r = m.read(dst)?.wrapping_mul(m.read(src)?);
                m.write(dst, r)?;
                m.flags = None;
            }
            I::And { dst, src } => {
                let r = m.read(dst)? & m.read(src)?;
                m.write(dst, r)?;
                m.logic(r);
            }
            I::Or { dst, src } => {
                let r = m.read(dst)? | m.read(src)?;
                m.write(dst, r)?;
                m.logic(r);
            }
            // The zero idiom does not depend on the old register value.
            I::Xor { dst, src } if dst == src => {
                m.write(dst, 0)?;
                m.logic(0);
            }
            I::Xor { dst, src } => {
                let r = m.read(dst)? ^ m.read(src)?;
                m.write(dst, r)?;
                m.logic(r);
            }
            I::Shl { dst, src } => {
                let r = m.read(dst)?.wrapping_shl(m.read(src)? as u32);
                m.write(dst, r)?;
                m.flags = None;
            }
            I::Shr { dst, src } => {
                let r = (m.read(dst)? as u64).wrapping_shr(m.read(src)? as u32);
                m.write(dst, r as i64)?;
                m.flags = None;
            }
            I::Sar { dst, src } => {
                let r = m.read(dst)?.wrapping_shr(m.read(src)? as u32);
                m.write(dst, r)?;
                m.flags = None;
            }
            I::Neg { dst } => {
                let r = m.read(dst)?.wrapping_neg();
                m.write(dst, r)?;
                m.flags = None;
            }
            I::Not { dst } => {
                let r = !m.read(dst)?;
                m.write(dst, r)?;
            }
            I::Compare { lhs, rhs } => {
                let (a, c) = (m.read(lhs)?, m.read(rhs)?);
                m.sub_flags(a, c);
            }
            I::Test { lhs, rhs } => {
                let r = m.read(lhs)? & m.read(rhs)?;
                m.logic(r);
            }
            I::SetCc { dst, cc } => {
                let r = i64::from(m.cond(*cc)?);
                m.write(dst, r)?;
            }
            I::CMov { dst, src, cc } => {
                if m.cond(*cc)? {
                    let x = m.read(src)?;
                    m.write(dst, x)?;
                }
            }
            I::Branch { target } => {
                b = jump(target)?;
                i = 0;
            }
            I::BranchCc { cc, target } => {
                if m.cond(*cc)? {
                    b = jump(target)?;
                    i = 0;
                }
            }
            I::Call { target, .. } => {
                let mut seen: Vec<_> = TRACED_SLOTS
                    .iter()
                    .map(|&s| (s, m.load(s.into(), 8)))
                    .collect();
                seen.extend((0..3).map(|i| (i, m.load(HEAP + 8 * i64::from(i), 8))));
                m.trace.push(seen);
                m.flags = None;
                m.regs.retain(|r, _| !r.is_physical());
                let throws = matches!(target, Op::Symbol(s) if s == "may_throw")
                    && !m.trace.len().is_multiple_of(3);
                if throws {
                    let Some(pad) = &block.eh_landing_pad else {
                        return Ok(Some(Outcome {
                            result: THROWN,
                            trace: m.trace,
                        }));
                    };
                    b = jump(pad)?;
                    i = 0;
                    continue;
                }
                let result = 7 + m.trace.len() as i64;
                m.write(&Op::phys(0), result)?;
            }
            I::Return => {
                return Ok(Some(Outcome {
                    result: m.read(&Op::phys(0))?,
                    trace: m.trace,
                }));
            }
            other => return Err(format!("unsupported instruction {other:?}")),
        }
    }
    Ok(None)
}

type Pass = (&'static str, Box<dyn Fn(&mut MachineFunction)>);

fn machine_pass<P: MachinePass + 'static>(name: &'static str, make: fn() -> P) -> Pass {
    (
        name,
        Box::new(move |f| {
            make().run_on_function(f).expect("pass succeeds");
        }),
    )
}

/// Every pass of an optimization level, in its order.
fn pipeline(name: &'static str, level: OptLevel) -> Pass {
    (
        name,
        Box::new(move |f| {
            OptimizationPipeline::with_config(level, OptimizationPipelineConfig::default())
                .optimize_function_pre_alloc(f)
                .expect("pipeline succeeds");
        }),
    )
}

fn passes() -> Vec<Pass> {
    vec![
        machine_pass("constant_folding", ConstantFoldingPass::new),
        machine_pass("sccp", SCCPPass::new),
        machine_pass("copy_prop", CopyPropagationPass::new),
        machine_pass("load_store_forwarding", LoadStoreForwardingPass::new),
        machine_pass("dse", DeadStoreEliminationPass::new),
        machine_pass("cse", LocalCSEPass::new),
        machine_pass("gvn", GVNPass::new),
        machine_pass("strength_reduction", StrengthReductionPass::new),
        machine_pass("licm", LICMPass::new),
        machine_pass("induction", InductionVariablePass::new),
        machine_pass("branch_opt", BranchOptimizationPass::new),
        machine_pass("cmov", ConditionalMovePass::new),
        machine_pass("coalescing", MoveCoalescingPass::new),
        machine_pass("tail_call", TailCallOptimizationPass::new),
        (
            "array_opt",
            Box::new(|f| {
                ArrayOptimizer::new().optimize_function(f);
            }),
        ),
        (
            "dce",
            Box::new(|f| {
                DeadCodeElimination::new().run(f);
            }),
        ),
        (
            "peephole",
            Box::new(|f| {
                PeepholeOptimizer::new(2).optimize_function(f);
            }),
        ),
        (
            "scheduler",
            Box::new(|f| {
                BasicBlockScheduler::new().schedule_function(f).unwrap();
            }),
        ),
        pipeline("pipeline_o1", OptLevel::O1),
        pipeline("pipeline_o2", OptLevel::O2),
        pipeline("pipeline_o3", OptLevel::O3),
    ]
}

/// Assert that `pass` preserves the behaviour of `f` and return the new IR.
fn check(pass: &str, f: &MachineFunction) -> MachineFunction {
    let before = run(f)
        .expect("input is well defined")
        .expect("input terminates");
    let (_, apply) = passes()
        .into_iter()
        .find(|(name, _)| *name == pass)
        .expect("known pass");
    let mut out = f.clone();
    apply(&mut out);
    MachineIRVerifier::verify(&out).expect("output verifies");
    let after = run(&out);
    assert_eq!(
        after,
        Ok(Some(before)),
        "{pass} changed behaviour\nbefore: {:#?}\nafter: {:#?}",
        f.blocks,
        out.blocks
    );
    out
}

// ------------------------------------------------------------------ SCCP

#[test]
fn sccp_keeps_a_failing_unsigned_bounds_check() {
    // F11: `10 >= 4` unsigned, so the branch to the panic block is taken.
    let f = func(
        1,
        vec![
            (
                "entry",
                vec![
                    mov(v(0), imm(10)),
                    cmp(v(0), imm(4)),
                    bcc(Cc::AboveOrEqual, "panic_bounds"),
                ],
            ),
            ("ok", ret(imm(1))),
            ("panic_bounds", ret(imm(99))),
        ],
    );
    check("sccp", &f);
}

#[test]
fn sccp_evaluates_every_condition_like_the_cpu() {
    let ccs = [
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
    let values = [0, 1, 4, 10, -1, i64::MIN, i64::MAX];
    for cc in ccs {
        for a in values {
            for b in values {
                let f = func(
                    1,
                    vec![
                        (
                            "entry",
                            vec![mov(v(0), imm(a)), cmp(v(0), imm(b)), bcc(cc, "taken")],
                        ),
                        ("fall", ret(imm(1))),
                        ("taken", ret(imm(2))),
                    ],
                );
                check("sccp", &f);
            }
        }
    }
}

#[test]
fn sccp_leaves_parity_conditions_alone() {
    let f = func(
        1,
        vec![
            (
                "entry",
                vec![
                    mov(v(0), imm(10)),
                    cmp(v(0), imm(4)),
                    bcc(Cc::Parity, "taken"),
                ],
            ),
            ("fall", ret(imm(1))),
            ("taken", ret(imm(2))),
        ],
    );
    let mut out = f.clone();
    SCCPPass::new().run_on_function(&mut out).unwrap();
    assert!(
        out.blocks[0]
            .instructions
            .iter()
            .any(|i| matches!(i, I::BranchCc { cc: Cc::Parity, .. })),
        "a condition the pass cannot evaluate must be left untouched"
    );
}

#[test]
fn sccp_forgets_a_constant_when_the_register_is_reloaded() {
    // F12: the load redefines v0.
    let f = func(
        1,
        vec![
            (
                "entry",
                vec![
                    store(slot(-8), imm(5)),
                    mov(v(0), imm(0)),
                    load(v(0), slot(-8)),
                    cmp(v(0), imm(0)),
                    bcc(Cc::Equal, "zero"),
                ],
            ),
            ("nonzero", ret(imm(1))),
            ("zero", ret(imm(2))),
        ],
    );
    check("sccp", &f);
}

#[test]
fn sccp_follows_executable_edges_past_the_entry_block() {
    // F13: v0 is constant on the only executable path into `check`.
    let f = func(
        1,
        vec![
            ("entry", vec![mov(v(0), imm(3)), br("check")]),
            ("check", vec![cmp(v(0), imm(3)), bcc(Cc::Equal, "yes")]),
            ("no", ret(imm(1))),
            ("yes", ret(imm(2))),
        ],
    );
    let out = check("sccp", &f);
    assert!(
        !out.blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .any(|i| matches!(i, I::BranchCc { .. })),
        "the branch in a non-entry block is decidable"
    );
}

#[test]
fn sccp_meets_conflicting_values_at_joins() {
    // v1 is 1 or 2 depending on an unknown load, so the join is not constant.
    let f = func(
        2,
        vec![
            (
                "entry",
                vec![load(v(0), slot(-8)), cmp(v(0), imm(0)), bcc(Cc::Equal, "a")],
            ),
            ("b", vec![mov(v(1), imm(2)), br("join")]),
            ("a", vec![mov(v(1), imm(1)), br("join")]),
            ("join", vec![cmp(v(1), imm(2)), bcc(Cc::Equal, "two")]),
            ("one", ret(imm(10))),
            ("two", ret(imm(20))),
        ],
    );
    let out = check("sccp", &f);
    assert!(
        out.blocks
            .iter()
            .find(|b| b.label == "join")
            .unwrap()
            .instructions
            .iter()
            .any(|i| matches!(i, I::BranchCc { .. }))
    );
}

#[test]
fn sccp_does_not_treat_a_loop_counter_as_constant() {
    let f = func(
        1,
        vec![
            ("entry", vec![mov(v(0), imm(0)), br("head")]),
            ("head", vec![cmp(v(0), imm(5)), bcc(Cc::Equal, "done")]),
            ("body", vec![add(v(0), imm(1)), br("head")]),
            ("done", ret(v(0))),
        ],
    );
    check("sccp", &f);
}

#[test]
fn sccp_respects_operand_width() {
    // In a 2-byte register 65_535 and -1 are the same pattern: signed
    // comparison sees -1, so `v0 < 0` holds.
    let mut f = func(
        1,
        vec![
            (
                "entry",
                vec![
                    mov(v(0), imm(65_535)),
                    cmp(v(0), imm(0)),
                    bcc(Cc::LessThan, "neg"),
                ],
            ),
            ("pos", ret(imm(1))),
            ("neg", ret(imm(2))),
        ],
    );
    f.set_vreg_width(VirtualRegister(0), 2);
    SCCPPass::new().run_on_function(&mut f).unwrap();
    assert!(
        !matches!(f.blocks[0].successors.as_slice(), [only] if *only == 1),
        "must not decide `not taken` from the untruncated value"
    );
}

// ------------------------------------------------------------------ Siblings

#[test]
fn cse_forgets_a_loaded_value_when_its_register_changes() {
    let mut body = vec![
        store(slot(-8), imm(5)),
        load(v(0), slot(-8)),
        add(v(0), imm(1)),
        load(v(1), slot(-8)),
    ];
    body.extend(ret(v(1)));
    check("cse", &func(2, vec![("entry", body)]));
}

#[test]
fn gvn_forgets_an_expression_when_its_representative_changes() {
    let mut body = vec![
        load(v(0), slot(-8)),
        mov(v(1), v(0)),
        add(v(1), imm(3)),
        add(v(1), imm(10)),
        mov(v(2), v(0)),
        add(v(2), imm(3)),
    ];
    body.extend(ret(v(2)));
    check("gvn", &func(3, vec![("entry", body)]));
}

#[test]
fn gvn_does_not_carry_values_past_a_join_that_redefines_them() {
    // `entry` dominates `join`, but `then` changes v1 on the way there.
    let mut join = vec![mov(v(2), v(0)), add(v(2), imm(3))];
    join.extend(ret(v(2)));
    let f = func(
        3,
        vec![
            (
                "entry",
                vec![
                    load(v(0), slot(-8)),
                    mov(v(1), v(0)),
                    add(v(1), imm(3)),
                    cmp(v(0), imm(1)),
                    bcc(Cc::Equal, "join"),
                ],
            ),
            ("then", vec![mov(v(1), imm(77)), br("join")]),
            ("join", join),
        ],
    );
    check("gvn", &f);
}

#[test]
fn store_forwarding_sees_the_source_register_change() {
    let mut body = vec![
        mov(v(0), imm(5)),
        store(slot(-8), v(0)),
        add(v(0), imm(1)),
        load(v(1), slot(-8)),
    ];
    body.extend(ret(v(1)));
    check("load_store_forwarding", &func(2, vec![("entry", body)]));
}

#[test]
fn store_forwarding_sees_an_overlapping_store() {
    let mut body = vec![
        store(slot(-8), imm(0x1111)),
        I::Store {
            dst: slot(-7),
            src: imm(0x22),
            size: 1,
        },
        load(v(0), slot(-8)),
    ];
    body.extend(ret(v(0)));
    check("load_store_forwarding", &func(1, vec![("entry", body)]));
}

#[test]
fn store_forwarding_keeps_narrow_truncation() {
    let mut body = vec![
        mov(v(0), imm(0x1ff)),
        I::Store {
            dst: slot(-8),
            src: v(0),
            size: 1,
        },
        I::Load {
            dst: v(1),
            src: slot(-8),
            size: 1,
        },
    ];
    body.extend(ret(v(1)));
    check("load_store_forwarding", &func(2, vec![("entry", body)]));
}

#[test]
fn dse_keeps_a_store_read_by_an_arithmetic_operand() {
    let mut body = vec![
        store(slot(-8), imm(5)),
        mov(v(0), imm(1)),
        add(v(0), slot(-8)),
        store(slot(-8), imm(6)),
    ];
    body.extend(ret(v(0)));
    check("dse", &func(1, vec![("entry", body)]));
}

#[test]
fn dse_removes_the_right_stores_when_they_die_out_of_order() {
    let mut body = vec![
        store(slot(-8), imm(1)),
        store(slot(-16), imm(2)),
        store(slot(-16), imm(3)),
        store(slot(-8), imm(4)),
        load(v(0), slot(-16)),
    ];
    body.extend(ret(v(0)));
    check("dse", &func(1, vec![("entry", body)]));
}

#[test]
fn licm_does_not_hoist_a_conditional_assignment() {
    // `found = 1` runs only when the condition holds.
    let f = func(
        3,
        vec![
            (
                "entry",
                vec![mov(v(0), imm(0)), mov(v(1), imm(0)), br("head")],
            ),
            (
                "head",
                vec![cmp(v(0), imm(5)), bcc(Cc::GreaterOrEqual, "done")],
            ),
            ("body", vec![cmp(v(0), imm(100)), bcc(Cc::NotEqual, "next")]),
            ("hit", vec![mov(v(1), imm(1)), br("next")]),
            ("next", vec![add(v(0), imm(1)), br("head")]),
            ("done", ret(v(1))),
        ],
    );
    check("licm", &f);
}

#[test]
fn licm_does_not_hoist_over_a_first_iteration_read() {
    let f = func(
        3,
        vec![
            (
                "entry",
                vec![
                    mov(v(0), imm(0)),
                    mov(v(1), imm(50)),
                    mov(v(2), imm(0)),
                    br("loop"),
                ],
            ),
            (
                "loop",
                vec![
                    add(v(2), v(1)),
                    mov(v(1), imm(1)),
                    add(v(0), imm(1)),
                    cmp(v(0), imm(3)),
                    bcc(Cc::LessThan, "loop"),
                ],
            ),
            ("done", ret(v(2))),
        ],
    );
    check("licm", &f);
}

#[test]
fn constant_folding_keeps_the_carry_an_adc_reads() {
    let mut body = vec![
        mov(v(0), imm(-1)),
        mov(v(1), imm(0)),
        add(v(0), imm(1)),
        I::AddWithCarry {
            dst: v(1),
            src: imm(0),
        },
    ];
    body.extend(ret(v(1)));
    let f = func(2, vec![("entry", body)]);
    for pass in [
        "constant_folding",
        "gvn",
        "strength_reduction",
        "sccp",
        "pipeline_o3",
    ] {
        check(pass, &f);
    }
}

#[test]
fn identities_do_not_delete_an_instruction_whose_flags_are_read() {
    let f = func(
        1,
        vec![
            (
                "entry",
                vec![
                    mov(v(0), imm(0)),
                    I::Sub {
                        dst: v(0),
                        src: imm(0),
                    },
                    bcc(Cc::Equal, "zero"),
                ],
            ),
            ("nonzero", ret(imm(1))),
            ("zero", ret(imm(2))),
        ],
    );
    for pass in [
        "strength_reduction",
        "peephole",
        "constant_folding",
        "pipeline_o3",
    ] {
        check(pass, &f);
    }
}

#[test]
fn peephole_zero_idiom_does_not_split_an_add_from_its_adc() {
    let mut body = vec![
        mov(v(0), imm(-1)),
        mov(v(1), imm(5)),
        add(v(0), imm(1)),
        mov(v(2), imm(0)),
        I::AddWithCarry {
            dst: v(1),
            src: v(2),
        },
    ];
    body.extend(ret(v(1)));
    check("peephole", &func(3, vec![("entry", body)]));
}

#[test]
fn cmov_keeps_other_empty_blocks_that_are_branch_targets() {
    let f = func(
        2,
        vec![
            (
                "entry",
                vec![
                    mov(v(1), imm(1)),
                    load(v(0), slot(-8)),
                    cmp(v(0), imm(0)),
                    bcc(Cc::NotEqual, "set"),
                    br("merge"),
                ],
            ),
            ("set", vec![mov(v(1), imm(2)), br("merge")]),
            (
                "merge",
                vec![cmp(v(1), imm(9)), bcc(Cc::NotEqual, "landing")],
            ),
            ("other", ret(imm(3))),
            ("landing", vec![]),
            ("end", ret(v(1))),
        ],
    );
    check("cmov", &f);
}

#[test]
fn copy_propagation_forgets_a_copy_when_its_source_changes() {
    let mut body = vec![
        mov(v(0), imm(1)),
        mov(v(1), v(0)),
        mov(v(0), imm(2)),
        mov(v(2), v(1)),
    ];
    body.extend(ret(v(2)));
    check("copy_prop", &func(3, vec![("entry", body)]));
}

#[test]
fn dce_keeps_the_mask_of_a_vector_select() {
    let mut f = func(
        3,
        vec![(
            "entry",
            vec![
                mov(v(0), v(1)),
                I::VectorSelect {
                    dst: v(2),
                    src: v(1),
                    mask: v(0),
                    vec_type: adesh_codegen::opt::VectorType::v2i64(),
                },
                I::Return,
            ],
        )],
    );
    DeadCodeElimination::new().run(&mut f);
    assert_eq!(f.blocks[0].instructions[0], mov(v(0), v(1)));
}

#[test]
fn cmov_does_not_overwrite_an_address_the_compare_uses() {
    let field = Op::Memory {
        base: MachineRegister::Virtual(VirtualRegister(0)),
        offset: 8,
        index: None,
    };
    let mut f = func(
        3,
        vec![
            (
                "entry",
                vec![cmp(field, v(1)), bcc(Cc::Equal, "then"), br("else")],
            ),
            ("then", vec![mov(v(0), v(1)), br("merge")]),
            ("else", vec![mov(v(0), v(2)), br("merge")]),
            ("merge", ret(v(0))),
        ],
    );
    let before = f.clone();
    ConditionalMovePass::new().run_on_function(&mut f).unwrap();
    assert_eq!(f.blocks[0].instructions, before.blocks[0].instructions);
}

#[test]
fn scheduler_sees_memory_operands_of_float_arithmetic() {
    let xmm = |n| Op::Register(MachineRegister::Physical(PhysicalRegister::xmm(n)));
    let f = func(
        0,
        vec![(
            "entry",
            vec![
                I::FDiv {
                    dst: xmm(2),
                    src: xmm(3),
                    size: 8,
                },
                store(slot(-8), xmm(2)),
                I::FAdd {
                    dst: xmm(0),
                    src: slot(-8),
                    size: 8,
                },
                I::FDiv {
                    dst: xmm(0),
                    src: xmm(1),
                    size: 8,
                },
                I::Return,
            ],
        )],
    );
    let out = BasicBlockScheduler::new().schedule_block(&f.blocks[0]);
    let at = |want: &I| out.iter().position(|i| i == want).unwrap();
    let insts = &f.blocks[0].instructions;
    assert!(at(&insts[1]) < at(&insts[2]), "load moved above its store");
}

#[test]
fn inliner_rejects_a_callee_that_holds_its_frame_address() {
    let mut callee = func(0, vec![("entry", ret(imm(1)))]);
    callee.name = "callee".into();
    callee.frame_address_taken = true;
    let call = I::Call {
        target: Op::Symbol("callee".into()),
        num_args: 0,
    };
    let mut caller = func(0, vec![("entry", vec![call.clone(), I::Return])]);
    caller.name = "main".into();
    let mut module = NativeModule::new("m");
    module.add_function(caller);
    module.add_function(callee);
    LtoEngine::optimize(&mut module, &LtoConfig::default());
    assert_eq!(module.functions[0].blocks[0].instructions[0], call);
}

#[test]
fn inliner_gives_the_callee_its_own_stack_slots() {
    let mut callee = func(
        1,
        vec![(
            "entry",
            vec![
                store(slot(-8), imm(1)),
                store(slot(-16), imm(2)),
                load(v(0), slot(-16)),
                mov(Op::phys(0), v(0)),
                I::Return,
            ],
        )],
    );
    callee.name = "callee".into();
    callee.stack_size = 16;
    let mut caller = func(
        1,
        vec![(
            "entry",
            vec![
                store(slot(-8), imm(40)),
                I::Call {
                    target: Op::Symbol("callee".into()),
                    num_args: 0,
                },
                load(v(0), slot(-8)),
                mov(Op::phys(0), v(0)),
                I::Return,
            ],
        )],
    );
    caller.name = "main".into();
    caller.is_exported = true;
    caller.stack_size = 8;
    let mut module = NativeModule::new("m");
    module.add_function(caller);
    module.add_function(callee);
    LtoEngine::optimize(&mut module, &LtoConfig::default());
    let main = module.functions.iter().find(|f| f.name == "main").unwrap();
    assert!(
        !main.blocks[0]
            .instructions
            .iter()
            .any(|i| matches!(i, I::Call { .. })),
        "the leaf callee is inlined"
    );
    assert_eq!(run(main).unwrap().unwrap().result, 40);
}

#[test]
fn inliner_preserves_index_scale_and_register_metadata() {
    let mut callee = func(
        2,
        vec![(
            "entry",
            vec![
                I::Load {
                    dst: v(0),
                    src: Op::Memory {
                        base: MachineRegister::Virtual(VirtualRegister(0)),
                        offset: 0,
                        index: Some((MachineRegister::Virtual(VirtualRegister(1)), 8)),
                    },
                    size: 8,
                },
                I::Return,
            ],
        )],
    );
    callee.name = "callee".into();
    callee.set_vreg_width(VirtualRegister(1), 4);
    let mut caller = func(
        0,
        vec![(
            "entry",
            vec![
                I::Call {
                    target: Op::Symbol("callee".into()),
                    num_args: 0,
                },
                I::Return,
            ],
        )],
    );
    caller.name = "main".into();
    caller.is_exported = true;
    let mut module = NativeModule::new("m");
    module.add_function(caller);
    module.add_function(callee);
    LtoEngine::optimize(&mut module, &LtoConfig::default());
    let main = module.functions.iter().find(|f| f.name == "main").unwrap();
    let index = main.blocks[0]
        .instructions
        .iter()
        .find_map(|i| match i {
            I::Load {
                src:
                    Op::Memory {
                        index: Some((r, scale)),
                        ..
                    },
                ..
            } => Some((*r, *scale)),
            _ => None,
        })
        .expect("inlined load");
    assert_eq!(index.1, 8, "scale survives inlining");
    let MachineRegister::Virtual(index_reg) = index.0 else {
        panic!("index stays virtual")
    };
    assert_eq!(main.vreg_width(index_reg, 8), 4, "width survives inlining");
}

#[test]
fn inlined_vregs_keep_the_float_class() {
    let mut f = func(0, vec![("entry", ret(imm(0)))]);
    let fp = f.alloc_fp_vreg();
    assert_eq!(f.vreg_class(fp), RegisterClass::Float);
    let _ = PhysicalRegister(0);
}

// ------------------------------------------------------------------ Random programs

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*: deterministic, no dependency.
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Registers that random instructions read and write.
const VREGS: u32 = 5;
/// Two registers that hold pointers, which may overlap.
const POINTERS: std::ops::Range<u32> = 5..7;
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

fn random_imm(r: &mut Rng) -> i64 {
    [0, 1, 2, 3, 4, 8, -1, 5, 16, i64::MAX, i64::MIN, 1 << 40][r.below(12) as usize]
}
fn random_reg(r: &mut Rng) -> Op {
    v(r.below(u64::from(VREGS)) as u32)
}
fn random_memory(r: &mut Rng) -> Op {
    let pointer = POINTERS.start + r.below(2) as u32;
    Op::Memory {
        base: MachineRegister::Virtual(VirtualRegister(pointer)),
        offset: [0, 4, 8, 12][r.below(4) as usize],
        index: None,
    }
}
fn random_src(r: &mut Rng) -> Op {
    match r.below(6) {
        5 => random_memory(r),
        0 | 1 => imm(random_imm(r)),
        2 => slot(-8 * (1 + r.below(4) as i32)),
        _ => random_reg(r),
    }
}

/// Instructions that never touch the flags, legal between a compare and its use.
fn random_flag_neutral(r: &mut Rng) -> I {
    let s = slot(-8 * (1 + r.below(4) as i32));
    match r.below(6) {
        0 => load(random_reg(r), s),
        1 => store(s, random_reg(r)),
        2 => load(random_reg(r), random_memory(r)),
        3 => store(random_memory(r), random_reg(r)),
        _ => mov(random_reg(r), random_src(r)),
    }
}

fn random_inst(r: &mut Rng, out: &mut Vec<I>) {
    let dst = random_reg(r);
    let src = random_src(r);
    match r.below(26) {
        0 | 1 => out.push(add(dst, src)),
        2 => out.push(I::Sub { dst, src }),
        3 => out.push(I::Mul { dst, src }),
        4 => out.push(I::And { dst, src }),
        5 => out.push(I::Or { dst, src }),
        6 => out.push(I::Xor { dst, src }),
        7 => out.push(I::Shl {
            dst,
            src: imm(r.below(64) as i64),
        }),
        8 => out.push(I::Sar {
            dst,
            src: imm(r.below(64) as i64),
        }),
        9 => {
            out.push(cmp(random_reg(r), src));
            if r.below(2) == 0 {
                out.push(random_flag_neutral(r));
            }
            let cc = CCS[r.below(12) as usize];
            out.push(I::SetCc { dst, cc });
        }
        10 => {
            out.push(add(dst, src));
            if r.below(2) == 0 {
                out.push(mov(random_reg(r), imm(0)));
            }
            out.push(I::AddWithCarry {
                dst: random_reg(r),
                src: imm(0),
            });
        }
        11 => {
            out.push(I::Call {
                target: Op::Symbol(["observe", "may_throw"][r.below(2) as usize].into()),
                num_args: 0,
            });
            // The result is in a fixed register until something else calls.
            if r.below(2) == 0 {
                out.push(random_flag_neutral(r));
                out.push(mov(dst, Op::phys(0)));
            }
        }
        14 => {
            out.push(cmp(random_reg(r), src));
            for _ in 0..=r.below(2) {
                out.push(I::CMov {
                    dst: random_reg(r),
                    src: random_reg(r),
                    cc: CCS[r.below(12) as usize],
                });
            }
        }
        15 => {
            out.push(I::Sub { dst, src });
            out.push(I::SubWithBorrow {
                dst: random_reg(r),
                src: random_src(r),
            });
        }
        16 => out.push(I::Neg { dst }),
        17 => out.push(I::Not { dst }),
        18 => out.push(I::Shr {
            dst,
            src: imm(r.below(64) as i64),
        }),
        19 => out.push(I::Store {
            dst: random_memory(r),
            src: random_reg(r),
            size: [1, 2, 4, 8][r.below(4) as usize],
        }),
        20 => out.push(I::Load {
            dst,
            src: random_memory(r),
            size: [1, 2, 4, 8][r.below(4) as usize],
        }),
        21 => {
            let pointer = v(POINTERS.start + r.below(2) as u32);
            out.push(add(pointer, imm(if r.below(2) == 0 { 4 } else { -4 })));
        }
        12 => out.push(I::Store {
            dst: slot(-(1 + r.below(32) as i32) - 4),
            src,
            size: [1, 2, 4, 8][r.below(4) as usize].min(4),
        }),
        13 => out.push(I::Load {
            dst,
            src: slot(-(1 + r.below(28) as i32) - 4),
            size: [1, 2, 4][r.below(3) as usize],
        }),
        _ => out.push(random_flag_neutral(r)),
    }
}

fn random_function(seed: u64) -> MachineFunction {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let n = 2 + r.below(6) as usize;
    let mut f = MachineFunction::new(format!("rand_{seed}"));
    f.blocks.clear();
    for b in 0..n {
        let id = f.create_block(format!("b{b}"));
        let mut insts = Vec::new();
        if b == 0 {
            for x in 0..VREGS {
                insts.push(mov(v(x), imm(random_imm(&mut r))));
            }
            // Values the optimizer cannot see through.
            insts.push(load(v(0), slot(-64)));
            for (register, (pointer, _)) in POINTERS.zip(POINTER_SLOTS) {
                insts.push(load(v(register), slot(pointer)));
            }
        }
        for _ in 0..r.below(8) {
            random_inst(&mut r, &mut insts);
        }
        if b + 1 == n {
            insts.extend(ret(random_reg(&mut r)));
        } else {
            match r.below(5) {
                0 => {}
                1 => insts.push(br(&format!(
                    "b{}",
                    b + 1 + r.below((n - b - 1) as u64) as usize
                ))),
                k => {
                    insts.push(cmp(random_reg(&mut r), random_src(&mut r)));
                    if r.below(3) == 0 {
                        insts.push(random_flag_neutral(&mut r));
                    }
                    let cc = CCS[r.below(12) as usize];
                    // Mostly forward, sometimes a back edge to form loops.
                    let target = r.below(n as u64);
                    insts.push(bcc(cc, &format!("b{target}")));
                    if r.below(3) == 0 {
                        // Two branches on one comparison.
                        let cc = CCS[r.below(12) as usize];
                        let target = b + 1 + r.below((n - b - 1) as u64) as usize;
                        insts.push(bcc(cc, &format!("b{target}")));
                    }
                    if k == 4 {
                        insts.push(br(&format!(
                            "b{}",
                            b + 1 + r.below((n - b - 1) as u64) as usize
                        )));
                    }
                }
            }
        }
        f.blocks[id as usize].instructions = insts;
    }
    for _ in 0..POINTERS.end {
        f.alloc_vreg();
    }
    // Some blocks are guarded by a later block.
    if r.below(2) == 0 {
        let pad = 1 + r.below(n as u64 - 1) as usize;
        let label = f.blocks[pad].label.clone();
        f.blocks[pad].is_landing_pad = true;
        f.eh_landing_pads
            .insert(label.clone(), MachineEhKind::Catch);
        for block in &mut f.blocks[..pad] {
            if r.below(3) > 0 {
                block.eh_landing_pad = Some(label.clone());
            }
        }
    }
    f.split_side_exits();
    f.stack_size = 64;
    f.rebuild_cfg();
    f
}

/// `ADESH_IR_SEEDS=from..to` runs other seeds.
fn check_random_programs(part: u64) {
    let from_env = std::env::var("ADESH_IR_SEEDS").ok().and_then(|range| {
        let (from, to) = range.split_once("..")?;
        Some((from.parse::<u64>().ok()?, to.parse::<u64>().ok()?))
    });
    let (first, last) = from_env.unwrap_or((1, 16_000));
    let mut failures: Vec<String> = Vec::new();
    let mut executed = 0usize;
    let all = passes();
    let mut failing: HashMap<&str, usize> = HashMap::new();
    let mut programs = 0;
    for seed in (first..=last).filter(|seed| seed % 4 == part) {
        programs += 1;
        let f = random_function(seed);
        let before = run(&f).unwrap_or_else(|e| panic!("seed {seed}: bad generator: {e}"));
        let Some(before) = before else { continue };
        executed += 1;
        for (name, apply) in &all {
            let mut out = f.clone();
            apply(&mut out);
            let verified = MachineIRVerifier::verify(&out).map_err(|e| e.to_string());
            let after = run(&out);
            if verified.is_err() || after != Ok(Some(before.clone())) {
                let count = failing.entry(name).or_default();
                *count += 1;
                if *count == 1 {
                    failures.push(format!(
                        "{name}: seed {seed}: expected {before:?}, got {after:?}, verify {verified:?}"
                    ));
                }
            }
        }
    }
    assert!(
        executed * 2 > programs,
        "generator produced too few usable programs"
    );
    assert!(
        failures.is_empty(),
        "failure counts {failing:?}\nfirst failures:\n{}",
        failures.join("\n")
    );
}

#[test]
fn random_programs_behave_the_same_after_every_pass_1() {
    check_random_programs(0);
}

#[test]
fn random_programs_behave_the_same_after_every_pass_2() {
    check_random_programs(1);
}

#[test]
fn random_programs_behave_the_same_after_every_pass_3() {
    check_random_programs(2);
}

#[test]
fn random_programs_behave_the_same_after_every_pass_4() {
    check_random_programs(3);
}

/// Every instruction that is not opaque either leaves the flags alone or ends
/// their life; only a shift may do either.
#[test]
fn flag_queries_do_not_contradict_each_other() {
    let instructions = [
        I::Nop,
        mov(v(0), v(1)),
        load(v(0), slot(-8)),
        store(slot(-8), v(0)),
        add(v(0), v(1)),
        cmp(v(0), v(1)),
        bcc(Cc::Equal, "a"),
        br("a"),
        I::Return,
        I::Not { dst: v(0) },
        I::Neg { dst: v(0) },
        I::Mul {
            dst: v(0),
            src: v(1),
        },
        I::SetCc {
            dst: v(0),
            cc: Cc::Equal,
        },
        I::Shl {
            dst: v(0),
            src: v(1),
        },
        I::Shl {
            dst: v(0),
            src: imm(3),
        },
    ];
    for inst in instructions {
        assert!(
            !(inst.overwrites_flags() && inst.preserves_flags()),
            "{inst:?} cannot both keep and end the flags"
        );
    }
}

/// `shl eax, 32` shifts by zero, which leaves the flags as they were.
#[test]
fn a_shift_by_a_multiple_of_the_register_width_keeps_earlier_flags_alive() {
    for (count, live) in [(0, true), (32, true), (64, true), (1, false), (33, false)] {
        let f = func(
            2,
            vec![
                (
                    "entry",
                    vec![
                        cmp(v(0), imm(1)),
                        I::Shl {
                            dst: v(1),
                            src: imm(count),
                        },
                        bcc(Cc::Equal, "taken"),
                        br("done"),
                    ],
                ),
                ("taken", ret(v(1))),
                ("done", ret(v(0))),
            ],
        );
        assert_eq!(f.flags_live_after()[0][0], live, "count {count}");
    }
}

/// Flags travel around a loop, through several exits and into both arms.
#[test]
fn flags_stay_live_across_branches_loops_and_merges() {
    let f = func(
        2,
        vec![
            ("entry", vec![cmp(v(0), imm(1)), br("head")]),
            // Reached with the flags of `entry` or of `body`.
            (
                "head",
                vec![
                    bcc(Cc::Equal, "first"),
                    bcc(Cc::LessThan, "second"),
                    br("body"),
                ],
            ),
            ("body", vec![mov(v(1), v(0)), cmp(v(1), imm(9)), br("head")]),
            (
                "first",
                vec![
                    I::SetCc {
                        dst: v(1),
                        cc: Cc::Below,
                    },
                    br("end"),
                ],
            ),
            ("second", vec![mov(v(1), imm(0)), br("end")]),
            ("end", ret(v(1))),
        ],
    );
    let live = f.flags_live_after();
    assert_eq!(live[0], [true, true], "entry");
    // `first` still reads them after both branches of `head` were tested.
    assert!(live[1][0], "between the two branches");
    assert!(!live[1][2], "body compares again");
    assert_eq!(live[2], [false, true, true], "back edge");
    assert_eq!(live[3], [false, false], "first");
    assert_eq!(live[4], [false, false], "second");
}

/// A result stored to memory reads the registers of its address.
#[test]
fn a_result_in_memory_uses_its_address() {
    let address = adesh_codegen::machine_ir::MachineRegister::Virtual(VirtualRegister(3));
    let memory = || Op::Memory {
        base: address,
        offset: 8,
        index: None,
    };
    for inst in [
        I::SetCc {
            dst: memory(),
            cc: Cc::Equal,
        },
        I::Pop { dst: memory() },
        I::TlsAddress {
            dst: memory(),
            symbol: "t".into(),
        },
    ] {
        assert_eq!(inst.uses(), [address], "{inst:?}");
        assert!(inst.defs().is_empty(), "{inst:?}");
    }
}
