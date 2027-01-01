//! A program in the debugger: the client of `adesh debug-adapter`, which speaks
//! the Debug Adapter Protocol.

use crate::{EventSink, language::{read_frame, write_frame}, process::{ManagedChild, validate_program_args}};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}},
    time::{Duration, Instant},
};
use studio_core::{StudioError, StudioResult, contracts::{DebugCommand, DebugErrors, DebugFile, DebugFrame, DebugOptions, DebugScope, DebugVariable, StudioEvent}};
use tokio::{io::{AsyncReadExt, BufReader}, process::ChildStdin, sync::{Mutex as AsyncMutex, oneshot, watch}};

const MAX_OUTPUT: usize = 2 * 1024 * 1024;
const MAX_TEXT: usize = 4096;
/// An evaluation runs code of the program, which can take long or never end.
const REQUEST_LIMIT: Duration = Duration::from_secs(20);

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<StudioResult<Value>>>>>;
/// The file and the line that were asked for, by the adapter's number of the breakpoint.
type Places = Arc<Mutex<HashMap<u64, (String, u32)>>>;

pub struct DebugLaunch<'a> {
    pub executable: &'a Path,
    pub root: &'a Path,
    pub source: &'a Path,
    pub options: &'a DebugOptions,
}

pub struct DebugSession {
    pub job_id: String,
    root: PathBuf,
    writer: Arc<AsyncMutex<ChildStdin>>,
    pending: Pending,
    places: Places,
    sequence: AtomicU64,
    stop: watch::Sender<bool>,
    done: Arc<AtomicBool>,
    sink: EventSink,
}

fn ended() -> StudioError { StudioError::new("debug_ended", "The program has ended.") }

fn refused(message: &Value) -> StudioError {
    let text = message["message"].as_str().unwrap_or("The debugger rejected this request.");
    StudioError::new("debug_error", text.chars().take(MAX_TEXT).collect::<String>())
}

fn text(value: &Value) -> String { value.as_str().unwrap_or_default().chars().take(MAX_TEXT).collect() }
fn number(value: &Value) -> u32 { value.as_u64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0) }

/// The path in the workspace, or `None` for a file elsewhere.
fn relative(root: &Path, path: &str) -> Option<String> {
    let rest = dunce::simplified(Path::new(path)).strip_prefix(root).ok()?;
    Some(rest.to_string_lossy().replace('\\', "/")).filter(|rest| !rest.is_empty())
}

impl DebugSession {
    pub async fn start(launch: DebugLaunch<'_>, sink: EventSink) -> StudioResult<Self> {
        validate_program_args(&launch.options.args)?;
        let mut process = ManagedChild::spawn(launch.executable, launch.root, &["debug-adapter".into()]).await?;
        let root = dunce::canonicalize(launch.root)?;
        let writer = Arc::new(AsyncMutex::new(process.child.stdin.take().expect("piped stdin")));
        let stdout = process.child.stdout.take().expect("piped stdout");
        let mut stderr = process.child.stderr.take().expect("piped stderr");
        let (stop, mut stop_rx) = watch::channel(false);
        let session = Self {
            job_id: uuid::Uuid::new_v4().to_string(), root, writer, pending: Arc::default(), places: Arc::default(),
            sequence: AtomicU64::new(1), stop, done: Arc::default(), sink: sink.clone(),
        };
        let complaint = Arc::new(Mutex::new(String::new()));
        let heard = complaint.clone();
        let errors = tokio::spawn(async move {
            let mut bytes = [0; 2048];
            while let Ok(count @ 1..) = stderr.read(&mut bytes).await {
                let mut heard = heard.lock().expect("complaint lock");
                if heard.len() < MAX_TEXT { heard.push_str(&String::from_utf8_lossy(&bytes[..count])); }
            }
        });
        let exit_code = Arc::new(Mutex::new(None));
        let mut reader = tokio::spawn(read(BufReader::new(stdout), Reader {
            job_id: session.job_id.clone(), root: session.root.clone(), pending: session.pending.clone(),
            places: session.places.clone(), exit_code: exit_code.clone(), sink: sink.clone(),
        }));
        let (pending, done, job_id) = (session.pending.clone(), session.done.clone(), session.job_id.clone());
        let started = Instant::now();
        tokio::spawn(async move {
            let cancelled = tokio::select! {
                _ = &mut reader => false,
                _ = stop_rx.wait_for(|stop| *stop) => true,
            };
            let elapsed = started.elapsed();
            process.kill_tree();
            let _ = tokio::time::timeout(Duration::from_secs(2), process.child.wait()).await;
            reader.abort();
            errors.abort();
            for (_, sender) in pending.lock().expect("pending lock").drain() { let _ = sender.send(Err(ended())); }
            done.store(true, Ordering::Release);
            let exit_code = *exit_code.lock().expect("exit lock");
            sink(StudioEvent::JobFinished { job_id, exit_code, cancelled, timed_out: false, wall_duration_ms: elapsed.as_secs_f64() * 1000.0 });
        });
        if let Err(error) = session.configure(&launch).await {
            session.stop();
            let heard = complaint.lock().expect("complaint lock").clone();
            // A compiler from before the debugger does not know the command.
            return Err(if heard.contains("debug-adapter") {
                StudioError::new("unsupported_capability", "This adesh has no debugger. Update Adesh to debug programs.")
            } else { error });
        }
        Ok(session)
    }

    async fn configure(&self, launch: &DebugLaunch<'_>) -> StudioResult<()> {
        self.request("initialize", json!({ "adapterID": "adesh", "clientID": "adesh-studio" })).await?;
        self.request("launch", json!({
            "program": launch.source, "args": launch.options.args, "cwd": launch.root, "stopOnEntry": launch.options.stop_on_entry,
        })).await?;
        // A file that does not compile ends the program during this. Its output says why.
        match self.release(launch).await {
            Err(error) if error.code == "debug_ended" => Ok(()),
            result => result,
        }
    }

    async fn release(&self, launch: &DebugLaunch<'_>) -> StudioResult<()> {
        for file in &launch.options.files { self.set_breakpoints(file).await?; }
        self.set_errors(launch.options.errors).await?;
        self.request("configurationDone", json!({})).await.map(drop)
    }

    pub fn stop(&self) { let _ = self.stop.send(true); }
    pub fn is_finished(&self) -> bool { self.done.load(Ordering::Acquire) }

    async fn request(&self, command: &str, arguments: Value) -> StudioResult<Value> {
        let id = self.sequence.fetch_add(1, Ordering::Relaxed);
        let (sender, answer) = oneshot::channel();
        self.pending.lock().expect("pending lock").insert(id, sender);
        // After the insertion, so that either this or the monitor sees the other.
        if self.is_finished() { self.pending.lock().expect("pending lock").remove(&id); return Err(ended()); }
        let message = json!({ "seq": id, "type": "request", "command": command, "arguments": arguments });
        if write_frame(&self.writer, &message).await.is_err() {
            self.pending.lock().expect("pending lock").remove(&id);
            return Err(ended());
        }
        match tokio::time::timeout(REQUEST_LIMIT, answer).await {
            Ok(answer) => answer.unwrap_or_else(|_| Err(ended())),
            Err(_) => {
                self.pending.lock().expect("pending lock").remove(&id);
                Err(StudioError::new("timeout", "The debugger did not answer. Stop the program if it does not react."))
            }
        }
    }

    pub async fn set_breakpoints(&self, file: &DebugFile) -> StudioResult<()> {
        let points: Vec<_> = file.points.iter().map(|point| json!({
            "line": point.line, "condition": point.condition, "hitCondition": point.hit_count, "logMessage": point.log_message,
        })).collect();
        let answer = self.request("setBreakpoints", json!({
            "source": { "path": self.root.join(&file.path) }, "breakpoints": points,
        })).await?;
        for (point, placed) in file.points.iter().zip(answer["breakpoints"].as_array().into_iter().flatten()) {
            if let Some(id) = placed["id"].as_u64() {
                self.places.lock().expect("places lock").insert(id, (file.path.clone(), point.line));
            }
            (self.sink)(placed_event(&self.job_id, (file.path.clone(), point.line), placed));
        }
        Ok(())
    }

    pub async fn set_errors(&self, errors: DebugErrors) -> StudioResult<()> {
        let filters: &[&str] = match errors {
            DebugErrors::None => &[],
            DebugErrors::Uncaught => &["uncaught"],
            DebugErrors::All => &["uncaught", "all"],
        };
        self.request("setExceptionBreakpoints", json!({ "filters": filters })).await.map(drop)
    }

    pub async fn control(&self, command: DebugCommand) -> StudioResult<()> {
        let name = match command {
            DebugCommand::Continue => "continue",
            DebugCommand::Pause => "pause",
            DebugCommand::StepOver => "next",
            DebugCommand::StepInto => "stepIn",
            DebugCommand::StepOut => "stepOut",
        };
        self.request(name, json!({ "threadId": 1 })).await.map(drop)
    }

    pub async fn frames(&self) -> StudioResult<Vec<DebugFrame>> {
        let answer = self.request("stackTrace", json!({ "threadId": 1, "levels": 200 })).await?;
        Ok(answer["stackFrames"].as_array().into_iter().flatten().map(|frame| DebugFrame {
            id: number(&frame["id"]),
            name: text(&frame["name"]),
            path: frame["source"]["path"].as_str().and_then(|path| relative(&self.root, path)),
            file: text(&frame["source"]["name"]),
            line: number(&frame["line"]),
        }).collect())
    }

    pub async fn scopes(&self, frame_id: u32) -> StudioResult<Vec<DebugScope>> {
        let answer = self.request("scopes", json!({ "frameId": frame_id })).await?;
        Ok(answer["scopes"].as_array().into_iter().flatten().map(|scope| DebugScope {
            name: text(&scope["name"]), reference: number(&scope["variablesReference"]),
        }).collect())
    }

    pub async fn variables(&self, reference: u32, start: u32, count: u32) -> StudioResult<Vec<DebugVariable>> {
        let answer = self.request("variables", json!({
            "variablesReference": reference, "start": start, "count": count.clamp(1, 1000),
        })).await?;
        Ok(answer["variables"].as_array().into_iter().flatten()
            .map(|item| variable(text(&item["name"]), text(&item["value"]), item)).collect())
    }

    pub async fn set_variable(&self, reference: u32, name: &str, value: &str) -> StudioResult<DebugVariable> {
        let answer = self.request("setVariable", json!({ "variablesReference": reference, "name": name, "value": value })).await?;
        Ok(variable(name.into(), text(&answer["value"]), &answer))
    }

    pub async fn evaluate(&self, expression: &str, frame_id: u32, hover: bool) -> StudioResult<DebugVariable> {
        let context = if hover { "hover" } else { "watch" };
        let answer = self.request("evaluate", json!({ "expression": expression, "frameId": frame_id, "context": context })).await?;
        Ok(variable(expression.into(), text(&answer["result"]), &answer))
    }
}

impl Drop for DebugSession {
    fn drop(&mut self) { self.stop(); }
}

fn variable(name: String, value: String, item: &Value) -> DebugVariable {
    DebugVariable {
        name, value, type_name: text(&item["type"]), reference: number(&item["variablesReference"]),
        count: number(&item["indexedVariables"]).max(number(&item["namedVariables"])),
        expression: item["evaluateName"].as_str().map(str::to_string),
    }
}

fn placed_event(job_id: &str, (path, wanted): (String, u32), placed: &Value) -> StudioEvent {
    StudioEvent::DebugPlaced {
        job_id: job_id.into(), path, wanted, line: number(&placed["line"]), verified: placed["verified"] == true,
        message: placed["message"].as_str().map(|message| message.chars().take(MAX_TEXT).collect()),
    }
}

struct Reader {
    job_id: String,
    root: PathBuf,
    pending: Pending,
    places: Places,
    exit_code: Arc<Mutex<Option<i32>>>,
    sink: EventSink,
}

/// Returns when the program or the adapter has ended.
async fn read(mut input: BufReader<tokio::process::ChildStdout>, to: Reader) {
    let mut printed = 0;
    while let Ok(message) = read_frame(&mut input).await {
        if message["type"] == "response" {
            let sender = message["request_seq"].as_u64().and_then(|id| to.pending.lock().expect("pending lock").remove(&id));
            if let Some(sender) = sender {
                let _ = sender.send(if message["success"] == true { Ok(message["body"].clone()) } else { Err(refused(&message)) });
            }
            continue;
        }
        let body = &message["body"];
        match message["event"].as_str().unwrap_or_default() {
            "output" => {
                let Some(output) = body["output"].as_str() else { continue; };
                if printed > MAX_OUTPUT { continue; }
                printed += output.len();
                let event = |text: String, truncated| StudioEvent::Output {
                    job_id: to.job_id.clone(), stream: text_or(&body["category"], "console"), text, truncated,
                };
                (to.sink)(event(output.into(), false));
                if printed > MAX_OUTPUT { (to.sink)(event("\n[Output capped at 2 MiB; the program continues.]\n".into(), true)); }
            }
            "stopped" => (to.sink)(StudioEvent::DebugStopped {
                job_id: to.job_id.clone(), reason: text(&body["reason"]), text: body["text"].as_str().map(|_| text(&body["text"])),
            }),
            "breakpoint" => {
                let placed = &body["breakpoint"];
                let place = placed["id"].as_u64().and_then(|id| to.places.lock().expect("places lock").get(&id).cloned());
                if let Some(place) = place.filter(|_| relative(&to.root, placed["source"]["path"].as_str().unwrap_or_default()).is_some()) {
                    (to.sink)(placed_event(&to.job_id, place, placed));
                }
            }
            "exited" => *to.exit_code.lock().expect("exit lock") = body["exitCode"].as_i64().and_then(|code| i32::try_from(code).ok()),
            "terminated" => return,
            _ => {}
        }
    }
}

fn text_or(value: &Value, other: &str) -> String { value.as_str().unwrap_or(other).chars().take(32).collect() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_outside_of_the_workspace_are_not_opened() {
        let root = Path::new("/work");
        assert_eq!(relative(root, "/work/src/main.adesh").as_deref(), Some("src/main.adesh"));
        assert_eq!(relative(root, "/other/main.adesh"), None);
        assert_eq!(relative(root, "/work"), None);
    }

    #[tokio::test]
    async fn a_file_that_does_not_compile_ends_with_its_errors() {
        let Some(adesh) = std::env::var_os("ADESH_STUDIO_TEST_ADESH") else { return; };
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("main.adesh");
        std::fs::write(&source, "fn main( {\n").unwrap();
        for lines in [vec![], vec![1, 2]] {
            let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
            let points = lines.iter().map(|&line| studio_core::contracts::DebugPoint { line, condition: None, hit_count: None, log_message: None }).collect();
            let _session = DebugSession::start(DebugLaunch {
                executable: Path::new(&adesh), root: folder.path(), source: &source,
                options: &DebugOptions { args: vec![], stop_on_entry: true, files: vec![DebugFile { path: "main.adesh".into(), points }], errors: DebugErrors::All },
            }, Arc::new(move |event| { let _ = sender.send(event); })).await.unwrap();
            let mut output = String::new();
            let code = loop {
                match tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap() {
                    StudioEvent::Output { text, .. } => output.push_str(&text),
                    StudioEvent::JobFinished { exit_code, .. } => break exit_code,
                    _ => {}
                }
            };
            assert!(output.contains("main.adesh:1"), "{output}");
            assert_ne!(code, Some(0));
        }
    }

    #[tokio::test]
    async fn debugs_a_program() {
        // Needs a compiler: the gate for the desktop app sets this variable.
        let Some(adesh) = std::env::var_os("ADESH_STUDIO_TEST_ADESH") else { return; };
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("main.adesh");
        std::fs::write(&source, "fn twice(n) {\n    let r = n * 2;\n    return r;\n}\nfn main() {\n    let list = [1, 2];\n    print(twice(4), list[0]);\n    throw \"end\";\n}\n").unwrap();
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let point = |line, condition: Option<&str>| studio_core::contracts::DebugPoint {
            line, condition: condition.map(str::to_string), hit_count: None, log_message: None,
        };
        let session = DebugSession::start(DebugLaunch {
            executable: Path::new(&adesh), root: folder.path(), source: &source,
            options: &DebugOptions {
                args: vec![], stop_on_entry: false, errors: DebugErrors::Uncaught,
                files: vec![DebugFile { path: "main.adesh".into(), points: vec![point(3, Some("r == 8"))] }],
            },
        }, Arc::new(move |event| { let _ = sender.send(event); })).await.unwrap();
        let mut output = String::new();
        let mut placed = Vec::new();
        macro_rules! next { ($wanted:pat => $value:expr) => { loop {
            match tokio::time::timeout(Duration::from_secs(20), events.recv()).await.unwrap().unwrap() {
                $wanted => break $value,
                StudioEvent::Output { text, .. } => output.push_str(&text),
                StudioEvent::DebugPlaced { line, verified: true, .. } => placed.push(line),
                _ => {}
            }
        } } }
        assert_eq!(next!(StudioEvent::DebugStopped { reason, .. } => reason), "breakpoint");
        let frames = session.frames().await.unwrap();
        assert_eq!(frames.iter().map(|f| (f.name.as_str(), f.line)).collect::<Vec<_>>(), [("twice", 3), ("main", 7)]);
        assert_eq!(frames[0].path.as_deref(), Some("main.adesh"));
        let scopes = session.scopes(frames[1].id).await.unwrap();
        let variables = session.variables(scopes[0].reference, 0, 100).await.unwrap();
        assert_eq!((variables[0].name.as_str(), variables[0].count), ("list", 2));
        assert_eq!(session.evaluate("n + 1", frames[0].id, true).await.unwrap().value, "5");
        assert!(session.evaluate("print(1)", frames[0].id, true).await.is_err());
        let scopes = session.scopes(frames[0].id).await.unwrap();
        assert_eq!(session.set_variable(scopes[0].reference, "r", "9").await.unwrap().value, "9");
        session.control(DebugCommand::Continue).await.unwrap();
        let (reason, text) = next!(StudioEvent::DebugStopped { reason, text, .. } => (reason, text));
        assert_eq!((reason.as_str(), text.as_deref()), ("exception", Some("end")));
        assert_eq!(placed, [3]);
        session.control(DebugCommand::Continue).await.unwrap();
        let code = next!(StudioEvent::JobFinished { exit_code, cancelled: false, .. } => exit_code);
        assert_ne!(code, Some(0));
        assert!(output.contains("9 1\n"), "{output}");
        assert!(session.is_finished());
        assert_eq!(session.frames().await.unwrap_err().code, "debug_ended");
    }
}
