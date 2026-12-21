//! Single-CLI-first Arena: one prompt, 2 or 3 isolated worktree candidates, compare, keep winner.

use agentdeck_core::cli::{default_arena_slots_n, selectable_backends, ArenaSlot};
use agentdeck_core::worktree::DiffStat;
use agentdeck_core::AgentKind;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::arena_state::{
    can_launch, candidate_label, modal_phase, outside_click_closes_modal, winner_for, ArenaModalPhase,
    INTERROGATE_MODAL_MAX_W, INTERROGATE_SUBTITLE,
};

pub use super::arena_state::{clamp_candidate_count, escape_closes_modal, launch_blocked_reason, secondary_cli_available};
use crate::theme;
use crate::ui::{self, icon, TextSegment};
use crate::workspace::Workspace;

/// Live Arena UI state owned by the workspace.
pub struct ArenaLive {
    pub compare: bool,
    pub stats: Vec<DiffStat>,
    pub status: Vec<String>,
    pub branches: Vec<String>,
    pub notice: Option<String>,
    pub diffs: Vec<String>,
}

impl ArenaLive {
    pub fn for_run(count: usize, branches: Vec<String>) -> Self {
        Self {
            compare: false,
            stats: vec![DiffStat::default(); count],
            status: vec!["starting".into(); count],
            branches,
            notice: None,
            diffs: vec![String::new(); count],
        }
    }
}

impl Default for ArenaLive {
    fn default() -> Self {
        Self::for_run(2, vec![String::new(), String::new()])
    }
}

pub fn default_slots_for(active: Option<AgentKind>, count: usize) -> Vec<ArenaSlot> {
    default_arena_slots_n(clamp_candidate_count(count), active, &agentdeck_core::cli::installed_clis())
}

pub fn backends() -> Vec<AgentKind> {
    selectable_backends(&agentdeck_core::cli::installed_clis())
}

/// Compact status / diff-stat bar shown above the Arena columns.
pub fn status_bar(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let live = ws.arena_live.as_ref()?;
    let count = live.stats.len();
    let stats = live.stats.clone();
    let status = live.status.clone();
    let notice = live.notice.clone();
    let compare = live.compare;
    let mut bar = div()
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
        .child(div().text_size(px(theme::TEXT_SMALL)).font_weight(FontWeight::MEDIUM).child("Arena"));
    for ix in 0..count {
        let st = status.get(ix).cloned().unwrap_or_default();
        let stat = stats.get(ix).cloned().unwrap_or_default();
        bar = bar.child(slot_chip(candidate_label(ix), &st, &stat));
    }
    bar = bar.child(div().flex_1()).children(notice.map(|n| {
        div().max_w(px(280.)).truncate().text_size(px(theme::TEXT_TINY)).text_color(theme::amber()).child(n)
    }));
    bar = bar.child(compare_pill(compare, cx));
    for ix in 0..count {
        if let Some(pill) = keep_pill(ix, cx) {
            bar = bar.child(pill);
        }
    }
    Some(
        bar.child(ui::icon_button("arena-cancel", "x", "Close Arena").on_click(cx.listener(|this, _, window, cx| this.close_arena(window, cx))))
            .into_any_element(),
    )
}

fn compare_pill(compare: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    ui::pill_button("arena-compare", compare)
        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.toggle_arena_compare(cx)))
        .child(icon("git-compare").size_3())
        .child("Diff Compare")
}

fn keep_pill(ix: usize, cx: &mut Context<Workspace>) -> Option<impl IntoElement> {
    let winner = winner_for(ix)?;
    Some(
        ui::pill_button(("arena-keep", ix), false)
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| this.keep_arena_winner(winner, window, cx)))
            .child(format!("Keep {}", winner.label())),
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
        .child(div().font_family(theme::MONO).text_color(theme::text_faint()).child(stat.pill()))
}

/// Side-by-side unified diffs of every candidate versus the Arena base commit.
pub fn compare_overlay(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let live = ws.arena_live.as_ref()?;
    if !live.compare {
        return None;
    }
    let mut cols = div().flex_1().min_h_0().flex();
    for (ix, diff) in live.diffs.iter().enumerate() {
        cols = cols.child(diff_column(candidate_label(ix), diff, ix));
    }
    Some(
        div()
            .id("arena-compare-overlay")
            .absolute()
            .inset_0()
            .bg(theme::bg_chat())
            .v_flex()
            .child(compare_header(cx))
            .child(cols)
            .into_any_element(),
    )
}

fn compare_header(cx: &mut Context<Workspace>) -> impl IntoElement {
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
        .child(ui::icon_button("arena-compare-close", "x", "Back to transcripts").on_click(cx.listener(|this, _, _, cx| this.toggle_arena_compare(cx))))
}

fn diff_column(label: &str, diff: &str, salt: usize) -> impl IntoElement {
    let col = div()
        .id(("arena-diff", salt))
        .flex_1()
        .min_w_0()
        .min_h_0()
        .v_flex()
        .when(salt > 0, |d| d.border_l_1().border_color(theme::border()))
        .child(div().h(px(28.)).px_3().flex_none().h_flex().items_center().text_size(px(theme::TEXT_SMALL)).child(format!("Candidate {label}")));
    let mut body = div().id(("arena-diff-body", salt)).flex_1().min_h_0().overflow_y_scroll().px_2().font_family(theme::MONO).text_size(px(12.));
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
    col.child(body)
}

fn section_label(text: &'static str) -> Div {
    div().text_size(px(theme::TEXT_TINY)).font_weight(FontWeight::MEDIUM).text_color(theme::text_faint()).child(text)
}

fn hairline() -> Div {
    div().h(px(1.)).w_full().bg(theme::border())
}

fn ghost_button(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px_3()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .cursor_pointer()
        .text_size(px(theme::TEXT_UI))
        .text_color(theme::text_muted())
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
        .active(|d| d.bg(theme::bg_selected()))
        .child(label)
}

fn primary_button(id: impl Into<ElementId>, label: &'static str, enabled: bool) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px_3()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .text_size(px(theme::TEXT_UI))
        .font_weight(FontWeight::MEDIUM)
        .when(enabled, |d| d.cursor_pointer().bg(theme::primary()).text_color(theme::on_primary()).hover(|d| d.opacity(0.92)).active(|d| d.opacity(0.84)))
        .when(!enabled, |d| d.bg(theme::bg_selected()).text_color(theme::text_faint()).cursor_default())
        .child(label)
}

fn secondary_action(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(26.))
        .px_2()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .cursor_pointer()
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::text_muted())
        .border_1()
        .border_color(theme::border())
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()).border_color(theme::border_strong()))
        .child(label)
}

fn status_color(status: &str) -> Hsla {
    match status {
        "working" | "starting" => theme::amber(),
        "approval" => theme::blue(),
        "error" => theme::red(),
        "idle" => theme::green(),
        _ => theme::text_faint(),
    }
}

fn letter_badge(label: &'static str) -> Div {
    div()
        .flex_none()
        .size(px(22.))
        .rounded(px(theme::RADIUS_SM))
        .bg(theme::bg_selected())
        .h_flex()
        .items_center()
        .justify_center()
        .text_size(px(theme::TEXT_TINY))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label)
}

/// Arena sheet: setup before launch, candidate cards while a run is live.
pub fn setup_overlay(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    if !ws.arena_setup_open {
        return None;
    }
    Some(
        div()
            .id("arena-setup-backdrop")
            .absolute()
            .inset_0()
            .bg(theme::white(0.28))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if outside_click_closes_modal(this.arena_setup_open) {
                        this.close_arena_setup(cx);
                    }
                }),
            )
            .child(setup_center(ws, cx))
            .into_any_element(),
    )
}

fn setup_center(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .id("arena-setup-center")
        .absolute()
        .inset_0()
        .px_4()
        .py_6()
        .h_flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(setup_card(ws, cx))
}

fn setup_card(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let live = modal_phase(true, ws.arena_run.is_some()) == ArenaModalPhase::Live;
    div()
        .id("arena-setup")
        .w_full()
        .max_w(px(640.))
        .max_h(relative(0.88))
        .v_flex()
        .rounded(px(theme::RADIUS_COMPOSER))
        .bg(theme::bg_raised())
        .border_1()
        .border_color(theme::border_strong())
        .shadow_lg()
        .overflow_hidden()
        .child(setup_header(cx))
        .child(hairline())
        .child(setup_body(ws, live, cx))
        .child(hairline())
        .child(setup_footer(ws, live, cx))
}

fn setup_header(cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .h_flex()
        .items_start()
        .gap_3()
        .px_5()
        .pt_4()
        .pb_3()
        .child(
            div()
                .v_flex()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Arena"))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child("Run parallel isolated worktree candidates and compare diffs."),
                ),
        )
        .child(ui::icon_button("arena-setup-close", "x", "Close  Esc").on_click(cx.listener(|this, _, _, cx| this.close_arena_setup(cx))))
}

fn setup_body(ws: &Workspace, live: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    let mut body = div().id("arena-setup-body").v_flex().gap_4().px_5().py_4().flex_1().min_h_0().overflow_y_scroll();
    if live {
        body = body.child(live_task_preview(ws));
        body = body.child(live_cards(ws, cx));
        if let Some(notice) = ws.arena_live.as_ref().and_then(|l| l.notice.clone()) {
            body = body.child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::amber()).child(notice));
        }
    } else {
        body = body.child(setup_count_section(ws, cx));
        if secondary_cli_available(&agentdeck_core::cli::installed_clis()) {
            body = body.child(setup_secondary_row(ws, cx));
        }
        body = body.child(setup_slots(ws, cx));
        body = body.child(setup_prompt(ws));
        if let Some(err) = setup_error(ws, cx) {
            body = body.child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::amber()).child(err));
        }
    }
    body
}

fn setup_error(ws: &Workspace, cx: &App) -> Option<String> {
    if let Some(err) = ws.arena_setup_error.clone() {
        return Some(err);
    }
    let prompt = ws.arena_prompt.read(cx).value().to_string();
    let has_project = ws.selected.is_some();
    let is_git = selected_is_git(ws);
    launch_blocked_reason(&prompt, has_project, is_git, ws.arena_candidate_count).map(|s| s.to_string())
}

fn selected_is_git(ws: &Workspace) -> bool {
    ws.selected.and_then(|i| ws.projects.get(i)).map(|e| agentdeck_core::worktree::is_git_repo(&e.project.path)).unwrap_or(false)
}

fn setup_count_section(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let count = ws.arena_candidate_count;
    let segments = ui::segmented_text(
        vec![
            TextSegment { id: "arena-count-2", label: "2 candidates", active: count == 2 },
            TextSegment { id: "arena-count-3", label: "3 candidates", active: count == 3 },
        ],
        {
            let entity = cx.entity().downgrade();
            move |ix, _, cx| {
                let n = if ix == 0 { 2 } else { 3 };
                entity.update(cx, |this, cx| this.set_arena_candidate_count(n, cx)).ok();
            }
        },
    );
    div()
        .v_flex()
        .gap_2()
        .child(section_label("Candidates"))
        .child(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .v_flex()
                        .gap_1()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_size(px(theme::TEXT_UI)).child("Parallel isolated runs"))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(theme::text_muted())
                                .child("Each candidate gets its own Git worktree from the same HEAD."),
                        ),
                )
                .child(segments),
        )
}

fn setup_secondary_row(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let on = ws.arena_secondary_cli;
    div()
        .h_flex()
        .items_center()
        .justify_between()
        .gap_3()
        .px_3()
        .py_2()
        .rounded(px(theme::RADIUS_CARD))
        .bg(theme::bg_surface())
        .border_1()
        .border_color(theme::border())
        .child(
            div()
                .v_flex()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .child(div().text_size(px(theme::TEXT_UI)).child("Secondary CLI"))
                        .child(ui::badge("Optional", theme::text_faint())),
                )
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child("Off by default. Every candidate stays on the active CLI until you turn this on."),
                ),
        )
        .child(
            ui::pill_button("arena-secondary-cli", on)
                .h(px(26.))
                .px_2()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.toggle_arena_secondary_cli(cx)))
                .child(if on { "On" } else { "Off" }),
        )
}

fn setup_slots(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let backends = backends();
    let mut col = div().v_flex().gap_2().child(section_label("Slots"));
    for ix in 0..ws.arena_candidate_count {
        col = col.child(slot_setup_card(ix, ws.arena_slots.get(ix), ws.arena_secondary_cli, &backends, cx));
    }
    col
}

fn setup_prompt(ws: &Workspace) -> impl IntoElement {
    div()
        .v_flex()
        .gap_2()
        .child(section_label("Task"))
        .child(
            div()
                .min_h(px(108.))
                .p_3()
                .rounded(px(theme::RADIUS_COMPOSER))
                .bg(theme::bg_field())
                .border_1()
                .border_color(theme::border_strong())
                .child(Textarea::new(&ws.arena_prompt).appearance(false).bordered(false)),
        )
        .child(div().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child("Sent verbatim. AgentDeck does not add a hidden system prompt."))
}

fn live_task_preview(ws: &Workspace) -> impl IntoElement {
    let preview = ws.arena_run.as_ref().map(|r| r.prompt.clone()).unwrap_or_default();
    div()
        .v_flex()
        .gap_2()
        .child(section_label("Task"))
        .child(div().p_3().rounded(px(theme::RADIUS_CARD)).bg(theme::bg_surface()).border_1().border_color(theme::border()).text_size(px(theme::TEXT_UI)).child(preview))
}

fn live_cards(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let count = ws.arena_run.as_ref().map(|r| r.candidate_count()).unwrap_or(0);
    let mut col = div().v_flex().gap_2().child(section_label("Candidates"));
    for ix in 0..count {
        col = col.child(live_candidate_card(ws, ix, cx));
    }
    col
}

fn setup_footer(ws: &Workspace, live: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    if live {
        return div()
            .h_flex()
            .items_center()
            .justify_end()
            .gap_2()
            .px_5()
            .py_3()
            .child(ghost_button("arena-live-cancel", "Cancel").on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_arena_setup(cx))))
            .child(primary_button("arena-live-done", "View panes", true).on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_arena_setup(cx))))
            .into_any_element();
    }
    let prompt = ws.arena_prompt.read(cx).value().to_string();
    let can_start = can_launch(&prompt, ws.selected.is_some(), selected_is_git(ws), ws.arena_candidate_count);
    div()
        .h_flex()
        .items_center()
        .justify_end()
        .gap_2()
        .px_5()
        .py_3()
        .child(ghost_button("arena-setup-cancel", "Cancel").on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_arena_setup(cx))))
        .child(primary_button("arena-setup-start", "Launch Arena", can_start).when(can_start, |d| {
            d.on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.start_arena(window, cx)))
        }))
        .into_any_element()
}

fn slot_setup_card(ix: usize, slot: Option<&ArenaSlot>, secondary: bool, backends: &[AgentKind], cx: &mut Context<Workspace>) -> AnyElement {
    let Some(slot) = slot else {
        return div().into_any_element();
    };
    let kind = slot.kind;
    let model = slot.model.clone().unwrap_or_else(|| "default".into());
    let backends = backends.to_vec();
    let hint = if secondary { "CLI can differ per candidate" } else { "Same CLI as the other candidates" };
    div()
        .h_flex()
        .items_center()
        .gap_3()
        .px_3()
        .py_2()
        .rounded(px(theme::RADIUS_CARD))
        .bg(theme::bg_surface())
        .border_1()
        .border_color(theme::border())
        .child(letter_badge(candidate_label(ix)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .v_flex()
                .gap_1()
                .child(div().text_size(px(theme::TEXT_UI)).child(format!("Candidate {}", candidate_label(ix))))
                .child(div().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(hint)),
        )
        .child(slot_kind_pill(ix, kind, secondary, backends, cx))
        .child(
            ui::pill_button(("arena-slot-model", ix), false)
                .h(px(26.))
                .px_2()
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| this.cycle_arena_slot_model(ix, cx)))
                .child(model),
        )
        .into_any_element()
}

fn slot_kind_pill(ix: usize, kind: AgentKind, secondary: bool, backends: Vec<AgentKind>, cx: &mut Context<Workspace>) -> impl IntoElement {
    ui::pill_button(("arena-slot-kind", ix), false)
        .h(px(26.))
        .px_2()
        .when(secondary, |d| {
            d.on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| this.cycle_arena_slot_kind(ix, &backends, cx)))
        })
        .child(ui::agent_logo(kind, 14.))
        .child(theme::agent_name(kind))
}

fn live_candidate_card(ws: &Workspace, ix: usize, cx: &mut Context<Workspace>) -> AnyElement {
    let live = ws.arena_live.as_ref();
    let run = ws.arena_run.as_ref();
    let label = candidate_label(ix);
    let status = live.and_then(|l| l.status.get(ix)).cloned().unwrap_or_else(|| "starting".into());
    let stat = live.and_then(|l| l.stats.get(ix)).cloned().unwrap_or_default();
    let branch = live
        .and_then(|l| l.branches.get(ix))
        .cloned()
        .or_else(|| run.and_then(|r| r.worktrees.get(ix).map(|w| w.branch.clone())))
        .unwrap_or_default();
    let kind = run.and_then(|r| r.slots.get(ix).map(|s| s.kind)).unwrap_or(AgentKind::Claude);
    div()
        .v_flex()
        .gap_2()
        .px_3()
        .py_3()
        .rounded(px(theme::RADIUS_CARD))
        .bg(theme::bg_surface())
        .border_1()
        .border_color(theme::border())
        .child(live_card_header(label, kind, &status))
        .child(live_card_meta(&branch, &stat))
        .child(live_card_actions(ix, cx))
        .into_any_element()
}

fn live_card_header(label: &'static str, kind: AgentKind, status: &str) -> impl IntoElement {
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .child(letter_badge(label))
        .child(ui::agent_logo(kind, 14.))
        .child(div().text_size(px(theme::TEXT_UI)).child(format!("Candidate {label}")))
        .child(div().flex_1())
        .child(ui::dot(status_color(status), 7.))
        .child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(status.to_string()))
}

fn live_card_meta(branch: &str, stat: &DiffStat) -> impl IntoElement {
    let files = format!("{} file{}", stat.files, if stat.files == 1 { "" } else { "s" });
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .child(ui::badge(if branch.is_empty() { "worktree".to_string() } else { branch.to_string() }, theme::text_muted()))
        .child(div().font_family(theme::MONO).text_size(px(theme::TEXT_SMALL)).text_color(theme::diff_add()).child(format!("+{}", stat.adds)))
        .child(div().font_family(theme::MONO).text_size(px(theme::TEXT_SMALL)).text_color(theme::diff_del()).child(format!("-{}", stat.dels)))
        .child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(files))
}

fn live_card_actions(ix: usize, cx: &mut Context<Workspace>) -> impl IntoElement {
    let mut row = div()
        .h_flex()
        .items_center()
        .gap_2()
        .child(secondary_action(("arena-inspect", ix), "Inspect diff").on_mouse_down(MouseButton::Left, cx.listener(move |this, _, _, cx| this.inspect_arena_candidate(ix, cx))))
        .child(
            secondary_action(("arena-interrogate", ix), "Interrogate")
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| this.interrogate_arena_candidate(ix, window, cx))),
        )
        .child(div().flex_1());
    if let Some(winner) = winner_for(ix) {
        row = row.child(
            primary_button(("arena-keep-card", ix), "Keep Winner", true)
                .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| this.keep_arena_winner(winner, window, cx))),
        );
    }
    row
}

/// Optional backend picker for Interrogate when more than one CLI is installed.
pub fn interrogate_overlay(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let pick = *ws.interrogate_pick.as_ref()?;
    Some(
        div()
            .id("interrogate-backdrop")
            .absolute()
            .inset_0()
            .bg(theme::white(0.28))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_interrogate_pick(cx)))
            .child(interrogate_center(pick, cx))
            .into_any_element(),
    )
}

fn interrogate_center(pick: AgentKind, cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .px_6()
        .py_6()
        .h_flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(interrogate_card(pick, cx))
}

fn interrogate_card(pick: AgentKind, cx: &mut Context<Workspace>) -> impl IntoElement {
    let mut choices = div().v_flex().gap_2().px_5().py_4();
    for kind in backends() {
        choices = choices.child(interrogate_choice(kind, pick == kind, cx));
    }
    div()
        .w_full()
        .max_w(px(INTERROGATE_MODAL_MAX_W))
        .v_flex()
        .rounded(px(theme::RADIUS_COMPOSER))
        .bg(theme::bg_raised())
        .border_1()
        .border_color(theme::border_strong())
        .shadow_lg()
        .overflow_hidden()
        .child(interrogate_header(cx))
        .child(hairline())
        .child(choices)
        .child(hairline())
        .child(interrogate_footer(cx))
}

fn interrogate_header(cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .h_flex()
        .items_start()
        .gap_3()
        .px_5()
        .pt_4()
        .pb_3()
        .child(
            div()
                .v_flex()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child("Interrogate"))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .whitespace_normal()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(INTERROGATE_SUBTITLE),
                ),
        )
        .child(
            div()
                .flex_none()
                .child(ui::icon_button("interrogate-close", "x", "Close  Esc").on_click(cx.listener(|this, _, _, cx| this.close_interrogate_pick(cx)))),
        )
}

fn interrogate_choice(kind: AgentKind, active: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    ui::pill_button(("interrogate-kind", kind as usize), active)
        .h(px(28.))
        .px_2()
        .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| this.confirm_interrogate(kind, window, cx)))
        .child(ui::agent_logo(kind, 14.))
        .child(theme::agent_name(kind))
}

fn interrogate_footer(cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .h_flex()
        .justify_end()
        .gap_2()
        .px_5()
        .py_3()
        .child(ghost_button("interrogate-cancel", "Cancel").on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_interrogate_pick(cx))))
        .child(primary_button("interrogate-default", "Continue", true).on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, window, cx| {
                if let Some(kind) = this.interrogate_pick {
                    this.confirm_interrogate(kind, window, cx);
                }
            }),
        ))
}
