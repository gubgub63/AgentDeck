//! Live activity label for the row under a running chat turn.
//!
//! Pure data: maps transcript status, the in-flight tool, streaming text and
//! subagents onto one muted line. Nothing here touches GPUI.

use crate::messages::tool_icon;
use crate::session::{Item, Status, Subagent, SubagentStatus, ToolState, Transcript};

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
    if let Some(name) = tool.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(tool_activity_label(name, ""));
    }
    if writing {
        return Some("Writing…".into());
    }
    if thinking {
        return Some("Thinking…".into());
    }
    None
}

/// Same derivation, from a transcript.
pub fn live_activity_label_for(transcript: &Transcript) -> Option<String> {
    live_activity_label(
        transcript.status,
        &transcript.items,
        &transcript.streaming,
        &transcript.subagents,
    )
}

fn running_tool(items: &[Item]) -> Option<(&str, &str)> {
    items.iter().rev().find_map(|item| match item {
        Item::Tool { name, summary, state: ToolState::Running, .. } => Some((name.as_str(), summary.as_str())),
        _ => None,
    })
}

fn tool_activity_label(name: &str, summary: &str) -> String {
    let n = name.to_lowercase();
    if n.contains("agent") || n == "task" || n.contains("subagent") {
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
    }
}
