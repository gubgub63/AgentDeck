//! Single-CLI-first Arena: one prompt, 2 or 3 isolated worktree candidates, compare, keep winner.

use crate::i18n::{relocalize, t};
use agentdeck_core::arena::{Verdict, Winner};
use agentdeck_core::cli::{default_arena_slots_n, selectable_backends, ArenaSlot};
use agentdeck_core::worktree::DiffStat;
use agentdeck_core::AgentKind;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::arena_rounds::Round;
use super::arena_state::{
    can_launch, candidate_label, modal_phase, outside_click_closes_modal, winner_for, ArenaModalPhase,
    INTERROGATE_MODAL_MAX_W, INTERROGATE_SUBTITLE, ONLY_FINISHER,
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
    pub round: Round,
    /// The last turn of each candidate ended well.
    pub finished: Vec<bool>,
    pub verdict: Option<Verdict>,
    /// Hidden pane of the judge while it works.
    pub judge: Option<usize>,
    /// The next step, about to be taken. Dropped with the run.
    pub task: Option<Task<()>>,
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
            round: Round::Building,
            finished: vec![false; count],
            verdict: None,
            judge: None,
            task: None,
        }
    }

    /// The candidate to keep, once nothing changes in it any more.
    pub fn best(&self) -> Option<Winner> {
        self.verdict.as_ref().filter(|_| self.round == Round::Done).map(|v| v.base)
    }

    /// Where the contest is, in one line. Nothing while the candidates work.
    pub fn progress(&self) -> Option<String> {
        let verdict = self.verdict.as_ref();
        match &self.round {
            Round::Building => None,
            Round::Judging { .. } => Some(t("Un juge compare les résultats…", "A judge is comparing the results…").into()),
            Round::Grafting { .. } => {
                verdict.map(|v| tr!("{} l'emporte et reprend les bonnes idées des autres…", "{} wins and is taking the good ideas from the others…", v.base.label()))
            }
            Round::Done => verdict.map(|v| tr!("{} l'emporte. {}", "{} wins. {}", v.base.label(), reason(&v.why)).trim_end().to_string()),
        }
    }
}

/// Why the winner won: the judge's own words, or ours when there was nothing to judge.
fn reason(why: &str) -> String {
    if why == ONLY_FINISHER { t(ONLY_FINISHER, "Only candidate that finished.").into() } else { why.to_string() }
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
    let notice = live.notice.as_deref().map(relocalize);
    let compare = live.compare;
    let best = live.best();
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
    let progress = div().flex_1().min_w_0().truncate().text_size(px(theme::TEXT_TINY)).text_color(theme::text_muted());
    bar = bar.child(progress.children(live.progress())).children(notice.map(|n| {
        div().max_w(px(280.)).truncate().text_size(px(theme::TEXT_TINY)).text_color(theme::amber()).child(n)
    }));
    bar = bar.child(compare_pill(compare, cx));
    for ix in 0..count {
        if let Some(pill) = keep_pill(ix, best, cx) {
            bar = bar.child(pill);
        }
    }
    Some(
        bar.child(ui::icon_button("arena-cancel", "x", t("Fermer l'Arena", "Close Arena")).on_click(cx.listener(|this, _, window, cx| this.close_arena(window, cx))))
            .into_any_element(),
    )
}

fn compare_pill(compare: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    ui::pill_button("arena-compare", compare)
        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.toggle_arena_compare(cx)))
        .child(icon("git-compare").size_3())
        .child(t("Comparer les diffs", "Compare diffs"))
}

fn keep_pill(ix: usize, best: Option<Winner>, cx: &mut Context<Workspace>) -> Option<impl IntoElement> {
    let winner = winner_for(ix)?;
    Some(
        ui::pill_button(("arena-keep", ix), best == Some(winner))
            .on_mouse_down(MouseButton::Left, cx.listener(move |this, _, window, cx| this.keep_arena_winner(winner, window, cx)))
            .child(tr!("Garder {}", "Keep {}", winner.label())),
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
        .child(div().font_weight(FontWeight::MEDIUM).child(t("Comparer les diffs", "Compare diffs")))
        .child(div().flex_1())
        .child(ui::icon_button("arena-compare-close", "x", t("Retour aux conversations", "Back to chats")).on_click(cx.listener(|this, _, _, cx| this.toggle_arena_compare(cx))))
}

fn diff_column(label: &str, diff: &str, salt: usize) -> impl IntoElement {
    let col = div()
        .id(("arena-diff", salt))
        .flex_1()
        .min_w_0()
        .min_h_0()
        .v_flex()
        .when(salt > 0, |d| d.border_l_1().border_color(theme::border()))
        .child(div().h(px(28.)).px_3().flex_none().h_flex().items_center().text_size(px(theme::TEXT_SMALL)).child(tr!("Candidat {label}", "Candidate {label}")));
    let mut body = div().id(("arena-diff-body", salt)).flex_1().min_h_0().overflow_y_scroll().px_2().font_family(theme::MONO).text_size(px(12.));
    if diff.trim().is_empty() {
        body = body.child(div().text_color(theme::text_faint()).child(t("Pas encore de diff", "No diff yet")));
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
    let live = modal_phase(true, ws.arena_run.is_some()) == ArenaModalPhase::Live;
    let close = ui::icon_button("arena-setup-close", "x", t("Fermer  Esc", "Close  Esc"))
        .on_click(cx.listener(|this, _, _, cx| this.close_arena_setup(cx)));
    Some(
        ui::backdrop("arena-setup-backdrop")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if outside_click_closes_modal(this.arena_setup_open) {
                        this.close_arena_setup(cx);
                    }
                }),
            )
            .child(
                ui::dialog_card("arena-setup", 600.)
                    .child(ui::dialog_header("Arena", t("Donne la même tâche à plusieurs agents, puis garde le meilleur résultat.", "Give the same task to several agents, then keep the best result."), close))
                    .child(setup_body(ws, live, cx))
                    .child(setup_footer(ws, live, cx)),
            )
            .into_any_element(),
    )
}

fn setup_body(ws: &Workspace, live: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    let body = div().id("arena-setup-body").v_flex().gap_5().px_5().pt_3().pb_5().flex_1().min_h_0().overflow_y_scroll();
    if live {
        let notice = ws.arena_live.as_ref().and_then(|l| l.notice.as_deref().map(relocalize));
        let progress = ws.arena_live.as_ref().and_then(|l| l.progress());
        body.child(live_task_preview(ws)).child(live_cards(ws, cx)).children(
            progress.map(|p| div().text_size(px(theme::TEXT_UI)).child(p)),
        ).children(
            notice.map(|n| div().text_size(px(theme::TEXT_SMALL)).text_color(theme::amber()).child(n)),
        )
    } else {
        body.child(setup_prompt(ws)).child(setup_candidates(ws, cx))
    }
}

/// Footer hint: a failed launch in amber, a missing prerequisite in plain text.
fn setup_hint(ws: &Workspace, cx: &App) -> Option<Div> {
    let (text, color) = match ws.arena_setup_error.as_deref().map(relocalize) {
        Some(err) => (err, theme::amber()),
        None => {
            let prompt = ws.arena_prompt.read(cx).value().to_string();
            let reason = launch_blocked_reason(&prompt, ws.selected.is_some(), selected_is_git(ws), ws.arena_candidate_count)?;
            (reason.to_string(), theme::text_muted())
        }
    };
    Some(div().text_size(px(theme::TEXT_SMALL)).text_color(color).child(text))
}

fn selected_is_git(ws: &Workspace) -> bool {
    ws.selected.and_then(|i| ws.projects.get(i)).map(|e| agentdeck_core::worktree::is_git_repo(&e.project.path)).unwrap_or(false)
}

fn setup_candidates(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let count = ws.arena_candidate_count;
    let segments = ui::segmented_text(
        vec![
            TextSegment { id: "arena-count-2", label: "2", active: count == 2 },
            TextSegment { id: "arena-count-3", label: "3", active: count == 3 },
        ],
        {
            let entity = cx.entity().downgrade();
            move |ix, _, cx| {
                let n = if ix == 0 { 2 } else { 3 };
                entity.update(cx, |this, cx| this.set_arena_candidate_count(n, cx)).ok();
            }
        },
    );
    let backends = backends();
    let mut rows = Vec::new();
    for (ix, slot) in ws.arena_slots.iter().take(count).enumerate() {
        rows.push(slot_row(ix, slot, ws.arena_secondary_cli, &backends, cx));
    }
    div()
        .v_flex()
        .gap_2()
        .child(div().h_flex().items_center().justify_between().child(ui::field_label(t("Candidats", "Candidates"))).child(segments))
        .child(ui::row_group(rows))
        .when(secondary_cli_available(&agentdeck_core::cli::installed_clis()), |d| d.child(setup_secondary_row(ws, cx)))
        .child(
            div()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_faint())
                .child(t("Chaque candidat travaille dans sa propre worktree Git, à partir du même commit. Un juge compare ensuite les résultats, et le meilleur reprend les bonnes idées des autres.", "Each candidate works in its own Git worktree, from the same commit. A judge then compares the results, and the best one takes the good ideas from the others.")),
        )
}

fn setup_secondary_row(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .id("arena-secondary-cli")
        .py_1()
        .h_flex()
        .items_center()
        .gap_3()
        .cursor_pointer()
        .on_click(cx.listener(|this, _, _, cx| this.toggle_arena_secondary_cli(cx)))
        .child(div().flex_1().min_w_0().text_size(px(theme::TEXT_UI)).child(t("Mélanger Claude et Codex", "Mix Claude and Codex")))
        .child(ui::switch(ws.arena_secondary_cli))
}

fn setup_prompt(ws: &Workspace) -> impl IntoElement {
    div().v_flex().gap_2().child(ui::field_label(t("Tâche", "Task"))).child(
        div()
            .min_h(px(112.))
            .p_1()
            .rounded(px(theme::RADIUS_CONTROL))
            .bg(theme::bg_field())
            .border_1()
            .border_color(theme::border_strong())
            .child(Textarea::new(&ws.arena_prompt).appearance(false).bordered(false)),
    )
}

fn live_task_preview(ws: &Workspace) -> impl IntoElement {
    let preview = ws.arena_run.as_ref().map(|r| r.prompt.clone()).unwrap_or_default();
    div()
        .v_flex()
        .gap_2()
        .child(ui::field_label(t("Tâche", "Task")))
        .child(div().p_3().rounded(px(theme::RADIUS_CARD)).bg(theme::bg_surface()).border_1().border_color(theme::border()).text_size(px(theme::TEXT_UI)).child(preview))
}

fn live_cards(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let count = ws.arena_run.as_ref().map(|r| r.candidate_count()).unwrap_or(0);
    let mut rows = Vec::new();
    for ix in 0..count {
        rows.push(live_candidate_card(ws, ix, cx));
    }
    div().v_flex().gap_2().child(ui::field_label(t("Candidats", "Candidates"))).child(ui::row_group(rows))
}

fn setup_footer(ws: &Workspace, live: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    if live {
        return ui::dialog_footer().justify_end().child(
            ui::primary_button("arena-live-done", t("Voir les volets", "View panes"), true)
                .on_click(cx.listener(|this, _, _, cx| this.close_arena_setup(cx))),
        );
    }
    let prompt = ws.arena_prompt.read(cx).value().to_string();
    let can_start = can_launch(&prompt, ws.selected.is_some(), selected_is_git(ws), ws.arena_candidate_count);
    ui::dialog_footer()
        .child(div().flex_1().min_w_0().children(setup_hint(ws, cx)))
        .child(ui::ghost_button("arena-setup-cancel", t("Annuler", "Cancel")).on_click(cx.listener(|this, _, _, cx| this.close_arena_setup(cx))))
        .child(ui::primary_button("arena-setup-start", t("Lancer l'Arena", "Launch Arena"), can_start).when(can_start, |d| {
            d.on_click(cx.listener(|this, _, window, cx| this.start_arena(window, cx)))
        }))
}

fn slot_row(ix: usize, slot: &ArenaSlot, secondary: bool, backends: &[AgentKind], cx: &mut Context<Workspace>) -> AnyElement {
    let kind = slot.kind;
    let model = match slot.model.as_deref() {
        None => t("Modèle par défaut", "Default model").to_string(),
        Some(id) => crate::chat_pane::default_models(kind)
            .into_iter()
            .find(|m| m.id == id)
            .map_or_else(|| id.to_string(), |m| m.display_name),
    };
    let backends = backends.to_vec();
    let cli = div().h_flex().items_center().gap_1p5().child(ui::agent_logo(kind, 16.)).child(theme::agent_name(kind));
    div()
        .h(px(46.))
        .pl_3()
        .pr_2()
        .h_flex()
        .items_center()
        .gap_2()
        .text_size(px(theme::TEXT_UI))
        .child(letter_badge(candidate_label(ix)))
        .child(if secondary {
            picker_button(("arena-slot-kind", ix), cli)
                .on_click(cx.listener(move |this, _, _, cx| this.cycle_arena_slot_kind(ix, &backends, cx)))
                .into_any_element()
        } else {
            div().px_2().child(cli).into_any_element()
        })
        .child(div().flex_1())
        .child(
            picker_button(("arena-slot-model", ix), div().child(model))
                .on_click(cx.listener(move |this, _, _, cx| this.cycle_arena_slot_model(ix, cx))),
        )
        .into_any_element()
}

/// Value that changes on click; the double chevron says so.
fn picker_button(id: impl Into<ElementId>, value: Div) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px_2()
        .rounded(px(theme::RADIUS_SM))
        .h_flex()
        .items_center()
        .gap_1p5()
        .cursor_pointer()
        .text_color(theme::text())
        .hover(|d| d.bg(theme::bg_hover()))
        .active(|d| d.bg(theme::bg_selected()))
        .child(value)
        .child(icon("chevrons-up-down").size_3().text_color(theme::text_faint()))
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
        .p_3()
        .child(live_card_header(label, kind, &status))
        .child(live_card_meta(&branch, &stat))
        .child(live_card_actions(ix, live.and_then(|l| l.best()), cx))
        .into_any_element()
}

fn live_card_header(label: &'static str, kind: AgentKind, status: &str) -> impl IntoElement {
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .child(letter_badge(label))
        .child(ui::agent_logo(kind, 14.))
        .child(div().text_size(px(theme::TEXT_UI)).child(tr!("Candidat {label}", "Candidate {label}")))
        .child(div().flex_1())
        .child(ui::dot(status_color(status), 7.))
        .child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(status.to_string()))
}

fn live_card_meta(branch: &str, stat: &DiffStat) -> impl IntoElement {
    let files = tr!("{} file{}", "{} file{}", stat.files, if stat.files == 1 { "" } else { "s" });
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .child(ui::badge(if branch.is_empty() { "worktree".to_string() } else { branch.to_string() }, theme::text_muted()))
        .child(div().font_family(theme::MONO).text_size(px(theme::TEXT_SMALL)).text_color(theme::diff_add()).child(format!("+{}", stat.adds)))
        .child(div().font_family(theme::MONO).text_size(px(theme::TEXT_SMALL)).text_color(theme::diff_del()).child(format!("-{}", stat.dels)))
        .child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(files))
}

fn live_card_actions(ix: usize, best: Option<Winner>, cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .pt_1()
        .child(ui::outline_button(("arena-inspect", ix), t("Voir le diff", "View diff")).on_click(cx.listener(move |this, _, _, cx| this.inspect_arena_candidate(ix, cx))))
        .child(
            ui::outline_button(("arena-interrogate", ix), t("Auditer", "Audit"))
                .on_click(cx.listener(move |this, _, window, cx| this.interrogate_arena_candidate(ix, window, cx))),
        )
        .child(div().flex_1())
        .children(winner_for(ix).map(|winner| {
            let id = ("arena-keep-card", ix);
            // Once the judge spoke, only its choice stands out.
            if best.is_none_or(|b| b == winner) { ui::primary_button(id, t("Garder", "Keep"), true) } else { ui::outline_button(id, t("Garder", "Keep")) }
                .on_click(cx.listener(move |this, _, window, cx| this.keep_arena_winner(winner, window, cx)))
        }))
}

/// Optional backend picker for Interrogate when more than one CLI is installed.
pub fn interrogate_overlay(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let pick = *ws.interrogate_pick.as_ref()?;
    let close = ui::icon_button("interrogate-close", "x", t("Fermer  Esc", "Close  Esc"))
        .on_click(cx.listener(|this, _, _, cx| this.close_interrogate_pick(cx)));
    let mut rows = Vec::new();
    for kind in backends() {
        rows.push(interrogate_choice(kind, pick == kind, cx));
    }
    Some(
        ui::backdrop("interrogate-backdrop")
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_interrogate_pick(cx)))
            .child(
                ui::dialog_card("interrogate-card", INTERROGATE_MODAL_MAX_W)
                    .child(ui::dialog_header(t("Auditer", "Audit"), t(INTERROGATE_SUBTITLE, "A fresh agent reviews this diff. You can edit the prompt before sending."), close))
                    .child(div().px_5().pt_3().pb_5().child(ui::row_group(rows)))
                    .child(
                        ui::dialog_footer()
                            .justify_end()
                            .child(
                                ui::ghost_button("interrogate-cancel", t("Annuler", "Cancel"))
                                    .on_click(cx.listener(|this, _, _, cx| this.close_interrogate_pick(cx))),
                            )
                            .child(ui::primary_button("interrogate-default", t("Continuer", "Continue"), true).on_click(cx.listener(
                                move |this, _, window, cx| this.confirm_interrogate(pick, window, cx),
                            ))),
                    ),
            )
            .into_any_element(),
    )
}

fn interrogate_choice(kind: AgentKind, active: bool, cx: &mut Context<Workspace>) -> AnyElement {
    div()
        .id(("interrogate-kind", kind as usize))
        .h(px(46.))
        .px_3()
        .h_flex()
        .items_center()
        .gap_3()
        .cursor_pointer()
        .when(active, |d| d.bg(theme::bg_selected()))
        .when(!active, |d| d.hover(|d| d.bg(theme::bg_hover())))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.interrogate_pick = Some(kind);
            cx.notify();
        }))
        .child(ui::agent_logo(kind, 18.))
        .child(div().flex_1().text_size(px(theme::TEXT_UI)).child(theme::agent_name(kind)))
        .when(active, |d| d.child(icon("check").size_4()))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{reason, ONLY_FINISHER};

    #[test]
    fn the_judge_is_quoted_as_it_wrote() {
        assert_eq!(reason("No result: B"), "No result: B");
        crate::i18n::set_language(crate::i18n::Language::En);
        assert_eq!(reason(ONLY_FINISHER), "Only candidate that finished.");
        assert_eq!(reason("Conflit : A casse l'export"), "Conflit : A casse l'export");
    }
}
