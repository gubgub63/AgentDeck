//! Runs what the Master decided: starts agents in the project folder (or in a worktree when the
//! user asks for one), with every permission, forwards messages, checks and merges the isolated
//! work. The rules live in `master_jobs`.

use crate::i18n::t;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

use agentdeck_core::worktree::{self, Integrated, Landed, Switched, Worktree};
use agentdeck_core::PermissionLevel;
use gpui_kit::*;

use crate::attention::AttentionState;
use crate::master::{self, AgentLine, MasterAction, ProjectLine, ProjectPick};
use crate::master_jobs::{settled_briefing, Brief, JobEffect, JobEvent, JobId, JobState, Outcome, Start};
use crate::master_panel::FeedItem;
use crate::session::SubagentStatus;
use crate::notify::{self, AppNotifier, Notifier as _};
use crate::settings;
use crate::verify;
use crate::workspace::{create_session_worktree, Workspace};

/// Chat panes in all, the four on screen included.
const MAX_POOL: usize = 12;
/// A branch that keeps moving under the checks is left to the user after this many tries.
const MAX_ROUNDS: u32 = 3;
const SUBAGENT_POLL: Duration = Duration::from_secs(4);

/// A project the Master can work in; opened in the sidebar when an agent starts there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownProject {
    pub name: String,
    pub path: PathBuf,
}

/// `path` is the root of a git checkout. A folder inside a bigger repository does not count:
/// a worktree would copy all of that repository.
fn is_repo(path: &Path) -> bool {
    path.join(".git").exists()
}

/// Git repositories sitting next to the open projects, one level deep, by name.
pub fn neighbours(open: &[PathBuf]) -> Vec<KnownProject> {
    let parents: BTreeSet<&Path> = open.iter().filter_map(|p| p.parent()).collect();
    let mut found: Vec<KnownProject> = parents
        .into_iter()
        .filter_map(|dir| std::fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten().map(|e| e.path()))
        .filter(|p| !open.contains(p) && p.join(".git").is_dir())
        .filter_map(|path| Some(KnownProject { name: path.file_name()?.to_str()?.to_string(), path }))
        .filter(|p| !p.name.starts_with('.'))
        .collect();
    found.sort_by_key(|p| p.name.to_lowercase());
    found
}

/// `P1`, `P2`... in the order of `projects`.
pub fn lines(projects: &[KnownProject]) -> Vec<ProjectLine> {
    projects
        .iter()
        .enumerate()
        .map(|(i, p)| ProjectLine { key: format!("P{}", i + 1), name: p.name.clone(), branch: None })
        .collect()
}

/// Asked when the Master cannot tell which project a launch targets.
fn project_question(pick: &ProjectPick, lines: &[ProjectLine]) -> String {
    match pick {
        ProjectPick::Ambiguous(ixs) => {
            let names: Vec<&str> = ixs.iter().filter_map(|i| lines.get(*i)).map(|l| l.name.as_str()).collect();
            tr!("Sur quel projet : {} ?", "Which project: {}?", names.join(t(" ou ", " or ")))
        }
        ProjectPick::Unknown => t("Je ne trouve pas ce projet. Redis son nom.", "I can't find that project. Say its name again.").to_string(),
    }
}

/// Replace the project the model named by its path. A launch whose project is unclear is
/// dropped, with the question to ask.
pub fn settle_projects(
    actions: Vec<MasterAction>,
    projects: &[KnownProject],
    selected: Option<usize>,
) -> (Vec<MasterAction>, Option<String>) {
    let lines = lines(projects);
    let mut question = None;
    let kept = actions
        .into_iter()
        .filter_map(|mut action| {
            if let MasterAction::Launch { project, .. } = &mut action {
                match master::resolve_project(project.as_deref(), &lines, selected) {
                    Ok(ix) => *project = Some(projects[ix].path.display().to_string()),
                    Err(pick) => {
                        question.get_or_insert_with(|| project_question(&pick, &lines));
                        return None;
                    }
                }
            }
            Some(action)
        })
        .collect();
    (kept, question)
}

/// The verification command of `root`, or why there is none.
fn check_command(root: &Path, project: &Path) -> Result<String, String> {
    if settings::verify_disabled() {
        return Err("la vérification est désactivée dans les réglages".into());
    }
    let none = || "ce projet n'a pas de commande de vérification".to_string();
    if let Some(command) = settings::verify_override(project) {
        return Ok(command);
    }
    let found = verify::detect_stack(root).ok_or_else(none)?;
    if matches!(found.stack, verify::Stack::Npm | verify::Stack::Pnpm) && !has_test_script(root) {
        return Err(none());
    }
    Ok(found.command)
}

/// `package.json` has a real "test" script (npm fails without one, whatever the work is worth).
fn has_test_script(root: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(root.join("package.json")) else { return false };
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    json["scripts"]["test"].as_str().is_some_and(|t| !t.trim().is_empty() && !t.contains("no test specified"))
}

/// What the first half of a check came to.
enum Checked {
    Over(Outcome),
    Green { commit: String, base: String },
}

/// Integrate the working branch, then run the project's checks on the result. `forced`: the
/// user asked for the merge, so a project without checks does not block it.
/// Blocking: run on a background executor.
fn check(wt: &Worktree, title: &str, command: impl FnOnce() -> Result<String, String>, forced: bool) -> Checked {
    let blocked = |reason: String| Checked::Over(Outcome::Blocked { reason });
    let (commit, base) = match worktree::integrate(wt, title) {
        Ok(Integrated::Ready { commit, base }) => (commit, base),
        Ok(Integrated::Nothing) => return Checked::Over(Outcome::Nothing),
        Ok(Integrated::Dirty) => return blocked(DIRTY.into()),
        Ok(Integrated::Conflict { files }) => return blocked(format!("conflit dans {}", files.join(", "))),
        Err(e) => return blocked(crate::session::one_line(&format!("git a refusé : {e:#}"), 160)),
    };
    let command = match command() {
        Ok(command) => command,
        Err(_) if forced => return Checked::Green { commit, base },
        Err(reason) => return blocked(reason),
    };
    let outcome = crate::session::runtime().block_on(verify::run(wt.path.clone(), command));
    if outcome.success() {
        Checked::Green { commit, base }
    } else {
        Checked::Over(Outcome::Red { command: outcome.command, output: outcome.output })
    }
}

/// Put the project folder on the branch the user named, or say why not.
/// Blocking: run on a background executor.
fn go_to_branch(project: &Path, branch: &str, create: bool, busy: bool) -> Result<String, String> {
    if busy && crate::data::head_branch(project).as_deref() != Some(branch) {
        return Err(format!("un autre agent travaille dans ce dossier, je ne passe pas sur la branche {branch}"));
    }
    match worktree::switch_branch(project, branch, create) {
        Ok(Switched::On(name)) => Ok(name),
        Ok(Switched::Missing) => Err(format!("la branche « {branch} » n'existe pas")),
        Ok(Switched::Dirty) => Err(format!("{DIRTY}, je ne passe pas sur la branche {branch}")),
        Ok(Switched::Elsewhere(path)) => Err(format!("la branche {branch} est déjà ouverte dans {}", path.display())),
        Err(e) => Err(crate::session::one_line(&format!("git a refusé la branche {branch} : {e:#}"), 160)),
    }
}

const DIRTY: &str = "le dossier du projet a des modifications non enregistrées";

/// Second half: the outcome, or `None` when the branch moved and all must be checked again.
fn merge(wt: &Worktree, commit: &str, base: &str) -> Option<Outcome> {
    let blocked = |reason: String| Some(Outcome::Blocked { reason });
    match worktree::land(wt, commit, base) {
        Ok(Landed::Merged { branch }) => Some(Outcome::Merged { branch }),
        Ok(Landed::Moved) => None,
        Ok(Landed::Dirty) => blocked(DIRTY.into()),
        Ok(Landed::Failed { message }) => blocked(crate::session::one_line(&format!("git a refusé : {message}"), 160)),
        Err(e) => blocked(crate::session::one_line(&format!("git a refusé : {e:#}"), 160)),
    }
}

/// The last summary the user was notified of. The notification outlives the app, the chat does not.
fn summary_path() -> Option<PathBuf> {
    Some(settings::default_path()?.with_file_name("master-summary.md"))
}

/// What the Master still knows once the app is open again.
pub(crate) fn memory_path() -> Option<PathBuf> {
    Some(settings::default_path()?.with_file_name("master-memory.json"))
}

fn save_summary(text: &str) {
    if let Some(path) = summary_path() {
        let _ = path.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(path, text);
    }
}

pub(crate) fn saved_summary() -> Option<String> {
    std::fs::read_to_string(summary_path()?).ok().filter(|t| !t.trim().is_empty())
}

impl Workspace {
    // ---- projects -------------------------------------------------------------------------

    /// Every project the Master may work in: the open ones, recent first, then their neighbours.
    pub(crate) fn master_projects(&self) -> Vec<KnownProject> {
        let mut open: Vec<_> = self.projects.iter().collect();
        open.sort_by_key(|e| std::cmp::Reverse(e.conversations.iter().map(|c| c.updated_at_ms).max()));
        let open = open.into_iter().map(|e| KnownProject { name: e.project.name.clone(), path: e.project.path.clone() });
        let mut all: Vec<KnownProject> = open.collect();
        for p in &self.master.neighbours {
            if !all.iter().any(|a| a.path == p.path) {
                all.push(p.clone());
            }
        }
        all
    }

    /// Look for the neighbours again, off the UI thread.
    pub(crate) fn master_discover(&mut self, cx: &mut Context<Self>) {
        let open: Vec<PathBuf> = self.projects.iter().map(|e| e.project.path.clone()).collect();
        let task = cx.background_spawn(async move { neighbours(&open) });
        cx.spawn(async move |this, cx| {
            let found = task.await;
            this.update(cx, |ws, _| ws.master.neighbours = found).ok();
        })
        .detach();
    }

    /// Names the recognition cannot guess.
    pub(crate) fn master_vocabulary(&self) -> Vec<String> {
        self.master_projects().into_iter().map(|p| p.name).take(80).collect()
    }

    // ---- actions --------------------------------------------------------------------------

    /// Run the actions of a reply. Returns the new jobs, and what the user must know: what
    /// could not be done, or not as usual.
    pub(crate) fn master_execute(
        &mut self,
        actions: Vec<MasterAction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Vec<JobId>, Vec<String>) {
        let mut names: HashMap<String, JobId> = HashMap::new();
        let (mut launched, mut problems) = (Vec::new(), Vec::new());
        for action in actions {
            match action {
                MasterAction::Launch { id, kind, project, title, size, after, options, prompt } => {
                    let Some(path) = project.map(PathBuf::from).filter(|p| p.is_dir()) else {
                        problems.push(tr!("Le dossier du projet de « {title} » est introuvable.", "The project folder for “{title}” was not found."));
                        continue;
                    };
                    let project_name = self
                        .projects
                        .iter()
                        .find(|e| e.project.path == path)
                        .map(|e| e.project.name.clone())
                        .or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()))
                        .unwrap_or_default();
                    let model = match &options.model {
                        None => None,
                        Some(raw) => match master::agent_model(raw, kind) {
                            Some(model) => Some(model),
                            // Another model than the one asked for would be a costly surprise.
                            None => {
                                problems.push(tr!("Je ne connais pas le modèle « {raw} » : je n'ai pas lancé « {title} ».", "I don't know the model “{raw}”, so I did not launch “{title}”."));
                                continue;
                            }
                        },
                    };
                    let repo = is_repo(&path);
                    if !repo && (options.isolated || options.branch.is_some()) {
                        problems.push(tr!("{project_name} n'est pas un dépôt git : l'agent travaille directement dans le dossier.", "{project_name} is not a git repository: the agent works directly in the folder."));
                    }
                    let branch = options.branch.filter(|_| repo);
                    let brief = Brief {
                        kind,
                        project: path,
                        project_name,
                        title,
                        size,
                        prompt,
                        isolated: options.isolated && repo && branch.is_none(),
                        branch,
                        create_branch: options.create,
                        model,
                        effort: options.effort,
                    };
                    let job = self.master.board.add(brief, after.and_then(|a| names.get(&a).copied()));
                    if let Some(id) = id {
                        names.insert(id, job);
                    }
                    launched.push(job);
                    self.master_push(FeedItem::Job { id: job }, cx);
                }
                MasterAction::Send { pane, prompt, now } => {
                    if let Err(e) = self.master_send_to_pane(pane, prompt, now, cx) {
                        problems.push(e);
                    }
                }
                MasterAction::Stop { pane } => {
                    if let Err(e) = self.master_stop_pane(pane, cx) {
                        problems.push(e);
                    }
                }
                // Once the reply is heard: see `master_resume_listening`.
                MasterAction::HangUp => self.master.hang_up_next = self.master.in_call(),
                MasterAction::Merge { pane } => {
                    if let Err(e) = self.master_merge_pane(Some(pane), window, cx) {
                        problems.push(e);
                    }
                }
            }
        }
        if let Some(call) = self.master.call.as_mut() {
            call.agents_launched += launched.len() as u32;
        }
        self.master_pump(window, cx);
        (launched, problems)
    }

    /// Say `text` to the agent in `pane`: at once, or when it is done with its current work.
    /// `now` cuts that work short. True when the message waits.
    pub(crate) fn master_send_to_pane(&mut self, pane_ix: usize, text: String, now: bool, cx: &mut Context<Self>) -> Result<bool, String> {
        let Some(pane) = self.panes.get(pane_ix).cloned().filter(|p| p.read(cx).kind.is_some()) else {
            return Err(tr!("L'agent {} n'est plus ouvert.", "Agent {} is no longer open.", pane_ix + 1));
        };
        let title = self.master_title(pane_ix, cx);
        let working = pane.read(cx).has_live_work();
        let checking = self.master.board.on_pane(pane_ix).is_some_and(|j| matches!(j.state, JobState::Checking { .. }));
        self.master.board.queue_message(pane_ix, text);
        if !working && !checking {
            self.master_deliver(pane_ix, cx);
        } else if now && working {
            // The end of the cut turn sends the message.
            pane.update(cx, |p, cx| p.interrupt(cx));
        }
        self.master.followed.insert(pane_ix);
        let text = format!("Agent {} · {}", pane_ix + 1, crate::session::one_line(&title, 60));
        self.master.latest = Some(pane_ix);
        self.master_push(FeedItem::Event { pane: Some(pane_ix), text }, cx);
        Ok(!now && (working || checking))
    }

    /// Send the messages that waited for the agent in `pane`; false when there was none.
    fn master_deliver(&mut self, pane_ix: usize, cx: &mut Context<Self>) -> bool {
        let Some(pane) = self.panes.get(pane_ix).cloned() else { return false };
        let Some(text) = self.master.board.take_messages(pane_ix) else { return false };
        if let Some(id) = self.master.board.on_pane(pane_ix).map(|j| j.id) {
            self.master.board.apply(id, JobEvent::Reopened);
        }
        let isolated = pane.read(cx).worktree.is_some();
        pane.update(cx, |p, cx| p.autosend(master::with_result_footer(&text, isolated), cx));
        true
    }

    pub(crate) fn master_stop_pane(&mut self, pane_ix: usize, cx: &mut Context<Self>) -> Result<(), String> {
        let Some(pane) = self.panes.get(pane_ix).cloned().filter(|p| p.read(cx).kind.is_some()) else {
            return Err(tr!("L'agent {} n'est plus ouvert.", "Agent {} is no longer open.", pane_ix + 1));
        };
        self.master.board.take_messages(pane_ix);
        if let Some(id) = self.master.board.on_pane(pane_ix).map(|j| j.id) {
            self.master.board.apply(id, JobEvent::Stop);
        }
        if pane.read(cx).has_live_work() {
            pane.update(cx, |p, cx| p.interrupt(cx));
        }
        cx.notify();
        Ok(())
    }

    /// Stop one job, started or not.
    pub(crate) fn master_stop_job(&mut self, id: JobId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.master.board.get(id) else { return };
        match job.pane.filter(|_| job.state == JobState::Running) {
            Some(pane) => {
                let _ = self.master_stop_pane(pane, cx);
            }
            None => {
                self.master.board.apply(id, JobEvent::Stop);
            }
        }
        self.master_pump(window, cx);
        cx.notify();
    }

    /// Stop everything the Master runs. Returns how many jobs that was.
    pub(crate) fn master_stop_all(&mut self, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let ids: Vec<JobId> = self.master.board.open().map(|j| j.id).collect();
        // The ones that wait first, so that no stop starts another.
        for id in ids.iter().rev() {
            self.master_stop_job(*id, window, cx);
        }
        ids.len()
    }

    /// Merge the finished work of `pane`, or all that waits for the user's word.
    pub(crate) fn master_merge_pane(&mut self, pane: Option<usize>, window: &mut Window, cx: &mut Context<Self>) -> Result<usize, String> {
        let board = &self.master.board;
        let ids: Vec<JobId> = match pane {
            Some(pane) => board.on_pane(pane).filter(|j| j.state.mergeable()).map(|j| j.id).into_iter().collect(),
            None => {
                let waits = |j: &&crate::master_jobs::Job| matches!(j.state, JobState::ToMerge { .. }) && j.pane.is_some();
                board.jobs().iter().filter(waits).map(|j| j.id).collect()
            }
        };
        if ids.is_empty() {
            return Err(match pane {
                Some(pane) => tr!("L'agent {} n'a rien à fusionner.", "Agent {} has nothing to merge.", pane + 1),
                None => t("Rien n'attend d'être fusionné.", "Nothing is waiting to be merged.").into(),
            });
        }
        for id in &ids {
            self.master_merge_job(*id, window, cx);
        }
        Ok(ids.len())
    }

    pub(crate) fn master_merge_job(&mut self, id: JobId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(job) = self.master.board.get_mut(id) {
            job.forced = true;
        }
        self.master.board.apply(id, JobEvent::MergeAsked);
        self.master_start_checks(window, cx);
        cx.notify();
    }

    /// The user took the request back right after the reply: undo what it launched.
    pub(crate) fn master_undo_launches(&mut self, ids: Vec<JobId>, cx: &mut Context<Self>) {
        for id in ids.into_iter().rev() {
            let pane = self.master.board.get(id).and_then(|j| j.pane);
            self.master.board.apply(id, JobEvent::Stop);
            if let Some(pane) = pane {
                self.master_close_agent(pane, cx);
            }
        }
    }

    /// Title of the agent in `pane`: its job's, else its first message.
    pub(crate) fn master_title(&self, pane: usize, cx: &App) -> String {
        match self.master.board.on_pane(pane) {
            Some(job) => job.brief.title.clone(),
            None => self.panes.get(pane).map(|p| p.read(cx).title()).unwrap_or_default(),
        }
    }

    // ---- starting agents --------------------------------------------------------------------

    /// Start every job that may start, and every check that may run.
    pub(crate) fn master_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        loop {
            let orphans = self.master.board.orphans();
            if orphans.is_empty() {
                break;
            }
            for id in orphans {
                self.master.board.apply(id, JobEvent::Stop);
            }
        }
        while let Some(start) = self.master.board.next_start() {
            match start {
                Start::Continue { id, pane } => {
                    if let Some(prev) = self.master.board.on_pane(pane).cloned()
                        && let Some(job) = self.master.board.get_mut(id)
                    {
                        job.pane = Some(pane);
                        job.worktree = prev.worktree;
                        job.session = prev.session;
                        job.on = prev.on;
                    }
                    self.master.board.apply(id, JobEvent::Began);
                    let isolated = self.master.board.get(id).is_some_and(|j| j.brief.isolated);
                    let prompt = master::with_result_footer(&self.master.board.prompt(id), isolated);
                    self.panes[pane].clone().update(cx, |p, cx| p.autosend(prompt, cx));
                }
                Start::Fresh(id) => {
                    let Some(pane) = self.master_free_pane(window, cx) else { break };
                    self.master_start_job(id, pane, window, cx);
                }
            }
        }
        self.master_start_checks(window, cx);
        self.master_tick(cx);
        self.master_tell_end(cx);
        cx.notify();
    }

    /// The Master reports the end of the current turn of `pane` itself.
    pub(crate) fn master_tells_end(&self, pane: usize) -> bool {
        match self.master.board.on_pane(pane) {
            Some(job) => job.state == JobState::Running,
            None => self.master.followed.contains(&pane),
        }
    }

    /// Nothing left to do: notify a user who is not looking at the Master, with what was done.
    fn master_tell_end(&mut self, cx: &mut Context<Self>) {
        if self.master.board.open().next().is_some() || self.master.finished.is_empty() {
            return;
        }
        let mut ends: Vec<String> = std::mem::take(&mut self.master.finished).into_iter().map(|(_, text)| text).collect();
        // What the user must do comes first: a notification only shows the beginning.
        ends.sort_by_key(|text| !master::is_todo(text));
        if !settings::notifications_enabled() || !notify::session_unfocused(self.master_on_screen(), self.window_active) {
            return;
        }
        let summary = match ends.as_slice() {
            // Already the last message of the chat.
            [one] => one.clone(),
            _ => {
                let text = tr!("Tout est fini. Voici le résumé :\n\n- {}", "All done. Here is the summary:\n\n- {}", ends.iter().map(|e| e.replace("\n\n", " ")).collect::<Vec<_>>().join("\n- "));
                self.master_push(FeedItem::Master { text: text.clone(), tokens: 0, model: None, spoken_ms: None }, cx);
                text
            }
        };
        save_summary(&summary);
        AppNotifier(cx).notify(&notify::master_finished_note(&ends.join(" ")));
    }

    /// A pane for a new agent: an empty one, a new one, else the oldest that is hidden and done.
    pub(crate) fn master_free_pane(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        let board = &self.master.board;
        let taken = |i: usize| board.on_pane(i).is_some_and(|j| j.state.active());
        if let Some(i) = (0..self.panes.len()).find(|i| self.panes[*i].read(cx).kind.is_none() && !taken(*i)) {
            return Some(i);
        }
        if self.panes.len() < MAX_POOL {
            return Some(self.add_hidden_pane(window, cx));
        }
        let done = |j: &crate::master_jobs::Job| matches!(j.state, JobState::Merged { .. } | JobState::Done);
        let old = board.jobs().iter().filter(|j| done(j)).filter_map(|j| j.pane).find(|i| {
            !self.layout.contains(*i) && board.on_pane(*i).is_some_and(done) && !self.panes[*i].read(cx).has_live_work()
        })?;
        self.master_close_agent(old, cx);
        Some(old)
    }

    /// Close the session of an agent of the Master.
    pub(crate) fn master_close_agent(&mut self, pane_ix: usize, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(pane_ix).cloned() else { return };
        pane.update(cx, |p, cx| p.close_session(cx));
        self.master_release_pane(pane_ix, cx);
    }

    fn master_start_job(&mut self, id: JobId, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.master_release_pane(pane, cx);
        self.master.board.apply(id, JobEvent::Starting);
        let Some(job) = self.master.board.get_mut(id) else { return };
        job.pane = Some(pane);
        let brief = job.brief.clone();
        // The chats of the user are in that folder too: their branch does not change mid-work.
        let busy = brief.branch.is_some() && self.panes.iter().enumerate().any(|(i, p)| {
            let p = p.read(cx);
            i != pane
                && p.worktree.is_none()
                && p.project.as_ref().is_some_and(|x| x.path == brief.project)
                && p.has_live_work()
                && self.master.board.on_pane(i).is_none_or(|j| j.brief.branch != brief.branch)
        });
        if !brief.isolated && brief.branch.is_none() {
            self.master_begin_job(id, Ok(None), window, cx);
            return;
        }
        let task = cx.background_spawn(async move {
            let gist = |e: anyhow::Error| crate::session::one_line(&format!("{e:#}"), 160);
            match &brief.branch {
                Some(branch) => go_to_branch(&brief.project, branch, brief.create_branch, busy).map(|_| None),
                None => create_session_worktree(&brief.project, &brief.title)
                    .map(Some)
                    .map_err(|e| format!("la copie isolée n'a pas pu être créée ({})", gist(e))),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let made = task.await;
            this.update_in(cx, |ws, window, cx| ws.master_begin_job(id, made, window, cx)).ok();
        })
        .detach();
    }

    fn master_begin_job(&mut self, id: JobId, made: Result<Option<Worktree>, String>, window: &mut Window, cx: &mut Context<Self>) {
        let job = self.master.board.get(id).filter(|j| j.state == JobState::Starting).cloned();
        let (Some(job), Some(pane_ix)) = (job.clone(), job.and_then(|j| j.pane)) else {
            // Stopped meanwhile: the fresh worktree holds nothing.
            if let Ok(Some(wt)) = made {
                cx.background_spawn(async move {
                    let _ = worktree::remove_if_merged(&wt);
                })
                .detach();
            }
            return;
        };
        let wt = match made {
            Ok(wt) => wt,
            Err(e) => {
                self.master_job_lost(id, e, false, window, cx);
                return;
            }
        };
        if let Some(job) = self.master.board.get_mut(id) {
            job.worktree = wt.clone();
        }
        let open = self.projects.iter().position(|e| e.project.path == job.brief.project);
        let project_ix = open.unwrap_or_else(|| self.add_project_path(&job.brief.project, cx));
        let project = self.projects[project_ix].project.clone();
        let pane = self.panes[pane_ix].clone();
        let before = pane.read(cx);
        self.master.lent.insert(pane_ix, (before.permission, before.effort.clone()));
        // An agent that starts must not take the keyboard from what the user is typing.
        let focus = window.focused(cx);
        pane.update(cx, |p, cx| {
            p.permission = PermissionLevel::AllowAll;
            p.effort = job.brief.effort().into();
            p.solo = true;
            p.begin_with(job.brief.kind, project, None, wt.clone(), job.brief.model.clone(), window, cx);
        });
        let session = pane.read(cx).conv_gen;
        let on = wt.is_none().then(|| crate::data::head_branch(&job.brief.project)).flatten();
        if let Some(job) = self.master.board.get_mut(id) {
            job.session = Some(session);
            job.on = on;
        }
        if let Some(focus) = focus {
            window.focus(&focus, cx);
        }
        if pane.read(cx).transcript.status == crate::session::Status::Error {
            self.master_job_lost(id, "l'agent n'a pas démarré".into(), false, window, cx);
            return;
        }
        self.master.board.apply(id, JobEvent::Began);
        self.master.followed.insert(pane_ix);
        self.master.latest = Some(pane_ix);
        let prompt = master::with_result_footer(&self.master.board.prompt(id), job.brief.isolated);
        pane.update(cx, |p, cx| p.autosend(prompt, cx));
        cx.notify();
    }

    /// The pane goes back to the user: nothing of the Master's stays on it.
    pub(crate) fn master_release_pane(&mut self, pane_ix: usize, cx: &mut Context<Self>) {
        let wt = self.master.board.on_pane(pane_ix).and_then(|j| j.worktree.clone());
        self.master.board.release(pane_ix);
        self.master.followed.remove(&pane_ix);
        self.master.latest.take_if(|p| *p == pane_ix);
        if let Some(wt) = wt {
            // Kept on disk unless everything in it is merged.
            cx.background_spawn(async move {
                let _ = worktree::remove_if_merged(&wt);
            })
            .detach();
        }
        if let Some((permission, effort)) = self.master.lent.remove(&pane_ix)
            && let Some(pane) = self.panes.get(pane_ix)
        {
            pane.update(cx, |p, _| {
                p.permission = permission;
                p.effort = effort;
            });
        }
    }

    /// The user closed the session of an agent, or started something else in its pane.
    pub(crate) fn master_pane_changed(&mut self, pane_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.master.board.on_pane(pane_ix) else { return };
        // While starting, the pane is still empty.
        if job.state == JobState::Starting {
            return;
        }
        let pane = self.panes[pane_ix].read(cx);
        if pane.kind.is_none() || job.session != Some(pane.conv_gen) {
            self.master_release_pane(pane_ix, cx);
            self.master_pump(window, cx);
        }
    }

    // ---- events of the agents -----------------------------------------------------------------

    pub(crate) fn master_on_turn_finished(&mut self, ix: usize, error: bool, window: &mut Window, cx: &mut Context<Self>) {
        let actions = self.master_note_actions(ix, cx);
        if self.master_deliver(ix, cx) {
            // No job keeps them for the end of the next turn.
            if !actions.is_empty() {
                let title = self.master_title(ix, cx);
                let text = master::with_actions(&actions, &tr!("C'est l'agent {} ({title}) qui le demande.", "Agent {} ({title}) is asking.", ix + 1));
                self.master_report(Some(ix), title, text, window, cx);
            }
            return;
        }
        // Background subagents go on: the work ends with them.
        if self.panes[ix].read(cx).transcript.subagents.iter().any(|s| s.status == SubagentStatus::Running) {
            self.master_wait_subagents(ix, window, cx);
            return;
        }
        let result = self.panes[ix].read(cx).last_assistant_text().and_then(|t| master::result_line(&t));
        let Some(job) = self.master.board.on_pane(ix).map(|j| (j.id, j.state.clone())) else {
            self.master_followed_finished(ix, result, &actions, window, cx);
            return;
        };
        if job.1 != JobState::Running {
            return;
        }
        if error {
            let pane = self.panes[ix].read(cx);
            let (reason, quoted) = (pane.last_snippet(), !pane.last_snippet_is_ours());
            self.master_job_lost(job.0, reason, quoted, window, cx);
            return;
        }
        if let Some(j) = self.master.board.get_mut(job.0) {
            j.result = result;
            j.forced = false;
        }
        if self.master.board.apply(job.0, JobEvent::TurnDone) == JobEffect::Settled {
            self.master_job_settled(job.0, window, cx);
        }
        self.master_pump(window, cx);
    }

    /// Keep what the agent of `ix` asks of the user with its job; returned when it has none.
    fn master_note_actions(&mut self, ix: usize, cx: &App) -> Vec<String> {
        let actions = self.panes[ix].read(cx).asked_actions();
        match self.master.board.on_pane(ix).map(|j| (j.id, j.state == JobState::Running)) {
            Some((id, true)) => {
                if let Some(job) = self.master.board.get_mut(id) {
                    job.needs(actions);
                }
                Vec::new()
            }
            Some(_) => Vec::new(),
            None if self.master.followed.contains(&ix) => actions,
            None => Vec::new(),
        }
    }

    /// Their end usually starts a last turn of the agent; when none comes, the work is over.
    fn master_wait_subagents(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.master.board.on_pane(ix).filter(|j| j.state == JobState::Running).map(|j| j.id) else { return };
        cx.spawn_in(window, async move |this, cx| {
            let mut quiet = 0;
            while quiet < 2 {
                cx.background_executor().timer(SUBAGENT_POLL).await;
                let state = this.update(cx, |ws, cx| {
                    let running = ws.master.board.on_pane(ix).is_some_and(|j| j.id == id && j.state == JobState::Running);
                    running.then(|| ws.panes[ix].read(cx).has_live_work())
                });
                match state {
                    Ok(Some(busy)) => quiet = if busy { 0 } else { quiet + 1 },
                    _ => return,
                }
            }
            this.update_in(cx, |ws, window, cx| ws.master_on_turn_finished(ix, false, window, cx)).ok();
        })
        .detach();
    }

    /// A session of the user the Master wrote to: report, nothing else.
    fn master_followed_finished(&mut self, ix: usize, result: Option<String>, actions: &[String], window: &mut Window, cx: &mut Context<Self>) {
        if !self.master.followed.contains(&ix) {
            return;
        }
        let Some(line) = self.agent_lines(cx).into_iter().find(|a| a.pane == ix) else { return };
        let text = master::with_actions(actions, &master::finished_briefing(&line, result.as_deref()));
        self.master.finished.push((None, text.clone()));
        self.master.memory.finished(None, master::today(), &text);
        self.master_report(Some(ix), line.title, text, window, cx);
        self.master_tell_end(cx);
    }

    pub(crate) fn master_on_session_failed(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let dead = matches!(
            self.panes[ix].read(cx).transcript.status,
            crate::session::Status::Error | crate::session::Status::Exited
        );
        let running = self.master.board.on_pane(ix).filter(|j| j.state == JobState::Running).map(|j| j.id);
        if let Some(id) = running.filter(|_| dead) {
            self.master_note_actions(ix, cx);
            let pane = self.panes[ix].read(cx);
            let (why, quoted) = (pane.last_snippet(), !pane.last_snippet_is_ours());
            let (reason, quoted) = if why.is_empty() { ("la session s'est arrêtée".into(), false) } else { (why, quoted) };
            self.master_job_lost(id, reason, quoted, window, cx);
        }
    }

    fn master_job_lost(&mut self, id: JobId, reason: String, quoted: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.board.apply(id, JobEvent::Lost { reason, quoted }) == JobEffect::Settled {
            self.master_job_settled(id, window, cx);
        }
        self.master_pump(window, cx);
    }

    /// Tell how a job ended.
    fn master_job_settled(&mut self, id: JobId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.master.board.get(id).cloned() else { return };
        self.master.finished.retain(|(of, _)| *of != Some(id));
        self.master.finished.push((Some(id), settled_briefing(&job)));
        self.master.memory.finished(Some(id), master::today(), &settled_briefing(&job));
        // The next part follows in the same breath: one announcement, at the end.
        let goes_on = job.state.succeeded()
            && !matches!(job.state, JobState::ToMerge { .. })
            && self.master.board.open().any(|j| j.after == Some(id));
        if goes_on && job.actions.is_empty() && self.master.in_call() {
            return;
        }
        self.master_report(job.pane, job.brief.title.clone(), settled_briefing(&job), window, cx);
    }

    /// Write `text` in the chat, where it can be answered; during a call, say it too at the next
    /// quiet moment.
    fn master_report(&mut self, pane: Option<usize>, title: String, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.master_push(FeedItem::From { pane, title, text: text.clone() }, cx);
        if pane.is_some() {
            self.master.latest = pane;
        }
        self.master.news |= !self.master_open;
        if self.master.in_call() && settings::current().master_announce {
            self.master_call_announce(text, window, cx);
        }
    }

    // ---- checks -------------------------------------------------------------------------------

    fn master_start_checks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for id in self.master.board.next_checks() {
            self.master.board.apply(id, JobEvent::CheckBegan);
            self.master_check(id, 1, window, cx);
        }
    }

    fn master_check(&mut self, id: JobId, round: u32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(job) = self.master.board.get(id).cloned() else { return };
        let Some(wt) = job.worktree.clone() else {
            self.master_checked(id, Outcome::Nothing, window, cx);
            return;
        };
        let (project, title, forced) = (job.brief.project, job.brief.title, job.forced);
        let checked = cx.background_spawn({
            let wt = wt.clone();
            async move { check(&wt, &title, || check_command(&wt.path, &project), forced) }
        });
        cx.spawn_in(window, async move |this, cx| {
            let (commit, base) = match checked.await {
                Checked::Over(outcome) => {
                    this.update_in(cx, |ws, window, cx| ws.master_checked(id, outcome, window, cx)).ok();
                    return;
                }
                Checked::Green { commit, base } => (commit, base),
            };
            // Stopped or closed while the tests ran: nothing is merged.
            let wanted = |ws: &mut Workspace, _: &mut Context<Workspace>| {
                ws.master.board.get(id).is_some_and(|j| j.state == JobState::Checking { running: true })
            };
            if !this.update(cx, wanted).unwrap_or(false) {
                return;
            }
            let merged = cx.background_executor().spawn(async move { merge(&wt, &commit, &base) }).await;
            this.update_in(cx, |ws, window, cx| match merged {
                Some(outcome) => ws.master_checked(id, outcome, window, cx),
                None if round < MAX_ROUNDS => ws.master_check(id, round + 1, window, cx),
                None => {
                    let reason = "la branche du projet change sans arrêt".into();
                    ws.master_checked(id, Outcome::Blocked { reason }, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn master_checked(&mut self, id: JobId, outcome: Outcome, window: &mut Window, cx: &mut Context<Self>) {
        let merged = matches!(outcome, Outcome::Merged { .. });
        let effect = self.master.board.apply(id, JobEvent::Checked(outcome));
        let pane = self.master.board.get(id).and_then(|j| j.pane);
        if merged {
            self.reload_changes(cx);
        }
        if let (JobEffect::Fix { text }, Some(pane)) = (&effect, pane) {
            self.master.board.queue_message(pane, text.clone());
        }
        if effect == JobEffect::Settled {
            self.master_job_settled(id, window, cx);
        }
        // The errors to fix, or what the user said during the check.
        if let Some(pane) = pane {
            self.master_deliver(pane, cx);
        }
        self.master_pump(window, cx);
    }

    // ---- what the Master knows ------------------------------------------------------------------

    /// One line per live session, for routing and the Master context.
    pub fn agent_lines(&self, cx: &App) -> Vec<AgentLine> {
        self.session_snapshots(cx)
            .into_iter()
            .filter_map(|s| {
                let p = self.panes.get(s.pane)?.read(cx);
                let approval_tool = p.transcript.items.iter().rev().find_map(|i| match i {
                    crate::session::Item::Approval { tool, state: crate::session::ApprovalState::Pending, .. } => {
                        Some(tool.clone())
                    }
                    _ => None,
                });
                let job = self.master.board.on_pane(s.pane);
                Some(AgentLine {
                    pane: s.pane,
                    kind: p.kind?,
                    project: s.project_name,
                    title: job.map(|j| j.brief.title.clone()).unwrap_or(s.title),
                    snippet: job.and_then(|j| j.result.clone()).unwrap_or(s.snippet),
                    state: s.state,
                    isolated: p.worktree.is_some(),
                    latest: self.master.latest == Some(s.pane),
                    approval_tool: approval_tool.filter(|_| s.state == AttentionState::NeedsApproval),
                    job: job.filter(|j| j.state != JobState::Running).map(|j| j.state.label()),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::{check, check_command, merge, has_test_script, is_repo, neighbours, settle_projects, Checked, KnownProject, DIRTY};
    use crate::master::{LaunchOptions, MasterAction, Size};
    use crate::master_jobs::Outcome;
    use agentdeck_core::worktree::{self, Worktree};
    use agentdeck_core::AgentKind;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agentdeck-run-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn neighbours_are_the_git_folders_beside_the_open_projects() {
        let root = temp("near");
        for dir in ["open/.git", "Beta/.git", "alpha/.git", "plain", ".hidden/.git", "Beta/nested/.git"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let names: Vec<String> = neighbours(&[root.join("open")]).into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["alpha", "Beta"]);
        assert!(neighbours(&[]).is_empty());
        assert!(is_repo(&root.join("Beta")) && !is_repo(&root.join("plain")));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn launch(project: Option<&str>) -> MasterAction {
        MasterAction::Launch {
            id: None,
            kind: AgentKind::Claude,
            project: project.map(str::to_string),
            title: "t".into(),
            size: Size::Medium,
            after: None,
            options: LaunchOptions::default(),
            prompt: "p".into(),
        }
    }

    #[test]
    fn launches_get_the_path_of_their_project_or_a_question() {
        let known: Vec<KnownProject> = ["site-vitrine", "site-admin", "nourino"]
            .iter()
            .map(|n| KnownProject { name: n.to_string(), path: PathBuf::from(format!("/p/{n}")) })
            .collect();
        let send = MasterAction::Send { pane: 0, prompt: "x".into(), now: false };
        let (kept, question) = settle_projects(vec![launch(Some("P3")), send.clone(), launch(None)], &known, Some(0));
        assert_eq!(kept, vec![launch(Some("/p/nourino")), send, launch(Some("/p/site-vitrine"))]);
        assert_eq!(question, None);
        let (kept, question) = settle_projects(vec![launch(Some("site")), launch(Some("nourino"))], &known, None);
        assert_eq!(kept.len(), 1);
        assert_eq!(question.as_deref(), Some("Sur quel projet : site-vitrine ou site-admin ?"));
        assert!(settle_projects(vec![launch(Some("zzz"))], &known, None).1.unwrap().contains("Redis son nom"));
    }

    #[test]
    fn a_project_without_a_real_test_script_has_no_check() {
        let root = temp("npm");
        let write = |text: &str| std::fs::write(root.join("package.json"), text).unwrap();
        write(r#"{"scripts":{"build":"vite build"}}"#);
        assert!(!has_test_script(&root));
        assert!(check_command(&root, &root).is_err());
        write(r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#);
        assert!(!has_test_script(&root));
        write(r#"{"scripts":{"test":"vitest run"}}"#);
        assert!(has_test_script(&root));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repo on `main` and the worktree of an agent that wrote `feature.txt`.
    fn worked(name: &str) -> (PathBuf, PathBuf, Worktree) {
        let root = temp(name);
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        let wt = worktree::create(&repo, &root.join("store"), "job").unwrap();
        std::fs::write(wt.path.join("feature.txt"), "done\n").unwrap();
        (root, repo, wt)
    }

    /// Check then merge, as a finished job does.
    fn land(wt: &Worktree, command: Result<&str, &str>, forced: bool) -> Outcome {
        let command = command.map(str::to_string).map_err(str::to_string);
        match check(wt, "Mode sombre", || command, forced) {
            Checked::Over(outcome) => outcome,
            Checked::Green { commit, base } => merge(wt, &commit, &base).expect("the branch did not move"),
        }
    }

    #[test]
    fn only_green_work_reaches_the_branch() {
        let (root, repo, wt) = worked("land");
        let before = git(&repo, &["rev-parse", "HEAD"]);
        let stays = |outcome: Outcome| {
            assert_eq!(git(&repo, &["rev-parse", "HEAD"]), before, "{outcome:?}");
            outcome
        };
        assert!(matches!(stays(land(&wt, Ok("echo broken; exit 1"), false)), Outcome::Red { output, .. } if output.contains("broken")));
        // The user's word does not make red tests pass.
        assert!(matches!(stays(land(&wt, Ok("exit 1"), true)), Outcome::Red { .. }));
        assert_eq!(stays(land(&wt, Err("pas de vérification"), false)), Outcome::Blocked { reason: "pas de vérification".into() });
        std::fs::write(repo.join("README.md"), "mine\n").unwrap();
        assert_eq!(stays(land(&wt, Ok("true"), false)), Outcome::Blocked { reason: DIRTY.into() });
        git(&repo, &["checkout", "README.md"]);
        // The check runs on the work itself.
        assert_eq!(land(&wt, Ok("test -f feature.txt"), false), Outcome::Merged { branch: "main".into() });
        assert!(repo.join("feature.txt").exists());
        assert_eq!(land(&wt, Ok("true"), false), Outcome::Nothing);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_conflict_blocks_and_a_missing_check_can_be_waived() {
        let (root, repo, wt) = worked("conflict");
        std::fs::write(wt.path.join("README.md"), "agent\n").unwrap();
        std::fs::write(repo.join("README.md"), "user\n").unwrap();
        git(&repo, &["commit", "-am", "user"]);
        assert_eq!(land(&wt, Ok("true"), true), Outcome::Blocked { reason: "conflit dans README.md".into() });
        std::fs::write(wt.path.join("README.md"), "hello\n").unwrap();
        git(&wt.path, &["commit", "-am", "back"]);
        assert_eq!(land(&wt, Err("aucune"), true), Outcome::Merged { branch: "main".into() });
        assert_eq!(std::fs::read_to_string(repo.join("README.md")).unwrap(), "user\n");
        let _ = std::fs::remove_dir_all(&root);
    }
}
