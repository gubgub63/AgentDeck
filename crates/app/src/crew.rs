//! The Master's crew as data: who is there, what each agent is doing right now, and what it did
//! so far. Pure derivation from panes and jobs; `crew_view` draws it.

use crate::i18n::t;
use std::collections::HashSet;

use agentdeck_core::AgentKind;
use gpui_kit::{App, Hsla};

use crate::activity::{self, Phase};
use crate::attention::AttentionState;
use crate::avatar::{self, AvatarKind};
use crate::master;
use crate::master_jobs::{Job, JobId, JobState};
use crate::messages::{tool_icon, tool_target, tool_verb};
use crate::session::{one_line, ApprovalState, Item, SubagentStatus, ToolState};
use crate::theme;
use crate::working::phase_color;
use crate::workspace::Workspace;

/// Agents drawn on the stage at once.
pub const STAGE_MAX: usize = 8;
/// Steps kept in the ribbon of an agent.
pub const RIBBON: usize = 48;
/// Steps listed in the progress of an agent.
pub const STEPS: usize = 40;

/// Identity of a member, stable while it is on screen.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Who {
    Job(JobId),
    Pane(usize),
    /// Not an agent yet: a project of the welcome page.
    Project(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mood {
    Queued,
    Starting,
    Live(Phase),
    /// Its work is being verified.
    Checking,
    /// Needs the user's yes.
    Waiting,
    /// Good work the user has to merge.
    Review,
    Done,
    Failed,
    Stopped,
    /// Open, with nothing to do.
    Idle,
}

impl Mood {
    /// Something is moving: the stage animates.
    pub fn live(self) -> bool {
        matches!(self, Mood::Starting | Mood::Live(_) | Mood::Checking | Mood::Waiting)
    }

    /// The user has something to do about it.
    pub fn calls(self) -> bool {
        matches!(self, Mood::Waiting | Mood::Review | Mood::Failed)
    }

    /// Phase whose face and motif it borrows.
    pub fn phase(self) -> Option<Phase> {
        match self {
            Mood::Live(p) => Some(p),
            Mood::Starting => Some(Phase::Thinking),
            Mood::Checking => Some(Phase::Running),
            Mood::Waiting | Mood::Review => Some(Phase::Waiting),
            Mood::Done => Some(Phase::Done),
            Mood::Failed => Some(Phase::Error),
            Mood::Queued | Mood::Stopped | Mood::Idle => None,
        }
    }

    pub fn color(self) -> Hsla {
        match self {
            Mood::Checking => theme::amber(),
            Mood::Queued | Mood::Stopped | Mood::Idle => theme::text_faint(),
            other => other.phase().map(phase_color).unwrap_or_else(theme::text_faint),
        }
    }

    /// One or two words, for the stage.
    pub fn short(self) -> &'static str {
        match self {
            Mood::Queued => t("En file", "Queued"),
            Mood::Starting => t("Démarre", "Starting"),
            Mood::Live(Phase::Thinking) => t("Réfléchit", "Thinking"),
            Mood::Live(Phase::Reading) => t("Lit", "Reading"),
            Mood::Live(Phase::Coding) => t("Code", "Coding"),
            Mood::Live(Phase::Writing) => t("Écrit", "Writing"),
            Mood::Live(_) => t("Exécute", "Running"),
            Mood::Checking => t("Vérifie", "Verifying"),
            Mood::Waiting => t("À valider", "To approve"),
            Mood::Review => t("À fusionner", "To merge"),
            Mood::Done => t("Terminé", "Done"),
            Mood::Failed => t("Échec", "Failed"),
            Mood::Stopped => t("Arrêté", "Stopped"),
            Mood::Idle => t("Disponible", "Available"),
        }
    }

    /// Order in the list: what needs the user, what moves, the rest.
    fn rank(self) -> u8 {
        match self {
            Mood::Waiting => 0,
            Mood::Failed | Mood::Review => 1,
            Mood::Starting | Mood::Live(_) | Mood::Checking => 2,
            Mood::Queued => 3,
            Mood::Done => 4,
            Mood::Stopped | Mood::Idle => 5,
        }
    }
}

/// Where a member stands, from its job, its chat and what the chat is doing.
pub fn mood(job: Option<&JobState>, state: AttentionState, phase: Option<Phase>) -> Mood {
    if state == AttentionState::NeedsApproval {
        return Mood::Waiting;
    }
    match job {
        Some(JobState::Queued) => return Mood::Queued,
        Some(JobState::Starting) => return Mood::Starting,
        Some(JobState::Checking { .. }) => return Mood::Checking,
        _ => {}
    }
    // Working again, even after its job was over.
    if let Some(p) = phase.filter(|p| p.is_live()) {
        return Mood::Live(p);
    }
    match job {
        Some(JobState::Running) => Mood::Live(Phase::Thinking),
        Some(JobState::ToMerge { .. }) => Mood::Review,
        Some(JobState::Failed { .. }) => Mood::Failed,
        Some(JobState::Stopped) => Mood::Stopped,
        Some(_) => Mood::Done,
        None => match state {
            AttentionState::Working => Mood::Live(Phase::Thinking),
            AttentionState::Error => Mood::Failed,
            AttentionState::DoneUnread => Mood::Done,
            _ => Mood::Idle,
        },
    }
}

/// What an agent did so far, counted in its transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Work {
    /// Its latest steps, oldest first.
    pub ribbon: Vec<Phase>,
    pub files: usize,
    pub added: u32,
    pub removed: u32,
    pub commands: usize,
}

pub fn work(items: &[Item]) -> Work {
    let mut out = Work::default();
    let mut files = HashSet::new();
    for item in items {
        match item {
            Item::Tool { name, summary, delta, .. } => {
                let phase = activity::tool_phase(name);
                out.ribbon.push(phase);
                if phase == Phase::Coding {
                    files.insert(summary.as_str());
                }
                if tool_icon(name) == "terminal" {
                    out.commands += 1;
                }
                if let Some((added, removed)) = delta {
                    out.added += added;
                    out.removed += removed;
                }
            }
            Item::Assistant(_) => out.ribbon.push(Phase::Writing),
            _ => {}
        }
    }
    let extra = out.ribbon.len().saturating_sub(RIBBON);
    out.ribbon.drain(..extra);
    out.files = files.len();
    out
}

/// One thing an agent did or is doing, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub icon: &'static str,
    pub text: String,
    pub delta: Option<(u32, u32)>,
    pub running: bool,
    pub failed: bool,
}

/// The latest steps of an agent, newest first.
pub fn steps(items: &[Item]) -> Vec<Step> {
    let step = |icon, text: &str| Step { icon, text: one_line(text, 160), delta: None, running: false, failed: false };
    items
        .iter()
        .rev()
        .filter_map(|item| match item {
            Item::Tool { name, summary, state, delta, .. } => {
                let (icon, running) = (tool_icon(name), *state == ToolState::Running);
                let verb = tool_verb(icon, running).unwrap_or(name);
                let text = format!("{verb} {}", tool_target(icon, summary));
                Some(Step { delta: *delta, running, failed: *state == ToolState::Failed, ..step(icon, &text) })
            }
            Item::Assistant(text) if !text.trim().is_empty() => Some(step("message-square", text)),
            Item::Approval { tool, description, state: ApprovalState::Pending, .. } => {
                Some(Step { running: true, ..step("shield-alert", &tr!("Demande {tool} : {description}", "Wants {tool}: {description}")) })
            }
            Item::Error(text) => Some(Step { failed: true, ..step("circle-alert", text) }),
            _ => None,
        })
        .take(STEPS)
        .collect()
}

/// Steps of a delegated job and how many are behind it: `(labels, done)`.
pub fn track(job: &Job) -> (&'static [&'static str], usize) {
    const ISOLATED: &[&str] = &["Lancé", "Travail", "Vérifié", "Fusionné"];
    const DIRECT: &[&str] = &["Lancé", "Travail", "Livré"];
    const ISOLATED_EN: &[&str] = &["Launched", "Work", "Verified", "Merged"];
    const DIRECT_EN: &[&str] = &["Launched", "Work", "Delivered"];
    let steps = match (job.brief.isolated, crate::i18n::is_en()) {
        (true, false) => ISOLATED,
        (false, false) => DIRECT,
        (true, true) => ISOLATED_EN,
        (false, true) => DIRECT_EN,
    };
    let done = match &job.state {
        JobState::Queued => 0,
        JobState::Starting | JobState::Running => 1,
        JobState::Checking { .. } => 2,
        JobState::ToMerge { .. } => 3,
        JobState::Merged { .. } | JobState::Done => steps.len(),
        // How far it got: started or not.
        JobState::Failed { .. } | JobState::Stopped => usize::from(job.started.is_some()),
    };
    (steps, done.min(steps.len()))
}

#[derive(Debug, Clone)]
pub struct Member {
    pub who: Who,
    pub pane: Option<usize>,
    pub cat: AvatarKind,
    pub agent: AgentKind,
    pub title: String,
    /// Project, branch, model.
    pub place: String,
    pub mood: Mood,
    /// What it is doing, in words.
    pub label: String,
    /// Command, pattern or tool behind the label.
    pub detail: Option<String>,
    /// Its own summary, once it has one.
    pub result: Option<String>,
    pub secs: Option<u64>,
    pub subagents: usize,
    pub work: Work,
    pub track: Option<(&'static [&'static str], usize)>,
    /// "Fusionner" or "Revérifier".
    pub merge: Option<&'static str>,
}

/// Order of the cards. The stage keeps the order of arrival, so nobody jumps around there.
pub fn ranked(members: &[Member]) -> Vec<&Member> {
    let mut out: Vec<&Member> = members.iter().collect();
    out.sort_by_key(|m| m.mood.rank());
    out
}

/// Who is on the stage when there are more than fit: the ones that matter, in stage order.
pub fn on_stage(members: &[Member]) -> Vec<Member> {
    let keep: HashSet<&Who> = ranked(members).into_iter().take(STAGE_MAX).map(|m| &m.who).collect();
    members.iter().filter(|m| keep.contains(&m.who)).cloned().collect()
}

fn cat_of_project(path: &std::path::Path, name: &str) -> AvatarKind {
    avatar::avatar_for_key(&avatar::project_avatar_key(&path.to_string_lossy(), name))
}

fn member_of_job(job: &Job) -> Member {
    let state = AttentionState::Idle;
    let label = match &job.state {
        JobState::Queued => t("Attend son tour", "Waiting its turn").into(),
        JobState::Starting => t("Prépare son dossier…", "Preparing its folder…").into(),
        other => master::capitalize(&other.label()),
    };
    Member {
        who: Who::Job(job.id),
        pane: job.pane,
        cat: cat_of_project(&job.brief.project, &job.brief.project_name),
        agent: job.brief.kind,
        title: job.brief.title.clone(),
        place: crate::master_panel::job_place(job),
        mood: mood(Some(&job.state), state, None),
        label,
        detail: None,
        result: job.result.clone(),
        secs: job.secs(),
        subagents: 0,
        work: Work::default(),
        track: Some(track(job)),
        merge: crate::master_panel::merge_label(job),
    }
}

impl Workspace {
    /// Every agent the Master can speak of: open chats, and jobs that wait for one.
    pub(crate) fn crew(&self, cx: &App) -> Vec<Member> {
        let board = &self.master.board;
        let mut out = Vec::new();
        for s in self.session_snapshots(cx) {
            let Some(pane) = self.panes.get(s.pane) else { continue };
            let p = pane.read(cx);
            let Some(agent) = p.kind else { continue };
            let now = activity::activity_for(&p.transcript);
            let job = board.on_pane(s.pane);
            let mood = mood(job.map(|j| &j.state), s.state, now.as_ref().map(|a| a.phase));
            let mut m = match job {
                Some(job) => member_of_job(job),
                None => Member {
                    who: Who::Pane(s.pane),
                    pane: Some(s.pane),
                    cat: avatar::avatar_for_key(&s.project_key),
                    agent,
                    title: s.title,
                    place: s.project_name,
                    mood,
                    label: mood.short().into(),
                    detail: None,
                    result: (mood == Mood::Done).then_some(s.snippet).filter(|t| !t.is_empty()),
                    secs: None,
                    subagents: 0,
                    work: Work::default(),
                    track: None,
                    merge: None,
                },
            };
            m.mood = mood;
            if let Some(now) = now.filter(|_| matches!(mood, Mood::Live(_) | Mood::Waiting) || (job.is_none() && mood == Mood::Failed)) {
                m.label = now.label;
                m.detail = now.detail;
            }
            m.subagents = p.transcript.subagents.iter().filter(|s| s.status == SubagentStatus::Running).count();
            m.work = work(&p.transcript.items);
            out.push(m);
        }
        // Not in a chat yet. Those that are over and whose chat is closed stay in the thread only.
        out.extend(board.open().filter(|j| j.pane.is_none_or(|p| self.panes.get(p).is_none_or(|p| p.read(cx).kind.is_none()))).map(member_of_job));
        out
    }

    /// The open projects, as guests of the empty welcome page.
    pub(crate) fn crew_guests(&self) -> Vec<Member> {
        self.projects
            .iter()
            .take(6)
            .map(|e| Member {
                who: Who::Project(e.project.name.clone()),
                pane: None,
                cat: cat_of_project(&e.project.path, &e.project.name),
                agent: AgentKind::Claude,
                title: e.project.name.clone(),
                place: String::new(),
                mood: Mood::Idle,
                label: String::new(),
                detail: None,
                result: None,
                secs: None,
                subagents: 0,
                work: Work::default(),
                track: None,
                merge: None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::ToolState;

    fn tool(name: &str, summary: &str, delta: Option<(u32, u32)>) -> Item {
        Item::Tool { id: "t".into(), name: name.into(), summary: summary.into(), state: ToolState::Ok, output: None, delta }
    }

    #[test]
    fn what_needs_the_user_wins_over_the_rest() {
        let running = JobState::Running;
        assert_eq!(mood(Some(&running), AttentionState::NeedsApproval, Some(Phase::Waiting)), Mood::Waiting);
        assert_eq!(mood(Some(&running), AttentionState::Working, Some(Phase::Coding)), Mood::Live(Phase::Coding));
        assert_eq!(mood(Some(&running), AttentionState::Working, None), Mood::Live(Phase::Thinking));
        // Between the end of the turn and the merge.
        let checking = JobState::Checking { running: true };
        assert_eq!(mood(Some(&checking), AttentionState::DoneUnread, Some(Phase::Done)), Mood::Checking);
        // The user wrote to it again after its job.
        assert_eq!(mood(Some(&JobState::Done), AttentionState::Working, Some(Phase::Reading)), Mood::Live(Phase::Reading));
        assert_eq!(mood(Some(&JobState::Done), AttentionState::Idle, Some(Phase::Done)), Mood::Done);
        assert_eq!(mood(None, AttentionState::Idle, Some(Phase::Done)), Mood::Idle);
        assert!(!Mood::Done.live() && !Mood::Idle.live() && !Mood::Review.live() && Mood::Waiting.live());
    }

    #[test]
    fn work_counts_each_file_once_and_keeps_the_latest_steps() {
        let mut items = vec![
            tool("Read", "src/a.rs", None),
            tool("Edit", "src/a.rs", Some((10, 2))),
            tool("Edit", "src/a.rs", Some((1, 1))),
            tool("Write", "src/b.rs", Some((5, 0))),
            tool("Bash", "cargo test", None),
            Item::Assistant("Fini.".into()),
        ];
        let w = work(&items);
        assert_eq!((w.files, w.added, w.removed, w.commands), (2, 16, 3, 1));
        assert_eq!(w.ribbon.first(), Some(&Phase::Reading));
        assert_eq!(w.ribbon.last(), Some(&Phase::Writing));
        items.extend((0..RIBBON).map(|_| tool("Bash", "ls", None)));
        let w = work(&items);
        assert_eq!(w.ribbon.len(), RIBBON);
        assert!(w.ribbon.iter().all(|p| *p == Phase::Running));
    }

    #[test]
    fn steps_are_told_newest_first() {
        let mut items = vec![
            Item::User("Corrige la connexion".into()),
            tool("Read", "src/a.rs", None),
            tool("Edit", "src/a.rs", Some((10, 2))),
            Item::Assistant("Fini.\nTout passe.".into()),
            Item::Tool { id: "t".into(), name: "Bash".into(), summary: "cargo test".into(), state: ToolState::Running, output: None, delta: None },
        ];
        let told = steps(&items);
        assert_eq!(told.iter().map(|s| s.text.as_str()).collect::<Vec<_>>(), ["Exécute cargo test", "Fini. Tout passe.", "Modifié a.rs", "Lu a.rs"]);
        assert!(told[0].running && !told[1].running);
        assert_eq!(told[2].delta, Some((10, 2)));
        items.extend((0..STEPS).map(|_| tool("Bash", "ls", None)));
        assert_eq!(steps(&items).len(), STEPS);
    }

    #[test]
    fn a_full_stage_keeps_who_matters_in_order() {
        let member = |i: usize, mood| Member {
            who: Who::Pane(i),
            pane: Some(i),
            cat: AvatarKind::Mars,
            agent: AgentKind::Claude,
            title: String::new(),
            place: String::new(),
            mood,
            label: String::new(),
            detail: None,
            result: None,
            secs: None,
            subagents: 0,
            work: Work::default(),
            track: None,
            merge: None,
        };
        let mut all: Vec<Member> = (0..9).map(|i| member(i, Mood::Idle)).collect();
        all.push(member(9, Mood::Waiting));
        let stage = on_stage(&all);
        assert_eq!(stage.len(), STAGE_MAX);
        assert_eq!(stage.last().unwrap().who, Who::Pane(9));
        assert_eq!(ranked(&all)[0].who, Who::Pane(9));
    }
}
