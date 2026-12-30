//! Root view: owns projects, panes, layout and focus; routes sidebar actions to panes.

use crate::i18n::{t, Language};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use std::time::{Duration, Instant};

use agentdeck_claude::ClaudeBackend;
use agentdeck_codex::CodexBackend;
use agentdeck_core::arena::{candidate_prompt, ArenaRun, Winner};
use agentdeck_core::cli::{installed_clis, ArenaSlot};
use agentdeck_core::interrogate;
use agentdeck_core::worktree::{self, ApplyMode, ApplyResult, Worktree};
use agentdeck_core::{AgentBackend, AgentKind, ImageAttachment};
use agentdeck_store::{ConversationSummary, Project, Store};
use gpui_kit::component::input::{Escape, InputEvent, InputState, TextareaState};
use gpui_kit::component::slider::{SliderEvent, SliderState};
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::attention::{self, AttentionState, SessionAttention};
use crate::auth::{AuthAction, AuthOutcome};
use crate::avatar::{AvatarAnimState, AvatarCue, AvatarPose, GAZE_MAX_PX};
use crate::chat_pane::{ChatPane, PaneEvent};
use crate::browser::{Browser, bridge};
use crate::changes::{self, ChangesState, CommentTarget};
use crate::diff_notes::{self, DiffNote};
use crate::verify::{self, VerifyStatus};
use crate::data;
use crate::git;
use crate::history::{self, ConversationBoard};
use crate::palette::{self, PaletteItem};
use crate::media_viewer::{self, MediaViewer};
use crate::notify::{self, AppNotifier, NotifyGate, NotifyKind};
use crate::pstack::arena::{self as arena_ui, ArenaLive};
use crate::master_panel::{self, MasterState};
use crate::settings::{self, Settings, UserBubbleColor};
use crate::side::{SideState, Tab};
use crate::tiles::Layout;
use crate::usage::{self, UsageModel};
use crate::{settings_page, side, sidebar, theme, tiles, verify_panel};

actions!(
    agentdeck,
    [
        FocusPane1,
        FocusPane2,
        FocusPane3,
        FocusPane4,
        ToggleSidebar,
        ToggleChanges,
        ToggleBrowser,
        ToggleFiles,
        ToggleTerminal,
        TogglePalette,
        ToggleShip,
        NewClaude,
        NewCodex,
        OpenModelSwitcher,
        OpenSettings,
        CycleEffort,
        JumpAttention,
        ToggleMissionControl,
        ToggleMaster,
        Quit
    ]
);

/// Largest part of the window the side panel takes.
const SIDE_MAX: f32 = 0.65;

/// Drag payload of the sidebar resize handle.
#[derive(Clone)]
pub struct DragSidebar;

/// Drag payload of the changes-panel resize handle.
#[derive(Clone)]
pub struct DragChanges;

pub struct DragGhost;
impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub struct ProjectEntry {
    pub project: Project,
    pub loading: bool,
    pub conversations: Vec<ConversationSummary>,
}

pub struct Workspace {
    store: Option<Store>,
    pub projects: Vec<ProjectEntry>,
    pub selected: Option<usize>,
    pub panes: Vec<Entity<ChatPane>>,
    /// The browser of each pane, by the same index.
    pub browsers: Vec<Entity<Browser>>,
    pub layout: Layout,
    pub focused: usize,
    pub sidebar_visible: bool,
    pub sidebar_width: f32,
    /// Project row under the pointer; used to reveal the quiet `+` / `…` actions.
    pub project_filter: Option<PathBuf>,
    /// Conversations the sidebar lists.
    pub listed: usize,
    /// Conversation id under the pointer; used to reveal the quiet trash action.
    pub hovered_conversation: Option<String>,
    /// Conversations whose change summary is unfolded in the sidebar.
    pub summary_open: HashSet<String>,
    /// Sidebar filter field (projects and conversation titles).
    pub search: Entity<InputState>,
    /// Subscription limits of both agents (sidebar footer).
    pub usage: Entity<UsageModel>,
    pub usage_open: bool,
    pub changes: ChangesState,
    pub side: SideState,
    pub files: Entity<crate::files::Files>,
    pub terminals: crate::terminal::Terminals,
    pub remote: crate::remote::Remote,
    pub comment_input: Entity<InputState>,
    pub verify_cmd_input: Entity<InputState>,
    pub verify_status: VerifyStatus,
    pub verify_command: String,
    pub verify_output: String,
    pub verify_drawer: bool,
    pub ship: crate::ship_panel::ShipPanel,
    verify_generation: u64,
    verify_armed: bool,
    pub(crate) sidebar_before_changes: Option<bool>,
    media_viewer: Entity<MediaViewer>,
    pub palette_open: bool,
    pub palette_query: Entity<InputState>,
    pub palette_sel: usize,
    pub settings_open: bool,
    /// Unfolded sections of the settings page.
    pub settings_sections: HashSet<settings_page::Section>,
    pub alpha_slider: Entity<SliderState>,
    /// Panes waiting for `/usage`: the summary is posted once that agent's fetch ends.
    usage_waiters: Vec<(WeakEntity<ChatPane>, AgentKind)>,
    /// Animation state of the sidebar project avatars on screen, keyed by project key
    /// (`avatar::project_avatar_key`).
    pub avatar_anim: HashMap<String, AvatarAnimState>,
    /// Last painted bounds of each visible avatar, for gaze tracking.
    pub avatar_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    avatar_epoch: Instant,
    avatar_last_ms: u64,
    avatar_animating: bool,
    avatar_ticker: Option<Task<()>>,
    /// Mission Control card grid replaces the pane tiles while true.
    pub mission_control: bool,
    /// Per-pane `DoneUnread`: set when a turn finishes unfocused, cleared on focus.
    pub(crate) done_unread: Vec<bool>,
    /// True between `TurnBegan` and `TurnFinished` so send + backend start share one turn id.
    pub(crate) turn_armed: Vec<bool>,
    notify_gate: NotifyGate,
    /// Last known window activation; background windows count as unfocused.
    pub(crate) window_active: bool,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
    /// Arena setup overlay.
    pub arena_setup_open: bool,
    pub arena_prompt: Entity<TextareaState>,
    pub arena_slots: Vec<ArenaSlot>,
    pub arena_setup_error: Option<String>,
    pub arena_run: Option<ArenaRun>,
    pub arena_live: Option<ArenaLive>,
    /// Default CLI for Interrogate; `Some` while the backend picker is open.
    pub interrogate_pick: Option<AgentKind>,
    interrogate_cwd: Option<PathBuf>,
    interrogate_base: Option<String>,
    /// The Master page replaces the pane tiles while true.
    pub master_open: bool,
    pub(crate) delegated: crate::delegate::Delegated,
    pub master: MasterState,
    pub master_input: Entity<TextareaState>,
    /// Level bars and timer of the call bar.
    pub master_meter: Entity<crate::call_view::CallMeter>,
    pub crew_stage: Entity<crate::crew_view::CrewStage>,
}

impl Workspace {
    /// Chat pane `i` and the subscriptions that connect it to the workspace.
    fn new_pane(
        i: usize,
        usage: Entity<UsageModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<ChatPane>, [Subscription; 2]) {
        let pane = cx.new(|cx| ChatPane::new(i, usage, window, cx));
        let changed = cx.observe_in(&pane, window, move |this, _, window, cx| {
            this.master_pane_changed(i, window, cx);
            this.tasks_on_change(i, cx);
            this.arena_end_if_left(cx);
            this.arena_advance(window, cx);
            cx.notify();
        });
        let events = cx.subscribe_in(&pane, window, move |this, pane, ev: &PaneEvent, window, cx| match ev {
            PaneEvent::Focus => this.set_focus(i, window, cx),
            PaneEvent::Start(kind) => {
                this.set_focus(i, window, cx);
                if let Some(pi) = this.selected {
                    this.start_in_pane(pane.clone(), pi, *kind, None, window, cx);
                }
                pane.update(cx, |p, cx| p.finish_draft(window, cx));
            }
            PaneEvent::Activity(path) => {
                let path_buf = PathBuf::from(path);
                if let Some(key) =
                    this.projects.iter().find(|e| e.project.path == path_buf).map(sidebar::project_key)
                {
                    this.trigger_avatar_wink(&key, cx);
                }
                this.remember_pane_conversation(pane, cx);
                this.reload_path(PathBuf::from(path), cx);
            }
            PaneEvent::Usage(snap) => this.usage.update(cx, |u, cx| u.merge(snap.clone(), cx)),
            PaneEvent::OpenChanges(path) => this.open_changes_on(path.clone(), cx),
            PaneEvent::GitDirty => this.reload_changes(cx),
            PaneEvent::UserTurn => this.arm_verify(cx),
            PaneEvent::TurnCompleted if this.is_arena_judge(i) => {}
            PaneEvent::TurnCompleted => {
                // The turn's file changes are known now: refresh the stored summary.
                this.remember_pane_conversation(pane, cx);
                this.reload_all(cx);
                // The Master checks the work of its own agents.
                if this.master.board.on_pane(i).is_some_and(|j| j.state.active()) || this.on_a_task(i, cx) {
                    this.reload_changes(cx);
                } else {
                    this.on_turn_completed(cx);
                }
            }
            PaneEvent::Login(kind) => this.run_auth(*kind, AuthAction::Login, Some(pane.downgrade()), window, cx),
            PaneEvent::Logout(kind) => this.run_auth(*kind, AuthAction::Logout, Some(pane.downgrade()), window, cx),
            PaneEvent::ShowUsage(kind) => this.show_usage(*kind, pane.downgrade(), cx),
            PaneEvent::OpenSettings => this.open_settings(window, cx),
            PaneEvent::ToggleChanges => this.toggle_changes(cx),
            PaneEvent::TurnBegan => this.on_turn_began(i, cx),
            PaneEvent::TurnFinished { is_error } => {
                if this.arena_on_turn_finished(i, *is_error, window, cx) {
                    return;
                }
                this.on_turn_finished(i, *is_error, cx);
                this.tasks_on_turn_finished(i, *is_error, cx);
                this.master_on_turn_finished(i, *is_error, window, cx);
            }
            PaneEvent::ApprovalNeeded { tool } => {
                if this.arena_on_approval(i, tool, cx) {
                    return;
                }
                this.on_approval_needed(i, tool, cx);
                this.master_on_approval(i, tool, window, cx);
            }
            PaneEvent::SessionFailed => {
                if pane.read(cx).transcript.status == crate::session::Status::Error {
                    this.on_session_failed(i, cx);
                }
                this.master_on_session_failed(i, window, cx);
            }
            PaneEvent::StartIsolated(kind) => {
                this.set_focus(i, window, cx);
                if let Some(pi) = this.selected {
                    this.start_isolated_in_pane(pane.clone(), pi, *kind, window, cx);
                }
                pane.update(cx, |p, cx| p.finish_draft(window, cx));
            }
            PaneEvent::Arena { task, slots, images } => {
                this.set_focus(i, window, cx);
                let refused = this.arena_from_pane(i, task, slots.clone(), images.clone(), window, cx).err();
                pane.update(cx, |p, cx| p.arena_answered(refused, window, cx));
            }
            PaneEvent::Interrupted => this.stop_tasks_of(i, cx),
            PaneEvent::OpenMember(place) => {
                this.set_focus(i, window, cx);
                this.open_member(place, window, cx);
            }
            PaneEvent::ApplyWorktree => this.apply_pane_worktree(pane.clone(), cx),
            PaneEvent::CleanupWorktree => this.cleanup_pane_worktree(pane.clone(), window, cx),
            PaneEvent::AddProject => this.pick_project(cx),
            PaneEvent::Hide => this.hide_pane(i, window, cx),
            PaneEvent::ShowAlone => {
                this.set_focus(i, window, cx);
                this.set_layout(Layout::Leaf(i), cx);
            }
            PaneEvent::Close(conv) => this.close_pane(i, conv.clone(), window, cx),
        });
        (pane, [changed, events])
    }

    /// One more pane, hidden: agents of the Master work there.
    pub(crate) fn add_hidden_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let i = self.panes.len();
        let (pane, subs) = Self::new_pane(i, self.usage.clone(), window, cx);
        self._subs.extend(subs);
        self.panes.push(pane);
        let ws = cx.weak_entity();
        self.browsers.push(cx.new(|cx| Browser::new(i, ws, window, cx)));
        self.done_unread.push(false);
        self.turn_armed.push(false);
        self.sync_suggestions(cx);
        i
    }

    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        let mut panes = Vec::new();
        let usage = cx.new(|_| UsageModel::default());
        subs.push(cx.observe(&usage, |_, _, cx| cx.notify()));
        for i in 0..crate::tiles::MAX_PANES {
            let (pane, pane_subs) = Self::new_pane(i, usage.clone(), window, cx);
            subs.extend(pane_subs);
            panes.push(pane);
        }
        subs.push(cx.on_app_quit(|this, cx| {
            for pane in &this.panes {
                pane.update(cx, |p, _| p.shutdown());
            }
            bridge::close();
            async {}
        }));

        let search = cx.new(|cx| InputState::new(window, cx).placeholder(t("Rechercher", "Search")));
        subs.push(cx.subscribe_in(&search, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        }));
        let palette_query = cx.new(|cx| InputState::new(window, cx).placeholder(t("Rechercher une conversation, une action, un projet", "Search chats, actions, projects")));
        let comment_input = cx.new(|cx| InputState::new(window, cx).placeholder(t("Commenter cette ligne", "Comment on this line")));
        subs.push(cx.subscribe_in(&comment_input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.queue_diff_comment(window, cx);
            }
        }));
        let verify_cmd_input = cx.new(|cx| InputState::new(window, cx).placeholder(t("Détection automatique", "Auto-detect")));
        subs.push(cx.subscribe_in(&verify_cmd_input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.save_verify_override(cx);
            }
        }));
        subs.push(cx.subscribe_in(&palette_query, window, |this, _, ev: &InputEvent, window, cx| {
            match ev {
                InputEvent::Change => {
                    this.palette_sel = 0;
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => this.confirm_palette(window, cx),
                _ => {}
            }
        }));
        let arena_prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(3, 8)
                .placeholder(t("Décris la tâche. Chaque candidat la reçoit telle quelle.", "Describe the task. Each candidate gets it as written."))
        });
        subs.push(cx.subscribe_in(&arena_prompt, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                this.arena_setup_error = None;
                cx.notify();
            }
        }));
        let ship_message =
            cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6).placeholder(t("Message de commit", "Commit message")));
        subs.push(cx.subscribe_in(&ship_message, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        }));
        let master_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder(t("Écris au Master", "Write to Master"))
        });
        subs.push(cx.subscribe_in(&master_input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { shift: false, .. } => this.master_send_input(window, cx),
            InputEvent::Change => cx.notify(),
            _ => {}
        }));
        let alpha_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(1.0)
                .step(0.01)
                .default_value(settings::effective_alpha(settings::chat_alpha_override(), theme::is_dark()))
        });
        subs.push(cx.subscribe(&alpha_slider, |this, _, ev: &SliderEvent, cx| {
            if this.settings_open
                && let SliderEvent::Change(value) = ev
            {
                settings::persist(Settings {
                    chat_alpha: Some(settings::clamp_alpha(value.end())),
                    ..settings::current()
                });
                cx.notify();
            }
        }));

        // `say -v ?` once, off the UI thread, before the Master page needs it.
        std::thread::spawn(|| {
            crate::voice::installed();
        });
        let weak = cx.weak_entity();
        crate::terminal::bind_keys(cx);
        let files = cx.new(|cx| crate::files::Files::new(weak.clone(), window, cx));
        let browsers = (0..panes.len()).map(|i| cx.new(|cx| Browser::new(i, weak.clone(), window, cx))).collect();
        let mut ws = Self {
            store: data::open_store(),
            projects: Vec::new(),
            selected: None,
            panes,
            browsers,
            layout: Layout::one(),
            focused: 0,
            sidebar_visible: true,
            sidebar_width: theme::SIDEBAR_DEFAULT_W,
            project_filter: None,
            listed: sidebar::PAGE,
            hovered_conversation: None,
            summary_open: HashSet::new(),
            search,
            usage,
            usage_open: false,
            changes: ChangesState::default(),
            side: SideState::default(),
            files,
            terminals: Default::default(),
            remote: Default::default(),
            comment_input,
            verify_cmd_input,
            verify_status: if settings::verify_disabled() { VerifyStatus::Disabled } else { VerifyStatus::Idle },
            verify_command: String::new(),
            verify_output: String::new(),
            verify_drawer: false,
            ship: crate::ship_panel::ShipPanel::new(ship_message),
            verify_generation: 0,
            verify_armed: false,
            sidebar_before_changes: None,
            media_viewer: MediaViewer::new(cx),
            palette_open: false,
            palette_query,
            palette_sel: 0,
            settings_open: false,
            settings_sections: HashSet::from([settings_page::Section::Theme]),
            alpha_slider,
            usage_waiters: Vec::new(),
            avatar_anim: HashMap::new(),
            avatar_bounds: Rc::new(RefCell::new(HashMap::new())),
            avatar_epoch: Instant::now(),
            avatar_last_ms: 0,
            avatar_animating: false,
            avatar_ticker: None,
            mission_control: false,
            done_unread: vec![false; crate::tiles::MAX_PANES],
            turn_armed: vec![false; crate::tiles::MAX_PANES],
            notify_gate: NotifyGate::new(),
            window_active: true,
            focus_handle: cx.focus_handle(),
            _subs: subs,
            arena_setup_open: false,
            arena_prompt,
            arena_slots: arena_ui::default_slots_for(None, 2),
            arena_setup_error: None,
            arena_run: None,
            arena_live: None,
            interrogate_pick: None,
            interrogate_cwd: None,
            interrogate_base: None,
            master_open: false,
            delegated: Default::default(),
            master: MasterState::with_memory(crate::master_memory::Memory::open(crate::master_run::memory_path())),
            master_input,
            master_meter: cx.new(|_| crate::call_view::CallMeter::new()),
            crew_stage: {
                let ws = cx.weak_entity();
                cx.new(|_| crate::crew_view::CrewStage::new(ws))
            },
        };
        ws.apply_focus(cx);
        ws.serve_agents(window, cx);
        ws.follow_remote(window, cx);
        ws.load_projects(cx);
        ws.open_on_latest(window, cx);
        let clicked = cx.observe_global_in::<notify::Clicked>(window, |ws, window, cx| ws.open_clicked(window, cx));
        ws._subs.push(clicked);
        // The click that started the app.
        cx.defer_in(window, |ws, window, cx| ws.open_clicked(window, cx));
        // Limits: now, then every 5 minutes, or sooner when a window reset is due.
        cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |ws, cx| ws.refresh_usage(cx)).is_err() {
                    break;
                }
                let wait = this
                    .update(cx, |ws, cx| ws.usage_refresh_wait(cx))
                    .unwrap_or(Duration::from_secs(300));
                cx.background_executor().timer(wait).await;
            }
        })
        .detach();
        // Debug hook: AGENTDECK_EXTRA_PROJECT + AGENTDECK_AUTOSEND start a Claude session
        // in pane 1 and send the text, to exercise the pipeline without driving the UI.
        if let (Ok(text), Some(ix)) = (std::env::var("AGENTDECK_AUTOSEND"), ws.projects.len().checked_sub(1)) {
            let pane = ws.panes[0].clone();
            ws.start_in_pane(pane.clone(), ix, AgentKind::Claude, None, window, cx);
            pane.update(cx, |p, cx| p.autosend(text, cx));
        }
        ws
    }

    // ---- projects --------------------------------------------------------------------

    fn load_projects(&mut self, cx: &mut Context<Self>) {
        let saved = self.store.as_ref().map(data::store_projects).unwrap_or_default();
        for p in saved {
            self.push_project(p, cx);
        }
        if let Ok(extra) = std::env::var("AGENTDECK_EXTRA_PROJECT") {
            self.add_project_path(Path::new(&extra), cx);
        }
        self.reload_all(cx);
    }

    /// Start where the user left off: the project of the latest conversation is selected, with
    /// its agent.
    fn open_on_latest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut latest: Option<(i64, usize, AgentKind)> = None;
        for (i, e) in self.projects.iter().enumerate() {
            let Some(c) = e.conversations.iter().filter(|c| c.parent.is_none()).max_by_key(|c| c.updated_at_ms) else { continue };
            if latest.is_none_or(|(at, ..)| c.updated_at_ms > at) {
                latest = Some((c.updated_at_ms, i, c.agent));
            }
        }
        if let Some((_, i, _)) = latest {
            self.select(i, cx);
        }
        let agent = latest.map_or(AgentKind::Claude, |(.., agent)| agent);
        for pane in &self.panes {
            pane.update(cx, |p, cx| p.set_draft_agent(agent, None, window, cx));
        }
    }

    /// Give each project its own planet.
    fn assign_planets(&self) {
        let keys: Vec<String> = self.projects.iter().map(sidebar::project_key).collect();
        crate::avatar::assign(&keys);
    }

    fn push_project(&mut self, project: Project, cx: &mut Context<Self>) -> usize {
        if let Some(i) = self.projects.iter().position(|e| e.project.path == project.path) {
            return i;
        }
        self.projects.push(ProjectEntry {
            project,
            loading: true,
            conversations: Vec::new(),
        });
        let i = self.projects.len() - 1;
        self.assign_planets();
        if self.selected.is_none() {
            self.select(i, cx);
        }
        i
    }

    fn reload_batch(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let map = data::conversations_batch(self.store.as_ref(), &paths);
        for e in &mut self.projects {
            if let Some(list) = map.get(&e.project.path) {
                e.conversations = list.clone();
                e.loading = false;
            }
        }
        self.sync_suggestions(cx);
        cx.notify();
    }

    fn remember_pane_conversation(&mut self, pane: &Entity<ChatPane>, cx: &mut Context<Self>) {
        // The judge of an Arena is not a conversation of the user.
        if self.is_arena_judge(pane.read(cx).index) {
            return;
        }
        let Some(conv) = pane.read(cx).conversation_record() else { return };
        if let Some(entries) = pane.read(cx).history_to_keep() {
            data::save_history(&conv.id, &entries);
        }
        if let Some(store) = self.store.as_mut() {
            data::store_upsert_conversation(store, conv);
        }
    }

    pub fn add_project_path(&mut self, path: &Path, cx: &mut Context<Self>) -> usize {
        if !path.is_dir() {
            return self.selected.unwrap_or(0);
        }
        let project = self
            .store
            .as_mut()
            .and_then(|s| data::store_add(s, path))
            .unwrap_or_else(|| data::ephemeral_project(path));
        let i = self.push_project(project, cx);
        self.reload_path(path.to_path_buf(), cx);
        cx.notify();
        i
    }

    pub fn pick_project(&mut self, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t("Ajouter le projet", "Add project").into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |this, cx| {
                    for p in paths {
                        let i = this.add_project_path(&p, cx);
                        this.select(i, cx);
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    pub fn remove_project(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.projects.len() {
            return;
        }
        let entry = self.projects.remove(ix);
        if let Some(store) = self.store.as_mut() {
            data::store_remove(store, &entry.project.id);
        }
        self.selected = match self.selected {
            Some(s) if s == ix => None,
            Some(s) if s > ix => Some(s - 1),
            other => other,
        };
        if self.project_filter.as_ref().is_some_and(|path| self.projects.iter().all(|e| e.project.path != *path)) {
            self.project_filter = None;
        }
        self.sync_suggestions(cx);
        cx.notify();
    }

    pub fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selected = Some(ix);
        self.sync_suggestions(cx);
        self.reload_changes(cx);
        cx.notify();
    }

    /// List only the conversations of project `ix`, or all of them again.
    pub fn filter_project(&mut self, ix: usize, cx: &mut Context<Self>) {
        let Some(path) = self.projects.get(ix).map(|e| e.project.path.clone()) else { return };
        self.project_filter = if self.project_filter.as_ref() == Some(&path) { None } else { Some(path) };
        self.listed = sidebar::PAGE;
        self.wink_project(ix, cx);
        self.select(ix, cx);
    }

    pub fn toggle_summary(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.summary_open.remove(id) {
            self.summary_open.insert(id.to_string());
        }
        cx.notify();
    }

    pub fn set_hovered_conversation(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.hovered_conversation != id {
            self.hovered_conversation = id;
            cx.notify();
        }
    }

    fn sync_suggestions(&mut self, cx: &mut Context<Self>) {
        let entry = self.selected.and_then(|i| self.projects.get(i));
        let project = entry.map(|e| e.project.clone());
        for pane in &self.panes {
            pane.update(cx, |p, cx| {
                let same = match (&p.suggested, &project) {
                    (Some(a), Some(b)) => a.path == b.path && a.id == b.id,
                    (None, None) => true,
                    _ => false,
                };
                if !same {
                    p.suggested = project.clone();
                    cx.notify();
                }
            });
        }
    }

    // ---- conversations ----------------------------------------------------------------

    pub fn reload_all(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = self.projects.iter().map(|e| e.project.path.clone()).collect();
        self.reload_batch(paths, cx);
    }

    pub fn reload_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let _ = path;
        self.reload_all(cx);
    }

    // ---- sessions ---------------------------------------------------------------------

    /// Pane where a conversation can start, brought in place of the focused one. An agent at
    /// work is never replaced: its pane goes on hidden. `None` when nothing has to start:
    /// `wanted` was already open (now shown), or every pane is at work (the user is told).
    fn pane_to_start_in(
        &mut self,
        wanted: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ChatPane>> {
        use crate::tiles::{PaneUse, Slot, choose_slot};
        self.mission_control = false;
        let uses: Vec<PaneUse> = self
            .panes
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let p = p.read(cx);
                PaneUse {
                    wanted: wanted.is_some_and(|id| p.holds_conversation(id)),
                    busy: p.has_live_work()
                        || self.has_running_tasks(i, cx)
                        || self.master.board.on_pane(i).is_some_and(|j| j.state.active()),
                    empty: p.kind.is_none(),
                    visible: self.layout.contains(i),
                }
            })
            .collect();
        let (ix, start) = match choose_slot(self.focused, &uses) {
            Slot::Show(ix) => (ix, false),
            Slot::Start(ix) => (ix, true),
            Slot::Full => {
                self.panes[self.focused].update(cx, |p, cx| {
                    p.push_notice(t("Tous les agents travaillent déjà. Attends qu'un agent finisse ou arrête-le.", "All agents are busy. Wait for one to finish or stop it.").into(), cx)
                });
                return None;
            }
        };
        if !self.layout.contains(ix) {
            self.layout.replace(self.focused, ix);
        }
        self.set_focus(ix, window, cx);
        start.then(|| self.panes[ix].clone())
    }

    pub(crate) fn start_in_pane(
        &mut self,
        pane: Entity<ChatPane>,
        project_ix: usize,
        kind: AgentKind,
        conv: Option<ConversationSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.projects.get(project_ix) else { return };
        let project = entry.project.clone();
        let pane_ix = pane.read(cx).index;
        self.master_release_pane(pane_ix, cx);
        pane.update(cx, |p, cx| p.begin(kind, project, conv, window, cx));
        if pane_ix < self.done_unread.len() {
            self.done_unread[pane_ix] = false;
            self.turn_armed[pane_ix] = false;
        }
        cx.notify();
    }

    pub(crate) fn start_isolated_in_pane(
        &mut self,
        pane: Entity<ChatPane>,
        project_ix: usize,
        kind: AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.projects.get(project_ix) else { return };
        let project = entry.project.clone();
        pane.update(cx, |p, _| p.solo = false);
        match create_session_worktree(&project.path, "session") {
            Ok(wt) => {
                self.master_release_pane(pane.read(cx).index, cx);
                pane.update(cx, |p, cx| p.begin_with(kind, project, None, Some(wt), None, window, cx));
            }
            Err(e) => {
                pane.update(cx, |p, cx| p.push_notice(tr!("Impossible de créer la worktree : {e:#}", "Could not create the worktree: {e:#}"), cx));
            }
        }
        cx.notify();
    }

    /// A session started right away, without a first message.
    #[cfg(test)]
    pub fn new_session(&mut self, project_ix: usize, kind: AgentKind, window: &mut Window, cx: &mut Context<Self>) {
        self.master_open = false;
        self.select(project_ix, cx);
        let Some(pane) = self.pane_to_start_in(None, window, cx) else { return };
        self.start_in_pane(pane, project_ix, kind, None, window, cx);
    }

    /// New conversation in the focused pane, for `kind` or the last agent used. No CLI starts
    /// before the first message.
    pub fn new_draft(
        &mut self,
        project_ix: usize,
        kind: Option<AgentKind>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.master_open = false;
        self.settings_open = false;
        self.select(project_ix, cx);
        let Some(pane) = self.pane_to_start_in(None, window, cx) else { return };
        self.master_release_pane(pane.read(cx).index, cx);
        pane.update(cx, |p, cx| p.begin_draft(kind, window, cx));
        cx.notify();
    }

    fn apply_pane_worktree(&mut self, pane: Entity<ChatPane>, cx: &mut Context<Self>) {
        let Some(wt) = pane.read(cx).worktree.clone() else { return };
        match worktree::apply(&wt, ApplyMode::Merge) {
            Ok(ApplyResult::Applied { branch, .. }) => {
                pane.update(cx, |p, cx| {
                    p.refresh_worktree_stat();
                    p.push_notice(tr!("Worktree appliquée sur {branch}.", "Worktree applied to {branch}."), cx);
                });
            }
            Ok(ApplyResult::Conflict { files, output }) => {
                let list = if files.is_empty() { output } else { files.join(", ") };
                pane.update(cx, |p, cx| p.push_notice(tr!("Conflit à l'application : {list}", "Conflict while applying: {list}"), cx));
            }
            Ok(ApplyResult::Failed { message }) => {
                let message = crate::i18n::relocalize(&message);
                pane.update(cx, |p, cx| p.push_notice(tr!("Application échouée : {message}", "Apply failed: {message}"), cx));
            }
            Err(e) => {
                pane.update(cx, |p, cx| p.push_notice(tr!("Application échouée : {e:#}", "Apply failed: {e:#}"), cx));
            }
        }
        self.reload_changes(cx);
        cx.notify();
    }

    fn cleanup_pane_worktree(&mut self, pane: Entity<ChatPane>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wt) = pane.read(cx).worktree.clone() else { return };
        pane.update(cx, |p, cx| p.close_session(cx));
        // Windows waits for the agent to be gone: not on the thread that draws.
        #[cfg(windows)]
        {
            let conversation = pane.read(cx).conv_gen;
            let branch = wt.branch.clone();
            let removal = cx.background_spawn(async move { worktree::remove(&wt) });
            cx.spawn(async move |_, cx| {
                if let Err(e) = removal.await {
                    pane.update(cx, |p, cx| {
                        // Another conversation by now: say which worktree this was.
                        let notice = if p.conv_gen == conversation {
                            tr!("Nettoyage de la worktree échoué : {e:#}", "Worktree cleanup failed: {e:#}")
                        } else {
                            tr!("Nettoyage de la worktree {branch} échoué : {e:#}", "Cleanup of worktree {branch} failed: {e:#}")
                        };
                        p.push_notice(notice, cx)
                    });
                }
            })
            .detach();
        }
        #[cfg(not(windows))]
        if let Err(e) = worktree::remove(&wt) {
            pane.update(cx, |p, cx| p.push_notice(tr!("Nettoyage de la worktree échoué : {e:#}", "Worktree cleanup failed: {e:#}"), cx));
        }
        let _ = window;
        cx.notify();
    }

    pub fn open_arena_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.arena_run.is_some() {
            // It lives over the conversations: go and look at it.
            if self.arena_columns(cx).is_none() {
                let count = self.arena_run.as_ref().map_or(1, |run| run.candidate_count());
                self.set_layout(Layout::row(0..count), cx);
            }
            self.master_open = false;
            self.settings_open = false;
            self.mission_control = false;
            self.refresh_arena_stats(cx);
            cx.notify();
            return;
        }
        let active = self.panes[self.focused].read(cx).kind;
        self.arena_slots = arena_ui::default_slots_for(active, self.arena_slots.len());
        self.arena_setup_error = None;
        self.arena_setup_open = true;
        self.arena_prompt.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    pub fn close_arena_setup(&mut self, cx: &mut Context<Self>) {
        if self.arena_setup_open {
            self.arena_setup_open = false;
            self.arena_setup_error = None;
            cx.notify();
        }
    }

    pub fn set_arena_candidate_count(&mut self, count: usize, cx: &mut Context<Self>) {
        let count = arena_ui::clamp_candidate_count(count);
        // A new candidate starts like the first one.
        let slot = self.arena_slots[0].clone();
        self.arena_slots.resize(count, slot);
        cx.notify();
    }

    pub fn remove_arena_slot(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.arena_slots.len() && self.arena_slots.len() > arena_ui::clamp_candidate_count(0) {
            self.arena_slots.remove(ix);
            cx.notify();
        }
    }

    pub fn set_arena_slot(&mut self, ix: usize, slot: ArenaSlot, cx: &mut Context<Self>) {
        if let Some(old) = self.arena_slots.get_mut(ix) {
            *old = slot;
            cx.notify();
        }
    }

    pub fn start_arena(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.master_open = false;
        let prompt = self.arena_prompt.read(cx).value().to_string();
        match self.launch_arena(&prompt, self.arena_slots.clone(), Vec::new(), window, cx) {
            Ok(()) => {
                self.arena_setup_open = false;
                self.arena_setup_error = None;
            }
            Err(reason) => self.arena_setup_error = Some(reason),
        }
        cx.notify();
    }

    /// `@arena` in the message of pane `ix`: it runs on the project of that chat.
    fn arena_from_pane(
        &mut self,
        ix: usize,
        task: &str,
        slots: Vec<ArenaSlot>,
        images: Vec<ImageAttachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let path = self.panes[ix].read(cx).project.as_ref().map(|p| p.path.clone());
        if let Some(path) = path {
            let project = self.projects.iter().position(|e| e.project.path == path).ok_or(t("Ce projet n'est plus dans la barre latérale.", "This project is no longer in the sidebar."))?;
            if self.selected != Some(project) {
                self.select(project, cx);
            }
        }
        self.launch_arena(task, slots, images, window, cx)
    }

    fn launch_arena(
        &mut self,
        prompt: &str,
        slots: Vec<ArenaSlot>,
        images: Vec<ImageAttachment>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let project = self.selected.and_then(|i| self.projects.get(i)).map(|e| e.project.clone());
        let is_git = project.as_ref().is_some_and(|p| worktree::is_git_repo(&p.path));
        if let Some(reason) = arena_ui::launch_blocked_reason(prompt, project.is_some(), is_git) {
            return Err(reason.to_string());
        }
        let Some(project) = project else { return Ok(()) };
        if self.arena_run.is_some() {
            return Err(t("Une Arena est déjà ouverte : garde un résultat ou ferme-la d'abord.", "An Arena is already open: keep a result or close it first.").into());
        }
        let count = slots.len();
        // The candidates take the first panes: a chat at work there would be cut off.
        if let Some(busy) = self.panes[..count].iter().find(|p| p.read(cx).is_busy()) {
            return Err(tr!("« {} » travaille encore : attends la fin ou arrête-la, puis relance.", "“{}” is still working: wait for it or stop it, then start again.", busy.read(cx).title()));
        }
        let store = worktree::store_for_repo(&project.path, &worktree::default_store_root())
            .map_err(|e| tr!("Arena a besoin d'un dépôt Git : {e:#}", "Arena needs a Git repository: {e:#}"))?;
        let run = ArenaRun::start(&project.path, &store, prompt, slots.clone()).map_err(|e| tr!("Impossible de lancer l'Arena : {e:#}", "Could not launch Arena: {e:#}"))?;
        let layout = Layout::row(0..count);
        self.set_layout(layout, cx);
        let brief = candidate_prompt(prompt, count);
        for (i, slot) in slots.into_iter().enumerate() {
            let pane = self.panes[i].clone();
            let wt = run.worktrees[i].clone();
            self.master_release_pane(i, cx);
            pane.update(cx, |p, cx| {
                p.solo = true;
                p.begin_with(slot.kind, project.clone(), None, Some(wt), slot.model, window, cx);
                p.autosend_with_images(brief.clone(), images.clone(), cx);
            });
        }
        self.arena_run = Some(run);
        self.arena_live = Some(ArenaLive::for_run(count));
        self.refresh_arena_stats(cx);
        cx.notify();
        Ok(())
    }

    pub fn toggle_arena_compare(&mut self, cx: &mut Context<Self>) {
        let Some(run) = self.arena_run.as_ref() else { return };
        if let Some(live) = self.arena_live.as_mut() {
            live.compare = !live.compare;
            if live.compare {
                live.diffs = run
                    .worktrees
                    .iter()
                    .map(|wt| worktree::unified_diff(&wt.path, &wt.base).unwrap_or_default())
                    .collect();
            }
        }
        cx.notify();
    }

    pub fn interrogate_arena_candidate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(ix).cloned() else { return };
        self.focused = ix;
        self.apply_focus(cx);
        self.begin_interrogate(pane, window, cx);
    }

    pub fn keep_arena_winner(&mut self, winner: Winner, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.arena_run.clone() else { return };
        let count = run.candidate_count();
        let pane_ids: Vec<Option<String>> =
            (0..count).map(|i| self.panes.get(i).and_then(|p| p.read(cx).session_id())).collect();
        let candidate_records: Vec<Option<ConversationSummary>> =
            (0..count).map(|i| self.panes.get(i).and_then(|p| p.read(cx).conversation_record())).collect();
        for i in 0..count {
            if let Some(pane) = self.panes.get(i).cloned() {
                self.remember_pane_conversation(&pane, cx);
            }
        }
        #[cfg(not(windows))]
        let applied = run.keep_winner(winner);
        // On Windows the copies go once their agents are closed, below.
        #[cfg(windows)]
        let applied = run.apply_winner(winner);
        match applied {
            Ok(ApplyResult::Applied { branch, .. }) => {
                let winner_ix = winner.index();
                let winner_record = candidate_records.get(winner_ix).cloned().flatten().or_else(|| {
                    history::winner_id(&pane_ids, winner_ix).and_then(|id| self.conversation_by_id(&id))
                });
                let candidate_ids = history::candidate_ids(&pane_ids);
                self.arena_close_judge(cx);
                for pane in self.panes.iter().take(count) {
                    pane.update(cx, |p, cx| p.close_session(cx));
                }
                #[cfg(windows)]
                self.remove_arena_copies(run.clone(), cx);
                if let Some(winner_id) = winner_record.as_ref().map(|c| c.id.clone()).or_else(|| history::winner_id(&pane_ids, winner_ix))
                {
                    self.apply_keep_winner(&candidate_ids, &winner_id);
                } else {
                    let losers: Vec<String> = candidate_ids
                        .iter()
                        .enumerate()
                        .filter(|(ix, _)| *ix != winner_ix)
                        .map(|(_, id)| id.clone())
                        .collect();
                    self.drop_conversations(&losers);
                }
                self.arena_run = None;
                self.arena_live = None;
                self.arena_setup_open = false;
                self.set_layout(Layout::one(), cx);
                self.focused = 0;
                self.apply_focus(cx);
                if let Some(conv) = winner_record {
                    if let Some(pi) = self.project_index_for_conversation(&conv) {
                        if let Some(entry) = self.projects.get_mut(pi)
                            && !entry.conversations.iter().any(|c| c.id == conv.id)
                        {
                            entry.conversations.insert(0, conv.clone());
                        }
                        if let Some(store) = self.store.as_mut() {
                            data::store_upsert_conversation(store, conv.clone());
                        }
                        self.open_conversation(pi, conv, window, cx);
                    }
                }
                self.reload_all(cx);
                self.panes[0].update(cx, |p, cx| {
                    p.push_notice(tr!("Arena {} retenu et appliqué sur {branch}.", "Arena {} picked and applied to {branch}.", winner.label()), cx);
                });
            }
            Ok(ApplyResult::Conflict { files, output }) => {
                if let Some(live) = self.arena_live.as_mut() {
                    live.notice = Some(if files.is_empty() {
                        tr!("Conflit : {output}", "Conflict: {output}")
                    } else {
                        tr!("Conflit : {}", "Conflict: {}", files.join(", "))
                    });
                }
            }
            Ok(ApplyResult::Failed { message }) => {
                if let Some(live) = self.arena_live.as_mut() {
                    live.notice = Some(message);
                }
            }
            Err(e) => {
                if let Some(live) = self.arena_live.as_mut() {
                    live.notice = Some(format!("{e:#}"));
                }
            }
        }
        self.reload_changes(cx);
        cx.notify();
    }

    /// Closing throws the work of every candidate away: it takes a second click.
    pub fn ask_close_arena(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(live) = self.arena_live.as_mut() else { return };
        if live.closing {
            self.close_arena(window, cx);
            return;
        }
        live.closing = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(4)).await;
            this.update(cx, |ws, cx| {
                if let Some(live) = ws.arena_live.as_mut() {
                    live.closing = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn close_arena(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.arena_close_judge(cx);
        let count = self.arena_run.as_ref().map(|r| r.candidate_count()).unwrap_or(2);
        if let Some(run) = self.arena_run.take() {
            #[cfg(windows)]
            self.remove_arena_copies(run, cx);
            #[cfg(not(windows))]
            let _ = run.cleanup_both();
        }
        self.arena_live = None;
        self.arena_setup_open = false;
        for pane in self.panes.iter().take(count) {
            pane.update(cx, |p, cx| p.close_session(cx));
        }
        let _ = window;
        cx.notify();
    }

    pub(crate) fn refresh_arena_stats(&mut self, _: &App) {
        let Some(run) = self.arena_run.as_ref() else { return };
        let stats = run.diff_stats().unwrap_or_else(|_| vec![Default::default(); run.candidate_count()]);
        if let Some(live) = self.arena_live.as_mut() {
            live.stats = stats;
        }
    }

    pub fn begin_interrogate(&mut self, pane: Entity<ChatPane>, window: &mut Window, cx: &mut Context<Self>) {
        let kind = pane.read(cx).kind.unwrap_or(AgentKind::Claude);
        let cwd = pane.read(cx).session_cwd();
        let base = pane.read(cx).worktree.as_ref().map(|w| w.base.clone()).unwrap_or_else(|| "HEAD".into());
        self.interrogate_cwd = cwd;
        self.interrogate_base = Some(base);
        let installed = installed_clis();
        if installed.len() > 1 {
            self.interrogate_pick = Some(kind);
            cx.notify();
            return;
        }
        self.confirm_interrogate(kind, window, cx);
    }

    pub fn close_interrogate_pick(&mut self, cx: &mut Context<Self>) {
        self.interrogate_pick = None;
        cx.notify();
    }

    pub fn confirm_interrogate(&mut self, kind: AgentKind, window: &mut Window, cx: &mut Context<Self>) {
        self.interrogate_pick = None;
        let Some(pi) = self.selected else { return };
        let project = self.projects[pi].project.clone();
        let cwd = self.interrogate_cwd.clone().unwrap_or_else(|| project.path.clone());
        let base = self.interrogate_base.clone().unwrap_or_else(|| "HEAD".into());
        let prompt = interrogate::audit_prompt_for(&cwd, &base).unwrap_or_else(|e| {
            interrogate::build_audit_prompt("", &format!("Could not read diff: {e:#}"))
        });
        // Fresh session on the same checkout. Keep an existing worktree if the source pane had one.
        let wt = self.panes[self.focused].read(cx).worktree.clone().filter(|w| w.path == cwd);
        let pane = self.panes[self.focused].clone();
        pane.update(cx, |p, cx| {
            p.solo = false;
            p.begin_with(kind, project, None, wt, None, window, cx);
            p.prefill(prompt, window, cx);
        });
        cx.notify();
    }

    /// Sidebar: resume a conversation in the focused pane (history shown first).
    pub fn open_conversation(
        &mut self,
        project_ix: usize,
        conv: ConversationSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.master_open = false;
        self.wink_project(project_ix, cx);
        self.select(project_ix, cx);
        let Some(pane) = self.pane_to_start_in(Some(&conv.id), window, cx) else { return };
        let kind = conv.agent;
        if !agentdeck_store::is_unused(&conv) {
            self.start_in_pane(pane, project_ix, kind, Some(conv), window, cx);
            return;
        }
        // Nothing to resume: a new session takes the place of the empty chat, and keeps the
        // `!` commands that were run in it.
        let bash = data::load_bash_runs(&conv.id);
        self.drop_conversations(&[conv.id]);
        self.start_in_pane(pane.clone(), project_ix, kind, None, window, cx);
        if !bash.is_empty() {
            pane.update(cx, |p, cx| p.prepend_history(Vec::new(), bash, cx));
        }
    }

    /// Sidebar trash: drop one AgentDeck conversation and keep focus coherent.
    pub fn delete_conversation(
        &mut self,
        project_ix: usize,
        conv: ConversationSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let delete_id = conv.id.clone();
        if delete_id.is_empty() {
            return;
        }
        // The work it asked of others goes with it.
        let all = self.projects.iter().flat_map(|e| &e.conversations);
        let children: Vec<String> = all.filter(|c| c.parent.as_ref() == Some(&delete_id)).map(|c| c.id.clone()).collect();
        for pane in &self.panes {
            if pane.read(cx).session_id().is_some_and(|id| children.contains(&id)) {
                pane.update(cx, |p, cx| p.close_session(cx));
            }
        }
        self.drop_conversations(&children);
        let pane_ids: Vec<Option<String>> = self.panes.iter().map(|p| p.read(cx).session_id()).collect();
        let conversations = self.projects.get(project_ix).map(|e| e.conversations.clone()).unwrap_or_default();
        let mut board = ConversationBoard {
            conversations,
            pane_ids: pane_ids.clone(),
            focused_pane: self.focused,
            arena_setup_open: self.arena_setup_open,
            arena_compare: self.arena_live.as_ref().is_some_and(|live| live.compare),
        };
        let result = board.delete_conversation(&delete_id, self.store.as_mut());
        for (i, pane) in self.panes.iter().enumerate() {
            if pane_ids.get(i).and_then(|id| id.as_deref()) == Some(delete_id.as_str()) {
                pane.update(cx, |p, cx| p.close_session(cx));
            }
        }
        if let Some(entry) = self.projects.get_mut(project_ix) {
            entry.conversations = board.conversations.clone();
        }
        if self.hovered_conversation.as_deref() == Some(delete_id.as_str()) {
            self.hovered_conversation = None;
        }
        if result.deleted_active {
            if let Some(next_id) = result.focused_id.clone()
                && let Some(next) = board.conversations.iter().find(|c| c.id == next_id).cloned()
            {
                self.open_conversation(project_ix, next, window, cx);
            }
        }
        self.reload_all(cx);
        cx.notify();
    }

    #[cfg(windows)]
    fn remove_arena_copies(&mut self, run: ArenaRun, cx: &mut Context<Self>) {
        let removal = cx.background_spawn(async move { run.cleanup_both() });
        cx.spawn(async move |this, cx| {
            if let Err(e) = removal.await {
                this.update(cx, |ws, cx| {
                    ws.panes[ws.focused].clone().update(cx, |p, cx| p.push_notice(tr!("Nettoyage de la worktree échoué : {e:#}", "Worktree cleanup failed: {e:#}"), cx));
                })
                .ok();
            }
        })
        .detach();
    }

    fn apply_keep_winner(&mut self, candidate_ids: &[String], winner_id: &str) {
        let conversations: Vec<ConversationSummary> =
            self.projects.iter().flat_map(|e| e.conversations.iter().cloned()).collect();
        let mut board = ConversationBoard {
            conversations,
            pane_ids: candidate_ids.iter().map(|id| Some(id.clone())).collect(),
            focused_pane: self.focused.min(candidate_ids.len().saturating_sub(1)),
            arena_setup_open: self.arena_setup_open,
            arena_compare: self.arena_live.as_ref().is_some_and(|live| live.compare),
        };
        board.keep_arena_winner(candidate_ids, winner_id, self.store.as_mut());
        for entry in &mut self.projects {
            entry.conversations.retain(|c| board.conversations.iter().any(|kept| kept.id == c.id));
        }
    }

    pub(crate) fn drop_conversations(&mut self, ids: &[String]) {
        for entry in &mut self.projects {
            entry.conversations.retain(|c| !ids.iter().any(|id| id == &c.id));
        }
        if let Some(store) = self.store.as_mut() {
            for id in ids {
                data::store_remove_conversation(store, id);
            }
        }
    }

    fn conversation_by_id(&self, id: &str) -> Option<ConversationSummary> {
        self.projects.iter().find_map(|e| e.conversations.iter().find(|c| c.id == id).cloned())
    }

    fn project_index_for_conversation(&self, conv: &ConversationSummary) -> Option<usize> {
        self.selected.filter(|&i| self.projects.get(i).is_some_and(|e| e.project.path == conv.cwd)).or_else(|| {
            self.projects.iter().position(|e| e.project.path == conv.cwd || conv.cwd.starts_with(&e.project.path))
        })
    }

    // ---- avatars -----------------------------------------------------------------------

    fn avatar_now_ms(&self) -> u64 {
        self.avatar_epoch.elapsed().as_millis() as u64
    }

    fn wink_project(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(key) = self.projects.get(ix).map(sidebar::project_key) {
            self.trigger_avatar_wink(&key, cx);
        }
    }

    pub fn avatar_pose(&self, id: &str) -> AvatarPose {
        let now = self.avatar_now_ms();
        self.avatar_anim.get(id).map(|s| s.pose(now)).unwrap_or_default()
    }

    /// One state per visible project row; nothing runs once the sidebar shows no project.
    fn sync_avatars(&mut self, cx: &mut Context<Self>) {
        let ids: HashSet<String> = if self.sidebar_visible {
            let mut ids: HashSet<String> = self.projects.iter().map(sidebar::project_key).collect();
            ids.insert(master_panel::AVATAR_KEY.to_string());
            ids
        } else {
            HashSet::new()
        };
        self.avatar_anim.retain(|id, _| ids.contains(id));
        self.avatar_bounds.borrow_mut().retain(|id, _| ids.contains(id));
        let now = self.avatar_now_ms();
        let mut added = false;
        for id in ids {
            if !self.avatar_anim.contains_key(&id) {
                self.avatar_anim.insert(id.clone(), AvatarAnimState::new(&id, now));
                added = true;
            }
        }
        let mut cues = self.project_cues(cx);
        cues.insert(master_panel::AVATAR_KEY.to_string(), self.master.cue());
        let mut cue_changed = false;
        for (id, st) in self.avatar_anim.iter_mut() {
            let cue = cues.get(id).copied().unwrap_or(AvatarCue::None);
            if st.cue() != cue {
                st.set_cue(cue);
                cue_changed = true;
            }
        }
        if cue_changed {
            self.wake_avatars_if_idle(cx);
        }
        if self.avatar_anim.is_empty() {
            self.avatar_ticker = None;
            self.avatar_animating = false;
        } else if added || self.avatar_ticker.is_none() {
            self.wake_avatars(cx);
        }
    }

    /// Restarts the ticker now: 16 ms frames while something moves, otherwise
    /// a single sleep until the nearest blink or idle glance.
    fn wake_avatars(&mut self, cx: &mut Context<Self>) {
        self.avatar_animating = true;
        self.avatar_ticker = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some(wait)) = this.update(cx, |ws, cx| ws.step_avatars(cx)) else { break };
                cx.background_executor().timer(wait).await;
            }
        }));
    }

    fn wake_avatars_if_idle(&mut self, cx: &mut Context<Self>) {
        if !self.avatar_animating {
            self.wake_avatars(cx);
        }
    }

    fn step_avatars(&mut self, cx: &mut Context<Self>) -> Option<Duration> {
        if self.avatar_anim.is_empty() {
            self.avatar_animating = false;
            return None;
        }
        let now = self.avatar_now_ms();
        let dt = now.saturating_sub(self.avatar_last_ms).clamp(1, 33) as f32;
        self.avatar_last_ms = now;
        let mut active = false;
        for st in self.avatar_anim.values_mut() {
            active |= st.advance(now, dt);
        }
        if active || self.avatar_animating {
            cx.notify();
        }
        self.avatar_animating = active;
        if active {
            return Some(Duration::from_millis(16));
        }
        let next = self.avatar_anim.values().map(AvatarAnimState::next_wake_ms).min()?;
        Some(Duration::from_millis(next.saturating_sub(now).max(1)))
    }

    /// Sidebar row hover: eyes follow the pointer, then return to rest.
    pub fn avatar_hover(&mut self, id: &str, hovered: bool, cx: &mut Context<Self>) {
        if let Some(st) = self.avatar_anim.get_mut(id) {
            if hovered {
                // Turn to face the user right away, before the first mouse move.
                st.set_hover_target(0.0, 0.0);
            } else {
                st.clear_hover();
            }
            self.wake_avatars_if_idle(cx);
        }
    }

    pub fn avatar_look_at(&mut self, id: &str, pos: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(b) = self.avatar_bounds.borrow().get(id).copied() else { return };
        let Some(st) = self.avatar_anim.get_mut(id) else { return };
        let c = b.center();
        let (dx, dy) = (f32::from(pos.x - c.x), f32::from(pos.y - c.y));
        // Saturates toward GAZE_MAX_PX as the pointer moves away from the avatar.
        let k = GAZE_MAX_PX / (dx.hypot(dy) + 16.0);
        st.set_hover_target(dx * k, dy * k);
        self.wake_avatars_if_idle(cx);
    }

    /// Live sessions currently open in panes, in pane order.
    pub fn session_snapshots(&self, cx: &App) -> Vec<SessionAttention> {
        let mut out = Vec::new();
        for (i, pane) in self.panes.iter().enumerate() {
            let p = pane.read(cx);
            if p.kind.is_none() {
                continue;
            }
            let project_name = p.project.as_ref().map(|pr| pr.name.clone()).unwrap_or_default();
            let project_key = p
                .project
                .as_ref()
                .map(|pr| crate::avatar::project_avatar_key(&pr.path.to_string_lossy(), &pr.name))
                .unwrap_or_default();
            out.push(SessionAttention {
                pane: i,
                project_key,
                project_name,
                title: self.master_title(i, cx),
                snippet: p.last_snippet(),
                state: match attention::state_of(p.transcript.status, self.done_unread[i]) {
                    // Stopped on purpose is not an error to look at.
                    AttentionState::Error
                        if self.master.board.on_pane(i).is_some_and(|j| j.state == crate::master_jobs::JobState::Stopped) =>
                    {
                        AttentionState::Idle
                    }
                    state => state,
                },
                request_id: p.pending_approval().filter(|_| p.pending_questions().is_none()),
            });
        }
        out
    }

    /// Working sessions plus running Claude subagents, for Mission Control and the live strip.
    pub fn running_entries(&self, cx: &App) -> Vec<crate::running::RunningEntry> {
        let sessions = self.session_snapshots(cx);
        let mut subagents = Vec::new();
        for (i, pane) in self.panes.iter().enumerate() {
            let p = pane.read(cx);
            if p.kind.is_none() {
                continue;
            }
            let project_name = p.project.as_ref().map(|pr| pr.name.clone()).unwrap_or_default();
            subagents.push((i, project_name, p.title(), p.transcript.subagents.clone()));
        }
        crate::running::collect_running(&sessions, &subagents)
    }

    pub fn mission_nav(&self, cx: &App) -> crate::running::MissionNav {
        let sessions = self.session_snapshots(cx);
        let running = self.running_entries(cx);
        crate::running::nav_state(&sessions, &running)
    }

    fn project_cues(&self, cx: &App) -> HashMap<String, AvatarCue> {
        let mut by_project: HashMap<String, Vec<AttentionState>> = HashMap::new();
        for s in self.session_snapshots(cx) {
            by_project.entry(s.project_key).or_default().push(s.state);
        }
        by_project.into_iter().map(|(k, states)| (k, crate::avatar::cue_for_project(states))).collect()
    }

    pub fn avatar_cue(&self, key: &str, cx: &App) -> AvatarCue {
        self.project_cues(cx).get(key).copied().unwrap_or(AvatarCue::None)
    }

    fn pane_is_focused(&self, ix: usize) -> bool {
        ix == self.focused
            && self.layout.contains(ix)
            && self.window_active
            && !(self.mission_control || self.master_open || self.settings_open)
    }

    /// The Master page is what the window shows.
    pub(crate) fn master_on_screen(&self) -> bool {
        self.master_open && !self.settings_open
    }

    /// The turn of pane `ix` ended and the user has not looked at it yet.
    pub(crate) fn is_unread(&self, ix: usize) -> bool {
        self.done_unread.get(ix).copied().unwrap_or(false)
    }

    fn clear_unread_if_focused(&mut self, ix: usize) {
        if ix < self.done_unread.len() && self.pane_is_focused(ix) {
            self.done_unread[ix] = attention::unread_after_focus();
        }
    }

    fn on_turn_began(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.turn_armed.get(ix) == Some(&false) {
            self.notify_gate.begin_turn(ix);
            self.turn_armed[ix] = true;
            self.done_unread[ix] = false;
        }
        cx.notify();
    }

    fn on_turn_finished(&mut self, ix: usize, is_error: bool, cx: &mut Context<Self>) {
        if ix >= self.panes.len() {
            return;
        }
        self.turn_armed[ix] = false;
        let focused = self.pane_is_focused(ix);
        self.done_unread[ix] = attention::unread_after_turn(focused, is_error);
        let (title, snippet) = {
            let p = self.panes[ix].read(cx);
            (p.title(), p.last_snippet())
        };
        // A task reports to the agent that asked for it, and an agent that waits for its tasks is not done.
        if self.on_a_task(ix, cx) || self.has_running_tasks(ix, cx) {
            self.done_unread[ix] = false;
            cx.notify();
            return;
        }
        // The Master tells the end of its own work, once all of it is over.
        if self.master_tells_end(ix) {
            cx.notify();
            return;
        }
        notify::emit(
            &mut self.notify_gate,
            &AppNotifier(cx),
            settings::notifications_enabled(),
            focused,
            self.window_active,
            ix,
            NotifyKind::TurnFinished,
            crate::usage::now_ms().max(0) as u64,
            notify::turn_finished_note(ix, &title, &snippet),
        );
        cx.notify();
    }

    /// The user clicked a notification: the Master's opens the summary of its work.
    fn open_clicked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tag = cx.try_global::<notify::Clicked>().and_then(|c| c.0.clone());
        if tag.is_none() {
            return;
        }
        cx.set_global(notify::Clicked::default());
        cx.activate(true);
        window.activate_window();
        if tag.as_deref() == Some(notify::MASTER_TAG) {
            self.master_show_summary(window, cx);
        }
    }

    fn on_approval_needed(&mut self, ix: usize, tool: &str, cx: &mut Context<Self>) {
        if ix >= self.panes.len() {
            return;
        }
        let focused = self.pane_is_focused(ix);
        let title = self.panes[ix].read(cx).title();
        notify::emit(
            &mut self.notify_gate,
            &AppNotifier(cx),
            settings::notifications_enabled(),
            focused,
            self.window_active,
            ix,
            NotifyKind::ApprovalRequested,
            crate::usage::now_ms().max(0) as u64,
            notify::approval_note(ix, &title, tool),
        );
        cx.notify();
    }

    fn on_session_failed(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.turn_armed.len() {
            self.turn_armed[ix] = false;
            self.done_unread[ix] = false;
        }
        cx.notify();
    }

    pub fn toggle_mission_control(&mut self, cx: &mut Context<Self>) {
        self.mission_control = !self.mission_control;
        if self.mission_control {
            self.master_open = false;
        }
        if !self.mission_control {
            self.clear_unread_if_focused(self.focused);
        }
        cx.notify();
    }

    /// `⌘J`: focus the next session that needs attention.
    pub fn jump_attention(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sessions = self.session_snapshots(cx);
        if let Some(pane) = attention::next_attention(&sessions, self.focused) {
            self.jump_to_pane(pane, window, cx);
        }
    }

    /// Show `pane`, expanding the layout if needed, and clear its unread mark.
    pub fn jump_to_pane(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.panes.len() {
            return;
        }
        self.mission_control = false;
        self.master_open = false;
        if !self.layout.contains(ix) {
            let target = if self.layout.contains(self.focused) { self.focused } else { self.layout.leaves()[0] };
            if self.layout.count() < crate::tiles::MAX_PANES {
                self.layout.split(target, ix, crate::tiles::Dir::Row);
            } else {
                self.layout.replace(target, ix);
            }
        }
        if let Some(path) = self.panes[ix].read(cx).project.as_ref().map(|p| p.path.clone())
            && let Some(pi) = self.projects.iter().position(|e| e.project.path == path)
        {
            self.selected = Some(pi);
        }
        self.set_focus(ix, window, cx);
    }

    /// Inline Allow / Deny from the queue or Mission Control, without switching tabs.
    pub fn decide_approval(&mut self, ix: usize, allow: bool, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(ix).cloned() else { return };
        let Some(request_id) = pane.read(cx).pending_approval() else { return };
        // A plan accepted from afar keeps asking before each change.
        let plan = pane.read(cx).transcript.items.iter().rev().any(
            |i| matches!(i, crate::session::Item::Approval { request_id: r, ask: crate::session::Ask::Plan(_), .. } if *r == request_id),
        );
        let decision = if allow && plan {
            agentdeck_core::ApprovalDecision::AllowForSession
        } else if allow {
            agentdeck_core::ApprovalDecision::Allow
        } else {
            agentdeck_core::ApprovalDecision::Deny { message: None }
        };
        pane.update(cx, |p, cx| p.approve(request_id, decision, cx));
        cx.notify();
    }

    /// Fold/unfold, open or activity: wink + small bounce on that project's avatar.
    pub fn trigger_avatar_wink(&mut self, id: &str, cx: &mut Context<Self>) {
        let now = self.avatar_now_ms();
        self.avatar_anim
            .entry(id.to_string())
            .or_insert_with(|| AvatarAnimState::new(id, now))
            .trigger_wink(now);
        self.wake_avatars_if_idle(cx);
    }

    // ---- usage -------------------------------------------------------------------------

    fn usage_refresh_wait(&self, cx: &App) -> Duration {
        let now = usage::now_ms();
        let periodic = Duration::from_secs(300);
        match self.usage.read(cx).next_reset_ms() {
            Some(reset) if reset <= now => Duration::from_secs(2),
            Some(reset) => {
                let until = Duration::from_millis((reset - now).max(0) as u64 + 1500);
                until.min(periodic).max(Duration::from_secs(2))
            }
            None => periodic,
        }
    }

    /// Fetch the limits of both agents on the tokio runtime (no quota spent).
    pub fn refresh_usage(&mut self, cx: &mut Context<Self>) {
        if usage::fake_enabled() {
            self.usage.update(cx, |u, cx| {
                for kind in usage::KINDS {
                    u.merge(usage::fake_snapshot(kind), cx);
                }
            });
            self.flush_usage_waiters(None, cx);
            return;
        }
        let started = self.usage.update(cx, |u, _| u.try_begin_refresh());
        if !started {
            return;
        }
        for kind in usage::KINDS {
            self.fetch_usage_kind(kind, true, cx);
        }
        // Codex only tells its models to whom asks: they can be named before any chat with it.
        if !crate::chat_pane::models_known(AgentKind::Codex) && agentdeck_core::cli::cli_installed(AgentKind::Codex) {
            let _ = crate::session::runtime().spawn(async {
                if let Ok(models) = agentdeck_codex::list_models().await
                    && !models.is_empty()
                {
                    crate::chat_pane::learn_models(AgentKind::Codex, models);
                }
            });
        }
    }

    /// Fetch one agent's limits. `counted` fetches belong to a `refresh_usage` round.
    fn fetch_usage_kind(&mut self, kind: AgentKind, counted: bool, cx: &mut Context<Self>) {
        self.usage.update(cx, |u, cx| u.set_loading(kind, cx));
        let task = crate::session::runtime().spawn(async move {
            match kind {
                AgentKind::Claude => ClaudeBackend::default().fetch_usage().await,
                AgentKind::Codex => CodexBackend::default().fetch_usage().await,
                AgentKind::Cursor | AgentKind::Copilot => agentdeck_acp::AcpBackend(kind).fetch_usage().await,
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |ws, cx| {
                ws.usage.update(cx, |u, cx| {
                    match result {
                        Ok(Ok(snap)) => u.merge(snap, cx),
                        Ok(Err(e)) => u.fail(kind, format!("{e:#}"), cx),
                        Err(e) => u.fail(kind, e.to_string(), cx),
                    }
                    if counted {
                        u.finish_one_refresh();
                    }
                });
                ws.flush_usage_waiters(Some(kind), cx);
            })
            .ok();
        })
        .detach();
    }

    /// `/usage`: refresh, then post the summary in `pane` (at once when nothing is in flight).
    fn show_usage(&mut self, kind: AgentKind, pane: WeakEntity<ChatPane>, cx: &mut Context<Self>) {
        self.usage_waiters.push((pane, kind));
        self.refresh_usage(cx);
        if !self.usage.read(cx).get(kind).loading {
            self.flush_usage_waiters(Some(kind), cx);
        }
    }

    fn flush_usage_waiters(&mut self, kind: Option<AgentKind>, cx: &mut Context<Self>) {
        let (ready, keep): (Vec<_>, Vec<_>) =
            std::mem::take(&mut self.usage_waiters).into_iter().partition(|(_, k)| kind.is_none_or(|kind| *k == kind));
        self.usage_waiters = keep;
        for (pane, k) in ready {
            let text = usage::format_usage_summary(k, self.usage.read(cx).get(k), usage::now_ms());
            pane.update(cx, |p, cx| p.push_notice(text, cx)).ok();
        }
    }

    /// Run `login` / `logout` of the official CLI. `origin` gets the progress notices
    /// (the focused pane when the card's button was used).
    pub fn run_auth(
        &mut self,
        kind: AgentKind,
        action: AuthAction,
        origin: Option<WeakEntity<ChatPane>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.usage.read(cx).get(kind).auth_busy {
            return;
        }
        self.usage.update(cx, |u, cx| u.set_auth_busy(kind, true, cx));
        let target = origin.unwrap_or_else(|| self.panes[self.focused].downgrade());
        let name = theme::agent_name(kind);
        let start = match action {
            AuthAction::Login => tr!("Connexion à {name}… terminez dans le navigateur.", "Signing in to {name}… finish in the browser."),
            AuthAction::Logout => tr!("Déconnexion de {name}…", "Signing out of {name}…"),
        };
        target.update(cx, |p, cx| p.push_notice(start, cx)).ok();
        let task = crate::session::runtime().spawn(crate::auth::run(kind, action));
        cx.spawn_in(window, async move |this, cx| {
            let outcome = task.await.unwrap_or_else(|e| AuthOutcome::Failed(e.to_string()));
            this.update_in(cx, |ws, window, cx| ws.finish_auth(kind, action, outcome, target, window, cx)).ok();
        })
        .detach();
    }

    fn finish_auth(
        &mut self,
        kind: AgentKind,
        action: AuthAction,
        outcome: AuthOutcome,
        target: WeakEntity<ChatPane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.usage.update(cx, |u, cx| u.set_auth_busy(kind, false, cx));
        let name = theme::agent_name(kind);
        let notice = match (action, outcome) {
            (AuthAction::Login, AuthOutcome::Done) => {
                self.fetch_usage_kind(kind, false, cx);
                for pane in self.panes.clone() {
                    if pane.read(cx).needs_restart_after_login(kind) {
                        pane.update(cx, |p, cx| p.restart_session(window, cx));
                    }
                }
                tr!("Connecté à {name}. Quotas actualisés.", "Signed in to {name}. Limits refreshed.")
            }
            (AuthAction::Login, AuthOutcome::OpenedTerminal) => {
                tr!("Terminez la connexion à {name} dans Terminal, puis tapez /usage.", "Finish signing in to {name} in Terminal, then type /usage.")
            }
            (AuthAction::Logout, AuthOutcome::Done | AuthOutcome::OpenedTerminal) => {
                self.usage.update(cx, |u, cx| u.reset(kind, cx));
                self.fetch_usage_kind(kind, false, cx);
                tr!("Déconnecté de {name}.", "Signed out of {name}.")
            }
            (AuthAction::Login, AuthOutcome::Failed(e)) => tr!("Connexion à {name} échouée : {e}", "Signing in to {name} failed: {e}"),
            (AuthAction::Logout, AuthOutcome::Failed(e)) => tr!("Déconnexion de {name} échouée : {e}", "Signing out of {name} failed: {e}"),
        };
        target.update(cx, |p, cx| p.push_notice(notice, cx)).ok();
    }

    pub fn toggle_usage(&mut self, cx: &mut Context<Self>) {
        self.usage_open = usage::usage_after_toggle(self.usage_open);
        cx.notify();
    }

    pub fn close_usage(&mut self, cx: &mut Context<Self>) {
        if self.usage_open {
            self.usage_open = usage::usage_after_outside_click(self.usage_open);
            cx.notify();
        }
    }

    fn escape_usage(&mut self, cx: &mut Context<Self>) {
        if self.usage_open {
            self.usage_open = usage::usage_after_escape(self.usage_open);
            cx.notify();
        }
    }

    // ---- layout / focus ---------------------------------------------------------------

    pub fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        self.master_open = false;
        self.layout = layout;
        if !self.layout.contains(self.focused) {
            self.focused = 0;
        }
        self.apply_focus(cx);
        cx.notify();
    }

    /// Top-bar split: add a pane next to the focused one (`Row`) or below it (`Column`)
    /// and start a new conversation there, same project and agent. Up to `MAX_PANES`.
    pub fn add_split(&mut self, dir: crate::tiles::Dir, window: &mut Window, cx: &mut Context<Self>) {
        let free: Vec<usize> = (0..self.panes.len().min(crate::tiles::MAX_PANES))
            .filter(|ix| !self.layout.contains(*ix))
            .collect();
        // Prefer a pane with no session, so a hidden running chat is not reused.
        let Some(new) = free.iter().copied().find(|ix| self.panes[*ix].read(cx).kind.is_none()).or(free.first().copied())
        else {
            return;
        };
        let target = if self.layout.contains(self.focused) { self.focused } else { self.layout.leaves()[0] };
        let (kind, project) = {
            let p = self.panes[target].read(cx);
            (p.kind, p.project.clone())
        };
        self.master_open = false;
        self.layout.split(target, new, dir);
        let pane = self.panes[new].clone();
        if pane.read(cx).kind.is_none()
            && let (Some(kind), Some(project)) = (kind, project)
        {
            pane.update(cx, |p, cx| p.begin(kind, project, None, window, cx));
        }
        self.set_focus(new, window, cx);
    }

    /// Take pane `ix` out of the split. Its chat stays in the sidebar and its agent goes on.
    pub fn hide_pane(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.layout.remove(ix) {
            return;
        }
        // Nothing was said there: no agent is kept waiting for it.
        self.panes[ix].update(cx, |p, cx| {
            if p.is_fresh_chat() {
                p.close_session(cx);
            }
        });
        if self.focused == ix {
            let next = self.layout.leaves()[0];
            self.set_focus(next, window, cx);
        } else {
            self.apply_focus(cx);
        }
        cx.notify();
    }

    /// Deletion from a pane's menu: its chat leaves the sidebar (same as the trash button)
    /// and, when several panes are shown, its split closes too.
    pub fn close_pane(
        &mut self,
        ix: usize,
        conv: Option<ConversationSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The pane leaves first: deleting the focused chat opens another one in its place.
        self.hide_pane(ix, window, cx);
        if let Some(conv) = conv
            && let Some(pi) = self.project_index_for_conversation(&conv)
        {
            self.delete_conversation(pi, conv, window, cx);
        }
    }

    fn apply_focus(&mut self, cx: &mut Context<Self>) {
        let multi = self.layout.count() > 1;
        for (i, pane) in self.panes.iter().enumerate() {
            let on = i == self.focused;
            pane.update(cx, |p, cx| {
                if p.focused != on || p.multi != multi {
                    p.focused = on;
                    p.multi = multi;
                    cx.notify();
                }
            });
        }
    }

    pub fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        cx.notify();
    }

    pub fn toggle_changes(&mut self, cx: &mut Context<Self>) {
        if self.changes.visible && self.side.tab == Tab::Changes {
            self.close_side(cx);
        } else {
            self.open_side(Tab::Changes, cx);
        }
    }

    pub fn open_changes_on(&mut self, path: String, cx: &mut Context<Self>) {
        self.open_side(Tab::Changes, cx);
        // Tool calls report absolute paths, the snapshot holds repo-relative ones.
        let path = self
            .changes
            .snapshot
            .files
            .iter()
            .find(|f| f.path.ends_with(&path) || path.ends_with(&f.path))
            .map(|f| f.path.clone())
            .unwrap_or(path);
        self.show_change(path, cx);
    }

    /// Click on a file row: fold or unfold its diff.
    /// A click on a changed file: an image or a video has no diff to read, it opens in the viewer.
    pub fn open_change(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        let file = self.focused_session_cwd(cx).map(|cwd| cwd.join(&path)).filter(|f| {
            f.is_file() && media_viewer::kind_of(f).is_some() && f.extension().is_some_and(|e| !e.eq_ignore_ascii_case("svg"))
        });
        match file {
            Some(file) => media_viewer::open(&file, window, cx),
            None => self.select_change(path, cx),
        }
    }

    pub fn select_change(&mut self, path: String, cx: &mut Context<Self>) {
        self.changes.revert_armed = None;
        self.changes.selected = Some(path.clone());
        if !self.changes.expanded.remove(&path) {
            self.show_change(path, cx);
        }
        cx.notify();
    }

    fn show_change(&mut self, path: String, cx: &mut Context<Self>) {
        self.changes.selected = Some(path.clone());
        self.changes.expanded.insert(path.clone());
        self.load_diffs(vec![path], cx);
        cx.notify();
    }

    /// Read the diffs of `paths` off the UI thread.
    fn load_diffs(&mut self, paths: Vec<String>, cx: &mut Context<Self>) {
        let Some(cwd) = self.focused_session_cwd(cx) else { return };
        let files: Vec<(String, bool)> = paths
            .into_iter()
            .map(|p| {
                let staged = self.changes.snapshot.files.iter().any(|f| f.path == p && f.staged);
                (p, staged)
            })
            .collect();
        if files.is_empty() {
            return;
        }
        let load = cx.background_spawn(async move {
            files
                .into_iter()
                .map(|(path, staged)| {
                    let diff = changes::load_diff(cwd.clone(), path.clone(), staged);
                    (path, diff)
                })
                .collect::<Vec<_>>()
        });
        cx.spawn(async move |this, cx| {
            let diffs = load.await;
            this.update(cx, |ws, cx| {
                ws.changes.diffs.extend(diffs);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn toggle_expand_all(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<String> = self.changes.visible_files().into_iter().map(|f| f.path).collect();
        if paths.iter().all(|p| self.changes.expanded.contains(p)) {
            self.changes.expanded.clear();
        } else {
            self.changes.expanded.extend(paths.iter().cloned());
            self.load_diffs(paths, cx);
        }
        cx.notify();
    }

    /// Undoing a file's changes loses work: the first click arms, the second one does it.
    pub fn revert_change(&mut self, path: String, cx: &mut Context<Self>) {
        if self.changes.revert_armed.as_deref() != Some(path.as_str()) {
            self.changes.revert_armed = Some(path);
            cx.notify();
            return;
        }
        self.changes.revert_armed = None;
        let Some(cwd) = self.focused_session_cwd(cx) else { return };
        if let Err(err) = git::revert_file(&cwd, &path) {
            self.panes[self.focused].update(cx, |p, cx| p.push_notice(tr!("Annulation échouée : {err}", "Revert failed: {err}"), cx));
        }
        self.changes.diffs.remove(&path);
        if self.changes.selected.as_deref() == Some(path.as_str()) {
            self.changes.selected = None;
            self.changes.comment_target = None;
        }
        self.reload_changes(cx);
    }

    pub fn begin_diff_comment(&mut self, path: String, line: u32, window: &mut Window, cx: &mut Context<Self>) {
        self.changes.comment_target = Some(CommentTarget { path, line });
        self.comment_input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub fn cancel_diff_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.changes.comment_target = None;
        self.comment_input.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    pub fn queue_diff_comment(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(target) = self.changes.comment_target.clone() else { return };
        let comment = self.comment_input.read(cx).value().trim().to_string();
        if comment.is_empty() {
            return;
        }
        self.changes.notes.push(DiffNote { path: target.path, line: target.line, comment });
        self.changes.comment_target = None;
        self.comment_input.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    pub fn send_diff_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = diff_notes::format_queue(&self.changes.notes);
        if text.is_empty() {
            return;
        }
        self.changes.notes.clear();
        self.panes[self.focused].update(cx, |p, cx| p.prefill_composer(text, window, cx));
        cx.notify();
    }

    pub fn arm_verify(&mut self, _cx: &mut Context<Self>) {
        self.verify_armed = true;
    }

    pub fn on_turn_completed(&mut self, cx: &mut Context<Self>) {
        self.reload_changes(cx);
        self.maybe_auto_verify(cx);
    }

    pub fn toggle_verify_drawer(&mut self, cx: &mut Context<Self>) {
        self.ship.open = false;
        if settings::verify_disabled() {
            self.verify_status = VerifyStatus::Disabled;
            self.verify_drawer = !self.verify_drawer;
            cx.notify();
            return;
        }
        self.verify_drawer = !self.verify_drawer;
        if self.verify_drawer && !matches!(self.verify_status, VerifyStatus::Running) {
            self.start_verify(false, cx);
        }
        cx.notify();
    }

    pub fn start_verify(&mut self, auto: bool, cx: &mut Context<Self>) {
        if settings::verify_disabled() {
            self.verify_status = VerifyStatus::Disabled;
            cx.notify();
            return;
        }
        if matches!(self.verify_status, VerifyStatus::Running) {
            return;
        }
        let Some(cwd) = self.focused_session_cwd(cx) else {
            self.verify_status = VerifyStatus::Unavailable;
            cx.notify();
            return;
        };
        let override_key = self.focused_cwd().unwrap_or_else(|| cwd.clone());
        let override_cmd = settings::verify_override(&override_key);
        let Some(command) = verify::resolve_command(&cwd, override_cmd.as_deref()) else {
            self.verify_status = VerifyStatus::Unavailable;
            self.verify_output = t("Aucune commande de vérification pour ce projet.", "No verification command for this project.").into();
            cx.notify();
            return;
        };
        if auto {
            self.verify_armed = false;
        }
        self.verify_generation = self.verify_generation.wrapping_add(1);
        let generation = self.verify_generation;
        self.verify_status = VerifyStatus::Running;
        self.verify_command = command.clone();
        self.verify_output.clear();
        cx.notify();
        let load = cx.background_spawn({
            let cwd = cwd.clone();
            async move { crate::session::runtime().block_on(verify::run(cwd, command)) }
        });
        cx.spawn(async move |this, cx| {
            let outcome = load.await;
            this.update(cx, |ws, cx| {
                if ws.verify_generation != generation {
                    return;
                }
                ws.verify_command = outcome.command.clone();
                ws.verify_output = outcome.output.clone();
                ws.verify_status = if outcome.success() { VerifyStatus::Passed } else { VerifyStatus::Failed };
                if auto && !outcome.success() {
                    ws.verify_drawer = true;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn maybe_auto_verify(&mut self, cx: &mut Context<Self>) {
        let Some(cwd) = self.focused_session_cwd(cx) else { return };
        // Someone still writes there: half-done code fails for nothing. The turn that brings the last
        // report back checks.
        let writing = |p: &Entity<ChatPane>| {
            let p = p.read(cx);
            p.session_cwd().as_ref() == Some(&cwd) && (p.is_busy() || p.members().iter().any(|m| m.phase.running()))
        };
        if self.panes.iter().any(writing) {
            return;
        }
        let dirty = git::dirty(&cwd);
        let running = matches!(self.verify_status, VerifyStatus::Running);
        if verify::should_auto_run(settings::verify_disabled(), running, dirty, self.verify_armed) {
            self.start_verify(true, cx);
        } else {
            self.verify_armed = false;
        }
    }

    pub fn send_verify_failure(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.verify_status, VerifyStatus::Failed) {
            return;
        }
        let text = verify::failure_prefill(&self.verify_command, &self.verify_output);
        self.panes[self.focused].update(cx, |p, cx| p.prefill_composer(text, window, cx));
    }

    pub fn focused_cwd(&self) -> Option<std::path::PathBuf> {
        self.selected.and_then(|i| self.projects.get(i)).map(|e| e.project.path.clone())
    }

    pub(crate) fn focused_session_cwd(&self, cx: &App) -> Option<std::path::PathBuf> {
        self.panes.get(self.focused).and_then(|p| p.read(cx).session_cwd()).or_else(|| self.focused_cwd())
    }

    pub fn reload_changes(&mut self, cx: &mut Context<Self>) {
        let Some(cwd) = self.focused_session_cwd(cx) else { return };
        let session_paths = self.session_changed_paths(cx);
        let load = cx.background_spawn(async move { git_snapshot(cwd) });
        cx.spawn(async move |this, cx| {
            let snap = load.await;
            this.update(cx, |ws, cx| {
                ws.changes.snapshot = snap;
                ws.changes.session_paths = session_paths;
                ws.changes.diffs.clear();
                let open: Vec<String> = ws.changes.expanded.iter().chain(&ws.changes.selected).cloned().collect();
                ws.load_diffs(open, cx);
                ws.refresh_arena_stats(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        self.reload_side(cx);
        if let Some(pane) = self.panes.get(self.focused) {
            pane.update(cx, |p, cx| {
                p.refresh_worktree_stat();
                cx.notify();
            });
        }
    }

    fn session_changed_paths(&self, cx: &App) -> std::collections::HashSet<String> {
        let pane = self.panes[self.focused].read(cx);
        pane.transcript
            .items
            .iter()
            .filter_map(|i| match i {
                crate::session::Item::Tool { summary, name, .. }
                    if crate::messages::tool_icon(name) == "file-pen" && !summary.contains(' ') =>
                {
                    Some(summary.clone())
                }
                _ => None,
            })
            .collect()
    }

    pub fn toggle_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = !self.palette_open;
        if self.palette_open {
            self.palette_sel = 0;
            self.palette_query.update(cx, |s, cx| {
                s.set_value("", window, cx);
                s.focus(window, cx);
            });
        }
        cx.notify();
    }

    pub fn close_palette(&mut self, cx: &mut Context<Self>) {
        if self.palette_open {
            self.palette_open = false;
            cx.notify();
        }
    }

    pub fn confirm_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.palette_query.read(cx).value().to_string();
        let rows = palette::items(self, &query);
        if let Some(item) = rows.get(self.palette_sel).cloned() {
            self.run_palette(item, window, cx);
        }
    }

    pub fn run_palette(&mut self, item: PaletteItem, window: &mut Window, cx: &mut Context<Self>) {
        self.palette_open = false;
        match item {
            PaletteItem::Action { id, .. } => palette::run_action(self, id, window, cx),
            PaletteItem::Project { index, .. } => self.select(index, cx),
            PaletteItem::Session { project, conv_id, .. } => {
                if let Some(conv) = self.projects.get(project).and_then(|e| e.conversations.iter().find(|c| c.id == conv_id)).cloned()
                {
                    self.open_conversation(project, conv, window, cx);
                }
            }
        }
        cx.notify();
    }

    pub fn layout_changes(&mut self, window_w: f32) {
        if !self.changes.visible {
            self.changes.overlay = false;
            return;
        }
        let sidebar = if self.sidebar_visible { self.sidebar_width } else { 0.0 };
        let chat_min = if self.layout.count() == 1 { theme::CHAT_MIN_W } else { theme::CHAT_MIN_W_TWO };
        if window_w - sidebar - self.changes.width < chat_min && self.sidebar_visible {
            self.sidebar_visible = false;
        }
        let sidebar = if self.sidebar_visible { self.sidebar_width } else { 0.0 };
        self.changes.overlay = window_w - sidebar - self.changes.width < chat_min;
        let max_w = (window_w * SIDE_MAX).max(theme::CHANGES_MIN_W);
        self.changes.width = self.changes.width.clamp(theme::CHANGES_MIN_W, max_w);
    }
}

fn git_snapshot(cwd: std::path::PathBuf) -> crate::git::GitSnapshot {
    crate::git::snapshot(&cwd)
}

pub(crate) fn create_session_worktree(repo: &Path, label: &str) -> anyhow::Result<Worktree> {
    let store = worktree::store_for_repo(repo, &worktree::default_store_root())?;
    worktree::create(repo, &store, label)
}

impl Workspace {

    /// Lower-cased sidebar filter text.
    pub fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    pub fn set_focus(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.layout.contains(ix) {
            return;
        }
        self.focused = ix;
        self.apply_focus(cx);
        self.clear_unread_if_focused(ix);
        self.panes[ix].update(cx, |p, cx| p.focus_input(window, cx));
        cx.notify();
    }

    pub fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_open = true;
        sync_alpha_slider(&self.alpha_slider, window, cx);
        self.sync_verify_cmd_input(window, cx);
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn sync_verify_cmd_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self
            .focused_cwd()
            .and_then(|p| settings::verify_override(&p))
            .unwrap_or_default();
        self.verify_cmd_input.update(cx, |s, cx| s.set_value(value, window, cx));
    }

    pub fn toggle_verify_disabled(&mut self, cx: &mut Context<Self>) {
        let disabled = !settings::verify_disabled();
        settings::persist(Settings { verify_disabled: disabled, ..settings::current() });
        self.verify_status = if disabled { VerifyStatus::Disabled } else { VerifyStatus::Idle };
        if disabled {
            self.verify_drawer = false;
        }
        cx.notify();
    }

    pub fn save_verify_override(&mut self, cx: &mut Context<Self>) {
        let Some(cwd) = self.focused_cwd() else { return };
        let cmd = self.verify_cmd_input.read(cx).value().trim().to_string();
        let mut settings = settings::current();
        let key = settings::project_key(&cwd);
        if cmd.is_empty() {
            settings.verify_commands.remove(&key);
        } else {
            settings.verify_commands.insert(key, cmd);
        }
        settings::persist(settings);
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_open {
            return;
        }
        self.settings_open = false;
        self.panes[self.focused].update(cx, |p, cx| p.focus_input(window, cx));
        cx.notify();
    }

    pub fn restore_chat_alpha(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        settings::persist(Settings { chat_alpha: None, ..settings::current() });
        sync_alpha_slider(&self.alpha_slider, window, cx);
        cx.notify();
    }

    pub fn set_notifications(&mut self, on: bool, cx: &mut Context<Self>) {
        settings::persist(Settings { notifications: on, ..settings::current() });
        cx.notify();
    }

    pub fn set_default_claude_model(&mut self, id: &'static str, cx: &mut Context<Self>) {
        settings::persist(Settings { default_claude_model: id.into(), ..settings::current() });
        cx.notify();
    }

    pub fn set_default_codex_model(&mut self, id: &'static str, cx: &mut Context<Self>) {
        settings::persist(Settings { default_codex_model: id.into(), ..settings::current() });
        cx.notify();
    }

    pub fn toggle_settings_section(&mut self, section: settings_page::Section, cx: &mut Context<Self>) {
        if !self.settings_sections.remove(&section) {
            self.settings_sections.insert(section);
        }
        cx.notify();
    }

    /// Every open view follows at once: what is rendered redraws, and the texts the inputs
    /// hold are set again. What was already written stays as it was.
    pub(crate) fn set_language(&mut self, language: Language, window: &mut Window, cx: &mut Context<Self>) {
        settings::persist(Settings { language, ..settings::current() });
        for (input, placeholder) in [
            (&self.search, t("Rechercher", "Search")),
            (&self.palette_query, t("Rechercher une conversation, une action, un projet", "Search chats, actions, projects")),
            (&self.comment_input, t("Commenter cette ligne", "Comment on this line")),
            (&self.verify_cmd_input, t("Détection automatique", "Auto-detect")),
        ] {
            input.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
        }
        for (input, placeholder) in [
            (&self.arena_prompt, t("Décris la tâche. Chaque candidat la reçoit telle quelle.", "Describe the task. Each candidate gets it as written.")),
            (&self.master_input, t("Écris au Master", "Write to Master")),
            (&self.ship.message, t("Message de commit", "Commit message")),
        ] {
            input.update(cx, |s, cx| s.set_placeholder(placeholder, window, cx));
        }
        for pane in self.panes.clone() {
            pane.update(cx, |p, cx| p.follow_language(window, cx));
        }
        self.files.update(cx, |f, cx| f.follow_language(window, cx));
        for browser in self.browsers.clone() {
            browser.update(cx, |b, cx| b.follow_language(window, cx));
        }
        crate::set_menus(cx);
        cx.refresh_windows();
        cx.notify();
    }

    pub fn set_color_theme(&mut self, color_theme: settings::ColorTheme, cx: &mut Context<Self>) {
        settings::persist(Settings { color_theme, ..settings::current() });
        theme::apply(cx);
        cx.refresh_windows();
    }

    pub fn set_user_bubble(&mut self, c: UserBubbleColor, cx: &mut Context<Self>) {
        settings::persist(Settings { user_bubble: c, ..settings::current() });
        for pane in &self.panes {
            let view = pane.read(cx).transcript_view.clone();
            view.update(cx, |t, cx| t.remeasure(cx));
        }
        cx.notify();
    }
}

fn sync_alpha_slider(slider: &Entity<SliderState>, window: &mut Window, cx: &mut App) {
    let alpha = settings::effective_alpha(settings::chat_alpha_override(), theme::is_dark());
    slider.update(cx, |s, cx| s.set_value(alpha, window, cx));
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::sync(cx);
        let window_w = f32::from(window.bounds().size.width);
        self.layout_changes(window_w);
        self.window_active = window.is_window_active();
        if self.window_active {
            self.clear_unread_if_focused(self.focused);
        }
        self.sync_avatars(cx);
        self.place_browsers(window, cx);
        self.place_files(window, cx);
        self.place_teams(cx);
        self.place_card(window, cx);
        div()
            .id("workspace")
            .track_focus(&self.focus_handle)
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                for pane in &this.panes {
                    pane.update(cx, |p, cx| p.close_overlay_from_pointer(cx));
                }
                this.close_usage(cx);
            }))
            .key_context("Workspace")
            .on_action(cx.listener(|this, _: &FocusPane1, w, cx| this.set_focus(0, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane2, w, cx| this.set_focus(1, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane3, w, cx| this.set_focus(2, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane4, w, cx| this.set_focus(3, w, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(cx.listener(|this, _: &ToggleChanges, _, cx| this.toggle_changes(cx)))
            .on_action(cx.listener(|this, _: &ToggleBrowser, w, cx| this.toggle_side(Tab::Browser, w, cx)))
            .on_action(cx.listener(|this, _: &ToggleFiles, w, cx| this.toggle_side(Tab::Files, w, cx)))
            .on_action(cx.listener(|this, _: &ToggleTerminal, w, cx| this.toggle_side(Tab::Terminal, w, cx)))
            .on_action(cx.listener(|this, _: &ToggleShip, w, cx| this.toggle_ship(w, cx)))
            .on_action(cx.listener(|this, _: &TogglePalette, w, cx| this.toggle_palette(w, cx)))
            .on_action(cx.listener(|this, _: &NewClaude, w, cx| {
                if let Some(pi) = this.selected {
                    this.new_draft(pi, Some(agentdeck_core::AgentKind::Claude), w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewCodex, w, cx| {
                if let Some(pi) = this.selected {
                    this.new_draft(pi, Some(agentdeck_core::AgentKind::Codex), w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenModelSwitcher, window, cx| {
                this.panes[this.focused].update(cx, |p, cx| p.toggle_model_popover(window, cx));
            }))
            .on_action(cx.listener(|this, _: &CycleEffort, _, cx| {
                this.panes[this.focused].update(cx, |p, cx| p.cycle_effort(cx));
            }))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| this.open_settings(window, cx)))
            .on_action(cx.listener(|this, _: &JumpAttention, window, cx| this.jump_attention(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleMissionControl, _, cx| this.toggle_mission_control(cx)))
            .on_action(cx.listener(|this, _: &ToggleMaster, window, cx| this.toggle_master(window, cx)))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.usage_open {
                    this.escape_usage(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.master_open && this.master.popover_open {
                    this.master.popover_open = false;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if this.palette_open {
                    this.close_palette(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.arena_setup_open {
                    this.close_arena_setup(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.interrogate_pick.is_some() {
                    this.close_interrogate_pick(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.ship.open {
                    this.close_ship(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.verify_drawer {
                    this.verify_drawer = false;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                // Page level: only once every popup above it is closed.
                if this.settings_open {
                    this.close_settings(window, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.arena_live.as_ref().is_some_and(|live| live.compare) {
                    this.toggle_arena_compare(cx);
                    cx.stop_propagation();
                    return;
                }
                // A page and a terminal have their own uses for Escape, and typing elsewhere must not close them.
                if this.changes.visible && !matches!(this.side.tab, Tab::Browser | Tab::Terminal) {
                    this.close_side(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.mission_control {
                    this.mission_control = false;
                    cx.notify();
                    cx.stop_propagation();
                }
            }))
            .on_drag_move::<DragSidebar>(cx.listener(|this, ev: &DragMoveEvent<DragSidebar>, _, cx| {
                let x = f32::from(ev.event.position.x);
                this.sidebar_width = x.clamp(theme::SIDEBAR_MIN_W, theme::SIDEBAR_MAX_W);
                cx.notify();
            }))
            .on_drag_move::<DragChanges>(cx.listener(move |this, ev: &DragMoveEvent<DragChanges>, window, cx| {
                let x = f32::from(ev.event.position.x);
                let w = f32::from(window.bounds().size.width);
                this.changes.width = (w - x).clamp(theme::CHANGES_MIN_W, w * SIDE_MAX);
                cx.notify();
            }))
            .relative()
            .size_full()
            .h_flex()
            .text_color(theme::text())
            .text_size(px(theme::TEXT_UI))
            .when(self.sidebar_visible, |d| {
                // Keep the previous wash under the sidebar only. Painting
                // `bg_window` across the chat would hide the native blur.
                d.child(div().h_full().flex_none().bg(theme::bg_window()).child(sidebar::render(self, cx)))
            })
            .child(if self.settings_open {
                settings_page::render(self, cx).into_any_element()
            } else if self.master_open {
                master_panel::render(self, window, cx).into_any_element()
            } else {
                tiles::render(self, cx).into_any_element()
            })
            .when(self.changes.visible, |d| d.child(side::render(self, cx)))
            .when(self.verify_drawer, |d| d.child(verify_panel::render(self, cx)))
            .when(self.ship.open, |d| d.child(crate::ship_panel::render(self, cx)))
            .when(self.usage_open && self.sidebar_visible, |d| d.child(usage::card(self, cx)))
            .when(self.palette_open, |d| d.child(palette::render(self, cx)))
            .children(arena_ui::setup_overlay(self, cx))
            .children(arena_ui::interrogate_overlay(self, cx))
            .child(self.media_viewer.clone())
    }
}
