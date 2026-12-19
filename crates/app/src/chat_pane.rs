//! One chat pane: state and behaviour, plus the pane chrome (title chip, empty state, composer).
//! Transcript rendering lives in `messages.rs`.

use std::collections::HashSet;

use agentdeck_core::{
    AgentEvent, AgentKind, ApprovalDecision, Command, CompletionItem, CompletionKind, SessionConfig, UsageSnapshot,
};
use agentdeck_store::{ConversationSummary, Project, TranscriptEntry};
use std::time::{Duration, Instant};
use gpui_kit::component::button::*;
use gpui_kit::component::input::{Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc::UnboundedSender;

use crate::completion::{self, Popup, Token};
use crate::messages::TranscriptView;
use crate::session::{ApprovalState, Item, Status, Transcript};
use crate::usage::UsageModel;
use crate::ui::{self, icon};
use crate::working::WorkingIndicator;
use crate::{session, theme};

const FOLLOW_UP: &str = "Send a follow-up";

/// What a pane tells the workspace.
pub enum PaneEvent {
    /// The user clicked inside the pane.
    Focus,
    /// Agent choice of the empty pane.
    Start(AgentKind),
    /// The conversation list of this project may have changed.
    Activity(String),
    /// Fresh subscription limits reported by this session.
    Usage(UsageSnapshot),
    /// User clicked a changed file in the transcript card.
    OpenChanges(String),
    /// Git-relevant events: tool results, turn completed, Codex diffs.
    GitDirty,
}

impl EventEmitter<PaneEvent> for ChatPane {}

pub struct ChatPane {
    pub index: usize,
    pub focused: bool,
    /// More than one pane is visible (the focus ring is only drawn then).
    pub multi: bool,
    pub(crate) kind: Option<AgentKind>,
    pub(crate) project: Option<Project>,
    /// Project the empty pane offers to start a session in (the sidebar selection).
    pub suggested: Option<Project>,
    /// Subscription limits (the composer shows the agent's ring).
    usage: Entity<UsageModel>,
    /// When the running turn started (drives the "Working 12s" line).
    pub(crate) turn_started: Option<Instant>,
    _ticker: Option<Task<()>>,
    /// Conversation resumed in this pane, if any.
    conv_id: Option<String>,
    /// When the conversation last produced output (drives "20 min ago" under the last reply).
    pub(crate) last_activity_ms: Option<i64>,
    pub(crate) transcript: Transcript,
    /// Generation of the conversation shown here; markdown cache keys include it.
    pub(crate) conv_gen: u64,
    pub(crate) transcript_view: Entity<TranscriptView>,
    pub(crate) working: Entity<WorkingIndicator>,
    commands: Option<UnboundedSender<Command>>,
    pub(crate) input: Entity<TextareaState>,
    pub(crate) scroll: ScrollHandle,
    pub(crate) expanded: HashSet<usize>,
    pump: Option<Task<()>>,
    /// Coalesced `TextDelta` bytes waiting for the ~16 ms flush.
    pending_delta: String,
    coalesce: Option<Task<()>>,
    /// Latest slash commands / skills / agents / MCP of the session (`None` until received).
    completions: Option<Vec<CompletionItem>>,
    /// Highlighted row of the autocomplete popup.
    menu_sel: usize,
    /// Token whose popup was closed with Esc (stays closed until the token changes).
    menu_dismissed: Option<(usize, String)>,
    menu_scroll: ScrollHandle,
    _input_sub: Subscription,
}

impl ChatPane {
    pub fn new(index: usize, usage: Entity<UsageModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true)
                .placeholder("Message…")
        });
        let working = cx.new(|_| WorkingIndicator::new());
        let pane = cx.entity().downgrade();
        let transcript_view = cx.new(|cx| TranscriptView::new(pane, cx));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { shift: false, .. } => {
                // Enter allows a pending approval when the composer is empty.
                if let Some(id) = this.pending_approval()
                    && this.input.read(cx).value().trim().is_empty()
                {
                    this.approve(id, ApprovalDecision::Allow, cx);
                } else {
                    this.send(window, cx);
                }
            }
            InputEvent::Change => {
                this.menu_sel = 0;
                cx.notify();
            }
            _ => {}
        });
        Self {
            index,
            focused: false,
            multi: false,
            kind: None,
            project: None,
            suggested: None,
            usage,
            turn_started: None,
            _ticker: None,
            conv_id: None,
            last_activity_ms: None,
            transcript: Transcript::default(),
            conv_gen: 0,
            transcript_view,
            working,
            commands: None,
            input,
            scroll: ScrollHandle::new(),
            expanded: HashSet::new(),
            pump: None,
            pending_delta: String::new(),
            coalesce: None,
            completions: None,
            menu_sel: 0,
            menu_dismissed: None,
            menu_scroll: ScrollHandle::new(),
            _input_sub: sub,
        }
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Id of the conversation shown here (for the sidebar's selected state).
    pub fn session_id(&self) -> Option<String> {
        self.conv_id.clone().or_else(|| self.transcript.session_id.clone())
    }

    /// Title: the first user message, else a placeholder.
    pub(crate) fn title(&self) -> String {
        self.transcript
            .items
            .iter()
            .find_map(|i| if let Item::User(t) = i { Some(session::one_line(t, 80)) } else { None })
            .unwrap_or_else(|| "New chat".into())
    }

    /// The approval the user can answer with the keyboard (the latest pending one).
    pub(crate) fn pending_approval(&self) -> Option<String> {
        self.transcript.items.iter().rev().find_map(|i| match i {
            Item::Approval { request_id, state: ApprovalState::Pending, .. } => Some(request_id.clone()),
            _ => None,
        })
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
        self.conv_gen = self.conv_gen.wrapping_add(1);
        self.pending_delta.clear();
        self.coalesce = None;
        self.sync_timer(cx);
        self.expanded.clear();
        let conv_gen = self.conv_gen;
        self.transcript_view.update(cx, |t, cx| t.reset_conversation(conv_gen, cx));
        self.kind = Some(kind);
        self.project = Some(project.clone());
        self.conv_id = conversation.as_ref().map(|c| c.id.clone());
        self.last_activity_ms = conversation.as_ref().map(|c| c.updated_at_ms);
        self.completions = crate::usage::fake_enabled().then(|| fake_completions(kind));
        self.menu_sel = 0;
        self.menu_dismissed = None;
        let placeholder = if conversation.is_some() {
            FOLLOW_UP.to_string()
        } else {
            format!("Message {}…  ( / for commands )", theme::agent_name(kind))
        };
        self.input.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));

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
        // Debug hook for visual tests: AGENTDECK_PREFILL puts text in the composer.
        if let Ok(text) = std::env::var("AGENTDECK_PREFILL") {
            let end = text.len();
            self.input.update(cx, |s, cx| {
                s.set_value(text, window, cx);
                s.set_selected_range(end..end, cx);
            });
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
        self.transcript_view.update(cx, |t, cx| {
            t.sync_from_pane(cx);
            t.follow_tail();
        });
        cx.notify();
    }

    fn near_bottom(&self, cx: &App) -> bool {
        self.transcript_view.read(cx).is_following()
    }

    fn schedule_delta_flush(&mut self, cx: &mut Context<Self>) {
        if self.coalesce.is_some() {
            return;
        }
        self.coalesce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(16)).await;
            this.update(cx, |pane, cx| pane.flush_delta(cx)).ok();
        }));
    }

    fn flush_delta(&mut self, cx: &mut Context<Self>) {
        self.coalesce = None;
        if self.pending_delta.is_empty() {
            return;
        }
        let chunk = std::mem::take(&mut self.pending_delta);
        let stick = self.near_bottom(cx);
        self.transcript.apply(AgentEvent::TextDelta { text: chunk });
        let streaming = self.transcript.streaming.clone();
        self.transcript_view.update(cx, |t, cx| {
            t.sync_from_pane(cx);
            t.push_stream(&streaming, cx);
            if stick {
                t.follow_tail();
            }
        });
        cx.notify();
    }

    fn on_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        if std::env::var_os("AGENTDECK_DEBUG").is_some() {
            eprintln!("[pane {}] {event:?}", self.index);
        }
        if let AgentEvent::TextDelta { text } = event {
            self.pending_delta.push_str(&text);
            self.schedule_delta_flush(cx);
            return;
        }
        self.flush_delta(cx);
        match &event {
            AgentEvent::Usage(snap) => cx.emit(PaneEvent::Usage(snap.clone())),
            AgentEvent::Completions { items } => self.completions = Some(items.clone()),
            AgentEvent::ToolResult { .. } | AgentEvent::TurnCompleted { .. } => {
                cx.emit(PaneEvent::GitDirty);
            }
            _ => {}
        }
        if matches!(event, AgentEvent::AssistantMessage { .. } | AgentEvent::TurnCompleted { .. }) {
            self.last_activity_ms = Some(crate::usage::now_ms());
        }
        let stick = self.near_bottom(cx);
        let activity = matches!(event, AgentEvent::SessionStarted { .. } | AgentEvent::TurnCompleted { .. });
        self.transcript.apply(event);
        self.sync_timer(cx);
        self.transcript_view.update(cx, |t, cx| {
            t.sync_from_pane(cx);
            if stick {
                t.follow_tail();
            }
        });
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
        self.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.set_placeholder(FOLLOW_UP, window, cx);
        });
        self.send_command(Command::SendMessage(text.clone()));
        self.transcript.push_user(text);
        self.sync_timer(cx);
        self.transcript_view.update(cx, |t, cx| {
            t.sync_from_pane(cx);
            t.follow_tail();
        });
        cx.notify();
    }

    /// Debug hook (AGENTDECK_AUTOSEND): send a message without the UI.
    pub fn autosend(&mut self, text: String, cx: &mut Context<Self>) {
        self.send_command(Command::SendMessage(text.clone()));
        self.transcript.push_user(text);
        self.sync_timer(cx);
        cx.notify();
    }

    /// Drive the isolated WorkingIndicator; ChatPane itself is not ticked.
    fn sync_timer(&mut self, cx: &mut Context<Self>) {
        if self.transcript.status == Status::Working {
            if self.turn_started.is_none() {
                self.turn_started = Some(Instant::now());
            }
        } else if self.transcript.status != Status::WaitingApproval {
            self.turn_started = None;
            self._ticker = None;
        }
        let status = self.transcript.status;
        let empty = self.transcript.items.is_empty();
        self.working.update(cx, |w, cx| w.sync(status, empty, cx));
    }

    pub(crate) fn approve(&mut self, request_id: String, decision: ApprovalDecision, cx: &mut Context<Self>) {
        let allowed = !matches!(decision, ApprovalDecision::Deny { .. });
        self.transcript.resolve_approval(&request_id, allowed);
        self.send_command(Command::Approve { request_id, decision });
        self.transcript_view.update(cx, |t, cx| t.sync_from_pane(cx));
        cx.notify();
    }

    pub(crate) fn interrupt(&mut self, cx: &mut Context<Self>) {
        self.send_command(Command::Interrupt);
        cx.notify();
    }

    /// End the session (sends `Shutdown`) and go back to the empty state.
    pub fn close_session(&mut self, cx: &mut Context<Self>) {
        self.shutdown();
        self.kind = None;
        self.project = None;
        self.conv_id = None;
        self.last_activity_ms = None;
        self.completions = None;
        self.transcript = Transcript::default();
        self.conv_gen = self.conv_gen.wrapping_add(1);
        let conv_gen = self.conv_gen;
        self.transcript_view.update(cx, |t, cx| t.reset_conversation(conv_gen, cx));
        self.sync_timer(cx);
        cx.notify();
    }

    pub fn shutdown(&mut self) {
        if let Some(tx) = self.commands.take() {
            let _ = tx.send(Command::Shutdown);
        }
        self.pump = None;
    }

    // ---- autocomplete ----------------------------------------------------------------

    /// The popup to show right now, with the token it completes.
    fn menu(&self, window: &Window, cx: &App) -> Option<(Token, Popup)> {
        self.kind?;
        let input = self.input.read(cx);
        if !input.focus_handle(cx).is_focused(window) {
            return None;
        }
        let text = input.value();
        let token = completion::token_at(&text, input.cursor())?;
        if self.menu_dismissed.as_ref().is_some_and(|(s, q)| *s == token.start && *q == token.query) {
            return None;
        }
        let popup = match &self.completions {
            None => Popup::Loading,
            Some(all) => {
                let items = completion::filter(all, &token);
                let selected = self.menu_sel.min(items.len().saturating_sub(1));
                Popup::Items { items, selected }
            }
        };
        Some((token, popup))
    }

    /// Items the keyboard can act on (menu open and non-empty).
    fn menu_items(&self, window: &Window, cx: &App) -> Option<(Token, Vec<CompletionItem>, usize)> {
        match self.menu(window, cx)? {
            (token, Popup::Items { items, selected }) if !items.is_empty() => Some((token, items, selected)),
            _ => None,
        }
    }

    fn move_menu(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        if let Some((_, items, selected)) = self.menu_items(window, cx) {
            let n = items.len() as isize;
            self.menu_sel = (selected as isize + delta).rem_euclid(n) as usize;
            self.menu_scroll.scroll_to_item(self.menu_sel);
            cx.notify();
        }
    }

    /// Replace the typed token with the item's insert text (MCP servers just close the menu).
    fn accept_completion(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some((token, items, _)) = self.menu_items(window, cx) else { return };
        let Some(item) = items.get(ix) else { return };
        if item.kind == CompletionKind::McpServer || item.insert.is_empty() {
            self.menu_dismissed = Some((token.start, token.query));
        } else {
            let insert = item.insert.clone();
            self.input.update(cx, |s, cx| {
                s.set_selected_range(token.start..token.end, cx);
                s.replace(insert, window, cx);
            });
            self.menu_sel = 0;
        }
        self.focus_input(window, cx);
        cx.notify();
    }

    fn dismiss_menu(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        match self.menu(window, cx) {
            Some((token, _)) => {
                self.menu_dismissed = Some((token.start, token.query));
                cx.notify();
                true
            }
            None => false,
        }
    }

    // ---- rendering -------------------------------------------------------------------

    /// Title chip (agent logo or spinner + conversation title) and the "…" menu. Used as the
    /// pane header when several panes are shown, and inside the top bar for a single pane.
    pub fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let status = self.transcript.status;
        let dim = self.multi && !self.focused;
        let lead: Option<AnyElement> = self.kind.map(|kind| match status {
            Status::Working | Status::Starting => div()
                .flex_none()
                .size(px(12.))
                .child(Spinner::new().xsmall().color(theme::text_muted()))
                .into_any_element(),
            Status::WaitingApproval => ui::dot(theme::amber(), 8.).into_any_element(),
            Status::Error => ui::dot(theme::red(), 8.).into_any_element(),
            _ => ui::agent_logo(kind, 14.),
        });
        let has_session = self.kind.is_some();
        let chip = div()
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(28.))
            .px_2p5()
            .min_w_0()
            .max_w(px(420.))
            .rounded(px(theme::RADIUS_CONTROL))
            .text_size(px(theme::TEXT_UI))
            .text_color(if dim || !has_session { theme::text_faint() } else { theme::text() })
            .when(has_session && !dim, |d| d.bg(theme::bg_raised()).border_1().border_color(theme::border_faint()))
            .children(lead)
            .child(div().min_w_0().truncate().child(self.title()));

        let menu = has_session.then(|| {
            let this = cx.entity().downgrade();
            Button::new(("pane-menu", self.index))
                .ghost()
                .xsmall()
                .icon(icon("ellipsis"))
                .tooltip("More")
                .dropdown_menu(move |menu, _, _| {
                    let this = this.clone();
                    menu.item(PopupMenuItem::new("End session").on_click(move |_, _, cx| {
                        this.update(cx, |p, cx| p.close_session(cx)).ok();
                    }))
                })
        });
        div().h_flex().items_center().justify_between().gap_2().w_full().child(chip).children(menu).into_any_element()
    }

    fn render_empty(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let project = self.suggested.clone();
        let enabled = project.is_some();
        let choice = |kind: AgentKind, cx: &mut Context<Self>| {
            div()
                .id(("start", self.index * 2 + kind as usize))
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(34.))
                .px_3()
                .rounded_full()
                .border_1()
                .border_color(theme::border_faint())
                .text_color(theme::text_muted())
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(PaneEvent::Start(kind))))
                })
                .when(!enabled, |d| d.opacity(0.45))
                .child(ui::agent_logo(kind, 16.))
                .child(theme::agent_name(kind))
        };
        let line = match &project {
            Some(p) => div()
                .h_flex()
                .gap_1p5()
                .text_size(px(15.))
                .text_color(theme::text_muted())
                .child("Start a chat in")
                .child(div().text_color(theme::text()).child(p.name.clone())),
            None => div().text_size(px(15.)).text_color(theme::text_muted()).child("Add a project to begin"),
        };
        div().flex_1().min_h_0().v_flex().items_center().justify_center().gap_4().pb_10().child(line).child(
            div()
                .h_flex()
                .flex_wrap()
                .justify_center()
                .gap_2()
                .child(choice(AgentKind::Claude, cx))
                .child(choice(AgentKind::Codex, cx)),
        )
    }

    fn render_composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_busy();
        let has_text = !self.input.read(cx).value().trim().is_empty();
        let kind = self.kind;

        // Read-only agent / model label.
        let label = kind.map(|k| {
            let name = theme::agent_name(k);
            let text = match self.transcript.model.as_deref().map(short_model).filter(|m| !m.is_empty()) {
                Some(m) => format!("{name} · {m}"),
                None => name.to_string(),
            };
            div()
                .h_flex()
                .items_center()
                .gap_1p5()
                .h(px(32.))
                .flex_none()
                .max_w(px(220.))
                .px_1()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .child(div().min_w_0().truncate().child(text))
        });

        let button = if busy {
            div()
                .id(("stop", self.index))
                .tooltip(ui::tip("Stop"))
                .cursor_pointer()
                .bg(theme::primary())
                .hover(|d| d.opacity(0.85))
                .on_click(cx.listener(|this, _, _, cx| this.interrupt(cx)))
                .child(icon("square").size_3p5().text_color(theme::on_primary()))
        } else if has_text {
            div()
                .id(("send", self.index))
                .tooltip(ui::tip("Send"))
                .cursor_pointer()
                .bg(theme::primary())
                .hover(|d| d.opacity(0.85))
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
                .child(icon("arrow-up").size_4().text_color(theme::on_primary()))
        } else {
            div()
                .id(("send", self.index))
                .bg(theme::white(0.08))
                .child(icon("arrow-up").size_4().text_color(theme::text_faint()))
        }
        .size(px(32.))
        .flex_none()
        .rounded_full()
        .h_flex()
        .items_center()
        .justify_center();

        let field = div()
            .w_full()
            .h_flex()
            .items_end()
            .gap_2()
            .pl_5()
            .pr(px(10.))
            .py(px(10.))
            .rounded(px(theme::RADIUS_COMPOSER))
            .bg(theme::bg_field())
            .border_1()
            .border_color(if self.focused { theme::border_strong() } else { theme::border_faint() })
            .child(div().flex_1().min_w_0().min_h(px(32.)).child(Textarea::new(&self.input).appearance(false).bordered(false)))
            .children(label)
            .child(button);

        let meta = div()
            .h_flex()
            .items_center()
            .justify_between()
            .h(px(28.))
            .px_4()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::text_faint())
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .min_w_0()
                    .child(icon("folder").size_3p5().flex_none())
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .child(self.project.as_ref().map(|p| p.name.clone()).unwrap_or_default()),
                    ),
            )
            .children(kind.map(|k| crate::usage::mini_gauge(self.usage.read(cx), k, self.index)));

        let menu = self.menu(window, cx).map(|(token, state)| {
            let pane = cx.entity().downgrade();
            let (p1, p2) = (pane.clone(), pane);
            let pick: completion::OnPick = std::rc::Rc::new(move |ix, window, cx| {
                p1.update(cx, |this, cx| this.accept_completion(ix, window, cx)).ok();
            });
            let hover: completion::OnHover = std::rc::Rc::new(move |ix, _, cx| {
                p2.update(cx, |this, cx| {
                    if this.menu_sel != ix {
                        this.menu_sel = ix;
                        cx.notify();
                    }
                })
                .ok();
            });
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(relative(1.))
                .pb_1()
                .child(completion::popup(state, token.trigger, &self.menu_scroll, self.index, pick, hover))
        });
        div().w_full().flex_none().h_flex().justify_center().px_4().pb_2().pt_1().child(
            div()
                .v_flex()
                .w_full()
                .max_w(px(theme::CONTENT_MAX_W))
                .child(div().relative().w_full().child(field).children(menu))
                .child(meta),
        )
    }
}

/// "claude-opus-4-1-20250805" -> "opus-4-1".
fn short_model(model: &str) -> String {
    let m = model.strip_prefix("claude-").unwrap_or(model);
    match m.rsplit_once('-') {
        Some((head, tail)) if tail.len() == 8 && tail.chars().all(|c| c.is_ascii_digit()) => head.to_string(),
        _ => m.to_string(),
    }
}

impl Render for ChatPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let has_session = self.kind.is_some();
        div()
            .id(("pane", self.index))
            .group(format!("pane-{}", self.index))
            .v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Focus)))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                // Enter allows the pending approval when the composer is empty.
                if ev.keystroke.key == "enter"
                    && !ev.keystroke.modifiers.shift
                    && let Some(id) = this.pending_approval()
                    && this.input.read(cx).value().trim().is_empty()
                {
                    this.approve(id, ApprovalDecision::Allow, cx);
                    cx.stop_propagation();
                }
            }))
            // Autocomplete keys run in the capture phase, before the input handles them.
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.menu_items(window, cx).is_some() {
                    this.move_menu(-1, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, window, cx| {
                if this.menu_items(window, cx).is_some() {
                    this.move_menu(1, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if let Some((_, _, sel)) = this.menu_items(window, cx) {
                    this.accept_completion(sel, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, ev: &Enter, window, cx| {
                if !ev.shift
                    && !ev.secondary
                    && let Some((_, _, sel)) = this.menu_items(window, cx)
                {
                    this.accept_completion(sel, window, cx);
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.dismiss_menu(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &Escape, _, cx| {
                if let Some(id) = this.pending_approval() {
                    this.approve(id, ApprovalDecision::Deny { message: None }, cx);
                } else {
                    cx.propagate();
                }
            }))
            .when(self.multi, |d| {
                d.child(div().h_flex().items_center().h(px(40.)).px_3().flex_none().child(self.header(cx)))
            })
            .child(if has_session {
                div()
                    .flex_1()
                    .min_h_0()
                    .v_flex()
                    .child(self.render_messages(cx))
                    .child(self.render_composer(window, cx))
                    .into_any_element()
            } else {
                self.render_empty(cx).into_any_element()
            })
    }
}

/// Fake autocomplete list for visual tests (`AGENTDECK_FAKE_USAGE=1`).
fn fake_completions(kind: AgentKind) -> Vec<CompletionItem> {
    let item = |ck: CompletionKind, name: &str, hint: Option<&str>, desc: &str, status: Option<&str>| CompletionItem {
        kind: ck,
        name: name.into(),
        description: desc.into(),
        argument_hint: hint.map(Into::into),
        insert: format!("{}{name} ", if ck == CompletionKind::Skill && kind == AgentKind::Codex { '$' } else { '/' }),
        status: status.map(Into::into),
    };
    vec![
        item(CompletionKind::Command, "compact", Some("[instructions]"), "Clear history but keep a summary", None),
        item(CompletionKind::Command, "clear", None, "Start a new conversation with empty context", None),
        item(CompletionKind::Command, "usage", None, "Show plan usage limits", None),
        item(CompletionKind::Command, "model", Some("[model]"), "Set the AI model for the current session", None),
        item(CompletionKind::Skill, "impeccable", Some("[craft|shape|audit]"), "Design, redesign and polish frontend interfaces", None),
        item(CompletionKind::Skill, "simplify", None, "Review changed code for reuse and quality, then fix", None),
        item(CompletionKind::Agent, "Explore", None, "Read-only search agent for broad fan-out searches", None),
        item(CompletionKind::McpPrompt, "mcp__github__create_issue", Some("<title>"), "Create a GitHub issue", None),
        item(CompletionKind::McpServer, "context7", None, "MCP server", Some("connected")),
        item(CompletionKind::McpServer, "figma", None, "MCP server", Some("needs-auth")),
        item(CompletionKind::McpServer, "datadog", None, "MCP server", Some("failed")),
    ]
}
