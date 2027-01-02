use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub const PROTOCOL_VERSION: u32 = 1;
pub const MAX_DOCUMENT_BYTES: usize = 2 * 1024 * 1024;
pub type StudioResult<T> = Result<T, StudioError>;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct StudioError {
    pub code: String,
    pub message: String,
    pub retryable: bool,
}

impl StudioError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.into(), message: message.into(), retryable: false }
    }
}

impl std::fmt::Display for StudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for StudioError {}

impl From<std::io::Error> for StudioError {
    fn from(error: std::io::Error) -> Self {
        Self::new("io_error", format!("File or process operation failed ({:?}).", error.kind()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub protocol_version: u32,
    pub request_id: String,
    pub workspace_id: Option<String>,
    pub payload: Action,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Info,
    ChooseWorkspace,
    NewWorkspace { name: String },
    CloseWorkspace,
    OpenRecent { recent_id: String },
    List { directory: String, offset: usize },
    CreateEntry { directory: String, name: String, is_directory: bool },
    RenameEntry { entry_id: String, name: String },
    DeleteEntry { entry_id: String },
    Open { entry_id: String },
    OpenPath { relative_path: String },
    ReloadDocument { document_id: String, discard: bool },
    Change { document_id: String, version: u32, text: String },
    Save { document_id: String, version: u32 },
    CloseDocument { document_id: String, discard: bool },
    Recovery { document_id: String, restore: bool },
    Trust,
    Restrict,
    Tools,
    Doctor,
    InspectAdob { entry_id: String, mode: AdobMode },
    InspectIr { document_id: String, version: u32, stage: crate::ir_artifact::IrStage },
    TraceCode { document_id: String, version: u32, max_steps: Option<u32>, args: Vec<String> },
    InspectAdobHex { entry_id: String, #[ts(type = "number")] offset: u64, length: usize },
    ConnectAls,
    StopAls,
    Hover { document_id: String, version: u32, line: u32, character: u32 },
    Complete { document_id: String, version: u32, line: u32, character: u32 },
    SignatureHelp { document_id: String, version: u32, line: u32, character: u32 },
    Definition { document_id: String, version: u32, line: u32, character: u32 },
    References { document_id: String, version: u32, line: u32, character: u32 },
    DocumentHighlight { document_id: String, version: u32, line: u32, character: u32 },
    FoldingRange { document_id: String, version: u32 },
    SemanticTokens { document_id: String, version: u32 },
    InlayHints { document_id: String, version: u32, start_line: u32, end_line: u32 },
    PrepareRename { document_id: String, version: u32, line: u32, character: u32 },
    Rename { document_id: String, version: u32, line: u32, character: u32, new_name: String },
    CodeActions { document_id: String, version: u32, start_line: u32, start_character: u32, end_line: u32, end_character: u32 },
    Symbols { document_id: String, version: u32 },
    WorkspaceSymbols { query: String },
    Run { document_id: String, version: u32 },
    RunTask { document_id: String, version: u32, mode: RunMode, args: Vec<String> },
    Format { document_id: String, version: u32 },
    CancelRun,
    DebugStart { document_id: String, version: u32, options: DebugOptions },
    /// Replaces the breakpoints of one file.
    DebugBreakpoints { file: DebugFile },
    DebugErrors { errors: DebugErrors },
    DebugControl { command: DebugCommand },
    DebugFrames,
    DebugScopes { frame_id: u32 },
    DebugVariables { reference: u32, start: u32, count: u32 },
    DebugSetVariable { reference: u32, name: String, value: String },
    /// `hover` refuses an expression that could change the program.
    DebugEvaluate { expression: String, frame_id: u32, hover: bool },
    BuildHistory { limit: u32 },
    EmbeddedBoards,
    ListSerialPorts,
    ListFlashers,
    FlashFirmware { request: FlashRequest },
    AdiState,
    AdiConnect { request: AdiConnectRequest },
    AdiDisconnect { provider: String },
    AdiAsk { request: AdiAskRequest },
    AdiStop,
    AdiChats,
    AdiChat { id: String },
    AdiDeleteChat { id: String },
    AdiRun { request: AdiActionRequest },
    ParseTestReport { raw_json: String },
    FindFiles { query: String },
    GitStatus,
    GitInit,
    GitDiff { path: String, staged: bool },
    GitStage { paths: Vec<String> },
    GitStageAll,
    GitUnstage { paths: Vec<String> },
    GitDiscard { path: String },
    GitCommit { message: String },
    GitLog { limit: u32 },
    GitCheckout { branch: String },
    GitCreateBranch { name: String },
    GitPull,
    GitPush,
    GitHubInfo,
    GitHubCreatePr { title: String, body: String, base: Option<String>, draft: bool },
    AdlStatus,
    AdlAction { command: AdlCommand, package: Option<String>, version: Option<String> },
    AnalyzeFolder { folder: String },
    SearchText { query: String, case_sensitive: bool },
    TerminalStart { cols: u16, rows: u16 },
    TerminalWrite { terminal_id: String, data: String },
    TerminalRead { terminal_id: String },
    TerminalResize { terminal_id: String, cols: u16, rows: u16 },
    TerminalClose { terminal_id: String },
    State,
    Settings { settings: Settings },
    NewWindow,
    Ready,
    ConfirmClose { close_id: String, can_close: bool },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Reply {
    pub protocol_version: u32,
    pub request_id: String,
    pub result: ReplyResult,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ReplyResult {
    Ok { value: Value },
    Error { error: StudioError },
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Value {
    State {
        workspace: Option<WorkspaceInfo>,
        documents: Vec<DocumentSnapshot>,
        recents: Vec<RecentWorkspace>,
        settings: Settings,
    },
    Workspace { workspace: WorkspaceInfo },
    Entries { page: EntryPage },
    WorkspaceEdit { entry: Option<Entry>, documents: Vec<DocumentSnapshot> },
    Document { document: DocumentSnapshot },
    Tools { tools: Vec<ToolInfo> },
    DoctorReport { text: String, env_json: String },
    AdobReport { path: String, mode: AdobMode, output: String },
    AdobHex { page: AdobHexPage },
    IrArtifact { artifact: crate::ir_artifact::IrArtifact },
    TraceReport { report: crate::trace_artifact::TraceReport },
    Language { info: LanguageInfo },
    LanguageResult { #[ts(type = "unknown")] data: serde_json::Value },
    Locations { locations: Vec<SymbolLocation> },
    WorkspaceSymbols { symbols: Vec<WorkspaceSymbolItem> },
    Job { job_id: String },
    DebugFrames { frames: Vec<DebugFrame> },
    DebugScopes { scopes: Vec<DebugScope> },
    DebugVariables { variables: Vec<DebugVariable> },
    DebugVariable { variable: DebugVariable },
    BuildHistory { runs: Vec<BuildRunRecord> },
    EmbeddedBoards { boards: Vec<crate::embedded::BoardProfile> },
    SerialPorts { ports: Vec<SerialPortInfo> },
    Flashers { flashers: Vec<FlasherInfo> },
    FlashOutput { result: FlashResult },
    AdiState { state: AdiState },
    AdiConnected { models: Vec<String>, error: Option<AdiFailure> },
    AdiAsked { turn_id: String },
    AdiChats { chats: Vec<AdiChatInfo> },
    AdiChat { chat: AdiChat },
    AdiOutput { result: AdiActionResult },
    TestReport { report: crate::test_report::TestRunReport },
    Formatted { text: String },
    Files { entries: Vec<Entry> },
    GitState { status: GitStatus },
    GitDiff { path: String, staged: bool, patch: String },
    GitHistory { commits: Vec<GitCommit> },
    GitOutput { summary: String, output: String },
    GitHubState { info: GitHubInfo },
    AdlState { status: AdlStatus },
    AdlOutput { summary: String, output: String },
    FolderAnalysis { report: FolderAnalysis },
    SearchResults { matches: Vec<SearchMatch>, truncated: bool },
    Terminal { terminal_id: String, shell: String },
    TerminalOutput { data: Vec<u8>, exited: bool },
    Ready { elapsed_ms: f64 },
    Done,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkspaceInfo {
    pub workspace_id: String,
    pub name: String,
    pub root: String,
    pub trusted: bool,
    pub trust_decided: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RecentWorkspace {
    pub id: String,
    pub name: String,
    pub root: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Entry {
    pub entry_id: String,
    pub name: String,
    pub relative_path: String,
    pub is_directory: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct EntryPage {
    pub entries: Vec<Entry>,
    pub next_offset: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DocumentSnapshot {
    pub document_id: String,
    pub relative_path: String,
    pub version: u32,
    pub saved_version: u32,
    pub text: String,
    pub newline: String,
    pub has_bom: bool,
    pub recovery_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SearchMatch {
    pub entry_id: String,
    pub relative_path: String,
    pub line: u32,
    pub character: u32,
    pub length: u32,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ToolInfo {
    pub tool_id: String,
    pub name: String,
    pub path: String,
    pub provenance: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct LanguageInfo {
    pub session_id: String,
    pub name: String,
    pub version: Option<String>,
    pub sync_kind: u32,
    #[ts(type = "Record<string, unknown>")]
    pub capabilities: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub theme: Theme,
    pub font_size: u16,
    #[serde(default)]
    pub font_family: FontFamily,
    #[serde(default = "default_true")]
    pub font_ligatures: bool,
    #[serde(default = "default_line_height")]
    pub line_height: f32,
    pub word_wrap: bool,
    #[serde(default = "default_tab_size")]
    pub tab_size: u8,
    #[serde(default = "default_true")]
    pub insert_spaces: bool,
    #[serde(default = "default_true")]
    pub line_numbers: bool,
    #[serde(default = "default_true")]
    pub highlight_active_line: bool,
    #[serde(default = "default_true")]
    pub bracket_matching: bool,
    #[serde(default = "default_true")]
    pub auto_close_brackets: bool,
    #[serde(default = "default_true")]
    pub fold_gutter: bool,
    #[serde(default)]
    pub show_whitespace: bool,
    #[serde(default = "default_true")]
    pub inlay_hints: bool,
    #[serde(default = "default_true")]
    pub inline_diagnostics: bool,
    #[serde(default = "default_true")]
    pub auto_start_als: bool,
    #[serde(default)]
    pub format_on_save: bool,
    #[serde(default)]
    pub trim_trailing_whitespace_on_save: bool,
    #[serde(default)]
    pub insert_final_newline_on_save: bool,
    #[serde(default)]
    pub auto_save: AutoSaveMode,
    #[serde(default = "default_auto_save_delay_ms")]
    pub auto_save_delay_ms: u32,
    #[serde(default = "default_true")]
    pub show_status_bar: bool,
    #[serde(default = "default_terminal_font_size")]
    pub terminal_font_size: u16,
    #[serde(default = "default_true")]
    pub terminal_cursor_blink: bool,
    #[serde(default = "default_ai_agent")]
    pub ai_default_agent: String,
    #[serde(default = "default_ai_temperature")]
    pub ai_temperature: f32,
    #[serde(default = "default_ai_max_tokens")]
    pub ai_max_tokens: u32,
    #[serde(default = "default_true")]
    pub ai_include_active_file: bool,
    #[serde(default = "default_true")]
    pub ai_include_diagnostics: bool,
    #[serde(default)]
    pub ai_custom_instructions: String,
    #[serde(default = "default_ai_panel_width")]
    pub ai_panel_width: u16,
}

fn default_tab_size() -> u8 { 4 }
fn default_auto_save_delay_ms() -> u32 { 1000 }
fn default_true() -> bool { true }
fn default_line_height() -> f32 { 1.55 }
fn default_terminal_font_size() -> u16 { 13 }
fn default_ai_agent() -> String { "syntax".into() }
fn default_ai_temperature() -> f32 { 0.2 }
fn default_ai_max_tokens() -> u32 { 2048 }
fn default_ai_panel_width() -> u16 { 360 }

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "snake_case")]
pub enum AutoSaveMode { #[default] Off, AfterDelay, OnFocusChange, OnWindowChange }

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "snake_case")]
pub enum FontFamily {
    #[default]
    Cascadia,
    Jetbrains,
    Fira,
    SourceCode,
    Consolas,
    IbmPlex,
    SystemMono,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "snake_case")]
pub enum Theme { Dark, Midnight, Forest, Obsidian, Light, Daylight }

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::Dark,
            font_size: 14,
            font_family: FontFamily::Cascadia,
            font_ligatures: true,
            line_height: 1.55,
            word_wrap: false,
            tab_size: 4,
            insert_spaces: true,
            line_numbers: true,
            highlight_active_line: true,
            bracket_matching: true,
            auto_close_brackets: true,
            fold_gutter: true,
            show_whitespace: false,
            inlay_hints: true,
            inline_diagnostics: true,
            auto_start_als: true,
            format_on_save: false,
            trim_trailing_whitespace_on_save: false,
            insert_final_newline_on_save: false,
            auto_save: AutoSaveMode::Off,
            auto_save_delay_ms: 1000,
            show_status_bar: true,
            terminal_font_size: 13,
            terminal_cursor_blink: true,
            ai_default_agent: String::new(),
            ai_temperature: 0.2,
            ai_max_tokens: 2048,
            ai_include_active_file: true,
            ai_include_diagnostics: true,
            ai_custom_instructions: String::new(),
            ai_panel_width: 360,
        }
    }
}

impl Settings {
    pub fn validate(&self) -> StudioResult<()> {
        if !(10..=28).contains(&self.font_size) {
            return Err(StudioError::new("invalid_request", "Editor font size must be between 10 and 28."));
        }
        if !self.line_height.is_finite() || !(1.2..=2.2).contains(&self.line_height) {
            return Err(StudioError::new("invalid_request", "Editor line height must be between 1.2 and 2.2."));
        }
        if !(2..=8).contains(&self.tab_size) {
            return Err(StudioError::new("invalid_request", "Tab size must be between 2 and 8."));
        }
        if !(300..=60_000).contains(&self.auto_save_delay_ms) {
            return Err(StudioError::new("invalid_request", "Auto save delay must be between 300 and 60000 ms."));
        }
        if !(10..=24).contains(&self.terminal_font_size) {
            return Err(StudioError::new("invalid_request", "Terminal font size must be between 10 and 24."));
        }
        if !self.ai_temperature.is_finite() || !(0.0..=2.0).contains(&self.ai_temperature) {
            return Err(StudioError::new("invalid_request", "AI temperature must be between 0.0 and 2.0."));
        }
        if !(128..=32_768).contains(&self.ai_max_tokens) {
            return Err(StudioError::new("invalid_request", "AI max tokens must be between 128 and 32768."));
        }
        if !(280..=640).contains(&self.ai_panel_width) {
            return Err(StudioError::new("invalid_request", "AI panel width must be between 280 and 640 px."));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    Interpreter,
    NativeJit,
    AdeshJit,
    BuildDev,
    Check,
    Test,
    /// `adesh test --format json`, for the Test Explorer.
    TestReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DebugCommand { Continue, Pause, StepOver, StepInto, StepOut }

/// The errors at which the debugger stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DebugErrors { None, Uncaught, All }

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct DebugPoint {
    /// Counted from 1, like every line of the debugger.
    pub line: u32,
    pub condition: Option<String>,
    /// `5`, `>= 5`, `> 5` or `% 5`.
    pub hit_count: Option<String>,
    /// Printed instead of stopping. `{expression}` is replaced by its value.
    pub log_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct DebugFile {
    /// Relative to the workspace.
    pub path: String,
    pub points: Vec<DebugPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct DebugOptions {
    pub args: Vec<String>,
    pub stop_on_entry: bool,
    pub files: Vec<DebugFile>,
    pub errors: DebugErrors,
}

impl DebugOptions {
    pub fn validate(&self) -> StudioResult<()> {
        if self.files.len() > 1000 { return Err(StudioError::new("invalid_request", "Breakpoints in at most 1000 files are possible.")); }
        self.files.iter().try_for_each(DebugFile::validate)
    }
}

impl DebugFile {
    pub fn validate(&self) -> StudioResult<()> {
        let long = |text: &Option<String>| text.as_ref().is_some_and(|text| text.len() > 4096);
        if self.points.len() > 1000 || self.points.iter().any(|p| long(&p.condition) || long(&p.hit_count) || long(&p.log_message)) {
            return Err(StudioError::new("invalid_request", "A file can have 1000 breakpoints, each with texts of up to 4096 bytes."));
        }
        Ok(())
    }
}

/// An active call.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DebugFrame {
    pub id: u32,
    pub name: String,
    /// `None` if the file is not in the workspace.
    pub path: Option<String>,
    pub file: String,
    pub line: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DebugScope { pub name: String, pub reference: u32 }

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct DebugVariable {
    pub name: String,
    pub value: String,
    pub type_name: String,
    /// Opens its parts with `debug_variables`; 0 if it has none.
    pub reference: u32,
    /// How many parts it has.
    pub count: u32,
    /// What to watch to see it again. Without one it cannot be changed.
    pub expression: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct BuildRunRecord {
    pub id: String,
    pub document_path: String,
    pub mode: String,
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub timed_out: bool,
    pub wall_duration_ms: f64,
    #[ts(type = "number")]
    pub started_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SerialPortInfo {
    pub port: String,
    pub description: String,
    pub vid: Option<String>,
    pub pid: Option<String>,
    pub manufacturer: Option<String>,
    pub transport: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct FlasherInfo {
    pub name: String,
    pub path: Option<String>,
    pub available: bool,
    pub purpose: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct FlashRequest {
    pub tool: String,
    pub port: Option<String>,
    pub board_id: String,
    pub firmware_path: String,
    pub baud: u32,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct FlashResult {
    pub command: String,
    pub exit_code: Option<i32>,
    pub output: String,
    pub executed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiAgentInfo {
    pub id: String,
    pub name: String,
    pub responsibility: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AdiKey { Saved, Environment, Missing, NotNeeded }

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiProvider {
    pub id: String,
    pub kind: String,
    pub local: bool,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    pub key: AdiKey,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiModel {
    pub alias: String,
    pub provider: String,
    pub model: String,
}

/// What `adesh ai editor state` reports. ADI's own configuration is the only
/// copy of the setup, so the command line and Studio always agree.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiState {
    pub configured: bool,
    pub mode: String,
    pub current_provider: Option<String>,
    pub current_model: Option<String>,
    pub providers: Vec<AdiProvider>,
    pub models: Vec<AdiModel>,
    pub agents: Vec<AdiAgentInfo>,
}

/// An API key on its way to ADI's key file. It is never logged or sent back.
#[derive(Clone, Serialize, Deserialize, TS)]
pub struct ApiKey(pub String);

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str("ApiKey([hidden])") }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AdiConnectRequest {
    pub provider: String,
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<ApiKey>,
    pub api_key_env: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiFailure {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AdiAttachment {
    pub label: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AdiAskRequest {
    pub prompt: String,
    pub chat: Option<String>,
    pub agent: Option<String>,
    pub attachments: Vec<AdiAttachment>,
    /// Keep only this many earlier messages, to ask an earlier question again.
    pub keep_messages: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdiTurnEvent {
    Started { session: String, title: String, shortened: Vec<String> },
    Delta { text: String },
    Done {
        text: String,
        provider: String,
        model: String,
        prompt_tokens: Option<u32>,
        completion_tokens: Option<u32>,
        cut_off: bool,
    },
    Error { code: String, message: String },
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiChatInfo {
    pub id: String,
    pub title: String,
    pub updated_at: String,
    pub messages: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiChat {
    pub id: String,
    pub title: String,
    pub agent: Option<String>,
    pub messages: Vec<AdiChatMessage>,
}

/// A tool of `adesh ai` that answers with text, such as an index or a scan.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiActionRequest {
    pub kind: String,
    pub file_path: Option<String>,
    pub subcommand: Option<String>,
    pub stage: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdiActionResult {
    pub command: String,
    pub exit_code: Option<i32>,
    pub ok: bool,
    pub output: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AdobMode {
    Inspect,
    Validate,
    Symbols,
    Sections,
    Relocations,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdobHexPage {
    pub path: String,
    #[ts(type = "number")]
    pub total_bytes: u64,
    #[ts(type = "number")]
    pub offset: u64,
    pub length: usize,
    pub hex_lines: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct SymbolLocation {
    pub path: String,
    pub line: u32,
    pub character: u32,
    pub end_line: u32,
    pub end_character: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct WorkspaceSymbolItem {
    pub name: String,
    pub kind: String,
    pub path: String,
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitFileChange {
    pub path: String,
    pub index_status: String,
    pub worktree_status: String,
    pub staged: bool,
    pub untracked: bool,
    pub conflicted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitStatus {
    pub available: bool,
    pub is_repo: bool,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    pub detached: bool,
    pub changes: Vec<GitFileChange>,
    pub branches: Vec<String>,
    pub remote_url: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitCommit {
    pub hash: String,
    pub short_hash: String,
    pub author: String,
    pub date: String,
    pub subject: String,
    #[serde(default)]
    pub parents: Vec<String>,
    #[serde(default)]
    pub refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitHubPr {
    pub number: u32,
    pub title: String,
    pub state: String,
    pub head: String,
    pub base: String,
    pub author: String,
    pub url: String,
    pub is_draft: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitHubIssue {
    pub number: u32,
    pub title: String,
    pub state: String,
    pub author: String,
    pub url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitHubRun {
    #[ts(type = "number")]
    pub id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub branch: String,
    pub url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AdlCommand {
    Install,
    Update,
    Add,
    Remove,
    Why,
    Clean,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdlPackage {
    pub name: String,
    pub version: String,
    pub source: Option<String>,
    pub depth: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdlEdge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AdlStatus {
    pub available: bool,
    pub has_manifest: bool,
    pub project_name: Option<String>,
    pub project_version: Option<String>,
    pub info_text: String,
    pub tree_text: String,
    pub packages: Vec<AdlPackage>,
    pub nodes: Vec<String>,
    pub edges: Vec<AdlEdge>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "snake_case")]
pub enum GraphNodeKind { Dir, File, External }

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "snake_case")]
pub enum GraphEdgeKind { Contains, Import, Reexport }

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, TS)]
#[serde(rename_all = "snake_case")]
pub enum FindingSeverity { Error, Warning, Info }

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GraphNode {
    pub id: String,
    pub label: String,
    pub path: String,
    pub parent: Option<String>,
    pub kind: GraphNodeKind,
    pub depth: u32,
    pub language: String,
    pub lines: u32,
    pub code_lines: u32,
    pub comment_lines: u32,
    #[ts(type = "number")]
    pub bytes: u64,
    pub functions: u32,
    pub types: u32,
    pub complexity: u32,
    pub imports_count: u32,
    pub exports_count: u32,
    pub fan_in: u32,
    pub fan_out: u32,
    pub exports: Vec<String>,
    pub in_cycle: bool,
    pub is_orphan: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub kind: GraphEdgeKind,
    pub specifier: String,
    pub resolved: bool,
    pub in_cycle: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct CycleInfo {
    pub nodes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AnalysisFinding {
    pub severity: FindingSeverity,
    pub category: String,
    pub path: String,
    pub message: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct AnalysisSummary {
    pub total_files: u32,
    pub total_dirs: u32,
    pub total_lines: u32,
    pub total_code_lines: u32,
    pub internal_edges: u32,
    pub external_edges: u32,
    pub cycle_count: u32,
    pub orphan_count: u32,
    pub unresolved_count: u32,
    pub avg_complexity: f64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct FolderAnalysis {
    pub folder: String,
    pub nodes: Vec<GraphNode>,
    pub edges: Vec<GraphEdge>,
    pub cycles: Vec<CycleInfo>,
    pub findings: Vec<AnalysisFinding>,
    pub summary: AnalysisSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct GitHubInfo {
    pub available: bool,
    pub authenticated: bool,
    pub account: Option<String>,
    pub repo_name: Option<String>,
    pub repo_url: Option<String>,
    pub default_branch: Option<String>,
    pub prs: Vec<GitHubPr>,
    pub issues: Vec<GitHubIssue>,
    pub runs: Vec<GitHubRun>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Position { pub line: u32, pub character: u32 }

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Range { pub start: Position, pub end: Position }

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Diagnostic {
    pub range: Range,
    pub severity: Option<u32>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum StudioEvent {
    CloseRequested { close_id: String },
    Diagnostics { session_id: String, uri: String, version: Option<u32>, diagnostics: Vec<Diagnostic> },
    LanguageStopped { session_id: String, message: String },
    DebugStopped { job_id: String, reason: String, text: Option<String> },
    /// Where the breakpoint that was asked for on line `wanted` is.
    DebugPlaced { job_id: String, path: String, wanted: u32, line: u32, verified: bool, message: Option<String> },
    Output { job_id: String, stream: String, text: String, truncated: bool },
    AdiTurn { turn_id: String, event: AdiTurnEvent },
    JobFinished { job_id: String, exit_code: Option<i32>, cancelled: bool, timed_out: bool, wall_duration_ms: f64 },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unknown_actions_and_privileged_fields() {
        assert!(serde_json::from_value::<Action>(serde_json::json!({"kind":"shell","command":"anything"})).is_err());
        assert!(serde_json::from_value::<Action>(serde_json::json!({"kind":"run","document_id":"x","version":1,"executable":"other"})).is_err());
        assert!(serde_json::from_value::<Request>(serde_json::json!({"protocol_version":1,"request_id":"r","workspace_id":null,"payload":{"kind":"info"},"unrestricted":true})).is_err());
    }

    #[test]
    fn settings_bounds_are_independent_of_frontend() {
        assert!(Settings { font_size: 1, ..Settings::default() }.validate().is_err());
        assert!(Settings::default().validate().is_ok());
    }

    #[test]
    fn deserializes_run_task_format_and_git_actions() {
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"run_task","document_id":"d","version":1,"mode":"native_jit","args":["--flag"]})).unwrap(),
            Action::RunTask { mode: RunMode::NativeJit, .. }
        ));
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"format","document_id":"d","version":1})).unwrap(),
            Action::Format { .. }
        ));
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"git_diff","path":"src/main.adesh","staged":false})).unwrap(),
            Action::GitDiff { staged: false, .. }
        ));
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"git_hub_create_pr","title":"Fix","body":"","base":null,"draft":true})).unwrap(),
            Action::GitHubCreatePr { draft: true, .. }
        ));
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"inspect_adob","entry_id":"e1","mode":"symbols"})).unwrap(),
            Action::InspectAdob { mode: AdobMode::Symbols, .. }
        ));
        assert!(serde_json::from_value::<Action>(serde_json::json!({"kind":"git_diff","path":"src/main.adesh","staged":false,"extra":true})).is_err());
        assert!(Settings { tab_size: 1, ..Settings::default() }.validate().is_err());
        assert!(Settings { tab_size: 2, format_on_save: true, ..Settings::default() }.validate().is_ok());
        assert!(Settings { auto_save_delay_ms: 100, ..Settings::default() }.validate().is_err());
        assert!(Settings { auto_save_delay_ms: 60_001, ..Settings::default() }.validate().is_err());
        assert!(Settings { auto_save: AutoSaveMode::AfterDelay, auto_save_delay_ms: 1500, ..Settings::default() }.validate().is_ok());
        let legacy: Settings = serde_json::from_value(serde_json::json!({
            "theme": "dark",
            "font_size": 14,
            "word_wrap": false
        })).unwrap();
        assert_eq!(legacy.auto_save, AutoSaveMode::Off);
        assert_eq!(legacy.auto_save_delay_ms, 1000);
        assert_eq!(legacy.tab_size, 4);
        assert_eq!(legacy.font_family, FontFamily::Cascadia);
        assert!(legacy.font_ligatures);
        let themed: Settings = serde_json::from_value(serde_json::json!({
            "theme": "midnight",
            "font_size": 15,
            "font_family": "jetbrains",
            "font_ligatures": false,
            "word_wrap": true
        })).unwrap();
        assert_eq!(themed.theme, Theme::Midnight);
        assert_eq!(themed.font_family, FontFamily::Jetbrains);
        assert!(!themed.font_ligatures);
    }

    #[test]
    fn deserializes_extended_als_and_adob_hex_actions() {
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"inspect_adob_hex","entry_id":"e1","offset":0,"length":256})).unwrap(),
            Action::InspectAdobHex { offset: 0, length: 256, .. }
        ));
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"semantic_tokens","document_id":"d","version":1})).unwrap(),
            Action::SemanticTokens { .. }
        ));
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"inlay_hints","document_id":"d","version":1,"start_line":0,"end_line":50})).unwrap(),
            Action::InlayHints { start_line: 0, end_line: 50, .. }
        ));
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"rename","document_id":"d","version":1,"line":1,"character":4,"new_name":"count"})).unwrap(),
            Action::Rename { .. }
        ));
        assert!(matches!(
            serde_json::from_value::<Action>(serde_json::json!({"kind":"code_actions","document_id":"d","version":1,"start_line":0,"start_character":0,"end_line":0,"end_character":5})).unwrap(),
            Action::CodeActions { .. }
        ));
        assert!(serde_json::from_value::<Action>(serde_json::json!({"kind":"rename","document_id":"d","version":1,"line":1,"character":4,"new_name":"x","extra":true})).is_err());
    }
}
