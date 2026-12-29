//! Single-CLI-first Arena: one prompt, 2 or 3 isolated worktree candidates, compare, keep winner.

use crate::i18n::{relocalize, t};
use agentdeck_core::arena::{Verdict, Winner};
use agentdeck_core::cli::{default_arena_slots_n, selectable_backends, ArenaSlot};
use agentdeck_core::worktree::DiffStat;
use agentdeck_core::AgentKind;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Textarea;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::arena_rounds::Round;
use super::arena_state::{
    candidate_label, winner_for, INTERROGATE_MODAL_MAX_W, INTERROGATE_SUBTITLE, MAX_CANDIDATES, MIN_CANDIDATES, ONLY_FINISHER,
};

pub use super::arena_state::{clamp_candidate_count, launch_blocked_reason};
use crate::avatar::{self, AvatarCue, AvatarKind, AvatarPose};
use crate::changes::delta;
use crate::diff_notes::{parse_unified, DiffLineKind};
use crate::session::Status;
use crate::theme;
use crate::ui::{self, icon};
use crate::activity::Phase; use crate::working::face_pose;
use crate::workspace::Workspace;

/// Live Arena UI state owned by the workspace.
pub struct ArenaLive {
    pub compare: bool,
    pub stats: Vec<DiffStat>,
    pub notice: Option<String>,
    pub diffs: Vec<String>,
    pub round: Round,
    /// The last turn of each candidate ended well.
    pub finished: Vec<bool>,
    pub verdict: Option<Verdict>,
    /// Hidden pane of the judge while it works.
    pub judge: Option<usize>,
    /// One click asked to close: the next one throws the work away.
    pub closing: bool,
    /// The next step, about to be taken. Dropped with the run.
    pub task: Option<Task<()>>,
}

/// Why the winner won: the judge's own words, or ours when there was nothing to judge.
fn reason(why: &str) -> String {
    if why == ONLY_FINISHER { t(ONLY_FINISHER, "Only candidate that finished.").into() } else { why.to_string() }
}

impl ArenaLive {
    pub fn for_run(count: usize) -> Self {
        Self {
            compare: false,
            stats: vec![DiffStat::default(); count],
            notice: None,
            diffs: vec![String::new(); count],
            round: Round::Building,
            finished: vec![false; count],
            verdict: None,
            judge: None,
            closing: false,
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

pub fn default_slots_for(active: Option<AgentKind>, count: usize) -> Vec<ArenaSlot> {
    default_arena_slots_n(clamp_candidate_count(count), active, &agentdeck_core::cli::installed_clis())
}

pub fn backends() -> Vec<AgentKind> {
    selectable_backends(&agentdeck_core::cli::installed_clis())
}

/// The planet of each candidate, by index.
const PLANETS: [AvatarKind; 3] = [AvatarKind::Mars, AvatarKind::Earth, AvatarKind::Venus];

fn planet(ix: usize, pose: AvatarPose, cue: AvatarCue, size: f32) -> impl IntoElement {
    div().flex_none().size(px(size)).child(avatar::render_at(PLANETS[ix % PLANETS.len()], pose, cue, size))
}

/// The planet of a candidate, at rest.
pub fn planet_mark(ix: usize, size: f32) -> impl IntoElement {
    planet(ix, AvatarPose::default(), AvatarCue::None, size)
}

/// In French and in English.
const STEPS: [(&str, &str); 4] = [("Construction", "Build"), ("Jugement", "Judging"), ("Finition", "Polish"), ("Résultat", "Result")];

/// What comes after the build, told while the candidates work.
const NEXT: (&str, &str) = (
    "Chacun fait la tâche dans sa copie. Ensuite un juge les compare, et le meilleur reprend les bonnes idées des autres.",
    "Each does the task in its own copy. Then a judge compares them, and the best one takes the good ideas from the others.",
);

fn step_of(round: &Round) -> usize {
    match round {
        Round::Building => 0,
        Round::Judging { .. } => 1,
        Round::Grafting { .. } => 2,
        Round::Done => 3,
    }
}

/// What a candidate is doing, its colour, and the face its planet makes.
fn candidate_look(ix: usize, status: Status, live: &ArenaLive) -> (&'static str, Hsla, Phase) {
    let finished = live.finished.get(ix).copied().unwrap_or(false);
    match status {
        Status::WaitingApproval => (t("Attend ton accord", "Needs your approval"), theme::amber(), Phase::Waiting),
        Status::Error => (t("En erreur", "Failed"), theme::red(), Phase::Error),
        Status::Empty | Status::Exited => (t("Arrêté", "Stopped"), theme::text_faint(), Phase::Error),
        Status::Starting => (t("Démarre", "Starting"), theme::text_muted(), Phase::Waiting),
        Status::Working if live.round != Round::Building => (t("Reprend les bonnes idées", "Porting the good ideas"), theme::blue(), Phase::Coding),
        Status::Working => (t("Travaille", "Working"), theme::blue(), Phase::Coding),
        Status::Idle if finished => (t("A fini", "Done"), theme::green(), Phase::Done),
        Status::Idle => (t("En attente", "Queued"), theme::text_muted(), Phase::Waiting),
    }
}

/// Over the conversations: where the contest is, then a header on the column of each candidate.
pub fn status_bar(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let (live, run) = (ws.arena_live.as_ref()?, ws.arena_run.as_ref()?);
    let mut columns = ws.arena_columns(cx)?;
    if live.compare {
        columns = (0..run.candidate_count()).map(Some).collect();
    }
    let headers = columns
        .into_iter()
        .enumerate()
        .map(|(at, who)| match who {
            Some(ix) => candidate_header(ws, live, &run.slots[ix], ix, at > 0, cx),
            None => div().flex_1().min_w_0().when(at > 0, |d| d.border_l_1().border_color(theme::border())).into_any_element(),
        })
        .collect::<Vec<_>>();
    let news = live.notice.as_deref().map(|n| (crate::i18n::relocalize(n), theme::amber())).or_else(|| live.progress().map(|p| (p, theme::text_muted())))
        .or_else(|| (live.round == Round::Building).then(|| (t(NEXT.0, NEXT.1).to_string(), theme::text_faint())));
    Some(
        div()
            .id("arena-bar")
            .debug_selector(|| "arena-bar".into())
            .flex_none()
            .v_flex()
            .border_b_1()
            .border_color(theme::border())
            .child(contest_line(live, cx))
            .children(news.map(|(text, color)| {
                div().px_4().pb_2().text_size(px(theme::TEXT_UI)).line_height(relative(1.4)).text_color(color).child(text)
            }))
            .child(div().flex().border_t_1().border_color(theme::border()).children(headers))
            .into_any_element(),
    )
}

fn contest_line(live: &ArenaLive, cx: &mut Context<Workspace>) -> impl IntoElement {
    let now = step_of(&live.round);
    let steps = STEPS.iter().enumerate().map(|(ix, name)| {
        let color = match ix.cmp(&now) {
            std::cmp::Ordering::Less => theme::text_muted(),
            std::cmp::Ordering::Equal => theme::text(),
            std::cmp::Ordering::Greater => theme::text_faint(),
        };
        div()
            .h_flex()
            .items_center()
            .gap_1p5()
            .text_color(color)
            .when(ix > 0, |d| d.child(icon("chevron-right").size_2p5().text_color(theme::text_faint())))
            .when(ix < now, |d| d.child(icon("check").size_3().text_color(theme::green())))
            .child(div().when(ix == now, |d| d.font_weight(FontWeight::MEDIUM)).child(t(name.0, name.1)))
    });
    let close = if live.closing {
        ui::outline_button("arena-cancel", t("Tout jeter ?", "Discard all?")).text_color(theme::red())
    } else {
        ui::icon_button("arena-cancel", "x", t("Fermer l'Arena et jeter les essais", "Close Arena and discard the attempts"))
    };
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .h(px(42.))
        .pl_4()
        .pr_2()
        .text_size(px(theme::TEXT_SMALL))
        .children(steps)
        .child(div().flex_1())
        .child(
            ui::pill_button("arena-compare", live.compare)
                .debug_selector(|| "arena-compare".into())
                .on_click(cx.listener(|this, _, _, cx| this.toggle_arena_compare(cx)))
                .child(icon("git-compare").size_3())
                .child(if live.compare { t("Revenir aux conversations", "Back to chats") } else { t("Comparer", "Compare") }),
        )
        .child(close.debug_selector(|| "arena-cancel".into()).on_click(cx.listener(|this, _, window, cx| this.ask_close_arena(window, cx))))
}

fn candidate_header(ws: &Workspace, live: &ArenaLive, slot: &ArenaSlot, ix: usize, line: bool, cx: &mut Context<Workspace>) -> AnyElement {
    let pane = ws.panes[ix].read(cx);
    let status = pane.transcript.status;
    // The session knows which model the default one is.
    let model = pane.model_name().filter(|_| slot.model.is_none()).unwrap_or_else(|| crate::arena_mention::model_label(slot));
    let (word, color, phase) = candidate_look(ix, status, live);
    let stat = live.stats.get(ix).cloned().unwrap_or_default();
    let best = live.best();
    let winner = winner_for(ix);
    let won = best.is_some() && best == winner;
    let cue = if status == Status::WaitingApproval { AvatarCue::NeedsApproval } else { AvatarCue::None };
    // Nothing to keep or review while the work is under way.
    let settled = !matches!(status, Status::Starting | Status::Working | Status::WaitingApproval);
    div()
        .debug_selector(move || format!("arena-card-{ix}"))
        .flex_1()
        .min_w_0()
        .h(px(HEADER_H))
        .h_flex()
        .items_center()
        .gap_3()
        .pl_4()
        .pr_3()
        .when(line, |d| d.border_l_1().border_color(theme::border()))
        .when(won, |d| d.bg(theme::green().opacity(0.10)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_flex()
                .items_center()
                .gap_3()
                .when(best.is_some() && !won, |d| d.opacity(0.6))
                .child(planet(ix, face_pose(phase, 0.), cue, 36.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .v_flex()
                        .gap_0p5()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .text_size(px(theme::TEXT_UI))
                                .child(div().flex_none().text_color(theme::text_muted()).child(candidate_label(ix)))
                                .child(ui::agent_logo(slot.kind, 14.))
                                .child(div().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(model))
                                .when(won, |d| d.child(icon("trophy").size_3p5().flex_none().text_color(theme::green()))),
                        )
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_1p5()
                                .text_size(px(theme::TEXT_SMALL))
                                .child(ui::dot(color, 6.))
                                .child(div().min_w_0().truncate().text_color(theme::text_muted()).child(word))
                                .when(stat.files > 0, |d| d.child(delta(stat.adds, stat.dels, theme::TEXT_SMALL))),
                        ),
                ),
        )
        .when(settled, |d| {
            d.child(
                ui::icon_button(("arena-interrogate", ix), "scan-search", t("Faire relire ce résultat par un agent neuf", "Have a fresh agent review this result"))
                    .on_click(cx.listener(move |this, _, window, cx| this.interrogate_arena_candidate(ix, window, cx))),
            )
            .children(winner.map(|winner| {
                let id = ("arena-keep", ix);
                // Once the judge spoke, only its choice stands out.
                if won { ui::primary_button(id, t("Garder", "Keep"), true) } else { ui::outline_button(id, t("Garder", "Keep")) }
                    .debug_selector(move || format!("arena-keep-{ix}"))
                    .on_click(cx.listener(move |this, _, window, cx| this.keep_arena_winner(winner, window, cx)))
            }))
        })
        .into_any_element()
}

/// Height of the header over the column of a candidate.
const HEADER_H: f32 = 60.0;

/// Lines drawn per candidate: beyond that, the diff belongs in an editor.
const MAX_DIFF_LINES: usize = 600;

/// The diff of each candidate against the starting commit, under its card.
pub fn compare_overlay(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    let live = ws.arena_live.as_ref().filter(|live| live.compare)?;
    ws.arena_columns(cx)?;
    let columns = live.diffs.iter().enumerate().map(|(ix, diff)| diff_column(ix, diff));
    Some(
        div()
            .id("arena-compare-overlay")
            .debug_selector(|| "arena-compare-overlay".into())
            .absolute()
            .inset_0()
            .occlude()
            .bg(theme::bg_chat())
            .flex()
            .children(columns)
            .into_any_element(),
    )
}

/// The files of a unified diff: path, then its part of the text.
fn files_of(diff: &str) -> Vec<(String, String)> {
    let mut files: Vec<(String, String)> = Vec::new();
    for line in diff.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let path = rest.rsplit_once(" b/").map_or(rest, |(_, path)| path);
            files.push((path.to_string(), String::new()));
        }
        if let Some((_, text)) = files.last_mut() {
            text.push_str(line);
            text.push('\n');
        }
    }
    files
}

fn diff_column(ix: usize, diff: &str) -> impl IntoElement {
    let mut body = div()
        .id(("arena-diff", ix))
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scroll()
        .p_2()
        .v_flex()
        .gap_2()
        .when(ix > 0, |d| d.border_l_1().border_color(theme::border()));
    let files = files_of(diff);
    if files.is_empty() {
        body = body.child(div().p_4().text_color(theme::text_faint()).child(t("Rien de modifié pour l'instant.", "Nothing changed yet.")));
    }
    let mut left = MAX_DIFF_LINES;
    for (path, text) in files {
        if left == 0 {
            body = body.child(div().p_2().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(t("La suite du diff n'est pas affichée.", "The rest of the diff is not shown.")));
            break;
        }
        let mut lines = parse_unified(&text);
        lines.retain(|l| l.kind != DiffLineKind::Meta);
        let count = |kind| lines.iter().filter(|l| l.kind == kind).count() as u32;
        let (adds, dels) = (count(DiffLineKind::Add), count(DiffLineKind::Del));
        lines.truncate(left);
        left -= lines.len();
        body = body.child(
            div()
                .flex_none()
                .rounded(px(theme::RADIUS_CONTROL))
                .border_1()
                .border_color(theme::border())
                .overflow_hidden()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .h(px(32.))
                        .bg(theme::bg_surface())
                        .text_size(px(theme::TEXT_SMALL))
                        .child(div().flex_1().min_w_0().truncate().child(path))
                        .child(delta(adds, dels, theme::TEXT_SMALL)),
                )
                .child(div().py_1().font_family(theme::MONO).text_size(px(12.)).children(lines.into_iter().map(|line| {
                    let (bg, color) = match line.kind {
                        DiffLineKind::Add => (theme::diff_add_bg(), theme::text()),
                        DiffLineKind::Del => (theme::diff_del_bg(), theme::text_muted()),
                        DiffLineKind::Hunk => (theme::bg_field(), theme::text_faint()),
                        _ => (theme::bg_chat(), theme::text_muted()),
                    };
                    div().px_3().bg(bg).text_color(color).child(line.text)
                }))),
        );
    }
    body
}

/// The sheet that prepares a contest. A live one is over the conversations instead.
pub fn setup_overlay(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<AnyElement> {
    if !ws.arena_setup_open {
        return None;
    }
    let close = ui::icon_button("arena-setup-close", "x", t("Fermer  Esc", "Close  Esc"))
        .on_click(cx.listener(|this, _, _, cx| this.close_arena_setup(cx)));
    let body = div()
        .id("arena-setup-body")
        .v_flex()
        .gap_4()
        .px_5()
        .pt_3()
        .pb_5()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .child(
            div()
                .min_h(px(120.))
                .p_1p5()
                .rounded(px(theme::RADIUS_CARD))
                .bg(theme::bg_field())
                .border_1()
                .border_color(theme::border_strong())
                .child(Textarea::new(&ws.arena_prompt).appearance(false).bordered(false)),
        )
        .child(setup_candidates(ws, cx))
        .child(
            div()
                .text_size(px(theme::TEXT_SMALL))
                .line_height(relative(1.45))
                .text_color(theme::text_faint())
                .child(t("Chacun travaille dans sa copie du projet. Un juge compare, puis le meilleur reprend les bonnes idées des autres. Rien n'arrive dans ton projet tant que tu n'as pas choisi.", "Each works in its own copy of the project. A judge compares, then the best one ports the good ideas of the others. Nothing reaches your project until you choose.")),
        );
    Some(
        ui::backdrop("arena-setup-backdrop")
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_arena_setup(cx)))
            .child(
                ui::dialog_card("arena-setup", 720.)
                    .debug_selector(|| "arena-setup".into())
                    .child(ui::dialog_header("Arena", t("Donne la même tâche à plusieurs agents et garde le meilleur résultat.", "Give the same task to several agents and keep the best result."), close))
                    .child(body)
                    .child(setup_footer(ws, cx)),
            )
            .into_any_element(),
    )
}

/// Footer hint: a failed launch in amber, a missing prerequisite in plain text.
fn setup_hint(ws: &Workspace, cx: &App) -> Option<Div> {
    let (text, color) = match ws.arena_setup_error.as_deref().map(relocalize) {
        Some(err) => (err, theme::amber()),
        None => {
            let prompt = ws.arena_prompt.read(cx).value().to_string();
            let reason = launch_blocked_reason(&prompt, ws.selected.is_some(), selected_is_git(ws))?;
            (reason.to_string(), theme::text_muted())
        }
    };
    Some(div().text_size(px(theme::TEXT_SMALL)).text_color(color).child(text))
}

fn selected_is_git(ws: &Workspace) -> bool {
    ws.selected.and_then(|i| ws.projects.get(i)).map(|e| agentdeck_core::worktree::is_git_repo(&e.project.path)).unwrap_or(false)
}

fn setup_candidates(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let count = ws.arena_slots.len();
    let cards: Vec<AnyElement> = ws.arena_slots.iter().enumerate().map(|(ix, slot)| slot_card(ix, slot, count > MIN_CANDIDATES, cx)).collect();
    div().flex().gap_3().children(cards).when(count < MAX_CANDIDATES, |d| {
        d.child(
            div()
                .id("arena-add")
                .debug_selector(|| "arena-add".into())
                .flex_1()
                .min_w_0()
                .h(px(CARD_H))
                .v_flex()
                .items_center()
                .justify_center()
                .gap_2()
                .rounded(px(theme::RADIUS_CARD))
                .border_1()
                .border_dashed()
                .border_color(theme::border_strong())
                .cursor_pointer()
                .text_size(px(theme::TEXT_UI))
                .text_color(theme::text_muted())
                .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                .on_click(cx.listener(move |this, _, _, cx| this.set_arena_candidate_count(count + 1, cx)))
                .child(icon("plus").size_4())
                .child(t("Ajouter un candidat", "Add a candidate")),
        )
    })
}

/// Height of a candidate's card in the sheet.
const CARD_H: f32 = 176.0;

fn slot_card(ix: usize, slot: &ArenaSlot, removable: bool, cx: &mut Context<Workspace>) -> AnyElement {
    let kind = slot.kind;
    let models = crate::chat_pane::default_models(kind);
    let model = match slot.model.as_deref() {
        None => t("Modèle par défaut", "Default model").to_string(),
        Some(id) => models.iter().find(|m| m.id == id).map_or_else(|| id.to_string(), |m| m.display_name.clone()),
    };
    let agents: Vec<(String, bool, ArenaSlot)> = backends()
        .into_iter()
        .map(|k| (theme::agent_name(k).to_string(), k == kind, ArenaSlot { kind: k, model: None }))
        .collect();
    let choices = std::iter::once((t("Modèle par défaut", "Default model").to_string(), slot.model.is_none(), ArenaSlot { kind, model: None }))
        .chain(models.iter().map(|m| {
            let chosen = slot.model.as_deref() == Some(m.id.as_str());
            (m.display_name.clone(), chosen, ArenaSlot { kind, model: Some(m.id.clone()) })
        }))
        .collect();
    div()
        .debug_selector(move || format!("arena-slot-{ix}"))
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(CARD_H))
        .p_2()
        .v_flex()
        .items_center()
        .justify_center()
        .rounded(px(theme::RADIUS_CARD))
        .bg(theme::bg_surface())
        .border_1()
        .border_color(theme::border())
        .child(planet(ix, AvatarPose::default(), AvatarCue::None, 60.))
        .child(div().mt_1().mb_1().font_weight(FontWeight::SEMIBOLD).child(candidate_label(ix)))
        .child(if agents.len() > 1 {
            choice_menu(("arena-slot-kind", ix), Some(kind), theme::agent_name(kind).to_string(), agents, ix, cx).into_any_element()
        } else {
            div().h(px(28.)).h_flex().items_center().gap_1p5().child(ui::agent_logo(kind, 14.)).child(theme::agent_name(kind)).into_any_element()
        })
        .child(choice_menu(("arena-slot-model", ix), None, model, choices, ix, cx))
        .when(removable, |d| {
            d.child(
                div().absolute().top_1().right_1().child(
                    ui::icon_button(("arena-slot-remove", ix), "x", t("Retirer ce candidat", "Remove this candidate"))
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_arena_slot(ix, cx))),
                ),
            )
        })
        .into_any_element()
}

/// A value that opens the list of what it can be.
fn choice_menu(
    id: impl Into<ElementId>,
    logo: Option<AgentKind>,
    value: String,
    choices: Vec<(String, bool, ArenaSlot)>,
    ix: usize,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let this = cx.entity().downgrade();
    let muted = logo.is_none();
    Button::new(id)
        .ghost()
        .small()
        .max_w_full()
        .rounded(px(theme::RADIUS_CONTROL))
        .child(
            div()
                .min_w_0()
                .h_flex()
                .items_center()
                .gap_1p5()
                .text_size(px(if muted { theme::TEXT_SMALL } else { theme::TEXT_UI }))
                .when(muted, |d| d.text_color(theme::text_muted()))
                .children(logo.map(|kind| ui::agent_logo(kind, 14.)))
                .child(div().min_w_0().truncate().child(value))
                .child(icon("chevron-down").size_2p5().text_color(theme::text_faint())),
        )
        .dropdown_menu(move |menu, _, _| {
            choices.iter().fold(menu, |menu, (label, chosen, slot)| {
                let (this, slot) = (this.clone(), slot.clone());
                menu.item(PopupMenuItem::new(label.clone()).checked(*chosen).on_click(move |_, _, cx| {
                    this.update(cx, |ws, cx| ws.set_arena_slot(ix, slot.clone(), cx)).ok();
                }))
            })
        })
}

fn setup_footer(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let prompt = ws.arena_prompt.read(cx).value().to_string();
    let can_start = launch_blocked_reason(&prompt, ws.selected.is_some(), selected_is_git(ws)).is_none();
    ui::dialog_footer()
        .child(div().flex_1().min_w_0().children(setup_hint(ws, cx)))
        .child(ui::ghost_button("arena-setup-cancel", t("Annuler", "Cancel")).on_click(cx.listener(|this, _, _, cx| this.close_arena_setup(cx))))
        .child(ui::primary_button("arena-setup-start", t("Lancer", "Run"), can_start).debug_selector(|| "arena-setup-start".into()).when(can_start, |d| {
            d.on_click(cx.listener(|this, _, window, cx| this.start_arena(window, cx)))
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
    use super::{files_of, reason, ONLY_FINISHER};

    #[test]
    fn a_diff_is_cut_by_file() {
        let diff = "diff --git a/src/a b.rs b/src/a b.rs\n@@ -1 +1 @@\n-x\n+y\ndiff --git a/n b/n\nnew file\n+z\n";
        let files = files_of(diff);
        assert_eq!(files.iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["src/a b.rs", "n"]);
        assert!(files[0].1.ends_with("-x\n+y\n") && files[1].1.contains("+z"));
        assert!(files_of("").is_empty());
    }

    #[test]
    fn the_judge_is_quoted_as_it_wrote() {
        assert_eq!(reason("No result: B"), "No result: B");
        crate::i18n::set_language(crate::i18n::Language::En);
        assert_eq!(reason(ONLY_FINISHER), "Only candidate that finished.");
        assert_eq!(reason("Conflit : A casse l'export"), "Conflit : A casse l'export");
    }
}
