//! Per-session attention, queue order, `⌘J` cycling, and project-level aggregation.
//!
//! Pure data: nothing here touches GPUI, so the rules are unit-tested without a window.

use crate::session::Status;

/// What the user should know about one live session at a glance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AttentionState {
    #[default]
    Idle,
    Working,
    NeedsApproval,
    Error,
    DoneUnread,
}

impl AttentionState {
    /// Queue membership: the user should look at this session.
    pub fn needs_attention(self) -> bool {
        matches!(self, Self::NeedsApproval | Self::Error | Self::DoneUnread)
    }

    /// Higher is more urgent. Queue sort and avatar aggregation share this order:
    /// `NeedsApproval` > `Error` > `DoneUnread` > `Working` > `Idle`.
    pub fn rank(self) -> u8 {
        match self {
            Self::NeedsApproval => 4,
            Self::Error => 3,
            Self::DoneUnread => 2,
            Self::Working => 1,
            Self::Idle => 0,
        }
    }
}

/// Derive the attention state of one live session.
///
/// `done_unread` is set when a turn finishes while the session is unfocused, and
/// cleared when that session receives focus.
pub fn state_of(status: Status, done_unread: bool) -> AttentionState {
    match status {
        Status::WaitingApproval => AttentionState::NeedsApproval,
        Status::Error => AttentionState::Error,
        Status::Working | Status::Starting => AttentionState::Working,
        Status::Idle | Status::Exited | Status::Empty => {
            if done_unread {
                AttentionState::DoneUnread
            } else {
                AttentionState::Idle
            }
        }
    }
}

/// A successful turn becomes unread only when the session is not focused.
pub fn unread_after_turn(focused: bool, is_error: bool) -> bool {
    !focused && !is_error
}

/// Focusing a session always clears `DoneUnread`.
pub fn unread_after_focus() -> bool {
    false
}

/// Snapshot of one pane used by the queue, Mission Control, and avatar aggregation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionAttention {
    pub pane: usize,
    pub project_key: String,
    pub project_name: String,
    pub title: String,
    pub snippet: String,
    pub state: AttentionState,
    pub request_id: Option<String>,
}

impl SessionAttention {
    /// Pending approval id, when this session is waiting on Allow / Deny.
    pub fn pending_request(&self) -> Option<&str> {
        self.request_id.as_deref()
    }
}

/// Sessions that need attention, highest priority first. Ties keep pane order.
pub fn queue(sessions: &[SessionAttention]) -> Vec<SessionAttention> {
    let mut q: Vec<_> = sessions.iter().filter(|s| s.state.needs_attention()).cloned().collect();
    q.sort_by(|a, b| b.state.rank().cmp(&a.state.rank()).then(a.pane.cmp(&b.pane)));
    q
}

/// Next pane needing attention after `current_pane`. Cycles. `None` when the queue is empty.
///
/// If the focused pane is already in the queue, advance to the next item; otherwise
/// jump to the highest-priority item.
pub fn next_attention(sessions: &[SessionAttention], current_pane: usize) -> Option<usize> {
    let q = queue(sessions);
    if q.is_empty() {
        return None;
    }
    if let Some(ix) = q.iter().position(|s| s.pane == current_pane) {
        Some(q[(ix + 1) % q.len()].pane)
    } else {
        Some(q[0].pane)
    }
}

/// Highest-priority state among a project's live sessions. Empty → `Idle`.
pub fn aggregate(states: impl IntoIterator<Item = AttentionState>) -> AttentionState {
    states.into_iter().max_by_key(|s| s.rank()).unwrap_or(AttentionState::Idle)
}

/// Layout pane count needed to show `pane` (0-based). 1, 2 or 4.
pub fn layout_count_for_pane(pane: usize) -> usize {
    if pane >= 2 {
        4
    } else if pane >= 1 {
        2
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sess(pane: usize, state: AttentionState) -> SessionAttention {
        SessionAttention {
            pane,
            project_key: format!("p{pane}"),
            project_name: format!("P{pane}"),
            title: format!("t{pane}"),
            snippet: String::new(),
            state,
            request_id: (state == AttentionState::NeedsApproval).then(|| format!("r{pane}")),
        }
    }

    #[test]
    fn queue_sorts_needs_approval_then_error_then_done_unread() {
        let sessions = [
            sess(0, AttentionState::DoneUnread),
            sess(1, AttentionState::Working),
            sess(2, AttentionState::Error),
            sess(3, AttentionState::NeedsApproval),
        ];
        let q = queue(&sessions);
        assert_eq!(
            q.iter().map(|s| (s.pane, s.state)).collect::<Vec<_>>(),
            vec![
                (3, AttentionState::NeedsApproval),
                (2, AttentionState::Error),
                (0, AttentionState::DoneUnread),
            ]
        );
        assert!(queue(&[sess(0, AttentionState::Idle), sess(1, AttentionState::Working)]).is_empty());
    }

    #[test]
    fn queue_ties_keep_pane_order() {
        let sessions = [
            sess(2, AttentionState::Error),
            sess(0, AttentionState::Error),
            sess(1, AttentionState::NeedsApproval),
        ];
        let q = queue(&sessions);
        assert_eq!(q.iter().map(|s| s.pane).collect::<Vec<_>>(), vec![1, 0, 2]);
    }

    #[test]
    fn done_unread_clears_on_focus() {
        assert!(unread_after_turn(false, false));
        assert!(!unread_after_turn(true, false), "focused session stays read");
        assert!(!unread_after_turn(false, true), "errors are Error, not DoneUnread");
        assert!(!unread_after_focus());
        assert_eq!(state_of(Status::Idle, true), AttentionState::DoneUnread);
        assert_eq!(state_of(Status::Idle, unread_after_focus()), AttentionState::Idle);
        assert_eq!(state_of(Status::WaitingApproval, true), AttentionState::NeedsApproval);
        assert_eq!(state_of(Status::Error, true), AttentionState::Error);
        assert_eq!(state_of(Status::Working, true), AttentionState::Working);
    }

    #[test]
    fn cmd_j_cycles_across_mixed_states() {
        let sessions = [
            sess(0, AttentionState::Working),
            sess(1, AttentionState::DoneUnread),
            sess(2, AttentionState::NeedsApproval),
            sess(3, AttentionState::Error),
        ];
        // Focused pane 0 is not in the queue: jump to highest priority.
        assert_eq!(next_attention(&sessions, 0), Some(2));
        // From NeedsApproval → Error → DoneUnread → wrap to NeedsApproval.
        assert_eq!(next_attention(&sessions, 2), Some(3));
        assert_eq!(next_attention(&sessions, 3), Some(1));
        assert_eq!(next_attention(&sessions, 1), Some(2));
        assert_eq!(next_attention(&[sess(0, AttentionState::Idle)], 0), None);
        assert_eq!(next_attention(&[sess(0, AttentionState::Working), sess(1, AttentionState::Idle)], 0), None);
    }

    #[test]
    fn cmd_j_single_attention_session_stays_on_it() {
        let sessions = [sess(0, AttentionState::Idle), sess(1, AttentionState::NeedsApproval)];
        assert_eq!(next_attention(&sessions, 0), Some(1));
        assert_eq!(next_attention(&sessions, 1), Some(1));
    }

    #[test]
    fn project_aggregation_uses_the_same_priority() {
        assert_eq!(aggregate([]), AttentionState::Idle);
        assert_eq!(aggregate([AttentionState::Idle, AttentionState::Working]), AttentionState::Working);
        assert_eq!(
            aggregate([AttentionState::Working, AttentionState::DoneUnread]),
            AttentionState::DoneUnread
        );
        assert_eq!(aggregate([AttentionState::DoneUnread, AttentionState::Error]), AttentionState::Error);
        assert_eq!(
            aggregate([AttentionState::Error, AttentionState::NeedsApproval, AttentionState::Working]),
            AttentionState::NeedsApproval
        );
    }

    #[test]
    fn layout_count_covers_the_target_pane() {
        assert_eq!(layout_count_for_pane(0), 1);
        assert_eq!(layout_count_for_pane(1), 2);
        assert_eq!(layout_count_for_pane(2), 4);
        assert_eq!(layout_count_for_pane(3), 4);
    }
}
