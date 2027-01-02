use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::Instant,
};
use studio_core::{
    StudioError, StudioResult, config::Config, contracts::*,
    storage::Storage, workspace::Workspace,
};
use studio_toolchain::{
    EventSink, adi, adl, debug::{DebugLaunch, DebugSession}, discovery::{self, Tool},
    git, github,
    language::{LanguageSession, parse_locations, parse_workspace_symbols},
    process::{RunHandle, doctor_report, format_source, inspect_adob, inspect_ir, start_task, trace_code},
    terminal::Terminal,
};
use tauri::ipc::Channel;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

struct Backend {
    storage: Storage,
    config: Config,
    settings: Settings,
    workspace: Option<Workspace>,
    tools: Vec<Tool>,
}

impl Backend {
    fn workspace(&mut self, id: &Option<String>) -> StudioResult<&mut Workspace> {
        let workspace = self.workspace.as_mut().ok_or_else(|| StudioError::new("not_found", "Open a workspace folder first."))?;
        if id.as_deref() != Some(workspace.info().workspace_id.as_str()) {
            return Err(StudioError::new("unauthorized", "Workspace grant is missing or stale."));
        }
        workspace.revalidate()?;
        Ok(workspace)
    }

    fn tool(&self, name: &str) -> StudioResult<Tool> {
        let tool = self.tools.iter().find(|t| t.info.name == name).cloned()
            .ok_or_else(|| StudioError::new("tool_not_found", format!("Install {name} with the Adesh toolchain, then restart Studio. No compiler is bundled.")))?;
        tool.revalidate()?;
        Ok(tool)
    }
}

#[derive(Default)]
struct Services {
    language: Option<Arc<LanguageSession>>,
    language_open: HashSet<String>,
    run: Option<RunHandle>,
    debug: Option<Arc<DebugSession>>,
    terminals: HashMap<String, Arc<Terminal>>,
    adi: Option<adi::Stop>,
}

impl Services {
    fn is_running(&self) -> bool {
        self.run.as_ref().is_some_and(|run| !run.is_finished()) || self.debug.as_ref().is_some_and(|debug| !debug.is_finished())
    }

    fn stop_programs(&self) {
        if let Some(run) = &self.run { run.cancel(); }
        if let Some(debug) = &self.debug { debug.stop(); }
    }
}

/// Which requests wait for each other.
///
/// Requests used to share one lock, so a `git push`, a model answer or a flash
/// stopped saving, completion and terminal input until it ended. Only requests
/// that change the same thing need an order. Data is guarded separately by the
/// `backend` and `services` mutexes.
#[derive(Default)]
struct Lanes {
    workspace: tokio::sync::Mutex<()>,
    terminal: tokio::sync::Mutex<()>,
    tool: tokio::sync::Mutex<()>,
    assistant: tokio::sync::Mutex<()>,
    board: tokio::sync::Mutex<()>,
}

#[derive(Debug, PartialEq, Eq)]
enum Lane {
    /// Documents, files, settings and the lifetime of sessions.
    Workspace,
    /// Keystrokes must reach a shell in the order they were typed.
    Terminal,
    /// External commands that change the repository or the packages.
    Tool,
    Assistant,
    Board,
    /// Reads. Each names the document version it is for, so a late answer is detected.
    Free,
}

fn lane(action: &Action) -> Lane {
    match action {
        Action::TerminalWrite { .. } | Action::TerminalRead { .. } | Action::TerminalResize { .. } => Lane::Terminal,
        Action::GitStatus | Action::GitInit | Action::GitDiff { .. } | Action::GitStage { .. } | Action::GitStageAll
        | Action::GitUnstage { .. } | Action::GitDiscard { .. } | Action::GitCommit { .. } | Action::GitLog { .. }
        | Action::GitCheckout { .. } | Action::GitCreateBranch { .. } | Action::GitPull | Action::GitPush
        | Action::GitHubInfo | Action::GitHubCreatePr { .. } | Action::AdlStatus | Action::AdlAction { .. }
        => Lane::Tool,
        Action::AdiRun { .. } | Action::AdiConnect { .. } | Action::AdiDisconnect { .. } | Action::AdiAsk { .. } | Action::AdiDeleteChat { .. } => Lane::Assistant,
        Action::ListSerialPorts | Action::ListFlashers | Action::FlashFirmware { .. } => Lane::Board,
        Action::Hover { .. } | Action::Complete { .. } | Action::SignatureHelp { .. } | Action::Definition { .. }
        | Action::References { .. } | Action::DocumentHighlight { .. } | Action::FoldingRange { .. }
        | Action::SemanticTokens { .. } | Action::InlayHints { .. } | Action::PrepareRename { .. } | Action::Rename { .. }
        | Action::CodeActions { .. } | Action::Symbols { .. } | Action::WorkspaceSymbols { .. } | Action::Format { .. }
        | Action::DebugBreakpoints { .. } | Action::DebugErrors { .. } | Action::DebugControl { .. } | Action::DebugFrames
        | Action::DebugScopes { .. } | Action::DebugVariables { .. } | Action::DebugSetVariable { .. } | Action::DebugEvaluate { .. }
        | Action::InspectIr { .. } | Action::TraceCode { .. } | Action::InspectAdob { .. } | Action::Doctor | Action::AdiState | Action::AdiChats | Action::AdiChat { .. } => Lane::Free,
        _ => Lane::Workspace,
    }
}

impl Lanes {
    async fn enter(&self, action: &Action) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        Some(match lane(action) {
            Lane::Workspace => self.workspace.lock().await,
            Lane::Terminal => self.terminal.lock().await,
            Lane::Tool => self.tool.lock().await,
            Lane::Assistant => self.assistant.lock().await,
            Lane::Board => self.board.lock().await,
            Lane::Free => return None,
        })
    }
}

/// Files ALS analyses. Keep in step with `hasLanguageServer` in the frontend.
fn has_language_server(path: &str) -> bool { path.ends_with(".adesh") || path.ends_with(".adl") }

pub struct Application {
    data: PathBuf,
    backend: Arc<Mutex<Backend>>,
    services: Mutex<Services>,
    lanes: Lanes,
    events: Arc<Mutex<Option<Channel<StudioEvent>>>>,
    pub closing: AtomicBool,
    close_request: Mutex<Option<String>>,
    close_handshake_received: AtomicBool,
    stopped: AtomicBool,
    started: Instant,
}

impl Application {
    pub fn new(data: PathBuf, config: PathBuf, started: Instant) -> StudioResult<Self> {
        let config = Config::new(config);
        let settings = config.load()?;
        let storage = Storage::open(data.join("studio.sqlite3"))?;
        let skip_restore = std::env::args().any(|arg| arg == "--new-window");
        let workspace = if skip_restore {
            None
        } else {
            storage.recents().ok().and_then(|recents| {
                recents.into_iter().find_map(|recent| {
                    let path = PathBuf::from(&recent.root);
                    path.is_dir().then(|| Workspace::open(&path, &storage).ok()).flatten()
                })
            })
        };
        Ok(Self {
            data,
            backend: Arc::new(Mutex::new(Backend {
                storage,
                config, settings, workspace, tools: discovery::discover(),
            })),
            services: Mutex::new(Services::default()),
            lanes: Lanes::default(),
            events: Arc::new(Mutex::new(None)),
            closing: AtomicBool::new(false), close_request: Mutex::new(None),
            close_handshake_received: AtomicBool::new(false), stopped: AtomicBool::new(false), started,
        })
    }

    async fn blocking<T: Send + 'static>(&self, f: impl FnOnce(&mut Backend) -> StudioResult<T> + Send + 'static) -> StudioResult<T> {
        let backend = self.backend.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let mut backend = backend.lock().map_err(|_| StudioError::new("internal_error", "Workspace worker is unavailable."))?;
            f(&mut backend)
        }).await.map_err(|_| StudioError::new("internal_error", "Workspace operation was interrupted."))?
    }

    fn sink(&self) -> EventSink {
        let events = self.events.clone();
        Arc::new(move |event| {
            if let Some(channel) = events.lock().expect("event lock").as_ref() { let _ = channel.send(event); }
        })
    }

    pub fn cancel_all(&self) {
        self.stopped.store(true, Ordering::Release);
        self.stop_terminals();
        let mut services = self.services.lock().expect("service lock");
        services.stop_programs();
        (services.run, services.debug) = (None, None);
        if let Some(stop) = services.adi.take() { stop.stop(); }
        services.language.take();
        services.language_open.clear();
    }

    fn stop_terminals(&self) {
        let terminals = std::mem::take(&mut self.services.lock().expect("service lock").terminals);
        for terminal in terminals.values() { terminal.stop(); }
        std::thread::spawn(move || drop(terminals));
    }

    async fn stop_language(&self) {
        let language = {
            let mut services = self.services.lock().expect("service lock");
            services.language_open.clear();
            services.language.take()
        };
        if let Some(language) = language { language.shutdown().await; }
    }

    fn language(&self) -> Option<Arc<LanguageSession>> {
        self.services.lock().expect("service lock").language.clone().filter(|l| !l.is_stopped())
    }

    async fn trusted_root(&self, id: Option<String>) -> StudioResult<PathBuf> {
        self.blocking(move |b| {
            let workspace = b.workspace(&id)?;
            workspace.require_trust()?;
            Ok(workspace.root().to_path_buf())
        }).await
    }

    /// ADI for work on the project: it reads the project's own ADI settings and
    /// instructions, which may name another server, so the folder must be trusted.
    async fn adi_project(&self, id: Option<String>) -> StudioResult<(PathBuf, PathBuf)> {
        let root = self.trusted_root(id).await?;
        let tool = self.blocking(|b| b.tool("adesh")).await?;
        Ok((PathBuf::from(tool.info.path), root))
    }

    /// ADI for its setup, which is the user's and not the project's. Outside a
    /// trusted folder it runs in Studio's own, where no project settings apply.
    async fn adi_setup(&self, id: Option<String>) -> StudioResult<(PathBuf, PathBuf)> {
        if let Ok(project) = self.adi_project(id).await { return Ok(project); }
        let tool = self.blocking(|b| b.tool("adesh")).await?;
        Ok((PathBuf::from(tool.info.path), self.data.clone()))
    }

    fn replace_adi(&self, stop: adi::Stop) {
        if let Some(previous) = self.services.lock().expect("service lock").adi.replace(stop) { previous.stop(); }
    }

    async fn launch_task(
        &self,
        id: Option<String>,
        document_id: String,
        version: u32,
        mode: RunMode,
        args: Vec<String>,
    ) -> StudioResult<Value> {
        if self.services.lock().expect("service lock").is_running() {
            return Err(StudioError::new("job_running", "Stop the current run before starting another."));
        }
        let (tool, root, source, ws_id, rel_path) = self.blocking(move |b| {
            let workspace = b.workspace(&id)?;
            workspace.require_trust()?;
            let ws_id = workspace.info().workspace_id;
            let doc = workspace.document(&document_id, version)?;
            let rel_path = doc.relative_path.clone();
            let source = workspace.task_input(&document_id, version, mode)?;
            let root = workspace.root().to_path_buf();
            Ok((b.tool("adesh")?, root, source, ws_id, rel_path))
        }).await?;
        let base_sink = self.sink();
        let backend_ref = self.backend.clone();
        let mode_label = match mode {
            RunMode::Interpreter => "interpreter",
            RunMode::NativeJit => "native_jit",
            RunMode::AdeshJit => "adesh_jit",
            RunMode::BuildDev => "build_dev",
            RunMode::Check => "check",
            RunMode::Test | RunMode::TestReport => "test",
        }.to_string();
        let sink: EventSink = Arc::new(move |event| {
            if let StudioEvent::JobFinished { exit_code, cancelled, timed_out, wall_duration_ms, .. } = &event
                && let Ok(b) = backend_ref.lock() {
                let _ = b.storage.record_build_run(studio_core::storage::NewBuildRun {
                    workspace_id: ws_id.clone(),
                    document_path: rel_path.clone(),
                    mode: mode_label.clone(),
                    exit_code: *exit_code,
                    cancelled: *cancelled,
                    timed_out: *timed_out,
                    wall_duration_ms: *wall_duration_ms,
                });
            }
            base_sink(event);
        });
        let run = start_task(&tool.executable, &root, &source, mode, &args, sink).await?;
        let job_id = run.job_id.clone();
        if self.stopped.load(Ordering::Acquire) { return Err(StudioError::new("closing", "Studio is closing.")); }
        self.services.lock().expect("service lock").run = Some(run);
        Ok(Value::Job { job_id })
    }

    async fn launch_debugger(&self, id: Option<String>, document_id: String, version: u32, options: DebugOptions) -> StudioResult<Value> {
        if self.services.lock().expect("service lock").is_running() {
            return Err(StudioError::new("job_running", "Stop the current run before starting another."));
        }
        options.validate()?;
        let (tool, root, source, options) = self.blocking(move |b| {
            let workspace = b.workspace(&id)?;
            workspace.require_trust()?;
            let source = workspace.task_input(&document_id, version, RunMode::Interpreter)?;
            for file in &options.files { workspace.source_path(&file.path)?; }
            let root = workspace.root().to_path_buf();
            Ok((b.tool("adesh")?, root, source, options))
        }).await?;
        let session = DebugSession::start(DebugLaunch {
            executable: &tool.executable, root: &root, source: &source, options: &options,
        }, self.sink()).await?;
        let job_id = session.job_id.clone();
        if self.stopped.load(Ordering::Acquire) { return Err(StudioError::new("closing", "Studio is closing.")); }
        self.services.lock().expect("service lock").debug = Some(Arc::new(session));
        Ok(Value::Job { job_id })
    }

    /// The program in the debugger, for a request of the workspace it belongs to.
    async fn debugger(&self, id: Option<String>) -> StudioResult<Arc<DebugSession>> {
        self.blocking(move |b| b.workspace(&id)?.require_trust()).await?;
        self.services.lock().expect("service lock").debug.clone()
            .ok_or_else(|| StudioError::new("debug_ended", "No program is being debugged."))
    }

    async fn sync_language(&self, root: &Path, document: &DocumentSnapshot) {
        if !has_language_server(&document.relative_path) { return; }
        if let Some(language) = self.language() {
            let newly_opened = self.services.lock().expect("service lock").language_open.insert(document.document_id.clone());
            let result = if newly_opened { language.open(&root.join(&document.relative_path), document).await }
                else { language.change(&root.join(&document.relative_path), document).await };
            if result.is_err() { self.stop_language().await; }
        }
    }

    async fn review_trust(&self, window: tauri::WebviewWindow, id: Option<String>) -> StudioResult<WorkspaceInfo> {
        let trust_id = id.clone();
        let description = self.blocking(move |b| {
            let root = b.workspace(&trust_id)?.info().root;
            Ok(format!("Do you trust the authors of this folder?\n\n{root}\n\nALS, Run, and terminal shells execute with your account's permissions. Terminals can access files outside this folder. This is not a sandbox. Only trust code and tools you recognize.\n\nYour choice is remembered for this folder. Restricted mode still allows editing. You can change trust from the Run menu."))
        }).await?;
        let confirmed = tauri::async_runtime::spawn_blocking(move || window.dialog().message(description).title("Workspace safety")
            .parent(&window).buttons(MessageDialogButtons::OkCancelCustom("Trust workspace".into(), "Stay restricted".into())).blocking_show())
            .await.map_err(|_| StudioError::new("dialog_error", "Trust dialog failed."))?;
        self.blocking(move |b| {
            b.workspace(&id)?;
            let workspace = b.workspace.as_mut().expect("checked workspace");
            workspace.set_trust(confirmed, &b.storage)?;
            Ok(workspace.info())
        }).await
    }

    pub async fn has_dirty(&self) -> bool {
        self.blocking(|b| Ok(b.workspace.as_ref().is_some_and(Workspace::has_dirty_documents))).await.unwrap_or(true)
    }

    pub fn request_close(&self) -> Option<String> {
        if self.closing.swap(true, Ordering::AcqRel) { return None; }
        let close_id = uuid::Uuid::new_v4().to_string();
        self.close_handshake_received.store(false, Ordering::Release);
        *self.close_request.lock().expect("close lock") = Some(close_id.clone());
        (self.sink())(StudioEvent::CloseRequested { close_id: close_id.clone() });
        Some(close_id)
    }

    pub fn close_pending(&self, id: &str) -> bool {
        self.close_request.lock().expect("close lock").as_deref() == Some(id)
    }

    fn cancel_close(&self) {
        self.close_request.lock().expect("close lock").take();
        self.closing.store(false, Ordering::Release);
    }

    pub async fn force_close_dialog(&self, window: tauri::WebviewWindow, id: String) {
        if !self.close_pending(&id) || self.close_handshake_received.load(Ordering::Acquire) { return; }
        let dialog = window.clone();
        let confirmed = tauri::async_runtime::spawn_blocking(move || dialog.dialog()
            .message("The editor has not completed its close handshake. Force close? Edits still waiting for recovery acknowledgement may be lost.")
            .title("Editor not responding").parent(&dialog)
            .buttons(MessageDialogButtons::OkCancelCustom("Force close".into(), "Keep open".into())).blocking_show()).await.unwrap_or(false);
        if !self.close_pending(&id) { return; }
        if confirmed { self.cancel_all(); let _ = window.destroy(); } else { self.cancel_close(); }
    }

    pub async fn handle(&self, window: tauri::WebviewWindow, request: Request, events: Option<Channel<StudioEvent>>) -> StudioResult<Value> {
        if request.protocol_version != PROTOCOL_VERSION || request.request_id.len() > 64 || request.request_id.is_empty() {
            return Err(StudioError::new("invalid_request", "Unsupported protocol or request ID."));
        }
        if self.stopped.load(Ordering::Acquire) { return Err(StudioError::new("closing", "Studio is closing.")); }
        let id = request.workspace_id;
        if matches!(request.payload, Action::CancelRun) {
            self.blocking(move |b| { b.workspace(&id)?; Ok(()) }).await?;
            self.services.lock().expect("service lock").stop_programs();
            return Ok(Value::Done);
        }
        if matches!(request.payload, Action::AdiStop) {
            if let Some(stop) = &self.services.lock().expect("service lock").adi { stop.stop(); }
            return Ok(Value::Done);
        }
        let is_hover = matches!(&request.payload, Action::Hover { .. });
        let _lane = self.lanes.enter(&request.payload).await;
        match request.payload {
            Action::ConfirmClose { close_id, can_close } => {
                if !self.close_pending(&close_id) { return Ok(Value::Cancelled); }
                self.close_handshake_received.store(true, Ordering::Release);
                if !can_close { self.cancel_close(); return Ok(Value::Cancelled); }
                let dirty = self.has_dirty().await;
                let confirmed = if dirty {
                    let dialog = window.clone();
                    tauri::async_runtime::spawn_blocking(move || dialog.dialog()
                        .message("Close Adesh Studio? Unsaved edits are acknowledged in recovery and can be restored when their files are reopened. Cancel to save them to disk first.")
                        .title("Unsaved documents").parent(&dialog)
                        .buttons(MessageDialogButtons::OkCancelCustom("Keep in recovery and close".into(), "Cancel".into())).blocking_show())
                        .await.unwrap_or(false)
                } else { true };
                if !self.close_pending(&close_id) { return Ok(Value::Cancelled); }
                if confirmed { self.cancel_all(); let _ = window.destroy(); Ok(Value::Done) }
                else { self.cancel_close(); Ok(Value::Cancelled) }
            }
            Action::Ready => {
                *self.events.lock().expect("event lock") = events;
                Ok(Value::Ready { elapsed_ms: self.started.elapsed().as_secs_f64() * 1000.0 })
            }
            Action::Info | Action::State => self.blocking(|b| Ok(Value::State {
                workspace:b.workspace.as_ref().map(Workspace::info),
                documents:b.workspace.as_ref().map(Workspace::documents).unwrap_or_default(),
                recents:b.storage.recents()?, settings:b.settings.clone(),
            })).await,
            Action::Tools => self.blocking(|b| Ok(Value::Tools { tools:b.tools.iter().map(|t|t.info.clone()).collect() })).await,
            Action::Settings { settings } => self.blocking(move |b| {
                b.config.save(&settings)?;
                b.settings = settings;
                Ok(Value::Done)
            }).await,
            Action::NewWindow => {
                let exe = std::env::current_exe().map_err(|_| StudioError::new("internal_error", "Could not locate Adesh Studio executable."))?;
                std::process::Command::new(exe)
                    .arg("--new-window")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .map_err(|e| StudioError::new("internal_error", format!("Could not open a new Studio window: {e}")))?;
                Ok(Value::Done)
            }
            Action::ChooseWorkspace | Action::OpenRecent { .. } | Action::NewWorkspace { .. } => {
                if self.has_dirty().await { return Err(StudioError::new("unsaved_changes", "Save or explicitly discard open edits before changing workspaces.")); }
                let new_name = if let Action::NewWorkspace { ref name } = request.payload { Workspace::validate_name(name)?; Some(name.clone()) } else { None };
                let path = if let Action::OpenRecent { recent_id } = request.payload {
                    self.blocking(move |b| b.storage.recents()?.into_iter().find(|r| r.id == recent_id).map(|r| Some(PathBuf::from(r.root)))
                        .ok_or_else(|| StudioError::new("not_found", "Recent workspace is no longer available."))).await?
                } else {
                    let picker = window.clone();
                    let title = if new_name.is_some() { "Choose parent folder for new project" } else { "Open workspace folder" };
                    tauri::async_runtime::spawn_blocking(move || picker.dialog().file().set_parent(&picker).set_title(title).blocking_pick_folder()
                        .and_then(|path| path.into_path().ok())).await.map_err(|_| StudioError::new("dialog_error", "Folder dialog could not open."))?
                };
                let Some(path) = path else { return Ok(Value::Cancelled); };
                let workspace = self.blocking(move |b| {
                    let path = if let Some(name) = new_name {
                        std::fs::create_dir(path.join(&name))?;
                        path.join(name)
                    } else { path };
                    let workspace = Workspace::open(&path, &b.storage)?;
                    let info = workspace.info();
                    b.workspace = Some(workspace);
                    Ok(info)
                }).await?;
                self.stop_language().await;
                self.stop_terminals();
                self.services.lock().expect("service lock").stop_programs();
                let workspace = if workspace.trust_decided { workspace }
                    else { self.review_trust(window, Some(workspace.workspace_id)).await? };
                Ok(Value::Workspace { workspace })
            }
            Action::CloseWorkspace => {
                if self.has_dirty().await { return Err(StudioError::new("unsaved_changes", "Save or explicitly discard open edits before closing the folder.")); }
                self.blocking(move |b| { b.workspace(&id)?; b.workspace = None; Ok(()) }).await?;
                self.stop_language().await;
                self.stop_terminals();
                self.services.lock().expect("service lock").stop_programs();
                Ok(Value::Done)
            }
            Action::Trust => Ok(Value::Workspace { workspace: self.review_trust(window, id).await? }),
            Action::Restrict => {
                let workspace = self.blocking(move |b| {
                    b.workspace(&id)?;
                    let workspace = b.workspace.as_mut().expect("checked workspace");
                    workspace.set_trust(false, &b.storage)?;
                    Ok(workspace.info())
                }).await?;
                self.stop_language().await;
                self.stop_terminals();
                self.services.lock().expect("service lock").stop_programs();
                Ok(Value::Workspace { workspace })
            }
            Action::CreateEntry { directory, name, is_directory } => self.blocking(move |b| {
                let workspace = b.workspace(&id)?;
                let entry = workspace.create_entry(&directory, &name, is_directory)?;
                Ok(Value::WorkspaceEdit { entry: Some(entry), documents: workspace.documents() })
            }).await,
            action @ (Action::RenameEntry { .. } | Action::DeleteEntry { .. }) => {
                let value = self.blocking(move |b| {
                    b.workspace(&id)?;
                    let workspace = b.workspace.as_mut().expect("checked workspace");
                    let entry = match action {
                        Action::RenameEntry { entry_id, name } => Some(workspace.rename_entry(&entry_id, &name, &b.storage)?),
                        Action::DeleteEntry { entry_id } => { workspace.delete_entry(&entry_id, &b.storage)?; None },
                        _ => unreachable!(),
                    };
                    Ok(Value::WorkspaceEdit { entry, documents: workspace.documents() })
                }).await?;
                self.stop_language().await;
                Ok(value)
            }
            Action::List { directory, offset } => self.blocking(move |b| Ok(Value::Entries { page:b.workspace(&id)?.list(&directory, offset)? })).await,
            Action::Open { entry_id } => {
                let (document, root) = self.blocking(move |b| {
                    b.workspace(&id)?;
                    let workspace = b.workspace.as_mut().expect("checked workspace");
                    Ok((workspace.open_document(&entry_id, &b.storage)?, workspace.root().to_path_buf()))
                }).await?;
                self.sync_language(&root, &document).await;
                Ok(Value::Document { document })
            }
            Action::OpenPath { relative_path } => {
                let (document, root) = self.blocking(move |b| {
                    b.workspace(&id)?;
                    let workspace = b.workspace.as_mut().expect("checked workspace");
                    Ok((workspace.open_relative(&relative_path, &b.storage)?, workspace.root().to_path_buf()))
                }).await?;
                self.sync_language(&root, &document).await;
                Ok(Value::Document { document })
            }
            Action::ReloadDocument { document_id, discard } => {
                let (document, root) = self.blocking(move |b| {
                    b.workspace(&id)?;
                    let workspace = b.workspace.as_mut().expect("checked workspace");
                    Ok((workspace.reload_document(&document_id, discard, &b.storage)?, workspace.root().to_path_buf()))
                }).await?;
                self.sync_language(&root, &document).await;
                Ok(Value::Document { document })
            }
            Action::Doctor => {
                let (tool, root) = self.blocking(move |b| {
                    let root = if let Some(w) = b.workspace.as_ref() { w.root().to_path_buf() } else { std::env::temp_dir() };
                    Ok((b.tool("adesh")?, root))
                }).await?;
                let (text, env_json) = doctor_report(&tool.executable, &root).await?;
                Ok(Value::DoctorReport { text, env_json })
            }
            Action::InspectAdob { entry_id, mode } => {
                let (tool, root, target, rel) = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let (target, rel) = workspace.adob_path(&entry_id)?;
                    let root = workspace.root().to_path_buf();
                    Ok((b.tool("adesh")?, root, target, rel))
                }).await?;
                let output = inspect_adob(&tool.executable, &root, &target, mode).await?;
                Ok(Value::AdobReport { path: rel, mode, output })
            }
            Action::InspectIr { document_id, version, stage } => {
                let (tool, root, text) = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    if !doc.relative_path.ends_with(".adesh") {
                        return Err(StudioError::new("unsupported_capability", "Compiler Lab reads .adesh source files only."));
                    }
                    let root = workspace.root().to_path_buf();
                    Ok((b.tool("adesh")?, root, doc.text))
                }).await?;
                Ok(Value::IrArtifact { artifact: inspect_ir(&tool.executable, &root, &text, stage).await? })
            }
            Action::TraceCode { document_id, version, max_steps, args } => {
                let (tool, root, text) = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    if !doc.relative_path.ends_with(".adesh") {
                        return Err(StudioError::new("unsupported_capability", "Code Trace runs .adesh source files only."));
                    }
                    let root = workspace.root().to_path_buf();
                    Ok((b.tool("adesh")?, root, doc.text))
                }).await?;
                let report = trace_code(&tool.executable, &root, &text, max_steps.unwrap_or(2_000), &args).await?;
                Ok(Value::TraceReport { report })
            }
            Action::InspectAdobHex { entry_id, offset, length } => {
                let page = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.read_adob_hex(&entry_id, offset, length)
                }).await?;
                Ok(Value::AdobHex { page })
            }
            Action::Change { document_id, version, text } => {
                let (document, root) = self.blocking(move |b| {
                    b.workspace(&id)?;
                    let workspace = b.workspace.as_mut().expect("checked workspace");
                    Ok((workspace.replace_text(&document_id, version, text, &b.storage)?, workspace.root().to_path_buf()))
                }).await?;
                self.sync_language(&root, &document).await;
                Ok(Value::Document { document })
            }
            Action::Save { document_id, version } => self.blocking(move |b| {
                b.workspace(&id)?;
                Ok(Value::Document { document:b.workspace.as_mut().expect("checked workspace").save(&document_id, version, &b.storage)? })
            }).await,
            Action::Recovery { document_id, restore } => {
                let (document, root) = self.blocking(move |b| {
                    b.workspace(&id)?;
                    let workspace = b.workspace.as_mut().expect("checked workspace");
                    Ok((workspace.recovery(&document_id, restore, &b.storage)?, workspace.root().to_path_buf()))
                }).await?;
                self.sync_language(&root, &document).await;
                Ok(Value::Document { document })
            }
            Action::CloseDocument { document_id, discard } => {
                let target = document_id.clone();
                let path = self.blocking(move |b| {
                    b.workspace(&id)?;
                    let workspace = b.workspace.as_mut().expect("checked workspace");
                    let path = workspace.documents().into_iter().find(|d| d.document_id == document_id).map(|d| workspace.root().join(d.relative_path));
                    workspace.close_document(&document_id, discard, &b.storage)?;
                    Ok(path)
                }).await?;
                self.services.lock().expect("service lock").language_open.remove(&target);
                if let (Some(language), Some(path)) = (self.language(), path) { let _ = language.close(&path).await; }
                Ok(Value::Done)
            }
            Action::ConnectAls => {
                let (tool, root, documents) = self.blocking(move |b| {
                    let w = b.workspace(&id)?;
                    w.require_trust()?;
                    let root = w.root().to_path_buf();
                    let documents = w.documents();
                    Ok((b.tool("als")?, root, documents))
                }).await?;
                self.stop_language().await;
                let language = Arc::new(LanguageSession::connect(&tool.executable, &root, self.sink()).await?);
                let info = language.info.clone();
                if self.stopped.load(Ordering::Acquire) { return Err(StudioError::new("closing", "Studio is closing.")); }
                self.services.lock().expect("service lock").language = Some(language);
                for document in documents { self.sync_language(&root, &document).await; }
                Ok(Value::Language { info })
            }
            Action::StopAls => {
                self.blocking(move |b| { b.workspace(&id)?; Ok(()) }).await?;
                self.stop_language().await;
                Ok(Value::Done)
            }
            Action::Hover { document_id, version, line, character } |
            Action::Complete { document_id, version, line, character } => {
                let method = if is_hover { "textDocument/hover" } else { "textDocument/completion" };
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    validate_position(&doc.text, line, character)?;
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to use language features."))?;
                Ok(Value::LanguageResult { data:language.position_request(method, &path, Some((line, character))).await? })
            }
            Action::Symbols { document_id, version } => {
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS first."))?;
                Ok(Value::LanguageResult { data:language.position_request("textDocument/documentSymbol", &path, None).await? })
            }
            Action::SignatureHelp { document_id, version, line, character } => {
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    validate_position(&doc.text, line, character)?;
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to use signature help."))?;
                Ok(Value::LanguageResult { data: language.position_request("textDocument/signatureHelp", &path, Some((line, character))).await? })
            }
            Action::Definition { document_id, version, line, character } => {
                let (root, path) = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    validate_position(&doc.text, line, character)?;
                    let root = workspace.root().to_path_buf();
                    Ok((root.clone(), root.join(doc.relative_path)))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to use Go to Definition."))?;
                let data = language.position_request("textDocument/definition", &path, Some((line, character))).await?;
                Ok(Value::Locations { locations: parse_locations(&root, &data) })
            }
            Action::References { document_id, version, line, character } => {
                let (root, path) = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    validate_position(&doc.text, line, character)?;
                    let root = workspace.root().to_path_buf();
                    Ok((root.clone(), root.join(doc.relative_path)))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to find references."))?;
                let data = language.references_request(&path, line, character).await?;
                Ok(Value::Locations { locations: parse_locations(&root, &data) })
            }
            Action::DocumentHighlight { document_id, version, line, character } => {
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    validate_position(&doc.text, line, character)?;
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to highlight references."))?;
                if !language.supports_capability("documentHighlightProvider") {
                    return Err(StudioError::new("unsupported_capability", "Connected ALS does not advertise documentHighlightProvider."));
                }
                Ok(Value::LanguageResult { data: language.position_request("textDocument/documentHighlight", &path, Some((line, character))).await? })
            }
            Action::FoldingRange { document_id, version } => {
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to load folding ranges."))?;
                if !language.supports_capability("foldingRangeProvider") {
                    return Err(StudioError::new("unsupported_capability", "Connected ALS does not advertise foldingRangeProvider."));
                }
                Ok(Value::LanguageResult { data: language.position_request("textDocument/foldingRange", &path, None).await? })
            }
            Action::SemanticTokens { document_id, version } => {
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to load semantic tokens."))?;
                if !language.supports_capability("semanticTokensProvider") {
                    return Err(StudioError::new("unsupported_capability", "Connected ALS does not advertise semanticTokensProvider."));
                }
                Ok(Value::LanguageResult { data: language.position_request("textDocument/semanticTokens/full", &path, None).await? })
            }
            Action::InlayHints { document_id, version, start_line, end_line } => {
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    if end_line < start_line {
                        return Err(StudioError::new("invalid_request", "Inlay hint end line must be >= start line."));
                    }
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to load inlay hints."))?;
                if !language.supports_capability("inlayHintProvider") {
                    return Err(StudioError::new("unsupported_capability", "Connected ALS does not advertise inlayHintProvider."));
                }
                Ok(Value::LanguageResult { data: language.inlay_hints(&path, start_line, end_line).await? })
            }
            Action::PrepareRename { document_id, version, line, character } => {
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    validate_position(&doc.text, line, character)?;
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to rename symbols."))?;
                if !language.supports_capability("renameProvider") {
                    return Err(StudioError::new("unsupported_capability", "Connected ALS does not advertise renameProvider."));
                }
                Ok(Value::LanguageResult { data: language.position_request("textDocument/prepareRename", &path, Some((line, character))).await? })
            }
            Action::Rename { document_id, version, line, character, new_name } => {
                if new_name.is_empty() || new_name.len() > 128 || new_name.chars().any(|c| c.is_control() || c.is_whitespace()) {
                    return Err(StudioError::new("invalid_request", "New symbol name must be a single non-empty identifier without whitespace or control characters."));
                }
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    validate_position(&doc.text, line, character)?;
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to rename symbols."))?;
                if !language.supports_capability("renameProvider") {
                    return Err(StudioError::new("unsupported_capability", "Connected ALS does not advertise renameProvider."));
                }
                Ok(Value::LanguageResult { data: language.rename(&path, line, character, &new_name).await? })
            }
            Action::CodeActions { document_id, version, start_line, start_character, end_line, end_character } => {
                let path = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    validate_position(&doc.text, start_line, start_character)?;
                    validate_position(&doc.text, end_line, end_character)?;
                    Ok(workspace.root().join(doc.relative_path))
                }).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to load code actions."))?;
                if !language.supports_capability("codeActionProvider") {
                    return Err(StudioError::new("unsupported_capability", "Connected ALS does not advertise codeActionProvider."));
                }
                Ok(Value::LanguageResult { data: language.code_actions(&path, start_line, start_character, end_line, end_character).await? })
            }
            Action::WorkspaceSymbols { query } => {
                if query.len() > 256 {
                    return Err(StudioError::new("invalid_request", "Symbol query is too long."));
                }
                let root = self.trusted_root(id).await?;
                let language = self.language().ok_or_else(|| StudioError::new("language_server_stopped", "Start ALS to search workspace symbols."))?;
                let data = language.workspace_symbols(&query).await?;
                Ok(Value::WorkspaceSymbols { symbols: parse_workspace_symbols(&root, &data) })
            }
            Action::FindFiles { query } => self.blocking(move |b| Ok(Value::Files { entries: b.workspace(&id)?.find_files(&query)? })).await,
            Action::SearchText { query, case_sensitive } => self.blocking(move |b| {
                let (matches, truncated) = b.workspace(&id)?.search_text(&query, case_sensitive)?;
                Ok(Value::SearchResults { matches, truncated })
            }).await,
            Action::TerminalStart { cols, rows } => {
                let root = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    Ok(workspace.root().to_path_buf())
                }).await?;
                if self.services.lock().expect("service lock").terminals.len() >= 4 {
                    return Err(StudioError::new("terminal_limit", "Close a terminal before opening another (maximum four)."));
                }
                let (terminal, shell) = tauri::async_runtime::spawn_blocking(move || Terminal::start(&root, cols, rows))
                    .await.map_err(|_| StudioError::new("terminal_error", "Terminal startup was interrupted."))??;
                let terminal_id = uuid::Uuid::new_v4().to_string();
                let terminal = Arc::new(terminal);
                let mut services = self.services.lock().expect("service lock");
                if self.stopped.load(Ordering::Acquire) { terminal.stop(); return Err(StudioError::new("closing", "Studio is closing.")); }
                services.terminals.insert(terminal_id.clone(), terminal);
                Ok(Value::Terminal { terminal_id, shell })
            }
            action @ (Action::TerminalWrite { .. } | Action::TerminalRead { .. } |
                Action::TerminalResize { .. } | Action::TerminalClose { .. }) => {
                self.blocking(move |b| { b.workspace(&id)?.require_trust()?; Ok(()) }).await?;
                let terminal_id = match &action {
                    Action::TerminalWrite { terminal_id, .. } | Action::TerminalRead { terminal_id } |
                    Action::TerminalResize { terminal_id, .. } | Action::TerminalClose { terminal_id } => terminal_id,
                    _ => unreachable!(),
                };
                let terminal = self.services.lock().expect("service lock").terminals.get(terminal_id).cloned()
                    .ok_or_else(|| StudioError::new("not_found", "Terminal session is no longer available."))?;
                if matches!(action, Action::TerminalClose { .. }) {
                    self.services.lock().expect("service lock").terminals.remove(terminal_id);
                }
                tauri::async_runtime::spawn_blocking(move || match action {
                    Action::TerminalWrite { data, .. } => { terminal.write(data)?; Ok(Value::Done) }
                    Action::TerminalRead { .. } => {
                        let (data, exited) = terminal.read()?;
                        Ok(Value::TerminalOutput { data, exited })
                    }
                    Action::TerminalResize { cols, rows, .. } => { terminal.resize(cols, rows)?; Ok(Value::Done) }
                    Action::TerminalClose { .. } => { terminal.stop(); Ok(Value::Done) }
                    _ => unreachable!(),
                }).await.map_err(|_| StudioError::new("terminal_error", "Terminal operation was interrupted."))?
            }
            Action::Run { document_id, version } => {
                self.launch_task(id, document_id, version, RunMode::Interpreter, Vec::new()).await
            }
            Action::RunTask { document_id, version, mode, args } => {
                self.launch_task(id, document_id, version, mode, args).await
            }
            Action::DebugStart { document_id, version, options } => self.launch_debugger(id, document_id, version, options).await,
            Action::DebugBreakpoints { file } => {
                file.validate()?;
                let path = file.path.clone();
                let workspace_id = id.clone();
                self.blocking(move |b| b.workspace(&workspace_id)?.source_path(&path)).await?;
                self.debugger(id).await?.set_breakpoints(&file).await?;
                Ok(Value::Done)
            }
            Action::DebugErrors { errors } => { self.debugger(id).await?.set_errors(errors).await?; Ok(Value::Done) }
            Action::DebugControl { command } => { self.debugger(id).await?.control(command).await?; Ok(Value::Done) }
            Action::DebugFrames => Ok(Value::DebugFrames { frames: self.debugger(id).await?.frames().await? }),
            Action::DebugScopes { frame_id } => Ok(Value::DebugScopes { scopes: self.debugger(id).await?.scopes(frame_id).await? }),
            Action::DebugVariables { reference, start, count } => {
                Ok(Value::DebugVariables { variables: self.debugger(id).await?.variables(reference, start, count).await? })
            }
            Action::DebugSetVariable { reference, name, value } => {
                Ok(Value::DebugVariable { variable: self.debugger(id).await?.set_variable(reference, &name, &value).await? })
            }
            Action::DebugEvaluate { expression, frame_id, hover } => {
                if expression.len() > 4096 { return Err(StudioError::new("invalid_request", "An expression can have 4096 bytes.")); }
                Ok(Value::DebugVariable { variable: self.debugger(id).await?.evaluate(&expression, frame_id, hover).await? })
            }
            Action::Format { document_id, version } => {
                let (tool, root, text, tab_size) = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let doc = workspace.document(&document_id, version)?;
                    if !doc.relative_path.ends_with(".adesh") {
                        return Err(StudioError::new("unsupported_capability", "Format is available for .adesh source files only."));
                    }
                    let root = workspace.root().to_path_buf();
                    let tab_size = b.settings.tab_size;
                    Ok((b.tool("adesh")?, root, doc.text, tab_size))
                }).await?;
                let formatted = format_source(&tool.executable, &root, &text, tab_size).await?;
                Ok(Value::Formatted { text: formatted })
            }
            Action::GitStatus => {
                let root = self.trusted_root(id).await?;
                Ok(Value::GitState { status: git::status(&root).await? })
            }
            Action::GitInit => {
                let root = self.trusted_root(id).await?;
                let output = git::init(&root).await?;
                Ok(Value::GitOutput { summary: "Initialized Git repository".into(), output })
            }
            Action::GitDiff { path, staged } => {
                let root = self.trusted_root(id).await?;
                let patch = git::diff(&root, &path, staged).await?;
                Ok(Value::GitDiff { path, staged, patch })
            }
            Action::GitStage { paths } => {
                let root = self.trusted_root(id).await?;
                let output = git::stage(&root, &paths).await?;
                Ok(Value::GitOutput { summary: "Staged selected files".into(), output })
            }
            Action::GitStageAll => {
                let root = self.trusted_root(id).await?;
                let output = git::stage_all(&root).await?;
                Ok(Value::GitOutput { summary: "Staged all changes".into(), output })
            }
            Action::GitUnstage { paths } => {
                let root = self.trusted_root(id).await?;
                let output = git::unstage(&root, &paths).await?;
                Ok(Value::GitOutput { summary: "Unstaged selected files".into(), output })
            }
            Action::GitDiscard { path } => {
                let root = self.trusted_root(id).await?;
                let output = git::discard(&root, &path).await?;
                Ok(Value::GitOutput { summary: format!("Restored {path}"), output })
            }
            Action::GitCommit { message } => {
                let root = self.trusted_root(id).await?;
                let output = git::commit(&root, &message).await?;
                Ok(Value::GitOutput { summary: "Commit created".into(), output })
            }
            Action::GitLog { limit } => {
                let root = self.trusted_root(id).await?;
                Ok(Value::GitHistory { commits: git::log(&root, limit).await? })
            }
            Action::GitCheckout { branch } => {
                let root = self.trusted_root(id).await?;
                let output = git::checkout(&root, &branch).await?;
                Ok(Value::GitOutput { summary: format!("Switched to {branch}"), output })
            }
            Action::GitCreateBranch { name } => {
                let root = self.trusted_root(id).await?;
                let output = git::create_branch(&root, &name).await?;
                Ok(Value::GitOutput { summary: format!("Created branch {name}"), output })
            }
            Action::GitPull => {
                let root = self.trusted_root(id).await?;
                let output = git::pull(&root).await?;
                Ok(Value::GitOutput { summary: "Pulled from remote".into(), output })
            }
            Action::GitPush => {
                let root = self.trusted_root(id).await?;
                let output = git::push(&root).await?;
                Ok(Value::GitOutput { summary: "Pushed to remote".into(), output })
            }
            Action::GitHubInfo => {
                let root = self.trusted_root(id).await?;
                Ok(Value::GitHubState { info: github::info(&root).await? })
            }
            Action::GitHubCreatePr { title, body, base, draft } => {
                let root = self.trusted_root(id).await?;
                let output = github::create_pr(&root, &title, &body, base.as_deref(), draft).await?;
                Ok(Value::GitOutput { summary: "Pull request created".into(), output })
            }
            Action::AdlStatus => {
                let (exe, root) = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let root = workspace.root().to_path_buf();
                    let exe = b.tools.iter().find(|t| t.info.name == "adl").map(|t| t.executable.clone());
                    Ok((exe, root))
                }).await?;
                Ok(Value::AdlState { status: adl::status(exe.as_deref(), &root).await? })
            }
            Action::AdlAction { command, package, version } => {
                let (tool, root) = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    workspace.require_trust()?;
                    let root = workspace.root().to_path_buf();
                    Ok((b.tool("adl")?, root))
                }).await?;
                let (summary, output) = adl::run_command(&tool.executable, &root, command, package.as_deref(), version.as_deref()).await?;
                Ok(Value::AdlOutput { summary, output })
            }
            Action::AnalyzeFolder { folder } => {
                let report = self.blocking(move |b| {
                    let workspace = b.workspace(&id)?;
                    let (abs_dir, display_folder) = workspace.folder_path(&folder)?;
                    studio_core::analysis::analyze_folder(&abs_dir, &display_folder)
                }).await?;
                Ok(Value::FolderAnalysis { report })
            }
            Action::CancelRun | Action::AdiStop => unreachable!("handled before the request gate"),
            Action::BuildHistory { limit } => self.blocking(move |b| {
                let ws_id = b.workspace(&id)?.info().workspace_id;
                Ok(Value::BuildHistory { runs: b.storage.build_history(ws_id, limit)? })
            }).await,
            Action::EmbeddedBoards => Ok(Value::EmbeddedBoards {
                boards: studio_core::embedded::default_board_registry(),
            }),
            Action::ListSerialPorts => {
                let ports = tauri::async_runtime::spawn_blocking(studio_toolchain::embedded::detect_serial_ports)
                    .await
                    .map_err(|_| StudioError::new("internal_error", "Serial port scan was interrupted."))?;
                Ok(Value::SerialPorts { ports })
            }
            Action::ListFlashers => {
                let flashers = tauri::async_runtime::spawn_blocking(studio_toolchain::embedded::discover_flashers)
                    .await
                    .map_err(|_| StudioError::new("internal_error", "Flasher scan was interrupted."))?;
                Ok(Value::Flashers { flashers })
            }
            Action::FlashFirmware { request } => {
                let root = self.trusted_root(id).await?;
                let result = tauri::async_runtime::spawn_blocking(move || studio_toolchain::embedded::execute_flash(&root, &request))
                    .await
                    .map_err(|_| StudioError::new("internal_error", "Flash operation was interrupted."))??;
                Ok(Value::FlashOutput { result })
            }
            Action::AdiState => {
                let (bin, root) = self.adi_setup(id).await?;
                Ok(Value::AdiState { state: adi::state(&bin, &root).await? })
            }
            Action::AdiConnect { request } => {
                let (bin, root) = self.adi_setup(id).await?;
                let (models, error) = adi::connect(&bin, &root, &request).await?;
                Ok(Value::AdiConnected { models, error })
            }
            Action::AdiDisconnect { provider } => {
                let (bin, root) = self.adi_setup(id).await?;
                adi::disconnect(&bin, &root, &provider).await?;
                Ok(Value::Done)
            }
            Action::AdiAsk { request } => {
                let (bin, root) = self.adi_project(id).await?;
                let settings = self.blocking(|b| Ok(b.settings.clone())).await?;
                let turn_id = uuid::Uuid::new_v4().to_string();
                let (sink, name) = (self.sink(), turn_id.clone());
                let stop = adi::ask(&bin, &root, request, &settings,
                    Arc::new(move |event| sink(StudioEvent::AdiTurn { turn_id: name.clone(), event }))).await?;
                self.replace_adi(stop);
                Ok(Value::AdiAsked { turn_id })
            }
            Action::AdiChats => {
                let (bin, root) = self.adi_project(id).await?;
                Ok(Value::AdiChats { chats: adi::chats(&bin, &root).await? })
            }
            Action::AdiChat { id: chat } => {
                let (bin, root) = self.adi_project(id).await?;
                Ok(Value::AdiChat { chat: adi::chat(&bin, &root, &chat).await? })
            }
            Action::AdiDeleteChat { id: chat } => {
                let (bin, root) = self.adi_project(id).await?;
                adi::delete_chat(&bin, &root, &chat).await?;
                Ok(Value::Done)
            }
            Action::AdiRun { request } => {
                let (bin, root) = self.adi_project(id).await?;
                let stop = adi::Stop::default();
                self.replace_adi(stop.clone());
                Ok(Value::AdiOutput { result: adi::run_tool(&bin, &root, &request, &stop).await? })
            }
            Action::ParseTestReport { raw_json } => {
                let report = studio_core::test_report::TestRunReport::parse_json(raw_json.as_bytes())?;
                Ok(Value::TestReport { report })
            }
        }
    }
}

fn validate_position(text: &str, line: u32, character: u32) -> StudioResult<()> {
    let line = text.split('\n').nth(line as usize).ok_or_else(|| StudioError::new("invalid_request", "Position is outside the document."))?;
    let mut offset = 0;
    if character == 0 { return Ok(()); }
    for ch in line.chars() {
        offset += ch.len_utf16() as u32;
        if offset == character { return Ok(()); }
        if offset > character { break; }
    }
    Err(StudioError::new("invalid_request", "Position is outside a UTF-16 character boundary."))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utf16_positions_reject_half_surrogates_and_missing_lines() {
        assert!(validate_position("a😀日本\n", 0, 3).is_ok());
        assert!(validate_position("a😀日本\n", 0, 2).is_err());
        assert!(validate_position("x\n", 1, 0).is_ok());
        assert!(validate_position("x", 2, 0).is_err());
    }

    #[tokio::test]
    async fn slow_tools_do_not_block_saving_typing_or_completion() {
        let lanes = Lanes::default();
        let _pushing = lanes.enter(&Action::GitPush).await;
        let free = [
            Action::Save { document_id: "d".into(), version: 1 },
            Action::TerminalWrite { terminal_id: "t".into(), data: "ls".into() },
            Action::Complete { document_id: "d".into(), version: 1, line: 0, character: 0 },
        ];
        for action in &free {
            assert!(tokio::time::timeout(std::time::Duration::from_secs(1), lanes.enter(action)).await.is_ok(), "{action:?} waited for a push");
        }
        // Two commands on one repository still take turns.
        assert!(tokio::time::timeout(std::time::Duration::from_millis(50), lanes.enter(&Action::GitPull)).await.is_err());
    }

    #[test]
    fn document_changes_and_session_lifetimes_keep_their_order() {
        for action in [Action::ConnectAls, Action::StopAls, Action::CloseWorkspace, Action::Trust, Action::Restrict,
            Action::Change { document_id: "d".into(), version: 1, text: String::new() }] {
            assert_eq!(lane(&action), Lane::Workspace, "{action:?}");
        }
    }
}
