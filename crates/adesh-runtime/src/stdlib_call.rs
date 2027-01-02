//! AOT entry for free functions that compiled `.adesh` libraries call by name.
//!
//! Native lowering sends every builtin that is not a direct C ABI export
//! through `aot_stdlib_builtin_call`. The JIT resolves that symbol in the
//! compiler. An AOT binary links `libadesh_runtime`, so the same symbol has
//! to live here.

use crate::stream_io::arg_to_string;
use crate::{RuntimeValue, aot_store_value, unpack_aot_arg};

fn arg(args: &[u64], index: usize) -> u64 {
    args.get(index).copied().unwrap_or(0)
}

fn int_arg(raw: u64) -> i64 {
    match unpack_aot_arg(raw) {
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => n,
        RuntimeValue::U64(n) => n as i64,
        RuntimeValue::I32(n) => i64::from(n),
        RuntimeValue::U32(n) => i64::from(n),
        RuntimeValue::Bool(b) => i64::from(b),
        other => other.as_string().parse().unwrap_or(raw as i64),
    }
}

fn stored_argv() -> &'static std::sync::Mutex<Option<Vec<String>>> {
    static ARGV: std::sync::OnceLock<std::sync::Mutex<Option<Vec<String>>>> =
        std::sync::OnceLock::new();
    ARGV.get_or_init(|| std::sync::Mutex::new(None))
}

/// Record the process argument vector, including the executable name.
pub fn set_program_argv(args: Vec<String>) {
    *stored_argv().lock().unwrap_or_else(|e| e.into_inner()) = Some(args);
}

fn full_argv() -> Vec<String> {
    if let Some(args) = stored_argv()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return args;
    }
    std::env::args().collect()
}

fn program_args() -> Vec<String> {
    full_argv().into_iter().skip(1).collect()
}

fn executable_name() -> String {
    full_argv().into_iter().next().unwrap_or_default()
}

fn read_dotenv(path: &str) -> Result<Vec<(String, String)>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|_| format!("failed to read .env at {path}"))?;
    let mut out = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        let mut value = value.trim().to_string();
        if value.len() >= 2 && value.starts_with('"') && value.ends_with('"') {
            value = value[1..value.len() - 1]
                .replace("\\n", "\n")
                .replace("\\t", "\t")
                .replace("\\r", "\r");
        } else if value.len() >= 2 && value.starts_with('\'') && value.ends_with('\'') {
            value = value[1..value.len() - 1].to_string();
        } else if let Some(hash) = value.find('#') {
            if value[..hash].ends_with(' ') {
                value = value[..hash].trim_end().to_string();
            }
        }
        out.push((key.to_string(), value));
    }
    Ok(out)
}

fn dotenv_object(path: &str) -> u64 {
    match read_dotenv(path) {
        Ok(entries) => {
            let mut fields = crate::fields::FieldMap::new();
            for (key, value) in entries {
                fields.insert(key, RuntimeValue::String(value));
            }
            aot_store_value(RuntimeValue::Object(crate::shared::Shared::new(fields)))
        }
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}

fn env_from_file(path: u64) -> u64 {
    let path = if path == 0 {
        ".env".to_string()
    } else {
        arg_to_string(path)
    };
    dotenv_object(&path)
}

fn env_file_get(args: &[u64]) -> u64 {
    let key = arg_to_string(arg(args, 0));
    let default = arg(args, 1);
    let path = if args.len() >= 3 {
        arg_to_string(arg(args, 2))
    } else {
        ".env".to_string()
    };
    match read_dotenv(&path) {
        Ok(entries) => entries
            .into_iter()
            .find(|(name, _)| name == &key)
            .map(|(_, value)| aot_store_value(RuntimeValue::String(value)))
            .unwrap_or(default),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}

fn env_runtime_load(args: &[u64]) -> u64 {
    let overwrite = matches!(
        unpack_aot_arg(arg(args, 1)),
        RuntimeValue::Bool(true) | RuntimeValue::Int(1)
    );
    let entries = match unpack_aot_arg(arg(args, 0)) {
        RuntimeValue::Object(fields) => fields
            .into_iter()
            .filter_map(|(key, value)| match value {
                RuntimeValue::String(text) => Some((key.to_string(), text)),
                _ => None,
            })
            .collect::<Vec<_>>(),
        RuntimeValue::String(path) => match read_dotenv(&path) {
            Ok(entries) => entries,
            Err(message) => {
                eprintln!("{message}");
                std::process::exit(1);
            }
        },
        _ => {
            eprintln!("envRuntimeLoad expects object or string path");
            std::process::exit(1);
        }
    };
    let mut loaded = 0i64;
    for (key, value) in entries {
        let present = crate::env_builtins::overlay_get(&key).is_some()
            || std::env::var(&key).is_ok();
        if overwrite || !present {
            crate::env_builtins::overlay_set(key, Some(value));
            loaded += 1;
        }
    }
    aot_store_value(RuntimeValue::Int(loaded))
}

/// Argument vector without the executable name. `Env.adesh` calls this by name.
#[unsafe(no_mangle)]
pub extern "C" fn args() -> u64 {
    crate::ffi_guard(|| string_array(program_args()))
}

/// Count of arguments without the executable name.
#[unsafe(no_mangle)]
pub extern "C" fn argc() -> u64 {
    crate::ffi_guard(|| aot_store_value(RuntimeValue::Int(program_args().len() as i64)))
}

fn string_array(values: Vec<String>) -> u64 {
    aot_store_value(RuntimeValue::Array(
        values.into_iter().map(RuntimeValue::String).collect(),
    ))
}

/// Call a free stdlib function by name.
///
/// # Safety
/// `args_ptr` must be null or point to `arg_count` readable words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_stdlib_builtin_call(
    name_handle: u64,
    args_ptr: *const u64,
    arg_count: usize,
) -> u64 {
    crate::ffi_guard(|| {
        let name = arg_to_string(name_handle);
        let args = if args_ptr.is_null() || arg_count == 0 {
            &[][..]
        } else {
            unsafe { std::slice::from_raw_parts(args_ptr, arg_count) }
        };
        dispatch(&name, args)
    })
}

fn dispatch(name: &str, args: &[u64]) -> u64 {
    match name {
        "envGet" => crate::envGet(arg(args, 0), arg(args, 1)),
        "envHas" => crate::envHas(arg(args, 0)),
        "envSet" => crate::envSet(arg(args, 0), arg(args, 1)),
        "envRemove" | "envUnset" => crate::envRemove(arg(args, 0)),
        "args" | "argv" => string_array(program_args()),
        "argc" | "argsCount" => aot_store_value(RuntimeValue::Int(program_args().len() as i64)),
        "arg" => {
            let index = int_arg(arg(args, 0));
            match program_args().get(index.max(0) as usize) {
                Some(value) if index >= 0 => aot_store_value(RuntimeValue::String(value.clone())),
                _ => aot_store_value(RuntimeValue::Null),
            }
        }
        "execName" => aot_store_value(RuntimeValue::String(executable_name())),
        "env" => crate::envGet(
            arg(args, 0),
            if args.len() > 1 {
                arg(args, 1)
            } else {
                aot_store_value(RuntimeValue::Null)
            },
        ),
        "envFromFile" => env_from_file(arg(args, 0)),
        "envFileGet" => env_file_get(args),
        "envRuntimeLoad" => env_runtime_load(args),
        "processSpawn" => crate::processSpawn(
            arg(args, 0),
            arg(args, 1),
            arg(args, 2),
            arg(args, 3),
            arg(args, 4),
        ),
        "processWait" => crate::processWait(int_arg(arg(args, 0)) as u64),
        "processWaitTimeout" => {
            crate::processWaitTimeout(int_arg(arg(args, 0)) as u64, int_arg(arg(args, 1)) as u64)
        }
        "processRelease" => crate::processRelease(int_arg(arg(args, 0)) as u64),
        "processTerminate" => crate::processTerminate(int_arg(arg(args, 0)) as u64),
        "processKill" => {
            crate::processKill(int_arg(arg(args, 0)) as u64, int_arg(arg(args, 1)) as u64)
        }
        "processReadStdout" => crate::processReadStdout(int_arg(arg(args, 0)) as u64),
        "processReadStderr" => crate::processReadStderr(int_arg(arg(args, 0)) as u64),
        "processWriteStdin" => {
            crate::processWriteStdin(int_arg(arg(args, 0)) as u64, arg(args, 1))
        }
        "processWriteLine" => crate::processWriteLine(int_arg(arg(args, 0)) as u64, arg(args, 1)),
        "processReadLine" => crate::processReadLine(int_arg(arg(args, 0)) as u64),
        "processReadBytes" => {
            crate::processReadBytes(int_arg(arg(args, 0)) as u64, arg(args, 1))
        }
        "processGetInfo" => crate::processGetInfo(arg(args, 0)),
        "io_stdout_write" => crate::io_stdout_write(arg(args, 0)),
        "io_stderr_write" => crate::io_stderr_write(arg(args, 0)),
        "path_sep" => crate::path_sep(),
        "path_is_windows" => crate::path_is_windows(),
        "path_current" => crate::path_current(),
        _ => {
            eprintln!("unsupported stdlib builtin '{name}'");
            std::process::exit(1);
        }
    }
}
