//! Phase 21 — Automated End-to-End Verification of All Networking Examples.
//!
//! Compiles and executes every single example under `examples/phase-21-networking/`
//! across:
//! - Interpreter (`adesh run --interpreter --quiet`)
//! - Native JIT (`adesh run --njit --quiet`)
//! - Standalone Native AOT (`adesh build` -> Machine IR -> `adesh-codegen` -> ADOB
//!   -> `adeshlink` -> standalone executable executed outside the compiler process)
//! - WASM (`adesh build --target wasm32-unknown-wasi` verifying structured rejection)
//!
//! Ephemeral localhost TLS test certificates are generated via `rcgen` into
//! `examples/phase-21-networking/.certs/` when absent so no private keys are
//! ever committed to version control.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use tempfile::tempdir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

fn ensure_local_example_certs() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let cert_dir = repo_root().join("examples/phase-21-networking/.certs");
        let cert_path = cert_dir.join("localhost.crt");
        let key_path = cert_dir.join("localhost.key");
        if cert_path.exists() && key_path.exists() {
            return;
        }
        fs::create_dir_all(&cert_dir).expect("create .certs dir");
        let certified = rcgen::generate_simple_self_signed(vec![
            "localhost".to_string(),
            "127.0.0.1".to_string(),
        ])
        .expect("generate ephemeral localhost test cert");
        fs::write(&cert_path, certified.cert.pem()).expect("write cert");
        fs::write(&key_path, certified.key_pair.serialize_pem()).expect("write key");
    });
}

fn run_example_interpreter(src: &Path) -> String {
    let out = Command::new(adesh_bin())
        .current_dir(repo_root())
        .args(["run", "--interpreter", "--quiet"])
        .arg(src)
        .output()
        .expect("spawn interpreter");
    assert!(
        out.status.success(),
        "interpreter failed for {}:\nstdout:\n{}\nstderr:\n{}",
        src.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[cfg(target_arch = "x86_64")]
fn run_example_njit(src: &Path) -> String {
    let out = Command::new(adesh_bin())
        .current_dir(repo_root())
        .args(["run", "--njit", "--quiet"])
        .arg(src)
        .output()
        .expect("spawn njit");
    assert!(
        out.status.success(),
        "njit failed for {}:\nstdout:\n{}\nstderr:\n{}",
        src.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn run_example_aot(src: &Path) -> String {
    let tmp = tempdir().expect("tempdir");
    let bin = tmp.path().join("example_aot_bin");
    let build = Command::new(adesh_bin())
        .current_dir(repo_root())
        .args(["build", "--quiet"])
        .arg(src)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("spawn adesh build");
    assert!(
        build.status.success(),
        "adesh build failed for {}:\nstdout:\n{}\nstderr:\n{}",
        src.display(),
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(
        bin.exists(),
        "standalone AOT binary missing for {}",
        src.display()
    );
    let run = Command::new(&bin)
        .current_dir(repo_root())
        .output()
        .expect("execute standalone AOT binary");
    assert!(
        run.status.success(),
        "standalone AOT binary failed for {}:\nstdout:\n{}\nstderr:\n{}",
        src.display(),
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8_lossy(&run.stdout).trim().to_string()
}

fn verify_example_wasm_rejection(src: &Path, expected_code: &str) {
    let tmp = tempdir().expect("tempdir");
    let out_wasm = tmp.path().join("example.wasm");
    let res = Command::new(adesh_bin())
        .current_dir(repo_root())
        .args(["build", "--target", "wasm32-unknown-wasi", "--quiet"])
        .arg(src)
        .arg("-o")
        .arg(&out_wasm)
        .output()
        .expect("spawn wasm build");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    // Empty expected_code ⇒ host-bridged HTTP/WS must compile on WASI.
    if expected_code.is_empty() {
        assert!(
            res.status.success(),
            "WASM build of {} must succeed (host-bridged):\n{combined}",
            src.display()
        );
        return;
    }
    assert!(
        !res.status.success(),
        "WASM build of {} must fail explicitly with {expected_code}",
        src.display()
    );
    assert!(
        combined.contains(expected_code),
        "WASM error for {} missing {expected_code}:\n{combined}",
        src.display()
    );
}

#[test]
fn verify_all_phase21_networking_examples_end_to_end() {
    ensure_local_example_certs();

    // WASI Preview 1 (Phase 21.x):
    // - raw sockets/DNS/TLS/ATP → WASI-NET-E001
    // - client-only std:http / std:websocket → host-bridged ("" = must compile)
    // - HTTP/WS server, pooling, local TLS listener loops → WASM-NET-E004
    //   (native examples spin up loopback servers; Browser/WASI host ABI is client-only)
    // - std:async / std:channel first → WASM-ASYNC-E001
    let cases: &[(&str, &str, &str)] = &[
        (
            "01-tcp-client",
            "tcp_client_nodelay=0\ntcp_client_sent=16\ntcp_client_reply=PONG:PING-FROM-CLIENT\ntcp_client_addrs=ok",
            "WASI-NET-E001",
        ),
        (
            "02-tcp-server",
            "tcp_server_r1=served:client-1\ntcp_server_r2=served:client-2\ntcp_server_shutdown=0",
            "WASI-NET-E001",
        ),
        (
            "03-tcp-echo",
            "echo1=msg-one\necho2=msg-two",
            "WASI-NET-E001",
        ),
        ("04-udp-client", "udp_sent=16\nudp_recv=ok", "WASI-NET-E001"),
        ("05-udp-server", "udp_server_echo=ok", "WASI-NET-E001"),
        (
            "06-dns-lookup",
            "dns_valid=1\ndns_invalid=0\ndns_ipv4=127.0.0.1\ndns_cache_populated=true\ndns_cache_cleared=0\ndns_lookup=ok",
            "WASI-NET-E001",
        ),
        (
            "07-https-get",
            "https_status=200\nhttps_body=https-ok",
            "WASM-NET-E004",
        ),
        (
            "08-http-post-json",
            "post_status=200\npost_ct=application/json\npost_body=POST /api/users {\"name\":\"Adesh\",\"phase\":21}",
            "WASM-NET-E004",
        ),
        (
            "09-http-custom-headers",
            "hdr_status=200\nhdr_body=POST /inspect [X-Custom=adesh-v21] payload-data",
            "WASM-NET-E004",
        ),
        (
            "10-http-streaming-download",
            "stream_status=200\nstream_c1=CHUNK-AAA-\nstream_c2=CHUNK-BBB-\nstream_c3=CHUNK-CCC\nstream_eof_empty=true",
            "WASM-NET-E004",
        ),
        (
            "11-http-streaming-upload",
            "upload_status=200\nupload_body=POST /upload alpha-beta-gamma-delta",
            "WASM-NET-E004",
        ),
        (
            "12-http-server",
            "root=Hello from AdeshLang HTTP/1.1\nhealth={\"status\":\"healthy\"}\necho=POST /echo ping",
            "WASM-NET-E004",
        ),
        (
            "13-http-routing",
            "route_brace=user=42\nroute_colon=sku=widget-9\nroute_wild=static-asset\nroute_404=404",
            "WASM-NET-E004",
        ),
        (
            "14-http2-client",
            "h2_ping=1\nh2_s1=h2-item-1\nh2_s2=h2-item-2\nh2_s3=h2-item-3",
            "WASM-NET-E004",
        ),
        (
            "15-http2-server",
            "h2c=POST /h2c-echo hello-h2c\nh2_tls={\"protocol\":\"h2\"}",
            "WASM-NET-E004",
        ),
        (
            "16-websocket-client",
            "ws=ack:hello-ws\nwss=sec-ack:hello-wss",
            "WASM-NET-E004",
        ),
        (
            "17-websocket-server",
            "ws_srv_1=room:alpha\nws_srv_2=room:beta\nws_srv_shutdown=0",
            "WASM-NET-E004",
        ),
        (
            "18-tls-client",
            "tls_alpn=h2\ntls_ver=ok\ntls_reply=verified:confidential\ntls_untrusted_rejected=true\ntls_err_code=ok",
            "WASI-NET-E001",
        ),
        (
            "19-tls-server",
            "tls_srv_alpn=http/1.1\ntls_srv_reply=encrypted-ack:hello-tls-server\ntls_srv_close=0",
            "WASI-NET-E001",
        ),
        (
            "20-connection-pooling",
            "pool_statuses=200,200,200\npool_reused=true\npool_idle_valid=true",
            "WASM-NET-E004",
        ),
        (
            "21-concurrent-http-requests",
            "jobs=done-1,done-2,done-3,done-4",
            "WASM-NET-E004",
        ),
        (
            "22-async-networking",
            "async_ch_status=200\nasync_http=async-net-pong\nasync_udp=ok",
            "WASM-ASYNC-E001",
        ),
        (
            "23-request-cancellation",
            "cancel_failed=true\ncancel_code=NET-E018",
            "WASM-ASYNC-E001",
        ),
        (
            "24-request-timeouts",
            "timeout_failed=true\ntimeout_code=ok",
            "WASM-NET-E004",
        ),
        (
            "25-network-diagnostics",
            "diag_status=200\ndiag_reqs_ok=true\ndiag_bytes_ok=true\ndiag_traces_ok=true\ndiag_json=ok",
            "WASM-NET-E004",
        ),
        (
            "26-atp-loopback",
            "atp-server-started\natp-port-ok\natp-loopback-ok",
            "WASI-NET-E001",
        ),
    ];

    assert_eq!(cases.len(), 26, "expected all 26 Phase 21 examples");

    for &(dir, expected, wasm_code) in cases {
        let src = repo_root()
            .join("examples/phase-21-networking")
            .join(dir)
            .join("main.adesh");
        assert!(src.exists(), "missing example source {}", src.display());
        let readme = repo_root()
            .join("examples/phase-21-networking")
            .join(dir)
            .join("README.md");
        assert!(
            readme.exists(),
            "missing example README {}",
            readme.display()
        );

        let interp = run_example_interpreter(&src);
        assert_eq!(interp, expected, "[{dir}] interpreter output mismatch");

        #[cfg(target_arch = "x86_64")]
        {
            let njit = run_example_njit(&src);
            assert_eq!(njit, expected, "[{dir}] njit output mismatch");
        }

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let aot = run_example_aot(&src);
            assert_eq!(aot, expected, "[{dir}] standalone AOT output mismatch");
        }

        verify_example_wasm_rejection(&src, wasm_code);
    }
}
