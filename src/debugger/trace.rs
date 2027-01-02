//! Step-by-step execution tracer and memory intelligence collector.
//!
//! Used by `adesh trace --format json` to capture rich, time-travel execution
//! traces together with live per-variable memory headers, runtime allocator
//! telemetry, and canonical AdeshLang header layouts.
//!
//! When tracing is inactive (`crate::debugger::is_trace_enabled() == false`),
//! no recording state exists and normal execution pays zero overhead.

use crate::execution::runtime_core::value_utils::sizeof_value;
use crate::execution::runtime_core::{Env, ProgramMemoryStats, stdio};
use crate::debugger::values::type_of as value_type_name;
use crate::parsing::ast::{Stmt, StmtKind, Value};
use crate::runtime::arc::ArcHeader;
use crate::utils::memory::{
    MemoryReport, OwnershipTracker, RefCount, SSO_MAX_LEN, SsoString, get_memory_report,
    set_allocation_site_profiling, set_memory_reporting_enabled,
};
use serde_json::{Value as Json, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub const TRACE_SCHEMA_VERSION: &str = "1.0.0";
pub const DEFAULT_MAX_STEPS: usize = 2_000;
pub const HARD_MAX_STEPS: usize = 10_000;
const MAX_VALUE_PREVIEW: usize = 200;
const MAX_VARS_PER_STEP: usize = 128;
const MAX_LIVE_HEADERS: usize = 128;

#[derive(Clone)]
struct VarSnapshot {
    name: String,
    scope: String,
    type_name: String,
    value: String,
    size_bytes: usize,
    header_bytes: usize,
    payload_bytes: usize,
    storage: String,
    is_const: bool,
    header: Json,
}

#[derive(Default)]
struct FunctionAccum {
    name: String,
    calls: u64,
    steps: u64,
    total_us: u64,
    self_us: u64,
    max_depth: u32,
    peak_bytes: usize,
    error_count: u64,
}

struct TraceRecorder {
    max_steps: usize,
    truncated: bool,
    total_steps_seen: u64,
    started_at: Instant,
    last_step_us: u64,
    stdout_offset: usize,
    source_path: String,
    source_lines: Vec<String>,
    builtins: HashMap<String, std::mem::Discriminant<Value>>,
    prev_vars: HashMap<String, VarSnapshot>,
    prev_total_bytes: usize,
    prev_allocs: usize,
    prev_scopes: usize,
    steps: Vec<Json>,
    fn_stats: HashMap<String, FunctionAccum>,
    latest_arrays: Vec<Json>,
    latest_strings: Vec<Json>,
    latest_objects: Vec<Json>,
    latest_smart_ptrs: Vec<Json>,
    latest_headers: Vec<Json>,
    peak_var_bytes: usize,
    peak_depth: u32,
    error_message: Option<String>,
}

static RECORDER: OnceLock<Mutex<Option<TraceRecorder>>> = OnceLock::new();

fn recorder_slot() -> &'static Mutex<Option<TraceRecorder>> {
    RECORDER.get_or_init(|| Mutex::new(None))
}

fn with_recorder<T>(f: impl FnOnce(&mut TraceRecorder) -> T) -> Option<T> {
    let mut guard = recorder_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    guard.as_mut().map(f)
}

/// Begin capturing an execution trace for `source_path`.
pub fn begin(source_path: String, source_text: &str, max_steps: usize) {
    let clamped = max_steps.clamp(10, HARD_MAX_STEPS);
    set_memory_reporting_enabled(true);
    set_allocation_site_profiling(true);
    stdio::start_output_capture();

    let rec = TraceRecorder {
        max_steps: clamped,
        truncated: false,
        total_steps_seen: 0,
        started_at: Instant::now(),
        last_step_us: 0,
        stdout_offset: 0,
        source_path,
        source_lines: source_text.lines().map(str::to_string).collect(),
        builtins: HashMap::new(),
        prev_vars: HashMap::new(),
        prev_total_bytes: 0,
        prev_allocs: 0,
        prev_scopes: 0,
        steps: Vec::with_capacity(clamped.min(512)),
        fn_stats: HashMap::new(),
        latest_arrays: Vec::new(),
        latest_strings: Vec::new(),
        latest_objects: Vec::new(),
        latest_smart_ptrs: Vec::new(),
        latest_headers: Vec::new(),
        peak_var_bytes: 0,
        peak_depth: 0,
        error_message: None,
    };
    *recorder_slot().lock().unwrap_or_else(|e| e.into_inner()) = Some(rec);
    super::set_trace_enabled(true);
}

/// Store the global builtin discriminants once the interpreter initializes globals.
pub fn capture_builtins(globals: &Env) {
    with_recorder(|rec| {
        if rec.builtins.is_empty() {
            rec.builtins = globals
                .values
                .iter()
                .map(|(k, v)| (k.clone(), std::mem::discriminant(v)))
                .collect();
        }
    });
}

/// Record entering a user function.
pub fn record_call(name: &str, depth: usize, file: Option<&str>, line: usize) {
    with_recorder(|rec| {
        let acc = rec
            .fn_stats
            .entry(name.to_string())
            .or_insert_with(|| FunctionAccum {
                name: name.to_string(),
                ..FunctionAccum::default()
            });
        acc.calls += 1;
        acc.max_depth = acc.max_depth.max(depth as u32);
        rec.peak_depth = rec.peak_depth.max(depth as u32);

        if rec.steps.len() < rec.max_steps {
            let now_us = rec.started_at.elapsed().as_micros() as u64;
            let delta_us = now_us.saturating_sub(rec.last_step_us);
            rec.last_step_us = now_us;
            let idx = rec.total_steps_seen;
            rec.total_steps_seen += 1;
            let line_text = source_line(&rec.source_lines, line);
            rec.steps.push(json!({
                "index": idx,
                "event": "call",
                "file": file.unwrap_or(&rec.source_path),
                "line": line as u32,
                "col": 1u32,
                "statement_kind": "call",
                "source_line": line_text,
                "function": name,
                "depth": depth as u32,
                "stack": [{ "name": name, "file": file.unwrap_or(&rec.source_path), "line": line as u32 }],
                "elapsed_us": now_us,
                "delta_us": delta_us,
                "variables": [],
                "changes": [],
                "output": "",
                "error": null,
                "memory": {
                    "total_variable_bytes": rec.prev_total_bytes,
                    "heap_memory": 0,
                    "stack_memory": depth * 128,
                    "array_memory": 0,
                    "string_memory": 0,
                    "object_memory": 0,
                    "active_shared": 0,
                    "active_unique": 0,
                    "active_weak": 0,
                    "scope_count": rec.prev_scopes,
                    "total_allocs": rec.prev_allocs,
                    "delta_bytes": 0,
                    "delta_allocs": 0
                }
            }));
        } else {
            rec.truncated = true;
            rec.total_steps_seen += 1;
        }
    });
}

/// Record a statement execution step with full scope variables, diffs, and memory snapshot.
pub fn record_step(
    statement: &Stmt,
    file: &str,
    function_name: &str,
    depth: usize,
    stack: &[(String, String, usize)],
    scopes: &[Env],
    current_scope: usize,
) {
    with_recorder(|rec| {
        rec.total_steps_seen += 1;
        rec.peak_depth = rec.peak_depth.max(depth as u32);
        let now_us = rec.started_at.elapsed().as_micros() as u64;
        let delta_us = now_us.saturating_sub(rec.last_step_us);
        rec.last_step_us = now_us;

        let fn_acc = rec
            .fn_stats
            .entry(function_name.to_string())
            .or_insert_with(|| FunctionAccum {
                name: function_name.to_string(),
                ..FunctionAccum::default()
            });
        fn_acc.steps += 1;
        fn_acc.total_us += delta_us;
        fn_acc.self_us += delta_us;
        fn_acc.max_depth = fn_acc.max_depth.max(depth as u32);

        if rec.steps.len() >= rec.max_steps {
            rec.truncated = true;
            return;
        }

        crate::execution::runtime_core::fast_print::flush_force();
        stdio::flush_stdout();
        let (step_out, new_off) = stdio::output_capture_since(rec.stdout_offset);
        rec.stdout_offset = new_off;

        let (event_kind, stmt_label) = classify_stmt(&statement.kind);
        let (vars, arrays, strings, objects, smart_ptrs, headers, mem_summary) =
            snapshot_scopes(scopes, current_scope, &rec.builtins);

        let mut var_map: HashMap<String, VarSnapshot> = HashMap::with_capacity(vars.len());
        let mut var_json = Vec::with_capacity(vars.len());
        let mut changes = Vec::new();
        for v in vars {
            let key = format!("{}::{}", v.scope, v.name);
            match rec.prev_vars.get(&key) {
                None => {
                    changes.push(json!({
                        "kind": "added",
                        "name": v.name,
                        "scope": v.scope,
                        "type_name": v.type_name,
                        "old_value": null,
                        "new_value": v.value,
                        "delta_bytes": v.size_bytes as i64,
                    }));
                }
                Some(prev) if prev.value != v.value || prev.type_name != v.type_name => {
                    changes.push(json!({
                        "kind": "modified",
                        "name": v.name,
                        "scope": v.scope,
                        "type_name": v.type_name,
                        "old_value": prev.value,
                        "new_value": v.value,
                        "delta_bytes": v.size_bytes as i64 - prev.size_bytes as i64,
                    }));
                }
                Some(_) => {}
            }
            var_json.push(json!({
                "name": v.name,
                "scope": v.scope,
                "type_name": v.type_name,
                "value": v.value,
                "size_bytes": v.size_bytes,
                "header_bytes": v.header_bytes,
                "payload_bytes": v.payload_bytes,
                "storage": v.storage,
                "is_const": v.is_const,
                "header": v.header,
            }));
            var_map.insert(key, v);
        }
        for (key, prev) in &rec.prev_vars {
            if !var_map.contains_key(key) {
                changes.push(json!({
                    "kind": "removed",
                    "name": prev.name,
                    "scope": prev.scope,
                    "type_name": prev.type_name,
                    "old_value": prev.value,
                    "new_value": null,
                    "delta_bytes": -(prev.size_bytes as i64),
                }));
            }
        }

        let report = get_memory_report();
        let total_var_bytes = mem_summary.0;
        let total_allocs = report.total_allocations();
        let delta_bytes = total_var_bytes as i64 - rec.prev_total_bytes as i64;
        let delta_allocs = total_allocs as i64 - rec.prev_allocs as i64;
        rec.prev_total_bytes = total_var_bytes;
        rec.prev_allocs = total_allocs;
        rec.prev_scopes = scopes.len();
        rec.prev_vars = var_map;
        rec.peak_var_bytes = rec.peak_var_bytes.max(total_var_bytes);
        fn_acc.peak_bytes = fn_acc.peak_bytes.max(total_var_bytes);

        rec.latest_arrays = arrays;
        rec.latest_strings = strings;
        rec.latest_objects = objects;
        rec.latest_smart_ptrs = smart_ptrs;
        rec.latest_headers = headers;

        let line = statement.span.line;
        let col = statement.span.col.max(1);
        let stack_json: Vec<Json> = stack
            .iter()
            .map(|(n, f, l)| {
                let resolved = if f == "<module>" { rec.source_path.as_str() } else { f.as_str() };
                json!({ "name": n, "file": resolved, "line": *l as u32 })
            })
            .collect();

        let step_idx = rec.steps.len() as u64;
        rec.steps.push(json!({
            "index": step_idx,
            "event": event_kind,
            "file": file,
            "line": line as u32,
            "col": col as u32,
            "statement_kind": stmt_label,
            "source_line": source_line(&rec.source_lines, line),
            "function": function_name,
            "depth": depth as u32,
            "stack": stack_json,
            "elapsed_us": now_us,
            "delta_us": delta_us,
            "variables": var_json,
            "changes": changes,
            "output": step_out,
            "error": null,
            "memory": {
                "total_variable_bytes": total_var_bytes,
                "heap_memory": mem_summary.1,
                "stack_memory": scopes.len() * 128,
                "array_memory": mem_summary.2,
                "string_memory": mem_summary.3,
                "object_memory": mem_summary.4,
                "active_shared": report.active_shared,
                "active_unique": report.active_unique,
                "active_weak": report.active_weak,
                "scope_count": scopes.len(),
                "total_allocs": total_allocs,
                "delta_bytes": delta_bytes,
                "delta_allocs": delta_allocs,
            }
        }));
    });
}

/// Record a runtime error during execution.
pub fn record_error(message: &str, file: &str, line: usize, function_name: &str, depth: usize) {
    with_recorder(|rec| {
        rec.error_message = Some(message.to_string());
        if let Some(acc) = rec.fn_stats.get_mut(function_name) {
            acc.error_count += 1;
        }
        if rec.steps.len() < rec.max_steps {
            let now_us = rec.started_at.elapsed().as_micros() as u64;
            let delta_us = now_us.saturating_sub(rec.last_step_us);
            rec.last_step_us = now_us;
            let step_idx = rec.steps.len() as u64;
            rec.steps.push(json!({
                "index": step_idx,
                "event": "error",
                "file": file,
                "line": line as u32,
                "col": 1u32,
                "statement_kind": "error",
                "source_line": source_line(&rec.source_lines, line),
                "function": function_name,
                "depth": depth as u32,
                "stack": [{ "name": function_name, "file": file, "line": line as u32 }],
                "elapsed_us": now_us,
                "delta_us": delta_us,
                "variables": [],
                "changes": [],
                "output": "",
                "error": message,
                "memory": {
                    "total_variable_bytes": rec.prev_total_bytes,
                    "heap_memory": 0,
                    "stack_memory": rec.prev_scopes * 128,
                    "array_memory": 0,
                    "string_memory": 0,
                    "object_memory": 0,
                    "active_shared": 0,
                    "active_unique": 0,
                    "active_weak": 0,
                    "scope_count": rec.prev_scopes,
                    "total_allocs": rec.prev_allocs,
                    "delta_bytes": 0,
                    "delta_allocs": 0
                }
            }));
        }
    });
}

/// Finish tracing and build the complete schema-versioned JSON report.
pub fn finish(
    source_text: &str,
    program_stats: &ProgramMemoryStats,
    exit_code: i32,
    run_error: Option<String>,
) -> Json {
    super::set_trace_enabled(false);
    crate::execution::runtime_core::fast_print::flush_force();
    stdio::flush_stdout();
    let stdout = stdio::finish_output_capture();
    let report = get_memory_report();

    let rec = recorder_slot()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();

    let Some(mut rec) = rec else {
        return json!({
            "schema_version": TRACE_SCHEMA_VERSION,
            "compiler_version": env!("CARGO_PKG_VERSION"),
            "error": "No trace recorder active"
        });
    };

    let duration_us = rec.started_at.elapsed().as_micros() as u64;
    if let Some(err) = run_error {
        if rec.error_message.is_none() {
            rec.error_message = Some(err);
        }
    }

    let mut functions: Vec<Json> = rec
        .fn_stats
        .into_values()
        .map(|f| {
            json!({
                "name": f.name,
                "calls": f.calls,
                "steps": f.steps,
                "total_us": f.total_us,
                "self_us": f.self_us,
                "max_depth": f.max_depth,
                "peak_bytes": f.peak_bytes,
                "error_count": f.error_count,
            })
        })
        .collect();
    functions.sort_by(|a, b| {
        b["total_us"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&a["total_us"].as_u64().unwrap_or(0))
            .then_with(|| {
                b["steps"]
                    .as_u64()
                    .unwrap_or(0)
                    .cmp(&a["steps"].as_u64().unwrap_or(0))
            })
    });

    let insights = build_insights(program_stats, &report, &rec.latest_arrays, &rec.latest_strings, rec.peak_depth);
    let header_schemas = canonical_header_schemas();

    let hit_ratio_pct = if program_stats.method_cache_lookups > 0 {
        (program_stats.method_cache_hits as f64 / program_stats.method_cache_lookups as f64) * 100.0
    } else {
        0.0
    };

    let allocation_sites: Vec<Json> = report
        .allocation_sites
        .iter()
        .map(|s| {
            json!({
                "label": s.site.label(),
                "file": s.site.file,
                "line": s.site.line,
                "function": s.site.function,
                "category": s.site.category.clone().unwrap_or_else(|| "heap".into()),
                "count": s.count,
                "bytes": s.bytes,
            })
        })
        .collect();

    let memory_intel = json!({
        "summary": {
            "variable_count": program_stats.variable_count,
            "total_variable_bytes": program_stats.total_variable_bytes.max(rec.peak_var_bytes),
            "final_variable_bytes": program_stats.total_variable_bytes,
            "peak_variable_bytes": rec.peak_var_bytes.max(program_stats.total_variable_bytes),
            "total_array_metadata_bytes": program_stats.total_array_metadata_bytes,
            "total_array_data_bytes": program_stats.total_array_data_bytes,
            "scope_count": program_stats.scope_count,
            "promise_count": program_stats.promise_count,
            "timer_count": program_stats.timer_count,
            "method_cache_count": program_stats.method_cache_count,
            "method_cache_hits": program_stats.method_cache_hits,
            "method_cache_lookups": program_stats.method_cache_lookups,
            "method_cache_hit_pct": hit_ratio_pct,
        },
        "categories": {
            "compiler_memory": program_stats.compiler_memory,
            "runtime_memory": program_stats.runtime_memory,
            "heap_memory": program_stats.heap_memory,
            "stack_memory": program_stats.stack_memory,
            "static_data": program_stats.static_data,
            "object_memory": program_stats.object_memory,
            "array_memory": program_stats.array_memory,
            "string_memory": program_stats.string_memory,
            "function_metadata": program_stats.function_metadata,
            "type_metadata": program_stats.type_metadata,
            "symbol_metadata": program_stats.symbol_metadata,
        },
        "allocator": {
            "heap_allocations": report.heap_allocations,
            "heap_deallocations": report.heap_deallocations,
            "heap_bytes": report.heap_bytes,
            "arena_allocations": report.arena_allocations,
            "arena_deallocations": report.arena_deallocations,
            "arena_bytes": report.arena_bytes,
            "bump_allocations": report.bump_allocations,
            "bump_deallocations": report.bump_deallocations,
            "bump_bytes": report.bump_bytes,
            "total_allocations": report.total_allocations(),
            "total_deallocations": report.total_deallocations(),
            "current_live_bytes": report.current_bytes,
            "peak_live_bytes": report.peak_bytes,
            "tracked_allocated_bytes": report.total_bytes(),
            "failed_allocations": report.failed_allocations,
            "bump_fragmentation_bp": report.bump_fragmentation_bp,
            "bump_live_bytes": report.bump_live_bytes,
            "bump_reserved_bytes": report.bump_reserved_bytes,
            "active_shared": report.active_shared,
            "active_unique": report.active_unique,
            "active_weak": report.active_weak,
            "allocation_sites": allocation_sites,
        },
        "by_type": program_stats.by_type.iter().map(|(t, (count, bytes))| json!({
            "type_name": t,
            "count": count,
            "bytes": bytes,
        })).collect::<Vec<_>>(),
        "variables": program_stats.variables.iter().map(|v| json!({
            "name": v.name,
            "type_name": v.type_name,
            "size_bytes": v.size_bytes,
            "is_const": v.is_const,
        })).collect::<Vec<_>>(),
        "arrays": rec.latest_arrays,
        "strings": rec.latest_strings,
        "objects": rec.latest_objects,
        "smart_pointers": rec.latest_smart_ptrs,
        "live_headers": rec.latest_headers,
        "header_schemas": header_schemas,
        "insights": insights,
    });

    json!({
        "schema_version": TRACE_SCHEMA_VERSION,
        "compiler_version": env!("CARGO_PKG_VERSION"),
        "target_triple": target_lexicon::Triple::host().to_string(),
        "source_fingerprint": blake3::hash(source_text.as_bytes()).to_hex().to_string(),
        "source_path": rec.source_path,
        "pointer_width_bits": (std::mem::size_of::<usize>() * 8) as u32,
        "exit_code": exit_code,
        "duration_us": duration_us,
        "total_steps_recorded": rec.steps.len() as u64,
        "total_steps_seen": rec.total_steps_seen,
        "truncated": rec.truncated,
        "peak_depth": rec.peak_depth,
        "stdout": stdout,
        "error": rec.error_message,
        "steps": rec.steps,
        "functions": functions,
        "memory": memory_intel,
    })
}

fn source_line(lines: &[String], line: usize) -> String {
    line.checked_sub(1)
        .and_then(|i| lines.get(i))
        .map(|s| s.chars().take(240).collect())
        .unwrap_or_default()
}

fn classify_stmt(kind: &StmtKind) -> (&'static str, &'static str) {
    match kind {
        StmtKind::Let(..)
        | StmtKind::LetTuple(..)
        | StmtKind::LetObject(..)
        | StmtKind::ThreadLocalLet(..)
        | StmtKind::AtomicLet(..) => ("assign", "declaration"),
        StmtKind::ShareDeclaration(..)
        | StmtKind::StrongDeclaration(..)
        | StmtKind::WeakDeclaration(..) => ("alloc", "smart_ptr"),
        StmtKind::Region { .. } => ("alloc", "region"),
        StmtKind::Defer(_) => ("return", "defer"),
        StmtKind::If { .. } => ("branch", "branch"),
        StmtKind::While { .. } | StmtKind::ForIn { .. } => ("loop", "loop"),
        StmtKind::Return(_) => ("return", "return"),
        StmtKind::Break => ("branch", "break"),
        StmtKind::Continue => ("branch", "continue"),
        StmtKind::Jump(_) => ("branch", "jump"),
        StmtKind::TryCatch { .. } => ("branch", "try_catch"),
        StmtKind::ExprStmt(_) => ("line", "expr"),
        _ => ("line", "statement"),
    }
}

fn short_preview(value: &Value) -> String {
    let raw = super::values::show(value);
    match raw.char_indices().nth(MAX_VALUE_PREVIEW) {
        Some((end, _)) => format!("{}…", &raw[..end]),
        None => raw,
    }
}

fn snapshot_scopes(
    scopes: &[Env],
    current_scope: usize,
    builtins: &HashMap<String, std::mem::Discriminant<Value>>,
) -> (
    Vec<VarSnapshot>,
    Vec<Json>,
    Vec<Json>,
    Vec<Json>,
    Vec<Json>,
    Vec<Json>,
    (usize, usize, usize, usize, usize),
) {
    let mut vars = Vec::new();
    let mut arrays = Vec::new();
    let mut strings = Vec::new();
    let mut objects = Vec::new();
    let mut smart_ptrs = Vec::new();
    let mut headers = Vec::new();
    let mut seen = HashSet::new();

    let mut total_var_bytes = 0usize;
    let mut heap_bytes = 0usize;
    let mut array_bytes = 0usize;
    let mut string_bytes = 0usize;
    let mut object_bytes = 0usize;

    let mut scope_name = "local";
    let mut next = Some(current_scope);
    while let Some(idx) = next {
        let Some(env) = scopes.get(idx) else {
            break;
        };
        let is_root = env.enclosing.is_none();
        if is_root {
            scope_name = "module";
        }
        let mut names = env.binding_order_snapshot();
        let known: HashSet<String> = names.iter().cloned().collect();
        let mut extra: Vec<String> = env
            .values
            .keys()
            .filter(|k| !known.contains(*k))
            .cloned()
            .collect();
        extra.sort();
        names.extend(extra);

        for name in names {
            if vars.len() >= MAX_VARS_PER_STEP {
                break;
            }
            if name.starts_with("__") || name == "self" || name == "super" {
                continue;
            }
            let Some(val) = env.values.get(&name) else {
                continue;
            };
            if is_root && builtins.get(&name) == Some(&std::mem::discriminant(val)) {
                continue;
            }
            if matches!(
                val,
                Value::Function(_)
                    | Value::UserFunction(_)
                    | Value::Class(_)
                    | Value::Struct(_)
                    | Value::Enum(_)
                    | Value::Interface(_)
                    | Value::EnumCtor(..)
            ) {
                continue;
            }
            if !seen.insert(name.clone()) {
                continue;
            }
            let is_const = env.consts.get(&name).copied().unwrap_or(false);
            let type_name = value_type_name(val).to_string();
            let size = sizeof_value(val);
            let (header_bytes, payload_bytes, storage, header_json) =
                inspect_value_header(&name, scope_name, val);

            total_var_bytes += size;
            match val {
                Value::Str(s) => {
                    string_bytes += s.len();
                    heap_bytes += payload_bytes;
                    strings.push(json!({
                        "name": name,
                        "scope": scope_name,
                        "byte_len": s.len(),
                        "char_len": s.chars().count(),
                        "capacity": s.capacity(),
                        "header_bytes": header_bytes,
                        "payload_bytes": s.len(),
                        "sso_eligible": s.len() <= SSO_MAX_LEN,
                        "storage": storage,
                    }));
                }
                Value::DynArray(da) => {
                    let meta = da.metadata_bytes();
                    let data = da.data_bytes();
                    let total = da.total_bytes();
                    let cap = da.capacity();
                    let len = da.len();
                    let util = if cap > 0 { (len as f64 / cap as f64) * 100.0 } else { 100.0 };
                    let elem_size = da.element_type.element_size();
                    let slack = cap.saturating_sub(len) * elem_size;
                    array_bytes += total;
                    heap_bytes += total;
                    arrays.push(json!({
                        "name": name,
                        "scope": scope_name,
                        "element_type": format!("{:?}", da.element_type),
                        "length": len,
                        "capacity": cap,
                        "metadata_bytes": meta,
                        "data_bytes": data,
                        "total_bytes": total,
                        "slack_bytes": slack,
                        "utilization_pct": util,
                        "inline_sao": len < 8,
                    }));
                }
                Value::Array(arr) => {
                    let meta = 24usize;
                    let data = arr.len() * 8;
                    let total = meta + data;
                    let cap = arr.capacity();
                    let util = if cap > 0 { (arr.len() as f64 / cap as f64) * 100.0 } else { 100.0 };
                    let slack = cap.saturating_sub(arr.len()) * 8;
                    array_bytes += total;
                    heap_bytes += total;
                    arrays.push(json!({
                        "name": name,
                        "scope": scope_name,
                        "element_type": "Any",
                        "length": arr.len(),
                        "capacity": cap,
                        "metadata_bytes": meta,
                        "data_bytes": data,
                        "total_bytes": total,
                        "slack_bytes": slack,
                        "utilization_pct": util,
                        "inline_sao": arr.len() < 8,
                    }));
                }
                Value::RawArray(elem_type, arr) => {
                    let data = arr.len() * 8;
                    array_bytes += data;
                    heap_bytes += data;
                    arrays.push(json!({
                        "name": name,
                        "scope": scope_name,
                        "element_type": elem_type,
                        "length": arr.len(),
                        "capacity": arr.len(),
                        "metadata_bytes": 0,
                        "data_bytes": data,
                        "total_bytes": data,
                        "slack_bytes": 0,
                        "utilization_pct": 100.0,
                        "inline_sao": arr.len() < 8,
                    }));
                }
                Value::Object(obj) => {
                    object_bytes += size;
                    heap_bytes += size;
                    objects.push(json!({
                        "name": name,
                        "scope": scope_name,
                        "class_name": "Object",
                        "field_count": obj.len(),
                        "header_bytes": 48,
                        "slot_bytes": obj.len() * 16,
                        "map_bytes": size.saturating_sub(48),
                        "total_bytes": size,
                        "packed_layout": false,
                    }));
                }
                Value::Instance(inst) => {
                    object_bytes += size;
                    heap_bytes += size;
                    let field_count = inst.fields.read().map(|f| f.len()).unwrap_or(0);
                    let packed = inst.layout.is_some();
                    let slot_bytes = inst
                        .layout
                        .as_ref()
                        .map(|l| l.get_final_size())
                        .unwrap_or(0);
                    objects.push(json!({
                        "name": name,
                        "scope": scope_name,
                        "class_name": inst.class_name,
                        "field_count": field_count.max(inst.lifetime.field_names().len()),
                        "header_bytes": std::mem::size_of::<usize>() * 6,
                        "slot_bytes": slot_bytes,
                        "map_bytes": size.saturating_sub(50 + slot_bytes),
                        "total_bytes": size,
                        "packed_layout": packed,
                    }));
                }
                Value::Share(sr) => {
                    heap_bytes += size;
                    smart_ptrs.push(json!({
                        "name": name,
                        "scope": scope_name,
                        "kind": "share",
                        "strong_count": sr.strong_count(),
                        "weak_count": sr.weak_count(),
                        "is_alive": sr.is_alive(),
                        "inner_type": value_type_name(&sr.snapshot()),
                        "header_bytes": std::mem::size_of::<ArcHeader>(),
                    }));
                }
                Value::Weak(wr) => {
                    smart_ptrs.push(json!({
                        "name": name,
                        "scope": scope_name,
                        "kind": "weak",
                        "strong_count": wr.strong_count(),
                        "weak_count": wr.weak_count(),
                        "is_alive": wr.is_alive(),
                        "inner_type": if wr.is_of_instance() { "instance" } else { "shared" },
                        "header_bytes": std::mem::size_of::<ArcHeader>(),
                    }));
                }
                _ => {}
            }

            if headers.len() < MAX_LIVE_HEADERS {
                headers.push(header_json.clone());
            }

            vars.push(VarSnapshot {
                name,
                scope: scope_name.to_string(),
                type_name,
                value: short_preview(val),
                size_bytes: size,
                header_bytes,
                payload_bytes,
                storage,
                is_const,
                header: header_json,
            });
        }

        if env.is_call {
            scope_name = "closure";
        }
        next = env.enclosing;
    }

    (
        vars,
        arrays,
        strings,
        objects,
        smart_ptrs,
        headers,
        (total_var_bytes, heap_bytes, array_bytes, string_bytes, object_bytes),
    )
}

fn inspect_value_header(name: &str, scope: &str, val: &Value) -> (usize, usize, String, Json) {
    let ptr_w = std::mem::size_of::<usize>();
    match val {
        Value::Share(sr) => {
            let hdr = std::mem::size_of::<ArcHeader>();
            let inner = sr.snapshot();
            let payload = sizeof_value(&inner);
            (
                hdr,
                payload,
                "arc_heap".into(),
                json!({
                    "name": name,
                    "scope": scope,
                    "header_kind": "ArcHeader",
                    "storage": "arc_heap",
                    "total_bytes": hdr + payload,
                    "header_bytes": hdr,
                    "payload_bytes": payload,
                    "align_bytes": std::mem::align_of::<ArcHeader>(),
                    "fields": [
                        { "name": "ref_count", "offset": 0, "size": ptr_w, "value": sr.strong_count().to_string(), "category": "atomic" },
                        { "name": "drop_fn", "offset": ptr_w, "size": ptr_w, "value": "runtime_drop", "category": "pointer" },
                        { "name": "size", "offset": ptr_w * 2, "size": ptr_w, "value": format!("{payload} B"), "category": "size" },
                        { "name": "align", "offset": ptr_w * 3, "size": ptr_w, "value": format!("{} B", std::mem::align_of::<ArcHeader>()), "category": "meta" },
                        { "name": "alloc_ptr", "offset": ptr_w * 4, "size": ptr_w, "value": if sr.is_alive() { "alive" } else { "dropped" }, "category": "pointer" },
                        { "name": "alloc_size", "offset": ptr_w * 5, "size": ptr_w, "value": format!("{} B (weak={})", hdr + payload, sr.weak_count()), "category": "size" },
                    ]
                }),
            )
        }
        Value::DynArray(da) => {
            let meta = da.metadata_bytes();
            let data = da.data_bytes();
            let elem_w = da.element_type.element_size();
            (
                meta,
                data,
                "heap_dyn_array".into(),
                json!({
                    "name": name,
                    "scope": scope,
                    "header_kind": "DynArrayHeader",
                    "storage": "heap_dyn_array",
                    "total_bytes": meta + data,
                    "header_bytes": meta,
                    "payload_bytes": data,
                    "align_bytes": ptr_w,
                    "fields": [
                        { "name": "data_ptr", "offset": 0, "size": ptr_w, "value": format!("[{:?}]", da.element_type), "category": "pointer" },
                        { "name": "len", "offset": ptr_w, "size": da.element_type.metadata_size(), "value": da.len().to_string(), "category": "size" },
                        { "name": "cap", "offset": ptr_w + da.element_type.metadata_size(), "size": da.element_type.metadata_size(), "value": da.capacity().to_string(), "category": "size" },
                        { "name": "elem_size", "offset": meta, "size": elem_w, "value": format!("{elem_w} B"), "category": "meta" },
                    ]
                }),
            )
        }
        Value::Array(arr) => {
            let meta = 24usize;
            let data = arr.len() * ptr_w;
            (
                meta,
                data,
                if arr.len() < 8 { "sao_candidate" } else { "heap_vec" }.into(),
                json!({
                    "name": name,
                    "scope": scope,
                    "header_kind": "VecHeader",
                    "storage": if arr.len() < 8 { "sao_candidate" } else { "heap_vec" },
                    "total_bytes": meta + data,
                    "header_bytes": meta,
                    "payload_bytes": data,
                    "align_bytes": ptr_w,
                    "fields": [
                        { "name": "ptr", "offset": 0, "size": ptr_w, "value": format!("[Any; {}]", arr.capacity()), "category": "pointer" },
                        { "name": "len", "offset": ptr_w, "size": ptr_w, "value": arr.len().to_string(), "category": "size" },
                        { "name": "capacity", "offset": ptr_w * 2, "size": ptr_w, "value": arr.capacity().to_string(), "category": "size" },
                    ]
                }),
            )
        }
        Value::Str(s) => {
            let sso = s.len() <= SSO_MAX_LEN;
            let hdr = if sso { std::mem::size_of::<SsoString>() } else { 24 };
            let payload = if sso { 0 } else { s.len() };
            (
                hdr,
                payload,
                if sso { "sso_inline" } else { "heap_string" }.into(),
                json!({
                    "name": name,
                    "scope": scope,
                    "header_kind": if sso { "SsoString" } else { "HeapStringHeader" },
                    "storage": if sso { "sso_inline" } else { "heap_string" },
                    "total_bytes": hdr + payload,
                    "header_bytes": hdr,
                    "payload_bytes": payload,
                    "align_bytes": ptr_w,
                    "fields": if sso {
                        vec![
                            json!({ "name": "inline_buf", "offset": 0, "size": SSO_MAX_LEN, "value": format!("{} / {} B", s.len(), SSO_MAX_LEN), "category": "payload" }),
                            json!({ "name": "len_tag", "offset": SSO_MAX_LEN, "size": 1, "value": s.len().to_string(), "category": "tag" }),
                            json!({ "name": "sso_flag", "offset": SSO_MAX_LEN + 1, "size": 1, "value": "inline (1)", "category": "tag" }),
                        ]
                    } else {
                        vec![
                            json!({ "name": "ptr", "offset": 0, "size": ptr_w, "value": "heap_utf8", "category": "pointer" }),
                            json!({ "name": "len", "offset": ptr_w, "size": ptr_w, "value": s.len().to_string(), "category": "size" }),
                            json!({ "name": "cap", "offset": ptr_w * 2, "size": ptr_w, "value": s.capacity().to_string(), "category": "size" }),
                        ]
                    }
                }),
            )
        }
        Value::Instance(inst) => {
            let hdr = 50usize;
            let field_count = inst.fields.read().map(|f| f.len()).unwrap_or(0);
            let total = sizeof_value(val);
            let payload = total.saturating_sub(hdr);
            let packed = inst.layout.is_some();
            (
                hdr,
                payload,
                if packed { "packed_instance" } else { "heap_instance" }.into(),
                json!({
                    "name": name,
                    "scope": scope,
                    "header_kind": "InstanceLifetime",
                    "storage": if packed { "packed_instance" } else { "heap_instance" },
                    "total_bytes": total,
                    "header_bytes": hdr,
                    "payload_bytes": payload,
                    "align_bytes": ptr_w,
                    "fields": [
                        { "name": "lifetime_id", "offset": 0, "size": 8, "value": inst.lifetime.id.to_string(), "category": "meta" },
                        { "name": "class_name", "offset": 8, "size": ptr_w, "value": inst.class_name, "category": "pointer" },
                        { "name": "drop_flags", "offset": 8 + ptr_w, "size": ptr_w, "value": format!("{} init", inst.lifetime.initialized_fields().len()), "category": "tag" },
                        { "name": "constructed", "offset": 8 + ptr_w * 2, "size": 1, "value": inst.lifetime.construction_complete().to_string(), "category": "tag" },
                        { "name": "destroyed", "offset": 9 + ptr_w * 2, "size": 1, "value": inst.lifetime.is_destroyed().to_string(), "category": "tag" },
                        { "name": "field_count", "offset": 16 + ptr_w * 2, "size": ptr_w, "value": field_count.to_string(), "category": "size" },
                    ]
                }),
            )
        }
        Value::Object(obj) => {
            let hdr = 48usize;
            let total = sizeof_value(val);
            let payload = total.saturating_sub(hdr);
            (
                hdr,
                payload,
                "heap_object_map".into(),
                json!({
                    "name": name,
                    "scope": scope,
                    "header_kind": "ObjectMapHeader",
                    "storage": "heap_object_map",
                    "total_bytes": total,
                    "header_bytes": hdr,
                    "payload_bytes": payload,
                    "align_bytes": ptr_w,
                    "fields": [
                        { "name": "bucket_ptr", "offset": 0, "size": ptr_w, "value": "hash_table", "category": "pointer" },
                        { "name": "bucket_mask", "offset": ptr_w, "size": ptr_w, "value": format!("{} entries", obj.len()), "category": "meta" },
                        { "name": "ctrl_bytes", "offset": ptr_w * 2, "size": 16, "value": "swiss_ctrl", "category": "tag" },
                        { "name": "growth_left", "offset": ptr_w * 2 + 16, "size": ptr_w, "value": obj.len().to_string(), "category": "size" },
                    ]
                }),
            )
        }
        _ => {
            let payload = sizeof_value(val);
            (
                8,
                payload,
                "stack_inline".into(),
                json!({
                    "name": name,
                    "scope": scope,
                    "header_kind": "ValueTag",
                    "storage": "stack_inline",
                    "total_bytes": 8 + payload,
                    "header_bytes": 8,
                    "payload_bytes": payload,
                    "align_bytes": 8,
                    "fields": [
                        { "name": "discriminant", "offset": 0, "size": 8, "value": value_type_name(val), "category": "tag" },
                        { "name": "scalar_payload", "offset": 8, "size": payload.max(1), "value": short_preview(val), "category": "payload" },
                    ]
                }),
            )
        }
    }
}

fn canonical_header_schemas() -> Vec<Json> {
    let ptr_w = std::mem::size_of::<usize>();
    let arc_size = std::mem::size_of::<ArcHeader>();
    let arc_align = std::mem::align_of::<ArcHeader>();
    let refcount_size = std::mem::size_of::<RefCount>();
    let owner_size = std::mem::size_of::<OwnershipTracker>();
    let sso_size = std::mem::size_of::<SsoString>();

    vec![
        json!({
            "id": "arc_header",
            "name": "ArcHeader",
            "source": "src/runtime/arc.rs",
            "repr": "#[repr(C)]",
            "total_bytes": arc_size,
            "align_bytes": arc_align,
            "description": "Thread-safe ARC allocation header stored immediately before the aligned user pointer.",
            "fields": [
                { "name": "ref_count", "type_name": "AtomicUsize", "offset": 0, "size": ptr_w, "category": "atomic", "note": "Strong reference count (Relaxed inc, Release dec + Acquire fence)" },
                { "name": "drop_fn", "type_name": "*mut u8", "offset": ptr_w, "size": ptr_w, "category": "pointer", "note": "Optional extern \"C\" destructor called before dealloc" },
                { "name": "size", "type_name": "usize", "offset": ptr_w * 2, "size": ptr_w, "category": "size", "note": "User payload byte size (excluding header & padding)" },
                { "name": "align", "type_name": "usize", "offset": ptr_w * 3, "size": ptr_w, "category": "meta", "note": "Requested user alignment (minimum 8 bytes, power of 2)" },
                { "name": "alloc_ptr", "type_name": "*mut u8", "offset": ptr_w * 4, "size": ptr_w, "category": "pointer", "note": "Base pointer returned by system allocator for safe dealloc" },
                { "name": "alloc_size", "type_name": "usize", "offset": ptr_w * 5, "size": ptr_w, "category": "size", "note": "Total bytes allocated (header + alignment padding + payload)" },
            ]
        }),
        json!({
            "id": "ref_count",
            "name": "RefCount",
            "source": "src/utils/memory.rs",
            "repr": "Rust",
            "total_bytes": refcount_size,
            "align_bytes": std::mem::align_of::<RefCount>(),
            "description": "Internal atomic strong/weak reference counter with unique tracking ID.",
            "fields": [
                { "name": "strong", "type_name": "AtomicUsize", "offset": 0, "size": ptr_w, "category": "atomic", "note": "Strong owner count (initial = 1)" },
                { "name": "weak", "type_name": "AtomicUsize", "offset": ptr_w, "size": ptr_w, "category": "atomic", "note": "Weak observer count (initial = 0)" },
                { "name": "id", "type_name": "u64", "offset": ptr_w * 2, "size": 8, "category": "meta", "note": "Monotonic allocation ID for tracing" },
            ]
        }),
        json!({
            "id": "ownership_tracker",
            "name": "OwnershipTracker",
            "source": "src/utils/memory.rs",
            "repr": "packed u64 atomic",
            "total_bytes": owner_size,
            "align_bytes": std::mem::align_of::<OwnershipTracker>(),
            "description": "Single-word atomic packing ownership state, borrow count, and exclusive borrow flag, plus optional allocation site string.",
            "fields": [
                { "name": "state", "type_name": "AtomicU64 (kind:8 | mut:1 | borrows:55)", "offset": 0, "size": 8, "category": "atomic", "note": "Bits 0..8 OwnershipKind, bit 8 mut_borrowed, bits 9..64 immutable borrow count" },
                { "name": "created_at", "type_name": "Option<String>", "offset": 8, "size": 24, "category": "pointer", "note": "Optional source location string for debugging" },
            ]
        }),
        json!({
            "id": "sso_string",
            "name": "SsoString",
            "source": "src/utils/memory.rs",
            "repr": "Inline <= 22B / Heap",
            "total_bytes": sso_size,
            "align_bytes": std::mem::align_of::<SsoString>(),
            "description": "Small String Optimization storing strings up to 22 bytes inline with zero heap allocation.",
            "fields": [
                { "name": "inline_buf", "type_name": "[u8; 22]", "offset": 0, "size": SSO_MAX_LEN, "category": "payload", "note": "UTF-8 bytes inline when len <= 22" },
                { "name": "len", "type_name": "u8", "offset": SSO_MAX_LEN, "size": 1, "category": "size", "note": "Inline byte length (0..=22)" },
                { "name": "is_inline", "type_name": "bool", "offset": SSO_MAX_LEN + 1, "size": 1, "category": "tag", "note": "1 = inline SSO, 0 = heap buffer" },
            ]
        }),
        json!({
            "id": "instance_lifetime",
            "name": "InstanceLifetime",
            "source": "src/memory/object_lifetime.rs",
            "repr": "Arc<InstanceLifetime>",
            "total_bytes": 48,
            "align_bytes": 8,
            "description": "Tracks field initialization DropFlags and reverse-declaration LIFO destruction per instance.",
            "fields": [
                { "name": "id", "type_name": "u64", "offset": 0, "size": 8, "category": "meta", "note": "Monotonic instance identity" },
                { "name": "flags", "type_name": "Mutex<DropFlags>", "offset": 8, "size": 16, "category": "tag", "note": "Bitset of initialized vs moved-out fields" },
                { "name": "field_names", "type_name": "Mutex<Vec<String>>", "offset": 24, "size": 16, "category": "pointer", "note": "Declaration order for LIFO drop" },
                { "name": "lifecycle_bits", "type_name": "4x AtomicBool", "offset": 40, "size": 4, "category": "atomic", "note": "construction_complete, parent_complete, destroyed, unpacked" },
            ]
        }),
        json!({
            "id": "dyn_array_header",
            "name": "DynArray Header",
            "source": "src/parsing/ast.rs",
            "repr": "ptr + 2*meta",
            "total_bytes": 24,
            "align_bytes": 8,
            "description": "Compact typed array metadata (pointer + typed length + capacity fields).",
            "fields": [
                { "name": "data_ptr", "type_name": "*mut T", "offset": 0, "size": ptr_w, "category": "pointer", "note": "Contiguous element buffer" },
                { "name": "length", "type_name": "meta (1..8 B)", "offset": ptr_w, "size": ptr_w, "category": "size", "note": "Active element count" },
                { "name": "capacity", "type_name": "meta (1..8 B)", "offset": ptr_w * 2, "size": ptr_w, "category": "size", "note": "Allocated slot count before growth" },
            ]
        }),
        json!({
            "id": "aot_alloc_meta",
            "name": "AotAllocationMetadata",
            "source": "src/backends/aot/memory/mod.rs",
            "repr": "Compiler RAII Record",
            "total_bytes": 48,
            "align_bytes": 8,
            "description": "Metadata tracked by AOT backend for deterministic scope-exit RAII cleanup and safety checks.",
            "fields": [
                { "name": "id", "type_name": "u64", "offset": 0, "size": 8, "category": "meta", "note": "Unique allocation ID" },
                { "name": "size", "type_name": "u64", "offset": 8, "size": 8, "category": "size", "note": "Allocated byte count" },
                { "name": "elem_size", "type_name": "Option<u64>", "offset": 16, "size": 8, "category": "size", "note": "Element stride for typed buffers" },
                { "name": "scope_id", "type_name": "u64", "offset": 24, "size": 8, "category": "meta", "note": "Owning lexical scope for RAII free" },
                { "name": "flags", "type_name": "escapes | is_unsafe", "offset": 32, "size": 8, "category": "tag", "note": "Escape-analysis & unsafe region flags" },
                { "name": "source_loc", "type_name": "SourceLocation", "offset": 40, "size": 8, "category": "pointer", "note": "File, line, and column pointer" },
            ]
        }),
    ]
}

fn build_insights(
    stats: &ProgramMemoryStats,
    report: &MemoryReport,
    arrays: &[Json],
    strings: &[Json],
    peak_depth: u32,
) -> Vec<Json> {
    let mut out = Vec::new();
    let total_slack: u64 = arrays.iter().filter_map(|a| a["slack_bytes"].as_u64()).sum();
    if total_slack >= 32 {
        out.push(json!({
            "severity": "info",
            "category": "capacity",
            "title": format!("{total_slack} bytes of unused array capacity"),
            "detail": "One or more arrays have allocated capacity beyond their current length. Pre-sizing or tightening growth can trim heap overhead."
        }));
    }
    let sso_count = strings.iter().filter(|s| s["sso_eligible"] == true).count();
    if sso_count > 0 {
        out.push(json!({
            "severity": "ok",
            "category": "sso",
            "title": format!("{sso_count} string(s) fit in SSO (<= {SSO_MAX_LEN} B)"),
            "detail": "These strings qualify for inline Small String Optimization without heap allocation overhead."
        }));
    }
    if stats.total_array_metadata_bytes > 0 && stats.total_array_data_bytes > 0 {
        let ratio = (stats.total_array_metadata_bytes as f64
            / (stats.total_array_metadata_bytes + stats.total_array_data_bytes) as f64)
            * 100.0;
        if ratio > 40.0 {
            out.push(json!({
                "severity": "warning",
                "category": "overhead",
                "title": format!("High array header overhead ({ratio:.1}%)"),
                "detail": format!(
                    "Array metadata ({} B) makes up {ratio:.1}% of total array memory ({} B data). Prefer raw or packed typed arrays for small hot buffers.",
                    stats.total_array_metadata_bytes, stats.total_array_data_bytes
                )
            }));
        }
    }
    if report.failed_allocations > 0 {
        out.push(json!({
            "severity": "error",
            "category": "allocator",
            "title": format!("{} failed allocation request(s)", report.failed_allocations),
            "detail": "The instrumented allocator recorded allocation failures during this run."
        }));
    }
    if report.bump_fragmentation_bp > 1500 {
        out.push(json!({
            "severity": "warning",
            "category": "fragmentation",
            "title": format!("Bump fragmentation {:.1}% ({} bp)", report.bump_fragmentation_bp as f64 / 100.0, report.bump_fragmentation_bp),
            "detail": "Bump allocator reserved capacity exceeds live payload bytes significantly."
        }));
    }
    if stats.method_cache_lookups > 0 {
        let hit_pct = (stats.method_cache_hits as f64 / stats.method_cache_lookups as f64) * 100.0;
        out.push(json!({
            "severity": if hit_pct >= 80.0 { "ok" } else { "info" },
            "category": "cache",
            "title": format!("Method cache hit ratio {hit_pct:.1}%"),
            "detail": format!("{} hits out of {} lookups across {} cached entries.", stats.method_cache_hits, stats.method_cache_lookups, stats.method_cache_count)
        }));
    }
    if peak_depth >= 16 {
        out.push(json!({
            "severity": "warning",
            "category": "stack",
            "title": format!("Deep call stack reached ({peak_depth} frames)"),
            "detail": "Consider iterative rewriting or tail-call friendly structure if stack growth scales with input."
        }));
    }
    if out.is_empty() {
        out.push(json!({
            "severity": "ok",
            "category": "health",
            "title": "Clean memory profile",
            "detail": "No high header overhead, allocation failures, or severe fragmentation observed."
        }));
    }
    out
}
