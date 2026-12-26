//! Damaged inputs give an error or a usable object, but never a panic.
//!
//! The fixtures are `source.c`, compiled by clang for several targets.

use adesh_linker::archive::Archive;
use adesh_linker::config::LinkConfig;
use adesh_linker::object::{ObjectReader, ObjectWriter};
use adesh_linker::target::Target;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Mutex;

const FIXTURES: [(&str, &[u8]); 8] = [
    ("elf64", include_bytes!("fixtures/damaged/elf64.object")),
    (
        "elf64_arm",
        include_bytes!("fixtures/damaged/elf64_arm.object"),
    ),
    (
        "elf64_big",
        include_bytes!("fixtures/damaged/elf64_big.object"),
    ),
    ("elf32", include_bytes!("fixtures/damaged/elf32.object")),
    ("coff", include_bytes!("fixtures/damaged/coff.object")),
    ("macho", include_bytes!("fixtures/damaged/macho.object")),
    (
        "macho_arm",
        include_bytes!("fixtures/damaged/macho_arm.object"),
    ),
    ("wasm", include_bytes!("fixtures/damaged/wasm.object")),
];

/// The file with every byte, and every group of four and eight bytes, replaced
/// by values that make bad offsets and sizes, and cut off at every length.
fn damaged(bytes: &[u8]) -> impl Iterator<Item = (String, Vec<u8>)> + '_ {
    let bytes_at = (0..bytes.len())
        .flat_map(move |at| [0x00u8, 0x01, 0x7F, 0x80, 0xFF].map(|value| (at, vec![value])));
    let words_at = (0..bytes.len()).flat_map(move |at| {
        [
            vec![0xFF; 4],
            vec![0xFF, 0xFF, 0xFF, 0x7F],
            vec![0xFF; 8],
            vec![0xF0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        ]
        .map(|value| (at, value))
    });
    let replaced = bytes_at.chain(words_at).filter_map(move |(at, value)| {
        let mut copy = bytes.to_vec();
        copy.get_mut(at..at + value.len())?.copy_from_slice(&value);
        Some((format!("{value:02X?} at {at}"), copy))
    });
    let cut = (0..bytes.len()).map(|len| (format!("cut at {len}"), bytes[..len].to_vec()));
    replaced.chain(cut)
}

static MESSAGES: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Run `read` on all damaged versions of `bytes`, and add the panics to
/// `failures`, one for each place in the source.
fn check(name: &str, bytes: &[u8], failures: &mut Vec<(String, String)>, read: impl Fn(&[u8])) {
    for (change, copy) in damaged(bytes) {
        if catch_unwind(AssertUnwindSafe(|| read(&copy))).is_err() {
            let place = MESSAGES.lock().unwrap().pop().unwrap_or_default();
            if failures.iter().all(|(known, _)| *known != place) {
                failures.push((place, format!("{name}, {change}")));
            }
        }
    }
}

fn note_panics() {
    std::panic::set_hook(Box::new(|info| {
        MESSAGES.lock().unwrap().push(info.to_string());
    }));
}

fn target() -> Target {
    Target::x86_64_linux()
}

/// All in one test: they share the panic hook.
#[test]
fn damaged_inputs_do_not_panic() {
    let objects = FIXTURES.map(|(name, bytes)| {
        let object = ObjectReader::read_from_memory(bytes, Path::new("whole.o"), &target(), 0);
        object.unwrap_or_else(|error| panic!("{name}: {error:?}"))
    });
    note_panics();
    let mut failures = Vec::new();
    let read = |bytes: &[u8]| {
        let _ = ObjectReader::read_from_memory(bytes, Path::new("damaged.o"), &target(), 0);
    };
    for (name, bytes) in FIXTURES {
        check(name, bytes, &mut failures, read);
    }
    let native = ObjectWriter::encode(&objects[0]).unwrap();
    check("native", &native, &mut failures, read);

    let mut archive = Archive::new();
    archive.add_file("first.o", FIXTURES[0].1[..200].to_vec());
    archive.add_file("a_name_that_is_longer_than_the_header.o", vec![1, 2, 3]);
    let archive = archive.encode_gnu();
    check("archive", &archive, &mut failures, |bytes| {
        let _ = Archive::parse(bytes, Path::new("damaged.a"));
    });

    // What can still be read must not break the rest of the linker either.
    let dir = tempfile::tempdir().unwrap();
    let (input, output) = (dir.path().join("in.o"), dir.path().join("out"));
    for (name, triple) in [
        ("elf64", "x86_64-unknown-linux-gnu"),
        ("coff", "x86_64-pc-windows-msvc"),
        ("macho", "x86_64-apple-darwin"),
        ("macho_arm", "aarch64-apple-darwin"),
        ("wasm", "wasm32-unknown-unknown"),
    ] {
        let link = |bytes: &[u8]| {
            std::fs::write(&input, bytes).unwrap();
            let target = Target::from_triple(triple).unwrap();
            let mut config = LinkConfig::new(output.clone(), target);
            config.shared = true;
            adesh_linker::link_with_config(std::slice::from_ref(&input), config)
        };
        let (_, whole) = FIXTURES.iter().find(|(known, _)| *known == name).unwrap();
        if let Err(error) = link(whole) {
            failures.push((error.to_string(), format!("{name}, undamaged")));
        }
        if name == "coff" {
            // This section size overflowed the address of the export table.
            let mut large = whole.to_vec();
            large[109..117].copy_from_slice(&[0xF0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
            if !matches!(catch_unwind(AssertUnwindSafe(|| link(&large))), Ok(Err(_))) {
                failures.push(("no error".into(), format!("{name}, large section")));
            }
        }
        let count = std::cell::Cell::new(0);
        check(name, whole, &mut failures, |bytes| {
            count.set(count.get() + 1);
            if count.get() % 29 == 0 {
                let _ = link(bytes);
            }
        });
    }
    let _ = std::panic::take_hook();
    assert!(failures.is_empty(), "{failures:#?}");
}
