use adesh_linker::archive::Archive;
use adesh_linker::config::LinkConfig;
use adesh_linker::incremental::IncrementalState;
use adesh_linker::linker::Linker;
use adesh_linker::object::ObjectFile;
use adesh_linker::object::writer::ObjectWriter;
use adesh_linker::relocation::{Relocation, RelocationKind};
use adesh_linker::section::Section;
use adesh_linker::symbol::{Symbol, SymbolBinding, SymbolType};
use adesh_linker::target::Target;
use std::path::{Path, PathBuf};

/// A function `name` that calls each of `calls`.
fn function(name: &str, calls: &[String], value: u8) -> Vec<u8> {
    let mut obj = ObjectFile::new(PathBuf::from(name), Target::x86_64_linux(), 0);
    let mut code = vec![0xB8, value, 0, 0, 0];
    let mut relocations = Vec::new();
    for callee in calls {
        code.push(0xE8);
        relocations.push(Relocation::new(
            code.len() as u64,
            callee.as_str(),
            RelocationKind::PcRelative32,
            -4,
        ));
        code.extend_from_slice(&[0; 4]);
        obj.add_symbol(Symbol::new_undefined(callee.as_str(), 0));
    }
    code.push(0xC3);
    // Large enough that the linker reads the members in parallel.
    code.resize(code.len() + 4096, 0xCC);
    let size = code.len() as u64;
    let mut sec = Section::new_code(".text", code, 16);
    sec.relocations = relocations;
    obj.add_section(sec);
    // Exercise independent output sections, including padding between inputs.
    obj.add_section(Section::new_data(".data", vec![value; 129], true, 32));
    obj.add_section(Section::new_data(".rodata", vec![value; 63], false, 16));
    obj.add_symbol(Symbol::new_defined(
        name,
        SymbolBinding::Global,
        SymbolType::Function,
        0,
        0,
        size,
        0,
    ));
    ObjectWriter::encode(&obj).unwrap()
}

/// A program that calls many functions of an archive.
fn program(dir: &Path) -> Vec<PathBuf> {
    let names: Vec<String> = (0..24).map(|i| format!("helper_{i}")).collect();
    let mut archive = Archive::new();
    for (i, name) in names.iter().enumerate() {
        let calls = if i % 2 == 0 {
            vec![format!("leaf_{i}")]
        } else {
            Vec::new()
        };
        archive.add_file(format!("{name}.o"), function(name, &calls, (i % 5) as u8));
        for leaf in &calls {
            archive.add_file(format!("{leaf}.o"), function(leaf, &[], (i % 3) as u8));
        }
    }
    let main = dir.join("main.o");
    std::fs::write(&main, function("main", &names, 0)).unwrap();
    let library = dir.join("libadesh_runtime.a");
    std::fs::write(
        &library,
        archive.encode_gnu_with_target(&Target::x86_64_linux()),
    )
    .unwrap();
    vec![main, library]
}

fn config(output: &Path) -> LinkConfig {
    LinkConfig::new(output.to_path_buf(), Target::x86_64_linux())
}

#[test]
fn the_output_is_the_same_for_any_number_of_threads() {
    let dir = tempfile::tempdir().unwrap();
    let inputs = program(dir.path());
    let output = dir.path().join("out");
    let mut outputs = Vec::new();
    for threads in [1, 2, 4, 8] {
        let mut config = config(&output);
        config.threads = Some(threads);
        Linker::link(&inputs, config).unwrap();
        outputs.push(std::fs::read(&output).unwrap());
    }
    assert!(outputs.windows(2).all(|pair| pair[0] == pair[1]));
}

#[test]
fn incremental_links_reuse_the_output_of_the_same_inputs() {
    let dir = tempfile::tempdir().unwrap();
    let inputs = program(dir.path());
    let output = dir.path().join("out");
    let cache = dir.path().join("cache");
    let mut config = config(&output);
    config.incremental = true;
    config.cache_dir = Some(cache.clone());

    Linker::link(&inputs, config.clone()).unwrap();
    let first = std::fs::read(&output).unwrap();
    let entries: Vec<_> = std::fs::read_dir(&cache).unwrap().collect();
    assert_eq!(entries.len(), 1);
    let entry = entries[0].as_ref().unwrap().path();

    std::fs::remove_file(&output).unwrap();
    Linker::link(&inputs, config.clone()).unwrap();
    assert_eq!(std::fs::read(&output).unwrap(), first);

    // The second link takes the kept output.
    let kept = std::fs::read(&entry).unwrap();
    let mut marked = kept[..kept.len() - 32].to_vec();
    marked.push(0x5A);
    let digest = adesh_linker::hash::sha256(&marked);
    marked.extend_from_slice(&digest);
    std::fs::write(&entry, marked).unwrap();
    Linker::link(&inputs, config.clone()).unwrap();
    assert_eq!(std::fs::read(&output).unwrap().last(), Some(&0x5A));
    std::fs::write(&entry, kept).unwrap();

    // A damaged entry is replaced.
    let mut damaged = std::fs::read(&entry).unwrap();
    let middle = damaged.len() / 2;
    damaged[middle] ^= 0xFF;
    std::fs::write(&entry, damaged).unwrap();
    Linker::link(&inputs, config.clone()).unwrap();
    assert_eq!(std::fs::read(&output).unwrap(), first);

    // Other options give another entry.
    config.strip = true;
    Linker::link(&inputs, config).unwrap();
    assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 2);
}

#[test]
fn every_option_changes_the_incremental_key() {
    let base = config(Path::new("out"));
    let key = IncrementalState::build(&base, &[]).key();
    let mut changed = base.clone();
    changed.dynamic = true;
    assert_ne!(IncrementalState::build(&changed, &[]).key(), key);
    let mut changed = base.clone();
    changed.exports.push("main".into());
    assert_ne!(IncrementalState::build(&changed, &[]).key(), key);
    let mut changed = base;
    changed.threads = Some(2);
    assert_eq!(IncrementalState::build(&changed, &[]).key(), key);
}

#[test]
fn preloaded_inputs_are_not_read_again() {
    let dir = tempfile::tempdir().unwrap();
    let inputs = program(dir.path());
    let output = dir.path().join("out");
    Linker::link(&inputs, config(&output)).unwrap();
    let expected = std::fs::read(&output).unwrap();

    let bytes = std::fs::read(&inputs[0]).unwrap();
    std::fs::remove_file(&inputs[0]).unwrap();
    Linker::link_preloaded(&inputs, vec![(inputs[0].clone(), bytes)], config(&output)).unwrap();
    assert_eq!(std::fs::read(&output).unwrap(), expected);
}

#[cfg(target_os = "linux")]
#[test]
fn a_link_that_needs_the_c_library_reads_its_input_once() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("main.o");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    let bytes = function("main", &["puts".to_string()], 0);
    let path = fifo.clone();
    let writer = std::thread::spawn(move || std::fs::write(path, bytes).unwrap());

    let output = dir.path().join("out");
    let (sender, receiver) = std::sync::mpsc::channel();
    let target = output.clone();
    std::thread::spawn(move || {
        let result = adesh_linker::link(&[fifo], target, Some("x86_64-unknown-linux-gnu"));
        let _ = sender.send(result.map_err(|e| e.to_string()));
    });
    receiver
        .recv_timeout(std::time::Duration::from_secs(60))
        .expect("the link read its input a second time")
        .unwrap();
    writer.join().unwrap();
    let linked = std::fs::read(output).unwrap();
    assert!(linked.windows(4).any(|w| w == b"puts"));
}

#[test]
fn densely_relocated_text_matches_serial_layout() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.o");
    let leaf = dir.path().join("leaf.o");
    let calls = vec!["leaf".to_owned(); 4097];
    std::fs::write(&main, function("main", &calls, 0)).unwrap();
    std::fs::write(&leaf, function("leaf", &[], 42)).unwrap();
    let inputs = [main, leaf];
    let output = dir.path().join("app");
    let link = |threads| {
        let mut cfg = config(&output);
        cfg.threads = Some(threads);
        Linker::link(&inputs, cfg).unwrap();
        std::fs::read(&output).unwrap()
    };
    let reference = link(1);
    assert_eq!(reference, link(2));
    assert_eq!(reference, link(7));
}

#[test]
fn large_archive_skips_unused_payload_and_matches_preloaded_link() {
    let dir = tempfile::tempdir().unwrap();
    let inputs = program(dir.path());
    let output = dir.path().join("out");
    let mut archive = std::fs::read(&inputs[1]).unwrap();
    // Append an unreferenced member without changing existing index offsets.
    let unused = 4 * 1024 * 1024;
    let header = format!(
        "{:<16}{:<12}{:<6}{:<6}{:<8}{:<10}`\n",
        "unused.o/", 0, 0, 0, 100644, unused
    );
    assert_eq!(header.len(), 60);
    archive.extend_from_slice(header.as_bytes());
    archive.resize(archive.len() + unused, 0);
    std::fs::write(&inputs[1], &archive).unwrap();

    let mut settings = config(&output);
    settings.threads = Some(1);
    // Linux exposes bytes read by this thread separately from other tests.
    #[cfg(target_os = "linux")]
    fn bytes_read() -> Option<u64> {
        std::fs::read_to_string("/proc/thread-self/io")
            .ok()?
            .lines()
            .find_map(|line| line.strip_prefix("rchar: ")?.parse().ok())
    }
    #[cfg(target_os = "linux")]
    let before = bytes_read();
    Linker::link(&inputs, settings.clone()).unwrap();
    #[cfg(target_os = "linux")]
    if let (Some(start), Some(end)) = (before, bytes_read()) {
        assert!(end - start < unused as u64, "read {} bytes", end - start);
    }
    let expected = std::fs::read(&output).unwrap();
    for threads in [2, 8] {
        settings.threads = Some(threads);
        Linker::link(&inputs, settings.clone()).unwrap();
        assert_eq!(std::fs::read(&output).unwrap(), expected);
    }
    Linker::link_preloaded(&inputs, vec![(inputs[1].clone(), archive)], settings).unwrap();
    assert_eq!(std::fs::read(&output).unwrap(), expected);
}
