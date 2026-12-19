//! Transcript rendering: user bubbles, markdown answers, tool rows, approval cards, errors.

use agentdeck_core::ApprovalDecision;
use gpui_kit::component::button::*;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::{TextView, TextViewStyle};
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::chat_pane::ChatPane;
use crate::session::{self, ApprovalState, Item, Status, ToolState};
use crate::ui::{self, icon};
use crate::theme;

fn markdown_style() -> TextViewStyle {
    TextViewStyle::default().paragraph_gap(rems(0.7)).code_block(
        StyleRefinement::default()
            .bg(theme::bg_inset())
            .border_1()
            .border_color(theme::border())
            .rounded(px(10.))
            .p(px(12.))
            .text_size(px(13.)),
    )
}

/// Icon + verb of a tool by its name.
fn tool_icon(name: &str) -> &'static str {
    let n = name.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| n.contains(k));
    if has(&["bash", "shell", "command", "exec", "terminal"]) {
        "terminal"
    } else if has(&["edit", "write", "patch", "apply", "notebook", "change"]) {
        "file-pen"
    } else if has(&["read", "view", "cat"]) {
        "file-text"
    } else if has(&["grep", "glob", "search", "find", "list", "ls"]) {
        "search"
    } else if has(&["web", "fetch", "http", "browse", "url"]) {
        "globe"
    } else {
        "wrench"
    }
}

impl ChatPane {
    pub(crate) fn render_messages(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div().v_flex().gap_4().w_full().max_w(px(theme::CONTENT_MAX_W)).px_6().pt_5().pb_6();
        let items = &self.transcript.items;
        let mut ix = 0;
        while ix < items.len() {
            if matches!(items[ix], Item::Tool { .. }) {
                // Group consecutive tool calls of one turn.
                let start = ix;
                while ix < items.len() && matches!(items[ix], Item::Tool { .. }) {
                    ix += 1;
                }
                let mut group = div().v_flex().gap_px();
                for (k, tool) in items.iter().enumerate().take(ix).skip(start) {
                    group = group.child(self.render_tool(k, tool, cx));
                }
                col = col.child(group);
            } else {
                col = col.child(self.render_item(ix, &items[ix], cx));
                ix += 1;
            }
        }
        if !self.transcript.streaming.is_empty() {
            col = col.child(self.markdown(("stream", self.index), self.transcript.streaming.clone()));
        } else if matches!(self.transcript.status, Status::Working | Status::Starting) {
            col = col.child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_faint())
                    .child(Spinner::new().xsmall().color(theme::text_faint()))
                    .child(if self.transcript.status == Status::Starting { "Starting…" } else { "Working…" }),
            );
        }
        div()
            .id(("messages", self.index))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(div().w_full().h_flex().justify_center().child(col))
    }

    fn markdown(&self, id: (&'static str, usize), text: String) -> impl IntoElement {
        div()
            .w_full()
            .text_size(px(theme::TEXT_CHAT))
            .line_height(relative(theme::LINE_CHAT))
            .text_color(theme::text())
            .child(TextView::markdown(id, text).style(markdown_style()).selectable(true))
    }

    fn render_item(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        match item {
            Item::User(text) => div()
                .h_flex()
                .justify_end()
                .pl(px(48.))
                .child(
                    div()
                        .max_w_full()
                        .px_4()
                        .py_2p5()
                        .rounded(px(18.))
                        .bg(theme::bg_raised())
                        .text_size(px(theme::TEXT_CHAT))
                        .line_height(relative(theme::LINE_CHAT))
                        .child(SharedString::from(text.clone())),
                )
                .into_any_element(),
            Item::Assistant(text) => {
                self.markdown(("md", self.index * 100_000 + ix), text.clone()).into_any_element()
            }
            Item::Tool { .. } => self.render_tool(ix, item, cx).into_any_element(),
            Item::Approval { request_id, tool, description, state } => {
                self.render_approval(ix, request_id, tool, description, *state, cx)
            }
            Item::Error(msg) => div()
                .h_flex()
                .items_start()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(px(10.))
                .bg(theme::red().opacity(0.09))
                .text_size(px(theme::TEXT_UI))
                .text_color(theme::red())
                .child(icon("circle-alert").size_4().flex_none().mt(px(1.)))
                .child(div().flex_1().min_w_0().child(SharedString::from(msg.clone())))
                .into_any_element(),
        }
    }

    fn render_tool(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> impl IntoElement {
        let Item::Tool { name, summary, state, output, .. } = item else { return div().into_any_element() };
        let open = self.expanded.contains(&ix);
        let can_expand = output.as_ref().is_some_and(|o| !o.trim().is_empty());
        let status: AnyElement = match state {
            ToolState::Running => div().size(px(12.)).child(Spinner::new().xsmall().color(theme::text_faint())).into_any_element(),
            ToolState::Ok => icon("check").size_3p5().text_color(theme::green()).into_any_element(),
            ToolState::Failed => icon("x").size_3p5().text_color(theme::red()).into_any_element(),
            ToolState::History => div().into_any_element(),
        };
        div()
            .v_flex()
            .gap_1()
            .child(
                div()
                    .id(("tool", self.index * 100_000 + ix))
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .h(px(26.))
                    .px_2()
                    .rounded(px(8.))
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_muted())
                    .when(can_expand, |d| {
                        d.cursor_pointer().hover(|d| d.bg(theme::bg_hover())).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if !this.expanded.remove(&ix) {
                                    this.expanded.insert(ix);
                                }
                                cx.notify();
                            },
                        ))
                    })
                    .child(icon(tool_icon(name)).size_3p5().flex_none().text_color(theme::text_faint()))
                    .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(name.clone()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(theme::MONO)
                            .text_size(px(theme::TEXT_TINY))
                            .text_color(theme::text_faint())
                            .child(summary.clone()),
                    )
                    .child(status)
                    .when(can_expand, |d| {
                        d.child(
                            icon(if open { "chevron-up" } else { "chevron-down" })
                                .size_3()
                                .text_color(theme::text_faint()),
                        )
                    }),
            )
            .when(open, |d| {
                let out = output.clone().unwrap_or_default();
                let shown: String = out.chars().take(4000).collect();
                d.child(
                    div()
                        .id(("tool-out", self.index * 100_000 + ix))
                        .ml_2()
                        .px_3()
                        .py_2()
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .rounded(px(8.))
                        .bg(theme::bg_inset())
                        .border_1()
                        .border_color(theme::border())
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_SMALL))
                        .line_height(relative(1.45))
                        .text_color(theme::text_muted())
                        .child(shown),
                )
            })
            .into_any_element()
    }

    fn render_approval(
        &self,
        ix: usize,
        request_id: &str,
        tool: &str,
        description: &str,
        state: ApprovalState,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let pending = state == ApprovalState::Pending;
        if !pending {
            let (word, color, ic) = if state == ApprovalState::Allowed {
                ("Allowed", theme::green(), "check")
            } else {
                ("Denied", theme::red(), "x")
            };
            return div()
                .h_flex()
                .items_center()
                .gap_2()
                .px_2()
                .h(px(26.))
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_faint())
                .child(icon(ic).size_3p5().text_color(color))
                .child(div().text_color(theme::text_muted()).child(format!("{word} · {tool}")))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_TINY))
                        .child(session::one_line(description, 160)),
                )
                .into_any_element();
        }

        let hints = self.focused;
        let (a, b, c) = (request_id.to_string(), request_id.to_string(), request_id.to_string());
        div()
            .v_flex()
            .gap_3()
            .p_4()
            .rounded(px(theme::RADIUS_CARD))
            .bg(theme::bg_raised())
            .border_1()
            .border_color(theme::amber().opacity(0.45))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(icon("shield-alert").size_4().text_color(theme::amber()))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Approval needed"))
                    .child(
                        div()
                            .px_2()
                            .h(px(20.))
                            .h_flex()
                            .items_center()
                            .rounded(px(5.))
                            .bg(theme::white(0.07))
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(theme::text_muted())
                            .child(tool.to_string()),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .rounded(px(8.))
                    .bg(theme::bg_inset())
                    .border_1()
                    .border_color(theme::border())
                    .font_family(theme::MONO)
                    .text_size(px(theme::TEXT_SMALL))
                    .line_height(relative(1.45))
                    .text_color(theme::text())
                    .child(session::one_line(description, 600)),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        Button::new(("allow", ix))
                            .label("Allow")
                            .primary()
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.approve(a.clone(), ApprovalDecision::Allow, cx)
                            })),
                    )
                    .child(
                        Button::new(("always", ix))
                            .label("Always allow")
                            .outline()
                            .small()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.approve(b.clone(), ApprovalDecision::AllowForSession, cx)
                            })),
                    )
                    .child(
                        Button::new(("deny", ix))
                            .label("Deny")
                            .ghost()
                            .small()
                            .text_color(theme::red())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.approve(c.clone(), ApprovalDecision::Deny { message: None }, cx)
                            })),
                    )
                    .when(hints, |d| {
                        d.child(
                            div()
                                .ml_auto()
                                .h_flex()
                                .gap_1()
                                .items_center()
                                .text_size(px(theme::TEXT_TINY))
                                .text_color(theme::text_faint())
                                .child(ui::kbd("⏎"))
                                .child("allow")
                                .child(ui::kbd("esc"))
                                .child("deny"),
                        )
                    }),
            )
            .into_any_element()
    }
}
