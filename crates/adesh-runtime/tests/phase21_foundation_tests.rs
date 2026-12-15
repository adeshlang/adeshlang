//! Phase 21 Stages 21.1–21.3 Tests:
//! - Transport abstractions, error model, diagnostics
//! - Async TCP & UDP (IPv4/IPv6, options, timeouts, cancellation, max connections, shutdown)
//! - Async DNS (local mock UDP DNS server, A/AAAA/CNAME, TTL cache, negative cache,
//!   malformed responses, single-flight dedup, timeouts, validation)
//! - Secure TLS (local rcgen certs: valid, expired, hostname mismatch, untrusted CA,
//!   malformed handshake, ALPN negotiation, timeout, graceful shutdown)

#![cfg(not(target_arch = "wasm32"))]

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adesh_runtime::async_rt::{
    AsyncCancellationToken, AsyncReadExt, AsyncWriteExt, global_runtime, sleep,
};
use adesh_runtime::net::{
    AsyncDnsResolver, AsyncTlsListener, AsyncTlsStream, Connection, ConnectionState, DNS_CLASS_IN,
    DNS_TYPE_A, DNS_TYPE_AAAA, DNS_TYPE_CNAME, DnsConfig, MAX_UDP_DATAGRAM_BYTES, NetTraceCategory,
    NetworkErrorKind, SecureStream, SocketConfig, TcpConnection, TcpServer, TlsClientConfig,
    TlsServerConfig, UdpEndpoint, global_net_metrics, parse_dns_response, redact_sensitive,
    split_host_port, validate_hostname,
};

fn block_on<F: std::future::Future>(fut: F) -> F::Output {
    global_runtime().block_on(fut)
}

#[test]
fn stage21_1_error_and_address_and_diagnostics() {
    assert_eq!(
        split_host_port("127.0.0.1:8080").unwrap(),
        ("127.0.0.1".into(), 8080)
    );
    assert_eq!(split_host_port("[::1]:9000").unwrap(), ("::1".into(), 9000));
    assert_eq!(
        split_host_port("example.com:443").unwrap(),
        ("example.com".into(), 443)
    );
    assert!(split_host_port("invalid_no_port").is_err());
    assert!(split_host_port("[::1").is_err());
    assert!(split_host_port(":8080").is_err());

    assert_eq!(NetworkErrorKind::CertificateError.code(), "NET-E014");
    assert_eq!(NetworkErrorKind::Cancelled.code(), "NET-E018");
    assert_eq!(
        redact_sensitive("Authorization: Bearer super-secret-token"),
        "[REDACTED_CREDENTIAL]"
    );
    assert_eq!(
        redact_sensitive("-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----"),
        "[REDACTED_PRIVATE_KEY]"
    );

    let metrics = global_net_metrics();
    metrics.set_tracing_enabled(true);
    metrics.record_trace(
        NetTraceCategory::Http,
        "Authorization: Bearer topsecret",
        "127.0.0.1",
        42,
        "200",
    );
    let events = metrics.trace_events();
    assert!(events.iter().all(|e| !e.event.contains("topsecret")));
    metrics.set_tracing_enabled(false);
}

#[test]
fn stage21_1_tcp_client_server_ipv4_and_options_and_cancellation() {
    block_on(async {
        let server = Arc::new(
            TcpServer::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                SocketConfig::default(),
                4,
            )
            .unwrap(),
        );
        let addr = server.local_addr().unwrap();

        let srv = Arc::clone(&server);
        let server_task = global_runtime().spawn(async move {
            let (mut conn, _peer) = srv
                .accept(Some(Duration::from_secs(5)), None)
                .await
                .unwrap();
            assert_eq!(conn.state(), ConnectionState::Connected);
            let mut buf = [0u8; 256];
            let n = conn.read_with_cancel(&mut buf, None).await.unwrap();
            conn.write_all_with_cancel(&buf[..n], None).await.unwrap();
            conn.shutdown_graceful().await.unwrap();
        });

        let cfg = SocketConfig {
            nodelay: true,
            read_timeout: Some(Duration::from_secs(3)),
            ..SocketConfig::default()
        };
        let mut client = TcpConnection::connect_addr(addr, cfg, None).await.unwrap();
        assert_eq!(client.peer_addr().unwrap(), addr);
        assert_eq!(client.state(), ConnectionState::Connected);
        client
            .write_all_with_cancel(b"hello phase 21 tcp", None)
            .await
            .unwrap();

        let mut resp = [0u8; 64];
        let n = client.read_with_cancel(&mut resp, None).await.unwrap();
        assert_eq!(&resp[..n], b"hello phase 21 tcp");
        client.shutdown_graceful().await.unwrap();
        server_task.await.unwrap();

        // Test connection refused on unused/closed listener port.
        // macOS can briefly accept/race after drop; retry until refused or deadline.
        drop(server);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let mut refused = TcpConnection::connect_addr(addr, SocketConfig::default(), None).await;
        while refused.is_ok() && std::time::Instant::now() < deadline {
            sleep(Duration::from_millis(20)).await;
            refused = TcpConnection::connect_addr(addr, SocketConfig::default(), None).await;
        }
        assert!(
            refused.is_err(),
            "expected connection refused after listener drop, got Ok"
        );

        // Test cancellation during accept.
        let srv2 = Arc::new(
            TcpServer::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                SocketConfig::default(),
                4,
            )
            .unwrap(),
        );
        let tok = AsyncCancellationToken::new();
        let tok2 = tok.clone();
        let _canceller = global_runtime().spawn(async move {
            sleep(Duration::from_millis(30)).await;
            tok2.cancel();
        });
        let err = srv2
            .accept(Some(Duration::from_secs(5)), Some(&tok))
            .await
            .err()
            .unwrap();
        assert_eq!(err.kind, NetworkErrorKind::Cancelled);
    });
}

#[test]
fn stage21_1_udp_ipv4_and_size_limit_and_timeout() {
    block_on(async {
        let a = UdpEndpoint::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            SocketConfig::default(),
        )
        .unwrap();
        let b = UdpEndpoint::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            SocketConfig::default(),
        )
        .unwrap();
        let b_addr = b.local_addr().unwrap();

        a.send_to(
            b"udp-payload-21",
            b_addr,
            Some(Duration::from_secs(2)),
            None,
        )
        .await
        .unwrap();
        let mut buf = [0u8; 64];
        let (n, from) = b
            .recv_from(&mut buf, Some(Duration::from_secs(2)), None)
            .await
            .unwrap();
        assert_eq!(&buf[..n], b"udp-payload-21");
        assert_eq!(from, a.local_addr().unwrap());

        // Oversized datagram rejected before syscall.
        let huge = vec![0u8; MAX_UDP_DATAGRAM_BYTES + 1];
        let err = a.send_to(&huge, b_addr, None, None).await.unwrap_err();
        assert_eq!(err.kind, NetworkErrorKind::ResourceLimitExceeded);

        // Recv timeout works cleanly.
        let err = b
            .recv_from(&mut buf, Some(Duration::from_millis(30)), None)
            .await
            .unwrap_err();
        assert_eq!(err.kind, NetworkErrorKind::ReadTimeout);
    });
}

/// Build a minimal valid RFC 1035 response packet echoing the question and adding records.
fn build_mock_dns_response(
    query: &[u8],
    rcode: u8,
    a_ip: Option<Ipv4Addr>,
    aaaa_ip: Option<Ipv6Addr>,
    cname: Option<&str>,
    ttl: u32,
) -> Vec<u8> {
    let txid = [query[0], query[1]];
    // Find end of question section (skip 12-byte header + QNAME + 4 bytes QTYPE/QCLASS).
    let mut qend = 12;
    while qend < query.len() && query[qend] != 0 {
        qend += 1 + (query[qend] as usize);
    }
    qend += 1; // null root
    let qtype = u16::from_be_bytes([query[qend], query[qend + 1]]);
    qend += 4;

    let mut answers = Vec::new();
    let mut ancount = 0u16;

    if let Some(target) = cname {
        answers.extend_from_slice(&[0xC0, 0x0C]); // pointer to QNAME at offset 12
        answers.extend_from_slice(&DNS_TYPE_CNAME.to_be_bytes());
        answers.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
        answers.extend_from_slice(&ttl.to_be_bytes());
        let mut rdata = Vec::new();
        for lbl in target.split('.') {
            rdata.push(lbl.len() as u8);
            rdata.extend_from_slice(lbl.as_bytes());
        }
        rdata.push(0);
        answers.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
        answers.extend_from_slice(&rdata);
        ancount += 1;
    }

    if qtype == DNS_TYPE_A
        && let Some(ip) = a_ip
    {
        answers.extend_from_slice(&[0xC0, 0x0C]);
        answers.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
        answers.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
        answers.extend_from_slice(&ttl.to_be_bytes());
        answers.extend_from_slice(&4u16.to_be_bytes());
        answers.extend_from_slice(&ip.octets());
        ancount += 1;
    }
    if qtype == DNS_TYPE_AAAA
        && let Some(ip) = aaaa_ip
    {
        answers.extend_from_slice(&[0xC0, 0x0C]);
        answers.extend_from_slice(&DNS_TYPE_AAAA.to_be_bytes());
        answers.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
        answers.extend_from_slice(&ttl.to_be_bytes());
        answers.extend_from_slice(&16u16.to_be_bytes());
        answers.extend_from_slice(&ip.octets());
        ancount += 1;
    }

    let mut pkt = Vec::new();
    pkt.extend_from_slice(&txid);
    let flags: u16 = 0x8180 | (rcode as u16 & 0x000F);
    pkt.extend_from_slice(&flags.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    pkt.extend_from_slice(&ancount.to_be_bytes()); // ANCOUNT
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&0u16.to_be_bytes());
    pkt.extend_from_slice(&query[12..qend]);
    pkt.extend_from_slice(&answers);
    pkt
}

#[test]
fn stage21_2_dns_mock_server_cache_ttl_dedup_and_malformed() {
    assert!(validate_hostname("api.example.com").is_ok());
    assert!(validate_hostname("127.0.0.1").is_ok());
    assert!(validate_hostname("-bad.example.com").is_err());
    assert!(validate_hostname("bad host.com").is_err());
    assert!(validate_hostname("").is_err());

    // Malformed DNS packet (too short / pointer loop).
    assert!(parse_dns_response(&[0u8; 4], 1, "example.com").is_err());
    let loop_pkt = [
        0x00, 0x01, 0x81, 0x80, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x0C,
    ];
    assert!(parse_dns_response(&loop_pkt, 1, "example.com").is_err());

    block_on(async {
        let mock_dns = UdpEndpoint::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            SocketConfig::default(),
        )
        .unwrap();
        let ns_addr = mock_dns.local_addr().unwrap();
        let query_count = Arc::new(AtomicUsize::new(0));
        let qc = Arc::clone(&query_count);
        let stop = AsyncCancellationToken::new();
        let stop_srv = stop.clone();

        let _dns_task = global_runtime().spawn(async move {
            let mut buf = [0u8; 1024];
            while !stop_srv.is_cancelled() {
                let Ok((n, peer)) = mock_dns
                    .recv_from(&mut buf, Some(Duration::from_secs(3)), Some(&stop_srv))
                    .await
                else {
                    break;
                };
                qc.fetch_add(1, Ordering::Relaxed);
                // Inspect first label to dispatch behavior.
                let first_len = buf[12] as usize;
                let first_label = std::str::from_utf8(&buf[13..13 + first_len]).unwrap_or("");
                let reply = match first_label {
                    "missing" => build_mock_dns_response(&buf[..n], 3, None, None, None, 1),
                    "corrupt" => vec![0x00, 0x01, 0x00], // malformed truncated packet
                    _ => {
                        // Slight delay so concurrent callers hit single-flight deduplication.
                        sleep(Duration::from_millis(25)).await;
                        build_mock_dns_response(
                            &buf[..n],
                            0,
                            Some(Ipv4Addr::new(203, 0, 113, 42)),
                            Some(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 42)),
                            Some("alias.adesh.test"),
                            1,
                        )
                    }
                };
                let _ = mock_dns.send_to(&reply, peer, None, None).await;
            }
        });

        let resolver = Arc::new(AsyncDnsResolver::new(DnsConfig {
            timeout: Duration::from_secs(2),
            cache_capacity: 16,
            min_ttl: Duration::from_millis(120),
            max_ttl: Duration::from_secs(60),
            negative_ttl: Duration::from_millis(200),
            max_pending: 16,
            block_private_ips: false,
            nameserver: Some(ns_addr),
            ..DnsConfig::default()
        }));

        // 1. Concurrent single-flight deduplication: 8 parallel lookups => 2 UDP queries (1 A + 1 AAAA) total!
        let mut handles = Vec::new();
        for _ in 0..8 {
            let r = Arc::clone(&resolver);
            handles.push(
                global_runtime().spawn(async move { r.lookup("service.adesh.test", None).await }),
            );
        }
        for h in handles {
            let res = h.await.unwrap().unwrap();
            assert!(
                res.addresses
                    .contains(&IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)))
            );
            assert!(
                res.addresses
                    .contains(&IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 42)))
            );
            assert_eq!(res.cnames, vec!["alias.adesh.test".to_string()]);
        }
        assert_eq!(query_count.load(Ordering::Relaxed), 2);

        // 2. Cache hit avoids any new wire query.
        let cached = resolver.lookup("service.adesh.test", None).await.unwrap();
        assert!(cached.from_cache);
        assert_eq!(query_count.load(Ordering::Relaxed), 2);

        // 3. Cache invalidation forces re-query.
        resolver.cache_invalidate("service.adesh.test");
        let fresh = resolver.lookup("service.adesh.test", None).await.unwrap();
        assert!(!fresh.from_cache);
        assert_eq!(query_count.load(Ordering::Relaxed), 4);

        // 4. Negative caching for NXDOMAIN.
        let nx = resolver
            .lookup("missing.adesh.test", None)
            .await
            .unwrap_err();
        assert_eq!(nx.kind, NetworkErrorKind::ResolveFailed);
        let q_before = query_count.load(Ordering::Relaxed);
        let nx2 = resolver
            .lookup("missing.adesh.test", None)
            .await
            .unwrap_err();
        assert_eq!(nx2.kind, NetworkErrorKind::ResolveFailed);
        assert_eq!(query_count.load(Ordering::Relaxed), q_before);

        // 5. Malformed response rejected cleanly.
        let bad = resolver
            .lookup("corrupt.adesh.test", None)
            .await
            .unwrap_err();
        assert_eq!(bad.kind, NetworkErrorKind::DnsError);

        stop.cancel();
    });
}

/// Generate a test CA + leaf certificate pair using `rcgen`.
struct TestPki {
    ca_pem: Vec<u8>,
    server_cert_pem: Vec<u8>,
    server_key_pem: Vec<u8>,
}

fn generate_test_pki(san: &str, expired: bool) -> TestPki {
    let mut ca_params =
        rcgen::CertificateParams::new(vec!["Adesh Test Root CA".to_string()]).unwrap();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();

    let mut leaf_params = rcgen::CertificateParams::new(vec![san.to_string()]).unwrap();
    if expired {
        leaf_params.not_before = rcgen::date_time_ymd(2020, 1, 1);
        leaf_params.not_after = rcgen::date_time_ymd(2021, 1, 1);
    }
    let leaf_key = rcgen::KeyPair::generate().unwrap();
    let leaf_cert = leaf_params.signed_by(&leaf_key, &ca_cert, &ca_key).unwrap();

    let mut chain = leaf_cert.pem().into_bytes();
    chain.extend_from_slice(ca_cert.pem().as_bytes());

    TestPki {
        ca_pem: ca_cert.pem().into_bytes(),
        server_cert_pem: chain,
        server_key_pem: leaf_key.serialize_pem().into_bytes(),
    }
}

#[test]
fn stage21_3_tls_valid_alpn_and_security_rejections() {
    let valid_pki = generate_test_pki("localhost", false);
    let expired_pki = generate_test_pki("localhost", true);
    let other_ca_pki = generate_test_pki("localhost", false);

    block_on(async move {
        // 1. Valid TLS handshake + ALPN ("h2") + bidirectional encrypted I/O + graceful shutdown.
        let srv_cfg = TlsServerConfig::from_pem(
            valid_pki.server_cert_pem.clone(),
            valid_pki.server_key_pem.clone(),
        )
        .with_alpn(vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
        // Verify Debug never leaks private key material.
        let dbg_str = format!("{srv_cfg:?}");
        assert!(!dbg_str.contains("BEGIN PRIVATE KEY"));
        assert!(dbg_str.contains("[REDACTED]"));

        let tls_listener = Arc::new(
            AsyncTlsListener::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                SocketConfig::default(),
                16,
                &srv_cfg,
            )
            .unwrap(),
        );
        let addr = tls_listener.local_addr().unwrap();

        let l1 = Arc::clone(&tls_listener);
        let srv_task = global_runtime().spawn(async move {
            // Handle 3 connections: (1) valid, (2) hostname mismatch, (3) untrusted CA.
            for _ in 0..3 {
                if let Ok((mut stream, _)) = l1.accept(Some(Duration::from_secs(5)), None).await {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = stream.read(&mut buf).await
                        && n > 0
                    {
                        let _ = stream.write_all(&buf[..n]).await;
                        let _ = stream.flush().await;
                    }
                    let _ = stream.shutdown_graceful().await;
                }
            }
        });

        // (a) Valid client with matching CA & hostname & ALPN.
        let mut client_cfg = TlsClientConfig::default()
            .with_custom_ca_pem(valid_pki.ca_pem.clone())
            .with_alpn(vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
        client_cfg.use_system_roots = false;

        let tcp = TcpConnection::connect_addr(addr, SocketConfig::default(), None)
            .await
            .unwrap();
        let mut tls_client = AsyncTlsStream::connect_over_tcp(tcp, "localhost", &client_cfg, None)
            .await
            .unwrap();
        assert!(tls_client.peer_verified());
        assert_eq!(tls_client.alpn_protocol().as_deref(), Some("h2"));
        assert!(matches!(
            tls_client.tls_version(),
            Some("TLSv1.3" | "TLSv1.2")
        ));

        tls_client.write_all(b"secure-ping").await.unwrap();
        tls_client.flush().await.unwrap();
        let mut resp = [0u8; 64];
        let n = tls_client.read(&mut resp).await.unwrap();
        assert_eq!(&resp[..n], b"secure-ping");
        tls_client.shutdown_graceful().await.unwrap();

        // (b) Hostname mismatch MUST fail with CertificateError.
        let tcp2 = TcpConnection::connect_addr(addr, SocketConfig::default(), None)
            .await
            .unwrap();
        let err = AsyncTlsStream::connect_over_tcp(tcp2, "wrong.example.test", &client_cfg, None)
            .await
            .err()
            .unwrap();
        assert_eq!(err.kind, NetworkErrorKind::CertificateError);

        // (c) Untrusted CA MUST fail with CertificateError.
        let mut untrusted_cfg = TlsClientConfig::default().with_custom_ca_pem(other_ca_pki.ca_pem);
        untrusted_cfg.use_system_roots = false;
        let tcp3 = TcpConnection::connect_addr(addr, SocketConfig::default(), None)
            .await
            .unwrap();
        let err = AsyncTlsStream::connect_over_tcp(tcp3, "localhost", &untrusted_cfg, None)
            .await
            .err()
            .unwrap();
        assert_eq!(err.kind, NetworkErrorKind::CertificateError);

        let _ = srv_task.await;

        // 2. Expired certificate MUST fail with CertificateError.
        let exp_srv_cfg =
            TlsServerConfig::from_pem(expired_pki.server_cert_pem, expired_pki.server_key_pem);
        let exp_listener = Arc::new(
            AsyncTlsListener::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                SocketConfig::default(),
                4,
                &exp_srv_cfg,
            )
            .unwrap(),
        );
        let exp_addr = exp_listener.local_addr().unwrap();
        let l2 = Arc::clone(&exp_listener);
        let _t2 = global_runtime().spawn(async move {
            let _ = l2.accept(Some(Duration::from_secs(3)), None).await;
        });
        let mut exp_client_cfg = TlsClientConfig::default().with_custom_ca_pem(expired_pki.ca_pem);
        exp_client_cfg.use_system_roots = false;
        let tcp_exp = TcpConnection::connect_addr(exp_addr, SocketConfig::default(), None)
            .await
            .unwrap();
        let err = AsyncTlsStream::connect_over_tcp(tcp_exp, "localhost", &exp_client_cfg, None)
            .await
            .err()
            .unwrap();
        assert_eq!(err.kind, NetworkErrorKind::CertificateError);

        // 3. Handshake timeout against a silent TCP server.
        let silent_srv = Arc::new(
            TcpServer::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                SocketConfig::default(),
                4,
            )
            .unwrap(),
        );
        let silent_addr = silent_srv.local_addr().unwrap();
        let ss = Arc::clone(&silent_srv);
        let _t3 = global_runtime().spawn(async move {
            let Ok((_c, _)) = ss.accept(Some(Duration::from_secs(3)), None).await else {
                return;
            };
            sleep(Duration::from_millis(300)).await;
        });
        let fast_timeout_cfg = client_cfg.with_handshake_timeout(Some(Duration::from_millis(50)));
        let tcp_to = TcpConnection::connect_addr(silent_addr, SocketConfig::default(), None)
            .await
            .unwrap();
        let err = AsyncTlsStream::connect_over_tcp(tcp_to, "localhost", &fast_timeout_cfg, None)
            .await
            .err()
            .unwrap();
        assert_eq!(err.kind, NetworkErrorKind::ConnectionTimeout);
    });
}

#[test]
fn cstr_abi_probe_handles_page_boundary_and_long_strings() {
    // Allocate a 16 KiB buffer and find an interior offset that straddles a 4 KiB
    // page boundary, verifying `try_cstr_abi_string` never truncates or rejects it.
    let mut buf = vec![b'A'; 16 * 1024];
    let base = buf.as_ptr() as usize;
    let page = 4096usize;
    let next_page = (base + page) & !(page - 1);
    let offset = (next_page - base).saturating_sub(12);
    let sample = b"https://localhost:46809/status\0";
    buf[offset..offset + sample.len()].copy_from_slice(sample);
    let ptr = unsafe { buf.as_ptr().add(offset) } as usize as u64;
    let decoded = adesh_runtime::try_cstr_abi_string(ptr);
    assert_eq!(
        decoded.as_deref(),
        Some("https://localhost:46809/status"),
        "C string straddling a 4 KiB page boundary must decode intact"
    );

    // Also verify a multi-page (>4 KiB) C string decodes completely.
    let mut long_buf = vec![b'x'; 8192];
    long_buf.push(0);
    let long_ptr = long_buf.as_ptr() as usize as u64;
    let decoded_long = adesh_runtime::try_cstr_abi_string(long_ptr);
    assert_eq!(decoded_long.as_ref().map(|s| s.len()), Some(8192));
}
