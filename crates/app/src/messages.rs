//! Transcript rendering: user boxes, plain markdown answers, one-line tool steps, inline approval cards.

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
            .bg(theme::bg_field())
            .border_1()
            .border_color(theme::border_faint())
            .rounded(px(12.))
            .p(px(14.))
            .text_size(px(13.)),
    )
}

/// Inline code: a small rounded chip.
fn inline_code_style() -> StyleRefinement {
    StyleRefinement::default()
        .bg(theme::white(0.09))
        .rounded(px(5.))
        .px(px(5.))
        .font_family(theme::MONO)
        .text_size(px(13.))
}

/// Past and present verb of a tool step, by its icon family.
fn tool_verb(icon: &str, running: bool) -> Option<&'static str> {
    Some(match (icon, running) {
        ("terminal", false) => "Ran",
        ("terminal", true) => "Running",
        ("file-pen", false) => "Edited",
        ("file-pen", true) => "Editing",
        ("file-text", false) => "Read",
        ("file-text", true) => "Reading",
        ("search", false) => "Searched",
        ("search", true) => "Searching",
        ("globe", false) => "Fetched",
        ("globe", true) => "Fetching",
        _ => return None,
    })
}

/// File steps show the file name, the full path stays in the tooltip.
fn tool_target(icon: &str, summary: &str) -> String {
    if matches!(icon, "file-pen" | "file-text") && !summary.contains(' ') {
        summary.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(summary).to_string()
    } else {
        summary.to_string()
    }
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

/// "+12 −3" in diff colors.
fn delta_label(adds: u32, dels: u32) -> Div {
    div()
        .h_flex()
        .gap_2()
        .flex_none()
        .child(div().text_color(theme::diff_add()).child(format!("+{adds}")))
        .child(div().text_color(theme::diff_del()).child(format!("\u{2212}{dels}")))
}

impl ChatPane {
    pub(crate) fn render_messages(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut col = div().v_flex().gap_5().w_full().max_w(px(theme::CONTENT_MAX_W)).px_6().pt_3().pb_8();
        let items = &self.transcript.items;
        let mut ix = 0;
        while ix < items.len() {
            if matches!(items[ix], Item::Tool { .. }) {
                // Group consecutive tool calls of one turn.
                let start = ix;
                while ix < items.len() && matches!(items[ix], Item::Tool { .. }) {
                    ix += 1;
                }
                let mut group = div().v_flex().gap_0p5();
                for (k, tool) in items.iter().enumerate().take(ix).skip(start) {
                    group = group.child(self.render_tool(k, tool, cx));
                }
                col = col.child(group);
            } else {
                let final_reply = matches!(items[ix], Item::Assistant(_))
                    && match items.get(ix + 1) {
                        None => {
                            self.transcript.streaming.is_empty()
                                && !matches!(self.transcript.status, Status::Working | Status::WaitingApproval)
                        }
                        Some(next) => matches!(next, Item::User(_)),
                    };
                if final_reply {
                    col = col.child(self.render_reply(ix));
                } else {
                    col = col.child(self.render_item(ix, &items[ix], cx));
                }
                ix += 1;
            }
        }
        if !self.transcript.streaming.is_empty() {
            col = col.child(self.markdown(("stream", self.index), self.transcript.streaming.clone()));
        }
        if matches!(self.transcript.status, Status::Working)
            || (self.transcript.status == Status::Starting && items.is_empty())
        {
            let text = match (self.transcript.status, self.turn_started) {
                (Status::Working, Some(t)) if t.elapsed().as_secs() > 0 => {
                    format!("Working {}s", t.elapsed().as_secs())
                }
                (Status::Starting, _) => "Starting".to_string(),
                _ => "Working".to_string(),
            };
            col = col.child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::text_faint())
                    .child(div().size(px(12.)).child(Spinner::new().xsmall().color(theme::text_faint())))
                    .child(text),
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

    /// Final answer of a turn: the text, a row of muted actions (copy, age), and a card listing
    /// the files the turn edited.
    fn render_reply(&self, ix: usize) -> AnyElement {
        let items = &self.transcript.items;
        let Item::Assistant(text) = &items[ix] else { return div().into_any_element() };
        let is_last = ix + 1 == items.len();

        // Files edited since the last user message, with their line deltas.
        let turn_start = items[..ix].iter().rposition(|i| matches!(i, Item::User(_))).map_or(0, |p| p + 1);
        let mut files: Vec<(String, Option<(u32, u32)>)> = Vec::new();
        for item in &items[turn_start..ix] {
            let Item::Tool { name, summary, delta, .. } = item else { continue };
            if tool_icon(name) != "file-pen" || summary.contains(' ') || summary.is_empty() {
                continue;
            }
            match files.iter_mut().find(|(p, _)| p == summary) {
                Some((_, d)) => {
                    *d = match (*d, delta) {
                        (Some(a), Some(b)) => Some((a.0 + b.0, a.1 + b.1)),
                        (a, b) => a.or(*b),
                    }
                }
                None => files.push((summary.clone(), *delta)),
            }
        }

        let copy_text = text.clone();
        let actions = div()
            .h_flex()
            .items_center()
            .gap_1()
            .child(
                ui::icon_button(("copy", self.index * 100_000 + ix), "copy", "Copy")
                    .size(px(26.))
                    .text_color(theme::text_faint())
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy_text.clone()))),
            )
            .when_some(self.last_activity_ms.filter(|_| is_last), |d, ms| {
                d.child(
                    div()
                        .ml_1()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_faint())
                        .child(crate::data::ago(ms)),
                )
            });

        let card = (!files.is_empty()).then(|| {
            let (adds, dels) = files.iter().filter_map(|f| f.1).fold((0, 0), |a, d| (a.0 + d.0, a.1 + d.1));
            let has_delta = files.iter().any(|f| f.1.is_some());
            let mut card = div()
                .v_flex()
                .w_full()
                .gap_2()
                .px_4()
                .py_3()
                .rounded(px(theme::RADIUS_CARD))
                .bg(theme::bg_field())
                .border_1()
                .border_color(theme::border_faint())
                .text_size(px(theme::TEXT_UI))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .text_color(theme::text_muted())
                        .child(if files.len() == 1 { "1 file changed".to_string() } else { format!("{} files changed", files.len()) })
                        .when(has_delta, |d| d.child(delta_label(adds, dels))),
                );
            for (path, delta) in &files {
                let name = path.rsplit('/').next().filter(|n| !n.is_empty()).unwrap_or(path).to_string();
                card = card.child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .min_w_0()
                                .text_color(theme::text())
                                .child(icon("file-pen").size_3p5().flex_none().text_color(theme::text_faint()))
                                .child(div().min_w_0().truncate().child(name)),
                        )
                        .when_some(*delta, |d, (a, r)| d.child(delta_label(a, r))),
                );
            }
            card
        });

        div()
            .v_flex()
            .gap_1p5()
            .child(self.markdown(("md", self.index * 100_000 + ix), text.clone()))
            .child(actions)
            .children(card.map(|c| div().pt_2().child(c)))
            .into_any_element()
    }

    fn markdown(&self, id: (&'static str, usize), text: String) -> impl IntoElement {
        div()
            .w_full()
            .text_size(px(theme::TEXT_CHAT))
            .line_height(relative(theme::LINE_CHAT))
            .text_color(theme::text())
            .child(
                TextView::markdown(id, text)
                    .style(markdown_style())
                    .inline_code_style(inline_code_style())
                    .selectable(true),
            )
    }

    fn render_item(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        match item {
            Item::User(text) => div()
                .w_full()
                .px_3p5()
                .py_2p5()
                .rounded(px(theme::RADIUS_CARD))
                .bg(theme::bg_field())
                .border_1()
                .border_color(theme::border_faint())
                .text_size(px(theme::TEXT_CHAT - 0.5))
                .line_height(relative(1.5))
                .child(SharedString::from(text.clone()))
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

    /// One muted line per tool step ("Read main.rs", "Ran cargo test"); click to see the output.
    fn render_tool(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> impl IntoElement {
        let Item::Tool { name, summary, state, output, .. } = item else { return div().into_any_element() };
        let open = self.expanded.contains(&ix);
        let can_expand = output.as_ref().is_some_and(|o| !o.trim().is_empty());
        let running = *state == ToolState::Running;
        let failed = *state == ToolState::Failed;
        let ic = tool_icon(name);
        let verb = tool_verb(ic, running);
        let lead: AnyElement = if running {
            div().size(px(12.)).child(Spinner::new().xsmall().color(theme::text_faint())).into_any_element()
        } else if failed {
            icon("x").size_3p5().text_color(theme::red()).into_any_element()
        } else {
            icon(ic).size_3p5().text_color(theme::text_faint()).into_any_element()
        };
        let mono = ic == "terminal";
        let target = tool_target(ic, summary);
        let group = format!("tool-{}-{ix}", self.index);
        div()
            .v_flex()
            .gap_1()
            .child(
                div()
                    .id(("tool", self.index * 100_000 + ix))
                    .group(group.clone())
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .h(px(24.))
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::text_muted())
                    .tooltip({
                        let full = SharedString::from(summary.clone());
                        move |window, cx| gpui_kit::component::tooltip::Tooltip::new(full.clone()).build(window, cx)
                    })
                    .when(can_expand, |d| {
                        d.cursor_pointer().hover(|d| d.text_color(theme::text())).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if !this.expanded.remove(&ix) {
                                    this.expanded.insert(ix);
                                }
                                cx.notify();
                            },
                        ))
                    })
                    .child(div().flex_none().size(px(14.)).h_flex().items_center().justify_center().child(lead))
                    .child(div().flex_none().text_color(if failed { theme::red() } else { theme::text_muted() }).child(
                        match verb {
                            Some(v) => v.to_string(),
                            None => name.clone(),
                        },
                    ))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme::text_faint())
                            .when(mono, |d| d.font_family(theme::MONO).text_size(px(theme::TEXT_SMALL)))
                            .child(target),
                    )
                    .when(can_expand, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .opacity(if open { 1. } else { 0. })
                                .group_hover(group, |s| s.opacity(1.))
                                .child(
                                    icon(if open { "chevron-up" } else { "chevron-down" })
                                        .size_3()
                                        .text_color(theme::text_faint()),
                                ),
                        )
                    }),
            )
            .when(open, |d| {
                let out = output.clone().unwrap_or_default();
                let shown: String = out.chars().take(4000).collect();
                d.child(
                    div()
                        .id(("tool-out", self.index * 100_000 + ix))
                        .ml(px(22.))
                        .px_3()
                        .py_2()
                        .max_h(px(240.))
                        .overflow_y_scroll()
                        .rounded(px(8.))
                        .bg(theme::bg_field())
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

    /// Approval as a small inline card (a quiet one-liner once answered).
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
                .h(px(24.))
                .text_size(px(theme::TEXT_UI))
                .text_color(theme::text_faint())
                .child(div().flex_none().size(px(14.)).h_flex().justify_center().child(icon(ic).size_3p5().text_color(color)))
                .child(div().flex_none().text_color(theme::text_muted()).child(word))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_SMALL))
                        .child(session::one_line(description, 160)),
                )
                .into_any_element();
        }

        let (a, b, c) = (request_id.to_string(), request_id.to_string(), request_id.to_string());
        div()
            .v_flex()
            .gap_2p5()
            .p_3()
            .rounded(px(theme::RADIUS_CARD))
            .bg(theme::bg_field())
            .border_1()
            .border_color(theme::amber().opacity(0.4))
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::text_muted())
                    .child(icon("shield-alert").size_3p5().text_color(theme::amber()))
                    .child(format!("Allow {tool}?")),
            )
            .child(
                div()
                    .px_2p5()
                    .py_1p5()
                    .rounded(px(8.))
                    .bg(theme::white(0.05))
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
                            .label("Allow for session")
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
                    ),
            )
            .into_any_element()
    }
}
