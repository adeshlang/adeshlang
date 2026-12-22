//! End-to-end process benchmarks, including startup, compilation and execution.
#[path = "../tests/support/performance_cases.rs"]
mod cases;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

fn binary() -> PathBuf {
    if let Some(path) = std::env::var_os("ADESH_BENCH_BIN") {
        return path.into();
    }
    let exe = std::env::current_exe().expect("benchmark executable path");
    let name = format!("adesh{}", std::env::consts::EXE_SUFFIX);
    exe.ancestors()
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
        .unwrap_or_else(|| panic!("Cannot locate {name}; set ADESH_BENCH_BIN"))
}

fn three_backends(c: &mut Criterion) {
    let bin = binary();
    assert!(
        bin.is_file(),
        "Build adesh first or set ADESH_BENCH_BIN: {}",
        bin.display()
    );
    let mut group = c.benchmark_group("backend_process");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(10));
    for case in cases::CASES {
        for &(engine, flag) in cases::ENGINES {
            let run = || {
                Command::new(&bin)
                    .args(["run", flag, "-e", case.source])
                    .output()
                    .expect("launch adesh")
            };
            let check = run();
            let stdout = String::from_utf8_lossy(&check.stdout);
            assert!(
                check.status.success() && stdout.lines().any(|s| s.trim() == case.expected),
                "{engine}/{} failed: {stdout}\n{}",
                case.name,
                String::from_utf8_lossy(&check.stderr)
            );
            group.bench_function(BenchmarkId::new(engine, case.name), |b| {
                b.iter(|| {
                    let output = run();
                    assert!(output.status.success(), "backend failed");
                    std::hint::black_box(output);
                });
            });
        }
    }
    group.finish();
}

fn adesh_native_kernel(c: &mut Criterion) {
    use adesh_codegen::jit::JitLoader;
    use adesh_object::TargetDescriptor;
    use adeshlang::backends::jit::native::{
        host_target_triple, resolver::StandardHostSymbolResolver,
    };
    use adeshlang::backends::native::lower::lower_hir_module_for_jit;
    use adeshlang::parsing::{hir_lower::ast_to_hir, lexer::Lexer, parser::Parser};
    use std::hint::black_box;

    let source = "fn kernel(n: i64): i64 { let i: i64 = 0; let sum: i64 = 0; while i < n { sum = sum + i; i = i + 1; } return sum; }";
    let tokens = Lexer::new(source).tokenize().expect("lex kernel");
    let ast = Parser::new(tokens, None)
        .parse_program()
        .expect("parse kernel");
    let hir = ast_to_hir(&ast, true).expect("lower kernel HIR");
    let target = TargetDescriptor::from_triple(host_target_triple().expect("supported host"))
        .expect("native target");
    let module = lower_hir_module_for_jit(&hir, &target).expect("lower native kernel");
    let resolver = StandardHostSymbolResolver::new();
    let loaded = JitLoader::new(&target, &resolver)
        .load_module_owned(module)
        .expect("compile kernel");
    // The declared i64 argument and return match the native C ABI. The loaded
    // module remains alive throughout every benchmark invocation.
    let kernel: extern "C" fn(i64) -> i64 =
        unsafe { loaded.get_function("kernel") }.expect("kernel entry");
    assert_eq!(kernel(1000), 499500);
    let mut group = c.benchmark_group("adesh_native_execution");
    for n in [1_i64, 100, 1000] {
        group.bench_with_input(BenchmarkId::from_parameter(n), &n, |b, &n| {
            b.iter(|| black_box(kernel(black_box(n))));
        });
    }
    group.finish();
}

criterion_group!(benches, three_backends, adesh_native_kernel);
criterion_main!(benches);
