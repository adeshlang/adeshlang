//! Phase 20 — Interpreter Standard Library Bindings for `std:async`, `std:sync`,
//! `std:channel`, and `std:net`.
//!
//! Backed directly by `adesh_runtime::async_rt` so Interpreter, Native JIT, and
//! standalone AOT execute with identical native async runtime semantics.

use crate::Interpreter;
use crate::parsing::ast::{BuiltinEnv, NativeFn, UserInstance, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

struct ChannelPayload {
    channel: i64,
    value: Value,
}

fn payload_table() -> &'static Mutex<HashMap<i64, ChannelPayload>> {
    static TABLE: OnceLock<Mutex<HashMap<i64, ChannelPayload>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn send_future_tokens() -> &'static Mutex<HashMap<i64, i64>> {
    static TABLE: OnceLock<Mutex<HashMap<i64, i64>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn next_payload_token() -> i64 {
    // Tokens stay distinct from the integers that programs send, and from
    // tagged native handles, which are non-negative.
    static NEXT: AtomicI64 = AtomicI64::new(i64::MIN + 1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn store_channel_payload(channel: i64, value: Value) -> i64 {
    let token = next_payload_token();
    if let Ok(mut table) = payload_table().lock() {
        table.insert(token, ChannelPayload { channel, value });
    }
    token
}

fn take_channel_payload(token: i64) -> Option<Value> {
    payload_table()
        .lock()
        .ok()?
        .remove(&token)
        .map(|payload| payload.value)
}

fn destroy_payload_value(env: &mut dyn BuiltinEnv, value: Value) {
    if let Value::Instance(inst) = value
        && let Some(interp) = env.as_any_mut().downcast_mut::<Interpreter>()
    {
        let _ = interp.destroy_instance(&inst);
    }
}

fn mark_instance_moved(env: &mut dyn BuiltinEnv, inst: &UserInstance) {
    let Some(interp) = env.as_any_mut().downcast_mut::<Interpreter>() else {
        return;
    };
    for scope in &interp.envs {
        for (name, value) in &scope.values {
            if let Value::Instance(other) = value
                && other.lifetime.id == inst.lifetime.id
                && let Some(tracker) = scope.ownership.get(name)
            {
                tracker.mark_moved();
            }
        }
    }
}

fn channel_word(env: &mut dyn BuiltinEnv, channel: i64, value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Instance(inst)) => {
            mark_instance_moved(env, inst);
            store_channel_payload(channel, Value::Instance(inst.clone()))
        }
        // A text or a container is no number.
        Some(value @ (Value::Str(_) | Value::Array(_) | Value::Object(_))) => {
            store_channel_payload(channel, value.clone())
        }
        Some(other) => arg_i64(std::slice::from_ref(other), 0),
        None => 0,
    }
}

fn destroy_channel_payloads(env: &mut dyn BuiltinEnv, channel: i64) {
    let leftovers = {
        let Ok(mut table) = payload_table().lock() else {
            return;
        };
        let tokens: Vec<i64> = table
            .iter()
            .filter(|(_, payload)| payload.channel == channel)
            .map(|(token, _)| *token)
            .collect();
        tokens
            .into_iter()
            .filter_map(|token| table.remove(&token).map(|payload| payload.value))
            .collect::<Vec<_>>()
    };
    for value in leftovers {
        destroy_payload_value(env, value);
    }
}

/// High-bit tag identifying a `Value::Promise(pid)` backed by an `adesh_runtime`
/// native future handle returning an integer (`i64`).
pub const NATIVE_INT_FUTURE_TAG: u64 = 1u64 << 62;
/// High-bit tag identifying a `Value::Promise(pid)` backed by an `adesh_runtime`
/// native future handle returning a runtime string handle (`u64`).
pub const NATIVE_STR_FUTURE_TAG: u64 = (1u64 << 62) | (1u64 << 61);
const NATIVE_FUTURE_MASK: u64 = (1u64 << 62) | (1u64 << 61);

/// Return `true` if `pid` was produced by a Phase 20 native async stdlib call.
#[inline]
pub fn is_native_future_promise(pid: u64) -> bool {
    (pid & NATIVE_INT_FUTURE_TAG) != 0
}

/// Drive a tagged Phase 20 native future handle to completion on the native
/// async executor and convert the result into an interpreter `Value`.
pub fn await_native_future_promise(pid: u64) -> Value {
    let is_str = (pid & NATIVE_FUTURE_MASK) == NATIVE_STR_FUTURE_TAG;
    let raw_handle = (pid & !NATIVE_FUTURE_MASK) as i64;
    let result = adesh_runtime::async_rt::c_abi::adesh_async_block_on(raw_handle);
    if let Some(token) = send_future_tokens()
        .lock()
        .ok()
        .and_then(|mut table| table.remove(&raw_handle))
        && result == 0
    {
        // Failed send releases the instance that was moved into the future.
        if let Some(Value::Instance(inst)) = take_channel_payload(token) {
            crate::execution::runtime_core::object_lifecycle::destroy_payload_only(&inst);
        }
    }
    if is_str {
        let s = adesh_runtime::aot_value_as_string(result as u64).unwrap_or_default();
        Value::Str(s)
    } else if let Some(value) = take_channel_payload(result) {
        value
    } else {
        Value::I64(result)
    }
}

pub(crate) fn tag_int_future(handle: i64) -> Value {
    Value::Promise(NATIVE_INT_FUTURE_TAG | ((handle as u64) & !NATIVE_FUTURE_MASK))
}

pub(crate) fn tag_str_future(handle: i64) -> Value {
    Value::Promise(NATIVE_STR_FUTURE_TAG | ((handle as u64) & !NATIVE_FUTURE_MASK))
}

pub(crate) fn arg_i64(args: &[Value], idx: usize) -> i64 {
    match args.get(idx) {
        Some(Value::I64(n)) => *n,
        Some(Value::I32(n)) => *n as i64,
        Some(Value::I16(n)) => *n as i64,
        Some(Value::I8(n)) => *n as i64,
        Some(Value::U64(n)) => *n as i64,
        Some(Value::U32(n)) => *n as i64,
        Some(Value::U16(n)) => *n as i64,
        Some(Value::U8(n)) => *n as i64,
        Some(Value::Number(f)) => *f as i64,
        Some(Value::Bool(b)) => i64::from(*b),
        Some(Value::Promise(pid)) if is_native_future_promise(*pid) => {
            (*pid & !NATIVE_FUTURE_MASK) as i64
        }
        _ => 0,
    }
}

pub(crate) fn arg_string(args: &[Value], idx: usize) -> String {
    match args.get(idx) {
        Some(Value::Str(s)) => s.clone(),
        Some(v) => format!("{v:?}"),
        None => String::new(),
    }
}

pub(crate) fn insert_fn(
    map: &mut crate::utils::collections::ObjectMap<Value>,
    names: &[&str],
    f: fn(&mut dyn BuiltinEnv, Vec<Value>) -> Result<Value, String>,
) {
    let val = Value::Function(NativeFn(Arc::new(f)));
    for name in names {
        map.insert((*name).to_string(), val.clone());
    }
}

/// Resolve a virtual `std:async`, `std:sync`, `std:channel`, `std:net`,
/// `std:net:dns`, `std:crypto:tls`, `std:http`, `std:websocket`, or
/// `std:net:diagnostics` import path into its namespace object.
pub fn resolve_phase20_stdlib_module(path: &str) -> Option<Value> {
    match path {
        "async" | "std:async" | "std::async" => Some(build_async_namespace()),
        "sync" | "std:sync" | "std::sync" => Some(build_sync_namespace()),
        "channel" | "std:channel" | "std::channel" => Some(build_channel_namespace()),
        "net" | "std:net" | "std::net" => Some(build_net_namespace()),
        _ => super::phase21_net::resolve_phase21_stdlib_module(path),
    }
}

pub fn build_async_namespace() -> Value {
    use adesh_runtime::async_rt::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    insert_fn(&mut m, &["sleep_ms", "sleepMs", "sleep"], |_, args| {
        Ok(tag_int_future(adesh_async_sleep_ms(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["yield_now", "yieldNow"], |_, _| {
        Ok(tag_int_future(adesh_async_yield_now()))
    });
    insert_fn(
        &mut m,
        &["timeout_ms", "timeoutMs", "timeout"],
        |_, args| {
            Ok(tag_int_future(adesh_async_timeout_ms(
                arg_i64(&args, 0),
                arg_i64(&args, 1),
            )))
        },
    );
    insert_fn(&mut m, &["spawn"], |_, args| {
        Ok(tag_int_future(adesh_async_spawn(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["block_on", "blockOn"], |_, args| {
        Ok(Value::I64(adesh_async_block_on(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["ready"], |_, args| {
        Ok(tag_int_future(adesh_async_future_ready(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["cancel_token_new", "cancelTokenNew"], |_, _| {
        Ok(Value::I64(adesh_async_cancel_token_new()))
    });
    insert_fn(
        &mut m,
        &["cancel_token_child", "cancelTokenChild"],
        |_, args| {
            Ok(Value::I64(adesh_async_cancel_token_child(arg_i64(
                &args, 0,
            ))))
        },
    );
    insert_fn(
        &mut m,
        &["cancel_token_cancel", "cancelTokenCancel"],
        |_, args| {
            Ok(Value::I64(adesh_async_cancel_token_cancel(arg_i64(
                &args, 0,
            ))))
        },
    );
    insert_fn(
        &mut m,
        &["cancel_token_is_cancelled", "cancelTokenIsCancelled"],
        |_, args| {
            Ok(Value::Bool(
                adesh_async_cancel_token_is_cancelled(arg_i64(&args, 0)) != 0,
            ))
        },
    );
    insert_fn(
        &mut m,
        &["cancel_token_drop", "cancelTokenDrop"],
        |_, args| {
            adesh_async_cancel_token_drop(arg_i64(&args, 0));
            Ok(Value::I64(0))
        },
    );
    insert_fn(&mut m, &["scope_new", "scopeNew"], |_, _| {
        Ok(Value::I64(adesh_async_scope_new()))
    });
    insert_fn(&mut m, &["scope_spawn", "scopeSpawn"], |_, args| {
        Ok(tag_int_future(adesh_async_scope_spawn(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(&mut m, &["scope_cancel", "scopeCancel"], |_, args| {
        Ok(Value::I64(adesh_async_scope_cancel(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["scope_join_all", "scopeJoinAll"], |_, args| {
        Ok(tag_int_future(adesh_async_scope_join_all(arg_i64(
            &args, 0,
        ))))
    });
    insert_fn(&mut m, &["scope_drop", "scopeDrop"], |_, args| {
        adesh_async_scope_drop(arg_i64(&args, 0));
        Ok(Value::I64(0))
    });
    insert_fn(&mut m, &["task_id", "taskId"], |_, _| {
        Ok(Value::I64(adesh_async_task_id()))
    });
    insert_fn(&mut m, &["task_local_set", "taskLocalSet"], |_, args| {
        Ok(Value::I64(adesh_async_task_local_set(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(&mut m, &["task_local_get", "taskLocalGet"], |_, args| {
        Ok(Value::I64(adesh_async_task_local_get(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["stats_spawned", "statsSpawned"], |_, _| {
        Ok(Value::I64(adesh_async_stats_spawned()))
    });
    insert_fn(&mut m, &["stats_completed", "statsCompleted"], |_, _| {
        Ok(Value::I64(adesh_async_stats_completed()))
    });
    insert_fn(&mut m, &["stats_polls", "statsPolls"], |_, _| {
        Ok(Value::I64(adesh_async_stats_polls()))
    });
    insert_fn(&mut m, &["stats_print", "statsPrint"], |_, _| {
        Ok(Value::I64(adesh_async_stats_print()))
    });
    Value::Object(Arc::new(m))
}

pub fn build_sync_namespace() -> Value {
    use adesh_runtime::async_rt::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    insert_fn(&mut m, &["mutex_new", "mutexNew"], |_, _| {
        Ok(Value::I64(adesh_async_mutex_new()))
    });
    insert_fn(&mut m, &["mutex_lock", "mutexLock"], |_, args| {
        Ok(tag_int_future(adesh_async_mutex_lock(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["mutex_unlock", "mutexUnlock"], |_, args| {
        Ok(Value::I64(adesh_async_mutex_unlock(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["mutex_drop", "mutexDrop"], |_, args| {
        adesh_async_mutex_drop(arg_i64(&args, 0));
        Ok(Value::I64(0))
    });
    insert_fn(&mut m, &["semaphore_new", "semaphoreNew"], |_, args| {
        Ok(Value::I64(adesh_async_semaphore_new(arg_i64(&args, 0))))
    });
    insert_fn(
        &mut m,
        &["semaphore_acquire", "semaphoreAcquire"],
        |_, args| {
            Ok(tag_int_future(adesh_async_semaphore_acquire(arg_i64(
                &args, 0,
            ))))
        },
    );
    insert_fn(
        &mut m,
        &["semaphore_release", "semaphoreRelease"],
        |_, args| Ok(Value::I64(adesh_async_semaphore_release(arg_i64(&args, 0)))),
    );
    insert_fn(&mut m, &["semaphore_drop", "semaphoreDrop"], |_, args| {
        adesh_async_semaphore_drop(arg_i64(&args, 0));
        Ok(Value::I64(0))
    });
    insert_fn(&mut m, &["notify_new", "notifyNew"], |_, _| {
        Ok(Value::I64(adesh_async_notify_new()))
    });
    insert_fn(&mut m, &["notify_one", "notifyOne"], |_, args| {
        Ok(Value::I64(adesh_async_notify_one(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["notify_all", "notifyAll"], |_, args| {
        Ok(Value::I64(adesh_async_notify_all(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["notify_wait", "notifyWait"], |_, args| {
        Ok(tag_int_future(adesh_async_notify_wait(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["notify_drop", "notifyDrop"], |_, args| {
        adesh_async_notify_drop(arg_i64(&args, 0));
        Ok(Value::I64(0))
    });
    Value::Object(Arc::new(m))
}

pub fn build_channel_namespace() -> Value {
    use adesh_runtime::async_rt::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    insert_fn(&mut m, &["bounded"], |_, args| {
        Ok(Value::I64(adesh_async_channel_bounded(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["send"], |env, args| {
        let channel = arg_i64(&args, 0);
        let word = channel_word(env, channel, args.get(1));
        let future = adesh_async_channel_send(channel, word);
        if word < 0
            && let Ok(mut table) = send_future_tokens().lock()
        {
            table.insert(future, word);
        }
        Ok(tag_int_future(future))
    });
    insert_fn(&mut m, &["try_send", "trySend"], |env, args| {
        let channel = arg_i64(&args, 0);
        let word = channel_word(env, channel, args.get(1));
        let sent = adesh_async_channel_try_send(channel, word);
        if sent == 0 && word < 0 {
            if let Some(value) = take_channel_payload(word) {
                destroy_payload_value(env, value);
            }
        }
        Ok(Value::I64(sent))
    });
    insert_fn(&mut m, &["recv"], |_, args| {
        Ok(tag_int_future(adesh_async_channel_recv(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["try_recv", "tryRecv"], |_, args| {
        let word = adesh_async_channel_try_recv(arg_i64(&args, 0));
        Ok(take_channel_payload(word).unwrap_or(Value::I64(word)))
    });
    insert_fn(&mut m, &["close"], |_, args| {
        Ok(Value::I64(adesh_async_channel_close(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["drop"], |env, args| {
        let channel = arg_i64(&args, 0);
        destroy_channel_payloads(env, channel);
        adesh_async_channel_drop(channel);
        Ok(Value::I64(0))
    });
    insert_fn(&mut m, &["oneshot"], |_, _| {
        Ok(Value::I64(adesh_async_oneshot_new()))
    });
    insert_fn(&mut m, &["oneshot_send", "oneshotSend"], |env, args| {
        let channel = arg_i64(&args, 0);
        let word = channel_word(env, channel, args.get(1));
        let sent = adesh_async_oneshot_send(channel, word);
        if sent == 0 && word < 0 {
            if let Some(value) = take_channel_payload(word) {
                destroy_payload_value(env, value);
            }
        }
        Ok(Value::I64(sent))
    });
    insert_fn(&mut m, &["oneshot_recv", "oneshotRecv"], |_, args| {
        Ok(tag_int_future(adesh_async_oneshot_recv(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["oneshot_drop", "oneshotDrop"], |env, args| {
        let channel = arg_i64(&args, 0);
        destroy_channel_payloads(env, channel);
        adesh_async_oneshot_drop(channel);
        Ok(Value::I64(0))
    });
    Value::Object(Arc::new(m))
}

pub fn build_net_namespace() -> Value {
    use adesh_runtime::async_rt::c_abi::*;
    let mut m: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    insert_fn(&mut m, &["tcp_listen", "tcpListen"], |_, args| {
        Ok(Value::I64(adesh_async_tcp_listen_port(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["tcp_local_port", "tcpLocalPort"], |_, args| {
        Ok(Value::I64(adesh_async_tcp_local_port(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["tcp_accept", "tcpAccept"], |_, args| {
        Ok(tag_int_future(adesh_async_tcp_accept(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["tcp_connect", "tcpConnect"], |_, args| {
        Ok(tag_int_future(adesh_async_tcp_connect_loopback(arg_i64(
            &args, 0,
        ))))
    });
    insert_fn(&mut m, &["tcp_write", "tcpWrite"], |_, args| {
        let s = arg_string(&args, 1);
        let bytes = s.as_bytes();
        // SAFETY: `bytes` is valid for the duration of the call, which copies into an owned `Vec<u8>`.
        let h =
            unsafe { adesh_async_tcp_write_bytes(arg_i64(&args, 0), bytes.as_ptr(), bytes.len()) };
        Ok(tag_int_future(h))
    });
    insert_fn(&mut m, &["tcp_read", "tcpRead"], |_, args| {
        Ok(tag_str_future(adesh_async_tcp_read_handle(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(&mut m, &["tcp_close", "tcpClose"], |_, args| {
        Ok(Value::I64(adesh_async_tcp_close(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["udp_bind", "udpBind"], |_, args| {
        Ok(Value::I64(adesh_async_udp_bind_loopback(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["udp_local_port", "udpLocalPort"], |_, args| {
        Ok(Value::I64(adesh_async_udp_local_port(arg_i64(&args, 0))))
    });
    insert_fn(&mut m, &["udp_send", "udpSend"], |_, args| {
        let s = arg_string(&args, 2);
        let bytes = s.as_bytes();
        // SAFETY: `bytes` is valid for the duration of the call, which copies into an owned `Vec<u8>`.
        let h = unsafe {
            adesh_async_udp_send_bytes(
                arg_i64(&args, 0),
                arg_i64(&args, 1),
                bytes.as_ptr(),
                bytes.len(),
            )
        };
        Ok(tag_int_future(h))
    });
    insert_fn(&mut m, &["udp_recv_len", "udpRecvLen"], |_, args| {
        Ok(tag_int_future(adesh_async_udp_recv_len(
            arg_i64(&args, 0),
            arg_i64(&args, 1),
        )))
    });
    insert_fn(&mut m, &["udp_close", "udpClose"], |_, args| {
        Ok(Value::I64(adesh_async_udp_close(arg_i64(&args, 0))))
    });
    super::phase21_net::extend_net_namespace(&mut m);
    Value::Object(Arc::new(m))
}
