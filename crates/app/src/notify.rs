//! Desktop notifications for background sessions.
//!
//! Trigger rules, the settings toggle, per-turn deduplication and rate-limiting live
//! here and are unit-tested. The OS backend is a trait: macOS posts a native
//! notification, every other target is a no-op so Linux / CI `cargo test` compiles.

use std::collections::HashMap;
#[cfg(test)]
use std::sync::{Arc, Mutex};

/// Minimum gap between two notifications for the same pane.
pub const RATE_LIMIT_MS: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotifyKind {
    TurnFinished,
    ApprovalRequested,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub title: String,
    pub body: String,
}

/// OS (or fake) backend. Tests record calls; production posts to the desktop.
pub trait Notifier: Send + Sync {
    fn notify(&self, note: &Notification);
}

/// Drops the notification. Used on Linux and in tests that only check the gate.
#[cfg(not(target_os = "macos"))]
pub struct NoopNotifier;

#[cfg(not(target_os = "macos"))]
impl Notifier for NoopNotifier {
    fn notify(&self, _note: &Notification) {}
}

/// Records every posted notification. Shared so a test can inspect after emit.
#[cfg(test)]
#[derive(Clone, Default)]
pub struct RecordingNotifier {
    posted: Arc<Mutex<Vec<Notification>>>,
}

#[cfg(test)]
impl RecordingNotifier {
    pub fn posted(&self) -> Vec<Notification> {
        self.posted.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[cfg(test)]
impl Notifier for RecordingNotifier {
    fn notify(&self, note: &Notification) {
        self.posted.lock().unwrap_or_else(|e| e.into_inner()).push(note.clone());
    }
}

/// Native macOS banner via `osascript`. Failures are ignored: a missing helper
/// must never interrupt a session.
#[cfg(target_os = "macos")]
pub struct MacNotifier;

#[cfg(target_os = "macos")]
impl Notifier for MacNotifier {
    fn notify(&self, note: &Notification) {
        let title = escape_osascript(&note.title);
        let body = escape_osascript(&note.body);
        let script = format!("display notification \"{body}\" with title \"{title}\"");
        let _ = std::process::Command::new("osascript").arg("-e").arg(script).spawn();
    }
}

#[cfg(target_os = "macos")]
fn escape_osascript(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', " ")
}

/// Production backend for this target.
pub fn system_notifier() -> Box<dyn Notifier> {
    #[cfg(target_os = "macos")]
    {
        Box::new(MacNotifier)
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(NoopNotifier)
    }
}

/// A session is unfocused when its pane is not focused, or the window is in the background.
pub fn session_unfocused(pane_focused: bool, window_active: bool) -> bool {
    !pane_focused || !window_active
}

/// Toggle respected, unfocused sessions only, and only for turn-end / approval.
pub fn should_notify(enabled: bool, pane_focused: bool, window_active: bool, _kind: NotifyKind) -> bool {
    enabled && session_unfocused(pane_focused, window_active)
}

/// Per-pane turn counter, last kind posted this turn, and last post time.
#[derive(Debug, Default)]
pub struct NotifyGate {
    turn: HashMap<usize, u64>,
    posted: HashMap<(usize, u64, NotifyKind), ()>,
    last_ms: HashMap<usize, u64>,
}

impl NotifyGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Start of a new turn: later events of this pane belong to a fresh id.
    pub fn begin_turn(&mut self, pane: usize) {
        *self.turn.entry(pane).or_insert(0) += 1;
    }

    pub fn turn_of(&self, pane: usize) -> u64 {
        self.turn.get(&pane).copied().unwrap_or(0)
    }

    /// `true` when this event should be posted now. Records the post on success.
    pub fn admit(&mut self, pane: usize, kind: NotifyKind, now_ms: u64) -> bool {
        let turn = self.turn_of(pane);
        let key = (pane, turn, kind);
        if self.posted.contains_key(&key) {
            return false;
        }
        if let Some(prev) = self.last_ms.get(&pane)
            && now_ms.saturating_sub(*prev) < RATE_LIMIT_MS
        {
            return false;
        }
        self.posted.insert(key, ());
        self.last_ms.insert(pane, now_ms);
        true
    }
}

/// Apply the gate and, if admitted, post through `notifier`.
pub fn emit(
    gate: &mut NotifyGate,
    notifier: &dyn Notifier,
    enabled: bool,
    pane_focused: bool,
    window_active: bool,
    pane: usize,
    kind: NotifyKind,
    now_ms: u64,
    note: Notification,
) -> bool {
    if !should_notify(enabled, pane_focused, window_active, kind) {
        return false;
    }
    if !gate.admit(pane, kind, now_ms) {
        return false;
    }
    notifier.notify(&note);
    true
}

pub fn turn_finished_note(title: &str, snippet: &str) -> Notification {
    let body = if snippet.is_empty() { "Turn finished.".to_string() } else { snippet.to_string() };
    Notification { title: format!("{title} finished"), body }
}

pub fn approval_note(title: &str, tool: &str) -> Notification {
    let body = if tool.is_empty() { "Waiting for approval.".to_string() } else { format!("Approve {tool}?") };
    Notification { title: format!("{title} needs approval"), body }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note() -> Notification {
        Notification { title: "AgentDeck".into(), body: "done".into() }
    }

    #[test]
    fn notifies_only_unfocused_sessions() {
        assert!(should_notify(true, false, true, NotifyKind::TurnFinished));
        assert!(should_notify(true, true, false, NotifyKind::ApprovalRequested), "background window");
        assert!(!should_notify(true, true, true, NotifyKind::TurnFinished), "focused pane in the active window");
        assert!(session_unfocused(false, true));
        assert!(!session_unfocused(true, true));
    }

    #[test]
    fn toggle_off_suppresses_every_kind() {
        assert!(!should_notify(false, false, true, NotifyKind::TurnFinished));
        assert!(!should_notify(false, false, false, NotifyKind::ApprovalRequested));
        let rec = RecordingNotifier::default();
        let mut gate = NotifyGate::new();
        gate.begin_turn(0);
        assert!(!emit(
            &mut gate,
            &rec,
            false,
            false,
            true,
            0,
            NotifyKind::TurnFinished,
            10_000,
            note()
        ));
        assert!(rec.posted().is_empty());
    }

    #[test]
    fn per_turn_dedup_posts_once_per_kind() {
        let rec = RecordingNotifier::default();
        let mut gate = NotifyGate::new();
        gate.begin_turn(1);
        assert!(emit(&mut gate, &rec, true, false, true, 1, NotifyKind::TurnFinished, 10_000, note()));
        assert!(!emit(&mut gate, &rec, true, false, true, 1, NotifyKind::TurnFinished, 20_000, note()));
        assert_eq!(rec.posted().len(), 1);

        // A new turn may notify again, after the rate-limit window.
        gate.begin_turn(1);
        assert!(emit(&mut gate, &rec, true, false, true, 1, NotifyKind::TurnFinished, 20_000, note()));
        assert_eq!(rec.posted().len(), 2);
    }

    #[test]
    fn rate_limit_blocks_a_second_kind_inside_the_window() {
        let rec = RecordingNotifier::default();
        let mut gate = NotifyGate::new();
        gate.begin_turn(0);
        assert!(emit(&mut gate, &rec, true, false, true, 0, NotifyKind::ApprovalRequested, 1_000, note()));
        assert!(!emit(
            &mut gate,
            &rec,
            true,
            false,
            true,
            0,
            NotifyKind::TurnFinished,
            1_000 + RATE_LIMIT_MS - 1,
            note()
        ));
        assert_eq!(rec.posted().len(), 1);
        gate.begin_turn(0);
        assert!(emit(
            &mut gate,
            &rec,
            true,
            false,
            true,
            0,
            NotifyKind::TurnFinished,
            1_000 + RATE_LIMIT_MS,
            note()
        ));
        assert_eq!(rec.posted().len(), 2);
    }

    #[test]
    fn focused_session_never_reaches_the_notifier() {
        let rec = RecordingNotifier::default();
        let mut gate = NotifyGate::new();
        gate.begin_turn(0);
        assert!(!emit(&mut gate, &rec, true, true, true, 0, NotifyKind::TurnFinished, 5_000, note()));
        assert!(rec.posted().is_empty());
    }
}
