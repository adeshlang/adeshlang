//! Phase 21 — Cross-Backend Differential Parity & Native Toolchain Integration Tests.
//!
//! Compiles and executes real AdeshLang networking applications across:
//! 1. Interpreter (`adesh run --interpreter --quiet`)
//! 2. Native JIT (`adesh run --njit --quiet`)
//! 3. Standalone Native AOT (`adesh build` -> Machine IR -> `adesh-codegen` -> ADOB
//!    -> `adeshlink` + `libadesh_std.adob` + `libadesh_runtime.a` -> standalone binary)
//! 4. WASM / WASI (`adesh build --target wasm32-unknown-wasi` verifying explicit
//!    `WASM-NET-E001` / `WASM-ASYNC-E001` structured capability diagnostics)
//!
//! All tests are deterministic and run completely offline using loopback ephemeral
//! ports and ephemeral local `rcgen` TLS certificates.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tempfile::tempdir;

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

fn run_interpreter(src: &str) -> String {
    let dir = tempdir().expect("tempdir");
    let file = dir.path().join("prog.adesh");
    fs::write(&file, src).expect("write source");
    let out = Command::new(adesh_bin())
        .args(["run", "--interpreter", "--quiet"])
        .arg(&file)
        .output()
        .expect("spawn adesh interpreter");
    assert!(
        out.status.success(),
        "interpreter failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[cfg(target_arch = "x86_64")]
fn run_njit(src: &str) -> String {
    let dir = tempdir().expect("tempdir");
    let file = dir.path().join("prog.adesh");
    fs::write(&file, src).expect("write source");
    let out = Command::new(adesh_bin())
        .args(["run", "--njit", "--quiet"])
        .arg(&file)
        .output()
        .expect("spawn adesh njit");
    assert!(
        out.status.success(),
        "njit failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn run_aot(src: &str) -> String {
    let dir = tempdir().expect("tempdir");
    let file = dir.path().join("prog.adesh");
    let bin = dir.path().join("prog_aot");
    fs::write(&file, src).expect("write source");
    let build = Command::new(adesh_bin())
        .args(["build", "--quiet"])
        .arg(&file)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("spawn adesh build");
    assert!(
        build.status.success(),
        "adesh build failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        build.status,
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(bin.exists(), "AOT binary not emitted at {}", bin.display());
    let run = Command::new(&bin)
        .output()
        .expect("execute standalone AOT binary");
    assert!(
        run.status.success(),
        "standalone AOT binary failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        run.status,
        String::from_utf8_lossy(&run.stdout),
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8_lossy(&run.stdout).trim().to_string()
}

fn assert_native_parity(label: &str, src: &str, expected: &str) {
    let interp = run_interpreter(src);
    assert_eq!(interp, expected, "[{label}] interpreter mismatch");

    #[cfg(target_arch = "x86_64")]
    {
        let njit = run_njit(src);
        assert_eq!(njit, expected, "[{label}] njit mismatch");
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        let aot = run_aot(src);
        assert_eq!(aot, expected, "[{label}] standalone AOT mismatch");
    }
}

/// Generate an ephemeral self-signed TLS certificate for `localhost` / `127.0.0.1`
/// and write `(cert_path, key_path)` into `dir`.
fn write_local_tls_cert(dir: &tempfile::TempDir) -> (String, String) {
    let certified =
        rcgen::generate_simple_self_signed(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .expect("generate self-signed cert");
    let cert_path = dir.path().join("server.crt");
    let key_path = dir.path().join("server.key");
    fs::write(&cert_path, certified.cert.pem()).expect("write cert pem");
    fs::write(&key_path, certified.key_pair.serialize_pem()).expect("write key pem");
    (
        cert_path.to_string_lossy().replace('\\', "/"),
        key_path.to_string_lossy().replace('\\', "/"),
    )
}

#[test]
fn parity_tcp_client_server_and_options() {
    let src = r#"
import "std:net" as net;

async fn main() {
    let srv = net.tcp_listen_addr("127.0.0.1:0", 64, 32);
    let port = net.tcp_server_port(srv);
    let addr = "127.0.0.1:" + port;

    let acc_fut = net.tcp_accept_timeout(srv, 5000, 0);
    let client = await net.tcp_connect_addr(addr, 5000);
    let peer = await acc_fut;

    let nd = net.tcp_set_nodelay(client, 1);
    let written = await net.tcp_write_timeout(client, "hello-phase21-tcp", 5000, 0);
    let received = await net.tcp_read_timeout(peer, 64, 5000, 0);
    let _ = await net.tcp_write_timeout(peer, "ack:" + received, 5000, 0);
    let reply = await net.tcp_read_timeout(client, 64, 5000, 0);

    let _ = await net.tcp_shutdown(client);
    let _ = await net.tcp_shutdown(peer);
    let _ = net.tcp_server_shutdown(srv);

    print(nd);
    print(written);
    print(reply);
}
"#;
    assert_native_parity("tcp_client_server", src, "0\n17\nack:hello-phase21-tcp");
}

#[test]
fn parity_udp_messaging() {
    let src = r#"
import "std:net" as net;

async fn main() {
    let rx = net.udp_bind_addr("127.0.0.1:0");
    let tx = net.udp_bind_addr("127.0.0.1:0");
    let port = net.udp_ep_port(rx);
    let target = "127.0.0.1:" + port;

    let sent = await net.udp_send_to(tx, target, "udp-datagram-ok");
    let got = await net.udp_recv_from(rx, 256, 5000);
    let _ = net.udp_ep_close(rx);
    let _ = net.udp_ep_close(tx);

    print(sent);
    if got.contains("|udp-datagram-ok") {
        print("udp-ok");
    } else {
        print("udp-fail");
    }
}
"#;
    assert_native_parity("udp_messaging", src, "15\nudp-ok");
}

#[test]
fn parity_async_dns_and_cache() {
    let src = r#"
import "std:net:dns" as dns;

async fn main() {
    let _ = dns.cache_clear();
    let v_ok = dns.validate_hostname("example.com");
    let v_bad = dns.validate_hostname("bad..host");
    let ip = await dns.lookup_v4("localhost");
    let cached = dns.cache_len();
    let ip2 = await dns.lookup_timeout("localhost", 5000, 0);
    let _ = dns.cache_invalidate("localhost");
    print(v_ok);
    print(v_bad);
    print(ip);
    print(cached >= 1);
    if ip2.contains("127.0.0.1") || ip2.contains("::1") {
        print("dns-ok");
    } else {
        print("dns-fail");
    }
}
"#;
    assert_native_parity("async_dns", src, "1\n0\n127.0.0.1\ntrue\ndns-ok");
}

#[test]
fn parity_tls_client_server_and_cert_rejection() {
    let dir = tempdir().expect("tempdir");
    let (cert_path, key_path) = write_local_tls_cert(&dir);
    let src = format!(
        r#"
import "std:crypto:tls" as tls;
import "std:net" as net;

async fn main() {{
    let listener = tls.listen_files("127.0.0.1:0", "{cert_path}", "{key_path}", "h2,http/1.1");
    let port = tls.listener_port(listener);

    // 1. Valid custom CA -> handshake succeeds and negotiates ALPN + TLS version
    let cfg = tls.client_config_new();
    let _ = tls.client_config_add_ca_file(cfg, "{cert_path}");
    let _ = tls.client_config_set_alpn(cfg, "h2,http/1.1");
    let _ = tls.client_config_set_timeout(cfg, 5000);

    let acc = tls.accept(listener, 5000, 0);
    let cli = await tls.connect("localhost", port, cfg, 0);
    let srv = await acc;

    let alpn = tls.alpn_protocol(cli);
    let ver = tls.protocol_version(cli);
    let _ = await tls.write(cli, "secret-tls-msg", 5000);
    let got = await tls.read(srv, 64, 5000);
    let _ = await tls.write(srv, "tls-echo:" + got, 5000);
    let resp = await tls.read(cli, 64, 5000);
    let _ = await tls.shutdown(cli);
    let _ = await tls.shutdown(srv);
    let _ = tls.client_config_drop(cfg);

    // 2. Untrusted default config (no custom CA) -> MUST reject self-signed cert
    let bad_cfg = tls.client_config_new();
    let _ = tls.client_config_set_timeout(bad_cfg, 3000);
    let acc2 = tls.accept(listener, 3000, 0);
    let bad_cli = await tls.connect("localhost", port, bad_cfg, 0);
    let _ = await acc2;
    let err = net.last_error();
    let _ = tls.client_config_drop(bad_cfg);
    let _ = tls.listener_close(listener);

    print(alpn);
    if ver.contains("TLS") {{
        print("tls-ver-ok");
    }} else {{
        print("tls-ver-fail");
    }}
    print(resp);
    print(bad_cli < 0);
    if err.contains("NET-E0") {{
        print("tls-err-ok");
    }} else {{
        print("tls-err-fail");
    }}
}}
"#
    );
    assert_native_parity(
        "tls_client_server",
        &src,
        "h2\ntls-ver-ok\ntls-echo:secret-tls-msg\ntrue\ntls-err-ok",
    );
}

#[test]
fn parity_http1_client_server_streaming_and_pool() {
    let src = r#"
import "std:http" as http;

async fn main() {
    let router = http.server_new();
    let _ = http.server_route_text(router, "GET /hello/{name}", 200, "Hello, {name}!");
    let _ = http.server_route_json(router, "GET /api/info", 200, "{\"phase\":21,\"ok\":true}");
    let _ = http.server_route_echo(router, "POST", "/echo");
    let srv = http.server_start(router, "127.0.0.1:0");
    let port = http.server_port(srv);
    let base = "http://127.0.0.1:" + port;

    // 1. Simple GET with route parameter
    let r1 = await http.get(base + "/hello/Adesh");
    let s1 = http.response_status(r1);
    let b1 = http.response_body(r1);
    let _ = http.response_close(r1);

    // 2. Pooled client + POST JSON + custom header
    let client = http.client_configured(4, 16, 32, 5);
    let req = http.request_new("POST", base + "/echo");
    let _ = http.request_header(req, "X-Custom", "p21");
    let _ = http.request_json(req, "{\"k\":\"v\"}");
    let r2 = await http.request_send(client, req, 0);
    let s2 = http.response_status(r2);
    let b2 = http.response_body(r2);
    let _ = http.response_close(r2);

    // 3. Streaming response download
    let req3 = http.request_new("GET", base + "/api/info");
    let sr = await http.request_send_streaming(client, req3, 0);
    let s3 = http.stream_status(sr);
    let c1 = await http.stream_read_chunk(sr, 64, 0);
    let _ = http.stream_close(sr);

    // 4. Chunked streaming upload
    let req4 = http.request_new("POST", base + "/echo");
    let r4 = await http.request_send_chunked(client, req4, "part1-|part2-|part3", 0);
    let b4 = http.response_body(r4);
    let _ = http.response_close(r4);

    let idle = http.client_pool_idle(client);
    let _ = http.client_close(client);
    let _ = http.server_shutdown(srv);

    print(s1);
    print(b1);
    print(s2);
    print(b2);
    print(s3);
    print(c1);
    print(b4);
    print(idle >= 0);
}
"#;
    assert_native_parity(
        "http1_full",
        src,
        "200\nHello, Adesh!\n200\nPOST /echo [X-Custom=p21] {\"k\":\"v\"}\n200\n{\"phase\":21,\"ok\":true}\nPOST /echo part1-part2-part3\ntrue",
    );
}

#[test]
fn parity_https_and_http2_alpn_multiplexing() {
    let dir = tempdir().expect("tempdir");
    let (cert_path, key_path) = write_local_tls_cert(&dir);
    let src = format!(
        r#"
import "std:http" as http;

async fn main() {{
    // 1. HTTPS (HTTP/1.1 over TLS)
    let r_https = http.server_new();
    let _ = http.server_route_text(r_https, "GET /secure", 200, "https-verified");
    let s_https = http.server_start_tls_files(r_https, "127.0.0.1:0", "{cert_path}", "{key_path}");
    let p_https = http.server_port(s_https);

    let cli = http.client_with_ca_file("{cert_path}");
    let req = http.request_new("GET", "https://localhost:" + p_https + "/secure");
    let resp = await http.request_send(cli, req, 0);
    let https_status = http.response_status(resp);
    let https_body = http.response_body(resp);
    let _ = http.response_close(resp);
    let _ = http.client_close(cli);
    let _ = http.server_shutdown(s_https);

    // 2. HTTP/2 over TLS (ALPN h2) + multiplexed requests + PING
    let r_h2 = http.server_new();
    let _ = http.server_route_text(r_h2, "GET /h2/{{id}}", 200, "stream-{{id}}");
    let s_h2 = http.h2_server_start_tls_files(r_h2, "127.0.0.1:0", "{cert_path}", "{key_path}");
    let p_h2 = http.h2_server_port(s_h2);

    let h2 = await http.h2_connect_tls_file("127.0.0.1:" + p_h2, "localhost", "{cert_path}", 0);
    let ping_ok = await http.h2_ping(h2, 5000);
    let f1 = http.h2_request(h2, "GET /h2/alpha", "", 5000);
    let f2 = http.h2_request(h2, "GET /h2/beta", "", 5000);
    let hr1 = await f1;
    let hr2 = await f2;
    let hb1 = http.response_body(hr1);
    let hb2 = http.response_body(hr2);
    let _ = http.response_close(hr1);
    let _ = http.response_close(hr2);
    let _ = http.h2_close(h2);
    let _ = http.h2_server_shutdown(s_h2);

    print(https_status);
    print(https_body);
    print(ping_ok);
    print(hb1);
    print(hb2);
}}
"#
    );
    assert_native_parity(
        "https_and_http2_tls",
        &src,
        "200\nhttps-verified\n1\nstream-alpha\nstream-beta",
    );
}

#[test]
fn parity_websocket_ws_and_wss() {
    let dir = tempdir().expect("tempdir");
    let (cert_path, key_path) = write_local_tls_cert(&dir);
    let src = format!(
        r#"
import "std:websocket" as ws;

async fn main() {{
    // Plain ws://
    let srv = ws.server_bind("127.0.0.1:0");
    let port = ws.server_port(srv);
    let acc = ws.server_accept(srv, 5000, 0);
    let cli = await ws.connect("ws://127.0.0.1:" + port + "/chat", 5000, 0);
    let sconn = await acc;

    let _ = await ws.send_text(cli, "hello-ws", 0);
    let m1 = await ws.recv_text(sconn, 0);
    let _ = await ws.send_text(sconn, "echo:" + m1, 0);
    let m2 = await ws.recv_text(cli, 0);
    let _ = await ws.close(cli, 1000, "bye");
    let _ = await ws.close(sconn, 1000, "bye");
    let _ = ws.server_shutdown(srv);

    // Secure wss://
    let ssrv = ws.server_bind_tls_files("127.0.0.1:0", "{cert_path}", "{key_path}");
    let sport = ws.server_port(ssrv);
    let sacc = ws.server_accept(ssrv, 5000, 0);
    let scli = await ws.connect_tls_file("wss://localhost:" + sport + "/sec", "{cert_path}", 5000, 0);
    let ssconn = await sacc;

    let _ = await ws.send_text(scli, "hello-wss", 0);
    let sm1 = await ws.recv_text(ssconn, 0);
    let _ = await ws.send_text(ssconn, "sec:" + sm1, 0);
    let sm2 = await ws.recv_text(scli, 0);
    let _ = await ws.close(scli, 1000, "done");
    let _ = await ws.close(ssconn, 1000, "done");
    let _ = ws.server_shutdown(ssrv);

    print(m2);
    print(sm2);
}}
"#
    );
    assert_native_parity("websocket_ws_wss", &src, "echo:hello-ws\nsec:hello-wss");
}

#[test]
fn parity_cancellation_timeouts_and_diagnostics() {
    let src = r#"
import "std:async" as a;
import "std:http" as http;
import "std:net" as net;
import "std:net:diagnostics" as diag;

async fn main() {
    let _ = diag.set_tracing(1);
    let router = http.server_new();
    let _ = http.server_route_delay(router, "GET /slow", 400, "late");
    let srv = http.server_start(router, "127.0.0.1:0");
    let port = http.server_port(srv);
    let url = "http://127.0.0.1:" + port + "/slow";

    // 1. Pre-cancelled request fails immediately with NET-E019
    let tok = a.cancel_token_new();
    let _ = a.cancel_token_cancel(tok);
    let cli = http.client_new();
    let req1 = http.request_new("GET", url);
    let r1 = await http.request_send(cli, req1, tok);
    let err1 = net.last_error();
    let _ = a.cancel_token_drop(tok);

    // 2. Tight request timeout fails with timeout error
    let req2 = http.request_new("GET", url);
    let _ = http.request_timeout(req2, 50);
    let r2 = await http.request_send(cli, req2, 0);
    let err2 = net.last_error();

    let snap = diag.snapshot_json();
    let cancelled = diag.cancelled();
    let timeouts = diag.timeouts();
    let _ = http.client_close(cli);
    let _ = http.server_shutdown(srv);

    print(r1 < 0);
    if err1.contains("NET-E018") {
        print("cancel-err-ok");
    } else {
        print("cancel-err-fail:" + err1);
    }
    print(r2 < 0);
    if err2.contains("NET-E0") {
        print("timeout-err-ok");
    } else {
        print("timeout-err-fail:" + err2);
    }
    print(cancelled >= 1);
    print(timeouts >= 1);
    if snap.contains("total_http_requests") {
        print("snap-ok");
    } else {
        print("snap-fail");
    }
}
"#;
    assert_native_parity(
        "cancel_timeout_diag",
        src,
        "true\ncancel-err-ok\ntrue\ntimeout-err-ok\ntrue\ntrue\nsnap-ok",
    );
}

#[test]
fn wasm_rejects_phase21_os_networking_modules_with_structured_error() {
    let dir = tempdir().expect("tempdir");
    // WASI Preview 1: precise WASI-NET codes (Phase 21.x). Do not accept legacy
    // WASM-ASYNC-E001 for `std:net` — that conflated OS-async bans with sockets.
    // Raw OS sockets/TLS remain unavailable. HTTP/WebSocket/diagnostics are
    // host-bridged (compile succeeds below).
    for (module, expected_code) in [
        ("std:net", "WASI-NET-E001"),
        ("std:net:dns", "WASI-NET-E001"),
        ("std:crypto:tls", "WASI-NET-E001"),
    ] {
        let src = format!("import \"{module}\" as m;\nfn main() {{ print(1); }}\n");
        let file = dir.path().join("prog.adesh");
        let out_wasm = dir.path().join("prog.wasm");
        fs::write(&file, src).expect("write wasm test source");
        let res = Command::new(adesh_bin())
            .args(["build", "--target", "wasm32-unknown-wasi", "--quiet"])
            .arg(&file)
            .arg("-o")
            .arg(&out_wasm)
            .output()
            .expect("spawn adesh wasm build");
        assert!(
            !res.status.success(),
            "WASM build of `{module}` must fail explicitly with {expected_code}"
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        );
        assert!(
            combined.contains(expected_code),
            "WASM error for `{module}` missing `{expected_code}`:\n{combined}"
        );
    }
    for module in ["std:http", "std:websocket", "std:net:diagnostics"] {
        let src = format!("import \"{module}\" as m;\nfn main() {{ print(1); }}\n");
        let file = dir.path().join("prog_ok.adesh");
        let out_wasm = dir.path().join("prog_ok.wasm");
        fs::write(&file, src).expect("write wasm test source");
        let res = Command::new(adesh_bin())
            .args(["build", "--target", "wasm32-unknown-wasi", "--quiet"])
            .arg(&file)
            .arg("-o")
            .arg(&out_wasm)
            .output()
            .expect("spawn adesh wasm build");
        assert!(
            res.status.success(),
            "host-bridged `{module}` must compile on WASI:\n{}{}",
            String::from_utf8_lossy(&res.stdout),
            String::from_utf8_lossy(&res.stderr)
        );
    }

    // Browser Env ABI: raw OS sockets still refuse with WASM-NET-E001; std:http is allowed.
    let browser_net = dir.path().join("browser_net.adesh");
    let browser_out = dir.path().join("browser_net.wasm");
    fs::write(
        &browser_net,
        "import \"std:net\" as m;\nfn main() { print(1); }\n",
    )
    .expect("write");
    let res = Command::new(adesh_bin())
        .args(["build", "--target", "wasm32-unknown-unknown", "--quiet"])
        .arg(&browser_net)
        .arg("-o")
        .arg(&browser_out)
        .output()
        .expect("spawn adesh browser wasm build");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(!res.status.success(), "browser Env must refuse std:net");
    assert!(
        combined.contains("WASM-NET-E001"),
        "browser Env std:net must be WASM-NET-E001:\n{combined}"
    );
}
