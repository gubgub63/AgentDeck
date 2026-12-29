//! The call's ears: 20 ms mic frames in, turn events out. Runs on the call audio worker.
//! Keeps 1 s of pre-roll, opens one recognition task per user turn and lets `TurnDetector`
//! decide when the user starts, cuts the Master off, or is done.

use std::collections::VecDeque;
use std::sync::mpsc::Sender;

#[cfg(target_os = "macos")]
use speech::{
    AudioBufferRecognitionRequest, AudioBufferRecognitionTask, CallbackQueue, RecognitionRequestOptions,
    RecognitionTaskEvent, SpeechRecognizer, TaskHint,
};
#[cfg(not(target_os = "macos"))]
use crate::speech_stub::{
    AudioBufferRecognitionRequest, AudioBufferRecognitionTask, CallbackQueue, RecognitionRequestOptions,
    RecognitionTaskEvent, SpeechRecognizer, TaskHint,
};

use crate::call::CallPhase;
use crate::dictation::RECOGNIZER_UNAVAILABLE;
use crate::turn::{merge_resume, Accumulator, TurnDetector, TurnSignal};

/// Audio kept from before a task starts, so the first word is not lost.
const PRE_ROLL_SECS: f64 = 1.0;
/// Pause before a new task after one ended on its own.
const RETRY_SECS: f64 = 0.5;
/// A task that ends this quickly without a word counts as a failure...
const QUICK_END_SECS: f64 = 1.0;
/// ...and this many in a row mean recognition does not work.
const MAX_QUICK_ENDS: u32 = 3;

/// What the recognizer reports, tagged by the caller with the task it came from.
#[derive(Debug, Clone, PartialEq)]
pub enum Heard {
    /// Hypothesis and its `(timestamp, duration)` segments.
    Words { text: String, segments: Vec<(f64, f64)> },
    /// The task ended on its own.
    Ended,
}

/// What the ears tell the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ear {
    SpeechStarted,
    BargeIn,
    Partial(String),
    Turn(String),
    /// What started was no speech: silence again and not a word.
    FalseStart,
    Failed(String),
}

pub trait Recognizer {
    type Task: Task;
    /// Open a task whose reports carry `id`.
    fn start(&mut self, id: u64) -> Result<Self::Task, String>;
}

pub trait Task {
    fn append(&self, rate: f64, samples: &[f32]);
    /// No more audio is coming.
    fn end(&self);
}

pub struct Listener<R: Recognizer> {
    recognizer: R,
    detector: TurnDetector,
    accumulator: Accumulator,
    task: Option<R::Task>,
    task_id: u64,
    task_started: f64,
    /// Text of earlier tasks of the same turn.
    carried: String,
    /// Text of the turn so far.
    text: String,
    pre_roll: VecDeque<Vec<f32>>,
    pre_roll_len: usize,
    rate: f64,
    /// Seconds of audio heard.
    t: f64,
    retry_at: f64,
    quick_ends: u32,
    phase: CallPhase,
}

impl<R: Recognizer> Listener<R> {
    pub fn new(recognizer: R, voice_processing: bool) -> Self {
        Self {
            recognizer,
            detector: TurnDetector::new(voice_processing),
            accumulator: Accumulator::new(),
            task: None,
            task_id: 0,
            task_started: 0.0,
            carried: String::new(),
            text: String::new(),
            pre_roll: VecDeque::new(),
            pre_roll_len: 0,
            rate: 0.0,
            t: 0.0,
            retry_at: 0.0,
            quick_ends: 0,
            phase: CallPhase::Idle,
        }
    }

    pub fn set_voice_processing(&mut self, on: bool) {
        self.detector.set_voice_processing(on);
    }

    /// Forget the turn in progress (mute, phase change).
    pub fn reset(&mut self) {
        self.drop_task();
        self.detector.reset();
        self.clear_pre_roll();
        self.retry_at = 0.0;
    }

    fn drop_task(&mut self) {
        self.task = None;
        // Late reports of the dropped task no longer match.
        self.task_id = self.task_id.wrapping_add(1);
        self.accumulator = Accumulator::new();
        self.carried.clear();
        self.text.clear();
    }

    fn clear_pre_roll(&mut self) {
        self.pre_roll.clear();
        self.pre_roll_len = 0;
    }

    fn remember(&mut self, frame: &[f32]) {
        self.pre_roll.push_back(frame.to_vec());
        self.pre_roll_len += frame.len();
        let max = (self.rate * PRE_ROLL_SECS) as usize;
        while self.pre_roll_len > max {
            let Some(old) = self.pre_roll.pop_front() else { break };
            self.pre_roll_len -= old.len();
        }
    }

    fn enter(&mut self, phase: CallPhase) {
        let from = std::mem::replace(&mut self.phase, phase);
        if from == phase {
            return;
        }
        // Barge-in and "still talking" keep what was already captured.
        if phase == CallPhase::Listening && self.detector.in_speech() {
            return;
        }
        // Anything else starts clean: the pre-roll may hold the chime or the Master's voice.
        self.reset();
    }

    /// One mic frame; `echo_ref` is the RMS of what the Master plays right now.
    pub fn frame(&mut self, samples: &[f32], rate: f64, rms: f32, echo_ref: f32, phase: CallPhase, barge_allowed: bool) -> Vec<Ear> {
        if rate != self.rate {
            // Device change: one task cannot mix sample rates.
            self.reset();
            self.rate = rate;
        }
        self.enter(phase);
        self.t += samples.len() as f64 / rate.max(1.0);
        self.remember(samples);
        let mut out = Vec::new();
        let signal = self.detector.on_frame(self.t, rms, echo_ref, phase, barge_allowed);
        match signal {
            Some(TurnSignal::SpeechStarted) => out.push(Ear::SpeechStarted),
            Some(TurnSignal::BargeIn) => out.push(Ear::BargeIn),
            Some(TurnSignal::FalseStart) => out.push(Ear::FalseStart),
            _ => {}
        }
        // No task while the Master thinks or speaks, unless the user starts talking.
        let wanted = phase == CallPhase::Listening
            || matches!(signal, Some(TurnSignal::SpeechStarted | TurnSignal::BargeIn));
        if let Some(task) = &self.task {
            task.append(rate, samples);
        } else if wanted && self.t >= self.retry_at {
            self.task_id = self.task_id.wrapping_add(1);
            match self.recognizer.start(self.task_id) {
                Ok(task) => {
                    for chunk in &self.pre_roll {
                        task.append(rate, chunk);
                    }
                    self.task = Some(task);
                    self.task_started = self.t;
                }
                Err(message) => {
                    self.retry_at = f64::INFINITY;
                    out.push(Ear::Failed(message));
                }
            }
        }
        if signal == Some(TurnSignal::EndOfTurn) {
            if let Some(task) = &self.task {
                task.end();
            }
            let text = self.text.trim().to_string();
            self.drop_task();
            self.clear_pre_roll();
            if !text.is_empty() {
                out.push(Ear::Turn(text));
            }
        }
        out
    }

    /// A report of the task `id`.
    pub fn heard(&mut self, id: u64, heard: Heard) -> Option<Ear> {
        if id != self.task_id || self.task.is_none() {
            return None;
        }
        match heard {
            Heard::Words { text, segments } => {
                let text = merge_resume(&self.carried, &self.accumulator.update(&text, &segments));
                if text == self.text {
                    return None;
                }
                self.quick_ends = 0;
                self.detector.on_partial(self.t, &text);
                self.text = text.clone();
                Some(Ear::Partial(text))
            }
            Heard::Ended => {
                // Keep the words for the next task of this turn.
                self.task = None;
                self.carried = self.text.clone();
                self.accumulator = Accumulator::new();
                self.retry_at = self.t + RETRY_SECS;
                if self.text.is_empty() && self.t - self.task_started < QUICK_END_SECS {
                    self.quick_ends += 1;
                    if self.quick_ends >= MAX_QUICK_ENDS {
                        self.retry_at = f64::INFINITY;
                        return Some(Ear::Failed(RECOGNIZER_UNAVAILABLE.into()));
                    }
                } else {
                    self.quick_ends = 0;
                    // What it heard is transcribed already: do not send it twice.
                    self.clear_pre_roll();
                }
                None
            }
        }
    }
}

/// The user talks to the Master in the language of the app, whatever that of the system.
pub fn locale() -> &'static str {
    crate::i18n::t("fr-FR", "en-US")
}

/// The recognizer of the call; the system's own when that language is not available.
pub fn call_recognizer() -> SpeechRecognizer {
    SpeechRecognizer::with_locale(locale()).ok().filter(|r| r.is_available()).unwrap_or_else(SpeechRecognizer::new)
}

/// Apple's recognizer, fed with our own buffers.
pub struct AppleRecognizer<M: Send + 'static> {
    recognizer: SpeechRecognizer,
    /// Words to expect (project names): speech would write them any other way.
    vocabulary: Vec<String>,
    tx: Sender<M>,
    wrap: fn(u64, Heard) -> M,
}

impl<M: Send + 'static> AppleRecognizer<M> {
    /// Reports of the tasks are sent on `tx`, wrapped by `wrap`.
    pub fn new(vocabulary: Vec<String>, tx: Sender<M>, wrap: fn(u64, Heard) -> M) -> Self {
        let recognizer = call_recognizer().with_callback_queue(CallbackQueue::background());
        Self { recognizer, vocabulary, tx, wrap }
    }
}

impl<M: Send + 'static> Recognizer for AppleRecognizer<M> {
    type Task = AudioBufferRecognitionTask;

    fn start(&mut self, id: u64) -> Result<Self::Task, String> {
        let request = AudioBufferRecognitionRequest::new().with_options(
            RecognitionRequestOptions::new()
                .with_should_report_partial_results(true)
                .with_task_hint(TaskHint::Dictation)
                .with_adds_punctuation(true)
                .with_contextual_strings(self.vocabulary.iter().cloned()),
        );
        let (tx, wrap) = (self.tx.clone(), self.wrap);
        self.recognizer
            .start_audio_buffer_task(&request, move |event| {
                let heard = match event {
                    RecognitionTaskEvent::DidHypothesizeTranscription(t) => words(t),
                    RecognitionTaskEvent::DidFinishRecognition(r) => words(r.best_transcription),
                    RecognitionTaskEvent::DidFinishSuccessfully(_) | RecognitionTaskEvent::WasCancelled => Heard::Ended,
                    _ => return,
                };
                let _ = tx.send(wrap(id, heard));
            })
            .map_err(|e| crate::dictation::blocked_from_error(&e))
    }
}

#[cfg(target_os = "macos")]
type Transcription = speech::Transcription;
#[cfg(not(target_os = "macos"))]
type Transcription = crate::speech_stub::Transcription;

fn words(t: Transcription) -> Heard {
    Heard::Words {
        segments: t.segments.iter().map(|s| (s.timestamp, s.duration)).collect(),
        text: t.formatted_string,
    }
}

impl Task for AudioBufferRecognitionTask {
    fn append(&self, rate: f64, samples: &[f32]) {
        // A frame the framework refuses is dropped; a dead task reports `Ended`.
        let _ = self.append_interleaved_f32(rate, 1, samples);
    }

    fn end(&self) {
        self.end_audio();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    const RATE: f64 = 16_000.0;

    /// Samples each started task received.
    #[derive(Default, Clone)]
    struct Fake(Rc<RefCell<Vec<usize>>>);

    struct FakeTask(Rc<RefCell<Vec<usize>>>, usize);

    impl Recognizer for Fake {
        type Task = FakeTask;
        fn start(&mut self, _id: u64) -> Result<FakeTask, String> {
            self.0.borrow_mut().push(0);
            Ok(FakeTask(self.0.clone(), self.0.borrow().len() - 1))
        }
    }

    impl Task for FakeTask {
        fn append(&self, _rate: f64, samples: &[f32]) {
            self.0.borrow_mut()[self.1] += samples.len();
        }
        fn end(&self) {}
    }

    fn run(l: &mut Listener<Fake>, secs: f64, rms: f32, phase: CallPhase) -> Vec<Ear> {
        let frame = vec![0.0f32; 320];
        (0..(secs / 0.02).round() as usize)
            .flat_map(|_| l.frame(&frame, RATE, rms, 0.0, phase, true))
            .collect()
    }

    fn say(l: &mut Listener<Fake>, text: &str) -> Option<Ear> {
        l.heard(l.task_id, Heard::Words { text: text.into(), segments: vec![(0.0, 0.5)] })
    }

    #[test]
    fn a_turn_is_heard_then_sent_after_the_pause() {
        let fake = Fake::default();
        let mut l = Listener::new(fake.clone(), true);
        assert_eq!(run(&mut l, 0.5, 0.2, CallPhase::Listening), vec![Ear::SpeechStarted]);
        assert_eq!(say(&mut l, "fais le point."), Some(Ear::Partial("fais le point.".into())));
        assert_eq!(run(&mut l, 1.2, 0.0, CallPhase::Listening), vec![Ear::Turn("fais le point.".into())]);
        assert_eq!(fake.0.borrow().len(), 2, "one task per turn, a fresh one after it");
    }

    #[test]
    fn a_cough_is_reported_and_the_task_goes_on() {
        let fake = Fake::default();
        let mut l = Listener::new(fake.clone(), true);
        assert_eq!(run(&mut l, 0.4, 0.2, CallPhase::Thinking), vec![Ear::SpeechStarted]);
        assert_eq!(run(&mut l, 2.5, 0.0, CallPhase::Listening), vec![Ear::FalseStart]);
        assert_eq!(fake.0.borrow().len(), 1);
    }

    #[test]
    fn a_soft_voice_still_ends_its_turn_once_the_words_stop() {
        let mut l = Listener::new(Fake::default(), true);
        run(&mut l, 0.5, 0.0, CallPhase::Listening);
        say(&mut l, "go");
        assert_eq!(run(&mut l, 1.0, 0.0, CallPhase::Listening), vec![Ear::Turn("go".into())]);
    }

    #[test]
    fn barge_in_starts_a_task_with_one_second_of_pre_roll() {
        let fake = Fake::default();
        let mut l = Listener::new(fake.clone(), true);
        assert_eq!(run(&mut l, 2.0, 0.0, CallPhase::Speaking), vec![]);
        assert!(fake.0.borrow().is_empty());
        assert_eq!(run(&mut l, 0.4, 0.2, CallPhase::Speaking), vec![Ear::BargeIn]);
        let fed = fake.0.borrow()[0];
        assert!(fed >= RATE as usize, "{fed}");
        // The UI moves to Listening: the same task goes on.
        run(&mut l, 0.1, 0.2, CallPhase::Listening);
        assert_eq!(fake.0.borrow().len(), 1);
    }

    #[test]
    fn the_masters_voice_is_not_replayed_to_the_next_turn() {
        let fake = Fake::default();
        let mut l = Listener::new(fake.clone(), true);
        run(&mut l, 2.0, 0.0, CallPhase::Speaking);
        run(&mut l, 0.02, 0.0, CallPhase::Listening);
        assert_eq!(*fake.0.borrow(), vec![320]);
    }

    #[test]
    fn words_survive_a_task_that_ends_on_its_own() {
        let mut l = Listener::new(Fake::default(), true);
        run(&mut l, 1.5, 0.2, CallPhase::Listening);
        say(&mut l, "lance un agent");
        assert_eq!(l.heard(l.task_id, Heard::Ended), None);
        run(&mut l, 0.6, 0.2, CallPhase::Listening);
        assert_eq!(say(&mut l, "sur le login"), Some(Ear::Partial("lance un agent sur le login".into())));
    }

    #[test]
    fn a_recognizer_that_dies_at_once_is_reported() {
        let mut l = Listener::new(Fake::default(), true);
        let mut failed = None;
        for _ in 0..MAX_QUICK_ENDS {
            run(&mut l, 0.6, 0.0, CallPhase::Listening);
            failed = l.heard(l.task_id, Heard::Ended);
        }
        assert_eq!(failed, Some(Ear::Failed(RECOGNIZER_UNAVAILABLE.into())));
    }
}
