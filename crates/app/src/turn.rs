//! Turn-taking for the Master call: voice activity, adaptive end-of-turn, barge-in,
//! and text helpers (spoken prefix, resume merge, partial-transcript accumulator).
//! Pure: the clock is the audio sample time, so everything is testable.
#![allow(dead_code)]

use std::time::Duration;

use crate::audio_dsp::dbfs;
use crate::call::CallPhase;
use crate::master::normalize;

/// Never treat anything quieter than this as speech.
const MIN_VOICED_DB: f32 = -45.0;
/// How far above the noise floor speech must sit.
const FLOOR_MARGIN_DB: f32 = 10.0;
/// Margin over the Master's own output before a sound counts as the user.
const ECHO_MARGIN_DB: f32 = 6.0;
const FLOOR_START_DB: f32 = -60.0;
const FLOOR_MAX_DB: f32 = -40.0;
const FLOOR_RATE: f32 = 0.05;
const SPEECH_START_MS: u32 = 300;
const BARGE_IN_MS: u32 = 300;
const BARGE_IN_NO_VP_MS: u32 = 450;
/// Speech dips below the threshold between words; a sound that never does for this long is the
/// room (fan, vacuum cleaner), and the floor learns it.
const STEADY_NOISE_MS: u32 = 4_000;
/// A sound that gave no word this long after it stopped was not a request.
const FALSE_START_SECS: f64 = 2.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VadState {
    pub voiced: bool,
    /// Consecutive voiced time up to this frame.
    pub voiced_ms: u32,
    /// Consecutive silent time up to this frame.
    pub silent_ms: u32,
}

/// Energy VAD with an adaptive noise floor and an echo gate.
#[derive(Debug, Clone)]
pub struct Vad {
    floor_db: f32,
    voiced_ms: u32,
    silent_ms: u32,
    frame_ms: u32,
}

impl Vad {
    pub fn new(frame_ms: u32) -> Self {
        Self { floor_db: FLOOR_START_DB, voiced_ms: 0, silent_ms: 0, frame_ms }
    }

    pub fn set_frame_ms(&mut self, ms: u32) {
        self.frame_ms = ms.max(1);
    }

    pub fn floor_db(&self) -> f32 {
        self.floor_db
    }

    pub fn threshold_db(&self) -> f32 {
        (self.floor_db + FLOOR_MARGIN_DB).max(MIN_VOICED_DB)
    }

    /// One frame of mic RMS; `echo_ref` is the RMS of what the Master is playing right now.
    pub fn frame(&mut self, rms: f32, echo_ref: f32) -> VadState {
        let db = dbfs(rms);
        let voiced = db > self.threshold_db() && db > dbfs(echo_ref) + ECHO_MARGIN_DB;
        if voiced {
            self.voiced_ms += self.frame_ms;
            self.silent_ms = 0;
        } else {
            self.voiced_ms = 0;
            self.silent_ms += self.frame_ms;
        }
        // Learn the room: EMA on unvoiced frames, so speech does not raise it, and on steady noise.
        if !voiced || self.voiced_ms >= STEADY_NOISE_MS {
            self.floor_db = (self.floor_db + FLOOR_RATE * (db.max(-80.0) - self.floor_db)).min(FLOOR_MAX_DB);
        }
        VadState { voiced, voiced_ms: self.voiced_ms, silent_ms: self.silent_ms }
    }
}

const ROUTE_WORDS: &[&str] = &[
    "go", "stop", "non", "oui", "ok", "okay", "yes", "annule", "silence", "vas y", "lance", "d'accord", "autorise",
    "refuse",
];

/// Words a French sentence cannot end on: the user is still going.
const HANGING: &[&str] = &[
    "et", "ou", "mais", "donc", "alors", "puis", "euh", "heu", "genre", "parce", "que", "qui", "de", "du", "des", "le",
    "la", "les", "un", "une", "sur", "dans", "avec", "pour", "par", "en", "au", "aux", "à", "mon", "ton", "ce", "cette",
    "si", "comme", "exemple",
];

const ROUTE_WORDS_EN: &[&str] = &[
    "go", "go ahead", "do it", "stop", "no", "yes", "yeah", "ok", "okay", "cancel", "silence", "quiet", "approve", "allow",
    "deny",
];

/// Words an English sentence cannot end on.
const HANGING_EN: &[&str] = &[
    "and", "or", "but", "so", "then", "um", "uh", "like", "because", "which", "of", "the", "a", "an", "on", "in", "with", "for",
    "by", "to", "at", "my", "your", "this", "if", "as", "example",
];

/// How long a pause must last before `text` counts as a finished request.
pub fn end_of_turn_silence(text: &str) -> Duration {
    let t = text.trim();
    let norm = normalize(t);
    let (orders, hanging) = if crate::i18n::is_en() { (ROUTE_WORDS_EN, HANGING_EN) } else { (ROUTE_WORDS, HANGING) };
    let secs = if orders.contains(&norm.as_str()) {
        0.6
    } else if t.ends_with(',') {
        2.5
    } else if t.ends_with(['.', '?', '!', '…']) {
        0.8
    } else if norm.rsplit(' ').next().is_some_and(|w| hanging.iter().any(|h| normalize(h) == w)) {
        2.5
    } else {
        1.2
    };
    Duration::from_secs_f32(secs)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnSignal {
    /// The user started talking (Listening or Thinking).
    SpeechStarted,
    /// The user talked over the Master's voice.
    BargeIn,
    /// The user finished their request.
    EndOfTurn,
    /// What started was no speech (cough, door): silence again and not a word.
    FalseStart,
}

#[derive(Debug, Clone)]
pub struct TurnDetector {
    vad: Vad,
    /// Echo cancellation is on: barge-in can be quick.
    vp: bool,
    last_t: Option<f64>,
    in_speech: bool,
    last_voiced_t: f64,
    text: String,
    last_partial_t: f64,
}

impl TurnDetector {
    /// Echo cancellation came or went with a device change.
    pub fn set_voice_processing(&mut self, vp: bool) {
        self.vp = vp;
    }

    pub fn new(vp: bool) -> Self {
        Self {
            vad: Vad::new(20),
            vp,
            last_t: None,
            in_speech: false,
            last_voiced_t: 0.0,
            text: String::new(),
            last_partial_t: 0.0,
        }
    }

    /// Forget the turn in progress.
    pub fn reset(&mut self) {
        self.in_speech = false;
        self.text.clear();
    }

    pub fn in_speech(&self) -> bool {
        self.in_speech
    }

    pub fn on_partial(&mut self, t: f64, text: &str) {
        if text != self.text {
            self.text = text.to_string();
            self.last_partial_t = t;
        }
    }

    pub fn on_frame(&mut self, t: f64, rms: f32, echo_ref: f32, phase: CallPhase, barge_allowed: bool) -> Option<TurnSignal> {
        if let Some(prev) = self.last_t {
            self.vad.set_frame_ms(((t - prev) * 1000.0).round().clamp(5.0, 100.0) as u32);
        }
        self.last_t = Some(t);
        let v = self.vad.frame(rms, echo_ref);
        if v.voiced {
            self.last_voiced_t = t;
        }
        match phase {
            CallPhase::Listening | CallPhase::Thinking => {
                if !self.in_speech && v.voiced_ms >= SPEECH_START_MS {
                    self.in_speech = true;
                    return Some(TurnSignal::SpeechStarted);
                }
                if phase == CallPhase::Listening && self.turn_over(t) {
                    self.reset();
                    return Some(TurnSignal::EndOfTurn);
                }
                if phase == CallPhase::Listening
                    && self.in_speech
                    && self.text.trim().is_empty()
                    && t - self.last_voiced_t >= FALSE_START_SECS
                {
                    self.reset();
                    return Some(TurnSignal::FalseStart);
                }
                None
            }
            CallPhase::Speaking => {
                let need = if self.vp { BARGE_IN_MS } else { BARGE_IN_NO_VP_MS };
                if barge_allowed && !self.in_speech && v.voiced_ms >= need {
                    self.in_speech = true;
                    return Some(TurnSignal::BargeIn);
                }
                None
            }
            _ => None,
        }
    }

    /// Text heard, a long enough pause, and a transcript that has stopped moving.
    fn turn_over(&self, t: f64) -> bool {
        if self.text.trim().is_empty() {
            return false;
        }
        let need = end_of_turn_silence(&self.text).as_secs_f64();
        // A voice too soft for the VAD leaves only the transcript to tell the pause.
        let quiet = if self.in_speech { 0.6 * need } else { need };
        t - self.last_voiced_t >= need && t - self.last_partial_t >= quiet
    }
}

/// The part of `text` the voice had already said after `played` of `total` seconds,
/// cut back to a whole word.
pub fn spoken_prefix(text: &str, played: f64, total: f64) -> &str {
    if total <= 0.0 || played <= 0.0 {
        return "";
    }
    if played >= total {
        return text;
    }
    let chars = text.chars().count();
    let n = (chars as f64 * played / total) as usize;
    let cut = text.char_indices().nth(n).map(|(i, _)| i).unwrap_or(text.len());
    if text[cut..].starts_with(char::is_whitespace) {
        return text[..cut].trim_end();
    }
    match text[..cut].rfind(char::is_whitespace) {
        Some(sp) => text[..sp].trim_end(),
        None => "",
    }
}

/// Join the request that was cut short with the user's continuation, dropping words
/// the recognizer repeated at the seam.
pub fn merge_resume(prev: &str, new: &str) -> String {
    let (prev, new) = (prev.trim(), new.trim());
    if prev.is_empty() {
        return new.to_string();
    }
    if new.is_empty() {
        return prev.to_string();
    }
    let a: Vec<&str> = prev.split_whitespace().collect();
    let b: Vec<&str> = new.split_whitespace().collect();
    let same = |x: &str, y: &str| normalize(x) == normalize(y);
    let max = a.len().min(b.len());
    let overlap = (1..=max).rev().find(|&k| a[a.len() - k..].iter().zip(&b[..k]).all(|(x, y)| same(x, y))).unwrap_or(0);
    let rest = b[overlap..].join(" ");
    if rest.is_empty() { prev.to_string() } else { format!("{prev} {rest}") }
}

#[derive(Debug, Clone)]
struct Region {
    start: f64,
    end: f64,
    text: String,
}

/// Keeps earlier recognized speech when the recognizer starts a new region without
/// finalizing the previous one (port of the speech crate's `TranscriptAccumulator`).
#[derive(Debug, Clone, Default)]
pub struct Accumulator {
    history: Vec<Region>,
    current: Option<Region>,
    pending: Option<String>,
}

const TOLERANCE: f64 = 0.15;

impl Accumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// `segs` are `(timestamp, duration)` of the hypothesis segments.
    pub fn update(&mut self, formatted: &str, segs: &[(f64, f64)]) -> String {
        let timed: Vec<&(f64, f64)> = segs.iter().filter(|(_, d)| *d > 0.0).collect();
        let (Some(first), Some(last)) = (timed.first(), timed.last()) else {
            // Zero timestamps while a hypothesis is being built: keep it provisional.
            self.pending = Some(formatted.to_string());
            return self.combined();
        };
        let incoming = Region { start: first.0, end: last.0 + last.1, text: formatted.to_string() };
        match self.current.take() {
            Some(cur) if incoming.start > cur.end + TOLERANCE => {
                self.history.push(cur);
                self.current = Some(incoming);
            }
            _ => self.current = Some(incoming),
        }
        self.pending = None;
        self.combined()
    }

    fn combined(&self) -> String {
        let mut parts: Vec<&str> = self.history.iter().map(|r| r.text.as_str()).collect();
        if let Some(c) = &self.current {
            parts.push(&c.text);
        }
        if let Some(p) = self.pending.as_deref().filter(|p| !p.is_empty()) {
            match &self.current {
                Some(c) => {
                    if p != c.text && !c.text.starts_with(p) && !p.starts_with(c.text.as_str()) {
                        parts.push(p);
                    } else if p.starts_with(c.text.as_str()) {
                        parts.pop();
                        parts.push(p);
                    }
                }
                None => parts.push(p),
            }
        }
        parts.into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn amp(db: f32) -> f32 {
        10f32.powf(db / 20.0)
    }

    fn secs(text: &str) -> f64 {
        end_of_turn_silence(text).as_secs_f64()
    }

    #[test]
    fn silence_depends_on_how_the_sentence_ends() {
        assert!((secs("lance un agent sur") - 2.5).abs() < 1e-6);
        assert!((secs("fais le point.") - 0.8).abs() < 1e-6);
        assert!((secs("go") - 0.6).abs() < 1e-6);
        assert!((secs("Go.") - 0.6).abs() < 1e-6);
        assert!((secs("lance un agent,") - 2.5).abs() < 1e-6);
        assert!((secs("lance un agent sur le login") - 1.2).abs() < 1e-6);
        assert!((secs("je voudrais aller à") - 2.5).abs() < 1e-6);
    }

    #[test]
    fn vad_floor_adapts_to_a_noisy_room() {
        let mut v = Vad::new(20);
        assert!(v.frame(amp(-44.0), 0.0).voiced);
        for _ in 0..200 {
            v.frame(amp(-52.0), 0.0);
        }
        assert!(v.floor_db() > -56.0, "{}", v.floor_db());
        assert!(!v.frame(amp(-44.0), 0.0).voiced);
        assert!(v.frame(amp(-20.0), 0.0).voiced);
    }

    #[test]
    fn vad_echo_gate_rejects_the_masters_own_voice() {
        let mut v = Vad::new(20);
        // Mic at -20 dB while the Master plays at -18 dB: that is echo.
        assert!(!v.frame(amp(-20.0), amp(-18.0)).voiced);
        // The user clearly louder than the output: voiced.
        assert!(v.frame(amp(-10.0), amp(-18.0)).voiced);
    }

    fn feed(td: &mut TurnDetector, t: &mut f64, secs: f64, db: f32, echo: f32, phase: CallPhase, barge: bool) -> Vec<TurnSignal> {
        let mut out = Vec::new();
        for _ in 0..(secs / 0.02).round() as usize {
            *t += 0.02;
            out.extend(td.on_frame(*t, amp(db), echo, phase, barge));
        }
        out
    }

    #[test]
    fn speech_start_then_end_of_turn_after_the_adaptive_pause() {
        let mut td = TurnDetector::new(true);
        let mut t = 0.0;
        assert_eq!(feed(&mut td, &mut t, 0.5, -60.0, 0.0, CallPhase::Listening, false), vec![]);
        assert_eq!(feed(&mut td, &mut t, 0.5, -20.0, 0.0, CallPhase::Listening, false), vec![TurnSignal::SpeechStarted]);
        td.on_partial(t, "fais le point.");
        // 0.6 s of silence is not enough for a '.' ending (0.8 s)...
        assert_eq!(feed(&mut td, &mut t, 0.6, -60.0, 0.0, CallPhase::Listening, false), vec![]);
        // ...0.4 s more is.
        assert_eq!(feed(&mut td, &mut t, 0.4, -60.0, 0.0, CallPhase::Listening, false), vec![TurnSignal::EndOfTurn]);
        assert!(!td.in_speech());
    }

    #[test]
    fn a_pause_after_a_hanging_word_does_not_end_the_turn() {
        let mut td = TurnDetector::new(true);
        let mut t = 0.0;
        feed(&mut td, &mut t, 0.5, -20.0, 0.0, CallPhase::Listening, false);
        td.on_partial(t, "lance un agent sur");
        assert_eq!(feed(&mut td, &mut t, 2.0, -60.0, 0.0, CallPhase::Listening, false), vec![]);
        td.on_partial(t, "lance un agent sur le login");
        assert_eq!(feed(&mut td, &mut t, 2.0, -60.0, 0.0, CallPhase::Listening, false), vec![TurnSignal::EndOfTurn]);
    }

    #[test]
    fn no_end_of_turn_without_text_or_while_the_transcript_is_moving() {
        let mut td = TurnDetector::new(true);
        let mut t = 0.0;
        feed(&mut td, &mut t, 0.5, -20.0, 0.0, CallPhase::Listening, false);
        assert_eq!(feed(&mut td, &mut t, 1.9, -60.0, 0.0, CallPhase::Listening, false), vec![]);
        td.on_partial(t, "go");
        // Partial just arrived: wait 0.6 * 0.6 s before ending.
        assert_eq!(feed(&mut td, &mut t, 0.2, -60.0, 0.0, CallPhase::Listening, false), vec![]);
        assert_eq!(feed(&mut td, &mut t, 0.3, -60.0, 0.0, CallPhase::Listening, false), vec![TurnSignal::EndOfTurn]);
    }

    #[test]
    fn a_sound_without_words_is_a_false_start() {
        let mut td = TurnDetector::new(true);
        let mut t = 0.0;
        feed(&mut td, &mut t, 0.5, -20.0, 0.0, CallPhase::Thinking, false);
        assert_eq!(feed(&mut td, &mut t, 1.9, -60.0, 0.0, CallPhase::Listening, false), vec![]);
        // Once, not on every frame after it.
        assert_eq!(feed(&mut td, &mut t, 3.0, -60.0, 0.0, CallPhase::Listening, false), vec![TurnSignal::FalseStart]);
    }

    #[test]
    fn a_fan_that_starts_does_not_keep_the_turn_open() {
        let mut td = TurnDetector::new(true);
        let mut t = 0.0;
        feed(&mut td, &mut t, 1.0, -20.0, 0.0, CallPhase::Listening, false);
        td.on_partial(t, "fais le point.");
        assert_eq!(feed(&mut td, &mut t, 7.0, -40.0, 0.0, CallPhase::Listening, false), vec![TurnSignal::EndOfTurn]);
        // The user is still heard over it.
        assert_eq!(feed(&mut td, &mut t, 0.5, -20.0, 0.0, CallPhase::Listening, false), vec![TurnSignal::SpeechStarted]);
    }

    #[test]
    fn barge_in_needs_300ms_continuous_and_450_without_echo_cancellation() {
        let mut td = TurnDetector::new(true);
        let mut t = 0.0;
        // 200 ms burst, a gap, 200 ms burst: never 300 ms in a row.
        assert_eq!(feed(&mut td, &mut t, 0.2, -10.0, amp(-30.0), CallPhase::Speaking, true), vec![]);
        feed(&mut td, &mut t, 0.1, -70.0, amp(-30.0), CallPhase::Speaking, true);
        assert_eq!(feed(&mut td, &mut t, 0.2, -10.0, amp(-30.0), CallPhase::Speaking, true), vec![]);
        assert_eq!(feed(&mut td, &mut t, 0.2, -10.0, amp(-30.0), CallPhase::Speaking, true), vec![TurnSignal::BargeIn]);
        // Not allowed: no signal.
        let mut off = TurnDetector::new(true);
        let mut t2 = 0.0;
        assert_eq!(feed(&mut off, &mut t2, 1.0, -10.0, 0.0, CallPhase::Speaking, false), vec![]);
        // No echo cancellation: needs 450 ms.
        let mut raw = TurnDetector::new(false);
        let mut t3 = 0.0;
        assert_eq!(feed(&mut raw, &mut t3, 0.4, -10.0, 0.0, CallPhase::Speaking, true), vec![]);
        assert_eq!(feed(&mut raw, &mut t3, 0.1, -10.0, 0.0, CallPhase::Speaking, true), vec![TurnSignal::BargeIn]);
    }

    #[test]
    fn echo_of_the_masters_voice_never_barges_in() {
        let mut td = TurnDetector::new(true);
        let mut t = 0.0;
        assert_eq!(feed(&mut td, &mut t, 2.0, -20.0, amp(-18.0), CallPhase::Speaking, true), vec![]);
    }

    #[test]
    fn speaking_over_the_thinking_phase_signals_speech_started() {
        let mut td = TurnDetector::new(true);
        let mut t = 0.0;
        assert_eq!(feed(&mut td, &mut t, 0.5, -20.0, 0.0, CallPhase::Thinking, false), vec![TurnSignal::SpeechStarted]);
    }

    #[test]
    fn spoken_prefix_snaps_to_words() {
        let s = "un deux trois quatre";
        assert_eq!(spoken_prefix(s, 0.0, 4.0), "");
        assert_eq!(spoken_prefix(s, 2.0, 4.0), "un deux");
        assert_eq!(spoken_prefix(s, 4.0, 4.0), s);
        assert_eq!(spoken_prefix(s, 9.0, 4.0), s);
        assert_eq!(spoken_prefix(s, 1.0, 0.0), "");
        // Lands exactly on a space.
        assert_eq!(spoken_prefix("ab cd", 0.4, 1.0), "ab");
        // Accents are cut on char boundaries.
        assert_eq!(spoken_prefix("élève à l'école", 0.4, 1.0), "élève");
    }

    #[test]
    fn merge_drops_the_repeated_words_at_the_seam() {
        assert_eq!(merge_resume("lance un agent sur", "sur le projet deux"), "lance un agent sur le projet deux");
        assert_eq!(merge_resume("lance un agent", "lance un agent sur le login"), "lance un agent sur le login");
        assert_eq!(merge_resume("lance un agent", "sur le login"), "lance un agent sur le login");
        assert_eq!(merge_resume("", "bonjour"), "bonjour");
        assert_eq!(merge_resume("bonjour", ""), "bonjour");
        assert_eq!(merge_resume("Va sur", "va sur"), "Va sur");
    }

    #[test]
    fn accumulator_keeps_the_earlier_region_after_a_reset() {
        let mut a = Accumulator::new();
        assert_eq!(a.update("bonjour", &[(0.0, 1.0)]), "bonjour");
        // Revision of the same region.
        assert_eq!(a.update("bonjour à tous", &[(0.0, 1.6)]), "bonjour à tous");
        // The recognizer restarts later in the audio without finalizing.
        assert_eq!(a.update("lance", &[(3.0, 0.5)]), "bonjour à tous lance");
        assert_eq!(a.update("lance un agent", &[(3.0, 1.2)]), "bonjour à tous lance un agent");
    }

    #[test]
    fn accumulator_handles_untimed_hypotheses() {
        let mut a = Accumulator::new();
        assert_eq!(a.update("salut", &[(0.0, 0.0)]), "salut");
        assert_eq!(a.update("salut toi", &[(0.0, 0.0)]), "salut toi");
        assert_eq!(a.update("salut toi", &[(0.0, 1.0)]), "salut toi");
        // A different untimed hypothesis is appended as a new region.
        assert_eq!(a.update("autre chose", &[]), "salut toi autre chose");
    }

    #[test]
    fn an_unfinished_english_sentence_is_waited_for() {
        crate::i18n::set_language(crate::i18n::Language::En);
        assert_eq!(end_of_turn_silence("go ahead"), Duration::from_secs_f32(0.6));
        assert_eq!(end_of_turn_silence("add a button and"), Duration::from_secs_f32(2.5));
        assert_eq!(end_of_turn_silence("add a button"), Duration::from_secs_f32(1.2));
    }
}
