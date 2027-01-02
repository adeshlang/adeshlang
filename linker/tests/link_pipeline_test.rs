use adesh_linker::archive::Archive;
use adesh_linker::config::LinkConfig;
use adesh_linker::elf::ElfReader;
use adesh_linker::layout::LayoutEngine;
use adesh_linker::linker::Linker;
use adesh_linker::macho::MachOReader;
use adesh_linker::object::ObjectFile;
use adesh_linker::object::writer::ObjectWriter;
use adesh_linker::relocation::{Relocation, RelocationKind};
use adesh_linker::resolver::SymbolResolver;
use adesh_linker::section::{Section, SectionKind, flags as section_flags};
use adesh_linker::symbol::{Symbol, SymbolBinding, SymbolType};
use adesh_linker::target::Target;
use tempfile::tempdir;

#[test]
fn test_elf_local_gotpcrel_uses_slot_and_pie_relative_reloc() {
    let target = Target::from_triple("x86_64-unknown-linux-gnu").unwrap();
    let mut obj = ObjectFile::new("got-local.o".into(), target.clone(), 0);
    let mut text = Section::new_code(".text", vec![0xff, 0x15, 0, 0, 0, 0, 0xc3, 0xc3], 16);
    // `call *target_fn@GOTPCREL(%rip)`; ELF's field addend is -4.
    text.relocations.push(Relocation::new(
        2,
        "target_fn",
        RelocationKind::GotRelative32,
        -4,
    ));
    obj.add_section(text);
    obj.add_symbol(Symbol::new_defined(
        "main",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        7,
        0,
    ));
    obj.add_symbol(Symbol::new_defined(
        "target_fn",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        7,
        1,
        0,
    ));

    let mut objects = vec![obj];
    let mut resolver = SymbolResolver::new();
    resolver
        .resolve_with_target(&mut objects, &[], &target)
        .expect("symbol resolution");
    let mut layout = LayoutEngine::new();
    layout
        .layout_and_relocate(&objects, &resolver, &target, "main", true, true)
        .expect("dynamic PIE layout");

    let slot_va = layout.elf_got_slots["target_fn"];
    let got = layout
        .merged_sections
        .iter()
        .find(|section| section.name == ".got")
        .expect("GOT section");
    let slot_off = (slot_va - got.virtual_address) as usize;
    let slot_value = u64::from_le_bytes(got.data[slot_off..slot_off + 8].try_into().unwrap());
    let target_va = layout
        .resolved_symbols
        .iter()
        .find(|symbol| symbol.name == "target_fn")
        .expect("resolved target symbol")
        .value;
    assert_eq!(slot_value, target_va);

    let text = layout
        .merged_sections
        .iter()
        .find(|section| section.name == ".text")
        .expect("text section");
    let displacement = i32::from_le_bytes(text.data[2..6].try_into().unwrap()) as i64;
    assert_eq!(
        text.virtual_address as i64 + 6 + displacement,
        slot_va as i64,
        "GOTPCREL displacement must address the GOT slot, not the function"
    );
    assert!(
        layout.elf_dynamic_relocs.iter().any(|reloc| {
            reloc.offset == slot_va
                && reloc.kind == adesh_linker::elf::dynamic::ElfDynamicRelocKind::Relative
                && reloc.addend == target_va as i64
        }),
        "PIE local GOT slot must be rebased by the dynamic loader"
    );
}

#[test]
fn test_link_elf_x86_64_executable() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("x86_64-linux").unwrap();

    // 1. Create main.o
    let mut main_obj = ObjectFile::new(dir.path().join("main.o"), target.clone(), 0);
    let mut main_sec = Section::new_code(
        ".text",
        vec![0x48, 0xC7, 0xC0, 0x3C, 0x00, 0x00, 0x00, 0x0F, 0x05],
        16,
    ); // mov rax, 60; syscall
    main_sec.relocations.push(Relocation::new(
        0,
        "helper_func",
        RelocationKind::PcRelative32,
        0,
    ));
    main_obj.add_section(main_sec);
    main_obj.add_symbol(Symbol::new_defined(
        "_start",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        9,
        0,
    ));
    main_obj.add_symbol(Symbol::new_undefined("helper_func", 0));
    let main_path = dir.path().join("main.o");
    ObjectWriter::write_to_file(&main_obj, &main_path).unwrap();

    // 2. Create helper.o
    let mut helper_obj = ObjectFile::new(dir.path().join("helper.o"), target.clone(), 1);
    let helper_sec = Section::new_code(".text", vec![0xC3], 16); // ret
    helper_obj.add_section(helper_sec);
    helper_obj.add_symbol(Symbol::new_defined(
        "helper_func",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        1,
        1,
    ));
    let helper_path = dir.path().join("helper.o");
    ObjectWriter::write_to_file(&helper_obj, &helper_path).unwrap();

    // 3. Link executable
    let out_path = dir.path().join("app");
    let mut config = LinkConfig::new(out_path.clone(), target);
    config.entry_point = Some("_start".to_string());
    config.report = true;

    let res = Linker::link(&[main_path, helper_path], config);
    assert!(res.is_ok(), "ELF linking failed: {:?}", res.err());
    assert!(out_path.exists());

    // Verify ELF binary magic
    let bytes = std::fs::read(&out_path).unwrap();
    assert_eq!(&bytes[0..4], b"\x7fELF");
}

#[test]
fn test_link_pe_windows_executable() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("x86_64-windows").unwrap();

    let mut obj = ObjectFile::new(dir.path().join("main.obj"), target.clone(), 0);
    let sec = Section::new_code(".text", vec![0x48, 0x31, 0xC0, 0xC3], 16); // xor rax, rax; ret
    obj.add_section(sec);
    obj.add_symbol(Symbol::new_defined(
        "mainCRTStartup",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        4,
        0,
    ));
    let obj_path = dir.path().join("main.obj");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();

    let out_path = dir.path().join("app.exe");
    let config = LinkConfig::new(out_path.clone(), target);
    let res = Linker::link(&[obj_path], config);
    assert!(res.is_ok(), "PE linking failed: {:?}", res.err());
    assert!(out_path.exists());

    let bytes = std::fs::read(&out_path).unwrap();
    assert_eq!(&bytes[0..2], b"MZ");
}

#[test]
fn test_link_macho_darwin_executable() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("aarch64-macos").unwrap();

    let mut obj = ObjectFile::new(dir.path().join("main.o"), target.clone(), 0);
    let sec = Section::new_code("__text", vec![0xC0, 0x03, 0x5F, 0xD6], 16); // ret
    obj.add_section(sec);
    obj.add_symbol(Symbol::new_defined(
        "_main",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        4,
        0,
    ));
    let obj_path = dir.path().join("main.o");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();

    let out_path = dir.path().join("app.dylib");
    let config = LinkConfig::new(out_path.clone(), target);
    let res = Linker::link(&[obj_path], config);
    assert!(res.is_ok(), "Mach-O linking failed: {:?}", res.err());
    assert!(out_path.exists());

    let bytes = std::fs::read(&out_path).unwrap();
    assert_eq!(
        u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        0xFEEDFACF
    );
}

#[test]
fn test_link_wasm_module_is_not_implemented() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("wasm32-wasi").unwrap();

    let mut obj = ObjectFile::new(dir.path().join("main.o"), target.clone(), 0);
    let sec = Section::new_code(".text", vec![0x0B], 1); // end
    obj.add_section(sec);
    obj.add_symbol(Symbol::new_defined(
        "_start",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        1,
        0,
    ));
    let obj_path = dir.path().join("main.o");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();

    let out_path = dir.path().join("app.wasm");
    let config = LinkConfig::new(out_path.clone(), target);
    let err = Linker::link(&[obj_path], config)
        .expect_err("the wasm writer is a stub: linking must fail rather than emit bytes");
    assert_eq!(err.code, adesh_linker::error::ErrorCode::UnsupportedFormat);
    assert!(
        !out_path.exists(),
        "the stub writer previously produced a `\0asm` module that nothing ever ran"
    );
}

#[test]
fn test_link_gpu_fatbin_and_quantum_qir() {
    let dir = tempdir().unwrap();

    // GPU Target
    let gpu_target = Target::from_triple("nvptx64-cuda").unwrap();
    let mut gpu_obj = ObjectFile::new(dir.path().join("kernel.o"), gpu_target.clone(), 0);
    gpu_obj.add_section(Section::new_code(".nv.text", vec![0x90, 0x90], 8));
    gpu_obj.add_symbol(Symbol::new_defined(
        "__adesh_gpu_kernel_entry",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        2,
        0,
    ));
    let gpu_obj_path = dir.path().join("kernel.o");
    ObjectWriter::write_to_file(&gpu_obj, &gpu_obj_path).unwrap();

    let gpu_out = dir.path().join("kernel.fatbin");
    let gpu_cfg = LinkConfig::new(gpu_out.clone(), gpu_target);
    assert!(Linker::link(&[gpu_obj_path], gpu_cfg).is_ok());
    assert!(gpu_out.exists());

    // Quantum Target
    let q_target = Target::from_triple("qpu-quantum").unwrap();
    let mut q_obj = ObjectFile::new(dir.path().join("circuit.o"), q_target.clone(), 0);
    q_obj.add_section(Section::new_code(
        ".qir",
        b"; ModuleID = 'circuit.ll'\n".to_vec(),
        4,
    ));
    q_obj.add_symbol(Symbol::new_defined(
        "__adesh_quantum_main",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        10,
        0,
    ));
    let q_obj_path = dir.path().join("circuit.o");
    ObjectWriter::write_to_file(&q_obj, &q_obj_path).unwrap();

    let q_out = dir.path().join("circuit.qir");
    let q_cfg = LinkConfig::new(q_out.clone(), q_target);
    assert!(Linker::link(&[q_obj_path], q_cfg).is_ok());
    assert!(q_out.exists());
}

#[test]
fn test_link_elf_shared_library_full() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("x86_64-linux").unwrap();

    let mut obj = ObjectFile::new(dir.path().join("libfunc.o"), target.clone(), 0);
    let sec = Section::new_code(".text", vec![0x48, 0x31, 0xC0, 0xC3], 16);
    obj.add_section(sec);
    obj.add_symbol(Symbol::new_defined(
        "exported_api_func",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        4,
        0,
    ));
    let obj_path = dir.path().join("libfunc.o");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();

    let out_path = dir.path().join("libmyapi.so");
    let mut config = LinkConfig::new(out_path.clone(), target);
    config.shared = true;
    config.libraries.push("m".to_string()); // DT_NEEDED: libm.so

    let res = Linker::link(&[obj_path], config);
    assert!(
        res.is_ok(),
        "ELF shared library linking failed: {:?}",
        res.err()
    );
    assert!(out_path.exists());

    let bytes = std::fs::read(&out_path).unwrap();
    assert_eq!(&bytes[0..4], b"\x7fELF");
    // Verify e_type == ET_DYN (3)
    let e_type = u16::from_le_bytes(bytes[16..18].try_into().unwrap());
    assert_eq!(e_type, 3, "Expected ET_DYN (3) for shared library");

    // Verify ElfReader reads the produced shared library successfully
    let read_obj = ElfReader::read(&bytes, &out_path, 0);
    assert!(
        read_obj.is_ok(),
        "ElfReader failed to parse emitted shared library: {:?}",
        read_obj.err()
    );
    let parsed = read_obj.unwrap();
    assert!(parsed.symbols.iter().any(|s| s.name == "exported_api_func"));
}

#[test]
fn test_link_elf_dynamic_executable_with_interp() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("x86_64-linux").unwrap();

    let mut obj = ObjectFile::new(dir.path().join("main.o"), target.clone(), 0);
    let sec = Section::new_code(".text", vec![0x48, 0x31, 0xC0, 0xC3], 16);
    obj.add_section(sec);
    obj.add_symbol(Symbol::new_defined(
        "_start",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        4,
        0,
    ));
    let obj_path = dir.path().join("main.o");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();

    let out_path = dir.path().join("dynamic_app");
    let mut config = LinkConfig::new(out_path.clone(), target);
    config.libraries.push("c".to_string());

    let res = Linker::link(&[obj_path], config);
    assert!(
        res.is_ok(),
        "ELF dynamic executable link failed: {:?}",
        res.err()
    );
    assert!(out_path.exists());

    let bytes = std::fs::read(&out_path).unwrap();
    assert_eq!(&bytes[0..4], b"\x7fELF");

    // Verify ElfReader roundtrips
    let read_obj = ElfReader::read(&bytes, &out_path, 0);
    assert!(read_obj.is_ok());
}

#[test]
fn executable_drops_only_unreachable_import_thunks() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("x86_64-unknown-linux-gnu").unwrap();
    let path = dir.path().join("imports.o");
    let mut obj = ObjectFile::new(path.clone(), target.clone(), 0);
    for (function, import) in [("_start", "puts"), ("unused", "getenv")] {
        let mut text = Section::new_code(
            format!(".text.{function}"),
            vec![0xe8, 0, 0, 0, 0, 0xc3],
            16,
        );
        text.relocations
            .push(Relocation::new(1, import, RelocationKind::PcRelative32, -4));
        let index = obj.add_section(text);
        obj.add_symbol(Symbol::new_defined(
            function,
            if function == "_start" {
                SymbolBinding::Global
            } else {
                SymbolBinding::Local
            },
            SymbolType::Function,
            index,
            0,
            6,
            0,
        ));
        obj.add_symbol(Symbol::new_undefined(import, 0));
    }
    ObjectWriter::write_to_file(&obj, &path).unwrap();
    let output = dir.path().join("program");
    let mut config = LinkConfig::new(output.clone(), target);
    config.dynamic = true;
    config.static_link = false;
    config.gc_sections = true;
    // The debug symbol table may still name discarded input symbols.
    config.strip = true;
    Linker::link(&[path], config).unwrap();
    let bytes = std::fs::read(output).unwrap();
    assert!(bytes.windows(5).any(|w| w == b"puts\0"));
    assert!(!bytes.windows(8).any(|w| w == b".symtab\0"));
    assert!(!bytes.windows(7).any(|w| w == b"getenv\0"));
}

#[test]
fn test_elf_gnu_math_import_adds_libm_needed() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("x86_64-unknown-linux-gnu").unwrap();
    let mut obj = ObjectFile::new(dir.path().join("math.o"), target.clone(), 0);
    let mut text = Section::new_code(".text", vec![0xe8, 0, 0, 0, 0, 0xc3], 16);
    text.relocations
        .push(Relocation::new(1, "sin", RelocationKind::PcRelative32, -4));
    obj.add_section(text);
    obj.add_symbol(Symbol::new_defined(
        "call_sin",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        6,
        0,
    ));
    obj.add_symbol(Symbol::new_undefined("sin", 0));

    let obj_path = dir.path().join("math.o");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();
    let out_path = dir.path().join("libmath_import.so");
    let mut config = LinkConfig::new(out_path.clone(), target);
    config.shared = true;

    Linker::link(&[obj_path], config).expect("link shared object with sin import");
    let bytes = std::fs::read(out_path).unwrap();
    assert!(
        bytes.windows(b"libm.so.6".len()).any(|w| w == b"libm.so.6"),
        "GNU ELF math imports must add libm.so.6 to DT_NEEDED"
    );
}

#[test]
fn test_macho_archive_indexes_logical_runtime_names() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("aarch64-apple-darwin").unwrap();
    let mut obj = ObjectFile::new(dir.path().join("runtime.o"), target.clone(), 0);
    obj.add_section(Section::new_code(
        "__text",
        vec![0xc0, 0x03, 0x5f, 0xd6],
        16,
    ));
    obj.add_symbol(Symbol::new_defined(
        "_aot_runtime_probe",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        4,
        0,
    ));
    let obj_path = dir.path().join("runtime.o");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();
    let dylib_path = dir.path().join("libruntime.dylib");
    let mut config = LinkConfig::new(dylib_path.clone(), target.clone());
    config.shared = true;
    Linker::link(&[obj_path], config).expect("emit Mach-O archive member probe");

    let mut archive = Archive::new();
    archive.add_file("runtime.o", std::fs::read(dylib_path).unwrap());
    let bytes = archive.encode_gnu_with_target(&target);
    let parsed = Archive::parse_with_target(&bytes, &dir.path().join("runtime.a"), &target)
        .expect("parse Mach-O member archive");
    assert!(
        parsed.symbol_index.contains_key("aot_runtime_probe"),
        "Mach-O ABI underscore must be normalized for archive lookup"
    );
}

#[test]
fn test_link_macho_dylib_full() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("aarch64-macos").unwrap();

    let mut obj = ObjectFile::new(dir.path().join("lib.o"), target.clone(), 0);
    let sec = Section::new_code("__text", vec![0xC0, 0x03, 0x5F, 0xD6], 16); // ret
    obj.add_section(sec);
    obj.add_symbol(Symbol::new_defined(
        "_my_dylib_symbol",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        4,
        0,
    ));
    let obj_path = dir.path().join("lib.o");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();

    let out_path = dir.path().join("libmytest.dylib");
    let mut config = LinkConfig::new(out_path.clone(), target);
    config.shared = true;

    let res = Linker::link(&[obj_path], config);
    assert!(res.is_ok(), "Mach-O dylib linking failed: {:?}", res.err());
    assert!(out_path.exists());

    let bytes = std::fs::read(&out_path).unwrap();
    assert_eq!(
        u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        0xFEEDFACF
    );

    // Verify filetype == MH_DYLIB (6)
    let filetype = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    assert_eq!(filetype, 6, "Expected MH_DYLIB (6) for shared dylib");

    // Verify MachOReader reads the produced dylib successfully
    let read_obj = MachOReader::read(&bytes, &out_path, 0);
    assert!(
        read_obj.is_ok(),
        "MachOReader failed to parse emitted dylib: {:?}",
        read_obj.err()
    );
    let parsed = read_obj.unwrap();
    assert!(parsed.symbols.iter().any(|s| s.name == "my_dylib_symbol"));
}

#[test]
fn test_link_macho_executable_full_headers() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("x86_64-macos").unwrap();

    let mut obj = ObjectFile::new(dir.path().join("main.o"), target.clone(), 0);
    let sec = Section::new_code("__text", vec![0x48, 0x31, 0xC0, 0xC3], 16);
    obj.add_section(sec);
    obj.add_symbol(Symbol::new_defined(
        "_main",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        4,
        0,
    ));
    let obj_path = dir.path().join("main.o");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();

    let out_path = dir.path().join("mac_app");
    let config = LinkConfig::new(out_path.clone(), target);

    let res = Linker::link(&[obj_path], config);
    assert!(
        res.is_ok(),
        "Mach-O executable linking failed: {:?}",
        res.err()
    );
    assert!(out_path.exists());

    let bytes = std::fs::read(&out_path).unwrap();
    assert_eq!(
        u32::from_le_bytes(bytes[0..4].try_into().unwrap()),
        0xFEEDFACF
    );
    let filetype = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    assert_eq!(filetype, 2, "Expected MH_EXECUTE (2) for executable");

    // Verify MachOReader roundtrip
    let read_obj = MachOReader::read(&bytes, &out_path, 0);
    assert!(read_obj.is_ok());
    let parsed = read_obj.unwrap();
    assert!(parsed.symbols.iter().any(|s| s.name == "main"));
}

#[test]
fn test_link_pe_shared_library_dll_full() {
    use adesh_linker::pe::PeReader;

    let dir = tempdir().unwrap();
    let target = Target::from_triple("x86_64-pc-windows-msvc").unwrap();

    let mut obj = ObjectFile::new(dir.path().join("lib.o"), target.clone(), 0);
    // Function returning 42: mov eax, 42; ret
    let sec = Section::new_code(".text", vec![0xB8, 0x2A, 0x00, 0x00, 0x00, 0xC3], 16);
    obj.add_section(sec);
    let mut exp_sym = Symbol::new_defined(
        "compute_answer",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        6,
        0,
    );
    exp_sym.is_exported = true;
    obj.add_symbol(exp_sym);
    let obj_path = dir.path().join("lib.o");
    ObjectWriter::write_to_file(&obj, &obj_path).unwrap();

    let out_path = dir.path().join("mylib.dll");
    let mut config = LinkConfig::new(out_path.clone(), target);
    config.shared = true;

    let res = Linker::link(&[obj_path], config);
    assert!(res.is_ok(), "PE DLL linking failed: {:?}", res.err());
    assert!(out_path.exists());

    // Check .lib import library exists
    let lib_path = out_path.with_extension("lib");
    assert!(
        lib_path.exists(),
        "Expected import library mylib.lib to be generated"
    );

    let bytes = std::fs::read(&out_path).unwrap();
    assert_eq!(&bytes[0..2], b"MZ", "Missing DOS magic");

    let lfanew = u32::from_le_bytes(bytes[0x3C..0x40].try_into().unwrap()) as usize;
    assert_eq!(&bytes[lfanew..lfanew + 4], b"PE\0\0");

    let characteristics = u16::from_le_bytes(bytes[lfanew + 22..lfanew + 24].try_into().unwrap());
    assert_ne!(
        characteristics & 0x2000,
        0,
        "Expected IMAGE_FILE_DLL (0x2000) characteristic"
    );

    // Verify PeReader reads the produced DLL and finds exported symbol
    let read_obj = PeReader::read(&bytes, &out_path, 0);
    assert!(
        read_obj.is_ok(),
        "PeReader failed to parse emitted DLL: {:?}",
        read_obj.err()
    );
    let parsed = read_obj.unwrap();
    assert!(
        parsed.symbols.iter().any(|s| s.name == "compute_answer"),
        "Exported symbol compute_answer not found in emitted DLL"
    );
}

#[test]
fn test_link_macho_cross_section_diff_and_tls_bss_padding() {
    let dir = tempdir().unwrap();
    let target = Target::from_triple("x86_64-macos").unwrap();

    // Object A contributes extra __text padding so Object B's __const <-> __text distance changes
    let mut obj_a = ObjectFile::new(dir.path().join("a.o"), target.clone(), 0);
    let sec_a_text = Section::new_code("__text", vec![0x90u8; 32], 16);
    obj_a.add_section(sec_a_text);
    obj_a.add_symbol(Symbol::new_defined(
        "helper_pad",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        32,
        0,
    ));
    let mut tdata = Section::new_data("__thread_data", vec![0x11, 0x22, 0x33, 0x44], true, 4);
    tdata.kind = SectionKind::TData;
    tdata.flags |= section_flags::TLS;
    obj_a.add_section(tdata);
    obj_a.add_symbol(Symbol::new_defined(
        "tls_init",
        SymbolBinding::Global,
        SymbolType::Tls,
        1,
        0,
        4,
        0,
    ));

    // Object B defines `main` in `__text`, a `DiffSet32`/`DiffSub32` entry in `__const`,
    // and an 8-byte-aligned `TBss` section (creating a 4-byte gap after `tdata`).
    let mut obj_b = ObjectFile::new(dir.path().join("b.o"), target.clone(), 1);
    let mut sec_b_text = Section::new_code(
        "__text",
        vec![0x48, 0x8D, 0x05, 0x00, 0x00, 0x00, 0x00, 0xC3],
        16,
    );
    sec_b_text.relocations.push(Relocation::new(
        3,
        "helper_pad",
        RelocationKind::PcRelative32,
        -4,
    ));
    obj_b.add_section(sec_b_text);

    let mut sec_b_const = Section::new_data("__const", vec![0u8; 4], false, 4);
    sec_b_const
        .relocations
        .push(Relocation::new(0, "main", RelocationKind::DiffSet32, 2));
    sec_b_const.relocations.push(Relocation::new(
        0,
        "helper_pad",
        RelocationKind::DiffSub32,
        0,
    ));
    obj_b.add_section(sec_b_const);

    let mut tbss = Section::new_bss("__thread_bss", 8, 8);
    tbss.kind = SectionKind::TBss;
    tbss.flags |= section_flags::TLS;
    obj_b.add_section(tbss);

    obj_b.add_symbol(Symbol::new_defined(
        "main",
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        8,
        0,
    ));
    obj_b.add_symbol(Symbol::new_defined(
        "const_diff",
        SymbolBinding::Global,
        SymbolType::Object,
        1,
        0,
        4,
        0,
    ));
    obj_b.add_symbol(Symbol::new_defined(
        "tls_zero",
        SymbolBinding::Global,
        SymbolType::Tls,
        2,
        0,
        8,
        0,
    ));

    let out_path = dir.path().join("mac_diff_app");
    let mut objects = vec![obj_a, obj_b];
    let mut resolver = SymbolResolver::new();
    resolver
        .resolve_with_target(&mut objects, &[], &target)
        .expect("symbol resolution must succeed");
    let mut layout = LayoutEngine::new();
    layout
        .layout_and_relocate(&objects, &resolver, &target, "main", false, false)
        .expect("Mach-O cross-section diff + TLS BSS padding layout must succeed");

    // Verify `tls_merged` zero-padded the 4-byte `__thread_data` up to the 8-byte `TBss` alignment.
    let tls_sec = layout
        .merged_sections
        .iter()
        .find(|s| s.kind == SectionKind::TData)
        .expect("merged TData section");
    assert_eq!(tls_sec.data.len(), 8);
    assert_eq!(tls_sec.size, 16);

    adesh_linker::macho::MachOWriter::write_macho_with_options(
        &out_path,
        &target,
        layout.entry_va,
        &layout.merged_sections,
        &layout.resolved_symbols,
        &adesh_linker::macho::writer::MachoEmitOptions {
            is_shared: false,
            libraries: &[],
            install_name: None,
            dynamic: None,
            identifier: "",
            rpaths: &[],
        },
    )
    .expect("MachOWriter must emit executable");

    let bytes = std::fs::read(&out_path).unwrap();
    let parsed = MachOReader::read(&bytes, &out_path, 0).expect("output Mach-O must parse");
    let sym_va = |name: &str| -> u64 {
        let sym = parsed
            .symbols
            .iter()
            .find(|s| s.name == name)
            .unwrap_or_else(|| panic!("missing symbol {name}"));
        let sec = &parsed.sections[sym.section_index.unwrap()];
        sec.virtual_address + sym.value
    };
    let main_va = sym_va("main");
    let helper_va = sym_va("helper_pad");
    let tls_zero_va = sym_va("tls_zero");
    let diff_sym = parsed
        .symbols
        .iter()
        .find(|s| s.name == "const_diff")
        .expect("const_diff symbol");

    // Verify `const_diff` was patched to `(main + 2) - helper_pad`.
    let const_sec = &parsed.sections[diff_sym.section_index.unwrap()];
    let diff_off = diff_sym.value as usize;
    let patched_diff =
        i32::from_le_bytes(const_sec.data[diff_off..diff_off + 4].try_into().unwrap());
    let expected_diff = (main_va as i64 + 2 - helper_va as i64) as i32;
    assert_eq!(patched_diff, expected_diff);

    // Verify `tls_zero` is 8-byte aligned.
    assert_eq!(tls_zero_va % 8, 0);
}

/// Tables for the dynamic loader follow `.bss`. Its zeros must not be in the
/// file, and the program must still find its variables and its tables.
#[test]
fn a_large_bss_section_takes_no_space_in_the_file() {
    const SIZE: u64 = 20_000_000;
    let target = Target::from_triple("x86_64-unknown-linux-gnu").unwrap();
    // mov dword ptr [rip + last], 42; mov eax, [rip + last]; ret
    let code = vec![
        0xC7, 0x05, 0, 0, 0, 0, 42, 0, 0, 0, 0x8B, 0x05, 0, 0, 0, 0, 0xC3,
    ];
    let mut text = Section::new_code(".text", code, 16);
    for (at, addend) in [(2, -8), (12, -4)] {
        let kind = RelocationKind::PcRelative32;
        let last = Relocation::new(at, "last", kind, addend);
        text.relocations.push(last);
    }
    let mut obj = ObjectFile::new("bss.o".into(), target.clone(), 0);
    obj.add_section(text);
    obj.add_section(Section::new_data(".data", vec![1; 8], true, 8));
    obj.add_section(Section::new_bss(".bss", SIZE, 16));
    let symbol = |name, kind, section, value, size| {
        Symbol::new_defined(name, SymbolBinding::Global, kind, section, value, size, 0)
    };
    obj.add_symbol(symbol("main", SymbolType::Function, 0, 0, 17));
    obj.add_symbol(symbol("last", SymbolType::Object, 2, SIZE - 4, 4));

    let dir = tempdir().unwrap();
    let input = dir.path().join("bss.o");
    ObjectWriter::write_to_file(&obj, &input).unwrap();
    for (shared, pie) in [(true, false), (false, true), (false, false)] {
        let output = dir.path().join(format!("bss_{shared}_{pie}"));
        let mut config = LinkConfig::new(output.clone(), target.clone());
        (config.shared, config.pie, config.dynamic) = (shared, pie, !shared);
        Linker::link(std::slice::from_ref(&input), config).unwrap();
        let size = std::fs::metadata(&output).unwrap().len();
        assert!(size < 100_000, "{size} bytes, shared {shared}, pie {pie}");
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        if !shared {
            let status = std::process::Command::new(&output).status().unwrap();
            assert_eq!(status.code(), Some(42), "pie {pie}");
        }
    }
}

#[test]
fn stripped_static_elf_omits_only_the_ordinary_symbol_tables() {
    for triple in [
        "i686-unknown-linux-gnu",
        "x86_64-unknown-linux-gnu",
        "aarch64-unknown-linux-gnu",
        "riscv64-unknown-linux-gnu",
    ] {
        let dir = tempdir().unwrap();
        let target = Target::from_triple(triple).unwrap();
        let input = dir.path().join("start.o");
        let mut obj = ObjectFile::new(input.clone(), target.clone(), 0);
        let section = obj.add_section(Section::new_code(".text", vec![1, 2, 3, 4], 16));
        obj.add_symbol(Symbol::new_defined(
            "_start",
            SymbolBinding::Global,
            SymbolType::Function,
            section,
            0,
            4,
            0,
        ));
        ObjectWriter::write_to_file(&obj, &input).unwrap();
        let output = dir.path().join("program");
        let mut config = LinkConfig::new(output.clone(), target);
        let link = |config| {
            Linker::link(std::slice::from_ref(&input), config).unwrap();
            std::fs::read(&output).unwrap()
        };
        let full = link(config.clone());
        config.strip = true;
        let compact = link(config);
        assert!(compact.len() < full.len(), "{triple}");
        for name in [b".symtab\0", b".strtab\0"] {
            assert!(full.windows(8).any(|w| w == name), "{triple}");
            assert!(!compact.windows(8).any(|w| w == name), "{triple}");
        }
        let end = if full[4] == 1 { 28 } else { 32 };
        assert_eq!(&full[24..end], &compact[24..end], "{triple} entry");
        let parsed = ElfReader::read(&compact, &output, 0).unwrap();
        assert!(parsed.sections.iter().any(|s| s.data == [1, 2, 3, 4]));
    }
}

#[test]
fn discarded_archive_functions_do_not_become_absolute_symbols() {
    let target = Target::from_triple("x86_64-unknown-linux-gnu").unwrap();
    let mut obj = ObjectFile::new("runtime.o".into(), target.clone(), 0);
    obj.is_archive_member = true;
    for name in ["main", "unused"] {
        let idx = obj.add_section(Section::new_code(format!(".text.{name}"), vec![0xc3], 16));
        obj.add_symbol(Symbol::new_defined(
            name,
            SymbolBinding::Global,
            SymbolType::Function,
            idx,
            0,
            1,
            0,
        ));
    }
    let mut objects = vec![obj];
    let mut resolver = SymbolResolver::new();
    resolver
        .resolve_with_target(&mut objects, &[], &target)
        .unwrap();
    objects[0].sections[1].is_live = false;
    let mut layout = LayoutEngine::new();
    layout
        .layout_and_relocate(&objects, &resolver, &target, "main", false, false)
        .unwrap();
    assert!(layout.resolved_symbols.iter().any(|s| s.name == "main"));
    assert!(!layout.resolved_symbols.iter().any(|s| s.name == "unused"));
}

#[test]
fn stripping_debug_preserves_relocation_and_section_indices() {
    use adesh_linker::debug::DebugProcessor;
    let target = Target::from_triple("x86_64-unknown-linux-gnu").unwrap();
    let mut obj = ObjectFile::new("mixed.o".into(), target, 0);
    obj.add_section(Section::new_debug(".debug_info", vec![1], 1));
    let mut text = Section::new_code(".text", vec![0; 8], 8);
    let mut reloc = Relocation::new(0, "value", RelocationKind::Absolute64, 0);
    reloc.symbol_index = Some(1);
    text.relocations.push(reloc);
    obj.add_section(text);
    obj.add_section(Section::new_data(".data", vec![42], true, 1));
    for (name, section) in [("debug", 0), ("value", 2)] {
        obj.add_symbol(Symbol::new_defined(
            name,
            SymbolBinding::Local,
            SymbolType::Object,
            section,
            0,
            1,
            0,
        ));
    }
    DebugProcessor::strip_debug_sections(std::slice::from_mut(&mut obj), false, true);
    assert_eq!(obj.sections.len(), 2);
    let symbol = &obj.symbols[obj.sections[0].relocations[0].symbol_index.unwrap()];
    assert_eq!(symbol.name, "value");
    assert_eq!(symbol.section_index, Some(1));
    obj.validate().unwrap();
}

#[test]
fn elf64_packs_read_only_data_but_page_aligns_writable_data() {
    for triple in [
        "x86_64-linux",
        "aarch64-unknown-linux-gnu",
        "riscv64-unknown-linux-gnu",
    ] {
        let dir = tempdir().unwrap();
        let target = Target::from_triple(triple).unwrap();
        let input = dir.path().join("input.o");
        let mut obj = ObjectFile::new(input.clone(), target.clone(), 0);
        obj.add_section(Section::new_code(".text", vec![1; 8], 16));
        obj.add_section(Section::new_data(".rodata", vec![2; 8], false, 32));
        obj.add_section(Section::new_data(".data", vec![3; 8], true, 8));
        obj.add_symbol(Symbol::new_defined(
            "_start",
            SymbolBinding::Global,
            SymbolType::Function,
            0,
            0,
            8,
            0,
        ));
        ObjectWriter::write_to_file(&obj, &input).unwrap();
        let output = dir.path().join("program");
        let mut config = LinkConfig::new(output.clone(), target.clone());
        config.gc_sections = false;
        Linker::link(&[input], config).unwrap();
        let parsed = ElfReader::read(&std::fs::read(&output).unwrap(), &output, 0).unwrap();
        let va = |name| parsed.find_section(name).unwrap().virtual_address;
        assert_eq!(va(".rodata"), va(".text") + 32, "{triple}");
        assert_eq!(va(".data") % target.page_size, 0);
        assert!(va(".data") >= va(".rodata") + 8);
    }
}
