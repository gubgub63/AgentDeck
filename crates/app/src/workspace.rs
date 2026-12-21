//! Root view: owns projects, panes, layout and focus; routes sidebar actions to panes.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use std::time::{Duration, Instant};

use agentdeck_claude::ClaudeBackend;
use agentdeck_codex::CodexBackend;
use agentdeck_core::arena::{ArenaRun, Winner};
use agentdeck_core::cli::{installed_clis, ArenaSlot};
use agentdeck_core::interrogate;
use agentdeck_core::worktree::{self, ApplyMode, ApplyResult, Worktree};
use agentdeck_core::{AgentBackend, AgentKind};
use agentdeck_store::{ConversationSummary, Project, Store};
use gpui_kit::component::input::{Escape, InputEvent, InputState, TextareaState};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::attention::{self, AttentionState, SessionAttention};
use crate::auth::{AuthAction, AuthOutcome};
use crate::avatar::{AvatarAnimState, AvatarCue, AvatarPose, GAZE_MAX_PX};
use crate::chat_pane::{ChatPane, PaneEvent};
use crate::changes::{self, ChangesState, CommentTarget};
use crate::diff_notes::{self, DiffNote};
use crate::verify::{self, VerifyStatus};
use crate::data;
use crate::git;
use crate::history::{self, ConversationBoard};
use crate::palette::{self, PaletteItem};
use crate::notify::{self, NotifyGate, NotifyKind, Notifier};
use crate::pstack::arena::{self as arena_ui, ArenaLive};
use crate::master_panel::{self, MasterState};
use crate::settings::{self, Settings, UserBubbleColor};
use crate::tiles::Layout;
use crate::usage::{self, UsageModel};
use crate::ui;
use crate::{messages, sidebar, theme, tiles};

actions!(
    agentdeck,
    [
        FocusPane1,
        FocusPane2,
        FocusPane3,
        FocusPane4,
        ToggleSidebar,
        ToggleChanges,
        TogglePalette,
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
    pub expanded: bool,
    pub show_all: bool,
    pub loading: bool,
    pub conversations: Vec<ConversationSummary>,
}

pub struct Workspace {
    store: Option<Store>,
    pub projects: Vec<ProjectEntry>,
    pub selected: Option<usize>,
    pub panes: Vec<Entity<ChatPane>>,
    pub layout: Layout,
    pub focused: usize,
    pub sidebar_visible: bool,
    pub sidebar_width: f32,
    /// Project row under the pointer; used to reveal the quiet `+` / `…` actions.
    pub hovered_project: Option<usize>,
    /// Conversation id under the pointer; used to reveal the quiet trash action.
    pub hovered_conversation: Option<String>,
    /// Conversations whose change summary is unfolded in the sidebar.
    pub summary_open: HashSet<String>,
    /// Project whose `+` or `…` menu is open, so the actions stay visible.
    pub sidebar_menu_project: Option<usize>,
    /// Sidebar filter field (projects and conversation titles).
    pub search: Entity<InputState>,
    /// Subscription limits of both agents (sidebar footer).
    pub usage: Entity<UsageModel>,
    pub usage_open: bool,
    pub changes: ChangesState,
    pub comment_input: Entity<InputState>,
    pub verify_cmd_input: Entity<InputState>,
    pub verify_status: VerifyStatus,
    pub verify_command: String,
    pub verify_output: String,
    pub verify_drawer: bool,
    verify_generation: u64,
    verify_armed: bool,
    sidebar_before_changes: Option<bool>,
    pub palette_open: bool,
    pub palette_query: Entity<InputState>,
    pub palette_sel: usize,
    pub settings_open: bool,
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
    done_unread: [bool; 4],
    /// True between `TurnBegan` and `TurnFinished` so send + backend start share one turn id.
    turn_armed: [bool; 4],
    notify_gate: NotifyGate,
    notifier: Box<dyn Notifier>,
    /// Last known window activation; background windows count as unfocused.
    window_active: bool,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
    /// Arena setup overlay.
    pub arena_setup_open: bool,
    pub arena_prompt: Entity<TextareaState>,
    pub arena_slots: Vec<ArenaSlot>,
    pub arena_candidate_count: usize,
    pub arena_secondary_cli: bool,
    pub arena_setup_error: Option<String>,
    pub arena_run: Option<ArenaRun>,
    pub arena_live: Option<ArenaLive>,
    /// Default CLI for Interrogate; `Some` while the backend picker is open.
    pub interrogate_pick: Option<AgentKind>,
    interrogate_cwd: Option<PathBuf>,
    interrogate_base: Option<String>,
    /// The Master page replaces the pane tiles while true.
    pub master_open: bool,
    pub master: MasterState,
    pub master_input: Entity<TextareaState>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        let mut panes = Vec::new();
        let usage = cx.new(|_| UsageModel::default());
        subs.push(cx.observe(&usage, |_, _, cx| cx.notify()));
        for i in 0..4 {
            let pane = cx.new(|cx| ChatPane::new(i, usage.clone(), window, cx));
            subs.push(cx.observe(&pane, |_, _, cx| cx.notify()));
            subs.push(cx.subscribe_in(&pane, window, move |this, pane, ev: &PaneEvent, window, cx| match ev {
                PaneEvent::Focus => this.set_focus(i, window, cx),
                PaneEvent::Start(kind) => {
                    this.set_focus(i, window, cx);
                    if let Some(pi) = this.selected {
                        this.start_in_pane(pane.clone(), pi, *kind, None, window, cx);
                    }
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
                PaneEvent::TurnCompleted => {
                    // The turn's file changes are known now: refresh the stored summary.
                    this.remember_pane_conversation(pane, cx);
                    this.reload_all(cx);
                    this.on_turn_completed(cx);
                }
                PaneEvent::Login(kind) => this.run_auth(*kind, AuthAction::Login, Some(pane.downgrade()), window, cx),
                PaneEvent::Logout(kind) => this.run_auth(*kind, AuthAction::Logout, Some(pane.downgrade()), window, cx),
                PaneEvent::ShowUsage(kind) => this.show_usage(*kind, pane.downgrade(), cx),
                PaneEvent::OpenSettings => this.open_settings(window, cx),
                PaneEvent::ToggleChanges => this.toggle_changes(cx),
                PaneEvent::TurnBegan => this.on_turn_began(i, cx),
                PaneEvent::TurnFinished { is_error } => {
                    this.on_turn_finished(i, *is_error, cx);
                    this.master_on_turn_finished(i, window, cx);
                }
                PaneEvent::ApprovalNeeded { tool } => {
                    this.on_approval_needed(i, tool, cx);
                    this.master_on_approval(i, tool, window, cx);
                }
                PaneEvent::SessionFailed => this.on_session_failed(i, cx),
                PaneEvent::StartIsolated(kind) => {
                    this.set_focus(i, window, cx);
                    if let Some(pi) = this.selected {
                        this.start_isolated_in_pane(pane.clone(), pi, *kind, window, cx);
                    }
                }
                PaneEvent::ApplyWorktree => this.apply_pane_worktree(pane.clone(), cx),
                PaneEvent::CleanupWorktree => this.cleanup_pane_worktree(pane.clone(), window, cx),
                PaneEvent::OpenArena => this.open_arena_setup(window, cx),
                PaneEvent::Close(conv) => this.close_pane(i, conv.clone(), window, cx),
            }));
            panes.push(pane);
        }
        subs.push(cx.on_app_quit(|this, cx| {
            for pane in &this.panes {
                pane.update(cx, |p, _| p.shutdown());
            }
            async {}
        }));

        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        subs.push(cx.subscribe_in(&search, window, |_, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        }));
        let palette_query = cx.new(|cx| InputState::new(window, cx).placeholder("Search sessions, actions, projects"));
        let comment_input = cx.new(|cx| InputState::new(window, cx).placeholder("Comment on this line"));
        subs.push(cx.subscribe_in(&comment_input, window, |this, _, ev: &InputEvent, window, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.queue_diff_comment(window, cx);
            }
        }));
        let verify_cmd_input = cx.new(|cx| InputState::new(window, cx).placeholder("Auto-detect"));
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
                .placeholder("Describe the task. It is sent verbatim to every candidate.")
        });
        subs.push(cx.subscribe_in(&arena_prompt, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                this.arena_setup_error = None;
                cx.notify();
            }
        }));
        let master_input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 8)
                .submit_on_enter(true)
                .placeholder("Envoyer un message à Master")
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
        let mut ws = Self {
            store: data::open_store(),
            projects: Vec::new(),
            selected: None,
            panes,
            layout: Layout::one(),
            focused: 0,
            sidebar_visible: true,
            sidebar_width: theme::SIDEBAR_DEFAULT_W,
            hovered_project: None,
            hovered_conversation: None,
            summary_open: HashSet::new(),
            sidebar_menu_project: None,
            search,
            usage,
            usage_open: false,
            changes: ChangesState::default(),
            comment_input,
            verify_cmd_input,
            verify_status: if settings::verify_disabled() { VerifyStatus::Disabled } else { VerifyStatus::Idle },
            verify_command: String::new(),
            verify_output: String::new(),
            verify_drawer: false,
            verify_generation: 0,
            verify_armed: false,
            sidebar_before_changes: None,
            palette_open: false,
            palette_query,
            palette_sel: 0,
            settings_open: false,
            alpha_slider,
            usage_waiters: Vec::new(),
            avatar_anim: HashMap::new(),
            avatar_bounds: Rc::new(RefCell::new(HashMap::new())),
            avatar_epoch: Instant::now(),
            avatar_last_ms: 0,
            avatar_animating: false,
            avatar_ticker: None,
            mission_control: false,
            done_unread: [false; 4],
            turn_armed: [false; 4],
            notify_gate: NotifyGate::new(),
            notifier: notify::system_notifier(),
            window_active: true,
            focus_handle: cx.focus_handle(),
            _subs: subs,
            arena_setup_open: false,
            arena_prompt,
            arena_slots: arena_ui::default_slots_for(None, 2),
            arena_candidate_count: 2,
            arena_secondary_cli: false,
            arena_setup_error: None,
            arena_run: None,
            arena_live: None,
            interrogate_pick: None,
            interrogate_cwd: None,
            interrogate_base: None,
            master_open: false,
            master: MasterState::default(),
            master_input,
        };
        ws.apply_focus(cx);
        ws.load_projects(cx);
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

    fn push_project(&mut self, project: Project, cx: &mut Context<Self>) -> usize {
        if let Some(i) = self.projects.iter().position(|e| e.project.path == project.path) {
            return i;
        }
        let path = project.path.clone();
        self.projects.push(ProjectEntry {
            project,
            expanded: false,
            show_all: false,
            loading: true,
            conversations: Vec::new(),
        });
        let i = self.projects.len() - 1;
        let _ = path;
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
        let Some(conv) = pane.read(cx).conversation_record() else { return };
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
            prompt: Some("Add project".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                this.update(cx, |this, cx| {
                    for p in paths {
                        let i = this.add_project_path(&p, cx);
                        this.select(i, cx);
                        this.projects[i].expanded = true;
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
        self.hovered_project = match self.hovered_project {
            Some(h) if h == ix => None,
            Some(h) if h > ix => Some(h - 1),
            other => other,
        };
        self.sidebar_menu_project = match self.sidebar_menu_project {
            Some(h) if h == ix => None,
            Some(h) if h > ix => Some(h - 1),
            other => other,
        };
        self.sync_suggestions(cx);
        cx.notify();
    }

    pub fn select(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selected = Some(ix);
        self.sync_suggestions(cx);
        cx.notify();
    }

    pub fn toggle_project(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(e) = self.projects.get_mut(ix) {
            e.expanded = !e.expanded;
        }
        self.wink_project(ix, cx);
        self.select(ix, cx);
    }

    pub fn toggle_show_all(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(e) = self.projects.get_mut(ix) {
            e.show_all = !e.show_all;
        }
        cx.notify();
    }

    pub fn toggle_summary(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.summary_open.remove(id) {
            self.summary_open.insert(id.to_string());
        }
        cx.notify();
    }

    pub fn set_hovered_project(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        if self.hovered_project != ix {
            self.hovered_project = ix;
            cx.notify();
        }
    }

    pub fn set_hovered_conversation(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        if self.hovered_conversation != id {
            self.hovered_conversation = id;
            cx.notify();
        }
    }

    pub fn set_sidebar_menu_project(&mut self, ix: Option<usize>, cx: &mut Context<Self>) {
        if self.sidebar_menu_project != ix {
            self.sidebar_menu_project = ix;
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

    pub(crate) fn start_in_pane(
        &mut self,
        pane: Entity<ChatPane>,
        project_ix: usize,
        kind: AgentKind,
        conv: Option<ConversationSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self.projects.get_mut(project_ix) else { return };
        entry.expanded = true;
        let project = entry.project.clone();
        let pane_ix = pane.read(cx).index;
        pane.update(cx, |p, cx| p.begin(kind, project, conv, window, cx));
        if pane_ix < 4 {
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
        let Some(entry) = self.projects.get_mut(project_ix) else { return };
        entry.expanded = true;
        let project = entry.project.clone();
        match create_session_worktree(&project.path, "session") {
            Ok(wt) => {
                pane.update(cx, |p, cx| p.begin_with(kind, project, None, Some(wt), None, window, cx));
            }
            Err(e) => {
                pane.update(cx, |p, cx| p.push_notice(format!("Could not create worktree: {e:#}"), cx));
            }
        }
        cx.notify();
    }

    /// Sidebar: new session in the focused pane.
    pub fn new_session(&mut self, project_ix: usize, kind: AgentKind, window: &mut Window, cx: &mut Context<Self>) {
        self.master_open = false;
        self.select(project_ix, cx);
        let pane = self.panes[self.focused].clone();
        self.start_in_pane(pane, project_ix, kind, None, window, cx);
    }

    /// Sidebar: new isolated worktree session in the focused pane.
    pub fn new_isolated_session(
        &mut self,
        project_ix: usize,
        kind: AgentKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.master_open = false;
        self.select(project_ix, cx);
        let pane = self.panes[self.focused].clone();
        self.start_isolated_in_pane(pane, project_ix, kind, window, cx);
    }

    fn apply_pane_worktree(&mut self, pane: Entity<ChatPane>, cx: &mut Context<Self>) {
        let Some(wt) = pane.read(cx).worktree.clone() else { return };
        match worktree::apply(&wt, ApplyMode::Merge) {
            Ok(ApplyResult::Applied { branch, .. }) => {
                pane.update(cx, |p, cx| {
                    p.refresh_worktree_stat();
                    p.push_notice(format!("Applied worktree onto {branch}."), cx);
                });
            }
            Ok(ApplyResult::Conflict { files, output }) => {
                let list = if files.is_empty() { output } else { files.join(", ") };
                pane.update(cx, |p, cx| p.push_notice(format!("Apply conflict: {list}"), cx));
            }
            Ok(ApplyResult::Failed { message }) => {
                pane.update(cx, |p, cx| p.push_notice(format!("Apply failed: {message}"), cx));
            }
            Err(e) => {
                pane.update(cx, |p, cx| p.push_notice(format!("Apply failed: {e:#}"), cx));
            }
        }
        self.reload_changes(cx);
        cx.notify();
    }

    fn cleanup_pane_worktree(&mut self, pane: Entity<ChatPane>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wt) = pane.read(cx).worktree.clone() else { return };
        pane.update(cx, |p, cx| p.close_session(cx));
        if let Err(e) = worktree::remove(&wt) {
            pane.update(cx, |p, cx| p.push_notice(format!("Worktree cleanup failed: {e:#}"), cx));
        }
        let _ = window;
        cx.notify();
    }

    pub fn open_arena_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.arena_run.is_some() {
            self.arena_setup_open = true;
            self.arena_setup_error = None;
            self.refresh_arena_stats(cx);
            cx.notify();
            return;
        }
        let active = self.panes[self.focused].read(cx).kind;
        self.arena_candidate_count = arena_ui::clamp_candidate_count(self.arena_candidate_count);
        self.arena_secondary_cli = false;
        self.arena_slots = arena_ui::default_slots_for(active, self.arena_candidate_count);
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
        if self.arena_run.is_some() {
            return;
        }
        let count = arena_ui::clamp_candidate_count(count);
        self.arena_candidate_count = count;
        let active = self.panes[self.focused].read(cx).kind;
        let defaults = arena_ui::default_slots_for(active, count);
        if self.arena_slots.len() > count {
            self.arena_slots.truncate(count);
        }
        while self.arena_slots.len() < count {
            let ix = self.arena_slots.len();
            self.arena_slots.push(defaults[ix].clone());
        }
        if !self.arena_secondary_cli {
            self.lock_arena_slots_to_primary(cx);
        }
        cx.notify();
    }

    pub fn toggle_arena_secondary_cli(&mut self, cx: &mut Context<Self>) {
        if self.arena_run.is_some() {
            return;
        }
        if !arena_ui::secondary_cli_available(&installed_clis()) {
            self.arena_secondary_cli = false;
            return;
        }
        self.arena_secondary_cli = !self.arena_secondary_cli;
        if !self.arena_secondary_cli {
            self.lock_arena_slots_to_primary(cx);
        }
        cx.notify();
    }

    fn lock_arena_slots_to_primary(&mut self, cx: &App) {
        let active = self.panes[self.focused].read(cx).kind;
        let primary = arena_ui::default_slots_for(active, 2)[0].kind;
        for slot in &mut self.arena_slots {
            if slot.kind != primary {
                slot.kind = primary;
                slot.model = None;
            }
        }
    }

    pub fn cycle_arena_slot_kind(&mut self, ix: usize, backends: &[AgentKind], cx: &mut Context<Self>) {
        if !self.arena_secondary_cli || backends.is_empty() || ix >= self.arena_slots.len() {
            return;
        }
        let cur = self.arena_slots[ix].kind;
        let next = backends.iter().position(|k| *k == cur).map(|i| backends[(i + 1) % backends.len()]).unwrap_or(backends[0]);
        self.arena_slots[ix].kind = next;
        self.arena_slots[ix].model = None;
        cx.notify();
    }

    pub fn cycle_arena_slot_model(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.arena_slots.len() {
            return;
        }
        let models = crate::chat_pane::default_models(self.arena_slots[ix].kind);
        if models.is_empty() {
            return;
        }
        let cur = self.arena_slots[ix].model.clone();
        let next = match cur {
            None => models.iter().find(|m| m.is_default).or(models.first()).map(|m| m.id.clone()),
            Some(id) => {
                let pos = models.iter().position(|m| m.id == id).unwrap_or(0);
                if pos + 1 >= models.len() {
                    None
                } else {
                    Some(models[pos + 1].id.clone())
                }
            }
        };
        self.arena_slots[ix].model = next;
        cx.notify();
    }

    pub fn start_arena(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.master_open = false;
        let prompt = self.arena_prompt.read(cx).value().to_string();
        let has_project = self.selected.is_some();
        let is_git = self
            .selected
            .and_then(|i| self.projects.get(i))
            .map(|e| worktree::is_git_repo(&e.project.path))
            .unwrap_or(false);
        if let Some(reason) = arena_ui::launch_blocked_reason(&prompt, has_project, is_git, self.arena_candidate_count) {
            self.arena_setup_error = Some(reason.to_string());
            cx.notify();
            return;
        }
        let Some(pi) = self.selected else { return };
        let project = self.projects[pi].project.clone();
        let store = match worktree::store_for_repo(&project.path, &worktree::default_store_root()) {
            Ok(s) => s,
            Err(e) => {
                self.arena_setup_error = Some(format!("Arena needs a Git repo: {e:#}"));
                cx.notify();
                return;
            }
        };
        let count = arena_ui::clamp_candidate_count(self.arena_candidate_count);
        let mut slots = self.arena_slots.clone();
        slots.truncate(count);
        while slots.len() < count {
            slots.push(slots.first().cloned().unwrap_or(ArenaSlot { kind: AgentKind::Claude, model: None }));
        }
        if !self.arena_secondary_cli
            && let Some(kind) = slots.first().map(|s| s.kind)
        {
            for slot in &mut slots {
                slot.kind = kind;
            }
        }
        let run = match ArenaRun::start(&project.path, &store, prompt.clone(), slots.clone()) {
            Ok(r) => r,
            Err(e) => {
                self.arena_setup_error = Some(format!("Could not start Arena: {e:#}"));
                cx.notify();
                return;
            }
        };
        self.arena_setup_open = false;
        self.arena_setup_error = None;
        let layout = Layout::row(0..count);
        self.set_layout(layout, cx);
        for i in 0..count {
            let pane = self.panes[i].clone();
            let wt = run.worktrees[i].clone();
            let slot = slots[i].clone();
            pane.update(cx, |p, cx| {
                p.begin_with(slot.kind, project.clone(), None, Some(wt), slot.model.clone(), window, cx);
                p.autosend(prompt.clone(), cx);
            });
        }
        let branches = run.worktrees.iter().map(|w| w.branch.clone()).collect();
        self.arena_run = Some(run);
        self.arena_live = Some(ArenaLive::for_run(count, branches));
        self.refresh_arena_stats(cx);
        cx.notify();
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

    pub fn inspect_arena_candidate(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.arena_setup_open = false;
        if ix < self.panes.len() {
            self.focused = ix;
            self.apply_focus(cx);
        }
        if let Some(live) = self.arena_live.as_mut()
            && !live.compare
        {
            self.toggle_arena_compare(cx);
            return;
        }
        cx.notify();
    }

    pub fn interrogate_arena_candidate(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.arena_setup_open = false;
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
        match run.keep_winner(winner) {
            Ok(ApplyResult::Applied { branch, .. }) => {
                let winner_ix = winner.index();
                let winner_record = candidate_records.get(winner_ix).cloned().flatten().or_else(|| {
                    history::winner_id(&pane_ids, winner_ix).and_then(|id| self.conversation_by_id(&id))
                });
                let candidate_ids = history::candidate_ids(&pane_ids);
                for pane in self.panes.iter().take(count) {
                    pane.update(cx, |p, cx| p.close_session(cx));
                }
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
                    p.push_notice(format!("Kept Arena {} and applied it onto {branch}.", winner.label()), cx);
                });
            }
            Ok(ApplyResult::Conflict { files, output }) => {
                if let Some(live) = self.arena_live.as_mut() {
                    live.notice = Some(if files.is_empty() {
                        format!("Conflict: {output}")
                    } else {
                        format!("Conflict: {}", files.join(", "))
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

    pub fn close_arena(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let count = self.arena_run.as_ref().map(|r| r.candidate_count()).unwrap_or(2);
        if let Some(run) = self.arena_run.take() {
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

    fn refresh_arena_stats(&mut self, cx: &App) {
        let Some(run) = self.arena_run.as_ref() else { return };
        let stats = run.diff_stats().unwrap_or_else(|_| vec![Default::default(); run.candidate_count()]);
        let status: Vec<String> = (0..run.candidate_count())
            .map(|i| pane_status_label(self.panes[i].read(cx).transcript.status))
            .collect();
        let branches: Vec<String> = run.worktrees.iter().map(|w| w.branch.clone()).collect();
        if let Some(live) = self.arena_live.as_mut() {
            live.stats = stats;
            live.status = status;
            live.branches = branches;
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
        let pane = self.panes[self.focused].clone();
        let kind = conv.agent;
        self.start_in_pane(pane, project_ix, kind, Some(conv), window, cx);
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

    fn drop_conversations(&mut self, ids: &[String]) {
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
            let mut ids: HashSet<String> = sidebar::visible_project_keys(self, cx).into_iter().collect();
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
                title: p.title(),
                snippet: p.last_snippet(),
                state: attention::state_of(p.transcript.status, self.done_unread[i]),
                request_id: p.pending_approval(),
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
        ix == self.focused && self.layout.contains(ix) && self.window_active && !self.mission_control
    }

    fn clear_unread_if_focused(&mut self, ix: usize) {
        if ix < 4 && self.pane_is_focused(ix) {
            self.done_unread[ix] = attention::unread_after_focus();
        }
    }

    fn on_turn_began(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < 4 && !self.turn_armed[ix] {
            self.notify_gate.begin_turn(ix);
            self.turn_armed[ix] = true;
            self.done_unread[ix] = false;
        }
        cx.notify();
    }

    fn on_turn_finished(&mut self, ix: usize, is_error: bool, cx: &mut Context<Self>) {
        if ix >= 4 {
            return;
        }
        self.turn_armed[ix] = false;
        let focused = self.pane_is_focused(ix);
        self.done_unread[ix] = attention::unread_after_turn(focused, is_error);
        let (title, snippet) = {
            let p = self.panes[ix].read(cx);
            (p.title(), p.last_snippet())
        };
        notify::emit(
            &mut self.notify_gate,
            self.notifier.as_ref(),
            settings::notifications_enabled(),
            focused,
            self.window_active,
            ix,
            NotifyKind::TurnFinished,
            crate::usage::now_ms().max(0) as u64,
            notify::turn_finished_note(&title, &snippet),
        );
        cx.notify();
    }

    fn on_approval_needed(&mut self, ix: usize, tool: &str, cx: &mut Context<Self>) {
        if ix >= 4 {
            return;
        }
        let focused = self.pane_is_focused(ix);
        let title = self.panes[ix].read(cx).title();
        notify::emit(
            &mut self.notify_gate,
            self.notifier.as_ref(),
            settings::notifications_enabled(),
            focused,
            self.window_active,
            ix,
            NotifyKind::ApprovalRequested,
            crate::usage::now_ms().max(0) as u64,
            notify::approval_note(&title, tool),
        );
        cx.notify();
    }

    fn on_session_failed(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < 4 {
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
            self.layout.split(target, ix, crate::tiles::Dir::Row);
        }
        if let Some(path) = self.panes[ix].read(cx).project.as_ref().map(|p| p.path.clone())
            && let Some(pi) = self.projects.iter().position(|e| e.project.path == path)
        {
            self.selected = Some(pi);
            self.projects[pi].expanded = true;
        }
        self.set_focus(ix, window, cx);
    }

    /// Inline Allow / Deny from the queue or Mission Control, without switching tabs.
    pub fn decide_approval(&mut self, ix: usize, allow: bool, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(ix).cloned() else { return };
        let Some(request_id) = pane.read(cx).pending_approval() else { return };
        let decision = if allow {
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
    }

    /// Fetch one agent's limits. `counted` fetches belong to a `refresh_usage` round.
    fn fetch_usage_kind(&mut self, kind: AgentKind, counted: bool, cx: &mut Context<Self>) {
        self.usage.update(cx, |u, cx| u.set_loading(kind, cx));
        let task = crate::session::runtime().spawn(async move {
            match kind {
                AgentKind::Claude => ClaudeBackend::default().fetch_usage().await,
                AgentKind::Codex => CodexBackend::default().fetch_usage().await,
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
            AuthAction::Login => format!("Connexion à {name}… terminez dans le navigateur."),
            AuthAction::Logout => format!("Déconnexion de {name}…"),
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
                format!("Connecté à {name}. Quotas actualisés.")
            }
            (AuthAction::Login, AuthOutcome::OpenedTerminal) => {
                format!("Terminez la connexion à {name} dans Terminal, puis tapez /usage.")
            }
            (AuthAction::Logout, AuthOutcome::Done | AuthOutcome::OpenedTerminal) => {
                self.usage.update(cx, |u, cx| u.reset(kind, cx));
                self.fetch_usage_kind(kind, false, cx);
                format!("Déconnecté de {name}.")
            }
            (AuthAction::Login, AuthOutcome::Failed(e)) => format!("Connexion à {name} échouée : {e}"),
            (AuthAction::Logout, AuthOutcome::Failed(e)) => format!("Déconnexion de {name} échouée : {e}"),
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

    /// "End session" on a pane: its chat leaves the sidebar (same as the trash button)
    /// and, when several panes are shown, its split closes too.
    pub fn close_pane(
        &mut self,
        ix: usize,
        conv: Option<ConversationSummary>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(conv) = conv
            && let Some(pi) = self.project_index_for_conversation(&conv)
        {
            self.delete_conversation(pi, conv, window, cx);
        }
        if !self.layout.remove(ix) {
            return;
        }
        if self.focused == ix {
            let next = self.layout.leaves()[0];
            self.set_focus(next, window, cx);
        } else {
            self.apply_focus(cx);
        }
        cx.notify();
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
        if self.changes.visible {
            self.changes.visible = false;
            self.changes.overlay = false;
            if let Some(was) = self.sidebar_before_changes.take() {
                self.sidebar_visible = was;
            }
        } else {
            self.changes.visible = true;
            self.sidebar_before_changes = Some(self.sidebar_visible);
            self.reload_changes(cx);
        }
        cx.notify();
    }

    pub fn open_changes_on(&mut self, path: String, cx: &mut Context<Self>) {
        if !self.changes.visible {
            self.toggle_changes(cx);
        }
        let staged = self
            .changes
            .snapshot
            .files
            .iter()
            .find(|f| f.path.ends_with(&path) || path.ends_with(&f.path))
            .map(|f| f.staged)
            .unwrap_or(false);
        self.select_change(path, staged, cx);
    }

    pub fn select_change(&mut self, path: String, staged: bool, cx: &mut Context<Self>) {
        if !self.changes.expanded.remove(&path) {
            self.changes.expanded.insert(path.clone());
        }
        self.changes.selected = Some(path.clone());
        let cwd = self.focused_session_cwd(cx);
        if let Some(cwd) = cwd {
            let load = cx.background_spawn({
                let path = path.clone();
                async move { changes::load_diff(cwd, path, staged) }
            });
            cx.spawn(async move |this, cx| {
                let diff = load.await;
                this.update(cx, |ws, cx| {
                    ws.changes.diff = diff;
                    cx.notify();
                })
                .ok();
            })
            .detach();
        }
        cx.notify();
    }

    pub fn toggle_expand_all(&mut self, cx: &mut Context<Self>) {
        self.changes.expand_all = !self.changes.expand_all;
        cx.notify();
    }

    pub fn revert_change(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(cwd) = self.focused_session_cwd(cx) else { return };
        if let Err(err) = git::revert_file(&cwd, &path) {
            self.panes[self.focused].update(cx, |p, cx| p.push_notice(format!("Revert failed: {err}"), cx));
        }
        if self.changes.selected.as_deref() == Some(path.as_str()) {
            self.changes.diff.clear();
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
            self.verify_output = "No verification command for this project.".into();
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

    fn focused_cwd(&self) -> Option<std::path::PathBuf> {
        self.selected.and_then(|i| self.projects.get(i)).map(|e| e.project.path.clone())
    }

    fn focused_session_cwd(&self, cx: &App) -> Option<std::path::PathBuf> {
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
                ws.refresh_arena_stats(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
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
        let max_w = (window_w * 0.55).max(theme::CHANGES_MIN_W);
        self.changes.width = self.changes.width.clamp(theme::CHANGES_MIN_W, max_w);
    }
}

fn git_snapshot(cwd: std::path::PathBuf) -> crate::git::GitSnapshot {
    crate::git::snapshot(&cwd)
}

fn create_session_worktree(repo: &Path, label: &str) -> anyhow::Result<Worktree> {
    let store = worktree::store_for_repo(repo, &worktree::default_store_root())?;
    worktree::create(repo, &store, label)
}

fn pane_status_label(status: crate::session::Status) -> String {
    match status {
        crate::session::Status::Empty => "empty",
        crate::session::Status::Starting => "starting",
        crate::session::Status::Idle => "idle",
        crate::session::Status::Working => "working",
        crate::session::Status::WaitingApproval => "approval",
        crate::session::Status::Error => "error",
        crate::session::Status::Exited => "exited",
    }
    .into()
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

fn render_settings(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let alpha = ws.alpha_slider.read(cx).value().end();
    let pct = (alpha * 100.0).round() as i32;
    div()
        .id("settings-page")
        .flex_1()
        .min_w_0()
        .v_flex()
        .h_full()
        .bg(theme::bg_chat())
        .child(
            div()
                .h(px(theme::TOPBAR_H))
                .flex_none()
                .window_control_area(WindowControlArea::Drag)
                .when(!ws.sidebar_visible, |d| d.pl(px(78.))),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .v_flex()
                .items_center()
                .pt(px(28.))
                .px_6()
                .child(
                    div()
                        .w_full()
                        .max_w(px(theme::CONTENT_MAX_W))
                        .v_flex()
                        .gap_4()
                        .child(
                            div()
                                .h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    ui::icon_button("settings-back", "arrow-left", "Back")
                                        .on_click(cx.listener(|this, _, window, cx| this.close_settings(window, cx))),
                                )
                                .child(
                                    div()
                                        .text_size(px(18.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(theme::text())
                                        .child("Réglages"),
                                ),
                        )
                        .child(
                            div()
                                .v_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .h_flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_size(px(theme::TEXT_UI))
                                                .text_color(theme::text())
                                                .child("Transparence du fond"),
                                        )
                                        .child(
                                            div()
                                                .font_family(theme::MONO)
                                                .text_size(px(theme::TEXT_SMALL))
                                                .text_color(theme::text_muted())
                                                .child(format!("{pct}%")),
                                        ),
                                )
                                .child(Slider::new(&ws.alpha_slider).horizontal()),
                        )
                        .child(
                            div()
                                .id("restore-chat-alpha")
                                .h(px(30.))
                                .px_3()
                                .rounded(px(theme::RADIUS_CONTROL))
                                .h_flex()
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(theme::text_muted())
                                .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                                .on_click(cx.listener(|this, _, window, cx| this.restore_chat_alpha(window, cx)))
                                .child("Rétablir la valeur par défaut"),
                        )
                        .child(render_default_models_card(cx))
                        .child(render_master_card(cx))
                        .child(render_notifications_row(cx))
                        .child(render_user_bubble_card(cx))
                        .child(render_verify_card(ws, cx)),
                ),
        )
}

fn render_default_models_card(cx: &mut Context<Workspace>) -> impl IntoElement {
    let s = settings::current();
    let claude = settings::claude_model(&s.default_claude_model);
    let codex = settings::codex_model(&s.default_codex_model);
    let claude_ids: Vec<&'static str> = settings::CLAUDE_MODELS.iter().map(|m| m.id).collect();
    let claude_picker = ui::segmented_text(
        settings::CLAUDE_MODELS
            .iter()
            .map(|m| ui::TextSegment { id: m.id, label: m.label, active: m.id == claude.id })
            .collect(),
        {
            let this = cx.entity().downgrade();
            let ids = claude_ids.clone();
            move |ix, _, cx| {
                let id = ids[ix];
                this.update(cx, |ws, cx| ws.set_default_claude_model(id, cx)).ok();
            }
        },
    );
    let codex_ids: Vec<&'static str> = settings::CODEX_MODELS.iter().map(|m| m.id).collect();
    let codex_picker = ui::segmented_text(
        settings::CODEX_MODELS
            .iter()
            .map(|m| ui::TextSegment { id: m.id, label: m.label, active: m.id == codex.id })
            .collect(),
        {
            let this = cx.entity().downgrade();
            move |ix, _, cx| {
                let id = codex_ids[ix];
                this.update(cx, |ws, cx| ws.set_default_codex_model(id, cx)).ok();
            }
        },
    );
    div()
        .mt_2()
        .p_4()
        .rounded(px(theme::RADIUS_CARD))
        .border_1()
        .border_color(theme::border())
        .v_flex()
        .gap_4()
        .child(
            div()
                .v_flex()
                .gap_1()
                .child(div().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child("Modèles par défaut"))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child("Utilisés pour chaque nouvelle session Claude ou Codex, et affichés ici sans ambiguïté."),
                ),
        )
        .child(
            div()
                .v_flex()
                .gap_2()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(theme::TEXT_UI)).child("Default Claude Model"))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(theme::text_muted())
                                .child(claude.label),
                        ),
                )
                .child(claude_picker),
        )
        .child(
            div()
                .v_flex()
                .gap_2()
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .justify_between()
                        .child(div().text_size(px(theme::TEXT_UI)).child("Default Codex Model"))
                        .child(
                            div()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(theme::text_muted())
                                .child(codex.label),
                        ),
                )
                .child(codex_picker),
        )
}

fn render_master_card(cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .mt_2()
        .p_4()
        .rounded(px(theme::RADIUS_CARD))
        .border_1()
        .border_color(theme::border())
        .v_flex()
        .gap_4()
        .child(
            div()
                .v_flex()
                .gap_1()
                .child(div().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child("Master vocal"))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child("L'agent principal qui lance et suit les autres. Ouvre-le avec ⌘⇧M."),
                ),
        )
        .child(master_panel::settings_body(cx))
}

fn render_notifications_row(cx: &mut Context<Workspace>) -> impl IntoElement {
    let on = settings::notifications_enabled();
    div()
        .id("toggle-notifications")
        .h_flex()
        .items_center()
        .justify_between()
        .h(px(36.))
        .px_1()
        .rounded(px(theme::RADIUS_CONTROL))
        .cursor_pointer()
        .hover(|d| d.bg(theme::bg_hover()))
        .on_click(cx.listener(move |this, _, _, cx| this.set_notifications(!on, cx)))
        .child(
            div()
                .v_flex()
                .child(
                    div()
                        .text_size(px(theme::TEXT_UI))
                        .text_color(theme::text())
                        .child("Notifications bureau"),
                )
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child("Alerter quand une session en arrière-plan termine ou demande une validation."),
                ),
        )
        .child(
            div()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(if on { theme::green() } else { theme::text_muted() })
                .child(if on { "Activées" } else { "Désactivées" }),
        )
}

fn render_user_bubble_card(cx: &mut Context<Workspace>) -> impl IntoElement {
    let selected = settings::user_bubble();
    let dark = theme::is_dark();
    let swatches = settings::USER_BUBBLE_ORDER.into_iter().map(|c| {
        let active = c == selected;
        let key = serde_json::to_value(c).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        let swatch = match theme::user_bubble_style(c, dark) {
            Some(s) => div().size(px(44.)).rounded_full().bg(s.swatch).into_any_element(),
            None => ui::icon("ban").size(px(44.)).text_color(theme::text_faint()).into_any_element(),
        };
        div()
            .v_flex()
            .items_center()
            .gap_1p5()
            .child(
                div()
                    .id(SharedString::from(format!("user-bubble-{key}")))
                    .size(px(62.))
                    .rounded_full()
                    .border_3()
                    .border_color(if active { theme::white(1.) } else { hsla(0., 0., 0., 0.) })
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.set_user_bubble(c, cx)))
                    .child(swatch),
            )
            .child(
                div()
                    .text_size(px(theme::TEXT_SMALL))
                    .when(active, |d| d.font_weight(FontWeight::BOLD).text_color(theme::text()))
                    .when(!active, |d| d.text_color(theme::text_muted()))
                    .child(theme::user_bubble_label(c)),
            )
    });
    div()
        .mt_2()
        .p_4()
        .rounded(px(theme::RADIUS_CARD))
        .border_1()
        .border_color(theme::border())
        .v_flex()
        .gap_4()
        .child(
            div()
                .v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(px(theme::TEXT_UI))
                        .text_color(theme::text())
                        .child("Couleur des messages envoyés"),
                )
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child("Couleur de fond de tes messages envoyés dans le fil."),
                ),
        )
        .child(div().h_flex().flex_wrap().gap_3().children(swatches))
        .child(
            div()
                .v_flex()
                .gap_3()
                .pt_3()
                .border_t_1()
                .border_color(theme::border())
                .child(
                    div()
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child(format!(
                            "APERÇU EN DIRECT · {}",
                            theme::user_bubble_label(selected).to_uppercase()
                        )),
                )
                .child(
                    div().w_full().h_flex().justify_end().child(
                        messages::user_bubble(div(), selected, dark)
                            .max_w(relative(0.80))
                            .min_w_0()
                            .text_size(px(theme::TEXT_CHAT))
                            .line_height(relative(theme::LINE_CHAT))
                            .child("Peux-tu relire le diff et ajouter un test ?"),
                    ),
                )
                .child(
                    div()
                        .max_w(relative(0.80))
                        .text_size(px(theme::TEXT_CHAT))
                        .line_height(relative(theme::LINE_CHAT))
                        .text_color(theme::text())
                        .child("Bien sûr. Je lis les fichiers modifiés puis j'ajoute un test qui couvre le cas limite."),
                ),
        )
}

fn render_verify_card(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let disabled = settings::verify_disabled();
    let detected = ws
        .focused_cwd()
        .and_then(|p| verify::detect_stack(&p).map(|d| d.command))
        .unwrap_or_else(|| "none".into());
    div()
        .mt_2()
        .p_4()
        .rounded(px(theme::RADIUS_CARD))
        .border_1()
        .border_color(theme::border())
        .v_flex()
        .gap_3()
        .child(div().text_size(px(theme::TEXT_UI)).text_color(theme::text()).child("Verify gate"))
        .child(
            div()
                .text_size(px(theme::TEXT_SMALL))
                .text_color(theme::text_muted())
                .child(format!("Auto-detected command: {detected}. Runs locally after a dirty turn.")),
        )
        .child(
            div()
                .id("verify-disable-toggle")
                .h_flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.toggle_verify_disabled(cx)))
                .child(ui::badge(if disabled { "Disabled" } else { "Enabled" }, if disabled { theme::text_faint() } else { theme::green() }))
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(if disabled { "Verification is off" } else { "Verification is on" }),
                ),
        )
        .child(
            div()
                .v_flex()
                .gap_1()
                .child(
                    div()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text())
                        .child("Override command for this project"),
                )
                .child(gpui_kit::component::input::Input::new(&ws.verify_cmd_input).appearance(true))
                .child(
                    div()
                        .id("save-verify-override")
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .cursor_pointer()
                        .hover(|d| d.text_color(theme::text()))
                        .on_click(cx.listener(|this, _, _, cx| this.save_verify_override(cx)))
                        .child("Save override"),
                ),
        )
}

pub fn render_verify_drawer(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let (label, color) = match ws.verify_status {
        VerifyStatus::Idle => ("Verify", theme::text_muted()),
        VerifyStatus::Running => ("Verify…", theme::amber()),
        VerifyStatus::Passed => ("Verify", theme::green()),
        VerifyStatus::Failed => ("Verify", theme::red()),
        VerifyStatus::Disabled => ("Verify off", theme::text_faint()),
        VerifyStatus::Unavailable => ("Verify", theme::text_faint()),
    };
    let output = if ws.verify_output.is_empty() {
        if ws.verify_command.is_empty() {
            "No output yet.".to_string()
        } else {
            format!("$ {}\n(running)", ws.verify_command)
        }
    } else {
        format!("$ {}\n{}", ws.verify_command, verify::trim_output(&ws.verify_output))
    };
    div()
        .id("verify-drawer")
        .absolute()
        .top(px(theme::TOPBAR_H + 8.0))
        .right(px(16.))
        .w(px(420.))
        .max_h(px(360.))
        .v_flex()
        .rounded(px(theme::RADIUS_CARD))
        .border_1()
        .border_color(theme::border())
        .bg(theme::bg_raised())
        .shadow_lg()
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .px_3()
                .h(px(36.))
                .border_b_1()
                .border_color(theme::border())
                .child(ui::badge(label, color))
                .child(div().flex_1())
                .child(
                    div()
                        .id("verify-rerun")
                        .text_size(px(theme::TEXT_SMALL))
                        .cursor_pointer()
                        .text_color(theme::text_muted())
                        .on_click(cx.listener(|this, _, _, cx| this.start_verify(false, cx)))
                        .child("Run"),
                )
                .child(
                    ui::icon_button("verify-close", "x", "Close")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.verify_drawer = false;
                            cx.notify();
                        })),
                ),
        )
        .child(
            div()
                .id("verify-output")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_3()
                .py_2()
                .font_family(theme::MONO)
                .text_size(px(11.5))
                .text_color(theme::text_muted())
                .child(output),
        )
        .when(matches!(ws.verify_status, VerifyStatus::Failed), |d| {
            d.child(
                div()
                    .id("verify-send-failure")
                    .h(px(34.))
                    .px_3()
                    .border_t_1()
                    .border_color(theme::border())
                    .h_flex()
                    .items_center()
                    .cursor_pointer()
                    .text_size(px(theme::TEXT_SMALL))
                    .hover(|d| d.bg(theme::bg_hover()))
                    .on_click(cx.listener(|this, _, window, cx| this.send_verify_failure(window, cx)))
                    .child("Send failure to composer"),
            )
        })
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::apply(cx);
        let window_w = f32::from(window.bounds().size.width);
        self.layout_changes(window_w);
        self.window_active = window.is_window_active();
        if self.window_active {
            self.clear_unread_if_focused(self.focused);
        }
        self.sync_avatars(cx);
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
            .on_action(cx.listener(|this, _: &TogglePalette, w, cx| this.toggle_palette(w, cx)))
            .on_action(cx.listener(|this, _: &NewClaude, w, cx| {
                if let Some(pi) = this.selected {
                    this.new_session(pi, agentdeck_core::AgentKind::Claude, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewCodex, w, cx| {
                if let Some(pi) = this.selected {
                    this.new_session(pi, agentdeck_core::AgentKind::Codex, w, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &OpenModelSwitcher, _, cx| {
                this.panes[this.focused].update(cx, |p, cx| p.toggle_model_popover(cx));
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
                if this.settings_open {
                    this.close_settings(window, cx);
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
                if arena_ui::escape_closes_modal(this.arena_setup_open) {
                    this.close_arena_setup(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.interrogate_pick.is_some() {
                    this.close_interrogate_pick(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.arena_live.as_ref().is_some_and(|live| live.compare) {
                    this.toggle_arena_compare(cx);
                    cx.stop_propagation();
                    return;
                }
                if this.verify_drawer {
                    this.verify_drawer = false;
                    cx.notify();
                    cx.stop_propagation();
                    return;
                }
                if this.changes.visible {
                    this.toggle_changes(cx);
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
                this.changes.width = (w - x).clamp(theme::CHANGES_MIN_W, w * 0.55);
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
                render_settings(self, cx).into_any_element()
            } else if self.master_open {
                master_panel::render(self, cx).into_any_element()
            } else {
                tiles::render(self, cx).into_any_element()
            })
            .when(self.changes.visible && !self.changes.overlay, |d| d.child(changes::render(self, cx)))
            .when(self.changes.visible && self.changes.overlay, |d| d.child(changes::render(self, cx)))
            .when(self.verify_drawer, |d| d.child(render_verify_drawer(self, cx)))
            .when(self.usage_open && self.sidebar_visible, |d| d.child(usage::card(self, cx)))
            .when(self.palette_open, |d| d.child(palette::render(self, cx)))
            .children(arena_ui::setup_overlay(self, cx))
            .children(arena_ui::interrogate_overlay(self, cx))
    }
}
