//! File Utilities
//!
//! - `read_file(path)` loads file contents into a `Value::Str`
//! - `fileOpen(path, flags?, mode?)` opens a managed FD with an `__owner` RAII token
//! - `fileRelease(fd)` explicitly closes a managed FD (idempotent)
//!
//! Flags match the native ABI: 0=RDONLY, 1=WRONLY, 2=RDWR, plus O_CREAT/O_TRUNC/O_APPEND bits.
use crate::parsing::ast::{BuiltinEnv, NativeFn, Value};
use crate::stdlib::registry::BuiltinRegistry;
use std::sync::Arc;

fn make_owner_token(owner: Arc<adesh_runtime::sys_io::FileOwnerGuard>) -> Value {
    Value::Function(NativeFn(Arc::new(move |_env, _args| {
        let _keep_alive = &owner;
        Ok(Value::Null)
    })))
}

pub fn register(registry: &mut BuiltinRegistry) {
    registry.register(
        "read_file",
        "io",
        "Read file contents as string",
        builtin_read_file,
    );
    registry.register(
        "fileOpen",
        "io",
        "Open a managed file descriptor with RAII __owner token",
        builtin_file_open,
    );
    registry.register(
        "fileRelease",
        "io",
        "Release/close a managed file descriptor",
        builtin_file_release,
    );
    // Language-facing File wrapper (Phase 28): File.open / File.release
    registry.register(
        "File",
        "io",
        "File namespace with RAII-managed open/release",
        |_env, _args| Ok(build_file_module()),
    );
    registry.register(
        "File.open",
        "io",
        "Open a managed file and return {fd,__owner}",
        builtin_file_open,
    );
    registry.register(
        "File.release",
        "io",
        "Release a managed file descriptor",
        builtin_file_release,
    );
}

fn build_file_module() -> Value {
    let mut m = crate::utils::collections::ObjectMap::default();
    m.insert(
        "open".into(),
        Value::Function(NativeFn(Arc::new(|env, args| builtin_file_open(env, args)))),
    );
    m.insert(
        "release".into(),
        Value::Function(NativeFn(Arc::new(|env, args| {
            builtin_file_release(env, args)
        }))),
    );
    Value::Object(Arc::new(m))
}

fn builtin_read_file(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("read_file expects 1 arg".to_string());
    }
    let path = match &args[0] {
        Value::Str(x) => x.clone(),
        _ => return Err("read_file expects a string path".to_string()),
    };
    let s = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {}", path, e))?;
    Ok(Value::Str(s))
}

fn extract_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) | Value::F64(n) => Some(*n as i64),
        Value::F32(n) => Some(*n as i64),
        Value::I64(n) => Some(*n),
        Value::I32(n) => Some(*n as i64),
        Value::U64(n) => Some(*n as i64),
        Value::U32(n) => Some(*n as i64),
        _ => None,
    }
}

fn builtin_file_open(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("fileOpen(path, flags?, mode?)".into());
    }
    let path = match &args[0] {
        Value::Str(s) => s.clone(),
        _ => return Err("fileOpen expects a string path".into()),
    };
    let flags = args.get(1).and_then(extract_i64).unwrap_or(0);
    let mode = args.get(2).and_then(extract_i64).unwrap_or(0o644);
    let owner = adesh_runtime::sys_io::FileOwnerGuard::open(&path, flags, mode)
        .ok_or_else(|| format!("fileOpen failed for {path}"))?;
    let fd = owner.fd();
    let mut m = crate::utils::collections::ObjectMap::default();
    m.insert("fd".into(), Value::Number(fd as f64));
    m.insert("__owner".into(), make_owner_token(owner));
    Ok(Value::Object(Arc::new(m)))
}

fn builtin_file_release(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    let fd = args
        .first()
        .and_then(extract_i64)
        .ok_or("fileRelease requires fd")?;
    let ok = adesh_runtime::sys_io::fileRelease(fd) == 1;
    Ok(Value::Bool(ok))
}
