//! Left sidebar: projects, their conversations, per-project "new session" buttons.

use agentdeck_core::AgentKind;
use gpui_kit::component::button::*;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::data::relative_time;
use crate::theme;
use crate::workspace::Workspace;

pub const WIDTH: f32 = 270.0;
/// Conversations shown per project until "Show more" is clicked.
const COLLAPSED_LIMIT: usize = 8;

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let th = cx.theme().clone();

    let header = div()
        .h_flex()
        .items_center()
        .justify_between()
        .h(px(40.))
        .px_3()
        .flex_none()
        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(th.muted_foreground).child("PROJECTS"))
        .child(
            div()
                .h_flex()
                .gap_1()
                .child(
                    Button::new("refresh")
                        .ghost()
                        .xsmall()
                        .icon(IconName::RefreshCw)
                        .tooltip("Refresh conversations")
                        .on_click(cx.listener(|this, _, _, cx| this.reload_all(cx))),
                )
                .child(
                    Button::new("add-project")
                        .ghost()
                        .xsmall()
                        .icon(IconName::Plus)
                        .tooltip("Add project folder")
                        .on_click(cx.listener(|this, _, _, cx| this.pick_project(cx))),
                ),
        );

    let mut list = div().v_flex().gap_0p5().px_2().pb_3();
    if ws.projects.is_empty() {
        list = list.child(
            div()
                .p_3()
                .text_sm()
                .text_color(th.muted_foreground)
                .child("No project yet. Click + to add a folder."),
        );
    }
    for (pi, entry) in ws.projects.iter().enumerate() {
        let selected = ws.selected == Some(pi);
        let chevron = if entry.expanded { IconName::ChevronDown } else { IconName::ChevronRight };

        let row = div()
            .id(("project", pi))
            .group("project-row")
            .h_flex()
            .items_center()
            .gap_1p5()
            .h(px(30.))
            .px_2()
            .rounded_md()
            .cursor_pointer()
            .when(selected, |d| d.bg(th.sidebar_accent))
            .hover(|d| d.bg(th.sidebar_accent))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_project(pi, cx)))
            .child(Icon::new(chevron).size_3().text_color(th.muted_foreground))
            .child(Icon::new(IconName::Folder).size_4().text_color(th.muted_foreground))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .child(entry.project.name.clone()),
            )
            .child(
                div()
                    .h_flex()
                    .gap_0p5()
                    .child(new_button(("new-claude", pi), AgentKind::Claude, pi, cx))
                    .child(new_button(("new-codex", pi), AgentKind::Codex, pi, cx))
                    .child(
                        Button::new(("rm", pi))
                            .ghost()
                            .xsmall()
                            .icon(IconName::Close)
                            .tooltip("Remove project from the list")
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_project(pi, cx))),
                    ),
            );
        list = list.child(row);

        if entry.expanded {
            let limit = if entry.show_all { usize::MAX } else { COLLAPSED_LIMIT };
            if entry.conversations.is_empty() {
                list = list.child(
                    div()
                        .pl_8()
                        .py_1()
                        .text_xs()
                        .text_color(th.muted_foreground)
                        .child(if entry.loading { "Loading…" } else { "No conversation yet" }),
                );
            }
            for (ci, conv) in entry.conversations.iter().take(limit).enumerate() {
                let color = theme::agent_color(conv.agent);
                let c = conv.clone();
                list = list.child(
                    div()
                        .id(("conv", pi * 10_000 + ci))
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .h(px(28.))
                        .pl_6()
                        .pr_2()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|d| d.bg(th.sidebar_accent))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_conversation(pi, c.clone(), window, cx)
                        }))
                        .child(
                            div()
                                .flex_none()
                                .w(px(16.))
                                .h(px(16.))
                                .rounded_sm()
                                .bg(color.opacity(0.2))
                                .text_color(color)
                                .text_size(px(9.))
                                .font_weight(FontWeight::BOLD)
                                .h_flex()
                                .items_center()
                                .justify_center()
                                .child(match conv.agent {
                                    AgentKind::Claude => "C",
                                    AgentKind::Codex => "X",
                                }),
                        )
                        .child(div().flex_1().min_w_0().truncate().text_xs().child(conv.title.clone()))
                        .child(
                            div()
                                .flex_none()
                                .text_size(px(10.))
                                .text_color(th.muted_foreground)
                                .child(relative_time(conv.updated_at_ms)),
                        ),
                );
            }
            if entry.conversations.len() > COLLAPSED_LIMIT {
                let label = if entry.show_all {
                    "Show less".to_string()
                } else {
                    format!("Show {} more", entry.conversations.len() - COLLAPSED_LIMIT)
                };
                list = list.child(
                    div()
                        .id(("more", pi))
                        .pl_8()
                        .py_1()
                        .text_xs()
                        .text_color(th.muted_foreground)
                        .cursor_pointer()
                        .hover(|d| d.text_color(th.foreground))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_show_all(pi, cx)))
                        .child(label),
                );
            }
        }
    }

    div()
        .v_flex()
        .w(px(WIDTH))
        .h_full()
        .flex_none()
        .bg(th.sidebar)
        .border_r_1()
        .border_color(th.sidebar_border)
        .child(header)
        .child(div().id("sidebar-scroll").flex_1().min_h_0().overflow_y_scroll().child(list))
}

fn new_button(
    id: (&'static str, usize),
    kind: AgentKind,
    project: usize,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let color = theme::agent_color(kind);
    div()
        .id(id)
        .flex_none()
        .px_1p5()
        .h(px(20.))
        .rounded_sm()
        .bg(color.opacity(0.16))
        .text_color(color)
        .text_size(px(10.))
        .font_weight(FontWeight::BOLD)
        .h_flex()
        .items_center()
        .cursor_pointer()
        .hover(move |d| d.bg(color.opacity(0.32)))
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.new_session(project, kind, window, cx)
        }))
        .child(match kind {
            AgentKind::Claude => "+ Claude",
            AgentKind::Codex => "+ Codex",
        })
}
