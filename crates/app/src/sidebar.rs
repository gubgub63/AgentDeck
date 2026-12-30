//! Left sidebar: the Master, search, the planets of the projects, the conversations of all of them
//! from the latest, limits and shortcuts.

use crate::i18n::t;
use agentdeck_core::AgentKind;
use agentdeck_store::{ChangeKind, ConversationSummary, FileChange};
use gpui_kit::component::button::*;
use gpui_kit::component::input::Input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::avatar;
use crate::data::relative_time;
use crate::session::Status;
use crate::summary;
use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::{DragSidebar, ProjectEntry, Workspace};

/// Conversations listed at first, and how many more each click on "Afficher plus" adds.
pub const PAGE: usize = 30;
/// The Master keeps a taller row: it has a second line.
const MASTER_ROW_H: f32 = 52.0;
/// Planet of a project, the button around it, and the Master's.
const PLANET: f32 = 26.0;
const PLANET_BUTTON: f32 = 36.0;
const MASTER_PLANET: f32 = 34.0;
pub const SETTINGS_ROW_H: f32 = 30.0;
pub const SETTINGS_MB: f32 = 8.0;
/// The search stays a single compact action row.
pub const SEARCH_ROW_H: f32 = 30.0;
/// Avatar key of a project row (see [`avatar::project_avatar_key`]).
pub fn project_key(entry: &ProjectEntry) -> String {
    avatar::project_avatar_key(&entry.project.path.to_string_lossy(), &entry.project.name)
}

/// Conversations to list, latest first: those of the chosen project if any, that match the search.
/// The work agents gave to others is reached from the conversation that asked for it.
fn listed<'a>(ws: &'a Workspace, query: &str) -> Vec<(usize, &'a ConversationSummary)> {
    let mut all = Vec::new();
    for (pi, entry) in ws.projects.iter().enumerate() {
        if ws.project_filter.as_ref().is_some_and(|path| *path != entry.project.path) {
            continue;
        }
        let named = entry.project.name.to_lowercase().contains(query);
        let found = entry.conversations.iter().filter(|c| c.parent.is_none() && (named || c.title.to_lowercase().contains(query)));
        all.extend(found.map(|c| (pi, c)));
    }
    all.sort_by_key(|(_, c)| std::cmp::Reverse(c.updated_at_ms));
    all
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let query = ws.query(cx);
    let chat_shown = !(ws.master_open || ws.mission_control || ws.settings_open);

    // Titlebar band: room for the traffic lights, collapse button on the right.
    let top = div()
        .h_flex()
        .items_center()
        .justify_end()
        .h(px(theme::TOPBAR_H))
        .pl(px(theme::TRAFFIC_LIGHTS_W))
        .pr_3()
        .flex_none()
        .when(!cfg!(windows), |d| d.window_control_area(WindowControlArea::Drag))
        .child(
            ui::icon_button("hide-sidebar", "panel-left", t("Masquer la barre latérale  ⌘B", "Hide sidebar  ⌘B"))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
        );

    let actions = div()
        .v_flex()
        .gap_px()
        .px_2()
        .pb_3()
        .flex_none()
        .child(master_row(ws, cx))
        .when(ws.master.in_call() && !ws.master_open, |d| d.child(crate::call_view::call_pill(ws, cx)))
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id("sidebar-search")
                        .flex_1()
                        .min_w_0()
                        .h(px(SEARCH_ROW_H))
                        .h_flex()
                        .items_center()
                        .pl_2()
                        .rounded(px(theme::RADIUS_CONTROL))
                        .bg(theme::white(0.05))
                        .overflow_hidden()
                        .child(icon("search").size_3p5().flex_none().text_color(theme::text_faint()))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(Input::new(&ws.search).appearance(false).bordered(false).small()),
                        ),
                )
                .child(
                    ui::icon_button("new-chat", "square-pen", t("Nouvelle conversation  ⌘N", "New chat  ⌘N"))
                        .size(px(SEARCH_ROW_H))
                        .on_click(cx.listener(|this, _, window, cx| match this.selected {
                            Some(pi) => this.new_draft(pi, None, window, cx),
                            None => this.pick_project(cx),
                        })),
                ),
        );

    let conversations = listed(ws, &query);
    let total = conversations.len();
    let mut list = div().v_flex().gap(px(2.)).px_2().pb_3();
    if total == 0 {
        let text = if ws.projects.is_empty() {
            t("Ajoute un dossier pour commencer.", "Add a folder to start.")
        } else if ws.projects.iter().any(|e| e.loading) {
            t("Chargement…", "Loading…")
        } else if query.is_empty() {
            t("Aucune conversation", "No chats")
        } else {
            t("Rien ne correspond", "No match")
        };
        list = list.child(div().p_2().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(text));
    }
    for (pi, conv) in conversations.into_iter().take(ws.listed) {
        let summary_open = ws.summary_open.contains(&conv.id);
        list = list.child(conversation_row(ws, pi, conv, row_state(ws, conv, chat_shown, cx), cx));
        if summary_open {
            list = list.child(summary_panel(conv));
        }
    }
    if total > ws.listed {
        list = list.child(
            div()
                .id("more")
                .h(px(28.))
                .px_2()
                .h_flex()
                .items_center()
                .rounded(px(theme::RADIUS_CONTROL))
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_faint())
                .cursor_pointer()
                .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text_muted()))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.listed += PAGE;
                    cx.notify();
                }))
                .child(tr!("Afficher plus ({})", "Show more ({})", total - ws.listed)),
        );
    }

    div()
        .relative()
        .v_flex()
        .w(px(ws.sidebar_width))
        .h_full()
        .flex_none()
        .bg(theme::bg_app())
        .border_r_1()
        .border_color(theme::border())
        .child(top)
        .child(actions)
        .child(planets(ws, cx))
        .child(list_header(ws, cx))
        .child(div().id("sidebar-scroll").flex_1().min_h_0().overflow_y_scroll().child(list))
        .children(attention_queue(ws, cx))
        .child(crate::usage::footer(ws, cx))
        .child(bottom_bar(ws, cx))
        .child(
            // Resize handle on the right edge.
            div()
                .id("sidebar-resize")
                .absolute()
                .top_0()
                .bottom_0()
                .right(px(-3.))
                .w(px(6.))
                .cursor_col_resize()
                .on_drag(DragSidebar, |_, _, _, cx| cx.new(|_| crate::workspace::DragGhost))
                .child(div().mx_auto().w(px(2.)).h_full().hover(|d| d.bg(theme::white(0.14)))),
        )
}

/// Last line: settings, Mission Control with its live counts, Arena.
fn bottom_bar(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let nav = ws.mission_nav(cx);
    let lit = |on: bool, b: Stateful<Div>| b.when(on, |b| b.bg(theme::bg_selected()).text_color(theme::text()));
    div()
        .h_flex()
        .items_center()
        .gap_1()
        .h(px(SETTINGS_ROW_H))
        .mx_2()
        .mb(px(SETTINGS_MB))
        .child(
            lit(ws.settings_open, ui::icon_button("open-settings", "settings", t("Réglages  ⌘,", "Settings  ⌘,")))
                .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx))),
        )
        .child(
            lit(ws.mission_control, ui::icon_button("sidebar-mission-control", "layout-dashboard", t("Mission Control  ⌘⇧J", "Mission Control  ⌘⇧J")))
                .on_click(cx.listener(|this, _, _, cx| this.toggle_mission_control(cx))),
        )
        .when(nav.running > 0, |d| d.child(ui::badge(nav.running.to_string(), theme::blue())))
        .when(nav.attention > 0, |d| d.child(ui::badge(nav.attention.to_string(), theme::amber())))
        .child(
            ui::icon_button("sidebar-arena", "swords", t("Arena : comparer plusieurs agents", "Arena: compare several agents"))
                .on_click(cx.listener(|this, _, window, cx| this.open_arena_setup(window, cx))),
        )
}

/// The Master, pinned above every action: same anatomy as a project row.
fn master_row(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    use crate::master_panel::{FeedItem, MasterStatus, AVATAR_KEY, AVATAR_KIND};
    let m = &ws.master;
    let active = ws.master_open;
    let subtitle = match m.status {
        MasterStatus::Listening => t("À l'écoute…", "Listening…").to_string(),
        MasterStatus::Thinking => t("Prépare une consigne…", "Preparing a brief…").to_string(),
        MasterStatus::Speaking => t("Parle…", "Speaking…").to_string(),
        MasterStatus::Ready if m.pending_proposal().is_some() => t("Attend ton « oui »", "Waiting for your “yes”").to_string(),
        MasterStatus::Ready => m
            .feed
            .iter()
            .rev()
            .find_map(|i| match i {
                FeedItem::Master { text, .. } | FeedItem::From { text, .. } => {
                    Some(crate::session::one_line(text, 60))
                }
                _ => None,
            })
            .unwrap_or_else(|| t("Parle-lui ou écris-lui", "Talk or type to it").into()),
    };
    let live = matches!(m.status, MasterStatus::Listening | MasterStatus::Speaking) || m.in_call();
    let bounds = ws.avatar_bounds.clone();
    div()
        .id("sidebar-master")
        .relative()
        .h_flex()
        .items_center()
        .h(px(MASTER_ROW_H))
        .mb_1p5()
        .pl(px(5.))
        .pr(px(8.))
        .gap(px(7.))
        .rounded(px(theme::RADIUS_CONTROL))
        .cursor_pointer()
        .when(active, |d| d.bg(theme::bg_selected()))
        .hover(|d| d.bg(theme::bg_hover()))
        .on_hover(cx.listener(|this, hovered, _, cx| this.avatar_hover(AVATAR_KEY, *hovered, cx)))
        .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| this.avatar_look_at(AVATAR_KEY, ev.position, cx)))
        .on_click(cx.listener(|this, _, window, cx| this.toggle_master(window, cx)))
        .child(
            div()
                .relative()
                .flex_none()
                .size(px(MASTER_PLANET))
                .child(avatar::render_at(AVATAR_KIND, ws.avatar_pose(AVATAR_KEY), m.cue(), MASTER_PLANET))
                .child(
                    canvas(
                        move |b, _, _| {
                            bounds.borrow_mut().insert(AVATAR_KEY.to_string(), b);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .v_flex()
                .child(
                    div()
                        .text_size(px(theme::TEXT_UI))
                        .text_color(theme::text())
                        .child("Master"),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(if live { theme::text_muted() } else { theme::text_faint() })
                        .child(subtitle),
                ),
        )
        .child(if live {
            icon("audio-lines").size_4().flex_none().text_color(theme::red()).into_any_element()
        } else if m.news {
            div().flex_none().size(px(8.)).rounded_full().bg(theme::blue()).into_any_element()
        } else {
            ui::kbd(t("⌘⇧M", "⌘⇧M")).into_any_element()
        })
}

/// Sessions waiting for a decision, under the list so that it never moves under the pointer.
/// Finished chats only get the dot on their row.
fn attention_queue(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<impl IntoElement> {
    let sessions = ws.session_snapshots(cx);
    let queue: Vec<_> = crate::attention::queue(&sessions)
        .into_iter()
        .filter(|s| s.state != crate::attention::AttentionState::DoneUnread)
        .collect();
    if queue.is_empty() {
        return None;
    }
    let mut list = div().v_flex().gap_px().px_2().pt_1().pb_2().flex_none().border_t_1().border_color(theme::border());
    list = list.child(
        div()
            .h(px(22.))
            .pl_2()
            .h_flex()
            .items_center()
            .text_size(px(theme::TEXT_TINY))
            .text_color(theme::text_faint())
            .child(t("À traiter", "To handle")),
    );
    for item in queue {
        let pane = item.pane;
        let needs = item.state == crate::attention::AttentionState::NeedsApproval;
        // Answered in the chat, not with a yes.
        let asks = needs && item.pending_request().is_none();
        let color = if needs { theme::amber() } else { theme::red() };
        list = list.child(
            div()
                .id(("attn", pane))
                .h_flex()
                .items_center()
                .gap_1p5()
                .h(px(28.))
                .px_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .hover(|d| d.bg(theme::bg_hover()))
                .on_click(cx.listener(move |this, _, window, cx| this.jump_to_pane(pane, window, cx)))
                .child(ui::dot(color, 7.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text())
                        .child(crate::mention::plain(&item.title)),
                )
                .when(!needs || asks, |d| {
                    let word = if asks { "Question" } else { t("Erreur", "Error") };
                    d.child(div().flex_none().text_size(px(theme::TEXT_TINY)).text_color(color).child(word))
                })
                .when(needs && !asks, |d| {
                    d.child(
                        div()
                            .h_flex()
                            .gap_1()
                            .flex_none()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(queue_btn(("attn-allow", pane), t("Autoriser", "Allow"), true, pane, cx))
                            .child(queue_btn(("attn-deny", pane), t("Refuser", "Deny"), false, pane, cx)),
                    )
                }),
        );
    }
    Some(list)
}

fn queue_btn(
    id: impl Into<ElementId>,
    label: &'static str,
    allow: bool,
    pane: usize,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    div()
        .id(id)
        .debug_selector(move || if allow { "attn-allow".into() } else { "attn-deny".into() })
        .h(px(20.))
        .px_1p5()
        .rounded(px(6.))
        .h_flex()
        .items_center()
        .cursor_pointer()
        .text_size(px(theme::TEXT_TINY))
        .when(allow, |d| d.bg(theme::primary()).text_color(theme::on_primary()))
        .when(!allow, |d| d.text_color(theme::red()))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.decide_approval(pane, allow, cx);
            cx.stop_propagation();
        }))
        .child(label)
}

/// The projects, each as its planet. A click keeps only its conversations; another gives all back.
fn planets(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    // What a planet has to say: a chat that waits, failed, or finished unseen.
    let sessions = ws.session_snapshots(cx);
    let buttons: Vec<_> = ws
        .projects
        .iter()
        .enumerate()
        .map(|(pi, entry)| {
            use crate::attention::AttentionState as S;
            let key = project_key(entry);
            let state = sessions.iter().filter(|s| s.project_key == key).map(|s| s.state).max_by_key(|s| s.rank());
            let mark = match state {
                Some(S::NeedsApproval) => Some(theme::amber()),
                Some(S::Error) => Some(theme::red()),
                Some(S::DoneUnread) => Some(theme::green()),
                _ => None,
            };
            let on = ws.project_filter.as_ref() == Some(&entry.project.path);
            let name = SharedString::from(entry.project.name.clone());
            let (hover_key, move_key, bounds_key) = (key.clone(), key.clone(), key.clone());
            let bounds = ws.avatar_bounds.clone();
            div()
                .id(("project", pi))
                .debug_selector(move || format!("project-{pi}"))
                .relative()
                .flex_none()
                .size(px(PLANET_BUTTON))
                .rounded(px(theme::RADIUS_CONTROL))
                .h_flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(on, |d| d.bg(theme::bg_selected()))
                .when(!on, |d| d.hover(|d| d.bg(theme::bg_hover())))
                .when(ws.project_filter.is_some() && !on, |d| d.opacity(0.5))
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx))
                .on_hover(cx.listener(move |this, hovered, _, cx| this.avatar_hover(&hover_key, *hovered, cx)))
                .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| this.avatar_look_at(&move_key, ev.position, cx)))
                .on_click(cx.listener(move |this, _, _, cx| this.filter_project(pi, cx)))
                .child(
                    div()
                        .relative()
                        .size(px(PLANET))
                        .child(avatar::render_at(avatar::avatar_for_key(&key), ws.avatar_pose(&key), ws.avatar_cue(&key, cx), PLANET))
                        .child(
                            canvas(
                                move |b, _, _| {
                                    bounds.borrow_mut().insert(bounds_key, b);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        ),
                )
                .children(mark.map(|color| ui::dot(color, 7.).absolute().top(px(3.)).right(px(3.))))
        })
        .collect();
    div()
        .id("planets")
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(2.))
        .px_2()
        // Three rows, then it scrolls: the conversations keep the room.
        .max_h(px(3.0 * (PLANET_BUTTON + 2.0)))
        .overflow_y_scroll()
        .children(buttons)
        .child(
            ui::icon_button("add-project", "folder-plus", t("Ajouter un dossier de projet", "Add a project folder"))
                .size(px(PLANET_BUTTON))
                .on_click(cx.listener(|this, _, _, cx| this.pick_project(cx))),
        )
}

/// Over the list: which project it is about, and what can be done with it.
fn list_header(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let chosen = ws.project_filter.as_ref().and_then(|path| ws.projects.iter().position(|e| e.project.path == *path));
    let label = chosen.map_or(t("Conversations", "Chats").to_string(), |pi| ws.projects[pi].project.name.clone());
    div()
        .flex_none()
        .h(px(34.))
        .pl_4()
        .pr_2()
        .h_flex()
        .items_center()
        .gap_0p5()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(if chosen.is_some() { theme::text() } else { theme::text_faint() })
                .child(label),
        )
        .children(chosen.map(|pi| {
            div()
                .h_flex()
                .child(project_menu(pi, cx))
                .child(ui::icon_button("all-projects", "x", t("Voir tous les projets", "Show all projects")).on_click(cx.listener(move |this, _, _, cx| this.filter_project(pi, cx))))
        }))
}

struct ChatRowState {
    current: bool,
    status: Status,
    /// Finished while the user was elsewhere; opening the chat clears it.
    unread: bool,
    /// Its place in the split, when there is one.
    pane_badge: Option<usize>,
    /// Agents at work for it.
    helpers: Vec<AgentKind>,
}

fn row_state(ws: &Workspace, conv: &ConversationSummary, chat_shown: bool, cx: &App) -> ChatRowState {
    let pane = ws.panes.iter().position(|p| p.read(cx).session_id().as_ref() == Some(&conv.id));
    ChatRowState {
        current: chat_shown && pane == Some(ws.focused),
        status: pane.map_or(Status::Empty, |i| ws.panes[i].read(cx).transcript.status),
        unread: pane.is_some_and(|i| ws.is_unread(i)),
        pane_badge: pane.filter(|i| ws.layout.count() > 1 && ws.layout.contains(*i)).map(|i| i + 1),
        helpers: pane.map(|i| ws.helpers(i, cx)).unwrap_or_default(),
    }
}

/// One conversation: its project and how it stands, its title, its branch and the mark of its agent.
fn conversation_row(
    ws: &Workspace,
    pi: usize,
    conv: &ConversationSummary,
    state: ChatRowState,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let current = state.current;
    let hovered = ws.hovered_conversation.as_deref() == Some(conv.id.as_str());
    let summary_open = ws.summary_open.contains(&conv.id);
    let project = &ws.projects[pi].project;
    let id = SharedString::from(conv.id.clone());
    let (hover_id, toggle_id, open) = (conv.id.clone(), conv.id.clone(), conv.clone());
    let tag = |color: Hsla| div().flex_none().h_flex().items_center().gap_1().text_size(px(theme::TEXT_TINY)).text_color(color);
    let status = match state.status {
        Status::WaitingApproval => tag(theme::amber()).child(ui::dot(theme::amber(), 6.)).child(t("À valider", "To approve")),
        Status::Error => tag(theme::red()).child(icon("circle-alert").size_3()).child(t("Erreur", "Error")),
        Status::Working => tag(theme::blue()).child(div().size(px(10.)).child(Spinner::new().xsmall().color(theme::blue()))).child(t("En cours", "Working")),
        _ if !state.helpers.is_empty() => tag(theme::blue()).child(ui::dot(theme::blue(), 6.)).child(t("Sous-agents", "Subagents")),
        _ if state.unread => tag(theme::green()).child(icon("check").size_3()).child(t("Terminé", "Done")),
        _ => tag(theme::text_faint()).child(relative_time(conv.updated_at_ms)),
    };
    let marks = if state.helpers.is_empty() {
        div().flex_none().child(ui::agent_logo(conv.agent, 14.))
    } else {
        let mut kinds = vec![conv.agent];
        kinds.extend(state.helpers);
        ui::agent_stack(&kinds, 3, 18.)
    };
    let actions = div()
        .h_flex()
        .flex_none()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            ui::icon_button(SharedString::from(format!("files-{id}")), if summary_open { "chevron-down" } else { "chevron-right" }, t("Fichiers modifiés", "Changed files"))
                .size(px(20.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_summary(&toggle_id, cx);
                    cx.stop_propagation();
                })),
        )
        .child(conversation_trash(pi, conv.clone(), cx));
    let line = || div().w_full().h_flex().items_center().gap_1p5();
    // Without a branch the mark goes at the end of the title.
    let (end_of_title, last) = match &conv.branch {
        None => (Some(marks), None),
        Some(branch) => (
            None,
            Some(
                line()
                    .h(px(18.))
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_faint())
                    .child(icon("git-branch").size_3().flex_none())
                    .child(div().flex_1().min_w_0().truncate().child(crate::data::short_branch(branch)))
                    .child(marks),
            ),
        ),
    };
    div()
        .id(SharedString::from(format!("conv-{id}")))
        .debug_selector(move || format!("conv-{id}"))
        .v_flex()
        .gap_px()
        .px_2()
        .py_1p5()
        .rounded(px(theme::RADIUS_CONTROL))
        .cursor_pointer()
        .when(current, |d| d.bg(theme::bg_selected()))
        .when(!current, |d| d.hover(|d| d.bg(theme::bg_hover())))
        .on_hover(cx.listener(move |this, hovered, _, cx| {
            if *hovered {
                this.set_hovered_conversation(Some(hover_id.clone()), cx);
            } else if this.hovered_conversation.as_ref() == Some(&hover_id) {
                this.set_hovered_conversation(None, cx);
            }
        }))
        .on_click(cx.listener(move |this, _, window, cx| this.open_conversation(pi, open.clone(), window, cx)))
        .child(
            line()
                .h(px(20.))
                .child(crate::chat_pane::planet(project, 14.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(project.name.clone()),
                )
                .children(state.pane_badge.map(|n| {
                    div().font_family(theme::MONO).text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(n.to_string())
                }))
                .map(|d| if hovered { d.child(actions) } else { d.child(status) }),
        )
        .child(
            line()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_UI))
                        .text_color(if current || state.unread { theme::text() } else { theme::text().opacity(0.85) })
                        .child(crate::mention::plain(&conv.title)),
                )
                .children(end_of_title),
        )
        .children(last)
}

/// Unfolded under a conversation: one-line recap, then a mini table of the files the
/// session changed (kind, path, +added -removed).
fn summary_panel(conv: &ConversationSummary) -> impl IntoElement {
    let note = |text: &str| {
        div()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::text_faint())
            .child(text.to_string())
            .into_any_element()
    };
    let body = match &conv.summary {
        None => note(t("Résumé indisponible", "Summary unavailable")),
        Some(s) if s.files.is_empty() => note(t("Aucun fichier modifié", "No changed files")),
        Some(s) => {
            let (adds, dels) = summary::totals(&s.files);
            let (shown, hidden) = summary::visible_rows(&s.files, summary::MAX_ROWS);
            div()
                .v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(s.recap.clone()),
                )
                .child(
                    div()
                        .v_flex()
                        .rounded(px(theme::RADIUS_CONTROL))
                        .border_1()
                        .border_color(theme::border_faint())
                        .py_0p5()
                        .children(shown.iter().map(file_row))
                        .when(hidden > 0, |d| {
                            d.child(
                                div()
                                    .px_1p5()
                                    .text_size(px(theme::TEXT_TINY))
                                    .text_color(theme::text_faint())
                                    .child(tr!("+{hidden} autres", "+{hidden} more")),
                            )
                        }),
                )
                .child(
                    div()
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child(tr!("{} fichier{}  +{adds} -{dels}", "{} file{}  +{adds} -{dels}", s.files.len(), if s.files.len() > 1 { "s" } else { "" })),
                )
                .into_any_element()
        }
    };
    div().px_2().pb_1p5().child(body)
}

fn file_row(f: &FileChange) -> impl IntoElement {
    let color = match f.kind {
        ChangeKind::Added => theme::green(),
        ChangeKind::Modified => theme::amber(),
        ChangeKind::Deleted => theme::red(),
    };
    let count = |n: Option<u32>, sign: char, color: Hsla| {
        div()
            .flex_none()
            .text_color(color)
            .child(n.map_or_else(|| "–".to_string(), |n| format!("{sign}{n}")))
    };
    div()
        .h_flex()
        .items_center()
        .gap_1p5()
        .px_1p5()
        .h(px(18.))
        .font_family(theme::MONO)
        .text_size(px(theme::TEXT_TINY))
        .child(div().flex_none().w(px(10.)).text_color(color).child(summary::kind_badge(f.kind)))
        .child(div().flex_1().min_w_0().truncate().text_color(theme::text_muted()).child(f.path.clone()))
        .child(count(f.adds, '+', theme::green()))
        .child(count(f.dels, '-', theme::red()))
}

/// Per-conversation trash button, matching the project trash icon ergonomics.
fn conversation_trash(pi: usize, conv: ConversationSummary, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    Button::new(SharedString::from(format!("conv-delete-{}", conv.id)))
        .ghost()
        .xsmall()
        .rounded(px(theme::RADIUS_CONTROL))
        .text_color(theme::text_muted())
        .icon(icon("trash"))
        .tooltip(t("Supprimer la conversation", "Delete chat"))
        .on_click(move |_, window, cx| {
            this.update(cx, |ws, cx| ws.delete_conversation(pi, conv.clone(), window, cx)).ok();
            cx.stop_propagation();
        })
}

/// Per-project trash button; its menu confirms removing the project from the list.
fn project_menu(pi: usize, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    Button::new(("project-menu", pi))
        .ghost()
        .rounded(px(theme::RADIUS_CONTROL))
        .text_color(theme::text_muted())
        .icon(icon("trash"))
        .tooltip(t("Retirer le projet", "Remove project"))
        .dropdown_menu({
            let this = this.clone();
            move |menu, _, _| {
                let this = this.clone();
                menu.item(PopupMenuItem::new(t("Retirer de la liste", "Remove from list")).on_click(move |_, _, cx| {
                    this.update(cx, |ws, cx| ws.remove_project(pi, cx)).ok();
                }))
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage;

    #[core::prelude::v1::test]
    fn sidebar_row_metrics_and_usage_card_clearance() {
        const { assert!(PLANET < PLANET_BUTTON && MASTER_PLANET < MASTER_ROW_H) };
        assert!(usage::USAGE_CARD_BOTTOM > usage::footer_height() + SETTINGS_ROW_H + SETTINGS_MB);
    }
}
