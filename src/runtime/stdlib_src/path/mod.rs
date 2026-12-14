use crate::parsing::ast::{BuiltinEnv, NativeFn, Value};
use crate::stdlib::registry::BuiltinRegistry;
use rustc_hash::FxHashMap as HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn ensure_arity(actual: usize, expected: usize, sig: &str) -> Result<(), String> {
    if actual != expected {
        Err(format!("{sig} expected {expected} arguments, got {actual}"))
    } else {
        Ok(())
    }
}

fn expect_str(v: &Value, name: &str) -> Result<String, String> {
    match v {
        Value::Str(s) => Ok(s.clone()),
        Value::Instance(inst) => {
            if let Ok(fields) = inst.fields.read()
                && let Some(Value::Str(s)) = fields.get("_raw").or_else(|| fields.get("_path"))
            {
                return Ok(s.clone());
            }
            Ok(inst.class_name.clone())
        }
        Value::Object(map) => {
            if let Some(Value::Str(s)) = map.get("_raw").or_else(|| map.get("_path")) {
                return Ok(s.clone());
            }
            Err(format!("{name} must be a string or Path"))
        }
        _ => Err(format!("{name} must be a string")),
    }
}

fn builtin_path_sep(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 0, "path_sep()")?;
    Ok(Value::Str(std::path::MAIN_SEPARATOR.to_string()))
}

fn builtin_path_is_windows(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 0, "path_is_windows()")?;
    Ok(Value::Bool(cfg!(windows)))
}

fn builtin_path_current(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 0, "path_current()")?;
    let cwd =
        std::env::current_dir().map_err(|e| format!("failed to get current directory: {e}"))?;
    Ok(Value::Str(cwd.to_string_lossy().to_string()))
}

fn builtin_path_home(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 0, "path_home()")?;
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| {
            if cfg!(windows) {
                r"C:\Users\Default".to_string()
            } else {
                "/home/user".to_string()
            }
        });
    Ok(Value::Str(home))
}

fn builtin_path_temp(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 0, "path_temp()")?;
    Ok(Value::Str(
        std::env::temp_dir().to_string_lossy().to_string(),
    ))
}

fn builtin_path_executable(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 0, "path_executable()")?;
    let exe = std::env::current_exe().map_err(|e| format!("failed to get executable path: {e}"))?;
    Ok(Value::Str(exe.to_string_lossy().to_string()))
}

fn builtin_path_canonicalize(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 1, "path_canonicalize(path)")?;
    let p_str = expect_str(&args[0], "path")?;
    let can = Path::new(&p_str)
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize '{p_str}': {e}"))?;
    Ok(Value::Str(can.to_string_lossy().to_string()))
}

fn builtin_path_basename(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 1, "Path.basename(path)")?;
    let path = expect_str(&args[0], "path")?;
    let b = Path::new(&path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    Ok(Value::Str(b.to_string()))
}

fn builtin_path_dirname(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 1, "Path.dirname(path)")?;
    let path = expect_str(&args[0], "path")?;
    let d = Path::new(&path)
        .parent()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    // The language-level Path type normalizes separators to the host
    // convention. Keep the NativeFn implementation observably identical.
    #[cfg(windows)]
    let d = d.replace('/', "\\");
    Ok(Value::Str(d))
}

fn builtin_path_extname(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 1, "Path.extname(path)")?;
    let path = expect_str(&args[0], "path")?;
    let e = Path::new(&path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    Ok(Value::Str(e.to_string()))
}

fn builtin_path_normalize(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 1, "Path.normalize(path)")?;
    let path = expect_str(&args[0], "path")?;
    let mut out = PathBuf::new();
    for comp in Path::new(&path).components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    Ok(Value::Str(out.to_string_lossy().to_string()))
}

fn builtin_path_is_absolute(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    ensure_arity(args.len(), 1, "Path.isAbsolute(path)")?;
    let path = expect_str(&args[0], "path")?;
    Ok(Value::Bool(Path::new(&path).is_absolute()))
}

fn builtin_path_join(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("Path.join(a, b, ...)".into());
    }
    let parts: Result<Vec<String>, _> = args.iter().map(|v| expect_str(v, "part")).collect();
    let parts = parts?;
    let mut p = PathBuf::new();
    for s in parts {
        p = p.join(s);
    }
    Ok(Value::Str(p.to_string_lossy().to_string()))
}

fn builtin_path_resolve(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("Path.resolve(a, ...)".into());
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut p = cwd;
    for arg in &args {
        let s = expect_str(arg, "part")?;
        let next = PathBuf::from(&s);
        if next.is_absolute() {
            p = next;
        } else {
            p = p.join(next);
        }
    }
    Ok(Value::Str(p.to_string_lossy().to_string()))
}

/// Shared NativeFn module object for `import Path` / Cranelift `jit_get_stdlib_module`.
pub fn build_path_module_object() -> Value {
    let mut methods = HashMap::default();
    methods.insert(
        "basename".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_basename))),
    );
    methods.insert(
        "dirname".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_dirname))),
    );
    methods.insert(
        "extname".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_extname))),
    );
    methods.insert(
        "normalize".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_normalize))),
    );
    methods.insert(
        "isAbsolute".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_is_absolute))),
    );
    methods.insert(
        "join".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_join))),
    );
    methods.insert(
        "resolve".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_resolve))),
    );
    methods.insert(
        "sep".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_sep))),
    );
    methods.insert(
        "current".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_current))),
    );
    methods.insert(
        "home".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_home))),
    );
    methods.insert(
        "temp".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_temp))),
    );
    methods.insert(
        "executable".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_executable))),
    );
    methods.insert(
        "canonicalize".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_path_canonicalize))),
    );
    Value::Object(Arc::new(methods))
}

pub fn register_all(registry: &mut BuiltinRegistry) {
    registry.register(
        "path_sep",
        "path",
        "Get main path separator",
        builtin_path_sep,
    );
    registry.register(
        "path_is_windows",
        "path",
        "Check if OS is Windows",
        builtin_path_is_windows,
    );
    registry.register(
        "path_current",
        "path",
        "Get current working directory",
        builtin_path_current,
    );
    registry.register(
        "path_home",
        "path",
        "Get user home directory",
        builtin_path_home,
    );
    registry.register(
        "path_temp",
        "path",
        "Get system temporary directory",
        builtin_path_temp,
    );
    registry.register(
        "path_executable",
        "path",
        "Get current executable path",
        builtin_path_executable,
    );
    registry.register(
        "path_canonicalize",
        "path",
        "Canonicalize path using filesystem",
        builtin_path_canonicalize,
    );

    // Flat Path.* / path.* surface for CallBuiltin + create_stdlib lookups.
    let path_methods: &[(
        &str,
        &str,
        fn(&mut dyn BuiltinEnv, Vec<Value>) -> Result<Value, String>,
    )] = &[
        ("basename", "Basename of a path", builtin_path_basename),
        ("dirname", "Directory name of a path", builtin_path_dirname),
        ("extname", "Extension of a path", builtin_path_extname),
        ("normalize", "Normalize a path", builtin_path_normalize),
        (
            "isAbsolute",
            "Whether a path is absolute",
            builtin_path_is_absolute,
        ),
        ("join", "Join path segments", builtin_path_join),
        ("resolve", "Resolve path segments", builtin_path_resolve),
    ];
    for (method, doc, f) in path_methods {
        registry.register(&format!("Path.{method}"), "path", doc, *f);
        registry.register(&format!("path.{method}"), "path", doc, *f);
    }

    registry.register(
        "Path",
        "path",
        "Path namespace for string path helpers",
        |_env, _args| Ok(build_path_module_object()),
    );
}
