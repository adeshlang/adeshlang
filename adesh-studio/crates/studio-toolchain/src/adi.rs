//! Runs `adesh ai`. Prompts, files and keys go through stdin, never through
//! arguments, which every program on the computer can read.

use crate::process::{ManagedChild, read_capped, strip_ansi};
use serde::Serialize;
use std::{ffi::OsString, path::Path, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::Duration};
use studio_core::{
    StudioError, StudioResult,
    contracts::{AdiActionRequest, AdiActionResult, AdiAskRequest, AdiChat, AdiChatInfo, AdiConnectRequest, AdiFailure, AdiState, AdiTurnEvent, Settings},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const MAX_OUTPUT: usize = 8 * 1024 * 1024;
const MAX_PROMPT: usize = 32 * 1024;
const MAX_ATTACHMENTS: usize = 2 * 1024 * 1024;
const QUICK: Duration = Duration::from_secs(20);
/// Longer than ADI waits for a provider, so its own explanation arrives.
const CONNECT: Duration = Duration::from_secs(75);
const TOOL: Duration = Duration::from_secs(600);

pub type TurnSink = Arc<dyn Fn(AdiTurnEvent) + Send + Sync>;

/// Stops the work it was given to.
#[derive(Clone, Default)]
pub struct Stop(Arc<AtomicBool>);

impl Stop {
    pub fn stop(&self) { self.0.store(true, Ordering::Release); }
    async fn requested(&self) {
        while !self.0.load(Ordering::Acquire) { tokio::time::sleep(Duration::from_millis(30)).await; }
    }
}

struct Finished { ok: bool, code: Option<i32>, stdout: String, stderr: String }

async fn run(bin: &Path, root: &Path, args: &[String], input: &[u8], limit: Duration, stop: &Stop) -> StudioResult<Finished> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let mut child = ManagedChild::spawn_inheriting(bin, root, &args).await?;
    let mut stdin = child.child.stdin.take().expect("piped stdin");
    let mut stdout = child.child.stdout.take().expect("piped stdout");
    let mut stderr = child.child.stderr.take().expect("piped stderr");
    let work = async {
        let write = async { let _ = stdin.write_all(input).await; drop(stdin); };
        let ((), (out, cut), (err, _)) = tokio::join!(write, read_capped(&mut stdout, MAX_OUTPUT), read_capped(&mut stderr, MAX_OUTPUT));
        let status = child.child.wait().await?;
        if cut { return Err(StudioError::new("resource_limit", "ADI answered with more than 8 MiB.")); }
        let text = |bytes: &[u8]| strip_ansi(&String::from_utf8_lossy(bytes));
        Ok(Finished { ok: status.success(), code: status.code(), stdout: text(&out), stderr: text(&err) })
    };
    let result = tokio::select! {
        result = work => result,
        () = tokio::time::sleep(limit) => Err(StudioError::new("timeout", format!("ADI did not answer within {} seconds.", limit.as_secs()))),
        () = stop.requested() => Err(StudioError::new("cancelled", "Stopped.")),
    };
    if result.is_err() { child.kill_tree(); }
    result
}

/// Runs one `adesh ai editor` request and reads its JSON answer.
async fn editor<T: serde::de::DeserializeOwned>(bin: &Path, root: &Path, args: &[&str], input: &impl Serialize, limit: Duration) -> StudioResult<T> {
    let args: Vec<String> = ["ai", "editor"].iter().chain(args).map(ToString::to_string).collect();
    let input = serde_json::to_vec(input).expect("plain data");
    let done = run(bin, root, &args, &input, limit, &Stop::default()).await?;
    if !done.ok { return Err(failure(&done.stderr)); }
    serde_json::from_str(&done.stdout).map_err(|_| outdated())
}

fn outdated() -> StudioError {
    StudioError::new("unsupported_capability", "The installed adesh is too old for this ADI panel. Update the toolchain.")
}

fn failure(stderr: &str) -> StudioError {
    if stderr.contains("editor")
        || stderr.contains("unrecognized")
        || stderr.contains("ai.inference")
        || stderr.contains("No module named 'ai'")
    {
        return outdated();
    }
    let message = stderr.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("ADI stopped without an explanation.");
    StudioError::new("adi_error", message.trim().trim_start_matches("error: "))
}

fn unconfigured_state() -> AdiState {
    AdiState {
        configured: false,
        mode: "unconfigured".into(),
        current_provider: None,
        current_model: None,
        providers: vec![],
        models: vec![],
        agents: vec![],
    }
}

pub async fn state(bin: &Path, root: &Path) -> StudioResult<AdiState> {
    match editor(bin, root, &["state"], &(), QUICK).await {
        Ok(state) => Ok(state),
        // Do not block the provider picker with a raw error when the toolchain
        // does not have `adesh ai editor` or falls back to Python `ai.inference`.
        Err(error) if error.code == "unsupported_capability" => Ok(unconfigured_state()),
        Err(error) => Err(error),
    }
}

pub async fn connect(bin: &Path, root: &Path, request: &AdiConnectRequest) -> StudioResult<(Vec<String>, Option<AdiFailure>)> {
    #[derive(serde::Deserialize)]
    struct Answer { #[serde(default)] models: Vec<String>, error: Option<AdiFailure> }
    if request.api_key_env.as_deref().is_some_and(|name| !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')) {
        return Err(StudioError::new("invalid_request", "A variable name has only letters, digits and underscores."));
    }
    let answer: Answer = editor(bin, root, &["connect"], request, CONNECT).await?;
    Ok((answer.models, answer.error))
}

pub async fn disconnect(bin: &Path, root: &Path, provider: &str) -> StudioResult<()> {
    simple(bin, root, &["providers", "remove", identifier(provider)?]).await
}

pub async fn chats(bin: &Path, root: &Path) -> StudioResult<Vec<AdiChatInfo>> { editor(bin, root, &["sessions"], &(), QUICK).await }

pub async fn chat(bin: &Path, root: &Path, id: &str) -> StudioResult<AdiChat> { editor(bin, root, &["session", identifier(id)?], &(), QUICK).await }

pub async fn delete_chat(bin: &Path, root: &Path, id: &str) -> StudioResult<()> {
    simple(bin, root, &["sessions", "delete", identifier(id)?]).await
}

async fn simple(bin: &Path, root: &Path, args: &[&str]) -> StudioResult<()> {
    let args: Vec<String> = ["ai"].iter().chain(args).map(ToString::to_string).collect();
    let done = run(bin, root, &args, &[], QUICK, &Stop::default()).await?;
    if done.ok { Ok(()) } else { Err(failure(&done.stderr)) }
}

fn identifier(id: &str) -> StudioResult<&str> {
    let safe = !id.is_empty() && !id.starts_with('-') && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if safe { Ok(id) } else { Err(StudioError::new("invalid_request", "That is not a valid ADI identifier.")) }
}

/// Starts one answer. Events arrive in order and end with exactly one of
/// `Done`, `Error` or `Stopped`.
pub async fn ask(bin: &Path, root: &Path, request: AdiAskRequest, settings: &Settings, sink: TurnSink) -> StudioResult<Stop> {
    if request.prompt.trim().is_empty() { return Err(StudioError::new("invalid_request", "Type a question first.")); }
    if request.prompt.len() > MAX_PROMPT { return Err(StudioError::new("resource_limit", "A question can be at most 32 KiB. Attach long text as a file.")); }
    if request.attachments.len() > 8 || request.attachments.iter().map(|a| a.text.len()).sum::<usize>() > MAX_ATTACHMENTS {
        return Err(StudioError::new("resource_limit", "Attach at most 8 items and 2 MiB."));
    }
    let input = serde_json::to_vec(&serde_json::json!({
        "prompt": request.prompt,
        "session": request.chat,
        "agent": request.agent,
        "instructions": settings.ai_custom_instructions,
        "temperature": settings.ai_temperature,
        "max_tokens": settings.ai_max_tokens,
        "attachments": request.attachments,
        "keep_messages": request.keep_messages,
    })).expect("plain data");
    let args = ["ai", "editor", "turn"].map(OsString::from);
    let mut child = ManagedChild::spawn_inheriting(bin, root, &args).await?;
    let stop = Stop::default();
    let requested = stop.clone();
    tokio::spawn(async move {
        let mut stdin = child.child.stdin.take().expect("piped stdin");
        let mut lines = BufReader::new(child.child.stdout.take().expect("piped stdout")).lines();
        let mut stderr = child.child.stderr.take().expect("piped stderr");
        let stream = async {
            let _ = stdin.write_all(&input).await;
            drop(stdin);
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(event) = serde_json::from_str::<AdiTurnEvent>(&line) else { continue };
                if matches!(event, AdiTurnEvent::Done { .. } | AdiTurnEvent::Error { .. }) { return Some(event); }
                sink(event);
            }
            None
        };
        let last = tokio::select! {
            (last, (err, _)) = async { tokio::join!(stream, read_capped(&mut stderr, 64 * 1024)) } => last.unwrap_or_else(|| {
                let error = failure(&strip_ansi(&String::from_utf8_lossy(&err)));
                AdiTurnEvent::Error { code: error.code, message: error.message }
            }),
            () = requested.requested() => AdiTurnEvent::Stopped,
        };
        child.kill_tree();
        let _ = child.child.wait().await;
        sink(last);
    });
    Ok(stop)
}

fn build_adi_args(req: &AdiActionRequest) -> StudioResult<Vec<String>> {
    let mut args = vec!["ai".to_string()];
    let file = req.file_path.as_deref().map(str::trim).filter(|s| !s.is_empty());

    match req.kind.as_str() {
        "diagnose" => {
            let f = file.ok_or_else(|| StudioError::new("invalid_request", format!("Open a file in the editor before running `adesh ai {}`.", req.kind)))?;
            args.push(req.kind.clone());
            args.push(f.into());
        }
        "intel" => {
            let sub = req.subcommand.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("explain");
            let allowed = ["explain", "ownership", "ir", "trace", "async", "backends", "memory"];
            if !allowed.contains(&sub) {
                return Err(StudioError::new("invalid_request", format!("Unsupported intel subcommand: {sub}")));
            }
            args.push("intel".into());
            args.push(sub.into());
            if sub == "ir" {
                let stage = req.stage.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("hir");
                let allowed_stages = ["ast", "hir", "mir", "lir", "vir", "ssa", "machine", "optimize", "regalloc", "link"];
                if !allowed_stages.contains(&stage) {
                    return Err(StudioError::new("invalid_request", format!("Unsupported IR stage: {stage}")));
                }
                args.push(stage.into());
            }
            if let Some(f) = file {
                args.push(f.into());
            } else if matches!(sub, "explain" | "ownership" | "ir" | "trace") {
                return Err(StudioError::new("invalid_request", format!("Open a file before running `adesh ai intel {sub}`.")));
            }
        }
        "security_scan" => {
            args.push("security".into());
            args.push("scan".into());
            if let Some(f) = file {
                args.push(f.into());
            }
        }
        "knowledge_status" => {
            args.push("knowledge".into());
            args.push("status".into());
        }
        "index_status" => {
            args.push("index".into());
            args.push("status".into());
        }
        "project_map" => { args.push("project".into()); args.push("map".into()); }
        "knowledge_index" => { args.push("knowledge".into()); args.push("index".into()); }
        "rag_status" => { args.push("rag".into()); args.push("status".into()); }
        "rag_index" => { args.push("rag".into()); args.push("index".into()); }
        "index_update" => { args.push("index".into()); args.push("update".into()); }
        "index_deps" => { args.push("index".into()); args.push("deps".into()); }
        "usage" => args.push("usage".into()),
        other => {
            return Err(StudioError::new("invalid_request", format!("Unsupported ADI action: {other}")));
        }
    }
    Ok(args)
}

/// Runs one text tool. `adesh ai diagnose` fails when it finds problems, so a
/// failure is an answer and not an error here.
pub async fn run_tool(bin: &Path, root: &Path, request: &AdiActionRequest, stop: &Stop) -> StudioResult<AdiActionResult> {
    let args = build_adi_args(request)?;
    let done = run(bin, root, &args, &[], TOOL, stop).await?;
    let output = [done.stdout.trim(), done.stderr.trim()].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
    Ok(AdiActionResult { command: format!("adesh {}", args.join(" ")), exit_code: done.code, ok: done.ok, output })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(kind: &str) -> AdiActionRequest {
        AdiActionRequest { kind: kind.into(), file_path: None, subcommand: None, stage: None }
    }

    #[test]
    fn builds_tool_arguments_and_refuses_unknown_ones() {
        let mut ir = req("intel");
        ir.subcommand = Some("ir".into());
        ir.stage = Some("ssa".into());
        ir.file_path = Some("main.adesh".into());
        assert_eq!(build_adi_args(&ir).unwrap(), ["ai", "intel", "ir", "ssa", "main.adesh"]);
        assert!(build_adi_args(&req("diagnose")).is_err());
        assert!(build_adi_args(&req("setup")).is_err());
        assert!(identifier("--yes").is_err() && identifier("../x").is_err() && identifier("openai").is_ok());
    }

    #[test]
    fn treats_missing_python_ai_inference_as_unsupported_capability() {
        let stderr = r"D:\Projects\AdeshLang\mcp\.venv\Scripts\python.exe: Error while finding module specification for 'ai.inference' (ModuleNotFoundError: No module named 'ai')";
        let err = failure(stderr);
        assert_eq!(err.code, "unsupported_capability");
        assert!(!err.message.contains("ai.inference"));
    }

    #[test]
    fn a_key_is_hidden_from_debug_output() {
        let key = studio_core::contracts::ApiKey("sk-secret".into());
        assert!(!format!("{key:?}").contains("sk-secret"));
    }

    /// Stands in for `adesh`, so stopping and crashing are tested without a provider.
    #[cfg(unix)]
    async fn answer(script: &str, stop_after_first: bool) -> Vec<AdiTurnEvent> {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let bin = folder.path().join("adesh");
        std::fs::write(&bin, format!("#!/bin/sh\ncat > /dev/null\n{script}\n")).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        let request = AdiAskRequest { prompt: "hi".into(), chat: None, agent: None, attachments: vec![], keep_messages: None };
        let stop = ask(&bin, folder.path(), request, &Settings::default(), Arc::new(move |e| { let _ = send.send(e); })).await.unwrap();
        let mut events = Vec::new();
        while let Some(event) = tokio::time::timeout(Duration::from_secs(10), receive.recv()).await.expect("an end event") {
            events.push(event);
            if stop_after_first { stop.stop(); }
        }
        events
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_turn_always_ends_once() {
        let delta = r#"echo '{"type":"delta","text":"Hi"}'"#;
        let hi = AdiTurnEvent::Delta { text: "Hi".into() };
        let stopped = answer(&format!("{delta}\nsleep 30"), true).await;
        assert_eq!(stopped, [hi.clone(), AdiTurnEvent::Stopped]);
        let crashed = answer(&format!("{delta}\necho 'error: out of memory' >&2\nexit 1"), false).await;
        assert_eq!(crashed, [hi.clone(), AdiTurnEvent::Error { code: "adi_error".into(), message: "out of memory".into() }]);
        let failed = answer(&format!("{delta}\n{}", r#"echo '{"type":"error","code":"auth","message":"no"}'"#), false).await;
        assert_eq!(failed, [hi, AdiTurnEvent::Error { code: "auth".into(), message: "no".into() }]);
    }
}
