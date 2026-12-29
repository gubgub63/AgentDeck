//! One chat pane: state and behaviour, plus the pane chrome (title chip, empty state, composer).
//! Transcript rendering lives in `messages.rs`.

use crate::i18n::t;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use agentdeck_core::worktree::{self, DiffStat, Worktree};
use agentdeck_core::{
    AgentEvent, AgentKind, ApprovalDecision, Command, CompletionItem, CompletionKind, ImageAttachment, ModelInfo,
    PermissionLevel, SessionConfig, UsageSnapshot, image_media_type,
};
use agentdeck_store::{ConversationSummary, Project, TranscriptEntry};
use std::time::Duration;
use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::*;
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, Textarea, TextareaState,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use crate::dictation::{LiveRecognition, LiveUpdate};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use crate::bash::{self, BashControl, BashEvent, ComposerLine};
use crate::completion::{self, Popup, Token};
use crate::composer_menu::{
    self, choose_permission, next_permission, overlay_after_escape, overlay_after_outside_click, shift_tab_cycles,
    toggle_overlay, ComposerOverlay,
};
use crate::dictation::{self, Dictation};
use crate::effort_slider::{EffortPicked, EffortSlider};
use crate::messages::TranscriptView;
use crate::session::{ApprovalState, BashRun, BashStatus, Item, Status, Transcript};
use crate::slash::{self, NativeCommand, SlashRoute};
use crate::usage_sync::UnavailableKind;
use crate::usage::UsageModel;
use crate::ui::{self, icon};
use crate::working::WorkingIndicator;
use crate::{session, settings, theme};

fn follow_up() -> &'static str {
    t("Envoyer un message", "Send a message")
}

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
    /// `/login` or the inline "Se connecter" button.
    Login(AgentKind),
    /// `/logout`.
    Logout(AgentKind),
    /// `/usage`: refresh the limits, then show them in this pane.
    ShowUsage(AgentKind),
    /// `/settings`, `/theme`.
    OpenSettings,
    /// `/diff`.
    ToggleChanges,
    /// A user turn was just sent; workspace arms the post-turn verify gate.
    UserTurn,
    /// The agent finished a turn.
    TurnCompleted,
    /// A user turn started (send or backend `TurnStarted`).
    TurnBegan,
    /// The turn ended. `is_error` mirrors `TurnCompleted`.
    TurnFinished { is_error: bool },
    /// The agent is waiting for Allow / Deny.
    ApprovalNeeded { tool: String },
    /// The session entered `Error`.
    SessionFailed,
    /// "Terminer la session": the session is closed; the workspace removes its chat from the
    /// sidebar (like the trash button) and the pane from the split.
    Close(Option<ConversationSummary>),
    /// Start this pane in an isolated ephemeral worktree.
    StartIsolated(AgentKind),
    /// Apply the pane worktree onto the working branch.
    ApplyWorktree,
    /// Remove the pane worktree.
    CleanupWorktree,
    /// Open the Arena setup overlay.
    OpenArena,
}

impl EventEmitter<PaneEvent> for ChatPane {}

pub struct ChatPane {
    pub index: usize,
    pub focused: bool,
    /// More than one pane is visible (the focus ring is only drawn then).
    pub multi: bool,
    pub(crate) kind: Option<AgentKind>,
    pub(crate) project: Option<Project>,
    /// Isolated checkout this session runs in, if any.
    pub(crate) worktree: Option<Worktree>,
    pub(crate) worktree_stat: DiffStat,
    /// Empty-pane toggle: next start uses an isolated worktree.
    pub isolate_next: bool,
    /// Project the empty pane offers to start a session in (the sidebar selection).
    pub suggested: Option<Project>,
    /// Subscription limits and login state of both agents.
    pub(crate) usage: Entity<UsageModel>,
    _ticker: Option<Task<()>>,
    /// Conversation resumed in this pane, if any.
    conv_id: Option<String>,
    /// When the conversation last produced output (drives "20 min ago" under the last reply).
    pub(crate) last_activity_ms: Option<i64>,
    pub(crate) transcript: Transcript,
    /// Generation of the conversation shown here; markdown cache keys include it.
    pub(crate) conv_gen: u64,
    /// By conversation, item and text length.
    pub(crate) message_facts: std::cell::RefCell<HashMap<(u64, usize, usize), std::rc::Rc<crate::messages::MessageFacts>>>,
    pub(crate) transcript_view: Entity<TranscriptView>,
    pub(crate) working: Entity<WorkingIndicator>,
    commands: Option<UnboundedSender<Command>>,
    input: Entity<TextareaState>,
    #[allow(dead_code)]
    pub(crate) scroll: ScrollHandle,
    pub(crate) expanded: HashSet<usize>,
    pub(crate) tool_output_show_all: HashSet<usize>,
    pump: Option<Task<()>>,
    /// Coalesced `TextDelta` bytes waiting for the ~16 ms flush.
    pending_delta: String,
    coalesce: Option<Task<()>>,
    /// Latest slash commands / skills / agents / MCP of the session (`None` until received).
    completions: Option<Vec<CompletionItem>>,
    /// Custom commands and skills found on disk (home and project), read at `begin`.
    local_completions: Vec<CompletionItem>,
    /// Files of the project offered to `@` mentions (scanned in the background at `begin`).
    project_files: Vec<CompletionItem>,
    /// Root `project_files` was scanned from.
    project_files_root: Option<PathBuf>,
    _files_scan: Option<Task<()>>,
    /// Images dropped on the pane, sent with the next message.
    pending_images: Vec<ImageAttachment>,
    /// Highlighted row of the autocomplete popup.
    menu_sel: usize,
    /// Token whose popup was closed with Esc (stays closed until the token changes).
    menu_dismissed: Option<(usize, String)>,
    menu_scroll: ScrollHandle,
    _input_sub: Subscription,
    pub(crate) models: Vec<ModelInfo>,
    pub(crate) effort: String,
    pub(crate) permission: PermissionLevel,
    /// Where the permission button and the composer were last drawn, to open the menu above the button.
    perm_pill_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    field_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    pub(crate) overlay: ComposerOverlay,
    /// Search field of the model menu.
    model_search: Entity<InputState>,
    _model_search_sub: Subscription,
    /// Agent whose models the menu lists.
    model_tab: Option<AgentKind>,
    effort_slider: Entity<EffortSlider>,
    _effort_sub: Subscription,
    /// Tool-group starts the user expanded after auto-collapse.
    pub(crate) expanded_groups: HashSet<usize>,
    pub(crate) approval_expanded: bool,
    pub(crate) deny_note: bool,
    bash_handles: HashMap<String, BashControl>,
    bash_tasks: Vec<Task<()>>,
    bash_seq: u64,
    bash_ticker: Option<Task<()>>,
    history_ready: bool,
    dictation: Dictation,
    dictation_prefix: String,
    dictation_live: Option<LiveRecognition>,
    dictation_gen: u64,
    dictation_pump: Option<Task<()>>,
    /// Working-tree snapshots taken immediately before each live user turn.
    pub(crate) checkpoints: HashMap<usize, crate::checkpoint::Checkpoint>,
    /// Working tree when this run of the session got its first user turn (summary baseline).
    session_baseline: Option<crate::checkpoint::Checkpoint>,
    /// Summary stored for the resumed conversation, kept while this run changes nothing.
    prior_summary: Option<agentdeck_store::SessionSummary>,
    /// Inline editor for a sent user message (`None` when idle).
    pub(crate) user_edit: Option<crate::user_message::UserEdit>,
    pub(crate) edit_input: Entity<TextareaState>,
    _edit_sub: Subscription,
    /// User-message index whose copy button is showing the confirmation state.
    pub(crate) copied_user: Option<usize>,
    copy_flash_gen: u64,
    /// Edited prompt waiting for the active turn to stop before it is sent.
    pub(crate) pending_edit: Option<crate::user_message::UserEdit>,
}

impl ChatPane {
    pub fn new(index: usize, usage: Entity<UsageModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 10)
                .submit_on_enter(true)
                .placeholder(t("Message…", "Message…"))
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
        let edit_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 12)
                .submit_on_enter(true)
                .placeholder(t("Modifier le message…", "Edit message…"))
        });
        let edit_sub = cx.subscribe_in(&edit_input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { shift: false, .. } => this.submit_user_edit(window, cx),
            InputEvent::Change => {
                let draft = this.edit_input.read(cx).value().to_string();
                if let Some(edit) = &mut this.user_edit {
                    edit.set_draft(draft);
                }
                this.remeasure_transcript(cx);
                cx.notify();
            }
            _ => {}
        });
        let model_search = cx.new(|cx| InputState::new(window, cx).placeholder(t("Rechercher un modèle", "Search models")));
        let model_search_sub = cx.subscribe_in(&model_search, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.confirm_model_search(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        let effort_slider = cx.new(|_| EffortSlider::new());
        let effort_sub = cx.subscribe(&effort_slider, |this, _, ev: &EffortPicked, cx| {
            this.effort = ev.0.clone();
            this.apply_model(cx);
        });
        Self {
            index,
            focused: false,
            multi: false,
            kind: None,
            project: None,
            worktree: None,
            worktree_stat: DiffStat::default(),
            isolate_next: false,
            suggested: None,
            usage,
            _ticker: None,
            conv_id: None,
            last_activity_ms: None,
            transcript: Transcript::default(),
            conv_gen: 0,
            message_facts: Default::default(),
            transcript_view,
            working,
            commands: None,
            input,
            scroll: ScrollHandle::new(),
            expanded: HashSet::new(),
            tool_output_show_all: HashSet::new(),
            pump: None,
            pending_delta: String::new(),
            coalesce: None,
            completions: None,
            local_completions: Vec::new(),
            project_files: Vec::new(),
            project_files_root: None,
            _files_scan: None,
            pending_images: Vec::new(),
            menu_sel: 0,
            menu_dismissed: None,
            menu_scroll: ScrollHandle::new(),
            _input_sub: sub,
            models: Vec::new(),
            // Empty = the CLI's own effort setting, so a session never costs more than `claude`.
            effort: String::new(),
            permission: PermissionLevel::Ask,
            perm_pill_bounds: Rc::default(),
            field_bounds: Rc::default(),
            overlay: ComposerOverlay::Closed,
            model_search,
            _model_search_sub: model_search_sub,
            model_tab: None,
            effort_slider,
            _effort_sub: effort_sub,
            expanded_groups: HashSet::new(),
            approval_expanded: false,
            deny_note: false,
            bash_handles: HashMap::new(),
            bash_tasks: Vec::new(),
            bash_seq: 0,
            bash_ticker: None,
            history_ready: true,
            dictation: Dictation::Idle,
            dictation_prefix: String::new(),
            dictation_live: None,
            dictation_gen: 0,
            dictation_pump: None,
            checkpoints: HashMap::new(),
            session_baseline: None,
            prior_summary: None,
            user_edit: None,
            edit_input,
            _edit_sub: edit_sub,
            copied_user: None,
            copy_flash_gen: 0,
            pending_edit: None,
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
            .unwrap_or_else(|| t("Nouvelle conversation", "New chat").into())
    }

    /// Snapshot of this pane's conversation for AgentDeck's own history store.
    pub fn conversation_record(&self) -> Option<ConversationSummary> {
        let id = self.session_id()?;
        let kind = self.kind?;
        let project = self.project.as_ref()?;
        Some(ConversationSummary {
            agent: kind,
            id,
            cwd: project.path.clone(),
            title: self.title(),
            updated_at_ms: self.last_activity_ms.unwrap_or_else(crate::usage::now_ms),
            source: PathBuf::new(),
            summary: self.session_summary(),
        })
    }

    /// Files this run of the session changed, or the stored summary when it changed none.
    /// `None` when the working tree cannot be compared (no git, no turn sent yet).
    fn session_summary(&self) -> Option<agentdeck_store::SessionSummary> {
        let baseline = self.session_baseline.as_ref()?;
        let cwd = self.session_cwd()?;
        let last_reply = self.transcript.items.iter().rev().find_map(|i| match i {
            Item::Assistant(t) => Some(t.as_str()),
            _ => None,
        });
        let current = crate::summary::compute(&cwd, baseline, last_reply);
        match (current, &self.prior_summary) {
            (Some(s), Some(prior)) if s.files.is_empty() => Some(prior.clone()),
            (current, prior) => current.or_else(|| prior.clone()),
        }
    }

    /// Last visible line of this session, for Mission Control and notifications.
    pub fn last_snippet(&self) -> String {
        if !self.transcript.streaming.trim().is_empty() {
            return session::one_line(&self.transcript.streaming, 90);
        }
        self.transcript
            .items
            .iter()
            .rev()
            .find_map(|i| match i {
                Item::Assistant(t) | Item::User(t) => Some(session::one_line(t, 90)),
                Item::Error(t) => Some(session::one_line(&session::readable_error(t), 90)),
                Item::Approval { tool, description, state: ApprovalState::Pending, .. } => {
                    Some(session::one_line(&format!("{tool}: {description}"), 90))
                }
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Whether that line is an error in the words of the app, not of the agent or its CLI.
    pub fn last_snippet_is_ours(&self) -> bool {
        let shown = self.transcript.items.iter().rev().find(|i| {
            matches!(i, Item::Assistant(_) | Item::User(_) | Item::Error(_) | Item::Approval { state: ApprovalState::Pending, .. })
        });
        self.transcript.streaming.trim().is_empty() && matches!(shown, Some(Item::Error(e)) if session::is_reworded(e))
    }

    /// Full text of the latest assistant message (the Master reads its `RESULT:` line).
    pub fn last_assistant_text(&self) -> Option<String> {
        self.transcript.items.iter().rev().find_map(|i| match i {
            Item::Assistant(t) if !t.trim().is_empty() => Some(t.clone()),
            _ => None,
        })
    }

    /// What the agent asks the user to do, in all it wrote since the last message it got: the
    /// last text is not always the report (a background task may end after it).
    pub fn asked_actions(&self) -> Vec<String> {
        let turn = self.transcript.items.iter().rev().take_while(|i| !matches!(i, Item::User(_)));
        let mut texts: Vec<&str> = turn.filter_map(|i| if let Item::Assistant(t) = i { Some(t.as_str()) } else { None }).collect();
        texts.reverse();
        crate::master::action_lines(&texts.join("\n"))
    }

    pub(crate) fn can_interrogate(&self) -> bool {
        self.kind.is_some()
            && matches!(self.transcript.status, Status::Idle | Status::Exited | Status::Error)
            && self.transcript.items.iter().any(|i| matches!(i, Item::User(_) | Item::Assistant(_)))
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

    /// Work that replacing this session would kill: a turn, a subagent or a `!` command.
    pub fn has_live_work(&self) -> bool {
        self.is_busy()
            || !self.bash_handles.is_empty()
            || self.transcript.subagents.iter().any(|s| s.status == session::SubagentStatus::Running)
    }

    /// `id` is loaded here and its agent still answers.
    pub fn holds_conversation(&self, id: &str) -> bool {
        self.kind.is_some()
            && self.session_id().as_deref() == Some(id)
            && !matches!(self.transcript.status, Status::Empty | Status::Error | Status::Exited)
    }

    /// Working directory of the live session: worktree checkout or the project folder.
    pub fn session_cwd(&self) -> Option<PathBuf> {
        self.worktree.as_ref().map(|w| w.path.clone()).or_else(|| self.project.as_ref().map(|p| p.path.clone()))
    }

    pub fn refresh_worktree_stat(&mut self) {
        if let Some(wt) = &self.worktree {
            if let Ok(stat) = worktree::diff_stat(wt) {
                self.worktree_stat = stat;
            }
        } else {
            self.worktree_stat = DiffStat::default();
        }
    }

    /// Put `text` in the composer without sending it.
    pub fn prefill(&mut self, text: impl Into<String>, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.into();
        let end = text.len();
        self.input.update(cx, |s, cx| {
            s.set_value(text, window, cx);
            s.set_selected_range(end..end, cx);
        });
        cx.notify();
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
        self.begin_with(kind, project, conversation, None, None, window, cx);
    }

    /// Start a session, optionally inside `worktree` and with an explicit model.
    pub fn begin_with(
        &mut self,
        kind: AgentKind,
        project: Project,
        conversation: Option<ConversationSummary>,
        worktree: Option<Worktree>,
        model: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_dictation(cx);
        self.shutdown();
        self.transcript = Transcript::default();
        self.worktree = worktree;
        self.session_baseline = None;
        self.prior_summary = conversation.as_ref().and_then(|c| c.summary.clone());
        self.refresh_worktree_stat();
        self.transcript.model = settings::resolve_session_model(kind, model.as_deref(), conversation.is_some());
        self.conv_gen = self.conv_gen.wrapping_add(1);
        self.pending_delta.clear();
        self.coalesce = None;
        self.sync_timer(cx);
        self.expanded.clear();
        self.tool_output_show_all.clear();
        self.user_edit = None;
        self.pending_edit = None;
        self.copied_user = None;
        let conv_gen = self.conv_gen;
        self.message_facts.borrow_mut().clear();
        self.transcript_view.update(cx, |t, cx| t.reset_conversation(conv_gen, cx));
        self.kind = Some(kind);
        self.project = Some(project.clone());
        self.conv_id = conversation.as_ref().map(|c| c.id.clone());
        self.last_activity_ms = conversation.as_ref().map(|c| c.updated_at_ms);
        self.completions = crate::usage::fake_enabled().then(|| fake_completions(kind));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let cwd = self.session_cwd().unwrap_or_else(|| project.path.clone());
        self.local_completions = slash::discover_local_commands(kind, home.as_deref(), Some(&cwd));
        self.scan_project_files(cwd.clone(), cx);
        self.pending_images.clear();
        self.models = default_models(kind);
        self.overlay = ComposerOverlay::Closed;
        self.expanded_groups.clear();
        self.approval_expanded = false;
        self.deny_note = false;
        self.history_ready = conversation.is_none();
        self.menu_sel = 0;
        self.menu_dismissed = None;
        if conversation.is_some() {
            self.input.update(cx, |s, cx| s.set_placeholder(follow_up(), window, cx));
        } else {
            self.name_model_in_placeholder(window, cx);
        }

        let mut config = SessionConfig::new(cwd);
        config.resume = conversation.as_ref().map(|c| c.id.clone());
        config.permission = self.permission;
        config.effort = self.explicit_effort();
        config.model = self.transcript.model.clone();
        match session::start_backend(kind, config) {
            Ok(handle) => {
                self.transcript.status = Status::Starting;
                self.sync_timer(cx);
                self.commands = Some(handle.commands);
                let mut events = handle.events;
                self.pump = Some(cx.spawn(async move |this, cx| {
                    while let Some(event) = events.recv().await {
                        if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                            break;
                        }
                    }
                }));
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(Duration::from_millis(1800)).await;
                    this.update(cx, |this, cx| {
                        if this.transcript.status == Status::Starting {
                            this.transcript.status = Status::Idle;
                            this.sync_timer(cx);
                            cx.notify();
                        }
                    })
                    .ok();
                })
                .detach();
            }
            Err(e) => {
                self.transcript.apply(AgentEvent::Error { message: tr!("Impossible de démarrer {kind} : {e:#}", "Could not start {kind}: {e:#}") });
                self.sync_transcript_view(cx);
            }
        }

        if let Some(conv) = conversation {
            let conv_id = conv.id.clone();
            let load = cx.background_spawn(async move {
                let entries = crate::data::transcript(&conv);
                let bash = crate::data::load_bash_runs(&conv_id);
                (entries, bash)
            });
            cx.spawn(async move |this, cx| {
                let (entries, bash) = load.await;
                this.update(cx, |this, cx| this.prepend_history(entries, bash, cx)).ok();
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

    pub(crate) fn prepend_history(&mut self, entries: Vec<TranscriptEntry>, bash: Vec<BashRun>, cx: &mut Context<Self>) {
        let before = self.transcript.items.len();
        self.transcript.prepend_history_with_bash(entries, bash);
        let added = self.transcript.items.len().saturating_sub(before);
        if added > 0 && !self.checkpoints.is_empty() {
            self.checkpoints = self.checkpoints.drain().map(|(ix, ckpt)| (ix + added, ckpt)).collect();
        }
        self.history_ready = true;
        if added > 0 {
            self.user_edit = None;
            self.pending_edit = None;
        }
        self.persist_bash();
        self.sync_transcript_view(cx);
        self.transcript_view.update(cx, |t, _| t.follow_tail());
        cx.notify();
    }

    /// Push the current transcript into the virtualized view without leasing
    /// `ChatPane` a second time. The snapshot is borrowed from `self`.
    /// The status line follows the same data, so it is refreshed here and never apart.
    pub(crate) fn sync_transcript_view(&mut self, cx: &mut Context<Self>) {
        self.sync_timer(cx);
        let conv_gen = self.conv_gen;
        let snapshot = crate::transcript::TranscriptSnapshot::from_transcript(&self.transcript, conv_gen);
        self.transcript_view.update(cx, |t, cx| t.sync_from_pane(snapshot, cx));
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
        self.sync_transcript_view(cx);
        if stick {
            self.transcript_view.update(cx, |t, _| t.follow_tail());
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn feed_event(&mut self, event: AgentEvent, cx: &mut Context<Self>) {
        self.on_event(event, cx);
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
            AgentEvent::AvailableModels { models } => {
                self.models = match self.kind {
                    Some(kind) => with_builtin_models(kind, models.clone()),
                    None => models.clone(),
                };
            }
            AgentEvent::ModelChanged { model, effort } => {
                self.transcript.model = Some(model.clone());
                if let Some(e) = effort {
                    self.effort = e.clone();
                }
            }
            AgentEvent::ToolResult { .. } => {
                self.refresh_worktree_stat();
                cx.emit(PaneEvent::GitDirty);
            }
            AgentEvent::TurnCompleted { .. } => {
                self.refresh_worktree_stat();
                cx.emit(PaneEvent::GitDirty);
                cx.emit(PaneEvent::TurnCompleted);
            }
            _ => {}
        }
        if matches!(event, AgentEvent::AssistantMessage { .. } | AgentEvent::TurnCompleted { .. }) {
            self.last_activity_ms = Some(crate::usage::now_ms());
        }
        match &event {
            AgentEvent::TurnStarted => cx.emit(PaneEvent::TurnBegan),
            AgentEvent::TurnCompleted { is_error, .. } => cx.emit(PaneEvent::TurnFinished { is_error: *is_error }),
            AgentEvent::ApprovalRequested(req) => cx.emit(PaneEvent::ApprovalNeeded { tool: req.tool.clone() }),
            AgentEvent::Error { .. } | AgentEvent::Exited { .. } => cx.emit(PaneEvent::SessionFailed),
            _ => {}
        }
        let stick = self.near_bottom(cx);
        let activity = matches!(event, AgentEvent::SessionStarted { .. } | AgentEvent::TurnCompleted { .. });
        // In a new chat the composer already shows the choice; a notice would end its centered layout.
        if let AgentEvent::ModelChanged { model, effort } = &event
            && !self.is_fresh_chat()
        {
            let effort = effort.clone().unwrap_or_else(|| self.effort.clone());
            let kind = self.kind.map(theme::agent_name).unwrap_or("Agent");
            self.transcript.items.push(Item::SystemNotice(tr!("Passage à {kind} · {} ({})", "Switched to {kind} · {} ({})",
                short_model(model),
                effort
            )));
        }
        let started = matches!(event, AgentEvent::SessionStarted { .. });
        self.transcript.apply(event);
        if started {
            self.persist_bash();
        }
        self.sync_transcript_view(cx);
        if stick {
            self.transcript_view.update(cx, |t, _| t.follow_tail());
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
        self.stop_dictation(cx);
        if self.user_edit.is_some() {
            self.cancel_user_edit(window, cx);
        }
        let text = self.input.read(cx).value().to_string();
        match bash::parse_composer(&text) {
            ComposerLine::Empty if !self.pending_images.is_empty() => self.send_with_images(String::new(), window, cx),
            ComposerLine::Empty => {}
            ComposerLine::Bash { command } => {
                if self.project.is_none() {
                    return;
                }
                self.input.update(cx, |s, cx| {
                    s.set_value("", window, cx);
                    s.set_placeholder(follow_up(), window, cx);
                });
                if !command.is_empty() {
                    self.start_bash(command, cx);
                } else {
                    cx.notify();
                }
            }
            ComposerLine::Agent(mut text) => {
                let Some(kind) = self.kind else { return };
                if text.trim().is_empty() {
                    if !self.pending_images.is_empty() {
                        self.send_with_images(String::new(), window, cx);
                    }
                    return;
                }
                // AgentDeck commands and TUI-only ones never reach the CLI, attached images or not.
                match slash::parse_slash_command(&text, kind) {
                    SlashRoute::Native(NativeCommand::Plan(Some(prompt))) => {
                        // Like any message: wait for the current turn, keep the draft.
                        if self.is_busy() {
                            return;
                        }
                        self.run_native(NativeCommand::Plan(None), kind, window, cx);
                        text = prompt;
                    }
                    SlashRoute::Native(cmd) => {
                        self.clear_input(window, cx);
                        self.run_native(cmd, kind, window, cx);
                        return;
                    }
                    SlashRoute::UnsupportedInteractive { hint, .. } => {
                        self.clear_input(window, cx);
                        self.push_notice(hint, cx);
                        return;
                    }
                    SlashRoute::ForwardToCli | SlashRoute::NotSlash => {}
                }
                if !self.pending_images.is_empty() {
                    self.send_with_images(text, window, cx);
                    return;
                }
                if self.is_busy() {
                    return;
                }
                self.clear_input(window, cx);
                self.send_command(Command::SendMessage(text.clone()));
                self.record_user_turn(text, cx);
                cx.emit(PaneEvent::TurnBegan);
                cx.notify();
            }
        }
    }

    /// Send `text` with the dropped images (consumes them).
    fn send_with_images(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind.is_none() || self.is_busy() || self.pending_images.is_empty() {
            return;
        }
        self.clear_input(window, cx);
        let images = std::mem::take(&mut self.pending_images);
        let label = images_label(&text, &images);
        self.send_command(Command::SendMessageWithImages { text, images });
        self.record_user_turn(label, cx);
        cx.emit(PaneEvent::TurnBegan);
        cx.notify();
    }

    /// Keep the dropped files that are supported images (deduplicated).
    fn handle_external_drop(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        self.add_image_paths(paths.paths(), cx);
    }

    /// A new conversation with nothing in it yet: the composer sits centered.
    fn is_fresh_chat(&self) -> bool {
        self.kind.is_some() && self.history_ready && self.transcript.items.is_empty() && !self.is_busy()
    }

    /// "+" in the composer: pick images to attach.
    fn pick_images(&mut self, cx: &mut Context<Self>) {
        if self.kind.is_none() {
            return;
        }
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some(t("Joindre", "Attach").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |this, cx| this.add_image_paths(&paths, cx)).ok();
            }
        })
        .detach();
    }

    fn add_image_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if self.kind.is_none() {
            return;
        }
        let mut added = false;
        for path in paths {
            let Some(media_type) = image_media_type(path) else { continue };
            if self.pending_images.iter().any(|i| i.path == *path) {
                continue;
            }
            self.pending_images.push(ImageAttachment { path: path.clone(), media_type: media_type.to_string() });
            added = true;
        }
        if added {
            cx.notify();
        }
    }

    fn remove_pending_image(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.pending_images.len() {
            self.pending_images.remove(ix);
            cx.notify();
        }
    }

    /// Index the project's files for `@` mentions without blocking the UI.
    fn scan_project_files(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        if self.project_files_root.as_ref() == Some(&root) {
            return;
        }
        self.project_files.clear();
        self.project_files_root = Some(root.clone());
        let scan_root = root.clone();
        let task = cx.background_spawn(async move { completion::scan_project_files(&scan_root, completion::MAX_PROJECT_FILES) });
        self._files_scan = Some(cx.spawn(async move |this, cx| {
            let files = task.await;
            this.update(cx, |this, cx| {
                if this.project_files_root.as_ref() == Some(&root) {
                    this.project_files = files.into_iter().map(completion::file_item).collect();
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    #[cfg(test)]
    pub(crate) fn input_placeholder(&self, cx: &App) -> String {
        self.input.read(cx).presentation().placeholder().to_string()
    }

    /// Set again what the inputs were given when they were made or last used.
    pub(crate) fn follow_language(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_input.update(cx, |s, cx| s.set_placeholder(t("Modifier le message…", "Edit message…"), window, cx));
        self.model_search.update(cx, |s, cx| s.set_placeholder(t("Rechercher un modèle", "Search models"), window, cx));
        if self.kind.is_some() {
            if self.is_fresh_chat() {
                self.name_model_in_placeholder(window, cx);
            } else {
                self.input.update(cx, |s, cx| s.set_placeholder(follow_up(), window, cx));
            }
        }
        // The live activity line holds its words.
        self.sync_timer(cx);
        self.remeasure_transcript(cx);
        cx.notify();
    }

    fn clear_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.set_placeholder(follow_up(), window, cx);
        });
    }

    fn record_user_turn(&mut self, text: String, cx: &mut Context<Self>) {
        let ckpt = self.session_cwd().and_then(|cwd| crate::checkpoint::capture(&cwd));
        self.transcript.push_user(text);
        if self.session_baseline.is_none() {
            self.session_baseline = ckpt.clone();
        }
        if let Some(ckpt) = ckpt {
            let ix = self.transcript.items.len().saturating_sub(1);
            self.checkpoints.insert(ix, ckpt);
            const KEEP: usize = 12;
            if self.checkpoints.len() > KEEP {
                if let Some(oldest) = self.checkpoints.keys().copied().min() {
                    self.checkpoints.remove(&oldest);
                }
            }
        }
        self.last_activity_ms = Some(crate::usage::now_ms());
        self.sync_timer(cx);
        self.sync_transcript_view(cx);
        self.transcript_view.update(cx, |t, _| t.follow_tail());
        if let Some(p) = &self.project {
            cx.emit(PaneEvent::Activity(p.path.display().to_string()));
        }
        cx.emit(PaneEvent::UserTurn);
    }

    pub fn has_checkpoint(&self, ix: usize) -> bool {
        self.checkpoints.contains_key(&ix)
    }

    /// Restore the working tree to the snapshot taken before this user turn.
    pub fn rewind_turn(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(cwd) = self.session_cwd() else { return };
        let Some(ckpt) = self.checkpoints.get(&ix).cloned() else { return };
        match crate::checkpoint::restore(&cwd, &ckpt) {
            Ok(()) => {
                self.push_notice(t("Fichiers restaurés à leur état d'avant ce tour.", "Files restored to how they were before this turn.").into(), cx);
                cx.emit(PaneEvent::GitDirty);
            }
            Err(err) => self.push_notice(tr!("Restauration échouée : {err}", "Restore failed: {err}"), cx),
        }
    }

    fn remeasure_transcript(&mut self, cx: &mut Context<Self>) {
        self.transcript_view.update(cx, |t, cx| t.remeasure(cx));
    }

    /// Copy the exact stored text of a sent user message and flash confirmation.
    pub(crate) fn copy_user_message(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(text) = crate::user_message::copy_text(&self.transcript.items, ix) else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        self.copied_user = Some(ix);
        self.copy_flash_gen = self.copy_flash_gen.wrapping_add(1);
        let flash_gen = self.copy_flash_gen;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(1600)).await;
            this.update(cx, |this, cx| {
                if this.copy_flash_gen == flash_gen {
                    this.copied_user = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Open the inline editor on a sent user message, prefilled with the exact text.
    pub(crate) fn begin_user_edit(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = crate::user_message::UserEdit::begin(&self.transcript.items, ix) else { return };
        let draft = edit.original.clone();
        let end = draft.len();
        self.pending_edit = None;
        self.user_edit = Some(edit);
        self.edit_input.update(cx, |s, cx| {
            s.set_value(draft, window, cx);
            s.set_selected_range(end..end, cx);
            s.focus(window, cx);
        });
        self.remeasure_transcript(cx);
        cx.notify();
    }

    /// Leave edit mode. The original user message stays untouched.
    pub(crate) fn cancel_user_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.user_edit.is_none() && self.pending_edit.is_none() {
            return;
        }
        if let Some(edit) = self.user_edit.take() {
            let _original = edit.cancel();
        }
        self.pending_edit = None;
        self.edit_input.update(cx, |s, cx| s.set_value("", window, cx));
        self.focus_input(window, cx);
        self.remeasure_transcript(cx);
        cx.notify();
    }

    /// Submit the inline editor. Empty drafts stay in edit mode.
    pub(crate) fn submit_user_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut edit) = self.user_edit.clone() else { return };
        edit.set_draft(self.edit_input.read(cx).value().to_string());
        if crate::user_message::prepare_submit(&self.transcript.items, &edit).is_none() {
            self.user_edit = Some(edit);
            cx.notify();
            return;
        }
        if self.is_busy() {
            self.pending_edit = Some(edit);
            self.interrupt(cx);
            cx.notify();
            return;
        }
        self.apply_user_edit(edit, window, cx);
    }

    fn apply_user_edit(&mut self, edit: crate::user_message::UserEdit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(prepared) = crate::user_message::prepare_submit(&self.transcript.items, &edit) else {
            self.user_edit = Some(edit);
            cx.notify();
            return;
        };
        let restore_err = if self.has_checkpoint(prepared.ix) {
            match (self.session_cwd(), self.checkpoints.get(&prepared.ix).cloned()) {
                (Some(cwd), Some(ckpt)) => match crate::checkpoint::restore(&cwd, &ckpt) {
                    Ok(()) => {
                        cx.emit(PaneEvent::GitDirty);
                        None
                    }
                    Err(err) => Some(err),
                },
                _ => None,
            }
        } else {
            None
        };
        crate::user_message::drop_checkpoints_from(&mut self.checkpoints, prepared.ix);
        self.transcript.truncate_from(prepared.ix);
        self.message_facts.borrow_mut().retain(|k, _| k.1 < prepared.ix);
        self.expanded.retain(|i| *i < prepared.ix);
        self.expanded_groups.retain(|i| *i < prepared.ix);
        self.tool_output_show_all.retain(|i| *i < prepared.ix);
        self.user_edit = None;
        self.pending_edit = None;
        self.copied_user = None;
        self.edit_input.update(cx, |s, cx| s.set_value("", window, cx));
        if let Some(err) = restore_err {
            self.transcript.items.push(Item::SystemNotice(tr!("Impossible de restaurer les fichiers avant la modification : {err}", "Could not restore the files before the edit: {err}"
            )));
        }
        self.send_command(prepared.command);
        self.record_user_turn(prepared.prompt, cx);
        cx.emit(PaneEvent::TurnBegan);
        self.focus_input(window, cx);
        cx.notify();
    }

    /// Put `text` in the visible composer. The user still has to press Send.
    pub fn prefill_composer(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.input.read(cx).value().to_string();
        let next = crate::verify::append_prefill(&current, &text);
        let end = next.len();
        self.input.update(cx, |s, cx| {
            s.set_value(next, window, cx);
            s.set_selected_range(end..end, cx);
        });
        self.focus_input(window, cx);
        cx.notify();
    }

    /// Centered notice in this pane's transcript.
    pub fn push_notice(&mut self, text: String, cx: &mut Context<Self>) {
        self.transcript.items.push(Item::SystemNotice(text));
        self.sync_transcript_view(cx);
        self.transcript_view.update(cx, |t, _| t.follow_tail());
        cx.notify();
    }

    fn run_native(&mut self, cmd: NativeCommand, kind: AgentKind, window: &mut Window, cx: &mut Context<Self>) {
        match cmd {
            NativeCommand::Login => cx.emit(PaneEvent::Login(kind)),
            NativeCommand::Logout => cx.emit(PaneEvent::Logout(kind)),
            NativeCommand::Usage => cx.emit(PaneEvent::ShowUsage(kind)),
            NativeCommand::Status => {
                let text = self.status_text(kind, cx);
                self.push_notice(text, cx);
            }
            NativeCommand::NewChat => {
                if let Some(project) = self.project.clone() {
                    self.begin(kind, project, None, window, cx);
                }
            }
            NativeCommand::Model(None) => self.open_model_popover(window, cx),
            NativeCommand::Model(Some(name)) => match self.find_model(&name) {
                Some(id) => self.pick_model(id, window, cx),
                None => {
                    let list = self.models.iter().map(|m| m.id.clone()).collect::<Vec<_>>().join(", ");
                    self.push_notice(tr!("Modèle « {name} » inconnu. Disponibles : {list}", "Unknown model “{name}”. Available: {list}"), cx);
                }
            },
            NativeCommand::Permissions(None) => {
                self.overlay = ComposerOverlay::Permission;
                cx.notify();
            }
            NativeCommand::Permissions(Some(arg)) => match slash::permission_arg(&arg) {
                Some(level) => {
                    self.set_permission(level, cx);
                    self.push_notice(tr!("Permission : {}", "Permission: {}", composer_menu::permission_choice(level).label), cx);
                }
                None => self.push_notice(tr!("Mode « {arg} » inconnu. Choix : ask, auto-edit, plan, allow-all", "Unknown mode “{arg}”. Options: ask, auto-edit, plan, allow-all"), cx),
            },
            NativeCommand::Plan(_) => {
                self.set_permission(PermissionLevel::Plan, cx);
                self.push_notice(t("Permission : Plan", "Permission: Plan").into(), cx);
            }
            NativeCommand::AllowAll | NativeCommand::AutoEdit => {
                let level = if cmd == NativeCommand::AllowAll { PermissionLevel::AllowAll } else { PermissionLevel::AcceptEdits };
                self.set_permission(level, cx);
                self.push_notice(tr!("Permission : {}", "Permission: {}", composer_menu::permission_choice(level).label), cx);
            }
            NativeCommand::Settings => cx.emit(PaneEvent::OpenSettings),
            NativeCommand::Diff => cx.emit(PaneEvent::ToggleChanges),
            NativeCommand::Help => {
                let text = slash::help_text(kind, self.completions.as_deref(), &self.local_completions);
                self.push_notice(text, cx);
            }
        }
    }

    /// Model id matching what the user typed after `/model` (id, display name or short name).
    fn find_model(&self, name: &str) -> Option<String> {
        let q = name.trim().to_lowercase();
        let exact = self.models.iter().find(|m| {
            m.id.to_lowercase() == q || m.display_name.to_lowercase() == q || short_model(&m.id).to_lowercase() == q
        });
        exact
            .or_else(|| self.models.iter().find(|m| m.id.to_lowercase().contains(&q) || m.display_name.to_lowercase().contains(&q)))
            .map(|m| m.id.clone())
    }

    /// `/status` line: provider, auth, model / effort, permission, session, folder.
    fn status_text(&self, kind: AgentKind, cx: &App) -> String {
        let u = self.usage.read(cx).get(kind);
        let auth = match u.unavailable_kind() {
            _ if u.snapshot.is_some() => t("connecté", "signed in"),
            Some(UnavailableKind::NotLoggedIn) => t("non connecté (/login)", "not signed in (/login)"),
            Some(UnavailableKind::BinaryNotFound) => t("CLI introuvable", "CLI not found"),
            _ if u.loading => t("vérification…", "checking…"),
            _ => t("statut inconnu", "status unknown"),
        };
        let model = self.transcript.model.as_deref().map(short_model).unwrap_or_else(|| t("défaut", "default").into());
        let session = self.session_id().unwrap_or_else(|| "—".into());
        let folder = self.project.as_ref().map(|p| p.path.display().to_string()).unwrap_or_else(|| "—".into());
        tr!("{} · {auth} · modèle {model} ({}) · permission {} · session {session} · {folder}", "{} · {auth} · model {model} ({}) · permission {} · session {session} · {folder}",
            theme::agent_name(kind),
            if self.effort.is_empty() { t("effort défaut", "default effort") } else { &self.effort },
            composer_menu::permission_choice(self.permission).label
        )
    }

    /// The pane failed on auth (or never got its session info): worth restarting after a login.
    pub fn needs_restart_after_login(&self, kind: AgentKind) -> bool {
        self.kind == Some(kind) && !self.is_busy() && (self.has_auth_error() || self.completions.is_none())
    }

    fn has_auth_error(&self) -> bool {
        self.transcript
            .items
            .iter()
            .any(|i| matches!(i, Item::Error(e) if crate::usage::classify_usage_error(e) == UnavailableKind::NotLoggedIn))
    }

    /// Restart the session so `initialize` (models, commands) runs with the new login. A
    /// conversation that failed on auth restarts fresh; a healthy one is resumed.
    pub fn restart_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(kind), Some(project)) = (self.kind, self.project.clone()) else { return };
        let has_user = self.transcript.items.iter().any(|i| matches!(i, Item::User(_)));
        let conv = (has_user && !self.has_auth_error()).then(|| self.conversation_record()).flatten();
        let wt = self.worktree.clone();
        let model = self.transcript.model.clone();
        self.begin_with(kind, project, conv, wt, model, window, cx);
    }

    /// Debug hook (AGENTDECK_AUTOSEND): send a message without the UI.
    pub fn autosend(&mut self, text: String, cx: &mut Context<Self>) {
        match bash::parse_composer(&text) {
            ComposerLine::Empty => {}
            ComposerLine::Bash { command } => {
                if !command.is_empty() {
                    self.start_bash(command, cx);
                }
            }
            ComposerLine::Agent(text) => {
                self.send_command(Command::SendMessage(text.clone()));
                self.record_user_turn(text, cx);
                cx.emit(PaneEvent::TurnBegan);
                cx.notify();
            }
        }
    }

    fn start_bash(&mut self, command: String, cx: &mut Context<Self>) {
        let Some(project) = self.project.clone() else { return };
        self.bash_seq = self.bash_seq.wrapping_add(1);
        let id = format!("bash-{}-{}", crate::usage::now_ms(), self.bash_seq);
        let run = BashRun {
            id: id.clone(),
            command: command.clone(),
            stdout: String::new(),
            stderr: String::new(),
            started_at_ms: crate::usage::now_ms(),
            duration_ms: 0,
            status: BashStatus::Running,
            after_cli_items: 0,
        };
        self.transcript.push_bash(run);
        let cwd = self.session_cwd().unwrap_or(project.path);
        let (control, mut rx) = bash::spawn(id.clone(), cwd, command);
        self.bash_handles.insert(id, control);
        self.sync_bash_ticker(cx);
        self.bash_tasks.push(cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                if this.update(cx, |this, cx| this.on_bash_event(event, cx)).is_err() {
                    break;
                }
            }
        }));
        self.last_activity_ms = Some(crate::usage::now_ms());
        self.sync_transcript_view(cx);
        self.transcript_view.update(cx, |t, _| t.follow_tail());
        if let Some(p) = &self.project {
            cx.emit(PaneEvent::Activity(p.path.display().to_string()));
        }
        cx.notify();
    }

    fn on_bash_event(&mut self, event: BashEvent, cx: &mut Context<Self>) {
        let stick = self.near_bottom(cx);
        match event {
            BashEvent::Stdout { id, chunk } => {
                if let Some(run) = self.transcript.bash_mut(&id) {
                    run.stdout.push_str(&chunk);
                }
            }
            BashEvent::Stderr { id, chunk } => {
                if let Some(run) = self.transcript.bash_mut(&id) {
                    run.stderr.push_str(&chunk);
                }
            }
            BashEvent::Finished { id, status, duration_ms } => {
                if let Some(run) = self.transcript.bash_mut(&id) {
                    run.status = status;
                    run.duration_ms = duration_ms;
                }
                self.bash_handles.remove(&id);
                self.persist_bash();
                self.sync_bash_ticker(cx);
            }
        }
        self.sync_transcript_view(cx);
        if stick {
            self.transcript_view.update(cx, |t, _| t.follow_tail());
        }
        cx.notify();
    }

    fn persist_bash(&mut self) {
        if !self.history_ready {
            return;
        }
        crate::session::recompute_after_cli_items(&mut self.transcript.items);
        let Some(id) = self.session_id() else { return };
        let runs = self.transcript.finished_bash_runs();
        crate::data::save_bash_runs(&id, &runs);
    }

    fn sync_bash_ticker(&mut self, cx: &mut Context<Self>) {
        let running = self.transcript.items.iter().any(|i| matches!(i, Item::Bash(run) if run.status == BashStatus::Running));
        if !running {
            self.bash_ticker = None;
            return;
        }
        if self.bash_ticker.is_some() {
            return;
        }
        self.bash_ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let keep = this
                    .update(cx, |pane, cx| {
                        let running = pane
                            .transcript
                            .items
                            .iter()
                            .any(|i| matches!(i, Item::Bash(run) if run.status == BashStatus::Running));
                        if running {
                            cx.notify();
                        }
                        running
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        }));
    }

    pub(crate) fn stop_bash(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(handle) = self.bash_handles.get(id) {
            handle.stop();
        }
        cx.notify();
    }

    pub(crate) fn copy_bash(&self, id: &str, cx: &mut Context<Self>) {
        if let Some(run) = self.transcript.bash(id) {
            cx.write_to_clipboard(ClipboardItem::new_string(bash::run_output(run)));
        }
    }

    pub(crate) fn rerun_bash(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(command) = self.transcript.bash(id).map(|r| r.command.clone()) else { return };
        self.start_bash(command, cx);
    }

    pub(crate) fn send_bash_to_agent(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.transcript.bash(id) else { return };
        let draft = bash::agent_draft(run);
        let end = draft.len();
        self.input.update(cx, |s, cx| {
            s.set_value(draft, window, cx);
            s.set_selected_range(end..end, cx);
        });
        self.focus_input(window, cx);
        cx.notify();
    }

    /// Drive the isolated live-activity row; ChatPane itself is not ticked.
    fn sync_timer(&mut self, cx: &mut Context<Self>) {
        if self.transcript.status != Status::Working && self.transcript.status != Status::WaitingApproval {
            self._ticker = None;
        }
        let status = self.transcript.status;
        let activity = crate::activity::activity_for(&self.transcript);
        let avatar_key = self
            .project
            .as_ref()
            .map(|p| crate::avatar::project_avatar_key(&p.path.to_string_lossy(), &p.name))
            .unwrap_or_else(|| "agentdeck".into());
        self.working.update(cx, |w, cx| w.sync(status, activity, avatar_key, cx));
    }

    pub(crate) fn approve(&mut self, request_id: String, decision: ApprovalDecision, cx: &mut Context<Self>) {
        let allowed = !matches!(decision, ApprovalDecision::Deny { .. });
        self.transcript.resolve_approval(&request_id, allowed);
        self.send_command(Command::Approve { request_id, decision });
        self.sync_transcript_view(cx);
        cx.notify();
    }

    pub(crate) fn interrupt(&mut self, cx: &mut Context<Self>) {
        self.send_command(Command::Interrupt);
        self.transcript.cancel_running_subagents();
        self.sync_timer(cx);
        cx.notify();
    }

    /// End the session (sends `Shutdown`) and go back to the empty state.
    pub fn close_session(&mut self, cx: &mut Context<Self>) {
        self.shutdown();
        self.kind = None;
        self.project = None;
        self.worktree = None;
        self.worktree_stat = DiffStat::default();
        self.session_baseline = None;
        self.prior_summary = None;
        self.conv_id = None;
        self.last_activity_ms = None;
        self.completions = None;
        self.pending_images.clear();
        self.user_edit = None;
        self.pending_edit = None;
        self.copied_user = None;
        self.transcript = Transcript::default();
        self.conv_gen = self.conv_gen.wrapping_add(1);
        let conv_gen = self.conv_gen;
        self.message_facts.borrow_mut().clear();
        self.transcript_view.update(cx, |t, cx| t.reset_conversation(conv_gen, cx));
        self.sync_timer(cx);
        cx.notify();
    }

    pub fn shutdown(&mut self) {
        self.dictation_live = None;
        self.dictation_pump = None;
        self.dictation_gen = self.dictation_gen.wrapping_add(1);
        self.dictation = Dictation::Idle;
        if let Some(tx) = self.commands.take() {
            let _ = tx.send(Command::Shutdown);
        }
        self.pump = None;
        for handle in self.bash_handles.values() {
            handle.stop();
        }
        self.bash_handles.clear();
        self.bash_tasks.clear();
        self.bash_ticker = None;
    }

    fn toggle_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match dictation::click(self.dictation.clone()) {
            Dictation::Starting => self.start_dictation(window, cx),
            _ => self.stop_dictation(cx),
        }
    }

    fn start_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dictation_prefix = self.input.read(cx).value().to_string();
        self.dictation = Dictation::Starting;
        self.dictation_gen = self.dictation_gen.wrapping_add(1);
        let session = self.dictation_gen;
        cx.notify();

        let (tx, mut rx) = unbounded_channel::<LiveUpdate>();
        self.dictation_pump = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(update) = rx.recv().await {
                if this
                    .update_in(cx, |pane, window, cx| pane.apply_dictation_update(session, update, window, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));

        let auth = cx.background_spawn(async move { dictation::authorize() });
        cx.spawn_in(window, async move |this, cx| {
            let result = auth.await;
            this.update_in(cx, |pane, _, cx| pane.finish_dictation_auth(session, result, tx, cx))
                .ok();
        })
        .detach();
    }

    fn finish_dictation_auth(
        &mut self,
        session: u64,
        result: Result<(), String>,
        tx: UnboundedSender<LiveUpdate>,
        cx: &mut Context<Self>,
    ) {
        if session != self.dictation_gen || !matches!(self.dictation, Dictation::Starting) {
            return;
        }
        match result {
            Err(message) => {
                self.dictation_live = None;
                self.dictation_pump = None;
                self.dictation = Dictation::Blocked { message };
                cx.notify();
            }
            Ok(()) => match dictation::start_live(tx) {
                Ok(live) => {
                    self.dictation_live = Some(live);
                    self.dictation = Dictation::Listening;
                    cx.notify();
                }
                Err(message) => {
                    self.dictation_live = None;
                    self.dictation_pump = None;
                    self.dictation = Dictation::Blocked { message };
                    cx.notify();
                }
            },
        }
    }

    fn apply_dictation_update(
        &mut self,
        session: u64,
        update: LiveUpdate,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if session != self.dictation_gen {
            return;
        }
        if !matches!(self.dictation, Dictation::Starting | Dictation::Listening) {
            return;
        }
        match dictation::spoken_update(&update.transcript) {
            Err(message) => {
                self.dictation_live = None;
                self.dictation_pump = None;
                self.dictation_gen = self.dictation_gen.wrapping_add(1);
                self.dictation = Dictation::Blocked { message };
                cx.notify();
            }
            Ok(spoken) => {
                let text = dictation::composed(&self.dictation_prefix, spoken);
                let end = text.len();
                self.input.update(cx, |s, cx| {
                    s.set_value(text, window, cx);
                    s.set_selected_range(end..end, cx);
                });
                cx.notify();
            }
        }
    }

    pub(crate) fn stop_dictation(&mut self, cx: &mut Context<Self>) {
        if matches!(self.dictation, Dictation::Idle) && self.dictation_live.is_none() && self.dictation_pump.is_none()
        {
            return;
        }
        self.dictation_live = None;
        self.dictation_pump = None;
        self.dictation_gen = self.dictation_gen.wrapping_add(1);
        if !matches!(self.dictation, Dictation::Blocked { .. }) {
            self.dictation = Dictation::Idle;
        }
        cx.notify();
    }

    // ---- autocomplete ----------------------------------------------------------------

    /// The popup to show right now, with the token it completes.
    fn menu(&self, window: &Window, cx: &App) -> Option<(Token, Popup)> {
        let kind = self.kind?;
        let input = self.input.read(cx);
        if !input.focus_handle(cx).is_focused(window) {
            return None;
        }
        let text = input.value();
        let token = completion::token_at(&text, input.cursor())?;
        if self.menu_dismissed.as_ref().is_some_and(|(s, q)| *s == token.start && *q == token.query) {
            return None;
        }
        let items = if token.trigger == '@' {
            // Files only; an empty list (scan still running) just shows "No match".
            let mut files = completion::filter(&self.project_files, &token);
            files.truncate(MAX_FILE_ROWS);
            files
        } else {
            // Natives and headless commands are listed at once, before the CLI answered.
            let all = slash::merge_completions(kind, self.completions.as_deref(), &self.local_completions);
            completion::filter(&all, &token)
        };
        let selected = self.menu_sel.min(items.len().saturating_sub(1));
        Some((token, Popup::Items { items, selected }))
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

    pub fn toggle_model_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind.is_none() {
            return;
        }
        match toggle_overlay(self.overlay, ComposerOverlay::Model) {
            ComposerOverlay::Model => self.open_model_popover(window, cx),
            next => {
                self.overlay = next;
                self.focus_input(window, cx);
                cx.notify();
            }
        }
    }

    fn open_model_popover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.overlay = ComposerOverlay::Model;
        self.model_tab = self.kind;
        self.model_search.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Models the menu lists: the tab's agent, narrowed by the search.
    fn listed_models(&self, cx: &App) -> Vec<ModelInfo> {
        let Some(tab) = self.model_tab.or(self.kind) else { return Vec::new() };
        let models = if Some(tab) == self.kind { self.models.clone() } else { offered_models(tab) };
        filter_models(models, &self.model_search.read(cx).value())
    }

    /// Enter in the search field takes the first match.
    fn confirm_model_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay == ComposerOverlay::Model
            && let Some(first) = self.listed_models(cx).into_iter().next()
        {
            self.pick_listed_model(first.id, window, cx);
        }
    }

    /// A row of the model menu. Another agent's model restarts the chat with that agent, which is
    /// only possible while the chat is still empty.
    fn pick_listed_model(&mut self, model: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.model_tab.or(self.kind) else { return };
        if Some(tab) == self.kind {
            self.pick_model(model, window, cx);
            return;
        }
        let Some(project) = self.project.clone().filter(|_| self.is_fresh_chat()) else { return };
        let images = std::mem::take(&mut self.pending_images);
        let worktree = self.worktree.clone();
        // The two agents do not share their effort levels.
        self.effort.clear();
        self.begin_with(tab, project, None, worktree, Some(model).filter(|m| m != "default"), window, cx);
        self.pending_images = images;
    }

    /// "Demander à Opus 5.6…": the empty composer says who will answer.
    fn name_model_in_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(kind) = self.kind else { return };
        let name = self.model_name().unwrap_or_else(|| theme::agent_name(kind).to_string());
        let text = tr!("Demander à {name}…  ( / pour les commandes )", "Ask {name}…  ( / for commands )");
        self.input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
    }

    /// Display name of the session's model, once known.
    fn model_name(&self) -> Option<String> {
        let id = self.transcript.model.as_deref().filter(|m| !m.is_empty())?;
        Some(match self.models.iter().find(|m| m.id == id) {
            Some(m) => m.display_name.clone(),
            None => readable_model(id),
        })
    }

    pub fn toggle_permission_popover(&mut self, cx: &mut Context<Self>) {
        self.overlay = toggle_overlay(self.overlay, ComposerOverlay::Permission);
        cx.notify();
    }

    pub fn close_overlay_from_pointer(&mut self, cx: &mut Context<Self>) {
        let next = overlay_after_outside_click(self.overlay);
        if next != self.overlay {
            self.overlay = next;
            cx.notify();
        }
    }

    pub fn set_permission(&mut self, level: PermissionLevel, cx: &mut Context<Self>) {
        let (level, overlay) = choose_permission(level);
        // Pending approvals the new level already covers are answered first, so the backend
        // never sees them twice.
        let covered: Vec<String> = self
            .transcript
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Approval { request_id, tool, state: ApprovalState::Pending, .. }
                    if approval_covered(level, tool) =>
                {
                    Some(request_id.clone())
                }
                _ => None,
            })
            .collect();
        for id in covered {
            self.approve(id, ApprovalDecision::Allow, cx);
        }
        self.permission = level;
        self.overlay = overlay;
        self.send_command(Command::SetPermission { permission: self.permission });
        cx.notify();
    }

    pub fn cycle_effort(&mut self, cx: &mut Context<Self>) {
        let efforts = self.current_efforts();
        if efforts.is_empty() {
            return;
        }
        let ix = efforts.iter().position(|e| e == &self.effort).unwrap_or(0);
        self.effort = efforts[(ix + 1) % efforts.len()].clone();
        self.apply_model(cx);
    }

    pub fn cycle_permission(&mut self, cx: &mut Context<Self>) {
        if !shift_tab_cycles(self.overlay) {
            return;
        }
        self.permission = next_permission(self.permission);
        self.send_command(Command::SetPermission { permission: self.permission });
        cx.notify();
    }

    /// Effort the user picked in this pane; `None` leaves the CLI's own setting.
    fn explicit_effort(&self) -> Option<String> {
        (!self.effort.is_empty()).then(|| self.effort.clone())
    }

    fn current_efforts(&self) -> Vec<String> {
        let id = self.transcript.model.clone().unwrap_or_default();
        self.models
            .iter()
            .find(|m| m.id == id || short_model(&m.id) == short_model(&id))
            .map(|m| m.efforts.clone())
            .filter(|e| !e.is_empty())
            .unwrap_or_else(|| match self.kind {
                Some(AgentKind::Codex) => vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                _ => vec!["low".into(), "medium".into(), "high".into(), "max".into()],
            })
    }

    pub(crate) fn pick_model(&mut self, model: String, window: &mut Window, cx: &mut Context<Self>) {
        self.transcript.model = Some(model);
        self.overlay = ComposerOverlay::Closed;
        if self.is_fresh_chat() {
            self.name_model_in_placeholder(window, cx);
        }
        self.focus_input(window, cx);
        self.apply_model(cx);
    }

    fn apply_model(&mut self, cx: &mut Context<Self>) {
        if let Some(model) = self.transcript.model.clone() {
            self.send_command(Command::SetModel { model, effort: self.explicit_effort() });
        }
        cx.notify();
    }

    // ---- rendering -------------------------------------------------------------------

    /// Title chip (agent logo or spinner + conversation title) and the "…" menu. Used as the
    /// pane header when several panes are shown, and inside the top bar for a single pane.
    pub fn header(&self, cx: &mut Context<Self>) -> AnyElement {
        let status = self.transcript.status;
        let dim = self.multi && !self.focused;
        let lead: Option<AnyElement> = self.kind.map(|kind| match status {
            Status::Working => div()
                .flex_none()
                .size(px(12.))
                .child(Spinner::new().xsmall().color(theme::text_muted()))
                .into_any_element(),
            Status::Starting => ui::agent_logo(kind, 14.),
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

        let worktree_pill = self.worktree.as_ref().map(|wt| {
            let label = format!("{}  {}", wt.branch, self.worktree_stat.pill());
            div()
                .h_flex()
                .items_center()
                .gap_1()
                .child(
                    div()
                        .id(("wt-pill", self.index))
                        .h(px(22.))
                        .px_1p5()
                        .rounded(px(theme::RADIUS_CONTROL))
                        .bg(theme::bg_raised())
                        .border_1()
                        .border_color(theme::border_faint())
                        .text_size(px(theme::TEXT_TINY))
                        .font_family(theme::MONO)
                        .text_color(theme::text_muted())
                        .h_flex()
                        .items_center()
                        .child(label),
                )
                .child(
                    ui::pill_button(("wt-apply", self.index), false)
                        .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(PaneEvent::ApplyWorktree)))
                        .child(t("Appliquer", "Apply")),
                )
                .child(
                    ui::pill_button(("wt-clean", self.index), false)
                        .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(PaneEvent::CleanupWorktree)))
                        .child(t("Nettoyer", "Clean up")),
                )
        });

        let menu = has_session.then(|| {
            let this = cx.entity().downgrade();
            Button::new(("pane-menu", self.index))
                .ghost()
                .xsmall()
                .icon(icon("ellipsis"))
                .tooltip(t("Plus d'actions", "More actions"))
                .dropdown_menu(move |menu, _, _| {
                    let this = this.clone();
                    menu.item(PopupMenuItem::new(t("Terminer la session", "End session")).on_click(move |_, _, cx| {
                        this.update(cx, |p, cx| {
                            let conv = p.conversation_record();
                            p.close_session(cx);
                            cx.emit(PaneEvent::Close(conv));
                        })
                        .ok();
                    }))
                })
        });
        div()
            .h_flex()
            .items_center()
            .justify_between()
            .gap_2()
            .w_full()
            .child(div().h_flex().items_center().gap_2().min_w_0().child(chip).children(worktree_pill))
            .children(menu)
            .into_any_element()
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
                .h(px(36.))
                .px_4()
                .rounded(px(theme::RADIUS_CONTROL))
                .bg(theme::bg_card())
                .border_1()
                .border_color(theme::border())
                .text_color(theme::text())
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.isolate_next {
                                cx.emit(PaneEvent::StartIsolated(kind));
                            } else {
                                cx.emit(PaneEvent::Start(kind));
                            }
                        }))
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
                .child(t("Nouvelle conversation dans", "New chat in"))
                .child(div().text_color(theme::text()).child(p.name.clone())),
            None => div().text_size(px(15.)).text_color(theme::text_muted()).child(t("Ajoute un projet pour commencer", "Add a project to get started")),
        };
        let git_ok = project.as_ref().is_some_and(|p| worktree::in_git_folder(&p.path));
        let isolate = self.isolate_next;
        div().flex_1().min_h_0().v_flex().items_center().justify_center().gap_4().pb_10().child(line).child(
            div()
                .h_flex()
                .flex_wrap()
                .justify_center()
                .gap_2()
                .child(choice(AgentKind::Claude, cx))
                .child(choice(AgentKind::Codex, cx)),
        )
        .when(git_ok, |d| {
            d.child(
                div()
                    .id(("isolate-toggle", self.index))
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(if isolate { theme::text() } else { theme::text_muted() })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.isolate_next = !this.isolate_next;
                        cx.notify();
                    }))
                    .child(icon(if isolate { "check" } else { "git-branch" }).size_3p5())
                    .child(t("Démarrer dans une worktree isolée", "Start in an isolated worktree")),
            )
        })
        .when(enabled, |d| {
            d.child(
                div()
                    .h_flex()
                    .gap_2()
                    .child(
                        ui::pill_button(("empty-arena", self.index), false)
                            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(PaneEvent::OpenArena)))
                            .child("Arena"),
                    ),
            )
        })
    }

    fn render_approval_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pending: Vec<_> = self
            .transcript
            .items
            .iter()
            .filter_map(|i| match i {
                Item::Approval { request_id, tool, description, state: ApprovalState::Pending } => {
                    Some((request_id.clone(), tool.clone(), description.clone()))
                }
                _ => None,
            })
            .collect();
        let (request_id, tool, description) = pending.last()?.clone();
        let n = pending.len();
        let agent = self.kind.map(theme::agent_name).unwrap_or("Agent");
        let preview = if self.approval_expanded {
            description.clone()
        } else {
            description.lines().take(3).collect::<Vec<_>>().join("\n")
        };
        let (a, b, c) = (request_id.clone(), request_id.clone(), request_id);
        Some(
            div()
                .w_full()
                .flex_none()
                .h_flex()
                .justify_center()
                .px_4()
                .child(
                    div()
                        .v_flex()
                        .w_full()
                        .max_w(px(theme::CONTENT_MAX_W))
                        .gap_2()
                        .p_3()
                        .rounded(px(theme::RADIUS_CARD))
                        .bg(theme::bg_raised())
                        .border_1()
                        .border_color(theme::amber().opacity(0.45))
                        .shadow_md()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .child(icon("shield-alert").size_3p5().text_color(theme::amber()))
                                .child(tr!("{agent} demande à utiliser {tool}", "{agent} wants to use {tool}"))
                                .when(n > 1, |d| {
                                    d.child(div().text_color(theme::text_faint()).child(format!("1 / {n}")))
                                }),
                        )
                        .child(
                            div()
                                .px_2p5()
                                .py_1p5()
                                .rounded(px(8.))
                                .bg(theme::bg_field())
                                .font_family(theme::MONO)
                                .text_size(px(12.5))
                                .child(preview),
                        )
                        .when(description.lines().count() > 3, |d| {
                            d.child(
                                div()
                                    .id(("approval-expand", self.index))
                                    .text_size(px(theme::TEXT_TINY))
                                    .text_color(theme::text_muted())
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.approval_expanded = !this.approval_expanded;
                                        cx.notify();
                                    }))
                                    .child(if self.approval_expanded { t("Réduire", "Show less") } else { t("Tout afficher", "Show all") }),
                            )
                        })
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .id(("allow-bar", self.index))
                                        .h_flex()
                                        .gap_1()
                                        .px_2()
                                        .h(px(28.))
                                        .rounded(px(8.))
                                        .bg(theme::primary())
                                        .text_color(theme::on_primary())
                                        .cursor_pointer()
                                        .items_center()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.approve(a.clone(), ApprovalDecision::Allow, cx)
                                        }))
                                        .child(t("Autoriser", "Allow"))
                                        .child(ui::kbd("↵")),
                                )
                                .child(
                                    div()
                                        .id(("session-bar", self.index))
                                        .h_flex()
                                        .gap_1()
                                        .px_2()
                                        .h(px(28.))
                                        .rounded(px(8.))
                                        .border_1()
                                        .border_color(theme::border_strong())
                                        .cursor_pointer()
                                        .items_center()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.approve(b.clone(), ApprovalDecision::AllowForSession, cx)
                                        }))
                                        .child(t("Autoriser pour la session", "Allow for this session"))
                                        .child(ui::kbd("⇧↵")),
                                )
                                .child(
                                    div()
                                        .id(("deny-bar", self.index))
                                        .h_flex()
                                        .gap_1()
                                        .px_2()
                                        .h(px(28.))
                                        .rounded(px(8.))
                                        .text_color(theme::red())
                                        .cursor_pointer()
                                        .items_center()
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.approve(c.clone(), ApprovalDecision::Deny { message: None }, cx)
                                        }))
                                        .child(t("Refuser", "Deny"))
                                        .child(ui::kbd("Esc")),
                                )
                                .child(
                                    div()
                                        .id(("deny-note", self.index))
                                        .text_size(px(theme::TEXT_TINY))
                                        .text_color(theme::text_faint())
                                        .cursor_pointer()
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.deny_note = true;
                                            this.focus_input(window, cx);
                                            cx.notify();
                                        }))
                                        .child(t("Refuser avec un motif…", "Deny with a reason…")),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    fn render_model_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.overlay != ComposerOverlay::Model {
            return None;
        }
        let kind = self.kind?;
        let tab = self.model_tab.unwrap_or(kind);
        let selectable = tab == kind || self.is_fresh_chat();
        let current = self.transcript.model.clone().unwrap_or_default();
        let rail = div()
            .flex_none()
            .v_flex()
            .gap_1()
            .p_1p5()
            .bg(theme::white(0.04))
            .border_r_1()
            .border_color(theme::border())
            .children([AgentKind::Claude, AgentKind::Codex].into_iter().enumerate().map(|(i, k)| {
                div()
                    .id(("model-tab", i))
                    .size(px(32.))
                    .rounded(px(theme::RADIUS_CONTROL))
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .when(k == tab, |d| d.bg(theme::bg_selected()))
                    .when(k != tab, |d| d.hover(|d| d.bg(theme::bg_hover())))
                    .tooltip(ui::tip(theme::agent_name(k)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model_tab = Some(k);
                        cx.notify();
                    }))
                    .child(ui::agent_logo(k, 18.))
            }));
        let models = self.listed_models(cx);
        let empty = models.is_empty();
        let rows = models.into_iter().enumerate().map(|(i, m)| {
            let active = tab == kind && (m.id == current || short_model(&m.id) == short_model(&current));
            let id = m.id;
            div()
                .id(("model-row", i))
                .h_flex()
                .items_center()
                .justify_between()
                .h(px(30.))
                .flex_none()
                .px_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .text_color(if active { theme::text() } else { theme::text_muted() })
                .when(active, |d| d.bg(theme::bg_selected()))
                .map(|d| {
                    if selectable {
                        d.cursor_pointer()
                            .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_listed_model(id.clone(), window, cx)
                            }))
                    } else {
                        d.opacity(0.5)
                    }
                })
                .child(div().min_w_0().truncate().child(m.display_name))
                .when(active, |d| d.child(icon("check").size_3p5().flex_none()))
        });
        let note = |text: &'static str| {
            div().px_2().py_1().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(text)
        };
        let list = div()
            .id("model-list")
            .flex_1()
            .min_h_0()
            .v_flex()
            .gap_0p5()
            .p_1p5()
            .overflow_y_scroll()
            .child(note(theme::agent_name(tab)))
            .children(rows)
            .when(empty, |d| d.child(note(t("Aucun modèle trouvé", "No models found"))))
            .when(!selectable, |d| d.child(note(t("Ouvre un nouveau chat pour changer d'agent.", "Open a new chat to switch agents."))));
        Some(
            div()
                .id(("model-popover", self.index))
                .absolute()
                .left_0()
                .bottom(relative(1.))
                .mb_2()
                .w(px(320.))
                .h(px(280.))
                .max_w_full()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .flex()
                .overflow_hidden()
                .map(ui::floating)
                .child(rail)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .v_flex()
                        .child(
                            div()
                                .flex_none()
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .h(px(40.))
                                .px_3()
                                .border_b_1()
                                .border_color(theme::border())
                                .child(icon("search").size_3p5().flex_none().text_color(theme::text_faint()))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(Input::new(&self.model_search).appearance(false).bordered(false).small()),
                                )
                                .child(ui::kbd("⌘/")),
                        )
                        .child(list),
                )
                .into_any_element(),
        )
    }

    /// Lined up with its button, or as close as the composer's right edge allows.
    fn permission_popover_left(&self) -> f32 {
        let (Some(pill), Some(field)) = (self.perm_pill_bounds.get(), self.field_bounds.get()) else { return 0.0 };
        popover_left(f32::from(pill.left() - field.left()), f32::from(field.size.width), PERMISSION_POPOVER_W)
    }

    fn render_permission_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.overlay != ComposerOverlay::Permission {
            return None;
        }
        let mut list = div().id(("perm-list", self.index)).v_flex().gap_0p5();
        for (i, choice) in composer_menu::permission_choices().iter().enumerate() {
            let level = choice.level;
            let active = level == self.permission;
            list = list.child(
                div()
                    .id(("perm-row", self.index * 8 + i))
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .py_1p5()
                    .px_2()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(active, |d| d.bg(theme::bg_selected()))
                    .hover(|d| d.bg(theme::bg_hover()))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_permission(level, cx)))
                    .child(icon(choice.icon).size_3p5().text_color(permission_tint(level)))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .v_flex()
                            .child(choice.label)
                            .child(
                                div()
                                    .text_size(px(theme::TEXT_TINY))
                                    .text_color(theme::text_faint())
                                    .child(choice.hint),
                            ),
                    )
                    .when(active, |d| d.child(icon("check").size_3p5())),
            );
        }
        Some(
            div()
                .id(("perm-popover", self.index))
                .absolute()
                .left(px(self.permission_popover_left()))
                .bottom(relative(1.))
                .mb_2()
                .w(px(PERMISSION_POPOVER_W))
                .max_w_full()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .v_flex()
                .p_1p5()
                .map(ui::floating)
                .child(list)
                .into_any_element(),
        )
    }

    fn render_composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_busy();
        let input_value = self.input.read(cx).value();
        let has_text = !input_value.trim().is_empty() || !self.pending_images.is_empty();
        let bash_line = matches!(bash::parse_composer(&input_value), ComposerLine::Bash { .. }) && self.project.is_some();
        let kind = self.kind;
        let model_label = self.model_name().unwrap_or_else(|| t("Modèle par défaut", "Default model").to_string());

        let model_pill = kind.map(|k| {
            let open = self.overlay == ComposerOverlay::Model;
            toolbar_button(("model-pill", self.index), open)
                .min_w_0()
                .rounded_full()
                .px_2p5()
                .when(!open, |d| d.bg(theme::white(0.06)))
                .text_color(theme::text())
                .tooltip(ui::tip(t("Modèle  ⌘/", "Model  ⌘/")))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                    this.toggle_model_popover(window, cx);
                    // Keep the focus the menu just gave to its search field.
                    window.prevent_default();
                    cx.stop_propagation();
                }))
                .child(ui::agent_logo(k, 14.))
                .child(div().min_w_0().truncate().child(model_label))
                .child(icon("chevron-down").size_3().flex_none().text_color(theme::text_faint()))
        });
        let accent = kind.map(theme::agent_color).unwrap_or_else(theme::violet);
        let efforts = self.current_efforts();
        let model_known = self.transcript.model.is_some();
        let intensity = self.effort_slider.update(cx, |slider, _| {
            slider.sync(efforts, &self.effort, model_known, busy, accent);
            slider.intensity()
        });
        let effort = kind.is_some().then(|| {
            div().flex_1().min_w(px(140.)).max_w(px(300.)).child(self.effort_slider.clone())
        });
        let attach = ui::icon_button(("attach", self.index), "plus", t("Joindre une image", "Attach an image"))
            .on_click(cx.listener(|this, _, _, cx| this.pick_images(cx)));
        let context_pill = self.transcript.context.filter(|_| kind.is_some()).map(|c| {
            let label = c.token_label();
            let tip = format!("{} tokens", c.used_tokens);
            div()
                .id(("context-pill", self.index))
                .flex_none()
                .px_1p5()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .child(label)
        });
        let image_chips = (!self.pending_images.is_empty()).then(|| {
            div().w_full().h_flex().flex_wrap().gap_1().children(self.pending_images.iter().enumerate().map(|(i, img)| {
                let name = img.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let path = img.path.clone();
                div()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .max_w(px(220.))
                    .h(px(22.))
                    .pl_1p5()
                    .pr_0p5()
                    .rounded(px(theme::RADIUS_CONTROL))
                    .bg(theme::white(0.06))
                    .border_1()
                    .border_color(theme::border())
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_muted())
                    .child(
                        div()
                            .id(("image-chip-open", self.index * 1_000 + i))
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .min_w_0()
                            .cursor_pointer()
                            .on_click(move |_, window, cx| crate::media_viewer::open(&path, window, cx))
                            .child(icon("image").size_3().flex_none())
                            .child(div().min_w_0().truncate().child(name)),
                    )
                    .child(
                        div()
                            .id(("image-chip-remove", self.index * 1_000 + i))
                            .flex_none()
                            .size(px(16.))
                            .rounded_full()
                            .h_flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|d| d.bg(theme::bg_hover()))
                            .tooltip(ui::tip(t("Retirer l'image", "Remove image")))
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_pending_image(i, cx)))
                            .child(icon("x").size_3()),
                    )
            }))
        });
        let perm = composer_menu::permission_choice(self.permission);
        let perm_pill = toolbar_button(("perm-pill", self.index), self.overlay == ComposerOverlay::Permission)
            .flex_none()
            .text_color(permission_tint(self.permission))
            .tooltip(ui::tip(t("Permissions de l'agent", "Agent permissions")))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.toggle_permission_popover(cx);
                cx.stop_propagation();
            }))
            .child(icon(perm.icon).size_3p5())
            .child(perm.label)
            .child(icon("chevron-down").size_3().flex_none().text_color(theme::text_faint()));

        let button = if busy && !bash_line {
            ui::composer_action(("stop", self.index), "square", t("Arrêter", "Stop"), theme::primary())
                .on_click(cx.listener(|this, _, _, cx| this.interrupt(cx)))
        } else if bash_line || has_text {
            ui::composer_action(("send", self.index), "arrow-up", t("Envoyer  ↵", "Send  ↵"), theme::primary())
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        } else {
            ui::icon_button(("send", self.index), "arrow-up", t("Écris un message pour l'envoyer", "Type a message to send"))
                .cursor_default()
                .bg(theme::white(0.05))
                .text_color(theme::text_faint())
        };

        let listening = matches!(self.dictation, Dictation::Starting | Dictation::Listening);
        let mic = if listening {
            ui::composer_action(("mic", self.index), "mic", t("Arrêter la dictée", "Stop dictation"), theme::red())
        } else {
            ui::icon_button(("mic", self.index), "mic", t("Dicter", "Dictate"))
        }
        .on_click(cx.listener(|this, _, window, cx| this.toggle_dictation(window, cx)));

        let blocked = match &self.dictation {
            Dictation::Blocked { message } => Some(crate::i18n::relocalize(message)),
            _ => None,
        };

        let project_name = self.project.as_ref().map(|p| p.name.clone()).unwrap_or_default();
        let branch = self.worktree.as_ref().map(|w| w.branch.clone());
        // Context row above the card: project, branch, permission mode; live info on the right.
        let context_row = div()
            .w_full()
            .h_flex()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .h_flex()
                    .items_center()
                    .gap_0p5()
                    .when(!project_name.is_empty(), |d| {
                        d.child(
                            toolbar_button(("ctx-project", self.index), false)
                                .min_w_0()
                                .child(icon("folder").size_3p5().flex_none())
                                .child(div().min_w_0().truncate().child(project_name)),
                        )
                    })
                    .when_some(branch, |d, b| {
                        d.child(
                            toolbar_button(("ctx-branch", self.index), false)
                                .min_w_0()
                                .child(icon("git-branch").size_3p5().flex_none())
                                .child(div().min_w_0().truncate().child(b)),
                        )
                    })
                    .child(div().relative().flex_none().child(perm_pill).child(measure(&self.perm_pill_bounds))),
            )
            .child(
                div()
                    .flex_none()
                    .h_flex()
                    .items_center()
                    .gap_1()
                    .when(listening, |d| {
                        d.child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::red()).child(t("Écoute…", "Listening…")))
                    })
                    .children(context_pill),
            );

        // Input card: the text, then one row with everything that shapes the answer. Its tint
        // grows with the effort.
        let card = ui::composer_card(self.focused)
            .relative()
            .rounded(px(COMPOSER_RADIUS))
            .drag_over::<ExternalPaths>(|s, _, _, _| s.border_color(theme::primary()))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.handle_external_drop(paths, cx)))
            .child(div().absolute().inset_0().rounded(px(COMPOSER_RADIUS - 1.)).bg(linear_gradient(
                90.,
                linear_color_stop(accent.opacity(0.03 + 0.11 * intensity), 0.),
                linear_color_stop(accent.opacity(0.), 0.85),
            )))
            .children(image_chips)
            .child(
                div()
                    .w_full()
                    .min_h(px(32.))
                    .px_1()
                    .h_flex()
                    .items_center()
                    .child(Textarea::new(&self.input).appearance(false).bordered(false)),
            )
            .child(
                div()
                    .w_full()
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .child(attach.rounded_full().bg(theme::white(0.06)))
                    .children(model_pill)
                    .children(effort)
                    .child(mic.ml_auto().rounded_full())
                    .child(button.rounded_full()),
            );

        let field = div()
            .w_full()
            .v_flex()
            .gap(px(6.))
            .child(context_row)
            .child(card)
            .when_some(blocked, |d, message| {
                d.child(div().px_2().text_size(px(theme::TEXT_SMALL)).text_color(theme::red()).child(message))
            });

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
                .child(
                    div()
                        .relative()
                        .w_full()
                        .child(field)
                        .child(measure(&self.field_bounds))
                        .children(menu)
                        .children(self.render_model_popover(cx))
                        .children(self.render_permission_popover(cx)),
                ),
        )
    }
}
const COMPOSER_RADIUS: f32 = 18.0;
const PERMISSION_POPOVER_W: f32 = 300.0;

/// Borderless button of the context row above the composer.
fn toolbar_button(id: impl Into<ElementId>, active: bool) -> Stateful<Div> {
    ui::pill_button(id, active).h(px(28.)).px_2().gap_1p5()
}

fn permission_tint(level: PermissionLevel) -> Hsla {
    match level {
        PermissionLevel::Ask => theme::text_muted(),
        PermissionLevel::AcceptEdits => theme::green(),
        PermissionLevel::Plan => theme::blue(),
        PermissionLevel::AllowAll => theme::amber(),
    }
}

/// Whether a pending approval for `tool` (Claude tool name or Codex `fileChange` /
/// `commandExecution`...) no longer needs the user at `level`.
fn approval_covered(level: PermissionLevel, tool: &str) -> bool {
    agentdeck_claude::should_auto_approve(level, tool)
        || (level == PermissionLevel::AcceptEdits && tool == "fileChange")
}

pub(crate) fn default_models(kind: AgentKind) -> Vec<ModelInfo> {
    match kind {
        AgentKind::Claude => settings::CLAUDE_MODELS
            .iter()
            .map(|m| ModelInfo {
                id: m.id.into(),
                display_name: m.label.into(),
                is_default: m.id == settings::DEFAULT_CLAUDE_MODEL,
                efforts: vec!["low".into(), "medium".into(), "high".into(), "max".into()],
            })
            .collect(),
        // Codex reports its live catalog (`model/list`) right after start.
        AgentKind::Codex => Vec::new(),
    }
}

/// Live catalog of the CLI, preceded by the built-in models it does not list.
fn with_builtin_models(kind: AgentKind, live: Vec<ModelInfo>) -> Vec<ModelInfo> {
    let mut models = default_models(kind);
    models.retain(|m| !live.iter().any(|l| l.id == m.id));
    models.extend(live);
    models
}

/// Models `kind` can start with, before a session reports its live catalog.
fn offered_models(kind: AgentKind) -> Vec<ModelInfo> {
    match default_models(kind) {
        models if !models.is_empty() => models,
        _ => settings::CODEX_MODELS
            .iter()
            .map(|m| ModelInfo {
                id: m.id.into(),
                display_name: m.name().into(),
                is_default: m.id == settings::DEFAULT_CODEX_MODEL,
                efforts: Vec::new(),
            })
            .collect(),
    }
}

fn filter_models(mut models: Vec<ModelInfo>, query: &str) -> Vec<ModelInfo> {
    let query = query.trim().to_lowercase();
    models.retain(|m| m.display_name.to_lowercase().contains(&query) || m.id.to_lowercase().contains(&query));
    models
}

pub(crate) fn effort_label(e: &str) -> SharedString {
    match e {
        "" => t("Défaut", "Default").into(),
        "minimal" => "Minimal".into(),
        "low" => t("Faible", "Low").into(),
        "medium" => t("Moyen", "Medium").into(),
        "high" => t("Élevé", "High").into(),
        "xhigh" => t("Très élevé", "Very high").into(),
        "max" => "Max".into(),
        "ultra" => "Ultra".into(),
        // A level this version does not know: show it as the CLI names it.
        other => other.to_string().into(),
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

/// "claude-opus-5-5" -> "Opus 5.5": the CLI answers an alias with the full id of its release.
fn readable_model(id: &str) -> String {
    let short = short_model(id);
    if !id.starts_with("claude-") {
        return short;
    }
    let (family, version) = short.split_once('-').unwrap_or((&short, ""));
    let mut name: String = family.chars().take(1).flat_map(char::to_uppercase).chain(family.chars().skip(1)).collect();
    if !version.is_empty() {
        name.push(' ');
        name.push_str(&version.replace('-', "."));
    }
    name
}

/// Left edge of a menu that opens above a button at `button`, kept inside a row `row_w` wide.
fn popover_left(button: f32, row_w: f32, menu_w: f32) -> f32 {
    button.min(row_w - menu_w).max(0.0)
}

/// Invisible layer that records where its parent was drawn.
fn measure(cell: &Rc<Cell<Option<Bounds<Pixels>>>>) -> impl IntoElement + use<> {
    let cell = cell.clone();
    canvas(move |bounds, _, _| cell.set(Some(bounds)), |_, _, _, _| {}).absolute().inset_0()
}

impl Render for ChatPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.pending_edit.is_some() && !self.is_busy() {
            if let Some(edit) = self.pending_edit.take() {
                self.apply_user_edit(edit, window, cx);
            }
        }
        let has_session = self.kind.is_some();
        div()
            .id(("pane", self.index))
            .group(format!("pane-{}", self.index))
            .v_flex()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .drag_over::<ExternalPaths>(|s, _, _, _| s.border_color(theme::primary()))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.handle_external_drop(paths, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Focus)))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "tab" && ev.keystroke.modifiers.shift {
                    if shift_tab_cycles(this.overlay) {
                        this.cycle_permission(cx);
                        cx.stop_propagation();
                    }
                    return;
                }
                // In the model menu, Enter belongs to the search field.
                if ev.keystroke.key == "enter"
                    && this.overlay != ComposerOverlay::Model
                    && let Some(id) = this.pending_approval()
                    && this.input.read(cx).value().trim().is_empty()
                {
                    if this.deny_note {
                        let note = this.input.read(cx).value().to_string();
                        this.approve(id, ApprovalDecision::Deny { message: Some(note) }, cx);
                    } else if ev.keystroke.modifiers.shift {
                        this.approve(id, ApprovalDecision::AllowForSession, cx);
                    } else {
                        this.approve(id, ApprovalDecision::Allow, cx);
                    }
                    cx.stop_propagation();
                }
                let _ = window;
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
                if this.user_edit.is_some() || this.pending_edit.is_some() {
                    this.cancel_user_edit(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if let Some(next) = overlay_after_escape(this.overlay) {
                    this.overlay = next;
                    this.focus_input(window, cx);
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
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
            .when(self.multi && self.focused, |d| {
                d.child(
                    div()
                        .h(px(2.))
                        .w_full()
                        .flex_none()
                        .bg(self.kind.map(|k| theme::agent_color(k).opacity(0.65)).unwrap_or(theme::border_strong())),
                )
            })
            .child(if self.is_fresh_chat() {
                div()
                    .flex_1()
                    .min_h_0()
                    .v_flex()
                    .justify_center()
                    .pb(px(72.))
                    .child(
                        div()
                            .w_full()
                            .h_flex()
                            .justify_center()
                            .pb_5()
                            .font_family("Georgia")
                            .text_size(px(30.))
                            .text_color(theme::text())
                            .child(t("Quoi de prévu ?", "What's the plan?")),
                    )
                    .child(self.render_composer(window, cx))
                    .into_any_element()
            } else if has_session {
                div()
                    .flex_1()
                    .min_h_0()
                    .v_flex()
                    .child(self.render_messages(cx))
                    .children(self.render_approval_bar(cx))
                    .child(self.render_composer(window, cx))
                    .into_any_element()
            } else {
                self.render_empty(cx).into_any_element()
            })
    }
}

/// Fake autocomplete list for visual tests (`AGENTDECK_FAKE_USAGE=1`).
/// Most `@` file rows rendered at once.
const MAX_FILE_ROWS: usize = 100;

/// Transcript line of a message sent with images.
fn images_label(text: &str, images: &[ImageAttachment]) -> String {
    // One full path per line: the transcript shows these as thumbnails.
    let paths: Vec<String> = images.iter().map(|i| i.path.display().to_string()).collect();
    let head = paths.join("\n");
    if text.trim().is_empty() { head } else { format!("{head}\n{text}") }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[core::prelude::v1::test]
    fn permission_menu_opens_at_its_button_and_never_overflows() {
        assert_eq!(popover_left(104.0, 760.0, 300.0), 104.0);
        assert_eq!(popover_left(180.0, 400.0, 300.0), 100.0);
        assert_eq!(popover_left(120.0, 260.0, 300.0), 0.0);
    }

    #[core::prelude::v1::test]
    fn model_ids_read_as_names() {
        assert_eq!(readable_model("claude-opus-5-5"), "Opus 5.5");
        assert_eq!(readable_model("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(readable_model("gpt-6.2-sol"), "gpt-6.2-sol");
    }

    #[core::prelude::v1::test]
    fn model_search_matches_name_or_id() {
        let ids = |q: &str| filter_models(offered_models(AgentKind::Claude), q).into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(" HAIKU "), ["haiku"]);
        assert_eq!(ids("claude-opus"), ["claude-opus-5-6"]);
        assert_eq!(ids("").len(), settings::CLAUDE_MODELS.len());
        assert!(ids("gpt").is_empty());
    }

    #[core::prelude::v1::test]
    fn both_agents_offer_a_model_before_their_session_starts() {
        assert!(!offered_models(AgentKind::Claude).is_empty());
        assert_eq!(offered_models(AgentKind::Codex)[0].id, "default");
    }

    #[core::prelude::v1::test]
    fn live_catalog_keeps_builtin_models_it_does_not_list() {
        let live = |id: &str| ModelInfo { id: id.into(), display_name: id.into(), is_default: false, efforts: vec![] };
        let models = with_builtin_models(AgentKind::Claude, vec![live("opus"), live("claude-opus-5-6")]);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["claude-sonnet-5-6", "sonnet", "haiku", "opus", "claude-opus-5-6"]);
        assert_eq!(with_builtin_models(AgentKind::Codex, vec![live("gpt")]).len(), 1);
    }
}
