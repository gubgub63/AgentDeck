//! Running-agent aggregation for Mission Control, the sidebar badge, and the chat strip.
//!
//! Pure data: sessions and Claude subagents in, a live list out.

use crate::attention::{AttentionState, SessionAttention};
use crate::session::{Subagent, SubagentStatus};

/// One live row: a working session, or a subagent inside a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningEntry {
    pub pane: usize,
    pub project_name: String,
    pub parent_title: String,
    pub id: String,
    pub label: String,
    pub subagent_type: String,
    /// `true` for the parent session itself; `false` for a Claude subagent.
    pub is_session: bool,
    pub started_at_ms: i64,
    pub status: SubagentStatus,
}

/// Sidebar Mission Control row: live running count and needs-attention count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MissionNav {
    pub running: usize,
    pub attention: usize,
}

impl MissionNav {
    pub fn badge(self) -> Option<usize> {
        let n = self.running + self.attention;
        (n > 0).then_some(n)
    }
}

/// Working sessions plus every running subagent, sessions first then pane order.
pub fn collect_running(
    sessions: &[SessionAttention],
    subagents: &[(usize, String, String, Vec<Subagent>)],
) -> Vec<RunningEntry> {
    let mut out = Vec::new();
    for s in sessions {
        if s.state == AttentionState::Working {
            out.push(RunningEntry {
                pane: s.pane,
                project_name: s.project_name.clone(),
                parent_title: s.title.clone(),
                id: format!("session-{}", s.pane),
                label: s.title.clone(),
                subagent_type: String::new(),
                is_session: true,
                started_at_ms: 0,
                status: SubagentStatus::Running,
            });
        }
    }
    for (pane, project_name, parent_title, agents) in subagents {
        for a in agents
            .iter()
            .filter(|a| a.status == SubagentStatus::Running)
        {
            out.push(RunningEntry {
                pane: *pane,
                project_name: project_name.clone(),
                parent_title: parent_title.clone(),
                id: a.id.clone(),
                label: a.label.clone(),
                subagent_type: a.subagent_type.clone(),
                is_session: false,
                started_at_ms: a.started_at_ms,
                status: a.status,
            });
        }
    }
    out
}

pub fn nav_state(sessions: &[SessionAttention], running: &[RunningEntry]) -> MissionNav {
    MissionNav {
        running: running.len(),
        attention: sessions
            .iter()
            .filter(|s| s.state.needs_attention())
            .count(),
    }
}

pub fn elapsed_label(started_at_ms: i64, now_ms: i64) -> String {
    if started_at_ms <= 0 {
        return String::new();
    }
    let secs = ((now_ms - started_at_ms).max(0) / 1000) as u64;
    if secs < 60 {
        format!("{secs}s")
    } else {
        format!("{}m {:02}s", secs / 60, secs % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attention::AttentionState;

    fn sess(pane: usize, state: AttentionState) -> SessionAttention {
        SessionAttention {
            pane,
            project_key: format!("p{pane}"),
            project_name: format!("P{pane}"),
            title: format!("Session {pane}"),
            snippet: String::new(),
            state,
            request_id: None,
        }
    }

    fn agent(id: &str, label: &str, status: SubagentStatus) -> Subagent {
        Subagent {
            id: id.into(),
            label: label.into(),
            subagent_type: "Explore".into(),
            parent_id: None,
            status,
            started_at_ms: 1_000,
            backgrounded: false,
        }
    }

    #[test]
    fn mission_control_lists_working_sessions_and_concurrent_subagents() {
        let sessions = [
            sess(0, AttentionState::Working),
            sess(1, AttentionState::Idle),
        ];
        let subagents = [(
            0,
            "P0".into(),
            "Session 0".into(),
            vec![
                agent("toolu_1", "Scan api", SubagentStatus::Running),
                agent("toolu_2", "Write tests", SubagentStatus::Running),
                agent("toolu_3", "Done", SubagentStatus::Completed),
            ],
        )];
        let running = collect_running(&sessions, &subagents);
        assert_eq!(
            running.len(),
            3,
            "one working session + two running subagents"
        );
        assert!(running[0].is_session && running[0].pane == 0);
        assert_eq!(running[1].id, "toolu_1");
        assert_eq!(running[1].label, "Scan api");
        assert_eq!(running[1].parent_title, "Session 0");
        assert_eq!(running[2].id, "toolu_2");
        assert!(!running.iter().any(|r| r.id == "toolu_3"));
        let nav = nav_state(&sessions, &running);
        assert_eq!(nav.running, 3);
        assert_eq!(nav.attention, 0);
        assert_eq!(nav.badge(), Some(3));
    }

    #[test]
    fn sidebar_mission_nav_counts_running_and_attention() {
        let sessions = [
            sess(0, AttentionState::Working),
            sess(1, AttentionState::NeedsApproval),
            sess(2, AttentionState::DoneUnread),
        ];
        let running = collect_running(&sessions, &[]);
        let nav = nav_state(&sessions, &running);
        assert_eq!(nav.running, 1);
        assert_eq!(nav.attention, 2);
        assert_eq!(nav.badge(), Some(3));
        let idle = [sess(0, AttentionState::Idle)];
        let nav = nav_state(&idle, &collect_running(&idle, &[]));
        assert_eq!(
            nav,
            MissionNav {
                running: 0,
                attention: 0
            }
        );
        assert_eq!(nav.badge(), None);
    }

    #[test]
    fn elapsed_label_formats_seconds_and_minutes() {
        assert_eq!(elapsed_label(0, 5_000), "");
        assert_eq!(elapsed_label(1_000, 4_000), "3s");
        assert_eq!(elapsed_label(1_000, 62_000), "1m 01s");
    }
}
