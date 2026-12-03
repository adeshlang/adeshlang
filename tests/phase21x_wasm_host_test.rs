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
fn browser_env_allows_http_import_wasi_refuses() {
    let adesh = repo_root().join("target/debug/adesh");
    if !adesh.exists() {
        eprintln!("skip: adesh binary not built");
        return;
    }
    let src = repo_root().join("examples/phase-21x-wasi/unsupported-http/main.adesh");
    let out = std::env::temp_dir().join("phase21x_http_wasi.wasm");
    let output = Command::new(&adesh)
        .args([
            "build",
            "--target",
            "wasm32-wasi",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("adesh build");
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let combined = format!("{stdout}{stderr}");
    assert!(
        combined.contains("WASI-NET-E003"),
        "expected WASI-NET-E003, got:\n{combined}"
    );
}

#[test]
fn wasm_adeshlang_host_http_e2e_passes() {
    let wasm_dir = repo_root().join("examples/phase-21x-wasm");
    let adesh = repo_root().join("target/debug/adesh");
    if !adesh.exists() {
        eprintln!("skip: adesh binary not built");
        return;
    }
    let status = Command::new("node")
        .arg("host/wasm_http_e2e.mjs")
        .current_dir(&wasm_dir)
        .env("ADESH", adesh.display().to_string())
        .env(
            "NODE_PATH",
            wasm_dir.join("node_modules").display().to_string(),
        )
        .status()
        .expect("node must be available for Phase 21.x WASM HTTP e2e");
    assert!(status.success(), "wasm_http_e2e.mjs must exit 0");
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
