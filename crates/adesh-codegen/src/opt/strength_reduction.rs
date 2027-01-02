//! Strength Reduction & Addressing-Mode Synthesis Pass.
//!
//! Replaces expensive operations (such as multiplications by powers of two)
//! with cheap shifts, and synthesizes x86-64 LEA addressing mode calculations.

use crate::error::CodegenError;
use crate::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
};
use crate::opt::dead_values::live_after;
use crate::opt::pass::MachinePass;

/// Compute Granlund-Montgomery unsigned 64-bit division magic constants `(M, shift, add_indicator)`
/// for any non-power-of-two divisor `d >= 3`.
///
/// Matches Hacker's Delight `magicu2` (`W = 64`):
/// - When `!add_indicator`: `n / d == (mulhi_u64(n, M) >> shift)`
/// - When `add_indicator`:  `n / d == ((mulhi_u64(n, M) + ((n - mulhi_u64(n, M)) >> 1)) >> (shift - 1))`
pub fn magic_u64(d: u64) -> (u64, u32, bool) {
    debug_assert!(d >= 3 && !d.is_power_of_two());
    let d128 = d as u128;
    let two63 = 1u128 << 63;
    let two64 = 1u128 << 64;
    let nc = (two64 - 1) - ((two64 - d128) % d128);

    let mut p: u32 = 63;
    let mut q1 = two63 / nc;
    let mut r1 = two63 - q1 * nc;
    let mut q2 = (two63 - 1) / d128;
    let mut r2 = (two63 - 1) - q2 * d128;

    loop {
        p += 1;
        if r1 >= nc - r1 {
            q1 = 2 * q1 + 1;
            r1 = 2 * r1 - nc;
        } else {
            q1 *= 2;
            r1 *= 2;
        }
        if r2 + 1 >= d128 - r2 {
            q2 = 2 * q2 + 1;
            r2 = 2 * r2 + 1 - d128;
        } else {
            q2 *= 2;
            r2 = 2 * r2 + 1;
        }
        let delta = d128 - 1 - r2;
        if p >= 128 || q1 > delta || (q1 == delta && r1 > 0) {
            break;
        }
    }

    let m_full = q2 + 1;
    let add_indicator = m_full >= two64;
    let shift = p - 64;
    (m_full as u64, shift, add_indicator)
}

/// The multiplier and shift for signed 64-bit division by `d >= 3`.
///
/// Hacker's Delight, 10-1: with the smallest `p >= 64` for which
/// `2^p > nc * (d - 2^p mod d)`, `n / d` is the high word of `n * M`, shifted
/// right by `p - 64`, plus one if `n` is negative.
fn magic_i64(d: u64) -> (u64, u32) {
    let d = u128::from(d);
    let two63 = 1u128 << 63;
    let nc = two63 - 1 - two63 % d;
    let mut p = 64;
    loop {
        let power = 1u128 << p;
        let missing = d - power % d;
        if power > nc * missing {
            return (((power + missing) / d) as u64, p - 64);
        }
        p += 1;
    }
}

/// `n / d`, or `n % d`, rounded towards zero, without a division. `n` is a
/// register of 64 bits and `d >= 2`.
fn signed_by_constant(
    func: &mut MachineFunction,
    n: &MachineOperand,
    d: i64,
    is_remainder: bool,
) -> Vec<MachineInstruction> {
    use MachineInstruction as I;
    let mut new = || MachineOperand::Register(MachineRegister::Virtual(func.alloc_vreg()));
    let imm = MachineOperand::Immediate;
    let copy = |dst: &MachineOperand, src: &MachineOperand| I::Move {
        dst: dst.clone(),
        src: src.clone(),
    };
    let mut insts = Vec::new();
    if (d as u64).is_power_of_two() {
        // Negative numbers get `d - 1` added, which rounds towards zero.
        let shift = i64::from(d.trailing_zeros());
        let extra = new();
        insts.push(copy(&extra, n));
        insts.push(I::Sar {
            dst: extra.clone(),
            src: imm(63),
        });
        insts.push(I::Shr {
            dst: extra.clone(),
            src: imm(64 - shift),
        });
        insts.push(I::Add {
            dst: n.clone(),
            src: extra.clone(),
        });
        if is_remainder {
            let mask = new();
            insts.push(copy(&mask, &imm(d - 1)));
            insts.push(I::And {
                dst: n.clone(),
                src: mask,
            });
            insts.push(I::Sub {
                dst: n.clone(),
                src: extra,
            });
        } else {
            insts.push(I::Sar {
                dst: n.clone(),
                src: imm(shift),
            });
        }
        return insts;
    }
    let (magic, shift) = magic_i64(d as u64);
    let (quotient, sign, part) = (new(), new(), new());
    insts.push(copy(&sign, n));
    insts.push(I::Sar {
        dst: sign.clone(),
        src: imm(63),
    });
    insts.push(copy(&quotient, n));
    insts.push(I::UMulHigh {
        dst: quotient.clone(),
        src: imm(magic as i64),
    });
    // The unsigned product is too large by `magic` for a negative `n`. If
    // `magic` counts as negative itself, the two corrections by `n` cancel out.
    insts.push(copy(&part, &imm(magic as i64)));
    insts.push(I::And {
        dst: part.clone(),
        src: sign.clone(),
    });
    insts.push(I::Sub {
        dst: quotient.clone(),
        src: part,
    });
    if shift > 0 {
        insts.push(I::Sar {
            dst: quotient.clone(),
            src: imm(i64::from(shift)),
        });
    }
    insts.push(I::Sub {
        dst: quotient.clone(),
        src: sign,
    });
    if is_remainder {
        insts.push(I::Mul {
            dst: quotient.clone(),
            src: imm(d),
        });
        insts.push(I::Sub {
            dst: n.clone(),
            src: quotient,
        });
    } else {
        insts.push(copy(n, &quotient));
    }
    insts
}

#[derive(Default)]
pub struct StrengthReductionPass {
    /// Native register width in bytes, when the target is known.
    word_bytes: Option<u8>,
    /// Whether to replace divisions of numbers that may be negative. They are
    /// longer than those of positive ones, so the pipeline first finds out
    /// which numbers are positive.
    pub(super) expand_signed: bool,
}

impl StrengthReductionPass {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_word_bytes(word_bytes: Option<u8>) -> Self {
        Self {
            word_bytes,
            expand_signed: false,
        }
    }
}

/// `x % 2^k == 0` asks for the low bits of `x`, whatever its sign. Only the
/// remainder itself depends on the sign, so nothing else may read it.
fn divisibility(func: &mut MachineFunction) -> bool {
    type Inst = MachineInstruction;
    let question = |insts: &[Inst]| match insts {
        [
            Inst::Mod {
                dst: dst @ MachineOperand::Register(MachineRegister::Virtual(reg)),
                src: MachineOperand::Immediate(by),
            },
            Inst::Compare {
                lhs,
                rhs: MachineOperand::Immediate(0),
            },
            Inst::BranchCc {
                cc: ConditionCode::Equal | ConditionCode::NotEqual,
                ..
            },
            Inst::Branch { .. },
        ] if lhs == dst && *by >= 2 && (*by as u64).is_power_of_two() => Some((*reg, *by)),
        _ => None,
    };
    let at_end = |insts: &[Inst]| question(&insts[insts.len().saturating_sub(4)..]);
    if !func
        .blocks
        .iter()
        .any(|b| at_end(&b.instructions).is_some())
    {
        return false;
    }
    func.rebuild_cfg();
    let live = live_after(func);
    let flags = func.flags_live_after();
    let mut changed = false;
    for (index, block) in func.blocks.iter_mut().enumerate() {
        let Some((reg, by)) = at_end(&block.instructions) else {
            continue;
        };
        let after = flags[index].last().copied().unwrap_or(true);
        if after || live[index].has(reg) || func.vreg_widths.contains_key(&reg) {
            continue;
        }
        let at = block.instructions.len() - 4;
        block.instructions[at] = Inst::And {
            dst: MachineOperand::Register(MachineRegister::Virtual(reg)),
            src: MachineOperand::Immediate(by - 1),
        };
        changed = true;
    }
    changed
}

impl MachinePass for StrengthReductionPass {
    fn name(&self) -> &'static str {
        "StrengthReduction"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let mut changed = self.expand_signed && divisibility(func);
        // Every rewrite below removes or changes the flag result.
        let flags_live = func.flags_live_after();

        for block_idx in 0..func.blocks.len() {
            let old_insts = std::mem::take(&mut func.blocks[block_idx].instructions);
            let mut rewritten = Vec::with_capacity(old_insts.len());

            for (inst_idx, inst) in old_insts.into_iter().enumerate() {
                if flags_live[block_idx][inst_idx] {
                    rewritten.push(inst);
                    continue;
                }
                match inst {
                    // Multiplication by zero/one is an exact two-address
                    // simplification; the destination's previous value is
                    // irrelevant for zero and remains unchanged for one.
                    MachineInstruction::Mul {
                        dst,
                        src: MachineOperand::Immediate(0),
                    } => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(0),
                        });
                        changed = true;
                    }
                    MachineInstruction::Mul {
                        dst: _,
                        src: MachineOperand::Immediate(1),
                    } => {
                        changed = true;
                    }
                    // mul r, 2^k -> shl r, k
                    MachineInstruction::Mul {
                        dst,
                        src: MachineOperand::Immediate(val),
                    } if val > 0 && (val as u64).is_power_of_two() => {
                        let shift = (val as u64).trailing_zeros() as i64;
                        rewritten.push(MachineInstruction::Shl {
                            dst,
                            src: MachineOperand::Immediate(shift),
                        });
                        changed = true;
                    }
                    // mul r, -1 -> neg r (3-cycle imul -> 1-cycle neg)
                    MachineInstruction::Mul {
                        dst,
                        src: MachineOperand::Immediate(-1),
                    } => {
                        rewritten.push(MachineInstruction::Neg { dst });
                        changed = true;
                    }
                    // div/udiv r, 1 -> eliminate (saves 20-90 cycle hardware divide)
                    MachineInstruction::Div {
                        dst: _,
                        src: MachineOperand::Immediate(1),
                    }
                    | MachineInstruction::UDiv {
                        dst: _,
                        src: MachineOperand::Immediate(1),
                    } => {
                        changed = true;
                    }
                    // udiv r, 2^k -> shr r, k (saves 20-90 cycle hardware divide)
                    MachineInstruction::UDiv {
                        dst,
                        src: MachineOperand::Immediate(val),
                    } if val > 0 && (val as u64).is_power_of_two() => {
                        let shift = (val as u64).trailing_zeros() as i64;
                        rewritten.push(MachineInstruction::Shr {
                            dst,
                            src: MachineOperand::Immediate(shift),
                        });
                        changed = true;
                    }
                    // udiv vreg, d (d >= 3, non-pow2) -> Granlund-Montgomery multiply-high + shifts
                    MachineInstruction::UDiv {
                        dst: dst @ MachineOperand::Register(MachineRegister::Virtual(dividend)),
                        src: MachineOperand::Immediate(val),
                    } if val >= 3
                        && !(val as u64).is_power_of_two()
                        // The multiplier is derived for 64-bit dividends.
                        && func
                            .vreg_widths
                            .get(&dividend)
                            .copied()
                            .or(self.word_bytes)
                            .unwrap_or(8)
                            == 8 =>
                    {
                        let (m, shift, add_ind) = magic_u64(val as u64);
                        if !add_ind {
                            rewritten.push(MachineInstruction::UMulHigh {
                                dst: dst.clone(),
                                src: MachineOperand::Immediate(m as i64),
                            });
                            if shift > 0 {
                                rewritten.push(MachineInstruction::Shr {
                                    dst,
                                    src: MachineOperand::Immediate(shift as i64),
                                });
                            }
                        } else {
                            let orig = MachineOperand::Register(MachineRegister::Virtual(
                                func.alloc_vreg(),
                            ));
                            rewritten.push(MachineInstruction::Move {
                                dst: orig.clone(),
                                src: dst.clone(),
                            });
                            rewritten.push(MachineInstruction::UMulHigh {
                                dst: dst.clone(),
                                src: MachineOperand::Immediate(m as i64),
                            });
                            rewritten.push(MachineInstruction::Sub {
                                dst: orig.clone(),
                                src: dst.clone(),
                            });
                            rewritten.push(MachineInstruction::Shr {
                                dst: orig.clone(),
                                src: MachineOperand::Immediate(1),
                            });
                            rewritten.push(MachineInstruction::Add {
                                dst: dst.clone(),
                                src: orig,
                            });
                            if shift > 1 {
                                rewritten.push(MachineInstruction::Shr {
                                    dst,
                                    src: MachineOperand::Immediate((shift - 1) as i64),
                                });
                            }
                        }
                        changed = true;
                    }
                    // umod r, d -> r - r / d * d
                    MachineInstruction::UMod {
                        dst: dst @ MachineOperand::Register(MachineRegister::Virtual(dividend)),
                        src: MachineOperand::Immediate(val),
                    } if self.expand_signed
                        && val >= 3
                        && !(val as u64).is_power_of_two()
                        && !func.vreg_widths.contains_key(&dividend) =>
                    {
                        let quotient =
                            MachineOperand::Register(MachineRegister::Virtual(func.alloc_vreg()));
                        rewritten.push(MachineInstruction::Move {
                            dst: quotient.clone(),
                            src: dst.clone(),
                        });
                        // Becomes a multiplication in the next round.
                        rewritten.push(MachineInstruction::UDiv {
                            dst: quotient.clone(),
                            src: MachineOperand::Immediate(val),
                        });
                        rewritten.push(MachineInstruction::Mul {
                            dst: quotient.clone(),
                            src: MachineOperand::Immediate(val),
                        });
                        rewritten.push(MachineInstruction::Sub { dst, src: quotient });
                        changed = true;
                    }
                    MachineInstruction::Div {
                        dst: dst @ MachineOperand::Register(MachineRegister::Virtual(dividend)),
                        src: MachineOperand::Immediate(val),
                    } if self.expand_signed
                        && val >= 2
                        && !func.vreg_widths.contains_key(&dividend) =>
                    {
                        rewritten.extend(signed_by_constant(func, &dst, val, false));
                        changed = true;
                    }
                    MachineInstruction::Mod {
                        dst: dst @ MachineOperand::Register(MachineRegister::Virtual(dividend)),
                        src: MachineOperand::Immediate(val),
                    } if self.expand_signed
                        && val >= 2
                        && !func.vreg_widths.contains_key(&dividend) =>
                    {
                        rewritten.extend(signed_by_constant(func, &dst, val, true));
                        changed = true;
                    }
                    // mod/umod r, 1 -> mov r, 0 (exact identity)
                    MachineInstruction::Mod {
                        dst,
                        src: MachineOperand::Immediate(1),
                    }
                    | MachineInstruction::UMod {
                        dst,
                        src: MachineOperand::Immediate(1),
                    } => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(0),
                        });
                        changed = true;
                    }
                    // umod r, 2^k -> and r, (2^k - 1) (saves 20-90 cycle hardware divide)
                    MachineInstruction::UMod {
                        dst,
                        src: MachineOperand::Immediate(val),
                    } if val > 0 && (val as u64).is_power_of_two() => {
                        let mask = val - 1;
                        rewritten.push(MachineInstruction::And {
                            dst,
                            src: MachineOperand::Immediate(mask),
                        });
                        changed = true;
                    }
                    // add r, 0 -> eliminate
                    MachineInstruction::Add {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    } => {
                        changed = true;
                    }
                    // sub r, 0 -> eliminate
                    MachineInstruction::Sub { dst, src } if dst == src => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(0),
                        });
                        changed = true;
                    }
                    MachineInstruction::Sub {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    } => {
                        changed = true;
                    }
                    // shl/shr/sar r, 0 -> eliminate
                    MachineInstruction::Shl {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    }
                    | MachineInstruction::Shr {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    }
                    | MachineInstruction::Sar {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    } => {
                        changed = true;
                    }
                    // and r, -1 -> eliminate; and r, r -> eliminate
                    MachineInstruction::And {
                        dst,
                        src: MachineOperand::Immediate(0),
                    } => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(0),
                        });
                        changed = true;
                    }
                    MachineInstruction::And {
                        dst: _,
                        src: MachineOperand::Immediate(-1),
                    } => {
                        changed = true;
                    }
                    MachineInstruction::And { dst, src } if dst == src => {
                        changed = true;
                    }
                    // or r, -1 -> mov r, -1 (breaks false data dependency)
                    MachineInstruction::Or {
                        dst,
                        src: MachineOperand::Immediate(-1),
                    } => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(-1),
                        });
                        changed = true;
                    }
                    MachineInstruction::Or { dst, src } if dst == src => {
                        changed = true;
                    }
                    // or r, 0 | xor r, 0 -> eliminate
                    MachineInstruction::Or {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    }
                    | MachineInstruction::Xor {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    } => {
                        changed = true;
                    }
                    MachineInstruction::Xor { dst, src } if dst == src => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(0),
                        });
                        changed = true;
                    }
                    other => rewritten.push(other),
                }
            }

            func.blocks[block_idx].instructions = rewritten;
        }

        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::{MachineFunction, MachineRegister, VirtualRegister};

    fn vreg(id: u32) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Virtual(VirtualRegister(id)))
    }

    #[test]
    fn simplifies_zero_one_and_self_arithmetic() {
        let mut func = MachineFunction::new("strength_identities");
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Mul {
            dst: vreg(0),
            src: MachineOperand::Immediate(0),
        });
        block.push(MachineInstruction::Mul {
            dst: vreg(1),
            src: MachineOperand::Immediate(1),
        });
        block.push(MachineInstruction::Xor {
            dst: vreg(2),
            src: vreg(2),
        });

        let mut pass = StrengthReductionPass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert!(matches!(
            func.blocks[0].instructions[0],
            MachineInstruction::Move {
                src: MachineOperand::Immediate(0),
                ..
            }
        ));
        assert!(matches!(
            func.blocks[0].instructions[1],
            MachineInstruction::Move {
                src: MachineOperand::Immediate(0),
                ..
            }
        ));
        assert_eq!(func.blocks[0].instructions.len(), 2);
    }

    #[test]
    fn reduces_unsigned_div_mod_pow2_and_mul_neg_one() {
        let mut func = MachineFunction::new("strength_div_mod");
        let block = func.entry_block_mut();
        block.push(MachineInstruction::UDiv {
            dst: vreg(0),
            src: MachineOperand::Immediate(16),
        });
        block.push(MachineInstruction::UMod {
            dst: vreg(1),
            src: MachineOperand::Immediate(8),
        });
        block.push(MachineInstruction::Mul {
            dst: vreg(2),
            src: MachineOperand::Immediate(-1),
        });
        block.push(MachineInstruction::Or {
            dst: vreg(3),
            src: MachineOperand::Immediate(-1),
        });
        block.push(MachineInstruction::UDiv {
            dst: vreg(4),
            src: MachineOperand::Immediate(0),
        });

        let mut pass = StrengthReductionPass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert_eq!(
            func.blocks[0].instructions[0],
            MachineInstruction::Shr {
                dst: vreg(0),
                src: MachineOperand::Immediate(4),
            }
        );
        assert_eq!(
            func.blocks[0].instructions[1],
            MachineInstruction::And {
                dst: vreg(1),
                src: MachineOperand::Immediate(7),
            }
        );
        assert_eq!(
            func.blocks[0].instructions[2],
            MachineInstruction::Neg { dst: vreg(2) }
        );
        assert_eq!(
            func.blocks[0].instructions[3],
            MachineInstruction::Move {
                dst: vreg(3),
                src: MachineOperand::Immediate(-1),
            }
        );
        // Division by zero must remain untouched (preserve trap semantics).
        assert_eq!(
            func.blocks[0].instructions[4],
            MachineInstruction::UDiv {
                dst: vreg(4),
                src: MachineOperand::Immediate(0),
            }
        );
    }

    #[test]
    fn granlund_montgomery_magic_u64_matches_exact_division() {
        let divisors = [
            3u64,
            5,
            6,
            7,
            9,
            10,
            11,
            13,
            17,
            100,
            1000,
            65535,
            (1u64 << 63) + 1,
            u64::MAX - 1,
            u64::MAX,
        ];
        for &d in &divisors {
            let (m, shift, add_ind) = magic_u64(d);
            let samples = [
                0u64,
                1,
                2,
                d - 1,
                d,
                d.saturating_add(1),
                d.saturating_mul(2).saturating_sub(1),
                d.saturating_mul(2),
                u64::MAX / 2,
                u64::MAX - 1,
                u64::MAX,
            ];
            for &n in &samples {
                let hi = (((n as u128) * (m as u128)) >> 64) as u64;
                let got = if !add_ind {
                    hi >> shift
                } else {
                    let t = ((n - hi) >> 1).wrapping_add(hi);
                    t >> (shift - 1)
                };
                assert_eq!(got, n / d, "mismatch for n={n}, d={d}");
            }
        }
    }

    #[test]
    fn strength_reduces_non_pow2_udiv_to_umul_high() {
        let mut func = MachineFunction::new("magic_udiv");
        let v0 = MachineOperand::Register(MachineRegister::Virtual(func.alloc_vreg()));
        func.entry_block_mut().push(MachineInstruction::UDiv {
            dst: v0,
            src: MachineOperand::Immediate(10),
        });
        let mut pass = StrengthReductionPass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert!(
            func.blocks[0]
                .instructions
                .iter()
                .any(|i| matches!(i, MachineInstruction::UMulHigh { .. }))
        );
        assert!(
            !func.blocks[0]
                .instructions
                .iter()
                .any(|i| matches!(i, MachineInstruction::UDiv { .. }))
        );
    }

    #[test]
    fn divisibility_by_a_power_of_two_is_a_mask() {
        let ask = |by: i64, reads_remainder: bool| {
            let mut func = MachineFunction::new("divides");
            let x = MachineOperand::Register(MachineRegister::Virtual(func.alloc_vreg()));
            let jump = |target: &str| MachineInstruction::Branch {
                target: target.into(),
            };
            func.blocks[0].instructions = vec![
                MachineInstruction::Mod {
                    dst: x.clone(),
                    src: MachineOperand::Immediate(by),
                },
                MachineInstruction::Compare {
                    lhs: x.clone(),
                    rhs: MachineOperand::Immediate(0),
                },
                MachineInstruction::BranchCc {
                    cc: ConditionCode::NotEqual,
                    target: "odd".into(),
                },
                jump("even"),
            ];
            for label in ["even", "odd"] {
                let id = func.create_block(label);
                let insts = &mut func.blocks[id as usize].instructions;
                if reads_remainder {
                    insts.push(MachineInstruction::Push { src: x.clone() });
                }
                insts.push(MachineInstruction::Return);
            }
            let changed = divisibility(&mut func);
            let masked = matches!(
                &func.blocks[0].instructions[0],
                MachineInstruction::And { src: MachineOperand::Immediate(mask), .. } if *mask == by - 1
            );
            assert_eq!(changed, masked);
            changed
        };
        assert!(ask(2, false));
        assert!(ask(1 << 40, false));
        assert!(!ask(3, false));
        assert!(!ask(1, false));
        assert!(!ask(i64::MIN, false));
        // -3 % 2 is -1, and not 1.
        assert!(!ask(2, true));
    }
}
