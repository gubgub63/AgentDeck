//! Limits model: merge, freshness, in-flight guard. No GPUI, so tests compile cheaply.

use std::time::{SystemTime, UNIX_EPOCH};

use agentdeck_core::{AgentKind, Severity, UsageSnapshot, UsageWindow};

pub const KINDS: [AgentKind; 2] = [AgentKind::Claude, AgentKind::Codex];

/// Freshness of one agent's limits, independent of whether a snapshot exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncState {
    Fresh,
    Syncing,
    Stale,
    Unavailable,
}

/// Why limits are unavailable, read from the backend error text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnavailableKind {
    NotLoggedIn,
    BinaryNotFound,
    Other,
}

/// Classify a `fetch_usage` / session error message (case-insensitive).
pub fn classify_usage_error(err: &str) -> UnavailableKind {
    let e = err.to_lowercase();
    const MISSING: [&str; 5] = ["failed to spawn", "cannot spawn", "no such file or directory", "enoent", "program not found"];
    const AUTH: [&str; 6] = [
        "not a subscription login",
        "authentication required",
        "not logged in",
        "please run /login",
        "unauthorized",
        "unauthenticated",
    ];
    if MISSING.iter().any(|m| e.contains(m)) {
        UnavailableKind::BinaryNotFound
    } else if AUTH.iter().any(|m| e.contains(m)) {
        UnavailableKind::NotLoggedIn
    } else {
        UnavailableKind::Other
    }
}

#[derive(Default)]
pub struct AgentUsage {
    pub snapshot: Option<UsageSnapshot>,
    /// Why the last fetch failed. Kept even when a stale snapshot is still shown.
    pub error: Option<String>,
    pub loading: bool,
    /// A `login` / `logout` CLI run is in progress for this agent.
    pub auth_busy: bool,
}

impl AgentUsage {
    /// Why limits are missing, when there is no snapshot and the last fetch failed.
    pub fn unavailable_kind(&self) -> Option<UnavailableKind> {
        if self.snapshot.is_some() {
            return None;
        }
        self.error.as_deref().map(classify_usage_error)
    }


    pub fn sync_state(&self, now_ms: i64) -> SyncState {
        if self.loading {
            return SyncState::Syncing;
        }
        match &self.snapshot {
            None => SyncState::Unavailable,
            Some(s) => {
                let age = now_ms.saturating_sub(s.fetched_at_ms);
                if self.error.is_some() || age > 15 * 60_000 {
                    SyncState::Stale
                } else {
                    SyncState::Fresh
                }
            }
        }
    }
}

#[derive(Default)]
pub struct UsageModel {
    claude: AgentUsage,
    codex: AgentUsage,
    /// Agents that say nothing of their limits: always empty.
    silent: AgentUsage,
    /// In-flight `fetch_usage` calls (0 when idle).
    inflight: u8,
}

impl UsageModel {
    pub fn get(&self, kind: AgentKind) -> &AgentUsage {
        match kind {
            AgentKind::Claude => &self.claude,
            AgentKind::Codex => &self.codex,
            AgentKind::Cursor | AgentKind::Copilot => &self.silent,
        }
    }

    fn slot(&mut self, kind: AgentKind) -> &mut AgentUsage {
        match kind {
            AgentKind::Claude => &mut self.claude,
            AgentKind::Codex => &mut self.codex,
            AgentKind::Cursor | AgentKind::Copilot => &mut self.silent,
        }
    }

    pub fn set_loading(&mut self, kind: AgentKind, cx: &mut gpui_kit::Context<Self>) {
        self.slot(kind).loading = true;
        cx.notify();
    }

    /// Merge a snapshot. Empty windows never clobber a valid snapshot. `plan` and
    /// scoped windows missing from a `rate_limit_event` are preserved. Older
    /// `fetched_at_ms` never replaces a newer one.
    pub fn merge_snapshot(&mut self, snap: UsageSnapshot) {
        if snap.windows.is_empty() {
            let slot = self.slot(snap.agent);
            slot.loading = false;
            return;
        }
        let slot = self.slot(snap.agent);
        if slot
            .snapshot
            .as_ref()
            .is_some_and(|existing| snap.fetched_at_ms < existing.fetched_at_ms)
        {
            slot.loading = false;
            return;
        }
        slot.loading = false;
        slot.error = None;
        match slot.snapshot.as_mut() {
            Some(existing) => {
                if snap.plan.is_some() {
                    existing.plan = snap.plan.clone();
                }
                for w in snap.windows {
                    if let Some(old) = existing.windows.iter_mut().find(|o| o.label == w.label) {
                        *old = w;
                    } else {
                        existing.windows.push(w);
                    }
                }
                existing.fetched_at_ms = snap.fetched_at_ms;
            }
            None => slot.snapshot = Some(snap),
        }
    }

    pub fn merge(&mut self, snap: UsageSnapshot, cx: &mut gpui_kit::Context<Self>) {
        self.merge_snapshot(snap);
        cx.notify();
    }

    pub fn try_begin_refresh(&mut self) -> bool {
        if self.inflight > 0 {
            return false;
        }
        self.inflight = KINDS.len() as u8;
        true
    }

    pub fn finish_one_refresh(&mut self) {
        self.inflight = self.inflight.saturating_sub(1);
    }

    /// Soonest window reset across both agents, if any.
    pub fn next_reset_ms(&self) -> Option<i64> {
        KINDS
            .iter()
            .filter_map(|k| self.get(*k).snapshot.as_ref())
            .flat_map(|s| s.windows.iter().filter_map(|w| w.resets_at_ms))
            .min()
    }

    pub fn set_auth_busy(&mut self, kind: AgentKind, busy: bool, cx: &mut gpui_kit::Context<Self>) {
        self.slot(kind).auth_busy = busy;
        cx.notify();
    }

    /// Forget the limits of an agent (after logout: the old account's quotas no longer apply).
    pub fn reset(&mut self, kind: AgentKind, cx: &mut gpui_kit::Context<Self>) {
        let slot = self.slot(kind);
        slot.snapshot = None;
        slot.error = None;
        cx.notify();
    }

    pub fn fail(&mut self, kind: AgentKind, reason: String, cx: &mut gpui_kit::Context<Self>) {
        let slot = self.slot(kind);
        slot.loading = false;
        slot.error = Some(reason);
        cx.notify();
    }
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Fake limits for visual tests (`AGENTDECK_FAKE_USAGE=1`).
pub fn fake_snapshot(kind: AgentKind) -> UsageSnapshot {
    let now = now_ms();
    let window = |label: &str, used: f32, reset_in_min: i64, severity| UsageWindow {
        label: label.into(),
        used_percent: used,
        resets_at_ms: Some(now + reset_in_min * 60_000),
        severity,
    };
    match kind {
        AgentKind::Claude => UsageSnapshot {
            agent: kind,
            plan: Some("max".into()),
            windows: vec![
                window("5h", 43.0, 130, Severity::Normal),
                window("7d", 95.0, 60, Severity::Critical),
            ],
            fetched_at_ms: now - 60_000,
        },
        AgentKind::Codex => UsageSnapshot {
            agent: kind,
            plan: Some("plus".into()),
            windows: vec![
                window("5h", 12.0, 250, Severity::Normal),
                window("7d", 78.0, 60 * 52, Severity::Warning),
            ],
            fetched_at_ms: now - 5 * 60_000,
        },
        AgentKind::Cursor | AgentKind::Copilot => UsageSnapshot { agent: kind, plan: None, windows: Vec::new(), fetched_at_ms: now },
    }
}

pub fn fake_enabled() -> bool {
    std::env::var_os("AGENTDECK_FAKE_USAGE").is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(agent: AgentKind, plan: Option<&str>, windows: Vec<(&str, f32)>, at: i64) -> UsageSnapshot {
        UsageSnapshot {
            agent,
            plan: plan.map(str::to_string),
            windows: windows
                .into_iter()
                .map(|(label, pct)| UsageWindow {
                    label: label.into(),
                    used_percent: pct,
                    resets_at_ms: Some(at + 60_000),
                    severity: Severity::Normal,
                })
                .collect(),
            fetched_at_ms: at,
        }
    }

    #[test]
    fn merge_preserves_plan_and_scoped_windows() {
        let mut m = UsageModel::default();
        m.merge_snapshot(snap(
            AgentKind::Claude,
            Some("max"),
            vec![("5h", 10.0), ("7d", 20.0), ("7d · Opus", 40.0)],
            100,
        ));
        m.merge_snapshot(snap(AgentKind::Claude, None, vec![("5h", 15.0), ("7d", 22.0)], 200));
        let s = m.get(AgentKind::Claude).snapshot.as_ref().unwrap();
        assert_eq!(s.plan.as_deref(), Some("max"));
        assert_eq!(s.windows.len(), 3);
        assert!(s.windows.iter().any(|w| w.label == "7d · Opus"));
        assert_eq!(s.windows.iter().find(|w| w.label == "5h").unwrap().used_percent, 15.0);
        assert_eq!(s.fetched_at_ms, 200);
    }

    #[test]
    fn empty_windows_do_not_clobber() {
        let mut m = UsageModel::default();
        m.merge_snapshot(snap(AgentKind::Claude, Some("pro"), vec![("5h", 43.0), ("7d", 80.0)], 10));
        m.merge_snapshot(UsageSnapshot {
            agent: AgentKind::Claude,
            plan: None,
            windows: vec![],
            fetched_at_ms: 99,
        });
        let s = m.get(AgentKind::Claude).snapshot.as_ref().unwrap();
        assert_eq!(s.windows.len(), 2);
        assert_eq!(s.plan.as_deref(), Some("pro"));
    }

    #[test]
    fn older_poll_does_not_overwrite_push() {
        let mut m = UsageModel::default();
        m.merge_snapshot(snap(AgentKind::Codex, Some("plus"), vec![("5h", 12.0)], 500));
        m.merge_snapshot(snap(AgentKind::Codex, Some("plus"), vec![("5h", 90.0)], 100));
        assert_eq!(
            m.get(AgentKind::Codex).snapshot.as_ref().unwrap().windows[0].used_percent,
            12.0
        );
    }

    #[test]
    fn stale_error_stays_visible_with_snapshot() {
        let mut u = AgentUsage {
            snapshot: Some(snap(AgentKind::Claude, Some("max"), vec![("5h", 10.0)], 0)),
            error: Some("timeout".into()),
            loading: false,
            auth_busy: false,
        };
        assert_eq!(u.sync_state(1_000), SyncState::Stale);
        u.error = None;
        u.loading = true;
        assert_eq!(u.sync_state(1_000), SyncState::Syncing);
        u.loading = false;
        assert_eq!(u.sync_state(1_000), SyncState::Fresh);
        u.snapshot = None;
        u.error = Some("auth".into());
        assert_eq!(u.sync_state(1_000), SyncState::Unavailable);
        u.error = None;
        u.snapshot = Some(snap(AgentKind::Claude, None, vec![("5h", 1.0)], 0));
        assert_eq!(u.sync_state(16 * 60_000), SyncState::Stale);
    }

    #[test]
    fn classify_usage_error_distinguishes_auth_missing_cli_and_other() {
        use UnavailableKind::*;
        assert_eq!(classify_usage_error("get_usage: no rate limits available (not a subscription login?)"), NotLoggedIn);
        assert_eq!(
            classify_usage_error("rateLimits/read failed: codex account authentication required to read rate limits"),
            NotLoggedIn
        );
        assert_eq!(classify_usage_error("Not logged in · Please run /login"), NotLoggedIn);
        assert_eq!(classify_usage_error("failed to spawn claude (claude): No such file or directory (os error 2)"), BinaryNotFound);
        assert_eq!(classify_usage_error("cannot spawn codex: entity not found"), BinaryNotFound);
        assert_eq!(classify_usage_error("claude get_usage timed out"), Other);
        assert_eq!(classify_usage_error("codex rateLimits/read timed out"), Other);
    }

    #[test]
    fn inflight_guard_dedups_refresh() {
        let mut m = UsageModel::default();
        assert!(m.try_begin_refresh());
        assert!(!m.try_begin_refresh());
        m.finish_one_refresh();
        m.finish_one_refresh();
        assert!(m.try_begin_refresh());
    }

    #[test]
    fn next_reset_picks_soonest() {
        let mut m = UsageModel::default();
        let mut a = snap(AgentKind::Claude, None, vec![("5h", 1.0)], 0);
        a.windows[0].resets_at_ms = Some(50);
        let mut b = snap(AgentKind::Codex, None, vec![("7d", 1.0)], 0);
        b.windows[0].resets_at_ms = Some(20);
        m.merge_snapshot(a);
        m.merge_snapshot(b);
        assert_eq!(m.next_reset_ms(), Some(20));
    }

    #[test]
    fn usage_card_does_not_cover_settings_row() {
        let clearance =
            crate::usage::footer_height() + crate::sidebar::SETTINGS_ROW_H + crate::sidebar::SETTINGS_MB;
        assert!(
            crate::usage::USAGE_CARD_BOTTOM >= clearance,
            "usage card bottom {} is below footer+settings clearance {clearance}",
            crate::usage::USAGE_CARD_BOTTOM
        );
    }
}
