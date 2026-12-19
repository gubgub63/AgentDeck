//! Root view: owns projects, panes, layout and focus; routes sidebar actions to panes.

use std::path::{Path, PathBuf};

use std::time::Duration;

use agentdeck_claude::ClaudeBackend;
use agentdeck_codex::CodexBackend;
use agentdeck_core::{AgentBackend, AgentKind};
use agentdeck_store::{ConversationSummary, Project, Store};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::chat_pane::{ChatPane, PaneEvent};
use crate::data;
use crate::tiles::Layout;
use crate::usage::{self, UsageModel};
use crate::{sidebar, theme, tiles};

actions!(agentdeck, [FocusPane1, FocusPane2, FocusPane3, FocusPane4, ToggleSidebar, Quit]);

/// Drag payload of the sidebar resize handle.
#[derive(Clone)]
pub struct DragSidebar;

pub struct DragGhost;
impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// On first run (no project saved) the most recently used folders found in the agents'
/// history are added automatically, up to this many.
const AUTO_ADD_ON_FIRST_RUN: usize = 8;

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
    /// Sidebar filter field (projects and conversation titles).
    pub search: Entity<InputState>,
    /// Subscription limits of both agents (sidebar footer).
    pub usage: Entity<UsageModel>,
    pub usage_open: bool,
    focus_handle: FocusHandle,
    _subs: Vec<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        let mut panes = Vec::new();
        let usage = cx.new(|_| UsageModel::default());
        subs.push(cx.observe(&usage, |_, _, cx| cx.notify()));
        for i in 0..4 {
            let pane = cx.new(|cx| ChatPane::new(i, usage.clone(), window, cx));
            subs.push(cx.subscribe_in(&pane, window, move |this, pane, ev: &PaneEvent, window, cx| match ev {
                PaneEvent::Focus => this.set_focus(i, window, cx),
                PaneEvent::Start(kind) => {
                    this.set_focus(i, window, cx);
                    if let Some(pi) = this.selected {
                        this.start_in_pane(pane.clone(), pi, *kind, None, window, cx);
                    }
                }
                PaneEvent::Activity(path) => this.reload_path(PathBuf::from(path), cx),
                PaneEvent::Usage(snap) => this.usage.update(cx, |u, cx| u.merge(snap.clone(), cx)),
                PaneEvent::OpenChanges(_) | PaneEvent::GitDirty => {}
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

        let mut ws = Self {
            store: data::open_store(),
            projects: Vec::new(),
            selected: None,
            panes,
            layout: Layout::One,
            focused: 0,
            sidebar_visible: true,
            sidebar_width: theme::SIDEBAR_DEFAULT_W,
            search,
            usage,
            usage_open: false,
            focus_handle: cx.focus_handle(),
            _subs: subs,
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
        let first_run = saved.is_empty();
        for p in saved {
            self.push_project(p, cx);
        }
        if let Ok(extra) = std::env::var("AGENTDECK_EXTRA_PROJECT") {
            self.add_project_path(Path::new(&extra), cx);
        }
        if first_run {
            // Suggest the user's real projects: scan the agents' history off the UI thread.
            let scan = cx.background_spawn(async { data::discover() });
            cx.spawn(async move |this, cx| {
                let found = scan.await;
                this.update(cx, |this, cx| {
                    for path in found.into_iter().take(AUTO_ADD_ON_FIRST_RUN) {
                        this.add_project_path(&path, cx);
                    }
                    this.reload_all(cx);
                })
                .ok();
            })
            .detach();
        } else {
            self.reload_all(cx);
        }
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
        let scan = cx.background_spawn(async move { data::conversations_batch(&paths) });
        cx.spawn(async move |this, cx| {
            let map = scan.await;
            this.update(cx, |this, cx| {
                for e in &mut this.projects {
                    if let Some(list) = map.get(&e.project.path) {
                        e.conversations = list.clone();
                        e.loading = false;
                    }
                }
                this.sync_suggestions(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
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
        self.select(ix, cx);
    }

    pub fn toggle_show_all(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(e) = self.projects.get_mut(ix) {
            e.show_all = !e.show_all;
        }
        cx.notify();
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
        // Activity on one project still uses the batch scanner so a refresh never
        // re-walks history once per remaining project.
        let _ = path;
        self.reload_all(cx);
    }

    // ---- sessions ---------------------------------------------------------------------

    fn start_in_pane(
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
        pane.update(cx, |p, cx| p.begin(kind, project, conv, window, cx));
        cx.notify();
    }

    /// Sidebar: new session in the focused pane.
    pub fn new_session(&mut self, project_ix: usize, kind: AgentKind, window: &mut Window, cx: &mut Context<Self>) {
        self.select(project_ix, cx);
        let pane = self.panes[self.focused].clone();
        self.start_in_pane(pane, project_ix, kind, None, window, cx);
    }

    /// Sidebar: resume a conversation in the focused pane (history shown first).
    pub fn open_conversation(
        &mut self,
        project_ix: usize,
        conv: ConversationSummary,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(project_ix, cx);
        let pane = self.panes[self.focused].clone();
        let kind = conv.agent;
        self.start_in_pane(pane, project_ix, kind, Some(conv), window, cx);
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
            return;
        }
        let started = self.usage.update(cx, |u, _| u.try_begin_refresh());
        if !started {
            return;
        }
        for kind in usage::KINDS {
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
                        u.finish_one_refresh();
                    })
                })
                .ok();
            })
            .detach();
        }
    }

    pub fn toggle_usage(&mut self, cx: &mut Context<Self>) {
        self.usage_open = !self.usage_open;
        cx.notify();
    }

    pub fn close_usage(&mut self, cx: &mut Context<Self>) {
        if self.usage_open {
            self.usage_open = false;
            cx.notify();
        }
    }

    // ---- layout / focus ---------------------------------------------------------------

    pub fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        self.layout = layout;
        if self.focused >= layout.count() {
            self.focused = 0;
        }
        self.apply_focus(cx);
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

    /// Lower-cased sidebar filter text.
    pub fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_lowercase()
    }

    pub fn set_focus(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if ix >= self.layout.count() {
            return;
        }
        self.focused = ix;
        self.apply_focus(cx);
        self.panes[ix].update(cx, |p, cx| p.focus_input(window, cx));
        cx.notify();
    }
}

impl Render for Workspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("workspace")
            .track_focus(&self.focus_handle)
            .key_context("Workspace")
            .on_action(cx.listener(|this, _: &FocusPane1, w, cx| this.set_focus(0, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane2, w, cx| this.set_focus(1, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane3, w, cx| this.set_focus(2, w, cx)))
            .on_action(cx.listener(|this, _: &FocusPane4, w, cx| this.set_focus(3, w, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_drag_move::<DragSidebar>(cx.listener(|this, ev: &DragMoveEvent<DragSidebar>, _, cx| {
                let x = f32::from(ev.event.position.x);
                this.sidebar_width = x.clamp(theme::SIDEBAR_MIN_W, theme::SIDEBAR_MAX_W);
                cx.notify();
            }))
            .size_full()
            .h_flex()
            .bg(theme::bg_app())
            .text_color(theme::text())
            .text_size(px(theme::TEXT_UI))
            .when(self.sidebar_visible, |d| d.child(sidebar::render(self, cx)))
            .child(tiles::render(self, cx))
    }
}
