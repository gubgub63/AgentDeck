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
use crate::dictation::{self, LiveRecognition, LiveUpdate};
use crate::master::{self, AgentLine, MasterAction, Route};
use crate::settings::{self, Settings};
use crate::theme;
use crate::ui::{self, icon};
use crate::voice;
use crate::workspace::Workspace;

/// Animation key of the Master avatar (sidebar row).
pub const AVATAR_KEY: &str = "agentdeck:master";
/// The Master always wears the amber hexagon.
pub const AVATAR_KIND: AvatarKind = AvatarKind::Hexagon;
/// Pause after the last recognized word before a spoken request is sent.
const SILENCE_MS: u64 = 1_300;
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

#[derive(Debug, Clone, PartialEq)]
pub enum FeedItem {
    User { text: String, spoken: bool },
    /// `tokens == 0`: answered locally.
    Master { text: String, tokens: u64, model: Option<&'static str>, spoken_ms: Option<u64> },
    /// "Message envoyé → agent".
    Sent { pane: usize, title: String },
    /// "Message de agent".
    From { pane: usize, title: String, text: String },
    Proposal { action: MasterAction, state: ProposalState },
    Approval { pane: usize, title: String, tool: String, description: String, request_id: String },
    Error(String),
}

#[derive(Default)]
pub struct MasterState {
    pub feed: Vec<FeedItem>,
    pub status: MasterStatus,
    /// Continuous conversation: listen, answer aloud, listen again.
    pub voice_mode: bool,
    /// Mic button: dictation into the composer, no auto-send.
    pub dictating: bool,
    pub live_text: String,
    pub blocked: Option<String>,
    pub popover_open: bool,
    /// Panes the Master launched or messaged: it follows and announces them.
    pub followed: HashSet<usize>,
    last_exchange: Option<(String, String)>,
    utterance: Option<voice::Utterance>,
    speaking: Option<(usize, Instant)>,
    queue: VecDeque<usize>,
    /// Text to read for queued items that are not plain replies (approval prompts).
    queued: Vec<(usize, String)>,
    /// Voice sample from the settings.
    preview: Option<voice::Utterance>,
    live: Option<LiveRecognition>,
    live_gen: u64,
    live_seq: u64,
    dictation_prefix: String,
    pub(crate) scroll: ScrollHandle,
    call_gen: u64,
    /// Instant the current voice call started; drives the call-bar timer.
    pub call_started: Option<Instant>,
    /// Mic muted during an active voice call (call stays up).
    pub call_muted: bool,
    /// Show the Master transcript while a call is active.
    pub call_transcript: bool,
    call_tick_gen: u64,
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

    fn is_listening(&self) -> bool {
        self.live.is_some() || matches!(self.status, MasterStatus::Listening)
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

    fn master_push(&mut self, item: FeedItem, cx: &mut Context<Self>) -> usize {
        self.master.feed.push(item);
        self.master.scroll.scroll_to_bottom();
        cx.notify();
        self.master.feed.len() - 1
    }

    /// Composer submit (Enter or the send button).
    pub fn master_send_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.master_stop_listening(cx);
        let text = self.master_input.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let spoken = std::mem::take(&mut self.master.dictating);
        self.master_input.update(cx, |s, cx| s.set_value("", window, cx));
        self.master_submit(text, spoken, window, cx);
    }

    pub fn master_submit(&mut self, text: String, spoken: bool, window: &mut Window, cx: &mut Context<Self>) {
        let agents = self.agent_lines(cx);
        let route = master::route(&text, &agents, self.master.pending_proposal().is_some());
        if route == Route::Silence {
            self.master_stop_speaking(cx);
            return;
        }
        self.master_push(FeedItem::User { text: text.clone(), spoken }, cx);
        let speak = spoken || self.master.voice_mode;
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
        let ix = self.master_push(FeedItem::Master { text, tokens: 0, model: None, spoken_ms: None }, cx);
        if speak {
            self.master_speak(ix, window, cx);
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
        let project = self.selected.and_then(|i| self.projects.get(i)).map(|e| (e.project.name.clone(), e.project.path.clone()));
        let last = self.master.last_exchange.clone();
        let user = master::user_message(
            project.as_ref().map(|(n, p)| (n.as_str(), p.as_path())),
            agents,
            last.as_ref().map(|(u, m)| (u.as_str(), m.as_str())),
            &request,
        );
        let model = settings::resolve_master_model(&s.master_model, &s.default_claude_model);
        self.master.status = MasterStatus::Thinking;
        self.master.call_gen = self.master.call_gen.wrapping_add(1);
        let call_gen = self.master.call_gen;
        cx.notify();
        let task = cx.background_spawn(async move { master::call(model.id, &user) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |ws, window, cx| {
                if ws.master.call_gen != call_gen {
                    return;
                }
                ws.master.status = MasterStatus::Ready;
                match result {
                    Ok(out) => {
                        settings::add_master_tokens(&today, out.tokens);
                        if out.is_error {
                            ws.master_push(FeedItem::Error(crate::session::one_line(&out.text, 200)), cx);
                            ws.master_resume_listening(window, cx);
                            return;
                        }
                        let reply = master::parse_reply(&out.text);
                        ws.master.last_exchange = Some((request.clone(), reply.say.clone()));
                        let ix = ws.master_push(
                            FeedItem::Master { text: reply.say, tokens: out.tokens, model: Some(model.label), spoken_ms: None },
                            cx,
                        );
                        if let Some(action) = reply.action {
                            if let Some(old) = ws.master.pending_proposal()
                                && let Some(FeedItem::Proposal { state, .. }) = ws.master.feed.get_mut(old)
                            {
                                *state = ProposalState::Cancelled;
                            }
                            ws.master_push(FeedItem::Proposal { action, state: ProposalState::Pending }, cx);
                        }
                        if speak {
                            ws.master_speak(ix, window, cx);
                        } else {
                            ws.master_resume_listening(window, cx);
                        }
                    }
                    Err(e) => {
                        ws.master_push(FeedItem::Error(e), cx);
                        ws.master_resume_listening(window, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Launch or send the proposal at `ix`.
    pub fn run_proposal(&mut self, ix: usize, speak: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(FeedItem::Proposal { action, state: ProposalState::Pending }) = self.master.feed.get(ix).cloned() else {
            return;
        };
        let result = match action {
            MasterAction::Launch { kind, isolated, prompt, .. } => self.master_launch(kind, isolated, prompt, window, cx),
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

    fn master_launch(&mut self, kind: AgentKind, isolated: bool, prompt: String, window: &mut Window, cx: &mut Context<Self>) -> Result<usize, String> {
        let Some(project_ix) = self.selected.filter(|i| *i < self.projects.len()) else {
            return Err("Sélectionne d'abord un projet dans la barre latérale.".into());
        };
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
        pane.update(cx, |p, cx| p.autosend(prompt, cx));
        self.master.followed.insert(pane_ix);
        let title = pane.read(cx).title();
        self.master_push(FeedItem::Sent { pane: pane_ix, title }, cx);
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
        self.master_push(FeedItem::Sent { pane: pane_ix, title }, cx);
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
        let text = master::finished_briefing(&line, stat.files, stat.adds, stat.dels);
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
            self.master_speak_text(item, text, window, cx);
        }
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
            self.master_speak_text(ix, text, window, cx);
        }
    }

    fn master_speak_text(&mut self, ix: usize, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.utterance.is_some() {
            self.master.queue.push_back(ix);
            self.master.queued_text_set(ix, text);
            return;
        }
        self.master_stop_listening(cx);
        let s = settings::current();
        let voices = voice::installed();
        let chosen = voice::resolve(s.master_voice.as_deref(), voices);
        match voice::Utterance::start(&text, chosen.as_ref().map(|v| v.name.as_str()), s.master_speed) {
            Ok(u) => {
                self.master.utterance = Some(u);
                self.master.speaking = Some((ix, Instant::now()));
                self.master.status = MasterStatus::Speaking;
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
        if let Some(next) = self.master.queue.pop_front() {
            let text = self.master.take_queued_text(next).or_else(|| self.item_text(next));
            if let Some(text) = text {
                self.master_speak_text(next, text, window, cx);
                return false;
            }
        }
        self.master_resume_listening(window, cx);
        false
    }

    fn master_finish_utterance(&mut self, cx: &mut Context<Self>) {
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
        self.master.queued.clear();
        self.master.preview = None;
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

    // ---- voice in -------------------------------------------------------------------------

    pub fn toggle_master_voice_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.master.voice_mode = !self.master.voice_mode;
        if self.master.voice_mode {
            self.master.dictating = false;
            self.master.call_muted = false;
            self.master.call_transcript = true;
            self.master.call_started = Some(Instant::now());
            self.master_start_listening(window, cx);
            self.master_tick_call(window, cx);
        } else {
            self.master.call_muted = false;
            self.master.call_started = None;
            self.master.call_tick_gen = self.master.call_tick_gen.wrapping_add(1);
            self.master_stop_listening(cx);
            self.master_stop_speaking(cx);
        }
        cx.notify();
    }

    /// Hang up the Master voice call.
    pub fn hangup_master_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.voice_mode {
            self.toggle_master_voice_mode(window, cx);
        }
    }

    /// Mute or unmute the mic without ending the call.
    pub fn toggle_master_mute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.master.voice_mode {
            return;
        }
        self.master.call_muted = !self.master.call_muted;
        if self.master.call_muted {
            self.master_stop_listening(cx);
        } else {
            self.master_resume_listening(window, cx);
        }
        cx.notify();
    }

    /// Show or hide the Master transcript during a call.
    pub fn toggle_master_call_transcript(&mut self, cx: &mut Context<Self>) {
        if !self.master.voice_mode {
            return;
        }
        self.master.call_transcript = !self.master.call_transcript;
        cx.notify();
    }

    fn master_tick_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.master.call_tick_gen = self.master.call_tick_gen.wrapping_add(1);
        let tick_gen = self.master.call_tick_gen;
        cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = this
                    .update_in(cx, |ws, _, cx| {
                        if ws.master.call_tick_gen != tick_gen || !ws.master.voice_mode {
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    /// Mic button: dictate into the composer.
    pub fn toggle_master_dictation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.voice_mode {
            self.toggle_master_voice_mode(window, cx);
            return;
        }
        if self.master.is_listening() {
            self.master_stop_listening(cx);
            return;
        }
        self.master.dictating = true;
        self.master.dictation_prefix = self.master_input.read(cx).value().to_string();
        self.master_start_listening(window, cx);
    }

    fn master_resume_listening(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.voice_mode
            && !self.master.call_muted
            && self.master.utterance.is_none()
            && self.master.status != MasterStatus::Thinking
        {
            self.master_start_listening(window, cx);
        }
    }

    fn master_start_listening(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.voice_mode && self.master.call_muted {
            return;
        }
        self.master.live = None;
        self.master.blocked = None;
        self.master.live_text.clear();
        self.master.live_gen = self.master.live_gen.wrapping_add(1);
        let session = self.master.live_gen;
        self.master.status = MasterStatus::Listening;
        cx.notify();

        let (tx, mut rx) = unbounded_channel::<LiveUpdate>();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(update) = rx.recv().await {
                let alive = this
                    .update_in(cx, |ws, window, cx| ws.master_live_update(session, update, window, cx))
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();

        let auth = cx.background_spawn(async move { dictation::authorize() });
        cx.spawn_in(window, async move |this, cx| {
            let result = auth.await;
            this.update_in(cx, |ws, _, cx| {
                if ws.master.live_gen != session {
                    return;
                }
                match result.and_then(|_| dictation::start_live(tx)) {
                    Ok(live) => ws.master.live = Some(live),
                    Err(message) => {
                        ws.master.blocked = Some(message);
                        ws.master.voice_mode = false;
                        ws.master.dictating = false;
                        ws.master.status = MasterStatus::Ready;
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// False once this recognition session is over.
    fn master_live_update(&mut self, session: u64, update: LiveUpdate, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if session != self.master.live_gen {
            return false;
        }
        let spoken = match dictation::spoken_update(&update.transcript) {
            Ok(s) => s.trim().to_string(),
            Err(message) => {
                self.master.blocked = Some(message);
                self.master_stop_listening(cx);
                return false;
            }
        };
        if self.master.dictating {
            let text = dictation::composed(&self.master.dictation_prefix, &spoken);
            let end = text.len();
            self.master_input.update(cx, |s, cx| {
                s.set_value(text, window, cx);
                s.set_selected_range(end..end, cx);
            });
            return true;
        }
        self.master.live_text = spoken;
        self.master.live_seq = self.master.live_seq.wrapping_add(1);
        let seq = self.master.live_seq;
        cx.notify();
        if self.master.live_text.is_empty() {
            return true;
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(SILENCE_MS)).await;
            this.update_in(cx, |ws, window, cx| {
                if ws.master.live_gen == session && ws.master.live_seq == seq && ws.master.voice_mode {
                    let text = std::mem::take(&mut ws.master.live_text);
                    ws.master_stop_listening(cx);
                    ws.master_submit(text, true, window, cx);
                }
            })
            .ok();
        })
        .detach();
        true
    }

    pub fn master_stop_listening(&mut self, cx: &mut Context<Self>) {
        self.master.live = None;
        self.master.live_gen = self.master.live_gen.wrapping_add(1);
        self.master.live_text.clear();
        if self.master.status == MasterStatus::Listening {
            self.master.status = MasterStatus::Ready;
        }
        cx.notify();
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

    pub fn set_master_cap(&mut self, cap: u64, cx: &mut Context<Self>) {
        settings::persist(Settings { master_daily_cap: cap, ..settings::current() });
        cx.notify();
    }
}

impl MasterState {
    fn queued_text_set(&mut self, ix: usize, text: String) {
        self.queued.push((ix, text));
    }

    fn take_queued_text(&mut self, ix: usize) -> Option<String> {
        let pos = self.queued.iter().position(|(i, _)| *i == ix)?;
        Some(self.queued.remove(pos).1)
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

    let feed: AnyElement = if m.feed.is_empty() && m.live_text.is_empty() {
        empty_state(cx).into_any_element()
    } else {
        let mut col = div().v_flex().gap_4().w_full().max_w(px(theme::CONTENT_MAX_W)).px_4().py_6();
        for (ix, item) in m.feed.iter().enumerate() {
            col = col.child(render_item(ws, ix, item, cx));
        }
        if !m.live_text.is_empty() {
            col = col.child(
                div().w_full().h_flex().justify_end().child(
                    div()
                        .max_w(relative(0.8))
                        .px(px(14.))
                        .py(px(10.))
                        .rounded(px(theme::RADIUS_USER_BUBBLE))
                        .border_1()
                        .border_color(theme::border())
                        .text_size(px(theme::TEXT_CHAT))
                        .text_color(theme::text_muted())
                        .child(format!("{}…", m.live_text)),
                ),
            );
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

    let hide_transcript = m.voice_mode && !m.call_transcript;
    let feed: AnyElement = if hide_transcript {
        div()
            .size_full()
            .v_flex()
            .items_center()
            .justify_center()
            .gap_3()
            .child(avatar::render_at(
                AVATAR_KIND,
                avatar::AvatarPose::default(),
                m.cue(),
                56.,
            ))
            .child(
                div()
                    .text_size(px(theme::TEXT_UI))
                    .text_color(theme::text_muted())
                    .child(if m.call_muted { "Appel en cours · micro coupé" } else { "Appel en cours" }),
            )
            .into_any_element()
    } else {
        feed
    };

    let activity = crate::activity::master_live_activity_label(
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
        .child(div().flex_1().min_h_0().flex().child(feed))
        .when_some(activity, |d, label| {
            d.child(
                div()
                    .w_full()
                    .flex_none()
                    .h_flex()
                    .justify_center()
                    .child(crate::working::activity_row(AVATAR_KIND, label)),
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

fn marker(id: (&'static str, usize), glyph: &str, lead: &str, pane: usize, title: &str, cx: &mut Context<Workspace>) -> impl IntoElement {
    let title = crate::session::one_line(title, 60);
    div().w_full().h_flex().justify_center().child(
        div()
            .id(id)
            .h_flex()
            .items_center()
            .gap_1p5()
            .px_2()
            .h(px(24.))
            .rounded(px(theme::RADIUS_CONTROL))
            .cursor_pointer()
            .text_size(px(theme::TEXT_SMALL))
            .text_color(theme::text_faint())
            .hover(|d| d.bg(theme::bg_hover()).text_color(theme::text_muted()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.master_open = false;
                this.jump_to_pane(pane, window, cx);
            }))
            .child(icon(glyph).size_3p5())
            .child(lead.to_string())
            .child(div().text_color(theme::text_muted()).child(format!("Agent {} · {title}", pane + 1))),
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
            marker(("master-sent", ix), "send", "Message envoyé →", *pane, title, cx).into_any_element()
        }
        FeedItem::From { pane, title, text } => div()
            .w_full()
            .v_flex()
            .gap_1()
            .child(marker(("master-from", ix), "corner-down-left", "Message de", *pane, title, cx))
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
        FeedItem::Proposal { action, state } => proposal_card(ix, action, state, cx).into_any_element(),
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

fn proposal_card(ix: usize, action: &MasterAction, state: &ProposalState, cx: &mut Context<Workspace>) -> impl IntoElement {
    let (head, title, prompt, launch) = match action {
        MasterAction::Launch { kind, isolated, title, prompt } => (
            format!(
                "Nouvelle session {} · {}",
                theme::agent_name(*kind),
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

fn call_icon_button(id: &'static str, glyph: &'static str, tip_text: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .tooltip(ui::tip(tip_text))
        .cursor_pointer()
        .size(px(28.))
        .flex_none()
        .rounded_full()
        .h_flex()
        .items_center()
        .justify_center()
        .hover(|d| d.bg(theme::bg_hover()))
        .child(icon(glyph).size_3p5().text_color(theme::text_muted()))
}

fn dotted_meter(active: bool, muted: bool, tick: u64) -> impl IntoElement {
    let mut row = div().h_flex().items_center().gap(px(3.)).flex_1().min_w_0().overflow_hidden();
    for i in 0..18 {
        let lit = if muted {
            false
        } else if active {
            (tick + i as u64) % 3 != 0
        } else {
            i % 4 == 0
        };
        row = row.child(
            div()
                .size(px(3.))
                .rounded_full()
                .bg(if lit { theme::amber().opacity(0.85) } else { theme::white(0.18) }),
        );
    }
    row
}

fn voice_call_bar(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let m = &ws.master;
    let phase = voice::call_bar_phase(m.voice_mode, m.call_muted);
    let elapsed = m.call_started.map(|t| t.elapsed().as_secs()).unwrap_or(0);
    let timer = voice::format_call_timer(elapsed);
    let meter_active = matches!(phase, voice::CallBarPhase::Active)
        && matches!(m.status, MasterStatus::Listening | MasterStatus::Speaking);
    let tick = elapsed;

    div()
        .id("master-call-bar")
        .w_full()
        .h(px(40.))
        .px(px(10.))
        .rounded(px(20.))
        .bg(theme::bg_surface())
        .border_1()
        .border_color(theme::border())
        .h_flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .flex_none()
                .size(px(22.))
                .rounded_full()
                .overflow_hidden()
                .child(avatar::render_at(
                    AVATAR_KIND,
                    avatar::AvatarPose::default(),
                    m.cue(),
                    22.,
                )),
        )
        .child(dotted_meter(meter_active, m.call_muted, tick))
        .child(
            div()
                .flex_none()
                .h(px(22.))
                .px_2()
                .rounded_full()
                .bg(theme::amber().opacity(0.18))
                .h_flex()
                .items_center()
                .font_family(theme::MONO)
                .text_size(px(theme::TEXT_TINY))
                .text_color(theme::amber())
                .child(timer),
        )
        .child(
            div()
                .flex_none()
                .h_flex()
                .items_center()
                .gap_1()
                .child(
                    call_icon_button("master-call-settings", "settings", "Réglages du Master")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.master.popover_open = !this.master.popover_open;
                            cx.stop_propagation();
                            cx.notify();
                        })),
                )
                .child(
                    call_icon_button(
                        "master-call-transcript",
                        "file-text",
                        if m.call_transcript { "Masquer la transcription" } else { "Afficher la transcription" },
                    )
                    .when(!m.call_transcript, |d| d.bg(theme::bg_selected()))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_master_call_transcript(cx))),
                )
                .child(
                    call_icon_button(
                        "master-call-mute",
                        "mic",
                        if m.call_muted { "Réactiver le micro" } else { "Couper le micro" },
                    )
                    .when(m.call_muted, |d| d.bg(theme::red().opacity(0.2)))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_master_mute(window, cx))),
                )
                .child(
                    div()
                        .id("master-call-hangup")
                        .tooltip(ui::tip("Raccrocher"))
                        .cursor_pointer()
                        .size(px(28.))
                        .flex_none()
                        .rounded_full()
                        .bg(theme::red())
                        .h_flex()
                        .items_center()
                        .justify_center()
                        .hover(|d| d.opacity(0.88))
                        .on_click(cx.listener(|this, _, window, cx| this.hangup_master_call(window, cx)))
                        .child(icon("x").size_3p5().text_color(theme::on_primary())),
                ),
        )
}

fn composer(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let m = &ws.master;
    let has_text = !ws.master_input.read(cx).value().trim().is_empty();
    let dictating = m.is_listening() && m.dictating;
    let phase = voice::call_bar_phase(m.voice_mode, m.call_muted);
    let show_call = voice::call_bar_visible(phase);

    let plus = div()
        .id("master-plus")
        .tooltip(ui::tip(if dictating { "Arrêter la dictée" } else { "Dicter" }))
        .cursor_pointer()
        .size(px(28.))
        .flex_none()
        .rounded_full()
        .h_flex()
        .items_center()
        .justify_center()
        .when(dictating, |d| d.bg(theme::red()))
        .when(!dictating, |d| d.hover(|d| d.bg(theme::bg_hover())))
        .on_click(cx.listener(|this, _, window, cx| this.toggle_master_dictation(window, cx)))
        .child(icon("plus").size_4().text_color(if dictating { theme::on_primary() } else { theme::text_muted() }));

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
            .tooltip(ui::tip(if m.voice_mode {
                "Appel vocal en cours"
            } else {
                "Démarrer un appel vocal"
            }))
            .cursor_pointer()
            .size(px(32.))
            .flex_none()
            .rounded_full()
            .bg(theme::amber())
            .h_flex()
            .items_center()
            .justify_center()
            .hover(|d| d.opacity(0.88))
            .on_click(cx.listener(|this, _, window, cx| {
                if !this.master.voice_mode {
                    this.toggle_master_voice_mode(window, cx);
                }
            }))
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
        .when(show_call, |d| d.child(voice_call_bar(ws, cx)))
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
                .v_flex()
                .gap_2()
                .child(section("Plafond quotidien", Some("Au-delà, le Master n'exécute plus que les ordres directs (0 token).".into())))
                .child(caps),
        )
}
