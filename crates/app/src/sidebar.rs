//! Left sidebar: quiet action rows, projects with their conversations, usage footer.

use agentdeck_core::AgentKind;
use agentdeck_store::ConversationSummary;
use gpui_kit::component::button::*;
use gpui_kit::component::input::Input;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::avatar::{self, AvatarPose};
use crate::data::relative_time;
use crate::session::Status;
use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::{DragSidebar, ProjectEntry, Workspace};

/// Conversations shown per project until "Show more" is clicked.
const COLLAPSED_LIMIT: usize = 5;
const ROW_H: f32 = 30.0;
pub const CHAT_ROW_H: f32 = 52.0;
/// "Loading…", "No chats yet" and "Show more" lines under a project.
const NOTE_ROW_H: f32 = 28.0;
pub const SETTINGS_ROW_H: f32 = 30.0;
pub const SETTINGS_MB: f32 = 8.0;
const TRAFFIC_LIGHTS_W: f32 = 78.0;
const ACTION_SLOT_W: f32 = 44.0;

/// Icon + label row of the top actions (New chat, Search).
fn action_row(name: &str) -> Div {
    div()
        .h_flex()
        .items_center()
        .gap_2p5()
        .h(px(30.))
        .px_2()
        .rounded(px(theme::RADIUS_CONTROL))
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

/// Ids of the conversation rows currently listed (expanded projects, filter, "Show more").
pub fn visible_chat_ids(ws: &Workspace, cx: &App) -> Vec<String> {
    let query = ws.query(cx);
    ws.projects
        .iter()
        .filter(|e| !query.is_empty() || e.expanded)
        .flat_map(|e| {
            let (_, matching) = matching_chats(e, &query);
            matching.into_iter().take(chat_limit(e, &query)).map(|c| c.id.clone()).collect::<Vec<_>>()
        })
        .collect()
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let query = ws.query(cx);
    let active_session: Option<String> = ws.panes.get(ws.focused).and_then(|p| p.read(cx).session_id());
    // Conversations currently being worked on in a visible pane (muted spinner instead of the mark).
    let running: Vec<String> = ws
        .panes
        .iter()
        .take(ws.layout.count())
        .filter_map(|p| {
            let p = p.read(cx);
            (p.transcript.status == Status::Working || p.transcript.status == Status::Starting)
                .then(|| p.session_id())
                .flatten()
        })
        .collect();
    let waiting: Vec<String> = ws
        .panes
        .iter()
        .take(ws.layout.count())
        .filter_map(|p| {
            let p = p.read(cx);
            (p.transcript.status == Status::WaitingApproval).then(|| p.session_id()).flatten()
        })
        .collect();
    let pane_of: Vec<(String, usize)> = ws
        .panes
        .iter()
        .take(ws.layout.count())
        .enumerate()
        .filter_map(|(i, p)| p.read(cx).session_id().map(|id| (id, i + 1)))
        .collect();

    // Conversations whose visible pane ended in an error.
    let errored: Vec<String> = ws
        .panes
        .iter()
        .take(ws.layout.count())
        .filter_map(|p| {
            let p = p.read(cx);
            (p.transcript.status == Status::Error).then(|| p.session_id()).flatten()
        })
        .collect();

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
            ui::icon_button("hide-sidebar", "panel-left", "Hide sidebar  ⌘B")
                .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
        );

    let actions = div()
        .v_flex()
        .gap_px()
        .px_2()
        .pb_3()
        .flex_none()
        .child(new_chat_row(ws, cx))
        .child(
            action_row("search")
                .child(div().flex_1().min_w_0().child(Input::new(&ws.search).appearance(false).bordered(false).small())),
        );

    let section = div()
        .group("projects-header")
        .h_flex()
        .items_center()
        .justify_between()
        .h(px(28.))
        .pl_4()
        .pr_2()
        .flex_none()
        .child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child("Projects"))
        .child(
            div()
                .h_flex()
                .gap_0p5()
                .opacity(0.55)
                .group_hover("projects-header", |s| s.opacity(1.))
                .child(
                    ui::icon_button("refresh", "refresh-cw", "Refresh conversations")
                        .size(px(22.))
                        .on_click(cx.listener(|this, _, _, cx| this.reload_all(cx))),
                )
                .child(
                    ui::icon_button("add-project", "folder-plus", "Add project folder")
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
                .child("Add a project folder"),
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

        let row = div()
            .id(("project", pi))
            .relative()
            .h_flex()
            .items_center()
            .gap_1p5()
            .h(px(ROW_H))
            .pl_2()
            .pr_2()
            .rounded(px(theme::RADIUS_CONTROL))
            .cursor_pointer()
            .hover(|d| d.bg(theme::bg_hover()))
            .on_hover(cx.listener(move |this, hovered, _, cx| {
                if *hovered {
                    this.set_hovered_project(Some(pi), cx);
                } else if this.hovered_project == Some(pi) {
                    this.set_hovered_project(None, cx);
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_project(pi, cx)))
            .child(
                icon(if open { "chevron-down" } else { "chevron-right" })
                    .size_3()
                    .text_color(theme::text_faint())
                    .flex_none(),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(show_actions, |d| d.pr(px(ACTION_SLOT_W)))
                    .text_size(px(theme::TEXT_UI))
                    .font_weight(if selected { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                    .text_color(if selected { theme::text() } else { theme::text_muted() })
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
                        .gap_0()
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                this.select(pi, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(quiet_action(new_chat_menu(pi, cx)))
                        .child(quiet_action(project_menu(pi, cx))),
                )
            });

        let mut block = div().v_flex().gap_px().child(row);

        if open {
            let limit = chat_limit(entry, &query);
            if matching.is_empty() {
                block = block.child(
                    div()
                        .pl(px(12.))
                        .h(px(NOTE_ROW_H))
                        .h_flex()
                        .items_center()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_faint())
                        .child(if entry.loading {
                            "Loading…"
                        } else if entry.conversations.is_empty() {
                            "No chats yet"
                        } else {
                            "No matching chats"
                        }),
                );
            }
            for (ci, conv) in matching.iter().take(limit).enumerate() {
                let current = active_session.as_deref() == Some(conv.id.as_str());
                let busy = running.contains(&conv.id);
                let awaiting = waiting.contains(&conv.id);
                let failed = errored.contains(&conv.id);
                let pane_badge = pane_of.iter().find(|(id, _)| id == &conv.id).map(|(_, n)| *n);
                let path = entry.project.path.to_string_lossy();
                let avatar_key = if path.is_empty() { conv.id.as_str() } else { path.as_ref() };
                block = block.child(conversation_row(
                    pi,
                    ci,
                    conv,
                    RowIdentity {
                        project_name: &entry.project.name,
                        avatar: avatar::avatar_for_key(avatar_key),
                        pose: ws.avatar_pose(&conv.id),
                        bounds: ws.avatar_bounds.clone(),
                    },
                    ChatRowState {
                        current,
                        busy,
                        awaiting,
                        failed,
                        pane_badge,
                        show_pane_badge: ws.layout.count() > 1,
                    },
                    cx,
                ));
            }
            if matching.len() > COLLAPSED_LIMIT && query.is_empty() {
                let label = if entry.show_all {
                    "Show less".to_string()
                } else {
                    format!("Show {} more", matching.len() - COLLAPSED_LIMIT)
                };
                block = block.child(
                    div()
                        .id(("more", pi))
                        .h(px(NOTE_ROW_H))
                        .h_flex()
                        .items_center()
                        .pl(px(12.))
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
                .child("No matching project or conversation"),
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
                .child("Réglages"),
        )
        .when(ws.usage_open, |d| {
            d.child(
                // Click-away layer under the card.
                div()
                    .id("usage-backdrop")
                    .absolute()
                    .inset_0()
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_usage(cx))),
            )
            .child(crate::usage::card(ws, cx))
        })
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

struct ChatRowState {
    current: bool,
    busy: bool,
    awaiting: bool,
    failed: bool,
    pane_badge: Option<usize>,
    show_pane_badge: bool,
}

/// Who the row belongs to: project label and its avatar.
struct RowIdentity<'a> {
    project_name: &'a str,
    avatar: avatar::AvatarKind,
    pose: AvatarPose,
    bounds: std::rc::Rc<std::cell::RefCell<std::collections::HashMap<String, Bounds<Pixels>>>>,
}

/// Conversation under a project: avatar, title over "project · agent · time",
/// then one discreet status on the right.
fn conversation_row(
    pi: usize,
    ci: usize,
    conv: &ConversationSummary,
    who: RowIdentity,
    state: ChatRowState,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let c = conv.clone();
    let current = state.current;
    let hover_id = conv.id.clone();
    let move_id = conv.id.clone();
    let bounds_id = conv.id.clone();
    let bounds = who.bounds;
    let subtitle = format!(
        "{} · {} · {}",
        who.project_name,
        theme::agent_name(conv.agent),
        relative_time(conv.updated_at_ms)
    );
    div()
        .id(("conv", pi * 10_000 + ci))
        .h_flex()
        .items_center()
        .gap(px(10.))
        .h(px(CHAT_ROW_H))
        .py(px(9.))
        .px(px(12.))
        .rounded(px(theme::RADIUS_CARD))
        .cursor_pointer()
        .when(current, |d| d.bg(theme::bg_selected()))
        .hover(|d| d.bg(if current { theme::bg_selected() } else { theme::bg_hover() }))
        .tooltip(ui::tip(theme::agent_name(conv.agent)))
        .on_hover(cx.listener(move |this, hovered, _, cx| this.avatar_hover(&hover_id, *hovered, cx)))
        .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
            this.avatar_look_at(&move_id, ev.position, cx)
        }))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.open_conversation(pi, c.clone(), window, cx)
        }))
        .child(
            div()
                .relative()
                .flex_none()
                .size(px(avatar::AVATAR_SIZE))
                .child(avatar::render(who.avatar, who.pose))
                .child(
                    canvas(
                        move |b, _, _| {
                            bounds.borrow_mut().insert(bounds_id, b);
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                ),
        )
        .child(
            div()
                .v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme::TEXT_UI))
                        .font_weight(if current { FontWeight::MEDIUM } else { FontWeight::NORMAL })
                        .text_color(if current { theme::text() } else { theme::text_muted() })
                        .child(conv.title.clone()),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child(subtitle),
                ),
        )
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_1p5()
                .flex_none()
                .child(if state.awaiting {
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme::amber())
                        .text_color(theme::amber())
                        .text_size(px(theme::TEXT_TINY))
                        .font_weight(FontWeight::MEDIUM)
                        .child("Valider")
                        .into_any_element()
                } else if state.busy {
                    div()
                        .size(px(10.))
                        .child(Spinner::new().xsmall().color(theme::text_muted()))
                        .into_any_element()
                } else if state.failed {
                    icon("circle-alert").size(px(12.)).text_color(theme::red()).into_any_element()
                } else if current {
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
                }),
        )
}

/// "New chat" row with an agent choice, targeting the focused pane and the selected project.
fn new_chat_row(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    let selected = ws.selected;
    let item = move |kind: AgentKind, this: WeakEntity<Workspace>| {
        PopupMenuItem::new(format!("New {} chat", theme::agent_name(kind)))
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
        .child(action_row("square-pen").w_full().text_color(theme::text()).child("New chat"))
        .dropdown_menu(move |menu, _, _| {
            menu.item(item(AgentKind::Claude, this.clone())).item(item(AgentKind::Codex, this.clone()))
        })
}

/// 20px hit target that keeps the row actions visually quiet.
fn quiet_action(child: impl IntoElement) -> Div {
    div().flex_none().size(px(20.)).h_flex().items_center().justify_center().child(child)
}

/// Per-project "+" : new conversation, Claude or Codex.
fn new_chat_menu(pi: usize, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    Button::new(("project-new", pi))
        .ghost()
        .xsmall()
        .compact()
        .rounded(px(theme::RADIUS_SM))
        .text_color(theme::text_muted())
        .icon(icon("plus").size_3())
        .tooltip("New conversation")
        .dropdown_menu({
            let this = this.clone();
            move |menu, _, _| {
                let mk = |kind: AgentKind| {
                    let this = this.clone();
                    PopupMenuItem::new(format!("New {} chat", theme::agent_name(kind))).on_click(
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

/// Per-project "…" menu: remove from the list.
fn project_menu(pi: usize, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    Button::new(("project-menu", pi))
        .ghost()
        .xsmall()
        .compact()
        .rounded(px(theme::RADIUS_SM))
        .text_color(theme::text_muted())
        .icon(icon("ellipsis").size_3())
        .tooltip("More")
        .dropdown_menu({
            let this = this.clone();
            move |menu, _, _| {
                let this = this.clone();
                menu.item(PopupMenuItem::new("Remove from list").on_click(move |_, _, cx| {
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
        assert_eq!(CHAT_ROW_H, 52.0);
        assert_eq!(avatar::AVATAR_SIZE, 34.0);
        assert!(usage::USAGE_CARD_BOTTOM > usage::footer_height() + SETTINGS_ROW_H + SETTINGS_MB);
    }
}
