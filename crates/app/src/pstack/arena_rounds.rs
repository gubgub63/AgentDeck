//! The rounds of a live Arena: every candidate finishes, a read-only judge compares them and picks
//! a base, then the base takes the best ideas of the others. Keeping the result stays the user's
//! click. The prompts are in `agentdeck_core::arena`.

use std::time::Duration;

use agentdeck_core::arena::{judge_prompt, Contender, Verdict, Winner};
use agentdeck_core::cli::installed_clis;
use agentdeck_core::{worktree, AgentKind, ApprovalDecision, PermissionLevel};
use gpui_kit::*;

use super::arena_state::ONLY_FINISHER;
use crate::session::Status;
use crate::workspace::Workspace;

/// A step waits this long and is checked again: background subagents may start one more turn,
/// and a warning on stderr looks like a failure for a moment.
const SETTLE: Duration = Duration::from_secs(4);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Round {
    Building,
    /// `kind` judges these candidates; its pane is `ArenaLive::judge` once it started.
    Judging { kind: AgentKind, among: Vec<Winner> },
    Grafting { sent: bool },
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Candidate {
    Busy,
    Ready,
    /// Its session ended without a result.
    Out,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Judge,
    JudgeLost,
    Graft(Winner),
    GraftEnded(Winner),
}

impl Workspace {
    pub(crate) fn is_arena_judge(&self, pane_ix: usize) -> bool {
        self.arena_live.as_ref().is_some_and(|live| live.judge == Some(pane_ix))
    }

    /// The pane still shows the checkout of that candidate.
    fn arena_holds(&self, who: Winner, cx: &App) -> bool {
        let wanted = self.arena_run.as_ref().and_then(|run| run.worktree(who).ok()).map(|w| &w.path);
        let shown = self.panes[who.index()].read(cx).worktree.as_ref().map(|w| &w.path);
        wanted.is_some() && wanted == shown
    }

    fn arena_is_open(&self, ix: usize, cx: &App) -> bool {
        self.arena_run.as_ref().is_some_and(|run| ix < run.candidate_count())
            && Winner::from_index(ix).is_some_and(|who| self.arena_holds(who, cx))
    }

    /// What stands over each chat on screen: a candidate, or nothing. `None` when no candidate is there.
    pub(crate) fn arena_columns(&self, cx: &App) -> Option<Vec<Option<usize>>> {
        let shown = self.layout.leaves().into_iter().map(|ix| Some(ix).filter(|ix| self.arena_is_open(*ix, cx)));
        // Stacked chats have no column of their own: only the candidates are named then.
        let side_by_side = self.layout.columns() == self.layout.count();
        let columns: Vec<_> = shown.filter(|c| side_by_side || c.is_some()).collect();
        columns.iter().any(Option::is_some).then_some(columns)
    }

    /// The user closed the chat of every candidate: the contest is over. What they wrote stays on
    /// disk and the project is told where; only empty copies are removed.
    pub(crate) fn arena_end_if_left(&mut self, cx: &mut Context<Self>) {
        let Some(count) = self.arena_run.as_ref().map(|run| run.candidate_count()) else { return };
        if (0..count).any(|ix| self.arena_is_open(ix, cx)) {
            return;
        }
        self.arena_close_judge(cx);
        self.arena_live = None;
        let Some(run) = self.arena_run.take() else { return };
        let mut kept = Vec::new();
        for wt in &run.worktrees {
            // A copy that cannot be read is not known to be empty.
            if worktree::diff_stat(wt).is_ok_and(|stat| stat.files == 0) {
                #[cfg(windows)]
                {
                    let wt = wt.clone();
                    cx.background_spawn(async move {
                        let _ = worktree::remove(&wt);
                    })
                    .detach();
                }
                #[cfg(not(windows))]
                let _ = worktree::remove(wt);
            } else {
                kept.push(wt.branch.clone());
            }
        }
        if !kept.is_empty() {
            let text = tr!("Arena fermée. Le travail des candidats reste dans leurs copies : {}.", "Arena closed. The work of the candidates stays in their copies: {}.", kept.join(", "));
            self.panes[self.focused].clone().update(cx, |p, cx| p.push_notice(text, cx));
        }
        cx.notify();
    }

    fn arena_candidate(&self, who: Winner, cx: &App) -> Candidate {
        let finished = self.arena_live.as_ref().is_some_and(|live| live.finished[who.index()]);
        let pane = self.panes[who.index()].read(cx);
        let held = self.arena_holds(who, cx);
        let dead = match pane.transcript.status {
            Status::Exited => true,
            Status::Error => !pane.transcript.turn_open,
            _ => false,
        };
        if held && !dead && (pane.has_live_work() || pane.transcript.turn_open || !finished) {
            Candidate::Busy
        } else if finished {
            Candidate::Ready
        } else {
            Candidate::Out
        }
    }

    fn arena_step(&self, cx: &App) -> Option<Step> {
        let (run, live) = (self.arena_run.as_ref()?, self.arena_live.as_ref()?);
        match &live.round {
            Round::Building => {
                let busy = |ix| Winner::from_index(ix).is_some_and(|who| self.arena_candidate(who, cx) == Candidate::Busy);
                (!(0..run.candidate_count()).any(busy)).then_some(Step::Judge)
            }
            Round::Judging { .. } => {
                let judge = &self.panes[live.judge?].read(cx).transcript;
                let lost = match judge.status {
                    Status::Exited | Status::Empty => true,
                    Status::Error => !judge.turn_open,
                    _ => false,
                };
                lost.then_some(Step::JudgeLost)
            }
            Round::Grafting { sent } => {
                let base = live.verdict.as_ref()?.base;
                if self.arena_candidate(base, cx) == Candidate::Busy {
                    return None;
                }
                Some(if *sent { Step::GraftEnded(base) } else { Step::Graft(base) })
            }
            Round::Done => None,
        }
    }

    /// Called whenever a pane changes: takes the next step once things have settled.
    pub(crate) fn arena_advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.arena_live.as_ref().is_none_or(|live| live.task.is_some()) || self.arena_step(cx).is_none() {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            this.update_in(cx, |ws, window, cx| {
                let step = ws.arena_step(cx);
                let Some(live) = ws.arena_live.as_mut() else { return };
                live.task = None;
                match step {
                    Some(Step::Judge) => ws.arena_judge(window, cx),
                    Some(Step::JudgeLost) => ws.arena_judge_lost(window, cx),
                    Some(Step::Graft(base)) => ws.arena_graft(base, cx),
                    Some(Step::GraftEnded(base)) => ws.arena_graft_ended(base, cx),
                    None => {}
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(live) = self.arena_live.as_mut() {
            live.task = Some(task);
        }
    }

    fn arena_judge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.arena_run.as_ref() else { return };
        let (ready, out): (Vec<Winner>, Vec<Winner>) = (0..run.candidate_count())
            .filter_map(Winner::from_index)
            .partition(|who| self.arena_candidate(*who, cx) == Candidate::Ready);
        // Another vendor judges when there is one, so that no agent marks its own family.
        let own = run.slots[0].kind;
        let kind = installed_clis().into_iter().find(|k| run.slots.iter().all(|s| s.kind != *k)).unwrap_or(own);
        let Some(live) = self.arena_live.as_mut() else { return };
        if !out.is_empty() {
            let names: Vec<&str> = out.iter().map(|w| w.label()).collect();
            live.notice = Some(format!("Sans résultat : {}", names.join(", ")));
        }
        if ready.len() < 2 {
            live.verdict = ready.first().map(|base| Verdict {
                base: *base,
                why: ONLY_FINISHER.into(),
                grafts: Vec::new(),
            });
            live.round = Round::Done;
            return;
        }
        self.arena_call_judge(kind, ready, window, cx);
    }

    fn arena_call_judge(&mut self, kind: AgentKind, among: Vec<Winner>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.arena_run.clone() else { return };
        let contenders: Vec<Contender> = among
            .iter()
            .filter_map(|who| {
                let note = self.panes[who.index()].read(cx).last_assistant_text().filter(|_| self.arena_holds(*who, cx));
                Some(Contender { who: *who, worktree: run.worktree(*who).ok()?.clone(), note: note.unwrap_or_default() })
            })
            .collect();
        // Its folder is one of the copies: whatever it does there never touches the project.
        let folder = contenders[0].worktree.clone();
        let prompt = cx.background_spawn(async move { judge_prompt(&run.prompt, &contenders) });
        let task = cx.spawn_in(window, async move |this, cx| {
            let prompt = prompt.await;
            this.update_in(cx, |ws, window, cx| {
                if let Some(live) = ws.arena_live.as_mut() {
                    live.task = None;
                }
                let project = ws.projects.iter().find(|e| {
                    ws.arena_run.as_ref().is_some_and(|run| agentdeck_core::platform::canonicalize(&e.project.path).is_ok_and(|p| p == run.repo))
                });
                let project = project.map(|e| e.project.clone()).or_else(|| ws.panes[0].read(cx).project.clone());
                let pane_ix = ws.master_free_pane(window, cx);
                let (Some(project), Some(pane_ix)) = (project, pane_ix) else {
                    ws.arena_undecided(cx);
                    return;
                };
                ws.master_release_pane(pane_ix, cx);
                let pane = ws.panes[pane_ix].clone();
                let before = pane.read(cx);
                ws.master.lent.insert(pane_ix, (before.permission, before.effort.clone()));
                if let Some(live) = ws.arena_live.as_mut() {
                    live.judge = Some(pane_ix);
                }
                // The judge works out of sight and must not take the keyboard.
                let focus = window.focused(cx);
                pane.update(cx, |p, cx| {
                    p.permission = PermissionLevel::Ask;
                    p.solo = true;
                    p.begin_with(kind, project, None, Some(folder), None, window, cx);
                    p.autosend(prompt, cx);
                });
                if let Some(focus) = focus {
                    window.focus(&focus, cx);
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(live) = self.arena_live.as_mut() {
            live.round = Round::Judging { kind, among };
            live.task = Some(task);
        }
    }

    /// One more try with the agent of the candidates when the other vendor's does not answer.
    fn arena_judge_lost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.arena_close_judge(cx);
        let own = self.arena_run.as_ref().map(|run| run.slots[0].kind);
        match (self.arena_live.as_ref().map(|live| live.round.clone()), own) {
            (Some(Round::Judging { kind, among }), Some(own)) if kind != own => self.arena_call_judge(own, among, window, cx),
            _ => self.arena_undecided(cx),
        }
    }

    fn arena_undecided(&mut self, cx: &mut Context<Self>) {
        if let Some(live) = self.arena_live.as_mut() {
            live.round = Round::Done;
            live.notice = Some("Le juge n'a pas tranché : compare les diffs et choisis.".into());
        }
        cx.notify();
    }

    /// The judge reads, and nothing else. True when `pane_ix` is the judge.
    pub(crate) fn arena_on_approval(&mut self, pane_ix: usize, tool: &str, cx: &mut Context<Self>) -> bool {
        if !self.is_arena_judge(pane_ix) {
            return false;
        }
        let decision = if matches!(tool, "Read" | "Glob" | "Grep") {
            ApprovalDecision::Allow
        } else {
            ApprovalDecision::Deny { message: Some("The judge only reads. Conclude from what you can read.".into()) }
        };
        self.panes[pane_ix].clone().update(cx, |p, cx| {
            if let Some(id) = p.pending_approval() {
                p.approve(id, decision, cx);
            }
        });
        true
    }

    /// True when `pane_ix` is the judge: its turn is no news of a conversation.
    pub(crate) fn arena_on_turn_finished(&mut self, pane_ix: usize, is_error: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let judge = self.is_arena_judge(pane_ix);
        let Some(live) = self.arena_live.as_mut() else { return false };
        if !judge {
            if let Some(finished) = live.finished.get_mut(pane_ix) {
                *finished = !is_error;
            }
            return false;
        }
        if is_error {
            self.arena_judge_lost(window, cx);
            return true;
        }
        let among = match &live.round {
            Round::Judging { among, .. } => among.clone(),
            _ => Vec::new(),
        };
        let verdict = self.panes[pane_ix].read(cx).last_assistant_text().and_then(|t| Verdict::parse(&t, &among));
        self.arena_close_judge(cx);
        match (verdict, self.arena_live.as_mut()) {
            (Some(verdict), Some(live)) => {
                live.round = if verdict.grafts.is_empty() { Round::Done } else { Round::Grafting { sent: false } };
                live.verdict = Some(verdict);
                self.arena_advance(window, cx);
            }
            _ => self.arena_undecided(cx),
        }
        cx.notify();
        true
    }

    fn arena_graft(&mut self, base: Winner, cx: &mut Context<Self>) {
        let held = self.arena_holds(base, cx);
        let (Some(run), Some(live)) = (self.arena_run.as_ref(), self.arena_live.as_mut()) else { return };
        let Some(prompt) = live.verdict.as_ref().map(|v| v.graft_prompt(run)).filter(|_| held) else {
            // The user closed that conversation: its work is kept as it is.
            live.round = Round::Done;
            return;
        };
        live.round = Round::Grafting { sent: true };
        live.finished[base.index()] = false;
        self.panes[base.index()].clone().update(cx, |p, cx| p.autosend(prompt, cx));
    }

    fn arena_graft_ended(&mut self, base: Winner, cx: &mut Context<Self>) {
        let ok = self.arena_candidate(base, cx) == Candidate::Ready;
        let Some(live) = self.arena_live.as_mut() else { return };
        live.round = Round::Done;
        if !ok {
            live.notice = Some(format!("Reprise des idées interrompue : relis le diff de {}.", base.label()));
        }
        self.refresh_arena_stats(cx);
    }

    pub(crate) fn arena_close_judge(&mut self, cx: &mut Context<Self>) {
        if let Some(pane_ix) = self.arena_live.as_mut().and_then(|live| live.judge.take()) {
            self.master_close_agent(pane_ix, cx);
        }
    }
}
