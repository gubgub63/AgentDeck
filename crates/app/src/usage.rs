//! Subscription limits: the shared model, the sidebar footer (rings) and the details card.
//!
//! Data comes from `AgentBackend::fetch_usage()` (startup, then every 5 minutes, or on
//! demand) and from `AgentEvent::Usage` events of live sessions; the newest snapshot wins.
//! With `AGENTDECK_FAKE_USAGE=1` the model is filled with fake data and nothing is fetched.

use agentdeck_core::{AgentKind, Severity, UsageWindow};
use gpui_kit::component::StyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::ui;
use crate::usage_sync::AgentUsage;
use crate::workspace::Workspace;

pub use crate::usage_sync::{fake_enabled, fake_snapshot, now_ms, KINDS, SyncState, UsageModel};

// ---- formatting -------------------------------------------------------------------------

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

// ---- ring -------------------------------------------------------------------------------

/// A circular progress ring: a faint track plus a progress arc drawn as a stroked polyline
/// (GPUI `canvas` + `PathBuilder::stroke`), starting at 12 o'clock and going clockwise.
fn ring(percent: Option<f32>, color: Hsla, size: f32, stroke: f32) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let c = bounds.center();
            let r = size / 2.0 - stroke / 2.0;
            let arc = |frac: f32| -> Option<Path> {
                let steps = ((frac * 72.0).ceil() as usize).max(2);
                let mut b = PathBuilder::stroke(px(stroke));
                for i in 0..=steps {
                    let a = -std::f32::consts::FRAC_PI_2 + frac * std::f32::consts::TAU * i as f32 / steps as f32;
                    let p = point(c.x + px(r * a.cos()), c.y + px(r * a.sin()));
                    if i == 0 { b.move_to(p) } else { b.line_to(p) }
                }
                b.build().ok()
            };
            if let Some(track) = arc(0.9999) {
                window.paint_path(track, theme::white(0.14));
            }
            if let Some(p) = percent.map(|p| (p / 100.0).clamp(0.0, 1.0)).filter(|p| *p > 0.004)
                && let Some(progress) = arc(p)
            {
                window.paint_path(progress, color);
            }
        },
    )
    .absolute()
    .inset_0()
}

/// Small usage ring of one agent (its tightest window) with its percentage, for the composer.
pub fn mini_gauge(model: &UsageModel, kind: AgentKind, id: usize) -> impl IntoElement {
    let u = model.get(kind);
    let top = tightest(u);
    let (percent, color) = match top {
        Some(w) => (Some(w.used_percent), severity_color(effective(w))),
        None => (None, theme::text_faint()),
    };
    let tip = match top {
        Some(w) => format!("{} · {} {}% used", theme::agent_name(kind), w.label, w.used_percent.round() as i32),
        None => format!("{} · limits unavailable", theme::agent_name(kind)),
    };
    div()
        .id(("gauge", id))
        .h_flex()
        .items_center()
        .gap_1p5()
        .text_size(px(theme::TEXT_TINY))
        .text_color(theme::text_faint())
        .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
        .child(div().relative().flex_none().size(px(14.)).child(ring(percent, color, 14., 1.75)))
        .when_some(top, |d, w| d.child(format!("{}%", w.used_percent.round() as i32)))
}

// ---- sidebar footer ---------------------------------------------------------------------

/// Pinned footer: one ring chip per agent. Click opens the details card.
pub fn footer(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let model = ws.usage.read(cx);
    let mut row = div()
        .h_flex()
        .items_center()
        .gap_1()
        .h(px(44.))
        .px_2()
        .flex_none();
    for (i, kind) in KINDS.into_iter().enumerate() {
        let u = model.get(kind);
        let top = tightest(u);
        let (percent, color) = match top {
            Some(w) => (Some(w.used_percent), severity_color(effective(w))),
            None => (None, theme::text_faint()),
        };
        let label = match top {
            Some(w) => format!("{}%", w.used_percent.round() as i32),
            None if u.loading => "…".into(),
            None => "–".into(),
        };
        let tip = match top {
            Some(w) => format!("{} · {} {}%", theme::agent_name(kind), w.label, w.used_percent.round() as i32),
            None => format!("{} · limits unavailable", theme::agent_name(kind)),
        };
        row = row.child(
            div()
                .id(("usage-chip", i))
                .h_flex()
                .items_center()
                .gap_1p5()
                .h(px(30.))
                .px_1p5()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .hover(|d| d.bg(theme::bg_hover()))
                .when(ws.usage_open, |d| d.bg(theme::bg_hover()))
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_usage(cx)))
                .child(
                    div()
                        .relative()
                        .flex_none()
                        .size(px(22.))
                        .h_flex()
                        .items_center()
                        .justify_center()
                        .child(ring(percent, color, 22., 2.))
                        .child(ui::agent_logo(kind, 12.)),
                )
                .child(
                    div()
                        .min_w(px(28.))
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(if top.is_some() { theme::text_muted() } else { theme::text_faint() })
                        .child(label),
                ),
        );
    }
    row
}

// ---- details card -----------------------------------------------------------------------

fn window_row(w: &UsageWindow) -> impl IntoElement {
    let color = severity_color(effective(w));
    let pct = w.used_percent.clamp(0.0, 100.0);
    let resets = w.resets_at_ms.map(|ms| format!("resets in {}", resets_in(ms)));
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
        .bottom(px(50.))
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
