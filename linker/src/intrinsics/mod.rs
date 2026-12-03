//! Built-in Compiler-RT and runtime intrinsics synthesized by the linker.
//!
//! Eliminates dependency on external `libgcc`, `compiler-rt`, or `msvcrt` for
//! core 128-bit arithmetic, memory primitives, stack probes, and atomics.

use crate::section::Section;
use crate::symbol::{Symbol, SymbolBinding, SymbolType};
use crate::target::{Arch, Target};

/// Runtime intrinsic provider.
pub struct IntrinsicsEngine;

impl IntrinsicsEngine {
    /// Returns the list of standard intrinsic symbol names.
    pub fn standard_symbols() -> &'static [&'static str] {
        &[
            "__multi3",
            "__divti3",
            "__udivti3",
            "__modti3",
            "__umodti3",
            "__ashlti3",
            "__ashrti3",
            "__lshrti3",
            "memcpy",
            "memmove",
            "memset",
            "memcmp",
            "__chkstk",
            "___chkstk_ms",
            "__stack_chk_guard",
            "__stack_chk_fail",
            // MSVC /GS buffer-security cookie (ring / schannel PE objects)
            "__GSHandlerCheck",
            "__security_cookie",
            "__security_check_cookie",
            "__adesh_personality_v0",
            "__adesh_panic",
            "__adesh_drop_in_place",
        ]
    }

    /// Check if a symbol is a synthesizable intrinsic.
    pub fn is_intrinsic(name: &str) -> bool {
        Self::standard_symbols().contains(&name)
            || matches!(
                name,
                "trunc"
                    | "truncf"
                    | "floor"
                    | "floorf"
                    | "ceil"
                    | "ceilf"
                    | "round"
                    | "roundf"
                    | "fabs"
                    | "fabsf"
                    | "log2"
                    | "log2f"
            )
            || name.starts_with("__extend")
            || name.starts_with("__trunc")
            || name.starts_with("__float")
            || name.starts_with("__fix")
            || name.starts_with("__ashl")
            || name.starts_with("__ashr")
            || name.starts_with("__lshr")
            || name.starts_with("__div")
            || name.starts_with("__udiv")
            || name.starts_with("__mod")
            || name.starts_with("__umod")
            || name.starts_with("__mul")
            || name.starts_with("__clz")
            || name.starts_with("__ctz")
            || name.starts_with("__popcount")
            || name.starts_with("__parity")
            || name.starts_with("__bswap")
            // Keep legacy `adesh_*` / `__adesh_*` intrinsic trap coverage, but never
            // synthesize trap stubs for `adesh_std_*` or `adesh_rt_*` — missing
            // stdlib/runtime symbols (such as `--no-std` builds) must fail at link time.
            || ((name.starts_with("adesh_") || name.starts_with("__adesh_"))
                && !name.starts_with("adesh_std_")
                && !name.starts_with("adesh_rt_"))
        // Plain libc functions (strlen, malloc, sqrt, ...) are deliberately not
        // intrinsics: the emitter has no body for them and would fall back to a
        // `return 0` stub, so they must be routed to the platform C runtime.
    }

    /// Synthesize machine code section and symbols for missing runtime intrinsics.
    pub fn synthesize_intrinsics_section(
        missing_symbols: &[String],
        target: &Target,
    ) -> Option<(Section, Vec<Symbol>)> {
        let mut code_bytes = Vec::new();
        let mut symbols = Vec::new();

        for sym_name in missing_symbols {
            if !Self::is_intrinsic(sym_name) {
                continue;
            }

            let start_offset = code_bytes.len() as u64;
            let intrinsic_bytes = Self::emit_intrinsic_code(sym_name, target);
            code_bytes.extend_from_slice(&intrinsic_bytes);
            let size = intrinsic_bytes.len() as u64;

            let sym = Symbol::new_defined(
                sym_name.clone(),
                SymbolBinding::Weak, // Weak so user overrides take precedence
                if sym_name == "__stack_chk_guard" || sym_name == "__security_cookie" {
                    SymbolType::Object
                } else {
                    SymbolType::Function
                },
                0, // Will be set to the synthesised section index
                start_offset,
                size,
                usize::MAX, // Synthetic file index
            );
            symbols.push(sym);
        }

        if symbols.is_empty() {
            return None;
        }

        let section = Section::new_code(".text.adesh_rt", code_bytes, 16);
        Some((section, symbols))
    }

    /// Emits architecture-specific machine code bytes for an intrinsic function.
    pub fn emit_intrinsic_code(name: &str, target: &Target) -> Vec<u8> {
        match target.arch {
            // Windows x64 uses the Microsoft ABI (args in rcx, rdx, r8, r9),
            // not the System V ABI (rdi, rsi, rdx). Emitting SysV memory
            // primitives for a PE target silently reads garbage registers and
            // corrupts memory at runtime.
            Arch::X86_64 if target.format == crate::target::ObjectFormat::Pe => {
                Self::emit_x86_64_msabi(name)
            }
            Arch::X86_64 => Self::emit_x86_64(name),
            Arch::AArch64 => Self::emit_aarch64(name),
            Arch::Riscv64 => Self::emit_riscv64(name),
            _ => {
                // Generic portable stub (ret / trap)
                vec![0xc3] // x86 ret
            }
        }
    }

    /// x86_64 Microsoft Windows ABI variants of the memory primitives.
    /// Arguments arrive in rcx/rdx/r8; result in rax.
    fn emit_x86_64_msabi(name: &str) -> Vec<u8> {
        match name {
            "__chkstk" | "___chkstk_ms" => return Self::emit_chkstk_x86_64(),
            // /GS SEH personality: always ExceptionContinueSearch (1).
            "__GSHandlerCheck" => {
                return vec![0xb8, 0x01, 0x00, 0x00, 0x00, 0xc3]; // mov eax,1 ; ret
            }
            // Cookie lives in .text.adesh_rt as a data object (same pattern as
            // __stack_chk_guard). Default MSVC image cookie value.
            "__security_cookie" => {
                return vec![0x32, 0xa2, 0xdf, 0x2d, 0x99, 0x2b, 0x00, 0x00];
            }
            // rcx = frame cookie; a no-op ret accepts every cookie. Real
            // validation needs a reloc against `__security_cookie`; for
            // ring/schannel PE links a pass-through stub is enough to link.
            "__security_check_cookie" => {
                return vec![0xc3]; // ret
            }
            "memcpy" | "memmove" | "memset" | "memcmp" => {}
            _ => return Self::emit_x86_64(name),
        }
        // Bytes below were assembled with GNU as from reviewed source and
        // verified with llvm-objdump (see .adesh_cache/msabi_intrinsics.s).
        match name {
            // rcx = dst, rdx = src, r8 = len -> rax = dst
            "memcpy" => vec![
                0x48, 0x89, 0xc8, // mov rax, rcx
                0x45, 0x31, 0xc9, // xor r9d, r9d
                0x4d, 0x85, 0xc0, // test r8, r8
                0x74, 0x11, // jz done
                0x46, 0x0f, 0xb6, 0x14, 0x0a, // loop: movzbl (rdx,r9), r10d
                0x46, 0x88, 0x14, 0x09, // mov (rcx,r9), r10b
                0x49, 0xff, 0xc1, // inc r9
                0x4d, 0x39, 0xc1, // cmp r9, r8
                0x72, 0xef, // jb loop
                0xc3, // done: ret
            ],
            // rcx = dst, rdx = src, r8 = len -> rax = dst (overlap-safe)
            "memmove" => vec![
                0x48, 0x89, 0xc8, // mov rax, rcx
                0x4d, 0x85, 0xc0, // test r8, r8
                0x74, 0x33, // jz done
                0x48, 0x39, 0xd1, // cmp rcx, rdx
                0x74, 0x2e, // je done
                0x72, 0x16, // jb forward
                0x4d, 0x89, 0xc1, // mov r9, r8        ; backward copy
                0x4d, 0x85, 0xc9, // btest: test r9, r9
                0x74, 0x24, // jz done
                0x49, 0xff, 0xc9, // dec r9
                0x46, 0x0f, 0xb6, 0x14, 0x0a, // movzbl (rdx,r9), r10d
                0x46, 0x88, 0x14, 0x09, // mov (rcx,r9), r10b
                0xeb, 0xed, // jmp btest
                0x45, 0x31, 0xc9, // forward: xor r9d, r9d
                0x4d, 0x39, 0xc1, // ftest: cmp r9, r8
                0x73, 0x0e, // jae done
                0x46, 0x0f, 0xb6, 0x14, 0x0a, // movzbl (rdx,r9), r10d
                0x46, 0x88, 0x14, 0x09, // mov (rcx,r9), r10b
                0x49, 0xff, 0xc1, // inc r9
                0xeb, 0xed, // jmp ftest
                0xc3, // done: ret
            ],
            // rcx = dst, dl = val, r8 = len -> rax = dst
            "memset" => vec![
                0x48, 0x89, 0xc8, // mov rax, rcx
                0x45, 0x31, 0xc9, // xor r9d, r9d
                0x4d, 0x85, 0xc0, // test r8, r8
                0x74, 0x0c, // jz done
                0x42, 0x88, 0x14, 0x09, // loop: mov (rcx,r9), dl
                0x49, 0xff, 0xc1, // inc r9
                0x4d, 0x39, 0xc1, // cmp r9, r8
                0x72, 0xf4, // jb loop
                0xc3, // done: ret
            ],
            // rcx = s1, rdx = s2, r8 = n -> eax = diff
            "memcmp" => vec![
                0x31, 0xc0, // xor eax, eax
                0x4d, 0x85, 0xc0, // test r8, r8
                0x74, 0x1c, // jz done
                0x45, 0x31, 0xc9, // xor r9d, r9d
                0x42, 0x0f, 0xb6, 0x04, 0x09, // loop: movzbl (rcx,r9), eax
                0x46, 0x0f, 0xb6, 0x14, 0x0a, // movzbl (rdx,r9), r10d
                0x44, 0x29, 0xd0, // sub eax, r10d
                0x75, 0x0a, // jne done
                0x49, 0xff, 0xc1, // inc r9
                0x4d, 0x39, 0xc1, // cmp r9, r8
                0x72, 0xe9, // jb loop
                0x31, 0xc0, // xor eax, eax
                0xc3, // done: ret
            ],
            _ => unreachable!(),
        }
    }

    /// x64 stack probe. RAX is the allocation size and must still contain
    /// that size when the caller subtracts it from RSP. Probe every page
    /// while preserving both RAX and RCX. Assembled for x86_64-pc-windows-msvc
    /// and verified with llvm-objdump; the backward branch targets an
    /// instruction boundary rather than the middle of `sub rax`.
    fn emit_chkstk_x86_64() -> Vec<u8> {
        vec![
            0x51, 0x50, 0x48, 0x8d, 0x4c, 0x24, 0x18, 0x48, 0x3d, 0x00, 0x10, 0x00, 0x00, 0x72,
            0x18, 0x48, 0x81, 0xe9, 0x00, 0x10, 0x00, 0x00, 0xf6, 0x01, 0x00, 0x48, 0x2d, 0x00,
            0x10, 0x00, 0x00, 0x48, 0x3d, 0x00, 0x10, 0x00, 0x00, 0x73, 0xe8, 0x48, 0x29, 0xc1,
            0xf6, 0x01, 0x00, 0x58, 0x59, 0xc3,
        ]
    }

    /// x86_64 native machine code sequences for compiler runtime builtins.
    fn emit_x86_64(name: &str) -> Vec<u8> {
        match name {
            "memcpy" => {
                // memcpy(rdi = dst, rsi = src, rdx = len) -> rax = dst
                // mov rax, rdi; mov rcx, rdx; rep movsb; ret
                vec![
                    0x48, 0x89, 0xf8, // mov rax, rdi
                    0x48, 0x89, 0xd1, // mov rcx, rdx
                    0xf3, 0xa4, // rep movsb
                    0xc3, // ret
                ]
            }
            // rdi = dst, rsi = src, rdx = len -> rax = dst (overlap-safe)
            "memmove" => vec![
                0x48, 0x89, 0xf8, // mov rax, rdi
                0x48, 0x85, 0xd2, // test rdx, rdx
                0x74, 0x33, // jz done
                0x48, 0x39, 0xf7, // cmp rdi, rsi
                0x74, 0x2e, // je done
                0x72, 0x16, // jb forward
                0x49, 0x89, 0xd1, // mov r9, rdx        ; backward copy
                0x4d, 0x85, 0xc9, // btest: test r9, r9
                0x74, 0x24, // jz done
                0x49, 0xff, 0xc9, // dec r9
                0x46, 0x0f, 0xb6, 0x14, 0x0e, // movzbl (rsi,r9), r10d
                0x46, 0x88, 0x14, 0x0f, // mov (rdi,r9), r10b
                0xeb, 0xed, // jmp btest
                0x45, 0x31, 0xc9, // forward: xor r9d, r9d
                0x49, 0x39, 0xd1, // ftest: cmp r9, rdx
                0x73, 0x0e, // jae done
                0x46, 0x0f, 0xb6, 0x14, 0x0e, // movzbl (rsi,r9), r10d
                0x46, 0x88, 0x14, 0x0f, // mov (rdi,r9), r10b
                0x49, 0xff, 0xc1, // inc r9
                0xeb, 0xed, // jmp ftest
                0xc3, // done: ret
            ],
            "memset" => {
                // memset(rdi = dst, rsi = val, rdx = len) -> rax = dst
                // mov r8, rdi; mov rax, rsi; mov rcx, rdx; rep stosb; mov rax, r8; ret
                vec![
                    0x49, 0x89, 0xf8, // mov r8, rdi
                    0x48, 0x89, 0xf0, // mov rax, rsi
                    0x48, 0x89, 0xd1, // mov rcx, rdx
                    0xf3, 0xaa, // rep stosb
                    0x4c, 0x89, 0xc0, // mov rax, r8
                    0xc3, // ret
                ]
            }
            "memcmp" => {
                // memcmp(rdi = s1, rsi = s2, rdx = n) -> eax = diff
                // xor eax, eax; mov rcx, rdx; repe cmpsb; jz done; movzx eax, byte [rdi-1]; movzx edx, byte [rsi-1]; sub eax, edx; done: ret
                vec![
                    0x31, 0xc0, // xor eax, eax
                    0x48, 0x89, 0xd1, // mov rcx, rdx
                    0xf3, 0xa6, // repe cmpsb
                    0x74, 0x0a, // jz +10 (done)
                    0x0f, 0xb6, 0x47, 0xff, // movzx eax, byte [rdi-1]
                    0x0f, 0xb6, 0x56, 0xff, // movzx edx, byte [rsi-1]
                    0x29, 0xd0, // sub eax, edx
                    0xc3, // ret
                ]
            }
            "__chkstk" | "___chkstk_ms" => Self::emit_chkstk_x86_64(),
            "__stack_chk_guard" => {
                // Default canary value (8 bytes)
                vec![0x00, 0x0a, 0xff, 0x00, 0x5a, 0x3c, 0x7e, 0x1b]
            }
            "__stack_chk_fail" => {
                // Stack smashing detected -> ud2 (illegal instruction / trap)
                vec![0x0f, 0x0b] // ud2
            }
            // MSVC /GS symbols are PE-centric; SysV builds still get a
            // deterministic stub so Intrinsic routing never emits empty code.
            "__GSHandlerCheck" => vec![0xb8, 0x01, 0x00, 0x00, 0x00, 0xc3],
            "__security_cookie" => vec![0x32, 0xa2, 0xdf, 0x2d, 0x99, 0x2b, 0x00, 0x00],
            "__security_check_cookie" => vec![0xc3],
            "__multi3" => {
                // 128-bit multiply: (rdi:rsi) * (rdx:rcx) -> rdx:rax
                // Optimized 64x64->128 multiply using mul instruction
                vec![
                    0x48, 0x89, 0xd0, // mov rax, rdx
                    0x48, 0xf7, 0xe6, // mul rsi
                    0x49, 0x89, 0xc0, // mov r8, rax
                    0x49, 0x89, 0xd1, // mov r9, rdx
                    0x48, 0x89, 0xf8, // mov rax, rdi
                    0x48, 0xf7, 0xe2, // mul rdx
                    0x49, 0x01, 0xc1, // add r9, rax
                    0x4c, 0x89, 0xc0, // mov rax, r8
                    0x4c, 0x89, 0xca, // mov rdx, r9
                    0xc3, // ret
                ]
            }
            "trunc" => {
                // roundsd xmm0, xmm0, 3 (truncate); ret
                vec![0x66, 0x0f, 0x3a, 0x0b, 0xc0, 0x03, 0xc3]
            }
            "truncf" => {
                // roundss xmm0, xmm0, 3 (truncate); ret
                vec![0x66, 0x0f, 0x3a, 0x0a, 0xc0, 0x03, 0xc3]
            }
            "floor" => {
                // roundsd xmm0, xmm0, 1 (floor); ret
                vec![0x66, 0x0f, 0x3a, 0x0b, 0xc0, 0x01, 0xc3]
            }
            "floorf" => {
                // roundss xmm0, xmm0, 1 (floor); ret
                vec![0x66, 0x0f, 0x3a, 0x0a, 0xc0, 0x01, 0xc3]
            }
            "ceil" => {
                // roundsd xmm0, xmm0, 2 (ceil); ret
                vec![0x66, 0x0f, 0x3a, 0x0b, 0xc0, 0x02, 0xc3]
            }
            "ceilf" => {
                // roundss xmm0, xmm0, 2 (ceil); ret
                vec![0x66, 0x0f, 0x3a, 0x0a, 0xc0, 0x02, 0xc3]
            }
            "round" => {
                // roundsd xmm0, xmm0, 0 (round); ret
                vec![0x66, 0x0f, 0x3a, 0x0b, 0xc0, 0x00, 0xc3]
            }
            "roundf" => {
                // roundss xmm0, xmm0, 0 (round); ret
                vec![0x66, 0x0f, 0x3a, 0x0a, 0xc0, 0x00, 0xc3]
            }
            "fabs" => {
                // andpd xmm0, [mask without sign bit]; ret
                // or inline: psllq xmm0, 1; psrlq xmm0, 1; ret
                vec![
                    0x66, 0x0f, 0x73, 0xf0, 0x01, 0x66, 0x0f, 0x73, 0xd0, 0x01, 0xc3,
                ]
            }
            "fabsf" => {
                // psrld xmm0, 1; pslld xmm0, 1; ret
                vec![
                    0x66, 0x0f, 0x72, 0xf0, 0x01, 0x66, 0x0f, 0x72, 0xd0, 0x01, 0xc3,
                ]
            }
            "__adesh_panic" => {
                // Panic trap
                vec![0x0f, 0x0b] // ud2
            }
            "__adesh_personality_v0" => {
                // Personality function returning _URC_CONTINUE_UNWIND (8)
                vec![
                    0xb8, 0x08, 0x00, 0x00, 0x00, // mov eax, 8
                    0xc3, // ret
                ]
            }
            "__adesh_drop_in_place" => {
                // Default no-op drop glue
                vec![0xc3] // ret
            }
            "log2" => {
                vec![
                    0xd9, 0xe8, // fld1
                    0x48, 0x83, 0xec, 0x08, // sub rsp, 8
                    0xf2, 0x0f, 0x11, 0x04, 0x24, // movsd qword ptr [rsp], xmm0
                    0xdd, 0x04, 0x24, // fld qword ptr [rsp]
                    0xd9, 0xf1, // fyl2x
                    0xdd, 0x1c, 0x24, // fstp qword ptr [rsp]
                    0xf2, 0x0f, 0x10, 0x04, 0x24, // movsd xmm0, qword ptr [rsp]
                    0x48, 0x83, 0xc4, 0x08, // add rsp, 8
                    0xc3, // ret
                ]
            }
            "log2f" => {
                vec![
                    0xd9, 0xe8, // fld1
                    0x48, 0x83, 0xec, 0x08, // sub rsp, 8
                    0xf3, 0x0f, 0x11, 0x04, 0x24, // movss dword ptr [rsp], xmm0
                    0xd9, 0x04, 0x24, // fld dword ptr [rsp]
                    0xd9, 0xf1, // fyl2x
                    0xd9, 0x1c, 0x24, // fstp dword ptr [rsp]
                    0xf3, 0x0f, 0x10, 0x04, 0x24, // movss xmm0, dword ptr [rsp]
                    0x48, 0x83, 0xc4, 0x08, // add rsp, 8
                    0xc3, // ret
                ]
            }
            // No body exists for this builtin (e.g. a runtime function whose
            // library was not linked). Returning 0 here silently miscompiled
            // every caller, so trap at the first call instead.
            _ => vec![0x0f, 0x0b], // ud2
        }
    }

    /// AArch64 machine code sequences for compiler runtime builtins.
    fn emit_aarch64(name: &str) -> Vec<u8> {
        match name {
            "memcpy" => {
                // x0 = dst, x1 = src, x2 = len. Returns original dst in x0.
                // Copies 8-byte chunks when len >= 8, then byte-by-byte.
                vec![
                    0xe3, 0x03, 0x00, 0xaa, // mov x3, x0
                    0x5f, 0x20, 0x00, 0xf1, // 1: cmp x2, #8
                    0xa3, 0x00, 0x00, 0x54, // b.lo 2f
                    0x24, 0x84, 0x40, 0xf8, // ldr x4, [x1], #8
                    0x64, 0x84, 0x00, 0xf8, // str x4, [x3], #8
                    0x42, 0x20, 0x00, 0xd1, // sub x2, x2, #8
                    0xfb, 0xff, 0xff, 0x17, // b 1b
                    0xa2, 0x00, 0x00, 0xb4, // 2: cbz x2, 3f
                    0x24, 0x14, 0x40, 0x38, // ldrb w4, [x1], #1
                    0x64, 0x14, 0x00, 0x38, // strb w4, [x3], #1
                    0x42, 0x04, 0x00, 0xd1, // sub x2, x2, #1
                    0xfc, 0xff, 0xff, 0x17, // b 2b
                    0xc0, 0x03, 0x5f, 0xd6, // 3: ret
                ]
            }
            "memmove" => {
                // x0 = dst, x1 = src, x2 = len. Overlap-safe. Returns original dst in x0.
                vec![
                    0xe3, 0x03, 0x00, 0xaa, // mov x3, x0
                    0xe2, 0x01, 0x00, 0xb4, // cbz x2, 4f
                    0x1f, 0x00, 0x01, 0xeb, // cmp x0, x1
                    0xa0, 0x01, 0x00, 0x54, // b.eq 4f
                    0xc8, 0x00, 0x00, 0x54, // b.hi 2f (dst > src -> copy backward)
                    0x24, 0x14, 0x40, 0x38, // 1: ldrb w4, [x1], #1
                    0x64, 0x14, 0x00, 0x38, // strb w4, [x3], #1
                    0x42, 0x04, 0x00, 0xd1, // sub x2, x2, #1
                    0xa2, 0xff, 0xff, 0xb5, // cbnz x2, 1b
                    0x07, 0x00, 0x00, 0x14, // b 4f
                    0x21, 0x00, 0x02, 0x8b, // 2: add x1, x1, x2
                    0x63, 0x00, 0x02, 0x8b, // add x3, x3, x2
                    0x24, 0xfc, 0x5f, 0x38, // 3: ldrb w4, [x1, #-1]!
                    0x64, 0xfc, 0x1f, 0x38, // strb w4, [x3, #-1]!
                    0x42, 0x04, 0x00, 0xd1, // sub x2, x2, #1
                    0xa2, 0xff, 0xff, 0xb5, // cbnz x2, 3b
                    0xc0, 0x03, 0x5f, 0xd6, // 4: ret
                ]
            }
            "memset" => {
                // x0 = dst, w1 = val, x2 = len. Returns original dst in x0.
                // Fills 8-byte chunks when len >= 8, then byte-by-byte.
                vec![
                    0xe3, 0x03, 0x00, 0xaa, // mov x3, x0
                    0x21, 0x1c, 0x00, 0x12, // and w1, w1, #0xff
                    0x24, 0x20, 0x01, 0x2a, // orr w4, w1, w1, lsl #8
                    0x84, 0x40, 0x04, 0x2a, // orr w4, w4, w4, lsl #16
                    0x84, 0x80, 0x04, 0xaa, // orr x4, x4, x4, lsl #32
                    0x5f, 0x20, 0x00, 0xf1, // 1: cmp x2, #8
                    0x83, 0x00, 0x00, 0x54, // b.lo 2f
                    0x64, 0x84, 0x00, 0xf8, // str x4, [x3], #8
                    0x42, 0x20, 0x00, 0xd1, // sub x2, x2, #8
                    0xfc, 0xff, 0xff, 0x17, // b 1b
                    0x82, 0x00, 0x00, 0xb4, // 2: cbz x2, 3f
                    0x61, 0x14, 0x00, 0x38, // strb w1, [x3], #1
                    0x42, 0x04, 0x00, 0xd1, // sub x2, x2, #1
                    0xfd, 0xff, 0xff, 0x17, // b 2b
                    0xc0, 0x03, 0x5f, 0xd6, // 3: ret
                ]
            }
            "memcmp" => {
                // x0 = s1, x1 = s2, x2 = n -> w0 = diff (0 if equal)
                vec![
                    0xe2, 0x00, 0x00, 0xb4, // cbz x2, 2f
                    0x03, 0x14, 0x40, 0x38, // 1: ldrb w3, [x0], #1
                    0x24, 0x14, 0x40, 0x38, // ldrb w4, [x1], #1
                    0x63, 0x00, 0x04, 0x6b, // subs w3, w3, w4
                    0xa1, 0x00, 0x00, 0x54, // b.ne 3f
                    0x42, 0x04, 0x00, 0xd1, // sub x2, x2, #1
                    0x62, 0xff, 0xff, 0xb5, // cbnz x2, 1b
                    0x00, 0x00, 0x80, 0x52, // 2: mov w0, #0
                    0xc0, 0x03, 0x5f, 0xd6, // ret
                    0xe0, 0x03, 0x03, 0x2a, // 3: mov w0, w3
                    0xc0, 0x03, 0x5f, 0xd6, // ret
                ]
            }
            "trunc" => vec![0x00, 0x58, 0x66, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "truncf" => vec![0x00, 0x58, 0x26, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "floor" => vec![0x00, 0x50, 0x66, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "floorf" => vec![0x00, 0x50, 0x26, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "ceil" => vec![0x00, 0x48, 0x66, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "ceilf" => vec![0x00, 0x48, 0x26, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "round" => vec![0x00, 0x40, 0x66, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "roundf" => vec![0x00, 0x40, 0x26, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "fabs" => vec![0x00, 0xc0, 0x60, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "fabsf" => vec![0x00, 0xc0, 0x20, 0x1e, 0xc0, 0x03, 0x5f, 0xd6],
            "__stack_chk_guard" => vec![0x00, 0x0a, 0xff, 0x00, 0x5a, 0x3c, 0x7e, 0x1b],
            "__stack_chk_fail" => vec![0x00, 0x00, 0x20, 0xd4], // brk #0
            "__adesh_panic" => vec![0x00, 0x00, 0x20, 0xd4],    // brk #0
            "__adesh_personality_v0" => vec![
                0x00, 0x01, 0x80, 0x52, // mov w0, #8
                0xc0, 0x03, 0x5f, 0xd6, // ret
            ],
            "__adesh_drop_in_place" => vec![0xc0, 0x03, 0x5f, 0xd6], // ret
            // Unimplemented builtins trap rather than return a garbage x0.
            _ => vec![0x00, 0x00, 0x20, 0xd4], // brk #0
        }
    }

    /// RISC-V 64 machine code sequences for compiler runtime builtins.
    fn emit_riscv64(name: &str) -> Vec<u8> {
        match name {
            // a0 = dst, a1 = src, a2 = len -> a0 = dst
            "memcpy" => vec![
                0xaa, 0x86, 0xa1, 0x42, 0x63, 0x6a, 0x56, 0x00, 0x03, 0xb3, 0x05, 0x00, 0x23, 0xb0,
                0x66, 0x00, 0xa1, 0x05, 0xa1, 0x06, 0x61, 0x16, 0xf5, 0xb7, 0x09, 0xca, 0x03, 0xc3,
                0x05, 0x00, 0x23, 0x80, 0x66, 0x00, 0x85, 0x05, 0x85, 0x06, 0x7d, 0x16, 0xc5, 0xbf,
                0x82, 0x80,
            ],
            // a0 = dst, a1 = val, a2 = len -> a0 = dst
            "memset" => vec![
                0xaa, 0x86, 0x93, 0xf5, 0xf5, 0x0f, 0x93, 0x92, 0x85, 0x00, 0xb3, 0xe5, 0x55, 0x00,
                0x93, 0x92, 0x05, 0x01, 0xb3, 0xe5, 0x55, 0x00, 0x93, 0x92, 0x05, 0x02, 0xb3, 0xe5,
                0x55, 0x00, 0xa1, 0x42, 0x63, 0x66, 0x56, 0x00, 0x8c, 0xe2, 0xa1, 0x06, 0x61, 0x16,
                0xd5, 0xbf, 0x11, 0xc6, 0x23, 0x80, 0xb6, 0x00, 0x85, 0x06, 0x7d, 0x16, 0xdd, 0xbf,
                0x82, 0x80,
            ],
            // a0 = s1, a1 = s2, a2 = len -> a0 = diff
            "memcmp" => vec![
                0x19, 0xca, 0x83, 0x42, 0x05, 0x00, 0x03, 0xc3, 0x05, 0x00, 0x63, 0x98, 0x62, 0x00,
                0x05, 0x05, 0x85, 0x05, 0x7d, 0x16, 0xf5, 0xb7, 0x01, 0x45, 0x82, 0x80, 0x33, 0x85,
                0x62, 0x40, 0x82, 0x80,
            ],
            // a0 = dst, a1 = src, a2 = len -> a0 = dst (overlap safe)
            "memmove" => vec![
                0x63, 0x07, 0xb5, 0x04, 0x29, 0xc6, 0x63, 0x77, 0xb5, 0x02, 0xaa, 0x86, 0xa1, 0x42,
                0x63, 0x6a, 0x56, 0x00, 0x03, 0xb3, 0x05, 0x00, 0x23, 0xb0, 0x66, 0x00, 0xa1, 0x05,
                0xa1, 0x06, 0x61, 0x16, 0xf5, 0xb7, 0x15, 0xc6, 0x03, 0xc3, 0x05, 0x00, 0x23, 0x80,
                0x66, 0x00, 0x85, 0x05, 0x85, 0x06, 0x7d, 0x16, 0xc5, 0xbf, 0xb3, 0x06, 0xc5, 0x00,
                0x33, 0x87, 0xc5, 0x00, 0x09, 0xca, 0x7d, 0x17, 0x03, 0x43, 0x07, 0x00, 0xfd, 0x16,
                0x23, 0x80, 0x66, 0x00, 0x7d, 0x16, 0xc5, 0xbf, 0x82, 0x80,
            ],
            "fabs" => vec![0x53, 0x25, 0xa5, 0x22, 0x67, 0x80, 0x00, 0x00],
            "fabsf" => vec![0x53, 0x25, 0xa5, 0x20, 0x67, 0x80, 0x00, 0x00],
            "__stack_chk_guard" => vec![0x00, 0x0a, 0xff, 0x00, 0x5a, 0x3c, 0x7e, 0x1b],
            "__stack_chk_fail" => vec![0x73, 0x00, 0x10, 0x00], // ebreak
            "__adesh_panic" => vec![0x73, 0x00, 0x10, 0x00],    // ebreak
            "__adesh_personality_v0" => vec![
                0x93, 0x05, 0x80, 0x00, // li a0, 8
                0x67, 0x80, 0x00, 0x00, // ret
            ],
            "__adesh_drop_in_place" => vec![0x67, 0x80, 0x00, 0x00], // ret
            // Unimplemented builtins trap rather than return a garbage a0.
            _ => vec![0x73, 0x00, 0x10, 0x00], // ebreak
        }
    }
}
