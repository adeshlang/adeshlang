//! Unified Stdlib Bridge for JIT/NJIT/AOT/WASM Backends
//!
//! Provides conversion between `RuntimeValue` (backend ABI) and `ast::Value` (stdlib ABI)
//! to allow ALL execution backends to call standard library modules directly.

use crate::backends::common::builtins::RuntimeValue;
use crate::parsing::ast::{NoopEnv, Value};

/// Bitwise operands must not use the general bridge's lossy float coercions.
pub fn bitwise_operand(value: &RuntimeValue) -> Value {
    match value {
        RuntimeValue::Int(n) if n.unsigned_abs() <= 9_007_199_254_740_991 => {
            Value::Number(*n as f64)
        }
        RuntimeValue::Int(n) => Value::I64(*n),
        RuntimeValue::Float(n) => Value::F64(*n),
        RuntimeValue::BigInt(n) => Value::BigInt(n.clone()),
        _ => runtime_val_to_ast_val(value),
    }
}

pub fn bitwise_binary(
    op: crate::runtime::abi::bitwise::BitOp,
    lhs: &RuntimeValue,
    rhs: &RuntimeValue,
) -> Result<RuntimeValue, String> {
    let value =
        crate::runtime::abi::bitwise::binary(op, &bitwise_operand(lhs), &bitwise_operand(rhs))?;
    Ok(match value {
        Value::Number(n) => RuntimeValue::Int(n as i64),
        Value::BigInt(n) => RuntimeValue::BigInt(n),
        value => ast_val_to_runtime_val(&value),
    })
}

/// Convert a backend `RuntimeValue` to an AST `Value` for stdlib consumption
pub fn runtime_val_to_ast_val(rv: &RuntimeValue) -> Value {
    match rv {
        RuntimeValue::Int(n) => Value::Number(*n as f64),
        RuntimeValue::Float(n) => Value::F64(*n),
        RuntimeValue::Bool(b) => Value::Bool(*b),
        RuntimeValue::Char(c) => Value::Char(*c),
        RuntimeValue::String(s) => Value::Str(s.clone()),
        RuntimeValue::Array(arr) => Value::Array(arr.iter().map(runtime_val_to_ast_val).collect()),
        // Preserve dynamic/raw arrays so stdlib helpers like `len` see real contents
        // instead of Null (the previous `_` fallback).
        RuntimeValue::DynArray { data, .. } => {
            let values: Vec<Value> = data.iter().map(runtime_val_to_ast_val).collect();
            Value::DynArray(Box::new(crate::parsing::ast::DynamicArray::new(values)))
        }
        RuntimeValue::RawArray(elem_ty, arr) => Value::RawArray(
            elem_ty.clone(),
            arr.iter().map(runtime_val_to_ast_val).collect(),
        ),
        RuntimeValue::Object(map) => {
            let mut res = crate::utils::collections::ObjectMap::default();
            for (k, v) in map.iter() {
                res.insert(k.clone(), runtime_val_to_ast_val(v));
            }
            Value::Object(std::sync::Arc::new(res))
        }
        RuntimeValue::Tuple(t) => Value::Tuple(t.iter().map(runtime_val_to_ast_val).collect()),
        RuntimeValue::Set(s) => Value::Set(s.iter().map(runtime_val_to_ast_val).collect()),
        RuntimeValue::U8(n) => Value::U8(*n),
        RuntimeValue::U16(n) => Value::U16(*n),
        RuntimeValue::U32(n) => Value::U32(*n),
        RuntimeValue::U64(n) => Value::U64(*n),
        RuntimeValue::U128(n) => Value::U128(*n),
        RuntimeValue::I8(n) => Value::I8(*n),
        RuntimeValue::I16(n) => Value::I16(*n),
        RuntimeValue::I32(n) => Value::I32(*n),
        RuntimeValue::I64(n) => Value::I64(*n),
        RuntimeValue::I128(n) => Value::I128(*n),
        RuntimeValue::F32(n) => Value::F32(*n),
        RuntimeValue::F64(n) => Value::F64(*n),
        RuntimeValue::Null => Value::Null,
        _ => Value::Null,
    }
}

/// Convert an AST `Value` returned from stdlib back to a `RuntimeValue`
pub fn ast_val_to_runtime_val(v: &Value) -> RuntimeValue {
    match v {
        Value::Number(n) => RuntimeValue::Float(*n),
        Value::Bool(b) => RuntimeValue::Bool(*b),
        Value::Char(c) => RuntimeValue::Char(*c),
        Value::Str(s) => RuntimeValue::String(s.clone()),
        Value::Array(arr) => RuntimeValue::Array(arr.iter().map(ast_val_to_runtime_val).collect()),
        Value::Object(map) => {
            let mut res = crate::utils::collections::ObjectMap::default();
            for (k, val) in map.iter() {
                res.insert(k.clone(), ast_val_to_runtime_val(val));
            }
            RuntimeValue::Object(res)
        }
        Value::Tuple(t) => RuntimeValue::Tuple(t.iter().map(ast_val_to_runtime_val).collect()),
        Value::Set(s) => RuntimeValue::Set(s.iter().map(ast_val_to_runtime_val).collect()),
        Value::U8(n) => RuntimeValue::U8(*n),
        Value::U16(n) => RuntimeValue::U16(*n),
        Value::U32(n) => RuntimeValue::U32(*n),
        Value::U64(n) => RuntimeValue::U64(*n),
        Value::U128(n) => RuntimeValue::U128(*n),
        Value::I8(n) => RuntimeValue::I8(*n),
        Value::I16(n) => RuntimeValue::I16(*n),
        Value::I32(n) => RuntimeValue::I32(*n),
        Value::I64(n) => RuntimeValue::I64(*n),
        Value::I128(n) => RuntimeValue::I128(*n),
        Value::F32(n) => RuntimeValue::F32(*n),
        Value::F64(n) => RuntimeValue::F64(*n),
        Value::Null => RuntimeValue::Null,
        Value::Promise(id) => RuntimeValue::Promise(*id),
        _ => RuntimeValue::Null,
    }
}

fn title_case_namespace(ns: &str) -> String {
    let mut chars = ns.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_uppercase(), chars.as_str()),
        None => ns.to_string(),
    }
}

/// Names the static linker gives a standard module (`std:channel` → `__std_channel`).
fn stdlib_lookup_names(name: &str) -> Vec<String> {
    let mut names = vec![name.to_string()];
    if let Some(rest) = name.strip_prefix("__std_") {
        names.push(rest.to_string());
        names.push(format!("std:{rest}"));
        if rest.contains('_') {
            names.push(format!("std:{}", rest.replace('_', ":")));
        }
    } else if !name.starts_with("std:") && !name.starts_with("std::") {
        names.push(format!("std:{name}"));
    }
    names
}

/// Module object for a stdlib namespace, including linker aliases and the
/// phase 20/21 `std:*` modules the interpreter loads.
pub fn resolve_stdlib_namespace(name: &str) -> Option<Value> {
    for candidate in stdlib_lookup_names(name) {
        if let Some(module) =
            crate::stdlib::phase20_async::resolve_phase20_stdlib_module(&candidate)
        {
            return Some(module);
        }
        if let Some(module) =
            crate::runtime::stdlib_src::net_bridge::try_load_oop_net_module(&candidate)
        {
            return Some(module);
        }
        if let Some(module) =
            crate::backends::common::builtins::net_bridge::try_load_net_module(&candidate)
        {
            // `try_load_net_module` returns a backend `RuntimeValue`. Rebuild
            // the AST object so NativeFn / `__net_callable` members stay callable.
            if let Some(module) = runtime_module_to_ast(&module) {
                return Some(module);
            }
        }
    }
    None
}

fn runtime_module_to_ast(value: &RuntimeValue) -> Option<Value> {
    match value {
        RuntimeValue::Object(_) => Some(runtime_val_to_ast_val(value)),
        _ => None,
    }
}

fn phase21_http_namespace() -> Option<Value> {
    crate::stdlib::phase20_async::resolve_phase20_stdlib_module("std:http")
}

/// Call `namespace.method(...)`. Constructors stored as `__net_callable`
/// objects are invoked, matching `HTTP.Router()`.
pub fn call_stdlib_namespace_method(
    namespace: &str,
    method: &str,
    args: &[RuntimeValue],
) -> Option<Result<Value, String>> {
    let module = resolve_stdlib_namespace(namespace).or_else(|| {
        let stdlib = crate::runtime::stdlib_src::create_stdlib();
        let mut env = NoopEnv;
        stdlib
            .get(namespace)
            .and_then(|init| init(&mut env, vec![]).ok())
    })?;
    if let Some(result) = call_namespace_member(&module, method, args) {
        return Some(result);
    }
    // `import "std:http"` is normalized to `HTTP` by Cranelift, but
    // `server_new` lives on the phase 21 C-ABI namespace, not the OOP module.
    if namespace.eq_ignore_ascii_case("http") || namespace.eq_ignore_ascii_case("__std_http") {
        if let Some(http) = phase21_http_namespace() {
            return call_namespace_member(&http, method, args);
        }
    }
    None
}

fn call_namespace_member(
    module: &Value,
    method: &str,
    args: &[RuntimeValue],
) -> Option<Result<Value, String>> {
    let Value::Object(map) = module else {
        return None;
    };
    match map.get(method) {
        Some(Value::Function(native)) => {
            let ast_args: Vec<Value> = args.iter().map(runtime_val_to_ast_val).collect();
            let mut env = NoopEnv;
            Some(native.0(&mut env, ast_args))
        }
        Some(Value::Object(callable)) => {
            let Some(Value::Str(cname)) = callable.get("__net_callable") else {
                return None;
            };
            let adesh_args: Vec<adesh_runtime::RuntimeValue> = args
                .iter()
                .map(crate::backends::common::builtins::net_bridge::core_rv_to_adesh_rv)
                .collect();
            let result =
                adesh_runtime::net::obj_bridge::invoke_named_callable(cname, &adesh_args);
            Some(Ok(adesh_runtime_to_ast(&result)))
        }
        _ => None,
    }
}

fn adesh_runtime_to_ast(value: &adesh_runtime::RuntimeValue) -> Value {
    crate::runtime::stdlib_src::net_bridge::adesh_rv_to_value(value)
}

/// Generic dispatcher for standard library functions
pub fn dispatch_stdlib_builtin(name: &str, args: &[RuntimeValue]) -> RuntimeValue {
    // Bit intrinsics live on the interpreter `std` module object, not in
    // `create_stdlib()`. Accept bare names (`bit_count`) and `std.*` so
    // Cranelift `__call_method` / CallBuiltin fallbacks match Adesh NJIT.
    let intrinsic_name = name.strip_prefix("std.").unwrap_or(name);
    if let Some((_, intrinsic)) = crate::runtime::abi::bitwise::BitIntrinsic::ALL
        .iter()
        .find(|(n, _)| *n == intrinsic_name)
    {
        let ast_args: Vec<Value> = args
            .iter()
            // Skip a namespace/receiver object when present (`std.bit_count(x)`
            // via `__call_method` passes `[std_obj, x]`).
            .skip(usize::from(
                matches!(args.first(), Some(RuntimeValue::Object(_)))
                    && args.len() > intrinsic.arity(),
            ))
            .map(runtime_val_to_ast_val)
            .collect();
        // Prefer I64 for untyped Int so width-sensitive ops (byte_swap) match
        // interpreter / aot_std_call semantics.
        let ast_args: Vec<Value> = ast_args
            .into_iter()
            .map(|v| match v {
                Value::Number(n)
                    if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 =>
                {
                    Value::I64(n as i64)
                }
                other => other,
            })
            .collect();
        return match intrinsic.eval(&ast_args) {
            Ok(ret) => ast_val_to_runtime_val(&ret),
            Err(e) => {
                super::CURRENT_EXCEPTION.with(|exc| {
                    *exc.borrow_mut() = Some(RuntimeValue::String(e));
                });
                RuntimeValue::Null
            }
        };
    }

    let stdlib = crate::runtime::stdlib_src::create_stdlib();

    // `create_stdlib()` registers PascalCase namespaces (`Encoding.base64Encode`,
    // `Random.int`, `Crypto.sha256`). Builtin wrappers historically passed
    // lowercase spellings (`encoding.base64Encode`); resolve both, plus a
    // title-cased namespace fallback, so Cranelift CallBuiltin dispatch does
    // not silently return Null.
    let func = stdlib.get(name).or_else(|| {
        if let Some((ns, method)) = name.rsplit_once('.') {
            let titled = format!("{}.{}", title_case_namespace(ns), method);
            let lower = format!("{}.{}", ns.to_lowercase(), method);
            stdlib
                .get(&titled)
                .or_else(|| stdlib.get(&lower))
                .or_else(|| stdlib.get(&format!("{}.{}", ns.to_lowercase(), method)))
        } else {
            None
        }
    });

    if let Some(func) = func {
        let ast_args: Vec<Value> = args.iter().map(runtime_val_to_ast_val).collect();
        let mut env = NoopEnv;
        match func(&mut env, ast_args) {
            Ok(ret) => ast_val_to_runtime_val(&ret),
            Err(e) => {
                // Loud failure: silent Null previously hid real stdlib errors
                // and made three-engine parity look like "null receivers".
                super::CURRENT_EXCEPTION.with(|exc| {
                    *exc.borrow_mut() = Some(RuntimeValue::String(e));
                });
                RuntimeValue::Null
            }
        }
    } else if let Some((ns, method)) = name.rsplit_once('.') {
        // Factory namespaces (Parallel, Collections, …) register a module
        // object, not flat `Ns.method` entries. Resolve via the factory.
        let mut env = NoopEnv;
        let factory = stdlib.get(ns).or_else(|| {
            let titled = title_case_namespace(ns);
            stdlib
                .get(titled.as_str())
                .or_else(|| stdlib.get(&ns.to_lowercase()))
        });
        if let Some(init) = factory {
            match init(&mut env, vec![]) {
                Ok(Value::Object(map)) => {
                    if let Some(Value::Function(native)) = map.get(method) {
                        let ast_args: Vec<Value> =
                            args.iter().map(runtime_val_to_ast_val).collect();
                        return match native.0(&mut env, ast_args) {
                            Ok(ret) => ast_val_to_runtime_val(&ret),
                            Err(e) => {
                                super::CURRENT_EXCEPTION.with(|exc| {
                                    *exc.borrow_mut() = Some(RuntimeValue::String(e));
                                });
                                RuntimeValue::Null
                            }
                        };
                    }
                }
                Ok(_) | Err(_) => {}
            }
        }
        if let Some(result) = call_stdlib_namespace_method(ns, method, args) {
            return match result {
                Ok(ret) => ast_val_to_runtime_val(&ret),
                Err(e) => {
                    super::CURRENT_EXCEPTION.with(|exc| {
                        *exc.borrow_mut() = Some(RuntimeValue::String(e));
                    });
                    RuntimeValue::Null
                }
            };
        }
        super::CURRENT_EXCEPTION.with(|exc| {
            *exc.borrow_mut() = Some(RuntimeValue::String(format!(
                "unsupported stdlib builtin '{name}'"
            )));
        });
        RuntimeValue::Null
    } else {
        super::CURRENT_EXCEPTION.with(|exc| {
            *exc.borrow_mut() = Some(RuntimeValue::String(format!(
                "unsupported stdlib builtin '{name}'"
            )));
        });
        RuntimeValue::Null
    }
}

macro_rules! stdlib_wrapper {
    ($fn_name:ident, $name_str:expr) => {
        pub fn $fn_name(args: &[RuntimeValue]) -> RuntimeValue {
            dispatch_stdlib_builtin($name_str, args)
        }
    };
}

// FS Wrappers
stdlib_wrapper!(runtime_fs_read_file, "fs.readFile");
stdlib_wrapper!(runtime_fs_write_file, "fs.writeFile");
stdlib_wrapper!(runtime_fs_exists, "fs.exists");
stdlib_wrapper!(runtime_fs_unlink, "fs.unlink");
stdlib_wrapper!(runtime_fs_mkdir, "fs.mkdir");
stdlib_wrapper!(runtime_fs_read_dir, "fs.readDir");
stdlib_wrapper!(runtime_fs_stat, "fs.stat");
stdlib_wrapper!(runtime_fs_copy_file, "fs.copyFile");

// Crypto Wrappers
stdlib_wrapper!(runtime_crypto_hash, "crypto.hash");
stdlib_wrapper!(runtime_crypto_sha256, "crypto.sha256");
stdlib_wrapper!(runtime_crypto_md5, "crypto.md5");
stdlib_wrapper!(runtime_crypto_random_bytes, "crypto.randomBytes");
stdlib_wrapper!(runtime_crypto_encrypt, "crypto.encrypt");
stdlib_wrapper!(runtime_crypto_decrypt, "crypto.decrypt");

// Path Wrappers (create_stdlib registers both Path.* and path.*)
stdlib_wrapper!(runtime_path_join, "Path.join");
stdlib_wrapper!(runtime_path_resolve, "Path.resolve");
stdlib_wrapper!(runtime_path_dirname, "Path.dirname");
stdlib_wrapper!(runtime_path_basename, "Path.basename");
stdlib_wrapper!(runtime_path_extname, "Path.extname");
stdlib_wrapper!(runtime_path_is_absolute, "Path.isAbsolute");
stdlib_wrapper!(runtime_path_normalize, "Path.normalize");

// Env / Process / Time Wrappers
stdlib_wrapper!(runtime_env_get, "Env.get");
stdlib_wrapper!(runtime_env_has, "Env.has");
stdlib_wrapper!(runtime_process_id, "Process.processId");
stdlib_wrapper!(runtime_process_run, "Process.run");
stdlib_wrapper!(runtime_time_now_ms, "Time.now_ms");

// HTTP & Network Wrappers
stdlib_wrapper!(runtime_http_get, "http.get");
stdlib_wrapper!(runtime_http_post, "http.post");
stdlib_wrapper!(runtime_http_request, "http.request");
stdlib_wrapper!(runtime_http_fetch, "http.fetch");
stdlib_wrapper!(runtime_dns_lookup, "dns.lookup");
stdlib_wrapper!(runtime_dns_resolve, "dns.resolve");

// System Wrappers
stdlib_wrapper!(runtime_system_env, "system.env");
stdlib_wrapper!(runtime_system_args, "system.args");
stdlib_wrapper!(runtime_system_os, "system.os");
stdlib_wrapper!(runtime_system_arch, "system.arch");
stdlib_wrapper!(runtime_system_memory_info, "system.memoryInfo");
stdlib_wrapper!(runtime_system_exit, "system.exit");

// Random & Encoding Wrappers
stdlib_wrapper!(runtime_random_random, "random.random");
stdlib_wrapper!(runtime_random_int, "random.int");
stdlib_wrapper!(runtime_random_float, "random.float");
stdlib_wrapper!(runtime_random_uuid, "random.uuid");

stdlib_wrapper!(runtime_encoding_base64_encode, "encoding.base64Encode");
stdlib_wrapper!(runtime_encoding_base64_decode, "encoding.base64Decode");
stdlib_wrapper!(runtime_encoding_hex_encode, "encoding.hexEncode");
stdlib_wrapper!(runtime_encoding_hex_decode, "encoding.hexDecode");

stdlib_wrapper!(
    runtime_compression_gzip_compress,
    "compression.gzipCompress"
);
stdlib_wrapper!(
    runtime_compression_gzip_decompress,
    "compression.gzipDecompress"
);

stdlib_wrapper!(runtime_url_parse, "url.parse");
stdlib_wrapper!(runtime_url_format, "url.format");
stdlib_wrapper!(runtime_tls_connect, "tls.connect");

stdlib_wrapper!(runtime_simd_vector_add, "simd.vectorAdd");
stdlib_wrapper!(runtime_simd_vector_mul, "simd.vectorMul");
