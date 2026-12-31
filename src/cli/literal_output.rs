//! Runtime-free lowering for a closed sequence of constant stdout writes.
use super::build::{AotBuildConfig, EmitType};
use crate::parsing::ast::{ExprKind, Stmt, StmtKind, Value};
use adesh_linker::target::{Arch, Os, Target};
use std::path::Path;

fn payload(program: &[Stmt]) -> Option<Vec<u8>> {
    let body = match program {
        [stmt] => match &stmt.kind {
            StmtKind::Function(f, false)
                if f.name == "main"
                    && f.params.is_empty()
                    && f.ret_type.is_none()
                    && f.decorators.is_empty()
                    && f.type_params.is_empty()
                    && !f.is_async
                    && !f.is_test
                    && !f.is_unsafe =>
            {
                f.body.as_slice()
            }
            _ => program,
        },
        _ => program,
    };
    let mut bytes = Vec::new();
    for stmt in body {
        let StmtKind::ExprStmt(expr) = &stmt.kind else {
            return None;
        };
        let ExprKind::Call(fun, args, types) = &expr.kind else {
            return None;
        };
        let ExprKind::Variable(name) = &fun.kind else {
            return None;
        };
        let [arg] = args.as_slice() else { return None };
        let ExprKind::Literal(Value::Str(text)) = &arg.kind else {
            return None;
        };
        if !matches!(name.as_str(), "print" | "println")
            || !types.is_empty()
            || !text.is_ascii()
            || text.contains(['\0', '{', '}', '$'])
            || bytes.len() + text.len() >= 4000
        {
            return None;
        }
        bytes.extend(text.as_bytes());
        bytes.push(b'\n');
    }
    (!bytes.is_empty()).then_some(bytes)
}

pub(super) fn emit(c: &AotBuildConfig, ast: &[Stmt], path: &Path) -> Result<bool, String> {
    if c.emit != EmitType::Executable
        || c.codegen_backend != "adesh"
        || c.debug_info
        || c.external_linker
        || c.library_mode
        || c.pgo.is_some()
        || c.emit_header.is_some()
        || c.emit_boxing_report
        || c.stdlib_path.is_some()
        || !c.link_libs.is_empty()
        || !c.lib_dirs.is_empty()
        || c.linker_args.iter().any(|a| a != "-s")
    {
        return Ok(false);
    }
    let Some(data) = payload(ast) else {
        return Ok(false);
    };
    let target = match &c.target {
        Some(t) => Target::from_triple(t).map_err(|e| e.to_string())?,
        None => Target::host(),
    };
    let image = match (target.arch, target.os) {
        (Arch::X86_64, Os::Linux) => linux(&data, 62),
        (Arch::AArch64, Os::Linux) => linux(&data, 183),
        (Arch::Riscv64, Os::Linux) if data.len() < 2048 => linux(&data, 243),
        (Arch::X86_64, Os::Windows) => windows(&target, &data)?,
        _ => return Ok(false),
    };
    std::fs::write(path, image).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut permissions = path.metadata().map_err(|e| e.to_string())?.permissions();
        permissions.set_mode((permissions.mode() & 0o777) | 0o100);
        std::fs::set_permissions(path, permissions).map_err(|e| e.to_string())?;
    }
    Ok(true)
}

fn linux(data: &[u8], machine: u16) -> Vec<u8> {
    // ELF64 ET_DYN, one RX load covering headers and payload, explicit NX stack.
    let mut out = vec![0u8; 176];
    out[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    for (at, v) in [
        (16, 3u16),
        (18, 62),
        (20, 1),
        (24, 176),
        (32, 64),
        (52, 64),
        (54, 56),
        (56, 2),
        (64, 1),
        (68, 5),
        (112, 4096),
        (124, 6),
        (168, 16),
    ] {
        out[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    out[120..124].copy_from_slice(&0x6474e551u32.to_le_bytes());
    out[18..20].copy_from_slice(&machine.to_le_bytes());
    let len = data.len() as u32;
    if machine == 183 || machine == 243 {
        // Both ABIs use write=64 and exit=93. Load a PC-relative pointer
        // and length, retry EINTR, advance on short writes, fail on zero.
        let words = if machine == 183 {
            [
                0x10000221,
                0xd2800002 | (len << 5),
                0xd2800808,
                0xd2800020,
                0xd4000001,
                0xb100101f,
                0x54ffffa0,
                0xf100001f,
                0x540000cd,
                0x8b000021,
                0xeb000042,
                0x54ffff01,
                0xd2800000,
                0x14000002,
                0xd2800020,
                0xd2800ba8,
                0xd4000001,
            ]
        } else {
            [
                0x00000597,
                0x04458593,
                0x00000613 | (len << 20),
                0x04000893,
                0xffc00293,
                0x00100513,
                0x00000073,
                0xfe550ce3,
                0x00a05c63,
                0x00a585b3,
                0x40a60633,
                0xfe0614e3,
                0x00000513,
                0x0080006f,
                0x00100513,
                0x05d00893,
                0x00000073,
            ]
        };
        out.extend(words.into_iter().flat_map(u32::to_le_bytes));
    } else {
        // lea rsi,payload; mov edx,len; write(1,rsi,rdx), retry EINTR and
        // advance on short writes. Exit with status 1 on zero progress or error.
        out.extend([0x48, 0x8d, 0x35, 47, 0, 0, 0, 0xba]);
        out.extend((data.len() as u32).to_le_bytes());
        out.extend([
            0xbf, 1, 0, 0, 0, 0xb8, 1, 0, 0, 0, 0x0f, 5, 0x83, 0xf8, 0xfc, 0x74, 0xef, 0xbf, 1, 0,
            0, 0, 0x85, 0xc0, 0x7e, 9, 0x48, 1, 0xc6, 0x29, 0xc2, 0x75, 0xdf, 0x31, 0xff, 0xb8, 60,
            0, 0, 0, 0x0f, 5,
        ]);
    }
    out.extend(data);
    let size = (out.len() as u64).to_le_bytes();
    out[96..104].copy_from_slice(&size);
    out[104..112].copy_from_slice(&size);
    out
}

fn windows(target: &Target, data: &[u8]) -> Result<Vec<u8>, String> {
    use adesh_linker::{
        pe::{
            PeWriter,
            import::{ImportSymbol, build_import_table},
        },
        section::{MergedSection, SectionKind, flags},
    };
    let imports = ["GetStdHandle", "WriteFile"].map(|name| ImportSymbol {
        dll_name: "kernel32.dll".into(),
        symbol_name: name.into(),
        ordinal: None,
    });
    // One page each for text and .pdata, then the writer's import directory.
    let table = build_import_table(&imports, target.image_base, 0x3000);
    let mut text = MergedSection::new(
        ".text",
        SectionKind::Text,
        flags::ALLOC | flags::READ | flags::EXEC,
        16,
    );
    text.virtual_address = target.image_base + 0x1000;
    // 56-byte frame includes shadow space, fifth argument and bytes written.
    // GetStdHandle(STD_OUTPUT_HANDLE), WriteFile, check result and byte count.
    let b = &mut text.data;
    b.extend([
        0x48, 0x83, 0xec, 56, 0xb9, 0xf5, 0xff, 0xff, 0xff, 0xff, 0x15,
    ]);
    b.extend((table.symbol_iat_rvas["GetStdHandle"] - 0x100f).to_le_bytes());
    b.extend([0x48, 0x89, 0xc1, 0x48, 0x8d, 0x15, 54, 0, 0, 0, 0x41, 0xb8]);
    b.extend((data.len() as u32).to_le_bytes());
    b.extend([
        0x4c, 0x8d, 0x4c, 0x24, 40, 0x48, 0xc7, 0x44, 0x24, 32, 0, 0, 0, 0, 0xff, 0x15,
    ]);
    b.extend((table.symbol_iat_rvas["WriteFile"] - 0x1033).to_le_bytes());
    b.extend([0x85, 0xc0, 0x74, 14, 0x81, 0x7c, 0x24, 40]);
    b.extend((data.len() as u32).to_le_bytes());
    b.extend([
        0x75, 4, 0x31, 0xc0, 0xeb, 5, 0xb8, 1, 0, 0, 0, 0x48, 0x83, 0xc4, 56, 0xc3,
    ]);
    debug_assert_eq!(b.len(), 79);
    b.extend(data);
    while !b.len().is_multiple_of(4) {
        b.push(0);
    }
    let unwind = 0x1000 + b.len() as u32;
    b.extend([1, 4, 1, 0, 4, 0x62, 0, 0]); // UWOP_ALLOC_SMALL, 56 bytes
    text.size = b.len() as u64;
    let mut pdata =
        MergedSection::new(".pdata", SectionKind::Rodata, flags::ALLOC | flags::READ, 4);
    pdata.virtual_address = target.image_base + 0x2000;
    pdata.data = [0x1000, 0x104f, unwind]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
    pdata.size = 12;
    PeWriter::encode_executable(
        target,
        text.virtual_address,
        &[text, pdata],
        &[],
        &imports,
        None,
        None,
        &[],
        &[],
        false,
    )
    .map_err(|e| e.to_string())
}
