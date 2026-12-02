//! Phase 21 — Real Loopback Performance Benchmarks & Concurrency Stress Tests.
//!
//! Run with:
//! `cargo test -p adesh-runtime --release --test phase21_benchmarks_test -- --nocapture --test-threads=1`

#![cfg(not(target_arch = "wasm32"))]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use adesh_runtime::async_rt::{AsyncCancellationToken, global_runtime, sleep};
use adesh_runtime::net::{
    AsyncDnsResolver, AsyncTlsListener, AsyncTlsStream, Connection, DnsConfig, Http2Client,
    Http2ConnectOutcome, Http2Server, HttpClient, HttpClientConfig, HttpHeaders, HttpRequest,
    HttpResponse, HttpRouter, HttpServer, HttpServerConfig, NetworkErrorKind, SocketConfig,
    TcpConnection, TcpServer, TlsClientConfig, TlsServerConfig, WebSocketConnection,
    WebSocketServer, WsConfig, WsMessage, global_net_metrics,
};

fn make_localhost_pki() -> (String, String, String) {
    let mut ca_params = rcgen::CertificateParams::default();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "AdeshLang Bench CA");
    let ca_key = rcgen::KeyPair::generate().unwrap();
    let ca_cert = ca_params.self_signed(&ca_key).unwrap();

    let mut srv_params =
        rcgen::CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .unwrap();
    srv_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "localhost");
    let srv_key = rcgen::KeyPair::generate().unwrap();
    let srv_cert = srv_params.signed_by(&srv_key, &ca_cert, &ca_key).unwrap();
    (ca_cert.pem(), srv_cert.pem(), srv_key.serialize_pem())
}

#[test]
fn bench_phase21_all_subsystems() {
    global_runtime().block_on(async {
        let (ca_pem, cert_pem, key_pem) = make_localhost_pki();

        // 1. TCP connect + 64-byte echo round-trip latency (50 iterations)
        let tcp_srv = Arc::new(
            TcpServer::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                SocketConfig::default(),
                128,
            )
            .unwrap(),
        );
        let tcp_addr = tcp_srv.local_addr().unwrap();
        let tcp_srv_bg = Arc::clone(&tcp_srv);
        let tcp_accept_task = global_runtime().spawn(async move {
            for _ in 0..50 {
                let Ok((mut conn, _)) = tcp_srv_bg
                    .accept(Some(Duration::from_secs(5)), None)
                    .await
                else {
                    break;
                };
                global_runtime().spawn(async move {
                    let mut buf = [0u8; 64];
                    if let Ok(n) = conn.read_with_cancel(&mut buf, None).await {
                        let _ = conn.write_all_with_cancel(&buf[..n], None).await;
                    }
                    let _ = conn.shutdown_graceful().await;
                });
            }
        });

        let mut tcp_total = Duration::ZERO;
        let payload = [b'X'; 64];
        for _ in 0..50 {
            let t0 = Instant::now();
            let mut c = TcpConnection::connect_addr(tcp_addr, SocketConfig::default(), None)
                .await
                .unwrap();
            c.write_all_with_cancel(&payload, None).await.unwrap();
            let mut resp = [0u8; 64];
            let mut got = 0;
            while got < 64 {
                let n = c.read_with_cancel(&mut resp[got..], None).await.unwrap();
                assert!(n > 0);
                got += n;
            }
            let _ = c.shutdown_graceful().await;
            tcp_total += t0.elapsed();
        }
        let _ = tcp_accept_task.await;
        tcp_srv.initiate_shutdown();
        let tcp_avg_us = tcp_total.as_secs_f64() * 1e6 / 50.0;
        println!("[BENCH] TCP connect+64B echo avg: {tcp_avg_us:.1} us (50 iters)");

        // 2. DNS lookup: cold miss vs warm cache hit (200 iterations)
        let resolver = AsyncDnsResolver::new(DnsConfig::default());
        let t_cold = Instant::now();
        let addrs = resolver.lookup("localhost", None).await.unwrap();
        let dns_cold_us = t_cold.elapsed().as_secs_f64() * 1e6;
        assert!(!addrs.addresses.is_empty());

        let t_warm = Instant::now();
        for _ in 0..200 {
            let cached = resolver.lookup("localhost", None).await.unwrap();
            assert!(!cached.addresses.is_empty());
        }
        let dns_warm_us = t_warm.elapsed().as_secs_f64() * 1e6 / 200.0;
        println!(
            "[BENCH] DNS cold={dns_cold_us:.1} us, warm_cache_avg={dns_warm_us:.2} us (200 iters)"
        );

        // 3. TLS 1.3 handshake latency (25 iterations)
        let tls_srv_cfg =
            TlsServerConfig::from_pem(cert_pem.as_bytes().to_vec(), key_pem.as_bytes().to_vec());
        let tls_listener = Arc::new(
            AsyncTlsListener::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                SocketConfig::default(),
                64,
                &tls_srv_cfg,
            )
            .unwrap(),
        );
        let tls_addr = tls_listener.local_addr().unwrap();
        let tls_bg = Arc::clone(&tls_listener);
        let tls_task = global_runtime().spawn(async move {
            for _ in 0..25 {
                if let Ok((mut s, _)) = tls_bg.accept(Some(Duration::from_secs(5)), None).await {
                    let _ = s.shutdown_graceful().await;
                }
            }
        });
        let mut tls_cli_cfg = TlsClientConfig::default().with_custom_ca_pem(ca_pem.as_bytes().to_vec());
        tls_cli_cfg.use_system_roots = false;

        let mut tls_total = Duration::ZERO;
        for _ in 0..25 {
            let t0 = Instant::now();
            let tcp = TcpConnection::connect_addr(tls_addr, SocketConfig::default(), None)
                .await
                .unwrap();
            let mut s = AsyncTlsStream::connect_over_tcp(tcp, "localhost", &tls_cli_cfg, None)
                .await
                .unwrap();
            let _ = s.shutdown_graceful().await;
            tls_total += t0.elapsed();
        }
        let _ = tls_task.await;
        tls_listener.initiate_shutdown();
        let tls_avg_us = tls_total.as_secs_f64() * 1e6 / 25.0;
        println!("[BENCH] TLS 1.3 handshake+shutdown avg: {tls_avg_us:.1} us (25 iters)");

        // 4. HTTP/1.1 non-pooled vs pooled keep-alive latency (50 requests each)
        let mut router = HttpRouter::new();
        router.route("GET", "/bench", |_req| async move {
            HttpResponse::text(200, "ok-bench")
        });
        let http_srv = Arc::new(
            HttpServer::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                HttpServerConfig::default(),
                router,
            )
            .unwrap(),
        );
        let http_url = format!(
            "http://127.0.0.1:{}/bench",
            http_srv.local_addr().unwrap().port()
        );
        let hs = Arc::clone(&http_srv);
        let http_srv_task = global_runtime().spawn(async move {
            let _ = hs.run().await;
        });

        let no_pool_cfg = HttpClientConfig {
            keep_alive: false,
            ..HttpClientConfig::default()
        };
        let client_no_pool = HttpClient::new(no_pool_cfg);
        let t_np = Instant::now();
        for _ in 0..50 {
            let resp = client_no_pool
                .send(HttpRequest::new("GET", &http_url), None)
                .await
                .unwrap();
            assert_eq!(resp.status, 200);
        }
        let http_np_us = t_np.elapsed().as_secs_f64() * 1e6 / 50.0;

        let client_pooled = HttpClient::new(HttpClientConfig::default());
        let hits_before = global_net_metrics().snapshot().pool_hits;
        // Warm 1 connection in the pool.
        let _ = client_pooled
            .send(HttpRequest::new("GET", &http_url), None)
            .await
            .unwrap();
        let t_p = Instant::now();
        for _ in 0..50 {
            let resp = client_pooled
                .send(HttpRequest::new("GET", &http_url), None)
                .await
                .unwrap();
            assert_eq!(resp.status, 200);
        }
        let http_p_us = t_p.elapsed().as_secs_f64() * 1e6 / 50.0;
        let reuse_hits = global_net_metrics()
            .snapshot()
            .pool_hits
            .saturating_sub(hits_before);
        // Close idle pooled sockets so global active_connections returns to baseline
        // before later bench stages (and before parallel stress tests sample metrics).
        client_pooled.shutdown();
        drop(client_no_pool);
        http_srv.initiate_shutdown();
        let _ = http_srv_task.await;
        sleep(Duration::from_millis(20)).await;
        println!(
            "[BENCH] HTTP/1.1 avg: unpooled={http_np_us:.1} us, pooled={http_p_us:.1} us (reuse_hits={reuse_hits}, speedup={:.2}x)",
            http_np_us / http_p_us.max(1.0)
        );

        // 5. HTTP/2 multiplexed concurrent streams (32 concurrent streams over 1 TLS+ALPN connection)
        let mut h2_router = HttpRouter::new();
        h2_router.route("GET", "/m", |_req| async move {
            HttpResponse::text(200, "h2-ok")
        });
        let mut h2_tls_srv =
            TlsServerConfig::from_pem(cert_pem.as_bytes().to_vec(), key_pem.as_bytes().to_vec());
        h2_tls_srv.alpn_protocols = vec![b"h2".to_vec()];
        let h2_srv = Arc::new(
            Http2Server::bind_tls(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                h2_tls_srv,
                h2_router,
            )
            .unwrap(),
        );
        let h2_addr = h2_srv.local_addr().unwrap();
        let h2s = Arc::clone(&h2_srv);
        let h2_srv_task = global_runtime().spawn(async move {
            let _ = h2s.run().await;
        });
        let mut h2_tls_cli = tls_cli_cfg.clone();
        h2_tls_cli.alpn_protocols = vec![b"h2".to_vec()];
        let h2_cli = match Http2Client::connect_tls(h2_addr, "localhost", h2_tls_cli, None)
            .await
            .unwrap()
        {
            Http2ConnectOutcome::Http2(c) => Arc::new(c),
            Http2ConnectOutcome::FallbackHttp1(_) => panic!("expected h2 ALPN"),
        };
        let t_h2 = Instant::now();
        let mut tasks = Vec::with_capacity(32);
        for _ in 0..32 {
            let c = Arc::clone(&h2_cli);
            tasks.push(global_runtime().spawn(async move {
                let r = c
                    .request(
                        "GET",
                        "/m",
                        HttpHeaders::new(),
                        Vec::new(),
                        Some(Duration::from_secs(10)),
                        None,
                    )
                    .await
                    .unwrap();
                assert_eq!(r.status, 200);
            }));
        }
        for t in tasks {
            let _ = t.await;
        }
        let h2_elapsed = t_h2.elapsed();
        let h2_avg_us = h2_elapsed.as_secs_f64() * 1e6 / 32.0;
        let h2_rps = 32.0 / h2_elapsed.as_secs_f64();
        h2_cli.shutdown().await;
        h2_srv.initiate_shutdown();
        let _ = h2_srv_task.await;
        println!(
            "[BENCH] HTTP/2 32 multiplexed streams: total={:.2} ms, avg/stream={h2_avg_us:.1} us, throughput={h2_rps:.0} req/s",
            h2_elapsed.as_secs_f64() * 1e3
        );

        // 6. WebSocket text echo throughput (200 messages)
        let ws_srv = Arc::new(
            WebSocketServer::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                WsConfig::default(),
            )
            .unwrap(),
        );
        let ws_addr = ws_srv.local_addr().unwrap();
        let ws_srv_bg = Arc::clone(&ws_srv);
        let ws_srv_task = global_runtime().spawn(async move {
            if let Ok((mut conn, _)) = ws_srv_bg
                .accept(Some(Duration::from_secs(5)), None)
                .await
            {
                while let Ok(msg) = conn.recv(None).await {
                    match msg {
                        WsMessage::Text(t) => {
                            let _ = conn.send_text(&t, None).await;
                        }
                        WsMessage::Close(_) => break,
                        _ => {}
                    }
                }
            }
        });
        let ws_url = format!("ws://127.0.0.1:{}/ws", ws_addr.port());
        let mut ws_cli = WebSocketConnection::connect(
            &ws_url,
            &HttpHeaders::new(),
            WsConfig::default(),
            None,
        )
        .await
        .unwrap();
        let t_ws = Instant::now();
        for i in 0..200 {
            ws_cli
                .send_text(&format!("frame-{i:04}"), None)
                .await
                .unwrap();
            let reply = ws_cli.recv(None).await.unwrap();
            assert!(matches!(reply, WsMessage::Text(_)));
        }
        let ws_elapsed = t_ws.elapsed();
        let ws_avg_us = ws_elapsed.as_secs_f64() * 1e6 / 200.0;
        let ws_mps = 200.0 / ws_elapsed.as_secs_f64();
        let _ = ws_cli.close(1000, "done", None).await;
        ws_srv.initiate_shutdown();
        let _ = ws_srv_task.await;
        println!(
            "[BENCH] WebSocket 200 echo frames: total={:.2} ms, avg={ws_avg_us:.1} us, throughput={ws_mps:.0} msg/s",
            ws_elapsed.as_secs_f64() * 1e3
        );
    });
}

#[test]
fn stress_100_concurrent_tcp_and_http_and_cancellation_cleanup() {
    global_runtime().block_on(async {
        let before = global_net_metrics().snapshot();

        // 1. 100 concurrent TCP clients
        let tcp_srv = Arc::new(
            TcpServer::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                SocketConfig::default(),
                256,
            )
            .unwrap(),
        );
        let tcp_addr = tcp_srv.local_addr().unwrap();
        let srv_clone = Arc::clone(&tcp_srv);
        let accept_loop = global_runtime().spawn(async move {
            for _ in 0..100 {
                let Ok((mut conn, _)) = srv_clone
                    .accept(Some(Duration::from_secs(10)), None)
                    .await
                else {
                    break;
                };
                global_runtime().spawn(async move {
                    let mut buf = [0u8; 32];
                    if let Ok(n) = conn.read_with_cancel(&mut buf, None).await {
                        let _ = conn.write_all_with_cancel(&buf[..n], None).await;
                    }
                    let _ = conn.shutdown_graceful().await;
                });
            }
        });

        let mut tcp_tasks = Vec::with_capacity(100);
        for i in 0..100 {
            tcp_tasks.push(global_runtime().spawn(async move {
                let mut c = TcpConnection::connect_addr(tcp_addr, SocketConfig::default(), None)
                    .await
                    .unwrap();
                let msg = format!("c{i:03}");
                c.write_all_with_cancel(msg.as_bytes(), None).await.unwrap();
                let mut buf = [0u8; 16];
                let n = c.read_with_cancel(&mut buf, None).await.unwrap();
                assert_eq!(&buf[..n], msg.as_bytes());
                let _ = c.shutdown_graceful().await;
            }));
        }
        for t in tcp_tasks {
            let _ = t.await;
        }
        let _ = accept_loop.await;
        tcp_srv.initiate_shutdown();

        // 2. 100 concurrent HTTP/1.1 requests through a shared connection pool
        let mut router = HttpRouter::new();
        router.route("GET", "/stress", |_req| async move {
            HttpResponse::text(200, "ok")
        });
        let mut srv_cfg = HttpServerConfig::default();
        srv_cfg.limits.max_open_connections = 256;
        let http_srv = Arc::new(
            HttpServer::bind(
                SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                srv_cfg,
                router,
            )
            .unwrap(),
        );
        let url = format!(
            "http://127.0.0.1:{}/stress",
            http_srv.local_addr().unwrap().port()
        );
        let hs = Arc::clone(&http_srv);
        let http_srv_task = global_runtime().spawn(async move {
            let _ = hs.run().await;
        });
        let client = Arc::new(HttpClient::new(HttpClientConfig::default()));

        let mut http_tasks = Vec::with_capacity(100);
        for _ in 0..100 {
            let cli = Arc::clone(&client);
            let u = url.clone();
            http_tasks.push(global_runtime().spawn(async move {
                let resp = cli.send(HttpRequest::new("GET", u), None).await.unwrap();
                assert_eq!(resp.status, 200);
                assert_eq!(resp.body_text(), "ok");
            }));
        }
        for t in http_tasks {
            let _ = t.await;
        }

        // 3. Repeated cancellation during requests (20 iterations)
        for _ in 0..20 {
            let tok = AsyncCancellationToken::new();
            tok.cancel();
            let err = client
                .send(HttpRequest::new("GET", &url), Some(&tok))
                .await
                .err()
                .unwrap();
            assert_eq!(err.kind, NetworkErrorKind::Cancelled);
        }

        client.shutdown();
        drop(client);
        http_srv.initiate_shutdown();
        let _ = http_srv_task.await;
        // Allow fire-and-forget keep-alive handlers to observe FIN / shutdown and Drop.
        sleep(Duration::from_millis(100)).await;

        let after = global_net_metrics().snapshot();
        println!(
            "[STRESS] 100 TCP + 100 HTTP + 20 cancelled OK | active_conns before={} after={} | total_http_requests_delta={}",
            before.active_connections,
            after.active_connections,
            after
                .total_http_requests
                .saturating_sub(before.total_http_requests)
        );
        assert!(
            after.active_connections <= before.active_connections + 2,
            "connection leak detected: before={}, after={}",
            before.active_connections,
            after.active_connections
        );
    });
}
