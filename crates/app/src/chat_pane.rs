//! One chat pane: header, scrollable transcript, approval cards, composer.

use std::collections::HashSet;

use agentdeck_core::{AgentEvent, AgentKind, ApprovalDecision, Command, SessionConfig};
use agentdeck_store::{ConversationSummary, Project, TranscriptEntry};
use gpui_kit::component::button::*;
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Icon, IconName, Sizable as _};
use gpui_kit::component::{Disableable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc::UnboundedSender;

use crate::session::{self, ApprovalState, Item, Status, ToolState, Transcript};
use crate::theme;

/// What a pane tells the workspace.
pub enum PaneEvent {
    /// The user clicked inside the pane.
    Focus,
    /// "Start a session" button of the empty pane.
    Start(AgentKind),
    /// The conversation list of this project may have changed.
    Activity(String),
}

impl EventEmitter<PaneEvent> for ChatPane {}

pub struct ChatPane {
    pub index: usize,
    pub focused: bool,
    kind: Option<AgentKind>,
    project: Option<Project>,
    /// Project the empty pane offers to start a session in (the sidebar selection).
    pub suggested: Option<Project>,
    transcript: Transcript,
    commands: Option<UnboundedSender<Command>>,
    input: Entity<TextareaState>,
    scroll: ScrollHandle,
    expanded: HashSet<usize>,
    pump: Option<Task<()>>,
    _input_sub: Subscription,
}

impl ChatPane {
    pub fn new(index: usize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder("Message…  (Enter to send, Shift+Enter for a new line)")
        });
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| {
            if let InputEvent::PressEnter { shift: false, .. } = ev {
                this.send(window, cx);
            }
        });
        Self {
            index,
            focused: false,
            kind: None,
            project: None,
            suggested: None,
            transcript: Transcript::default(),
            commands: None,
            input,
            scroll: ScrollHandle::new(),
            expanded: HashSet::new(),
            pump: None,
            _input_sub: sub,
        }
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    pub fn is_busy(&self) -> bool {
        matches!(self.transcript.status, Status::Working | Status::WaitingApproval)
    }

    /// Start (or resume, when `conversation` is given) a session in this pane.
    pub fn begin(
        &mut self,
        kind: AgentKind,
        project: Project,
        conversation: Option<ConversationSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shutdown();
        self.transcript = Transcript::default();
        self.expanded.clear();
        self.kind = Some(kind);
        self.project = Some(project.clone());

        let mut config = SessionConfig::new(project.path.clone());
        config.resume = conversation.as_ref().map(|c| c.id.clone());
        match session::start_backend(kind, config) {
            Ok(handle) => {
                self.transcript.status = Status::Starting;
                self.commands = Some(handle.commands);
                let mut events = handle.events;
                self.pump = Some(cx.spawn(async move |this, cx| {
                    while let Some(event) = events.recv().await {
                        if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                            break;
                        }
                    }
                }));
            }
            Err(e) => {
                self.transcript.apply(AgentEvent::Error { message: format!("could not start {kind}: {e:#}") });
            }
        }

        if let Some(conv) = conversation {
            let load = cx.background_spawn(async move { crate::data::transcript(&conv) });
            cx.spawn(async move |this, cx| {
                let entries = load.await;
                this.update(cx, |this, cx| this.prepend_history(entries, cx)).ok();
            })
            .detach();
        }
        self.focus_input(window, cx);
        cx.notify();
    }

    fn prepend_history(&mut self, entries: Vec<TranscriptEntry>, cx: &mut Context<Self>) {
        let mut history = Transcript::default();
        history.load_history(entries);
        let live = std::mem::take(&mut self.transcript.items);
        self.transcript.items = history.items;
        self.transcript.items.extend(live);
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    fn near_bottom(&self) -> bool {
        let max = self.scroll.max_offset().y;
        let off = self.scroll.offset().y;
        f32::from(max) <= 1.0 || f32::from(-off) >= f32::from(max) - 48.0
    }

    fn on_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        if std::env::var_os("AGENTDECK_DEBUG").is_some() {
            eprintln!("[pane {}] {event:?}", self.index);
        }
        let stick = self.near_bottom();
        let activity = matches!(event, AgentEvent::SessionStarted { .. } | AgentEvent::TurnCompleted { .. });
        self.transcript.apply(event);
        if stick {
            self.scroll.scroll_to_bottom();
        }
        if activity && let Some(p) = &self.project {
            cx.emit(PaneEvent::Activity(p.path.display().to_string()));
        }
        cx.notify();
    }

    fn send_command(&self, command: Command) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(command);
        }
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind.is_none() || self.is_busy() {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if text.trim().is_empty() {
            return;
        }
        self.input.update(cx, |s, cx| s.set_value("", window, cx));
        self.send_command(Command::SendMessage(text.clone()));
        self.transcript.push_user(text);
        self.scroll.scroll_to_bottom();
        cx.notify();
    }

    /// Debug hook (AGENTDECK_AUTOSEND): send a message without the UI.
    pub fn autosend(&mut self, text: String, cx: &mut Context<Self>) {
        self.send_command(Command::SendMessage(text.clone()));
        self.transcript.push_user(text);
        cx.notify();
    }

    fn approve(&mut self, request_id: String, decision: ApprovalDecision, cx: &mut Context<Self>) {
        let allowed = !matches!(decision, ApprovalDecision::Deny { .. });
        self.transcript.resolve_approval(&request_id, allowed);
        self.send_command(Command::Approve { request_id, decision });
        cx.notify();
    }

    fn interrupt(&mut self, cx: &mut Context<Self>) {
        self.send_command(Command::Interrupt);
        cx.notify();
    }

    /// End the session (sends `Shutdown`) and go back to the empty state.
    pub fn close_session(&mut self, cx: &mut Context<Self>) {
        self.shutdown();
        self.kind = None;
        self.project = None;
        self.transcript = Transcript::default();
        cx.notify();
    }

    pub fn shutdown(&mut self) {
        if let Some(tx) = self.commands.take() {
            let _ = tx.send(Command::Shutdown);
        }
        self.pump = None;
    }

    // ---- rendering -------------------------------------------------------------------

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cx.theme().clone();
        let status = self.transcript.status;
        let mut left = div().h_flex().gap_2().items_center().min_w_0().flex_1();
        if let Some(kind) = self.kind {
            left = left
                .child(
                    div()
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .bg(theme::agent_color(kind).opacity(0.18))
                        .text_color(theme::agent_color(kind))
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(theme::agent_name(kind)),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .child(self.project.as_ref().map(|p| p.name.clone()).unwrap_or_default()),
                )
                .when_some(self.transcript.model.clone(), |d, m| {
                    d.child(div().text_xs().text_color(th.muted_foreground).truncate().child(m))
                });
        } else {
            left = left.child(
                div()
                    .text_sm()
                    .text_color(th.muted_foreground)
                    .child(format!("Pane {}", self.index + 1)),
            );
        }

        let indicator = if matches!(status, Status::Working | Status::Starting) {
            Spinner::new().xsmall().color(theme::status_color(status)).into_any_element()
        } else {
            div().size_2().rounded_full().bg(theme::status_color(status)).into_any_element()
        };

        div()
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(40.))
            .px_3()
            .flex_none()
            .border_b_1()
            .border_color(th.border)
            .child(left)
            .when(self.kind.is_some(), |d| {
                d.child(
                    div()
                        .h_flex()
                        .gap_1p5()
                        .items_center()
                        .text_xs()
                        .text_color(th.muted_foreground)
                        .child(indicator)
                        .child(status.label()),
                )
                .child(
                    Button::new(("close", self.index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("End session")
                        .on_click(cx.listener(|this, _, _, cx| this.close_session(cx))),
                )
            })
    }

    fn render_placeholder(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cx.theme().clone();
        let project = self.suggested.clone();
        let enabled = project.is_some();
        div()
            .flex_1()
            .v_flex()
            .items_center()
            .justify_center()
            .gap_3()
            .child(Icon::new(IconName::SquareTerminal).size_8().text_color(th.muted_foreground))
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Start a session"))
            .child(div().text_sm().text_color(th.muted_foreground).child(match &project {
                Some(p) => format!("in {}", p.name),
                None => "Select or add a project in the sidebar".to_string(),
            }))
            .child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        Button::new(("start-claude", self.index))
                            .label("Claude")
                            .primary()
                            .disabled(!enabled)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Start(AgentKind::Claude)))),
                    )
                    .child(
                        Button::new(("start-codex", self.index))
                            .label("Codex")
                            .outline()
                            .disabled(!enabled)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Start(AgentKind::Codex)))),
                    ),
            )
    }

    fn render_item(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> AnyElement {
        let th = cx.theme().clone();
        match item {
            Item::User(text) => div()
                .h_flex()
                .justify_end()
                .child(
                    div()
                        .max_w(relative(0.82))
                        .px_3()
                        .py_2()
                        .rounded_xl()
                        .bg(th.secondary)
                        .text_sm()
                        .child(SharedString::from(text.clone())),
                )
                .into_any_element(),
            Item::Assistant(text) => div()
                .text_sm()
                .child(TextView::markdown(("md", self.index * 100_000 + ix), text.clone()).selectable(true))
                .into_any_element(),
            Item::Tool { name, summary, state, output, .. } => {
                let (icon, color) = match state {
                    ToolState::Running => (IconName::Loader, th.muted_foreground),
                    ToolState::Ok => (IconName::Check, theme::green()),
                    ToolState::Failed => (IconName::CircleX, theme::red()),
                    ToolState::History => (IconName::Dash, th.muted_foreground),
                };
                let open = self.expanded.contains(&ix);
                let can_expand = output.as_ref().is_some_and(|o| !o.trim().is_empty());
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .id(("tool", self.index * 100_000 + ix))
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .px_2()
                            .py_1()
                            .rounded_md()
                            .bg(th.muted.opacity(0.5))
                            .text_xs()
                            .when(can_expand, |d| {
                                d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.expanded.remove(&ix) {
                                        this.expanded.insert(ix);
                                    }
                                    cx.notify();
                                }))
                            })
                            .child(Icon::new(icon).size_3().text_color(color))
                            .child(div().font_weight(FontWeight::SEMIBOLD).flex_none().child(name.clone()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(th.muted_foreground)
                                    .child(summary.clone()),
                            ),
                    )
                    .when(open, |d| {
                        let out = output.clone().unwrap_or_default();
                        let shown: String = out.chars().take(2000).collect();
                        d.child(
                            div()
                                .px_2()
                                .py_1()
                                .rounded_md()
                                .bg(th.muted.opacity(0.3))
                                .text_xs()
                                .font_family("Menlo")
                                .text_color(th.muted_foreground)
                                .child(shown),
                        )
                    })
                    .into_any_element()
            }
            Item::Approval { request_id, tool, description, state } => {
                let pending = *state == ApprovalState::Pending;
                let rid = request_id.clone();
                let (rid2, rid3) = (request_id.clone(), request_id.clone());
                div()
                    .v_flex()
                    .gap_2()
                    .p_3()
                    .rounded_lg()
                    .border_1()
                    .border_color(if pending { theme::status_color(Status::WaitingApproval) } else { th.border })
                    .bg(th.muted.opacity(0.4))
                    .child(
                        div()
                            .h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(IconName::TriangleAlert).size_4().text_color(
                                theme::status_color(Status::WaitingApproval),
                            ))
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(format!("Approval: {tool}"))),
                    )
                    .child(
                        div()
                            .text_xs()
                            .font_family("Menlo")
                            .text_color(th.muted_foreground)
                            .child(session::one_line(description, 600)),
                    )
                    .child(if pending {
                        div()
                            .h_flex()
                            .gap_2()
                            .child(
                                Button::new(("allow", ix))
                                    .label("Allow")
                                    .primary()
                                    .small()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.approve(rid.clone(), ApprovalDecision::Allow, cx)
                                    })),
                            )
                            .child(
                                Button::new(("always", ix))
                                    .label("Always")
                                    .outline()
                                    .small()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.approve(rid2.clone(), ApprovalDecision::AllowForSession, cx)
                                    })),
                            )
                            .child(
                                Button::new(("deny", ix))
                                    .label("Deny")
                                    .danger()
                                    .small()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.approve(rid3.clone(), ApprovalDecision::Deny { message: None }, cx)
                                    })),
                            )
                            .into_any_element()
                    } else {
                        div()
                            .text_xs()
                            .text_color(th.muted_foreground)
                            .child(if *state == ApprovalState::Allowed { "Allowed" } else { "Denied" })
                            .into_any_element()
                    })
                    .into_any_element()
            }
            Item::Error(msg) => div()
                .px_3()
                .py_2()
                .rounded_md()
                .bg(theme::red().opacity(0.12))
                .border_1()
                .border_color(theme::red().opacity(0.4))
                .text_sm()
                .text_color(theme::red())
                .child(SharedString::from(msg.clone()))
                .into_any_element(),
        }
    }

    fn render_messages(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cx.theme().clone();
        let mut col = div().v_flex().gap_3().p_4().w_full();
        for (ix, item) in self.transcript.items.iter().enumerate() {
            col = col.child(self.render_item(ix, item, cx));
        }
        if !self.transcript.streaming.is_empty() {
            col = col.child(div().text_sm().child(TextView::markdown(
                ("stream", self.index),
                self.transcript.streaming.clone(),
            )));
        } else if self.transcript.status == Status::Working {
            col = col.child(
                div()
                    .h_flex()
                    .gap_2()
                    .items_center()
                    .text_xs()
                    .text_color(th.muted_foreground)
                    .child(Spinner::new().xsmall())
                    .child("Working…"),
            );
        }
        div()
            .id(("messages", self.index))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(col)
    }

    fn render_composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cx.theme().clone();
        let busy = self.is_busy();
        div()
            .h_flex()
            .items_end()
            .gap_2()
            .p_3()
            .flex_none()
            .border_t_1()
            .border_color(th.border)
            .child(div().flex_1().min_w_0().child(Textarea::new(&self.input)))
            .child(if busy {
                Button::new(("stop", self.index))
                    .label("Stop")
                    .danger()
                    .icon(IconName::Square)
                    .on_click(cx.listener(|this, _, _, cx| this.interrupt(cx)))
                    .into_any_element()
            } else {
                Button::new(("send", self.index))
                    .label("Send")
                    .primary()
                    .icon(IconName::ArrowUp)
                    .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
                    .into_any_element()
            })
    }
}

impl Render for ChatPane {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let th = cx.theme().clone();
        let has_session = self.kind.is_some();
        div()
            .id(("pane", self.index))
            .v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(th.background)
            .border_1()
            .border_color(if self.focused { th.primary } else { th.border })
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Focus)))
            .child(self.render_header(cx))
            .child(if has_session {
                div()
                    .flex_1()
                    .min_h_0()
                    .v_flex()
                    .child(self.render_messages(cx))
                    .child(self.render_composer(cx))
                    .into_any_element()
            } else {
                self.render_placeholder(cx).into_any_element()
            })
    }
}
