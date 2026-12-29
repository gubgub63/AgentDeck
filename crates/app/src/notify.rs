//! Desktop notifications for background sessions.
//!
//! Trigger rules, the settings toggle, per-turn deduplication and rate-limiting live
//! here and are unit-tested. The OS backend is a trait, so tests can record what is posted.

use crate::i18n::t;
use std::collections::HashMap;
#[cfg(test)]
use std::sync::{Arc, Mutex};

use gpui_kit::{App, Global, SharedString, SystemNotification};

/// Minimum gap between two notifications for the same pane.
pub const RATE_LIMIT_MS: u64 = 2_000;

/// Tag of the notification that the Master is done.
pub const MASTER_TAG: &str = "master";
/// Longest summary in a notification; the whole of it is in the Master's chat.
const BODY_MAX: usize = 240;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotifyKind {
    TurnFinished,
    ApprovalRequested,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    /// A newer notification with the same tag takes the place of the older one.
    pub tag: String,
    pub title: String,
    pub body: String,
}

/// OS (or fake) backend. Tests record calls; production posts to the desktop.
pub trait Notifier {
    fn notify(&self, note: &Notification);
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

/// Posts in the app's own name, with its icon. macOS only knows an app by its bundle: started
/// from a bare binary (`cargo run`), nothing is shown.
pub struct AppNotifier<'a>(pub &'a App);

impl Notifier for AppNotifier<'_> {
    fn notify(&self, note: &Notification) {
        self.0.show_system_notification(SystemNotification {
            tag: note.tag.clone().into(),
            title: note.title.clone().into(),
            body: note.body.clone().into(),
            actions: Vec::new(),
        });
    }
}

/// Tag of the notification the user clicked, until the workspace takes it.
#[derive(Default)]
pub struct Clicked(pub Option<SharedString>);

impl Global for Clicked {}

/// Hear the clicks. Call it before the window opens: a click can be what started the app.
pub fn listen(cx: &mut App) {
    cx.set_global(Clicked::default());
    cx.on_system_notification_response(|response, cx| cx.set_global(Clicked(Some(response.tag))));
}

/// Ask for the permission to notify. macOS drops what is posted before the user answered, so
/// this comes ahead of the first notification.
#[cfg(target_os = "macos")]
pub fn authorize() {
    use objc2_foundation::NSBundle;
    use objc2_user_notifications::{UNAuthorizationOptions, UNUserNotificationCenter};
    // The framework aborts the process outside of a bundle.
    if NSBundle::mainBundle().bundleIdentifier().is_none() {
        return;
    }
    // The service can be slow to answer: not on the UI thread.
    std::thread::spawn(|| {
        let done = block2::RcBlock::new(|_, _| {});
        UNUserNotificationCenter::currentNotificationCenter().requestAuthorizationWithOptions_completionHandler(
            UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
            &done,
        );
    });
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

fn pane_tag(pane: usize) -> String {
    format!("pane-{pane}")
}

pub fn master_finished_note(summary: &str) -> Notification {
    Notification {
        tag: MASTER_TAG.into(),
        title: if crate::master::is_todo(summary) { t("Le Master a besoin de toi", "Master needs you") } else { t("Le Master a terminé", "Master is done") }.into(),
        body: crate::session::one_line(summary, BODY_MAX),
    }
}

pub fn turn_finished_note(pane: usize, title: &str, snippet: &str) -> Notification {
    let body = if snippet.is_empty() { "Turn finished.".to_string() } else { snippet.to_string() };
    Notification { tag: pane_tag(pane), title: format!("{title} finished"), body }
}

pub fn approval_note(pane: usize, title: &str, tool: &str) -> Notification {
    let body = if tool == agentdeck_core::ASK_TOOL {
        "It has a question for you.".to_string()
    } else if tool == agentdeck_core::PLAN_TOOL {
        "Its plan is ready to review.".to_string()
    } else if tool.is_empty() { "Waiting for approval.".to_string() } else { format!("Approve {tool}?") };
    Notification { tag: pane_tag(pane), title: format!("{title} {}", if tool == agentdeck_core::ASK_TOOL { "needs an answer" } else { "needs approval" }), body }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note() -> Notification {
        Notification { tag: pane_tag(0), title: "AgentDeck".into(), body: "done".into() }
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
