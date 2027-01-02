use crate::EventSink;
use std::{
    ffi::OsString,
    path::Path,
    process::Stdio,
    sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}},
    time::{Duration, Instant},
};
use studio_core::{
    StudioError, StudioResult,
    contracts::{AdobMode, RunMode, StudioEvent},
    ir_artifact::{IrArtifact, IrStage, MAX_IR_ARTIFACT_BYTES},
    trace_artifact::{MAX_TRACE_BYTES, TraceReport},
};
use tokio::{io::{AsyncRead, AsyncReadExt}, process::{Child, Command}};

#[cfg(windows)]
pub(crate) mod windows_job;

pub(crate) struct ManagedChild {
    pub child: Child,
    #[cfg(windows)]
    job: windows_job::Job,
    #[cfg(unix)]
    group: u32,
}

impl ManagedChild {
    pub async fn spawn(executable: &Path, root: &Path, args: &[OsString]) -> StudioResult<Self> {
        Self::spawn_with_env(executable, root, args, &[]).await
    }

    pub async fn spawn_with_env(
        executable: &Path,
        root: &Path,
        args: &[OsString],
        extra_env: &[(&str, &str)],
    ) -> StudioResult<Self> {
        let mut command = Command::new(executable);
        command.args(args).current_dir(root).env_clear();
        for key in ["SystemRoot", "WINDIR", "PATH", "TEMP", "TMP", "USERPROFILE", "HOME", "LANG",
            "LOCALAPPDATA", "APPDATA", "PROGRAMFILES", "ADESH_HOME", "SSH_AUTH_SOCK"] {
            if let Some(value) = std::env::var_os(key) { command.env(key, value); }
        }
        for (key, value) in extra_env {
            command.env(key, value);
        }
        Self::start(command).await
    }

    /// Passes the whole environment on: ADI reads API keys and proxy settings
    /// from variables whose names only the user knows.
    pub async fn spawn_inheriting(executable: &Path, root: &Path, args: &[OsString]) -> StudioResult<Self> {
        let mut command = Command::new(executable);
        command.args(args).current_dir(root);
        Self::start(command).await
    }

    async fn start(mut command: Command) -> StudioResult<Self> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED};
            let job = windows_job::Job::new()?;
            command.creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED);
            let mut child = command.spawn()?;
            // A suspended primary thread cannot create unowned descendants before job assignment.
            if let Err(error) = job.adopt_and_resume(&child) {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(error.into());
            }
            Ok(Self { child, job })
        }
        #[cfg(unix)]
        {
            command.process_group(0);
            let child = command.spawn()?;
            let group = child.id().expect("new child has an ID");
            Ok(Self { child, group })
        }
    }

    pub fn kill_tree(&mut self) {
        #[cfg(windows)]
        self.job.terminate();
        #[cfg(unix)]
        // SAFETY: this supervisor created and exclusively owns this process group.
        unsafe { libc::kill(-(self.group as i32), libc::SIGKILL); }
        let _ = self.child.start_kill();
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) { self.kill_tree(); }
}

pub struct RunHandle {
    pub job_id: String,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
}

impl RunHandle {
    pub fn cancel(&self) { self.cancel.store(true, Ordering::Release); }
    pub fn is_finished(&self) -> bool { self.done.load(Ordering::Acquire) }
}

impl Drop for RunHandle {
    fn drop(&mut self) { self.cancel(); }
}

pub struct CommandOutput {
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub truncated: bool,
}

pub async fn run_bounded(
    executable: &Path,
    root: &Path,
    args: &[OsString],
    extra_env: &[(&str, &str)],
    deadline: Duration,
    max_bytes: usize,
) -> StudioResult<CommandOutput> {
    let mut child = ManagedChild::spawn_with_env(executable, root, args, extra_env).await?;
    drop(child.child.stdin.take());
    let mut stdout_reader = child.child.stdout.take().expect("piped stdout");
    let mut stderr_reader = child.child.stderr.take().expect("piped stderr");

    let collect = async {
        let out_fut = read_capped(&mut stdout_reader, max_bytes);
        let err_fut = read_capped(&mut stderr_reader, max_bytes);
        tokio::join!(out_fut, err_fut)
    };

    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let mut truncated = false;
    let status = tokio::time::timeout(deadline, async {
        let ((o, ot), (e, et)) = collect.await;
        stdout_buf = o;
        stderr_buf = e;
        truncated = ot || et;
        child.child.wait().await
    })
    .await;

    let exit_code = match status {
        Ok(Ok(s)) => s.code(),
        Ok(Err(error)) => {
            child.kill_tree();
            return Err(error.into());
        }
        Err(_) => {
            child.kill_tree();
            let _ = tokio::time::timeout(Duration::from_secs(2), child.child.wait()).await;
            return Err(StudioError::new("timeout", format!("Command timed out after {} seconds.", deadline.as_secs())));
        }
    };

    Ok(CommandOutput {
        exit_code,
        stdout: String::from_utf8_lossy(&stdout_buf).into_owned(),
        stderr: String::from_utf8_lossy(&stderr_buf).into_owned(),
        truncated,
    })
}

pub(crate) async fn read_capped(reader: &mut (impl AsyncRead + Unpin), max_bytes: usize) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    let mut truncated = false;
    while let Ok(n) = reader.read(&mut buf).await {
        if n == 0 { break; }
        let room = max_bytes.saturating_sub(out.len());
        if room > 0 {
            out.extend_from_slice(&buf[..n.min(room)]);
        }
        if n > room {
            truncated = true;
        }
    }
    (out, truncated)
}

pub async fn start_run(executable: &Path, root: &Path, source: &Path, sink: EventSink) -> StudioResult<RunHandle> {
    start_task(executable, root, source, RunMode::Interpreter, &[], sink).await
}

pub fn validate_program_args(args: &[String]) -> StudioResult<()> {
    if args.len() > 32 {
        return Err(StudioError::new("invalid_request", "At most 32 program arguments are allowed."));
    }
    for arg in args {
        if arg.len() > 512 || arg.contains('\0') {
            return Err(StudioError::new("invalid_request", "Each program argument must be at most 512 bytes with no NUL characters."));
        }
    }
    Ok(())
}

pub async fn start_task(
    executable: &Path,
    root: &Path,
    source: &Path,
    mode: RunMode,
    program_args: &[String],
    sink: EventSink,
) -> StudioResult<RunHandle> {
    validate_program_args(program_args)?;
    let mut args: Vec<OsString> = Vec::new();
    match mode {
        RunMode::Interpreter => {
            args.push("run".into());
            args.push("--interpreter".into());
            args.push("--quiet".into());
            args.push(source.as_os_str().to_owned());
        }
        RunMode::NativeJit => {
            args.push("run".into());
            args.push("--njit".into());
            args.push("--quiet".into());
            args.push(source.as_os_str().to_owned());
        }
        RunMode::AdeshJit => {
            args.push("run".into());
            args.push("--adesh-njit".into());
            args.push("--quiet".into());
            args.push(source.as_os_str().to_owned());
        }
        RunMode::BuildDev => {
            args.push("build".into());
            args.push("--fast".into());
            args.push("-O0".into());
            args.push(source.as_os_str().to_owned());
        }
        RunMode::Check => {
            args.push("check".into());
            args.push(source.as_os_str().to_owned());
        }
        RunMode::Test => {
            args.push("test".into());
            args.push(source.as_os_str().to_owned());
        }
        RunMode::TestReport => {
            args.extend(["test", "--format=json"].map(OsString::from));
            args.push(source.as_os_str().to_owned());
        }
    }
    if !program_args.is_empty() && matches!(mode, RunMode::Interpreter | RunMode::NativeJit | RunMode::AdeshJit | RunMode::Test) {
        args.push("--".into());
        for arg in program_args {
            args.push(arg.into());
        }
    }
    let child = ManagedChild::spawn(executable, root, &args).await?;
    Ok(supervise(child, Duration::from_secs(60), sink))
}

pub async fn format_source(executable: &Path, root: &Path, source_text: &str, tab_size: u8) -> StudioResult<String> {
    if !(2..=8).contains(&tab_size) {
        return Err(StudioError::new("invalid_request", "Tab size must be between 2 and 8."));
    }
    let temp_name = format!("adesh-studio-fmt-{}.adesh", uuid::Uuid::new_v4());
    let temp_path = std::env::temp_dir().join(temp_name);
    std::fs::write(&temp_path, source_text.as_bytes())?;
    let indent = tab_size.to_string();
    let args: Vec<OsString> = vec![
        "format".into(),
        temp_path.as_os_str().to_owned(),
        "--indent".into(),
        indent.into(),
    ];
    let result = run_bounded(executable, root, &args, &[], Duration::from_secs(15), 2 * 1024 * 1024).await;
    let _ = std::fs::remove_file(&temp_path);
    let output = result?;
    if output.truncated {
        return Err(StudioError::new("resource_limit", "Formatted output exceeded 2 MiB."));
    }
    if output.exit_code != Some(0) {
        let message = if !output.stderr.trim().is_empty() {
            output.stderr.trim().to_string()
        } else {
            format!("adesh format exited with code {:?}.", output.exit_code)
        };
        return Err(StudioError::new("format_error", message));
    }
    Ok(output.stdout.replace("\r\n", "\n"))
}

/// Exports one IR stage with `adesh inspect-ir`, which never runs the program.
/// `source_text` may be unsaved, so it is written to a temporary file.
pub async fn inspect_ir(executable: &Path, root: &Path, source_text: &str, stage: IrStage) -> StudioResult<IrArtifact> {
    let stage_name = match stage {
        IrStage::Ast => "ast",
        IrStage::Hir => "hir",
        IrStage::Cfg => "cfg",
        IrStage::Mir => "mir",
        IrStage::Vir => "vir",
        IrStage::Lir => "lir",
        IrStage::Mlir => "mlir",
        IrStage::Source | IrStage::MachineIr | IrStage::Adob => {
            return Err(StudioError::new("unsupported_capability", "The compiler does not export this stage."));
        }
    };
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source.adesh");
    std::fs::write(&source, source_text.as_bytes())?;
    let args: Vec<OsString> = ["inspect-ir", "--stage", stage_name, "--format", "json"].into_iter().map(OsString::from)
        .chain([source.into_os_string()]).collect();
    let output = run_bounded(executable, root, &args, &[], Duration::from_secs(20), MAX_IR_ARTIFACT_BYTES).await?;
    if output.truncated {
        return Err(StudioError::new("resource_limit", "This stage is larger than 8 MiB. Inspect a smaller file."));
    }
    parse_inspect_ir_output(output.exit_code, &output.stdout, &output.stderr, stage, source_text)
}

fn missing_inspect_ir_error() -> StudioError {
    StudioError::new(
        "unsupported_capability",
        "The installed adesh has no `inspect-ir` command. Update the toolchain to use Compiler Lab.",
    )
}

pub async fn trace_code(
    executable: &Path,
    root: &Path,
    source_text: &str,
    max_steps: u32,
    program_args: &[String],
) -> StudioResult<TraceReport> {
    validate_program_args(program_args)?;
    let clamped = max_steps.clamp(10, 10_000);
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("trace_target.adesh");
    std::fs::write(&source, source_text.as_bytes())?;
    let mut args: Vec<OsString> = vec![
        "trace".into(),
        "--format".into(),
        "json".into(),
        "--max-steps".into(),
        clamped.to_string().into(),
        source.into_os_string(),
    ];
    if !program_args.is_empty() {
        args.push("--".into());
        for a in program_args {
            args.push(OsString::from(a));
        }
    }
    let output = run_bounded(executable, root, &args, &[], Duration::from_secs(30), MAX_TRACE_BYTES).await?;
    if output.truncated {
        return Err(StudioError::new("resource_limit", "Trace report exceeds 16 MiB. Lower max steps or trace a smaller input."));
    }
    parse_trace_output(output.exit_code, &output.stdout, &output.stderr, source_text)
}

fn missing_trace_error() -> StudioError {
    StudioError::new(
        "unsupported_capability",
        "The installed adesh has no `trace` command. Install/build Adesh 0.4.0+ with `adesh trace` to run Code Trace and Memory Intelligence.",
    )
}

fn parse_trace_output(
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    source_text: &str,
) -> StudioResult<TraceReport> {
    if exit_code != Some(0) {
        let message = strip_ansi(stderr.trim());
        if message.contains("unknown command") || message.contains("'trace'") || message.contains("--max-steps") {
            return Err(missing_trace_error());
        }
        return Err(StudioError::new(
            "trace_error",
            if message.is_empty() { "Could not trace this file.".into() } else { message },
        ));
    }
    let trimmed = stdout.trim_start();
    if !trimmed.starts_with('{') && trimmed.contains("USAGE:") && trimmed.contains("adesh") {
        return Err(missing_trace_error());
    }
    let report = TraceReport::parse_and_validate(stdout.as_bytes())?;
    let expected_fp = blake3::hash(source_text.as_bytes()).to_hex().to_string();
    if report.source_fingerprint != expected_fp {
        return Err(StudioError::new("invalid_artifact", "The tracer answered for a different source file."));
    }
    Ok(report)
}

fn parse_inspect_ir_output(
    exit_code: Option<i32>,
    stdout: &str,
    stderr: &str,
    stage: IrStage,
    source_text: &str,
) -> StudioResult<IrArtifact> {
    if exit_code != Some(0) {
        let message = strip_ansi(stderr.trim());
        // Older toolchains reject the command or its first option.
        if message.contains("inspect-ir") || message.contains("--stage") {
            return Err(missing_inspect_ir_error());
        }
        return Err(StudioError::new("compile_error", if message.is_empty() { "The compiler could not lower this file.".into() } else { message }));
    }
    let trimmed = stdout.trim_start();
    // Older toolchains (e.g. v0.3.0) print the global help banner to stdout and exit 0
    // when given the unknown `inspect-ir` subcommand.
    if !trimmed.starts_with('{') && trimmed.contains("USAGE:") && trimmed.contains("adesh") {
        return Err(missing_inspect_ir_error());
    }
    let artifact = IrArtifact::parse_and_validate(stdout.as_bytes())?;
    if artifact.stage != stage || artifact.source_fingerprint != blake3::hash(source_text.as_bytes()).to_hex().to_string() {
        return Err(StudioError::new("invalid_artifact", "The compiler answered for a different source or stage."));
    }
    Ok(artifact)
}

pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for next in chars.by_ref() {
                if ('@'..='~').contains(&next) { break; }
            }
            continue;
        }
        out.push(c);
    }
    out
}

pub async fn doctor_report(executable: &Path, root: &Path) -> StudioResult<(String, String)> {
    let doc = run_bounded(executable, root, &["doctor".into()], &[], Duration::from_secs(20), 256 * 1024).await?;
    let env = run_bounded(executable, root, &["env".into(), "--json".into()], &[], Duration::from_secs(15), 128 * 1024).await?;
    let combined = if doc.stderr.trim().is_empty() { doc.stdout } else { format!("{}\n{}", doc.stdout, doc.stderr) };
    let text = strip_ansi(&combined);
    let env_json = if env.exit_code == Some(0) { env.stdout.trim().to_string() } else { String::new() };
    Ok((text.trim().to_string(), env_json))
}

pub async fn inspect_adob(executable: &Path, root: &Path, target: &Path, mode: AdobMode) -> StudioResult<String> {
    let subcmd = match mode {
        AdobMode::Inspect => "inspect",
        AdobMode::Validate => "validate",
        AdobMode::Symbols => "dump-symbols",
        AdobMode::Sections => "dump-sections",
        AdobMode::Relocations => "dump-relocations",
    };
    let args: Vec<OsString> = vec!["adob".into(), subcmd.into(), target.as_os_str().to_owned()];
    let out = run_bounded(executable, root, &args, &[], Duration::from_secs(15), 512 * 1024).await?;
    let combined = if out.stderr.trim().is_empty() { out.stdout } else { format!("{}\n{}", out.stdout, out.stderr) };
    let clean = strip_ansi(combined.trim());
    if out.exit_code != Some(0) && clean.is_empty() {
        return Err(StudioError::new("adob_error", format!("adesh adob {subcmd} exited with code {:?}.", out.exit_code)));
    }
    Ok(clean)
}

fn supervise(mut child: ManagedChild, deadline: Duration, sink: EventSink) -> RunHandle {
    let job_id = uuid::Uuid::new_v4().to_string();
    let cancel = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicBool::new(false));
    let handle = RunHandle { job_id: job_id.clone(), cancel: cancel.clone(), done: done.clone() };
    tokio::spawn(async move {
        let started = Instant::now();
        drop(child.child.stdin.take());
        let bytes = Arc::new(AtomicUsize::new(0));
        let truncated = Arc::new(AtomicBool::new(false));
        let stdout = tokio::spawn(output(child.child.stdout.take().expect("piped stdout"), job_id.clone(), "stdout", sink.clone(), bytes.clone(), truncated.clone()));
        let stderr = tokio::spawn(output(child.child.stderr.take().expect("piped stderr"), job_id.clone(), "stderr", sink.clone(), bytes, truncated));
        let mut cancelled = false;
        let mut timed_out = false;
        let status = loop {
            if cancel.load(Ordering::Acquire) { cancelled = true; break None; }
            if started.elapsed() >= deadline { timed_out = true; break None; }
            // Waiting returns at the exit itself, so the measured time is the program's own.
            if let Ok(status) = tokio::time::timeout(Duration::from_millis(40), child.child.wait()).await { break status.ok(); }
        };
        let elapsed = started.elapsed();
        child.kill_tree();
        let waited = tokio::time::timeout(Duration::from_secs(2), child.child.wait()).await;
        let code = status.or_else(|| waited.ok().and_then(Result::ok)).and_then(|s| s.code());
        for mut reader in [stdout, stderr] {
            if tokio::time::timeout(Duration::from_secs(1), &mut reader).await.is_err() { reader.abort(); }
        }
        done.store(true, Ordering::Release);
        sink(StudioEvent::JobFinished { job_id, exit_code: code, cancelled, timed_out, wall_duration_ms: elapsed.as_secs_f64() * 1000.0 });
    });
    handle
}

async fn output(mut reader: impl AsyncRead + Unpin, id: String, stream: &'static str, sink: EventSink, bytes: Arc<AtomicUsize>, truncated: Arc<AtomicBool>) {
    let mut buffer = [0; 4096];
    let mut pending = Vec::new();
    while let Ok(count) = reader.read(&mut buffer).await {
        if count == 0 { break; }
        let before = bytes.fetch_add(count, Ordering::Relaxed);
        let available = (2 * 1024 * 1024usize).saturating_sub(before).min(count);
        pending.extend_from_slice(&buffer[..available]);
        let text = decode_utf8(&mut pending, false);
        if !text.is_empty() {
            sink(StudioEvent::Output { job_id: id.clone(), stream: stream.into(), text, truncated: false });
        }
        if available < count && !truncated.swap(true, Ordering::Relaxed) {
            sink(StudioEvent::Output { job_id: id.clone(), stream: stream.into(), text: "\n[Output capped at 2 MiB; the process continues until exit, Stop, or the 60-second limit.]\n".into(), truncated: true });
        }
    }
    let text = decode_utf8(&mut pending, true);
    if !text.is_empty() { sink(StudioEvent::Output { job_id: id, stream: stream.into(), text, truncated: false }); }
}

fn decode_utf8(pending: &mut Vec<u8>, eof: bool) -> String {
    let mut text = String::new();
    let mut consumed = 0;
    while consumed < pending.len() {
        match std::str::from_utf8(&pending[consumed..]) {
            Ok(valid) => { text.push_str(valid); consumed = pending.len(); }
            Err(error) => {
                let valid_end = consumed + error.valid_up_to();
                text.push_str(std::str::from_utf8(&pending[consumed..valid_end]).expect("validated prefix"));
                consumed = valid_end;
                if let Some(length) = error.error_len() { text.push('\u{fffd}'); consumed += length; }
                else if eof { text.push('\u{fffd}'); consumed = pending.len(); }
                else { break; }
            }
        }
    }
    pending.drain(..consumed);
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streaming_unicode_survives_every_split() {
        let text = "hello 日本語 😀\n";
        for split in 0..=text.len() {
            let mut pending = text.as_bytes()[..split].to_vec();
            let mut decoded = decode_utf8(&mut pending, false);
            pending.extend_from_slice(&text.as_bytes()[split..]);
            decoded.push_str(&decode_utf8(&mut pending, true));
            assert_eq!(decoded, text);
            assert!(pending.is_empty());
        }
    }

    #[test]
    fn strips_ansi_escape_sequences() {
        assert_eq!(strip_ansi("\x1b[1;32m✓\x1b[0m OK"), "✓ OK");
        assert_eq!(strip_ansi("plain text"), "plain text");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn owns_the_process_before_execution_and_collects_output() {
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let sink: EventSink = Arc::new(move |event| { let _ = sender.send(event); });
        let root = std::env::temp_dir();
        let exe = Path::new("C:\\Windows\\System32\\cmd.exe");
        let child = ManagedChild::spawn(exe, &root, &["/d".into(), "/c".into(), "echo supervised".into()]).await.unwrap();
        let run = supervise(child, Duration::from_secs(5), sink);
        let mut output = String::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(8), events.recv()).await.unwrap().unwrap() {
                StudioEvent::Output { text, .. } => output.push_str(&text),
                StudioEvent::JobFinished { exit_code, cancelled, timed_out, .. } => {
                    assert_eq!(exit_code, Some(0));
                    assert!(!cancelled && !timed_out);
                    break;
                }
                _ => {}
            }
        }
        assert!(run.is_finished());
        assert!(output.contains("supervised"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn cancellation_reaps_descendants_in_the_owned_job() {
        let mut child = ManagedChild::spawn(Path::new("C:\\Windows\\System32\\cmd.exe"), &std::env::temp_dir(),
            &["/d".into(), "/c".into(), "ping -n 60 127.0.0.1".into()]).await.unwrap();
        let mut output = child.child.stdout.take().unwrap();
        let mut first = [0; 128];
        assert!(tokio::time::timeout(Duration::from_secs(3), output.read(&mut first)).await.unwrap().unwrap() > 0);
        assert!(child.job.active_processes() >= 2);
        child.kill_tree();
        tokio::time::timeout(Duration::from_secs(2), child.child.wait()).await.unwrap().unwrap();
        for _ in 0..50 {
            if child.job.active_processes() == 0 { break; }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(child.job.active_processes(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_owns_process_and_collects_output() {
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        let sink: EventSink = Arc::new(move |event| { let _ = sender.send(event); });
        let root = std::env::temp_dir();
        let child = ManagedChild::spawn(Path::new("/bin/sh"), &root, &["-c".into(), "echo supervised-unix".into()]).await.unwrap();
        let run = supervise(child, Duration::from_secs(5), sink);
        let mut output = String::new();
        loop {
            match tokio::time::timeout(Duration::from_secs(8), events.recv()).await.unwrap().unwrap() {
                StudioEvent::Output { text, .. } => output.push_str(&text),
                StudioEvent::JobFinished { exit_code, cancelled, timed_out, .. } => {
                    assert_eq!(exit_code, Some(0));
                    assert!(!cancelled && !timed_out);
                    break;
                }
                _ => {}
            }
        }
        assert!(run.is_finished());
        assert!(output.contains("supervised-unix"));
    }

    /// A killed orphan stays listed until init collects it, which a container's
    /// init can take long to do. Such a process no longer runs.
    #[cfg(unix)]
    fn group_is_running(group: u32) -> bool {
        // SAFETY: signal 0 only checks whether any member of the owned process group remains.
        if unsafe { libc::kill(-(group as i32), 0) } != 0 { return false; }
        let Ok(processes) = std::fs::read_dir("/proc") else { return true };
        let stats: Vec<String> = processes.flatten().filter_map(|p| std::fs::read_to_string(p.path().join("stat")).ok()).collect();
        // `pid (name) state parent group …`
        stats.is_empty() || stats.iter().any(|stat| {
            let mut fields = stat.rsplit(')').next().unwrap_or_default().split_whitespace();
            let state = fields.next();
            fields.nth(1) == Some(group.to_string().as_str()) && state != Some("Z")
        })
    }

    #[test]
    fn inspect_ir_reports_missing_command_when_old_cli_prints_help_and_exits_zero() {
        let help = "AdeshLang v0.3.0\n\nUSAGE:\n    adesh <COMMAND> [OPTIONS] <FILE>\n";
        let err = parse_inspect_ir_output(Some(0), help, "", IrStage::Cfg, "fn main() {}").unwrap_err();
        assert_eq!(err.code, "unsupported_capability");
        assert!(err.message.contains("inspect-ir"));
    }

    #[test]
    fn inspect_ir_still_rejects_malformed_json_payload() {
        let err = parse_inspect_ir_output(Some(0), "{not valid json", "", IrStage::Cfg, "fn main() {}").unwrap_err();
        assert_eq!(err.code, "invalid_artifact");
    }

    #[test]
    fn trace_reports_missing_command_for_old_cli() {
        let help = "AdeshLang v0.3.0\n\nUSAGE:\n    adesh <COMMAND> [OPTIONS] <FILE>\n";
        let err = parse_trace_output(Some(0), help, "", "let x = 1;").unwrap_err();
        assert_eq!(err.code, "unsupported_capability");
        assert!(err.message.contains("trace"));

        let err2 = parse_trace_output(Some(1), "", "error: unknown command `trace`", "let x = 1;").unwrap_err();
        assert_eq!(err2.code, "unsupported_capability");
    }

    #[test]
    fn trace_rejects_malformed_json() {
        let err = parse_trace_output(Some(0), "{broken", "", "let x = 1;").unwrap_err();
        assert_eq!(err.code, "invalid_artifact");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_cancellation_reaps_process_group_descendants() {
        let mut child = ManagedChild::spawn(
            Path::new("/bin/sh"),
            &std::env::temp_dir(),
            &["-c".into(), "sleep 60 & echo ready; wait".into()],
        ).await.unwrap();
        let mut output = child.child.stdout.take().unwrap();
        let mut first = [0; 64];
        assert!(tokio::time::timeout(Duration::from_secs(3), output.read(&mut first)).await.unwrap().unwrap() > 0);
        let group = child.group;
        child.kill_tree();
        tokio::time::timeout(Duration::from_secs(2), child.child.wait()).await.unwrap().unwrap();
        let mut alive = true;
        for _ in 0..40 {
            alive = group_is_running(group);
            if !alive { break; }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(!alive, "expected process group {group} to be terminated");
    }
}
