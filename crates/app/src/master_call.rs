//! Master voice call glue: starts and ends the call, drives `call::step`, owns the mic loop
//! and renders the call page.
//!
//! The call is separate from the chat: spoken turns go to `call.transcript`, jobs, approvals
//! and errors to the feed. A card with the transcript stays there after the call.
//!
//! Audio of a call goes through one engine (`call_audio`): the Master's voice (`say` rendered
//! to a WAV by `tts`) and the chimes play there, its levels feed the `CallMeter` and its mic
//! feeds recognition (`listen`). No engine, no call.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::Textarea;
use gpui_kit::component::StyledExt as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use tokio::sync::mpsc::UnboundedReceiver;

use crate::activity::Phase;
use crate::audio_dsp::{self, LevelRing};
use crate::avatar;
use crate::call::{resume_window, CallEffect, CallInput, CallPhase, CallSession, Speaker, Turn};
use crate::call_audio::{AudioEvent, CallAudio, CallLevels};
use crate::chime;
use crate::dictation;
use crate::listen::Ear;
use crate::master::{self, CallHandle, Exchange, Route};
use crate::master_jobs::JobId;
use crate::master_panel::{self, FeedItem, MasterStatus, AVATAR_KIND};
use crate::master_run::KnownProject;
use crate::settings;
use crate::theme;
use crate::tts;
use crate::turn::{merge_resume, spoken_prefix};
use crate::ui::{self, icon};
use crate::voice;
use crate::working::face_pose;
use crate::workspace::Workspace;

/// A chime that never reports its end (dead engine) releases the call after this.
const CHIME_TIMEOUT_MS: u64 = 2_000;
/// The meter takes one level this often.
const METER_STEP: Duration = Duration::from_millis(25);

/// The call goes on without the voice: typing still works.
const MIC_SILENT: &str = "Le micro ne donne aucun son. Vérifie l'entrée choisie dans Réglages Système > Son. Tu peux continuer par écrit.";

/// Fade of the voice when the user talks over it.
const BARGE_FADE_MS: u32 = 100;

/// A chime playing in the engine, and what to feed the state machine when it ends.
pub(crate) struct ChimeWait {
    id: u64,
    done: CallInput,
    generation: u64,
}

/// The utterance playing in the engine; the WAV lives as long as this does.
pub(crate) struct VoicePlay {
    id: u64,
    wav: tts::Rendered,
}

/// The last request sent to the model, and what became of its reply.
pub(crate) struct Ask {
    pub request: String,
    pub handle: CallHandle,
    /// The memory before this request.
    pub previous: Vec<Exchange>,
    /// The projects as the model was told about them.
    pub projects: Vec<KnownProject>,
    pub selected: Option<usize>,
    /// The reply is read aloud (spoken request).
    pub speak: bool,
    /// Its reply answers the latest turn of the call: talking over it can take the request back.
    pub live: bool,
    pub done: bool,
    /// Talked over: the rest of the reply is not read aloud.
    pub hushed: bool,
    /// Sentences already handed to the voice while streaming.
    pub spoken: String,
    /// Transcript line of the reply.
    pub turn: Option<usize>,
    /// Feed item of its proposal.
    pub proposal: Option<usize>,
    /// Jobs it launched.
    pub launched: Vec<JobId>,
}

/// Voice and chime bookkeeping of the engine path.
#[derive(Default)]
pub(crate) struct CallVoice {
    /// Texts waiting to be rendered, with the feed item they belong to.
    queue: VecDeque<(Option<usize>, String)>,
    rendering: bool,
    /// Rendered ahead, waiting for the current utterance to end.
    ready: VecDeque<(Option<usize>, tts::Rendered)>,
    playing: Option<VoicePlay>,
    /// Bumped when the voice is stopped: older renders are dropped on arrival.
    voice_gen: u64,
    /// Ids of everything played by the engine.
    play_seq: u64,
    chime_wait: Option<ChimeWait>,
    /// A chime asked for while the engine was still starting.
    pending_chime: Option<(chime::Chime, CallInput)>,
    /// What was played to its end since the latest turn.
    said: String,
    /// Agent announcements waiting for a quiet moment.
    announcements: VecDeque<String>,
    /// Feed items older than this are not news for the call page.
    feed_from: usize,
}

impl CallVoice {
    fn next_id(&mut self) -> u64 {
        self.play_seq += 1;
        self.play_seq
    }

    fn idle(&self) -> bool {
        self.playing.is_none() && self.ready.is_empty() && self.queue.is_empty() && !self.rendering
    }

    /// A new turn starts: what was said before is no longer "the reply".
    pub(crate) fn forget_said(&mut self) {
        self.said.clear();
    }
}

fn push_words(out: &mut String, more: &str) {
    if !more.is_empty() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(more);
    }
}

// ---- workspace glue ---------------------------------------------------------------------

impl Workspace {
    /// Mic button: start the call, or hang up.
    pub fn master_call_toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.in_call() {
            self.hangup_master_call(window, cx);
        } else {
            self.start_master_call(window, cx);
        }
    }

    pub fn start_master_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A previous call still playing its end chime: wait for it.
        if self.master.call.is_some() {
            return;
        }
        // The mic is the call's: no chat pane keeps dictating.
        for pane in &self.panes {
            pane.update(cx, |p, cx| p.stop_dictation(cx));
        }
        self.master_stop_speaking(cx);
        self.master_stop_listening(cx);
        self.master.blocked = None;
        self.master.cv.feed_from = self.master.feed.len();
        self.master.transcript_open = false;
        self.master_open = true;
        self.master_discover(cx);
        self.master_tick(cx);
        self.master.call_seq = self.master.call_seq.wrapping_add(1);
        let mut call = CallSession::new();
        call.generation = self.master.call_seq;
        self.master.call = Some(call);
        self.master_start_audio(window, cx);
        self.master_call_input(CallInput::Start, window, cx);
        cx.notify();
    }

    /// Start the call engine in the background; the start chime waits for it.
    fn master_start_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Tests never open the microphone: the call runs without its engine.
        if cfg!(test) {
            return;
        }
        let Some(generation) = self.master.call.as_ref().map(|c| c.generation) else { return };
        self.master.audio_starting = true;
        let vocabulary = self.master_vocabulary();
        let task = cx.background_spawn(async move {
            dictation::authorize()?;
            // Echo cancellation on; the engine runs without it when the device refuses.
            CallAudio::start(true, vocabulary)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |ws, window, cx| ws.master_audio_ready(generation, result, window, cx)).ok();
        })
        .detach();
    }

    fn master_audio_ready(
        &mut self,
        generation: u64,
        result: Result<(CallAudio, UnboundedReceiver<AudioEvent>), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.master.call.as_ref().is_some_and(|c| c.generation == generation);
        if current {
            self.master.audio_starting = false;
        }
        match result {
            Ok((audio, rx)) => {
                if !current {
                    // The call is gone: stop the engine without blocking the UI.
                    std::thread::spawn(move || drop(audio));
                    return;
                }
                if let Some(call) = self.master.call.as_ref() {
                    audio.levels.set_phase(call.phase);
                    audio.set_muted(call.muted);
                }
                let interrupt = settings::current().master_interrupt;
                audio.set_barge_allowed(interrupt.barge_allowed(audio.voice_processing_active()));
                self.master.audio = Some(audio);
                cx.spawn_in(window, async move |this, cx| {
                    let mut rx = rx;
                    while let Some(event) = rx.recv().await {
                        let alive = this
                            .update_in(cx, |ws, window, cx| ws.master_on_audio_event(generation, event, window, cx))
                            .unwrap_or(false);
                        if !alive {
                            break;
                        }
                    }
                })
                .detach();
            }
            // No mic, no call: drop it without a recap.
            Err(message) => {
                if current {
                    self.master.blocked = Some(message);
                    self.master_drop_call(cx);
                    self.master.status = MasterStatus::Ready;
                }
                return;
            }
        }
        if !current {
            return;
        }
        self.master_sync_meter(cx);
        if let Some((kind, done)) = self.master.cv.pending_chime.take() {
            self.master_play_chime(kind, done, window, cx);
        }
    }

    /// Point the meter at the live call (or clear it).
    fn master_sync_meter(&mut self, cx: &mut Context<Self>) {
        let live = self.master.in_call();
        let started = self.master.call.as_ref().filter(|_| live).map(|c| c.started);
        let levels = self.master.audio.as_ref().filter(|_| live).map(|a| a.levels.clone());
        self.master_meter.update(cx, |m, cx| m.set(started, levels, cx));
    }

    /// The call is over: drop everything it owns.
    pub(crate) fn master_drop_call(&mut self, cx: &mut Context<Self>) {
        self.master_cancel_call_ask();
        self.master.hang_up_next = false;
        self.master.call = None;
        // Stale renders of this call must not match the next call's voice generation.
        let voice_gen = self.master.cv.voice_gen.wrapping_add(1);
        let play_seq = self.master.cv.play_seq;
        self.master.cv = CallVoice { voice_gen, play_seq, ..CallVoice::default() };
        self.master.audio_starting = false;
        // Stopping the engine can take a moment: not on the UI thread.
        if let Some(audio) = self.master.audio.take() {
            std::thread::spawn(move || drop(audio));
        }
        self.master_sync_meter(cx);
    }

    /// Hang up the Master voice call.
    pub fn hangup_master_call(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.master.in_call() {
            return;
        }
        // Whatever the phase, nothing keeps thinking, talking or listening past the hang-up.
        self.master_cancel_call_ask();
        self.master_stop_speaking(cx);
        self.master_stop_listening(cx);
        self.master_call_input(CallInput::HangUp, window, cx);
    }

    /// Mute or unmute the mic without ending the call.
    pub fn toggle_master_mute(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.master.in_call() {
            return;
        }
        let Some(call) = self.master.call.as_mut() else { return };
        call.muted = !call.muted;
        let muted = call.muted;
        if let Some(audio) = self.master.audio.as_ref() {
            audio.set_muted(muted);
        }
        if call.muted {
            self.master_stop_listening(cx);
        } else {
            self.master_resume_listening(window, cx);
        }
        cx.notify();
    }

    /// Show or hide the transcript drawer during a call.
    pub fn toggle_master_call_transcript(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.master.in_call() {
            return;
        }
        self.master.transcript_open = !self.master.transcript_open;
        if self.master.transcript_open {
            self.master_input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// Feed `input` to the state machine and run the effects it asks for.
    pub(crate) fn master_call_input(&mut self, input: CallInput, window: &mut Window, cx: &mut Context<Self>) {
        let effects = self.master_call_apply(input, cx);
        for effect in effects {
            self.master_call_effect(effect, window, cx);
        }
        // Announcements that arrived while ringing.
        if input == CallInput::ChimeDone {
            self.master_flush_announcements(window, cx);
        }
    }

    /// Step the state machine, keeping the audio side and the meter in the same phase.
    fn master_call_apply(&mut self, input: CallInput, cx: &mut Context<Self>) -> Vec<CallEffect> {
        let Some(call) = self.master.call.as_mut() else { return Vec::new() };
        let effects = call.apply(input);
        if let Some(audio) = self.master.audio.as_ref() {
            audio.levels.set_phase(call.phase);
        }
        self.master_sync_meter(cx);
        cx.notify();
        effects
    }

    /// The user finished a turn: submit `text` to the Master (typed or recognized).
    pub(crate) fn master_call_turn(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(call) = self.master.call.as_mut() else { return };
        if call.phase != CallPhase::Listening {
            return;
        }
        // A typed turn replaces whatever was waiting to be merged.
        call.pending_merge = None;
        self.master.cv.feed_from = self.master.feed.len();
        let effects = self.master_call_apply(CallInput::TurnEnded, cx);
        for effect in effects {
            match effect {
                CallEffect::Submit => self.master_submit(text.clone(), true, window, cx),
                other => self.master_call_effect(other, window, cx),
            }
        }
    }

    fn master_call_effect(&mut self, effect: CallEffect, window: &mut Window, cx: &mut Context<Self>) {
        match effect {
            CallEffect::PlayStartChime => self.master_play_chime(chime::Chime::Start, CallInput::ChimeDone, window, cx),
            CallEffect::PlayEndChime => self.master_play_chime(chime::Chime::End, CallInput::EndChimeDone, window, cx),
            CallEffect::Listen => self.master_start_listening(cx),
            CallEffect::StopListen => self.master_stop_listening(cx),
            CallEffect::StopVoice => self.master_stop_speaking(cx),
            CallEffect::CancelModel => self.master_cancel_ask(),
            // The text of the turn travels with `master_call_turn`.
            CallEffect::Submit => {}
            CallEffect::PushRecap => {
                if let Some(call) = self.master.call.as_ref() {
                    let item = FeedItem::Call { recap: call.recap(), transcript: call.transcript.clone(), open: false };
                    self.master_push(item, cx);
                }
            }
            CallEffect::Close => {
                self.master_drop_call(cx);
                self.master.status = MasterStatus::Ready;
            }
        }
        cx.notify();
    }

    /// Play a chime, then feed `done` (at once when sounds are off). Always asynchronous,
    /// so the effects that follow in the same batch (the recap) run first.
    fn master_play_chime(&mut self, kind: chime::Chime, done: CallInput, window: &mut Window, cx: &mut Context<Self>) {
        let Some(generation) = self.master.call.as_ref().map(|c| c.generation) else { return };
        if !settings::current().master_call_sounds {
            self.master_feed_later(done, generation, window, cx);
        } else if self.master.audio.is_some() {
            self.master_play_chime_in_engine(kind, done, generation, window, cx);
        } else if self.master.audio_starting {
            // The engine plays it as soon as it is up.
            self.master.cv.pending_chime = Some((kind, done));
        } else {
            self.master_feed_later(done, generation, window, cx);
        }
    }

    fn master_play_chime_in_engine(
        &mut self,
        kind: chime::Chime,
        done: CallInput,
        generation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.master.cv.next_id();
        let started = chime::path(kind)
            .map_err(|e| e.to_string())
            .and_then(|path| {
                let env = audio_dsp::envelope(&chime::synth(kind), chime::RATE, tts::FRAME_MS);
                self.master.audio.as_ref().map(|a| a.play(&path, env, id)).unwrap_or_else(|| Err("pas de moteur".into()))
            });
        if started.is_err() {
            self.master_feed_later(done, generation, window, cx);
            return;
        }
        self.master.cv.chime_wait = Some(ChimeWait { id, done, generation });
        // Safety net: a chime that never reports its end must not stall the call.
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(CHIME_TIMEOUT_MS)).await;
            this.update_in(cx, |ws, window, cx| {
                if ws.master.cv.chime_wait.as_ref().is_some_and(|w| w.id == id) {
                    ws.master_chime_finished(window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// The chime in the engine ended (or timed out): move the call on.
    fn master_chime_finished(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(wait) = self.master.cv.chime_wait.take() else { return };
        if self.master.call.as_ref().is_some_and(|c| c.generation == wait.generation) {
            self.master_call_input(wait.done, window, cx);
        }
    }

    /// Feed `done` on the next turn of the event loop.
    fn master_feed_later(&mut self, done: CallInput, generation: u64, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            this.update_in(cx, |ws, window, cx| {
                if ws.master.call.as_ref().is_some_and(|c| c.generation == generation) {
                    ws.master_call_input(done, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Audio events of the engine. False once this call is over.
    fn master_on_audio_event(&mut self, generation: u64, event: AudioEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.master.call.as_ref().is_none_or(|c| c.generation != generation) {
            return false;
        }
        let id = match event {
            AudioEvent::PlaybackDone { id } => id,
            AudioEvent::Ear(ear) => {
                self.master_on_ear(ear, window, cx);
                return true;
            }
            AudioEvent::InputChanged { voice_processing } => {
                let interrupt = settings::current().master_interrupt;
                if let Some(audio) = self.master.audio.as_ref() {
                    audio.set_barge_allowed(interrupt.barge_allowed(voice_processing));
                    audio.set_voice_processing_active(voice_processing);
                }
                return true;
            }
            AudioEvent::InputDead => {
                self.master.blocked = Some(MIC_SILENT.into());
                cx.notify();
                return true;
            }
        };
        if self.master.cv.chime_wait.as_ref().is_some_and(|w| w.id == id) {
            self.master_chime_finished(window, cx);
        } else if self.master.cv.playing.as_ref().is_some_and(|p| p.id == id) {
            if let Some(done) = self.master.cv.playing.take() {
                push_words(&mut self.master.cv.said, &done.wav.text);
            }
            self.master_finish_utterance(cx);
            self.master_voice_pump(window, cx);
        }
        true
    }

    // ---- turns ----------------------------------------------------------------------------

    fn master_on_ear(&mut self, ear: Ear, window: &mut Window, cx: &mut Context<Self>) {
        let muted = self.master.call.as_ref().is_some_and(|c| c.muted);
        if muted {
            return;
        }
        match ear {
            Ear::SpeechStarted => self.master_speech_started(window, cx),
            Ear::BargeIn => self.master_barge_in(window, cx),
            Ear::Partial(text) => {
                if self.master.call_phase() == Some(CallPhase::Listening)
                    && let Some(call) = self.master.call.as_mut()
                {
                    call.partial = text;
                    self.master.drawer_scroll.scroll_to_bottom();
                    cx.notify();
                }
            }
            Ear::Turn(text) => self.master_heard_turn(text, window, cx),
            Ear::Failed(message) => {
                self.master.blocked = Some(message);
                self.master_drop_call(cx);
                self.master.status = MasterStatus::Ready;
                cx.notify();
            }
        }
    }

    /// A finished spoken turn, joined with the request it continues if there is one.
    fn master_heard_turn(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.call_phase() != Some(CallPhase::Listening) {
            return;
        }
        // They go on talking: the call goes on too.
        self.master.hang_up_next = false;
        let pending = self.master.call.as_mut().and_then(|c| c.pending_merge.take());
        let text = match pending {
            Some(previous) => {
                match master::route(&text, &self.agent_lines(cx), self.master.pending_proposal().is_some()) {
                    Route::Ask(_) => merge_resume(&previous, &text),
                    // "Fais ceci." "Raccroche." while it was thinking: what was asked is still done.
                    Route::HangUp => {
                        self.master_call_turn(text, window, cx);
                        self.master_submit(previous, false, window, cx);
                        return;
                    }
                    // "stop", "go" and the other direct orders stand on their own.
                    _ => text,
                }
            }
            _ => text,
        };
        self.master_call_turn(text, window, cx);
    }

    /// A message typed during the call: it counts as a turn, whatever the call is doing.
    pub(crate) fn master_typed_turn(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        match self.master.call_phase() {
            Some(CallPhase::Ringing) => {
                self.master.cv.pending_chime = None;
                self.master.cv.chime_wait = None;
                self.master_call_input(CallInput::ChimeDone, window, cx);
            }
            Some(CallPhase::Speaking) => self.master_barge_in(window, cx),
            Some(CallPhase::Thinking) => {
                if self.master.ask.as_ref().is_some_and(|a| a.live) {
                    self.master_take_back_ask(cx);
                }
                self.master_call_input(CallInput::Resume, window, cx);
            }
            _ => {}
        }
        self.master_heard_turn(text, window, cx);
    }

    /// The user goes on while the model thinks: the request is taken back to be completed.
    fn master_speech_started(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.call_phase() != Some(CallPhase::Thinking) || !self.master.ask.as_ref().is_some_and(|a| a.live) {
            return;
        }
        self.master_take_back_ask(cx);
        self.master_stop_speaking(cx);
        self.master_call_input(CallInput::Resume, window, cx);
    }

    /// The user talks over the Master.
    fn master_barge_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(call) = self.master.call.as_ref().filter(|c| c.phase == CallPhase::Speaking) else { return };
        let just_started = call.speaking_since.is_some_and(|t| resume_window(t.elapsed()));
        let prefix = self.master_said_so_far();
        self.master_call_voice_stop(BARGE_FADE_MS);
        self.master_stop_speaking(cx);
        if just_started && self.master.ask.as_ref().is_some_and(|a| a.live) {
            self.master_take_back_ask(cx);
        } else {
            self.master_interrupt_reply(prefix);
        }
        for effect in self.master_call_apply(CallInput::BargeIn, cx) {
            // The voice is already fading out.
            if effect != CallEffect::StopVoice {
                self.master_call_effect(effect, window, cx);
            }
        }
    }

    /// What the voice said of the current reply.
    fn master_said_so_far(&self) -> String {
        let mut said = self.master.cv.said.clone();
        if let Some(play) = self.master.cv.playing.as_ref() {
            let played = self.master.audio.as_ref().and_then(CallAudio::position_secs).unwrap_or(0.0);
            push_words(&mut said, spoken_prefix(&play.wav.text, played, play.wav.secs));
        }
        said
    }

    /// The request was cut short: drop its reply and keep it for the next turn.
    fn master_take_back_ask(&mut self, cx: &mut Context<Self>) {
        let Some(ask) = self.master.ask.take() else { return };
        ask.handle.kill();
        self.master.ask_gen = self.master.ask_gen.wrapping_add(1);
        if let Some(ix) = ask.proposal {
            self.cancel_proposal(ix, cx);
        }
        if let Some(call) = self.master.call.as_mut() {
            if let Some(turn) = ask.turn.and_then(|i| call.transcript.get_mut(i)) {
                turn.interrupted = true;
            }
            call.pending_merge = Some(ask.request);
        }
        self.master_undo_launches(ask.launched, cx);
        self.master.memory = ask.previous;
    }

    /// Mark the reply as cut after `prefix`; the model is told on the next request.
    fn master_interrupt_reply(&mut self, prefix: String) {
        let ask = self.master.ask.as_mut().filter(|a| a.live);
        let Some(call) = self.master.call.as_mut() else { return };
        let Some(ask) = ask else {
            // An announcement or a local answer: only the transcript records the cut.
            if let Some(turn) = call.transcript.iter_mut().rev().find(|t| t.who == Speaker::Master) {
                turn.interrupted = true;
            }
            return;
        };
        match ask.turn.and_then(|i| call.transcript.get_mut(i)) {
            Some(turn) => turn.interrupted = true,
            // Still streaming: the line is what was heard.
            None if !prefix.is_empty() => {
                call.transcript.push(Turn { who: Speaker::Master, text: prefix.clone(), interrupted: true });
                ask.turn = Some(call.transcript.len() - 1);
            }
            None => {}
        }
        ask.hushed = true;
        ask.live = false;
        let (request, done) = (ask.request.clone(), ask.done);
        if done {
            // Already remembered as if it had been heard to its end.
            self.master.memory.pop();
        }
        self.master.remember((request, prefix, true));
    }

    /// Kill the model call in flight and drop its reply.
    pub(crate) fn master_cancel_ask(&mut self) {
        if let Some(ask) = self.master.ask.take() {
            ask.handle.kill();
        }
        self.master.ask_gen = self.master.ask_gen.wrapping_add(1);
        if self.master.status == MasterStatus::Thinking {
            self.master.status = MasterStatus::Ready;
        }
    }

    fn master_cancel_call_ask(&mut self) {
        if self.master.ask.as_ref().is_some_and(|a| a.speak) {
            self.master_cancel_ask();
        }
    }

    /// A reply is still coming in and will be read aloud.
    fn master_reply_streaming(&self) -> bool {
        self.master.ask.as_ref().is_some_and(|a| a.speak && !a.done && !a.hushed)
    }

    // ---- announcements --------------------------------------------------------------------

    /// Say `text` as soon as the user and the Master are both quiet.
    pub(crate) fn master_call_announce(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.master.cv.announcements.push_back(text);
        self.master_flush_announcements(window, cx);
    }

    fn master_flush_announcements(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let quiet = self.master.call.as_ref().is_some_and(|c| {
            c.phase == CallPhase::Listening && c.partial.is_empty() && c.pending_merge.is_none()
        });
        if !quiet || self.master_is_speaking() {
            return;
        }
        let Some(text) = self.master.cv.announcements.pop_front() else { return };
        self.master.cv.forget_said();
        let ix = self.master_record_reply(text.clone(), 0, None, cx);
        self.master_speak_text(ix, text, window, cx);
    }

    // ---- voice through the engine ---------------------------------------------------------

    /// True when the Master's voice goes through the call engine.
    pub(crate) fn master_voice_in_engine(&self) -> bool {
        self.master.in_call() && self.master.audio.is_some()
    }

    pub(crate) fn master_voice_busy(&self) -> bool {
        !self.master.cv.idle()
    }

    /// Queue `text` behind what is playing.
    pub(crate) fn master_call_speak(&mut self, ix: Option<usize>, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if !voice::speakable(&text).is_empty() {
            self.master.cv.queue.push_back((ix, text));
        }
        self.master_voice_pump(window, cx);
    }

    /// Play what is ready, render the next text while it plays, settle when all is said.
    fn master_voice_pump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.master.cv.playing.is_none()
            && let Some((ix, rendered)) = self.master.cv.ready.pop_front()
        {
            self.master_voice_play(ix, rendered, window, cx);
        }
        if !self.master.cv.rendering
            && self.master.cv.ready.is_empty()
            && let Some((ix, text)) = self.master.cv.queue.pop_front()
        {
            self.master.cv.rendering = true;
            let generation = self.master.cv.voice_gen;
            let s = settings::current();
            let chosen = voice::resolve(s.master_voice.as_deref(), voice::installed()).map(|v| v.name);
            let task = cx.background_spawn(async move { tts::render(&text, chosen.as_deref(), s.master_speed) });
            cx.spawn_in(window, async move |this, cx| {
                let result = task.await;
                this.update_in(cx, |ws, window, cx| {
                    // Stopped meanwhile: the rendered file is dropped (and deleted) here.
                    if ws.master.cv.voice_gen != generation {
                        return;
                    }
                    ws.master.cv.rendering = false;
                    match result {
                        Ok(rendered) => ws.master.cv.ready.push_back((ix, rendered)),
                        Err(e) => {
                            ws.master_push(FeedItem::Error(format!("Voix indisponible : {e}")), cx);
                        }
                    }
                    ws.master_voice_pump(window, cx);
                })
                .ok();
            })
            .detach();
        }
        if self.master.cv.idle() {
            self.master_finish_utterance(cx);
            if self.master_reply_streaming() {
                self.master.status = MasterStatus::Thinking;
            }
            self.master_resume_listening(window, cx);
        }
    }

    fn master_voice_play(&mut self, ix: Option<usize>, rendered: tts::Rendered, window: &mut Window, cx: &mut Context<Self>) {
        // The mic of the recognition stays shut while the Master talks.
        self.master_stop_listening(cx);
        let id = self.master.cv.next_id();
        let played = match self.master.audio.as_ref() {
            Some(audio) => audio.play(&rendered.path, rendered.env.clone(), id),
            None => Err("pas de moteur".into()),
        };
        match played {
            Ok(()) => {
                self.master.cv.playing = Some(VoicePlay { id, wav: rendered });
                self.master.speaking = ix.map(|i| (i, Instant::now()));
                self.master.status = MasterStatus::Speaking;
                // A reply or an announcement: the call moves on to Speaking.
                let input = match self.master.call_phase() {
                    Some(CallPhase::Listening) => CallInput::Announce,
                    _ => CallInput::Reply,
                };
                self.master_call_input(input, window, cx);
                cx.notify();
            }
            Err(e) => {
                self.master_push(FeedItem::Error(format!("Voix indisponible : {e}")), cx);
            }
        }
    }

    /// Cut the engine voice: nothing queued, rendering or playing survives.
    pub(crate) fn master_call_voice_stop(&mut self, fade_ms: u32) {
        // Stop the engine first: the WAV is deleted when its `Rendered` is dropped.
        if self.master.cv.playing.is_some()
            && let Some(audio) = self.master.audio.as_ref()
        {
            audio.stop_playback(fade_ms);
        }
        let cv = &mut self.master.cv;
        cv.playing = None;
        cv.queue.clear();
        cv.ready.clear();
        cv.rendering = false;
        cv.voice_gen = cv.voice_gen.wrapping_add(1);
    }

    // ---- mic ----------------------------------------------------------------------------

    /// Settle the call after a reply, an error or the end of the voice.
    pub(crate) fn master_resume_listening(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(phase) = self.master.call_phase() else { return };
        if self.master.hang_up_next && !self.master_is_speaking() && !self.master_reply_streaming() {
            self.hangup_master_call(window, cx);
            return;
        }
        match phase {
            CallPhase::Thinking if self.master.status != MasterStatus::Thinking && !self.master_is_speaking() => {
                self.master_call_input(CallInput::Failed, window, cx)
            }
            CallPhase::Speaking if !self.master_is_speaking() && !self.master_reply_streaming() => {
                // The reply was heard to its end: nothing left to take back.
                if let Some(ask) = self.master.ask.as_mut().filter(|a| a.done) {
                    ask.live = false;
                }
                self.master_call_input(CallInput::SpeechDone, window, cx)
            }
            CallPhase::Listening if self.master.status != MasterStatus::Listening => self.master_start_listening(cx),
            CallPhase::Listening => {}
            _ => return,
        }
        self.master_flush_announcements(window, cx);
    }

    /// Show the call as listening; the audio worker recognizes whenever the phase says so.
    fn master_start_listening(&mut self, cx: &mut Context<Self>) {
        let Some(call) = self.master.call.as_mut() else { return };
        if call.muted {
            return;
        }
        call.partial.clear();
        self.master.blocked = None;
        self.master.status = MasterStatus::Listening;
        cx.notify();
    }

    pub fn master_stop_listening(&mut self, cx: &mut Context<Self>) {
        if let Some(call) = self.master.call.as_mut() {
            call.partial.clear();
        }
        if self.master.status == MasterStatus::Listening {
            self.master.status = MasterStatus::Ready;
        }
        cx.notify();
    }
}

// ---- rendering --------------------------------------------------------------------------

const AVATAR_BIG: f32 = 128.;
/// Room for the avatar and its halo at full voice, so nothing moves around it.
const STAGE: f32 = 220.;
const WAVE_H: f32 = 64.;
/// Under reduced motion the meter only refreshes this often.
const CALM_REFRESH: Duration = Duration::from_millis(250);

/// The live part of the call page: the Master's face and the waves, driven by the real sound
/// levels. Its own entity, so the animation re-renders only this and never the whole workspace.
pub struct CallMeter {
    /// Start of the call while one is up.
    started: Option<Instant>,
    levels: Option<Arc<CallLevels>>,
    ring: LevelRing,
    last_push: Instant,
    calm_tick: Option<Task<()>>,
}

impl CallMeter {
    pub fn new() -> Self {
        Self { started: None, levels: None, ring: LevelRing::new(), last_push: Instant::now(), calm_tick: None }
    }

    /// `started` is `None` once the call is over: the animation stops.
    pub fn set(&mut self, started: Option<Instant>, levels: Option<Arc<CallLevels>>, cx: &mut Context<Self>) {
        if started.is_none() {
            self.ring = LevelRing::new();
        } else if self.started.is_none() {
            self.last_push = Instant::now();
        }
        self.started = started;
        self.levels = levels;
        cx.notify();
    }

    /// Level to show and whether it is the Master's voice (else the user's mic).
    fn current(&self) -> (f32, bool) {
        let Some(levels) = self.levels.as_ref() else { return (0.0, false) };
        let (out, mic) = (levels.out(), levels.mic());
        match levels.phase() {
            CallPhase::Ringing | CallPhase::Speaking => (out, true),
            CallPhase::Listening if out > 0.02 => (out, true),
            CallPhase::Listening if !levels.muted() => (mic, false),
            _ => (0.0, false),
        }
    }

    fn face(&self, level: f32, secs: f32) -> avatar::AvatarPose {
        let phase = self.levels.as_ref().map(|l| l.phase());
        match phase {
            Some(CallPhase::Thinking) => face_pose(Phase::Thinking, secs / 2.4),
            Some(CallPhase::Speaking) => {
                let pose = face_pose(Phase::Writing, secs / 3.2);
                avatar::AvatarPose { pitch: pose.pitch - 0.16 * level, ..pose }
            }
            // Listening: faces the user, nods with the voice.
            _ => {
                let pose = face_pose(Phase::Waiting, secs / 4.0);
                avatar::AvatarPose { pitch: pose.pitch + 0.12 * level, ..pose }
            }
        }
    }
}

impl Default for CallMeter {
    fn default() -> Self {
        Self::new()
    }
}

impl Render for CallMeter {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(started) = self.started else { return div().into_any_element() };
        let calm = cx.reduce_motion();
        if !calm {
            window.request_animation_frame();
        } else {
            self.calm_tick = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(CALM_REFRESH).await;
                this.update(cx, |_, cx| cx.notify()).ok();
            }));
        }
        let (level, master) = self.current();
        let now = Instant::now();
        let mut steps = 0;
        while now.duration_since(self.last_push) >= METER_STEP && steps < audio_dsp::BARS {
            self.ring.push(level);
            self.last_push += METER_STEP;
            steps += 1;
        }
        if steps == audio_dsp::BARS {
            self.last_push = now;
        }
        let color = if master { theme::primary() } else { theme::amber() };
        // Newest in the middle: the voice spreads to both sides.
        let half: Vec<f32> = self.ring.bars().collect();
        let newest = half.last().copied().unwrap_or(0.0);
        let bars = half.iter().chain(half.iter().rev().skip(1)).enumerate().map(|(i, lvl)| {
            let lvl = if calm { newest } else { *lvl };
            // Tapers off towards the ends.
            let edge = 1.0 - (i as f32 - (audio_dsp::BARS - 1) as f32).abs() / audio_dsp::BARS as f32;
            let h = 4. + (WAVE_H - 4.) * lvl * (0.35 + 0.65 * edge);
            let tint = if lvl < 0.03 { theme::text_faint().opacity(0.45) } else { color.opacity(0.4 + 0.6 * edge) };
            div().flex_none().w(px(4.)).h(px(h)).rounded_full().bg(tint)
        });
        let halo = AVATAR_BIG + 24. + (STAGE - AVATAR_BIG - 24.) * newest;
        let secs = if calm { 0.0 } else { started.elapsed().as_secs_f32() };
        div()
            .v_flex()
            .items_center()
            .gap_4()
            .child(
                div()
                    .relative()
                    .size(px(STAGE))
                    .h_flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .absolute()
                            .top(px((STAGE - halo) / 2.))
                            .left(px((STAGE - halo) / 2.))
                            .size(px(halo))
                            .rounded_full()
                            .bg(color.opacity(0.08 + 0.12 * newest)),
                    )
                    .child(avatar::render_at(AVATAR_KIND, self.face(newest, secs), avatar::AvatarCue::None, AVATAR_BIG)),
            )
            .child(div().h(px(WAVE_H)).h_flex().items_center().gap(px(4.)).children(bars))
            .into_any_element()
    }
}

/// What the call is doing, in one word, and its colour.
fn call_state(ws: &Workspace) -> (&'static str, Hsla) {
    let m = &ws.master;
    let muted = m.call.as_ref().is_some_and(|c| c.muted);
    match m.call_phase() {
        Some(CallPhase::Thinking) => ("Réfléchit", theme::violet()),
        Some(CallPhase::Speaking) => ("Parle", theme::primary()),
        Some(CallPhase::Listening) if muted => ("Micro coupé", theme::red()),
        Some(CallPhase::Listening) if m.audio.is_some() => ("À l'écoute", theme::green()),
        _ => ("Connexion…", theme::text_faint()),
    }
}

/// The end of a text that keeps growing, cut on a word.
fn tail(text: &str, max: usize) -> String {
    let skip = text.chars().count().saturating_sub(max);
    if skip == 0 {
        return text.to_string();
    }
    let cut: String = text.chars().skip(skip).collect();
    format!("…{}", cut.split_once(' ').map(|(_, rest)| rest).unwrap_or(&cut))
}

/// Live subtitle: what is being heard, or said; else the last line of the call.
fn subtitle(ws: &Workspace) -> (String, bool) {
    let m = &ws.master;
    let Some(call) = m.call.as_ref() else { return (String::new(), false) };
    if call.phase == CallPhase::Listening && !call.partial.is_empty() {
        return (tail(&call.partial, 150), true);
    }
    if let Some(play) = m.cv.playing.as_ref() {
        return (tail(&play.wav.text, 220), true);
    }
    let last = call.transcript.last().map(|t| tail(&t.text, 220));
    (last.unwrap_or_else(|| "Dis-lui ce que tu veux faire.".into()), false)
}

fn round_button(id: &'static str, glyph: &'static str, tip_text: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .tooltip(ui::tip(tip_text))
        .cursor_pointer()
        .size(px(44.))
        .flex_none()
        .rounded_full()
        .bg(theme::bg_surface())
        .border_1()
        .border_color(theme::border())
        .text_color(theme::text())
        .h_flex()
        .items_center()
        .justify_center()
        .hover(|d| d.opacity(0.82))
        .child(icon(glyph).size_4())
}

/// The whole page during a call.
pub fn call_page(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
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
        .child(div().flex_1())
        .child(
            ui::icon_button("master-call-minimize", "minimize-2", "Réduire l'appel")
                .on_click(cx.listener(|this, _, window, cx| this.toggle_master(window, cx))),
        );
    div().size_full().v_flex().child(header).child(
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .child(call_stage(ws, cx))
            .when(ws.master.transcript_open, |d| d.child(transcript_panel(ws))),
    )
}

fn call_stage(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let m = &ws.master;
    let (state, color) = call_state(ws);
    let (text, live) = subtitle(ws);
    let muted = m.call.as_ref().is_some_and(|c| c.muted);
    let secs = m.call.as_ref().map(CallSession::secs).unwrap_or(0);
    let trouble = m.blocked.clone().or_else(|| match m.feed.get(m.cv.feed_from..).and_then(|f| f.last()) {
        Some(FeedItem::Error(e)) => Some(e.clone()),
        _ => None,
    });

    div()
        .flex_1()
        .min_w_0()
        .v_flex()
        .items_center()
        .child(
            div()
                .id("master-call-stage")
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scroll()
                .v_flex()
                .items_center()
                .justify_center()
                .gap_4()
                .px_6()
                .child(div().flex_none().child(ws.master_meter.clone()))
                .child(
                    div()
                        .flex_none()
                        .h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(ui::dot(color, 7.))
                        .child(state),
                )
                .child(
                    div()
                        .flex_none()
                        .min_h(px(56.))
                        .max_w(px(560.))
                        .text_center()
                        .text_size(px(18.))
                        .line_height(relative(1.5))
                        .text_color(if live { theme::text() } else { theme::text_muted() })
                        .child(text),
                )
                .when_some(trouble, |d, message| {
                    d.child(
                        div()
                            .flex_none()
                            .max_w(px(560.))
                            .text_center()
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(theme::red())
                            .child(message),
                    )
                })
                .when_some(m.pending_proposal(), |d, ix| {
                    d.child(div().flex_none().child(master_panel::proposal_buttons(ix, "ou dis « oui »", cx)))
                })
                .child(call_agents(ws, cx)),
        )
        .child(
            div()
                .flex_none()
                .v_flex()
                .items_center()
                .gap_3()
                .pt_3()
                .pb_6()
                .child(
                    div()
                        .font_family(theme::MONO)
                        .text_size(px(theme::TEXT_SMALL))
                        .text_color(theme::text_muted())
                        .child(voice::format_call_timer(secs)),
                )
                .child(
                    div()
                        .h_flex()
                        .items_center()
                        .gap_4()
                        .child(round_button("master-call-settings", "settings", "Réglages du Master").on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                this.master.popover_open = !this.master.popover_open;
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        ))
                        .child(
                            round_button(
                                "master-call-transcript",
                                "message-square",
                                if m.transcript_open { "Masquer la transcription" } else { "Transcription et clavier" },
                            )
                            .when(m.transcript_open, |d| d.bg(theme::bg_selected()))
                            .on_click(cx.listener(|this, _, window, cx| this.toggle_master_call_transcript(window, cx))),
                        )
                        .child(
                            round_button(
                                "master-call-mute",
                                if muted { "mic-off" } else { "mic" },
                                if muted { "Réactiver le micro" } else { "Couper le micro" },
                            )
                            .when(muted, |d| d.bg(theme::red().opacity(0.2)).text_color(theme::red()))
                            .on_click(cx.listener(|this, _, window, cx| this.toggle_master_mute(window, cx))),
                        )
                        .child(
                            round_button("master-call-hangup", "phone-off", "Raccrocher")
                                .bg(theme::red())
                                .border_color(theme::red())
                                .text_color(theme::on_primary())
                                .on_click(cx.listener(|this, _, window, cx| this.hangup_master_call(window, cx))),
                        ),
                ),
        )
}

/// Agents at work, waiting, or done during this call, and the approvals they need.
fn call_agents(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let m = &ws.master;
    let since = m.call.as_ref().map(|c| c.started);
    let mut list = div().flex_none().w_full().max_w(px(560.)).v_flex().gap_2();
    for a in ws.agent_lines(cx).into_iter().filter(|a| a.approval_tool.is_some() && m.followed.contains(&a.pane)) {
        let pane = a.pane;
        list = list.child(
            div()
                .w_full()
                .h_flex()
                .items_center()
                .gap_2()
                .child(ui::dot(theme::amber(), 7.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(theme::TEXT_UI))
                        .child(format!("{} · demande {}", pane + 1, a.approval_tool.unwrap_or_default())),
                )
                .child(
                    ui::ghost_button(("call-allow", pane), "Autoriser")
                        .on_click(cx.listener(move |this, _, _, cx| this.decide_approval(pane, true, cx))),
                )
                .child(
                    ui::ghost_button(("call-deny", pane), "Refuser")
                        .on_click(cx.listener(move |this, _, _, cx| this.decide_approval(pane, false, cx))),
                ),
        );
    }
    for job in m.board.jobs().iter().filter(|j| !j.state.settled() || j.ended >= since) {
        list = list.child(master_panel::job_row(job, cx));
    }
    list
}

/// One line of the transcript, in the call panel and in the card left in the chat.
pub fn turn_line(turn: &Turn) -> Div {
    let (who, color) = match turn.who {
        Speaker::User => ("Toi", theme::text()),
        Speaker::Master => ("Master", theme::text_muted()),
    };
    div()
        .v_flex()
        .gap_0p5()
        .child(
            div()
                .text_size(px(theme::TEXT_TINY))
                .text_color(theme::text_faint())
                .child(if turn.interrupted { format!("{who} · coupé") } else { who.to_string() }),
        )
        .child(div().text_size(px(theme::TEXT_SMALL)).line_height(relative(1.5)).text_color(color).child(turn.text.clone()))
}

/// Right panel: the turns, the live recognition (italic) and a field to type instead.
fn transcript_panel(ws: &Workspace) -> impl IntoElement {
    let m = &ws.master;
    let mut col = div().v_flex().gap_3().p_3();
    if let Some(call) = m.call.as_ref() {
        col = col.children(call.transcript.iter().map(turn_line));
        if !call.partial.is_empty() {
            col = col.child(
                div()
                    .italic()
                    .text_size(px(theme::TEXT_SMALL))
                    .line_height(relative(1.5))
                    .text_color(theme::text_faint())
                    .child(format!("{}…", call.partial)),
            );
        } else if call.transcript.is_empty() {
            col = col.child(
                div()
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(theme::text_faint())
                    .child("Ce que tu dis s'écrit ici."),
            );
        }
    }
    div()
        .id("master-call-drawer")
        .flex_none()
        .w(px(340.))
        .h_full()
        .v_flex()
        .border_l_1()
        .border_color(theme::border())
        .child(
            div()
                .flex_none()
                .h(px(36.))
                .px_3()
                .h_flex()
                .items_center()
                .text_size(px(theme::TEXT_SMALL))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::text_muted())
                .child("Transcription"),
        )
        .child(
            div()
                .id("master-call-drawer-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&m.drawer_scroll)
                .child(col),
        )
        .child(
            div().flex_none().p_3().child(
                ui::composer_card(false)
                    .child(div().w_full().min_h(px(32.)).child(Textarea::new(&ws.master_input).appearance(false).bordered(false))),
            ),
        )
}

/// Sidebar reminder of a call that goes on behind another page.
pub fn call_pill(ws: &Workspace, cx: &mut Context<Workspace>) -> impl IntoElement {
    let secs = ws.master.call.as_ref().map(CallSession::secs).unwrap_or(0);
    div()
        .id("sidebar-call-pill")
        .h_flex()
        .items_center()
        .gap_2()
        .h(px(34.))
        .mb_1()
        .px(px(10.))
        .rounded_full()
        .bg(theme::green().opacity(0.16))
        .cursor_pointer()
        .hover(|d| d.bg(theme::green().opacity(0.24)))
        .text_size(px(theme::TEXT_SMALL))
        .text_color(theme::text())
        .on_click(cx.listener(|this, _, window, cx| this.toggle_master(window, cx)))
        .child(icon("phone").size_3p5().text_color(theme::green()))
        .child(div().flex_1().child("Appel en cours"))
        .child(div().font_family(theme::MONO).text_size(px(theme::TEXT_TINY)).child(voice::format_call_timer(secs)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{tail, CallMeter};
    use crate::call::CallPhase;
    use crate::call_audio::CallLevels;

    #[test]
    fn the_waves_follow_whoever_speaks() {
        let levels = Arc::new(CallLevels::default());
        let meter = CallMeter { levels: Some(levels.clone()), ..CallMeter::new() };
        levels.set_mic(0.6);
        levels.set_phase(CallPhase::Listening);
        assert_eq!(meter.current(), (0.6, false), "the user's voice");
        levels.set_muted(true);
        assert_eq!(meter.current(), (0.0, false), "flat when muted");
        levels.set_out(0.8);
        levels.set_phase(CallPhase::Speaking);
        assert_eq!(meter.current(), (0.8, true), "the Master's voice");
        levels.set_phase(CallPhase::Thinking);
        assert_eq!(meter.current().0, 0.0, "flat while thinking");
    }

    #[test]
    fn a_long_subtitle_keeps_its_end() {
        assert_eq!(tail("bonjour", 20), "bonjour");
        assert_eq!(tail("un deux trois quatre", 11), "…quatre");
    }
}
