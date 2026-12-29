//! Left sidebar: quiet action rows, projects with their conversations, usage footer.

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

/// Conversations shown per project until "Show more" is clicked.
const COLLAPSED_LIMIT: usize = 5;
pub const PROJECT_ROW_H: f32 = 56.0;
pub const CHAT_ROW_H: f32 = 30.0;
/// Left indent of the chat rows and notes under their project.
const CHAT_INDENT: f32 = 22.0;
/// "Chargement…", "Aucune conversation" and "Show more" lines under a project.
const NOTE_ROW_H: f32 = 28.0;
pub const SETTINGS_ROW_H: f32 = 30.0;
pub const SETTINGS_MB: f32 = 8.0;
/// Sidebar Search stays a single compact action row.
pub const SEARCH_ROW_H: f32 = 30.0;
const TRAFFIC_LIGHTS_W: f32 = 78.0;
const ACTION_SLOT_W: f32 = 72.0;

/// Icon + label row of the top actions (New chat, Search).
fn action_row(name: &str) -> Div {
    div()
        .h_flex()
        .items_center()
        .gap_2p5()
        .h(px(30.))
        .px_2()
        .rounded(px(theme::RADIUS_CONTROL))
        .text_size(px(theme::TEXT_UI))
        .text_color(theme::text_muted())
        .child(icon(name).size_4().flex_none())
}

/// Conversations of a project matching the sidebar filter.
fn matching_chats<'a>(entry: &'a ProjectEntry, query: &str) -> (bool, Vec<&'a ConversationSummary>) {
    let name_match = query.is_empty() || entry.project.name.to_lowercase().contains(query);
    let matching = entry
        .conversations
        .iter()
        .filter(|c| query.is_empty() || name_match || c.title.to_lowercase().contains(query))
        .collect();
    (name_match, matching)
}

fn chat_limit(entry: &ProjectEntry, query: &str) -> usize {
    if entry.show_all || !query.is_empty() { usize::MAX } else { COLLAPSED_LIMIT }
}

/// Avatar key of a project row (see [`avatar::project_avatar_key`]).
pub fn project_key(entry: &ProjectEntry) -> String {
    avatar::project_avatar_key(&entry.project.path.to_string_lossy(), &entry.project.name)
}

/// Avatar keys of the project rows currently listed (sidebar filter applied).
pub fn visible_project_keys(ws: &Workspace, cx: &App) -> Vec<String> {
    let query = ws.query(cx);
    ws.projects
        .iter()
        .filter(|e| {
            let (name_match, matching) = matching_chats(e, &query);
            query.is_empty() || name_match || !matching.is_empty()
        })
        .map(project_key)
        .collect()
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let query = ws.query(cx);
    let active_session: Option<String> = ws.panes.get(ws.focused).and_then(|p| p.read(cx).session_id());
    // Conversations currently being worked on, shown or not (muted spinner instead of the mark).
    let running: Vec<String> = ws
        .panes
        .iter()
        .filter_map(|p| {
            let p = p.read(cx);
            (p.transcript.status == Status::Working).then(|| p.session_id()).flatten()
        })
        .collect();
    let waiting: Vec<String> = ws
        .panes
        .iter()
        .filter_map(|p| {
            let p = p.read(cx);
            (p.transcript.status == Status::WaitingApproval).then(|| p.session_id()).flatten()
        })
        .collect();
    let pane_of: Vec<(String, usize)> = ws
        .panes
        .iter()
        .enumerate()
        .filter(|(i, _)| ws.layout.contains(*i))
        .filter_map(|(i, p)| p.read(cx).session_id().map(|id| (id, i + 1)))
        .collect();

    // Conversations whose pane ended in an error.
    let errored: Vec<String> = ws
        .panes
        .iter()
        .filter_map(|p| {
            let p = p.read(cx);
            (p.transcript.status == Status::Error).then(|| p.session_id()).flatten()
        })
        .collect();

    // Conversations that finished while the user was looking elsewhere.
    let unread: Vec<String> =
        ws.panes.iter().enumerate().filter(|(i, _)| ws.is_unread(*i)).filter_map(|(_, p)| p.read(cx).session_id()).collect();

    // Titlebar band: room for the traffic lights, collapse button on the right.
    let top = div()
        .h_flex()
        .items_center()
        .justify_end()
        .h(px(theme::TOPBAR_H))
        .pl(px(TRAFFIC_LIGHTS_W))
        .pr_3()
        .flex_none()
        .window_control_area(WindowControlArea::Drag)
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
        .child(new_chat_row(ws, cx))
        .child(
            action_row("search")
                .id("sidebar-search")
                .h(px(SEARCH_ROW_H))
                .flex_none()
                .overflow_hidden()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        // The input insets its own text; pull it back onto the column of the other rows.
                        .ml(px(-8.))
                        .child(Input::new(&ws.search).appearance(false).bordered(false).small()),
                ),
        )
        .child(mission_control_row(ws, cx))
        .child(worktree_row(ws, cx))
        .child(arena_row(cx));

    let section = div()
        .group("projects-header")
        .h_flex()
        .items_center()
        .justify_between()
        .h(px(28.))
        .pl_4()
        .pr_2()
        .flex_none()
        .child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(t("Projets", "Projects")))
        .child(
            div()
                .h_flex()
                .gap_0p5()
                .opacity(0.55)
                .group_hover("projects-header", |s| s.opacity(1.))
                .child(
                    ui::icon_button("refresh", "refresh-cw", t("Actualiser les conversations", "Refresh chats"))
                        .size(px(22.))
                        .on_click(cx.listener(|this, _, _, cx| this.reload_all(cx))),
                )
                .child(
                    ui::icon_button("add-project", "folder-plus", t("Ajouter un dossier de projet", "Add a project folder"))
                        .size(px(22.))
                        .on_click(cx.listener(|this, _, _, cx| this.pick_project(cx))),
                ),
        );

    let mut list = div().v_flex().gap(px(2.)).px_2().pb_3();
    if ws.projects.is_empty() {
        list = list.child(
            div()
                .id("empty-add")
                .h_flex()
                .items_center()
                .gap_2p5()
                .h(px(30.))
                .px_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .text_color(theme::text_muted())
                .hover(|d| d.bg(theme::bg_hover()))
                .on_click(cx.listener(|this, _, _, cx| this.pick_project(cx)))
                .child(icon("folder-plus").size_4())
                .child(t("Ajouter un dossier", "Add folder")),
        );
    }

    let mut shown = 0;
    for (pi, entry) in ws.projects.iter().enumerate() {
        let (name_match, matching) = matching_chats(entry, &query);
        if !query.is_empty() && !name_match && matching.is_empty() {
            continue;
        }
        shown += 1;

        let selected = ws.selected == Some(pi);
        let show_actions = ws.hovered_project == Some(pi) || ws.sidebar_menu_project == Some(pi);
        let open = if query.is_empty() { entry.expanded } else { true };
        let count = entry.conversations.len();
        let key = project_key(entry);
        let hover_key = key.clone();
        let move_key = key.clone();
        let bounds_key = key.clone();
        let bounds = ws.avatar_bounds.clone();

        let row = div()
            .id(("project", pi))
            .relative()
            .h_flex()
            .items_center()
            .h(px(PROJECT_ROW_H))
            .py(px(9.))
            .px(px(10.))
            .gap(px(10.))
            .rounded(px(theme::RADIUS_CARD))
            .cursor_pointer()
            .hover(|d| d.bg(theme::bg_hover()))
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                if *hovered {
                    this.set_hovered_project(Some(pi), cx);
                } else if this.hovered_project == Some(pi) {
                    this.set_hovered_project(None, cx);
                }
                this.avatar_hover(&hover_key, *hovered, cx);
            }))
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                this.avatar_look_at(&move_key, ev.position, cx)
            }))
            // Folding or unfolding also winks the project's avatar (see `toggle_project`).
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_project(pi, cx)))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .size(px(avatar::AVATAR_SIZE))
                    .child(avatar::render(
                        avatar::avatar_for_key(&key),
                        ws.avatar_pose(&key),
                        ws.avatar_cue(&key, cx),
                    ))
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
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(show_actions, |d| d.pr(px(ACTION_SLOT_W)))
                    .text_size(px(theme::TEXT_UI))
                    .text_color(if selected || open { theme::text() } else { theme::text_muted() })
                    .child(entry.project.name.clone()),
            )
            .when(count > 0 && !show_actions, |d| {
                d.child(
                    div()
                        .flex_none()
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child(format!("{count}")),
                )
            })
            .when(show_actions, |d| {
                d.child(
                    // Overlay the trailing edge so idle rows keep the count flush right,
                    // including empty projects that have no count at all.
                    div()
                        .absolute()
                        .right(px(4.))
                        .top_0()
                        .bottom_0()
                        .h_flex()
                        .items_center()
                        .gap(px(2.))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.select(pi, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(new_chat_menu(pi, cx))
                        .child(project_menu(pi, cx)),
                )
            });

        let mut block = div().v_flex().gap_px().child(row);

        if open {
            let limit = chat_limit(entry, &query);
            if matching.is_empty() {
                block = block.child(
                    div()
                        .pl(px(CHAT_INDENT))
                        .h(px(NOTE_ROW_H))
                        .h_flex()
                        .items_center()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_faint())
                        .child(if entry.loading {
                            t("Chargement…", "Loading…")
                        } else if entry.conversations.is_empty() {
                            t("Aucune conversation", "No chats")
                        } else {
                            t("Aucun résultat", "No results")
                        }),
                );
            }
            for (ci, conv) in matching.iter().take(limit).enumerate() {
                let current = active_session.as_deref() == Some(conv.id.as_str());
                let busy = running.contains(&conv.id);
                let awaiting = waiting.contains(&conv.id);
                let failed = errored.contains(&conv.id);
                let pane_badge = pane_of.iter().find(|(id, _)| id == &conv.id).map(|(_, n)| *n);
                let show_delete = ws.hovered_conversation.as_deref() == Some(conv.id.as_str());
                let summary_open = ws.summary_open.contains(&conv.id);
                block = block.child(conversation_row(
                    pi,
                    ci,
                    conv,
                    ChatRowState {
                        current,
                        busy,
                        awaiting,
                        failed,
                        unread: unread.contains(&conv.id),
                        pane_badge,
                        show_pane_badge: ws.layout.count() > 1,
                        show_delete,
                        summary_open,
                    },
                    cx,
                ));
                if summary_open {
                    block = block.child(summary_panel(conv));
                }
            }
            if matching.len() > COLLAPSED_LIMIT && query.is_empty() {
                let label = if entry.show_all {
                    t("Afficher moins", "Show less").to_string()
                } else {
                    tr!("Afficher {} de plus", "Show {} more", matching.len() - COLLAPSED_LIMIT)
                };
                block = block.child(
                    div()
                        .id(("more", pi))
                        .h(px(NOTE_ROW_H))
                        .h_flex()
                        .items_center()
                        .pl(px(CHAT_INDENT))
                        .rounded(px(theme::RADIUS_CONTROL))
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_faint())
                        .cursor_pointer()
                        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text_muted()))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_show_all(pi, cx)))
                        .child(label),
                );
            }
        }
        list = list.child(block);
    }
    if shown == 0 && !ws.projects.is_empty() {
        list = list.child(
            div()
                .p_3()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_faint())
                .child(t("Aucun projet ni conversation ne correspond", "No matching project or chat")),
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
        .children(attention_queue(ws, cx))
        .child(section)
        .child(div().id("sidebar-scroll").flex_1().min_h_0().overflow_y_scroll().child(list))
        .child(crate::usage::footer(ws, cx))
        .child(
            div()
                .id("open-settings")
                .h_flex()
                .items_center()
                .gap_2p5()
                .h(px(SETTINGS_ROW_H))
                .mx_2()
                .mb(px(SETTINGS_MB))
                .px_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .text_color(theme::text_muted())
                .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                .on_click(cx.listener(|this, _, window, cx| this.open_settings(window, cx)))
                .child(icon("settings").size_4().flex_none())
                .child(t("Réglages", "Settings")),
        )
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

/// First-class Mission Control entry under Search: always visible, with live counts.
fn mission_control_row(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let nav = ws.mission_nav(cx);
    let active = ws.mission_control;
    div()
        .id("sidebar-mission-control")
        .h_flex()
        .items_center()
        .gap_2p5()
        .h(px(30.))
        .px_2()
        .rounded(px(theme::RADIUS_CONTROL))
        .cursor_pointer()
        .when(active, |d| d.bg(theme::bg_selected()).text_color(theme::text()))
        .when(!active, |d| d.text_color(theme::text_muted()))
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
        .on_click(cx.listener(|this, _, _, cx| this.toggle_mission_control(cx)))
        .child(icon("layout-dashboard").size_4().flex_none())
        .child(div().flex_1().min_w_0().child("Mission Control"))
        .when(nav.badge().is_some(), |d| {
            d.when(nav.running > 0, |d| d.child(ui::badge(nav.running.to_string(), theme::blue())))
                .when(nav.attention > 0, |d| d.child(ui::badge(nav.attention.to_string(), theme::amber())))
        })
        .child(ui::kbd("⌘⇧J"))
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
        .h(px(PROJECT_ROW_H))
        .mb_1()
        .py(px(9.))
        .px(px(10.))
        .gap(px(10.))
        .rounded(px(theme::RADIUS_CARD))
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
                .size(px(avatar::AVATAR_SIZE))
                .child(avatar::render(AVATAR_KIND, ws.avatar_pose(AVATAR_KEY), m.cue()))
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
            ui::kbd("⌘⇧M").into_any_element()
        })
}

/// Isolated worktree chat for the selected project, without leaving the sidebar.
fn worktree_row(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    let selected = ws.selected;
    let item = move |kind: AgentKind, this: WeakEntity<Workspace>| {
        PopupMenuItem::new(tr!("Conversation {} isolée", "Isolated {} chat", theme::agent_name(kind)))
            .disabled(selected.is_none())
            .on_click(move |_, window, cx| {
                if let Some(pi) = selected {
                    this.update(cx, |ws, cx| ws.new_isolated_session(pi, kind, window, cx)).ok();
                }
            })
    };
    Button::new("new-worktree")
        .ghost()
        .w_full()
        .h(px(30.))
        .px_0()
        .child(action_row("git-branch").w_full().child("Worktree"))
        .dropdown_menu(move |menu, _, _| {
            menu.item(item(AgentKind::Claude, this.clone())).item(item(AgentKind::Codex, this.clone()))
        })
}

/// Open the Single-CLI Arena sheet from the sidebar.
fn arena_row(cx: &mut Context<Workspace>) -> impl IntoElement {
    action_row("swords")
        .id("sidebar-arena")
        .w_full()
        .cursor_pointer()
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
        .on_click(cx.listener(|this, _, window, cx| this.open_arena_setup(window, cx)))
        .child("Arena")
}

/// Compact queue of sessions that need the user. Hidden when nothing needs attention.
fn attention_queue(ws: &Workspace, cx: &mut Context<Workspace>) -> Option<impl IntoElement> {
    let sessions = ws.session_snapshots(cx);
    let queue = crate::attention::queue(&sessions);
    if queue.is_empty() {
        return None;
    }
    let mut list = div().v_flex().gap_px().px_2().pb_2().flex_none();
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
        let color = match item.state {
            crate::attention::AttentionState::NeedsApproval => theme::amber(),
            crate::attention::AttentionState::Error => theme::red(),
            _ => theme::green(),
        };
        let label = match item.state {
            crate::attention::AttentionState::NeedsApproval => t("À valider", "To approve"),
            crate::attention::AttentionState::Error => t("Erreur", "Error"),
            _ => t("Terminé", "Done"),
        };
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
                        .child(item.title.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(color)
                        .child(label),
                )
                .when(needs, |d| {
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

struct ChatRowState {
    current: bool,
    busy: bool,
    awaiting: bool,
    failed: bool,
    /// Finished while the user was elsewhere; opening the chat clears it.
    unread: bool,
    pane_badge: Option<usize>,
    show_pane_badge: bool,
    show_delete: bool,
    summary_open: bool,
}

/// Compact conversation line under its project: title, then one discreet status and
/// the relative time on the right.
fn conversation_row(
    pi: usize,
    ci: usize,
    conv: &ConversationSummary,
    state: ChatRowState,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let c = conv.clone();
    let hover_id = conv.id.clone();
    let leave_id = conv.id.clone();
    let current = state.current;
    let show_delete = state.show_delete;
    let summary_open = state.summary_open;
    let toggle_id = conv.id.clone();
    div()
        .id(("conv", pi * 10_000 + ci))
        .relative()
        .h_flex()
        .items_center()
        .gap_2()
        .h(px(CHAT_ROW_H))
        .pl(px(CHAT_INDENT))
        .pr_2()
        .rounded(px(theme::RADIUS_CONTROL))
        .cursor_pointer()
        .when(current, |d| d.bg(theme::bg_selected()))
        .hover(|d| d.bg(if current { theme::bg_selected() } else { theme::bg_hover() }))
        .tooltip(ui::tip(theme::agent_name(conv.agent)))
        .on_hover(cx.listener(move |this, hovered, _, cx| {
            if *hovered {
                this.set_hovered_conversation(Some(hover_id.clone()), cx);
            } else if this.hovered_conversation.as_deref() == Some(leave_id.as_str()) {
                this.set_hovered_conversation(None, cx);
            }
        }))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_conversation(pi, c.clone(), window, cx)
        }))
        .when(show_delete || summary_open, |d| {
            d.child(
                div()
                    .id(("conv-summary-toggle", pi * 10_000 + ci))
                    .absolute()
                    .left(px(4.))
                    .top_0()
                    .bottom_0()
                    .w(px(18.))
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(theme::RADIUS_CONTROL))
                    .text_color(theme::text_faint())
                    .hover(|d| d.text_color(theme::text()))
                    .tooltip(ui::tip(t("Fichiers modifiés", "Changed files")))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.toggle_summary(&toggle_id, cx);
                        cx.stop_propagation();
                    }))
                    .child(icon(if summary_open { "chevron-down" } else { "chevron-right" }).size_3()),
            )
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(show_delete, |d| d.pr(px(28.)))
                .text_size(px(theme::TEXT_UI))
                .text_color(if current { theme::text() } else { theme::text_muted() })
                .child(conv.title.clone()),
        )
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_1p5()
                .flex_none()
                .when(show_delete, |d| d.pr(px(26.)))
                .child(if state.awaiting {
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme::amber())
                        .text_color(theme::amber())
                        .text_size(px(theme::TEXT_TINY))
                        .child(t("Valider", "Approve"))
                        .into_any_element()
                } else if state.busy {
                    div()
                        .size(px(10.))
                        .child(Spinner::new().xsmall().color(theme::text_muted()))
                        .into_any_element()
                } else if state.failed {
                    icon("circle-alert").size(px(12.)).text_color(theme::red()).into_any_element()
                } else if state.unread {
                    div().size(px(6.)).rounded_full().bg(theme::blue()).into_any_element()
                } else {
                    div().into_any_element()
                })
                .when(state.show_pane_badge, |d| {
                    d.children(state.pane_badge.map(|n| {
                        div()
                            .font_family(theme::MONO)
                            .text_size(px(theme::TEXT_TINY))
                            .text_color(theme::text_faint())
                            .child(n.to_string())
                    }))
                })
                .child(
                    div()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child(relative_time(conv.updated_at_ms)),
                ),
        )
        .when(show_delete, |d| {
            d.child(
                div()
                    .absolute()
                    .right(px(4.))
                    .top_0()
                    .bottom_0()
                    .h_flex()
                    .items_center()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(conversation_trash(pi, ci, conv.clone(), cx)),
            )
        })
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
    div().pl(px(CHAT_INDENT)).pr_2().pb_1p5().child(body)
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
fn conversation_trash(pi: usize, ci: usize, conv: ConversationSummary, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    Button::new(("conv-delete", pi * 10_000 + ci))
        .ghost()
        .rounded(px(theme::RADIUS_CONTROL))
        .text_color(theme::text_muted())
        .icon(icon("trash"))
        .tooltip(t("Supprimer la conversation", "Delete chat"))
        .on_click(move |_, window, cx| {
            this.update(cx, |ws, cx| ws.delete_conversation(pi, conv.clone(), window, cx)).ok();
            cx.stop_propagation();
        })
}

/// "Nouvelle conversation" row with an agent choice, targeting the focused pane and the selected project.
fn new_chat_row(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    let selected = ws.selected;
    let item = move |kind: AgentKind, this: WeakEntity<Workspace>| {
        PopupMenuItem::new(tr!("Conversation {}", "{} chat", theme::agent_name(kind)))
            .disabled(selected.is_none())
            .on_click(move |_, window, cx| {
                if let Some(pi) = selected {
                    this.update(cx, |ws, cx| ws.new_session(pi, kind, window, cx)).ok();
                }
            })
    };
    Button::new("new-chat")
        .ghost()
        .w_full()
        .h(px(30.))
        .px_0()
        .child(action_row("square-pen").w_full().text_color(theme::text()).child(t("Nouvelle conversation", "New chat")))
        .dropdown_menu(move |menu, _, _| {
            menu.item(item(AgentKind::Claude, this.clone())).item(item(AgentKind::Codex, this.clone()))
        })
}

/// Per-project "+" : new conversation, Claude or Codex.
fn new_chat_menu(pi: usize, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    Button::new(("project-new", pi))
        .ghost()
        .rounded(px(theme::RADIUS_CONTROL))
        .text_color(theme::text_muted())
        .icon(icon("plus"))
        .tooltip(t("Nouvelle conversation", "New chat"))
        .dropdown_menu({
            let this = this.clone();
            move |menu, _, _| {
                let mk = |kind: AgentKind| {
                    let this = this.clone();
                    PopupMenuItem::new(tr!("Conversation {}", "{} chat", theme::agent_name(kind))).on_click(
                        move |_, window, cx| {
                            this.update(cx, |ws, cx| ws.new_session(pi, kind, window, cx)).ok();
                        },
                    )
                };
                menu.item(mk(AgentKind::Claude)).item(mk(AgentKind::Codex))
            }
        })
        .on_open_change({
            let this = this.clone();
            move |open, _, cx| {
                this.update(cx, |ws, cx| {
                    ws.set_sidebar_menu_project((*open).then_some(pi), cx);
                })
                .ok();
            }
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
        .on_open_change({
            let this = this.clone();
            move |open, _, cx| {
                this.update(cx, |ws, cx| {
                    ws.set_sidebar_menu_project((*open).then_some(pi), cx);
                })
                .ok();
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage;

    #[core::prelude::v1::test]
    fn sidebar_row_metrics_and_usage_card_clearance() {
        assert_eq!(PROJECT_ROW_H, 56.0);
        assert_eq!(CHAT_ROW_H, 30.0);
        assert_eq!(SEARCH_ROW_H, 30.0);
        assert!(CHAT_ROW_H < PROJECT_ROW_H);
        assert_eq!(avatar::AVATAR_SIZE, 38.0);
        assert!(usage::USAGE_CARD_BOTTOM > usage::footer_height() + SETTINGS_ROW_H + SETTINGS_MB);
    }
}
