//! Master voice call: pure state machine and session bookkeeping. No audio, no UI;
//! the glue feeds it `CallInput`s and performs the `CallEffect`s it returns.
#![allow(dead_code)]

use crate::i18n::t;
use std::time::{Duration, Instant};

use crate::master::tokens_label;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPhase {
    Idle,
    /// Start chime playing, nothing is heard yet.
    Ringing,
    /// The mic is open, the user may talk.
    Listening,
    /// The request is with the model.
    Thinking,
    /// The Master's voice is playing.
    Speaking,
    /// Hung up, end chime playing.
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallInput {
    Start,
    ChimeDone,
    /// The user finished a turn (end-of-turn silence).
    TurnEnded,
    /// The model answered.
    Reply,
    /// The Master speaks on its own (agent announcement) while listening.
    Announce,
    /// The voice finished playing.
    SpeechDone,
    /// The user talked over the Master's voice.
    BargeIn,
    /// The user resumed talking while the model was still thinking.
    Resume,
    /// The model call failed.
    Failed,
    HangUp,
    EndChimeDone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallEffect {
    PlayStartChime,
    Listen,
    StopListen,
    Submit,
    CancelModel,
    StopVoice,
    PlayEndChime,
    PushRecap,
    Close,
}

/// One transition: the next phase and what the glue must do.
pub fn step(phase: CallPhase, input: CallInput) -> (CallPhase, Vec<CallEffect>) {
    use CallEffect as E;
    use CallInput as I;
    use CallPhase as P;
    match (phase, input) {
        (P::Idle, I::Start) => (P::Ringing, vec![E::PlayStartChime]),
        (P::Ringing, I::ChimeDone) => (P::Listening, vec![E::Listen]),
        (P::Listening, I::TurnEnded) => (P::Thinking, vec![E::StopListen, E::Submit]),
        (P::Thinking, I::Reply) => (P::Speaking, vec![]),
        (P::Listening, I::Announce) => (P::Speaking, vec![E::StopListen]),
        (P::Thinking, I::Resume) => (P::Listening, vec![E::CancelModel, E::Listen]),
        (P::Thinking, I::Failed) => (P::Listening, vec![E::Listen]),
        (P::Speaking, I::SpeechDone) => (P::Listening, vec![E::Listen]),
        (P::Speaking, I::BargeIn) => (P::Listening, vec![E::StopVoice, E::Listen]),
        (P::Ringing | P::Listening | P::Thinking | P::Speaking, I::HangUp) => {
            let mut fx = Vec::new();
            match phase {
                P::Listening => fx.push(E::StopListen),
                P::Thinking => fx.push(E::CancelModel),
                P::Speaking => fx.push(E::StopVoice),
                _ => {}
            }
            fx.extend([E::PlayEndChime, E::PushRecap]);
            (P::Ended, fx)
        }
        (P::Ended, I::EndChimeDone) => (P::Idle, vec![E::Close]),
        _ => (phase, vec![]),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    User,
    Master,
}

/// One line of the in-memory call transcript.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Turn {
    pub who: Speaker,
    pub text: String,
    /// The Master was cut off while saying this.
    pub interrupted: bool,
}

#[derive(Debug, Clone)]
pub struct CallSession {
    pub phase: CallPhase,
    pub started: Instant,
    pub muted: bool,
    pub transcript: Vec<Turn>,
    /// Live partial recognition of the turn in progress.
    pub partial: String,
    pub agents_launched: u32,
    /// Tokens spent by the Master during this call.
    pub tokens: u64,
    /// Previous request to merge with the next turn after an early cut.
    pub pending_merge: Option<String>,
    pub speaking_since: Option<Instant>,
    /// Generation counter: bumped to drop stale replies and playbacks.
    pub generation: u64,
}

impl CallSession {
    pub fn new() -> Self {
        Self {
            phase: CallPhase::Idle,
            started: Instant::now(),
            muted: false,
            transcript: Vec::new(),
            partial: String::new(),
            agents_launched: 0,
            tokens: 0,
            pending_merge: None,
            speaking_since: None,
            generation: 0,
        }
    }

    /// Apply `input`, keeping the speaking timestamp in step; returns the effects to run.
    pub fn apply(&mut self, input: CallInput) -> Vec<CallEffect> {
        let (next, fx) = step(self.phase, input);
        if next == CallPhase::Speaking && self.phase != CallPhase::Speaking {
            self.speaking_since = Some(Instant::now());
        } else if next != CallPhase::Speaking {
            self.speaking_since = None;
        }
        // The call lasts from the moment the user can talk, not from the permission dialogs.
        if self.phase == CallPhase::Ringing && next == CallPhase::Listening {
            self.started = Instant::now();
        }
        self.phase = next;
        fx
    }

    pub fn secs(&self) -> u64 {
        if matches!(self.phase, CallPhase::Idle | CallPhase::Ringing) {
            return 0;
        }
        self.started.elapsed().as_secs()
    }

    pub fn recap(&self) -> String {
        recap_label(self.secs(), self.agents_launched, self.tokens)
    }
}

impl Default for CallSession {
    fn default() -> Self {
        Self::new()
    }
}

/// "4 min 12 · 2 agents lancés · 1,8k tokens". Zero counts are left out.
pub fn recap_label(secs: u64, agents: u32, tokens: u64) -> String {
    let mut parts = vec![match secs {
        0 => t("Moins d'une seconde", "Less than a second").to_string(),
        1..=59 => format!("{secs} s"),
        _ => tr!("{} min {:02}", "{} min {:02}", secs / 60, secs % 60),
    }];
    match agents {
        0 => {}
        1 => parts.push(t("1 agent lancé", "1 agent launched").to_string()),
        n => parts.push(tr!("{n} agents lancés", "{n} agents launched")),
    }
    if tokens > 0 {
        let plural = if tokens > 1 { "s" } else { "" };
        parts.push(format!("{} token{plural}", tokens_label(tokens)));
    }
    parts.join(" · ")
}

/// Talking over the voice this soon after it started means "I was still talking":
/// the Master drops its reply and the previous request is resumed.
pub fn resume_window(speaking_for: Duration) -> bool {
    speaking_for < Duration::from_secs(2)
}

#[cfg(test)]
mod tests {
    use super::*;
    use CallEffect as E;
    use CallInput as I;
    use CallPhase as P;

    #[test]
    fn happy_path() {
        let mut p = P::Idle;
        for (input, next, fx) in [
            (I::Start, P::Ringing, vec![E::PlayStartChime]),
            (I::ChimeDone, P::Listening, vec![E::Listen]),
            (I::TurnEnded, P::Thinking, vec![E::StopListen, E::Submit]),
            (I::Reply, P::Speaking, vec![]),
            (I::SpeechDone, P::Listening, vec![E::Listen]),
            (I::HangUp, P::Ended, vec![E::StopListen, E::PlayEndChime, E::PushRecap]),
            (I::EndChimeDone, P::Idle, vec![E::Close]),
        ] {
            let (n, f) = step(p, input);
            assert_eq!((n, f), (next, fx), "{p:?} + {input:?}");
            p = n;
        }
    }

    #[test]
    fn hang_up_from_any_live_phase_ends_with_chime_and_recap() {
        for phase in [P::Ringing, P::Listening, P::Thinking, P::Speaking] {
            let (n, fx) = step(phase, I::HangUp);
            assert_eq!(n, P::Ended);
            assert!(fx.ends_with(&[E::PlayEndChime, E::PushRecap]), "{phase:?}");
        }
        assert!(step(P::Thinking, I::HangUp).1.contains(&E::CancelModel));
        assert!(step(P::Speaking, I::HangUp).1.contains(&E::StopVoice));
    }

    #[test]
    fn barge_in_only_while_speaking() {
        assert_eq!(step(P::Speaking, I::BargeIn), (P::Listening, vec![E::StopVoice, E::Listen]));
        for phase in [P::Idle, P::Ringing, P::Listening, P::Thinking, P::Ended] {
            assert_eq!(step(phase, I::BargeIn), (phase, vec![]));
        }
    }

    #[test]
    fn resume_while_thinking_cancels_the_model() {
        assert_eq!(step(P::Thinking, I::Resume), (P::Listening, vec![E::CancelModel, E::Listen]));
        assert_eq!(step(P::Thinking, I::Failed), (P::Listening, vec![E::Listen]));
        assert_eq!(step(P::Listening, I::Resume), (P::Listening, vec![]));
    }

    #[test]
    fn an_announcement_stops_listening_while_it_plays() {
        assert_eq!(step(P::Listening, I::Announce), (P::Speaking, vec![E::StopListen]));
        assert_eq!(step(P::Thinking, I::Announce), (P::Thinking, vec![]));
    }

    #[test]
    fn invalid_inputs_are_no_ops() {
        assert_eq!(step(P::Idle, I::TurnEnded), (P::Idle, vec![]));
        assert_eq!(step(P::Idle, I::HangUp), (P::Idle, vec![]));
        assert_eq!(step(P::Listening, I::Reply), (P::Listening, vec![]));
        assert_eq!(step(P::Ended, I::Start), (P::Ended, vec![]));
        assert_eq!(step(P::Ended, I::HangUp), (P::Ended, vec![]));
    }

    #[test]
    fn session_tracks_speaking_since() {
        let mut s = CallSession::new();
        s.apply(I::Start);
        s.apply(I::ChimeDone);
        s.apply(I::TurnEnded);
        assert!(s.speaking_since.is_none());
        s.apply(I::Reply);
        assert!(s.speaking_since.is_some());
        s.apply(I::BargeIn);
        assert!(s.speaking_since.is_none());
        assert_eq!(s.phase, P::Listening);
    }

    #[test]
    fn the_clock_starts_once_connected() {
        let mut s = CallSession::new();
        s.started = Instant::now() - Duration::from_secs(30);
        s.apply(I::Start);
        assert_eq!(s.secs(), 0);
        s.apply(I::ChimeDone);
        assert_eq!(s.secs(), 0);
        s.started = Instant::now() - Duration::from_secs(30);
        s.apply(I::TurnEnded);
        assert_eq!(s.secs(), 30);
    }

    #[test]
    fn recap_wording() {
        assert_eq!(recap_label(252, 2, 1_800), "4 min 12 · 2 agents lancés · 1,8k tokens");
        assert_eq!(recap_label(42, 1, 860), "42 s · 1 agent lancé · 860 tokens");
        assert_eq!(recap_label(65, 0, 0), "1 min 05");
        assert_eq!(recap_label(0, 0, 0), "Moins d'une seconde");
        assert_eq!(recap_label(10, 0, 1), "10 s · 1 token");
    }

    #[test]
    fn resume_window_is_two_seconds() {
        assert!(resume_window(Duration::from_millis(1_999)));
        assert!(!resume_window(Duration::from_secs(2)));
    }
}
