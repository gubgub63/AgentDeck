//! Shared types for every agent backend.
//!
//! A backend spawns the official CLI of an agent (already logged in to the user's
//! subscription), and exposes a session as two channels: commands in, events out.
//! The UI only ever sees [`AgentEvent`]s and sends [`Command`]s.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;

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
}

impl SessionConfig {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self { cwd: cwd.into(), model: None, resume: None, permission: PermissionLevel::Ask }
    }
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
    /// Answer an [`AgentEvent::ApprovalRequested`].
    Approve { request_id: String, decision: ApprovalDecision },
    /// Stop the current turn.
    Interrupt,
    /// End the session and the child process.
    Shutdown,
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
    /// Output of a tool call.
    ToolResult { id: String, output: String, is_error: bool },
    /// The agent waits for the user's decision.
    ApprovalRequested(ApprovalRequest),
    /// Subscription usage info, as the CLI reports it (shape differs per agent).
    RateLimit { info: Value },
    TurnCompleted { is_error: bool, error: Option<String> },
    /// Non fatal problem reported by the agent or the backend.
    Error { message: String },
    /// The child process ended; no more events after this.
    Exited { code: Option<i32> },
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_serialize_with_type_tag() {
        let e = AgentEvent::TextDelta { text: "hi".into() };
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"type":"textDelta","text":"hi"}"#);
    }
}
