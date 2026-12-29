//! The work the Master delegated: one job per agent task, from the queue to the merge.
//! Pure bookkeeping, no UI and no git; `master_run` starts the agents, runs the checks and
//! feeds the results back.

use crate::i18n::{relocalize, t};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::Instant;

use agentdeck_core::worktree::Worktree;
use agentdeck_core::AgentKind;

use crate::master::Size;

/// Agents the Master keeps at work at once; the rest waits.
pub const MAX_ACTIVE: usize = 8;
/// Checks (test suites) running at once, and never two for the same project.
pub const MAX_CHECKS: usize = 2;

pub type JobId = u64;

#[derive(Debug, Clone, PartialEq)]
pub struct Brief {
    pub kind: AgentKind,
    pub project: PathBuf,
    pub project_name: String,
    pub title: String,
    pub size: Size,
    pub prompt: String,
    /// The agent works in a copy of its own, checked then merged. Else in the project folder.
    pub isolated: bool,
    /// Branch the user named; none is the one the folder is on.
    pub branch: Option<String>,
    /// The branch may be made.
    pub create_branch: bool,
    /// Model the user named, as the CLI wants it.
    pub model: Option<String>,
    /// Effort the user named, over the one of `size`.
    pub effort: Option<&'static str>,
}

impl Brief {
    pub fn effort(&self) -> &'static str {
        self.effort.unwrap_or(self.size.effort())
    }

    /// The agent that did `before` can go on with this one.
    fn continues(&self, before: &Brief) -> bool {
        self.project == before.project
            && self.kind == before.kind
            && self.isolated == before.isolated
            && (self.branch.is_none() || self.branch == before.branch)
            && (self.model.is_none() || self.model == before.model)
            && (self.effort.is_none() || self.effort() == before.effort())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    /// Waits for another job, a free agent or the folder to be free to change branch.
    Queued,
    /// Its worktree is being created, or its branch checked out.
    Starting,
    Running,
    /// Work done: integrated, verified, then merged. `running` once the check began.
    Checking { running: bool },
    Merged { branch: String },
    /// Good work that was not merged; the user decides.
    ToMerge { reason: String },
    /// Finished with nothing to merge: the work is in the project folder.
    Done,
    /// `quoted`: the words of the agent, shown as they are.
    Failed { reason: String, quoted: bool },
    Stopped,
}

/// Why a job failed, in the language of the app unless the agent wrote it.
fn failure(reason: &str, quoted: bool) -> String {
    if quoted { reason.to_string() } else { relocalize(reason) }
}

impl JobState {
    /// An agent or a check is on it.
    pub fn active(&self) -> bool {
        matches!(self, JobState::Starting | JobState::Running | JobState::Checking { .. })
    }

    pub fn settled(&self) -> bool {
        !self.active() && *self != JobState::Queued
    }

    /// What waited for this job may start.
    pub fn succeeded(&self) -> bool {
        matches!(self, JobState::Merged { .. } | JobState::ToMerge { .. } | JobState::Done)
    }

    /// The work can be merged (again) on the user's word.
    pub fn mergeable(&self) -> bool {
        matches!(self, JobState::ToMerge { .. } | JobState::Failed { .. } | JobState::Stopped)
    }

    pub fn label(&self) -> String {
        match self {
            JobState::Queued => t("en attente", "queued").into(),
            JobState::Starting => t("démarre", "starting").into(),
            JobState::Running => t("en cours", "working").into(),
            JobState::Checking { .. } => t("vérification", "verifying").into(),
            JobState::Merged { branch } => tr!("fusionné dans {branch}", "merged into {branch}"),
            JobState::ToMerge { reason } => tr!("à fusionner, {}", "to merge, {}", relocalize(reason)),
            JobState::Done => t("terminé", "done").into(),
            JobState::Failed { reason, quoted } => tr!("échec, {}", "failed, {}", failure(reason, *quoted)),
            JobState::Stopped => t("arrêté", "stopped").into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub id: JobId,
    pub brief: Brief,
    pub after: Option<JobId>,
    pub pane: Option<usize>,
    /// Where the agent works; none before it started, or without git.
    pub worktree: Option<Worktree>,
    /// Session of the pane it started in: another one there is not this agent any more.
    pub session: Option<u64>,
    /// Branch it works on, once started.
    pub on: Option<String>,
    /// The user asked for the merge: a project without checks does not block it.
    pub forced: bool,
    pub state: JobState,
    /// The agent already got the errors of a failed check once.
    pub retried: bool,
    pub started: Option<Instant>,
    pub ended: Option<Instant>,
    /// The agent's own `RESULT:` line.
    pub result: Option<String>,
    /// What it said the user must do, in every turn since the work (re)started.
    pub actions: Vec<String>,
}

impl Job {
    pub fn needs(&mut self, actions: Vec<String>) {
        for action in actions {
            if !self.actions.contains(&action) {
                self.actions.push(action);
            }
        }
    }

    /// Seconds of work so far, or in total once settled.
    pub fn secs(&self) -> Option<u64> {
        let started = self.started?;
        Some(self.ended.unwrap_or_else(Instant::now).saturating_duration_since(started).as_secs())
    }
}

/// What the check of a finished job came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Merged { branch: String },
    /// No change to merge.
    Nothing,
    /// The verification command failed.
    Red { command: String, output: String },
    /// Not merged, for a reason that is not the agent's fault.
    Blocked { reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEvent {
    Starting,
    Began,
    TurnDone,
    CheckBegan,
    Checked(Outcome),
    /// The user asked for the merge.
    MergeAsked,
    /// A new message was sent to the settled agent.
    Reopened,
    Stop,
    /// `quoted`: see [`JobState::Failed`].
    Lost { reason: String, quoted: bool },
}

/// What the caller must do next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobEffect {
    None,
    /// Send the errors of the check back to the agent.
    Fix { text: String },
    /// The job is over: tell the user, start what waited.
    Settled,
}

/// One transition: the next state, and what it asks for.
pub fn step(state: &JobState, event: JobEvent, isolated: bool, retried: bool) -> (JobState, JobEffect) {
    use JobEffect as E;
    use JobEvent as V;
    use JobState as S;
    let checking = S::Checking { running: false };
    match (state, event) {
        (S::Queued, V::Starting) => (S::Starting, E::None),
        (S::Queued | S::Starting, V::Began) => (S::Running, E::None),
        (S::Running, V::TurnDone) if isolated => (checking, E::None),
        (S::Running, V::TurnDone) => (S::Done, E::Settled),
        (S::Checking { running: false }, V::CheckBegan) => (S::Checking { running: true }, E::None),
        (S::Checking { .. }, V::Checked(outcome)) => match outcome {
            Outcome::Merged { branch } => (S::Merged { branch }, E::Settled),
            Outcome::Nothing => (S::Done, E::Settled),
            Outcome::Blocked { reason } => (S::ToMerge { reason }, E::Settled),
            Outcome::Red { command, output } if !retried => {
                (S::Running, E::Fix { text: crate::verify::failure_prefill(&command, &output) })
            }
            Outcome::Red { command, .. } => (S::Failed { reason: format!("« {command} » échoue encore"), quoted: false }, E::Settled),
        },
        (s, V::MergeAsked) if s.mergeable() && isolated => (checking, E::None),
        (s, V::Reopened) if s.settled() => (S::Running, E::None),
        (s, V::Stop) if !s.settled() => (S::Stopped, E::Settled),
        (S::Starting | S::Running, V::Lost { reason, quoted }) => (S::Failed { reason, quoted }, E::Settled),
        (s, _) => (s.clone(), E::None),
    }
}

/// A queued job that may start now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// In a new agent.
    Fresh(JobId),
    /// In the agent of the job it waited for, which already knows the context.
    Continue { id: JobId, pane: usize },
}

#[derive(Debug, Default)]
pub struct Board {
    jobs: Vec<Job>,
    next: JobId,
    /// Messages waiting for a busy agent, by pane.
    inbox: HashMap<usize, VecDeque<String>>,
}

impl Board {
    pub fn add(&mut self, brief: Brief, after: Option<JobId>) -> JobId {
        self.next += 1;
        let after = after.filter(|a| self.get(*a).is_some());
        self.jobs.push(Job {
            id: self.next,
            brief,
            after,
            pane: None,
            worktree: None,
            session: None,
            on: None,
            forced: false,
            state: JobState::Queued,
            retried: false,
            started: None,
            ended: None,
            result: None,
            actions: Vec::new(),
        });
        self.next
    }

    pub fn get(&self, id: JobId) -> Option<&Job> {
        self.jobs.iter().find(|j| j.id == id)
    }

    pub fn get_mut(&mut self, id: JobId) -> Option<&mut Job> {
        self.jobs.iter_mut().find(|j| j.id == id)
    }

    pub fn jobs(&self) -> &[Job] {
        &self.jobs
    }

    /// The latest job of the agent in `pane`.
    pub fn on_pane(&self, pane: usize) -> Option<&Job> {
        self.jobs.iter().rev().find(|j| j.pane == Some(pane))
    }

    pub fn active(&self) -> usize {
        self.jobs.iter().filter(|j| j.state.active()).count()
    }

    /// Everything not over yet, for the live lists.
    pub fn open(&self) -> impl Iterator<Item = &Job> {
        self.jobs.iter().filter(|j| !j.state.settled())
    }

    /// Titles of the jobs without a live agent yet.
    pub fn waiting(&self) -> Vec<String> {
        self.jobs.iter().filter(|j| matches!(j.state, JobState::Queued | JobState::Starting)).map(|j| j.brief.title.clone()).collect()
    }

    pub fn apply(&mut self, id: JobId, event: JobEvent) -> JobEffect {
        let Some(job) = self.get_mut(id) else { return JobEffect::None };
        let (next, effect) = step(&job.state, event, job.brief.isolated, job.retried);
        if matches!(effect, JobEffect::Fix { .. }) {
            job.retried = true;
        }
        if next.active() && !job.state.active() {
            job.started.get_or_insert_with(Instant::now);
            job.ended = None;
            // A new round of work deserves its own second chance.
            if job.state.settled() && next == JobState::Running {
                job.retried = false;
                // Told when it settled.
                job.actions.clear();
            }
        }
        if next.settled() && !job.state.settled() {
            job.ended = Some(Instant::now());
        }
        job.state = next;
        effect
    }

    /// Queued jobs whose dependency failed or was stopped: they cannot run.
    pub fn orphans(&self) -> Vec<JobId> {
        self.jobs
            .iter()
            .filter(|j| j.state == JobState::Queued)
            .filter(|j| {
                j.after.and_then(|a| self.get(a)).is_some_and(|a| a.state.settled() && !a.state.succeeded())
            })
            .map(|j| j.id)
            .collect()
    }

    /// The next queued job that may start, oldest first. One at a time: starting it changes
    /// what the others may do.
    pub fn next_start(&self) -> Option<Start> {
        if self.active() >= MAX_ACTIVE {
            return None;
        }
        self.jobs.iter().filter(|j| j.state == JobState::Queued).find_map(|j| {
            let before = j.after.and_then(|a| self.get(a));
            if before.is_some_and(|b| !b.state.succeeded()) {
                return None;
            }
            // Same project: the agent that did the first part goes on.
            if let Some(b) = before
                && j.brief.continues(&b.brief)
                && let Some(pane) = b.pane
            {
                let latest = self.on_pane(pane)?;
                return latest.state.settled().then_some(Start::Continue { id: j.id, pane });
            }
            (!self.folder_taken(j)).then_some(Start::Fresh(j.id))
        })
    }

    /// Agents share the project folder, but it is on one branch at a time: `job` waits before
    /// moving it under others. Those that take the branch as it is go first.
    fn folder_taken(&self, job: &Job) -> bool {
        let Some(branch) = job.brief.branch.as_ref().filter(|_| !job.brief.isolated) else { return false };
        self.jobs.iter().filter(|o| o.id != job.id && !o.brief.isolated && o.brief.project == job.brief.project).any(|o| {
            let first = o.state == JobState::Queued && o.brief.branch.is_none() && o.after.is_none();
            first || (o.state.active() && o.brief.branch.as_ref() != Some(branch))
        })
    }

    /// The prompt of a job, with what the job it waited for (in another project) came to.
    pub fn prompt(&self, id: JobId) -> String {
        let Some(job) = self.get(id) else { return String::new() };
        match job.after.and_then(|a| self.get(a)) {
            Some(b) if b.brief.project != job.brief.project => match &b.result {
                Some(r) => format!("{}\n\nJust done in {} ({}): {r}", job.brief.prompt, b.brief.project_name, b.brief.title),
                None => job.brief.prompt.clone(),
            },
            _ => job.brief.prompt.clone(),
        }
    }

    /// Jobs whose check may begin now.
    pub fn next_checks(&self) -> Vec<JobId> {
        let mut busy: Vec<&Path> = Vec::new();
        for j in &self.jobs {
            if j.state == (JobState::Checking { running: true }) {
                busy.push(&j.brief.project);
            }
        }
        let mut out = Vec::new();
        for j in &self.jobs {
            if busy.len() >= MAX_CHECKS {
                break;
            }
            if j.state == (JobState::Checking { running: false }) && !busy.contains(&j.brief.project.as_path()) {
                busy.push(&j.brief.project);
                out.push(j.id);
            }
        }
        out
    }

    /// The agent of `pane` is gone or belongs to the user again.
    pub fn release(&mut self, pane: usize) {
        self.inbox.remove(&pane);
        for j in self.jobs.iter_mut().filter(|j| j.pane == Some(pane)) {
            j.pane = None;
            if j.state.active() {
                j.state = JobState::Stopped;
                j.ended = Some(Instant::now());
            }
        }
    }

    pub fn queue_message(&mut self, pane: usize, text: String) {
        self.inbox.entry(pane).or_default().push_back(text);
    }

    /// Everything that waited for the agent of `pane`, as one message.
    pub fn take_messages(&mut self, pane: usize) -> Option<String> {
        let texts: Vec<String> = self.inbox.remove(&pane)?.into();
        (!texts.is_empty()).then(|| texts.join("\n\n"))
    }
}

/// Spoken (and written) when a job is over, what the user must do first.
pub fn settled_briefing(job: &Job) -> String {
    crate::master::with_actions(&job.actions, &outcome_briefing(job))
}

fn outcome_briefing(job: &Job) -> String {
    let title = &job.brief.title;
    let project = &job.brief.project_name;
    let result = job.result.as_deref().map(|r| r.trim().trim_end_matches('.').to_string()).filter(|r| !r.is_empty());
    let told = |head: String| match &result {
        Some(r) => tr!("{head} : {r}.", "{head}: {r}."),
        None => format!("{head}."),
    };
    match &job.state {
        JobState::Merged { branch } => told(tr!("{title}, sur {project}, est vérifié et fusionné dans {branch}", "{title}, on {project}, is verified and merged into {branch}")),
        JobState::Done => told(tr!("{title}, sur {project}, est terminé", "{title}, on {project}, is done")),
        JobState::ToMerge { reason } => tr!(
            "{} Je n'ai pas fusionné : {}.",
            "{} I did not merge it: {}.",
            told(tr!("{title}, sur {project}, est terminé", "{title}, on {project}, is done")),
            relocalize(reason)
        ),
        JobState::Failed { reason, quoted } => {
            tr!("{title}, sur {project}, n'a pas abouti : {}.", "{title}, on {project}, failed: {}.", failure(reason, *quoted))
        }
        JobState::Stopped => tr!("{title} est arrêté.", "{title} is stopped."),
        other => tr!("{title} : {}.", "{title}: {}.", other.label()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use JobEvent as V;
    use JobState as S;

    fn brief(project: &str, title: &str) -> Brief {
        Brief {
            kind: AgentKind::Claude,
            project: PathBuf::from(format!("/p/{project}")),
            project_name: project.into(),
            title: title.into(),
            size: Size::Medium,
            prompt: format!("Do {title}"),
            isolated: true,
            branch: None,
            create_branch: false,
            model: None,
            effort: None,
        }
    }

    fn run(board: &mut Board, id: JobId, pane: usize) {
        board.apply(id, V::Starting);
        board.get_mut(id).unwrap().pane = Some(pane);
        board.apply(id, V::Began);
    }

    fn finish(board: &mut Board, id: JobId, outcome: Outcome) -> JobEffect {
        board.apply(id, V::TurnDone);
        board.apply(id, V::CheckBegan);
        board.apply(id, V::Checked(outcome))
    }

    fn merged() -> Outcome {
        Outcome::Merged { branch: "main".into() }
    }

    #[test]
    fn a_job_goes_from_the_queue_to_the_merge() {
        let mut b = Board::default();
        let id = b.add(brief("a", "Mode sombre"), None);
        assert_eq!(b.next_start(), Some(Start::Fresh(id)));
        run(&mut b, id, 1);
        assert_eq!(b.get(id).unwrap().state, S::Running);
        assert_eq!(b.apply(id, V::TurnDone), JobEffect::None);
        assert_eq!(b.next_checks(), vec![id]);
        b.apply(id, V::CheckBegan);
        assert!(b.next_checks().is_empty());
        assert_eq!(b.apply(id, V::Checked(merged())), JobEffect::Settled);
        assert_eq!(b.get(id).unwrap().state, S::Merged { branch: "main".into() });
        assert!(b.get(id).unwrap().secs().is_some());
    }

    #[test]
    fn a_red_check_goes_back_to_the_agent_once() {
        let mut b = Board::default();
        let id = b.add(brief("a", "x"), None);
        run(&mut b, id, 0);
        let red = || Outcome::Red { command: "cargo test".into(), output: "boom".into() };
        let JobEffect::Fix { text } = finish(&mut b, id, red()) else { panic!("expected a fix") };
        assert!(text.contains("cargo test") && text.contains("boom"));
        assert_eq!(b.get(id).unwrap().state, S::Running);
        assert_eq!(finish(&mut b, id, red()), JobEffect::Settled);
        assert!(matches!(b.get(id).unwrap().state, S::Failed { .. }));
        // The user writes to the agent: a new round, with its own second chance.
        b.apply(id, V::Reopened);
        assert!(matches!(finish(&mut b, id, red()), JobEffect::Fix { .. }));
    }

    #[test]
    fn what_blocks_a_merge_waits_for_the_user() {
        let mut b = Board::default();
        let id = b.add(brief("a", "x"), None);
        run(&mut b, id, 0);
        assert_eq!(finish(&mut b, id, Outcome::Blocked { reason: "conflit".into() }), JobEffect::Settled);
        assert!(b.get(id).unwrap().state.mergeable());
        b.apply(id, V::MergeAsked);
        assert_eq!(b.next_checks(), vec![id]);
        // A merged job has nothing left to merge.
        b.apply(id, V::CheckBegan);
        b.apply(id, V::Checked(merged()));
        assert_eq!(b.apply(id, V::MergeAsked), JobEffect::None);
        assert!(matches!(b.get(id).unwrap().state, S::Merged { .. }));
    }

    #[test]
    fn agents_share_the_folder_but_not_across_branches() {
        let mut b = Board::default();
        let on = |t: &str, branch: Option<&str>| Brief { isolated: false, branch: branch.map(Into::into), ..brief("a", t) };
        let dev = b.add(on("dev", Some("dev")), None);
        let one = b.add(on("un", None), None);
        let two = b.add(on("deux", None), None);
        assert_eq!(b.next_start(), Some(Start::Fresh(one)), "the current branch goes first");
        run(&mut b, one, 0);
        assert_eq!(b.next_start(), Some(Start::Fresh(two)), "both work in the folder");
        run(&mut b, two, 1);
        assert_eq!(b.next_start(), None, "the branch does not change under them");
        // Nothing to check nor merge: the work is already there.
        assert_eq!(b.apply(one, V::TurnDone), JobEffect::Settled);
        assert_eq!(b.get(one).unwrap().state, S::Done);
        b.apply(two, V::TurnDone);
        assert_eq!(b.next_start(), Some(Start::Fresh(dev)));
        run(&mut b, dev, 2);
        let same = b.add(on("dev aussi", Some("dev")), None);
        let main = b.add(on("main", Some("main")), None);
        assert_eq!(b.next_start(), Some(Start::Fresh(same)));
        run(&mut b, same, 3);
        assert_eq!(b.next_start(), None);
        b.apply(dev, V::TurnDone);
        b.apply(same, V::TurnDone);
        assert_eq!(b.next_start(), Some(Start::Fresh(main)));
    }

    #[test]
    fn a_follow_up_on_another_model_gets_its_own_agent() {
        let mut b = Board::default();
        let one = b.add(brief("a", "Export"), None);
        let two = b.add(Brief { model: Some("claude-opus-5-6".into()), ..brief("a", "Relecture") }, Some(one));
        run(&mut b, one, 0);
        finish(&mut b, one, merged());
        assert_eq!(b.next_start(), Some(Start::Fresh(two)));
    }

    #[test]
    fn a_follow_up_in_the_same_project_keeps_the_agent() {
        let mut b = Board::default();
        let one = b.add(brief("a", "Mode sombre"), None);
        let two = b.add(brief("a", "Tests"), Some(one));
        run(&mut b, one, 3);
        assert_eq!(b.next_start(), None);
        finish(&mut b, one, merged());
        assert_eq!(b.next_start(), Some(Start::Continue { id: two, pane: 3 }));
        b.get_mut(two).unwrap().pane = Some(3);
        b.apply(two, V::Began);
        assert_eq!(b.on_pane(3).unwrap().id, two);
        // The agent is closed meanwhile: a third part would need a new one.
        let three = b.add(brief("a", "Doc"), Some(two));
        finish(&mut b, two, merged());
        b.release(3);
        assert_eq!(b.next_start(), Some(Start::Fresh(three)));
    }

    #[test]
    fn a_follow_up_elsewhere_gets_the_result() {
        let mut b = Board::default();
        let one = b.add(brief("a", "Export"), None);
        let two = b.add(brief("b", "Annonce"), Some(one));
        run(&mut b, one, 0);
        b.get_mut(one).unwrap().result = Some("Export CSV ajouté.".into());
        finish(&mut b, one, merged());
        assert_eq!(b.next_start(), Some(Start::Fresh(two)));
        assert!(b.prompt(two).ends_with("Just done in a (Export): Export CSV ajouté."));
        assert_eq!(b.prompt(one), "Do Export");
    }

    #[test]
    fn what_waited_for_a_failure_is_an_orphan() {
        let mut b = Board::default();
        let one = b.add(brief("a", "x"), None);
        let two = b.add(brief("a", "y"), Some(one));
        run(&mut b, one, 0);
        assert!(b.orphans().is_empty());
        assert_eq!(b.apply(one, V::Stop), JobEffect::Settled);
        assert_eq!(b.orphans(), vec![two]);
        assert_eq!(b.next_start(), None);
        b.apply(two, V::Stop);
        assert!(b.orphans().is_empty());
        // The turn the stop cut short reports its end: nothing starts again.
        assert_eq!(b.apply(one, V::TurnDone), JobEffect::None);
        assert_eq!(b.get(one).unwrap().state, S::Stopped);
    }

    #[test]
    fn at_most_eight_agents_work_at_once() {
        let mut b = Board::default();
        let ids: Vec<JobId> = (0..10).map(|i| b.add(brief(&format!("p{i}"), "x"), None)).collect();
        for (pane, id) in ids.iter().take(MAX_ACTIVE).enumerate() {
            assert!(b.next_start().is_some());
            run(&mut b, *id, pane);
        }
        assert_eq!(b.next_start(), None);
        assert_eq!(b.waiting().len(), 2);
        finish(&mut b, ids[0], merged());
        assert_eq!(b.next_start(), Some(Start::Fresh(ids[8])));
    }

    #[test]
    fn checks_run_one_per_project_and_two_in_all() {
        let mut b = Board::default();
        let ids: Vec<JobId> =
            [("a", "1"), ("a", "2"), ("b", "3"), ("c", "4")].iter().map(|(p, t)| b.add(brief(p, t), None)).collect();
        for (pane, id) in ids.iter().enumerate() {
            run(&mut b, *id, pane);
            b.apply(*id, V::TurnDone);
        }
        assert_eq!(b.next_checks(), vec![ids[0], ids[2]]);
        b.apply(ids[0], V::CheckBegan);
        b.apply(ids[2], V::CheckBegan);
        assert!(b.next_checks().is_empty());
        b.apply(ids[2], V::Checked(merged()));
        assert_eq!(b.next_checks(), vec![ids[3]], "project a is still being checked");
    }

    #[test]
    fn messages_wait_for_the_agent_and_go_together() {
        let mut b = Board::default();
        b.queue_message(2, "un".into());
        b.queue_message(2, "deux".into());
        assert_eq!(b.take_messages(2).as_deref(), Some("un\n\ndeux"));
        assert_eq!(b.take_messages(2), None);
    }

    #[test]
    fn a_failure_is_translated_unless_the_agent_wrote_it() {
        let ours = crate::session::readable_error("agent exited with code 1");
        let failed = |reason: &str, quoted| S::Failed { reason: reason.into(), quoted }.label();
        crate::i18n::set_language(crate::i18n::Language::En);
        assert_eq!(failed(&ours, false), "failed, The agent stopped (code 1). Send your message again to restart it.");
        assert_eq!(failed("« npm test » échoue encore", false), "failed, “npm test” still fails");
        assert_eq!(failed("conflit dans app.rs", true), "failed, conflit dans app.rs");
    }

    #[test]
    fn briefings_say_what_became_of_the_work() {
        let mut b = Board::default();
        let id = b.add(brief("nourino", "Bug connexion"), None);
        let mut job = b.get_mut(id).unwrap().clone();
        job.result = Some("Session expirée corrigée.".into());
        job.state = S::Merged { branch: "main".into() };
        assert_eq!(
            settled_briefing(&job),
            "Bug connexion, sur nourino, est vérifié et fusionné dans main : Session expirée corrigée."
        );
        job.state = S::ToMerge { reason: "conflit dans app.rs".into() };
        assert!(settled_briefing(&job).ends_with("Je n'ai pas fusionné : conflit dans app.rs."));
        job.state = S::Failed { reason: "« npm test » échoue encore".into(), quoted: false };
        assert!(settled_briefing(&job).contains("n'a pas abouti"));
        // Whatever became of the work, the user hears what is left to them.
        job.needs(vec!["Connecte-toi à npm.".into()]);
        job.needs(vec!["Connecte-toi à npm.".into()]);
        for state in [S::Done, S::Merged { branch: "main".into() }, job.state.clone()] {
            job.state = state;
            assert!(settled_briefing(&job).starts_with("À faire de ton côté : Connecte-toi à npm.\n\nBug connexion"));
        }
    }
}
