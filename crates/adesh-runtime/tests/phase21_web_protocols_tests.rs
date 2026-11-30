//! Phase 21.4–21.7 integration, security, and stress tests:
//! HTTP/1.1 client/server, Connection Pooling, HTTP/2 client/server,
//! WebSocket client/server, parser security hardening, and stress/leak checks.

#![cfg(not(target_arch = "wasm32"))]

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use adesh_runtime::async_rt::{AsyncCancellationToken, global_runtime, sleep};
use adesh_runtime::net::{
    ConnectionPool, DEFAULT_INITIAL_WINDOW_SIZE, HpackCodec, Http2Client, Http2ConnectOutcome,
    Http2Frame, Http2Server, HttpClient, HttpClientConfig, HttpHeaders, HttpRequest, HttpResponse,
    HttpRouter, HttpServer, HttpServerConfig, NetworkErrorKind, ParsedUrl, PoolConfig,
    RedirectPolicy, TlsClientConfig, TlsServerConfig, WS_OP_CLOSE, WS_OP_CONTINUATION, WS_OP_TEXT,
    WebSocketConnection, WebSocketReconnector, WebSocketServer, WsConfig, WsMessage,
    compute_websocket_accept, determine_body_framing, global_net_metrics, is_sensitive_header,
    is_valid_close_code, parse_header_lines, parse_request_and_headers, parse_status_and_headers,
    redact_sensitive, validate_percent_encoding,
};

fn generate_local_pki() -> (String, String, String) {
    let mut ca_params = rcgen::CertificateParams::default();
    ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    ca_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "AdeshLang Phase21 Web Test CA");
    let ca_key = rcgen::KeyPair::generate().expect("ca key");
    let ca_cert = ca_params.self_signed(&ca_key).expect("ca cert");

    let mut srv_params =
        rcgen::CertificateParams::new(vec!["localhost".to_string(), "127.0.0.1".to_string()])
            .expect("srv params");
    srv_params
        .distinguished_name
        .push(rcgen::DnType::CommonName, "localhost");
    let srv_key = rcgen::KeyPair::generate().expect("srv key");
    let srv_cert = srv_params
        .signed_by(&srv_key, &ca_cert, &ca_key)
        .expect("srv cert");

    (ca_cert.pem(), srv_cert.pem(), srv_key.serialize_pem())
}

fn loopback_ephemeral() -> SocketAddr {
    "127.0.0.1:0".parse().expect("loopback")
}

fn tls_client_with_ca(ca_pem: &str, alpn: Vec<Vec<u8>>) -> TlsClientConfig {
    let mut cfg = TlsClientConfig::default().with_custom_ca_pem(ca_pem.as_bytes().to_vec());
    cfg.alpn_protocols = alpn;
    cfg
}

fn tls_server_with_alpn(cert_pem: &str, key_pem: &str, alpn: Vec<Vec<u8>>) -> TlsServerConfig {
    let mut cfg =
        TlsServerConfig::from_pem(cert_pem.as_bytes().to_vec(), key_pem.as_bytes().to_vec());
    cfg.alpn_protocols = alpn;
    cfg
}

// =========================================================================
// 1. HTTP/1.1 Parser Security & Unit Tests
// =========================================================================

#[test]
fn test_http1_parser_security_hardening() {
    let parsed = ParsedUrl::parse("https://api.example.com:8443/v1/items?a=1&b=hello%20world#frag")
        .expect("valid URL");
    assert_eq!(parsed.scheme, "https");
    assert_eq!(parsed.host, "api.example.com");
    assert_eq!(parsed.port, 8443);
    assert_eq!(parsed.path, "/v1/items");
    assert_eq!(parsed.query.as_deref(), Some("a=1&b=hello%20world"));
    assert!(validate_percent_encoding("hello%20world%2Ftest").is_ok());

    assert_eq!(
        validate_percent_encoding("bad%2Ghex").unwrap_err().kind,
        NetworkErrorKind::HttpProtocolError
    );
    assert_eq!(
        ParsedUrl::parse("http://example.com/bad\r\nInjected: 1")
            .unwrap_err()
            .kind,
        NetworkErrorKind::HttpProtocolError
    );

    // Smuggling: conflicting Content-Length + Transfer-Encoding rejected
    let raw_smuggle =
        b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n";
    let (_, _, _, _, headers) = parse_request_and_headers(raw_smuggle).expect("header syntax ok");
    let err = determine_body_framing(&headers, true, None, Some("POST")).unwrap_err();
    assert_eq!(err.kind, NetworkErrorKind::HttpProtocolError);

    // Duplicate conflicting Content-Length rejected
    let raw_dup_cl =
        b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\nContent-Length: 10\r\n\r\n";
    let (_, _, _, _, headers) = parse_request_and_headers(raw_dup_cl).expect("header syntax ok");
    assert_eq!(
        determine_body_framing(&headers, true, None, Some("POST"))
            .unwrap_err()
            .kind,
        NetworkErrorKind::HttpProtocolError
    );

    // Whitespace before header colon rejected (RFC 9112 §5.1)
    assert_eq!(
        parse_header_lines(&["Host : example.com"])
            .unwrap_err()
            .kind,
        NetworkErrorKind::HttpProtocolError
    );

    // Obs-fold rejected
    assert_eq!(
        parse_header_lines(&["Host: example.com", " continuation"])
            .unwrap_err()
            .kind,
        NetworkErrorKind::HttpProtocolError
    );

    // Bare LF line ending rejected
    let bare_lf = b"GET / HTTP/1.1\nHost: example.com\n\n";
    assert_eq!(
        parse_request_and_headers(bare_lf).unwrap_err().kind,
        NetworkErrorKind::HttpProtocolError
    );

    // Malformed status line rejected
    assert_eq!(
        parse_status_and_headers(b"HTTP/1.1 ABC OK\r\n\r\n")
            .unwrap_err()
            .kind,
        NetworkErrorKind::HttpProtocolError
    );

    // Sensitive header classification & redaction
    assert!(is_sensitive_header("Authorization"));
    assert!(is_sensitive_header("Cookie"));
    assert!(!is_sensitive_header("Content-Type"));
    let redacted = redact_sensitive("Authorization: Bearer supersecret");
    assert!(!redacted.contains("supersecret"));
}

// =========================================================================
// 2. HTTP/1.1 Client, Server, Routing, Streaming, Redirects & Pooling
// =========================================================================

#[test]
fn test_http1_client_server_full_features_and_pooling() {
    let rt = global_runtime();
    rt.block_on(async {
        let mut router = HttpRouter::new();
        router.route("GET", "/hello/:name", |req| async move {
            let name = req
                .params
                .get("name")
                .map(String::as_str)
                .unwrap_or("world");
            let q = req.query.clone().unwrap_or_default();
            let mut resp = HttpResponse::text(200, format!("hello {name} q={q}"));
            let _ = resp.headers.insert("X-Method", req.method.clone());
            resp
        });
        router.route("POST", "/echo", |req| async move {
            let ct = req
                .headers
                .get("Content-Type")
                .unwrap_or("text/plain")
                .to_string();
            let mut resp = HttpResponse::new(200, req.body);
            let _ = resp.headers.insert("Content-Type", ct);
            let _ = resp.headers.insert("X-Method", req.method);
            resp
        });
        for m in ["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "CUSTOM"] {
            let method_owned = m.to_string();
            router.route(m, "/methods", move |req| {
                let mo = method_owned.clone();
                async move {
                    let mut resp = HttpResponse::text(200, format!("method={}", req.method));
                    let _ = resp.headers.insert("X-Echo-Method", mo);
                    resp
                }
            });
        }
        router.route("GET", "/large", |_req| async move {
            let data: Vec<u8> = (0..(192 * 1024)).map(|i| (i % 251) as u8).collect();
            let mut resp = HttpResponse::new(200, data);
            let _ = resp
                .headers
                .insert("Content-Type", "application/octet-stream");
            resp
        });
        router.route("POST", "/redir-303", |_req| async move {
            let mut resp = HttpResponse::new(303, Vec::new());
            let _ = resp.headers.insert("Location", "/after-303");
            resp
        });
        router.route("GET", "/after-303", |req| async move {
            HttpResponse::text(200, format!("arrived-method={}", req.method))
        });
        router.route("POST", "/redir-307", |_req| async move {
            let mut resp = HttpResponse::new(307, Vec::new());
            let _ = resp.headers.insert("Location", "/after-307");
            resp
        });
        router.route("POST", "/after-307", |req| async move {
            let txt = String::from_utf8_lossy(&req.body).into_owned();
            HttpResponse::text(200, format!("307-body={txt}"))
        });
        router.route("GET", "/redir-loop", |_req| async move {
            let mut resp = HttpResponse::new(302, Vec::new());
            let _ = resp.headers.insert("Location", "/redir-loop");
            resp
        });
        router.route("GET", "/slow", |_req| async move {
            sleep(Duration::from_millis(250)).await;
            HttpResponse::text(200, "too-slow")
        });

        let server = Arc::new(
            HttpServer::bind(loopback_ephemeral(), HttpServerConfig::default(), router)
                .expect("bind http server"),
        );
        let addr = server.local_addr().expect("addr");

        // Second origin server to verify cross-origin Authorization & Cookie stripping
        let mut target_router = HttpRouter::new();
        target_router.route("GET", "/secret-check", |req| async move {
            let has_auth = req.headers.get("Authorization").is_some();
            let has_cookie = req.headers.get("Cookie").is_some();
            HttpResponse::text(200, format!("auth={has_auth},cookie={has_cookie}"))
        });
        let target_server = Arc::new(
            HttpServer::bind(
                loopback_ephemeral(),
                HttpServerConfig::default(),
                target_router,
            )
            .expect("bind target server"),
        );
        let target_addr = target_server.local_addr().expect("target addr");

        let mut origin_router = HttpRouter::new();
        let target_url = format!("http://{target_addr}/secret-check");
        origin_router.route("GET", "/bounce", move |_req| {
            let tu = target_url.clone();
            async move {
                let mut resp = HttpResponse::new(302, Vec::new());
                let _ = resp.headers.insert("Location", tu);
                resp
            }
        });
        let origin_server = Arc::new(
            HttpServer::bind(
                loopback_ephemeral(),
                HttpServerConfig::default(),
                origin_router,
            )
            .expect("bind origin server"),
        );
        let origin_addr = origin_server.local_addr().expect("origin addr");

        let s1 = Arc::clone(&server);
        let srv_task = global_runtime().spawn(async move {
            let _ = s1.run().await;
        });
        let s2 = Arc::clone(&target_server);
        let t_task = global_runtime().spawn(async move {
            let _ = s2.run().await;
        });
        let s3 = Arc::clone(&origin_server);
        let o_task = global_runtime().spawn(async move {
            let _ = s3.run().await;
        });

        let hits_before = global_net_metrics().snapshot().pool_hits;
        let client = HttpClient::new(HttpClientConfig::default());

        // 1. GET with route param + query params
        let req = HttpRequest::new("GET", format!("http://{addr}/hello/adesh"))
            .query("lang", "adesh")
            .query("ver", "21");
        let resp = client.send(req, None).await.expect("GET /hello");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body_text(), "hello adesh q=lang=adesh&ver=21");

        // 2. POST JSON + form
        let json_req = HttpRequest::new("POST", format!("http://{addr}/echo"))
            .json(r#"{"phase":21,"secure":true}"#)
            .expect("json req");
        let json_resp = client.send(json_req, None).await.expect("POST JSON");
        assert_eq!(json_resp.status, 200);
        assert_eq!(json_resp.content_type(), Some("application/json"));
        assert_eq!(json_resp.body_text(), r#"{"phase":21,"secure":true}"#);

        let form_req = HttpRequest::new("POST", format!("http://{addr}/echo"))
            .form(&[("user", "alice"), ("role", "dev ops")])
            .expect("form req");
        let form_resp = client.send(form_req, None).await.expect("POST form");
        assert_eq!(form_resp.body_text(), "user=alice&role=dev%20ops");

        // 3. PUT / PATCH / DELETE / HEAD / OPTIONS / CUSTOM
        for m in ["PUT", "PATCH", "DELETE", "HEAD", "OPTIONS", "CUSTOM"] {
            let r = client
                .send(HttpRequest::new(m, format!("http://{addr}/methods")), None)
                .await
                .unwrap_or_else(|e| panic!("method {m} failed: {e}"));
            assert_eq!(r.status, 200);
            assert_eq!(r.headers.get("X-Echo-Method"), Some(m));
            if m == "HEAD" {
                assert!(r.body.is_empty());
            }
        }

        // 4. Connection pool reuse verified via global metrics!
        let hits_after = global_net_metrics().snapshot().pool_hits;
        assert!(
            hits_after - hits_before >= 5,
            "expected pooled keep-alive reuse (>=5), got {}",
            hits_after - hits_before
        );

        // 5. Streaming download (incremental chunks)
        let mut stream_resp = client
            .send_streaming(
                HttpRequest::new("GET", format!("http://{addr}/large")),
                None,
            )
            .await
            .expect("streaming download");
        assert_eq!(stream_resp.status, 200);
        let mut total = 0usize;
        let mut chunk_count = 0usize;
        while let Some(chunk) = stream_resp
            .next_chunk(16 * 1024, None)
            .await
            .expect("read chunk")
        {
            total += chunk.len();
            chunk_count += 1;
        }
        stream_resp.finish();
        assert_eq!(total, 192 * 1024);
        assert!(chunk_count >= 12);

        // 6. Chunked streaming upload
        let upload_chunks = vec![
            b"chunk-one-".to_vec(),
            b"chunk-two-".to_vec(),
            b"chunk-three".to_vec(),
        ];
        let up_resp = client
            .send_chunked_upload(
                HttpRequest::new("POST", format!("http://{addr}/echo")),
                upload_chunks,
                None,
            )
            .await
            .expect("chunked upload");
        assert_eq!(up_resp.status, 200);
        assert_eq!(up_resp.body_text(), "chunk-one-chunk-two-chunk-three");

        // 7. Redirect 303 changes POST -> GET; 307 preserves POST + body
        let r303 = client
            .send(
                HttpRequest::new("POST", format!("http://{addr}/redir-303"))
                    .body_bytes(b"dropme".to_vec()),
                None,
            )
            .await
            .expect("303 redirect");
        assert_eq!(r303.status, 200);
        assert_eq!(r303.body_text(), "arrived-method=GET");
        assert_eq!(r303.redirect_count, 1);

        let r307 = client
            .send(
                HttpRequest::new("POST", format!("http://{addr}/redir-307"))
                    .body_bytes(b"keepme".to_vec()),
                None,
            )
            .await
            .expect("307 redirect");
        assert_eq!(r307.status, 200);
        assert_eq!(r307.body_text(), "307-body=keepme");

        // 8. Redirect loop fails cleanly with HttpError
        let loop_err = client
            .send(
                HttpRequest::new("GET", format!("http://{addr}/redir-loop")),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(loop_err.kind, NetworkErrorKind::HttpError);

        // 9. Cross-origin redirect strips Authorization & Cookie headers!
        let bounce_req = HttpRequest::new("GET", format!("http://{origin_addr}/bounce"))
            .header("Authorization", "Bearer top-secret-token")
            .expect("auth")
            .header("Cookie", "sid=supersecret")
            .expect("cookie");
        let bounce_resp = client
            .send(bounce_req, None)
            .await
            .expect("cross-origin redirect");
        assert_eq!(bounce_resp.status, 200);
        assert_eq!(bounce_resp.body_text(), "auth=false,cookie=false");

        // 10. Request timeout fires cleanly
        let timeout_req = HttpRequest::new("GET", format!("http://{addr}/slow"))
            .timeout(Duration::from_millis(50));
        let terr = client.send(timeout_req, None).await.unwrap_err();
        assert!(
            matches!(
                terr.kind,
                NetworkErrorKind::ReadTimeout | NetworkErrorKind::ConnectionTimeout
            ),
            "expected timeout, got {terr:?}"
        );

        // 11. Pool cleanup & shutdown
        client.pool().cleanup_expired();
        client.shutdown();
        assert_eq!(client.pool().stats().idle_connections, 0);

        server.initiate_shutdown();
        target_server.initiate_shutdown();
        origin_server.initiate_shutdown();
        let _ = srv_task.await;
        let _ = t_task.await;
        let _ = o_task.await;
    });
}

// =========================================================================
// 3. HTTPS (HTTP/1.1 over TLS) with Local Test CA
// =========================================================================

#[test]
fn test_https_client_and_server() {
    let (ca_pem, srv_cert_pem, srv_key_pem) = generate_local_pki();
    let rt = global_runtime();
    rt.block_on(async {
        let mut router = HttpRouter::new();
        router.route("GET", "/secure", |_req| async move {
            HttpResponse::text(200, "tls-ok")
        });
        let tls_srv = tls_server_with_alpn(&srv_cert_pem, &srv_key_pem, vec![b"http/1.1".to_vec()]);
        let server = Arc::new(
            HttpServer::bind_tls(
                loopback_ephemeral(),
                HttpServerConfig::default(),
                &tls_srv,
                router,
            )
            .expect("bind https server"),
        );
        let port = server.local_addr().expect("addr").port();
        let s = Arc::clone(&server);
        let task = global_runtime().spawn(async move {
            let _ = s.run().await;
        });

        let cfg = HttpClientConfig {
            tls: tls_client_with_ca(&ca_pem, vec![b"http/1.1".to_vec()]),
            redirect_policy: RedirectPolicy::None,
            ..HttpClientConfig::default()
        };
        let client = HttpClient::new(cfg);

        let resp = client
            .send(
                HttpRequest::new("GET", format!("https://localhost:{port}/secure")),
                None,
            )
            .await
            .expect("https GET");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body_text(), "tls-ok");

        // Untrusted default client MUST reject self-signed CA
        let untrusted_client = HttpClient::new(HttpClientConfig::default());
        let err = untrusted_client
            .send(
                HttpRequest::new("GET", format!("https://localhost:{port}/secure")),
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.kind, NetworkErrorKind::CertificateError);

        client.shutdown();
        server.initiate_shutdown();
        let _ = task.await;
    });
}

// =========================================================================
// 4. HTTP/2 Multiplexing, ALPN, Flow Control, Cancellation, Fallback & HPACK
// =========================================================================

#[test]
fn test_http2_hpack_and_frame_validation() {
    let mut enc = HpackCodec::new(4096);
    let mut dec = HpackCodec::new(4096);
    let headers = vec![
        (":method".to_string(), "POST".to_string()),
        (":path".to_string(), "/api/v2/items".to_string()),
        (":scheme".to_string(), "https".to_string()),
        (":authority".to_string(), "localhost:8443".to_string()),
        ("x-custom-token".to_string(), "adesh-h2-value".to_string()),
    ];
    let block = enc.encode(&headers);
    let decoded = dec.decode(&block).expect("hpack decode");
    assert_eq!(decoded, headers);

    assert_eq!(
        dec.decode(&[0x80]).unwrap_err().kind,
        NetworkErrorKind::HttpProtocolError
    );

    let f = Http2Frame::new(0x0, 0x1, 7, b"payload".to_vec());
    let wire = f.encode();
    assert_eq!(wire.len(), 9 + 7);
}

#[test]
fn test_http2_tls_alpn_multiplexing_flow_control_and_cancel() {
    let (ca_pem, srv_cert_pem, srv_key_pem) = generate_local_pki();
    let rt = global_runtime();
    rt.block_on(async {
        let srv_tls = tls_server_with_alpn(
            &srv_cert_pem,
            &srv_key_pem,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()],
        );

        let mut router = HttpRouter::new();
        router.route("POST", "/large", |req| async move {
            let mut body = vec![0u8; 200 * 1024];
            for (i, b) in body.iter_mut().enumerate() {
                *b = (i % 199) as u8;
            }
            let mut resp = HttpResponse::new(200, body);
            let _ = resp.headers.insert("x-req-len", req.body.len().to_string());
            resp
        });
        router.route("GET", "/stream/:id", |req| async move {
            let mut resp = HttpResponse::text(200, format!("h2:{}:{}", req.method, req.path));
            let _ = resp.headers.insert("x-proto", "h2");
            resp
        });
        router.route("GET", "/after-cancel", |req| async move {
            HttpResponse::text(200, format!("h2:{}:{}", req.method, req.path))
        });

        let server = Arc::new(
            Http2Server::bind_tls(loopback_ephemeral(), srv_tls, router).expect("bind h2 server"),
        );
        let addr = server.local_addr().expect("addr");
        let s = Arc::clone(&server);
        let srv_task = global_runtime().spawn(async move {
            let _ = s.run().await;
        });

        let cli_tls = tls_client_with_ca(&ca_pem, vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
        let client = match Http2Client::connect_tls(addr, "localhost", cli_tls, None)
            .await
            .expect("connect h2")
        {
            Http2ConnectOutcome::Http2(c) => Arc::new(c),
            Http2ConnectOutcome::FallbackHttp1(_) => panic!("expected h2 ALPN negotiation"),
        };

        // PING health check
        let pong = client
            .ping(*b"ADESH-H2", Some(Duration::from_secs(5)))
            .await
            .expect("h2 ping");
        assert_eq!(&pong, b"ADESH-H2");

        // Multiplex 20 concurrent streams over the single HTTP/2 connection!
        let mut tasks = Vec::new();
        for i in 0..20 {
            let c = Arc::clone(&client);
            tasks.push(global_runtime().spawn(async move {
                let resp = c
                    .request(
                        "GET",
                        &format!("/stream/{i}"),
                        HttpHeaders::new(),
                        Vec::new(),
                        Some(Duration::from_secs(10)),
                        None,
                    )
                    .await
                    .expect("h2 multiplexed request");
                assert_eq!(resp.status, 200);
                assert_eq!(resp.body_text(), format!("h2:GET:/stream/{i}"));
                assert_eq!(resp.headers.get("x-proto"), Some("h2"));
            }));
        }
        for t in tasks {
            let _ = t.await;
        }

        // Flow-control test: 150 KiB upload + 200 KiB download (> 65,535 window)
        let big_upload = vec![0x5Au8; 150 * 1024];
        assert!(big_upload.len() > DEFAULT_INITIAL_WINDOW_SIZE as usize);
        let big_resp = client
            .request(
                "POST",
                "/large",
                HttpHeaders::new(),
                big_upload,
                Some(Duration::from_secs(10)),
                None,
            )
            .await
            .expect("h2 large flow-controlled request");
        assert_eq!(big_resp.status, 200);
        assert_eq!(big_resp.body.len(), 200 * 1024);
        assert_eq!(
            big_resp.headers.get("x-req-len"),
            Some((150 * 1024).to_string().as_str())
        );

        // Pre-cancelled stream emits clean Cancelled without breaking subsequent streams
        let cancel = AsyncCancellationToken::new();
        cancel.cancel();
        let cerr = client
            .request(
                "GET",
                "/stream/cancelled",
                HttpHeaders::new(),
                Vec::new(),
                Some(Duration::from_secs(5)),
                Some(&cancel),
            )
            .await
            .unwrap_err();
        assert_eq!(cerr.kind, NetworkErrorKind::Cancelled);

        // Subsequent stream still succeeds on the same connection
        let after = client
            .request(
                "GET",
                "/after-cancel",
                HttpHeaders::new(),
                Vec::new(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("stream after cancel");
        assert_eq!(after.body_text(), "h2:GET:/after-cancel");

        client.shutdown().await;
        server.initiate_shutdown();
        let _ = srv_task.await;
    });
}

#[test]
fn test_http2_alpn_fallback_to_http1() {
    let (ca_pem, srv_cert_pem, srv_key_pem) = generate_local_pki();
    let rt = global_runtime();
    rt.block_on(async {
        let mut router = HttpRouter::new();
        router.route("GET", "/v1", |_req| async move {
            HttpResponse::text(200, "http1-fallback")
        });
        let tls_srv = tls_server_with_alpn(&srv_cert_pem, &srv_key_pem, vec![b"http/1.1".to_vec()]);
        let server = Arc::new(
            HttpServer::bind_tls(
                loopback_ephemeral(),
                HttpServerConfig::default(),
                &tls_srv,
                router,
            )
            .expect("bind h1 tls"),
        );
        let addr = server.local_addr().expect("addr");
        let s = Arc::clone(&server);
        let task = global_runtime().spawn(async move {
            let _ = s.run().await;
        });

        let cli_tls = tls_client_with_ca(&ca_pem, vec![b"h2".to_vec(), b"http/1.1".to_vec()]);
        let outcome = Http2Client::connect_tls(addr, "localhost", cli_tls, None)
            .await
            .expect("alpn fallback");
        match outcome {
            Http2ConnectOutcome::FallbackHttp1(_stream) => {}
            Http2ConnectOutcome::Http2(_) => panic!("expected HTTP/1.1 fallback"),
        }

        server.initiate_shutdown();
        let _ = task.await;
    });
}

#[test]
fn test_http2_h2c_prior_knowledge() {
    let rt = global_runtime();
    rt.block_on(async {
        let mut router = HttpRouter::new();
        router.route("GET", "/ping", |req| async move {
            HttpResponse::text(200, format!("h2c:{}", req.path))
        });
        let server =
            Arc::new(Http2Server::bind_h2c(loopback_ephemeral(), router).expect("bind h2c"));
        let addr = server.local_addr().expect("addr");
        let s = Arc::clone(&server);
        let task = global_runtime().spawn(async move {
            let _ = s.run().await;
        });

        let client = Http2Client::connect_h2c(addr, &addr.to_string(), None)
            .await
            .expect("connect h2c");
        let resp = client
            .request(
                "GET",
                "/ping",
                HttpHeaders::new(),
                Vec::new(),
                Some(Duration::from_secs(5)),
                None,
            )
            .await
            .expect("h2c request");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body_text(), "h2c:/ping");

        client.shutdown().await;
        server.initiate_shutdown();
        let _ = task.await;
    });
}

// =========================================================================
// 5. WebSocket (ws://, wss://, Fragmentation, Ping/Pong, Close, Protocol Errors)
// =========================================================================

#[test]
fn test_websocket_rfc6455_unit_checks() {
    assert_eq!(
        compute_websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
    assert!(is_valid_close_code(1000));
    assert!(is_valid_close_code(1001));
    assert!(is_valid_close_code(3000));
    assert!(is_valid_close_code(4999));
    assert!(!is_valid_close_code(999));
    assert!(!is_valid_close_code(1005));
    assert!(!is_valid_close_code(1006));
    assert!(!is_valid_close_code(1015));
    assert!(!is_valid_close_code(5000));
}

#[test]
fn test_websocket_ws_wss_fragmentation_and_multi_client() {
    let (ca_pem, srv_cert_pem, srv_key_pem) = generate_local_pki();
    let rt = global_runtime();
    rt.block_on(async {
        let server = Arc::new(
            WebSocketServer::bind(loopback_ephemeral(), WsConfig::default())
                .expect("bind ws server"),
        );
        let addr = server.local_addr().expect("addr");
        let srv_ref = Arc::clone(&server);

        let srv_task = global_runtime().spawn(async move {
            while let Ok((mut conn, _peer)) = srv_ref.accept(None, None).await {
                drop(global_runtime().spawn(async move {
                    while let Ok(msg) = conn.recv(None).await {
                        match msg {
                            WsMessage::Text(t) => {
                                let _ = conn.send_text(&format!("echo:{t}"), None).await;
                            }
                            WsMessage::Binary(b) => {
                                let _ = conn.send_binary(&b, None).await;
                            }
                            WsMessage::Close(_) => break,
                            _ => {}
                        }
                    }
                }));
            }
        });

        let mut clients = Vec::new();
        for i in 0..4 {
            let url = format!("ws://{addr}/chat");
            clients.push(global_runtime().spawn(async move {
                let mut ws = WebSocketConnection::connect(
                    &url,
                    &HttpHeaders::new(),
                    WsConfig::default(),
                    None,
                )
                .await
                .expect("ws connect");
                ws.send_text(&format!("hi-{i}"), None)
                    .await
                    .expect("send text");
                assert_eq!(
                    ws.recv(None).await.expect("recv text"),
                    WsMessage::Text(format!("echo:hi-{i}"))
                );

                // Binary round-trip
                let bin = vec![0xDE, 0xAD, 0xBE, i as u8];
                ws.send_binary(&bin, None).await.expect("send bin");
                assert_eq!(
                    ws.recv(None).await.expect("recv bin"),
                    WsMessage::Binary(bin)
                );

                // Fragmented 3-frame text message
                ws.send_frame(false, WS_OP_TEXT, b"part1-".to_vec(), None)
                    .await
                    .expect("frag 1");
                ws.send_frame(false, WS_OP_CONTINUATION, b"part2-".to_vec(), None)
                    .await
                    .expect("frag 2");
                ws.send_frame(true, WS_OP_CONTINUATION, b"part3".to_vec(), None)
                    .await
                    .expect("frag 3");
                assert_eq!(
                    ws.recv(None).await.expect("recv frag"),
                    WsMessage::Text("echo:part1-part2-part3".to_string())
                );

                // Ping/Pong
                ws.send_ping(b"ping-payload", None)
                    .await
                    .expect("send ping");
                let pong = ws.recv(None).await.expect("recv pong");
                assert_eq!(pong, WsMessage::Pong(b"ping-payload".to_vec()));

                ws.close(1000, "done", None).await.expect("ws close");
            }));
        }
        for c in clients {
            let _ = c.await;
        }

        // Protocol error: invalid UTF-8 text frame rejected
        {
            let mut ws = WebSocketConnection::connect(
                &format!("ws://{addr}/bad"),
                &HttpHeaders::new(),
                WsConfig::default(),
                None,
            )
            .await
            .expect("ws connect");
            ws.send_frame(true, WS_OP_TEXT, vec![0xFF, 0xFE, 0xFD], None)
                .await
                .expect("send bad utf8");
            let res = ws.recv(None).await;
            assert!(
                res.is_err() || matches!(res, Ok(WsMessage::Close(_))),
                "expected invalid UTF-8 rejection, got {res:?}"
            );
        }

        // Reconnector helper test
        let recon = WebSocketReconnector::new(format!("ws://{addr}/reconn"), WsConfig::default());
        let mut rconn = recon.connect_with_retry(None).await.expect("reconnector");
        rconn.send_text("reconn-ok", None).await.expect("send");
        assert_eq!(
            rconn.recv(None).await.expect("recv"),
            WsMessage::Text("echo:reconn-ok".to_string())
        );
        rconn.close(1000, "bye", None).await.expect("close");

        server.initiate_shutdown();
        let _ = srv_task.await;

        // Secure wss:// over TLS
        let tls_srv = tls_server_with_alpn(&srv_cert_pem, &srv_key_pem, vec![]);
        let wss_server = Arc::new(
            WebSocketServer::bind_tls(loopback_ephemeral(), &tls_srv, WsConfig::default())
                .expect("bind wss"),
        );
        let wss_port = wss_server.local_addr().expect("addr").port();
        let ws_ref = Arc::clone(&wss_server);
        let wss_task = global_runtime().spawn(async move {
            if let Ok((mut conn, _)) = ws_ref.accept(None, None).await
                && let Ok(WsMessage::Text(t)) = conn.recv(None).await
            {
                let _ = conn.send_text(&format!("wss:{t}"), None).await;
            }
        });

        let wss_cfg = WsConfig {
            tls: tls_client_with_ca(&ca_pem, vec![]),
            ..WsConfig::default()
        };
        let mut wss_client = WebSocketConnection::connect(
            &format!("wss://localhost:{wss_port}/ws"),
            &HttpHeaders::new(),
            wss_cfg,
            None,
        )
        .await
        .expect("connect wss");
        wss_client
            .send_text("secure", None)
            .await
            .expect("send wss");
        assert_eq!(
            wss_client.recv(None).await.expect("recv wss"),
            WsMessage::Text("wss:secure".to_string())
        );
        wss_client
            .send_frame(true, WS_OP_CLOSE, 1000u16.to_be_bytes().to_vec(), None)
            .await
            .expect("wss close");

        wss_server.initiate_shutdown();
        let _ = wss_task.await;
    });
}

// =========================================================================
// 6. Stress, Concurrency, Diagnostics & Leak Verification
// =========================================================================

#[test]
fn test_phase21_stress_100_concurrent_requests_and_diagnostics() {
    let rt = global_runtime();
    rt.block_on(async {
        let handled = Arc::new(AtomicUsize::new(0));
        let handled_srv = Arc::clone(&handled);
        let mut router = HttpRouter::new();
        router.route("GET", "/stress/:id", move |req| {
            let h = Arc::clone(&handled_srv);
            async move {
                h.fetch_add(1, Ordering::Relaxed);
                let id = req.params.get("id").map(String::as_str).unwrap_or("0");
                HttpResponse::text(200, format!("ok-{id}"))
            }
        });
        let server = Arc::new(
            HttpServer::bind(loopback_ephemeral(), HttpServerConfig::default(), router)
                .expect("bind stress server"),
        );
        let addr = server.local_addr().expect("addr");
        let s = Arc::clone(&server);
        let srv_task = global_runtime().spawn(async move {
            let _ = s.run().await;
        });

        let mut cfg = HttpClientConfig::default();
        cfg.pool.max_idle_per_host = 16;
        cfg.pool.max_idle_global = 32;
        cfg.pool.max_active_connections = 128;
        let client = Arc::new(HttpClient::new(cfg));

        let mut tasks = Vec::new();
        for i in 0..100 {
            let c = Arc::clone(&client);
            let url = format!("http://{addr}/stress/{i}");
            tasks.push(global_runtime().spawn(async move {
                let r = c
                    .send(HttpRequest::new("GET", url), None)
                    .await
                    .expect("stress request");
                assert_eq!(r.status, 200);
                assert_eq!(r.body_text(), format!("ok-{i}"));
            }));
        }
        for t in tasks {
            let _ = t.await;
        }
        assert_eq!(handled.load(Ordering::Relaxed), 100);

        client.shutdown();
        server.initiate_shutdown();
        let _ = srv_task.await;
        sleep(Duration::from_millis(20)).await;

        let snap = global_net_metrics().snapshot();
        assert!(snap.total_http_requests >= 100);
        assert!(snap.bytes_transmitted > 0);
        assert!(snap.bytes_received > 0);
        assert!(snap.to_json().contains("\"total_http_requests\""));

        let pool = ConnectionPool::new(PoolConfig {
            max_idle_per_host: 2,
            max_idle_global: 4,
            max_active_connections: 8,
            idle_timeout: Duration::from_millis(20),
            max_lifetime: Duration::from_secs(60),
        });
        assert_eq!(pool.stats().active_connections, 0);
        pool.shutdown();
    });
}
