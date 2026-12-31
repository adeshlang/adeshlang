//! Phase 21 — Interpreter Standard Library Bindings for Production Networking:
//! `std:net` (extended), `std:net:dns`, `std:crypto:tls`, `std:http` (HTTP/1.1 + HTTP/2),
//! `std:websocket`, and `std:net:diagnostics`.
//!
//! Backed directly by `adesh_runtime::net::c_abi` so Interpreter, Native JIT, and
//! standalone AOT execute with identical native networking and async semantics.

use crate::parsing::ast::Value;

#[cfg(not(target_arch = "wasm32"))]
use super::phase20_async::{arg_i64, arg_string, insert_fn, tag_int_future, tag_str_future};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn str_arg(args: &[Value], idx: usize) -> u64 {
    adesh_runtime::aot_store_string(arg_string(args, idx))
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
fn handle_to_str(handle: i64) -> Value {
    let s = adesh_runtime::aot_value_as_string(handle as u64).unwrap_or_default();
    Value::Str(s)
}

/// Resolve Phase 21 networking stdlib modules for the Interpreter.
pub fn resolve_phase21_stdlib_module(path: &str) -> Option<Value> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        match path {
            "std:net:dns" | "std::net::dns" => Some(build_dns_namespace()),
            "std:crypto:tls" | "std::crypto::tls" => Some(build_tls_namespace()),
            "std:http" | "std::http" => Some(build_http_namespace()),
            "std:websocket" | "std::websocket" => Some(build_websocket_namespace()),
            "std:atp" | "std::atp" | "std:ATP" => Some(build_atp_namespace()),
            "std:net:diagnostics" | "std::net::diagnostics" => Some(build_diagnostics_namespace()),
            _ => None,
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = path;
        None
    }
}

/// Extend the `std:net` namespace map with Phase 21 TCP/UDP/error APIs.
#[cfg(not(target_arch = "wasm32"))]
pub fn extend_net_namespace(m: &mut crate::utils::collections::ObjectMap<Value>) {
    use adesh_runtime::net::c_abi::*;

    insert_fn(m, &["last_error", "lastError"], |_, _| {
        Ok(handle_to_str(adesh_net_last_error()))
    });
    insert_fn(m, &["clear_error", "clearError"], |_, _| {
        Ok(Value::I64(adesh_net_clear_error()))
    });
    insert_fn(m, &["tcp_connect_addr", "tcpConnectAddr"], |_, args| {
        Ok(tag_int_future(adesh_net_tcp_connect_addr(
            str_arg(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(m, &["tcp_listen_addr", "tcpListenAddr"], |_, args| {
        Ok(Value::I64(adesh_net_tcp_listen_addr(
            str_arg(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(m, &["tcp_server_port", "tcpServerPort"], |_, args| {
        Ok(Value::I64(adesh_net_tcp_server_port(arg_i64(&args, 0))))
    });
    insert_fn(m, &["tcp_accept_timeout", "tcpAcceptTimeout"], |_, args| {
        Ok(tag_int_future(adesh_net_tcp_accept_timeout(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(m, &["tcp_read_timeout", "tcpReadTimeout"], |_, args| {
        Ok(tag_str_future(adesh_net_tcp_read_timeout(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
            arg_i64(&args, 3),
        )))
    });
    insert_fn(m, &["tcp_write_timeout", "tcpWriteTimeout"], |_, args| {
        Ok(tag_int_future(adesh_net_tcp_write_timeout(
            arg_i64(&args, 0),
            str_arg(&args, 1),
            arg_i64(&args, 2),
            arg_i64(&args, 3),
        )))
    });
    insert_fn(m, &["tcp_set_nodelay", "tcpSetNodelay"], |_, args| {
        Ok(Value::I64(adesh_net_tcp_set_nodelay(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(m, &["tcp_peer_addr", "tcpPeerAddr"], |_, args| {
        Ok(handle_to_str(adesh_net_tcp_peer_addr(arg_i64(&args, 0))))
    });
    insert_fn(m, &["tcp_local_addr", "tcpLocalAddr"], |_, args| {
        Ok(handle_to_str(adesh_net_tcp_local_addr(arg_i64(&args, 0))))
    });
    insert_fn(m, &["tcp_shutdown", "tcpShutdown"], |_, args| {
        Ok(tag_int_future(adesh_net_tcp_shutdown(arg_i64(&args, 0))))
    });
    insert_fn(
        m,
        &["tcp_server_shutdown", "tcpServerShutdown"],
        |_, args| Ok(Value::I64(adesh_net_tcp_server_shutdown(arg_i64(&args, 0)))),
    );
    insert_fn(m, &["udp_bind_addr", "udpBindAddr"], |_, args| {
        Ok(Value::I64(adesh_net_udp_bind_addr(str_arg(&args, 0))))
    });
    insert_fn(m, &["udp_ep_port", "udpEpPort"], |_, args| {
        Ok(Value::I64(adesh_net_udp_ep_port(arg_i64(&args, 0))))
    });
    insert_fn(m, &["udp_send_to", "udpSendTo"], |_, args| {
        Ok(tag_int_future(adesh_net_udp_send_to(
            arg_i64(&args, 0),
            str_arg(&args, 1),
            str_arg(&args, 2),
        )))
    });
    insert_fn(m, &["udp_recv_from", "udpRecvFrom"], |_, args| {
        Ok(tag_str_future(adesh_net_udp_recv_from(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(m, &["udp_set_broadcast", "udpSetBroadcast"], |_, args| {
        Ok(Value::I64(adesh_net_udp_set_broadcast(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(m, &["udp_ep_close", "udpEpClose"], |_, args| {
        Ok(Value::I64(adesh_net_udp_ep_close(arg_i64(&args, 0))))
    });
}

#[cfg(target_arch = "wasm32")]
pub fn extend_net_namespace(_m: &mut crate::utils::collections::ObjectMap<Value>) {}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_dns_namespace() -> Value {
    use adesh_runtime::net::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    insert_fn(&mut m, &["lookup"], |_, args| {
        Ok(tag_str_future(adesh_dns_lookup(str_arg(&args, 0))))
    });
    insert_fn(&mut m, &["lookup_timeout", "lookupTimeout"], |_, args| {
        Ok(tag_str_future(adesh_dns_lookup_timeout(
            str_arg(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(&mut m, &["lookup_v4", "lookupV4"], |_, args| {
        Ok(tag_str_future(adesh_dns_lookup_v4(str_arg(&args, 0))))
    });
    insert_fn(&mut m, &["lookup_v6", "lookupV6"], |_, args| {
        Ok(tag_str_future(adesh_dns_lookup_v6(str_arg(&args, 0))))
    });
    insert_fn(
        &mut m,
        &["validate_hostname", "validateHostname"],
        |_, args| Ok(Value::I64(adesh_dns_validate_hostname(str_arg(&args, 0)))),
    );
    insert_fn(&mut m, &["cache_len", "cacheLen"], |_, _| {
        Ok(Value::I64(adesh_dns_cache_len()))
    });
    insert_fn(
        &mut m,
        &["cache_invalidate", "cacheInvalidate"],
        |_, args| Ok(Value::I64(adesh_dns_cache_invalidate(str_arg(&args, 0)))),
    );
    insert_fn(&mut m, &["cache_clear", "cacheClear"], |_, _| {
        Ok(Value::I64(adesh_dns_cache_clear()))
    });
    Value::Object(Arc::new(m))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_tls_namespace() -> Value {
    use adesh_runtime::net::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    insert_fn(&mut m, &["client_config_new", "clientConfigNew"], |_, _| {
        Ok(Value::I64(adesh_tls_client_config_new()))
    });
    insert_fn(
        &mut m,
        &["client_config_add_ca_pem", "clientConfigAddCaPem"],
        |_, args| {
            Ok(Value::I64(adesh_tls_client_config_add_ca_pem(
                arg_i64(&args, 0),
                str_arg(&args, 1),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["client_config_add_ca_file", "clientConfigAddCaFile"],
        |_, args| {
            Ok(Value::I64(adesh_tls_client_config_add_ca_file(
                arg_i64(&args, 0),
                str_arg(&args, 1),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["client_config_set_alpn", "clientConfigSetAlpn"],
        |_, args| {
            Ok(Value::I64(adesh_tls_client_config_set_alpn(
                arg_i64(&args, 0),
                str_arg(&args, 1),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["client_config_set_timeout", "clientConfigSetTimeout"],
        |_, args| {
            Ok(Value::I64(adesh_tls_client_config_set_timeout(
                arg_i64(&args, 0),
                arg_i64(&args, 1),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["client_config_drop", "clientConfigDrop"],
        |_, args| Ok(Value::I64(adesh_tls_client_config_drop(arg_i64(&args, 0)))),
    );
    insert_fn(&mut m, &["connect"], |_, args| {
        Ok(tag_int_future(adesh_tls_connect(
            str_arg(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
            arg_i64(&args, 3),
        )))
    });
    insert_fn(&mut m, &["write"], |_, args| {
        Ok(tag_int_future(adesh_tls_write(
            arg_i64(&args, 0),
            str_arg(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(&mut m, &["read"], |_, args| {
        Ok(tag_str_future(adesh_tls_read(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(&mut m, &["alpn_protocol", "alpnProtocol"], |_, args| {
        Ok(handle_to_str(adesh_tls_alpn_protocol(arg_i64(&args, 0))))
    });
    insert_fn(
        &mut m,
        &["protocol_version", "protocolVersion"],
        |_, args| Ok(handle_to_str(adesh_tls_protocol_version(arg_i64(&args, 0)))),
    );
    insert_fn(&mut m, &["shutdown"], |_, args| {
        Ok(tag_int_future(adesh_tls_shutdown(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["close"], |_, args| {
        Ok(Value::I64(adesh_tls_close(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["listen_pem", "listenPem"], |_, args| {
        Ok(Value::I64(adesh_tls_listen_pem(
            str_arg(&args, 0),
            str_arg(&args, 1),
            str_arg(&args, 2),
            str_arg(&args, 3),
        )))
    });
    insert_fn(&mut m, &["listen_files", "listenFiles"], |_, args| {
        Ok(Value::I64(adesh_tls_listen_files(
            str_arg(&args, 0),
            str_arg(&args, 1),
            str_arg(&args, 2),
            str_arg(&args, 3),
        )))
    });
    insert_fn(&mut m, &["listener_port", "listenerPort"], |_, args| {
        Ok(Value::I64(adesh_tls_listener_port(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["accept"], |_, args| {
        Ok(tag_int_future(adesh_tls_accept(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(&mut m, &["listener_close", "listenerClose"], |_, args| {
        Ok(Value::I64(adesh_tls_listener_close(arg_i64(&args, 0))))
    });
    Value::Object(Arc::new(m))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_http_namespace() -> Value {
    use adesh_runtime::net::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    insert_fn(&mut m, &["client_new", "clientNew"], |_, _| {
        Ok(Value::I64(adesh_http_client_new()))
    });
    insert_fn(
        &mut m,
        &["client_with_ca_pem", "clientWithCaPem"],
        |_, args| Ok(Value::I64(adesh_http_client_with_ca_pem(str_arg(&args, 0)))),
    );
    insert_fn(
        &mut m,
        &["client_with_ca_file", "clientWithCaFile"],
        |_, args| {
            Ok(Value::I64(adesh_http_client_with_ca_file(str_arg(
                &args, 0,
            ))))
        },
    );
    insert_fn(
        &mut m,
        &["client_configured", "clientConfigured"],
        |_, args| {
            Ok(Value::I64(adesh_http_client_configured(
                arg_i64(&args, 0),
                arg_i64(&args, 1),
                arg_i64(&args, 2),
                arg_i64(&args, 3),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["client_pool_idle", "clientPoolIdle"],
        |_, args| Ok(Value::I64(adesh_http_client_pool_idle(arg_i64(&args, 0)))),
    );
    insert_fn(
        &mut m,
        &["client_pool_active", "clientPoolActive"],
        |_, args| Ok(Value::I64(adesh_http_client_pool_active(arg_i64(&args, 0)))),
    );
    insert_fn(
        &mut m,
        &["client_pool_cleanup", "clientPoolCleanup"],
        |_, args| {
            Ok(Value::I64(adesh_http_client_pool_cleanup(arg_i64(
                &args, 0,
            ))))
        },
    );
    insert_fn(&mut m, &["client_close", "clientClose"], |_, args| {
        Ok(Value::I64(adesh_http_client_close(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["request_new", "requestNew"], |_, args| {
        Ok(Value::I64(adesh_http_request_new(
            str_arg(&args, 0),
            str_arg(&args, 1),
        )))
    });
    insert_fn(&mut m, &["request_header", "requestHeader"], |_, args| {
        Ok(Value::I64(adesh_http_request_header(
            arg_i64(&args, 0),
            str_arg(&args, 1),
            str_arg(&args, 2),
        )))
    });
    insert_fn(&mut m, &["request_query", "requestQuery"], |_, args| {
        Ok(Value::I64(adesh_http_request_query(
            arg_i64(&args, 0),
            str_arg(&args, 1),
            str_arg(&args, 2),
        )))
    });
    insert_fn(&mut m, &["request_body", "requestBody"], |_, args| {
        Ok(Value::I64(adesh_http_request_body(
            arg_i64(&args, 0),
            str_arg(&args, 1),
        )))
    });
    insert_fn(&mut m, &["request_json", "requestJson"], |_, args| {
        Ok(Value::I64(adesh_http_request_json(
            arg_i64(&args, 0),
            str_arg(&args, 1),
        )))
    });
    insert_fn(&mut m, &["request_timeout", "requestTimeout"], |_, args| {
        Ok(Value::I64(adesh_http_request_timeout(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(&mut m, &["request_send", "requestSend"], |_, args| {
        Ok(tag_int_future(adesh_http_request_send(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(
        &mut m,
        &["request_send_streaming", "requestSendStreaming"],
        |_, args| {
            Ok(tag_int_future(adesh_http_request_send_streaming(
                arg_i64(&args, 0),
                arg_i64(&args, 1),
                arg_i64(&args, 2),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["request_send_chunked", "requestSendChunked"],
        |_, args| {
            Ok(tag_int_future(adesh_http_request_send_chunked(
                arg_i64(&args, 0),
                arg_i64(&args, 1),
                str_arg(&args, 2),
                arg_i64(&args, 3),
            )))
        },
    );
    insert_fn(&mut m, &["get"], |_, args| {
        Ok(tag_int_future(adesh_http_get(str_arg(&args, 0))))
    });
    insert_fn(&mut m, &["post"], |_, args| {
        Ok(tag_int_future(adesh_http_post(
            str_arg(&args, 0),
            str_arg(&args, 1),
        )))
    });
    insert_fn(&mut m, &["post_json", "postJson"], |_, args| {
        Ok(tag_int_future(adesh_http_post_json(
            str_arg(&args, 0),
            str_arg(&args, 1),
        )))
    });
    insert_fn(&mut m, &["response_status", "responseStatus"], |_, args| {
        Ok(Value::I64(adesh_http_response_status(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["response_body", "responseBody"], |_, args| {
        Ok(handle_to_str(adesh_http_response_body(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["response_header", "responseHeader"], |_, args| {
        Ok(handle_to_str(adesh_http_response_header(
            arg_i64(&args, 0),
            str_arg(&args, 1),
        )))
    });
    insert_fn(
        &mut m,
        &["response_final_url", "responseFinalUrl"],
        |_, args| {
            Ok(handle_to_str(adesh_http_response_final_url(arg_i64(
                &args, 0,
            ))))
        },
    );
    insert_fn(
        &mut m,
        &["response_duration_ms", "responseDurationMs"],
        |_, args| {
            Ok(Value::I64(adesh_http_response_duration_ms(arg_i64(
                &args, 0,
            ))))
        },
    );
    insert_fn(&mut m, &["response_close", "responseClose"], |_, args| {
        Ok(Value::I64(adesh_http_response_close(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["stream_status", "streamStatus"], |_, args| {
        Ok(Value::I64(adesh_http_stream_status(arg_i64(&args, 0))))
    });
    insert_fn(
        &mut m,
        &["stream_read_chunk", "streamReadChunk"],
        |_, args| {
            Ok(tag_str_future(adesh_http_stream_read_chunk(
                arg_i64(&args, 0),
                arg_i64(&args, 1),
                arg_i64(&args, 2),
            )))
        },
    );
    insert_fn(&mut m, &["stream_close", "streamClose"], |_, args| {
        Ok(Value::I64(adesh_http_stream_close(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["server_new", "serverNew"], |_, _| {
        Ok(Value::I64(adesh_http_server_new()))
    });
    insert_fn(
        &mut m,
        &["server_route_text", "serverRouteText"],
        |_, args| {
            Ok(Value::I64(adesh_http_server_route_text(
                arg_i64(&args, 0),
                str_arg(&args, 1),
                arg_i64(&args, 2),
                str_arg(&args, 3),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["server_route_json", "serverRouteJson"],
        |_, args| {
            Ok(Value::I64(adesh_http_server_route_json(
                arg_i64(&args, 0),
                str_arg(&args, 1),
                arg_i64(&args, 2),
                str_arg(&args, 3),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["server_route_echo", "serverRouteEcho"],
        |_, args| {
            Ok(Value::I64(adesh_http_server_route_echo(
                arg_i64(&args, 0),
                str_arg(&args, 1),
                str_arg(&args, 2),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["server_route_delay", "serverRouteDelay"],
        |_, args| {
            Ok(Value::I64(adesh_http_server_route_delay(
                arg_i64(&args, 0),
                str_arg(&args, 1),
                arg_i64(&args, 2),
                str_arg(&args, 3),
            )))
        },
    );
    insert_fn(&mut m, &["server_start", "serverStart"], |_, args| {
        Ok(Value::I64(adesh_http_server_start(
            arg_i64(&args, 0),
            str_arg(&args, 1),
        )))
    });
    insert_fn(
        &mut m,
        &["server_start_tls_files", "serverStartTlsFiles"],
        |_, args| {
            Ok(Value::I64(adesh_http_server_start_tls_files(
                arg_i64(&args, 0),
                str_arg(&args, 1),
                str_arg(&args, 2),
                str_arg(&args, 3),
            )))
        },
    );
    insert_fn(&mut m, &["server_port", "serverPort"], |_, args| {
        Ok(Value::I64(adesh_http_server_port(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["server_shutdown", "serverShutdown"], |_, args| {
        Ok(Value::I64(adesh_http_server_shutdown(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["h2_connect_h2c", "h2ConnectH2c"], |_, args| {
        Ok(tag_int_future(adesh_h2_connect_h2c(
            str_arg(&args, 0),
            str_arg(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(
        &mut m,
        &["h2_connect_tls_file", "h2ConnectTlsFile"],
        |_, args| {
            Ok(tag_int_future(adesh_h2_connect_tls_file(
                str_arg(&args, 0),
                str_arg(&args, 1),
                str_arg(&args, 2),
                arg_i64(&args, 3),
            )))
        },
    );
    insert_fn(&mut m, &["h2_request", "h2Request"], |_, args| {
        Ok(tag_int_future(adesh_h2_request(
            arg_i64(&args, 0),
            str_arg(&args, 1),
            str_arg(&args, 2),
            arg_i64(&args, 3),
        )))
    });
    insert_fn(
        &mut m,
        &["h2_request_cancel", "h2RequestCancel"],
        |_, args| {
            Ok(tag_int_future(adesh_h2_request_cancel(
                arg_i64(&args, 0),
                str_arg(&args, 1),
                str_arg(&args, 2),
                arg_i64(&args, 3),
            )))
        },
    );
    insert_fn(&mut m, &["h2_ping", "h2Ping"], |_, args| {
        Ok(tag_int_future(adesh_h2_ping(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(&mut m, &["h2_close", "h2Close"], |_, args| {
        Ok(Value::I64(adesh_h2_close(arg_i64(&args, 0))))
    });
    insert_fn(
        &mut m,
        &["h2_server_start_h2c", "h2ServerStartH2c"],
        |_, args| {
            Ok(Value::I64(adesh_h2_server_start_h2c(
                arg_i64(&args, 0),
                str_arg(&args, 1),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["h2_server_start_tls_files", "h2ServerStartTlsFiles"],
        |_, args| {
            Ok(Value::I64(adesh_h2_server_start_tls_files(
                arg_i64(&args, 0),
                str_arg(&args, 1),
                str_arg(&args, 2),
                str_arg(&args, 3),
            )))
        },
    );
    insert_fn(&mut m, &["h2_server_port", "h2ServerPort"], |_, args| {
        Ok(Value::I64(adesh_h2_server_port(arg_i64(&args, 0))))
    });
    insert_fn(
        &mut m,
        &["h2_server_shutdown", "h2ServerShutdown"],
        |_, args| Ok(Value::I64(adesh_h2_server_shutdown(arg_i64(&args, 0)))),
    );
    insert_fn(&mut m, &["h3_alpn", "h3Alpn"], |_, _| {
        Ok(handle_to_str(adesh_h3_alpn()))
    });
    insert_fn(
        &mut m,
        &["h3_qpack_static_only", "h3QpackStaticOnly"],
        |_, _| Ok(Value::I64(adesh_h3_qpack_static_only())),
    );
    insert_fn(&mut m, &["h3_request", "h3Request"], |_, args| {
        Ok(tag_int_future(adesh_h3_request(
            str_arg(&args, 0),
            str_arg(&args, 1),
            str_arg(&args, 2),
            arg_i64(&args, 3),
        )))
    });
    insert_fn(
        &mut m,
        &["h3_server_start_tls_files", "h3ServerStartTlsFiles"],
        |_, args| {
            Ok(Value::I64(adesh_h3_server_start_tls_files(
                arg_i64(&args, 0),
                str_arg(&args, 1),
                str_arg(&args, 2),
                str_arg(&args, 3),
            )))
        },
    );
    insert_fn(
        &mut m,
        &["h3_server_start_tls_pem", "h3ServerStartTlsPem"],
        |_, args| {
            Ok(Value::I64(adesh_h3_server_start_tls_pem(
                arg_i64(&args, 0),
                str_arg(&args, 1),
                str_arg(&args, 2),
                str_arg(&args, 3),
            )))
        },
    );
    insert_fn(&mut m, &["h3_server_port", "h3ServerPort"], |_, args| {
        Ok(Value::I64(adesh_h3_server_port(arg_i64(&args, 0))))
    });
    insert_fn(
        &mut m,
        &["h3_server_shutdown", "h3ServerShutdown"],
        |_, args| Ok(Value::I64(adesh_h3_server_shutdown(arg_i64(&args, 0)))),
    );
    Value::Object(Arc::new(m))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_atp_namespace() -> Value {
    use adesh_runtime::net::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    insert_fn(&mut m, &["listen"], |_, args| {
        if args.len() >= 2 {
            Ok(Value::I64(adesh_atp_listen_host_port(
                str_arg(&args, 0),
                arg_i64(&args, 1),
            )))
        } else {
            Ok(Value::I64(adesh_atp_listen(str_arg(&args, 0))))
        }
    });
    insert_fn(
        &mut m,
        &["listen_host_port", "listenHostPort"],
        |_, args| {
            Ok(Value::I64(adesh_atp_listen_host_port(
                str_arg(&args, 0),
                arg_i64(&args, 1),
            )))
        },
    );
    insert_fn(&mut m, &["connect"], |_, args| {
        if args.len() >= 2 {
            Ok(Value::I64(adesh_atp_connect_host_port(
                str_arg(&args, 0),
                arg_i64(&args, 1),
            )))
        } else {
            Ok(Value::I64(adesh_atp_connect(str_arg(&args, 0))))
        }
    });
    insert_fn(
        &mut m,
        &["connect_host_port", "connectHostPort"],
        |_, args| {
            Ok(Value::I64(adesh_atp_connect_host_port(
                str_arg(&args, 0),
                arg_i64(&args, 1),
            )))
        },
    );
    // Keep 1-arg addr forms available under explicit names too.
    insert_fn(&mut m, &["listen_addr", "listenAddr"], |_, args| {
        Ok(Value::I64(adesh_atp_listen(str_arg(&args, 0))))
    });
    insert_fn(&mut m, &["connect_addr", "connectAddr"], |_, args| {
        Ok(Value::I64(adesh_atp_connect(str_arg(&args, 0))))
    });
    insert_fn(&mut m, &["accept"], |_, args| {
        Ok(Value::I64(adesh_atp_accept(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["local_port", "localPort"], |_, args| {
        Ok(Value::I64(adesh_atp_local_port(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["send"], |_, args| {
        let flags = if args.len() >= 3 {
            arg_i64(&args, 2)
        } else {
            -1
        };
        Ok(Value::I64(adesh_atp_send(
            arg_i64(&args, 0),
            str_arg(&args, 1),
            flags,
        )))
    });
    insert_fn(&mut m, &["recv", "receive"], |_, args| {
        Ok(handle_to_str(adesh_atp_recv(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["poll"], |_, args| {
        Ok(tag_str_future(adesh_atp_poll(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(&mut m, &["close"], |_, args| {
        Ok(Value::I64(adesh_atp_close(arg_i64(&args, 0))))
    });
    Value::Object(Arc::new(m))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_websocket_namespace() -> Value {
    use adesh_runtime::net::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    insert_fn(&mut m, &["connect"], |_, args| {
        Ok(tag_int_future(adesh_ws_connect(
            str_arg(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(
        &mut m,
        &["connect_tls_file", "connectTlsFile"],
        |_, args| {
            Ok(tag_int_future(adesh_ws_connect_tls_file(
                str_arg(&args, 0),
                str_arg(&args, 1),
                arg_i64(&args, 2),
                arg_i64(&args, 3),
            )))
        },
    );
    insert_fn(&mut m, &["send_text", "sendText"], |_, args| {
        Ok(tag_int_future(adesh_ws_send_text(
            arg_i64(&args, 0),
            str_arg(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(&mut m, &["send_ping", "sendPing"], |_, args| {
        Ok(tag_int_future(adesh_ws_send_ping(
            arg_i64(&args, 0),
            str_arg(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(&mut m, &["recv_text", "recvText"], |_, args| {
        Ok(tag_str_future(adesh_ws_recv_text(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(&mut m, &["close"], |_, args| {
        Ok(tag_int_future(adesh_ws_close(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
            str_arg(&args, 2),
        )))
    });
    insert_fn(&mut m, &["server_bind", "serverBind"], |_, args| {
        Ok(Value::I64(adesh_ws_server_bind(str_arg(&args, 0))))
    });
    insert_fn(
        &mut m,
        &["server_bind_tls_files", "serverBindTlsFiles"],
        |_, args| {
            Ok(Value::I64(adesh_ws_server_bind_tls_files(
                str_arg(&args, 0),
                str_arg(&args, 1),
                str_arg(&args, 2),
            )))
        },
    );
    insert_fn(&mut m, &["server_port", "serverPort"], |_, args| {
        Ok(Value::I64(adesh_ws_server_port(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["server_accept", "serverAccept"], |_, args| {
        Ok(tag_int_future(adesh_ws_server_accept(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
            arg_i64(&args, 2),
        )))
    });
    insert_fn(&mut m, &["server_shutdown", "serverShutdown"], |_, args| {
        Ok(Value::I64(adesh_ws_server_shutdown(arg_i64(&args, 0))))
    });
    Value::Object(Arc::new(m))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn build_diagnostics_namespace() -> Value {
    use adesh_runtime::net::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    // Thread-local last-error helpers (also on `std:net`) so WASM/WASI
    // programs can read NET-E### codes without importing raw sockets.
    insert_fn(&mut m, &["last_error", "lastError"], |_, _| {
        Ok(handle_to_str(adesh_net_last_error()))
    });
    insert_fn(&mut m, &["clear_error", "clearError"], |_, _| {
        Ok(Value::I64(adesh_net_clear_error()))
    });
    insert_fn(&mut m, &["snapshot_json", "snapshotJson"], |_, _| {
        Ok(handle_to_str(adesh_net_diag_snapshot_json()))
    });
    insert_fn(
        &mut m,
        &["active_connections", "activeConnections"],
        |_, _| Ok(Value::I64(adesh_net_diag_active_connections())),
    );
    insert_fn(&mut m, &["open_tcp", "openTcp"], |_, _| {
        Ok(Value::I64(adesh_net_diag_open_tcp()))
    });
    insert_fn(&mut m, &["total_requests", "totalRequests"], |_, _| {
        Ok(Value::I64(adesh_net_diag_total_requests()))
    });
    insert_fn(&mut m, &["bytes_tx", "bytesTx"], |_, _| {
        Ok(Value::I64(adesh_net_diag_bytes_tx()))
    });
    insert_fn(&mut m, &["bytes_rx", "bytesRx"], |_, _| {
        Ok(Value::I64(adesh_net_diag_bytes_rx()))
    });
    insert_fn(&mut m, &["dns_hits", "dnsHits"], |_, _| {
        Ok(Value::I64(adesh_net_diag_dns_hits()))
    });
    insert_fn(&mut m, &["dns_misses", "dnsMisses"], |_, _| {
        Ok(Value::I64(adesh_net_diag_dns_misses()))
    });
    insert_fn(&mut m, &["pool_hits", "poolHits"], |_, _| {
        Ok(Value::I64(adesh_net_diag_pool_hits()))
    });
    insert_fn(&mut m, &["pool_misses", "poolMisses"], |_, _| {
        Ok(Value::I64(adesh_net_diag_pool_misses()))
    });
    insert_fn(&mut m, &["tls_handshakes", "tlsHandshakes"], |_, _| {
        Ok(Value::I64(adesh_net_diag_tls_handshakes()))
    });
    insert_fn(&mut m, &["active_ws", "activeWs"], |_, _| {
        Ok(Value::I64(adesh_net_diag_active_ws()))
    });
    insert_fn(&mut m, &["errors"], |_, _| {
        Ok(Value::I64(adesh_net_diag_errors()))
    });
    insert_fn(&mut m, &["timeouts"], |_, _| {
        Ok(Value::I64(adesh_net_diag_timeouts()))
    });
    insert_fn(&mut m, &["cancelled"], |_, _| {
        Ok(Value::I64(adesh_net_diag_cancelled()))
    });
    insert_fn(&mut m, &["set_tracing", "setTracing"], |_, args| {
        Ok(Value::I64(adesh_net_diag_set_tracing(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["trace_count", "traceCount"], |_, _| {
        Ok(Value::I64(adesh_net_diag_trace_count()))
    });
    Value::Object(Arc::new(m))
}
