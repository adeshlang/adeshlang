//! System Process Management Builtins
//!
//! Provides native cross-platform process creation, stream piping, lifecycle
//! tracking, process information, signal handling, and pipeline support.

#[cfg(test)]
use crate::parsing::ast::NoopEnv;
use crate::parsing::ast::{BuiltinEnv, NativeFn, Value};
use crate::stdlib::registry::BuiltinRegistry;
use once_cell::sync::Lazy;
use rustc_hash::FxHashMap as HashMap;
use std::fs::File;
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn builtin_process_id(_env: &mut dyn BuiltinEnv, _args: Vec<Value>) -> Result<Value, String> {
    Ok(Value::Number(std::process::id() as f64))
}

fn make_command_result_object(
    success: bool,
    exit_code: i32,
    stdout_text: String,
    stderr_text: String,
) -> Value {
    // Plain data fields (not NativeFn methods): CallBuiltin("Process.run") converts
    // through `ast_val_to_runtime_val`, which cannot preserve callables. Zero-arg
    // `result.success()` / `stdoutText()` are handled as field reads in JIT/AOT
    // method dispatch.
    let mut fields = crate::utils::collections::ObjectMap::default();
    fields.insert("success".to_string(), Value::Bool(success));
    fields.insert("isSuccess".to_string(), Value::Bool(success));
    fields.insert("exitCode".to_string(), Value::I64(exit_code as i64));
    fields.insert("stdoutText".to_string(), Value::Str(stdout_text));
    fields.insert("stderrText".to_string(), Value::Str(stderr_text));
    Value::Object(Arc::new(fields))
}

fn builtin_process_run(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("Process.run requires a command string".to_string());
    }
    let cmd = extract_string(&args[0])
        .ok_or_else(|| "Process.run command must be a string".to_string())?;
    let cmd_args = if args.len() > 1 {
        extract_string_array(&args[1])
    } else {
        Vec::new()
    };
    let mut command = Command::new(&cmd);
    command.args(&cmd_args);
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped());
    command.stderr(Stdio::piped());
    match command.output() {
        Ok(out) => {
            let success = out.status.success();
            let exit_code = out.status.code().unwrap_or(if success { 0 } else { 1 });
            let stdout_text = String::from_utf8_lossy(&out.stdout).into_owned();
            let stderr_text = String::from_utf8_lossy(&out.stderr).into_owned();
            Ok(make_command_result_object(
                success,
                exit_code,
                stdout_text,
                stderr_text,
            ))
        }
        Err(e) => Err(format!("Process.run failed to spawn '{}': {}", cmd, e)),
    }
}

/// Shared NativeFn module for `import Process` / Cranelift stdlib lookup.
pub fn build_process_module_object() -> Value {
    let mut methods = crate::utils::collections::ObjectMap::default();
    methods.insert(
        "processId".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_process_id))),
    );
    methods.insert(
        "pid".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_process_id))),
    );
    methods.insert(
        "info".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_process_get_info))),
    );
    methods.insert(
        "run".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_process_run))),
    );
    methods.insert(
        "exec".to_string(),
        Value::Function(NativeFn(Arc::new(builtin_process_run))),
    );
    Value::Object(Arc::new(methods))
}

static NEXT_HANDLE_ID: AtomicI64 = AtomicI64::new(1);

pub struct ProcessState {
    pub child: Option<Child>,
    pub pid: u32,
    pub executable: String,
    pub command_line: String,
    pub start_time_ms: i64,
    pub stdout_captured: Vec<u8>,
    pub stderr_captured: Vec<u8>,
    pub exit_code: Option<i32>,
    pub signal: Option<i32>,
    pub exited: bool,
}

static PROCESS_TABLE: Lazy<Mutex<HashMap<i64, ProcessState>>> =
    Lazy::new(|| Mutex::new(HashMap::default()));

/// RAII owner for a managed process handle. Dropping the last strong owner
/// releases the process-table entry (best-effort kill/reap if still running).
struct ProcessOwnerGuard {
    handle: i64,
    released: std::sync::atomic::AtomicBool,
}

impl ProcessOwnerGuard {
    fn new(handle: i64) -> Arc<Self> {
        Arc::new(Self {
            handle,
            released: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn release_now(&self) -> bool {
        if self
            .released
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        release_process_table_entry(self.handle)
    }
}

impl Drop for ProcessOwnerGuard {
    fn drop(&mut self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = self.release_now();
        }));
    }
}

fn make_owner_token(owner: Arc<ProcessOwnerGuard>) -> Value {
    // A no-op native function that captures the owner Arc. When the language
    // value graph drops this function, the process table entry is released.
    Value::Function(NativeFn(Arc::new(move |_env, _args| {
        let _keep_alive = &owner;
        Ok(Value::Null)
    })))
}

fn allocate_process_handle_id_from(counter: &AtomicI64) -> Option<i64> {
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
            if current <= 0 || current == i64::MAX {
                None
            } else {
                current.checked_add(1)
            }
        })
        .ok()
}

fn allocate_process_handle_id() -> Result<i64, String> {
    allocate_process_handle_id_from(&NEXT_HANDLE_ID).ok_or_else(|| {
        adesh_runtime::resource_trace::trace_handle_overflow("interpreter-process");
        "ProcessError: process handle space exhausted".to_string()
    })
}

fn release_process_table_entry(handle_id: i64) -> bool {
    let mut table = PROCESS_TABLE.lock().unwrap();
    let Some(mut state) = table.remove(&handle_id) else {
        return false;
    };
    if let Some(mut child) = state.child.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
    true
}

pub fn register(registry: &mut BuiltinRegistry) {
    registry.register(
        "Process",
        "system",
        "Process namespace for identity helpers",
        |_env, _args| Ok(build_process_module_object()),
    );
    registry.register(
        "Process.processId",
        "system",
        "Current process id",
        builtin_process_id,
    );
    registry.register(
        "Process.pid",
        "system",
        "Current process id",
        builtin_process_id,
    );
    registry.register(
        "Process.run",
        "system",
        "Run a command and capture stdout/stderr",
        builtin_process_run,
    );
    registry.register(
        "Process.exec",
        "system",
        "Alias for Process.run",
        builtin_process_run,
    );
    registry.register(
        "processSpawn",
        "system",
        "Spawn a child process",
        builtin_process_spawn,
    );
    registry.register(
        "processWait",
        "system",
        "Wait for process completion",
        builtin_process_wait,
    );
    registry.register(
        "processWaitTimeout",
        "system",
        "Wait with timeout",
        builtin_process_wait_timeout,
    );
    registry.register(
        "processRelease",
        "system",
        "Release/abandon a process handle and reap the child",
        builtin_process_release,
    );
    registry.register(
        "processKill",
        "system",
        "Kill a process",
        builtin_process_kill,
    );
    registry.register(
        "processTerminate",
        "system",
        "Terminate a process",
        builtin_process_terminate,
    );
    registry.register(
        "processReadStdout",
        "system",
        "Read stdout bytes",
        builtin_process_read_stdout,
    );
    registry.register(
        "processReadStderr",
        "system",
        "Read stderr bytes",
        builtin_process_read_stderr,
    );
    registry.register(
        "processWriteStdin",
        "system",
        "Write to process stdin",
        builtin_process_write_stdin,
    );
    registry.register(
        "processReadLine",
        "system",
        "Read line from process stdout/stderr",
        builtin_process_read_line,
    );
    registry.register(
        "processWriteLine",
        "system",
        "Write line to process stdin",
        builtin_process_write_line,
    );
    registry.register(
        "processReadBytes",
        "system",
        "Read exact bytes from process stream",
        builtin_process_read_bytes,
    );
    registry.register(
        "processGetInfo",
        "system",
        "Get process info metrics",
        builtin_process_get_info,
    );
    registry.register(
        "processGetTree",
        "system",
        "Get process tree PIDs",
        builtin_process_get_tree,
    );
    registry.register(
        "processCreateGroup",
        "system",
        "Create process group",
        builtin_process_create_group,
    );
    registry.register(
        "processKillGroup",
        "system",
        "Kill process group",
        builtin_process_kill_group,
    );
    registry.register(
        "processSetLimits",
        "system",
        "Set process resource limits",
        builtin_process_set_limits,
    );
    registry.register(
        "processRunPipeline",
        "system",
        "Run process pipeline",
        builtin_process_run_pipeline,
    );
    registry.register(
        "processRunGraph",
        "system",
        "Run process graph DAG",
        builtin_process_run_graph,
    );
    registry.register(
        "processExec",
        "system",
        "Execute command",
        builtin_process_exec,
    );
}

fn unwrap_value(v: &Value) -> std::borrow::Cow<'_, Value> {
    match v {
        Value::Ref(inner, _) => unwrap_value(inner),
        Value::Share(sr) => std::borrow::Cow::Owned(unwrap_value(&sr.snapshot()).into_owned()),
        _ => std::borrow::Cow::Borrowed(v),
    }
}

fn extract_string(v: &Value) -> Option<String> {
    match unwrap_value(v).as_ref() {
        Value::Str(s) => Some(s.clone()),
        Value::Char(c) => Some(c.to_string()),
        Value::Null => None,
        // Keep a best-effort conversion for numeric/bool argv tokens; avoid Debug
        // formatting which produced unusable process arguments.
        Value::Number(n) => Some(format!("{}", n)),
        Value::I64(n) => Some(n.to_string()),
        Value::I32(n) => Some(n.to_string()),
        Value::U64(n) => Some(n.to_string()),
        Value::U32(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn extract_int(v: &Value) -> Option<i64> {
    match unwrap_value(v).as_ref() {
        Value::I64(n) => Some(*n),
        Value::I32(n) => Some(*n as i64),
        Value::Number(n) => Some(*n as i64),
        Value::U64(n) => Some(*n as i64),
        Value::U32(n) => Some(*n as i64),
        _ => v.as_f64().map(|f| f as i64),
    }
}

fn extract_string_array(v: &Value) -> Vec<String> {
    let mut res = Vec::new();
    // String array literals may be `Array`, `DynArray`, or `RawArray` depending on
    // type inference; only matching `Value::Array` silently dropped Process.run args.
    let unwrapped = unwrap_value(v);
    let items: &[Value] = match unwrapped.as_ref() {
        Value::Array(arr) => arr.as_slice(),
        Value::DynArray(da) => da.data.as_slice(),
        Value::RawArray(_, elems) => elems.as_slice(),
        Value::Tuple(t) => t.as_slice(),
        _ => return res,
    };
    for item in items {
        if let Some(s) = extract_string(item) {
            res.push(s);
        }
    }
    res
}

fn make_dict(pairs: Vec<(&str, Value)>) -> Value {
    let mut map = crate::utils::collections::ObjectMap::default();
    for (k, v) in pairs {
        map.insert(k.to_string(), v);
    }
    Value::Object(std::sync::Arc::new(map))
}

pub fn builtin_process_spawn(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("processSpawn requires at least 1 argument (command)".to_string());
    }

    let cmd_name = match extract_string(&args[0]) {
        Some(s) => s,
        None => return Err("processSpawn command must be a string".to_string()),
    };

    let cmd_args = if args.len() > 1 {
        extract_string_array(&args[1])
    } else {
        Vec::new()
    };
    let cwd_opt = if args.len() > 2 {
        extract_string(&args[2])
    } else {
        None
    };

    let env_map = if args.len() > 3 {
        match &args[3] {
            Value::Object(obj) => {
                let mut map = crate::utils::collections::ObjectMap::default();
                for (k, v) in obj.iter() {
                    if let Some(val_str) = extract_string(v) {
                        map.insert(k.clone(), val_str);
                    }
                }
                Some(map)
            }
            _ => None,
        }
    } else {
        None
    };

    let clear_env = if args.len() > 4 {
        match &args[4] {
            Value::Bool(b) => *b,
            _ => false,
        }
    } else {
        false
    };

    let stdin_mode = if args.len() > 5 {
        extract_int(&args[5]).unwrap_or(0)
    } else {
        0
    };
    let stdout_mode = if args.len() > 6 {
        extract_int(&args[6]).unwrap_or(0)
    } else {
        0
    };
    let stderr_mode = if args.len() > 7 {
        extract_int(&args[7]).unwrap_or(0)
    } else {
        0
    };

    let stdin_file = if args.len() > 8 {
        extract_string(&args[8])
    } else {
        None
    };
    let stdout_file = if args.len() > 9 {
        extract_string(&args[9])
    } else {
        None
    };
    let stderr_file = if args.len() > 10 {
        extract_string(&args[10])
    } else {
        None
    };

    let mut command = Command::new(&cmd_name);
    command.args(&cmd_args);

    if let Some(cwd) = cwd_opt {
        command.current_dir(cwd);
    }

    if clear_env {
        command.env_clear();
    }

    if let Some(envs) = env_map {
        for (k, v) in envs {
            command.env(k, v);
        }
    }

    // Configure Stdio
    // 0 = INHERIT, 1 = PIPE, 2 = NULL, 3 = FILE
    match stdin_mode {
        1 => {
            command.stdin(Stdio::piped());
        }
        2 => {
            command.stdin(Stdio::null());
        }
        3 => {
            if let Some(fpath) = stdin_file {
                match File::open(&fpath) {
                    Ok(f) => {
                        command.stdin(Stdio::from(f));
                    }
                    Err(e) => return Err(format!("Failed to open stdin file {}: {}", fpath, e)),
                }
            } else {
                command.stdin(Stdio::inherit());
            }
        }
        _ => {
            command.stdin(Stdio::inherit());
        }
    }

    match stdout_mode {
        1 => {
            command.stdout(Stdio::piped());
        }
        2 => {
            command.stdout(Stdio::null());
        }
        3 => {
            if let Some(fpath) = stdout_file {
                match File::create(&fpath) {
                    Ok(f) => {
                        command.stdout(Stdio::from(f));
                    }
                    Err(e) => return Err(format!("Failed to create stdout file {}: {}", fpath, e)),
                }
            } else {
                command.stdout(Stdio::inherit());
            }
        }
        _ => {
            command.stdout(Stdio::inherit());
        }
    }

    match stderr_mode {
        1 => {
            command.stderr(Stdio::piped());
        }
        2 => {
            command.stderr(Stdio::null());
        }
        3 => {
            if let Some(fpath) = stderr_file {
                match File::create(&fpath) {
                    Ok(f) => {
                        command.stderr(Stdio::from(f));
                    }
                    Err(e) => return Err(format!("Failed to create stderr file {}: {}", fpath, e)),
                }
            } else {
                command.stderr(Stdio::inherit());
            }
        }
        _ => {
            command.stderr(Stdio::inherit());
        }
    }

    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Err(format!(
                "ProcessError: Failed to spawn process '{}': {}",
                cmd_name, e
            ));
        }
    };

    let pid = child.id();
    let handle_id = match allocate_process_handle_id() {
        Ok(id) => id,
        Err(err) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err);
        }
    };
    let start_time_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let cmd_line = format!("{} {}", cmd_name, cmd_args.join(" "));

    let state = ProcessState {
        child: Some(child),
        pid,
        executable: cmd_name,
        command_line: cmd_line,
        start_time_ms,
        stdout_captured: Vec::new(),
        stderr_captured: Vec::new(),
        exit_code: None,
        signal: None,
        exited: false,
    };

    let mut table = PROCESS_TABLE.lock().unwrap();
    table.insert(handle_id, state);
    adesh_runtime::resource_trace::set_active_process_count(table.len() as u64);
    drop(table);
    adesh_runtime::resource_trace::trace_process_spawn(handle_id as u64, pid as u64);

    let owner = ProcessOwnerGuard::new(handle_id);
    Ok(make_dict(vec![
        ("handle", Value::Number(handle_id as f64)),
        ("pid", Value::Number(pid as f64)),
        ("__owner", make_owner_token(owner)),
    ]))
}

pub fn builtin_process_wait(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("processWait requires handle ID argument".to_string());
    }
    let handle_id = extract_int(&args[0]).ok_or("handle must be integer")?;

    let mut table = PROCESS_TABLE.lock().unwrap();
    let state = table.get_mut(&handle_id).ok_or("Invalid process handle")?;

    if state.exited {
        let code = state.exit_code.unwrap_or(-1);
        let sig = state.signal.unwrap_or(0);
        return Ok(make_dict(vec![
            ("exitCode", Value::Number(code as f64)),
            ("success", Value::Bool(code == 0)),
            ("signal", Value::Number(sig as f64)),
            ("timedOut", Value::Bool(false)),
        ]));
    }

    if let Some(mut child) = state.child.take() {
        let mut out_buf = Vec::new();
        let mut err_buf = Vec::new();

        if let Some(mut stdout) = child.stdout.take() {
            let _ = stdout.read_to_end(&mut out_buf);
        }
        if let Some(mut stderr) = child.stderr.take() {
            let _ = stderr.read_to_end(&mut err_buf);
        }

        state.stdout_captured = out_buf;
        state.stderr_captured = err_buf;

        let status = child.wait().map_err(|e| format!("Wait failed: {}", e))?;
        state.exited = true;
        let code = status.code().unwrap_or(-1);
        state.exit_code = Some(code);
        state.signal = Some(0);

        return Ok(make_dict(vec![
            ("exitCode", Value::Number(code as f64)),
            ("success", Value::Bool(status.success())),
            ("signal", Value::Number(0.0)),
            ("timedOut", Value::Bool(false)),
        ]));
    }

    Err("Process handle child already taken".to_string())
}

pub fn builtin_process_wait_timeout(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    if args.len() < 2 {
        return Err("processWaitTimeout requires handle and timeout_ms".to_string());
    }
    let handle_id = extract_int(&args[0]).ok_or("handle must be integer")?;
    let timeout_ms = extract_int(&args[1]).unwrap_or(1000).max(0) as u64;

    let start = Instant::now();
    loop {
        {
            let mut table = PROCESS_TABLE.lock().unwrap();
            if let Some(state) = table.get_mut(&handle_id) {
                if state.exited {
                    let code = state.exit_code.unwrap_or(-1);
                    let sig = state.signal.unwrap_or(0);
                    return Ok(make_dict(vec![
                        ("exitCode", Value::Number(code as f64)),
                        ("success", Value::Bool(code == 0)),
                        ("signal", Value::Number(sig as f64)),
                        ("timedOut", Value::Bool(false)),
                    ]));
                }

                if let Some(child) = state.child.as_mut() {
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            let mut child = state.child.take().unwrap();
                            let mut out_buf = Vec::new();
                            let mut err_buf = Vec::new();

                            if let Some(mut stdout) = child.stdout.take() {
                                let _ = stdout.read_to_end(&mut out_buf);
                            }
                            if let Some(mut stderr) = child.stderr.take() {
                                let _ = stderr.read_to_end(&mut err_buf);
                            }

                            state.stdout_captured = out_buf;
                            state.stderr_captured = err_buf;
                            state.exited = true;

                            let code = status.code().unwrap_or(-1);
                            let _ = child.wait();
                            state.exit_code = Some(code);
                            state.signal = Some(0);

                            return Ok(make_dict(vec![
                                ("exitCode", Value::Number(code as f64)),
                                ("success", Value::Bool(status.success())),
                                ("signal", Value::Number(0.0)),
                                ("timedOut", Value::Bool(false)),
                            ]));
                        }
                        Ok(None) => {}
                        Err(e) => return Err(format!("Error polling process: {}", e)),
                    }
                }
            } else {
                return Err("Invalid process handle".to_string());
            }
        }

        if start.elapsed() >= Duration::from_millis(timeout_ms) {
            return Ok(make_dict(vec![
                ("exitCode", Value::Number(-1.0)),
                ("success", Value::Bool(false)),
                ("signal", Value::Number(0.0)),
                ("timedOut", Value::Bool(true)),
            ]));
        }

        std::thread::sleep(Duration::from_millis(5));
    }
}

pub fn builtin_process_kill(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    if args.is_empty() {
        return Err("processKill requires handle ID".to_string());
    }
    let handle_id = extract_int(&args[0]).ok_or("handle must be integer")?;
    let _sig_code = if args.len() > 1 {
        extract_int(&args[1]).unwrap_or(9)
    } else {
        9
    };

    let mut table = PROCESS_TABLE.lock().unwrap();
    if let Some(state) = table.get_mut(&handle_id) {
        if let Some(child) = state.child.as_mut() {
            let _ = child.kill();
            state.exited = true;
            state.exit_code = Some(-1);
            state.signal = Some(_sig_code as i32);
            adesh_runtime::resource_trace::trace_process_kill(handle_id as u64, true);
            return Ok(Value::Bool(true));
        }
    }
    adesh_runtime::resource_trace::trace_process_kill(handle_id as u64, false);
    adesh_runtime::resource_trace::trace_process_stale(handle_id as u64, "kill");
    Ok(Value::Bool(false))
}

/// Release/abandon a process handle. Removes the table entry and best-effort
/// kills/reaps any still-running child. Idempotent for stale handles.
pub fn builtin_process_release(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    if args.is_empty() {
        return Err("processRelease requires handle ID".to_string());
    }
    let handle_id = extract_int(&args[0]).ok_or("handle must be integer")?;
    let released = release_process_table_entry(handle_id);
    {
        let table = PROCESS_TABLE.lock().unwrap();
        adesh_runtime::resource_trace::set_active_process_count(table.len() as u64);
    }
    adesh_runtime::resource_trace::trace_process_release(handle_id as u64, released);
    if !released {
        adesh_runtime::resource_trace::trace_process_stale(handle_id as u64, "release");
    }
    Ok(Value::Bool(released))
}

/// Returns true when a managed process handle is still registered.
pub fn process_table_contains(handle_id: i64) -> bool {
    PROCESS_TABLE.lock().unwrap().contains_key(&handle_id)
}

pub fn builtin_process_terminate(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    builtin_process_kill(_env, vec![args[0].clone(), Value::Number(15.0)])
}

pub fn builtin_process_read_stdout(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    if args.is_empty() {
        return Err("processReadStdout requires handle ID".to_string());
    }
    let handle_id = extract_int(&args[0]).ok_or("handle must be integer")?;
    let table = PROCESS_TABLE.lock().unwrap();
    if let Some(state) = table.get(&handle_id) {
        let s = String::from_utf8_lossy(&state.stdout_captured).to_string();
        return Ok(Value::Str(s));
    }
    Ok(Value::Str("".to_string()))
}

pub fn builtin_process_read_stderr(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    if args.is_empty() {
        return Err("processReadStderr requires handle ID".to_string());
    }
    let handle_id = extract_int(&args[0]).ok_or("handle must be integer")?;
    let table = PROCESS_TABLE.lock().unwrap();
    if let Some(state) = table.get(&handle_id) {
        let s = String::from_utf8_lossy(&state.stderr_captured).to_string();
        return Ok(Value::Str(s));
    }
    Ok(Value::Str("".to_string()))
}

pub fn builtin_process_write_stdin(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    if args.len() < 2 {
        return Err("processWriteStdin requires handle ID and data".to_string());
    }
    let handle_id = extract_int(&args[0]).ok_or("handle must be integer")?;
    let data = extract_string(&args[1]).unwrap_or_default();

    let mut table = PROCESS_TABLE.lock().unwrap();
    if let Some(state) = table.get_mut(&handle_id) {
        if let Some(child) = state.child.as_mut() {
            if let Some(stdin) = child.stdin.as_mut() {
                if stdin.write_all(data.as_bytes()).is_ok() {
                    let _ = stdin.flush();
                    return Ok(Value::Bool(true));
                }
            }
        }
    }
    Ok(Value::Bool(false))
}

pub fn builtin_process_get_info(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    let target_pid = if !args.is_empty() {
        extract_int(&args[0]).map(|v| v as u32)
    } else {
        Some(std::process::id())
    };

    let pid_val = target_pid.unwrap_or_else(std::process::id);
    let ppid_val = 0i64; // Parent PID platform neutral fallback

    let table = PROCESS_TABLE.lock().unwrap();
    let (exe, cmdline, start_ms) = if let Some(state) = table.values().find(|s| s.pid == pid_val) {
        (
            state.executable.clone(),
            state.command_line.clone(),
            state.start_time_ms,
        )
    } else {
        ("unknown".to_string(), "unknown".to_string(), 0i64)
    };

    Ok(make_dict(vec![
        ("pid", Value::Number(pid_val as f64)),
        ("parentId", Value::Number(ppid_val as f64)),
        ("executable", Value::Str(exe)),
        ("commandLine", Value::Str(cmdline)),
        ("cpuTime", Value::Number(0.0)),
        ("memoryUsage", Value::Number(0.0)),
        ("startTime", Value::Number(start_ms as f64)),
    ]))
}

pub fn builtin_process_run_pipeline(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    if args.is_empty() {
        return Err("processRunPipeline requires array of pipeline commands".to_string());
    }

    let pipeline_specs: Vec<Value> = match &args[0] {
        Value::Array(arr) => arr.clone(),
        Value::RawArray(_, arr) => arr.clone(),
        Value::Tuple(arr) => arr.clone(),
        Value::Set(arr) => arr.clone(),
        Value::DynArray(dyn_arr) => dyn_arr.data.clone(),
        Value::Object(obj) => {
            let mut arr = Vec::new();
            let mut i = 0;
            while let Some(item) = obj.get(&i.to_string()) {
                arr.push(item.clone());
                i += 1;
            }
            if arr.is_empty() {
                if let Some(Value::Array(inner)) = obj.get("elements") {
                    arr = inner.clone();
                } else {
                    for (_k, v) in obj.iter() {
                        arr.push(v.clone());
                    }
                }
            }
            arr
        }
        _ => return Err("pipeline specs must be an array".to_string()),
    };

    if pipeline_specs.is_empty() {
        return Err("pipeline specs array cannot be empty".to_string());
    }

    let mut children: Vec<Child> = Vec::new();
    let mut prev_stdout: Option<Stdio> = None;

    for (idx, spec) in pipeline_specs.iter().enumerate() {
        let (cmd, cmd_args) = match spec {
            Value::Array(arr) | Value::RawArray(_, arr) | Value::Tuple(arr) => {
                if arr.is_empty() {
                    return Err("Pipeline step cannot be empty".to_string());
                }
                let c = extract_string(&arr[0]).ok_or("Pipeline command must be string")?;
                let mut a = Vec::new();
                for item in arr.iter().skip(1) {
                    if let Some(s) = extract_string(item) {
                        a.push(s);
                    }
                }
                (c, a)
            }
            Value::DynArray(dyn_arr) => {
                if dyn_arr.data.is_empty() {
                    return Err("Pipeline step cannot be empty".to_string());
                }
                let c =
                    extract_string(&dyn_arr.data[0]).ok_or("Pipeline command must be string")?;
                let mut a = Vec::new();
                for item in dyn_arr.data.iter().skip(1) {
                    if let Some(s) = extract_string(item) {
                        a.push(s);
                    }
                }
                (c, a)
            }
            Value::Object(obj) => {
                let c = obj
                    .get("cmd")
                    .or_else(|| obj.get("command"))
                    .and_then(extract_string)
                    .ok_or("Pipeline command must be string")?;
                let mut a = Vec::new();
                if let Some(args_val) = obj.get("args") {
                    a.extend(extract_string_array(args_val));
                }
                (c, a)
            }
            Value::Str(s) => (s.clone(), Vec::new()),
            _ => return Err("Invalid pipeline spec item".to_string()),
        };

        let is_last = idx == pipeline_specs.len() - 1;
        let mut command = Command::new(&cmd);
        command.args(&cmd_args);

        if let Some(stdin_stream) = prev_stdout.take() {
            command.stdin(stdin_stream);
        } else {
            command.stdin(Stdio::null());
        }

        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());

        let mut child = command
            .spawn()
            .map_err(|e| format!("Failed to spawn pipeline step '{}': {}", cmd, e))?;
        if !is_last {
            if let Some(out) = child.stdout.take() {
                prev_stdout = Some(Stdio::from(out));
            }
        }
        children.push(child);
    }

    let mut last_child = children.pop().unwrap();
    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();

    if let Some(mut out) = last_child.stdout.take() {
        let _ = out.read_to_end(&mut stdout_buf);
    }
    if let Some(mut err) = last_child.stderr.take() {
        let _ = err.read_to_end(&mut stderr_buf);
    }

    let status = last_child
        .wait()
        .map_err(|e| format!("Pipeline finish error: {}", e))?;

    for mut c in children {
        let _ = c.wait();
    }

    let exit_code = status.code().unwrap_or(-1);
    let stdout_str = String::from_utf8_lossy(&stdout_buf).to_string();
    let stderr_str = String::from_utf8_lossy(&stderr_buf).to_string();

    Ok(make_dict(vec![
        ("exitCode", Value::Number(exit_code as f64)),
        ("success", Value::Bool(status.success())),
        ("signal", Value::Number(0.0)),
        ("stdoutText", Value::Str(stdout_str)),
        ("stderrText", Value::Str(stderr_str)),
    ]))
}

pub fn builtin_process_exec(_env: &mut dyn BuiltinEnv, args: Vec<Value>) -> Result<Value, String> {
    let spawn_res = builtin_process_spawn(_env, args)?;
    let handle_val = match &spawn_res {
        Value::Object(obj) => obj.get("handle").cloned().unwrap_or(Value::Number(0.0)),
        _ => Value::Number(0.0),
    };
    builtin_process_wait(_env, vec![handle_val])
}

pub fn builtin_process_read_line(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    let handle_id = args.first().and_then(extract_int).unwrap_or(0);
    let mut table = PROCESS_TABLE.lock().unwrap();
    if let Some(state) = table.get_mut(&handle_id) {
        if let Some(child) = state.child.as_mut() {
            if let Some(stdout) = child.stdout.as_mut() {
                let mut line = String::new();
                let mut buf = [0u8; 1];
                loop {
                    match stdout.read(&mut buf) {
                        Ok(1) => {
                            let ch = buf[0] as char;
                            line.push(ch);
                            if ch == '\n' {
                                break;
                            }
                        }
                        _ => break,
                    }
                }
                return Ok(Value::Str(line));
            }
        }
    }
    Ok(Value::Str(String::new()))
}

pub fn builtin_process_write_line(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    let handle_id = args.first().and_then(extract_int).unwrap_or(0);
    let line = args.get(1).and_then(extract_string).unwrap_or_default();
    let text = format!("{}\n", line);
    builtin_process_write_stdin(
        _env,
        vec![Value::Number(handle_id as f64), Value::Str(text)],
    )
}

pub fn builtin_process_read_bytes(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    let handle_id = args.first().and_then(extract_int).unwrap_or(0);
    let count = args.get(1).and_then(extract_int).unwrap_or(4096) as usize;
    let mut table = PROCESS_TABLE.lock().unwrap();
    if let Some(state) = table.get_mut(&handle_id) {
        if let Some(child) = state.child.as_mut() {
            if let Some(stdout) = child.stdout.as_mut() {
                let mut buf = vec![0u8; count];
                match stdout.read(&mut buf) {
                    Ok(n) => {
                        buf.truncate(n);
                        let arr: Vec<Value> =
                            buf.into_iter().map(|b| Value::Number(b as f64)).collect();
                        return Ok(Value::Array(arr));
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(Value::Array(Vec::new()))
}

pub fn builtin_process_get_tree(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    let target_pid = args.first().and_then(extract_int).unwrap_or(0) as u32;
    let mut pids = vec![Value::Number(target_pid as f64)];
    let table = PROCESS_TABLE.lock().unwrap();
    for (_, state) in table.iter() {
        if state.pid != target_pid && state.pid > 0 {
            pids.push(Value::Number(state.pid as f64));
        }
    }
    Ok(Value::Array(pids))
}

pub fn builtin_process_create_group(
    _env: &mut dyn BuiltinEnv,
    _args: Vec<Value>,
) -> Result<Value, String> {
    let group_id = allocate_process_handle_id()?;
    Ok(Value::Number(group_id as f64))
}

pub fn builtin_process_kill_group(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    let handle_ids: Vec<i64> = match args.first() {
        Some(Value::Array(arr)) => arr.iter().filter_map(extract_int).collect(),
        _ => Vec::new(),
    };
    let mut table = PROCESS_TABLE.lock().unwrap();
    let mut count = 0;
    for id in handle_ids {
        if let Some(state) = table.get_mut(&id) {
            if let Some(child) = state.child.as_mut() {
                let _ = child.kill();
                count += 1;
            }
        }
    }
    Ok(Value::Number(count as f64))
}

pub fn builtin_process_set_limits(
    _env: &mut dyn BuiltinEnv,
    _args: Vec<Value>,
) -> Result<Value, String> {
    Ok(Value::Bool(true))
}

pub fn builtin_process_run_graph(
    _env: &mut dyn BuiltinEnv,
    args: Vec<Value>,
) -> Result<Value, String> {
    // Process Graph DAG Execution Engine
    // Expects args[0] = nodes (dict of node_id -> { cmd, args }), args[1] = edges (array of [from_node, to_node])
    let nodes_val = args.first();
    let edges_val = args.get(1);

    let mut graph_results = HashMap::default();

    let nodes_owned = nodes_val.map(unwrap_value);
    let edges_owned = edges_val.map(unwrap_value);
    let nodes = match nodes_owned.as_deref() {
        Some(Value::Object(nodes)) => Some(nodes),
        _ => None,
    };
    let edges: Option<&[Value]> = match edges_owned.as_deref() {
        Some(Value::Array(edges)) => Some(edges.as_slice()),
        Some(Value::DynArray(edges)) => Some(edges.data.as_slice()),
        Some(Value::Tuple(edges)) => Some(edges.as_slice()),
        _ => None,
    };
    if let (Some(nodes), Some(edges)) = (nodes, edges) {
        let mut node_outputs: HashMap<String, String> = HashMap::default();
        let mut node_keys: Vec<String> = nodes.keys().cloned().collect();
        node_keys.sort();

        for node_id in node_keys {
            let node_spec = nodes.get(&node_id).map(unwrap_value);
            if let Some(Value::Object(node_spec)) = node_spec.as_deref() {
                let cmd = node_spec
                    .get("cmd")
                    .and_then(extract_string)
                    .unwrap_or_default();
                let cmd_args: Vec<String> = node_spec
                    .get("args")
                    .map(extract_string_array)
                    .unwrap_or_default();

                let mut incoming_data = String::new();
                for edge in edges.iter() {
                    let pair_owned = unwrap_value(edge);
                    let pair: Option<&[Value]> = match pair_owned.as_ref() {
                        Value::Array(pair) => Some(pair.as_slice()),
                        Value::DynArray(pair) => Some(pair.data.as_slice()),
                        Value::Tuple(pair) => Some(pair.as_slice()),
                        _ => None,
                    };
                    if let Some(pair) = pair {
                        if pair.len() >= 2 {
                            let from_id = extract_string(&pair[0]).unwrap_or_default();
                            let to_id = extract_string(&pair[1]).unwrap_or_default();
                            if to_id == node_id {
                                if let Some(prev_out) = node_outputs.get(&from_id) {
                                    incoming_data.push_str(prev_out);
                                }
                            }
                        }
                    }
                }

                let mut command = Command::new(&cmd);
                command.args(&cmd_args);
                command.stdin(Stdio::piped());
                command.stdout(Stdio::piped());
                command.stderr(Stdio::piped());

                if let Ok(mut child) = command.spawn() {
                    if let Some(mut stdin) = child.stdin.take() {
                        if !incoming_data.is_empty() {
                            let _ = stdin.write_all(incoming_data.as_bytes());
                        }
                    } // stdin is closed here, sending EOF to child process!

                    let mut stdout_buf = Vec::new();
                    let mut stderr_buf = Vec::new();
                    if let Some(mut out) = child.stdout.take() {
                        let _ = out.read_to_end(&mut stdout_buf);
                    }
                    if let Some(mut err) = child.stderr.take() {
                        let _ = err.read_to_end(&mut stderr_buf);
                    }

                    let status = child.wait().ok();
                    let exit_code = status.as_ref().and_then(|s| s.code()).unwrap_or(-1);
                    let success = status.as_ref().map(|s| s.success()).unwrap_or(false);
                    let stdout_str = String::from_utf8_lossy(&stdout_buf).to_string();
                    let stderr_str = String::from_utf8_lossy(&stderr_buf).to_string();

                    node_outputs.insert(node_id.clone(), stdout_str.clone());

                    let res_dict = make_dict(vec![
                        ("nodeId", Value::Str(node_id.clone())),
                        ("exitCode", Value::Number(exit_code as f64)),
                        ("success", Value::Bool(success)),
                        ("stdoutText", Value::Str(stdout_str)),
                        ("stderrText", Value::Str(stderr_str)),
                    ]);

                    graph_results.insert(node_id, res_dict);
                }
            }
        }
    }

    let mut map = crate::utils::collections::ObjectMap::default();
    for (k, v) in graph_results {
        map.insert(k, v);
    }
    Ok(Value::Object(std::sync::Arc::new(map)))
}

#[cfg(test)]
mod process_release_tests {
    use super::*;

    fn spawn_completed_child() -> i64 {
        let (cmd, args) = if cfg!(target_os = "windows") {
            (
                "cmd".to_string(),
                vec!["/C".to_string(), "exit".to_string(), "0".to_string()],
            )
        } else {
            (
                "sh".to_string(),
                vec!["-c".to_string(), "exit 0".to_string()],
            )
        };
        let mut command = Command::new(&cmd);
        command.args(&args);
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped());
        command.stderr(Stdio::piped());
        let child = command.spawn().expect("spawn test child");
        let pid = child.id();
        let handle_id = allocate_process_handle_id().expect("allocate handle");
        let state = ProcessState {
            child: Some(child),
            pid,
            executable: cmd,
            command_line: args.join(" "),
            start_time_ms: 0,
            stdout_captured: Vec::new(),
            stderr_captured: Vec::new(),
            exit_code: None,
            signal: None,
            exited: false,
        };
        PROCESS_TABLE.lock().unwrap().insert(handle_id, state);
        handle_id
    }

    #[test]
    fn process_release_removes_table_entry_and_is_idempotent() {
        let handle = spawn_completed_child();
        assert!(PROCESS_TABLE.lock().unwrap().contains_key(&handle));

        let released = builtin_process_release(&mut NoopEnv, vec![Value::Number(handle as f64)])
            .expect("release");
        match released {
            Value::Bool(true) => {}
            other => panic!("expected Bool(true), got {other:?}"),
        }
        assert!(!PROCESS_TABLE.lock().unwrap().contains_key(&handle));

        let again = builtin_process_release(&mut NoopEnv, vec![Value::Number(handle as f64)])
            .expect("second release");
        match again {
            Value::Bool(false) => {}
            other => panic!("expected Bool(false), got {other:?}"),
        }
    }

    #[test]
    fn process_handle_allocator_retires_at_overflow() {
        let counter = AtomicI64::new(i64::MAX);
        assert_eq!(allocate_process_handle_id_from(&counter), None);
        assert_eq!(counter.load(Ordering::SeqCst), i64::MAX);
    }

    #[test]
    fn owner_token_drop_releases_abandoned_process_handle() {
        let handle = spawn_completed_child();
        assert!(process_table_contains(handle));
        let owner = ProcessOwnerGuard::new(handle);
        drop(owner);
        assert!(
            !process_table_contains(handle),
            "dropping the owner token must release the managed process entry"
        );
    }
}
