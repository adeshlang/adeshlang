//! Stops the interpreter between statements for the debugger.
//!
//! [`Interpreter::exec_stmt`] and [`Exec::exec_stmt`] ask [`is_enabled`] first.
//! If a debugger is attached they go through [`run`], which knows the calls that
//! are active and decides whether the program stops here. Only the thread that
//! runs the main module stops.
//!
//! [`is_enabled`]: crate::debugger::is_enabled
//! [`Exec::exec_stmt`]: super::exec::core::Exec

use super::exec::core::Exec;
use super::interpreter::{Env, ModuleLoader};
use super::interpreter_core::Interpreter;
use crate::debugger::breakpoints::{Breakpoint, source};
use crate::debugger::session::{self, Served, Session};
use crate::debugger::values::{self, Entry};
use crate::debugger::{is_enabled, source_map};
use crate::parsing::ast::{Expr, Stmt, StmtKind, UserFn, Value};
use serde_json::{Value as Json, json};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Calls below this depth keep their frame even if they are tail calls.
const MAX_KEPT_FRAMES: usize = 200;

/// What runs the code of a frame.
pub(super) trait Host {
    fn scopes(&self) -> &[Env];
    fn evaluate(&mut self, scope: usize, expression: &Expr) -> Result<Value, String>;
}

impl Host for Interpreter {
    fn scopes(&self) -> &[Env] {
        &self.envs
    }

    fn evaluate(&mut self, scope: usize, expression: &Expr) -> Result<Value, String> {
        let mut loader = ModuleLoader::new(std::path::Path::new("."));
        self.without_pending_error(|host| host.eval_expr(expression, scope, &mut loader))
    }
}

impl Host for Exec {
    fn scopes(&self) -> &[Env] {
        &self.envs
    }

    fn evaluate(&mut self, scope: usize, expression: &Expr) -> Result<Value, String> {
        let current = std::mem::replace(&mut self.current, scope);
        let result = self.eval_expr(expression);
        self.current = current;
        result
    }
}

/// A call that is active, or the code of a module outside of functions.
struct Frame {
    name: String,
    is_module: bool,
    /// Code that is not in the source as such, like the parts of a template.
    is_hidden: bool,
    /// `None` for the modules of the language.
    file: Option<Arc<str>>,
    line: usize,
    column: usize,
    /// The first statement that ran on `line`. Another one on the same line is
    /// part of the same step, but when this one runs again, a loop went round.
    first: *const Stmt,
    scope: usize,
    host: Option<*mut dyn Host>,
}

#[derive(Clone, Copy)]
enum Step {
    Into,
    Over(usize),
    Out(usize),
}

#[derive(Default)]
struct State {
    frames: Vec<Frame>,
    step: Option<Step>,
    /// The handlers of the `try` statements that are active, with the number of
    /// frames outside of each.
    handlers: Vec<(*const Stmt, usize)>,
    /// The error that is on its way, if it was reported or passed over.
    error: Option<String>,
    /// The names that every program has, and what they are at first.
    builtins: HashMap<String, std::mem::Discriminant<Value>>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    /// The statement that [`run`] is about to execute.
    static ENTERED: Cell<*const Stmt> = const { Cell::new(ptr::null()) };
    /// Whether the debugger itself is evaluating something.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

fn with<T>(run: impl FnOnce(&mut State) -> T) -> Option<T> {
    STATE.with(|state| state.borrow_mut().as_mut().map(run))
}

/// Ends the frame that [`enter`] began.
pub(super) struct FrameGuard(bool);

impl Drop for FrameGuard {
    fn drop(&mut self) {
        if self.0 {
            with(|state| state.frames.pop());
        }
    }
}

/// Begins the frame of a call of `function`.
#[inline(always)]
pub(super) fn enter(function: &UserFn) -> FrameGuard {
    if !is_enabled() {
        return FrameGuard(false);
    }
    enter_function(function)
}

#[cold]
#[inline(never)]
fn enter_function(function: &UserFn) -> FrameGuard {
    let name = match (&function.defining_class, function.name.as_str()) {
        (_, "" | "<anon>") => "(function)".to_string(),
        (Some(class), "__ctor__") => format!("{class}.constructor"),
        (Some(class), name) => format!("{class}.{name}"),
        (None, name) => name.to_string(),
    };
    let file = source_map::file_of_function(Arc::as_ptr(&function.body));
    if crate::debugger::is_trace_enabled() {
        let depth = with(|state| state.frames.len() + 1).unwrap_or(1);
        let first_line = function.body.first().map(|s| s.span.line).unwrap_or(0);
        crate::debugger::trace::record_call(&name, depth, file.as_deref(), first_line);
    }
    push(Frame {
        name,
        is_module: false,
        file,
        ..Frame::module()
    })
}

/// Begins a frame for code that the user did not write as statements.
pub(super) fn enter_hidden() -> FrameGuard {
    if !is_enabled() {
        return FrameGuard(false);
    }
    push(Frame {
        is_hidden: true,
        is_module: false,
        ..Frame::module()
    })
}

fn push(frame: Frame) -> FrameGuard {
    if BUSY.get() {
        return FrameGuard(false);
    }
    FrameGuard(with(|state| state.frames.push(frame)).is_some())
}

impl Frame {
    fn module() -> Self {
        Self {
            name: "(module)".to_string(),
            is_module: true,
            is_hidden: false,
            file: None,
            line: 0,
            column: 0,
            first: ptr::null(),
            scope: 0,
            host: None,
        }
    }
}

/// Whether a returned call must keep the frame of its caller.
#[inline(always)]
pub(super) fn keeps_frames() -> bool {
    is_enabled() && with(|state| state.frames.len() < MAX_KEPT_FRAMES).unwrap_or(false)
}

/// The code of the module has run. What comes now, `main`, has no place in it,
/// and is the next step.
pub(super) fn leave_module_code() {
    if is_enabled() {
        with(|state| {
            if let Some(frame) = state.frames.last_mut() {
                frame.line = 0;
            }
            if let Some(Step::Over(1)) = state.step {
                state.step = Some(Step::Into);
            }
        });
    }
}

/// Begins the session, when the main module is about to run.
pub(super) fn begin(globals: &Env) -> FrameGuard {
    let tracing = crate::debugger::is_trace_enabled();
    let session = session::current();
    if session.is_none() && !tracing {
        return FrameGuard(false);
    }
    if STATE.with(|state| state.borrow().is_some()) {
        return push(Frame::module());
    }
    if let Some(session) = session {
        session.wait_for_start();
    }
    if tracing {
        crate::debugger::trace::capture_builtins(globals);
    }
    let builtins = globals.values.iter();
    let state = State {
        step: session.is_some_and(|s| s.stop_on_entry).then_some(Step::Into),
        builtins: builtins
            .map(|(name, value)| (name.clone(), std::mem::discriminant(value)))
            .collect(),
        ..State::default()
    };
    STATE.with(|slot| *slot.borrow_mut() = Some(state));
    push(Frame::module())
}

/// Executes `statement` with `execute`, and stops before it or at its error if
/// the debugger wants that. `None` if it must be executed without all this.
#[cold]
#[inline(never)]
pub(super) fn run<H: Host + 'static, T, E: std::fmt::Display>(
    host: &mut H,
    statement: &Stmt,
    scope: usize,
    module: Option<&str>,
    execute: impl FnOnce(&mut H) -> Result<T, E>,
) -> Option<Result<T, E>> {
    if BUSY.get() || ENTERED.replace(ptr::null()) == ptr::from_ref(statement) {
        return None;
    }
    before(host, statement, scope, module)?;
    let _import = matches!(
        statement.kind,
        StmtKind::Import { .. } | StmtKind::ImportDefault { .. } | StmtKind::ImportNames { .. }
    )
    .then(|| push(Frame::module()));
    let handlers = with(|state| {
        let outside = state.handlers.len();
        if let StmtKind::TryCatch { catch_block, .. } = &statement.kind {
            let frames = state.frames.len();
            state.handlers.push((&raw const **catch_block, frames));
        }
        outside
    })?;
    ENTERED.set(statement);
    let result = execute(host);
    ENTERED.set(ptr::null());
    if let Err(error) = &result {
        failed(host, scope, &error.to_string());
    }
    with(|state| state.handlers.truncate(handlers));
    Some(result)
}

/// What to do before `statement`. `None` if this thread is not debugged.
fn before<H: Host + 'static>(
    host: &mut H,
    statement: &Stmt,
    scope: usize,
    module: Option<&str>,
) -> Option<()> {
    let tracing = crate::debugger::is_trace_enabled();
    let session = session::current();
    if session.is_none() && !tracing {
        return None;
    }
    let address = ptr::from_ref(statement);
    let host_ptr: *mut dyn Host = host;
    let (place, step, trace_ctx) = with(|state| {
        if state.handlers.last().is_some_and(|(at, _)| *at == address) {
            // The error arrived at its handler.
            state.handlers.pop();
            state.error = None;
        }
        let depth = state.frames.len();
        let frame = state.frames.last_mut()?;
        if frame.is_hidden {
            return None;
        }
        frame.scope = scope;
        frame.host = Some(host_ptr);
        if !source_map::is_step(&statement.kind) || statement.span.line == 0 {
            return None;
        }
        if frame.is_module {
            frame.file = module.and_then(source_map::file_of_module);
        }
        let line = statement.span.line;
        let is_new = frame.line != line || frame.first == address;
        frame.column = statement.span.col;
        if is_new {
            frame.line = line;
            frame.first = address;
        }
        let file = frame.file.clone().or_else(|| {
            tracing.then(|| Arc::from(module.unwrap_or("<module>")))
        })?;
        let steps = is_new
            && match state.step {
                None => false,
                Some(Step::Into) => true,
                Some(Step::Over(limit)) => depth <= limit,
                Some(Step::Out(limit)) => depth < limit,
            };
        let trace_ctx = (tracing && is_new).then(|| {
            let stack: Vec<(String, String, usize)> = state
                .frames
                .iter()
                .rev()
                .filter(|f| !f.is_hidden)
                .map(|f| {
                    (
                        f.name.clone(),
                        f.file.as_deref().unwrap_or("<module>").to_string(),
                        f.line,
                    )
                })
                .collect();
            let fn_name = state
                .frames
                .last()
                .map(|f| f.name.clone())
                .unwrap_or_else(|| "(module)".to_string());
            (file.to_string(), fn_name, depth, stack)
        });
        Some((is_new.then_some((file, line)), steps, trace_ctx))
    })?
    .unwrap_or((None, false, None));
    if let Some((file, fn_name, depth, stack)) = trace_ctx {
        crate::debugger::trace::record_step(
            statement,
            &file,
            &fn_name,
            depth,
            &stack,
            host.scopes(),
            scope,
        );
    }
    let Some(session) = session else {
        return Some(());
    };
    let hit = match &place {
        Some((file, line)) => hit_breakpoints(session, file, *line),
        None => Vec::new(),
    };
    let is_in_code = with(|state| {
        state
            .frames
            .last()
            .is_some_and(|frame| frame.file.is_some())
    });
    let reason = if !hit.is_empty() {
        "breakpoint"
    } else if step {
        if session.stop_on_entry && with(|state| state.frames.len()) == Some(1) && is_entry() {
            "entry"
        } else {
            "step"
        }
    } else if session.pause.load(Ordering::Relaxed) && is_in_code == Some(true) {
        "pause"
    } else {
        return Some(());
    };
    stop(
        session,
        json!({ "reason": reason, "hitBreakpointIds": hit }),
        None,
    );
    Some(())
}

/// Whether the program has not stopped before.
fn is_entry() -> bool {
    thread_local!(static ENTRY: Cell<bool> = const { Cell::new(true) });
    ENTRY.replace(false)
}

/// The breakpoints at which the program stops now. Others print their message.
fn hit_breakpoints(session: &Session, file: &Arc<str>, line: usize) -> Vec<u64> {
    let all = session.breakpoints().at(file, line);
    let mut hit = Vec::new();
    for Breakpoint {
        id,
        condition,
        hit_count,
        log,
        ..
    } in all
    {
        if let Some(condition) = &condition {
            match evaluate_in(top(), condition, false) {
                Ok(value) if !value.truthy() => continue,
                Ok(_) => {}
                Err(error) => {
                    let text = format!("The condition `{condition}` failed: {error}\n");
                    print(session, "stderr", &text, file, line);
                }
            }
        }
        let hits = session.breakpoints().count(file, id);
        if hit_count.is_some_and(|count| !count.allows(hits)) {
            continue;
        }
        match log {
            Some(message) => {
                let text = expand(&message, |expression| {
                    match evaluate_in(top(), expression, false) {
                        Ok(Value::Str(text)) => text,
                        Ok(value) => values::show(&value),
                        Err(error) => format!("<{error}>"),
                    }
                });
                flush();
                print(session, "console", &format!("{text}\n"), file, line);
            }
            None => hit.push(id),
        }
    }
    hit
}

fn print(session: &Session, category: &str, text: &str, file: &str, line: usize) {
    session.sender.event(
        "output",
        json!({ "category": category, "output": text, "source": source(file), "line": line }),
    );
}

/// Replaces each `{expression}` of a log message.
fn expand(message: &str, mut evaluate: impl FnMut(&str) -> String) -> String {
    let mut text = String::new();
    let mut rest = message;
    while let Some(start) = rest.find('{') {
        let mut depth = 0;
        let end = rest[start..].char_indices().find_map(|(at, c)| {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                _ => {}
            }
            (depth == 0).then_some(start + at)
        });
        let Some(end) = end else {
            break;
        };
        text.push_str(&rest[..start]);
        text.push_str(&evaluate(&rest[start + 1..end]));
        rest = &rest[end + 1..];
    }
    text + rest
}

/// Everything that the program printed so far appears before it stops.
fn flush() {
    super::stdio::flush_all();
    super::fast_print::flush_force();
}

/// `error` left a statement. Stops at the first one it leaves.
fn failed<H: Host + 'static>(host: &mut H, scope: usize, error: &str) {
    if crate::debugger::is_trace_enabled() {
        let info = with(|state| {
            let depth = state.frames.len();
            let frame = state.frames.last()?;
            Some((
                frame.file.as_deref().unwrap_or("<module>").to_string(),
                frame.line,
                frame.name.clone(),
                depth,
            ))
        })
        .flatten();
        if let Some((file, line, fn_name, depth)) = info {
            let clean = super::message_without_location(error);
            crate::debugger::trace::record_error(&clean, &file, line, &fn_name, depth);
        }
    }
    let Some(session) = session::current() else {
        return;
    };
    let host: *mut dyn Host = host;
    let is_new = with(|state| {
        let is_new = state.error.as_deref() != Some(error);
        let is_handled = !state.handlers.is_empty();
        if is_new {
            state.error = Some(error.to_string());
        }
        let Some(frame) = state.frames.last_mut() else {
            return false;
        };
        if frame.is_hidden || frame.file.is_none() {
            // Code of the language: the error belongs to its caller.
            state.error = None;
            return false;
        }
        frame.scope = scope;
        frame.host = Some(host);
        is_new
            && (session.stop_at_all_errors.load(Ordering::Relaxed)
                || !is_handled && session.stop_at_uncaught_errors.load(Ordering::Relaxed))
    });
    if is_new == Some(true) {
        let text = super::message_without_location(error);
        let event = json!({
            "reason": "exception",
            "description": "Stopped at an error",
            "text": text,
        });
        stop(session, event, Some(&text));
    }
}

/// What the client can open while the program is stopped.
enum Handle {
    Scope(usize, Kind),
    Value(usize, Value, Option<String>),
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Local,
    Closure,
    Module,
}

fn stop(session: &Session, mut event: Json, error: Option<&str>) {
    with(|state| state.step = None);
    flush();
    event["threadId"] = json!(1);
    event["allThreadsStopped"] = json!(true);
    let changed = session.breakpoints().place_all();
    report_breakpoints(session, changed);
    let mut handles = Vec::new();
    session.stop(event, |request| serve(request, &mut handles, error));
}

fn report_breakpoints(session: &Session, changed: Vec<Json>) {
    for breakpoint in changed {
        let body = json!({ "reason": "changed", "breakpoint": breakpoint });
        session.sender.event("breakpoint", body);
    }
}

/// The program loaded a file, so its breakpoints find their lines.
pub(crate) fn file_loaded() {
    if let Some(session) = session::current() {
        let changed = session.breakpoints().place_all();
        report_breakpoints(session, changed);
    }
}

fn top() -> usize {
    with(|state| state.frames.len().saturating_sub(1)).unwrap_or(0)
}

fn serve(request: &Json, handles: &mut Vec<Handle>, error: Option<&str>) -> Served {
    let arguments = &request["arguments"];
    let number = |name: &str| arguments[name].as_u64().unwrap_or(0) as usize;
    // The client counts frames from 1.
    let frame = match number("frameId") {
        0 => top(),
        id => id - 1,
    };
    let step = |step: Step| {
        with(|state| state.step = Some(step));
        Served::Resume(Json::Null)
    };
    let depth = top() + 1;
    match request["command"].as_str().unwrap_or_default() {
        "continue" => Served::Resume(json!({ "allThreadsContinued": true })),
        "next" => step(Step::Over(depth)),
        "stepIn" => step(Step::Into),
        "stepOut" => step(Step::Out(depth)),
        "stackTrace" => Served::Reply(Ok(stack(number("startFrame"), number("levels")))),
        "scopes" => Served::Reply(scopes(frame, handles)),
        "variables" => Served::Reply(variables(arguments, handles)),
        "setVariable" => Served::Reply(set_variable(arguments, handles)),
        "evaluate" => {
            let text = arguments["expression"].as_str().unwrap_or_default();
            let is_hover = arguments["context"] == "hover";
            let result = evaluate_in(frame, text, is_hover);
            Served::Reply(result.map(|value| {
                let text = text.trim().to_string();
                describe(value, frame, Some(text), "result", handles)
            }))
        }
        "exceptionInfo" => Served::Reply(match error {
            Some(text) => Ok(json!({
                "exceptionId": "error",
                "description": text,
                "breakMode": "always",
            })),
            None => Err("The program did not stop at an error".to_string()),
        }),
        other => Served::Reply(Err(format!("`{other}` is not supported"))),
    }
}

fn stack(start: usize, levels: usize) -> Json {
    with(|state| {
        let mut frames = Vec::new();
        for (index, frame) in state.frames.iter().enumerate().rev() {
            if frame.is_hidden || frame.line == 0 {
                continue;
            }
            let mut text = json!({
                "id": index + 1,
                "name": frame.name,
                "line": frame.line,
                "column": frame.column,
            });
            match &frame.file {
                Some(file) => text["source"] = source(file),
                None => text["presentationHint"] = json!("subtle"),
            }
            frames.push(text);
        }
        let total = frames.len();
        let levels = if levels == 0 { total } else { levels };
        let page: Vec<_> = frames.into_iter().skip(start).take(levels).collect();
        json!({ "stackFrames": page, "totalFrames": total })
    })
    .unwrap_or_default()
}

/// Runs `work` with what executes the frame, and the scope it is in.
fn with_host<T>(
    frame: usize,
    work: impl FnOnce(&mut dyn Host, usize) -> Result<T, String>,
) -> Result<T, String> {
    let (host, scope) = with(|state| {
        let frame = state.frames.get(frame)?;
        Some((frame.host?, frame.scope))
    })
    .flatten()
    .ok_or("This call has no variables")?;
    // SAFETY: `before` and `failed` took this pointer from the exclusive
    // reference that executes the frame. The frame is still active, so the host
    // is alive, and everything that holds the reference waits for the call in
    // which the program stopped.
    let host = unsafe { &mut *host };
    BUSY.set(true);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(host, scope)));
    BUSY.set(false);
    result.unwrap_or_else(|_| Err("The evaluation failed".to_string()))
}

fn evaluate_in(frame: usize, text: &str, is_hover: bool) -> Result<Value, String> {
    let expression = parse(text)?;
    if is_hover && !values::is_harmless(&expression) {
        return Err("This could change the program".to_string());
    }
    let result = with_host(frame, |host, scope| host.evaluate(scope, &expression));
    flush();
    result.map_err(|error| super::message_without_location(&error))
}

fn parse(text: &str) -> Result<Expr, String> {
    let text = text.trim().trim_end_matches(';');
    if text.is_empty() {
        return Err("There is no expression".to_string());
    }
    let tokens = crate::parsing::lexer::Lexer::new(text)
        .tokenize()
        .map_err(|error| error.message)?;
    crate::parsing::parser::Parser::new(tokens, None)
        .parse_whole_expression()
        .map_err(|error| error.message)
}

fn scopes(frame: usize, handles: &mut Vec<Handle>) -> Result<Json, String> {
    let mut list = Vec::new();
    for (kind, name) in [
        (Kind::Local, "Local"),
        (Kind::Closure, "Closure"),
        (Kind::Module, "Module"),
    ] {
        let count = entries(frame, kind)?.len();
        if count == 0 && kind != Kind::Local {
            continue;
        }
        handles.push(Handle::Scope(frame, kind));
        let mut scope = json!({
            "name": name,
            "variablesReference": handles.len(),
            "namedVariables": count,
            "expensive": false,
        });
        if kind == Kind::Local {
            scope["presentationHint"] = json!("locals");
        }
        list.push(scope);
    }
    Ok(json!({ "scopes": list }))
}

/// The variables of a frame, in the order in which they were declared.
fn entries(frame: usize, wanted: Kind) -> Result<Vec<Entry>, String> {
    let (is_module, name, builtins) = with(|state| {
        let active = state.frames.get(frame)?;
        Some((
            active.is_module,
            active.name.clone(),
            state.builtins.clone(),
        ))
    })
    .flatten()
    .ok_or("There is no such call")?;
    let chain = with_host(frame, |host, scope| {
        let scopes = host.scopes();
        let mut chain = Vec::new();
        let mut kind = Kind::Local;
        let mut next = Some(scope);
        while let Some(at) = next {
            let Some(scope) = scopes.get(at) else {
                break;
            };
            next = scope.enclosing;
            if next.is_none() {
                kind = Kind::Module;
            }
            chain.push((kind, variables_of(scopes, scope)));
            if scope.is_call {
                kind = Kind::Closure;
            }
        }
        Ok(chain)
    })?;
    let own_name = name.rsplit('.').next().unwrap_or_default();
    let mut seen = HashSet::new();
    let mut groups = Vec::new();
    for (kind, variables) in chain {
        let mut group = Vec::new();
        for (name, value) in variables {
            let is_builtin = kind == Kind::Module
                && builtins.get(&name) == Some(&std::mem::discriminant(&value));
            let is_noise = name.starts_with("__")
                || name == "self"
                || name == "super"
                || name == "this" && has_no_instance(&value)
                || !is_module
                    && name == own_name
                    && kind == Kind::Local
                    && matches!(value, Value::UserFunction(_));
            if is_builtin || is_noise || !seen.insert(name.clone()) || kind != wanted {
                continue;
            }
            group.push(Entry {
                path: Some(name.clone()),
                name,
                value: Ok(value),
            });
        }
        groups.push(group);
    }
    // The outer scopes were declared first.
    let mut list: Vec<_> = groups.into_iter().rev().flatten().collect();
    if wanted == Kind::Module {
        list.sort_by_key(|entry| {
            matches!(
                entry.value,
                Ok(Value::UserFunction(_) | Value::Function(_) | Value::Class(_))
            )
        });
    }
    Ok(list)
}

/// Functions outside of classes have a `this` as well.
fn has_no_instance(this: &Value) -> bool {
    match this {
        Value::Null => true,
        Value::Instance(instance) => instance.class_name == "<no class>",
        _ => false,
    }
}

fn variables_of(scopes: &[Env], scope: &Env) -> Vec<(String, Value)> {
    let mut names = scope.binding_order_snapshot();
    let known: HashSet<_> = names.iter().cloned().collect();
    let mut others: Vec<_> = scope
        .values
        .keys()
        .filter(|name| !known.contains(*name))
        .collect();
    others.sort();
    names.extend(others.into_iter().cloned());
    let mut variables: Vec<_> = scope
        .aliases()
        .iter()
        .filter_map(|(name, target)| {
            let value = scopes.get(target.env)?.values.get(&target.name)?;
            Some((name.clone(), value.clone()))
        })
        .collect();
    variables.extend(names.into_iter().filter_map(|name| {
        let value = scope.values.get(&name)?.clone();
        Some((name, value))
    }));
    variables
}

fn handle(reference: usize, handles: &[Handle]) -> Result<&Handle, String> {
    reference
        .checked_sub(1)
        .and_then(|index| handles.get(index))
        .ok_or_else(|| "The program has moved on".to_string())
}

fn children(handle: &Handle, start: usize, limit: usize) -> Result<(usize, Vec<Entry>), String> {
    Ok(match handle {
        Handle::Scope(frame, kind) => {
            let all = entries(*frame, *kind)?;
            (*frame, all.into_iter().skip(start).take(limit).collect())
        }
        Handle::Value(frame, value, path) => (
            *frame,
            values::children(value, path.as_deref(), start, limit),
        ),
    })
}

fn variables(arguments: &Json, handles: &mut Vec<Handle>) -> Result<Json, String> {
    let number = |name: &str| arguments[name].as_u64().unwrap_or(0) as usize;
    let limit = match number("count") {
        0 => 1000,
        count => count,
    };
    let parent = handle(number("variablesReference"), handles)?;
    let (frame, entries) = children(parent, number("start"), limit)?;
    let list: Vec<_> = entries
        .into_iter()
        .map(|entry| {
            let mut text = match entry.value {
                Ok(value) => describe(value, frame, entry.path, "value", handles),
                Err(error) => json!({ "value": error, "variablesReference": 0 }),
            };
            text["name"] = json!(entry.name);
            text
        })
        .collect();
    Ok(json!({ "variables": list }))
}

/// The text of `value`, and a handle if it has parts.
fn describe(
    value: Value,
    frame: usize,
    path: Option<String>,
    field: &str,
    handles: &mut Vec<Handle>,
) -> Json {
    let mut text = json!({ "type": values::type_of(&value), "variablesReference": 0 });
    text[field] = json!(values::show(&value));
    if let Some(path) = &path {
        text["evaluateName"] = json!(path);
    }
    if let Some(count) = values::count(&value).filter(|count| *count > 0) {
        let kind = match values::is_indexed(&value) {
            true => "indexedVariables",
            false => "namedVariables",
        };
        text[kind] = json!(count);
        handles.push(Handle::Value(frame, value, path));
        text["variablesReference"] = json!(handles.len());
    }
    text
}

fn set_variable(arguments: &Json, handles: &mut Vec<Handle>) -> Result<Json, String> {
    let text = |name: &str| arguments[name].as_str().unwrap_or_default();
    let reference = arguments["variablesReference"].as_u64().unwrap_or(0) as usize;
    let (frame, entries) = children(handle(reference, handles)?, 0, usize::MAX)?;
    let path = entries
        .into_iter()
        .find(|entry| entry.name == text("name"))
        .and_then(|entry| entry.path)
        .ok_or("This value cannot be changed")?;
    // On its own first, so that the text cannot be more than a value.
    parse(text("value"))?;
    evaluate_in(frame, &format!("{path} = ({}\n)", text("value")), false)?;
    let value = evaluate_in(frame, &path, false)?;
    Ok(describe(value, frame, Some(path), "value", handles))
}

#[cfg(test)]
mod tests {
    use super::expand;

    #[test]
    fn expands_log_messages() {
        let upper = |text: &str| text.to_uppercase();
        assert_eq!(expand("a {b} c {d}", upper), "a B c D");
        assert_eq!(expand("{f({x: 1})}", upper), "F({X: 1})");
        assert_eq!(expand("open { here", upper), "open { here");
    }
}
