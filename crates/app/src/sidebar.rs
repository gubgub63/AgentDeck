//! Left sidebar: new session, search, projects with their conversations.

use agentdeck_core::AgentKind;
use gpui_kit::component::button::*;
use gpui_kit::component::input::Input;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::data::relative_time;
use crate::theme;
use crate::ui::{self, icon};
use crate::workspace::{DragSidebar, Workspace};

/// Conversations shown per project until "Show more" is clicked.
const COLLAPSED_LIMIT: usize = 8;
const TRAFFIC_LIGHTS_W: f32 = 78.0;

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let query = ws.query(cx);
    let active_session: Option<String> = ws.panes.get(ws.focused).and_then(|p| p.read(cx).session_id());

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

    let new_session = div().px_3().pb_2().flex_none().child(new_session_button(ws, cx));

    let search = div().px_3().pb_2().flex_none().child(
        div()
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(30.))
            .px_2()
            .rounded(px(theme::RADIUS_CONTROL))
            .bg(theme::white(0.04))
            .border_1()
            .border_color(theme::border())
            .child(icon("search").size_3p5().text_color(theme::text_faint()))
            .child(div().flex_1().min_w_0().child(Input::new(&ws.search).appearance(false).bordered(false).small())),
    );

    let section = div()
        .h_flex()
        .items_center()
        .justify_between()
        .h(px(28.))
        .pl_4()
        .pr_3()
        .flex_none()
        .child(
            div()
                .text_size(px(theme::TEXT_TINY))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text_faint())
                .child("Projects"),
        )
        .child(
            div()
                .h_flex()
                .gap_0p5()
                .child(
                    ui::icon_button("refresh", "refresh-cw", "Refresh conversations")
                        .size(px(24.))
                        .on_click(cx.listener(|this, _, _, cx| this.reload_all(cx))),
                )
                .child(
                    ui::icon_button("add-project", "folder-plus", "Add project folder")
                        .size(px(24.))
                        .on_click(cx.listener(|this, _, _, cx| this.pick_project(cx))),
                ),
        );

    let mut list = div().v_flex().gap_px().px_2().pb_3();
    if ws.projects.is_empty() {
        list = list.child(
            div()
                .mx_1()
                .p_3()
                .v_flex()
                .gap_2()
                .rounded(px(theme::RADIUS_CARD))
                .border_1()
                .border_color(theme::border())
                .child(div().text_color(theme::text()).font_weight(FontWeight::MEDIUM).child("No project yet"))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child("Add a folder to start talking to an agent in it."),
                )
                .child(
                    Button::new("empty-add")
                        .small()
                        .outline()
                        .icon(icon("folder-plus"))
                        .label("Add project")
                        .on_click(cx.listener(|this, _, _, cx| this.pick_project(cx))),
                ),
        );
    }

    let mut shown = 0;
    for (pi, entry) in ws.projects.iter().enumerate() {
        let name_match = query.is_empty() || entry.project.name.to_lowercase().contains(&query);
        let matching: Vec<_> = entry
            .conversations
            .iter()
            .filter(|c| query.is_empty() || name_match || c.title.to_lowercase().contains(&query))
            .collect();
        if !query.is_empty() && !name_match && matching.is_empty() {
            continue;
        }
        shown += 1;

        let selected = ws.selected == Some(pi);
        let open = if query.is_empty() { entry.expanded } else { true };
        let group = format!("project-row-{pi}");
        let count = entry.conversations.len();

        let row = div()
            .id(("project", pi))
            .group(group.clone())
            .h_flex()
            .items_center()
            .gap_1p5()
            .h(px(30.))
            .pl_1p5()
            .pr_1()
            .rounded(px(theme::RADIUS_CONTROL))
            .cursor_pointer()
            .when(selected, |d| d.bg(theme::bg_hover()))
            .hover(|d| d.bg(theme::bg_hover()))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_project(pi, cx)))
            .child(
                icon(if open { "chevron-down" } else { "chevron-right" })
                    .size_3()
                    .text_color(theme::text_faint()),
            )
            .child(icon(if open { "folder-open" } else { "folder" }).size_4().text_color(theme::text_muted()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(if selected { theme::text() } else { theme::text_muted() })
                    .child(entry.project.name.clone()),
            )
            .child(
                // Right slot: conversation count, replaced by the "…" menu on hover.
                div()
                    .relative()
                    .flex_none()
                    .w(px(28.))
                    .h(px(24.))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .h_flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(theme::TEXT_TINY))
                            .text_color(theme::text_faint())
                            .group_hover(group.clone(), |s| s.opacity(0.))
                            .child(if count > 0 { count.to_string() } else { String::new() }),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .opacity(0.)
                            .group_hover(group.clone(), |s| s.opacity(1.))
                            // Keep clicks on the menu from toggling the row.
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(project_menu(pi, cx)),
                    ),
            );
        list = list.child(row);

        if open {
            let limit = if entry.show_all || !query.is_empty() { usize::MAX } else { COLLAPSED_LIMIT };
            if entry.conversations.is_empty() {
                list = list.child(
                    div()
                        .pl(px(36.))
                        .py_1()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_faint())
                        .child(if entry.loading { "Loading…" } else { "No conversation yet" }),
                );
            }
            for (ci, conv) in matching.iter().take(limit).enumerate() {
                let color = theme::agent_color(conv.agent);
                let current = active_session.as_deref() == Some(conv.id.as_str());
                let c = (*conv).clone();
                list = list.child(
                    div()
                        .id(("conv", pi * 10_000 + ci))
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .h(px(28.))
                        .pl(px(32.))
                        .pr_2()
                        .rounded(px(theme::RADIUS_CONTROL))
                        .cursor_pointer()
                        .when(current, |d| d.bg(theme::bg_selected()))
                        .hover(|d| d.bg(if current { theme::bg_selected() } else { theme::bg_hover() }))
                        .tooltip(ui::tip(theme::agent_name(conv.agent)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_conversation(pi, c.clone(), window, cx)
                        }))
                        .child(ui::dot(color, 6.))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_color(if current { theme::text() } else { theme::text_muted() })
                                .child(conv.title.clone()),
                        )
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(theme::TEXT_TINY))
                                .text_color(theme::text_faint())
                                .child(relative_time(conv.updated_at_ms)),
                        ),
                );
            }
            if matching.len() > COLLAPSED_LIMIT && query.is_empty() {
                let label = if entry.show_all {
                    "Show less".to_string()
                } else {
                    format!("Show {} more", matching.len() - COLLAPSED_LIMIT)
                };
                list = list.child(
                    div()
                        .id(("more", pi))
                        .pl(px(32.))
                        .py_1()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_faint())
                        .cursor_pointer()
                        .hover(|d| d.text_color(theme::text()))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_show_all(pi, cx)))
                        .child(label),
                );
            }
        }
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
        .child(new_session)
        .child(search)
        .child(section)
        .child(div().id("sidebar-scroll").flex_1().min_h_0().overflow_y_scroll().child(list))
        .child(crate::usage::footer(ws, cx))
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

/// "New session" with an agent choice, targeting the focused pane and the selected project.
fn new_session_button(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    let selected = ws.selected;
    let item = move |kind: AgentKind, this: WeakEntity<Workspace>| {
        PopupMenuItem::new(format!("New {} session", theme::agent_name(kind)))
            .disabled(selected.is_none())
            .on_click(move |_, window, cx| {
                if let Some(pi) = selected {
                    this.update(cx, |ws, cx| ws.new_session(pi, kind, window, cx)).ok();
                }
            })
    };
    Button::new("new-session")
        .outline()
        .w_full()
        .icon(icon("square-pen"))
        .label("New session")
        .dropdown_menu(move |menu, _, _| {
            menu.item(item(AgentKind::Claude, this.clone())).item(item(AgentKind::Codex, this.clone()))
        })
}

/// Per-project "…" menu: new session per agent, remove.
fn project_menu(pi: usize, cx: &mut Context<Workspace>) -> impl IntoElement {
    let this = cx.entity().downgrade();
    Button::new(("project-menu", pi))
        .ghost()
        .xsmall()
        .icon(icon("ellipsis"))
        .tooltip("More")
        .dropdown_menu(move |menu, _, _| {
            let mk = |kind: AgentKind| {
                let this = this.clone();
                PopupMenuItem::new(format!("New {} session", theme::agent_name(kind))).on_click(
                    move |_, window, cx| {
                        this.update(cx, |ws, cx| ws.new_session(pi, kind, window, cx)).ok();
                    },
                )
            };
            let remove = {
                let this = this.clone();
                PopupMenuItem::new("Remove from list").on_click(move |_, _, cx| {
                    this.update(cx, |ws, cx| ws.remove_project(pi, cx)).ok();
                })
            };
            menu.item(mk(AgentKind::Claude)).item(mk(AgentKind::Codex)).separator().item(remove)
        })
}
