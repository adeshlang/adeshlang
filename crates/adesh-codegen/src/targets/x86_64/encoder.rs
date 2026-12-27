//! x86-64 Machine Instruction Encoder.
//!
//! Provides binary instruction encoding with REX prefix, ModR/M, SIB, and displacement computation.

use crate::machine_ir::ConditionCode;

pub struct X86_64Encoder {
    pub buffer: Vec<u8>,
}

impl X86_64Encoder {
    pub fn new() -> Self {
        Self { buffer: Vec::new() }
    }

    pub fn len(&self) -> usize {
        self.buffer.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buffer.is_empty()
    }

    pub fn emit_u8(&mut self, byte: u8) {
        self.buffer.push(byte);
    }

    pub fn emit_u16(&mut self, val: u16) {
        self.buffer.extend_from_slice(&val.to_le_bytes());
    }

    pub fn emit_u32(&mut self, val: u32) {
        self.buffer.extend_from_slice(&val.to_le_bytes());
    }

    pub fn emit_i32(&mut self, val: i32) {
        self.buffer.extend_from_slice(&val.to_le_bytes());
    }

    pub fn emit_u64(&mut self, val: u64) {
        self.buffer.extend_from_slice(&val.to_le_bytes());
    }

    pub fn emit_i64(&mut self, val: i64) {
        self.buffer.extend_from_slice(&val.to_le_bytes());
    }

    /// Emit REX prefix: REX.W (64-bit operand), REX.R (reg extension), REX.B (base/rm extension)
    fn emit_rex(&mut self, w: bool, r: u8, b: u8) {
        self.emit_rex_full(w, r, 0, b);
    }

    /// Emit a full REX prefix including the REX.X bit for SIB index registers.
    fn emit_rex_full(&mut self, w: bool, r: u8, x: u8, b: u8) {
        let rex = 0x40
            | if w { 1 << 3 } else { 0 }
            | if (r & 8) != 0 { 1 << 2 } else { 0 }
            | if (x & 8) != 0 { 1 << 1 } else { 0 }
            | if (b & 8) != 0 { 1 } else { 0 };
        if rex != 0x40 {
            self.emit_u8(rex);
        }
    }

    /// Emit a full REX prefix for a *byte* (`r/m8`) operation.
    ///
    /// Byte-register encodings differ from wider ones: without a REX prefix the
    /// ModR/M reg fields 4..=7 select AH/CH/DH/BH instead of SPL/BPL/SIL/DIL.
    /// A bare `0x40` REX (no extension bits set) is therefore mandatory whenever
    /// any register *field* (reg/index/base, high bits included) falls in
    /// `4..=7`. R8B-R15B already need REX.R/REX.X/REX.B.
    fn emit_rex_full_byte(&mut self, w: bool, r: u8, x: u8, b: u8) {
        let rex = 0x40
            | if w { 1 << 3 } else { 0 }
            | if (r & 8) != 0 { 1 << 2 } else { 0 }
            | if (x & 8) != 0 { 1 << 1 } else { 0 }
            | if (b & 8) != 0 { 1 } else { 0 };
        let needs_bare_rex = (r & 0b111) >= 4 || (x & 0b111) >= 4 || (b & 0b111) >= 4;
        if rex != 0x40 || needs_bare_rex {
            self.emit_u8(rex);
        }
    }

    /// Emit ModR/M byte: mod(2 bits), reg(3 bits), rm(3 bits)
    fn emit_modrm(&mut self, mod_bits: u8, reg: u8, rm: u8) {
        let byte = ((mod_bits & 0b11) << 6) | ((reg & 0b111) << 3) | (rm & 0b111);
        self.emit_u8(byte);
    }

    /// Emit the ModR/M (+SIB+displacement) bytes addressing
    /// `[base + index*scale + offset]`.
    ///
    /// Handles the x86-64 addressing corner cases:
    /// - RSP/R12 as base always requires a SIB byte.
    /// - A SIB base field of `100` with mod `00` means "no base", so
    ///   `[rsp]` must use mod `01` with a zero disp8.
    /// - Mod `00` with rm `101` (no SIB) is RIP-relative, so `[rbp]`
    ///   must use mod `01` with a zero disp8.
    fn emit_mem_operand(&mut self, reg_field: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        let (index_reg, scale) = match index {
            Some((r, s)) => (r, s),
            None => (4, 0), // SIB index field 100 = no index register
        };
        let disp8 = (-128..=127).contains(&offset);
        // RSP/R12 as base always requires a SIB byte.
        let needs_sib = index.is_some() || (base & 0b111) == 0b100;

        if needs_sib {
            // A SIB base field of 101 with mod 00 means "no base register,
            // disp32 follows" (RBP/R13 with mod 00 are not encodable as a
            // plain base), so those bases must use mod 01 with a zero disp8.
            let base_field = base & 0b111;
            let mod_bits = if offset == 0 && base_field != 0b100 && base_field != 0b101 {
                0b00
            } else if disp8 {
                0b01
            } else {
                0b10
            };
            self.emit_modrm(mod_bits, reg_field & 0b111, 0b100);
            let scale_bits = scale & 0b11;
            self.emit_u8((scale_bits << 6) | ((index_reg & 0b111) << 3) | (base & 0b111));
            if mod_bits == 0b01 {
                self.emit_u8(offset as i8 as u8);
            } else if mod_bits == 0b10 {
                self.emit_i32(offset);
            }
        } else {
            let mod_bits = if offset == 0 && (base & 0b111) != 0b101 {
                0b00
            } else if disp8 {
                0b01
            } else {
                0b10
            };
            self.emit_modrm(mod_bits, reg_field & 0b111, base & 0b111);
            if mod_bits == 0b01 {
                self.emit_u8(offset as i8 as u8);
            } else if mod_bits == 0b10 {
                self.emit_i32(offset);
            }
        }
    }

    // --- High-Level Instruction Encoders ---

    /// NOP (0x90)
    pub fn nop(&mut self) {
        self.emit_u8(0x90);
    }

    /// RET (0xC3)
    pub fn ret(&mut self) {
        self.emit_u8(0xC3);
    }

    /// PUSH reg64 (0x50 + (reg & 7))
    pub fn push_reg64(&mut self, reg: u8) {
        if (reg & 8) != 0 {
            self.emit_u8(0x41); // REX.B
        }
        self.emit_u8(0x50 + (reg & 7));
    }

    /// POP reg64 (0x58 + (reg & 7))
    pub fn pop_reg64(&mut self, reg: u8) {
        if (reg & 8) != 0 {
            self.emit_u8(0x41); // REX.B
        }
        self.emit_u8(0x58 + (reg & 7));
    }

    /// PUSH imm32 (0x68 id) - sign-extended to 64-bit.
    pub fn push_imm32(&mut self, imm: i32) {
        self.emit_u8(0x68);
        self.emit_i32(imm);
    }

    /// PUSH qword [base + index*scale + offset] (FF /6)
    pub fn push_mem(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, 0, x, base);
        self.emit_u8(0xFF);
        self.emit_mem_operand(6, base, offset, index);
    }

    /// POP qword [base + index*scale + offset] (8F /0)
    pub fn pop_mem(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, 0, x, base);
        self.emit_u8(0x8F);
        self.emit_mem_operand(0, base, offset, index);
    }

    /// MOV reg64, reg64 (0x89 with ModR/M 11)
    pub fn mov_r64_r64(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, src, dst);
        self.emit_u8(0x89);
        self.emit_modrm(0b11, src, dst);
    }

    /// MOV reg64, imm64 (0x48 | REX.B, 0xB8 + (dst & 7), imm64)
    pub fn mov_r64_imm64(&mut self, dst: u8, imm: i64) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0xB8 + (dst & 7));
        self.emit_i64(imm);
    }

    /// MOV reg32, imm32 (B8 + (dst & 7), imm32) - zero-extends to 64-bit
    pub fn mov_r32_imm32(&mut self, dst: u8, imm: i32) {
        if (dst & 8) != 0 {
            self.emit_u8(0x41); // REX.B
        }
        self.emit_u8(0xB8 + (dst & 7));
        self.emit_i32(imm);
    }

    /// MOV reg64, [rbp + offset]
    pub fn mov_r64_rbp_offset(&mut self, dst: u8, offset: i32) {
        self.emit_rex(true, dst, 5); // 5 is RBP
        self.emit_u8(0x8B);
        if (-128..=127).contains(&offset) {
            self.emit_modrm(0b01, dst, 5);
            self.emit_u8(offset as i8 as u8);
        } else {
            self.emit_modrm(0b10, dst, 5);
            self.emit_i32(offset);
        }
    }

    /// MOV [rbp + offset], reg64
    pub fn mov_rbp_offset_r64(&mut self, offset: i32, src: u8) {
        self.emit_rex(true, src, 5);
        self.emit_u8(0x89);
        if (-128..=127).contains(&offset) {
            self.emit_modrm(0b01, src, 5);
            self.emit_u8(offset as i8 as u8);
        } else {
            self.emit_modrm(0b10, src, 5);
            self.emit_i32(offset);
        }
    }

    /// MOV qword [rbp + offset], imm32 (C7 /0 with REX.W), sign-extended
    pub fn mov_rbp_offset_imm32(&mut self, offset: i32, imm: i32) {
        self.emit_rex(true, 0, 5);
        self.emit_u8(0xC7);
        if (-128..=127).contains(&offset) {
            self.emit_modrm(0b01, 0, 5);
            self.emit_u8(offset as i8 as u8);
        } else {
            self.emit_modrm(0b10, 0, 5);
            self.emit_i32(offset);
        }
        self.emit_i32(imm);
    }

    /// MOV reg64, [base + index*scale + offset] (8B /r with REX.W)
    pub fn mov_r64_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, dst, x, base);
        self.emit_u8(0x8B);
        self.emit_mem_operand(dst, base, offset, index);
    }

    /// MOV reg64, qword ptr gs:[disp32] (65 REX.W 8B /r 04 25 disp32)
    /// Used for Windows TEB / TLS dereferencing.
    pub fn mov_r64_gs_offset(&mut self, dst: u8, offset: u32) {
        self.emit_u8(0x65); // GS segment override prefix
        self.emit_rex(true, dst, 0); // REX.W (with REX.R if dst >= 8)
        self.emit_u8(0x8B); // MOV r64, r/m64
        self.emit_modrm(0b00, dst & 7, 4); // SIB follows
        self.emit_u8(0x25); // SIB: scale=0, index=4 (none), base=5 (disp32)
        self.emit_u32(offset);
    }

    /// ADD reg64, qword ptr fs:[disp32] (64 REX.W 03 /r 04 25 disp32).
    /// Used for SysV/ELF TLS: `dst += %fs:0` turns a TPOFF into an absolute
    /// thread-local address (Phase 18 initial-exec).
    pub fn add_r64_fs_offset(&mut self, dst: u8, offset: u32) {
        self.emit_u8(0x64); // FS segment override prefix
        self.emit_rex(true, dst, 0); // REX.W (with REX.R if dst >= 8)
        self.emit_u8(0x03); // ADD r64, r/m64
        self.emit_modrm(0b00, dst & 7, 4); // SIB follows
        self.emit_u8(0x25); // SIB: scale=0, index=4 (none), base=5 (disp32)
        self.emit_u32(offset);
    }

    /// MOV reg32, dword ptr [rip + disp32] (8B /r with mod=00, rm=5)
    /// Loads 32-bit value zero-extended to 64 bits.
    pub fn mov_r32_rip_rel(&mut self, dst: u8, disp32: i32) {
        if (dst & 8) != 0 {
            self.emit_u8(0x44); // REX.R
        }
        self.emit_u8(0x8B);
        self.emit_modrm(0b00, dst & 7, 5); // mod=00, rm=5 is RIP-relative in 64-bit mode
        self.emit_i32(disp32);
    }

    /// MOV reg64, qword ptr [rip + disp32] (REX.W + 8B /r, mod=00 rm=5).
    /// Used for SysV initial-exec TLS GOT loads (`@gottpoff`).
    pub fn mov_r64_rip_rel(&mut self, dst: u8, disp32: i32) {
        self.emit_rex(true, dst, 0); // REX.W (+ REX.R when dst >= 8)
        self.emit_u8(0x8B); // MOV r64, r/m64
        self.emit_modrm(0b00, dst & 7, 5); // RIP-relative
        self.emit_i32(disp32);
    }

    /// LEA reg64, [rip + disp32] (REX.W + 8D /r, mod=00 rm=101). Produces the
    /// address of a link-time-resolved target without a dynamic fixup, which is
    /// the only way a Mach-O image can name a symbol from code: `__TEXT` is
    /// mapped read/execute and dyld rebases only `__DATA`/`__DATA_CONST`.
    pub fn lea_r64_rip_rel(&mut self, dst: u8, disp32: i32) {
        self.emit_rex(true, dst, 0); // REX.W (+ REX.R when dst >= 8)
        self.emit_u8(0x8D); // LEA r64, m
        self.emit_modrm(0b00, dst & 7, 5); // mod=00, rm=5 is RIP-relative
        self.emit_i32(disp32);
    }

    /// LEA reg64, [base + index*scale + offset] (REX.W + 8D /r).
    pub fn lea_r64_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, dst, x, base);
        self.emit_u8(0x8D);
        self.emit_mem_operand(dst, base, offset, index);
    }

    /// CMP rsp, qword ptr [RIP + disp32] (REX.W + 3B /r, mod=00 rm=101).
    pub fn cmp_rsp_rip_rel(&mut self, disp32: i32) {
        self.emit_u8(0x48); // REX.W
        self.emit_u8(0x3B);
        self.emit_modrm(0b00, 4, 5); // reg=4 is RSP, rm=5 RIP-relative
        self.emit_i32(disp32);
    }

    /// INC qword ptr [RIP + disp32] (REX.W + FF /0, mod=00 rm=101 RIP-relative).
    /// Writes EFLAGS (all except CF) — callers must treat it as
    /// flags-clobbering.
    pub fn inc_qword_rip_rel(&mut self, disp32: i32) {
        self.emit_u8(0x9C); // PUSHFQ: instrumentation preserves incoming flags
        self.emit_u8(0xF0); // LOCK: counters are shared by all threads
        self.emit_u8(0x48); // REX.W
        self.emit_u8(0xFF);
        self.emit_modrm(0b00, 0, 5); // /0 = INC, rm=5 RIP-relative
        self.emit_i32(disp32);
        self.emit_u8(0x9D); // POPFQ
    }

    /// MOV [base + index*scale + offset], reg64 (89 /r with REX.W)
    pub fn mov_mem_r64(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, src, x, base);
        self.emit_u8(0x89);
        self.emit_mem_operand(src, base, offset, index);
    }

    /// MOV reg32, [base + index*scale + offset] (8B /r, zero-extends to 64 bits)
    pub fn mov_r32_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, dst, x, base);
        self.emit_u8(0x8B);
        self.emit_mem_operand(dst, base, offset, index);
    }

    /// MOV [base + index*scale + offset], reg32 (89 /r)
    pub fn mov_mem_r32(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, src, x, base);
        self.emit_u8(0x89);
        self.emit_mem_operand(src, base, offset, index);
    }

    /// MOV [base + index*scale + offset], reg16 (66 89 /r)
    pub fn mov_mem_r16(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_u8(0x66);
        self.emit_rex_full(false, src, x, base);
        self.emit_u8(0x89);
        self.emit_mem_operand(src, base, offset, index);
    }

    /// MOV [base + index*scale + offset], reg8 (88 /r)
    ///
    /// Uses the byte-aware REX emitter: SPL/BPL/SIL/DIL (fields 4..=7) must be
    /// disambiguated from AH/CH/DH/BH with a bare REX prefix.
    pub fn mov_mem_r8(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full_byte(false, src, x, base);
        self.emit_u8(0x88);
        self.emit_mem_operand(src, base, offset, index);
    }

    /// MOVZX reg64, reg8 (0F B6 /r with REX.W) - zero-extend byte to 64 bits.
    pub fn movzx_r64_r8(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0xB6);
        self.emit_modrm(0b11, dst, src);
    }

    /// MOVZX reg64, byte [base + index*scale + offset] (0F B6 /r with REX.W)
    pub fn movzx_r64_mem8(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, dst, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xB6);
        self.emit_mem_operand(dst, base, offset, index);
    }

    /// MOVZX reg64, word [base + index*scale + offset] (0F B7 /r with REX.W)
    pub fn movzx_r64_mem16(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, dst, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xB7);
        self.emit_mem_operand(dst, base, offset, index);
    }

    /// ADD reg64, reg64 (0x01)
    pub fn add_r64_r64(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, src, dst);
        self.emit_u8(0x01);
        self.emit_modrm(0b11, src, dst);
    }

    /// ADD reg64, imm32 (0x81 /0)
    pub fn add_r64_imm32(&mut self, dst: u8, imm: i32) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0x81);
        self.emit_modrm(0b11, 0, dst);
        self.emit_i32(imm);
    }

    /// SUB reg64, reg64 (0x29)
    pub fn sub_r64_r64(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, src, dst);
        self.emit_u8(0x29);
        self.emit_modrm(0b11, src, dst);
    }

    /// SUB reg64, imm32 (0x81 /5)
    pub fn sub_r64_imm32(&mut self, dst: u8, imm: i32) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0x81);
        self.emit_modrm(0b11, 5, dst);
        self.emit_i32(imm);
    }

    /// IMUL reg64, reg64 (0x0F 0xAF)
    pub fn imul_r64_r64(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0xAF);
        self.emit_modrm(0b11, dst, src);
    }

    /// IMUL dst, src, imm (REX.W 69 /r id, or 6B /r ib)
    pub fn imul_r64_r64_imm32(&mut self, dst: u8, src: u8, imm: i32) {
        self.emit_rex(true, dst, src);
        if let Ok(short) = i8::try_from(imm) {
            self.emit_u8(0x6B);
            self.emit_modrm(0b11, dst, src);
            self.emit_u8(short as u8);
        } else {
            self.emit_u8(0x69);
            self.emit_modrm(0b11, dst, src);
            self.emit_i32(imm);
        }
    }

    /// IMUL reg64, [base + index*scale + offset] (0F AF /r with REX.W)
    pub fn imul_r64_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, dst, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xAF);
        self.emit_mem_operand(dst, base, offset, index);
    }

    /// CQO (0x48 0x99 - sign extend RAX into RDX:RAX)
    pub fn cqo(&mut self) {
        self.emit_u8(0x48);
        self.emit_u8(0x99);
    }

    /// IDIV reg64 (0x48 0xF7 /7)
    pub fn idiv_r64(&mut self, src: u8) {
        self.emit_rex(true, 0, src);
        self.emit_u8(0xF7);
        self.emit_modrm(0b11, 7, src);
    }

    /// DIV reg64 (0x48 0xF7 /6)
    pub fn div_r64(&mut self, src: u8) {
        self.emit_rex(true, 0, src);
        self.emit_u8(0xF7);
        self.emit_modrm(0b11, 6, src);
    }

    /// MUL reg64 (unsigned RDX:RAX = RAX * src; REX.W + F7 /4)
    pub fn mul_r64(&mut self, src: u8) {
        self.emit_rex(true, 0, src);
        self.emit_u8(0xF7);
        self.emit_modrm(0b11, 4, src);
    }

    /// ADC reg64, reg64 (REX.W + 11 /r) — dst = dst + src + CF
    pub fn adc_r64_r64(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, src, dst);
        self.emit_u8(0x11);
        self.emit_modrm(0b11, src, dst);
    }

    /// SBB reg64, reg64 (REX.W + 19 /r) — dst = dst - src - CF
    pub fn sbb_r64_r64(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, src, dst);
        self.emit_u8(0x19);
        self.emit_modrm(0b11, src, dst);
    }

    /// CMOVcc reg64, reg64 (REX.W + 0F 4x /r)
    pub fn cmovcc_r64_r64(&mut self, cc: crate::machine_ir::ConditionCode, dst: u8, src: u8) {
        use crate::machine_ir::ConditionCode;
        let opcode = match cc {
            ConditionCode::Equal | ConditionCode::Zero => 0x44,
            ConditionCode::NotEqual | ConditionCode::NotZero => 0x45,
            ConditionCode::LessThan => 0x4C,
            ConditionCode::GreaterOrEqual => 0x4D,
            ConditionCode::LessOrEqual => 0x4E,
            ConditionCode::GreaterThan => 0x4F,
            ConditionCode::Below => 0x42,
            ConditionCode::AboveOrEqual => 0x43,
            ConditionCode::BelowOrEqual => 0x46,
            ConditionCode::Above => 0x47,
            ConditionCode::Parity => 0x4A,
            ConditionCode::NotParity => 0x4B,
            ConditionCode::Overflow => 0x40,
            ConditionCode::NoOverflow => 0x41,
        };
        self.emit_rex(true, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(opcode);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    /// XOR reg32, reg32 (0x31) — zeroes the full 64-bit register when dst == src.
    pub fn xor_r32_r32(&mut self, dst: u8, src: u8) {
        self.emit_rex(false, src, dst);
        self.emit_u8(0x31);
        self.emit_modrm(0b11, src, dst);
    }

    /// AND reg64, reg64 (0x21)
    pub fn and_r64_r64(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, src, dst);
        self.emit_u8(0x21);
        self.emit_modrm(0b11, src, dst);
    }

    /// OR reg64, reg64 (0x09)
    pub fn or_r64_r64(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, src, dst);
        self.emit_u8(0x09);
        self.emit_modrm(0b11, src, dst);
    }

    /// XOR reg64, reg64 (0x31)
    pub fn xor_r64_r64(&mut self, dst: u8, src: u8) {
        self.emit_rex(true, src, dst);
        self.emit_u8(0x31);
        self.emit_modrm(0b11, src, dst);
    }

    /// NEG reg64 (0xF7 /3)
    pub fn neg_r64(&mut self, dst: u8) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0xF7);
        self.emit_modrm(0b11, 3, dst);
    }

    /// NOT reg64 (0xF7 /2)
    pub fn not_r64(&mut self, dst: u8) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0xF7);
        self.emit_modrm(0b11, 2, dst);
    }

    /// CMP reg64, reg64 (0x39)
    pub fn cmp_r64_r64(&mut self, lhs: u8, rhs: u8) {
        self.emit_rex(true, rhs, lhs);
        self.emit_u8(0x39);
        self.emit_modrm(0b11, rhs, lhs);
    }

    /// CMP reg64, imm32 (0x81 /7)
    pub fn cmp_r64_imm32(&mut self, lhs: u8, imm: i32) {
        self.emit_rex(true, 0, lhs);
        self.emit_u8(0x81);
        self.emit_modrm(0b11, 7, lhs);
        self.emit_i32(imm);
    }

    /// TEST reg64, reg64 (0x85 /r)
    pub fn test_r64_r64(&mut self, lhs: u8, rhs: u8) {
        self.emit_rex(true, rhs, lhs);
        self.emit_u8(0x85);
        self.emit_modrm(0b11, rhs, lhs);
    }

    /// TEST reg64, imm32 (0xF7 /0)
    pub fn test_r64_imm32(&mut self, lhs: u8, imm: i32) {
        self.emit_rex(true, 0, lhs);
        self.emit_u8(0xF7);
        self.emit_modrm(0b11, 0, lhs);
        self.emit_i32(imm);
    }

    /// Generic `op reg64, [mem]` for the reg-from-memory encodings:
    /// 03 ADD, 0B OR, 23 AND, 2B SUB, 33 XOR, 3B CMP.
    pub fn op_r64_mem(
        &mut self,
        opcode: u8,
        dst: u8,
        base: u8,
        offset: i32,
        index: Option<(u8, u8)>,
    ) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, dst, x, base);
        self.emit_u8(opcode);
        self.emit_mem_operand(dst, base, offset, index);
    }

    /// Generic `op [mem], reg64` for the mem-from-register encodings:
    /// 01 ADD, 09 OR, 21 AND, 29 SUB, 31 XOR, 39 CMP, 85 TEST.
    pub fn op_mem_r64(
        &mut self,
        opcode: u8,
        base: u8,
        offset: i32,
        index: Option<(u8, u8)>,
        src: u8,
    ) {
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, src, x, base);
        self.emit_u8(opcode);
        self.emit_mem_operand(src, base, offset, index);
    }

    /// `op qword [mem], imm` for the instructions of [`Self::op_r64_imm32`],
    /// in its shortest form.
    pub fn op_mem_imm(
        &mut self,
        ext: u8,
        base: u8,
        offset: i32,
        index: Option<(u8, u8)>,
        imm: i32,
    ) {
        let x = index.map_or(0, |(reg, _)| reg);
        self.emit_rex_full(true, 0, x, base);
        match i8::try_from(imm) {
            Ok(imm) => {
                self.emit_u8(0x83);
                self.emit_mem_operand(ext, base, offset, index);
                self.emit_u8(imm as u8);
            }
            Err(_) => {
                self.emit_u8(0x81);
                self.emit_mem_operand(ext, base, offset, index);
                self.emit_i32(imm);
            }
        }
    }

    /// `mov qword [mem], imm32` (REX.W C7 /0), which extends the sign.
    pub fn mov_mem_imm32(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, imm: i32) {
        let x = index.map_or(0, |(reg, _)| reg);
        self.emit_rex_full(true, 0, x, base);
        self.emit_u8(0xC7);
        self.emit_mem_operand(0, base, offset, index);
        self.emit_i32(imm);
    }

    /// Generic `op reg64, imm32` (0x81 /x).
    /// Extensions: 0 ADD, 1 OR, 4 AND, 5 SUB, 6 XOR, 7 CMP.
    pub fn op_r64_imm32(&mut self, ext: u8, dst: u8, imm: i32) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0x81);
        self.emit_modrm(0b11, ext, dst);
        self.emit_i32(imm);
    }

    /// Generic `op reg64, imm8` (0x83 /x ib) - the sign-extended 8-bit
    /// immediate form, one byte shorter than 0x81 /x for -128..=127.
    /// Extensions: 0 ADD, 1 OR, 4 AND, 5 SUB, 6 XOR, 7 CMP.
    pub fn op_r64_imm8(&mut self, ext: u8, dst: u8, imm: i8) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0x83);
        self.emit_modrm(0b11, ext, dst);
        self.emit_u8(imm as u8);
    }

    /// ENDBR64 (F3 0F 1E FA) - Intel CET indirect-branch landing pad.
    pub fn endbr64(&mut self) {
        self.emit_u8(0xF3);
        self.emit_u8(0x0F);
        self.emit_u8(0x1E);
        self.emit_u8(0xFA);
    }

    /// SHL reg64, imm8 (C1 /4 ib)
    pub fn shl_r64_imm8(&mut self, dst: u8, imm: u8) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0xC1);
        self.emit_modrm(0b11, 4, dst);
        self.emit_u8(imm);
    }

    /// SHR reg64, imm8 (C1 /5 ib)
    pub fn shr_r64_imm8(&mut self, dst: u8, imm: u8) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0xC1);
        self.emit_modrm(0b11, 5, dst);
        self.emit_u8(imm);
    }

    /// SAR reg64, imm8 (C1 /7 ib)
    pub fn sar_r64_imm8(&mut self, dst: u8, imm: u8) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0xC1);
        self.emit_modrm(0b11, 7, dst);
        self.emit_u8(imm);
    }

    /// SHL reg64, CL (D3 /4)
    pub fn shl_r64_cl(&mut self, dst: u8) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0xD3);
        self.emit_modrm(0b11, 4, dst);
    }

    /// SHR reg64, CL (D3 /5)
    pub fn shr_r64_cl(&mut self, dst: u8) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0xD3);
        self.emit_modrm(0b11, 5, dst);
    }

    /// SAR reg64, CL (D3 /7)
    pub fn sar_r64_cl(&mut self, dst: u8) {
        self.emit_rex(true, 0, dst);
        self.emit_u8(0xD3);
        self.emit_modrm(0b11, 7, dst);
    }

    /// SETcc reg8 (0x0F 0x90+cc)
    pub fn setcc_r8(&mut self, cc: ConditionCode, dst: u8) {
        let code = match cc {
            ConditionCode::Equal | ConditionCode::Zero => 0x94, // SETE / SETZ
            ConditionCode::NotEqual | ConditionCode::NotZero => 0x95, // SETNE / SETNZ
            ConditionCode::LessThan => 0x9C,                    // SETL
            ConditionCode::LessOrEqual => 0x9E,                 // SETLE
            ConditionCode::GreaterThan => 0x9F,                 // SETG
            ConditionCode::GreaterOrEqual => 0x9D,              // SETGE
            ConditionCode::Below => 0x92,                       // SETB
            ConditionCode::BelowOrEqual => 0x96,                // SETBE
            ConditionCode::Above => 0x97,                       // SETA
            ConditionCode::AboveOrEqual => 0x93,                // SETAE
            ConditionCode::Parity => 0x9A,                      // SETP / SETPE
            ConditionCode::NotParity => 0x9B,                   // SETNP / SETPO
            ConditionCode::Overflow => 0x90,
            ConditionCode::NoOverflow => 0x91,
        };
        // Byte-register destinations SPL(4)/BPL(5)/SIL(6)/DIL(7) require a REX
        // prefix even with no extension bits set (without REX those encodings
        // address AH/CH/DH/BH); R8B-R15B require REX.B.
        if dst >= 4 || (dst & 8) != 0 {
            self.emit_u8(0x40 | ((dst & 8) >> 3));
        }
        self.emit_u8(0x0F);
        self.emit_u8(code);
        self.emit_modrm(0b11, 0, dst & 7);
    }

    /// JMP rel32 (0xE9 rel32)
    pub fn jmp_rel32(&mut self, rel32: i32) {
        self.emit_u8(0xE9);
        self.emit_i32(rel32);
    }

    /// Jcc rel32 (0x0F 0x80+cc rel32)
    pub fn jcc_rel32(&mut self, cc: ConditionCode, rel32: i32) {
        let code = match cc {
            ConditionCode::Equal | ConditionCode::Zero => 0x84,
            ConditionCode::NotEqual | ConditionCode::NotZero => 0x85,
            ConditionCode::LessThan => 0x8C,
            ConditionCode::LessOrEqual => 0x8E,
            ConditionCode::GreaterThan => 0x8F,
            ConditionCode::GreaterOrEqual => 0x8D,
            ConditionCode::Below => 0x82,
            ConditionCode::BelowOrEqual => 0x86,
            ConditionCode::Above => 0x87,
            ConditionCode::AboveOrEqual => 0x83,
            ConditionCode::Parity => 0x8A,
            ConditionCode::NotParity => 0x8B,
            ConditionCode::Overflow => 0x80,
            ConditionCode::NoOverflow => 0x81,
        };
        self.emit_u8(0x0F);
        self.emit_u8(code);
        self.emit_i32(rel32);
    }

    /// CALL rel32 (0xE8 rel32)
    pub fn call_rel32(&mut self, rel32: i32) {
        self.emit_u8(0xE8);
        self.emit_i32(rel32);
    }

    /// CALL reg64 (0xFF /2)
    pub fn call_r64(&mut self, reg: u8) {
        if (reg & 8) != 0 {
            self.emit_u8(0x41);
        }
        self.emit_u8(0xFF);
        self.emit_modrm(0b11, 2, reg);
    }

    /// CALL qword ptr [reg] (0xFF /2, mod=00) — Mach-O TLV accessor
    /// (`callq *(%rdi)` after loading the descriptor address).
    pub fn call_m64(&mut self, base: u8) {
        if (base & 8) != 0 {
            self.emit_u8(0x41);
        }
        self.emit_u8(0xFF);
        // rsp (rm=4) and rbp (rm=5) need SIB / disp forms; TLV uses rdi.
        if (base & 7) == 4 {
            self.emit_modrm(0b00, 2, 4);
            self.emit_u8(0x24); // SIB: scale=0, index=4 (none), base=rsp
        } else if (base & 7) == 5 {
            self.emit_modrm(0b01, 2, 5);
            self.emit_u8(0); // [rbp+0]
        } else {
            self.emit_modrm(0b00, 2, base);
        }
    }

    /// MFENCE (0F AE F0) - full memory ordering barrier.
    pub fn mfence(&mut self) {
        self.emit_u8(0x0F);
        self.emit_u8(0xAE);
        self.emit_u8(0xF0);
    }

    // ---------------------------------------------------------------- SSE / SSE2

    fn emit_sse_reg_reg(&mut self, prefix: Option<u8>, opcode: u8, dst: u8, src: u8) {
        if let Some(p) = prefix {
            self.emit_u8(p);
        }
        self.emit_rex(false, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(opcode);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    fn emit_sse_reg_mem(
        &mut self,
        prefix: Option<u8>,
        opcode: u8,
        dst: u8,
        base: u8,
        offset: i32,
        index: Option<(u8, u8)>,
    ) {
        if let Some(p) = prefix {
            self.emit_u8(p);
        }
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, dst, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(opcode);
        self.emit_mem_operand(dst, base, offset, index);
    }

    fn emit_sse_mem_reg(
        &mut self,
        prefix: Option<u8>,
        opcode: u8,
        base: u8,
        offset: i32,
        index: Option<(u8, u8)>,
        src: u8,
    ) {
        if let Some(p) = prefix {
            self.emit_u8(p);
        }
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, src, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(opcode);
        self.emit_mem_operand(src, base, offset, index);
    }

    /// MOVSS xmm, xmm (F3 0F 10 /r)
    pub fn movss_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF3), 0x10, dst, src);
    }

    /// MOVSS xmm, [mem] (F3 0F 10 /r)
    pub fn movss_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF3), 0x10, dst, base, offset, index);
    }

    /// MOVSS [mem], xmm (F3 0F 11 /r)
    pub fn movss_mem_xmm(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8) {
        self.emit_sse_mem_reg(Some(0xF3), 0x11, base, offset, index, src);
    }

    /// MOVSS xmm, [rbp + offset]
    pub fn movss_xmm_rbp_offset(&mut self, dst: u8, offset: i32) {
        self.movss_xmm_mem(dst, 5, offset, None);
    }

    /// MOVSS [rbp + offset], xmm
    pub fn movss_rbp_offset_xmm(&mut self, offset: i32, src: u8) {
        self.movss_mem_xmm(5, offset, None, src);
    }

    /// MOVSD xmm, xmm (F2 0F 10 /r)
    pub fn movsd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF2), 0x10, dst, src);
    }

    /// MOVSD xmm, [mem] (F2 0F 10 /r)
    pub fn movsd_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF2), 0x10, dst, base, offset, index);
    }

    /// MOVSD [mem], xmm (F2 0F 11 /r)
    pub fn movsd_mem_xmm(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8) {
        self.emit_sse_mem_reg(Some(0xF2), 0x11, base, offset, index, src);
    }

    /// MOVSD xmm, [rbp + offset]
    pub fn movsd_xmm_rbp_offset(&mut self, dst: u8, offset: i32) {
        self.movsd_xmm_mem(dst, 5, offset, None);
    }

    /// MOVSD [rbp + offset], xmm
    pub fn movsd_rbp_offset_xmm(&mut self, offset: i32, src: u8) {
        self.movsd_mem_xmm(5, offset, None, src);
    }

    /// ADDSS xmm, xmm (F3 0F 58 /r)
    pub fn addss_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF3), 0x58, dst, src);
    }

    /// ADDSS xmm, [mem] (F3 0F 58 /r)
    pub fn addss_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF3), 0x58, dst, base, offset, index);
    }

    /// SUBSS xmm, xmm (F3 0F 5C /r)
    pub fn subss_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF3), 0x5C, dst, src);
    }

    /// SUBSS xmm, [mem] (F3 0F 5C /r)
    pub fn subss_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF3), 0x5C, dst, base, offset, index);
    }

    /// MULSS xmm, xmm (F3 0F 59 /r)
    pub fn mulss_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF3), 0x59, dst, src);
    }

    /// MULSS xmm, [mem] (F3 0F 59 /r)
    pub fn mulss_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF3), 0x59, dst, base, offset, index);
    }

    /// DIVSS xmm, xmm (F3 0F 5E /r)
    pub fn divss_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF3), 0x5E, dst, src);
    }

    /// DIVSS xmm, [mem] (F3 0F 5E /r)
    pub fn divss_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF3), 0x5E, dst, base, offset, index);
    }

    /// ADDSD xmm, xmm (F2 0F 58 /r)
    pub fn addsd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF2), 0x58, dst, src);
    }

    /// ADDSD xmm, [mem] (F2 0F 58 /r)
    pub fn addsd_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF2), 0x58, dst, base, offset, index);
    }

    /// SUBSD xmm, xmm (F2 0F 5C /r)
    pub fn subsd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF2), 0x5C, dst, src);
    }

    /// SUBSD xmm, [mem] (F2 0F 5C /r)
    pub fn subsd_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF2), 0x5C, dst, base, offset, index);
    }

    /// MULSD xmm, xmm (F2 0F 59 /r)
    pub fn mulsd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF2), 0x59, dst, src);
    }

    /// MULSD xmm, [mem] (F2 0F 59 /r)
    pub fn mulsd_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF2), 0x59, dst, base, offset, index);
    }

    /// DIVSD xmm, xmm (F2 0F 5E /r)
    pub fn divsd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF2), 0x5E, dst, src);
    }

    /// DIVSD xmm, [mem] (F2 0F 5E /r)
    pub fn divsd_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0xF2), 0x5E, dst, base, offset, index);
    }

    /// UCOMISS xmm, xmm (0F 2E /r)
    pub fn ucomiss_xmm_xmm(&mut self, lhs: u8, rhs: u8) {
        self.emit_sse_reg_reg(None, 0x2E, lhs, rhs);
    }

    /// UCOMISS xmm, [mem] (0F 2E /r)
    pub fn ucomiss_xmm_mem(&mut self, lhs: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(None, 0x2E, lhs, base, offset, index);
    }

    /// UCOMISD xmm, xmm (66 0F 2E /r)
    pub fn ucomisd_xmm_xmm(&mut self, lhs: u8, rhs: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x2E, lhs, rhs);
    }

    /// UCOMISD xmm, [mem] (66 0F 2E /r)
    pub fn ucomisd_xmm_mem(&mut self, lhs: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(Some(0x66), 0x2E, lhs, base, offset, index);
    }

    /// CVTSI2SS xmm, reg64 (F3 REX.W 0F 2A /r)
    pub fn cvtsi2ss_xmm_r64(&mut self, dst: u8, src: u8) {
        self.emit_u8(0xF3);
        self.emit_rex(true, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x2A);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    /// CVTSI2SS xmm, reg32 (F3 0F 2A /r)
    pub fn cvtsi2ss_xmm_r32(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF3), 0x2A, dst, src);
    }

    /// CVTSI2SD xmm, reg64 (F2 REX.W 0F 2A /r)
    pub fn cvtsi2sd_xmm_r64(&mut self, dst: u8, src: u8) {
        self.emit_u8(0xF2);
        self.emit_rex(true, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x2A);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    /// CVTSI2SD xmm, reg32 (F2 0F 2A /r)
    pub fn cvtsi2sd_xmm_r32(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF2), 0x2A, dst, src);
    }

    /// CVTTSS2SI reg64, xmm (F3 REX.W 0F 2C /r)
    pub fn cvttss2si_r64_xmm(&mut self, dst: u8, src: u8) {
        self.emit_u8(0xF3);
        self.emit_rex(true, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x2C);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    /// CVTTSS2SI reg32, xmm (F3 0F 2C /r)
    pub fn cvttss2si_r32_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF3), 0x2C, dst, src);
    }

    /// CVTTSD2SI reg64, xmm (F2 REX.W 0F 2C /r)
    pub fn cvttsd2si_r64_xmm(&mut self, dst: u8, src: u8) {
        self.emit_u8(0xF2);
        self.emit_rex(true, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x2C);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    /// CVTTSD2SI reg32, xmm (F2 0F 2C /r)
    pub fn cvttsd2si_r32_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF2), 0x2C, dst, src);
    }

    /// CVTSS2SD xmm, xmm (F3 0F 5A /r)
    pub fn cvtss2sd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF3), 0x5A, dst, src);
    }

    /// CVTSD2SS xmm, xmm (F2 0F 5A /r)
    pub fn cvtsd2ss_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF2), 0x5A, dst, src);
    }

    /// MOVQ xmm, reg64 (66 REX.W 0F 6E /r)
    pub fn movq_xmm_r64(&mut self, dst: u8, src: u8) {
        self.emit_u8(0x66);
        self.emit_rex(true, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x6E);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    /// MOVQ reg64, xmm (66 REX.W 0F 7E /r)
    pub fn movq_r64_xmm(&mut self, dst: u8, src: u8) {
        self.emit_u8(0x66);
        self.emit_rex(true, src, dst);
        self.emit_u8(0x0F);
        self.emit_u8(0x7E);
        self.emit_modrm(0b11, src & 7, dst & 7);
    }

    /// MOVD xmm, reg32 (66 0F 6E /r)
    pub fn movd_xmm_r32(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x6E, dst, src);
    }

    /// MOVD reg32, xmm (66 0F 7E /r)
    pub fn movd_r32_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x7E, src, dst);
    }

    /// XORPS xmm, xmm (0F 57 /r)
    pub fn xorps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x57, dst, src);
    }

    /// XORPD xmm, xmm (66 0F 57 /r)
    pub fn xorpd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x57, dst, src);
    }

    // ---------------------------------------------------------------- SIMD Packed Instructions

    /// ADDPS xmm, xmm (0F 58 /r)
    pub fn addps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x58, dst, src);
    }

    /// SUBPS xmm, xmm (0F 5C /r)
    pub fn subps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x5C, dst, src);
    }

    /// MULPS xmm, xmm (0F 59 /r)
    pub fn mulps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x59, dst, src);
    }

    /// DIVPS xmm, xmm (0F 5E /r)
    pub fn divps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x5E, dst, src);
    }

    /// ADDPD xmm, xmm (66 0F 58 /r)
    pub fn addpd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x58, dst, src);
    }

    /// SUBPD xmm, xmm (66 0F 5C /r)
    pub fn subpd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x5C, dst, src);
    }

    /// MULPD xmm, xmm (66 0F 59 /r)
    pub fn mulpd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x59, dst, src);
    }

    /// DIVPD xmm, xmm (66 0F 5E /r)
    pub fn divpd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x5E, dst, src);
    }

    /// PADDD xmm, xmm (66 0F FE /r)
    pub fn paddd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xFE, dst, src);
    }

    /// PADDQ xmm, xmm (66 0F D4 /r) — 64-bit packed integer add (v2i64)
    pub fn paddq_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xD4, dst, src);
    }

    /// PSUBD xmm, xmm (66 0F FA /r)
    pub fn psubd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xFA, dst, src);
    }

    /// PSUBQ xmm, xmm (66 0F FB /r) — 64-bit packed integer sub (v2i64)
    pub fn psubq_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xFB, dst, src);
    }

    /// Emit 3-byte VEX (0F map, W=0, L=1 for 256-bit YMM) register-register op.
    /// Encoding: C4 [R X B 00001] [0 vvvv 1 pp] opcode ModRM(11, dst, src2)
    fn emit_vex3_ymm_0f(&mut self, pp: u8, opcode: u8, dst: u8, src1: u8, src2: u8) {
        let r = if (dst & 8) != 0 { 0u8 } else { 1u8 };
        let x = 1u8;
        let b = if (src2 & 8) != 0 { 0u8 } else { 1u8 };
        let byte1 = (r << 7) | (x << 6) | (b << 5) | 0x01; // mmmmm = 00001 (0F)
        let vvvv = (!src1) & 0x0F;
        let byte2 = (vvvv << 3) | (1 << 2) | (pp & 0x03); // W=0, L=1 (256-bit)
        self.emit_u8(0xC4);
        self.emit_u8(byte1);
        self.emit_u8(byte2);
        self.emit_u8(opcode);
        self.emit_u8(0xC0 | ((dst & 7) << 3) | (src2 & 7));
    }

    /// Emit 3-byte VEX (0F map, W=0, pp=66h, L=1 for 256-bit YMM) register-register op.
    fn emit_vex3_ymm_66_0f(&mut self, opcode: u8, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_0f(0x01, opcode, dst, src1, src2);
    }

    /// VPADDD ymm, ymm, ymm (VEX.256.66.0F.WIG FE /r)
    pub fn vpaddd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0xFE, dst, src1, src2);
    }

    /// VPSUBD ymm, ymm, ymm (VEX.256.66.0F.WIG FA /r)
    pub fn vpsubd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0xFA, dst, src1, src2);
    }

    /// VPADDQ ymm, ymm, ymm (VEX.256.66.0F.WIG D4 /r)
    pub fn vpaddq_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0xD4, dst, src1, src2);
    }

    /// VPSUBQ ymm, ymm, ymm (VEX.256.66.0F.WIG FB /r)
    pub fn vpsubq_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0xFB, dst, src1, src2);
    }

    /// VPAND ymm, ymm, ymm (VEX.256.66.0F.WIG DB /r)
    pub fn vpand_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0xDB, dst, src1, src2);
    }

    /// VPANDN ymm, ymm, ymm (VEX.256.66.0F.WIG DF /r) — dst = (~src1) & src2
    pub fn vpandn_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0xDF, dst, src1, src2);
    }

    /// VPOR ymm, ymm, ymm (VEX.256.66.0F.WIG EB /r)
    pub fn vpor_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0xEB, dst, src1, src2);
    }

    /// VPXOR ymm, ymm, ymm (VEX.256.66.0F.WIG EF /r)
    pub fn vpxor_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0xEF, dst, src1, src2);
    }

    /// VPCMPEQD ymm, ymm, ymm (VEX.256.66.0F.WIG 76 /r)
    pub fn vpcmpeqd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0x76, dst, src1, src2);
    }

    /// VPCMPGTD ymm, ymm, ymm (VEX.256.66.0F.WIG 66 /r)
    pub fn vpcmpgtd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0x66, dst, src1, src2);
    }

    /// VADDPS ymm, ymm, ymm (VEX.256.0F.WIG 58 /r)
    pub fn vaddps_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_0f(0x00, 0x58, dst, src1, src2);
    }

    /// VSUBPS ymm, ymm, ymm (VEX.256.0F.WIG 5C /r)
    pub fn vsubps_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_0f(0x00, 0x5C, dst, src1, src2);
    }

    /// VMULPS ymm, ymm, ymm (VEX.256.0F.WIG 59 /r)
    pub fn vmulps_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_0f(0x00, 0x59, dst, src1, src2);
    }

    /// VDIVPS ymm, ymm, ymm (VEX.256.0F.WIG 5E /r)
    pub fn vdivps_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_0f(0x00, 0x5E, dst, src1, src2);
    }

    /// VMINPS ymm, ymm, ymm (VEX.256.0F.WIG 5D /r)
    pub fn vminps_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_0f(0x00, 0x5D, dst, src1, src2);
    }

    /// VMAXPS ymm, ymm, ymm (VEX.256.0F.WIG 5F /r)
    pub fn vmaxps_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_0f(0x00, 0x5F, dst, src1, src2);
    }

    /// VADDPD ymm, ymm, ymm (VEX.256.66.0F.WIG 58 /r)
    pub fn vaddpd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0x58, dst, src1, src2);
    }

    /// VSUBPD ymm, ymm, ymm (VEX.256.66.0F.WIG 5C /r)
    pub fn vsubpd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0x5C, dst, src1, src2);
    }

    /// VMULPD ymm, ymm, ymm (VEX.256.66.0F.WIG 59 /r)
    pub fn vmulpd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0x59, dst, src1, src2);
    }

    /// VDIVPD ymm, ymm, ymm (VEX.256.66.0F.WIG 5E /r)
    pub fn vdivpd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0x5E, dst, src1, src2);
    }

    /// VMINPD ymm, ymm, ymm (VEX.256.66.0F.WIG 5D /r)
    pub fn vminpd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0x5D, dst, src1, src2);
    }

    /// VMAXPD ymm, ymm, ymm (VEX.256.66.0F.WIG 5F /r)
    pub fn vmaxpd_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        self.emit_vex3_ymm_66_0f(0x5F, dst, src1, src2);
    }

    /// VCMPPS ymm, ymm, ymm, imm8 (VEX.256.0F.WIG C2 /r ib)
    pub fn vcmpps_ymm_imm8(&mut self, dst: u8, src1: u8, src2: u8, imm: u8) {
        self.emit_vex3_ymm_0f(0x00, 0xC2, dst, src1, src2);
        self.emit_u8(imm);
    }

    /// VCMPPD ymm, ymm, ymm, imm8 (VEX.256.66.0F.WIG C2 /r ib)
    pub fn vcmppd_ymm_imm8(&mut self, dst: u8, src1: u8, src2: u8, imm: u8) {
        self.emit_vex3_ymm_66_0f(0xC2, dst, src1, src2);
        self.emit_u8(imm);
    }

    /// VEXTRACTF128 xmm, ymm, imm8 (VEX.256.66.0F3A.W0 19 /r ib)
    /// Note: ModRM `reg` encodes `src` (ymm) and `rm` encodes `dst` (xmm).
    pub fn vextractf128_xmm_ymm_imm8(&mut self, dst: u8, src: u8, imm: u8) {
        let r = if (src & 8) != 0 { 0u8 } else { 1u8 };
        let x = 1u8;
        let b = if (dst & 8) != 0 { 0u8 } else { 1u8 };
        let mmmmm = 0b00011u8; // 0F 3A map
        self.emit_u8(0xC4);
        self.emit_u8((r << 7) | (x << 6) | (b << 5) | mmmmm);
        self.emit_u8(0x7D); // W=0, vvvv=1111, L=1 (256-bit), pp=01 (66)
        self.emit_u8(0x19);
        self.emit_modrm(0b11, src & 7, dst & 7);
        self.emit_u8(imm);
    }

    /// SHUFPD xmm, xmm, imm8 (66 0F C6 /r ib)
    pub fn shufpd_xmm_xmm_imm8(&mut self, dst: u8, src: u8, imm: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xC6, dst, src);
        self.emit_u8(imm);
    }

    /// CMPPD xmm, xmm, imm8 (66 0F C2 /r ib)
    pub fn cmppd_xmm_xmm_imm8(&mut self, dst: u8, src: u8, imm: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xC2, dst, src);
        self.emit_u8(imm);
    }

    /// PCMPEQQ xmm, xmm (66 0F 38 29 /r) — SSE4.1 64-bit integer lane equality
    pub fn pcmpeqq_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_u8(0x66);
        self.emit_rex(false, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x38);
        self.emit_u8(0x29);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    /// PCMPGTQ xmm, xmm (66 0F 38 37 /r) — SSE4.2 64-bit signed integer lane >
    pub fn pcmpgtq_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_u8(0x66);
        self.emit_rex(false, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x38);
        self.emit_u8(0x37);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    /// VPCMPEQQ ymm, ymm, ymm (VEX.256.66.0F38.WIG 29 /r)
    pub fn vpcmpeqq_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        let r = if (dst & 8) != 0 { 0u8 } else { 1u8 };
        let x = 1u8;
        let b = if (src2 & 8) != 0 { 0u8 } else { 1u8 };
        let vvvv = (!src1) & 0x0F;
        self.emit_u8(0xC4);
        self.emit_u8((r << 7) | (x << 6) | (b << 5) | 0b00010);
        self.emit_u8((vvvv << 3) | 0b00101); // W=0, L=1, pp=01 (66)
        self.emit_u8(0x29);
        self.emit_modrm(0b11, dst & 7, src2 & 7);
    }

    /// VPCMPGTQ ymm, ymm, ymm (VEX.256.66.0F38.WIG 37 /r)
    pub fn vpcmpgtq_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        let r = if (dst & 8) != 0 { 0u8 } else { 1u8 };
        let x = 1u8;
        let b = if (src2 & 8) != 0 { 0u8 } else { 1u8 };
        let vvvv = (!src1) & 0x0F;
        self.emit_u8(0xC4);
        self.emit_u8((r << 7) | (x << 6) | (b << 5) | 0b00010);
        self.emit_u8((vvvv << 3) | 0b00101); // W=0, L=1, pp=01 (66)
        self.emit_u8(0x37);
        self.emit_modrm(0b11, dst & 7, src2 & 7);
    }

    /// PMULLD xmm, xmm (66 0F 38 40 /r)
    pub fn pmulld_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_u8(0x66);
        self.emit_rex(false, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x38);
        self.emit_u8(0x40);
        self.emit_modrm(0b11, dst & 7, src & 7);
    }

    /// VPMULLD ymm, ymm, ymm (VEX.256.66.0F38.WIG 40 /r)
    pub fn vpmulld_ymm(&mut self, dst: u8, src1: u8, src2: u8) {
        let r = if (dst & 8) != 0 { 0u8 } else { 1u8 };
        let x = 1u8;
        let b = if (src2 & 8) != 0 { 0u8 } else { 1u8 };
        let mmmmm = 0b00010u8; // 0F 38 map
        let vvvv = (!src1) & 0x0F;
        let l = 1u8; // 256-bit YMM
        let pp = 0b01u8; // 66 prefix
        self.emit_u8(0xC4);
        self.emit_u8((r << 7) | (x << 6) | (b << 5) | mmmmm);
        self.emit_u8((vvvv << 3) | (l << 2) | pp);
        self.emit_u8(0x40);
        self.emit_modrm(0b11, dst & 7, src2 & 7);
    }

    /// PSHUFD xmm, xmm, imm8 (66 0F 70 /r ib)
    pub fn pshufd_xmm_xmm_imm8(&mut self, dst: u8, src: u8, imm: u8) {
        self.emit_u8(0x66);
        self.emit_rex(false, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x70);
        self.emit_modrm(0b11, dst & 7, src & 7);
        self.emit_u8(imm);
    }

    /// VEXTRACTI128 xmm, ymm, imm8 (VEX.256.66.0F3A.W0 39 /r ib)
    /// Note: ModRM `reg` encodes `src` (ymm) and `rm` encodes `dst` (xmm).
    pub fn vextracti128_xmm_ymm_imm8(&mut self, dst: u8, src: u8, imm: u8) {
        let r = if (src & 8) != 0 { 0u8 } else { 1u8 };
        let x = 1u8;
        let b = if (dst & 8) != 0 { 0u8 } else { 1u8 };
        let mmmmm = 0b00011u8; // 0F 3A map
        self.emit_u8(0xC4);
        self.emit_u8((r << 7) | (x << 6) | (b << 5) | mmmmm);
        self.emit_u8(0x7D); // W=0, vvvv=1111, L=1 (256-bit), pp=01 (66)
        self.emit_u8(0x39);
        self.emit_modrm(0b11, src & 7, dst & 7);
        self.emit_u8(imm);
    }

    /// PCMPEQD xmm, xmm (66 0F 76 /r)
    pub fn pcmpeqd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x76, dst, src);
    }

    /// PCMPGTD xmm, xmm (66 0F 66 /r)
    pub fn pcmpgtd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x66, dst, src);
    }

    /// PAND xmm, xmm (66 0F DB /r)
    pub fn pand_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xDB, dst, src);
    }

    /// PANDN xmm, xmm (66 0F DF /r) — dst = (~dst) & src
    pub fn pandn_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xDF, dst, src);
    }

    /// POR xmm, xmm (66 0F EB /r)
    pub fn por_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xEB, dst, src);
    }

    /// PXOR xmm, xmm (66 0F EF /r)
    pub fn pxor_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0xEF, dst, src);
    }

    /// ANDPS xmm, xmm (0F 54 /r)
    pub fn andps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x54, dst, src);
    }

    /// ORPS xmm, xmm (0F 56 /r)
    pub fn orps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x56, dst, src);
    }

    /// MOVAPS xmm, xmm (0F 28 /r)
    pub fn movaps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x28, dst, src);
    }

    /// MOVUPS xmm, [mem] (0F 10 /r)
    pub fn movups_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(None, 0x10, dst, base, offset, index);
    }

    /// MOVUPS [mem], xmm (0F 11 /r)
    pub fn movups_mem_xmm(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8) {
        self.emit_sse_mem_reg(None, 0x11, base, offset, index, src);
    }

    /// MOVAPS xmm, [mem] (0F 28 /r) — caller MUST prove 16-byte alignment.
    pub fn movaps_xmm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_sse_reg_mem(None, 0x28, dst, base, offset, index);
    }

    /// MOVAPS [mem], xmm (0F 29 /r) — caller MUST prove 16-byte alignment.
    pub fn movaps_mem_xmm(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8) {
        self.emit_sse_mem_reg(None, 0x29, base, offset, index, src);
    }

    /// Emit 3-byte VEX (0F map, W=0, pp=F3h, L=1 for 256-bit YMM) register-memory op.
    /// Used for `VMOVDQU ymm, [mem]` (0x6F) and `VMOVDQU [mem], ymm` (0x7F).
    fn emit_vex3_ymm_f3_0f_mem(
        &mut self,
        opcode: u8,
        reg: u8,
        base: u8,
        offset: i32,
        index: Option<(u8, u8)>,
    ) {
        let r = if (reg & 8) != 0 { 0u8 } else { 1u8 };
        let x = match index {
            Some((idx, _)) if (idx & 8) != 0 => 0u8,
            _ => 1u8,
        };
        let b = if (base & 8) != 0 { 0u8 } else { 1u8 };
        let byte1 = (r << 7) | (x << 6) | (b << 5) | 0x01; // mmmmm = 00001 (0F)
        let byte2 = (0x0F << 3) | (1 << 2) | 0x02; // vvvv=1111, W=0, L=1 (256-bit), pp=10 (F3)
        self.emit_u8(0xC4);
        self.emit_u8(byte1);
        self.emit_u8(byte2);
        self.emit_u8(opcode);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// VMOVDQU ymm, [mem] (VEX.256.F3.0F.WIG 6F /r) — safe for unaligned 256-bit loads.
    pub fn vmovdqu_ymm_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>) {
        self.emit_vex3_ymm_f3_0f_mem(0x6F, dst, base, offset, index);
    }

    /// VMOVDQU [mem], ymm (VEX.256.F3.0F.WIG 7F /r) — safe for unaligned 256-bit stores.
    pub fn vmovdqu_mem_ymm(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8) {
        self.emit_vex3_ymm_f3_0f_mem(0x7F, src, base, offset, index);
    }

    /// SHUFPS xmm, xmm, imm8 (0F C6 /r ib)
    pub fn shufps_xmm_xmm_imm8(&mut self, dst: u8, src: u8, imm: u8) {
        self.emit_sse_reg_reg(None, 0xC6, dst, src);
        self.emit_u8(imm);
    }

    /// MAXPS xmm, xmm (0F 5F /r)
    pub fn maxps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x5F, dst, src);
    }

    /// MINPS xmm, xmm (0F 5D /r)
    pub fn minps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(None, 0x5D, dst, src);
    }

    /// MAXPD xmm, xmm (66 0F 5F /r)
    pub fn maxpd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x5F, dst, src);
    }

    /// MINPD xmm, xmm (66 0F 5D /r)
    pub fn minpd_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0x66), 0x5D, dst, src);
    }

    /// CMPPS xmm, xmm, imm8 (0F C2 /r ib)
    pub fn cmpps_xmm_xmm_imm8(&mut self, dst: u8, src: u8, imm: u8) {
        self.emit_sse_reg_reg(None, 0xC2, dst, src);
        self.emit_u8(imm);
    }

    /// BLENDPS xmm, xmm, imm8 (66 0F 3A 0C /r ib)
    pub fn blendps_xmm_xmm_imm8(&mut self, dst: u8, src: u8, imm: u8) {
        self.emit_u8(0x66);
        self.emit_rex(false, dst, src);
        self.emit_u8(0x0F);
        self.emit_u8(0x3A);
        self.emit_u8(0x0C);
        self.emit_modrm(0b11, dst & 7, src & 7);
        self.emit_u8(imm);
    }

    /// PSLLD xmm, imm8 (66 0F 72 /6 ib)
    pub fn pslld_xmm_imm8(&mut self, dst: u8, imm: u8) {
        self.emit_u8(0x66);
        self.emit_rex(false, 6, dst);
        self.emit_u8(0x0F);
        self.emit_u8(0x72);
        self.emit_modrm(0b11, 6, dst & 7);
        self.emit_u8(imm);
    }

    /// PSRLD xmm, imm8 (66 0F 72 /2 ib)
    pub fn psrld_xmm_imm8(&mut self, dst: u8, imm: u8) {
        self.emit_u8(0x66);
        self.emit_rex(false, 2, dst);
        self.emit_u8(0x0F);
        self.emit_u8(0x72);
        self.emit_modrm(0b11, 2, dst & 7);
        self.emit_u8(imm);
    }

    /// HADDPS xmm, xmm (F2 0F 7C /r)
    pub fn haddps_xmm_xmm(&mut self, dst: u8, src: u8) {
        self.emit_sse_reg_reg(Some(0xF2), 0x7C, dst, src);
    }

    // ---------------------------------------------------------------- Atomic Instructions

    /// LOCK XADD [mem], reg8 (F0 0F C0 /r)
    pub fn lock_xadd_mem_r8(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, reg: u8) {
        self.emit_u8(0xF0);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full_byte(false, reg, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xC0);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK XADD [mem], reg16 (F0 66 0F C1 /r)
    pub fn lock_xadd_mem_r16(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, reg: u8) {
        self.emit_u8(0xF0);
        self.emit_u8(0x66);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, reg, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xC1);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK XADD [mem], reg32 (F0 0F C1 /r)
    pub fn lock_xadd_mem_r32(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, reg: u8) {
        self.emit_u8(0xF0);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, reg, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xC1);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK XADD [mem], reg64 (F0 48 0F C1 /r)
    pub fn lock_xadd_mem_r64(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, reg: u8) {
        self.emit_u8(0xF0);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, reg, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xC1);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK CMPXCHG [mem], reg8 (F0 0F B0 /r)
    pub fn lock_cmpxchg_mem_r8(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, reg: u8) {
        self.emit_u8(0xF0);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full_byte(false, reg, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xB0);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK CMPXCHG [mem], reg16 (F0 66 0F B1 /r)
    pub fn lock_cmpxchg_mem_r16(
        &mut self,
        base: u8,
        offset: i32,
        index: Option<(u8, u8)>,
        reg: u8,
    ) {
        self.emit_u8(0xF0);
        self.emit_u8(0x66);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, reg, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xB1);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK CMPXCHG [mem], reg32 (F0 0F B1 /r)
    pub fn lock_cmpxchg_mem_r32(
        &mut self,
        base: u8,
        offset: i32,
        index: Option<(u8, u8)>,
        reg: u8,
    ) {
        self.emit_u8(0xF0);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, reg, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xB1);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK CMPXCHG [mem], reg64 (F0 48 0F B1 /r)
    pub fn lock_cmpxchg_mem_r64(
        &mut self,
        base: u8,
        offset: i32,
        index: Option<(u8, u8)>,
        reg: u8,
    ) {
        self.emit_u8(0xF0);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, reg, x, base);
        self.emit_u8(0x0F);
        self.emit_u8(0xB1);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK XCHG [mem], reg8 (F0 86 /r)
    pub fn lock_xchg_mem_r8(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, reg: u8) {
        self.emit_u8(0xF0);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full_byte(false, reg, x, base);
        self.emit_u8(0x86);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK XCHG [mem], reg16 (F0 66 87 /r)
    pub fn lock_xchg_mem_r16(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, reg: u8) {
        self.emit_u8(0xF0);
        self.emit_u8(0x66);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, reg, x, base);
        self.emit_u8(0x87);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK XCHG [mem], reg32 (F0 87 /r)
    pub fn lock_xchg_mem_r32(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, reg: u8) {
        self.emit_u8(0xF0);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(false, reg, x, base);
        self.emit_u8(0x87);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LOCK XCHG [mem], reg64 (F0 48 87 /r)
    pub fn lock_xchg_mem_r64(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, reg: u8) {
        self.emit_u8(0xF0);
        let x = index.map(|(r, _)| r).unwrap_or(0);
        self.emit_rex_full(true, reg, x, base);
        self.emit_u8(0x87);
        self.emit_mem_operand(reg, base, offset, index);
    }

    /// LFENCE (0F AE E8) - load memory ordering barrier.
    pub fn lfence(&mut self) {
        self.emit_u8(0x0F);
        self.emit_u8(0xAE);
        self.emit_u8(0xE8);
    }

    /// SFENCE (0F AE F8) - store memory ordering barrier.
    pub fn sfence(&mut self) {
        self.emit_u8(0x0F);
        self.emit_u8(0xAE);
        self.emit_u8(0xF8);
    }

    /// PAUSE (F3 90) - spin-loop hint
    pub fn pause(&mut self) {
        self.emit_u8(0xF3);
        self.emit_u8(0x90);
    }
}

impl Default for X86_64Encoder {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// E1: a SIB operand whose base field is 101 (RBP/R13) with a zero
    /// displacement must not use mod=00 - that encoding means "no base
    /// register, disp32 follows" and would consume the next instruction's
    /// bytes. It must use mod=01 with a zero disp8 instead.
    #[test]
    fn compares_the_stack_pointer_with_memory() {
        let mut enc = X86_64Encoder::new();
        enc.cmp_rsp_rip_rel(0x11223344);
        assert_eq!(enc.buffer, [0x48, 0x3B, 0x25, 0x44, 0x33, 0x22, 0x11]);
    }

    #[test]
    fn test_sib_base_r13_zero_displacement_emits_disp8() {
        let mut enc = X86_64Encoder::new();

        // mov r8, [r13 + rsi*1 + 0]
        //   REX.WRXB = 4D, 89 /r, mod=01 reg=000 rm=100, SIB(scale=1,idx=110,base=101), disp8=00
        enc.mov_mem_r64(13, 0, Some((6, 1)), 8);
        assert_eq!(enc.buffer, vec![0x4D, 0x89, 0x44, 0x75, 0x00]);
        enc.buffer.clear();

        // mov rax, [rbp + rcx*1 + 0]
        //   REX.W = 48, 8B /r, mod=01 reg=000 rm=100, SIB(scale=1,idx=001,base=101), disp8=00
        enc.mov_r64_mem(0, 5, 0, Some((1, 1)));
        assert_eq!(enc.buffer, vec![0x48, 0x8B, 0x44, 0x4D, 0x00]);
        enc.buffer.clear();

        // A SIB base that is not RBP/R13 keeps the shorter mod=00 form:
        // mov rax, [r9 + rcx*1 + 0] -> 49 8B 04 49 (mod=00, no displacement)
        enc.mov_r64_mem(0, 9, 0, Some((1, 1)));
        assert_eq!(enc.buffer, vec![0x49, 0x8B, 0x04, 0x49]);
        enc.buffer.clear();

        // R12 as base always needs a SIB byte and mod=01 (base field 100 with
        // mod=00 would mean "no base"):
        // mov rax, [r12 + rcx*1 + 0] -> 49 8B 44 4C 00
        enc.mov_r64_mem(0, 12, 0, Some((1, 1)));
        assert_eq!(enc.buffer, vec![0x49, 0x8B, 0x44, 0x4C, 0x00]);
    }

    /// E3: byte stores of SPL/BPL/SIL/DIL (register fields 4..=7) require a
    /// bare REX prefix, otherwise they encode AH/CH/DH/BH.
    #[test]
    fn test_mov_mem_r8_bare_rex_for_byte_registers() {
        let mut enc = X86_64Encoder::new();

        // mov [rax], sil -> bare REX 40, 88 /r (reg=110), mod=00 rm=000
        enc.mov_mem_r8(0, 0, None, 6);
        assert_eq!(enc.buffer, vec![0x40, 0x88, 0x30]);
        enc.buffer.clear();

        // mov [rbp + 0], spl -> REX 40, 88 /r (reg=100), mod=01 rm=101, disp8=00
        enc.mov_mem_r8(5, 0, None, 4);
        assert_eq!(enc.buffer, vec![0x40, 0x88, 0x65, 0x00]);
        enc.buffer.clear();

        // mov [rsp + 0], dil -> REX 40, 88 /r (reg=111), mod=01 rm=100, SIB, disp8=00
        enc.mov_mem_r8(4, 0, None, 7);
        assert_eq!(enc.buffer, vec![0x40, 0x88, 0x7C, 0x24, 0x00]);
        enc.buffer.clear();

        // mov [rax], bl (field 3) needs no REX at all
        enc.mov_mem_r8(0, 0, None, 3);
        assert_eq!(enc.buffer, vec![0x88, 0x18]);
        enc.buffer.clear();

        // mov [r9], r10b -> REX.RX+B extension bits, no bare-Rex needed
        enc.mov_mem_r8(9, 0, None, 10);
        assert_eq!(enc.buffer, vec![0x45, 0x88, 0x11]);
    }

    /// Item 15: the sign-extended 8-bit immediate form is one byte shorter.
    #[test]
    fn test_op_mem_imm_encoding() {
        let encode = |ext, base, offset, index, imm| {
            let mut enc = X86_64Encoder::new();
            enc.op_mem_imm(ext, base, offset, index, imm);
            enc.buffer
        };
        // cmp qword [rcx + 8], 4
        assert_eq!(encode(7, 1, 8, None, 4), [0x48, 0x83, 0x79, 0x08, 0x04]);
        // cmp qword [r11 + 8], 1000
        assert_eq!(
            encode(7, 11, 8, None, 1000),
            [0x49, 0x81, 0x7B, 0x08, 0xE8, 0x03, 0x00, 0x00]
        );
        // sub qword [rbx + r9 * 8], -1
        assert_eq!(
            encode(5, 3, 0, Some((9, 3)), -1),
            [0x4A, 0x83, 0x2C, 0xCB, 0xFF]
        );
    }

    #[test]
    fn test_op_r64_imm8_encoding() {
        let mut enc = X86_64Encoder::new();

        // add rax, 1 -> 48 83 C0 01
        enc.op_r64_imm8(0, 0, 1);
        assert_eq!(enc.buffer, vec![0x48, 0x83, 0xC0, 0x01]);
        enc.buffer.clear();

        // sub r13, -1 -> 49 83 ED FF
        enc.op_r64_imm8(5, 13, -1);
        assert_eq!(enc.buffer, vec![0x49, 0x83, 0xED, 0xFF]);
    }

    /// Item 10: ENDBR64 is encodable natively (F3 0F 1E FA).
    #[test]
    fn test_endbr64_encoding() {
        let mut enc = X86_64Encoder::new();
        enc.endbr64();
        assert_eq!(enc.buffer, vec![0xF3, 0x0F, 0x1E, 0xFA]);
    }

    #[test]
    fn test_sse2_scalar_float_encodings() {
        let mut enc = X86_64Encoder::new();

        // movsd xmm0, xmm1 -> F2 0F 10 C1
        enc.movsd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0xF2, 0x0F, 0x10, 0xC1]);
        enc.buffer.clear();

        // addsd xmm0, xmm1 -> F2 0F 58 C1
        enc.addsd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0xF2, 0x0F, 0x58, 0xC1]);
        enc.buffer.clear();

        // subsd xmm0, xmm1 -> F2 0F 5C C1
        enc.subsd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0xF2, 0x0F, 0x5C, 0xC1]);
        enc.buffer.clear();

        // mulsd xmm0, xmm1 -> F2 0F 59 C1
        enc.mulsd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0xF2, 0x0F, 0x59, 0xC1]);
        enc.buffer.clear();

        // divsd xmm0, xmm1 -> F2 0F 5E C1
        enc.divsd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0xF2, 0x0F, 0x5E, 0xC1]);
        enc.buffer.clear();

        // ucomisd xmm0, xmm1 -> 66 0F 2E C1
        enc.ucomisd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0x2E, 0xC1]);
        enc.buffer.clear();

        // cvtsi2sd xmm0, rcx (1) -> F2 48 0F 2A C1
        enc.cvtsi2sd_xmm_r64(0, 1);
        assert_eq!(enc.buffer, vec![0xF2, 0x48, 0x0F, 0x2A, 0xC1]);
        enc.buffer.clear();

        // cvttsd2si rcx (1), xmm0 -> F3 48 0F 2C C0
        enc.cvttsd2si_r64_xmm(1, 0);
        assert_eq!(enc.buffer, vec![0xF2, 0x48, 0x0F, 0x2C, 0xC8]);
        enc.buffer.clear();

        // cvtss2sd xmm0, xmm1 -> F3 0F 5A C1
        enc.cvtss2sd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0xF3, 0x0F, 0x5A, 0xC1]);
        enc.buffer.clear();

        // cvtsd2ss xmm0, xmm1 -> F2 0F 5A C1
        enc.cvtsd2ss_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0xF2, 0x0F, 0x5A, 0xC1]);
        enc.buffer.clear();

        // xorpd xmm0, xmm1 -> 66 0F 57 C1
        enc.xorpd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0x57, 0xC1]);
        enc.buffer.clear();
    }

    #[test]
    fn test_sse2_paddq_psubq_and_avx2_vex_encodings() {
        let mut enc = X86_64Encoder::new();

        // paddq xmm0, xmm1 -> 66 0F D4 C1
        enc.paddq_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0xD4, 0xC1]);
        enc.buffer.clear();

        // psubq xmm0, xmm1 -> 66 0F FB C1
        enc.psubq_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0xFB, 0xC1]);
        enc.buffer.clear();

        // vpaddd ymm0, ymm1, ymm2 -> C4 E1 75 FE C2
        enc.vpaddd_ymm(0, 1, 2);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x75, 0xFE, 0xC2]);
        enc.buffer.clear();

        // vpaddq ymm0, ymm1, ymm2 -> C4 E1 75 D4 C2
        enc.vpaddq_ymm(0, 1, 2);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x75, 0xD4, 0xC2]);
        enc.buffer.clear();

        // vpxor ymm3, ymm3, ymm3 -> C4 E1 65 EF DB
        enc.vpxor_ymm(3, 3, 3);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x65, 0xEF, 0xDB]);
        enc.buffer.clear();

        // vmovdqu ymm0, [rbp-32] -> C4 E1 7E 6F 45 E0
        enc.vmovdqu_ymm_mem(0, 5, -32, None);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x7E, 0x6F, 0x45, 0xE0]);
        enc.buffer.clear();

        // vmovdqu [rbp-32], ymm0 -> C4 E1 7E 7F 45 E0
        enc.vmovdqu_mem_ymm(5, -32, None, 0);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x7E, 0x7F, 0x45, 0xE0]);
        enc.buffer.clear();

        // movaps xmm0, [rbp-16] -> 0F 28 45 F0
        enc.movaps_xmm_mem(0, 5, -16, None);
        assert_eq!(enc.buffer, vec![0x0F, 0x28, 0x45, 0xF0]);
        enc.buffer.clear();

        // vpmulld ymm0, ymm1, ymm2 -> C4 E2 75 40 C2
        enc.vpmulld_ymm(0, 1, 2);
        assert_eq!(enc.buffer, vec![0xC4, 0xE2, 0x75, 0x40, 0xC2]);
        enc.buffer.clear();

        // pshufd xmm0, xmm1, 0x4E -> 66 0F 70 C1 4E
        enc.pshufd_xmm_xmm_imm8(0, 1, 0x4E);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0x70, 0xC1, 0x4E]);
        enc.buffer.clear();

        // vextracti128 xmm0, ymm1, 1 -> C4 E3 7D 39 C8 01
        enc.vextracti128_xmm_ymm_imm8(0, 1, 1);
        assert_eq!(enc.buffer, vec![0xC4, 0xE3, 0x7D, 0x39, 0xC8, 0x01]);
        enc.buffer.clear();

        // pcmpeqd xmm0, xmm1 -> 66 0F 76 C1
        enc.pcmpeqd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0x76, 0xC1]);
        enc.buffer.clear();

        // pcmpgtd xmm0, xmm1 -> 66 0F 66 C1
        enc.pcmpgtd_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0x66, 0xC1]);
        enc.buffer.clear();

        // pand/pandn/por xmm0, xmm1
        enc.pand_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0xDB, 0xC1]);
        enc.buffer.clear();
        enc.pandn_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0xDF, 0xC1]);
        enc.buffer.clear();
        enc.por_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0xEB, 0xC1]);
        enc.buffer.clear();

        // vpandn ymm0, ymm1, ymm2 -> C4 E1 75 DF C2
        enc.vpandn_ymm(0, 1, 2);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x75, 0xDF, 0xC2]);
        enc.buffer.clear();

        // vaddps ymm0, ymm1, ymm2 -> C4 E1 74 58 C2
        enc.vaddps_ymm(0, 1, 2);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x74, 0x58, 0xC2]);
        enc.buffer.clear();

        // vmulpd ymm0, ymm1, ymm2 -> C4 E1 75 59 C2
        enc.vmulpd_ymm(0, 1, 2);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x75, 0x59, 0xC2]);
        enc.buffer.clear();

        // vextractf128 xmm0, ymm1, 1 -> C4 E3 7D 19 C8 01
        enc.vextractf128_xmm_ymm_imm8(0, 1, 1);
        assert_eq!(enc.buffer, vec![0xC4, 0xE3, 0x7D, 0x19, 0xC8, 0x01]);
        enc.buffer.clear();

        // cmppd xmm0, xmm1, 1 -> 66 0F C2 C1 01
        enc.cmppd_xmm_xmm_imm8(0, 1, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0xC2, 0xC1, 0x01]);
        enc.buffer.clear();

        // shufpd xmm0, xmm1, 0x01 -> 66 0F C6 C1 01
        enc.shufpd_xmm_xmm_imm8(0, 1, 0x01);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0xC6, 0xC1, 0x01]);
        enc.buffer.clear();

        // pcmpeqq xmm0, xmm1 -> 66 0F 38 29 C1
        enc.pcmpeqq_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0x38, 0x29, 0xC1]);
        enc.buffer.clear();

        // pcmpgtq xmm0, xmm1 -> 66 0F 38 37 C1
        enc.pcmpgtq_xmm_xmm(0, 1);
        assert_eq!(enc.buffer, vec![0x66, 0x0F, 0x38, 0x37, 0xC1]);
        enc.buffer.clear();

        // vpcmpeqd ymm0, ymm1, ymm2 -> C4 E1 75 76 C2
        enc.vpcmpeqd_ymm(0, 1, 2);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x75, 0x76, 0xC2]);
        enc.buffer.clear();

        // vpcmpgtd ymm0, ymm1, ymm2 -> C4 E1 75 66 C2
        enc.vpcmpgtd_ymm(0, 1, 2);
        assert_eq!(enc.buffer, vec![0xC4, 0xE1, 0x75, 0x66, 0xC2]);
        enc.buffer.clear();

        // mul rcx -> 48 F7 E1
        enc.mul_r64(1);
        assert_eq!(enc.buffer, vec![0x48, 0xF7, 0xE1]);
        enc.buffer.clear();

        // cmovl rax, rcx -> 48 0F 4C C1
        enc.cmovcc_r64_r64(crate::machine_ir::ConditionCode::LessThan, 0, 1);
        assert_eq!(enc.buffer, vec![0x48, 0x0F, 0x4C, 0xC1]);
        enc.buffer.clear();

        // adc rax, rcx -> 48 11 C8
        enc.adc_r64_r64(0, 1);
        assert_eq!(enc.buffer, vec![0x48, 0x11, 0xC8]);
        enc.buffer.clear();

        // sbb rax, rcx -> 48 19 C8
        enc.sbb_r64_r64(0, 1);
        assert_eq!(enc.buffer, vec![0x48, 0x19, 0xC8]);
        enc.buffer.clear();
    }
}
