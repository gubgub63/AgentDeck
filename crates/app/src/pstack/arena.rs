//! Single-CLI-first Arena: one prompt, two slots, two isolated worktrees, 2-column compare.

use agentdeck_core::cli::{default_arena_slots, selectable_backends, ArenaSlot};
use agentdeck_core::worktree::DiffStat;
use agentdeck_core::AgentKind;
use gpui_kit::component::input::Input;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::Workspace;

/// Live Arena UI state owned by the workspace.
pub struct ArenaLive {
    pub compare: bool,
    pub stats: [DiffStat; 2],
    pub status: [String; 2],
    pub notice: Option<String>,
    pub diff_a: String,
    pub diff_b: String,
}

impl Default for ArenaLive {
    fn default() -> Self {
        Self {
            compare: false,
            stats: [DiffStat::default(), DiffStat::default()],
            status: ["starting".into(), "starting".into()],
            notice: None,
            diff_a: String::new(),
            diff_b: String::new(),
        }
    }
}

pub fn default_slots_for(active: Option<AgentKind>) -> [ArenaSlot; 2] {
    default_arena_slots(active, &agentdeck_core::cli::installed_clis())
}

pub fn backends() -> Vec<AgentKind> {
    selectable_backends(&agentdeck_core::cli::installed_clis())
}

/// Compact status / diff-stat bar shown above the two Arena columns.
pub fn status_bar(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let live = ws.arena_live.as_ref()?;
    let stats = live.stats.clone();
    let status = live.status.clone();
    let notice = live.notice.clone();
    let compare = live.compare;
    Some(
        div()
            .id("arena-bar")
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(36.))
            .px_3()
            .flex_none()
            .border_b_1()
            .border_color(theme::border())
            .bg(theme::bg_pane())
            .child(div().text_size(px(theme::TEXT_SMALL)).font_weight(FontWeight::MEDIUM).child("Arena"))
            .child(slot_chip("A", &status[0], &stats[0]))
            .child(slot_chip("B", &status[1], &stats[1]))
            .child(div().flex_1())
            .children(notice.map(|n| {
                div()
                    .max_w(px(280.))
                    .truncate()
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::amber())
                    .child(n)
            }))
            .child(
                ui::pill_button("arena-compare", compare)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.toggle_arena_compare(cx)))
                    .child(icon("git-compare").size_3())
                    .child("Diff Compare"),
            )
            .child(
                ui::pill_button("arena-keep-a", false)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.keep_arena_winner(agentdeck_core::arena::Winner::A, window, cx)))
                    .child("Keep A"),
            )
            .child(
                ui::pill_button("arena-keep-b", false)
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.keep_arena_winner(agentdeck_core::arena::Winner::B, window, cx)))
                    .child("Keep B"),
            )
            .child(
                ui::icon_button("arena-cancel", "x", "Close Arena")
                    .on_click(cx.listener(|this, _, window, cx| this.close_arena(window, cx))),
            )
            .into_any_element(),
    )
}

fn slot_chip(label: &str, status: &str, stat: &DiffStat) -> Div {
    div()
        .h_flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .h(px(22.))
        .rounded(px(theme::RADIUS_CONTROL))
        .bg(theme::bg_raised())
        .text_size(px(theme::TEXT_TINY))
        .child(div().font_weight(FontWeight::MEDIUM).child(label.to_string()))
        .child(div().text_color(theme::text_muted()).child(status.to_string()))
        .child(
            div()
                .font_family(theme::MONO)
                .text_color(theme::text_faint())
                .child(stat.pill()),
        )
}

/// Side-by-side unified diffs of A and B versus the Arena base commit.
pub fn compare_overlay(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let live = ws.arena_live.as_ref()?;
    if !live.compare {
        return None;
    }
    Some(
        div()
            .id("arena-compare-overlay")
            .absolute()
            .inset_0()
            .bg(theme::bg_chat())
            .v_flex()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .h(px(36.))
                    .px_3()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(div().font_weight(FontWeight::MEDIUM).child("Diff Compare"))
                    .child(div().flex_1())
                    .child(
                        ui::icon_button("arena-compare-close", "x", "Back to transcripts")
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_arena_compare(cx))),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(diff_column("A", &live.diff_a, 0))
                    .child(diff_column("B", &live.diff_b, 1)),
            )
            .into_any_element(),
    )
}

fn diff_column(label: &str, diff: &str, salt: usize) -> impl IntoElement {
    let mut col = div()
        .id(("arena-diff", salt))
        .flex_1()
        .min_w_0()
        .min_h_0()
        .v_flex()
        .when(salt == 1, |d| d.border_l_1().border_color(theme::border()))
        .child(
            div()
                .h(px(28.))
                .px_3()
                .flex_none()
                .h_flex()
                .items_center()
                .text_size(px(theme::TEXT_SMALL))
                .child(format!("Slot {label}")),
        );
    let mut body = div()
        .id(("arena-diff-body", salt))
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px_2()
        .font_family(theme::MONO)
        .text_size(px(12.));
    if diff.trim().is_empty() {
        body = body.child(div().text_color(theme::text_faint()).child("No diff yet"));
    } else {
        for (i, line) in diff.lines().take(500).enumerate() {
            let color = if line.starts_with('+') && !line.starts_with("+++") {
                theme::green()
            } else if line.starts_with('-') && !line.starts_with("---") {
                theme::red()
            } else {
                theme::text_muted()
            };
            body = body.child(div().id(("arena-diff-line", salt * 1000 + i)).text_color(color).child(line.to_string()));
        }
    }
    col = col.child(body);
    col
}

/// Setup overlay: one prompt, backend/model per slot.
pub fn setup_overlay(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    if !ws.arena_setup_open {
        return None;
    }
    let backends = backends();
    let slot_row = |ix: usize, slot: &ArenaSlot, cx: &mut Context<Workspace>| {
        let kind = slot.kind;
        let model = slot.model.clone().unwrap_or_else(|| "default".into());
        let backends = backends.clone();
        div()
            .h_flex()
            .items_center()
            .gap_2()
            .child(div().w(px(18.)).child(if ix == 0 { "A" } else { "B" }))
            .child(
                ui::pill_button(("arena-slot-kind", ix), false)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _, cx| this.cycle_arena_slot_kind(ix, &backends, cx)),
                    )
                    .child(ui::agent_logo(kind, 14.))
                    .child(theme::agent_name(kind)),
            )
            .child(
                ui::pill_button(("arena-slot-model", ix), false)
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| this.cycle_arena_slot_model(ix, cx)))
                    .child(model),
            )
    };

    Some(
        div()
            .id("arena-setup-backdrop")
            .absolute()
            .inset_0()
            .bg(theme::white(0.18))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_arena_setup(cx)))
            .child(
                div()
                    .id("arena-setup")
                    .absolute()
                    .top(relative(0.16))
                    .left_0()
                    .right_0()
                    .h_flex()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .w(px(560.))
                            .v_flex()
                            .gap_3()
                            .p_4()
                            .rounded(px(14.))
                            .bg(theme::bg_raised())
                            .border_1()
                            .border_color(theme::border_strong())
                            .shadow_lg()
                            .child(div().text_size(px(16.)).font_weight(FontWeight::MEDIUM).child("Arena"))
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_SMALL))
                                    .text_color(theme::text_muted())
                                    .child("One prompt, two isolated worktrees. Each slot can use any installed CLI."),
                            )
                            .child(
                                div()
                                    .min_h(px(72.))
                                    .p_2()
                                    .rounded(px(theme::RADIUS_CONTROL))
                                    .border_1()
                                    .border_color(theme::border())
                                    .child(Input::new(&ws.arena_prompt).appearance(false).bordered(false)),
                            )
                            .child(slot_row(0, &ws.arena_slots[0], cx))
                            .child(slot_row(1, &ws.arena_slots[1], cx))
                            .child(
                                div()
                                    .h_flex()
                                    .justify_end()
                                    .gap_2()
                                    .child(
                                        ui::pill_button("arena-setup-cancel", false)
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_arena_setup(cx)))
                                            .child("Cancel"),
                                    )
                                    .child(
                                        ui::pill_button("arena-setup-start", true)
                                            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.start_arena(window, cx)))
                                            .child("Start Arena"),
                                    ),
                            ),
                    ),
            )
            .into_any_element(),
    )
}

/// Optional backend picker for Interrogate when more than one CLI is installed.
pub fn interrogate_overlay(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let pick = ws.interrogate_pick.as_ref()?;
    let backends = backends();
    Some(
        div()
            .id("interrogate-backdrop")
            .absolute()
            .inset_0()
            .bg(theme::white(0.18))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_interrogate_pick(cx)))
            .child(
                div()
                    .absolute()
                    .top(relative(0.22))
                    .left_0()
                    .right_0()
                    .h_flex()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .w(px(360.))
                            .v_flex()
                            .gap_2()
                            .p_4()
                            .rounded(px(14.))
                            .bg(theme::bg_raised())
                            .border_1()
                            .border_color(theme::border_strong())
                            .child(div().font_weight(FontWeight::MEDIUM).child("Audit diff in fresh session"))
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_SMALL))
                                    .text_color(theme::text_muted())
                                    .child("Same CLI by default. Pick another installed backend if you want."),
                            )
                            .children(backends.into_iter().map(|kind| {
                                let active = *pick == kind;
                                ui::pill_button(("interrogate-kind", kind as usize), active)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, window, cx| this.confirm_interrogate(kind, window, cx)),
                                    )
                                    .child(ui::agent_logo(kind, 14.))
                                    .child(theme::agent_name(kind))
                            }))
                            .child(
                                ui::pill_button("interrogate-default", true)
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, window, cx| {
                                            if let Some(kind) = this.interrogate_pick {
                                                this.confirm_interrogate(kind, window, cx);
                                            }
                                        }),
                                    )
                                    .child("Continue with selected CLI"),
                            ),
                    ),
            )
            .into_any_element(),
    )
}
