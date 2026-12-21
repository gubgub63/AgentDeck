//! Live activity of a chat: what the agent is doing right now.
//!
//! Pure data: maps transcript status, the in-flight tool, streaming text and
//! subagents onto one [`Phase`] plus a short label. Nothing here touches GPUI.

use crate::messages::tool_icon;
use crate::session::{self, ApprovalState, Item, Status, Subagent, SubagentStatus, ToolState, Transcript};

/// What the agent is doing, at a glance. One colour and one animation per phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// Turn in flight, nothing streamed and no tool running yet.
    Thinking,
    /// Reading, searching or fetching.
    Reading,
    /// Editing or writing files.
    Coding,
    /// A command, a subagent or any other tool.
    Running,
    /// Streaming its reply.
    Writing,
    /// Blocked on the user (approval).
    Waiting,
    /// Turn finished with a reply.
    Done,
    /// Turn or session failed.
    Error,
}

impl Phase {
    /// The agent is busy: the indicator animates.
    pub fn is_live(self) -> bool {
        !matches!(self, Phase::Waiting | Phase::Done | Phase::Error)
    }
}

/// One status line: phase, human label and an optional technical detail
/// (command, pattern, error text) shown in mono beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Activity {
    pub phase: Phase,
    pub label: String,
    pub detail: Option<String>,
}

const DETAIL_MAX: usize = 90;

/// Full status of the chat, including the resting states (waiting, done, error).
/// `None` when there is nothing worth showing (empty, starting idle, canceled turn).
pub fn activity(status: Status, items: &[Item], streaming: &str, subagents: &[Subagent]) -> Option<Activity> {
    if let Some(label) = live_activity_label(status, items, streaming, subagents) {
        let (phase, detail) = match running_tool(items) {
            Some((name, summary)) => (tool_phase(name), tool_detail(name, summary)),
            None if subagents.iter().any(|s| s.status == SubagentStatus::Running) => (Phase::Running, None),
            None if !streaming.trim().is_empty() => (Phase::Writing, None),
            None => (Phase::Thinking, None),
        };
        return Some(Activity { phase, label, detail });
    }
    match status {
        Status::WaitingApproval => Some(Activity {
            phase: Phase::Waiting,
            label: "Waiting for your approval".into(),
            detail: pending_approval_tool(items),
        }),
        Status::Error => Some(error_activity(items)),
        Status::Exited if matches!(last_turn_item(items), Some(Item::Error(_))) => Some(error_activity(items)),
        Status::Idle if matches!(last_turn_item(items), Some(Item::Assistant(_))) => {
            Some(Activity { phase: Phase::Done, label: "Done".into(), detail: None })
        }
        _ => None,
    }
}

/// Same derivation, from a transcript.
pub fn activity_for(transcript: &Transcript) -> Option<Activity> {
    activity(transcript.status, &transcript.items, &transcript.streaming, &transcript.subagents)
}

fn error_activity(items: &[Item]) -> Activity {
    let detail = items.iter().rev().find_map(|i| match i {
        Item::Error(msg) => Some(session::one_line(msg, DETAIL_MAX)),
        _ => None,
    });
    Activity { phase: Phase::Error, label: "Stopped on an error".into(), detail }
}

/// Last item of the conversation that belongs to the agent turn (local `!` runs
/// and notices are the user's own and do not end a turn).
fn last_turn_item(items: &[Item]) -> Option<&Item> {
    items.iter().rev().find(|i| !matches!(i, Item::Bash(_) | Item::SystemNotice(_)))
}

fn pending_approval_tool(items: &[Item]) -> Option<String> {
    items.iter().rev().find_map(|i| match i {
        Item::Approval { tool, state: ApprovalState::Pending, .. } if !tool.trim().is_empty() => {
            Some(tool.trim().to_string())
        }
        _ => None,
    })
}

fn is_agent_tool(name: &str) -> bool {
    let n = name.to_lowercase();
    n.contains("agent") || n == "task" || n.contains("subagent")
}

pub(crate) fn tool_phase(name: &str) -> Phase {
    if is_agent_tool(name) {
        return Phase::Running;
    }
    match tool_icon(name) {
        "file-text" | "search" | "globe" => Phase::Reading,
        "file-pen" => Phase::Coding,
        _ => Phase::Running,
    }
}

/// Mono detail for tools whose label does not already name the target.
fn tool_detail(name: &str, summary: &str) -> Option<String> {
    if is_agent_tool(name) || matches!(tool_icon(name), "file-text" | "file-pen") {
        return None;
    }
    let s = session::one_line(summary, DETAIL_MAX);
    (!s.is_empty()).then_some(s)
}

/// Compact label for what the chat is doing, or `None` when the turn is idle.
pub fn live_activity_label(
    status: Status,
    items: &[Item],
    streaming: &str,
    subagents: &[Subagent],
) -> Option<String> {
    let running_sub = subagents.iter().any(|s| s.status == SubagentStatus::Running);
    let live = matches!(status, Status::Starting | Status::Working) || running_sub;
    if !live {
        return None;
    }
    if let Some((name, summary)) = running_tool(items) {
        return Some(tool_activity_label(name, summary));
    }
    if running_sub {
        return Some("Running agent…".into());
    }
    if !streaming.trim().is_empty() {
        return Some("Writing…".into());
    }
    Some("Thinking…".into())
}

/// Master live row: idle / listening -> `None`; thinking, writing or a tool -> a label.
pub fn master_live_activity_label(thinking: bool, writing: bool, tool: Option<&str>) -> Option<String> {
    master_live_activity(thinking, writing, tool).map(|a| a.label)
}

/// Same derivation as [`master_live_activity_label`], as a full activity row.
pub fn master_live_activity(thinking: bool, writing: bool, tool: Option<&str>) -> Option<Activity> {
    if let Some(name) = tool.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(Activity {
            phase: tool_phase(name),
            label: tool_activity_label(name, ""),
            detail: None,
        });
    }
    if writing {
        return Some(Activity { phase: Phase::Writing, label: "Writing…".into(), detail: None });
    }
    if thinking {
        return Some(Activity { phase: Phase::Thinking, label: "Thinking…".into(), detail: None });
    }
    None
}

fn running_tool(items: &[Item]) -> Option<(&str, &str)> {
    items.iter().rev().find_map(|item| match item {
        Item::Tool { name, summary, state: ToolState::Running, .. } => Some((name.as_str(), summary.as_str())),
        _ => None,
    })
}

fn tool_activity_label(name: &str, summary: &str) -> String {
    if is_agent_tool(name) {
        return "Running agent…".into();
    }
    match tool_icon(name) {
        "file-text" => with_target("Reading", summary),
        "file-pen" => with_target("Editing", summary),
        "terminal" => "Running command…".into(),
        "search" => "Searching…".into(),
        _ => {
            let title = name.trim();
            if title.is_empty() {
                "Working…".into()
            } else {
                format!("{title}…")
            }
        }
    }
}

fn with_target(verb: &str, summary: &str) -> String {
    let target = file_target(summary);
    if target.is_empty() {
        format!("{verb}…")
    } else {
        format!("{verb} {target}…")
    }
}

fn file_target(summary: &str) -> String {
    let s = summary.trim();
    if s.is_empty() {
        return String::new();
    }
    if !s.contains(' ') {
        s.rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or(s).to_string()
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Subagent, SubagentStatus};

    fn tool(name: &str, summary: &str, state: ToolState) -> Item {
        Item::Tool {
            id: "t1".into(),
            name: name.into(),
            summary: summary.into(),
            state,
            output: None,
            delta: None,
        }
    }

    fn sub(status: SubagentStatus) -> Subagent {
        Subagent {
            id: "a1".into(),
            label: "explore".into(),
            subagent_type: "explore".into(),
            parent_id: None,
            status,
            started_at_ms: 1,
            backgrounded: false,
        }
    }

    #[test]
    fn idle_and_finished_turns_have_no_label() {
        assert_eq!(live_activity_label(Status::Idle, &[], "", &[]), None);
        assert_eq!(live_activity_label(Status::Empty, &[], "", &[]), None);
        assert_eq!(live_activity_label(Status::Error, &[], "", &[]), None);
        assert_eq!(live_activity_label(Status::Exited, &[], "", &[]), None);
        assert_eq!(live_activity_label(Status::WaitingApproval, &[], "", &[]), None);
        let done = [tool("Read", "src/lib.rs", ToolState::Ok)];
        assert_eq!(live_activity_label(Status::Idle, &done, "", &[]), None);
        assert_eq!(
            live_activity_label(Status::Idle, &[], "", &[sub(SubagentStatus::Completed)]),
            None
        );
    }

    #[test]
    fn waiting_or_thinking_is_thinking() {
        assert_eq!(
            live_activity_label(Status::Starting, &[], "", &[]).as_deref(),
            Some("Thinking…")
        );
        assert_eq!(
            live_activity_label(Status::Working, &[Item::User("go".into())], "", &[]).as_deref(),
            Some("Thinking…")
        );
        assert_eq!(
            live_activity_label(Status::Working, &[], "   ", &[]).as_deref(),
            Some("Thinking…")
        );
    }

    #[test]
    fn streaming_assistant_text_is_writing() {
        assert_eq!(
            live_activity_label(Status::Working, &[Item::User("go".into())], "Hello", &[]).as_deref(),
            Some("Writing…")
        );
    }

    #[test]
    fn running_tools_get_human_labels() {
        assert_eq!(
            live_activity_label(
                Status::Working,
                &[tool("Read", "crates/app/src/lib.rs", ToolState::Running)],
                "",
                &[],
            )
            .as_deref(),
            Some("Reading lib.rs…")
        );
        assert_eq!(
            live_activity_label(
                Status::Working,
                &[tool("Edit", "src/main.rs", ToolState::Running)],
                "ignored while a tool runs",
                &[],
            )
            .as_deref(),
            Some("Editing main.rs…")
        );
        assert_eq!(
            live_activity_label(
                Status::Working,
                &[tool("Bash", "cargo test", ToolState::Running)],
                "",
                &[],
            )
            .as_deref(),
            Some("Running command…")
        );
        assert_eq!(
            live_activity_label(
                Status::Working,
                &[tool("Grep", "live_activity", ToolState::Running)],
                "",
                &[],
            )
            .as_deref(),
            Some("Searching…")
        );
        assert_eq!(
            live_activity_label(
                Status::Working,
                &[tool("Agent", "explore the repo", ToolState::Running)],
                "",
                &[],
            )
            .as_deref(),
            Some("Running agent…")
        );
        assert_eq!(
            live_activity_label(Status::Working, &[tool("Read", "", ToolState::Running)], "", &[])
                .as_deref(),
            Some("Reading…")
        );
    }

    #[test]
    fn running_subagent_is_running_agent() {
        assert_eq!(
            live_activity_label(Status::Working, &[], "", &[sub(SubagentStatus::Running)]).as_deref(),
            Some("Running agent…")
        );
        // Parent turn can finish while a background subagent is still going.
        assert_eq!(
            live_activity_label(Status::Idle, &[], "", &[sub(SubagentStatus::Running)]).as_deref(),
            Some("Running agent…")
        );
        assert_eq!(
            live_activity_label(
                Status::Idle,
                &[],
                "",
                &[sub(SubagentStatus::Completed), sub(SubagentStatus::Running)],
            )
            .as_deref(),
            Some("Running agent…")
        );
    }

    #[test]
    fn master_idle_has_no_activity_label() {
        assert_eq!(master_live_activity_label(false, false, None), None);
        assert_eq!(master_live_activity_label(false, false, Some("")), None);
        assert_eq!(master_live_activity_label(false, false, Some("   ")), None);
        assert_eq!(master_live_activity(false, false, None), None);
    }

    #[test]
    fn master_thinking_writing_and_tools_have_labels() {
        assert_eq!(master_live_activity_label(true, false, None).as_deref(), Some("Thinking…"));
        assert_eq!(master_live_activity_label(false, true, None).as_deref(), Some("Writing…"));
        assert_eq!(master_live_activity_label(true, true, None).as_deref(), Some("Writing…"));
        let reading = master_live_activity_label(true, false, Some("Read")).unwrap();
        assert!(!reading.is_empty());
        assert_eq!(reading, "Reading…");
        let working = master_live_activity_label(false, false, Some("Bash")).unwrap();
        assert!(!working.is_empty());
        assert_eq!(master_live_activity(true, false, None).unwrap().phase, Phase::Thinking);
        assert_eq!(master_live_activity(false, true, None).unwrap().phase, Phase::Writing);
        assert_eq!(master_live_activity(true, false, Some("Read")).unwrap().phase, Phase::Reading);
        assert_eq!(master_live_activity(false, false, Some("Bash")).unwrap().phase, Phase::Running);
    }

    fn phase(status: Status, items: &[Item], streaming: &str, subs: &[Subagent]) -> Option<Phase> {
        activity(status, items, streaming, subs).map(|a| a.phase)
    }

    #[test]
    fn live_phases_follow_the_label_derivation() {
        let user = Item::User("go".into());
        assert_eq!(phase(Status::Starting, &[], "", &[]), Some(Phase::Thinking));
        assert_eq!(phase(Status::Working, &[user.clone()], "", &[]), Some(Phase::Thinking));
        assert_eq!(phase(Status::Working, &[user.clone()], "Hello", &[]), Some(Phase::Writing));
        let read = [tool("Read", "src/lib.rs", ToolState::Running)];
        assert_eq!(phase(Status::Working, &read, "", &[]), Some(Phase::Reading));
        let grep = [tool("Grep", "fn main", ToolState::Running)];
        assert_eq!(phase(Status::Working, &grep, "", &[]), Some(Phase::Reading));
        let edit = [tool("Edit", "src/main.rs", ToolState::Running)];
        assert_eq!(phase(Status::Working, &edit, "text", &[]), Some(Phase::Coding));
        let bash = [tool("Bash", "cargo test", ToolState::Running)];
        assert_eq!(phase(Status::Working, &bash, "", &[]), Some(Phase::Running));
        let agent = [tool("Agent", "explore", ToolState::Running)];
        assert_eq!(phase(Status::Working, &agent, "", &[]), Some(Phase::Running));
        assert_eq!(phase(Status::Idle, &[], "", &[sub(SubagentStatus::Running)]), Some(Phase::Running));
        for p in [Phase::Thinking, Phase::Reading, Phase::Coding, Phase::Running, Phase::Writing] {
            assert!(p.is_live(), "{p:?}");
        }
    }

    #[test]
    fn running_tool_detail_names_the_command_but_not_files() {
        let bash = [tool("Bash", "cargo  test\n -p app", ToolState::Running)];
        let a = activity(Status::Working, &bash, "", &[]).unwrap();
        assert_eq!(a.label, "Running command…");
        assert_eq!(a.detail.as_deref(), Some("cargo test -p app"));
        let read = [tool("Read", "src/lib.rs", ToolState::Running)];
        assert_eq!(activity(Status::Working, &read, "", &[]).unwrap().detail, None);
    }

    #[test]
    fn resting_phases_waiting_done_error() {
        let approval = Item::Approval {
            request_id: "r1".into(),
            tool: "Bash".into(),
            description: "rm -rf target".into(),
            state: ApprovalState::Pending,
        };
        let a = activity(Status::WaitingApproval, &[Item::User("go".into()), approval], "", &[]).unwrap();
        assert_eq!(a.phase, Phase::Waiting);
        assert_eq!(a.detail.as_deref(), Some("Bash"));
        assert!(!a.phase.is_live());

        let replied = [Item::User("go".into()), Item::Assistant("ok".into())];
        assert_eq!(phase(Status::Idle, &replied, "", &[]), Some(Phase::Done));
        // A notice or a local `!` run after the reply does not hide "done".
        let mut noticed = replied.to_vec();
        noticed.push(Item::SystemNotice("model switched".into()));
        assert_eq!(phase(Status::Idle, &noticed, "", &[]), Some(Phase::Done));
        // Canceled turn (ends on a tool) and fresh session: nothing to show.
        let canceled = [Item::User("go".into()), tool("Read", "a.rs", ToolState::Ok)];
        assert_eq!(phase(Status::Idle, &canceled, "", &[]), None);
        assert_eq!(phase(Status::Idle, &[], "", &[]), None);
        assert_eq!(phase(Status::Empty, &[], "", &[]), None);

        let failed = [Item::User("go".into()), Item::Error("rate   limited".into())];
        let e = activity(Status::Error, &failed, "", &[]).unwrap();
        assert_eq!(e.phase, Phase::Error);
        assert_eq!(e.detail.as_deref(), Some("rate limited"));
        assert_eq!(phase(Status::Exited, &failed, "", &[]), Some(Phase::Error));
        assert_eq!(phase(Status::Exited, &replied, "", &[]), None);
    }
}
