//! Conversation model of one pane, and the glue to the agent backends.
//!
//! [`Transcript`] is pure data: it folds [`AgentEvent`]s into a list of [`Item`]s the
//! UI renders. Nothing here touches GPUI, so it is easy to reason about and test.

use crate::i18n::t;
use std::sync::OnceLock;

use agentdeck_acp::AcpBackend;
use agentdeck_claude::ClaudeBackend;
use agentdeck_codex::CodexBackend;
use agentdeck_core::{
    ASK_TOOL, AgentBackend, AgentEvent, AgentKind, ApprovalRequest, ContextUsage, PLAN_TOOL, Question, SessionConfig,
    SessionHandle, TaskItem, TaskState,
};
use agentdeck_store::TranscriptEntry;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The one multi-thread tokio runtime of the app (backends spawn child processes on it).
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .thread_name("agentdeck-rt")
            .build()
            .expect("tokio runtime")
    })
}

/// Start a backend inside the runtime context (required by the backends).
pub fn start_backend(kind: AgentKind, config: SessionConfig) -> anyhow::Result<SessionHandle> {
    let _guard = runtime().enter();
    match kind {
        AgentKind::Claude => ClaudeBackend::default().start(config),
        AgentKind::Codex => CodexBackend::default().start(config),
        AgentKind::Cursor | AgentKind::Copilot => AcpBackend(kind).start(config),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// No session yet.
    Empty,
    Starting,
    Idle,
    Working,
    WaitingApproval,
    Error,
    Exited,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Ok,
    Failed,
    /// Replayed from history: outcome unknown.
    History,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalState {
    Pending,
    Allowed,
    Denied,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum BashStatus {
    Running,
    Exited { code: i32 },
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BashRun {
    pub id: String,
    pub command: String,
    pub stdout: String,
    pub stderr: String,
    pub started_at_ms: i64,
    pub duration_ms: u64,
    pub status: BashStatus,
    /// Count of User/Assistant/Tool items that preceded this run.
    pub after_cli_items: usize,
}

#[derive(Debug, Clone)]
pub enum Item {
    User(String),
    Assistant(String),
    Tool {
        id: String,
        name: String,
        summary: String,
        state: ToolState,
        output: Option<String>,
        /// Lines added / removed by an edit, when the call carried enough to tell.
        delta: Option<(u32, u32)>,
    },
    /// `description` is what would run; `why` is what the agent says of it.
    Approval { request_id: String, tool: String, description: String, why: Option<String>, state: ApprovalState, ask: Ask },
    Error(String),
    /// Centered notice after a model / effort switch.
    SystemNotice(String),
    Bash(BashRun),
}

/// What an approval asks of the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    /// To let a tool run.
    Tool,
    /// To choose. `answers` follows `questions` once they are sent.
    Questions { questions: Vec<Question>, answers: Vec<Vec<String>> },
    /// To accept this plan (Markdown).
    Plan(String),
}

impl Ask {
    fn of(req: &ApprovalRequest) -> Self {
        match req.tool.as_str() {
            ASK_TOOL => match agentdeck_core::questions(&req.input) {
                questions if questions.is_empty() => Ask::Tool,
                questions => Ask::Questions { questions, answers: vec![] },
            },
            PLAN_TOOL => Ask::Plan(req.input["plan"].as_str().unwrap_or_default().trim().to_string()),
            _ => Ask::Tool,
        }
    }
}

/// What a request would really do, then the agent's words for it: a yes is given to the first.
fn what_runs(req: &ApprovalRequest) -> (String, Option<String>) {
    let words = req.description.trim();
    let words = words.strip_prefix(&format!("{}: ", req.tool)).unwrap_or(words).to_string();
    if matches!(req.tool.as_str(), ASK_TOOL | PLAN_TOOL) {
        return (words, None);
    }
    let real = ["command", "file_path", "notebook_path", "url"].iter().find_map(|k| req.input[*k].as_str()).map(str::trim);
    match real.filter(|s| !s.is_empty()) {
        Some(real) => (real.to_string(), (!words.is_empty() && words != real).then_some(words)),
        None => (words, None),
    }
}

pub fn is_cli_item(item: &Item) -> bool {
    matches!(item, Item::User(_) | Item::Assistant(_) | Item::Tool { .. })
}

pub fn cli_item_count(items: &[Item]) -> usize {
    items.iter().filter(|i| is_cli_item(i)).count()
}

pub fn merge_bash_runs(cli_items: Vec<Item>, mut runs: Vec<BashRun>) -> Vec<Item> {
    runs.retain(|r| r.status != BashStatus::Running);
    runs.sort_by(|a, b| a.after_cli_items.cmp(&b.after_cli_items).then(a.started_at_ms.cmp(&b.started_at_ms)));
    let mut out = Vec::with_capacity(cli_items.len() + runs.len());
    let mut cli_seen = 0usize;
    let mut ri = 0usize;
    while ri < runs.len() && runs[ri].after_cli_items == 0 {
        out.push(Item::Bash(runs[ri].clone()));
        ri += 1;
    }
    for item in cli_items {
        let cli = is_cli_item(&item);
        out.push(item);
        if cli {
            cli_seen += 1;
            while ri < runs.len() && runs[ri].after_cli_items == cli_seen {
                out.push(Item::Bash(runs[ri].clone()));
                ri += 1;
            }
        }
    }
    while ri < runs.len() {
        out.push(Item::Bash(runs[ri].clone()));
        ri += 1;
    }
    out
}

pub fn recompute_after_cli_items(items: &mut [Item]) {
    let mut n = 0usize;
    for item in items {
        match item {
            Item::Bash(run) => run.after_cli_items = n,
            other if is_cli_item(other) => n += 1,
            _ => {}
        }
    }
}

#[derive(Debug)]
pub struct Transcript {
    pub items: Vec<Item>,
    /// Text streamed so far for the answer being written.
    pub streaming: String,
    pub status: Status,
    pub model: Option<String>,
    pub session_id: Option<String>,
    /// Last rate-limit info reported by the CLI, if any.
    pub rate_limit: Option<Value>,
    /// Context window fill of the live conversation, once the agent reported it.
    pub context: Option<ContextUsage>,
    /// Claude Code subagents spawned in this session (`Agent` / `Task`).
    pub subagents: Vec<Subagent>,
    /// True between `TurnStarted` and `TurnCompleted`.
    pub(crate) turn_open: bool,
    /// The agent's own task list, if it keeps one.
    pub tasks: Vec<TaskItem>,
}

/// Lifecycle of one Claude Code subagent inside a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubagentStatus {
    Running,
    Completed,
    Failed,
}

/// One tracked subagent: id is the spawning `tool_use` id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subagent {
    pub id: String,
    pub label: String,
    pub subagent_type: String,
    pub parent_id: Option<String>,
    pub status: SubagentStatus,
    pub started_at_ms: i64,
    /// Survives the parent `tool_result` / turn end until Claude reports the task done.
    pub backgrounded: bool,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            streaming: String::new(),
            status: Status::Empty,
            model: None,
            session_id: None,
            rate_limit: None,
            context: None,
            subagents: Vec::new(),
            turn_open: false,
            tasks: Vec::new(),
        }
    }
}

impl Transcript {
    pub fn load_history(&mut self, entries: Vec<TranscriptEntry>) {
        self.items = entries
            .into_iter()
            .map(|e| match e {
                TranscriptEntry::User(t) => Item::User(t),
                TranscriptEntry::Assistant(t) => Item::Assistant(t),
                TranscriptEntry::Tool { name, summary } => Item::Tool {
                    id: String::new(),
                    name,
                    summary,
                    state: ToolState::History,
                    output: None,
                    delta: None,
                },
            })
            .collect();
    }

    /// Insert loaded history in front of any live items already on this transcript.
    /// Used when a resumed conversation's store load finishes after the session started.
    #[cfg(test)]
    pub fn prepend_history(&mut self, entries: Vec<TranscriptEntry>) {
        self.prepend_history_with_bash(entries, Vec::new());
    }

    pub fn prepend_history_with_bash(&mut self, entries: Vec<TranscriptEntry>, runs: Vec<BashRun>) {
        let mut history = Transcript::default();
        history.load_history(entries);
        let live = std::mem::take(&mut self.items);
        let live_ids: std::collections::HashSet<String> = live
            .iter()
            .filter_map(|i| match i {
                Item::Bash(run) => Some(run.id.clone()),
                _ => None,
            })
            .collect();
        let runs: Vec<BashRun> = runs.into_iter().filter(|r| !live_ids.contains(&r.id)).collect();
        self.items = merge_bash_runs(history.items, runs);
        self.items.extend(live);
        recompute_after_cli_items(&mut self.items);
    }

    pub fn push_user(&mut self, text: String) {
        if self.tasks.iter().all(|t| t.state == TaskState::Done) {
            self.tasks.clear();
        }
        self.items.push(Item::User(text));
        self.status = Status::Working;
    }

    /// Drop `items[ix..]` and any in-flight stream so an edited user turn can restart.
    pub fn truncate_from(&mut self, ix: usize) {
        if ix < self.items.len() {
            self.items.truncate(ix);
        }
        self.tasks.clear();
        self.streaming.clear();
        self.turn_open = false;
        if !matches!(self.status, Status::Empty | Status::Starting | Status::Exited) {
            self.status = Status::Idle;
        }
    }

    /// Append a bash run. Does not change transcript status.
    pub fn push_bash(&mut self, mut run: BashRun) {
        run.after_cli_items = cli_item_count(&self.items);
        self.items.push(Item::Bash(run));
    }

    pub fn bash_mut(&mut self, id: &str) -> Option<&mut BashRun> {
        self.items.iter_mut().rev().find_map(|i| match i {
            Item::Bash(run) if run.id == id => Some(run),
            _ => None,
        })
    }

    pub fn bash(&self, id: &str) -> Option<&BashRun> {
        self.items.iter().rev().find_map(|i| match i {
            Item::Bash(run) if run.id == id => Some(run),
            _ => None,
        })
    }

    pub fn finished_bash_runs(&self) -> Vec<BashRun> {
        self.items
            .iter()
            .filter_map(|i| match i {
                Item::Bash(run) if run.status != BashStatus::Running => Some(run.clone()),
                _ => None,
            })
            .collect()
    }

    /// Fold one backend event into the transcript.
    pub fn apply(&mut self, event: AgentEvent) {
        match event {
            // Completions / models also mark a Starting session as ready (see below).
            AgentEvent::Usage(_) => {}
            AgentEvent::ContextUsage(c) => self.context = Some(c),
            AgentEvent::ModelChanged { model, .. } => {
                self.model = Some(model);
            }
            AgentEvent::SessionStarted { session_id, model } => {
                self.session_id = Some(session_id);
                self.model = model.or(self.model.take());
                if matches!(self.status, Status::Starting | Status::Empty) {
                    self.status = Status::Idle;
                }
            }
            AgentEvent::Completions { .. } | AgentEvent::AvailableModels { .. }
                if matches!(self.status, Status::Starting) =>
            {
                // Handshake completed: the CLI is ready even if SessionStarted
                // has not been mapped yet.
                self.status = Status::Idle;
            }
            AgentEvent::Completions { .. } | AgentEvent::AvailableModels { .. } => {}
            AgentEvent::TurnStarted => {
                self.turn_open = true;
                self.status = Status::Working;
            }
            AgentEvent::TextDelta { text } => {
                self.streaming.push_str(&text);
                self.status = Status::Working;
            }
            AgentEvent::AssistantMessage { text } => {
                self.resume_after_warning();
                // The final message replaces what was streamed: never show both.
                self.streaming.clear();
                if !text.trim().is_empty() {
                    self.items.push(Item::Assistant(text));
                }
            }
            AgentEvent::Tasks { items } => self.tasks = items,
            AgentEvent::ToolCall { id, name, input } => {
                self.flush_streaming();
                self.resume_after_warning();
                // The request that follows shows the questions or the plan.
                if matches!(name.as_str(), ASK_TOOL | PLAN_TOOL) {
                    return;
                }
                let summary = summarize_input(&name, &input);
                let delta = edit_delta(&name, &input);
                self.items.push(Item::Tool { id, name, summary, state: ToolState::Running, output: None, delta });
            }
            AgentEvent::ToolOutput { id, chunk } => {
                for item in self.items.iter_mut().rev() {
                    if let Item::Tool { id: tid, output, .. } = item
                        && *tid == id
                    {
                        match output {
                            Some(existing) => existing.push_str(&chunk),
                            None => *output = Some(chunk),
                        }
                        break;
                    }
                }
            }
            AgentEvent::ToolResult { id, output, is_error } => {
                for item in self.items.iter_mut().rev() {
                    if let Item::Tool { id: tid, state, output: out, .. } = item
                        && *tid == id
                    {
                        *state = if is_error { ToolState::Failed } else { ToolState::Ok };
                        *out = Some(output);
                        break;
                    }
                }
                let backgrounded = self.subagents.iter().any(|s| s.id == id && s.backgrounded);
                if !backgrounded {
                    self.finish_subagent(&id, is_error);
                }
            }
            AgentEvent::SubagentStarted { id, label, subagent_type, parent_id, backgrounded } => {
                self.start_subagent(id, label, subagent_type, parent_id, backgrounded);
            }
            AgentEvent::SubagentProgress { id } => {
                if let Some(s) = self.subagents.iter_mut().find(|s| s.id == id)
                    && s.status == SubagentStatus::Running
                {
                    self.status = Status::Working;
                }
            }
            AgentEvent::SubagentFinished { id, failed } => {
                self.finish_subagent(&id, failed);
                if !self.turn_open
                    && self.status == Status::Working
                    && !self.subagents.iter().any(|s| s.status == SubagentStatus::Running)
                {
                    self.status = Status::Idle;
                }
            }
            AgentEvent::ApprovalRequested(req) => {
                self.flush_streaming();
                let ask = Ask::of(&req);
                let (description, why) = what_runs(&req);
                self.items.push(Item::Approval {
                    request_id: req.request_id,
                    tool: req.tool,
                    description,
                    why,
                    state: ApprovalState::Pending,
                    ask,
                });
                self.status = Status::WaitingApproval;
            }
            AgentEvent::RateLimit { info } => self.rate_limit = Some(info),
            AgentEvent::TurnCompleted { is_error, error } => {
                self.flush_streaming();
                self.turn_open = false;
                self.finish_foreground_subagents(is_error);
                if is_error {
                    self.push_error(error.unwrap_or_else(|| "turn failed".into()));
                    self.status = Status::Error;
                } else if self.subagents.iter().any(|s| s.status == SubagentStatus::Running) {
                    // Background Claude agents keep working after the parent turn ends.
                    self.status = Status::Working;
                } else {
                    self.status = Status::Idle;
                }
            }
            AgentEvent::Error { message } => {
                self.flush_streaming();
                self.push_error(message);
                self.status = Status::Error;
            }
            AgentEvent::Exited { code } => {
                self.flush_streaming();
                self.finish_running_subagents(code.is_some_and(|c| c != 0));
                if code.is_some_and(|c| c != 0) && self.status != Status::Error {
                    self.push_error(format!("agent exited with code {}", code.unwrap_or(-1)));
                }
                self.status = Status::Exited;
            }
        }
    }

    /// A stderr line marks the session failed, but the turn may simply go on.
    fn resume_after_warning(&mut self) {
        if self.turn_open && self.status == Status::Error {
            self.status = Status::Working;
        }
    }

    /// One failure often arrives several times (stderr line, turn result, exit code).
    /// Keep the first message that explains it, and drop bare repeats that follow.
    fn push_error(&mut self, message: String) {
        if let Some(Item::Error(last)) = self.items.last_mut() {
            if *last == message || is_generic_error(&message) {
                return;
            }
            if is_generic_error(last) {
                *last = message;
                return;
            }
        }
        self.items.push(Item::Error(message));
    }

    fn start_subagent(
        &mut self,
        id: String,
        label: String,
        subagent_type: String,
        parent_id: Option<String>,
        backgrounded: bool,
    ) {
        if let Some(existing) = self.subagents.iter_mut().find(|s| s.id == id) {
            existing.status = SubagentStatus::Running;
            if !label.is_empty() {
                existing.label = label;
            }
            if !subagent_type.is_empty() {
                existing.subagent_type = subagent_type;
            }
            if parent_id.is_some() {
                existing.parent_id = parent_id;
            }
            existing.backgrounded |= backgrounded;
            self.status = Status::Working;
            return;
        }
        self.subagents.push(Subagent {
            id,
            label,
            subagent_type,
            parent_id,
            status: SubagentStatus::Running,
            started_at_ms: crate::usage::now_ms(),
            backgrounded,
        });
        self.status = Status::Working;
    }

    fn finish_subagent(&mut self, id: &str, failed: bool) {
        if let Some(s) = self.subagents.iter_mut().find(|s| s.id == id)
            && s.status == SubagentStatus::Running
        {
            s.status = if failed { SubagentStatus::Failed } else { SubagentStatus::Completed };
        }
    }

    fn finish_running_subagents(&mut self, failed: bool) {
        for s in &mut self.subagents {
            if s.status == SubagentStatus::Running {
                s.status = if failed { SubagentStatus::Failed } else { SubagentStatus::Completed };
            }
        }
    }

    fn finish_foreground_subagents(&mut self, failed: bool) {
        for s in &mut self.subagents {
            if s.status == SubagentStatus::Running && !s.backgrounded {
                s.status = if failed { SubagentStatus::Failed } else { SubagentStatus::Completed };
            }
        }
    }

    /// User interrupt / cancel: remaining running subagents stop.
    pub fn cancel_running_subagents(&mut self) {
        self.finish_running_subagents(true);
        self.turn_open = false;
    }

    #[cfg(test)]
    pub fn running_subagents(&self) -> impl Iterator<Item = &Subagent> {
        self.subagents.iter().filter(|s| s.status == SubagentStatus::Running)
    }

    #[cfg(test)]
    pub fn running_subagent_count(&self) -> usize {
        self.running_subagents().count()
    }

    /// Keep streamed text that never got its final message (interrupt, crash).
    fn flush_streaming(&mut self) {
        if !self.streaming.trim().is_empty() {
            self.items.push(Item::Assistant(std::mem::take(&mut self.streaming)));
        } else {
            self.streaming.clear();
        }
    }

    pub fn resolve_approval(&mut self, request_id: &str, allowed: bool) {
        for item in self.items.iter_mut() {
            if let Item::Approval { request_id: rid, state, .. } = item
                && rid == request_id
            {
                *state = if allowed { ApprovalState::Allowed } else { ApprovalState::Denied };
            }
        }
        if !self.items.iter().any(|i| matches!(i, Item::Approval { state: ApprovalState::Pending, .. }))
            && self.status == Status::WaitingApproval
        {
            self.status = Status::Working;
        }
    }
}

/// One-line, human readable description of a tool input.
pub fn summarize_input(name: &str, input: &Value) -> String {
    if let Some(summary) = agentdeck_core::browser_summary(name, input).or_else(|| agentdeck_core::agents_summary(name, input)) {
        return one_line(&summary, 140);
    }
    let pick = |keys: &[&str]| {
        keys.iter().find_map(|k| input.get(*k).and_then(Value::as_str)).map(str::to_owned)
    };
    let text = pick(&["command", "file_path", "path", "pattern", "url", "query", "description"])
        .or_else(|| input.as_str().map(str::to_owned))
        .unwrap_or_else(|| {
            let raw = input.to_string();
            if raw == "null" || raw == "{}" { name.to_owned() } else { raw }
        });
    one_line(&text, 140)
}

/// Lines added / removed by an edit tool call (common leading and trailing lines ignored).
pub fn edit_delta(name: &str, input: &Value) -> Option<(u32, u32)> {
    let name = name.to_lowercase();
    let pair = |old: &str, new: &str| -> (u32, u32) {
        let (o, n): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
        let head = o.iter().zip(&n).take_while(|(a, b)| a == b).count();
        let tail = o[head..].iter().rev().zip(n[head..].iter().rev()).take_while(|(a, b)| a == b).count();
        ((n.len() - head - tail) as u32, (o.len() - head - tail) as u32)
    };
    let get = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    if name.contains("multiedit") {
        let edits = input.get("edits")?.as_array()?;
        return Some(edits.iter().fold((0, 0), |acc, e| {
            let (a, d) = pair(&get(e, "old_string").unwrap_or_default(), &get(e, "new_string").unwrap_or_default());
            (acc.0 + a, acc.1 + d)
        }));
    }
    if name.contains("edit") && !name.contains("notebook") {
        let new = get(input, "new_string")?;
        return Some(pair(&get(input, "old_string").unwrap_or_default(), &new));
    }
    if name == "write" {
        return Some((get(input, "content")?.lines().count() as u32, 0));
    }
    None
}

pub const MAX_TOOL_OUTPUT_CHARS: usize = 4000;

pub fn visible_tool_output(full: &str, show_all: bool) -> (String, bool) {
    if show_all || full.chars().count() <= MAX_TOOL_OUTPUT_CHARS {
        (full.to_string(), false)
    } else {
        (full.chars().take(MAX_TOOL_OUTPUT_CHARS).collect(), true)
    }
}

/// Error codes that say a turn failed without saying why.
fn is_generic_error(message: &str) -> bool {
    matches!(message.trim(), "error_during_execution" | "turn failed") || message.starts_with("agent exited with code ")
}

fn without_transport(message: &str) -> &str {
    let m = message.trim();
    m.strip_prefix("claude stderr:").or_else(|| m.strip_prefix("codex stderr:")).unwrap_or(m).trim()
}

/// Whether `readable_error` says `message` in its own words.
pub fn is_reworded(message: &str) -> bool {
    readable_error(message) != without_transport(message)
}

/// Error text for the user: no transport prefix, and plain words for the known codes.
pub fn readable_error(message: &str) -> String {
    let m = without_transport(message);
    if m.starts_with("No conversation found with session ID") {
        return t("Conversation introuvable sur ce Mac. Démarre une nouvelle conversation pour continuer.", "This chat was not found on this Mac. Start a new chat to continue.").into();
    }
    if let Some(code) = m.strip_prefix("agent exited with code ") {
        return tr!("L'agent s'est arrêté (code {code}). Renvoie ton message pour le relancer.", "The agent stopped (code {code}). Send your message again to restart it.");
    }
    match m {
        "error_during_execution" | "turn failed" => t("L'agent a rencontré une erreur. Renvoie ton message pour réessayer.", "The agent ran into an error. Send your message again to retry.").into(),
        "error_max_turns" => t("L'agent a atteint son nombre maximal d'étapes. Envoie un message pour qu'il continue.", "The agent reached its maximum number of steps. Send a message so it keeps going.").into(),
        _ => m.to_string(),
    }
}

pub fn one_line(text: &str, max: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > max {
        let cut: String = flat.chars().take(max).collect();
        format!("{cut}…")
    } else {
        flat
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_from_drops_the_edited_turn_and_later_items() {
        let mut t = Transcript::default();
        t.push_user("keep".into());
        t.apply(AgentEvent::AssistantMessage { text: "kept reply".into() });
        t.push_user("edit me\nsecond line".into());
        t.apply(AgentEvent::AssistantMessage { text: "later".into() });
        t.streaming = "partial".into();
        t.truncate_from(2);
        assert_eq!(t.items.len(), 2);
        match &t.items[0] {
            Item::User(text) => assert_eq!(text, "keep"),
            other => panic!("expected kept user turn, got {other:?}"),
        }
        assert!(t.streaming.is_empty());
        assert_eq!(t.status, Status::Idle);
    }

    #[test]
    fn edit_delta_ignores_unchanged_lines() {
        let input = serde_json::json!({"old_string": "a\nb\nc", "new_string": "a\nB\nB2\nc"});
        assert_eq!(edit_delta("Edit", &input), Some((2, 1)));
        assert_eq!(edit_delta("Read", &input), None);
    }

    #[test]
    fn final_message_replaces_stream() {
        let mut t = Transcript::default();
        t.apply(AgentEvent::TextDelta { text: "po".into() });
        t.apply(AgentEvent::TextDelta { text: "ng".into() });
        t.apply(AgentEvent::AssistantMessage { text: "pong".into() });
        assert!(t.streaming.is_empty());
        assert_eq!(t.items.len(), 1);
    }

    #[test]
    fn subagent_running_count_tracks_start_progress_and_finish() {
        let mut t = Transcript::default();
        t.apply(AgentEvent::TurnStarted);
        t.apply(AgentEvent::SubagentStarted {
            id: "a".into(),
            label: "Scan".into(),
            subagent_type: "Explore".into(),
            parent_id: None,
            backgrounded: false,
        });
        t.apply(AgentEvent::SubagentStarted {
            id: "b".into(),
            label: "Tests".into(),
            subagent_type: "Task".into(),
            parent_id: None,
            backgrounded: false,
        });
        assert_eq!(t.running_subagent_count(), 2);
        t.apply(AgentEvent::SubagentProgress { id: "a".into() });
        assert_eq!(t.running_subagent_count(), 2);
        t.apply(AgentEvent::SubagentFinished { id: "a".into(), failed: false });
        assert_eq!(t.running_subagent_count(), 1);
        t.apply(AgentEvent::ToolResult { id: "b".into(), output: "nope".into(), is_error: true });
        assert_eq!(t.running_subagent_count(), 0);
        assert_eq!(t.subagents[1].status, SubagentStatus::Failed);
        t.apply(AgentEvent::SubagentStarted {
            id: "c".into(),
            label: " leftover".into(),
            subagent_type: String::new(),
            parent_id: None,
            backgrounded: false,
        });
        t.apply(AgentEvent::TurnCompleted { is_error: false, error: None });
        assert_eq!(t.running_subagent_count(), 0);
        t.apply(AgentEvent::SubagentStarted {
            id: "d".into(),
            label: "cancel me".into(),
            subagent_type: String::new(),
            parent_id: None,
            backgrounded: false,
        });
        t.cancel_running_subagents();
        assert_eq!(t.running_subagent_count(), 0);
        assert_eq!(t.subagents.iter().find(|s| s.id == "d").unwrap().status, SubagentStatus::Failed);
    }

    #[test]
    fn background_subagent_survives_tool_result_and_turn_end() {
        let mut t = Transcript::default();
        t.apply(AgentEvent::TurnStarted);
        t.apply(AgentEvent::SubagentStarted {
            id: "bg".into(),
            label: "Scan api".into(),
            subagent_type: "Explore".into(),
            parent_id: None,
            backgrounded: true,
        });
        t.apply(AgentEvent::ToolResult {
            id: "bg".into(),
            output: "Async agent launched".into(),
            is_error: false,
        });
        assert_eq!(t.running_subagent_count(), 1);
        t.apply(AgentEvent::TurnCompleted { is_error: false, error: None });
        assert_eq!(t.running_subagent_count(), 1);
        assert_eq!(t.status, Status::Working);
        t.apply(AgentEvent::SubagentFinished { id: "bg".into(), failed: false });
        assert_eq!(t.running_subagent_count(), 0);
        assert_eq!(t.status, Status::Idle);
        t.apply(AgentEvent::SubagentStarted {
            id: "bg2".into(),
            label: "Write tests".into(),
            subagent_type: "Explore".into(),
            parent_id: None,
            backgrounded: true,
        });
        t.cancel_running_subagents();
        assert_eq!(t.running_subagent_count(), 0);
    }

    #[test]
    fn prepend_history_keeps_live_tail() {
        let mut t = Transcript::default();
        t.push_user("live follow-up".into());
        t.prepend_history(vec![
            TranscriptEntry::User("hello".into()),
            TranscriptEntry::Assistant("hi".into()),
        ]);
        assert_eq!(t.items.len(), 3);
        assert!(matches!(&t.items[0], Item::User(s) if s == "hello"));
        assert!(matches!(&t.items[1], Item::Assistant(s) if s == "hi"));
        assert!(matches!(&t.items[2], Item::User(s) if s == "live follow-up"));
    }

    #[test]
    fn starting_becomes_idle_on_session_or_handshake() {
        let mut t = Transcript::default();
        t.status = Status::Starting;
        t.apply(AgentEvent::AvailableModels { models: vec![] });
        assert_eq!(t.status, Status::Idle);

        t.status = Status::Starting;
        t.apply(AgentEvent::SessionStarted { session_id: "s1".into(), model: None });
        assert_eq!(t.status, Status::Idle);
        assert_eq!(t.session_id.as_deref(), Some("s1"));
    }

    #[test]
    fn merge_bash_runs_after_cli_history() {
        let history = vec![
            Item::User("hello".into()),
            Item::Assistant("hi".into()),
            Item::User("again".into()),
        ];
        let run = BashRun {
            id: "b1".into(),
            command: "pwd".into(),
            stdout: "/proj\n".into(),
            stderr: String::new(),
            started_at_ms: 1,
            duration_ms: 2,
            status: BashStatus::Exited { code: 0 },
            after_cli_items: 2,
        };
        let merged = merge_bash_runs(history, vec![run]);
        assert_eq!(merged.len(), 4);
        assert!(matches!(&merged[2], Item::Bash(r) if r.command == "pwd" && r.after_cli_items == 2));
        assert!(matches!(&merged[3], Item::User(s) if s == "again"));
    }

    #[test]
    fn tool_output_appends_then_result_replaces() {
        let mut t = Transcript::default();
        t.apply(AgentEvent::ToolCall {
            id: "c1".into(),
            name: "commandExecution".into(),
            input: serde_json::json!({"command": "echo"}),
        });
        t.apply(AgentEvent::ToolOutput { id: "c1".into(), chunk: "LIVE1\n".into() });
        t.apply(AgentEvent::ToolOutput { id: "c1".into(), chunk: "LIVE2\n".into() });
        match &t.items[0] {
            Item::Tool { output, state, .. } => {
                assert_eq!(output.as_deref(), Some("LIVE1\nLIVE2\n"));
                assert_eq!(*state, ToolState::Running);
            }
            other => panic!("expected tool, got {other:?}"),
        }
        t.apply(AgentEvent::ToolResult {
            id: "c1".into(),
            output: "LIVE1\nLIVE2\nLIVE3\n".into(),
            is_error: false,
        });
        match &t.items[0] {
            Item::Tool { output, state, .. } => {
                assert_eq!(output.as_deref(), Some("LIVE1\nLIVE2\nLIVE3\n"));
                assert_eq!(*state, ToolState::Ok);
            }
            other => panic!("expected tool, got {other:?}"),
        }
    }

    #[test]
    fn visible_tool_output_truncates_until_show_all() {
        let (visible, voir_tout) = visible_tool_output("hello", false);
        assert_eq!(visible, "hello");
        assert!(!voir_tout);

        let long: String = "a".repeat(MAX_TOOL_OUTPUT_CHARS + 10);
        let (visible, voir_tout) = visible_tool_output(&long, false);
        assert_eq!(visible.chars().count(), MAX_TOOL_OUTPUT_CHARS);
        assert_eq!(visible, "a".repeat(MAX_TOOL_OUTPUT_CHARS));
        assert!(voir_tout);

        let (visible, voir_tout) = visible_tool_output(&long, true);
        assert_eq!(visible, long);
        assert!(!voir_tout);
    }

    #[test]
    fn push_bash_does_not_mark_working() {
        let mut t = Transcript::default();
        t.status = Status::Idle;
        t.push_bash(BashRun {
            id: "b1".into(),
            command: "pwd".into(),
            stdout: String::new(),
            stderr: String::new(),
            started_at_ms: 1,
            duration_ms: 0,
            status: BashStatus::Running,
            after_cli_items: 0,
        });
        assert_eq!(t.status, Status::Idle);
        assert!(matches!(&t.items[0], Item::Bash(_)));
    }

    #[test]
    fn transcript_tracks_context_usage_and_percent_thresholds() {
        let mut t = Transcript::default();
        assert!(t.context.is_none());
        t.apply(AgentEvent::ContextUsage(ContextUsage { used_tokens: 42_457, context_window: 1_000_000 }));
        let c = t.context.expect("context recorded");
        assert_eq!(c.used_tokens, 42_457);
        assert_eq!(c.percent(), 4);
        // latest report wins
        t.apply(AgentEvent::ContextUsage(ContextUsage { used_tokens: 150_000, context_window: 200_000 }));
        assert_eq!(t.context.unwrap().percent(), 75);
        // clamp to 100
        assert_eq!(ContextUsage { used_tokens: 500_000, context_window: 200_000 }.percent(), 100);
        assert_eq!(ContextUsage { used_tokens: 0, context_window: 200_000 }.percent(), 0);
        // window 0 falls back to 200k
        let fallback = ContextUsage { used_tokens: 180_000, context_window: 0 };
        assert_eq!(fallback.window(), 200_000);
        assert_eq!(fallback.percent(), 90);
        // a new session starts without context
        assert!(Transcript::default().context.is_none());
    }

    #[test]
    fn one_failure_shows_one_error() {
        let mut t = Transcript::default();
        t.apply(AgentEvent::Error { message: "claude stderr: rate limited".into() });
        t.apply(AgentEvent::TurnCompleted { is_error: true, error: Some("error_during_execution".into()) });
        t.apply(AgentEvent::Exited { code: Some(1) });
        let errors: Vec<_> = t.items.iter().filter_map(|i| match i { Item::Error(e) => Some(e.as_str()), _ => None }).collect();
        assert_eq!(errors, ["claude stderr: rate limited"]);
        assert_eq!(readable_error(errors[0]), "rate limited");

        // The explanation wins when it comes after the bare code; distinct errors are all kept.
        let mut t = Transcript::default();
        t.apply(AgentEvent::TurnCompleted { is_error: true, error: None });
        t.apply(AgentEvent::Error { message: "disk full".into() });
        t.apply(AgentEvent::Error { message: "network down".into() });
        assert_eq!(t.items.iter().filter(|i| matches!(i, Item::Error(_))).count(), 2);
    }

    #[test]
    fn warning_during_a_turn_does_not_leave_it_failed() {
        let mut t = Transcript::default();
        t.apply(AgentEvent::TurnStarted);
        t.apply(AgentEvent::Error { message: "claude stderr: slow network".into() });
        assert_eq!(t.status, Status::Error);
        t.apply(AgentEvent::AssistantMessage { text: "still here".into() });
        assert_eq!(t.status, Status::Working);
    }

    #[test]
    fn a_request_shows_what_would_run() {
        let ask = |tool: &str, description: &str, input: Value| {
            what_runs(&ApprovalRequest { request_id: "r".into(), tool: tool.into(), description: description.into(), input })
        };
        let json = serde_json::json!({"command": "rm -rf x"});
        assert_eq!(ask("Bash", "List files", json.clone()), ("rm -rf x".into(), Some("List files".into())));
        assert_eq!(ask("Bash", "Bash: rm -rf x", json.clone()), ("rm -rf x".into(), None));
        assert_eq!(ask("Bash", "rm -rf x", json), ("rm -rf x".into(), None));
        let short = serde_json::json!({"command": "ls"});
        assert_eq!(ask("Bash", "Count false positives", short), ("ls".into(), Some("Count false positives".into())));
        assert_eq!(ask("fileChange", "file changes", serde_json::json!({})), ("file changes".into(), None));
    }
}
