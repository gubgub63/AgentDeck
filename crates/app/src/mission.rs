//! Mission Control: a calm card grid of live sessions across projects.

use crate::i18n::t;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::attention::{AttentionState, SessionAttention};
use crate::running::RunningEntry;
use crate::theme;
use crate::ui;
use crate::workspace::Workspace;

fn status_label(state: AttentionState) -> &'static str {
    match state {
        AttentionState::Idle => t("Inactif", "Idle"),
        AttentionState::Working => t("En cours", "Working"),
        AttentionState::NeedsApproval => t("À valider", "To approve"),
        AttentionState::Error => t("Erreur", "Error"),
        AttentionState::DoneUnread => t("Terminé", "Done"),
    }
}

fn status_color(state: AttentionState) -> Hsla {
    match state {
        AttentionState::NeedsApproval => theme::amber(),
        AttentionState::Error => theme::red(),
        AttentionState::DoneUnread => theme::green(),
        AttentionState::Working => theme::text_muted(),
        AttentionState::Idle => theme::text_faint(),
    }
}

pub fn render(
    ws: &Workspace,
    sessions: &[SessionAttention],
    running: &[RunningEntry],
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let mut body = div().v_flex().gap_4().p_4().w_full();
    if sessions.is_empty() && running.is_empty() {
        return div()
            .id("mission-control")
            .flex_1()
            .min_h_0()
            .v_flex()
            .items_center()
            .justify_center()
            .gap_2()
            .pb_10()
            .child(ui::icon("layout-dashboard").size_6().text_color(theme::text_faint()))
            .child(div().text_size(px(15.)).font_weight(FontWeight::MEDIUM).child(t("Aucune session en cours", "No active sessions")))
            .child(
                div()
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::text_muted())
                    .child(t("Lance une conversation : tu suivras ici tous tes agents d'un coup d'œil.", "Start a chat and follow all your agents here at a glance.")),
            );
    }
    if !running.is_empty() {
        body = body.child(running_section(running, cx));
    }
    let mut grid = div().flex().flex_wrap().items_stretch().gap_3().w_full();
    for session in sessions {
        grid = grid.child(card(session, cx));
    }
    let _ = ws;
    body = body.child(
        div()
            .v_flex()
            .gap_2()
            .child(
                div()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_faint())
                    .child(t("Sessions", "Sessions")),
            )
            .child(grid),
    );
    div()
        .id("mission-control")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .child(body)
}

fn running_section(running: &[RunningEntry], cx: &mut Context<Workspace>) -> impl IntoElement {
    let now = crate::usage::now_ms();
    let mut list = div().v_flex().gap_1();
    for (ix, entry) in running.iter().enumerate() {
        let pane = entry.pane;
        let elapsed = crate::running::elapsed_label(entry.started_at_ms, now);
        let kind = if entry.is_session { t("Session", "Session") } else { t("Sous-agent", "Subagent") };
        let detail = if entry.subagent_type.is_empty() {
            entry.label.clone()
        } else {
            format!("{} · {}", entry.subagent_type, entry.label)
        };
        list = list.child(
            div()
                .id(("mc-running", ix))
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(36.))
                .px_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .hover(|d| d.bg(theme::bg_hover()))
                .on_click(cx.listener(move |this, _, window, cx| this.jump_to_pane(pane, window, cx)))
                .child(ui::dot(theme::blue(), 7.))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child(kind),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_UI))
                        .text_color(theme::text())
                        .child(detail),
                )
                .child(
                    div()
                        .flex_none()
                        .truncate()
                        .max_w(px(160.))
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_muted())
                        .child(entry.parent_title.clone()),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child(if elapsed.is_empty() { t("en cours", "working").into() } else { elapsed }),
                ),
        );
    }
    div()
        .v_flex()
        .gap_2()
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_faint())
                        .child(t("Agents en cours", "Running agents")),
                )
                .child(
                    div()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_muted())
                        .child(running.len().to_string()),
                ),
        )
        .child(list)
}

fn card(session: &SessionAttention, cx: &mut Context<Workspace>) -> impl IntoElement {
    let pane = session.pane;
    let needs = session.state == AttentionState::NeedsApproval && session.pending_request().is_some();
    let snippet = if session.snippet.is_empty() { t("Pas encore de réponse.", "No reply yet.").to_string() } else { session.snippet.clone() };
    div()
        .id(("mission-card", pane))
        .w(px(280.))
        .min_h(px(148.))
        .p_3()
        .rounded(px(theme::RADIUS_CARD))
        .border_1()
        .border_color(theme::border())
        .bg(theme::bg_card())
        .v_flex()
        .gap_2()
        .cursor_pointer()
        .hover(|d| d.bg(theme::bg_hover()))
        .on_click(cx.listener(move |this, _, window, cx| this.jump_to_pane(pane, window, cx)))
        .child(
            div()
                .h_flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(session.project_name.clone()),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .flex_none()
                        .child(ui::dot(status_color(session.state), 7.))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_TINY))
                                .text_color(status_color(session.state))
                                .child(status_label(session.state)),
                        ),
                ),
        )
        .child(
            div()
                .truncate()
                .text_size(px(theme::TEXT_UI))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(session.title.clone()),
        )
        .child(
            div()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .child(snippet),
        )
        .when(needs, |d| {
            d.child(
                div()
                    .h_flex()
                    .gap_2()
                    .pt_1()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(approve_btn(("mc-allow", pane), t("Autoriser", "Allow"), true, pane, cx))
                    .child(approve_btn(("mc-deny", pane), t("Refuser", "Deny"), false, pane, cx)),
            )
        })
}

fn approve_btn(
    id: impl Into<ElementId>,
    label: &'static str,
    allow: bool,
    pane: usize,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    div()
        .id(id)
        .h(px(26.))
        .px_2()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .cursor_pointer()
        .text_size(px(theme::TEXT_SMALL))
        .when(allow, |d| d.bg(theme::primary()).text_color(theme::on_primary()))
        .when(!allow, |d| d.text_color(theme::red()).border_1().border_color(theme::border()))
        .on_click(cx.listener(move |this, _, _, cx| {
            this.decide_approval(pane, allow, cx);
            cx.stop_propagation();
        }))
        .child(label)
}
