//! Shared Networking & URL Bridge for Cranelift, Tiered, and Adaptive JITs
//!
//! Routes module imports (`Net`, `DNS`, `TLS`, `HTTP`, `WebSocket`, `URL`, and
//! `std:net`, `std:net:dns`, `std:net:diagnostics`, `std:crypto:tls`, `std:http`,
//! `std:websocket`, `std:url`), OOP constructors (`__new_net_class`), callable
//! module/class objects (`__net_callable`), and method dispatch (`__call_method`)
//! directly to the single production-grade engine in `adesh_runtime::net::obj_bridge`
//! (and `adesh_runtime::net::c_abi` for async `std:*` futures).

use super::RuntimeValue;
use super::promises::PROMISE_RUNTIME;

#[inline]
pub fn adesh_rv_to_core_rv(v: &adesh_runtime::RuntimeValue) -> RuntimeValue {
    match v {
        adesh_runtime::RuntimeValue::Int(n) => RuntimeValue::Int(*n),
        adesh_runtime::RuntimeValue::Float(f) => RuntimeValue::Float(*f),
        adesh_runtime::RuntimeValue::Bool(b) => RuntimeValue::Bool(*b),
        adesh_runtime::RuntimeValue::Char(c) => RuntimeValue::Char(*c),
        adesh_runtime::RuntimeValue::String(s) => RuntimeValue::String(s.clone()),
        adesh_runtime::RuntimeValue::Array(arr) => {
            RuntimeValue::Array(arr.iter().map(adesh_rv_to_core_rv).collect())
        }
        adesh_runtime::RuntimeValue::Set(arr) => {
            RuntimeValue::Set(arr.iter().map(adesh_rv_to_core_rv).collect())
        }
        adesh_runtime::RuntimeValue::Tuple(arr) => {
            RuntimeValue::Tuple(arr.iter().map(adesh_rv_to_core_rv).collect())
        }
        adesh_runtime::RuntimeValue::Object(map) => {
            let mut out = crate::utils::collections::ObjectMap::default();
            for (k, val) in map {
                out.insert(k.to_string(), adesh_rv_to_core_rv(val));
            }
            RuntimeValue::Object(out)
        }
        adesh_runtime::RuntimeValue::Function(fp) => RuntimeValue::Int(*fp as i64),
        adesh_runtime::RuntimeValue::Closure(closure) => {
            RuntimeValue::Int(closure.address() as i64)
        }
        adesh_runtime::RuntimeValue::U8(n) => RuntimeValue::U8(*n),
        adesh_runtime::RuntimeValue::U16(n) => RuntimeValue::U16(*n),
        adesh_runtime::RuntimeValue::U32(n) => RuntimeValue::U32(*n),
        adesh_runtime::RuntimeValue::U64(n) => RuntimeValue::U64(*n),
        adesh_runtime::RuntimeValue::I8(n) => RuntimeValue::I8(*n),
        adesh_runtime::RuntimeValue::I16(n) => RuntimeValue::I16(*n),
        adesh_runtime::RuntimeValue::I32(n) => RuntimeValue::I32(*n),
        adesh_runtime::RuntimeValue::I64(n) => RuntimeValue::I64(*n),
        adesh_runtime::RuntimeValue::F32(n) => RuntimeValue::F32(*n),
        adesh_runtime::RuntimeValue::F64(n) => RuntimeValue::F64(*n),
        _ => RuntimeValue::Null,
    }
}

#[inline]
pub fn core_rv_to_adesh_rv(v: &RuntimeValue) -> adesh_runtime::RuntimeValue {
    match v {
        RuntimeValue::Int(n) => adesh_runtime::RuntimeValue::Int(*n),
        RuntimeValue::Float(f) => adesh_runtime::RuntimeValue::Float(*f),
        RuntimeValue::Bool(b) => adesh_runtime::RuntimeValue::Bool(*b),
        RuntimeValue::Char(c) => adesh_runtime::RuntimeValue::Char(*c),
        RuntimeValue::String(s) => adesh_runtime::RuntimeValue::String(s.clone()),
        RuntimeValue::Array(arr)
        | RuntimeValue::RawArray(_, arr)
        | RuntimeValue::DynArray { data: arr, .. } => {
            adesh_runtime::RuntimeValue::Array(arr.iter().map(core_rv_to_adesh_rv).collect())
        }
        RuntimeValue::Set(arr) => {
            adesh_runtime::RuntimeValue::Set(arr.iter().map(core_rv_to_adesh_rv).collect())
        }
        RuntimeValue::Tuple(arr) => {
            adesh_runtime::RuntimeValue::Tuple(arr.iter().map(core_rv_to_adesh_rv).collect())
        }
        RuntimeValue::Object(map) => {
            let mut out = std::collections::BTreeMap::new();
            for (k, val) in map {
                out.insert(k.clone(), core_rv_to_adesh_rv(val));
            }
            adesh_runtime::RuntimeValue::Object(out.into())
        }
        RuntimeValue::Instance(inst) => match inst.read() {
            RuntimeValue::Object(map) => {
                let mut out = std::collections::BTreeMap::new();
                for (k, val) in map {
                    out.insert(k.clone(), core_rv_to_adesh_rv(&val));
                }
                adesh_runtime::RuntimeValue::Object(out.into())
            }
            other => core_rv_to_adesh_rv(&other),
        },
        RuntimeValue::U8(n) => adesh_runtime::RuntimeValue::U8(*n),
        RuntimeValue::U16(n) => adesh_runtime::RuntimeValue::U16(*n),
        RuntimeValue::U32(n) => adesh_runtime::RuntimeValue::U32(*n),
        RuntimeValue::U64(n) => adesh_runtime::RuntimeValue::U64(*n),
        RuntimeValue::I8(n) => adesh_runtime::RuntimeValue::I8(*n),
        RuntimeValue::I16(n) => adesh_runtime::RuntimeValue::I16(*n),
        RuntimeValue::I32(n) => adesh_runtime::RuntimeValue::I32(*n),
        RuntimeValue::I64(n) => adesh_runtime::RuntimeValue::I64(*n),
        RuntimeValue::F32(n) => adesh_runtime::RuntimeValue::F32(*n),
        RuntimeValue::F64(n) => adesh_runtime::RuntimeValue::F64(*n),
        RuntimeValue::Function(_) => {
            // Cranelift method dispatch replaces JIT closures with tagged
            // callback ids before this conversion. A leftover function value
            // has no runtime entry point.
            adesh_runtime::RuntimeValue::Null
        }
        _ => adesh_runtime::RuntimeValue::Null,
    }
}

#[inline]
pub fn is_net_or_url_module_path(path: &str) -> bool {
    matches!(
        path,
        "Net"
            | "net"
            | "std:net"
            | "std::net"
            | "std:Net"
            | "DNS"
            | "dns"
            | "std:dns"
            | "std:DNS"
            | "std:net:dns"
            | "std::net::dns"
            | "TLS"
            | "tls"
            | "std:tls"
            | "std:TLS"
            | "std:crypto:tls"
            | "std::crypto::tls"
            | "HTTP"
            | "Http"
            | "http"
            | "std:http"
            | "std::http"
            | "std:HTTP"
            | "WebSocket"
            | "websocket"
            | "std:websocket"
            | "std::websocket"
            | "std:WebSocket"
            | "URL"
            | "Url"
            | "url"
            | "std:url"
            | "std::url"
            | "std:URL"
            | "std:net:diagnostics"
            | "std::net::diagnostics"
            | "ATP"
            | "atp"
            | "std:atp"
            | "std::atp"
            | "std:ATP"
    )
}

pub fn try_load_net_module(path: &str) -> Option<RuntimeValue> {
    if !is_net_or_url_module_path(path) {
        return None;
    }
    let is_std_async = path.starts_with("std:") || path.starts_with("std::");
    let low = path.to_ascii_lowercase();
    let adesh_mod = if low == "net" || low == "std:net" || low == "std::net" {
        adesh_runtime::net::obj_bridge::build_net_module()
    } else if low == "dns" || low == "std:dns" || low == "std:net:dns" || low == "std::net::dns" {
        adesh_runtime::net::obj_bridge::build_dns_module()
    } else if low == "tls"
        || low == "std:tls"
        || low == "std:crypto:tls"
        || low == "std::crypto::tls"
    {
        adesh_runtime::net::obj_bridge::build_tls_module()
    } else if low == "http" || low == "std:http" || low == "std::http" {
        adesh_runtime::net::obj_bridge::build_http_module()
    } else if low == "websocket" || low == "std:websocket" || low == "std::websocket" {
        adesh_runtime::net::obj_bridge::build_ws_module()
    } else if low == "url" || low == "std:url" || low == "std::url" {
        adesh_runtime::net::obj_bridge::build_url_module()
    } else if low == "atp" || low == "std:atp" || low == "std::atp" {
        adesh_runtime::net::obj_bridge::build_atp_module()
    } else if low == "std:net:diagnostics" || low == "std::net::diagnostics" {
        let mut m = std::collections::BTreeMap::new();
        m.insert(
            "__net_module".to_string(),
            adesh_runtime::RuntimeValue::String("Diagnostics".to_string()),
        );
        adesh_runtime::RuntimeValue::Object(m.into())
    } else {
        return None;
    };

    let mut rv = adesh_rv_to_core_rv(&adesh_mod);
    if is_std_async && let RuntimeValue::Object(ref mut map) = rv {
        map.insert("__net_std_async".into(), RuntimeValue::Bool(true));
    }
    Some(rv)
}

pub fn resolve_net_import(alias: &str, path: &str) -> Option<RuntimeValue> {
    let mod_val = try_load_net_module(path)?;
    if let RuntimeValue::Object(ref map) = mod_val {
        let bare_path = path.trim_start_matches("std::").trim_start_matches("std:");
        if alias != path
            && !alias.starts_with("__import_")
            && !alias.eq_ignore_ascii_case(bare_path)
            && let Some(member) = map.get(alias)
        {
            return Some(member.clone());
        }
    }
    Some(mod_val)
}

pub fn is_net_or_url_class_name(cls_name: &str) -> bool {
    matches!(
        cls_name,
        "URL"
            | "URL.URL"
            | "URLBuilder"
            | "URL.URLBuilder"
            | "URLPattern"
            | "URL.URLPattern"
            | "URLTemplate"
            | "URL.URLTemplate"
            | "URLSecurityPolicy"
            | "URL.URLSecurityPolicy"
            | "DataURL"
            | "URL.DataURL"
            | "URLView"
            | "URL.URLView"
            | "URLSearchParams"
            | "URL.URLSearchParams"
            | "IPAddress"
            | "Net.IPAddress"
            | "CidrBlock"
            | "Net.CidrBlock"
            | "SocketAddress"
            | "Net.SocketAddress"
            | "NetworkPolicy"
            | "Net.NetworkPolicy"
            | "TcpListener"
            | "Net.TcpListener"
            | "TcpStream"
            | "Net.TcpStream"
            | "UdpSocket"
            | "Net.UdpSocket"
            | "SecurityPolicy"
            | "TLS.SecurityPolicy"
            | "TrustStore"
            | "TLS.TrustStore"
            | "HttpClient"
            | "HTTP.Client"
            | "HTTP.HttpClient"
            | "ClientBuilder"
            | "AsyncClient"
            | "AsyncClientBuilder"
            | "HTTP.ClientBuilder"
            | "HttpRouter"
            | "Router"
            | "HTTP.Router"
            | "HTTP.HttpRouter"
            | "HttpServer"
            | "HTTP.Server"
            | "HTTP.HttpServer"
            | "TestClient"
            | "HTTP.TestClient"
            | "MockClient"
            | "HTTP.MockClient"
            | "CookieJar"
            | "HTTP.CookieJar"
            | "ResponseCache"
            | "HTTP.ResponseCache"
            | "RateLimiter"
            | "HTTP.RateLimiter"
            | "CircuitBreaker"
            | "HTTP.CircuitBreaker"
            | "LoadBalancer"
            | "HTTP.LoadBalancer"
            | "WebSocketServer"
            | "WebSocket.Server"
            | "WebSocket.WebSocketServer"
            | "WebSocketConnection"
            | "WebSocket.WebSocketConnection"
            | "ClientConfig"
            | "WebSocket.ClientConfig"
            | "ServerConfig"
            | "WebSocket.ServerConfig"
            | "RoomRegistry"
            | "WebSocket.RoomRegistry"
    )
}

pub(crate) fn runtime_new_net_class(args: &[RuntimeValue]) -> RuntimeValue {
    if args.is_empty() {
        return RuntimeValue::Null;
    }
    let cls_name = args[0].as_string();
    let adesh_args: Vec<adesh_runtime::RuntimeValue> =
        args[1..].iter().map(core_rv_to_adesh_rv).collect();
    match adesh_runtime::net::obj_bridge::construct_named_class(&cls_name, &adesh_args) {
        Some(rv) => adesh_rv_to_core_rv(&rv),
        None => RuntimeValue::Null,
    }
}

pub fn try_invoke_net_callable(
    target: &RuntimeValue,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    let RuntimeValue::Object(map) = target else {
        return None;
    };
    let cname = map
        .get("__net_callable")
        .and_then(|v| match v {
            RuntimeValue::String(s) => Some(s.as_str()),
            _ => None,
        })
        .or_else(|| {
            map.get("__net_module").and_then(|v| match v {
                RuntimeValue::String(s) if s == "URL" => Some("URL.parse"),
                _ => None,
            })
        })?;
    let adesh_args: Vec<adesh_runtime::RuntimeValue> =
        args.iter().map(core_rv_to_adesh_rv).collect();
    let out = adesh_runtime::net::obj_bridge::invoke_named_callable(cname, &adesh_args);
    Some(adesh_rv_to_core_rv(&out))
}

fn spawn_cabi_int_future(f: impl FnOnce() -> i64 + Send + 'static) -> RuntimeValue {
    let pid = PROMISE_RUNTIME.create_promise();
    std::thread::spawn(move || {
        let fut_handle = f();
        let val = if fut_handle > 0 {
            let res = adesh_runtime::async_rt::adesh_async_block_on(fut_handle);
            RuntimeValue::Int(res)
        } else {
            RuntimeValue::Int(fut_handle)
        };
        PROMISE_RUNTIME.fulfill_value(pid, val);
    });
    RuntimeValue::Promise(pid)
}

fn spawn_cabi_str_future(f: impl FnOnce() -> i64 + Send + 'static) -> RuntimeValue {
    let pid = PROMISE_RUNTIME.create_promise();
    std::thread::spawn(move || {
        let fut_handle = f();
        let val = if fut_handle > 0 {
            let h = adesh_runtime::async_rt::adesh_async_block_on(fut_handle);
            let s = adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default();
            RuntimeValue::String(s)
        } else {
            RuntimeValue::String(String::new())
        };
        PROMISE_RUNTIME.fulfill_value(pid, val);
    });
    RuntimeValue::Promise(pid)
}

#[inline]
fn arg_str(args: &[RuntimeValue], idx: usize) -> String {
    args.get(idx).map(|v| v.as_string()).unwrap_or_default()
}

#[inline]
fn arg_i64(args: &[RuntimeValue], idx: usize) -> i64 {
    args.get(idx).and_then(|v| v.as_int()).unwrap_or(0)
}

fn try_dispatch_std_async_net(
    mod_name: &str,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    use adesh_runtime::async_rt::c_abi as async_cabi;
    use adesh_runtime::net::c_abi::*;
    let mk_s = |s: String| adesh_runtime::aot_store_string(s);
    match (mod_name, method) {
        ("Net", "last_error" | "lastError") => {
            let h = adesh_net_last_error();
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("Net", "clear_error" | "clearError") => Some(RuntimeValue::Int(adesh_net_clear_error())),
        ("Net", "interfaces_json" | "interfacesJson") => {
            let h = adesh_net_interfaces_json();
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("Net", "tcp_connect" | "tcpConnect") => {
            let host = arg_str(args, 0);
            let port = arg_i64(args, 1);
            let timeout = arg_i64(args, 2);
            let addr = format!("{host}:{port}");
            Some(spawn_cabi_int_future(move || {
                adesh_net_tcp_connect_addr(mk_s(addr), timeout)
            }))
        }
        ("Net", "tcp_connect_addr" | "tcpConnectAddr") => {
            let addr = arg_str(args, 0);
            let timeout = arg_i64(args, 1);
            Some(spawn_cabi_int_future(move || {
                adesh_net_tcp_connect_addr(mk_s(addr), timeout)
            }))
        }
        ("Net", "tcp_connect_loopback" | "tcpConnectLoopback") => {
            let port = arg_i64(args, 0);
            Some(spawn_cabi_int_future(move || {
                async_cabi::adesh_async_tcp_connect_loopback(port)
            }))
        }
        ("Net", "tcp_listen" | "tcpListen") => {
            let addr = format!("{}:{}", arg_str(args, 0), arg_i64(args, 1));
            Some(RuntimeValue::Int(adesh_net_tcp_listen_addr(
                mk_s(addr),
                arg_i64(args, 2),
                0,
            )))
        }
        ("Net", "tcp_listen_port" | "tcpListenPort") => Some(RuntimeValue::Int(
            async_cabi::adesh_async_tcp_listen_port(arg_i64(args, 0)),
        )),
        ("Net", "tcp_listen_addr" | "tcpListenAddr") => Some(RuntimeValue::Int(
            adesh_net_tcp_listen_addr(mk_s(arg_str(args, 0)), arg_i64(args, 1), arg_i64(args, 2)),
        )),
        ("Net", "tcp_server_port" | "tcpServerPort") => Some(RuntimeValue::Int(
            adesh_net_tcp_server_port(arg_i64(args, 0)),
        )),
        ("Net", "tcp_local_port" | "tcpLocalPort") => Some(RuntimeValue::Int(
            async_cabi::adesh_async_tcp_local_port(arg_i64(args, 0)),
        )),
        ("Net", "tcp_accept" | "tcpAccept") => {
            let srv = arg_i64(args, 0);
            Some(spawn_cabi_int_future(move || {
                adesh_net_tcp_accept_timeout(srv, 0, 0)
            }))
        }
        ("Net", "tcp_accept_timeout" | "tcpAcceptTimeout") => {
            let srv = arg_i64(args, 0);
            let timeout = arg_i64(args, 1);
            let cancel = arg_i64(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_net_tcp_accept_timeout(srv, timeout, cancel)
            }))
        }
        ("Net", "tcp_write" | "tcpWrite" | "tcp_write_str" | "tcpWriteStr") => {
            let s = arg_i64(args, 0);
            let data = arg_str(args, 1);
            Some(spawn_cabi_int_future(move || {
                adesh_net_tcp_write_timeout(s, mk_s(data), 0, 0)
            }))
        }
        ("Net", "tcp_write_timeout" | "tcpWriteTimeout") => {
            let s = arg_i64(args, 0);
            let data = arg_str(args, 1);
            let timeout = arg_i64(args, 2);
            let cancel = arg_i64(args, 3);
            Some(spawn_cabi_int_future(move || {
                adesh_net_tcp_write_timeout(s, mk_s(data), timeout, cancel)
            }))
        }
        ("Net", "tcp_read" | "tcpRead" | "tcp_read_str" | "tcpReadStr") => {
            let s = arg_i64(args, 0);
            let max_bytes = arg_i64(args, 1);
            Some(spawn_cabi_str_future(move || {
                adesh_net_tcp_read_timeout(s, max_bytes, 0, 0)
            }))
        }
        ("Net", "tcp_read_timeout" | "tcpReadTimeout") => {
            let s = arg_i64(args, 0);
            let max_bytes = arg_i64(args, 1);
            let timeout = arg_i64(args, 2);
            let cancel = arg_i64(args, 3);
            Some(spawn_cabi_str_future(move || {
                adesh_net_tcp_read_timeout(s, max_bytes, timeout, cancel)
            }))
        }
        ("Net", "tcp_set_nodelay" | "tcpSetNodelay") => Some(RuntimeValue::Int(
            adesh_net_tcp_set_nodelay(arg_i64(args, 0), arg_i64(args, 1)),
        )),
        ("Net", "tcp_peer_addr" | "tcpPeerAddr") => {
            let h = adesh_net_tcp_peer_addr(arg_i64(args, 0));
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("Net", "tcp_local_addr" | "tcpLocalAddr") => {
            let h = adesh_net_tcp_local_addr(arg_i64(args, 0));
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("Net", "tcp_shutdown" | "tcpShutdown") => {
            let s = arg_i64(args, 0);
            Some(spawn_cabi_int_future(move || adesh_net_tcp_shutdown(s)))
        }
        ("Net", "tcp_close" | "tcpClose") => Some(RuntimeValue::Int(
            async_cabi::adesh_async_tcp_close(arg_i64(args, 0)),
        )),
        (
            "Net",
            "tcp_server_close" | "tcpServerClose" | "tcp_server_shutdown" | "tcpServerShutdown",
        ) => Some(RuntimeValue::Int(adesh_net_tcp_server_shutdown(arg_i64(
            args, 0,
        )))),
        ("Net", "udp_bind" | "udpBind") => {
            let addr = if args.len() >= 2 {
                format!("{}:{}", arg_str(args, 0), arg_i64(args, 1))
            } else {
                arg_str(args, 0)
            };
            Some(RuntimeValue::Int(adesh_net_udp_bind_addr(mk_s(addr))))
        }
        ("Net", "udp_bind_addr" | "udpBindAddr") => Some(RuntimeValue::Int(
            adesh_net_udp_bind_addr(mk_s(arg_str(args, 0))),
        )),
        ("Net", "udp_bind_loopback" | "udpBindLoopback") => Some(RuntimeValue::Int(
            async_cabi::adesh_async_udp_bind_loopback(arg_i64(args, 0)),
        )),
        ("Net", "udp_port" | "udpPort" | "udp_ep_port" | "udpEpPort") => {
            Some(RuntimeValue::Int(adesh_net_udp_ep_port(arg_i64(args, 0))))
        }
        ("Net", "udp_local_port" | "udpLocalPort") => Some(RuntimeValue::Int(
            async_cabi::adesh_async_udp_local_port(arg_i64(args, 0)),
        )),
        ("Net", "udp_send_to" | "udpSendTo") => {
            let u = arg_i64(args, 0);
            let addr = arg_str(args, 1);
            let data = arg_str(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_net_udp_send_to(u, mk_s(addr), mk_s(data))
            }))
        }
        ("Net", "udp_recv_from" | "udpRecvFrom") => {
            let u = arg_i64(args, 0);
            let max_bytes = arg_i64(args, 1);
            let timeout = arg_i64(args, 2);
            Some(spawn_cabi_str_future(move || {
                adesh_net_udp_recv_from(u, max_bytes, timeout)
            }))
        }
        ("Net", "udp_set_broadcast" | "udpSetBroadcast") => Some(RuntimeValue::Int(
            adesh_net_udp_set_broadcast(arg_i64(args, 0), arg_i64(args, 1)),
        )),
        ("Net", "udp_close" | "udpClose" | "udp_ep_close" | "udpEpClose") => {
            Some(RuntimeValue::Int(adesh_net_udp_ep_close(arg_i64(args, 0))))
        }
        ("DNS", "lookup") => {
            let host = arg_str(args, 0);
            Some(spawn_cabi_str_future(move || adesh_dns_lookup(mk_s(host))))
        }
        ("DNS", "lookup_timeout" | "lookupTimeout") => {
            let host = arg_str(args, 0);
            let timeout = arg_i64(args, 1);
            let cancel = arg_i64(args, 2);
            Some(spawn_cabi_str_future(move || {
                adesh_dns_lookup_timeout(mk_s(host), timeout, cancel)
            }))
        }
        ("DNS", "lookup_v4" | "lookupV4") => {
            let host = arg_str(args, 0);
            Some(spawn_cabi_str_future(move || {
                adesh_dns_lookup_v4(mk_s(host))
            }))
        }
        ("DNS", "lookup_v6" | "lookupV6") => {
            let host = arg_str(args, 0);
            Some(spawn_cabi_str_future(move || {
                adesh_dns_lookup_v6(mk_s(host))
            }))
        }
        ("DNS", "validate_hostname" | "validateHostname") => Some(RuntimeValue::Int(
            adesh_dns_validate_hostname(mk_s(arg_str(args, 0))),
        )),
        ("DNS", "cache_len" | "cacheLen") => Some(RuntimeValue::Int(adesh_dns_cache_len())),
        ("DNS", "cache_invalidate" | "cacheInvalidate") => Some(RuntimeValue::Int(
            adesh_dns_cache_invalidate(mk_s(arg_str(args, 0))),
        )),
        ("DNS", "query_records_json" | "queryRecordsJson") => {
            let host = arg_str(args, 0);
            let rtype = arg_str(args, 1);
            Some(spawn_cabi_str_future(move || {
                adesh_dns_query_records_json(mk_s(host), mk_s(rtype))
            }))
        }
        ("DNS", "happy_eyeballs" | "happyEyeballs") => {
            let host = arg_str(args, 0);
            let port = arg_i64(args, 1);
            let timeout = arg_i64(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_dns_happy_eyeballs(mk_s(host), port, timeout)
            }))
        }
        ("DNS", "cache_clear" | "cacheClear") => Some(RuntimeValue::Int(adesh_dns_cache_clear())),
        ("TLS", "client_config_new" | "clientConfigNew") => {
            Some(RuntimeValue::Int(adesh_tls_client_config_new()))
        }
        ("TLS", "client_config_add_ca_pem" | "clientConfigAddCaPem") => Some(RuntimeValue::Int(
            adesh_tls_client_config_add_ca_pem(arg_i64(args, 0), mk_s(arg_str(args, 1))),
        )),
        ("TLS", "client_config_add_ca_file" | "clientConfigAddCaFile") => Some(RuntimeValue::Int(
            adesh_tls_client_config_add_ca_file(arg_i64(args, 0), mk_s(arg_str(args, 1))),
        )),
        ("TLS", "client_config_set_alpn" | "clientConfigSetAlpn") => Some(RuntimeValue::Int(
            adesh_tls_client_config_set_alpn(arg_i64(args, 0), mk_s(arg_str(args, 1))),
        )),
        ("TLS", "client_config_set_timeout" | "clientConfigSetTimeout") => Some(RuntimeValue::Int(
            adesh_tls_client_config_set_timeout(arg_i64(args, 0), arg_i64(args, 1)),
        )),
        ("TLS", "client_config_drop" | "clientConfigDrop") => Some(RuntimeValue::Int(
            adesh_tls_client_config_drop(arg_i64(args, 0)),
        )),
        ("TLS", "connect") => {
            let host = arg_str(args, 0);
            let port = arg_i64(args, 1);
            let cfg = arg_i64(args, 2);
            let cancel = arg_i64(args, 3);
            Some(spawn_cabi_int_future(move || {
                adesh_tls_connect(mk_s(host), port, cfg, cancel)
            }))
        }
        ("TLS", "generate_self_signed_json" | "generateSelfSignedJson") => {
            let h = adesh_tls_generate_self_signed_json(mk_s(arg_str(args, 0)));
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("TLS", "write") => {
            let t = arg_i64(args, 0);
            let data = arg_str(args, 1);
            let timeout = arg_i64(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_tls_write(t, mk_s(data), timeout)
            }))
        }
        ("TLS", "read") => {
            let t = arg_i64(args, 0);
            let max_bytes = arg_i64(args, 1);
            let timeout = arg_i64(args, 2);
            Some(spawn_cabi_str_future(move || {
                adesh_tls_read(t, max_bytes, timeout)
            }))
        }
        ("TLS", "alpn_protocol" | "alpnProtocol") => {
            let h = adesh_tls_alpn_protocol(arg_i64(args, 0));
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("TLS", "protocol_version" | "protocolVersion") => {
            let h = adesh_tls_protocol_version(arg_i64(args, 0));
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("TLS", "shutdown") => {
            let t = arg_i64(args, 0);
            Some(spawn_cabi_int_future(move || adesh_tls_shutdown(t)))
        }
        ("TLS", "close") => Some(RuntimeValue::Int(adesh_tls_close(arg_i64(args, 0)))),
        ("TLS", "listen_pem" | "listenPem") => Some(RuntimeValue::Int(adesh_tls_listen_pem(
            mk_s(arg_str(args, 0)),
            mk_s(arg_str(args, 1)),
            mk_s(arg_str(args, 2)),
            mk_s(arg_str(args, 3)),
        ))),
        ("TLS", "listen_files" | "listenFiles") => Some(RuntimeValue::Int(adesh_tls_listen_files(
            mk_s(arg_str(args, 0)),
            mk_s(arg_str(args, 1)),
            mk_s(arg_str(args, 2)),
            mk_s(arg_str(args, 3)),
        ))),
        ("TLS", "listener_port" | "listenerPort") => {
            Some(RuntimeValue::Int(adesh_tls_listener_port(arg_i64(args, 0))))
        }
        ("TLS", "accept") => {
            let l = arg_i64(args, 0);
            let timeout = arg_i64(args, 1);
            let cancel = arg_i64(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_tls_accept(l, timeout, cancel)
            }))
        }
        ("TLS", "listener_close" | "listenerClose") => Some(RuntimeValue::Int(
            adesh_tls_listener_close(arg_i64(args, 0)),
        )),
        ("HTTP", "client_new" | "clientNew") => Some(RuntimeValue::Int(adesh_http_client_new())),
        ("HTTP", "client_with_ca_pem" | "clientWithCaPem") => Some(RuntimeValue::Int(
            adesh_http_client_with_ca_pem(mk_s(arg_str(args, 0))),
        )),
        ("HTTP", "client_with_ca_file" | "clientWithCaFile") => Some(RuntimeValue::Int(
            adesh_http_client_with_ca_file(mk_s(arg_str(args, 0))),
        )),
        ("HTTP", "client_configured" | "clientConfigured") => {
            Some(RuntimeValue::Int(adesh_http_client_configured(
                arg_i64(args, 0),
                arg_i64(args, 1),
                arg_i64(args, 2),
                arg_i64(args, 3),
            )))
        }
        ("HTTP", "client_close" | "clientClose") => {
            Some(RuntimeValue::Int(adesh_http_client_close(arg_i64(args, 0))))
        }
        ("HTTP", "request_new" | "requestNew") => Some(RuntimeValue::Int(adesh_http_request_new(
            mk_s(arg_str(args, 0)),
            mk_s(arg_str(args, 1)),
        ))),
        ("HTTP", "request_header" | "requestHeader") => {
            Some(RuntimeValue::Int(adesh_http_request_header(
                arg_i64(args, 0),
                mk_s(arg_str(args, 1)),
                mk_s(arg_str(args, 2)),
            )))
        }
        ("HTTP", "request_query" | "requestQuery") => {
            Some(RuntimeValue::Int(adesh_http_request_query(
                arg_i64(args, 0),
                mk_s(arg_str(args, 1)),
                mk_s(arg_str(args, 2)),
            )))
        }
        ("HTTP", "request_body" | "requestBody") => Some(RuntimeValue::Int(
            adesh_http_request_body(arg_i64(args, 0), mk_s(arg_str(args, 1))),
        )),
        ("HTTP", "request_json" | "requestJson") => Some(RuntimeValue::Int(
            adesh_http_request_json(arg_i64(args, 0), mk_s(arg_str(args, 1))),
        )),
        ("HTTP", "request_timeout" | "requestTimeout") => Some(RuntimeValue::Int(
            adesh_http_request_timeout(arg_i64(args, 0), arg_i64(args, 1)),
        )),
        ("HTTP", "request_send" | "requestSend") => {
            let c = arg_i64(args, 0);
            let r = arg_i64(args, 1);
            let cancel = arg_i64(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_http_request_send(c, r, cancel)
            }))
        }
        ("HTTP", "get") => {
            let url = arg_str(args, 0);
            Some(spawn_cabi_int_future(move || adesh_http_get(mk_s(url))))
        }
        ("HTTP", "post") => {
            let url = arg_str(args, 0);
            let body = arg_str(args, 1);
            Some(spawn_cabi_int_future(move || {
                adesh_http_post(mk_s(url), mk_s(body))
            }))
        }
        ("HTTP", "post_json" | "postJson") => {
            let url = arg_str(args, 0);
            let json = arg_str(args, 1);
            Some(spawn_cabi_int_future(move || {
                adesh_http_post_json(mk_s(url), mk_s(json))
            }))
        }
        ("HTTP", "response_status" | "responseStatus") => Some(RuntimeValue::Int(
            adesh_http_response_status(arg_i64(args, 0)),
        )),
        ("HTTP", "response_body" | "responseBody") => {
            let h = adesh_http_response_body(arg_i64(args, 0));
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("HTTP", "response_header" | "responseHeader") => {
            let h = adesh_http_response_header(arg_i64(args, 0), mk_s(arg_str(args, 1)));
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("HTTP", "response_close" | "responseClose") => Some(RuntimeValue::Int(
            adesh_http_response_close(arg_i64(args, 0)),
        )),
        ("HTTP", "gzip_compress" | "gzipCompress") => {
            let h = adesh_http_gzip_compress(mk_s(arg_str(args, 0)));
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("HTTP", "server_new" | "serverNew") => Some(RuntimeValue::Int(adesh_http_server_new())),
        ("HTTP", "server_route_text" | "serverRouteText") => {
            Some(RuntimeValue::Int(adesh_http_server_route_text(
                arg_i64(args, 0),
                mk_s(arg_str(args, 1)),
                arg_i64(args, 2),
                mk_s(arg_str(args, 3)),
            )))
        }
        ("HTTP", "server_route_json" | "serverRouteJson") => {
            Some(RuntimeValue::Int(adesh_http_server_route_json(
                arg_i64(args, 0),
                mk_s(arg_str(args, 1)),
                arg_i64(args, 2),
                mk_s(arg_str(args, 3)),
            )))
        }
        ("HTTP", "server_start" | "serverStart") => Some(RuntimeValue::Int(
            adesh_http_server_start(arg_i64(args, 0), mk_s(arg_str(args, 1))),
        )),
        ("HTTP", "server_port" | "serverPort") => {
            Some(RuntimeValue::Int(adesh_http_server_port(arg_i64(args, 0))))
        }
        ("HTTP", "server_shutdown" | "serverShutdown") => Some(RuntimeValue::Int(
            adesh_http_server_shutdown(arg_i64(args, 0)),
        )),
        ("HTTP", "h2_connect_h2c" | "h2ConnectH2c") => {
            let addr = arg_str(args, 0);
            let auth = arg_str(args, 1);
            let cancel = arg_i64(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_h2_connect_h2c(mk_s(addr), mk_s(auth), cancel)
            }))
        }
        ("HTTP", "h2_request" | "h2Request") => {
            let h2 = arg_i64(args, 0);
            let mp = arg_str(args, 1);
            let body = arg_str(args, 2);
            let timeout = arg_i64(args, 3);
            Some(spawn_cabi_int_future(move || {
                adesh_h2_request(h2, mk_s(mp), mk_s(body), timeout)
            }))
        }
        ("HTTP", "h2_ping" | "h2Ping") => {
            let h2 = arg_i64(args, 0);
            let timeout = arg_i64(args, 1);
            Some(spawn_cabi_int_future(move || adesh_h2_ping(h2, timeout)))
        }
        ("HTTP", "h2_close" | "h2Close") => {
            Some(RuntimeValue::Int(adesh_h2_close(arg_i64(args, 0))))
        }
        ("HTTP", "h2_server_start_h2c" | "h2ServerStartH2c") => Some(RuntimeValue::Int(
            adesh_h2_server_start_h2c(arg_i64(args, 0), mk_s(arg_str(args, 1))),
        )),
        ("HTTP", "h2_server_port" | "h2ServerPort") => {
            Some(RuntimeValue::Int(adesh_h2_server_port(arg_i64(args, 0))))
        }
        ("HTTP", "h2_server_shutdown" | "h2ServerShutdown") => Some(RuntimeValue::Int(
            adesh_h2_server_shutdown(arg_i64(args, 0)),
        )),
        ("HTTP", "h3_alpn" | "h3Alpn") => {
            let h = adesh_h3_alpn();
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("HTTP", "h3_qpack_static_only" | "h3QpackStaticOnly") => {
            Some(RuntimeValue::Int(adesh_h3_qpack_static_only()))
        }
        ("HTTP", "h3_request" | "h3Request") => {
            let mu = arg_str(args, 0);
            let body = arg_str(args, 1);
            let ca = arg_str(args, 2);
            let cancel = arg_i64(args, 3);
            Some(spawn_cabi_int_future(move || {
                adesh_h3_request(mk_s(mu), mk_s(body), mk_s(ca), cancel)
            }))
        }
        ("HTTP", "h3_server_start_tls_files" | "h3ServerStartTlsFiles") => {
            Some(RuntimeValue::Int(adesh_h3_server_start_tls_files(
                arg_i64(args, 0),
                mk_s(arg_str(args, 1)),
                mk_s(arg_str(args, 2)),
                mk_s(arg_str(args, 3)),
            )))
        }
        ("HTTP", "h3_server_port" | "h3ServerPort") => {
            Some(RuntimeValue::Int(adesh_h3_server_port(arg_i64(args, 0))))
        }
        ("HTTP", "h3_server_shutdown" | "h3ServerShutdown") => Some(RuntimeValue::Int(
            adesh_h3_server_shutdown(arg_i64(args, 0)),
        )),
        ("ATP", "listen") => {
            if args.len() >= 2 {
                Some(RuntimeValue::Int(adesh_atp_listen_host_port(
                    mk_s(arg_str(args, 0)),
                    arg_i64(args, 1),
                )))
            } else {
                Some(RuntimeValue::Int(adesh_atp_listen(mk_s(arg_str(args, 0)))))
            }
        }
        ("ATP", "listen_host_port" | "listenHostPort") => Some(RuntimeValue::Int(
            adesh_atp_listen_host_port(mk_s(arg_str(args, 0)), arg_i64(args, 1)),
        )),
        ("ATP", "connect") => {
            if args.len() >= 2 {
                Some(RuntimeValue::Int(adesh_atp_connect_host_port(
                    mk_s(arg_str(args, 0)),
                    arg_i64(args, 1),
                )))
            } else {
                Some(RuntimeValue::Int(adesh_atp_connect(mk_s(arg_str(args, 0)))))
            }
        }
        ("ATP", "connect_host_port" | "connectHostPort") => Some(RuntimeValue::Int(
            adesh_atp_connect_host_port(mk_s(arg_str(args, 0)), arg_i64(args, 1)),
        )),
        ("ATP", "accept") => Some(RuntimeValue::Int(adesh_atp_accept(arg_i64(args, 0)))),
        ("ATP", "local_port" | "localPort") => {
            Some(RuntimeValue::Int(adesh_atp_local_port(arg_i64(args, 0))))
        }
        ("ATP", "send") => {
            let flags = if args.len() >= 3 {
                arg_i64(args, 2)
            } else {
                -1
            };
            Some(RuntimeValue::Int(adesh_atp_send(
                arg_i64(args, 0),
                mk_s(arg_str(args, 1)),
                flags,
            )))
        }
        ("ATP", "recv" | "receive") => {
            let h = adesh_atp_recv(arg_i64(args, 0));
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("ATP", "poll") => {
            let c = arg_i64(args, 0);
            let t = arg_i64(args, 1);
            Some(spawn_cabi_str_future(move || adesh_atp_poll(c, t)))
        }
        ("ATP", "close") => Some(RuntimeValue::Int(adesh_atp_close(arg_i64(args, 0)))),
        ("WebSocket", "connect") => {
            let url = arg_str(args, 0);
            let timeout = arg_i64(args, 1);
            let cancel = arg_i64(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_ws_connect(mk_s(url), timeout, cancel)
            }))
        }
        ("WebSocket", "send_text" | "sendText") => {
            let ws = arg_i64(args, 0);
            let text = arg_str(args, 1);
            let cancel = arg_i64(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_ws_send_text(ws, mk_s(text), cancel)
            }))
        }
        ("WebSocket", "recv_text" | "recvText") => {
            let ws = arg_i64(args, 0);
            let cancel = arg_i64(args, 1);
            Some(spawn_cabi_str_future(move || {
                adesh_ws_recv_text(ws, cancel)
            }))
        }
        ("WebSocket", "close") => {
            let ws = arg_i64(args, 0);
            let code = arg_i64(args, 1);
            let reason = arg_str(args, 2);
            Some(spawn_cabi_int_future(move || {
                adesh_ws_close(ws, code, mk_s(reason))
            }))
        }
        ("Diagnostics", "snapshot_json" | "snapshotJson") => {
            let h = adesh_net_diag_snapshot_json();
            Some(RuntimeValue::String(
                adesh_runtime::aot_value_as_string(h as u64).unwrap_or_default(),
            ))
        }
        ("Diagnostics", "active_connections" | "activeConnections") => {
            Some(RuntimeValue::Int(adesh_net_diag_active_connections()))
        }
        ("Diagnostics", "total_requests" | "totalRequests") => {
            Some(RuntimeValue::Int(adesh_net_diag_total_requests()))
        }
        ("Diagnostics", "bytes_tx" | "bytesTx") => {
            Some(RuntimeValue::Int(adesh_net_diag_bytes_tx()))
        }
        ("Diagnostics", "bytes_rx" | "bytesRx") => {
            Some(RuntimeValue::Int(adesh_net_diag_bytes_rx()))
        }
        ("Diagnostics", "dns_hits" | "dnsHits") => {
            Some(RuntimeValue::Int(adesh_net_diag_dns_hits()))
        }
        ("Diagnostics", "dns_misses" | "dnsMisses") => {
            Some(RuntimeValue::Int(adesh_net_diag_dns_misses()))
        }
        ("Diagnostics", "pool_hits" | "poolHits") => {
            Some(RuntimeValue::Int(adesh_net_diag_pool_hits()))
        }
        ("Diagnostics", "pool_misses" | "poolMisses") => {
            Some(RuntimeValue::Int(adesh_net_diag_pool_misses()))
        }
        ("Diagnostics", "tls_handshakes" | "tlsHandshakes") => {
            Some(RuntimeValue::Int(adesh_net_diag_tls_handshakes()))
        }
        ("Diagnostics", "errors") => Some(RuntimeValue::Int(adesh_net_diag_errors())),
        _ => None,
    }
}

pub fn try_dispatch_net_method(
    obj: &RuntimeValue,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    let RuntimeValue::Object(map) = obj else {
        return None;
    };
    let is_net_obj = map.contains_key("__net_kind")
        || map.contains_key("__net_module")
        || map.contains_key("__net_callable");
    if !is_net_obj {
        return None;
    }

    if matches!(map.get("__net_std_async"), Some(RuntimeValue::Bool(true)))
        && let Some(RuntimeValue::String(mod_name)) = map.get("__net_module")
        && let Some(res) = try_dispatch_std_async_net(mod_name, method, args)
    {
        return Some(res);
    }

    let mut adesh_map = match core_rv_to_adesh_rv(obj) {
        adesh_runtime::RuntimeValue::Object(m) => m,
        _ => return None,
    };
    let adesh_args: Vec<adesh_runtime::RuntimeValue> =
        args.iter().map(core_rv_to_adesh_rv).collect();
    adesh_runtime::net::obj_bridge::dispatch_method(0, &mut adesh_map, method, &adesh_args)
        .map(|rv| adesh_rv_to_core_rv(&rv))
}
