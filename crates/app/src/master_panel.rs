//! Master page: the conductor's thread, voice loop and settings.
//!
//! Local first: routing, briefings, voice in and voice out never reach a model.
//! Only open requests make one `claude -p` call, on the model the user picked.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use agentdeck_core::PermissionLevel;
use gpui_kit::component::input::Textarea;
use gpui_kit::component::text::TextViewState;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc::unbounded_channel;

use crate::activity::Phase;
use crate::attention::AttentionState;
use crate::avatar::{self, AvatarCue, AvatarKind};
use crate::call::{CallInput, CallPhase, CallSession, Speaker, Turn};
use crate::call_audio::CallAudio;
use crate::crew::{self, Who};
use crate::crew_view::{self, gold, ink, on_gold, tinted};
use crate::master_call::{Ask, CallVoice};
use crate::master::{self, AgentLine, CallHandle, CallOutcome, MasterAction, Route};
use crate::master_jobs::{Board, Job, JobId, JobState};
use crate::master_memory::Memory;
use crate::master_run::{self, KnownProject};
use crate::settings::{self, Interrupt, Settings};
use crate::theme;
use crate::ui::{self, icon};
use crate::voice;
use crate::workspace::Workspace;

/// Animation key of the Master avatar (sidebar row).
pub const AVATAR_KEY: &str = "agentdeck:master";
/// The Master always wears golden Saturn.
pub const AVATAR_KIND: AvatarKind = AvatarKind::Saturn;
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
    Done,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FeedItem {
    User { text: String, spoken: bool },
    /// `tokens == 0`: answered locally.
    Master { text: String, tokens: u64, model: Option<&'static str>, spoken_ms: Option<u64> },
    /// "Message de agent"; no pane once its session is closed.
    From { pane: Option<usize>, title: String, text: String },
    /// Live card of a delegated job.
    Job { id: JobId },
    /// A finished voice call: its recap, and the transcript once unfolded.
    Call { recap: String, transcript: Vec<Turn>, open: bool },
    /// One-line chip: a message went to an agent, with the pane to jump to.
    Event { pane: Option<usize>, text: String },
    /// Sensitive actions waiting for a yes.
    Proposal { actions: Vec<MasterAction>, state: ProposalState },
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
    /// The transcript panel is open next to the call.
    pub transcript_open: bool,
    pub blocked: Option<String>,
    pub popover_open: bool,
    /// The settings were opened from the message field: they show above it, not under the header.
    popover_low: bool,
    /// Panes the Master launched or messaged: it follows and announces them.
    pub followed: HashSet<usize>,
    /// The agent last launched, written to or heard from: who "dis-lui" is about.
    pub(crate) latest: Option<usize>,
    /// An agent reported while the Master was closed.
    pub(crate) news: bool,
    /// How each piece of work ended since the Master last had nothing left to do.
    pub(crate) finished: Vec<(Option<JobId>, String)>,
    /// Hang up as soon as the current reply was heard.
    pub(crate) hang_up_next: bool,
    /// The last exchanges and finished work, kept when the app closes.
    pub(crate) memory: Memory,
    /// What the Master delegated.
    pub board: Board,
    /// Git repositories beside the open projects.
    pub(crate) neighbours: Vec<KnownProject>,
    /// Permission and effort of the panes the Master works in, to give back with them.
    pub(crate) lent: HashMap<usize, (PermissionLevel, String)>,
    /// The one-second refresh of the running times is on.
    pub(crate) ticking: bool,
    pub(crate) utterance: Option<voice::Utterance>,
    pub(crate) speaking: Option<(usize, Instant)>,
    /// Texts waiting behind the current utterance, with the feed item they belong to.
    queue: VecDeque<(Option<usize>, String)>,
    /// Voice sample from the settings.
    preview: Option<voice::Utterance>,
    pub(crate) scroll: ScrollHandle,
    /// The user scrolled up to read: new items no longer move the feed.
    away: bool,
    /// Something arrived below while they were reading.
    pub(crate) unseen: bool,
    /// Formatted text of the replies and agent messages, by feed index (items are only ever added).
    texts: HashMap<usize, Entity<TextViewState>>,
    pub(crate) drawer_scroll: ScrollHandle,
    /// Agent whose card is unfolded in the crew panel.
    pub(crate) crew_open: Option<Who>,
    pub(crate) crew_scroll: ScrollHandle,
    /// The user put the crew panel away.
    crew_hidden: bool,
    /// Items from here on arrived while the page was open: they slide in.
    fresh_from: usize,
    /// Generation of the model request in flight: a newer one (or a hang-up) drops older replies.
    pub(crate) ask_gen: u64,
    /// The latest model request.
    pub(crate) ask: Option<Ask>,
    /// Requests written while the Master was still answering the previous one.
    pub(crate) written: VecDeque<String>,
}

impl MasterState {
    pub(crate) fn with_memory(memory: Memory) -> Self {
        Self { memory, ..Self::default() }
    }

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
            self.master.news = false;
            self.master.fresh_from = self.master.feed.len();
            self.crew_stage.update(cx, |s, _| s.reset());
            self.master_discover(cx);
            self.master_input.update(cx, |s, cx| s.focus(window, cx));
        } else {
            self.master.popover_open = false;
        }
        cx.notify();
    }

    /// Open the page on the summary of the last finished work.
    pub(crate) fn master_show_summary(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The app was closed since: the chat is gone, the summary is not.
        if self.master.feed.is_empty()
            && let Some(summary) = master_run::saved_summary()
        {
            self.master_push(FeedItem::Master { text: summary, tokens: 0, model: None, spoken_ms: None }, cx);
        }
        if !self.master_open {
            self.toggle_master(window, cx);
        }
        self.settings_open = false;
        self.mission_control = false;
        self.master.away = false;
        self.master.unseen = false;
        cx.notify();
    }

    /// Start a message to the agent of `pane` in the Master's field.
    pub(crate) fn master_answer(&mut self, pane: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.master_input.update(cx, |s, cx| {
            s.set_value(format!("@{} ", pane + 1), window, cx);
            s.focus(window, cx);
        });
        self.master_show_field(window, cx);
        cx.notify();
    }

    /// Keep the running times on screen moving while there are any.
    pub(crate) fn master_tick(&mut self, cx: &mut Context<Self>) {
        if self.master.ticking {
            return;
        }
        self.master.ticking = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let on = this.update(cx, |ws, cx| {
                    ws.master.ticking = ws.master.in_call() || ws.master.board.active() > 0;
                    if ws.master.in_call() || ws.master_open {
                        cx.notify();
                    }
                    ws.master.ticking
                });
                if !on.unwrap_or(false) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(crate) fn master_push(&mut self, item: FeedItem, cx: &mut Context<Self>) -> usize {
        let ix = self.master.feed.len();
        if let FeedItem::Master { text, .. } | FeedItem::From { text, .. } = &item {
            let state = cx.new(|cx| TextViewState::markdown(text, cx).selectable(true));
            self.master.texts.insert(ix, state);
        }
        // Someone reading further up stays there, unless they are the one writing.
        if matches!(item, FeedItem::User { .. }) || below(&self.master.scroll) <= NEAR_END {
            self.master.away = false;
        }
        self.master.unseen = self.master.away;
        self.master.feed.push(item);
        cx.notify();
        ix
    }

    /// The feed was scrolled by hand: follow new items only from its very end.
    fn master_scrolled(&mut self, cx: &mut Context<Self>) {
        self.master.away = below(&self.master.scroll) > 1.;
        self.master.unseen &= self.master.away;
        cx.notify();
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
        self.master_input.update(cx, |s, cx| s.set_value("", window, cx));
        if self.master.in_call() {
            self.master_typed_turn(text, window, cx);
        } else {
            self.master_submit(text, false, window, cx);
        }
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
            Route::HangUp if self.master.in_call() => self.hangup_master_call(window, cx),
            Route::HangUp => self.master_say_local("Aucun appel en cours.".into(), speak, window, cx),
            Route::Status => {
                let waiting = self.master.board.waiting();
                let mut reply = master::status_briefing(&agents, &waiting);
                if agents.is_empty()
                    && waiting.is_empty()
                    && let Some(last) = self.master.memory.done.last()
                {
                    reply.push_str(&format!(" Dernier travail : {}", last.text));
                }
                self.master_say_local(reply, speak, window, cx);
            }
            Route::Stop(pane) => {
                let reply = match self.master_stop_pane(pane, cx) {
                    Ok(()) => format!("J'ai arrêté l'agent {}.", pane + 1),
                    Err(e) => e,
                };
                self.master_pump(window, cx);
                self.master_say_local(reply, speak, window, cx);
            }
            Route::StopAll => {
                let reply = match self.master_stop_all(window, cx) {
                    0 => "Rien n'est en cours.".into(),
                    1 => "C'est arrêté.".into(),
                    n => format!("J'ai arrêté les {n} tâches."),
                };
                self.master_say_local(reply, speak, window, cx);
            }
            Route::Merge(pane) => {
                let reply = match self.master_merge_pane(pane, window, cx) {
                    Ok(_) => "Je vérifie, puis je fusionne.".into(),
                    Err(e) => e,
                };
                self.master_say_local(reply, speak, window, cx);
            }
            Route::SendTo { pane, text } => {
                let reply = match self.master_send_to_pane(pane, text, false, cx) {
                    Ok(waits) => {
                        let line = agents.iter().find(|a| a.pane == pane);
                        let who = line.map(master::spoken_name).unwrap_or_else(|| format!("l'agent {}", pane + 1));
                        match waits {
                            false => format!("Transmis à {who}."),
                            true => format!("{} est occupé, je lui transmets dès qu'il a fini.", master::capitalize(&who)),
                        }
                    }
                    Err(e) => e,
                };
                self.master_say_local(reply, speak, window, cx);
            }
            // In a call the latest words replace the request; written ones are answered in turn.
            Route::Ask(request) if !speak && self.master.ask.as_ref().is_some_and(|a| !a.done) => {
                self.master.written.push_back(request);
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

    /// Answer without a model. The Master talks during a call only; elsewhere it writes.
    fn master_say_local(&mut self, text: String, speak: bool, window: &mut Window, cx: &mut Context<Self>) {
        let ix = self.master_record_reply(text.clone(), 0, None, cx);
        if speak && self.master.in_call() {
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
        let projects = self.master_projects();
        let selected = self
            .selected
            .and_then(|i| self.projects.get(i))
            .and_then(|e| projects.iter().position(|p| p.path == e.project.path));
        let memory = self.master.memory.clone();
        let waiting = self.master.board.waiting();
        let agents = agents.to_vec();
        let (req, known) = (request.clone(), projects.clone());
        let model = settings::resolve_master_model(&s.master_model, &s.default_claude_model);
        // One call at a time: an older one still running is of no use any more.
        self.master_cancel_ask();
        let ask_gen = self.master.ask_gen;
        let handle = CallHandle::default();
        self.master.ask = Some(Ask {
            request,
            handle: handle.clone(),
            previous: self.master.memory.exchanges.clone(),
            projects,
            selected,
            speak,
            live: self.master.in_call(),
            done: false,
            hushed: false,
            spoken: String::new(),
            turn: None,
            proposal: None,
            launched: Vec::new(),
        });
        self.master.status = MasterStatus::Thinking;
        cx.notify();
        let (sentences, mut said) = unbounded_channel::<String>();
        let task = cx.background_spawn(async move {
            let mut lines = master_run::lines(&known);
            let (listed, others) = master::pick_projects(&lines, selected, &agents, &req);
            // Branches come from git: read them off the main thread.
            for i in &listed {
                lines[*i].branch = agentdeck_core::worktree::current_branch(&known[*i].path).ok();
            }
            let described: Vec<_> = listed.iter().map(|i| lines[*i].clone()).collect();
            let selected = selected.map(|i| lines[i].key.as_str());
            let user = master::user_message(&described, &others, selected, &agents, &waiting, &memory, &req);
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

    fn master_reply_done(
        &mut self,
        ask_gen: u64,
        today: &str,
        model: &'static str,
        result: Result<CallOutcome, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.master_settle_reply(ask_gen, today, model, result, window, cx);
        let free = self.master.ask.as_ref().is_none_or(|a| a.done);
        if free && let Some(request) = self.master.written.pop_front() {
            let agents = self.agent_lines(cx);
            self.master_ask(request, self.master.in_call(), &agents, window, cx);
        }
    }

    /// The reply is complete: record it, run its actions, read what was not read yet.
    fn master_settle_reply(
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
        let (projects, selected) = (std::mem::take(&mut ask.projects), ask.selected);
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
        let (actions, question) = master_run::settle_projects(std::mem::take(&mut reply.actions), &projects, selected);
        if let Some(question) = question {
            // What the model announced holds only for what is left of its actions.
            reply.say = if actions.is_empty() { question } else { format!("{} {question}", reply.say) };
        }
        // Talked over: the transcript and the memory already hold what was heard.
        let mut ix = None;
        if !hushed {
            self.master.memory.remember((request, reply.say.clone(), false));
            ix = self.master_record_reply(reply.say.clone(), out.tokens, Some(model), cx);
            let turn = self.master.call.as_ref().and_then(|c| c.transcript.len().checked_sub(1));
            if ix.is_none()
                && let Some(ask) = self.master.ask.as_mut()
            {
                ask.turn = turn;
            }
        }
        let mut notes = Vec::new();
        if reply.confirm && !actions.is_empty() {
            if let Some(old) = self.master.pending_proposal() {
                self.cancel_proposal(old, cx);
            }
            let at = self.master_push(FeedItem::Proposal { actions, state: ProposalState::Pending }, cx);
            if let Some(ask) = self.master.ask.as_mut() {
                ask.proposal = Some(at);
            }
        } else if !actions.is_empty() {
            let (launched, problems) = self.master_execute(actions, window, cx);
            notes = problems;
            if let Some(ask) = self.master.ask.as_mut() {
                ask.launched = launched;
            }
        }
        let notes = notes.join(" ");
        if !notes.is_empty() {
            self.master_record_reply(notes.clone(), 0, None, cx);
        }
        if hushed {
            return;
        }
        let rest = if self.master.in_call() { master::unspoken(&reply.say, &spoken) } else { reply.say };
        let rest = format!("{rest} {notes}").trim().to_string();
        if speak && self.master.in_call() && !rest.is_empty() {
            self.master_speak_text(ix, rest, window, cx);
        } else {
            self.master_resume_listening(window, cx);
        }
    }

    /// The user said yes to the proposal at `ix`.
    pub fn run_proposal(&mut self, ix: usize, speak: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(FeedItem::Proposal { actions, state }) = self.master.feed.get_mut(ix) else { return };
        if *state != ProposalState::Pending {
            return;
        }
        *state = ProposalState::Done;
        let actions = actions.clone();
        let (_, problems) = self.master_execute(actions, window, cx);
        let reply = if problems.is_empty() { "C'est parti.".into() } else { problems.join(" ") };
        self.master_say_local(reply, speak, window, cx);
    }

    pub fn cancel_proposal(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(FeedItem::Proposal { state, .. }) = self.master.feed.get_mut(ix)
            && *state == ProposalState::Pending
        {
            *state = ProposalState::Cancelled;
            cx.notify();
        }
    }

    // ---- events from sessions -----------------------------------------------------------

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
        self.master_push(
            FeedItem::Approval { pane: ix, title, tool: tool.to_string(), description, request_id },
            cx,
        );
        if self.master.in_call()
            && settings::current().master_announce
            && let Some(line) = line
        {
            let text = master::approval_briefing(&line, tool);
            self.master_call_announce(text, window, cx);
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
        MasterStatus::Ready => gold(),
        MasterStatus::Listening => theme::red(),
        MasterStatus::Thinking => theme::violet(),
        MasterStatus::Speaking => theme::cyan(),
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

/// Model, voice and cap, over the page.
fn settings_popover(cx: &mut Context<Workspace>) -> Stateful<Div> {
    popover_card(cx).absolute().top(px(theme::TOPBAR_H - 2.)).right(px(12.))
}

/// The same settings, right above the message field and lined up with it.
fn settings_above_composer(cx: &mut Context<Workspace>) -> impl IntoElement {
    div().absolute().inset_0().v_flex().items_center().px_4().child(
        div()
            .w_full()
            .max_w(px(theme::CONTENT_MAX_W))
            .flex_1()
            .min_h_0()
            .v_flex()
            .justify_end()
            .items_start()
            .child(popover_card(cx)),
    )
}

fn popover_card(cx: &mut Context<Workspace>) -> Stateful<Div> {
    div()
        .id("master-popover")
        .w(px(360.))
        .max_h(px(560.))
        .overflow_y_scroll()
        .p_4()
        .occlude()
        .map(ui::floating)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(settings_body(cx))
}

fn page(cx: &mut Context<Workspace>) -> Stateful<Div> {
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
}

/// Narrowest page with room for the crew beside the thread.
const CREW_MIN_PAGE: f32 = 880.;
const CREW_MIN_W: f32 = 340.;
const CREW_MAX_W: f32 = 460.;

/// The Master starts to answer: what follows, up to the next request, is signed once.
fn starts_reply(prev: Option<&FeedItem>, item: &FeedItem) -> bool {
    matches!(item, FeedItem::Master { .. }) && !matches!(prev, Some(FeedItem::Master { .. }))
}

fn signature() -> Div {
    div()
        .h_flex()
        .items_center()
        .gap_1p5()
        .pb_1p5()
        .child(avatar::render_at(AVATAR_KIND, avatar::AvatarPose::default(), AvatarCue::None, 22.))
        .child(div().text_size(px(theme::TEXT_SMALL)).font_weight(FontWeight::MEDIUM).text_color(ink(gold())).child("Master"))
}

/// Distance from the end under which a new item still scrolls into view.
const NEAR_END: f32 = 60.;
/// Distance from the end from which the way back is offered.
const FAR_FROM_END: f32 = 160.;

/// How much of the feed is hidden below the visible part.
fn below(scroll: &ScrollHandle) -> f32 {
    f32::from(scroll.max_offset().y + scroll.offset().y)
}

/// Space above an item: a request opens a new block, what belongs together stays close.
fn gap_above(prev: Option<&FeedItem>, item: &FeedItem) -> f32 {
    match (prev, item) {
        (None, _) => 0.,
        (_, FeedItem::User { .. }) => 28.,
        (Some(FeedItem::Event { .. }), FeedItem::Event { .. }) => 0.,
        (Some(FeedItem::Job { .. }), FeedItem::Job { .. }) => 6.,
        // The row of actions under a reply already leaves some air.
        (Some(FeedItem::Master { .. }), _) => 4.,
        _ => 16.,
    }
}

/// Back to the latest items, over the bottom of the feed.
fn latest_button(unseen: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    div().absolute().bottom(px(10.)).left_0().right_0().h_flex().justify_center().child(
        div()
            .id("master-latest")
            .debug_selector(|| "master-latest".into())
            .occlude()
            .h(px(30.))
            .pl_2p5()
            .pr_3()
            .rounded_full()
            .h_flex()
            .items_center()
            .gap_1p5()
            .cursor_pointer()
            .bg(theme::bg_raised())
            .border_1()
            .border_color(theme::border_strong())
            .shadow_md()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(if unseen { theme::text() } else { theme::text_muted() })
            .hover(|d| d.text_color(theme::text()))
            .on_click(cx.listener(|this, _, _, cx| {
                this.master.away = false;
                this.master.unseen = false;
                cx.notify();
            }))
            .child(icon("arrow-down").size_3p5())
            .child(if unseen { "Nouveaux messages" } else { "Derniers messages" }),
    )
}

pub fn render(ws: &Workspace, window: &Window, cx: &mut Context<Workspace>) -> AnyElement {
    let m = &ws.master;
    if m.in_call() {
        return page(cx)
            .child(crate::call_view::call_page(ws, window, cx))
            .when(m.popover_open, |d| d.child(settings_popover(cx)))
            .into_any_element();
    }
    let members = ws.crew(cx);
    let page_w = f32::from(window.bounds().size.width) - if ws.sidebar_visible { ws.sidebar_width } else { 0. };
    let page_h = f32::from(window.bounds().size.height);
    let wide = page_w >= CREW_MIN_PAGE;
    let show_panel = wide && !members.is_empty() && !m.crew_hidden;
    // The Master and its cats are always on the page: beside the thread with the cards of the
    // agents, filling an empty thread, or in a band above it.
    let welcome = m.feed.is_empty() && !show_panel;
    let band = !m.feed.is_empty() && !show_panel;
    let welcome_h = (page_h * 0.4).clamp(220., 380.);
    {
        let phase = match m.status {
            MasterStatus::Thinking => Some(Phase::Thinking),
            MasterStatus::Speaking => Some(Phase::Writing),
            _ => m.pending_proposal().map(|_| Phase::Waiting),
        };
        let (crew, pose, open) = (if members.is_empty() { ws.crew_guests() } else { crew::on_stage(&members) }, ws.avatar_pose(AVATAR_KEY), m.crew_open.clone());
        let now = cx.background_executor().now();
        ws.crew_stage.update(cx, |s, _| {
            s.around(None, welcome && welcome_h < 345.);
            if !show_panel {
                let width = page_w.min(theme::CONTENT_MAX_W) - 48.;
                s.alone(band.then_some(width), if band { crew_view::BAND_H } else { welcome_h });
            }
            s.sync(crew, phase, pose, open, now);
        });
    }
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
                ui::icon_button("master-show-sidebar", "panel-left", "Afficher la barre latérale  ⌘B")
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
        })
        .child(
            div()
                .h_flex()
                .items_center()
                .gap_2()
                .child(div().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child("Master"))
                // At rest there is nothing to say: the pill only shows an activity.
                .when(m.status != MasterStatus::Ready, |d| {
                    d.child(
                        div()
                            .h(px(20.))
                            .px_2()
                            .rounded_full()
                            .h_flex()
                            .items_center()
                            .gap_1p5()
                            .bg(status_color(m.status).opacity(0.14))
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(ink(status_color(m.status)))
                            .child(ui::dot(status_color(m.status), 6.))
                            .child(m.status.label()),
                    )
                }),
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
                    this.master.popover_low = false;
                    cx.stop_propagation();
                    cx.notify();
                }))
                .tooltip(ui::tip("Réglages du Master"))
                .child(icon("audio-lines").size_3p5())
                .child(voice_chip_label())
                .child(div().text_color(theme::text_faint()).child("·"))
                .child(model.label)
                .child(icon("chevron-down").size_3()),
        )
        .when(!members.is_empty() && wide, |d| {
            let label = if m.crew_hidden { "Afficher l'équipe" } else { "Masquer l'équipe" };
            d.child(
                ui::icon_button("master-crew", "users", label)
                    .debug_selector(|| "master-crew".into())
                    .when(!m.crew_hidden, |d| d.text_color(ink(gold())))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.master.crew_hidden = !this.master.crew_hidden;
                        this.crew_stage.update(cx, |s, _| s.reset());
                        cx.notify();
                    })),
            )
        })
        .child(
            ui::icon_button("master-close", "x", "Fermer le Master  ⌘⇧M")
                .on_click(cx.listener(|this, _, window, cx| this.toggle_master(window, cx))),
        );

    let feed: AnyElement = if m.feed.is_empty() {
        empty_state(ws, welcome.then_some(welcome_h), cx).into_any_element()
    } else {
        if !m.away {
            m.scroll.scroll_to_bottom();
        }
        // Text lines up with the text of the message field below.
        let mut col = div().v_flex().w_full().max_w(px(theme::CONTENT_MAX_W)).px_6().pt_6().pb_4();
        let last_reply = m.feed.iter().rposition(|i| matches!(i, FeedItem::Master { .. }));
        let mut prev = None;
        for (ix, item) in m.feed.iter().enumerate() {
            let row = render_item(ws, ix, item, last_reply == Some(ix), cx);
            let row = div().w_full().pt(px(gap_above(prev, item))).when(starts_reply(prev, item), |d| d.child(signature())).child(row);
            col = col.child(if ix < m.fresh_from {
                row.into_any_element()
            } else {
                // Moved without touching the layout: following the end of the feed stays exact.
                row.relative()
                    .with_animation(
                        ("master-arrival", ix),
                        Animation::new(Duration::from_millis(420)).with_easing(ease_out_quint()),
                        |el, a| el.opacity(a).top(px(14. * (1. - a))),
                    )
                    .into_any_element()
            });
            prev = Some(item);
        }
        div()
            .id("master-feed")
            .debug_selector(|| "master-feed".into())
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&m.scroll)
            // Once the feed itself has moved.
            .on_scroll(cx.listener(|_, _, window, cx| {
                cx.defer_in(window, |this, _, cx| this.master_scrolled(cx));
            }))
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

    // The Master's colour falls from the top of the page and follows what it does.
    let wash = status_color(m.status);
    let thread = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .v_flex()
        .when(band, |d| {
            d.child(
                div()
                    .debug_selector(|| "crew-band".into())
                    .flex_none()
                    .w_full()
                    .h_flex()
                    .justify_center()
                    .border_b_1()
                    .border_color(theme::border_faint())
                    .child(ws.crew_stage.clone()),
            )
        })
        .child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .child(feed)
                .when(m.away && !m.feed.is_empty() && (m.unseen || below(&m.scroll) > FAR_FROM_END), |d| d.child(latest_button(m.unseen, cx)))
                .when(m.popover_open && m.popover_low, |d| d.child(settings_above_composer(cx))),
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
        .child(composer(ws, window, cx));

    page(cx)
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(260.))
                .bg(linear_gradient(180., linear_color_stop(wash.opacity(0.13), 0.), linear_color_stop(wash.opacity(0.), 1.)))
                .with_animation(
                    ElementId::Name(format!("master-wash-{:?}", m.status).into()),
                    Animation::new(Duration::from_millis(600)).with_easing(ease_in_out),
                    |el, a| el.opacity(0.25 + 0.75 * a),
                ),
        )
        .child(header)
        .child(div().relative().flex_1().min_h_0().flex().child(thread).when(show_panel, |d| {
            let width = (page_w * 0.36).clamp(CREW_MIN_W, CREW_MAX_W);
            // The cards keep at least half of the height.
            let stage_h = (page_h * 0.42).clamp(310., 390.);
            d.child(crew_view::panel(ws, &members, width, stage_h, cx))
        }))
        .when(m.popover_open && !m.popover_low, |d| d.child(settings_popover(cx)))
        .into_any_element()
}

/// `stage`: height of the stage, when it is not in the panel beside.
fn empty_state(ws: &Workspace, stage: Option<f32>, cx: &mut Context<Workspace>) -> impl IntoElement {
    let examples = [
        ("wrench", theme::blue(), "Corrige le bug de connexion et ajoute un mode sombre"),
        ("activity", theme::cyan(), "Fais le point sur les agents"),
        ("shuffle", theme::claude_orange(), "Arrête l'agent 1 et fais plutôt les tests"),
    ];
    let examples = examples.into_iter().enumerate().map(|(i, (glyph, color, text))| {
        div()
            .id(("master-example", i))
            .w_full()
            .min_h(px(44.))
            .pl_2()
            .pr_3()
            .py_1p5()
            .rounded(px(theme::RADIUS_CARD))
            .h_flex()
            .items_center()
            .gap_3()
            .border_1()
            .border_color(theme::border())
            .cursor_pointer()
            .text_size(px(theme::TEXT_UI))
            .text_color(theme::text_muted())
            .hover(move |d| d.bg(color.opacity(0.1)).border_color(color.opacity(0.4)).text_color(theme::text()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.master_input.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
                this.master_input.update(cx, |s, cx| s.focus(window, cx));
            }))
            .child(crew_view::tile(glyph, color))
            .child(div().flex_1().min_w_0().child(text))
            .child(icon("arrow-up-right").size_3p5().flex_none().text_color(theme::text_faint()))
    });
    let top = match stage {
        Some(height) => div().flex_none().w_full().max_w(px(560.)).h(px(height)).child(ws.crew_stage.clone()).into_any_element(),
        None => avatar::render_at(AVATAR_KIND, ws.avatar_pose(AVATAR_KEY), AvatarCue::None, 64.).into_any_element(),
    };
    div()
        .id("master-welcome")
        .size_full()
        .overflow_y_scroll()
        .v_flex()
        .items_center()
        .justify_center()
        .px_6()
        .child(top)
        .child(div().pt_4().text_size(px(20.)).font_weight(FontWeight::MEDIUM).child("Que veux-tu confier au Master ?"))
        .child(
            div()
                .pt_2()
                .max_w(px(420.))
                .text_center()
                .text_size(px(theme::TEXT_CHAT))
                .line_height(relative(1.5))
                .text_color(theme::text_muted())
                .child("Il délègue à tes agents sur tous tes projets, dans le dossier et sur la branche en cours, puis te prévient quand c'est fini."),
        )
        .child(div().pt_6().w_full().max_w(px(440.)).v_flex().gap_1p5().children(examples))
}

/// Number of an agent: how the user names it, aloud or in writing.
pub(crate) fn agent_number(pane: usize) -> Div {
    div()
        .flex_none()
        .min_w(px(18.))
        .h(px(18.))
        .px_1()
        .rounded(px(theme::RADIUS_SM))
        .h_flex()
        .items_center()
        .justify_center()
        .bg(theme::bg_hover())
        .font_family(theme::MONO)
        .text_size(px(theme::TEXT_TINY))
        .text_color(theme::text_muted())
        .child((pane + 1).to_string())
}

/// One line about an agent; clickable (jumps to the pane) when `pane` is set.
fn marker(ix: usize, glyph: &str, lead: &str, pane: Option<usize>, detail: &str, cx: &mut Context<Workspace>) -> impl IntoElement {
    let detail = crate::session::one_line(detail, 90);
    div().w_full().h_flex().child(
        div()
            .id(("master-event", ix))
            // The icon lines up with the text; the hover fill sticks out.
            .mx(px(-8.))
            .min_w_0()
            .h_flex()
            .items_center()
            .gap_2()
            .px_2()
            .h(px(26.))
            .rounded(px(theme::RADIUS_CONTROL))
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::text_muted())
            .when_some(pane, |d, pane| {
                d.cursor_pointer()
                    .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.master_open = false;
                        this.jump_to_pane(pane, window, cx);
                    }))
            })
            .child(icon(glyph).size_3p5().flex_none())
            .child(div().flex_none().child(lead.to_string()))
            .child(div().min_w_0().truncate().text_color(theme::text()).child(detail)),
    )
}

/// What an agent reports: who, then its words. The heading opens its chat.
fn agent_message(ws: &Workspace, ix: usize, pane: Option<usize>, title: &str, text: &str, cx: &mut Context<Workspace>) -> impl IntoElement {
    // The cat of its project; a closed agent keeps one of its own.
    let cat = pane
        .and_then(|p| ws.panes.get(p))
        .and_then(|p| p.read(cx).project.as_ref().map(|p| avatar::project_avatar_key(&p.path.to_string_lossy(), &p.name)))
        .unwrap_or_else(|| title.to_string());
    tinted(card(), theme::green())
        .gap_1p5()
        .px_4()
        .py_3()
        .child(
            div()
                .id(("master-from", ix))
                .h_flex()
                .items_center()
                .gap_2()
                .min_w_0()
                .text_size(px(theme::TEXT_UI))
                .child(avatar::render_at(avatar::avatar_for_key(&cat), crate::working::face_pose(Phase::Done, 0.), AvatarCue::None, 26.))
                .when_some(pane, |d, pane| {
                    d.cursor_pointer()
                        .tooltip(ui::tip("Ouvrir l'agent"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.master_open = false;
                            this.jump_to_pane(pane, window, cx);
                        }))
                        .child(agent_number(pane))
                })
                .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(title.to_string()))
                .when(pane.is_some(), |d| {
                    d.child(icon("arrow-up-right").size_3p5().flex_none().text_color(theme::text_muted()))
                }),
        )
        .child(formatted(ws, ix, text))
        .when_some(pane, |d, pane| {
            d.child(
                div().h_flex().ml(px(-10.)).child(
                    ghost_button(("master-answer", ix), "Répondre")
                        .debug_selector(|| format!("master-answer-{}", pane + 1))
                        .on_click(cx.listener(move |this, _, window, cx| this.master_answer(pane, window, cx))),
                ),
            )
        })
}

/// Text of item `ix` with its formatting, selectable.
fn formatted(ws: &Workspace, ix: usize, text: &str) -> AnyElement {
    match ws.master.texts.get(&ix) {
        Some(state) => {
            let folder = ws.selected.and_then(|i| ws.projects.get(i)).map(|e| e.project.path.clone());
            crate::messages::markdown_block(state.clone(), folder)
        }
        None => div().w_full().text_size(px(theme::TEXT_CHAT)).line_height(relative(theme::LINE_CHAT)).child(text.to_string()).into_any_element(),
    }
}

fn copy_button(id: (&'static str, usize), text: &str) -> Stateful<Div> {
    let text = text.to_string();
    ui::icon_button(id, "copy", "Copier")
        .size(px(26.))
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))
}

/// `latest`: the last reply keeps its actions in view, the others show them on hover.
fn render_item(ws: &Workspace, ix: usize, item: &FeedItem, latest: bool, cx: &mut Context<Workspace>) -> AnyElement {
    match item {
        FeedItem::User { text, spoken } => {
            let style = settings::user_bubble();
            div()
                .group("master-request")
                .w_full()
                .v_flex()
                .items_end()
                .gap_1()
                .child(
                    div()
                        .max_w(relative(0.85))
                        .h_flex()
                        .items_end()
                        .gap_1p5()
                        .child(
                            copy_button(("master-copy-request", ix), text)
                                .invisible()
                                .group_hover("master-request", |d| d.visible()),
                        )
                        .child(
                            crate::messages::user_bubble(div(), style, theme::is_dark())
                                .min_w_0()
                                .text_size(px(theme::TEXT_CHAT))
                                .line_height(relative(theme::LINE_CHAT))
                                .child(text.clone()),
                        ),
                )
                .when(*spoken, |d| {
                    d.child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_1()
                            .text_size(px(theme::TEXT_TINY))
                            .text_color(theme::text_muted())
                            .child(icon("mic").size_3())
                            .child("Dicté"),
                    )
                })
                .into_any_element()
        }
        FeedItem::Master { text, tokens, model, spoken_ms } => {
            let playing = ws.master.speaking.is_some_and(|(i, _)| i == ix);
            // Local answers are free: nothing to say about them.
            let cost = (*tokens > 0).then(|| {
                let tokens = format!("{} tokens", master::tokens_label(*tokens));
                model.map(|m| format!("{m} · {tokens}")).unwrap_or(tokens)
            });
            let voice_label = if playing {
                "Lecture…".to_string()
            } else {
                spoken_ms.map(duration_label).unwrap_or_else(|| "Écouter".into())
            };
            div()
                .group("master-reply")
                .w_full()
                .v_flex()
                .gap_1()
                .child(formatted(ws, ix, text))
                .child(
                    div()
                        // The first icon lines up with the text above.
                        .ml(px(-6.))
                        .h_flex()
                        .items_center()
                        .gap_1()
                        .when(!latest && !playing, |d| d.invisible().group_hover("master-reply", |d| d.visible()))
                        .child(copy_button(("master-copy", ix), text))
                        .child(
                            div()
                                .id(("master-replay", ix))
                                .h_flex()
                                .items_center()
                                .gap_1()
                                .h(px(26.))
                                .px_1p5()
                                .rounded(px(theme::RADIUS_CONTROL))
                                .cursor_pointer()
                                .text_size(px(theme::TEXT_SMALL))
                                .text_color(if playing { theme::primary() } else { theme::text_muted() })
                                .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
                                .tooltip(ui::tip("Lire ou arrêter la réponse"))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this.master.speaking.is_some_and(|(i, _)| i == ix) {
                                        this.master_stop_speaking(cx);
                                    } else {
                                        this.master_stop_speaking(cx);
                                        this.master_speak(ix, window, cx);
                                    }
                                }))
                                .child(if playing {
                                    ui::stop_glyph(9., theme::text_muted()).into_any_element()
                                } else {
                                    icon("audio-lines").size_3p5().into_any_element()
                                })
                                .child(voice_label),
                        )
                        .when_some(cost, |d, cost| {
                            d.child(div().pl_1().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(cost))
                        }),
                )
                .into_any_element()
        }
        FeedItem::Job { id } => match ws.master.board.get(*id) {
            Some(job) => job_card(job, cx).into_any_element(),
            None => div().into_any_element(),
        },
        FeedItem::Call { recap, transcript, open } => call_card(ix, recap, transcript, *open, cx).into_any_element(),
        FeedItem::From { pane, title, text } => agent_message(ws, ix, *pane, title, text, cx).into_any_element(),
        FeedItem::Event { pane, text } => marker(ix, "send", "Message envoyé", *pane, text, cx).into_any_element(),
        FeedItem::Proposal { actions, state } => proposal_card(ix, actions, state, cx).into_any_element(),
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
            .child(div().flex_1().min_w_0().line_height(relative(1.5)).child(e.clone()))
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

/// What a sensitive action would do, in one line, and the brief it carries.
fn action_label(action: &MasterAction) -> (String, Option<String>) {
    match action {
        MasterAction::Launch { title, project, prompt, .. } => {
            let project = project.as_deref().and_then(|p| std::path::Path::new(p).file_name()).map(|n| n.to_string_lossy());
            let place = project.map(|p| format!(" · {p}")).unwrap_or_default();
            (format!("{title}{place}"), Some(prompt.clone()))
        }
        MasterAction::Send { pane, prompt, .. } => (format!("Message pour l'agent {}", pane + 1), Some(prompt.clone())),
        MasterAction::Stop { pane } => (format!("Arrêter l'agent {}", pane + 1), None),
        MasterAction::HangUp => ("Raccrocher".into(), None),
        MasterAction::Merge { pane } => (format!("Fusionner l'agent {}", pane + 1), None),
    }
}

/// Yes / no of a pending proposal; shared with the call page.
pub(crate) fn proposal_buttons(ix: usize, hint: &'static str, cx: &mut Context<Workspace>) -> Div {
    div()
        .h_flex()
        .items_center()
        .gap_2()
        .child(
            primary_button(("master-run", ix), "Oui, vas-y")
                .on_click(cx.listener(move |this, _, window, cx| this.run_proposal(ix, false, window, cx))),
        )
        .child(ghost_button(("master-cancel", ix), "Annuler").on_click(cx.listener(move |this, _, _, cx| this.cancel_proposal(ix, cx))))
        .child(div().text_size(px(theme::TEXT_TINY)).text_color(theme::text_faint()).child(hint))
}

fn proposal_card(ix: usize, actions: &[MasterAction], state: &ProposalState, cx: &mut Context<Workspace>) -> impl IntoElement {
    let note = |text: &'static str| div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child(text);
    let tone = if *state == ProposalState::Pending { theme::amber() } else { theme::text_faint() };
    let mut body = tinted(card(), tone).when(*state != ProposalState::Pending, |d| d.opacity(0.72)).child(
        div()
            .h_flex()
            .items_center()
            .gap_2()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::text_muted())
            .child(icon("shield-alert").size_3p5().text_color(theme::amber()))
            .child("Action sensible, à confirmer"),
    );
    for action in actions {
        let (label, prompt) = action_label(action);
        body = body.child(
            div()
                .v_flex()
                .gap_1()
                .child(div().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child(label))
                .when_some(prompt, |d, p| {
                    d.child(div().text_size(px(theme::TEXT_SMALL)).line_height(relative(1.5)).text_color(theme::text_muted()).child(p))
                }),
        );
    }
    body.child(match state {
        ProposalState::Pending => proposal_buttons(ix, "ou écris « oui »", cx),
        ProposalState::Done => note("Lancé"),
        ProposalState::Cancelled => note("Annulé"),
    })
}

/// Colour of a job's state.
pub(crate) fn job_color(state: &JobState) -> Hsla {
    match state {
        JobState::Queued | JobState::Stopped => theme::text_faint(),
        JobState::Starting => theme::violet(),
        JobState::Running => theme::blue(),
        JobState::Checking { .. } | JobState::ToMerge { .. } => theme::amber(),
        JobState::Merged { .. } | JobState::Done => theme::green(),
        JobState::Failed { .. } => theme::red(),
    }
}

/// State of a job as a small sign. Each state has its own shape, not only its own colour.
fn job_sign(job: &Job) -> impl IntoElement {
    let color = job_color(&job.state);
    let sign = match &job.state {
        JobState::Queued => div().size(px(8.)).rounded_full().border_1().border_color(color).into_any_element(),
        JobState::Starting | JobState::Running | JobState::Checking { .. } => ui::dot(color, 8.)
            .with_animation(
                ("job-pulse", job.id as usize),
                Animation::new(Duration::from_millis(1_600)).repeat().with_easing(pulsating_between(0.4, 1.0)),
                |el, a| el.opacity(a),
            )
            .into_any_element(),
        JobState::ToMerge { .. } => icon("git-merge").size_3p5().text_color(color).into_any_element(),
        JobState::Merged { .. } | JobState::Done => icon("check").size_3p5().text_color(color).into_any_element(),
        JobState::Failed { .. } => icon("x").size_3p5().text_color(color).into_any_element(),
        JobState::Stopped => ui::stop_glyph(8., color).into_any_element(),
    };
    div()
        .flex_none()
        .size(px(JOB_LINE))
        .h_flex()
        .items_center()
        .justify_center()
        .debug_selector(|| format!("job-sign-{}", job.id))
        .child(sign)
}

/// Height of the first line of a job: its sign, number and title are centred on it.
const JOB_LINE: f32 = 20.;

/// Quiet action of a job; the glyph follows the text colour on hover.
fn job_action(id: (&'static str, usize), glyph: impl IntoElement, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .group("job-action")
        .h(px(28.))
        .px_2p5()
        .flex_none()
        .rounded(px(theme::RADIUS_CONTROL))
        .h_flex()
        .items_center()
        .gap_1p5()
        .cursor_pointer()
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::text_muted())
        .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text()))
        .child(glyph)
        .child(label)
}

/// Where a job runs, and the model and reasoning the user asked for: "app · main · Opus 5.6 · Élevé".
pub(crate) fn job_place(job: &Job) -> String {
    let b = &job.brief;
    let on = job.on.clone().or_else(|| b.branch.clone()).or_else(|| b.isolated.then(|| "copie isolée".into()));
    let mut parts = vec![b.project_name.clone()];
    parts.extend(on);
    parts.extend(b.model.as_deref().map(master::agent_model_label));
    parts.extend(b.effort.map(|e| crate::chat_pane::effort_label(e).to_string()));
    parts.join(" · ")
}

/// Checking again after red tests, or merging what waits.
pub(crate) fn merge_label(job: &Job) -> Option<&'static str> {
    match &job.state {
        JobState::ToMerge { .. } => Some("Fusionner"),
        JobState::Failed { .. } if job.worktree.is_some() => Some("Revérifier"),
        _ => None,
    }
}

/// One delegated job: state, number, project, running time, and what can be done about it.
pub(crate) fn job_row(job: &Job, cx: &mut Context<Workspace>) -> Div {
    let (id, key, pane) = (job.id, job.id as usize, job.pane);
    let merge = merge_label(job);
    let state_color = match &job.state {
        JobState::ToMerge { .. } | JobState::Failed { .. } => job_color(&job.state),
        _ => theme::text_muted(),
    };
    let title = div()
        .h(px(JOB_LINE))
        .h_flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .text_size(px(theme::TEXT_UI))
        .when_some(pane, |d, pane| {
            d.child(agent_number(pane).debug_selector(|| format!("job-number-{}", job.id)))
        })
        .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).child(job.brief.title.clone()))
        .child(div().min_w_0().truncate().text_color(theme::text_faint()).child(job_place(job)));
    let state = div()
        .h_flex()
        .items_center()
        .gap_2()
        .min_w_0()
        .text_size(px(theme::TEXT_SMALL))
        .child(div().min_w_0().truncate().text_color(state_color).child(master::capitalize(&job.state.label())))
        .when_some(job.secs(), |d, secs| {
            d.child(
                div()
                    .flex_none()
                    .font_family(theme::MONO)
                    .text_size(px(theme::TEXT_TINY))
                    .text_color(theme::text_faint())
                    .child(voice::format_call_timer(secs)),
            )
        });
    div()
        .w_full()
        .min_w_0()
        .h_flex()
        .items_center()
        .gap_4()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .h_flex()
                .items_start()
                .gap_2p5()
                .child(job_sign(job))
                .child(div().flex_1().min_w_0().v_flex().gap_0p5().child(title).child(state)),
        )
        .child(
            div()
                .flex_none()
                .h_flex()
                .items_center()
                .gap_1()
                .when(!job.state.settled(), |d| {
                    let square = ui::stop_glyph(9., theme::text_muted()).group_hover("job-action", |d| d.bg(theme::red()))
                        .debug_selector(|| format!("job-stop-{id}"));
                    d.child(
                        job_action(("job-stop", key), square, "Arrêter")
                            .on_click(cx.listener(move |this, _, window, cx| this.master_stop_job(id, window, cx))),
                    )
                })
                .when_some(pane.filter(|_| job.state != JobState::Starting), |d, pane| {
                    d.child(job_action(("job-open", key), icon("arrow-up-right").size_3p5(), "Ouvrir").on_click(cx.listener(
                        move |this, _, window, cx| {
                            this.master_open = false;
                            this.jump_to_pane(pane, window, cx);
                        },
                    )))
                })
                .when_some(merge.filter(|_| pane.is_some()), |d, label| {
                    d.child(
                        primary_button(("job-merge", key), label)
                            .on_click(cx.listener(move |this, _, window, cx| this.master_merge_job(id, window, cx))),
                    )
                }),
        )
}

fn job_card(job: &Job, cx: &mut Context<Workspace>) -> impl IntoElement {
    tinted(card(), job_color(&job.state)).gap_2().py_2p5().pl_3().pr_2().child(job_row(job, cx))
}

/// "Appel vocal" with its recap; a click unfolds what was said.
fn call_card(ix: usize, recap: &str, transcript: &[Turn], open: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    let empty = transcript.is_empty();
    card()
        .p_3()
        .when(!empty, |d| d.hover(|d| d.border_color(theme::border_strong())))
        .child(
            div()
                .id(("master-call-card", ix))
                .h_flex()
                .items_center()
                .gap_3()
                .when(!empty, |d| {
                    d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(FeedItem::Call { open, .. }) = this.master.feed.get_mut(ix) {
                            *open = !*open;
                            // Keep the card in place while it unfolds.
                            this.master.away = true;
                            cx.notify();
                        }
                    }))
                })
                .child(
                    div()
                        .flex_none()
                        .size(px(32.))
                        .rounded_full()
                        .h_flex()
                        .items_center()
                        .justify_center()
                        .bg(gold().opacity(0.14))
                        .child(icon("phone").size_3p5().text_color(ink(gold()))),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .v_flex()
                        .gap_0p5()
                        .child(div().text_size(px(theme::TEXT_UI)).font_weight(FontWeight::MEDIUM).child("Appel vocal"))
                        .child(div().truncate().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_muted()).child(recap.to_string())),
                )
                .when(!empty, |d| {
                    d.child(icon(if open { "chevron-down" } else { "chevron-right" }).size_3p5().flex_none().text_color(theme::text_muted()))
                }),
        )
        .when(open, |d| d.child(div().pt_3().border_t_1().border_color(theme::border_faint()).v_flex().gap_3().children(transcript.iter().map(crate::call_view::turn_line))))
}

fn approval_card(ix: usize, pane: usize, title: &str, tool: &str, description: &str, live: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    tinted(card(), if live { theme::amber() } else { theme::text_faint() })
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
                        .child(format!("ou écris « autorise l'agent {} »", pane + 1)),
                )
        } else {
            div().text_size(px(theme::TEXT_SMALL)).text_color(theme::text_faint()).child("Traitée")
        })
}

fn composer(ws: &Workspace, window: &Window, cx: &mut Context<Workspace>) -> impl IntoElement {
    let m = &ws.master;
    let has_text = !ws.master_input.read(cx).value().trim().is_empty();
    // Opens the Master settings (model, voice, sounds, cap).
    let plus = ui::icon_button("master-plus", "settings", "Réglages du Master").on_mouse_down(
        MouseButton::Left,
        cx.listener(|this, _, _, cx| {
            this.master.popover_open = !this.master.popover_open;
            this.master.popover_low = true;
            cx.stop_propagation();
            cx.notify();
        }),
    );

    let call = ui::icon_button(
        "master-voice-mode",
        "phone",
        "Démarrer un appel vocal",
    )
    .on_click(cx.listener(|this, _, window, cx| this.master_call_toggle(window, cx)));

    let send = if has_text {
        ui::composer_action("master-send", "arrow-up", "Envoyer  ↵", gold())
            .text_color(on_gold())
            .on_click(cx.listener(|this, _, window, cx| this.master_send_input(window, cx)))
    } else {
        ui::icon_button("master-send", "arrow-up", "Écris un message pour l'envoyer")
            .cursor_default()
            .bg(theme::white(0.05))
            .text_color(theme::text_faint())
    };

    // Same card as the chat composer. A click anywhere on it goes to the text.
    let focused = ws.master_input.read(cx).focus_handle(cx).is_focused(window);
    let card = ui::composer_card(focused)
        .when(focused, |d| d.border_color(gold().opacity(0.55)))
        .id("master-composer")
        .cursor_text()
        .on_click(cx.listener(|this, _, window, cx| {
            if !this.master.in_call() {
                this.master_input.update(cx, |s, cx| s.focus(window, cx));
            }
        }))
        .child(
            div()
                .w_full()
                .min_h(px(32.))
                .child(Textarea::new(&ws.master_input).appearance(false).bordered(false)),
        )
        .child(div().w_full().h_flex().items_center().gap_1().child(plus).child(call).child(div().flex_1()).child(send));

    let stack = div()
        .w_full()
        .v_flex()
        .gap(px(6.))
        .child(card)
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
            .min_w_0()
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
                .flex_none()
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
                .child(div().flex().child(models)),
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
        .child(div().v_flex().gap_2().child(section("Vitesse de lecture", None)).child(div().flex().child(speeds)))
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
                    Some("En appel, dire quand un agent finit ou demande une validation. Hors appel, le Master écrit seulement.".into()),
                ))
                .child(ui::switch(announce)),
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
                .child(div().flex().child(caps)),
        )
}

#[cfg(test)]
mod tests {
    // Explicit imports: a glob would pull in gpui's own `test` attribute.
    use super::{gap_above, sink, turn_of, FeedItem, MasterAction, Memory, ProposalState, Sink};
    use crate::call::Speaker;

    fn user() -> FeedItem {
        FeedItem::User { text: "lance un agent".into(), spoken: true }
    }
    fn master() -> FeedItem {
        FeedItem::Master { text: "Compris.".into(), tokens: 0, model: None, spoken_ms: None }
    }
    fn event() -> FeedItem {
        FeedItem::Event { pane: Some(0), text: "Agent 1".into() }
    }

    #[test]
    fn in_a_call_turns_go_to_the_transcript() {
        assert_eq!(sink(true, &user()), Sink::Transcript);
        assert_eq!(sink(true, &master()), Sink::Transcript);
    }

    #[test]
    fn in_a_call_actionable_items_stay_in_the_feed() {
        let actions = vec![MasterAction::Send { pane: 0, prompt: "go".into(), now: false }];
        for item in [
            event(),
            FeedItem::Job { id: 1 },
            FeedItem::Call { recap: "Appel terminé".into(), transcript: vec![], open: false },
            FeedItem::Error("boom".into()),
            FeedItem::Approval { pane: 0, title: "t".into(), tool: "Bash".into(), description: String::new(), request_id: "r".into() },
            FeedItem::Proposal { actions, state: ProposalState::Pending },
        ] {
            assert_eq!(sink(true, &item), Sink::Feed, "{item:?}");
        }
    }

    #[test]
    fn outside_a_call_everything_is_in_the_feed() {
        for item in [user(), master(), event()] {
            assert_eq!(sink(false, &item), Sink::Feed);
        }
    }

    #[test]
    fn only_spoken_items_have_a_turn() {
        assert_eq!(turn_of(&user()).map(|t| t.who), Some(Speaker::User));
        assert_eq!(turn_of(&master()).map(|t| t.who), Some(Speaker::Master));
        assert!(turn_of(&event()).is_none());
    }

    #[test]
    fn only_the_last_exchanges_are_remembered() {
        let mut m = Memory::default();
        for i in 0..7 {
            m.remember((format!("{i}"), String::new(), false));
        }
        assert_eq!(m.exchanges.iter().map(|e| e.0.as_str()).collect::<Vec<_>>(), ["3", "4", "5", "6"]);
    }

    #[test]
    fn a_request_opens_a_block_and_jobs_stay_together() {
        let job = |id| FeedItem::Job { id };
        assert_eq!(gap_above(None, &user()), 0.);
        assert!(gap_above(Some(&job(1)), &user()) > gap_above(Some(&user()), &master()));
        assert!(gap_above(Some(&job(1)), &job(2)) < gap_above(Some(&user()), &job(1)));
    }
}
