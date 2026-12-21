//! Master page: the conductor's thread, voice loop and settings.
//!
//! Local first: routing, briefings, voice in and voice out never reach a model.
//! Only open requests make one `claude -p` call, on the model the user picked.

use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use agentdeck_core::AgentKind;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc::unbounded_channel;

use crate::attention::AttentionState;
use crate::avatar::{self, AvatarCue, AvatarKind};
use crate::call::{CallInput, CallPhase, CallSession, Speaker, Turn};
use crate::call_audio::CallAudio;
use crate::master_call::{Ask, CallVoice};
use crate::master::{self, AgentLine, CallHandle, CallOutcome, MasterAction, ProjectLine, ProjectPick, Route};
use crate::settings::{self, Interrupt, Settings};
use crate::theme;
use crate::ui::{self, icon};
use crate::voice;
use crate::workspace::Workspace;

/// Projects the Master can see (keeps its context small).
const MAX_PROJECTS: usize = 20;

/// Local question when the Master cannot tell which project a launch targets.
fn project_question(pick: &ProjectPick, lines: &[ProjectLine]) -> String {
    match pick {
        ProjectPick::Ambiguous(ixs) => {
            let names: Vec<&str> = ixs.iter().filter_map(|i| lines.get(*i)).map(|l| l.name.as_str()).collect();
            format!("Sur quel projet : {} ?", names.join(" ou "))
        }
        ProjectPick::Unknown => "Sur quel projet ? Sélectionne-le dans la barre latérale ou dis son nom.".to_string(),
    }
}

/// Animation key of the Master avatar (sidebar row).
pub const AVATAR_KEY: &str = "agentdeck:master";
/// The Master always wears the amber hexagon.
pub const AVATAR_KIND: AvatarKind = AvatarKind::Hexagon;
const SPEECH_POLL_MS: u64 = 120;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MasterStatus {
    #[default]
    Ready,
    Listening,
    Thinking,
    Speaking,
}

impl MasterStatus {
    pub fn label(self) -> &'static str {
        match self {
            MasterStatus::Ready => "Prêt",
            MasterStatus::Listening => "À l'écoute",
            MasterStatus::Thinking => "Réfléchit",
            MasterStatus::Speaking => "Parle",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ProposalState {
    Pending,
    Done { pane: usize },
    Cancelled,
}

/// What an agent-side chip in the feed reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    Launched,
    Sent,
    Finished,
    /// Not emitted: approvals use the card.
    #[allow(dead_code)]
    Waiting,
    CallEnded,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FeedItem {
    User { text: String, spoken: bool },
    /// `tokens == 0`: answered locally.
    Master { text: String, tokens: u64, model: Option<&'static str>, spoken_ms: Option<u64> },
    /// "Message envoyé → agent".
    Sent { pane: usize, title: String },
    /// "Message de agent".
    From { pane: usize, title: String, text: String },
    /// One-line chip: what happened, with the pane to jump to when there is one.
    Event { kind: EventKind, pane: Option<usize>, project: Option<String>, text: String },
    /// `compact`: shown as a one-line chip (voice call) instead of the full card.
    Proposal { action: MasterAction, state: ProposalState, compact: bool },
    Approval { pane: usize, title: String, tool: String, description: String, request_id: String },
    Error(String),
}

/// Where an item lands: the chat feed or the call transcript drawer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sink {
    Feed,
    Transcript,
}

/// During a call the spoken turns go to the transcript; everything actionable stays in the feed.
pub fn sink(in_call: bool, item: &FeedItem) -> Sink {
    match item {
        FeedItem::User { .. } | FeedItem::Master { .. } if in_call => Sink::Transcript,
        _ => Sink::Feed,
    }
}

/// Transcript line of a spoken item.
pub fn turn_of(item: &FeedItem) -> Option<Turn> {
    match item {
        FeedItem::User { text, .. } => Some(Turn { who: Speaker::User, text: text.clone(), interrupted: false }),
        FeedItem::Master { text, .. } => Some(Turn { who: Speaker::Master, text: text.clone(), interrupted: false }),
        _ => None,
    }
}

#[derive(Default)]
pub struct MasterState {
    pub feed: Vec<FeedItem>,
    pub status: MasterStatus,
    /// The voice call, from the start chime to the end chime.
    pub call: Option<CallSession>,
    /// The call's audio engine; none outside a call or when it could not start.
    pub(crate) audio: Option<CallAudio>,
    pub(crate) audio_starting: bool,
    /// Voice and chimes playing through the engine.
    pub(crate) cv: CallVoice,
    /// Calls started so far: stamps `CallSession::generation` so stale tasks of an earlier call drop out.
    pub(crate) call_seq: u64,
    /// The transcript drawer is open during a call unless this is set.
    pub transcript_hidden: bool,
    pub blocked: Option<String>,
    pub popover_open: bool,
    /// Panes the Master launched or messaged: it follows and announces them.
    pub followed: HashSet<usize>,
    /// `(request, your reply, interrupted)` of the last exchange.
    pub(crate) last_exchange: Option<(String, String, bool)>,
    pub(crate) utterance: Option<voice::Utterance>,
    pub(crate) speaking: Option<(usize, Instant)>,
    /// Texts waiting behind the current utterance, with the feed item they belong to.
    queue: VecDeque<(Option<usize>, String)>,
    /// Voice sample from the settings.
    preview: Option<voice::Utterance>,
    pub(crate) scroll: ScrollHandle,
    pub(crate) drawer_scroll: ScrollHandle,
    /// Generation of the model request in flight: a newer one (or a hang-up) drops older replies.
    pub(crate) ask_gen: u64,
    /// The latest model request.
    pub(crate) ask: Option<Ask>,
}

impl MasterState {
    pub fn cue(&self) -> AvatarCue {
        match self.status {
            MasterStatus::Thinking => AvatarCue::Working,
            _ if self.pending_proposal().is_some() => AvatarCue::NeedsApproval,
            _ => AvatarCue::None,
        }
    }

    pub fn pending_proposal(&self) -> Option<usize> {
        self.feed
            .iter()
            .rposition(|i| matches!(i, FeedItem::Proposal { state: ProposalState::Pending, .. }))
    }

    /// A call is up (the end chime does not count).
    pub fn in_call(&self) -> bool {
        self.call.as_ref().is_some_and(|c| c.phase != CallPhase::Ended)
    }

    pub fn call_phase(&self) -> Option<CallPhase> {
        self.call.as_ref().map(|c| c.phase)
    }
}

// ---- workspace glue ---------------------------------------------------------------------

impl Workspace {
    pub fn toggle_master(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.master_open = !self.master_open;
        if self.master_open {
            self.settings_open = false;
            self.mission_control = false;
            self.master_input.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.master.popover_open = false;
        }
        cx.notify();
    }

    /// One line per live session, for routing and the Master context.
    pub fn agent_lines(&self, cx: &App) -> Vec<AgentLine> {
        self.session_snapshots(cx)
            .into_iter()
            .filter_map(|s| {
                let p = self.panes.get(s.pane)?.read(cx);
                let approval_tool = p.transcript.items.iter().rev().find_map(|i| match i {
                    crate::session::Item::Approval {
                        tool,
                        state: crate::session::ApprovalState::Pending,
                        ..
                    } => Some(tool.clone()),
                    _ => None,
                });
                Some(AgentLine {
                    pane: s.pane,
                    kind: p.kind?,
                    project: s.project_name,
                    title: s.title,
                    snippet: s.snippet,
                    state: s.state,
                    isolated: p.worktree.is_some(),
                    approval_tool,
                })
            })
            .collect()
    }

    /// Open projects as the Master names them (`P1`, `P2`... in sidebar order, at most 20),
    /// with their path so branches can be read off the main thread.
    fn project_lines(&self) -> Vec<(ProjectLine, std::path::PathBuf)> {
        self.projects
            .iter()
            .take(MAX_PROJECTS)
            .enumerate()
            .map(|(i, e)| {
                (
                    ProjectLine { key: format!("P{}", i + 1), name: e.project.name.clone(), branch: None },
                    e.project.path.clone(),
                )
            })
            .collect()
    }

    /// Settle the project of a launch proposal. Returns the action to propose, or `None`
    /// (with `reply.say` replaced by a local question) when the project is unclear.
    fn master_resolve_launch(&self, reply: &mut master::MasterReply) -> Option<MasterAction> {
        let action = reply.action.take()?;
        let MasterAction::Launch { kind, project, isolated, title, prompt } = action else { return Some(action) };
        let lines: Vec<ProjectLine> = self.project_lines().into_iter().map(|(l, _)| l).collect();
        match master::resolve_project(project.as_deref(), &lines, self.selected) {
            Ok(ix) => Some(MasterAction::Launch { kind, project: Some(lines[ix].key.clone()), isolated, title, prompt }),
            Err(pick) => {
                reply.say = project_question(&pick, &lines);
                None
            }
        }
    }

    pub(crate) fn master_push(&mut self, item: FeedItem, cx: &mut Context<Self>) -> usize {
        self.master.feed.push(item);
        self.master.scroll.scroll_to_bottom();
        cx.notify();
        self.master.feed.len() - 1
    }

    /// Record a spoken item: in a call it goes to the transcript drawer, else to the feed
    /// (its index is returned).
    fn master_record(&mut self, item: FeedItem, cx: &mut Context<Self>) -> Option<usize> {
        match sink(self.master.in_call(), &item) {
            Sink::Feed => Some(self.master_push(item, cx)),
            Sink::Transcript => {
                if let (Some(call), Some(turn)) = (self.master.call.as_mut(), turn_of(&item)) {
                    if turn.who == Speaker::User {
                        call.partial.clear();
                    }
                    call.transcript.push(turn);
                }
                self.master.drawer_scroll.scroll_to_bottom();
                cx.notify();
                None
            }
        }
    }

    fn master_record_user(&mut self, text: String, spoken: bool, cx: &mut Context<Self>) -> Option<usize> {
        self.master_record(FeedItem::User { text, spoken }, cx)
    }

    pub(crate) fn master_record_reply(&mut self, text: String, tokens: u64, model: Option<&'static str>, cx: &mut Context<Self>) -> Option<usize> {
        self.master_record(FeedItem::Master { text, tokens, model, spoken_ms: None }, cx)
    }

    /// Composer submit (Enter or the send button).
    pub fn master_send_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.master_input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        if self.master.in_call() {
            // A typed message ends the turn in progress; ignored while the Master is busy.
            if self.master.call_phase() != Some(CallPhase::Listening) {
                return;
            }
            self.master_input.update(cx, |s, cx| s.set_value("", window, cx));
            self.master_call_turn(text, window, cx);
            return;
        }
        self.master_input.update(cx, |s, cx| s.set_value("", window, cx));
        self.master_submit(text, false, window, cx);
    }

    pub fn master_submit(&mut self, text: String, spoken: bool, window: &mut Window, cx: &mut Context<Self>) {
        let agents = self.agent_lines(cx);
        let route = master::route(&text, &agents, self.master.pending_proposal().is_some());
        if route == Route::Silence {
            self.master_stop_speaking(cx);
            self.master_resume_listening(window, cx);
            return;
        }
        // A new turn: the previous reply is no longer the one being talked over.
        self.master.cv.forget_said();
        if let Some(ask) = self.master.ask.as_mut() {
            ask.live = false;
        }
        self.master_record_user(text.clone(), spoken, cx);
        let speak = spoken || self.master.in_call();
        match route {
            Route::Silence => {}
            Route::Confirm => {
                if let Some(ix) = self.master.pending_proposal() {
                    self.run_proposal(ix, speak, window, cx);
                }
            }
            Route::Cancel => {
                if let Some(ix) = self.master.pending_proposal()
                    && let Some(FeedItem::Proposal { state, .. }) = self.master.feed.get_mut(ix)
                {
                    *state = ProposalState::Cancelled;
                }
                self.master_say_local("D'accord, j'annule.".into(), speak, window, cx);
            }
            Route::Approve(target) | Route::Deny(target) => {
                let allow = matches!(route, Route::Approve(_));
                let reply = self.master_decide(target, allow, spoken, &agents, cx);
                self.master_say_local(reply, speak, window, cx);
            }
            Route::Status => {
                let reply = master::status_briefing(&agents);
                self.master_say_local(reply, speak, window, cx);
            }
            Route::SendTo { pane, text } => {
                self.master_send_to_pane(pane, text, cx);
                if speak {
                    self.master_say_local(format!("Transmis à l'agent {}.", pane + 1), true, window, cx);
                } else {
                    self.master_resume_listening(window, cx);
                }
            }
            Route::Ask(request) => self.master_ask(request, speak, &agents, window, cx),
        }
    }

    fn master_decide(&mut self, target: Option<usize>, allow: bool, spoken: bool, agents: &[AgentLine], cx: &mut Context<Self>) -> String {
        let Some(pane) = master::approval_target(target, agents) else {
            return if agents.iter().filter(|a| a.state == AttentionState::NeedsApproval).count() > 1 {
                "Plusieurs agents attendent. Dis lequel, par exemple « autorise l'agent 2 ».".into()
            } else {
                "Aucune demande en attente.".into()
            };
        };
        let tool = agents.iter().find(|a| a.pane == pane).and_then(|a| a.approval_tool.clone()).unwrap_or_default();
        if allow && spoken && !master::voice_approvable(&tool) {
            return format!("{tool} se valide au clic, sur la carte de l'agent {}.", pane + 1);
        }
        self.decide_approval(pane, allow, cx);
        if allow { format!("C'est autorisé pour l'agent {}.", pane + 1) } else { format!("Refusé pour l'agent {}.", pane + 1) }
    }

    fn master_say_local(&mut self, text: String, speak: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.master_record_reply(text.clone(), 0, None, cx);
        if speak {
            self.master_speak_text(ix, text, window, cx);
        } else {
            self.master_resume_listening(window, cx);
        }
    }

    fn master_ask(&mut self, request: String, speak: bool, agents: &[AgentLine], window: &mut Window, cx: &mut Context<Self>) {
        let today = master::today();
        let s = settings::current();
        let spent = settings::master_tokens_today(&today);
        if s.master_daily_cap > 0 && spent >= s.master_daily_cap {
            let msg = format!(
                "Plafond du jour atteint ({} tokens). J'exécute encore les ordres directs : « dis à l'agent 2… », « autorise », « fais le point ».",
                master::tokens_label(s.master_daily_cap)
            );
            self.master_say_local(msg, speak, window, cx);
            return;
        }
        let projects = self.project_lines();
        let selected = self.selected;
        let previous = self.master.last_exchange.clone();
        let last = previous.clone();
        let agents = agents.to_vec();
        let req = request.clone();
        let model = settings::resolve_master_model(&s.master_model, &s.default_claude_model);
        // One call at a time: an older one still running is of no use any more.
        self.master_cancel_ask();
        let ask_gen = self.master.ask_gen;
        let handle = CallHandle::default();
        self.master.ask = Some(Ask {
            request,
            handle: handle.clone(),
            previous,
            speak,
            live: self.master.in_call(),
            done: false,
            hushed: false,
            spoken: String::new(),
            turn: None,
            proposal: None,
        });
        self.master.status = MasterStatus::Thinking;
        cx.notify();
        let (sentences, mut said) = unbounded_channel::<String>();
        let task = cx.background_spawn(async move {
            // Branches come from git: read them off the main thread.
            let lines: Vec<ProjectLine> = projects
                .into_iter()
                .map(|(line, path)| ProjectLine { branch: agentdeck_core::worktree::current_branch(&path).ok(), ..line })
                .collect();
            let user = master::user_message(
                &lines,
                selected,
                &agents,
                last.as_ref().map(|(u, m, i)| (u.as_str(), m.as_str(), *i)),
                &req,
            );
            master::call_streaming(model.id, &user, &handle, move |sentence| {
                let _ = sentences.send(sentence);
            })
        });
        cx.spawn_in(window, async move |this, cx| {
            while let Some(sentence) = said.recv().await {
                this.update_in(cx, |ws, window, cx| ws.master_reply_sentence(ask_gen, sentence, window, cx)).ok();
            }
            let result = task.await;
            this.update_in(cx, |ws, window, cx| ws.master_reply_done(ask_gen, &today, model.label, result, window, cx)).ok();
        })
        .detach();
    }

    /// A sentence of the reply in flight: in a call it is read before the reply is complete.
    fn master_reply_sentence(&mut self, ask_gen: u64, sentence: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.ask_gen != ask_gen || !self.master.in_call() {
            return;
        }
        let Some(ask) = self.master.ask.as_mut().filter(|a| a.speak && !a.hushed) else { return };
        if !ask.spoken.is_empty() {
            ask.spoken.push(' ');
        }
        ask.spoken.push_str(&sentence);
        self.master_speak_text(None, sentence, window, cx);
    }

    /// The reply is complete: record it, propose its action, read what was not read yet.
    fn master_reply_done(
        &mut self,
        ask_gen: u64,
        today: &str,
        model: &'static str,
        result: Result<CallOutcome, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.master.ask_gen != ask_gen {
            return;
        }
        let Some(ask) = self.master.ask.as_mut() else { return };
        ask.done = true;
        let (request, speak, hushed, spoken) = (ask.request.clone(), ask.speak, ask.hushed, ask.spoken.clone());
        if self.master.status == MasterStatus::Thinking {
            self.master.status = MasterStatus::Ready;
        }
        let out = match result {
            Ok(out) => out,
            Err(e) => {
                self.master_push(FeedItem::Error(e), cx);
                self.master_resume_listening(window, cx);
                return;
            }
        };
        settings::add_master_tokens(today, out.tokens);
        if let Some(call) = self.master.call.as_mut() {
            call.tokens += out.tokens;
        }
        if out.is_error {
            self.master_push(FeedItem::Error(crate::session::one_line(&out.text, 200)), cx);
            self.master_resume_listening(window, cx);
            return;
        }
        let mut reply = master::parse_reply(&out.text);
        let action = self.master_resolve_launch(&mut reply);
        // Talked over: the transcript and LAST already hold what was heard.
        let mut ix = None;
        if !hushed {
            self.master.last_exchange = Some((request, reply.say.clone(), false));
            ix = self.master_record_reply(reply.say.clone(), out.tokens, Some(model), cx);
            let turn = self.master.call.as_ref().and_then(|c| c.transcript.len().checked_sub(1));
            if ix.is_none()
                && let Some(ask) = self.master.ask.as_mut()
            {
                ask.turn = turn;
            }
        }
        if let Some(action) = action {
            if let Some(old) = self.master.pending_proposal()
                && let Some(FeedItem::Proposal { state, .. }) = self.master.feed.get_mut(old)
            {
                *state = ProposalState::Cancelled;
            }
            let compact = self.master.in_call();
            let at = self.master_push(FeedItem::Proposal { action, state: ProposalState::Pending, compact }, cx);
            if let Some(ask) = self.master.ask.as_mut() {
                ask.proposal = Some(at);
            }
        }
        if hushed {
            return;
        }
        let rest = if self.master.in_call() { master::unspoken(&reply.say, &spoken) } else { reply.say };
        if speak && !rest.is_empty() {
            self.master_speak_text(ix, rest, window, cx);
        } else {
            self.master_resume_listening(window, cx);
        }
    }

    /// Launch or send the proposal at `ix`.
    pub fn run_proposal(&mut self, ix: usize, speak: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(FeedItem::Proposal { action, state: ProposalState::Pending, .. }) = self.master.feed.get(ix).cloned() else {
            return;
        };
        let launching = matches!(action, MasterAction::Launch { .. });
        let result = match action {
            MasterAction::Launch { kind, project, isolated, prompt, .. } => {
                let lines: Vec<ProjectLine> = self.project_lines().into_iter().map(|(l, _)| l).collect();
                match master::resolve_project(project.as_deref(), &lines, self.selected) {
                    Ok(project_ix) => self.master_launch(project_ix, kind, isolated, prompt, window, cx),
                    Err(pick) => Err(project_question(&pick, &lines)),
                }
            }
            MasterAction::Send { pane, prompt } => {
                if self.panes.get(pane).is_some_and(|p| p.read(cx).kind.is_some()) {
                    self.master_send_to_pane(pane, prompt, cx);
                    Ok(pane)
                } else {
                    Err(format!("L'agent {} n'est plus ouvert.", pane + 1))
                }
            }
        };
        match result {
            Ok(pane) => {
                if let Some(FeedItem::Proposal { state, .. }) = self.master.feed.get_mut(ix) {
                    *state = ProposalState::Done { pane };
                }
                if launching && let Some(call) = self.master.call.as_mut() {
                    call.agents_launched += 1;
                }
                let msg = format!("C'est parti sur l'agent {}. Je te préviens quand il a fini.", pane + 1);
                self.master_say_local(msg, speak, window, cx);
            }
            Err(e) => self.master_say_local(e, speak, window, cx),
        }
    }

    pub fn cancel_proposal(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(FeedItem::Proposal { state, .. }) = self.master.feed.get_mut(ix)
            && *state == ProposalState::Pending
        {
            *state = ProposalState::Cancelled;
            cx.notify();
        }
    }

    /// Open the Arena sheet with the proposal brief, for a 2-candidate run instead.
    pub fn proposal_to_arena(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(FeedItem::Proposal { action: MasterAction::Launch { prompt, .. }, .. }) = self.master.feed.get(ix).cloned() else {
            return;
        };
        self.cancel_proposal(ix, cx);
        self.open_arena_setup(window, cx);
        self.arena_prompt.update(cx, |s, cx| s.set_value(prompt, window, cx));
    }

    fn master_launch(&mut self, project_ix: usize, kind: AgentKind, isolated: bool, prompt: String, window: &mut Window, cx: &mut Context<Self>) -> Result<usize, String> {
        if project_ix >= self.projects.len() {
            return Err("Ce projet n'est plus ouvert.".into());
        }
        let Some(pane_ix) = self.panes.iter().position(|p| p.read(cx).kind.is_none()) else {
            return Err("Les quatre panneaux sont occupés. Ferme une session, puis redis « go ».".into());
        };
        let pane = self.panes[pane_ix].clone();
        if isolated {
            self.start_isolated_in_pane(pane.clone(), project_ix, kind, window, cx);
        } else {
            self.start_in_pane(pane.clone(), project_ix, kind, None, window, cx);
        }
        if pane.read(cx).kind.is_none() {
            return Err("Impossible de créer la worktree pour ce projet.".into());
        }
        pane.update(cx, |p, cx| p.autosend(master::with_result_footer(&prompt), cx));
        self.master.followed.insert(pane_ix);
        let title = pane.read(cx).title();
        if self.master.in_call() {
            let project = self.projects.get(project_ix).map(|e| e.project.name.clone());
            let text = format!("Agent {} · {}", pane_ix + 1, crate::session::one_line(&title, 60));
            self.master_push(FeedItem::Event { kind: EventKind::Launched, pane: Some(pane_ix), project, text }, cx);
        } else {
            self.master_push(FeedItem::Sent { pane: pane_ix, title }, cx);
        }
        Ok(pane_ix)
    }

    fn master_send_to_pane(&mut self, pane_ix: usize, text: String, cx: &mut Context<Self>) {
        let Some(pane) = self.panes.get(pane_ix).cloned() else { return };
        if pane.read(cx).is_busy() {
            self.master_push(FeedItem::Error(format!("L'agent {} est occupé : réessaie quand il a fini.", pane_ix + 1)), cx);
            return;
        }
        pane.update(cx, |p, cx| p.autosend(text, cx));
        self.master.followed.insert(pane_ix);
        let title = pane.read(cx).title();
        if self.master.in_call() {
            let text = format!("Agent {} · {}", pane_ix + 1, crate::session::one_line(&title, 60));
            self.master_push(FeedItem::Event { kind: EventKind::Sent, pane: Some(pane_ix), project: None, text }, cx);
        } else {
            self.master_push(FeedItem::Sent { pane: pane_ix, title }, cx);
        }
    }

    // ---- events from sessions -----------------------------------------------------------

    pub fn master_on_turn_finished(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.master.followed.contains(&ix) {
            return;
        }
        let Some(line) = self.agent_lines(cx).into_iter().find(|a| a.pane == ix) else { return };
        let stat = self.panes[ix].update(cx, |p, _| {
            p.refresh_worktree_stat();
            p.worktree_stat.clone()
        });
        let result = self.panes[ix].read(cx).last_assistant_text().and_then(|t| master::result_line(&t));
        let text = master::finished_briefing(&line, stat.files, stat.adds, stat.dels, result.as_deref());
        if self.master.in_call() {
            self.master_push(
                FeedItem::Event { kind: EventKind::Finished, pane: Some(ix), project: Some(line.project.clone()), text: text.clone() },
                cx,
            );
            if settings::current().master_announce {
                self.master_call_announce(text, window, cx);
            }
            return;
        }
        let item = self.master_push(FeedItem::From { pane: ix, title: line.title.clone(), text }, cx);
        if settings::current().master_announce {
            self.master_speak(item, window, cx);
        }
    }

    pub fn master_on_approval(&mut self, ix: usize, tool: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.master.followed.contains(&ix) {
            return;
        }
        let pane = self.panes[ix].read(cx);
        let Some(request_id) = pane.pending_approval() else { return };
        let description = pane
            .transcript
            .items
            .iter()
            .rev()
            .find_map(|i| match i {
                crate::session::Item::Approval { request_id: r, description, .. } if *r == request_id => {
                    Some(description.clone())
                }
                _ => None,
            })
            .unwrap_or_default();
        let title = pane.title();
        let line = self.agent_lines(cx).into_iter().find(|a| a.pane == ix);
        let item = self.master_push(
            FeedItem::Approval { pane: ix, title, tool: tool.to_string(), description, request_id },
            cx,
        );
        if settings::current().master_announce
            && let Some(line) = line
        {
            let text = master::approval_briefing(&line, tool);
            match self.master.call_phase() {
                None => self.master_speak_text(Some(item), text, window, cx),
                Some(CallPhase::Ended) => {}
                Some(_) => self.master_call_announce(text, window, cx),
            }
        }
    }

    pub(crate) fn master_is_speaking(&self) -> bool {
        self.master.utterance.is_some() || self.master_voice_busy()
    }

    // ---- voice out ------------------------------------------------------------------------

    fn item_text(&self, ix: usize) -> Option<String> {
        match self.master.feed.get(ix)? {
            FeedItem::Master { text, .. } | FeedItem::From { text, .. } => Some(text.clone()),
            _ => None,
        }
    }

    /// Read item `ix` aloud (queued behind the current one).
    pub fn master_speak(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.item_text(ix) {
            self.master_speak_text(Some(ix), text, window, cx);
        }
    }

    /// Read `text` aloud; `ix` is the feed item it belongs to (none for call turns).
    pub(crate) fn master_speak_text(&mut self, ix: Option<usize>, text: String, window: &mut Window, cx: &mut Context<Self>) {
        // In a call with a live engine the voice plays there (echo cancellation, meter).
        if self.master_voice_in_engine() {
            self.master_call_speak(ix, text, window, cx);
            return;
        }
        if self.master.utterance.is_some() {
            self.master.queue.push_back((ix, text));
            return;
        }
        self.master_stop_listening(cx);
        let s = settings::current();
        let voices = voice::installed();
        let chosen = voice::resolve(s.master_voice.as_deref(), voices);
        match voice::Utterance::start(&text, chosen.as_ref().map(|v| v.name.as_str()), s.master_speed) {
            Ok(u) => {
                self.master.utterance = Some(u);
                self.master.speaking = ix.map(|i| (i, Instant::now()));
                self.master.status = MasterStatus::Speaking;
                // The model (or a local answer) replied: the call moves on to Speaking.
                if self.master.in_call() {
                    self.master_call_input(CallInput::Reply, window, cx);
                }
                cx.notify();
                cx.spawn_in(window, async move |this, cx| {
                    loop {
                        cx.background_executor().timer(Duration::from_millis(SPEECH_POLL_MS)).await;
                        let keep = this.update_in(cx, |ws, window, cx| ws.master_poll_speech(window, cx)).unwrap_or(false);
                        if !keep {
                            break;
                        }
                    }
                })
                .detach();
            }
            Err(e) => {
                self.master_push(FeedItem::Error(format!("Voix indisponible : {e}")), cx);
                self.master_resume_listening(window, cx);
            }
        }
    }

    /// True while the current utterance is still playing.
    fn master_poll_speech(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(u) = self.master.utterance.as_mut() else { return false };
        if !u.finished() {
            return true;
        }
        self.master_finish_utterance(cx);
        if let Some((ix, text)) = self.master.queue.pop_front() {
            self.master_speak_text(ix, text, window, cx);
            return false;
        }
        self.master_resume_listening(window, cx);
        false
    }

    pub(crate) fn master_finish_utterance(&mut self, cx: &mut Context<Self>) {
        self.master.utterance = None;
        if let Some((ix, started)) = self.master.speaking.take()
            && let Some(FeedItem::Master { spoken_ms, .. }) = self.master.feed.get_mut(ix)
        {
            *spoken_ms = Some(started.elapsed().as_millis() as u64);
        }
        if self.master.status == MasterStatus::Speaking {
            self.master.status = MasterStatus::Ready;
        }
        cx.notify();
    }

    pub fn master_stop_speaking(&mut self, cx: &mut Context<Self>) {
        self.master.queue.clear();
        self.master.preview = None;
        self.master_call_voice_stop(0);
        if let Some(mut u) = self.master.utterance.take() {
            u.stop();
        }
        self.master_finish_utterance(cx);
    }

    /// Voice preview from the settings (no feed item).
    pub fn master_preview_voice(&mut self, name: String, cx: &mut Context<Self>) {
        self.master_stop_speaking(cx);
        let speed = settings::current().master_speed;
        if let Ok(u) = voice::Utterance::start("Bonjour, je suis ton Master. Je lance et je suis tes agents.", Some(&name), speed) {
            self.master.preview = Some(u);
        }
    }

    // ---- settings ---------------------------------------------------------------------------

    pub fn set_master_model(&mut self, id: &'static str, cx: &mut Context<Self>) {
        settings::persist(Settings { master_model: id.into(), ..settings::current() });
        cx.notify();
    }

    pub fn set_master_voice(&mut self, name: String, cx: &mut Context<Self>) {
        settings::persist(Settings { master_voice: Some(name.clone()), ..settings::current() });
        self.master_preview_voice(name, cx);
        cx.notify();
    }

    pub fn set_master_speed(&mut self, speed: f32, cx: &mut Context<Self>) {
        settings::persist(Settings { master_speed: speed, ..settings::current() });
        cx.notify();
    }

    pub fn set_master_announce(&mut self, on: bool, cx: &mut Context<Self>) {
        settings::persist(Settings { master_announce: on, ..settings::current() });
        cx.notify();
    }

    pub fn set_master_call_sounds(&mut self, on: bool, cx: &mut Context<Self>) {
        settings::persist(Settings { master_call_sounds: on, ..settings::current() });
        cx.notify();
    }

    pub fn set_master_interrupt(&mut self, interrupt: Interrupt, cx: &mut Context<Self>) {
        settings::persist(Settings { master_interrupt: interrupt, ..settings::current() });
        if let Some(audio) = self.master.audio.as_ref() {
            audio.set_barge_allowed(interrupt.barge_allowed(audio.voice_processing_active()));
        }
        cx.notify();
    }

    pub fn set_master_cap(&mut self, cap: u64, cx: &mut Context<Self>) {
        settings::persist(Settings { master_daily_cap: cap, ..settings::current() });
        cx.notify();
    }
}

// ---- rendering --------------------------------------------------------------------------

fn status_color(status: MasterStatus) -> Hsla {
    match status {
        MasterStatus::Ready => theme::text_faint(),
        MasterStatus::Listening => theme::red(),
        MasterStatus::Thinking => theme::amber(),
        MasterStatus::Speaking => theme::primary(),
    }
}

/// "Eddy · 1,25x" for the header chip.
pub fn voice_chip_label() -> String {
    let s = settings::current();
    let name = voice::resolve(s.master_voice.as_deref(), voice::installed())
        .map(|v| v.short_name())
        .unwrap_or_else(|| "Voix système".into());
    format!("{name} · {}", voice::speed_label(s.master_speed))
}

fn duration_label(ms: u64) -> String {
    let s = (ms + 500) / 1000;
    format!("{}:{:02}", s / 60, s % 60)
}

pub fn render(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let m = &ws.master;
    let today = master::today();
    let spent = settings::master_tokens_today(&today);
    let s = settings::current();
    let model = settings::resolve_master_model(&s.master_model, &s.default_claude_model);

    let header = div()
        .h_flex()
        .items_center()
        .gap_2()
        .h(px(theme::TOPBAR_H))
        .px_3()
        .flex_none()
        .window_control_area(WindowControlArea::Drag)
        .when(!ws.sidebar_visible, |d| {
            d.pl(px(78.)).child(
                ui::icon_button("master-show-sidebar", "panel-left", "Show sidebar  ⌘B")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
        })
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(div().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child("Master"))
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(ui::dot(status_color(m.status), 6.))
                        .child(m.status.label()),
                ),
        )
        .child(div().flex_1())
        .child(
            div()
                .id("master-tokens")
                .tooltip(ui::tip("Tokens du Master aujourd'hui. Les ordres directs, les résumés et la voix n'en consomment pas."))
                .h_flex()
                .items_center()
                .gap_1()
                .font_family(theme::MONO)
                .text_size(px(theme::TEXT_TINY))
                .text_color(theme::text_faint())
                .child(icon("zap").size_3())
                .child(if s.master_daily_cap > 0 {
                    format!("{} / {}", master::tokens_label(spent), master::cap_label(s.master_daily_cap))
                } else {
                    master::tokens_label(spent)
                }),
        )
        .child(
            ui::pill_button("master-voice-chip", m.popover_open)
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.master.popover_open = !this.master.popover_open;
                    cx.stop_propagation();
                    cx.notify();
                }))
                .child(icon("audio-lines").size_3p5())
                .child(voice_chip_label())
                .child(div().text_color(theme::text_faint()).child("·"))
                .child(model.label)
                .child(icon("chevron-down").size_3()),
        )
        .child(
            ui::icon_button("master-close", "x", "Fermer le Master  ⌘⇧M")
                .on_click(cx.listener(|this, _, window, cx| this.toggle_master(window, cx))),
        );

    let feed: AnyElement = if m.feed.is_empty() {
        empty_state(cx).into_any_element()
    } else {
        let mut col = div().v_flex().gap_4().w_full().max_w(px(theme::CONTENT_MAX_W)).px_4().py_6();
        for (ix, item) in m.feed.iter().enumerate() {
            col = col.child(render_item(ws, ix, item, cx));
        }
        div()
            .id("master-feed")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&m.scroll)
            .v_flex()
            .items_center()
            .child(col)
            .into_any_element()
    };

    let activity = crate::activity::master_live_activity(
        m.status == MasterStatus::Thinking,
        m.status == MasterStatus::Speaking,
        None,
    );

    div()
        .id("master-page")
        .relative()
        .flex_1()
        .min_w_0()
        .v_flex()
        .h_full()
        .bg(theme::bg_chat())
        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
            if this.master.popover_open {
                this.master.popover_open = false;
                cx.notify();
            }
        }))
        .child(header)
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .child(feed)
                .when(m.in_call() && !m.transcript_hidden, |d| d.child(crate::master_call::transcript_drawer(ws))),
        )
        .when_some(activity, |d, activity| {
            d.child(
                div()
                    .w_full()
                    .flex_none()
                    .h_flex()
                    .justify_center()
                    .child(crate::working::activity_row(AVATAR_KIND, activity)),
            )
        })
        .child(composer(ws, cx))
        .when(m.popover_open, |d| {
            d.child(
                div()
                    .id("master-popover")
                    .absolute()
                    .top(px(theme::TOPBAR_H - 2.))
                    .right(px(12.))
                    .w(px(360.))
                    .max_h(px(560.))
                    .overflow_y_scroll()
                    .p_4()
                    .rounded(px(theme::RADIUS_CARD))
                    .border_1()
                    .border_color(theme::border())
                    .bg(theme::popover())
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(settings_body(cx)),
            )
        })
}

fn empty_state(cx: &mut Context<Workspace>) -> impl IntoElement {
    const EXAMPLES: [&str; 3] = [
        "Ajoute un export PDF des conversations",
        "Fais le point sur les agents",
        "Dis à l'agent 1 de lancer les tests",
    ];
    let chips = EXAMPLES.iter().enumerate().map(|(i, text)| {
        let text = text.to_string();
        div()
            .id(("master-example", i))
            .h(px(30.))
            .px_3()
            .rounded_full()
            .border_1()
            .border_color(theme::border())
            .h_flex()
            .items_center()
            .cursor_pointer()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::text_muted())
            .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.master_input.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
                this.master_input.update(cx, |s, cx| s.focus(window, cx));
            }))
            .child(EXAMPLES[i])
    });
    div()
        .size_full()
        .v_flex()
        .items_center()
        .justify_center()
        .gap_3()
        .px_6()
        .child(avatar::render(AVATAR_KIND, avatar::AvatarPose::default(), AvatarCue::None))
        .child(div().text_size(px(18.)).font_weight(FontWeight::MEDIUM).child("Parle au Master"))
        .child(
            div()
                .max_w(px(420.))
                .text_center()
                .text_size(px(theme::TEXT_UI))
                .line_height(relative(1.5))
                .text_color(theme::text_muted())
                .child("Il lance tes agents, transmet tes consignes et te prévient quand ils ont fini. Seules les demandes ouvertes consomment des tokens."),
        )
        .child(div().pt_2().h_flex().flex_wrap().justify_center().gap_2().children(chips))
}

/// One-line chip; clickable (jumps to the pane) when `pane` is set.
fn marker(id: (&'static str, usize), glyph: &str, lead: &str, pane: Option<usize>, detail: &str, cx: &mut Context<Workspace>) -> impl IntoElement {
    let detail = crate::session::one_line(detail, 90);
    div().w_full().h_flex().justify_center().child(
        div()
            .id(id)
            .h_flex()
            .items_center()
            .gap_1p5()
            .px_2()
            .h(px(24.))
            .rounded(px(theme::RADIUS_CONTROL))
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::text_faint())
            .when_some(pane, |d, pane| {
                d.cursor_pointer()
                    .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text_muted()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.master_open = false;
                        this.jump_to_pane(pane, window, cx);
                    }))
            })
            .child(icon(glyph).size_3p5())
            .when(!lead.is_empty(), |d| d.child(lead.to_string()))
            .child(div().text_color(theme::text_muted()).child(detail)),
    )
}

fn render_item(ws: &Workspace, ix: usize, item: &FeedItem, cx: &mut Context<Workspace>) -> AnyElement {
    match item {
        FeedItem::User { text, spoken } => {
            let style = settings::user_bubble();
            div()
                .w_full()
                .v_flex()
                .items_end()
                .gap_1()
                .child(
                    crate::messages::user_bubble(div(), style, theme::is_dark())
                        .max_w(relative(0.8))
                        .text_size(px(theme::TEXT_CHAT))
                        .line_height(relative(theme::LINE_CHAT))
                        .child(text.clone()),
                )
                .when(*spoken, |d| {
                    d.child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(theme::TEXT_TINY))
                            .text_color(theme::text_faint())
                            .child(icon("mic").size_3())
                            .child("Dicté"),
                    )
                })
                .into_any_element()
        }
        FeedItem::Master { text, tokens, model, spoken_ms } => {
            let playing = ws.master.speaking.is_some_and(|(i, _)| i == ix);
            let cost = match (tokens, model) {
                (0, _) => "local · 0 token".to_string(),
                (t, Some(m)) => format!("{m} · {} tokens", master::tokens_label(*t)),
                (t, None) => format!("{} tokens", master::tokens_label(*t)),
            };
            let voice_label = if playing {
                "Lecture…".to_string()
            } else {
                spoken_ms.map(duration_label).unwrap_or_else(|| "Écouter".into())
            };
            div()
                .w_full()
                .v_flex()
                .gap_1p5()
                .child(
                    div()
                        .max_w(relative(0.9))
                        .text_size(px(theme::TEXT_CHAT))
                        .line_height(relative(theme::LINE_CHAT))
                        .text_color(theme::text())
                        .child(text.clone()),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .id(("master-replay", ix))
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .h(px(22.))
                                .px_1p5()
                                .rounded(px(theme::RADIUS_CONTROL))
                                .cursor_pointer()
                                .text_size(px(theme::TEXT_TINY))
                                .text_color(if playing { theme::primary() } else { theme::text_faint() })
                                .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text_muted()))
                                .tooltip(ui::tip("Lire ou arrêter la réponse"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.master.speaking.is_some_and(|(i, _)| i == ix) {
                                        this.master_stop_speaking(cx);
                                    } else {
                                        this.master_stop_speaking(cx);
                                        this.master_speak(ix, window, cx);
                                    }
                                }))
                                .child(icon(if playing { "square" } else { "audio-lines" }).size_3p5())
                                .child(voice_label),
                        )
                        .child(
                            div()
                                .font_family(theme::MONO)
                                .text_size(px(theme::TEXT_TINY))
                                .text_color(theme::text_faint())
                                .child(cost),
                        ),
                )
                .into_any_element()
        }
        FeedItem::Sent { pane, title } => {
            marker(("master-sent", ix), "send", "Message envoyé →", Some(*pane), &format!("Agent {} · {title}", pane + 1), cx).into_any_element()
        }
        FeedItem::From { pane, title, text } => div()
            .w_full()
            .v_flex()
            .gap_1()
            .child(marker(("master-from", ix), "corner-down-left", "Message de", Some(*pane), &format!("Agent {} · {title}", pane + 1), cx))
            .child(
                div()
                    .w_full()
                    .h_flex()
                    .justify_center()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_muted())
                    .child(div().max_w(px(560.)).text_center().child(text.clone())),
            )
            .into_any_element(),
        FeedItem::Event { kind, pane, project, text } => {
            let (glyph, lead) = match kind {
                EventKind::Launched => ("zap", "Lancé"),
                EventKind::Sent => ("send", "Message envoyé →"),
                EventKind::Finished => ("check", "Terminé"),
                EventKind::Waiting => ("shield-alert", "Attend"),
                EventKind::CallEnded => ("audio-lines", ""),
            };
            let detail = match project {
                Some(p) if *kind == EventKind::Launched => format!("{text} · {p}"),
                _ => text.clone(),
            };
            marker(("master-event", ix), glyph, lead, *pane, &detail, cx).into_any_element()
        }
        FeedItem::Proposal { action, state, compact } => {
            let project = match action {
                MasterAction::Launch { project: Some(key), .. } => key
                    .strip_prefix('P')
                    .and_then(|n| n.parse::<usize>().ok())
                    .and_then(|n| ws.projects.get(n.checked_sub(1)?))
                    .map(|e| e.project.name.clone()),
                _ => None,
            };
            if *compact {
                proposal_chip(ix, action, state, project, cx).into_any_element()
            } else {
                proposal_card(ix, action, state, project, cx).into_any_element()
            }
        }
        FeedItem::Approval { pane, title, tool, description, request_id } => {
            let live = ws.panes.get(*pane).and_then(|p| p.read(cx).pending_approval()).as_deref() == Some(request_id.as_str());
            approval_card(ix, *pane, title, tool, description, live, cx).into_any_element()
        }
        FeedItem::Error(e) => div()
            .w_full()
            .h_flex()
            .items_start()
            .gap_2()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::red())
            .child(icon("circle-alert").size_3p5().flex_none().mt(px(2.)))
            .child(e.clone())
            .into_any_element(),
    }
}

fn card() -> Div {
    div()
        .w_full()
        .v_flex()
        .gap_3()
        .p_4()
        .rounded(px(theme::RADIUS_CARD))
        .border_1()
        .border_color(theme::border())
        .bg(theme::bg_surface())
}

fn primary_button(id: (&'static str, usize), label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px_3()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .gap_1p5()
        .cursor_pointer()
        .bg(theme::primary())
        .text_color(theme::on_primary())
        .text_size(px(theme::TEXT_SMALL))
        .font_weight(FontWeight::MEDIUM)
        .hover(|d| d.opacity(0.88))
        .child(label)
}

fn ghost_button(id: (&'static str, usize), label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .h(px(28.))
        .px_3()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .gap_1p5()
        .cursor_pointer()
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::text_muted())
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
        .child(label)
}

/// One-line proposal for the voice call: « Proposition · titre · projet — dis « go » ».
fn proposal_chip(ix: usize, action: &MasterAction, state: &ProposalState, project: Option<String>, cx: &mut Context<Workspace>) -> impl IntoElement {
    let title = match action {
        MasterAction::Launch { title, .. } => title.clone(),
        MasterAction::Send { pane, .. } => format!("message pour l'agent {}", pane + 1),
    };
    let launch = matches!(action, MasterAction::Launch { .. });
    let label = format!(
        "Proposition · {}{}",
        crate::session::one_line(&title, 50),
        project.map(|p| format!(" · {p}")).unwrap_or_default()
    );
    let row = div()
        .w_full()
        .h_flex()
        .items_center()
        .justify_center()
        .gap_2()
        .h(px(30.))
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::text_muted());
    match state {
        ProposalState::Pending => row
            .child(icon("zap").size_3p5().text_color(theme::amber()))
            .child(label)
            .child(div().text_color(theme::text_faint()).child("— dis « go »"))
            .child(
                primary_button(("master-run", ix), if launch { "Lancer" } else { "Envoyer" })
                    .h(px(22.))
                    .px_2()
                    .on_click(cx.listener(move |this, _, window, cx| this.run_proposal(ix, false, window, cx))),
            )
            .child(
                ghost_button(("master-cancel", ix), "Annuler")
                    .h(px(22.))
                    .px_2()
                    .on_click(cx.listener(move |this, _, _, cx| this.cancel_proposal(ix, cx))),
            ),
        ProposalState::Done { pane } => row
            .text_color(theme::text_faint())
            .child(icon("check").size_3p5().text_color(theme::green()))
            .child(format!("{label} · agent {}", pane + 1)),
        ProposalState::Cancelled => row.text_color(theme::text_faint()).child(format!("{label} · annulée")),
    }
}

fn proposal_card(ix: usize, action: &MasterAction, state: &ProposalState, project: Option<String>, cx: &mut Context<Workspace>) -> impl IntoElement {
    let (head, title, prompt, launch) = match action {
        MasterAction::Launch { kind, isolated, title, prompt, .. } => (
            format!(
                "Nouvelle session {}{} · {}",
                theme::agent_name(*kind),
                project.as_deref().map(|p| format!(" · {p}")).unwrap_or_default(),
                if *isolated { "worktree isolée" } else { "dossier du projet" }
            ),
            title.clone(),
            prompt.clone(),
            Some(*kind),
        ),
        MasterAction::Send { pane, prompt } => {
            (format!("Message pour l'agent {}", pane + 1), "Consigne".to_string(), prompt.clone(), None)
        }
    };
    let pending = *state == ProposalState::Pending;
    let mut actions = div().h_flex().items_center().gap_2();
    match state {
        ProposalState::Pending => {
            actions = actions
                .child(
                    primary_button(("master-run", ix), if launch.is_some() { "Lancer" } else { "Envoyer" })
                        .on_click(cx.listener(move |this, _, window, cx| this.run_proposal(ix, false, window, cx))),
                )
                .when(launch.is_some(), |d| {
                    d.child(
                        ghost_button(("master-arena", ix), "En Arena")
                            .tooltip(ui::tip("Ouvrir l'Arena avec cette consigne (plusieurs candidats, plus de tokens)"))
                            .on_click(cx.listener(move |this, _, window, cx| this.proposal_to_arena(ix, window, cx))),
                    )
                })
                .child(
                    ghost_button(("master-cancel", ix), "Annuler")
                        .on_click(cx.listener(move |this, _, _, cx| this.cancel_proposal(ix, cx))),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child("ou dis « go »"),
                );
        }
        ProposalState::Done { pane } => {
            let pane = *pane;
            actions = actions.child(
                div()
                    .id(("master-done", ix))
                    .h_flex()
                    .items_center()
                    .gap_1p5()
                    .cursor_pointer()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::green())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.master_open = false;
                        this.jump_to_pane(pane, window, cx);
                    }))
                    .child(icon("check").size_3p5())
                    .child(format!("Lancé sur l'agent {} — ouvrir", pane + 1)),
            );
        }
        ProposalState::Cancelled => {
            actions = actions.child(
                div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child("Annulé"),
            );
        }
    }
    card()
        .when(!pending, |d| d.opacity(0.72))
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .children(launch.map(|k| ui::agent_logo(k, 16.)))
                .child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(head)),
        )
        .child(div().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child(title))
        .child(
            div()
                .id(("master-prompt", ix))
                .max_h(px(168.))
                .overflow_y_scroll()
                .p_3()
                .rounded(px(theme::RADIUS_CONTROL))
                .bg(theme::bg_field())
                .text_size(px(theme::TEXT_SMALL))
                .line_height(relative(1.55))
                .text_color(theme::text_muted())
                .child(prompt),
        )
        .child(actions)
}

fn approval_card(ix: usize, pane: usize, title: &str, tool: &str, description: &str, live: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    let voice_ok = master::voice_approvable(tool);
    card()
        .when(!live, |d| d.opacity(0.72))
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(ui::dot(if live { theme::amber() } else { theme::text_faint() }, 7.))
                .child(
                    div()
                        .text_size(px(theme::TEXT_UI))
                        .child(format!("Agent {} · {} demande {tool}", pane + 1, crate::session::one_line(title, 40))),
                ),
        )
        .when(!description.is_empty(), |d| {
            d.child(
                div()
                    .p_2()
                    .rounded(px(theme::RADIUS_CONTROL))
                    .bg(theme::bg_field())
                    .font_family(theme::MONO)
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_muted())
                    .child(crate::session::one_line(description, 220)),
            )
        })
        .child(if live {
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(
                    primary_button(("master-allow", ix), "Autoriser")
                        .on_click(cx.listener(move |this, _, _, cx| this.decide_approval(pane, true, cx))),
                )
                .child(
                    ghost_button(("master-deny", ix), "Refuser")
                        .on_click(cx.listener(move |this, _, _, cx| this.decide_approval(pane, false, cx))),
                )
                .child(div().flex_1())
                .child(
                    div()
                        .text_size(px(theme::TEXT_TINY))
                        .text_color(theme::text_faint())
                        .child(if voice_ok { "ou dis « autorise »" } else { "validation au clic" }),
                )
        } else {
            div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child("Traitée")
        })
}

fn composer(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let m = &ws.master;
    let has_text = !ws.master_input.read(cx).value().trim().is_empty();
    let in_call = m.in_call();
    let phase = voice::call_bar_phase(in_call, m.call.as_ref().is_some_and(|c| c.muted));
    let show_call = voice::call_bar_visible(phase);

    // Opens the Master settings (model, voice, sounds, cap).
    let plus = div()
        .id("master-plus")
        .tooltip(ui::tip("Réglages du Master"))
        .cursor_pointer()
        .size(px(28.))
        .flex_none()
        .rounded_full()
        .h_flex()
        .items_center()
        .justify_center()
        .hover(|d| d.bg(theme::bg_hover()))
        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
            this.master.popover_open = !this.master.popover_open;
            cx.stop_propagation();
            cx.notify();
        }))
        .child(icon("plus").size_4().text_color(theme::text_muted()));

    let action = if has_text {
        div()
            .id("master-send")
            .tooltip(ui::tip("Envoyer"))
            .cursor_pointer()
            .size(px(32.))
            .flex_none()
            .rounded_full()
            .bg(theme::primary())
            .h_flex()
            .items_center()
            .justify_center()
            .hover(|d| d.opacity(0.88))
            .on_click(cx.listener(|this, _, window, cx| this.master_send_input(window, cx)))
            .child(icon("arrow-up").size_4().text_color(theme::on_primary()))
            .into_any_element()
    } else {
        div()
            .id("master-voice-mode")
            .tooltip(ui::tip(if in_call { "Raccrocher" } else { "Démarrer un appel vocal" }))
            .cursor_pointer()
            .size(px(32.))
            .flex_none()
            .rounded_full()
            .bg(if in_call { theme::red() } else { theme::amber() })
            .h_flex()
            .items_center()
            .justify_center()
            .hover(|d| d.opacity(0.88))
            .on_click(cx.listener(|this, _, window, cx| this.master_call_toggle(window, cx)))
            .child(icon("mic").size_4().text_color(theme::on_primary()))
            .into_any_element()
    };

    let pill = div()
        .w_full()
        .h(px(48.))
        .px(px(8.))
        .rounded_full()
        .bg(theme::composer_fill())
        .border_1()
        .border_color(theme::border())
        .h_flex()
        .items_center()
        .gap_1()
        .child(plus)
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_full()
                .h_flex()
                .items_center()
                .child(Textarea::new(&ws.master_input).appearance(false).bordered(false)),
        )
        .child(action);

    let stack = div()
        .w_full()
        .v_flex()
        .gap(px(6.))
        .when(show_call, |d| d.child(crate::master_call::voice_call_bar(ws, cx)))
        .child(pill)
        .when_some(m.blocked.clone(), |d, message| {
            d.child(div().px_2().text_size(px(theme::TEXT_SMALL)).text_color(theme::red()).child(message))
        });

    div().w_full().flex_none().h_flex().justify_center().px_4().pb_3().pt_1().child(
        div().w_full().max_w(px(theme::CONTENT_MAX_W)).child(stack),
    )
}

/// Model, voice, speed, announcements and cap: shared by the header popover and Réglages.
pub fn settings_body(cx: &mut Context<Workspace>) -> impl IntoElement {
    let s = settings::current();
    let voices = voice::installed();
    let chosen = voice::resolve(s.master_voice.as_deref(), voices).map(|v| v.name);

    let section = |title: &'static str, note: Option<String>| {
        div()
            .v_flex()
            .gap_0p5()
            .child(div().text_size(px(theme::TEXT_UI)).text_color(theme::text()).child(title))
            .when_some(note, |d, n| {
                d.child(div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(n))
            })
    };

    let model_ids: Vec<&'static str> = master::MODELS.iter().map(|m| m.id).collect();
    let models = ui::segmented_text(
        master::MODELS
            .iter()
            .map(|m| ui::TextSegment { id: m.id, label: m.label, active: m.id == s.master_model })
            .collect(),
        {
            let this = cx.entity().downgrade();
            move |ix, _, cx| {
                let id = model_ids[ix];
                this.update(cx, |ws, cx| ws.set_master_model(id, cx)).ok();
            }
        },
    );

    let speed_ids: [&'static str; 5] = ["spd-0", "spd-1", "spd-2", "spd-3", "spd-4"];
    let speed_labels: [&'static str; 5] = ["0,75x", "1x", "1,25x", "1,5x", "2x"];
    let speeds = ui::segmented_text(
        voice::SPEEDS
            .iter()
            .enumerate()
            .map(|(i, v)| ui::TextSegment { id: speed_ids[i], label: speed_labels[i], active: (s.master_speed - v).abs() < 0.01 })
            .collect(),
        {
            let this = cx.entity().downgrade();
            move |ix, _, cx| {
                this.update(cx, |ws, cx| ws.set_master_speed(voice::SPEEDS[ix], cx)).ok();
            }
        },
    );

    let interrupt_ids: [&'static str; 3] = ["int-0", "int-1", "int-2"];
    let interrupt_labels: [&'static str; 3] = ["Auto", "Casque", "Désactivé"];
    let interrupts = ui::segmented_text(
        Interrupt::ALL
            .iter()
            .enumerate()
            .map(|(i, v)| ui::TextSegment { id: interrupt_ids[i], label: interrupt_labels[i], active: *v == s.master_interrupt })
            .collect(),
        {
            let this = cx.entity().downgrade();
            move |ix, _, cx| {
                this.update(cx, |ws, cx| ws.set_master_interrupt(Interrupt::ALL[ix], cx)).ok();
            }
        },
    );

    let cap_ids: [&'static str; 4] = ["cap-0", "cap-1", "cap-2", "cap-3"];
    let cap_labels: [&'static str; 4] = ["20k", "50k", "100k", "Illimité"];
    let caps = ui::segmented_text(
        master::CAPS
            .iter()
            .enumerate()
            .map(|(i, c)| ui::TextSegment { id: cap_ids[i], label: cap_labels[i], active: *c == s.master_daily_cap })
            .collect(),
        {
            let this = cx.entity().downgrade();
            move |ix, _, cx| {
                this.update(cx, |ws, cx| ws.set_master_cap(master::CAPS[ix], cx)).ok();
            }
        },
    );

    let mut list = div().id("master-voices").v_flex().gap_px().max_h(px(220.)).overflow_y_scroll();
    if voices.is_empty() {
        list = list.child(
            div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child("Aucune voix française ou anglaise installée."),
        );
    }
    for (i, v) in voices.iter().enumerate() {
        let active = chosen.as_deref() == Some(v.name.as_str());
        let name = v.name.clone();
        let quality = v.quality();
        list = list.child(
            div()
                .id(("master-voice", i))
                .h_flex()
                .items_center()
                .gap_2()
                .h(px(32.))
                .px_2()
                .rounded(px(theme::RADIUS_CONTROL))
                .cursor_pointer()
                .when(active, |d| d.bg(theme::bg_selected()))
                .when(!active, |d| d.hover(|d| d.bg(theme::bg_hover())))
                .tooltip(ui::tip("Choisir et écouter"))
                .on_click(cx.listener(move |this, _, _, cx| this.set_master_voice(name.clone(), cx)))
                .child(
                    div()
                        .size(px(14.))
                        .flex_none()
                        .h_flex()
                        .items_center()
                        .justify_center()
                        .when(active, |d| d.child(icon("check").size_3p5().text_color(theme::primary()))),
                )
                .child(div().flex_1().min_w_0().truncate().text_size(px(theme::TEXT_UI)).child(v.short_name()))
                .child(div().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(v.region()))
                .when(quality != voice::Quality::Standard, |d| {
                    d.child(ui::badge(if quality == voice::Quality::Premium { "Premium" } else { "HD" }, theme::green()))
                }),
        );
    }

    let announce = s.master_announce;
    let call_sounds = s.master_call_sounds;
    div()
        .v_flex()
        .gap_4()
        .child(
            div()
                .v_flex()
                .gap_2()
                .child(section(
                    "Modèle du Master",
                    Some(format!(
                        "{} · {}. Utilisé seulement pour les demandes ouvertes.",
                        settings::resolve_master_model(&s.master_model, &s.default_claude_model).label,
                        settings::resolve_master_model(&s.master_model, &s.default_claude_model).note
                    )),
                ))
                .child(models),
        )
        .child(
            div()
                .v_flex()
                .gap_2()
                .child(section("Voix", Some("Voix macOS, lues en local : aucun token, rien à installer dans l'app.".into())))
                .child(list)
                .child(
                    div()
                        .id("master-voice-downloads")
                        .h_flex()
                        .items_center()
                        .gap_1()
                        .cursor_pointer()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .hover(|d| d.text_color(theme::text()))
                        .on_click(|_, _, _| voice::open_voice_downloads())
                        .child(icon("download").size_3p5())
                        .child("Télécharger des voix Premium (plus naturelles)…"),
                ),
        )
        .child(div().v_flex().gap_2().child(section("Vitesse de lecture", None)).child(speeds))
        .child(
            div()
                .id("master-announce")
                .h_flex()
                .items_center()
                .justify_between()
                .gap_3()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.set_master_announce(!announce, cx)))
                .child(section(
                    "Annonces vocales",
                    Some("Lire à voix haute quand un agent lancé par le Master finit ou demande une validation.".into()),
                ))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(if announce { theme::green() } else { theme::text_muted() })
                        .child(if announce { "Activées" } else { "Désactivées" }),
                ),
        )
        .child(
            div()
                .id("master-call-sounds")
                .h_flex()
                .items_center()
                .justify_between()
                .gap_3()
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| this.set_master_call_sounds(!call_sounds, cx)))
                .child(section("Sons d'appel", Some("Un petit son au début et à la fin d'un appel avec le Master.".into())))
                .child(
                    div()
                        .flex_none()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(if call_sounds { theme::green() } else { theme::text_muted() })
                        .child(if call_sounds { "Activés" } else { "Désactivés" }),
                ),
        )
        .child(
            div()
                .v_flex()
                .gap_2()
                .child(section(
                    "Interrompre le Master",
                    Some("Lui couper la parole en appel. Auto : quand l'annulation d'écho est active. Casque : toujours.".into()),
                ))
                .child(interrupts),
        )
        .child(
            div()
                .v_flex()
                .gap_2()
                .child(section("Plafond quotidien", Some("Au-delà, le Master n'exécute plus que les ordres directs (0 token).".into())))
                .child(caps),
        )
}

#[cfg(test)]
mod tests {
    // Explicit imports: a glob would pull in gpui's own `test` attribute.
    use super::{sink, turn_of, EventKind, FeedItem, MasterAction, ProposalState, Sink};
    use crate::call::Speaker;

    fn user() -> FeedItem {
        FeedItem::User { text: "lance un agent".into(), spoken: true }
    }
    fn master() -> FeedItem {
        FeedItem::Master { text: "Compris.".into(), tokens: 0, model: None, spoken_ms: None }
    }
    fn event(kind: EventKind) -> FeedItem {
        FeedItem::Event { kind, pane: Some(0), project: None, text: "Agent 1".into() }
    }

    #[test]
    fn in_a_call_turns_go_to_the_transcript() {
        assert_eq!(sink(true, &user()), Sink::Transcript);
        assert_eq!(sink(true, &master()), Sink::Transcript);
    }

    #[test]
    fn in_a_call_actionable_items_stay_in_the_feed() {
        let action = MasterAction::Send { pane: 0, prompt: "go".into() };
        for item in [
            event(EventKind::Launched),
            event(EventKind::CallEnded),
            FeedItem::Error("boom".into()),
            FeedItem::Approval { pane: 0, title: "t".into(), tool: "Bash".into(), description: String::new(), request_id: "r".into() },
            FeedItem::Proposal { action: action.clone(), state: ProposalState::Pending, compact: true },
            FeedItem::Proposal { action, state: ProposalState::Pending, compact: false },
        ] {
            assert_eq!(sink(true, &item), Sink::Feed, "{item:?}");
        }
    }

    #[test]
    fn outside_a_call_everything_is_in_the_feed() {
        for item in [user(), master(), event(EventKind::Finished)] {
            assert_eq!(sink(false, &item), Sink::Feed);
        }
    }

    #[test]
    fn only_spoken_items_have_a_turn() {
        assert_eq!(turn_of(&user()).map(|t| t.who), Some(Speaker::User));
        assert_eq!(turn_of(&master()).map(|t| t.who), Some(Speaker::Master));
        assert!(turn_of(&event(EventKind::Sent)).is_none());
    }
}
