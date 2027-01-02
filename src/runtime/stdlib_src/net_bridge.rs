//! Interpreter Networking & URL Bridge
//!
//! Mirrors `src/backends/common/builtins/net_bridge.rs` for the Interpreter:
//! converts `adesh_runtime::RuntimeValue` ↔ `parsing::ast::Value`, exposes
//! OOP modules from `adesh_runtime::net::obj_bridge`, and preserves AST
//! closure callbacks for HTTP Router / middleware / WebSocket handlers via a
//! tagged callback table invoked through `adesh_runtime::interp_callbacks`.

use crate::parsing::ast::{BuiltinEnv, NativeFn, NoopEnv, Value};
use once_cell::sync::Lazy;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------
// Callback table (Interpreter closures ↔ tagged RuntimeValue::Function ids)
// ---------------------------------------------------------------------------

struct SendValue(Value);
unsafe impl Send for SendValue {}
unsafe impl Sync for SendValue {}

static CALLBACK_TABLE: Lazy<Mutex<HashMap<u32, SendValue>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));
static NEXT_CALLBACK_ID: AtomicU32 = AtomicU32::new(1);
static HANDLER_INSTALLED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    // Fat pointer + lifetime extension only for the synchronous re-entrant
    // window while obj_bridge may invoke interpreter callbacks.
    static ACTIVE_ENV: RefCell<Option<*mut (dyn BuiltinEnv + 'static)>> = const { RefCell::new(None) };
}

fn ensure_callback_handler() {
    if HANDLER_INSTALLED
        .compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        adesh_runtime::interp_callbacks::set_handler(interp_callback_handler);
    }
}

fn register_callback(val: Value) -> u32 {
    ensure_callback_handler();
    let id = NEXT_CALLBACK_ID.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut g) = CALLBACK_TABLE.lock() {
        g.insert(id, SendValue(val));
    }
    id
}

fn lookup_callback(id: u32) -> Option<Value> {
    CALLBACK_TABLE
        .lock()
        .ok()
        .and_then(|g| g.get(&id).map(|v| v.0.clone()))
}

fn call_value(env: &mut dyn BuiltinEnv, val: &Value, args: Vec<Value>) -> Result<Value, String> {
    match val {
        Value::Function(NativeFn(f)) => (f)(env, args),
        Value::UserFunction(u) => {
            if let Some(interp) = env
                .as_any_mut()
                .downcast_mut::<crate::execution::runtime::Interpreter>()
            {
                interp.call_user_function(u, args)
            } else {
                crate::execution::runtime::public_call_user(
                    u.clone(),
                    args,
                    None,
                    env.native_side_effects(),
                )
            }
        }
        _ => Err(format!(
            "net callback: expected a function, got {:?}",
            std::mem::discriminant(val)
        )),
    }
}

fn interp_callback_handler(id: u32, args: &[i64]) -> u64 {
    let Some(cb) = lookup_callback(id) else {
        return 0;
    };
    let argv: Vec<Value> = args
        .iter()
        .map(|h| {
            let rv = adesh_runtime::unpack_aot_arg(*h as u64);
            adesh_rv_to_value(&rv)
        })
        .collect();

    let env_ptr = ACTIVE_ENV.with(|c| *c.borrow());
    let result = if let Some(env_ptr) = env_ptr {
        // SAFETY: ACTIVE_ENV is set for the duration of a net NativeFn that may
        // re-enter via obj_bridge → call_callable → this handler on the same thread.
        let env = unsafe { &mut *env_ptr };
        call_value(env, &cb, argv)
    } else {
        match &cb {
            Value::UserFunction(u) => {
                crate::execution::runtime::public_call_user(u.clone(), argv, None, None)
            }
            Value::Function(NativeFn(f)) => {
                let mut noop = NoopEnv;
                (f)(&mut noop, argv)
            }
            _ => Err("invalid net callback".into()),
        }
    };

    match result {
        Ok(v) => adesh_runtime::aot_store_value(value_to_adesh_rv(&v)),
        Err(_) => 0,
    }
}

fn with_active_env<R>(env: &mut dyn BuiltinEnv, f: impl FnOnce() -> R) -> R {
    ACTIVE_ENV.with(|cell| {
        // SAFETY: pointer is only dereferenced while `env` remains borrowed by this frame.
        let ptr: *mut (dyn BuiltinEnv + 'static) =
            unsafe { std::mem::transmute(env as *mut dyn BuiltinEnv) };
        let prev = cell.replace(Some(ptr));
        let out = f();
        *cell.borrow_mut() = prev;
        out
    })
}

// ---------------------------------------------------------------------------
// Value conversion
// ---------------------------------------------------------------------------

#[inline]
pub fn adesh_rv_to_value(v: &adesh_runtime::RuntimeValue) -> Value {
    match v {
        adesh_runtime::RuntimeValue::Int(n) => Value::I64(*n),
        adesh_runtime::RuntimeValue::Float(f) => Value::F64(*f),
        adesh_runtime::RuntimeValue::Bool(b) => Value::Bool(*b),
        adesh_runtime::RuntimeValue::Char(c) => Value::Char(*c),
        adesh_runtime::RuntimeValue::String(s) => Value::Str(s.clone()),
        adesh_runtime::RuntimeValue::Array(arr) => {
            Value::Array(arr.iter().map(adesh_rv_to_value).collect())
        }
        adesh_runtime::RuntimeValue::Set(arr) => {
            Value::Set(arr.iter().map(adesh_rv_to_value).collect())
        }
        adesh_runtime::RuntimeValue::Tuple(arr) => {
            Value::Tuple(arr.iter().map(adesh_rv_to_value).collect())
        }
        adesh_runtime::RuntimeValue::Object(map) => convert_object_map(map),
        adesh_runtime::RuntimeValue::Function(fp) => Value::I64(*fp as i64),
        adesh_runtime::RuntimeValue::Closure(closure) => Value::I64(closure.address() as i64),
        adesh_runtime::RuntimeValue::U8(n) => Value::U8(*n),
        adesh_runtime::RuntimeValue::U16(n) => Value::U16(*n),
        adesh_runtime::RuntimeValue::U32(n) => Value::U32(*n),
        adesh_runtime::RuntimeValue::U64(n) => Value::U64(*n),
        adesh_runtime::RuntimeValue::I8(n) => Value::I8(*n),
        adesh_runtime::RuntimeValue::I16(n) => Value::I16(*n),
        adesh_runtime::RuntimeValue::I32(n) => Value::I32(*n),
        adesh_runtime::RuntimeValue::I64(n) => Value::I64(*n),
        adesh_runtime::RuntimeValue::F32(n) => Value::F32(*n),
        adesh_runtime::RuntimeValue::F64(n) => Value::F64(*n),
        adesh_runtime::RuntimeValue::Null => Value::Null,
        _ => Value::Null,
    }
}

fn convert_object_map(map: &adesh_runtime::fields::FieldMap) -> Value {
    // Keep `__net_callable` objects as Objects (matching Cranelift/NJIT).
    // Flattening them to bare NativeFn breaks `Net.IPAddress.parse(...)` /
    // `HTTP.Router.get(...)` style static method access on constructors.
    let mut out: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    for (k, val) in map {
        out.insert(k.to_string(), adesh_rv_to_value(val));
    }
    Value::Object(Arc::new(out))
}

#[inline]
pub fn value_to_adesh_rv(v: &Value) -> adesh_runtime::RuntimeValue {
    match v {
        Value::Number(f) => {
            if f.fract() == 0.0 && *f >= i64::MIN as f64 && *f <= i64::MAX as f64 {
                adesh_runtime::RuntimeValue::Int(*f as i64)
            } else {
                adesh_runtime::RuntimeValue::Float(*f)
            }
        }
        Value::I64(n) => adesh_runtime::RuntimeValue::Int(*n),
        Value::I32(n) => adesh_runtime::RuntimeValue::I32(*n),
        Value::I16(n) => adesh_runtime::RuntimeValue::I16(*n),
        Value::I8(n) => adesh_runtime::RuntimeValue::I8(*n),
        Value::U64(n) => adesh_runtime::RuntimeValue::U64(*n),
        Value::U32(n) => adesh_runtime::RuntimeValue::U32(*n),
        Value::U16(n) => adesh_runtime::RuntimeValue::U16(*n),
        Value::U8(n) => adesh_runtime::RuntimeValue::U8(*n),
        Value::F64(n) => adesh_runtime::RuntimeValue::F64(*n),
        Value::F32(n) => adesh_runtime::RuntimeValue::F32(*n),
        Value::Bool(b) => adesh_runtime::RuntimeValue::Bool(*b),
        Value::Char(c) => adesh_runtime::RuntimeValue::Char(*c),
        Value::Str(s) => adesh_runtime::RuntimeValue::String(s.clone()),
        Value::Null => adesh_runtime::RuntimeValue::Null,
        Value::Array(arr) => {
            adesh_runtime::RuntimeValue::Array(arr.iter().map(value_to_adesh_rv).collect())
        }
        Value::RawArray(_, arr) => {
            adesh_runtime::RuntimeValue::Array(arr.iter().map(value_to_adesh_rv).collect())
        }
        Value::DynArray(da) => {
            adesh_runtime::RuntimeValue::Array(da.data.iter().map(value_to_adesh_rv).collect())
        }
        Value::Set(arr) => {
            adesh_runtime::RuntimeValue::Set(arr.iter().map(value_to_adesh_rv).collect())
        }
        Value::Tuple(arr) => {
            adesh_runtime::RuntimeValue::Tuple(arr.iter().map(value_to_adesh_rv).collect())
        }
        Value::Object(map) => {
            let mut out = std::collections::BTreeMap::new();
            for (k, val) in map.iter() {
                out.insert(k.clone(), value_to_adesh_rv(val));
            }
            adesh_runtime::RuntimeValue::Object(out.into())
        }
        Value::Instance(inst) => {
            let mut out = std::collections::BTreeMap::new();
            if let Ok(fields) = inst.fields.read() {
                for (k, val) in fields.iter() {
                    out.insert(k.clone(), value_to_adesh_rv(val));
                }
            }
            adesh_runtime::RuntimeValue::Object(out.into())
        }
        Value::Function(_) | Value::UserFunction(_) => {
            let id = register_callback(v.clone());
            adesh_runtime::RuntimeValue::Function(adesh_runtime::interp_callbacks::encode(id))
        }
        _ => adesh_runtime::RuntimeValue::Null,
    }
}

// ---------------------------------------------------------------------------
// Path / module helpers
// ---------------------------------------------------------------------------

/// OOP module paths that should load `obj_bridge` builders (not async std:* C-ABI).
#[inline]
pub fn is_oop_net_or_url_path(path: &str) -> bool {
    matches!(
        path,
        "Net"
            | "std:Net"
            | "DNS"
            | "std:DNS"
            | "dns"
            | "std:dns"
            | "TLS"
            | "std:TLS"
            | "tls"
            | "std:tls"
            | "HTTP"
            | "Http"
            | "std:HTTP"
            | "http"
            | "WebSocket"
            | "std:WebSocket"
            | "websocket"
            | "URL"
            | "Url"
            | "std:URL"
            | "url"
            | "std:url"
            | "ATP"
            | "Atp"
            | "std:ATP"
            | "atp"
    )
}

/// Async `std:*` networking paths that must hit phase20/phase21 C-ABI namespaces.
#[inline]
pub fn is_async_std_net_path(path: &str) -> bool {
    matches!(
        path,
        "std:net"
            | "std::net"
            | "net"
            | "std:http"
            | "std::http"
            | "std:websocket"
            | "std::websocket"
            | "std:crypto:tls"
            | "std::crypto::tls"
            | "std:net:dns"
            | "std::net::dns"
            | "std:net:diagnostics"
            | "std::net::diagnostics"
            | "std:atp"
            | "std::atp"
    )
}

pub fn try_load_oop_net_module(path: &str) -> Option<Value> {
    if !is_oop_net_or_url_path(path) {
        return None;
    }
    let low = path.to_ascii_lowercase();
    let bare = low.trim_start_matches("std:").trim_start_matches("std::");
    Some(match bare {
        "net" => build_net_module_object(),
        "dns" => build_dns_module_object(),
        "tls" => build_tls_module_object(),
        "http" => build_http_module_object(),
        "websocket" => build_ws_module_object(),
        "url" => build_url_module_object(),
        // Prefer the full Value OOP surface (listen/connect/accept/send/receive
        // with Identity helpers) backed by the unified `adesh_runtime::net::atp` engine.
        "atp" => crate::runtime::stdlib_src::atp::api::build_atp_module_object(),
        _ => return None,
    })
}

pub fn resolve_oop_net_import(alias: &str, path: &str) -> Option<Value> {
    let mod_val = try_load_oop_net_module(path)?;
    if let Value::Object(ref map) = mod_val {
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

// ---------------------------------------------------------------------------
// Module builders (public objects from obj_bridge)
// ---------------------------------------------------------------------------

pub fn build_net_module_object() -> Value {
    adesh_rv_to_value(&adesh_runtime::net::obj_bridge::build_net_module())
}

pub fn build_dns_module_object() -> Value {
    adesh_rv_to_value(&adesh_runtime::net::obj_bridge::build_dns_module())
}

pub fn build_tls_module_object() -> Value {
    adesh_rv_to_value(&adesh_runtime::net::obj_bridge::build_tls_module())
}

pub fn build_http_module_object() -> Value {
    adesh_rv_to_value(&adesh_runtime::net::obj_bridge::build_http_module())
}

pub fn build_ws_module_object() -> Value {
    let mut base = adesh_rv_to_value(&adesh_runtime::net::obj_bridge::build_ws_module());
    if let Value::Object(map) = &mut base {
        let mut m = (**map).clone();
        // Production DTO/Schema namespaces from the HTTP schema engine.
        m.insert(
            "DTO".to_string(),
            crate::runtime::stdlib_src::http::api::build_dto_object(),
        );
        m.insert(
            "Schema".to_string(),
            crate::runtime::stdlib_src::http::api::build_schema_object(),
        );
        // Interpreter-native Promise-based connectAsync.
        m.insert(
            "connectAsync".to_string(),
            Value::Function(NativeFn(Arc::new(ws_connect_async))),
        );
        base = Value::Object(Arc::new(m));
    }
    base
}

struct SendNativeEffects(Arc<std::sync::Mutex<Vec<crate::parsing::ast::NativeEffect>>>);
unsafe impl Send for SendNativeEffects {}
unsafe impl Sync for SendNativeEffects {}

struct SendInterpValue(Value);
unsafe impl Send for SendInterpValue {}
unsafe impl Sync for SendInterpValue {}

fn ws_connect_async(env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    let uri = args
        .first()
        .and_then(|v| match v {
            Value::Str(s) => Some(s.clone()),
            _ => None,
        })
        .ok_or_else(|| "WebSocket.connectAsync requires a ws:// or wss:// URI".to_string())?;
    let mut rv_args = vec![adesh_runtime::RuntimeValue::String(uri)];
    if let Some(cfg) = args.get(1) {
        rv_args.push(value_to_adesh_rv(cfg));
    }
    let side_effects = env.native_side_effects().map(SendNativeEffects);
    let promise_val = env.create_promise_executor(Value::Null)?;
    let promise_id = match &promise_val {
        Value::Promise(id) => *id,
        _ => return Ok(promise_val),
    };
    std::thread::spawn(move || {
        let result =
            adesh_runtime::net::obj_bridge::invoke_named_callable("WebSocket.connect", &rv_args);
        let val = SendInterpValue(adesh_rv_to_value(&result));
        if let Some(SendNativeEffects(se)) = side_effects {
            let mut q = se.lock().unwrap();
            let is_err = matches!(
                &val.0,
                Value::Object(m)
                    if m.get("__is_error")
                        .and_then(|v| match v {
                            Value::Bool(b) => Some(*b),
                            _ => None,
                        })
                        .unwrap_or(false)
            );
            if is_err {
                q.push(crate::parsing::ast::NativeEffect::RejectPromise(
                    promise_id, val.0,
                ));
            } else {
                q.push(crate::parsing::ast::NativeEffect::ResolvePromise(
                    promise_id, val.0,
                ));
            }
        }
    });
    Ok(promise_val)
}

pub fn build_url_module_object() -> Value {
    adesh_rv_to_value(&adesh_runtime::net::obj_bridge::build_url_module())
}

// ---------------------------------------------------------------------------
// Callable / method dispatch
// ---------------------------------------------------------------------------

#[inline]
pub fn is_net_object(v: &Value) -> bool {
    match v {
        Value::Object(m) => {
            m.contains_key("__net_kind")
                || m.contains_key("__net_module")
                || m.contains_key("__net_callable")
        }
        _ => false,
    }
}

/// Invoke a `__net_callable` / URL-module object as a function.
pub fn try_invoke_net_callable(target: &Value, args: &[Value]) -> Option<Result<Value, String>> {
    let Value::Object(map) = target else {
        return None;
    };
    let cname = map
        .get("__net_callable")
        .and_then(|v| match v {
            Value::Str(s) => Some(s.clone()),
            _ => None,
        })
        .or_else(|| {
            map.get("__net_module").and_then(|v| match v {
                Value::Str(s) if s == "URL" => Some("URL.parse".to_string()),
                _ => None,
            })
        })?;
    let rv_args: Vec<_> = args.iter().map(value_to_adesh_rv).collect();
    Some(Ok(adesh_rv_to_value(
        &adesh_runtime::net::obj_bridge::invoke_named_callable(&cname, &rv_args),
    )))
}

/// Dispatch a method on an obj_bridge-backed net/URL object.
///
/// Used for both genuine methods (`url.redacted()`) and dual field/method names
/// (`url.href()`), matching NJIT/`obj_bridge::dispatch_method` behavior.
pub fn try_dispatch_net_method(
    env: &mut dyn BuiltinEnv,
    obj: &Value,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    if !is_net_object(obj) {
        return None;
    }

    let mut adesh_map = match value_to_adesh_rv(obj) {
        adesh_runtime::RuntimeValue::Object(m) => m,
        _ => return None,
    };
    let rv_args: Vec<_> = args.iter().map(value_to_adesh_rv).collect();
    let dispatched = with_active_env(env, || {
        adesh_runtime::net::obj_bridge::dispatch_method(0, &mut adesh_map, method, &rv_args)
    })?;
    Some(Ok(adesh_rv_to_value(&dispatched)))
}
