//! Phase 20 — End-to-End Native Async Runtime, Coroutine Lowering, NJIT & AOT Tests
//!
//! Verifies real `.adesh` async programs through the full compiler pipeline:
//! Source -> Lexer -> Parser -> HIR -> Phase 20 Async Semantic Analysis ->
//! Coroutine State-Machine Lowering -> MachineIRVerifier ->
//!   1. Native JIT (`execute_hir_with_adesh_native_jit_result`, W^X CPU execution)
//!   2. Standalone AOT (`AdobWriter` + `StdlibAdobBuilder` + `adesh_linker` + OS exec)
//!
//! No silent interpreter fallback and no Tokio dependency in native executables.

use adesh_codegen::opt::MachineIRVerifier;
use adesh_codegen::stdlib_builder::StdlibAdobBuilder;
use adesh_codegen::targets::create_backend;
use adesh_object::TargetDescriptor;
use adesh_object::validator::AdobValidator;
use adesh_object::writer::AdobWriter;
#[cfg(target_arch = "x86_64")]
use adeshlang::backends::jit::native::execute_hir_with_adesh_native_jit_result;
use adeshlang::backends::native::lower::lower_hir_module;
use adeshlang::parsing::hir::HirModule;
use adeshlang::parsing::hir_lower::ast_to_hir;
use adeshlang::parsing::hir_type_verify::verify_hir_module;
use adeshlang::parsing::lexer::Lexer;
use adeshlang::parsing::parser::Parser;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

fn parse_and_verify(src: &str) -> HirModule {
    let tokens = Lexer::new(src).tokenize().expect("tokenize");
    let mut parser = Parser::new(tokens, None);
    let ast = parser.parse_program().expect("parse");
    let hir = ast_to_hir(&ast, true).expect("ast_to_hir");
    verify_hir_module(&hir).expect("HIR + Phase 20 async verification");
    hir
}

#[cfg(target_arch = "x86_64")]
fn run_njit(src: &str) -> i64 {
    let hir = parse_and_verify(src);
    execute_hir_with_adesh_native_jit_result(&hir, None).expect("NJIT execution failed")
}

#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn compile_and_run_aot(src: &str, test_name: &str) -> (String, i32) {
    let hir = parse_and_verify(src);
    let triple_str = if cfg!(target_os = "windows") {
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            "aarch64-apple-darwin"
        } else {
            "x86_64-apple-darwin"
        }
    } else if cfg!(target_arch = "aarch64") {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    };
    let target = TargetDescriptor::from_triple(triple_str).expect("valid host triple");
    let native_mod = lower_hir_module(&hir, &target).expect("native lowering");

    for f in &native_mod.functions {
        MachineIRVerifier::verify(f)
            .unwrap_or_else(|e| panic!("MachineIRVerifier failed on `{}`: {e:?}", f.name));
    }

    let mut backend = create_backend(target.clone()).expect("backend creation");
    let lowered_mod = backend.lower_module(&native_mod).expect("backend lowering");
    let adob = backend.emit_object(&lowered_mod).expect("ADOB emission");
    AdobValidator::validate(&adob).expect("emitted ADOB must validate");

    let dir = std::env::temp_dir().join("adesh_phase20_aot");
    std::fs::create_dir_all(&dir).expect("create temp dir");
    static COUNTER: AtomicUsize = AtomicUsize::new(0);
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let base = format!("{test_name}_{}_{id}", std::process::id());

    let adob_path = dir.join(format!("{base}.adob"));
    std::fs::write(&adob_path, AdobWriter::write(&adob).expect("encode ADOB")).expect("write ADOB");

    let referenced_std: Vec<&str> = adob
        .symbols
        .iter()
        .filter(|s| s.section_index.is_none() && s.name.starts_with("adesh_std_"))
        .map(|s| s.name.as_str())
        .collect();
    let std_adob = StdlibAdobBuilder::new(target.clone())
        .emit_adob_for_imports(&referenced_std)
        .expect("emit stdlib ADOB");
    let std_path = dir.join(format!("{base}_std.adob"));
    std::fs::write(
        &std_path,
        AdobWriter::write(&std_adob).expect("encode stdlib ADOB"),
    )
    .expect("write stdlib ADOB");

    let runtime_filename = if cfg!(target_os = "windows") {
        "adesh_runtime.lib"
    } else {
        "libadesh_runtime.a"
    };
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let runtime_lib = manifest_dir
        .join("target")
        .join("debug")
        .join(runtime_filename);
    assert!(
        runtime_lib.exists(),
        "static runtime archive missing at {} — run `cargo build -p adesh-runtime` first",
        runtime_lib.display()
    );

    let exe_ext = if cfg!(target_os = "windows") {
        ".exe"
    } else {
        ""
    };
    let exe_path = dir.join(format!("{base}{exe_ext}"));
    let mut link_cfg = adesh_linker::config::LinkConfig::new(
        exe_path.clone(),
        adesh_linker::target::Target::from_triple(triple_str).expect("valid linker target"),
    );
    if link_cfg.target.format == adesh_linker::ObjectFormat::Elf
        || link_cfg.target.format == adesh_linker::ObjectFormat::MachO
    {
        link_cfg.dynamic = true;
    }
    adesh_linker::Linker::link(
        &[adob_path.clone(), std_path.clone(), runtime_lib],
        link_cfg,
    )
    .expect("native AOT link");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&exe_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&exe_path, perms).unwrap();
    }

    let out = Command::new(&exe_path)
        .output()
        .expect("execute standalone native async binary");
    let _ = std::fs::remove_file(&adob_path);
    let _ = std::fs::remove_file(&std_path);
    let _ = std::fs::remove_file(&exe_path);

    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success() || code >= 0,
        "AOT binary terminated abnormally (stderr: {})",
        String::from_utf8_lossy(&out.stderr)
    );
    (stdout, code)
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_phase20_njit_basic_and_nested_async() {
    let src = r#"
        async fn leaf(x: int): int {
            return x * 3;
        }
        async fn middle(a: int, b: int): int {
            let x = await leaf(a);
            let y = await leaf(b);
            return x + y + 1;
        }
        async fn main(): int {
            let r = await middle(4, 5);
            return r;
        }
    "#;
    assert_eq!(run_njit(src), 28);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_phase20_njit_anf_nested_await_and_loops() {
    let src = r#"
        async fn inc(n: int): int {
            return n + 1;
        }
        async fn main(): int {
            let combined = (await inc(10)) + (await inc(20));
            let sum = 0;
            let i = 1;
            while i <= 5 {
                let v = await inc(i);
                sum = sum + v;
                i = i + 1;
            }
            return combined + sum;
        }
    "#;
    // combined = 11 + 21 = 32; sum = 2 + 3 + 4 + 5 + 6 = 20; total = 52
    assert_eq!(run_njit(src), 52);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_phase20_njit_spawn_and_await_concurrent_tasks() {
    let src = r#"
        import "std:async" as rt;
        async fn worker(v: int): int {
            await rt.yield_now();
            return v * 10;
        }
        async fn main(): int {
            let t1 = spawn worker(2);
            let t2 = spawn worker(3);
            let a = await t1;
            let b = await t2;
            return a + b;
        }
    "#;
    assert_eq!(run_njit(src), 50);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_phase20_njit_timer_sleep_and_cancellation() {
    let src = r#"
        import "std:async" as rt;
        async fn main(): int {
            await rt.sleep_ms(10);
            let tok = rt.cancel_token_new();
            let before = rt.cancel_token_is_cancelled(tok);
            rt.cancel_token_cancel(tok);
            let after = rt.cancel_token_is_cancelled(tok);
            rt.cancel_token_drop(tok);
            let score = 0;
            if !before { score = score + 10; }
            if after { score = score + 1; }
            return score;
        }
    "#;
    assert_eq!(run_njit(src), 11);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_phase20_njit_channels_bounded_and_oneshot() {
    let src = r#"
        import "std:channel" as ch;
        async fn producer(c: int): int {
            await ch.send(c, 17);
            await ch.send(c, 25);
            return 0;
        }
        async fn main(): int {
            let c = ch.bounded(2);
            let p = spawn producer(c);
            let a = await ch.recv(c);
            let b = await ch.recv(c);
            await p;
            ch.drop(c);

            let o = ch.oneshot();
            ch.oneshot_send(o, 10);
            let ov = await ch.oneshot_recv(o);
            ch.oneshot_drop(o);
            return a + b + ov;
        }
    "#;
    // 17 + 25 + 10 = 52
    assert_eq!(run_njit(src), 52);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_phase20_njit_sync_mutex_semaphore_notify_and_tls() {
    let src = r#"
        import "std:sync" as sync;
        import "std:async" as rt;
        async fn main(): int {
            let m = sync.mutex_new();
            await sync.mutex_lock(m);
            sync.mutex_unlock(m);
            sync.mutex_drop(m);

            let sem = sync.semaphore_new(2);
            await sync.semaphore_acquire(sem);
            sync.semaphore_release(sem);
            sync.semaphore_drop(sem);

            let n = sync.notify_new();
            sync.notify_one(n);
            await sync.notify_wait(n);
            sync.notify_drop(n);

            rt.task_local_set(7, 99);
            let tls_v = rt.task_local_get(7);
            return tls_v;
        }
    "#;
    assert_eq!(run_njit(src), 99);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_phase20_njit_async_tcp_loopback() {
    let src = r#"
        import "std:net" as net;
        async fn server(listener: int): int {
            let conn = await net.tcp_accept(listener);
            let msg = await net.tcp_read(conn, 64);
            let sent = await net.tcp_write(conn, msg);
            net.tcp_close(conn);
            return sent;
        }
        async fn main(): int {
            let listener = net.tcp_listen(0);
            let port = net.tcp_local_port(listener);
            let srv = spawn server(listener);
            let client = await net.tcp_connect(port);
            let n = await net.tcp_write(client, "hello");
            let reply = await net.tcp_read(client, 64);
            net.tcp_close(client);
            let echoed = await srv;
            net.tcp_close(listener);
            return n + echoed;
        }
    "#;
    // "hello" = 5 bytes sent + 5 bytes echoed = 10
    assert_eq!(run_njit(src), 10);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_phase20_njit_async_udp_loopback() {
    let src = r#"
        import "std:net" as net;
        async fn main(): int {
            let s1 = net.udp_bind(0);
            let s2 = net.udp_bind(0);
            let p2 = net.udp_local_port(s2);
            let sent = await net.udp_send(s1, p2, "ping!");
            let recvd = await net.udp_recv_len(s2, 64);
            net.udp_close(s1);
            net.udp_close(s2);
            return sent + recvd;
        }
    "#;
    // 5 + 5 = 10
    assert_eq!(run_njit(src), 10);
}

#[cfg(target_arch = "x86_64")]
#[test]
fn test_phase20_njit_defer_in_async() {
    let src = r#"
        import "std:async" as rt;
        async fn work(): int {
            defer {
                rt.task_local_set(42, 77);
            }
            await rt.yield_now();
            return 10;
        }
        async fn main(): int {
            let a = await work();
            let b = rt.task_local_get(42);
            return a + b;
        }
    "#;
    assert_eq!(run_njit(src), 87);
}

#[test]
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn test_phase20_aot_standalone_async_executable() {
    let src = r#"
        import "std:async" as rt;
        import "std:channel" as ch;
        async fn worker(c: int, v: int): int {
            await rt.sleep_ms(5);
            await ch.send(c, v * 2);
            return v;
        }
        async fn main(): int {
            let c = ch.bounded(4);
            let t1 = spawn worker(c, 10);
            let t2 = spawn worker(c, 11);
            let r1 = await ch.recv(c);
            let r2 = await ch.recv(c);
            let w1 = await t1;
            let w2 = await t2;
            ch.drop(c);
            print(r1 + r2 + w1 + w2);
            return r1 + r2 + w1 + w2;
        }
    "#;
    let (stdout, code) = compile_and_run_aot(src, "phase20_aot_async_full");
    // r1+r2 = 20+22 = 42; w1+w2 = 10+11 = 21; total = 63
    assert_eq!(code, 63, "AOT exit code mismatch, stdout={stdout:?}");
    assert_eq!(stdout.trim(), "63");
}

#[test]
#[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
fn test_phase20_aot_standalone_async_tcp_loopback() {
    let src = r#"
        import "std:net" as net;
        async fn echo_server(l: int): int {
            let c = await net.tcp_accept(l);
            let data = await net.tcp_read(c, 128);
            let n = await net.tcp_write(c, data);
            net.tcp_close(c);
            return n;
        }
        async fn main(): int {
            let l = net.tcp_listen(0);
            let port = net.tcp_local_port(l);
            let srv = spawn echo_server(l);
            let cli = await net.tcp_connect(port);
            let w = await net.tcp_write(cli, "adesh-async-tcp");
            let back = await net.tcp_read(cli, 128);
            net.tcp_close(cli);
            let e = await srv;
            net.tcp_close(l);
            print(back);
            return w + e;
        }
    "#;
    let (stdout, code) = compile_and_run_aot(src, "phase20_aot_async_tcp");
    assert_eq!(code, 30, "15 + 15 bytes echoed, stdout={stdout:?}");
    assert_eq!(stdout.trim(), "adesh-async-tcp");
}

#[test]
fn test_phase20_compile_time_async_diagnostics() {
    // 1. await outside async context
    {
        let src = r#"
            async fn foo(): int { return 1; }
            fn main(): int { return await foo(); }
        "#;
        let tokens = Lexer::new(src).tokenize().unwrap();
        let ast = Parser::new(tokens, None).parse_program().unwrap();
        let hir = ast_to_hir(&ast, true).unwrap();
        let errs = verify_hir_module(&hir).expect_err("must reject sync await");
        assert!(
            errs.iter().any(|e| e.to_string().contains("ASYNC-E001")),
            "{errs:?}"
        );
    }
    // 2. await inside defer (rejected by parser and HIR async verifier)
    {
        let src = r#"
            async fn foo(): int { return 1; }
            async fn main(): int {
                defer { let _ = await foo(); }
                return 0;
            }
        "#;
        let tokens = Lexer::new(src).tokenize().unwrap();
        let parsed = Parser::new(tokens, None).parse_program();
        match parsed {
            Err(e) => assert!(
                e.to_string().contains("defer") && e.to_string().contains("await"),
                "unexpected parse error: {e}"
            ),
            Ok(ast) => {
                let hir = ast_to_hir(&ast, true).unwrap();
                let errs = verify_hir_module(&hir).expect_err("must reject await in defer");
                assert!(
                    errs.iter().any(|e| e.to_string().contains("ASYNC-E002")),
                    "{errs:?}"
                );
            }
        }
    }
    // 3. borrowed ref across await
    {
        let src = r#"
            async fn foo(): int { return 1; }
            async fn bad(): int {
                let v = 10;
                let r = &v;
                let x = await foo();
                let y = r;
                return x;
            }
        "#;
        let tokens = Lexer::new(src).tokenize().unwrap();
        let ast = Parser::new(tokens, None).parse_program().unwrap();
        let hir = ast_to_hir(&ast, true).unwrap();
        let errs = verify_hir_module(&hir).expect_err("must reject borrow across await");
        assert!(
            errs.iter().any(|e| e.to_string().contains("ASYNC-E003")),
            "{errs:?}"
        );
    }
    // 4. non-Send borrow across spawn
    {
        let src = r#"
            async fn worker(r: ptr): int { return 1; }
            async fn main(): int {
                let x = 5;
                let r = &x;
                let h = spawn worker(r);
                return await h;
            }
        "#;
        let tokens = Lexer::new(src).tokenize().unwrap();
        let ast = Parser::new(tokens, None).parse_program().unwrap();
        let hir = ast_to_hir(&ast, true).unwrap();
        let errs = verify_hir_module(&hir).expect_err("must reject non-Send borrow across spawn");
        assert!(
            errs.iter().any(|e| e.to_string().contains("ASYNC-E004")),
            "{errs:?}"
        );
    }
}

#[test]
fn test_phase20_cross_target_aot_adob_emission() {
    let programs = [
        r#"
            import "std:async" as rt;
            import "std:channel" as ch;
            async fn worker(c: int, v: int): int {
                await rt.sleep_ms(5);
                await ch.send(c, v * 2);
                return v;
            }
            async fn main(): int {
                let c = ch.bounded(4);
                let t1 = spawn worker(c, 10);
                let t2 = spawn worker(c, 11);
                let r1 = await ch.recv(c);
                let r2 = await ch.recv(c);
                let w1 = await t1;
                let w2 = await t2;
                ch.drop(c);
                print(r1 + r2 + w1 + w2);
                return r1 + r2 + w1 + w2;
            }
        "#,
        r#"
            import "std:net" as net;
            async fn echo_server(l: int): int {
                let c = await net.tcp_accept(l);
                let data = await net.tcp_read(c, 128);
                let n = await net.tcp_write(c, data);
                net.tcp_close(c);
                return n;
            }
            async fn main(): int {
                let l = net.tcp_listen(0);
                let port = net.tcp_local_port(l);
                let srv = spawn echo_server(l);
                let cli = await net.tcp_connect(port);
                let w = await net.tcp_write(cli, "adesh-async-tcp");
                let back = await net.tcp_read(cli, 128);
                net.tcp_close(cli);
                let e = await srv;
                net.tcp_close(l);
                print(back);
                return w + e;
            }
        "#,
    ];

    let triples = [
        "x86_64-unknown-linux-gnu",
        "x86_64-pc-windows-msvc",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
    ];

    for triple in triples {
        let target = TargetDescriptor::from_triple(triple).expect("valid target triple");
        for (idx, src) in programs.iter().enumerate() {
            let hir = parse_and_verify(src);
            let native_mod = lower_hir_module(&hir, &target)
                .unwrap_or_else(|e| panic!("{triple} program {idx} native lowering failed: {e}"));
            for f in &native_mod.functions {
                MachineIRVerifier::verify(f).unwrap_or_else(|e| {
                    panic!(
                        "{triple} program {idx} MachineIRVerifier failed on `{}`: {e:?}",
                        f.name
                    )
                });
            }
            let mut backend = create_backend(target.clone())
                .unwrap_or_else(|e| panic!("{triple} backend creation failed: {e}"));
            let lowered_mod = backend
                .lower_module(&native_mod)
                .unwrap_or_else(|e| panic!("{triple} program {idx} backend lowering failed: {e}"));
            let adob = backend
                .emit_object(&lowered_mod)
                .unwrap_or_else(|e| panic!("{triple} program {idx} ADOB emission failed: {e}"));
            AdobValidator::validate(&adob)
                .unwrap_or_else(|e| panic!("{triple} program {idx} ADOB validation failed: {e}"));
            let referenced_std: Vec<&str> = adob
                .symbols
                .iter()
                .filter(|s| s.section_index.is_none() && s.name.starts_with("adesh_std_"))
                .map(|s| s.name.as_str())
                .collect();
            let std_adob = StdlibAdobBuilder::new(target.clone())
                .emit_adob_for_imports(&referenced_std)
                .unwrap_or_else(|e| {
                    panic!("{triple} program {idx} stdlib ADOB emission failed: {e}")
                });
            AdobValidator::validate(&std_adob).unwrap_or_else(|e| {
                panic!("{triple} program {idx} stdlib ADOB validation failed: {e}")
            });
            assert!(
                !referenced_std.is_empty(),
                "{triple} program {idx}: emitted ADOB must list its adesh_std_* imports as undefined symbols"
            );
            for name in &referenced_std {
                assert!(
                    std_adob
                        .symbols
                        .iter()
                        .any(|s| s.name == *name && s.section_index.is_some()),
                    "{triple} program {idx}: stdlib ADOB does not define `{name}`"
                );
            }
        }
    }
}

#[test]
fn test_uncaught_throw_in_entry_exits_through_runtime_on_cooperative_targets() {
    use adesh_codegen::machine_ir::{MachineInstruction, MachineOperand};

    let src = r#"
fn boom(): int {
    throw "uncaught_escape";
    return 1;
}
println(boom());
"#;
    let calls_exit_check = |triple: &str| -> bool {
        let target = TargetDescriptor::from_triple(triple).expect("valid target triple");
        let hir = parse_and_verify(src);
        let module = lower_hir_module(&hir, &target).expect("native lowering");
        let main = module
            .functions
            .iter()
            .find(|f| f.name == "main")
            .expect("entry function");
        main.blocks
            .iter()
            .flat_map(|b| b.instructions.iter())
            .any(|i| {
                matches!(i, MachineInstruction::Call { target: MachineOperand::Symbol(sym), .. }
                    if sym == "adesh_rt_exit_if_uncaught")
            })
    };

    for triple in ["aarch64-apple-darwin", "x86_64-apple-darwin"] {
        assert!(
            calls_exit_check(triple),
            "{triple}: entry must fail the process when a cooperative throw is never caught"
        );
    }
    for triple in ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"] {
        assert!(
            !calls_exit_check(triple),
            "{triple}: native unwinding already terminates on an unhandled throw"
        );
    }
}
