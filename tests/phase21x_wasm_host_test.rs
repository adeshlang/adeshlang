//! Phase 21.x — execute the Browser WASM host bridge self-tests.
//!
//! Requires Node.js. Playwright browser test is optional when chromium is installed.

use std::path::PathBuf;
use std::process::Command;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn host_bridge_selftest_passes() {
    let wasm_dir = repo_root().join("examples/phase-21x-wasm");
    let host_dir = wasm_dir.join("host");
    let node_modules = wasm_dir.join("node_modules");
    if !node_modules.join("ws").exists() {
        let npm = Command::new("npm")
            .arg("ci")
            .current_dir(&wasm_dir)
            .status()
            .expect("npm must be available to install Phase 21.x host deps");
        assert!(
            npm.success(),
            "npm ci in examples/phase-21x-wasm must succeed"
        );
    }
    let status = Command::new("node")
        .arg("host_selftest.mjs")
        .current_dir(&host_dir)
        .env("NODE_PATH", node_modules.display().to_string())
        .status()
        .expect("node must be available to run Phase 21.x host self-test");
    assert!(status.success(), "host_selftest.mjs must exit 0");
}

#[test]
fn wasi_host_http_compiles_and_raw_net_refuses() {
    let adesh = repo_root().join("target/debug/adesh");
    if !adesh.exists() {
        eprintln!("skip: adesh binary not built");
        return;
    }
    // Host-bridged HTTP must compile on WASI.
    let http_src = repo_root().join("examples/phase-21x-wasi/host-http-get/main.adesh");
    let http_out = std::env::temp_dir().join("phase21x_wasi_host_http.wasm");
    let http = Command::new(&adesh)
        .args([
            "build",
            "--target",
            "wasm32-wasi",
            http_src.to_str().unwrap(),
            "-o",
            http_out.to_str().unwrap(),
        ])
        .output()
        .expect("adesh build");
    assert!(
        http.status.success(),
        "WASI host HTTP must compile:\n{}{}",
        String::from_utf8_lossy(&http.stdout),
        String::from_utf8_lossy(&http.stderr)
    );
    // Raw std:net still refuses with WASI-NET-E001.
    let net_src = repo_root().join("examples/phase-21x-wasi/unsupported-http/main.adesh");
    let net_out = std::env::temp_dir().join("phase21x_wasi_net.wasm");
    let net = Command::new(&adesh)
        .args([
            "build",
            "--target",
            "wasm32-wasi",
            net_src.to_str().unwrap(),
            "-o",
            net_out.to_str().unwrap(),
        ])
        .output()
        .expect("adesh build");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&net.stdout),
        String::from_utf8_lossy(&net.stderr)
    );
    assert!(
        !net.status.success() && combined.contains("WASI-NET-E001"),
        "expected WASI-NET-E001 for std:net, got:\n{combined}"
    );
}

#[test]
fn wasm_adeshlang_host_http_e2e_passes() {
    let wasm_dir = repo_root().join("examples/phase-21x-wasm");
    let node_modules = wasm_dir.join("node_modules");
    // Full workspace suite may not run `npm ci` first (Light checks does).
    if !node_modules.join("ws").exists() {
        let npm = Command::new("npm")
            .arg("ci")
            .current_dir(&wasm_dir)
            .status()
            .expect("npm must be available to install Phase 21.x host deps");
        assert!(
            npm.success(),
            "npm ci in examples/phase-21x-wasm must succeed"
        );
    }
    let adesh = repo_root().join("target/debug/adesh");
    if !adesh.exists() {
        eprintln!("skip: adesh binary not built");
        return;
    }
    let status = Command::new("node")
        .arg("host/wasm_http_e2e.mjs")
        .current_dir(&wasm_dir)
        .env("ADESH", adesh.display().to_string())
        .env("NODE_PATH", node_modules.display().to_string())
        .status()
        .expect("node must be available for Phase 21.x WASM HTTP e2e");
    assert!(status.success(), "wasm_http_e2e.mjs must exit 0");
}

#[test]
fn wasi_http_e2e_passes() {
    let wasm_dir = repo_root().join("examples/phase-21x-wasm");
    let node_modules = wasm_dir.join("node_modules");
    if !node_modules.join("ws").exists() {
        let npm = Command::new("npm")
            .arg("ci")
            .current_dir(&wasm_dir)
            .status()
            .expect("npm must be available to install Phase 21.x host deps");
        assert!(npm.success(), "npm ci must succeed");
    }
    let adesh = repo_root().join("target/debug/adesh");
    if !adesh.exists() {
        eprintln!("skip: adesh binary not built");
        return;
    }
    let status = Command::new("node")
        .arg("host/wasi_http_e2e.mjs")
        .current_dir(&wasm_dir)
        .env("ADESH", adesh.display().to_string())
        .env("NODE_PATH", node_modules.display().to_string())
        .status()
        .expect("node must be available for WASI HTTP e2e");
    assert!(status.success(), "wasi_http_e2e.mjs must exit 0");
}

#[test]
fn host_bench_and_stress_smoke() {
    let wasm_dir = repo_root().join("examples/phase-21x-wasm");
    let node_modules = wasm_dir.join("node_modules");
    if !node_modules.join("ws").exists() {
        let npm = Command::new("npm")
            .arg("ci")
            .current_dir(&wasm_dir)
            .status()
            .expect("npm ci");
        assert!(npm.success());
    }
    let bench = Command::new("node")
        .args(["host/bench_http.mjs"])
        .current_dir(&wasm_dir)
        .env("NODE_PATH", node_modules.display().to_string())
        .env("BENCH_ITERS", "8")
        .output()
        .expect("bench_http");
    assert!(
        bench.status.success(),
        "bench_http failed:\n{}{}",
        String::from_utf8_lossy(&bench.stdout),
        String::from_utf8_lossy(&bench.stderr)
    );
    let stress = Command::new("node")
        .args(["host/stress_host_abi.mjs"])
        .current_dir(&wasm_dir)
        .env("NODE_PATH", node_modules.display().to_string())
        .output()
        .expect("stress_host_abi");
    assert!(
        stress.status.success(),
        "stress_host_abi failed:\n{}{}",
        String::from_utf8_lossy(&stress.stdout),
        String::from_utf8_lossy(&stress.stderr)
    );
}

#[test]
fn async_fn_two_awaits_state_machine_e2e() {
    let wasm_dir = repo_root().join("examples/phase-21x-wasm");
    let node_modules = wasm_dir.join("node_modules");
    if !node_modules.join("ws").exists() {
        let npm = Command::new("npm")
            .arg("ci")
            .current_dir(&wasm_dir)
            .status()
            .expect("npm ci");
        assert!(npm.success());
    }
    let adesh = repo_root().join("target/debug/adesh");
    if !adesh.exists() {
        eprintln!("skip: adesh binary not built");
        return;
    }
    let src = wasm_dir.join("adesh/async_fn_two_awaits.adesh");
    let out = std::env::temp_dir().join("phase21x_async_sm.wasm");
    let compiled = Command::new(&adesh)
        .args([
            "build",
            "--target",
            "wasm32-unknown-unknown",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("adesh build");
    assert!(
        compiled.status.success(),
        "async SM compile failed:\n{}{}",
        String::from_utf8_lossy(&compiled.stdout),
        String::from_utf8_lossy(&compiled.stderr)
    );
    // Exercise via the shared e2e harness path (also covered in wasm_http_e2e).
    let status = Command::new("node")
        .arg("host/wasm_http_e2e.mjs")
        .current_dir(&wasm_dir)
        .env("ADESH", adesh.display().to_string())
        .env("NODE_PATH", node_modules.display().to_string())
        .status()
        .expect("node e2e");
    assert!(status.success(), "wasm_http_e2e (incl. async SM) must pass");
}

#[test]
fn browser_env_refuses_raw_tcp_with_wasm_net_e001() {
    let adesh = repo_root().join("target/debug/adesh");
    if !adesh.exists() {
        eprintln!("skip: adesh binary not built");
        return;
    }
    let src = repo_root().join("examples/phase-21x-wasm/browser/unsupported-tcp/main.adesh");
    let out = std::env::temp_dir().join("phase21x_tcp_browser.wasm");
    let output = Command::new(&adesh)
        .args([
            "build",
            "--target",
            "wasm32-unknown-unknown",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("adesh build");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        combined.contains("WASM-NET-E001"),
        "expected WASM-NET-E001, got:\n{combined}"
    );
}

#[test]
fn failure_injection_and_handle_lifecycle_passes() {
    let wasm_dir = repo_root().join("examples/phase-21x-wasm");
    let node_modules = wasm_dir.join("node_modules");
    let status = Command::new("node")
        .arg("host/failure_injection_test.mjs")
        .current_dir(&wasm_dir)
        .env("NODE_PATH", node_modules.display().to_string())
        .status()
        .expect("node failure_injection_test.mjs");
    assert!(status.success(), "failure_injection_test.mjs must pass");
}

#[test]
fn examples_certification_passes() {
    let wasm_dir = repo_root().join("examples/phase-21x-wasm");
    let node_modules = wasm_dir.join("node_modules");
    let exe = if cfg!(windows) { "adesh.exe" } else { "adesh" };
    let adesh = repo_root().join("target/debug").join(exe);
    assert!(
        adesh.exists(),
        "adesh binary not built at {}",
        adesh.display()
    );
    let status = Command::new("node")
        .arg("host/certify_examples.mjs")
        .current_dir(&wasm_dir)
        .env("ADESH", adesh.display().to_string())
        .env("NODE_PATH", node_modules.display().to_string())
        .status()
        .expect("node certify_examples.mjs");
    assert!(status.success(), "certify_examples.mjs must pass");
}
