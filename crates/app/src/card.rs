//! The card floating over the chat, at the top right: where the project is, what to open beside it, and
//! the agents that work for the conversation. It is always there: the text of the chats goes around it.

#[cfg(not(windows))]
use std::process::Command;

use agentdeck_core::TaskState;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::i18n::t;
use crate::delegate::Place;
use crate::side::Tab;
use crate::theme;
use crate::ui::{self, icon};
use crate::verify::VerifyStatus;
use crate::workspace::Workspace;
use crate::{changes, chat_pane};

const CARD_W: f32 = 284.0;
const MARGIN: f32 = 12.0;
/// Under this width a chat is no longer comfortable to read.
const CHAT_MIN_W: f32 = 340.0;
const CARD_MIN_H: f32 = 120.0;

impl Workspace {
    /// Width of the chats, between the sidebar and the panel.
    fn chat_w(&self, window: &Window) -> f32 {
        let sidebar = if self.sidebar_visible { self.sidebar_width } else { 0.0 };
        let side = if self.changes.visible && !self.changes.overlay { self.changes.width } else { 0.0 };
        f32::from(window.bounds().size.width) - sidebar - side
    }

    /// Where the card goes, or `None` when what is left of the chats would be too narrow to read.
    fn card_room(&self, window: &Window) -> Option<CardRoom> {
        let (chats, columns) = (self.chat_w(window), self.layout.columns() as f32);
        if self.changes.overlay {
            return None;
        }
        if self.layout.count() > 1 {
            let strip = CARD_W + 2.0 * MARGIN;
            return ((chats - strip) / columns >= CHAT_MIN_W).then_some(CardRoom::Beside(strip));
        }
        let side = ((chats - theme::CONTENT_MAX_W) / 2.0).max(0.0);
        let right = CARD_W + MARGIN;
        if side >= right {
            return Some(CardRoom::Free);
        }
        (chats - side - right >= CHAT_MIN_W).then_some(CardRoom::Over { left: side, right })
    }

    /// Decide where the card goes, before the window is drawn.
    pub(crate) fn place_card(&mut self, window: &Window, cx: &mut Context<Self>) {
        // An Arena has a header over each candidate: the card would push the chats off their headers.
        let chat = !(self.master_open || self.settings_open || self.mission_control || self.arena_columns(cx).is_some());
        let was = self.side.card_room;
        self.side.card_room = self.card_room(window).filter(|_| chat);
        if self.side.card_room.is_some() && was.is_none() {
            self.reload_side(cx);
        }
        let margins = match self.side.card_room {
            Some(CardRoom::Over { left, right }) => Some((left, right)),
            _ => None,
        };
        for (ix, pane) in self.panes.iter().enumerate() {
            let margins = margins.filter(|_| ix == self.focused);
            if pane.read(cx).text_margins != margins {
                pane.update(cx, |p, cx| {
                    p.text_margins = margins;
                    cx.notify();
                });
            }
        }
    }
}

/// How the card and the chats share the window. In a chat, the message box keeps to the column of the text.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CardRoom {
    /// There is room beside the centered text.
    Free,
    /// Over the end of the lines: the text of the chat and its message box keep these margins.
    Over { left: f32, right: f32 },
    /// Several chats: they leave it this much width.
    Beside(f32),
}

/// Row of the card: icon, label, and what goes at the end.
fn row(id: impl Into<ElementId>, glyph: &str, color: Hsla, label: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(30.))
        .px_2()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .gap_2()
        .text_size(px(theme::TEXT_UI))
        .child(icon(glyph).size_3p5().flex_none().text_color(color))
        .child(div().flex_1().min_w_0().truncate().child(label.into()))
}

fn link(id: &'static str, glyph: &str, label: impl Into<SharedString>) -> Stateful<Div> {
    pressable(row(id, glyph, theme::text_muted(), label)).debug_selector(move || id.into())
}

fn pressable(row: Stateful<Div>) -> Stateful<Div> {
    row.cursor_pointer().hover(|d| d.bg(theme::bg_hover()))
}

fn quiet(text: impl Into<SharedString>) -> Div {
    div().flex_none().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(text.into())
}

fn title(text: impl Into<SharedString>) -> Div {
    quiet(text).h(px(26.)).px_2().h_flex().items_center()
}

fn block() -> Div {
    div().v_flex().p_1()
}

/// The project, where to open it, and its tests.
fn project_block(ws: &Workspace, cx: &mut Context<Workspace>) -> Div {
    let project = ws.panes[ws.focused].read(cx).project.clone().or_else(|| Some(ws.projects.get(ws.selected?)?.project.clone()));
    let (glyph, color, state) = match ws.verify_status {
        VerifyStatus::Idle => ("flask-conical", theme::text_muted(), t("Lancer", "Run")),
        VerifyStatus::Running => ("loader-circle", theme::amber(), t("En cours…", "Running…")),
        VerifyStatus::Passed => ("circle-check", theme::green(), t("Réussis", "Passed")),
        VerifyStatus::Failed => ("circle-x", theme::red(), t("Échoués", "Failed")),
        VerifyStatus::Disabled => ("circle-slash", theme::text_faint(), t("Désactivés", "Off")),
        VerifyStatus::Unavailable => ("circle-dashed", theme::text_faint(), t("Aucun trouvé", "None found")),
    };
    let unfolded = ws.side.card_apps;
    let folder = ws.side.cwd.clone();
    let apps = ws.side.editors.iter().copied().filter(|_| unfolded).map(|app| {
        let folder = folder.clone();
        pressable(row(SharedString::from(format!("open-in-{app}")), "arrow-up-right", theme::text_faint(), app_label(app))).pl(px(28.)).on_click(cx.listener(
            move |this, _, _, cx| {
                this.side.card_apps = false;
                cx.notify();
                let Some(folder) = folder.clone() else { return };
                cx.background_spawn(async move {
                    open_in(app, &folder);
                })
                .detach();
            },
        ))
    });
    let apps: Vec<_> = apps.collect();
    block()
        .children(project.map(|p| {
            div()
                .h(px(36.))
                .px(px(5.))
                .h_flex()
                .items_center()
                .gap_2()
                .child(chat_pane::planet(&p, 22.))
                .child(div().flex_1().min_w_0().truncate().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child(p.name))
        }))
        .child(
            link("card-open-in", "monitor", t("Ouvrir dans", "Open in"))
                .child(icon(if unfolded { "chevron-down" } else { "chevron-right" }).size_3().text_color(theme::text_faint()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.side.card_apps = !this.side.card_apps;
                    cx.notify();
                })),
        )
        .children(apps)
        .child(
            pressable(row("card-tests", glyph, color, "Tests"))
                .child(quiet(state))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_verify_drawer(cx))),
        )
}

fn git_block(ws: &Workspace, cx: &mut Context<Workspace>) -> Div {
    let Some(repo) = &ws.side.repo else {
        let text = if ws.side.looked { t("Pas de dépôt git ici", "No git repository here") } else { t("Lecture du dossier…", "Reading folder…") };
        return block().child(row("card-no-git", "git-branch", theme::text_faint(), text).text_color(theme::text_faint()));
    };
    let files = &ws.changes.snapshot.files;
    let (adds, dels) = files.iter().fold((0, 0), |(a, d), f| (a + f.adds, d + f.dels));
    let copy = ws.panes[ws.focused].read(cx).worktree.is_some();
    let ahead = if repo.remote.is_some() { repo.unpushed } else { 0 };
    let pull = ws.side.pull.as_ref().map(|pull| {
        let (word, color) = match pull.state.as_str() {
            "MERGED" => (t("fusionnée", "merged"), theme::violet()),
            "CLOSED" => (t("fermée", "closed"), theme::red()),
            _ if pull.draft => (t("brouillon", "draft"), theme::text_faint()),
            _ => (t("ouverte", "open"), theme::green()),
        };
        let url = pull.url.clone();
        pressable(row("card-pull", "git-merge", color, format!("#{} {}", pull.number, pull.title)))
            .child(quiet(word))
            .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)))
    });
    block()
        .child(
            row("card-branch", "git-branch", theme::text_muted(), repo.branch.clone().unwrap_or_else(|| t("Aucune branche", "No branch").into()))
                .when(copy, |d| d.child(quiet(t("copie isolée", "isolated copy")))),
        )
        .child(
            link("card-ship", "upload", t("Publier", "Publish"))
                .when(ahead > 0, |d| d.child(quiet(tr!("{ahead} commit{} à pousser", "{ahead} commit{} to push", if ahead > 1 { "s" } else { "" }))))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_ship(window, cx);
                })),
        )
        .child(
            link("card-changes", "file-diff", t("Modifs", "Changes"))
                .map(|d| match files.len() {
                    0 => d.child(quiet(t("Aucune", "None"))),
                    _ => d.child(changes::delta(adds, dels, theme::TEXT_SMALL)),
                })
                .on_click(cx.listener(|this, _, _, cx| this.open_side(Tab::Changes, cx))),
        )
        .children(pull)
}

/// What opens beside the chat, and the servers the agents started.
fn panels_block(ws: &Workspace, cx: &mut Context<Workspace>) -> Div {
    let panel = |id: &'static str, glyph: &str, label: &'static str, tab: Tab, cx: &mut Context<Workspace>| {
        link(id, glyph, label).on_click(cx.listener(move |this, _, window, cx| {
            this.enter_side(tab, window, cx);
        }))
    };
    let servers: Vec<_> = ws
        .side
        .servers
        .iter()
        .enumerate()
        .map(|(ix, server)| {
            let url = server.url();
            let label = url.trim_start_matches("http://").trim_end_matches('/').to_string();
            pressable(div().id(("card-server", ix)))
                .h(px(28.))
                .pl(px(30.))
                .pr_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .h_flex()
                .items_center()
                .gap_2()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .child(ui::dot(theme::green(), 6.))
                .child(div().min_w_0().truncate().child(label))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.browse(url.clone(), window, cx);
                }))
        })
        .collect();
    block()
        .child(panel("card-files", "folder", t("Fichiers", "Files"), Tab::Files, cx))
        .child(panel("card-terminal", "terminal", "Terminal", Tab::Terminal, cx))
        .child(
            panel("card-browser", "globe", t("Navigateur", "Browser"), Tab::Browser, cx)
                .when(ws.side.browser_news, |d| d.child(ui::dot(theme::blue(), 6.))),
        )
        .children(servers)
}

fn tasks_block(ws: &Workspace, cx: &App) -> Option<Div> {
    let tasks = &ws.panes[ws.focused].read(cx).transcript.tasks;
    if tasks.is_empty() {
        return None;
    }
    let done = tasks.iter().filter(|t| t.state == TaskState::Done).count();
    let list = div().v_flex().gap_1p5().px_2().pb_1().text_size(px(theme::TEXT_SMALL)).children(tasks.iter().map(crate::ask::task_row));
    Some(block().child(title(tr!("Tâches · {done}/{}", "Tasks · {done}/{}", tasks.len()))).child(list))
}

fn lineage_block(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<Div> {
    let mut team = ws.lineage(ws.focused, cx);
    if team.is_empty() {
        return None;
    }
    // Those at work first.
    team.sort_by_key(|m| !m.phase.running());
    let s = if team.len() > 1 { "s" } else { "" };
    let folded = ws.side.card_team_folded;
    let head = pressable(title(tr!("Lignée · {} agent{s}", "Lineage · {} agent{s}", team.len())).id("card-team"))
        .debug_selector(|| "card-team".into())
        .rounded(px(theme::RADIUS_CONTROL))
        .justify_between()
        .child(icon(if folded { "chevron-right" } else { "chevron-down" }).size_3().flex_none().text_color(theme::text_faint()))
        .on_click(cx.listener(|this, _, _, cx| {
            this.side.card_team_folded = !this.side.card_team_folded;
            cx.notify();
        }));
    let rows = team.into_iter().filter(|_| !folded).enumerate().map(|(i, m)| {
        let place = m.place.clone();
        chat_pane::member_row(("card-member", i), &m).debug_selector(move || format!("card-member-{i}")).when(place != Place::Inside, |d| {
            d.on_click(cx.listener(move |this, _, window, cx| {
                this.open_member(&place, window, cx);
            }))
        })
    });
    let rows: Vec<_> = rows.collect();
    Some(block().child(head).children(rows))
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<impl IntoElement + use<>> {
    let room = ws.side.card_room?;
    let tallest = match room {
        CardRoom::Over { .. } => ws.panes[ws.focused].read(cx).room_for_card().map(|h| px((h - 2. * MARGIN).max(CARD_MIN_H))),
        _ => None,
    };
    let blocks: Vec<Div> = [
        Some(project_block(ws, cx)),
        Some(git_block(ws, cx)),
        Some(panels_block(ws, cx)),
        tasks_block(ws, cx),
        lineage_block(ws, cx),
    ]
    .into_iter()
    .flatten()
    .collect();
    let blocks = blocks.into_iter().enumerate().map(|(i, b)| b.when(i > 0, |d| d.border_t_1().border_color(theme::border())));
    Some(
        ui::floating(div().id("card").debug_selector(|| "card".into()))
            .absolute()
            .top(px(4.))
            .right(px(MARGIN))
            .w(px(CARD_W))
            .map(|d| match tallest {
                Some(h) => d.max_h(h),
                None => d.max_h(relative(0.9)),
            })
            .occlude()
            .overflow_y_scroll()
            .children(blocks),
    )
}

/// Name of an entry of « Open in ».
fn app_label(app: &'static str) -> &'static str {
    if app == "Explorer" { t("Explorateur", "Explorer") } else { app }
}

/// Open `folder` in one of the entries of [`crate::side::editors`].
fn open_in(app: &str, folder: &std::path::Path) {
    #[cfg(windows)]
    {
        use agentdeck_core::platform::{self, windows};
        let _ = match app {
            "Explorer" => windows::open(folder),
            "Terminal" => windows::open_console(windows::power_shell(), "-NoLogo", Some(folder)),
            _ => match crate::side::editor_command(app) {
                Some(program) => platform::command(program).arg(folder).spawn().map(drop),
                None => Ok(()),
            },
        };
    }
    #[cfg(not(windows))]
    let _ = Command::new("open").arg("-a").arg(app).arg(folder).status();
}
