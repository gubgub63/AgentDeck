//! Shared types for every agent backend.
//!
//! A backend spawns the official CLI of an agent (already logged in to the user's
//! subscription), and exposes a session as two channels: commands in, events out.
//! The UI only ever sees [`AgentEvent`]s and sends [`Command`]s.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

pub mod arena;
pub mod cli;
pub mod interrogate;
pub mod worktree;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    Claude,
    Codex,
}

impl std::fmt::Display for AgentKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AgentKind::Claude => f.write_str("claude"),
            AgentKind::Codex => f.write_str("codex"),
        }
    }
}

/// How much the agent may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionLevel {
    /// Read only: anything that writes or runs commands asks first.
    #[default]
    Ask,
    /// File edits inside the workspace are allowed, commands still ask.
    AcceptEdits,
    /// Plan only, no changes.
    Plan,
    /// Everything is allowed without asking (edits and commands).
    AllowAll,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionConfig {
    /// Working directory: the project or its worktree.
    pub cwd: PathBuf,
    /// Model id or alias. `None` lets the backend choose its default.
    pub model: Option<String>,
    /// Resume an existing conversation (Claude session id / Codex thread id).
    pub resume: Option<String>,
    pub permission: PermissionLevel,
    /// Reasoning effort (`low` / `medium` / `high` / `xhigh` / `max`), if the user picked one.
    pub effort: Option<String>,
}

impl SessionConfig {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self { cwd: cwd.into(), model: None, resume: None, permission: PermissionLevel::Ask, effort: None }
    }
}

/// One model the backend can switch to mid-session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    pub display_name: String,
    pub is_default: bool,
    pub efforts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum ApprovalDecision {
    Allow,
    /// Allow this and similar requests for the rest of the session.
    AllowForSession,
    Deny { message: Option<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Command {
    /// Start a new turn with this user message.
    SendMessage(String),
    /// Start a new turn with this user message and attached images.
    SendMessageWithImages { text: String, images: Vec<ImageAttachment> },
    /// Answer an [`AgentEvent::ApprovalRequested`].
    Approve { request_id: String, decision: ApprovalDecision },
    /// Stop the current turn.
    Interrupt,
    /// End the session and the child process.
    Shutdown,
    /// Switch model and/or reasoning effort for subsequent turns. No extra prompt is sent.
    SetModel { model: String, effort: Option<String> },
    /// Change the permission / approval mode of the live session.
    SetPermission { permission: PermissionLevel },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    /// Opaque id to send back in [`Command::Approve`].
    pub request_id: String,
    /// Tool or action kind, e.g. `Write`, `Bash`, `commandExecution`, `fileChange`.
    pub tool: String,
    /// Human readable summary (command line, file path, reason).
    pub description: String,
    /// Raw tool input as the agent sent it.
    pub input: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum AgentEvent {
    /// The agent is ready. `session_id` is what to pass as `resume` later.
    SessionStarted { session_id: String, model: Option<String> },
    TurnStarted,
    /// Streaming piece of the assistant's visible answer.
    TextDelta { text: String },
    /// A complete assistant message (sent after its deltas).
    AssistantMessage { text: String },
    /// The agent started using a tool (command, file edit, search...).
    ToolCall { id: String, name: String, input: Value },
    /// Incremental stdout/stderr from a running tool.
    ToolOutput { id: String, chunk: String },
    /// Output of a tool call.
    ToolResult { id: String, output: String, is_error: bool },
    /// The agent waits for the user's decision.
    ApprovalRequested(ApprovalRequest),
    /// Subscription usage info, as the CLI reports it (shape differs per agent).
    RateLimit { info: Value },
    /// Normalized subscription limits (sent alongside `RateLimit` when they can be parsed).
    Usage(UsageSnapshot),
    /// What the user can invoke in this session: slash commands, skills, agents,
    /// MCP prompts and servers. Sent once shortly after start (may be refreshed later).
    Completions { items: Vec<CompletionItem> },
    TurnCompleted { is_error: bool, error: Option<String> },
    /// Non fatal problem reported by the agent or the backend.
    Error { message: String },
    /// The child process ended; no more events after this.
    Exited { code: Option<i32> },
    /// Models the live CLI advertised (Claude `initialize.models`, Codex `model/list`).
    AvailableModels { models: Vec<ModelInfo> },
    /// The active model or effort changed.
    ModelChanged { model: String, effort: Option<String> },
    /// How full the model's context window is after the latest request.
    ContextUsage(ContextUsage),
    /// Claude Code spawned a subagent (`Agent` / `Task` tool_use, or `task_started`).
    SubagentStarted {
        id: String,
        label: String,
        subagent_type: String,
        parent_id: Option<String>,
        /// Background agents stay running after the parent `tool_result` / turn end.
        backgrounded: bool,
    },
    /// Nested stream activity for a running subagent (`parent_tool_use_id`).
    SubagentProgress { id: String },
    /// Matching `tool_result` or `task_notification` for a subagent.
    SubagentFinished { id: String, failed: bool },
}

/// Fallback context window when the agent does not report one.
pub const DEFAULT_CONTEXT_WINDOW: u64 = 200_000;

/// Context window fill of the live conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextUsage {
    pub used_tokens: u64,
    pub context_window: u64,
}

impl ContextUsage {
    /// Window used for the ratio: the reported one, or [`DEFAULT_CONTEXT_WINDOW`] when 0.
    pub fn window(&self) -> u64 {
        if self.context_window == 0 { DEFAULT_CONTEXT_WINDOW } else { self.context_window }
    }

    /// Fill percentage, clamped to `0..=100`.
    pub fn percent(&self) -> u8 {
        let pct = (self.used_tokens as f64 / self.window() as f64 * 100.0).round();
        pct.clamp(0.0, 100.0) as u8
    }

    /// Compact token count for the composer pill (`850 tok`, `12.4k`, `145k`, `1.05M`).
    pub fn token_label(&self) -> String {
        format_token_count(self.used_tokens)
    }
}

/// Format a context token count without a percent or window size.
pub fn format_token_count(tokens: u64) -> String {
    if tokens < 1000 {
        return format!("{tokens} tok");
    }
    if tokens < 1_000_000 {
        return format!("{}k", trim_scaled(tokens as f64 / 1000.0, 1));
    }
    format!("{}M", trim_scaled(tokens as f64 / 1_000_000.0, 2))
}

fn trim_scaled(value: f64, decimals: usize) -> String {
    let raw = format!("{value:.decimals$}");
    raw.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// An image attached to a user message (dropped into the composer).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageAttachment {
    pub path: PathBuf,
    pub media_type: String,
}

/// MIME type of a supported image file, from its extension (case insensitive).
pub fn image_media_type(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Severity {
    #[default]
    Normal,
    Warning,
    Critical,
}

/// One rate-limit window of a subscription (e.g. Claude's 5-hour session, a weekly cap).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageWindow {
    /// Short human label: "5h", "7d", "Monthly"...
    pub label: String,
    /// 0–100.
    pub used_percent: f32,
    /// When the window resets, Unix milliseconds.
    pub resets_at_ms: Option<i64>,
    pub severity: Severity,
}

/// Subscription limits of one agent at a point in time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageSnapshot {
    pub agent: AgentKind,
    /// Plan name if known ("pro", "max", "plus", "free"...).
    pub plan: Option<String>,
    /// Most constraining first is not required; the UI picks the max.
    pub windows: Vec<UsageWindow>,
    pub fetched_at_ms: i64,
}

impl UsageSnapshot {
    /// The window closest to its limit, if any.
    pub fn tightest(&self) -> Option<&UsageWindow> {
        self.windows.iter().max_by(|a, b| a.used_percent.total_cmp(&b.used_percent))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CompletionKind {
    /// Built-in or custom slash command.
    Command,
    Skill,
    /// A subagent the user can address.
    Agent,
    /// An MCP prompt exposed as a command.
    McpPrompt,
    /// An MCP server (informational: shows its status).
    McpServer,
    /// A file of the project, inserted as an `@path` mention.
    File,
}

/// One entry of the composer's autocomplete menu.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompletionItem {
    pub kind: CompletionKind,
    /// Name without trigger character, e.g. `compact`, `impeccable`, `context7`.
    pub name: String,
    /// One-line description (may be empty).
    pub description: String,
    /// Arguments hint shown after the name, e.g. `[instructions]`.
    pub argument_hint: Option<String>,
    /// Text to put in the composer when chosen, e.g. `/compact ` or `$impeccable `.
    /// Sending that text as a normal message makes the backend invoke it.
    pub insert: String,
    /// For MCP servers: connection status ("connected", "needs-auth", "failed"...).
    pub status: Option<String>,
}

/// A running session: send commands, receive events.
pub struct SessionHandle {
    pub kind: AgentKind,
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: mpsc::UnboundedReceiver<AgentEvent>,
}

pub trait AgentBackend: Send + Sync {
    fn kind(&self) -> AgentKind;

    /// Spawn the agent's CLI and return the session channels.
    /// Must be called inside a tokio runtime.
    fn start(&self, config: SessionConfig) -> anyhow::Result<SessionHandle>;

    /// Read the subscription limits without starting a conversation and without
    /// spending quota (spawns the CLI briefly). Must be awaited inside a tokio runtime.
    fn fetch_usage(&self) -> BoxFuture<anyhow::Result<UsageSnapshot>>;
}

/// Boxed `Send` future, so `AgentBackend` stays object safe.
pub type BoxFuture<T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'static>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_serialize_with_type_tag() {
        let e = AgentEvent::TextDelta { text: "hi".into() };
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"type":"textDelta","text":"hi"}"#);
    }

    #[test]
    fn format_token_count_compacts_without_percent() {
        assert_eq!(format_token_count(0), "0 tok");
        assert_eq!(format_token_count(850), "850 tok");
        assert_eq!(format_token_count(999), "999 tok");
        assert_eq!(format_token_count(1_000), "1k");
        assert_eq!(format_token_count(12_400), "12.4k");
        assert_eq!(format_token_count(145_000), "145k");
        assert_eq!(format_token_count(1_050_000), "1.05M");
        assert_eq!(format_token_count(1_000_000), "1M");
        assert_eq!(
            ContextUsage { used_tokens: 12_400, context_window: 200_000 }.token_label(),
            "12.4k"
        );
    }
}
