//! One chat pane: state and behaviour, plus the pane chrome (title chip, empty state, composer).
//! Transcript rendering lives in `messages.rs`.

use crate::i18n::t;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use agentdeck_core::worktree::{self, DiffStat, Worktree};
use agentdeck_core::{
    AgentEvent, AgentKind, ApprovalDecision, cli::ArenaSlot, Command, CompletionItem, CompletionKind, ImageAttachment, ModelInfo,
    PermissionLevel, SessionConfig, UsageSnapshot, image_media_type,
};
use agentdeck_store::{ConversationSummary, Project, TranscriptEntry};
use std::time::Duration;
use std::cell::Cell;
use std::rc::Rc;

use gpui_kit::component::button::*;
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, TextareaState,
};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::{Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use crate::dictation::{LiveRecognition, LiveUpdate};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};

use crate::arena_mention::ArenaDraft;
use crate::bash::{self, BashControl, BashEvent, ComposerLine};
use crate::completion::{self, Popup, Token};
use crate::browser::bridge::{Service, tool_server};
use crate::delegate::{Member, Place, TaskPhase};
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
use crate::{avatar, session, settings, theme};

fn follow_up() -> &'static str {
    t("Envoyer un message", "Send a message")
}

/// A message typed while the agent was working: it leaves when the turn ends.
struct Queued {
    text: String,
    images: Vec<ImageAttachment>,
}

/// What a pane tells the workspace.
pub enum PaneEvent {
    /// The user clicked inside the pane.
    Focus,
    /// `@arena`: several agents do `task`, each in its own copy.
    Arena { task: String, slots: Vec<ArenaSlot>, images: Vec<ImageAttachment> },
    /// Take this pane out of the split; its chat stays in the sidebar and goes on.
    Hide,
    /// Show this pane alone; the others go on, hidden.
    ShowAlone,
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
    /// "Supprimer la conversation": the session is closed; the workspace removes its chat from the
    /// sidebar (like the trash button) and the pane from the split.
    Close(Option<ConversationSummary>),
    /// Start this pane in an isolated ephemeral worktree.
    StartIsolated(AgentKind),
    /// The user stopped the agent.
    Interrupted,
    /// Show an agent that worked for this one, or the one this one works for.
    OpenMember(Place),
    /// Apply the pane worktree onto the working branch.
    ApplyWorktree,
    /// Remove the pane worktree.
    CleanupWorktree,
    /// Pick a folder to add as a project.
    AddProject,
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
    /// This agent may not hand work to others: it works for another one, the Master or an Arena.
    pub(crate) solo: bool,
    /// Conversation whose agent asked for this one, and its title once known.
    pub(crate) parent: Option<String>,
    pub(crate) lead: Option<(String, String)>,
    /// Title given by that agent.
    pub(crate) given_title: Option<String>,
    /// Agents of other conversations this one has at work (see `delegate`).
    pub(crate) team: Vec<Member>,
    team_open: bool,
    /// Agents the last message named, and when it was sent.
    named: (i64, Vec<crate::mention::Mention>),
    /// Empty-pane toggle: next start uses an isolated worktree.
    pub isolate_next: bool,
    /// Project the empty pane offers to start a session in (the sidebar selection).
    pub suggested: Option<Project>,
    /// Agent a draft is written to. A pane without a session is a draft: its CLI only starts
    /// with the first message.
    draft_agent: AgentKind,
    /// Agents of the model menu: Claude and Codex, and the others this Mac has.
    offered_agents: Vec<AgentKind>,
    /// Agents a message can name, to hand them work.
    mentionable: Vec<AgentKind>,
    /// The first message is on its way: the session being started keeps the draft's choices.
    sending_draft: bool,
    /// Subscription limits and login state of both agents.
    pub(crate) usage: Entity<UsageModel>,
    _ticker: Option<Task<()>>,
    /// Conversation resumed in this pane, if any.
    conv_id: Option<String>,
    /// When the conversation last produced output (drives "20 min ago" under the last reply).
    pub(crate) last_activity_ms: Option<i64>,
    /// When the running turn began, and how long the last one took.
    turn_started_ms: Option<i64>,
    turn_took_ms: Option<i64>,
    pub(crate) transcript: Transcript,
    /// Generation of the conversation shown here; markdown cache keys include it.
    pub(crate) conv_gen: u64,
    /// By conversation, item and text length.
    pub(crate) message_facts: std::cell::RefCell<HashMap<(u64, usize, usize), std::rc::Rc<crate::messages::MessageFacts>>>,
    pub(crate) transcript_view: Entity<TranscriptView>,
    pub(crate) working: Entity<WorkingIndicator>,
    commands: Option<UnboundedSender<Command>>,
    pub(crate) input: Entity<TextareaState>,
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
    /// Messages waiting for the end of the turn, oldest first.
    queued: Vec<Queued>,
    /// The turn was stopped or failed: the waiting messages go back to the composer, unsent.
    queue_held: bool,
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
    model_pill_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    field_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// What is above the message box and its cards.
    above_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Kept on both sides of the text and of the message box, for the card of the project not to cover them.
    pub(crate) text_margins: Option<(f32, f32)>,
    /// The placeholder names the model, in its short form or not. `None`: it says something else.
    short_placeholder: Option<bool>,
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
    /// Finished turns, by the start of their work, whose work the user opened.
    pub(crate) open_turns: HashSet<usize>,
    /// Answers picked so far to the questions on screen.
    pub(crate) answering: Option<crate::ask::Answering>,
    pub(crate) tasks_open: bool,
    pub(crate) approval_expanded: bool,
    pub(crate) deny_note: bool,
    /// Set while the message holds `@arena`.
    pub(crate) arena: Option<ArenaDraft>,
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
                if this.pending_questions().is_some() && this.input.read(cx).value().trim().is_empty() {
                    this.next_question(cx);
                } else if let Some(id) = this.pending_approval()
                    && this.input.read(cx).value().trim().is_empty()
                {
                    this.approve(id, ApprovalDecision::Allow, cx);
                } else {
                    this.send(window, cx);
                }
            }
            InputEvent::Change => {
                this.menu_sel = 0;
                if let Some(arena) = &mut this.arena {
                    arena.error = None;
                }
                this.prime_draft(cx);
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
            solo: false,
            parent: None,
            lead: None,
            given_title: None,
            team: Vec::new(),
            team_open: false,
            named: Default::default(),
            isolate_next: false,
            suggested: None,
            draft_agent: AgentKind::Claude,
            mentionable: AgentKind::ALL.into_iter().filter(|k| agentdeck_core::cli::cli_installed(*k)).collect(),
            offered_agents: AgentKind::ALL.into_iter().filter(|k| k.keeps_history() || agentdeck_core::cli::cli_installed(*k)).collect(),
            sending_draft: false,
            usage,
            _ticker: None,
            conv_id: None,
            last_activity_ms: None,
            turn_started_ms: None,
            turn_took_ms: None,
            short_placeholder: None,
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
            queued: Vec::new(),
            queue_held: false,
            menu_sel: 0,
            menu_dismissed: None,
            menu_scroll: ScrollHandle::new(),
            _input_sub: sub,
            models: Vec::new(),
            // Empty = the CLI's own effort setting, so a session never costs more than `claude`.
            effort: String::new(),
            permission: PermissionLevel::Ask,
            perm_pill_bounds: Rc::default(),
            model_pill_bounds: Rc::default(),
            field_bounds: Rc::default(),
            above_bounds: Rc::default(),
            text_margins: None,
            overlay: ComposerOverlay::Closed,
            model_search,
            _model_search_sub: model_search_sub,
            model_tab: None,
            effort_slider,
            _effort_sub: effort_sub,
            expanded_groups: HashSet::new(),
            open_turns: HashSet::new(),
            answering: None,
            tasks_open: false,
            approval_expanded: false,
            deny_note: false,
            arena: None,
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
        if let Some(title) = &self.given_title {
            return title.clone();
        }
        self.transcript
            .items
            .iter()
            .find_map(|i| if let Item::User(t) = i { Some(session::one_line(&crate::mention::plain(t), 80)) } else { None })
            .unwrap_or_else(|| t(agentdeck_store::UNTITLED, "New chat").into())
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
            parent: self.parent.clone(),
            branch: self.session_cwd().and_then(|dir| crate::data::checked_out(&dir)),
        })
    }

    /// The messages to store, when nobody else keeps them and they are all here.
    pub(crate) fn history_to_keep(&self) -> Option<Vec<TranscriptEntry>> {
        if self.kind?.keeps_history() || !self.history_ready {
            return None;
        }
        let entry = |i: &Item| match i {
            Item::User(t) => Some(TranscriptEntry::User(t.clone())),
            Item::Assistant(t) => Some(TranscriptEntry::Assistant(t.clone())),
            Item::Tool { name, summary, .. } => Some(TranscriptEntry::Tool { name: name.clone(), summary: summary.clone() }),
            _ => None,
        };
        Some(self.transcript.items.iter().filter_map(entry).collect())
    }

    /// The agent has nothing to do, and the user nothing waiting for it.
    pub(crate) fn can_hear(&self) -> bool {
        self.kind.is_some() && self.transcript.status == Status::Idle && !self.transcript.turn_open && self.queued.is_empty()
    }

    /// Agents that work, or worked, for this conversation since it was opened.
    pub(crate) fn members(&self) -> Vec<Member> {
        let Some(kind) = self.kind else { return Vec::new() };
        let own = self.transcript.subagents.iter().map(|s| Member {
            kind,
            model: None,
            label: s.label.clone(),
            phase: s.status.into(),
            started_at_ms: s.started_at_ms,
            place: Place::Inside,
        });
        let mut all: Vec<Member> = own.chain(self.team.iter().cloned()).collect();
        if self.is_busy() || all.iter().any(|m| m.phase.running()) {
            all.extend(self.awaited(&all));
        }
        all
    }

    /// Agents the user named in the last message that nobody started yet.
    fn awaited(&self, team: &[Member]) -> Vec<Member> {
        let (since, mut left) = self.named.clone();
        let mut started: Vec<&Member> = team.iter().filter(|m| m.started_at_ms >= since).collect();
        // The one asked for first, then whoever of the same agent took its place.
        for exact in [true, false] {
            started.retain(|m| {
                let same = |n: &crate::mention::Mention| n.kind == m.kind && (!exact || n.asked_model() == m.model.as_deref() && m.place != Place::Inside);
                left.iter().position(same).map(|at| left.remove(at)).is_none()
            });
        }
        let waiting = |n: crate::mention::Mention| Member {
            kind: n.kind,
            model: None,
            label: n.label(),
            phase: TaskPhase::Waiting,
            started_at_ms: since,
            place: Place::Inside,
        };
        left.into_iter().map(waiting).collect()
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
                Item::Assistant(t) | Item::User(t) => Some(session::one_line(&crate::mention::plain(t), 90)),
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

    /// The approval the user can answer with the keyboard (the latest pending one).
    pub(crate) fn pending_approval(&self) -> Option<String> {
        self.transcript.items.iter().rev().find_map(|i| match i {
            Item::Approval { request_id, state: ApprovalState::Pending, .. } => Some(request_id.clone()),
            _ => None,
        })
    }

    /// `request_id` still waits for a decision.
    pub(crate) fn awaits(&self, request_id: &str) -> bool {
        self.transcript.items.iter().any(
            |i| matches!(i, Item::Approval { request_id: id, state: ApprovalState::Pending, .. } if id == request_id),
        )
    }

    /// The agent of this conversation is not running any more: nothing sent would reach it.
    pub(crate) fn agent_is_gone(&self) -> bool {
        self.transcript.status == Status::Exited || self.commands.as_ref().is_none_or(UnboundedSender::is_closed)
    }

    pub(crate) fn turn_began(&self) -> Option<i64> {
        self.turn_started_ms
    }

    pub(crate) fn waiting_messages(&self) -> usize {
        self.queued.len()
    }

    /// A message of the user, from their phone. It waits for its turn like any other.
    pub(crate) fn send_from_afar(&mut self, text: String, cx: &mut Context<Self>) {
        if self.is_busy() && matches!(bash::parse_composer(&text), ComposerLine::Agent(_)) {
            self.send_or_queue(text, Vec::new(), cx);
        } else {
            self.autosend(text, cx);
        }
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
        // An agent that was working for another one still does.
        self.solo = conversation.as_ref().is_some_and(|c| c.parent.is_some());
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
        let draft_model = self.transcript.model.take().filter(|_| self.sending_draft);
        let model = model.or(draft_model);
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
        self.queued.clear();
        self.queue_held = false;
        self.copied_user = None;
        let conv_gen = self.conv_gen;
        self.message_facts.borrow_mut().clear();
        self.transcript_view.update(cx, |t, cx| t.reset_conversation(conv_gen, cx));
        self.kind = Some(kind);
        self.draft_agent = kind;
        self.project = Some(project.clone());
        self.conv_id = conversation.as_ref().map(|c| c.id.clone());
        self.parent = conversation.as_ref().and_then(|c| c.parent.clone());
        self.given_title = conversation.as_ref().filter(|c| c.parent.is_some()).map(|c| c.title.clone());
        self.team_open = false;
        self.named = Default::default();
        self.last_activity_ms = conversation.as_ref().map(|c| c.updated_at_ms);
        self.turn_started_ms = None;
        self.turn_took_ms = None;
        self.completions = crate::usage::fake_enabled().then(|| fake_completions(kind));
        let home = agentdeck_core::platform::home_dir();
        let cwd = self.session_cwd().unwrap_or_else(|| project.path.clone());
        self.local_completions = slash::discover_local_commands(kind, home.as_deref(), Some(&cwd));
        self.scan_project_files(cwd.clone(), cx);
        if !self.sending_draft {
            self.pending_images.clear();
        }
        self.models = default_models(kind);
        self.overlay = ComposerOverlay::Closed;
        self.expanded_groups.clear();
        self.open_turns.clear();
        self.answering = None;
        self.approval_expanded = false;
        self.deny_note = false;
        self.history_ready = conversation.is_none();
        self.menu_sel = 0;
        self.menu_dismissed = None;
        if conversation.is_some() {
            self.short_placeholder = None;
            self.input.update(cx, |s, cx| s.set_placeholder(follow_up(), window, cx));
        } else {
            self.name_model_in_placeholder(window, cx);
        }

        let mut config = SessionConfig::new(cwd);
        config.resume = conversation.as_ref().map(|c| c.id.clone());
        config.permission = self.permission;
        config.effort = self.explicit_effort();
        config.model = self.transcript.model.clone();
        if settings::browser_tools_enabled() {
            config.tool_servers.extend(tool_server(self.index, Service::Browser));
        }
        if !self.solo {
            config.tool_servers.extend(tool_server(self.index, Service::Agents));
        }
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
        let snapshot = crate::transcript::TranscriptSnapshot::from_transcript(&self.transcript, conv_gen, &self.open_turns);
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
    pub(crate) fn draft_text(&self, cx: &App) -> String {
        self.input.read(cx).value().to_string()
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
                if let Some(kind) = self.kind {
                    learn_models(kind, models.clone());
                }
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
            AgentEvent::TurnStarted => {
                self.turn_started_ms.get_or_insert_with(crate::usage::now_ms);
            }
            AgentEvent::TurnCompleted { .. } | AgentEvent::Exited { .. } => {
                self.turn_took_ms = self.turn_started_ms.take().map(|t| crate::usage::now_ms() - t);
            }
            _ => {}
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
        let failed = matches!(event, AgentEvent::Exited { .. } | AgentEvent::TurnCompleted { is_error: true, .. });
        let was_busy = self.is_busy();
        self.transcript.apply(event);
        // Someone reading further up keeps what they read: the turn that ends does not fold.
        if was_busy && !self.is_busy() && !stick {
            self.open_turns.extend(crate::transcript::last_work(&self.transcript.items));
        }
        if failed {
            self.hold_queue();
        } else if self.queue_ready() {
            // After the workspace has read the answer of the turn that just ended.
            let pane = cx.entity().downgrade();
            cx.defer(move |cx| {
                pane.update(cx, |this, cx| this.send_next_queued(cx)).ok();
            });
        }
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

    /// Agent of the session, or the one the draft is written to.
    fn agent(&self) -> Option<AgentKind> {
        self.kind.or(self.suggested.as_ref().map(|_| self.draft_agent))
    }

    /// Turn an idle pane into a draft for `agent` (the last one used when `None`).
    pub fn begin_draft(&mut self, agent: Option<AgentKind>, window: &mut Window, cx: &mut Context<Self>) {
        let agent = agent.or(self.kind).unwrap_or(self.draft_agent);
        if self.kind.is_some() {
            self.close_session(cx);
        }
        self.isolate_next = false;
        self.set_draft_agent(agent, None, window, cx);
        self.focus_input(window, cx);
    }

    pub fn set_draft_agent(
        &mut self,
        agent: AgentKind,
        model: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.kind.is_some() {
            return;
        }
        // The two agents do not share their effort levels.
        if agent != self.draft_agent {
            self.effort.clear();
        }
        self.draft_agent = agent;
        self.models = offered_models(agent);
        self.transcript.model = settings::resolve_session_model(agent, model, false);
        self.local_completions.clear();
        self.name_model_in_placeholder(window, cx);
        cx.notify();
    }

    /// Commands and files the `/` and `@` menus of a draft offer, read once it is being written.
    fn prime_draft(&mut self, cx: &mut Context<Self>) {
        if self.kind.is_some() {
            return;
        }
        let Some(root) = self.suggested.as_ref().map(|p| p.path.clone()) else { return };
        if self.local_completions.is_empty() || self.project_files_root.as_ref() != Some(&root) {
            let home = agentdeck_core::platform::home_dir();
            self.local_completions = slash::discover_local_commands(self.draft_agent, home.as_deref(), Some(&root));
            self.scan_project_files(root, cx);
        }
    }

    /// Ask the workspace for the session of this draft; `finish_draft` then sends the message.
    fn start_draft(&mut self, cx: &mut Context<Self>) {
        if self.suggested.is_none() || self.sending_draft {
            return;
        }
        if self.input.read(cx).value().trim().is_empty() && self.pending_images.is_empty() {
            return;
        }
        self.sending_draft = true;
        let agent = self.draft_agent;
        cx.emit(if self.isolate_next { PaneEvent::StartIsolated(agent) } else { PaneEvent::Start(agent) });
    }

    /// The workspace tried to start the session: send the draft, or keep it when there is none.
    pub fn finish_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.sending_draft) {
            return;
        }
        if self.kind.is_some() {
            self.isolate_next = false;
            self.send(window, cx);
        }
        cx.notify();
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_dictation(cx);
        self.sync_arena(cx);
        // Under a question or a refusal, the text is an answer.
        if let Some(arena) = self.arena.as_ref().filter(|_| !self.deny_note && self.pending_questions().is_none()) {
            let task = crate::arena_mention::task(&self.input.read(cx).value()).unwrap_or_default();
            cx.emit(PaneEvent::Arena { task, slots: arena.slots.clone(), images: self.pending_images.clone() });
            return;
        }
        if self.kind.is_none() {
            self.start_draft(cx);
            return;
        }
        // "Refuser avec un motif…": the text is the reason, not a message.
        if self.deny_note
            && let Some(id) = self.pending_approval()
        {
            let note = self.input.read(cx).value().trim().to_string();
            self.clear_input(window, cx);
            self.approve(id, ApprovalDecision::Deny { message: Some(note).filter(|n| !n.is_empty()) }, cx);
            return;
        }
        if self.user_edit.is_some() {
            self.cancel_user_edit(window, cx);
        }
        let text = self.input.read(cx).value().to_string();
        // What is typed under a question answers it.
        if self.pending_questions().is_some() && !text.trim().is_empty() && !text.starts_with('!') {
            self.clear_input(window, cx);
            self.write_answer(text.trim().to_string(), cx);
            return;
        }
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
                self.clear_input(window, cx);
                self.send_or_queue(text, Vec::new(), cx);
            }
        }
    }

    /// Keep the candidates for as long as the message asks for an Arena.
    fn sync_arena(&mut self, cx: &mut Context<Self>) {
        let asked = !self.solo && crate::arena_mention::find(&self.input.read(cx).value()).is_some();
        if !asked {
            self.arena = None;
        } else if self.arena.is_none()
            && let Some(kind) = self.agent()
        {
            let model = self.transcript.model.clone().filter(|m| !m.is_empty() && m != "default");
            self.arena = Some(ArenaDraft::new(kind, model, &self.mentionable));
        }
    }

    pub(crate) fn edit_arena(&mut self, edit: impl FnOnce(&mut Vec<ArenaSlot>), cx: &mut Context<Self>) {
        if let Some(arena) = &mut self.arena {
            edit(&mut arena.slots);
            cx.notify();
        }
    }

    /// Take `@arena` out of the message; the rest stays.
    pub(crate) fn drop_arena(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().to_string();
        if let Some(at) = crate::arena_mention::find(&text) {
            let end = at.end + usize::from(text[at.end..].starts_with(' '));
            self.input.update(cx, |s, cx| {
                s.set_selected_range(at.start..end, cx);
                s.replace("", window, cx);
            });
        }
        self.arena = None;
        self.focus_input(window, cx);
        cx.notify();
    }

    /// The Arena took the message, or says why it cannot run.
    pub(crate) fn arena_answered(&mut self, refused: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        match refused {
            Some(reason) => {
                if let Some(arena) = &mut self.arena {
                    arena.error = Some(reason);
                }
            }
            None => {
                self.clear_input(window, cx);
                self.pending_images.clear();
                self.arena = None;
            }
        }
        cx.notify();
    }

    /// The first message of an Arena candidate.
    pub(crate) fn autosend_with_images(&mut self, text: String, images: Vec<ImageAttachment>, cx: &mut Context<Self>) {
        if images.is_empty() {
            self.autosend(text, cx);
        } else {
            self.send_or_queue(text, images, cx);
        }
    }

    /// Send `text` with the dropped images (consumes them).
    fn send_with_images(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.kind.is_none() || self.pending_images.is_empty() {
            return;
        }
        self.clear_input(window, cx);
        let images = std::mem::take(&mut self.pending_images);
        self.send_or_queue(text, images, cx);
    }

    /// Send now, or once the current turn ends.
    fn send_or_queue(&mut self, text: String, images: Vec<ImageAttachment>, cx: &mut Context<Self>) {
        if self.is_busy() {
            self.queued.push(Queued { text, images });
            cx.notify();
            return;
        }
        if images.is_empty() {
            self.send_command(Command::SendMessage(text.clone()));
            self.record_user_turn(text, cx);
        } else {
            let label = images_label(&text, &images);
            self.send_command(Command::SendMessageWithImages { text, images });
            self.record_user_turn(label, cx);
        }
        cx.emit(PaneEvent::TurnBegan);
        cx.notify();
    }

    fn queue_ready(&self) -> bool {
        !self.queued.is_empty()
            && !self.queue_held
            && self.transcript.status == Status::Idle
            && !self.transcript.turn_open
    }

    /// One message per turn: the others wait for the answer to this one.
    fn send_next_queued(&mut self, cx: &mut Context<Self>) {
        if self.queue_ready() {
            let next = self.queued.remove(0);
            self.send_or_queue(next.text, next.images, cx);
        }
    }

    fn hold_queue(&mut self) {
        self.queue_held = !self.queued.is_empty();
    }

    /// Take waiting messages out of the queue, back into the composer before what is typed there.
    fn unqueue(&mut self, range: std::ops::Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let mut texts = Vec::new();
        let mut images = Vec::new();
        for message in self.queued.drain(range) {
            texts.push(message.text);
            images.extend(message.images);
        }
        texts.push(self.input.read(cx).value().to_string());
        images.append(&mut self.pending_images);
        self.pending_images = images;
        texts.retain(|t| !t.trim().is_empty());
        self.prefill(texts.join("\n\n"), window, cx);
    }

    fn remove_queued(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.queued.len() {
            self.queued.remove(ix);
            cx.notify();
        }
    }

    /// Keep the dropped files that are supported images (deduplicated).
    fn handle_external_drop(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        self.add_image_paths(paths.paths(), cx);
    }

    /// A new conversation with nothing in it yet: the composer sits centered.
    pub(crate) fn is_fresh_chat(&self) -> bool {
        self.kind.is_some() && self.history_ready && self.transcript.items.is_empty() && !self.is_busy()
    }

    /// "+" in the composer: pick images to attach.
    fn pick_images(&mut self, cx: &mut Context<Self>) {
        if self.agent().is_none() {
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

    pub(crate) fn add_image_paths(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if self.agent().is_none() {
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
        let named = crate::mention::find(&text);
        // A word added while the agent works, or reports coming back, call nobody off.
        if !named.is_empty() || !self.is_busy() && crate::delegate::reported(&text).is_none() {
            self.named = (crate::usage::now_ms(), named);
        }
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
        self.turn_started_ms = self.last_activity_ms;
        self.turn_took_ms = None;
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
        self.open_turns.retain(|i| *i < prepared.ix);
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
        let mut activity = crate::activity::activity_for(&self.transcript);
        if let (Some(a), Some(took)) = (activity.as_mut(), self.turn_took_ms)
            && a.phase == crate::activity::Phase::Done
            && took >= 1_000
        {
            a.label = tr!("Terminé en {}", "Done in {}", crate::running::duration_label(took));
        }
        let since = self.turn_started_ms;
        let avatar_key = self
            .project
            .as_ref()
            .map(|p| crate::avatar::project_avatar_key(&p.path.to_string_lossy(), &p.name))
            .unwrap_or_else(|| "agentdeck".into());
        let kind = self.kind;
        self.working.update(cx, |w, cx| w.sync(status, activity, since, kind, avatar_key, cx));
    }

    pub(crate) fn approve(&mut self, request_id: String, decision: ApprovalDecision, cx: &mut Context<Self>) {
        let ask = self.transcript.items.iter().rev().find_map(|i| match i {
            Item::Approval { request_id: id, ask, .. } if *id == request_id => Some(ask.clone()),
            _ => None,
        });
        let decision = match (ask, decision) {
            // A plain yes answers nothing.
            (Some(session::Ask::Questions { .. }), ApprovalDecision::Allow | ApprovalDecision::AllowForSession) => return,
            (Some(session::Ask::Questions { .. }), ApprovalDecision::Deny { message: None }) => {
                ApprovalDecision::Deny { message: Some("The user closed the questions without answering.".into()) }
            }
            // The mode of what follows is set first, so the agent leaves the plan straight into it.
            (Some(session::Ask::Plan(_)), decision @ (ApprovalDecision::Allow | ApprovalDecision::AllowForSession)) => {
                self.permission = match (decision, self.permission) {
                    (ApprovalDecision::AllowForSession, _) => PermissionLevel::Ask,
                    (_, PermissionLevel::AllowAll) => PermissionLevel::AllowAll,
                    _ => PermissionLevel::AcceptEdits,
                };
                self.send_command(Command::SetPermission { permission: self.permission });
                ApprovalDecision::Allow
            }
            (_, decision) => decision,
        };
        let allowed = !matches!(decision, ApprovalDecision::Deny { .. });
        self.deny_note = false;
        self.answering = None;
        self.transcript.resolve_approval(&request_id, allowed);
        self.send_command(Command::Approve { request_id, decision });
        self.sync_transcript_view(cx);
        cx.notify();
    }

    pub(crate) fn interrupt(&mut self, cx: &mut Context<Self>) {
        self.send_command(Command::Interrupt);
        cx.emit(PaneEvent::Interrupted);
        self.hold_queue();
        self.named = Default::default();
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
        self.solo = false;
        self.parent = None;
        self.given_title = None;
        self.last_activity_ms = None;
        self.turn_started_ms = None;
        self.turn_took_ms = None;
        self.completions = None;
        self.pending_images.clear();
        self.queued.clear();
        self.queue_held = false;
        self.user_edit = None;
        self.pending_edit = None;
        self.copied_user = None;
        self.transcript = Transcript::default();
        self.models = offered_models(self.draft_agent);
        self.transcript.model = settings::resolve_session_model(self.draft_agent, None, false);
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
        let kind = self.agent()?;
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
            // Agents, then files; an empty list (scan still running) just shows "No match".
            let mut files = completion::filter(&self.project_files, &token);
            files.truncate(MAX_FILE_ROWS);
            // An agent at work for another one cannot call more of them.
            let mut items = if self.solo { Vec::new() } else { crate::mention::offered(&self.mentionable, &token.query) };
            if !self.solo && self.arena.is_none() {
                items.extend(crate::arena_mention::offered(&token.query));
            }
            items.append(&mut files);
            items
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
            let mut insert = item.insert.clone();
            // Named right after `@arena`, an agent runs in it.
            if let Some(arena) = &mut self.arena
                && let Some(named) = crate::mention::find(&insert).first()
            {
                let text = self.input.read(cx).value();
                let after = crate::arena_mention::find(&text).and_then(|at| text.get(at.end..token.start));
                if after.is_some_and(|between| between.trim().is_empty()) {
                    arena.name(ArenaSlot { kind: named.kind, model: named.asked_model().map(Into::into) });
                    insert = String::new();
                }
            }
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
        if self.agent().is_none() {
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
        self.model_tab = self.agent();
        self.model_search.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    /// Models the menu lists: the tab's agent, narrowed by the search.
    fn listed_models(&self, cx: &App) -> Vec<ModelInfo> {
        let Some(tab) = self.model_tab.or(self.agent()) else { return Vec::new() };
        let models = if Some(tab) == self.agent() { self.models.clone() } else { offered_models(tab) };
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
        let Some(tab) = self.model_tab.or(self.agent()) else { return };
        if Some(tab) == self.agent() {
            self.pick_model(model, window, cx);
            return;
        }
        if self.kind.is_none() {
            self.overlay = ComposerOverlay::Closed;
            self.set_draft_agent(tab, Some(&model), window, cx);
            self.focus_input(window, cx);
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

    /// The empty composer says who will answer, and what the first character can do.
    fn name_model_in_placeholder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.kind.unwrap_or(self.draft_agent);
        let name = self.model_name().unwrap_or_else(|| theme::agent_name(kind).to_string());
        let short = self.composer_w() < ROOMY_W;
        self.short_placeholder = Some(short);
        let text = if short { tr!("Demande à {name}", "Ask {name}") } else { tr!("Demande à {name}. @ fichiers et agents, / commandes, ! terminal", "Ask {name}. @ files and agents, / commands, ! terminal") };
        self.input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
    }

    /// Width of the composer when it was last drawn; wide until then.
    fn composer_w(&self) -> f32 {
        self.field_bounds.get().map_or(ROOMY_W, |b| f32::from(b.size.width))
    }

    /// Display name of the session's model, once known.
    pub(crate) fn model_name(&self) -> Option<String> {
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
            .unwrap_or_else(|| match self.agent() {
                Some(AgentKind::Codex) => vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                Some(AgentKind::Cursor | AgentKind::Copilot) => Vec::new(),
                _ => vec!["low".into(), "medium".into(), "high".into(), "max".into()],
            })
    }

    pub(crate) fn pick_model(&mut self, model: String, window: &mut Window, cx: &mut Context<Self>) {
        self.transcript.model = Some(model);
        self.overlay = ComposerOverlay::Closed;
        if self.kind.is_none() || self.is_fresh_chat() {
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
        let dim = self.multi && !self.focused;
        let has_session = self.kind.is_some();
        // The project's planet leads; it gives way to what needs the user's eye.
        let project = self.project.as_ref().or(self.suggested.as_ref());
        let lead: Option<AnyElement> = match self.transcript.status {
            Status::Working => Some(
                div()
                    .flex_none()
                    .size(px(12.))
                    .child(Spinner::new().xsmall().color(theme::text_muted()))
                    .into_any_element(),
            ),
            Status::WaitingApproval => Some(ui::dot(theme::amber(), 8.).into_any_element()),
            Status::Error => Some(ui::dot(theme::red(), 8.).into_any_element()),
            _ => project.map(|p| planet(p, 18.).into_any_element()),
        };
        let chip = div()
            .h_flex()
            .items_center()
            .gap_2()
            .h(px(28.))
            .pl_1()
            .min_w_0()
            .max_w(px(560.))
            .text_size(px(theme::TEXT_UI))
            .child(div().flex_none().w(px(18.)).h_flex().justify_center().children(lead))
            .when_some(project, |d, p| {
                d.child(div().flex_none().max_w(px(180.)).truncate().text_color(theme::text_muted()).child(p.name.clone()))
                    .child(div().flex_none().text_color(theme::text_faint()).child("/"))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(if dim || !has_session { theme::text_faint() } else { theme::text() })
                    .child(self.title()),
            );

        let worktree_pill = (self.worktree.is_some() && self.parent.is_none()).then(|| {
            // The branch is under the composer; the card of an Arena candidate says the rest.
            let label = self.worktree_stat.pill();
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
                .text_color(theme::text_muted())
                .tooltip(t("Plus d'actions", "More actions"))
                .dropdown_menu(move |menu, _, _| {
                    let this = this.clone();
                    menu.item(PopupMenuItem::new(t("Supprimer la conversation", "Delete chat")).on_click(move |_, _, cx| {
                        this.update(cx, |p, cx| {
                            let conv = p.conversation_record();
                            p.close_session(cx);
                            cx.emit(PaneEvent::Close(conv));
                        })
                        .ok();
                    }))
                })
        });
        let back = self.lead.clone().map(|(id, _)| {
            ui::outline_button(("lead-top", self.index), t("← Session principale", "← Main session"))
                .debug_selector(|| "lead-top".into())
                .flex_none()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PaneEvent::OpenMember(Place::Stored(id.clone())))))
        });
        // In a split, each pane can leave it or take the whole page.
        let split = self.multi.then(|| {
            // Without this the click would first give the focus to the pane it closes.
            let quiet = |b: Stateful<Div>| b.size(px(24.)).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
            let ix = self.index;
            div()
                .h_flex()
                .items_center()
                .child(
                    quiet(ui::icon_button(("pane-alone", ix), "maximize-2", t("Afficher seul", "Show alone")))
                        .debug_selector(move || format!("pane-alone-{ix}"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::ShowAlone))),
                )
                .child(
                    quiet(ui::icon_button(("pane-hide", ix), "x", t("Fermer le volet, garder la conversation", "Close the pane, keep the chat")))
                        .debug_selector(move || format!("pane-hide-{ix}"))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Hide))),
                )
        });
        div()
            .h_flex()
            .items_center()
            .justify_between()
            .gap_2()
            .w_full()
            .child(div().h_flex().items_center().gap_2().min_w_0().children(back).child(chip).children(worktree_pill))
            .child(div().flex_none().h_flex().items_center().children(menu).children(split))
            .into_any_element()
    }

    /// Nothing said yet: the project's planet, a question and the composer, centered.
    fn render_hero(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let page = div().flex_1().min_h_0().v_flex().justify_center().pb(px(72.));
        let Some(project) = self.project.as_ref().or(self.suggested.as_ref()) else {
            return page
                .items_center()
                .gap_3()
                .child(div().text_size(px(20.)).child(t("Ajoute un projet pour commencer", "Add a project to get started")))
                .child(
                    div()
                        .text_color(theme::text_muted())
                        .child(t("Choisis un dossier : tes agents travailleront dedans.", "Pick a folder: your agents will work in it.")),
                )
                .child(
                    ui::primary_button(("empty-add-project", self.index), t("Choisir un dossier", "Pick a folder"), true)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::AddProject))),
                )
                .into_any_element();
        };
        // Why the session of this draft could not start.
        let problem = self.transcript.items.iter().rev().find_map(|i| match i {
            Item::SystemNotice(t) | Item::Error(t) if self.kind.is_none() => Some(t.clone()),
            _ => None,
        });
        page.child(
            div()
                .w_full()
                .v_flex()
                .items_center()
                .gap_3()
                .px_4()
                .pb_5()
                .relative()
                .child(measure(&self.above_bounds))
                .child(planet(project, 60.))
                .child(
                    div()
                        .h_flex()
                        .flex_wrap()
                        .justify_center()
                        .gap(px(6.))
                        .text_size(px(20.))
                        .text_color(theme::text_muted())
                        .child(t("Que veux-tu faire dans", "What do you want to do in"))
                        .child(div().text_color(theme::text()).child(tr!("{} ?", "{}?", project.name))),
                ),
        )
        .child(self.render_composer(window, cx))
        .when_some(problem, |d, text| {
            d.child(
                div().w_full().h_flex().justify_center().px_4().child(
                    div()
                        .w_full()
                        .max_w(px(theme::CONTENT_MAX_W))
                        .px_2()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::red())
                        .child(text),
                ),
            )
        })
        .into_any_element()
    }

    /// The request waiting for a yes: who wants what, exactly what would run, and the answers.
    fn render_approval_bar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let pending = |i: &&Item| matches!(i, Item::Approval { state: ApprovalState::Pending, .. });
        let n = self.transcript.items.iter().filter(pending).count();
        let Item::Approval { request_id, tool, description, why, ask, .. } = self.transcript.items.iter().rfind(pending)? else { return None };
        let plan = matches!(ask, session::Ask::Plan(_));
        let agent = self.kind.map(theme::agent_name).unwrap_or("Agent");
        // Folded only when it would fill the chat: what is not seen is not agreed to.
        const LINES: usize = 8;
        let long = description.lines().count() > LINES || description.chars().count() > 700;
        let answer = |name: &'static str, label: &'static str, key: &'static str, decision: ApprovalDecision| {
            let id = request_id.clone();
            div()
                .id((name, self.index))
                .debug_selector(move || name.into())
                .flex_none()
                .h_flex()
                .items_center()
                .gap_1p5()
                .h(px(28.))
                .px_2p5()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.approve(id.clone(), decision.clone(), cx)))
                .child(label)
                .child(div().text_size(px(theme::TEXT_TINY)).opacity(0.5).child(key))
        };
        let quiet = |d: Stateful<Div>| d.text_color(theme::text_muted()).hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()));
        let allow = match (plan, self.permission) {
            (false, _) => t("Autoriser", "Allow"),
            (_, PermissionLevel::AllowAll) => t("Valider", "Approve"),
            _ => t("Valider, modifs auto", "Approve, auto edit"),
        };
        let head = div()
            .h_flex()
            .items_center()
            .gap_2()
            .child(icon(crate::ask::request_icon(tool)).size_4().flex_none().text_color(theme::amber()))
            .child(div().flex_none().child(format!("{agent} {}", crate::ask::request_label(tool))))
            .child(div().flex_1().min_w_0().truncate().text_color(theme::text_faint()).children(why.clone()))
            .when(n > 1, |d| d.child(div().flex_none().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(format!("1 / {n}"))));
        let what = (!plan && !description.is_empty()).then(|| {
            div()
                .id(("approval-what", self.index))
                .debug_selector(|| "approval-what".into())
                .w_full()
                .px_2p5()
                .py_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .bg(theme::bg_field())
                .font_family(theme::MONO)
                .text_size(px(theme::TEXT_SMALL))
                .line_height(relative(1.5))
                .map(|d| match long && !self.approval_expanded {
                    true => d.line_clamp(LINES).child(format!("{}…", description.lines().take(LINES).collect::<Vec<_>>().join("\n"))),
                    false => d.max_h(px(240.)).overflow_y_scroll().child(description.clone()),
                })
        });
        let link = |id: &'static str, label: &'static str| {
            div()
                .id((id, self.index))
                .flex_none()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_faint())
                .hover(|d| d.text_color(theme::text()))
                .cursor_pointer()
                .child(label)
        };
        let more = long.then(|| {
            link("approval-expand", if self.approval_expanded { t("Réduire", "Show less") } else { t("Tout afficher", "Show all") }).on_click(cx.listener(|this, _, _, cx| {
                this.approval_expanded = !this.approval_expanded;
                cx.notify();
            }))
        });
        let note = link("deny-note", if self.deny_note { t("Écris le motif, puis ↵", "Type the reason, then ↵") } else { t("Refuser avec un motif…", "Deny with a reason…") }).on_click(cx.listener(
            |this, _, window, cx| {
                this.deny_note = true;
                this.focus_input(window, cx);
                cx.notify();
            },
        ));
        let foot = div()
            .h_flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .child(div().flex_1().h_flex().items_center().gap_3().pl_0p5().child(note).children(more))
            .child(quiet(answer("deny-bar", t("Refuser", "Deny"), "Esc", ApprovalDecision::Deny { message: None })))
            .child(quiet(answer(
                "session-bar",
                if plan { t("Valider, demander à chaque fois", "Approve, ask every time") } else { t("Autoriser pour la session", "Allow for this session") },
                t("⇧↵", "⇧↵"),
                ApprovalDecision::AllowForSession,
            )))
            .child(answer("allow-bar", allow, "↵", ApprovalDecision::Allow).ml_1().bg(theme::primary()).text_color(theme::on_primary()));
        Some(
            self.above_composer(
                div()
                    .v_flex()
                    .gap_2p5()
                    .p_3()
                    .rounded(px(theme::RADIUS_CARD))
                    .bg(theme::bg_raised())
                    .border_1()
                    .border_color(theme::border())
                    .text_size(px(theme::TEXT_UI))
                    .child(head)
                    .children(what)
                    .child(foot),
            ),
        )
    }

    fn render_model_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.overlay != ComposerOverlay::Model {
            return None;
        }
        let kind = self.agent()?;
        let tab = self.model_tab.unwrap_or(kind);
        let selectable = tab == kind || self.kind.is_none() || self.is_fresh_chat();
        let current = self.transcript.model.clone().unwrap_or_default();
        let rail = div()
            .flex_none()
            .v_flex()
            .gap_1()
            .p_1p5()
            .bg(theme::white(0.04))
            .border_r_1()
            .border_color(theme::border())
            .children(self.offered_agents.iter().copied().enumerate().map(|(i, k)| {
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
        // The composer of an empty chat sits mid-window: the menu takes the room there is above it.
        let above = self.field_bounds.get().map_or(400.0, |f| f32::from(f.top()) - theme::TOPBAR_H);
        let list_h = (above - 72.0).clamp(160.0, 300.0);
        Some(
            div()
                .id(("model-popover", self.index))
                .debug_selector(|| "model-popover".into())
                .absolute()
                .left(px(self.popover_left_of(&self.model_pill_bounds, MODEL_POPOVER_W)))
                .bottom(relative(1.))
                .mb_2()
                .w(px(MODEL_POPOVER_W))
                .max_w_full()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .v_flex()
                .overflow_hidden()
                .map(ui::floating)
                .occlude()
                .child(div().w_full().h(px(list_h)).flex().child(rail).child(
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
                                .child(ui::kbd(t("⌘/", "⌘/"))),
                        )
                        .child(list),
                ))
                .child(
                    div()
                        .w_full()
                        .flex_none()
                        .p_2()
                        .border_t_1()
                        .border_color(theme::border())
                        .child(self.effort_slider.clone()),
                )
                .into_any_element(),
        )
    }

    /// Height free above what must stay visible: the message box, or the question of an empty chat.
    pub(crate) fn room_for_card(&self) -> Option<f32> {
        let above = self.above_bounds.get()?;
        let end = if self.is_fresh_chat() || self.kind.is_none() { above.top() } else { above.bottom() };
        Some(f32::from(end) - theme::TOPBAR_H)
    }

    /// Lined up with its button, or as close as the composer's right edge allows.
    fn popover_left_of(&self, pill: &Cell<Option<Bounds<Pixels>>>, menu_w: f32) -> f32 {
        let (Some(pill), Some(field)) = (pill.get(), self.field_bounds.get()) else { return 0.0 };
        popover_left(f32::from(pill.left() - field.left()), f32::from(field.size.width), menu_w)
    }

    fn render_permission_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.overlay != ComposerOverlay::Permission {
            return None;
        }
        let rows = composer_menu::permission_choices().iter().enumerate().map(|(i, choice)| {
            let level = choice.level;
            let active = level == self.permission;
            let tint = permission_tint(level);
            div()
                .id(("perm-row", self.index * 8 + i))
                .debug_selector(move || format!("perm-row-{i}"))
                .h_flex()
                .items_center()
                .gap_2p5()
                .p_1p5()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .when(active, |d| d.bg(theme::bg_selected()))
                .hover(|d| d.bg(theme::bg_hover()))
                .on_click(cx.listener(move |this, _, _, cx| this.set_permission(level, cx)))
                .child(
                    div()
                        .flex_none()
                        .size(px(30.))
                        .rounded(px(8.))
                        .bg(tint.opacity(0.14))
                        .h_flex()
                        .items_center()
                        .justify_center()
                        .child(icon(choice.icon).size_4().text_color(tint)),
                )
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .v_flex()
                        .line_height(relative(1.35))
                        .child(div().text_size(px(theme::TEXT_UI)).text_color(theme::text()).child(choice.label))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(theme::text_muted())
                                .child(choice.hint),
                        ),
                )
                .when(active, |d| d.child(icon("check").size_4().flex_none().mr_1().text_color(theme::text())))
        });
        Some(
            div()
                .id(("perm-popover", self.index))
                .absolute()
                .left(px(self.popover_left_of(&self.perm_pill_bounds, PERMISSION_POPOVER_W)))
                .bottom(relative(1.))
                .mb_2()
                .w(px(PERMISSION_POPOVER_W))
                .max_w_full()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .v_flex()
                .gap_0p5()
                .p_1p5()
                .map(ui::floating)
                .occlude()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .px_1p5()
                        .pt_0p5()
                        .pb_1()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(t("Permissions de l'agent", "Agent permissions"))
                        .child(ui::kbd(t("⇧⇥", "⇧⇥"))),
                )
                .children(rows)
                .into_any_element(),
        )
    }

    /// Git branch the agent works on, under the composer.
    fn render_branch(&self) -> Option<impl IntoElement + use<>> {
        let dir = self.session_cwd().or_else(|| self.suggested.as_ref().map(|p| p.path.clone()))?;
        let branch = crate::data::checked_out(&dir)?;
        let tip = SharedString::from(tr!("Branche git : {branch}", "Git branch: {branch}"));
        Some(
            div()
                .id(("branch", self.index))
                .debug_selector(|| "branch".into())
                .h_flex()
                .items_center()
                .gap_1p5()
                .max_w_full()
                .px_3()
                .pt_1p5()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .tooltip(move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                .child(icon("git-branch").size_3p5().flex_none())
                .child(div().min_w_0().truncate().child(crate::data::short_branch(&branch))),
        )
    }

    /// Who works for this conversation, above the composer: their marks, how many, and the list on click.
    fn render_team(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let mut team = self.members();
        // The provider's own leave once done: the transcript tells the rest.
        team.retain(|m| m.phase.running() || m.phase == TaskPhase::Waiting || m.place != Place::Inside);
        if team.is_empty() {
            return None;
        }
        let states = [
            (TaskPhase::Asking, t("à valider", "to approve"), theme::amber()),
            (TaskPhase::Working, t("en cours", "working"), theme::blue()),
            (TaskPhase::Waiting, t("en attente", "queued"), theme::text_muted()),
        ];
        let mut words: Vec<Div> = Vec::new();
        for (phase, word, color) in states {
            let n = team.iter().filter(|m| m.phase == phase).count();
            if n > 0 {
                words.push(div().flex_none().text_color(color).child(format!("{n} {word}")));
            }
        }
        if words.is_empty() {
            words.push(div().text_color(theme::green()).child(t("Terminé", "Done")));
        }
        let marks: Vec<AgentKind> = team.iter().map(|m| m.kind).collect();
        let s = if team.len() > 1 { "s" } else { "" };
        let open = self.team_open;
        let head = div()
            .id(("team", self.index))
            .debug_selector(|| "team".into())
            .h(px(48.))
            .px_3()
            .h_flex()
            .items_center()
            .gap_2p5()
            .cursor_pointer()
            .text_size(px(theme::TEXT_UI))
            .on_click(cx.listener(|this, _, _, cx| {
                this.team_open = !this.team_open;
                cx.notify();
            }))
            .child(ui::agent_stack(&marks, 3, 26.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .v_flex()
                    .line_height(relative(1.3))
                    .child(div().font_weight(FontWeight::MEDIUM).child(tr!("{} sous-agent{s}", "{} subagent{s}", team.len())))
                    .child(div().h_flex().gap_2().text_size(px(theme::TEXT_SMALL)).children(words)),
            )
            .child(icon(if open { "chevron-down" } else { "chevron-up" }).size_3().text_color(theme::text_faint()));
        let rows = open.then(|| {
            let rows = team.into_iter().enumerate().map(|(i, m)| {
                let place = m.place.clone();
                let row = member_row(("team-member", self.index * 1_000 + i), &m).debug_selector(move || format!("team-{i}"));
                row.when(place != Place::Inside, |d| {
                    d.on_click(cx.listener(move |_, _, _, cx| cx.emit(PaneEvent::OpenMember(place.clone()))))
                })
            });
            div().id(("team-list", self.index)).v_flex().max_h(px(200.)).overflow_y_scroll().p_1().border_b_1().border_color(theme::border()).children(rows)
        });
        Some(
            div()
                .w_full()
                .v_flex()
                .rounded(px(theme::RADIUS_CARD))
                .bg(theme::bg_raised())
                .border_1()
                .border_color(theme::border())
                .overflow_hidden()
                .children(rows)
                .child(head),
        )
    }

    /// The way back to the conversation this one works for.
    fn render_lead(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let (id, title) = self.lead.clone()?;
        Some(
            div()
                .id(("lead", self.index))
                .debug_selector(|| "lead".into())
                .h(px(48.))
                .px_3()
                .h_flex()
                .items_center()
                .gap_2p5()
                .rounded(px(theme::RADIUS_CARD))
                .bg(theme::bg_raised())
                .border_1()
                .border_color(theme::border_strong())
                .cursor_pointer()
                .text_size(px(theme::TEXT_UI))
                .hover(|d| d.bg(theme::bg_selected()))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PaneEvent::OpenMember(Place::Stored(id.clone())))))
                .child(icon("arrow-left").size_4().flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .v_flex()
                        .line_height(relative(1.3))
                        .child(div().font_weight(FontWeight::MEDIUM).child(t("Revenir à la session principale", "Back to the main session")))
                        .child(
                            div()
                                .truncate()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(theme::text_muted())
                                .child(crate::mention::plain(&title)),
                        ),
                ),
        )
    }

    /// What will be sent next, above the composer.
    fn render_queue(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let rows = self.queued.iter().enumerate().map(|(i, message)| {
            let line = crate::mention::plain(&message.text).split_whitespace().collect::<Vec<_>>().join(" ");
            let images = message.images.len();
            let id = self.index * 1_000 + i;
            div()
                .w_full()
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(28.))
                .flex_none()
                .child(icon("clock-3").size_3p5().flex_none().text_color(theme::text_faint()))
                .child(div().flex_1().min_w_0().truncate().child(line))
                .when(images > 0, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .text_color(theme::text_faint())
                            .child(icon("image").size_3())
                            .child(images.to_string()),
                    )
                })
                .child(
                    ui::icon_button(("queued-edit", id), "pencil", t("Reprendre dans la barre", "Edit in the message box"))
                        .size(px(24.))
                        .debug_selector(move || format!("queued-edit-{i}"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if i < this.queued.len() {
                                this.unqueue(i..i + 1, window, cx);
                                this.focus_input(window, cx);
                            }
                        })),
                )
                .child(
                    ui::icon_button(("queued-remove", id), "x", t("Retirer", "Remove"))
                        .size(px(24.))
                        .debug_selector(move || format!("queued-remove-{i}"))
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_queued(i, cx))),
                )
        });
        div()
            .id(("queue", self.index))
            .w_full()
            .max_h(px(124.))
            .overflow_y_scroll()
            .v_flex()
            .pl_3()
            .pr_2()
            .py_1()
            .rounded(px(theme::RADIUS_CARD))
            .bg(theme::composer_fill())
            .border_1()
            .border_color(theme::border_faint())
            .text_size(px(theme::TEXT_UI))
            .text_color(theme::text_muted())
            .children(rows)
    }

    fn render_composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let busy = self.is_busy();
        let input_value = self.input.read(cx).value();
        let has_text = !input_value.trim().is_empty() || !self.pending_images.is_empty();
        let bash_line = matches!(bash::parse_composer(&input_value), ComposerLine::Bash { .. }) && self.project.is_some();
        let kind = self.agent();
        let model_label = self.model_name().unwrap_or_else(|| t("Modèle par défaut", "Default model").to_string());

        let model_pill = kind.map(|k| {
            let open = self.overlay == ComposerOverlay::Model;
            toolbar_button(("model-pill", self.index), open)
                .min_w_0()
                .rounded_full()
                .text_color(theme::text())
                .debug_selector(|| "model-pill".into())
                .tooltip(ui::tip(t("Modèle et effort  ⌘/", "Model and effort  ⌘/")))
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                    this.toggle_model_popover(window, cx);
                    // Keep the focus the menu just gave to its search field.
                    window.prevent_default();
                    cx.stop_propagation();
                }))
                .child(ui::agent_logo(k, 14.))
                .child(div().min_w_0().truncate().child(model_label))
                .when(!self.effort.is_empty() && self.composer_w() >= SNUG_W, |d| {
                    d.child(div().flex_none().text_color(theme::text_muted()).child(effort_label(&self.effort)))
                })
                .child(icon("chevron-down").size_3().flex_none().text_color(theme::text_faint()))
        });
        let accent = kind.map(theme::agent_color).unwrap_or_else(theme::violet);
        let efforts = self.current_efforts();
        let model_known = self.transcript.model.is_some();
        self.effort_slider.update(cx, |slider, _| slider.sync(efforts, &self.effort, model_known, busy, accent));
        // Split panes get narrow: what matters least leaves first.
        let width = self.composer_w();
        let roomy = width >= ROOMY_W;
        let attach = ui::icon_button(("attach", self.index), "plus", t("Joindre une image", "Attach an image"))
            .on_click(cx.listener(|this, _, _, cx| this.pick_images(cx)));
        let context_pill = self.transcript.context.filter(|_| kind.is_some() && width >= SNUG_W).map(|c| {
            let label = c.token_label();
            let tip = tr!("Contexte : {} tokens, {} % de la fenêtre", "Context: {} tokens, {}% of the window", c.used_tokens, c.percent());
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
            div().w_full().h_flex().flex_wrap().gap_2().px_1().pt_1().children(
                self.pending_images.iter().enumerate().map(|(i, image)| {
                    let path = image.path.clone();
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    div()
                        .relative()
                        .flex_none()
                        .child(
                            div()
                                .id(("image-chip-open", self.index * 1_000 + i))
                                .size(px(56.))
                                .rounded(px(theme::RADIUS_CONTROL))
                                .overflow_hidden()
                                .border_1()
                                .border_color(theme::border())
                                .bg(theme::white(0.06))
                                .cursor_pointer()
                                .tooltip(move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(name.clone()).build(window, cx)
                                })
                                .child(img(path.clone()).size_full().object_fit(ObjectFit::Cover))
                                .on_click(move |_, window, cx| crate::media_viewer::open(&path, window, cx)),
                        )
                        .child(
                            div()
                                .id(("image-chip-remove", self.index * 1_000 + i))
                                .absolute()
                                .top(px(-5.))
                                .right(px(-5.))
                                .size(px(18.))
                                .rounded_full()
                                .h_flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .bg(theme::primary())
                                .text_color(theme::on_primary())
                                .tooltip(ui::tip(t("Retirer l'image", "Remove image")))
                                .on_click(cx.listener(move |this, _, _, cx| this.remove_pending_image(i, cx)))
                                .child(icon("x").size_3()),
                        )
                }),
            )
        });
        let perm = composer_menu::permission_choice(self.permission);
        let perm_pill = toolbar_button(("perm-pill", self.index), self.overlay == ComposerOverlay::Permission)
            .flex_none()
            .rounded_full()
            .text_color(permission_tint(self.permission))
            .tooltip(ui::tip(t("Permissions de l'agent  ⇧⇥", "Agent permissions  ⇧⇥")))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                this.toggle_permission_popover(cx);
                cx.stop_propagation();
            }))
            .child(icon(perm.icon).size_3p5())
            .when(width >= TIGHT_W, |d| d.child(perm.label));

        let stop = busy.then(|| {
            // Next to a message ready to go, the stop steps back.
            let fill = if has_text { theme::text_muted() } else { theme::primary() };
            ui::composer_action(("stop", self.index), "square", t("Arrêter", "Stop"), fill)
                .ml_1()
                .on_click(cx.listener(|this, _, _, cx| this.interrupt(cx)))
        });
        // While the agent works, a message typed here waits for the end of the turn.
        let button = if bash_line || has_text {
            let tip = if busy && !bash_line { t("Mettre en attente  ↵", "Queue  ↵") } else { t("Envoyer  ↵", "Send  ↵") };
            ui::composer_action(("send", self.index), "arrow-up", tip, theme::primary())
                .on_click(cx.listener(|this, _, window, cx| this.send(window, cx)))
        } else {
            ui::composer_idle(("send", self.index))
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

        let draft = self.kind.is_none();
        let isolate = self.isolate_next;
        let can_isolate = draft && self.suggested.as_ref().is_some_and(|p| worktree::in_git_folder(&p.path));
        let isolate_pill = can_isolate.then(|| {
            toolbar_button(("isolate-toggle", self.index), false)
                .flex_none()
                .rounded_full()
                .when(isolate, |d| d.bg(theme::bg_selected()).text_color(theme::text()))
                .tooltip(ui::tip(t("Travaille dans une copie du projet, à fusionner ensuite", "Works in a copy of the project, to merge afterwards")))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.isolate_next = !this.isolate_next;
                    cx.notify();
                }))
                .child(icon(if isolate { "check" } else { "folder-git-2" }).size_3p5().flex_none())
                .when(roomy, |d| d.child("Worktree"))
        });

        // One card: the text, then what frames the work on the left, who answers on the right.
        let card = ui::composer_card(self.focused)
            .id(("composer", self.index))
            .debug_selector(|| "composer".into())
            .cursor_text()
            .on_click(cx.listener(|this, _, window, cx| this.focus_input(window, cx)))
            .drag_over::<ExternalPaths>(|s, _, _, _| s.border_color(theme::primary()))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.handle_external_drop(paths, cx)))
            .children(image_chips)
            .child(ui::composer_text(&self.input))
            .child(
                div()
                    .w_full()
                    .h_flex()
                    .items_center()
                    .gap_0p5()
                    .child(attach.rounded_full())
                    .child(div().relative().flex_none().child(perm_pill).child(measure(&self.perm_pill_bounds)))
                    .children(isolate_pill)
                    .child(div().flex_1())
                    .children(context_pill)
                    .children(model_pill.map(|pill| {
                        div().relative().min_w_0().h_flex().child(pill).child(measure(&self.model_pill_bounds))
                    }))
                    .when(listening, |d| {
                        d.child(div().px_1().text_size(px(theme::TEXT_SMALL)).text_color(theme::red()).child(t("Écoute…", "Listening…")))
                    })
                    .child(mic.rounded_full())
                    .children(stop)
                    .when(!busy || has_text, |d| d.child(button.ml_1())),
            );

        let queue = (!self.queued.is_empty()).then(|| self.render_queue(cx));
        // Enter was read by the field: left alone, it would also type a line break in a message that stays.
        let field = div().on_action(|_: &gpui_kit::component::input::Enter, _, _| {}).w_full().v_flex().gap(px(6.)).children(self.render_lead(cx)).children(self.render_team(cx)).children(queue).children(self.arena.as_ref().map(|a| crate::arena_mention::band(a, self.index, cx))).child(card).when_some(blocked, |d, message| {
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
                )
                .child(div().w_full().h_flex().children(self.render_branch())),
        )
    }
}
/// One agent of a team: its mark, what it does, how it stands.
pub(crate) fn member_row(id: impl Into<ElementId>, member: &Member) -> Stateful<Div> {
    let color = match member.phase {
        TaskPhase::Waiting => theme::text_faint(),
        TaskPhase::Working => theme::blue(),
        TaskPhase::Asking => theme::amber(),
        TaskPhase::Done => theme::green(),
        TaskPhase::Failed => theme::red(),
        TaskPhase::Stopped => theme::text_faint(),
    };
    let since = match member.phase {
        TaskPhase::Waiting => Some(t("En attente", "Queued").to_string()),
        phase => phase.running().then(|| crate::running::elapsed_label(member.started_at_ms, crate::usage::now_ms())),
    };
    let model = member.model.as_ref().map(|m| crate::mention::model_name(member.kind, m));
    div()
        .id(id)
        .h(px(30.))
        .px_2()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .gap_2()
        .text_size(px(theme::TEXT_UI))
        .when(member.place != Place::Inside, |d| d.cursor_pointer().hover(|d| d.bg(theme::bg_hover())))
        .child(ui::agent_logo(member.kind, 14.))
        .child(div().flex_1().min_w_0().truncate().child(member.label.clone()))
        .children(model.map(|m| div().flex_none().text_size(px(theme::TEXT_TINY)).text_color(theme::text_muted()).child(m)))
        .children(since.map(|t| div().flex_none().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(t)))
        .child(ui::dot(color, 6.))
}

/// Planet of `project`, at rest.
pub(crate) fn planet(project: &Project, size: f32) -> impl IntoElement + use<> {
    let key = avatar::project_avatar_key(&project.path.to_string_lossy(), &project.name);
    avatar::render_at(avatar::avatar_for_key(&key), avatar::AvatarPose::default(), avatar::AvatarCue::None, size)
}

/// Composer widths under which the toolbar drops the word "Worktree", then the effort and the
/// context, then the name of the permission.
const ROOMY_W: f32 = 520.0;
const SNUG_W: f32 = 440.0;
const TIGHT_W: f32 = 310.0;
const MODEL_POPOVER_W: f32 = 340.0;
const PERMISSION_POPOVER_W: f32 = 290.0;

/// Borderless button of the composer's toolbar.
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
    agentdeck_claude::should_auto_approve(level, tool, &serde_json::Value::Null)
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
        // The others report their live catalog right after start.
        AgentKind::Codex | AgentKind::Cursor | AgentKind::Copilot => Vec::new(),
    }
}

/// Live catalog of the CLI, preceded by the built-in models it does not list.
fn with_builtin_models(kind: AgentKind, live: Vec<ModelInfo>) -> Vec<ModelInfo> {
    let mut models = default_models(kind);
    models.retain(|m| !live.iter().any(|l| l.id == m.id));
    models.extend(live);
    models
}

/// Catalogs the CLIs reported since the app started.
static CATALOGS: std::sync::RwLock<Vec<(AgentKind, Vec<ModelInfo>)>> = std::sync::RwLock::new(Vec::new());

pub(crate) fn learn_models(kind: AgentKind, models: Vec<ModelInfo>) {
    let mut known = CATALOGS.write().unwrap_or_else(|e| e.into_inner());
    known.retain(|(k, _)| *k != kind);
    known.push((kind, models));
}

pub(crate) fn models_known(kind: AgentKind) -> bool {
    CATALOGS.read().unwrap_or_else(|e| e.into_inner()).iter().any(|(k, _)| *k == kind)
}

/// Models `kind` can start with: the built-in ones, then what its CLI reported.
pub(crate) fn offered_models(kind: AgentKind) -> Vec<ModelInfo> {
    let mut models = builtin_models(kind);
    let known = CATALOGS.read().unwrap_or_else(|e| e.into_inner());
    let live = known.iter().find(|(k, _)| *k == kind).map(|(_, live)| live.clone()).unwrap_or_default();
    for model in live {
        if !models.iter().any(|m| m.id == model.id) {
            // The entry that leaves the choice to the agent stays the default one.
            models.push(ModelInfo { is_default: false, ..model });
        }
    }
    models
}

fn builtin_models(kind: AgentKind) -> Vec<ModelInfo> {
    match default_models(kind) {
        models if !models.is_empty() => models,
        _ if !kind.keeps_history() => {
            vec![ModelInfo { id: "default".into(), display_name: t("Par défaut", "Default").into(), is_default: true, efforts: Vec::new() }]
        }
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
pub(crate) fn readable_model(id: &str) -> String {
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
        if std::mem::take(&mut self.queue_held) {
            self.unqueue(0..self.queued.len(), window, cx);
        }
        if self.pending_edit.is_some() && !self.is_busy() {
            if let Some(edit) = self.pending_edit.take() {
                self.apply_user_edit(edit, window, cx);
            }
        }
        self.sync_arena(cx);
        crate::mention::sync(&self.input, !self.solo, cx);
        if self.user_edit.is_some() {
            crate::mention::sync(&self.edit_input, false, cx);
        }
        // The pane was made wider or narrower: the placeholder keeps to what fits.
        if self.short_placeholder.is_some_and(|short| short != (self.composer_w() < ROOMY_W)) {
            self.name_model_in_placeholder(window, cx);
        }
        let has_session = self.kind.is_some();
        // The card of an Arena candidate, right above, already says all its header would.
        let candidate = self.worktree.as_ref().is_some_and(|wt| wt.branch.starts_with("agentdeck/arena-"));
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
                if this.overlay == ComposerOverlay::Closed
                    && this.user_edit.is_none()
                    && this.input.read(cx).value().is_empty()
                    && let Some(n) = crate::ask::digit(&ev.keystroke)
                    && this.pending_questions().is_some()
                {
                    this.pick_option(n - 1, cx);
                    cx.stop_propagation();
                    return;
                }
                // In the model menu, Enter belongs to the search field.
                if ev.keystroke.key == "enter"
                    && this.overlay != ComposerOverlay::Model
                    && let Some(id) = this.pending_approval()
                    && this.input.read(cx).value().trim().is_empty()
                {
                    if this.pending_questions().is_some() {
                        this.next_question(cx);
                    } else if this.deny_note {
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
            .when(self.multi && !candidate, |d| {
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
            .child(if self.is_fresh_chat() || !has_session {
                self.render_hero(window, cx)
            } else {
                let (left, right) = self.text_margins.unwrap_or_default();
                div()
                    .flex_1()
                    .min_h_0()
                    .v_flex()
                    .pl(px(left))
                    .pr(px(right))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .v_flex()
                            .child(self.render_messages(cx))
                            .child(measure(&self.above_bounds)),
                    )
                    .children(self.render_tasks(cx))
                    .children(self.render_questions(cx).or_else(|| self.render_approval_bar(cx)))
                    .child(self.render_composer(window, cx))
                    .into_any_element()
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
