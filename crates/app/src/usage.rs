//! Subscription limits: the shared model, the sidebar footer (rings) and the details card.
//!
//! Data comes from `AgentBackend::fetch_usage()` (startup, then every 5 minutes, or on
//! demand) and from `AgentEvent::Usage` events of live sessions; the newest snapshot wins.
//! With `AGENTDECK_FAKE_USAGE=1` the model is filled with fake data and nothing is fetched.

use crate::i18n::t;
use agentdeck_core::{AgentKind, Severity, UsageWindow};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::ui;
use crate::usage_sync::{AgentUsage, UnavailableKind};
use crate::workspace::Workspace;

pub use crate::usage_sync::{classify_usage_error, fake_enabled, fake_snapshot, now_ms, KINDS, SyncState, UsageModel};

pub const FOOTER_PAD_Y: f32 = 10.0;
pub const FOOTER_GAP: f32 = 6.0;
pub const FOOTER_ROW_LABEL_H: f32 = 16.0;
pub const FOOTER_ROW_GAP: f32 = 4.0;
pub const FOOTER_BAR_H: f32 = 3.0;
pub const FOOTER_BORDER_T: f32 = 1.0;
pub const USAGE_CARD_BOTTOM: f32 = 120.0;

// ---- popup state transitions ------------------------------------------------------------

/// Clicking a footer row flips the card.
pub fn usage_after_toggle(open: bool) -> bool {
    !open
}

/// A left click anywhere outside the card closes it.
pub fn usage_after_outside_click(_open: bool) -> bool {
    false
}

/// `Escape` closes the card.
pub fn usage_after_escape(_open: bool) -> bool {
    false
}

#[cfg(test)]
pub fn footer_height() -> f32 {
    let rows = KINDS.len() as f32;
    FOOTER_BORDER_T
        + FOOTER_PAD_Y * 2.0
        + rows * (FOOTER_ROW_LABEL_H + FOOTER_ROW_GAP + FOOTER_BAR_H)
        + (rows - 1.0).max(0.0) * FOOTER_GAP
}

// ---- formatting -------------------------------------------------------------------------

fn local_reset(ms: i64) -> String {
    let secs = ms / 1000;
    #[cfg(windows)]
    return agentdeck_core::platform::windows::local_time(secs).map_or_else(|| resets_in(ms), |(.., h, m)| format!("{h:02}:{m:02}"));
    #[cfg(not(windows))]
    let out = std::process::Command::new("date").args(["-r", &secs.to_string(), "+%H:%M"]).output();
    #[cfg(not(windows))]
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => resets_in(ms),
    }
}

fn resets_in(ms: i64) -> String {
    resets_in_at(ms, now_ms())
}

fn resets_in_at(ms: i64, now: i64) -> String {
    let mins = ((ms - now) / 60_000).max(0);
    match mins {
        0 => t("maintenant", "now").into(),
        1..=59 => format!("{mins}m"),
        60..=1439 => match (mins / 60, mins % 60) {
            (h, 0) => format!("{h}h"),
            (h, m) => format!("{h}h {m}m"),
        },
        _ => match (mins / 1440, (mins % 1440) / 60) {
            (d, 0) => tr!("{d}j", "{d}d"),
            (d, h) => tr!("{d}j {h}h", "{d}d {h}h"),
        },
    }
}

fn updated_ago(ms: i64) -> String {
    let mins = ((now_ms() - ms) / 60_000).max(0);
    match mins {
        0 => t("à l'instant", "just now").into(),
        1 => t("il y a 1 min", "1 min ago").into(),
        2..=59 => tr!("il y a {mins} min", "{mins} min ago"),
        _ => tr!("il y a {} h", "{} h ago", mins / 60),
    }
}

/// Severity shown for a window: the reported one, raised by the percentage thresholds.
fn effective(w: &UsageWindow) -> Severity {
    let by_percent = if w.used_percent >= 90.0 {
        Severity::Critical
    } else if w.used_percent >= 75.0 {
        Severity::Warning
    } else {
        Severity::Normal
    };
    let rank = |s: Severity| s as u8;
    if rank(by_percent) > rank(w.severity) { by_percent } else { w.severity }
}

fn severity_color(s: Severity) -> Hsla {
    match s {
        Severity::Normal => theme::usage_normal(),
        Severity::Warning => theme::amber(),
        Severity::Critical => theme::red(),
    }
}

fn tightest(u: &AgentUsage) -> Option<&UsageWindow> {
    u.snapshot.as_ref().and_then(|s| s.tightest())
}

/// Text of `/usage` for one agent: plan and windows, or why they are missing.
pub fn format_usage_summary(kind: AgentKind, u: &AgentUsage, now: i64) -> String {
    let name = theme::agent_name(kind);
    match &u.snapshot {
        Some(s) if !s.windows.is_empty() => {
            let mut parts = vec![match &s.plan {
                Some(plan) => format!("{name} · plan {plan}"),
                None => name.to_string(),
            }];
            for w in &s.windows {
                let mut part = format!("{} {}%", w.label, w.used_percent.round() as i32);
                if let Some(r) = w.resets_at_ms {
                    part.push_str(&tr!(" (reset dans {})", " (resets in {})", resets_in_at(r, now)));
                }
                parts.push(part);
            }
            if u.error.is_some() {
                parts.push(tr!("mis à jour il y a {} min", "updated {} min ago", ((now - s.fetched_at_ms) / 60_000).max(0)));
            }
            parts.join(" · ")
        }
        _ if u.loading => tr!("{name} : lecture des quotas…", "{name}: reading limits…"),
        _ => match u.error.as_deref().map(classify_usage_error) {
            Some(UnavailableKind::NotLoggedIn) => tr!("{name} : non connecté. Tapez /login pour vous connecter.", "{name}: not signed in. Type /login to sign in."),
            Some(UnavailableKind::BinaryNotFound) => {
                tr!("{name} : CLI introuvable. Installez-la puis relancez AgentDeck.", "{name}: CLI not found. Install it, then restart AgentDeck.")
            }
            Some(UnavailableKind::Other) => {
                tr!("{name} : quotas indisponibles ({})", "{name}: limits unavailable ({})", crate::session::one_line(u.error.as_deref().unwrap_or(""), 100))
            }
            None => tr!("{name} : aucun quota signalé.", "{name}: no limits reported."),
        },
    }
}

/// Footer text and color when no percentage is known.
fn footer_status(u: &AgentUsage) -> (&'static str, Hsla) {
    match u.unavailable_kind() {
        Some(UnavailableKind::NotLoggedIn) => (t("Se connecter", "Sign in"), theme::amber()),
        Some(UnavailableKind::BinaryNotFound) => (t("CLI absent", "CLI missing"), theme::text_faint()),
        _ => (t("Hors ligne", "Offline"), theme::text_faint()),
    }
}

// ---- sidebar footer ---------------------------------------------------------------------

fn window_pct(u: &AgentUsage, label: &str) -> Option<f32> {
    u.snapshot.as_ref()?.windows.iter().find(|w| w.label == label || w.label.starts_with(label)).map(|w| w.used_percent)
}

/// Pinned footer: two linear rows (Claude, Codex). Click opens the details card.
pub fn footer(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let model = ws.usage.read(cx);
    let now = now_ms();
    let mut col = div()
        .v_flex()
        .gap(px(FOOTER_GAP))
        .px_3()
        .py(px(FOOTER_PAD_Y))
        .flex_none()
        .border_t(px(FOOTER_BORDER_T))
        .border_color(theme::border());
    for (i, kind) in KINDS.into_iter().enumerate() {
        let u = model.get(kind);
        let state = u.sync_state(now);
        let top = tightest(u);
        let pct = top.map(|w| w.used_percent).unwrap_or(0.0);
        let bar_color = match top.map(effective) {
            Some(Severity::Critical) => theme::red(),
            Some(Severity::Warning) => theme::amber(),
            Some(_) => theme::agent_color(kind).opacity(0.65),
            None => theme::text_faint(),
        };
        let five = window_pct(u, "5h").map(|p| tr!("5 h {} %", "5 h {}%", p.round() as i32));
        let seven = window_pct(u, "7d").map(|p| tr!("7 j {} %", "7 d {}%", p.round() as i32));
        let mut values_color = theme::text_faint();
        let values = match (five, seven, top) {
            (Some(a), Some(b), _) => format!("{a} · {b}"),
            (_, _, Some(w)) => format!("{}%", w.used_percent.round() as i32),
            _ if matches!(state, SyncState::Unavailable) => {
                let (label, color) = footer_status(u);
                values_color = color;
                label.into()
            }
            _ => "—".into(),
        };
        let stale = matches!(state, SyncState::Stale);
        col = col.child(
            div()
                .id(("usage-row", i))
                .v_flex()
                .gap(px(FOOTER_ROW_GAP))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        this.toggle_usage(cx);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .h(px(FOOTER_ROW_LABEL_H))
                        .child(ui::agent_logo(kind, 13.))
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme::text_muted())
                                .child(theme::agent_name(kind)),
                        )
                        .child(div().flex_1())
                        .when(matches!(state, SyncState::Syncing), |d| {
                            d.child(div().size(px(10.)).child(Spinner::new().xsmall()))
                        })
                        .when(stale, |d| d.child(crate::ui::icon("circle-alert").size_3().text_color(theme::amber())))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(values_color)
                                .child(values),
                        ),
                )
                .child(ui::progress_bar(pct, bar_color, FOOTER_BAR_H).when(stale, |d| d.opacity(0.55))),
        );
    }
    col
}

// ---- details card -----------------------------------------------------------------------

fn window_row(w: &UsageWindow) -> impl IntoElement {
    let color = severity_color(effective(w));
    let pct = w.used_percent.clamp(0.0, 100.0);
    let resets = w.resets_at_ms.map(|ms| tr!("Réinit. {} ({})", "Resets {} ({})", local_reset(ms), resets_in(ms)));
    div()
        .v_flex()
        .gap_1()
        .child(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .text_size(px(theme::TEXT_SMALL))
                .child(
                    div()
                        .h_flex()
                        .gap_1p5()
                        .child(div().text_color(theme::text()).child(w.label.clone()))
                        .child(div().text_color(color).font_weight(FontWeight::MEDIUM).child(format!("{}%", pct.round() as i32))),
                )
                .when_some(resets, |d, r| d.child(div().text_color(theme::text_faint()).child(r))),
        )
        .child(
            div()
                .h(px(4.))
                .w_full()
                .rounded_full()
                .bg(theme::white(0.1))
                .overflow_hidden()
                .child(div().h_full().w(relative(pct / 100.0)).rounded_full().bg(color)),
        )
}

/// Compact "Se connecter" button (spinner + "Connexion…" while a login runs).
pub fn login_button(id: impl Into<ElementId>, busy: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h_flex()
        .items_center()
        .gap_1p5()
        .h(px(24.))
        .px_2p5()
        .flex_none()
        .rounded(px(theme::RADIUS_CONTROL))
        .text_size(px(theme::TEXT_SMALL))
        .font_weight(FontWeight::MEDIUM)
        .when(busy, |d| {
            d.bg(theme::white(0.06))
                .text_color(theme::text_muted())
                .child(div().size(px(12.)).child(Spinner::new().xsmall()))
                .child(t("Connexion…", "Signing in…"))
        })
        .when(!busy, |d| {
            d.cursor_pointer()
                .bg(theme::primary())
                .text_color(theme::on_primary())
                .hover(|d| d.opacity(0.85))
                .child(t("Se connecter", "Sign in"))
        })
}

fn agent_section(
    kind: AgentKind,
    u: &AgentUsage,
    on_login: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let unavailable = u.unavailable_kind();
    let mut col = div().v_flex().gap_2().child(
        div()
            .h_flex()
            .items_center()
            .gap_2()
            .child(ui::agent_logo(kind, 16.))
            .child(div().font_weight(FontWeight::MEDIUM).child(theme::agent_name(kind)))
            .when_some(u.snapshot.as_ref().and_then(|s| s.plan.clone()), |d, plan| {
                d.child(
                    div()
                        .px_1p5()
                        .rounded(px(theme::RADIUS_SM))
                        .bg(theme::white(0.07))
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_muted())
                        .child(plan),
                )
            })
            .child({
                let label = match (u.sync_state(now_ms()), unavailable) {
                    (SyncState::Fresh, _) => t("À jour", "Up to date"),
                    (SyncState::Syncing, _) => t("Actualisation", "Refreshing"),
                    (SyncState::Stale, _) => t("Ancien", "Outdated"),
                    (SyncState::Unavailable, Some(UnavailableKind::NotLoggedIn)) => t("Non connecté", "Not signed in"),
                    (SyncState::Unavailable, Some(UnavailableKind::BinaryNotFound)) => t("CLI absent", "CLI missing"),
                    (SyncState::Unavailable, _) => t("Indisponible", "Unavailable"),
                };
                div()
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_faint())
                    .child(label)
            }),
    );
    match &u.snapshot {
        Some(s) if !s.windows.is_empty() => {
            for w in &s.windows {
                col = col.child(window_row(w));
            }
            col = col.child(
                div()
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_faint())
                    .child(tr!("Mis à jour {}", "Updated {}", updated_ago(s.fetched_at_ms))),
            );
            if let Some(err) = &u.error {
                col = col.child(
                    div()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::amber())
                        .child(crate::session::one_line(err, 140)),
                );
            }
        }
        _ if !u.loading && unavailable == Some(UnavailableKind::NotLoggedIn) => {
            let busy = u.auth_busy;
            col = col.child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(theme::text_faint())
                            .child(tr!("Connecte {} pour voir tes quotas", "Sign in to {} to see your limits", theme::agent_name(kind))),
                    )
                    .child(login_button(("usage-login", kind as usize), busy).when(!busy, |d| d.on_click(on_login))),
            );
        }
        _ => {
            let reason = if u.loading {
                t("Chargement…", "Loading…").to_string()
            } else {
                u.error.clone().unwrap_or_else(|| t("Aucun quota signalé", "No limits reported").into())
            };
            col = col.child(
                div()
                    .v_flex()
                    .gap_0p5()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_faint())
                    .child(if u.loading { t("Lecture des quotas…", "Reading limits…") } else { t("Quotas indisponibles", "Limits unavailable") })
                    .when(!u.loading, |d| {
                        d.child(div().text_size(px(theme::TEXT_TINY)).child(crate::session::one_line(&reason, 140)))
                    }),
            );
        }
    }
    col
}

/// Floating card above the footer (absolute inside the sidebar).
pub fn card(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let claude_login = cx.listener(|this: &mut Workspace, _: &ClickEvent, window, cx| {
        this.run_auth(AgentKind::Claude, crate::auth::AuthAction::Login, None, window, cx)
    });
    let codex_login = cx.listener(|this: &mut Workspace, _: &ClickEvent, window, cx| {
        this.run_auth(AgentKind::Codex, crate::auth::AuthAction::Login, None, window, cx)
    });
    let model = ws.usage.read(cx);
    let busy = KINDS.iter().any(|k| model.get(*k).loading);
    let claude = agent_section(AgentKind::Claude, model.get(AgentKind::Claude), claude_login);
    let codex = agent_section(AgentKind::Codex, model.get(AgentKind::Codex), codex_login);
    div()
        .id("usage-card")
        .absolute()
        .left(px(8.))
        .w(px((ws.sidebar_width - 16.).max(200.)))
        .bottom(px(USAGE_CARD_BOTTOM))
        .v_flex()
        .gap_3()
        .p_3()
        .map(ui::floating)
        .text_size(px(theme::TEXT_UI))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(theme::TEXT_TINY))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::text_faint())
                        .child(t("Quotas", "Usage limits")),
                )
                .child(
                    ui::icon_button("usage-refresh", "refresh-cw", t("Actualiser les quotas", "Refresh limits"))
                        .size(px(24.))
                        .when(busy, |d| d.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_usage(cx))),
                ),
        )
        .child(claude)
        .child(div().h(px(1.)).bg(theme::border()))
        .child(codex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agentdeck_core::UsageSnapshot;

    #[core::prelude::v1::test]
    fn usage_popup_toggle_outside_click_and_escape() {
        let open = usage_after_toggle(false);
        assert!(open);
        assert!(!usage_after_toggle(open));
        assert!(!usage_after_outside_click(true));
        assert!(!usage_after_outside_click(false));
        assert!(!usage_after_escape(true));
        assert!(!usage_after_escape(false));
    }

    #[core::prelude::v1::test]
    fn format_usage_summary_for_slash_usage() {
        let now = 1_000_000_000;
        let window = |label: &str, used: f32, mins: i64| UsageWindow {
            label: label.into(),
            used_percent: used,
            resets_at_ms: Some(now + mins * 60_000),
            severity: Severity::Normal,
        };
        let ok = AgentUsage {
            snapshot: Some(UsageSnapshot {
                agent: AgentKind::Claude,
                plan: Some("max".into()),
                windows: vec![window("5h", 43.2, 130), window("7d", 95.0, 60)],
                fetched_at_ms: now,
            }),
            ..Default::default()
        };
        assert_eq!(
            format_usage_summary(AgentKind::Claude, &ok, now),
            "Claude · plan max · 5h 43% (reset dans 2h 10m) · 7d 95% (reset dans 1h)"
        );

        let logged_out = AgentUsage {
            error: Some("rateLimits/read failed: codex account authentication required to read rate limits".into()),
            ..Default::default()
        };
        let text = format_usage_summary(AgentKind::Codex, &logged_out, now);
        assert!(text.starts_with("Codex") && text.contains("non connecté") && text.contains("/login"), "{text}");
        assert!(!text.contains("$0"), "{text}");

        let missing = AgentUsage { error: Some("failed to spawn claude (claude): No such file or directory".into()), ..Default::default() };
        let text = format_usage_summary(AgentKind::Claude, &missing, now);
        assert!(text.contains("CLI introuvable") && !text.contains("/login"), "{text}");
    }
}
