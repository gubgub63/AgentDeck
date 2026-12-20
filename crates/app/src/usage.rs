//! Subscription limits: the shared model, the sidebar footer (rings) and the details card.
//!
//! Data comes from `AgentBackend::fetch_usage()` (startup, then every 5 minutes, or on
//! demand) and from `AgentEvent::Usage` events of live sessions; the newest snapshot wins.
//! With `AGENTDECK_FAKE_USAGE=1` the model is filled with fake data and nothing is fetched.

use agentdeck_core::{AgentKind, Severity, UsageWindow};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::ui;
use crate::usage_sync::AgentUsage;
use crate::workspace::Workspace;

pub use crate::usage_sync::{fake_enabled, fake_snapshot, now_ms, KINDS, SyncState, UsageModel};

pub const FOOTER_PAD_Y: f32 = 10.0;
pub const FOOTER_GAP: f32 = 6.0;
pub const FOOTER_ROW_LABEL_H: f32 = 16.0;
pub const FOOTER_ROW_GAP: f32 = 4.0;
pub const FOOTER_BAR_H: f32 = 3.0;
pub const FOOTER_BORDER_T: f32 = 1.0;
pub const USAGE_CARD_BOTTOM: f32 = 120.0;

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
    let out = std::process::Command::new("date").args(["-r", &secs.to_string(), "+%H:%M"]).output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => resets_in(ms),
    }
}

fn resets_in(ms: i64) -> String {
    let mins = ((ms - now_ms()) / 60_000).max(0);
    match mins {
        0 => "now".into(),
        1..=59 => format!("{mins}m"),
        60..=1439 => match (mins / 60, mins % 60) {
            (h, 0) => format!("{h}h"),
            (h, m) => format!("{h}h {m}m"),
        },
        _ => match (mins / 1440, (mins % 1440) / 60) {
            (d, 0) => format!("{d}d"),
            (d, h) => format!("{d}d {h}h"),
        },
    }
}

fn updated_ago(ms: i64) -> String {
    let mins = ((now_ms() - ms) / 60_000).max(0);
    match mins {
        0 => "just now".into(),
        1 => "1 min ago".into(),
        2..=59 => format!("{mins} min ago"),
        _ => format!("{}h ago", mins / 60),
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
        let five = window_pct(u, "5h").map(|p| format!("5h {}%", p.round() as i32));
        let seven = window_pct(u, "7d").map(|p| format!("7d {}%", p.round() as i32));
        let values = match (five, seven, top) {
            (Some(a), Some(b), _) => format!("{a} · {b}"),
            (_, _, Some(w)) => format!("{}%", w.used_percent.round() as i32),
            _ if matches!(state, SyncState::Unavailable) => "Offline".into(),
            _ => "—".into(),
        };
        let stale = matches!(state, SyncState::Stale);
        col = col.child(
            div()
                .id(("usage-row", i))
                .v_flex()
                .gap(px(FOOTER_ROW_GAP))
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.toggle_usage(cx)))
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
                                .font_weight(FontWeight::MEDIUM)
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
                                .font_family(theme::MONO)
                                .text_size(px(11.5))
                                .text_color(theme::text_faint())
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
    let resets = w.resets_at_ms.map(|ms| format!("Resets {} ({})", local_reset(ms), resets_in(ms)));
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
                        .child(div().text_color(color).font_weight(FontWeight::SEMIBOLD).child(format!("{}%", pct.round() as i32))),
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

fn agent_section(kind: AgentKind, u: &AgentUsage) -> impl IntoElement {
    let mut col = div().v_flex().gap_2().child(
        div()
            .h_flex()
            .items_center()
            .gap_2()
            .child(ui::agent_logo(kind, 16.))
            .child(div().font_weight(FontWeight::SEMIBOLD).child(theme::agent_name(kind)))
            .when_some(u.snapshot.as_ref().and_then(|s| s.plan.clone()), |d, plan| {
                d.child(
                    div()
                        .px_1p5()
                        .rounded_full()
                        .bg(theme::white(0.07))
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_muted())
                        .child(plan),
                )
            })
            .child({
                let label = match u.sync_state(now_ms()) {
                    SyncState::Fresh => "Fresh",
                    SyncState::Syncing => "Syncing",
                    SyncState::Stale => "Stale",
                    SyncState::Unavailable => "Unavailable",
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
                    .child(format!("Updated {}", updated_ago(s.fetched_at_ms))),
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
        _ => {
            let reason = if u.loading {
                "Loading…".to_string()
            } else {
                u.error.clone().unwrap_or_else(|| "No limit reported".into())
            };
            col = col.child(
                div()
                    .v_flex()
                    .gap_0p5()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_faint())
                    .child(if u.loading { "Reading limits…" } else { "Limits unavailable" })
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
    let model = ws.usage.read(cx);
    let busy = KINDS.iter().any(|k| model.get(*k).loading);
    div()
        .id("usage-card")
        .absolute()
        .left(px(8.))
        .right(px(8.))
        .bottom(px(USAGE_CARD_BOTTOM))
        .v_flex()
        .gap_3()
        .p_3()
        .rounded(px(theme::RADIUS_CARD))
        .bg(theme::bg_raised())
        .border_1()
        .border_color(theme::border_strong())
        .shadow_lg()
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
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text_faint())
                        .child("Usage limits"),
                )
                .child(
                    ui::icon_button("usage-refresh", "refresh-cw", "Refresh limits")
                        .size(px(24.))
                        .when(busy, |d| d.opacity(0.5))
                        .on_click(cx.listener(|this, _, _, cx| this.refresh_usage(cx))),
                ),
        )
        .child(agent_section(AgentKind::Claude, model.get(AgentKind::Claude)))
        .child(div().h(px(1.)).bg(theme::border()))
        .child(agent_section(AgentKind::Codex, model.get(AgentKind::Codex)))
}
