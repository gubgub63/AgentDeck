//! The call's audio: one engine (mic in, files out), a worker that turns audio into meter
//! levels and turns (`listen`), and the events the UI listens to.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use agentdeck_voice_io::{Engine, EngineEvent};
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver, UnboundedSender};

use crate::audio_dsp::{dbfs, level_at, level_rms, norm_level, rms};
use crate::call::CallPhase;
use crate::dictation::RECOGNIZER_UNAVAILABLE;
use crate::listen::{french_recognizer, AppleRecognizer, Ear, Heard, Listener};
use crate::tts::FRAME_MS;

/// What the audio side tells the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioEvent {
    /// The file started with this id played to its end.
    PlaybackDone { id: u64 },
    /// The user's turn: start, barge-in, live words, finished request.
    Ear(Ear),
    /// The microphone path was rebuilt; echo cancellation may have come or gone.
    InputChanged { voice_processing: bool },
    /// The microphone gives no sound at all.
    InputDead,
}

/// Levels shared with the meter (0..1), lock-free.
#[derive(Debug, Default)]
pub struct CallLevels {
    mic: AtomicU32,
    out: AtomicU32,
    phase: AtomicU8,
    muted: AtomicBool,
}

fn phase_code(phase: CallPhase) -> u8 {
    match phase {
        CallPhase::Idle => 0,
        CallPhase::Ringing => 1,
        CallPhase::Listening => 2,
        CallPhase::Thinking => 3,
        CallPhase::Speaking => 4,
        CallPhase::Ended => 5,
    }
}

fn phase_from_code(code: u8) -> CallPhase {
    match code {
        1 => CallPhase::Ringing,
        2 => CallPhase::Listening,
        3 => CallPhase::Thinking,
        4 => CallPhase::Speaking,
        5 => CallPhase::Ended,
        _ => CallPhase::Idle,
    }
}

impl CallLevels {
    pub fn mic(&self) -> f32 {
        f32::from_bits(self.mic.load(Ordering::Relaxed))
    }

    pub fn out(&self) -> f32 {
        f32::from_bits(self.out.load(Ordering::Relaxed))
    }

    pub fn set_mic(&self, level: f32) {
        self.mic.store(level.to_bits(), Ordering::Relaxed);
    }

    pub fn set_out(&self, level: f32) {
        self.out.store(level.to_bits(), Ordering::Relaxed);
    }

    pub fn phase(&self) -> CallPhase {
        phase_from_code(self.phase.load(Ordering::Relaxed))
    }

    pub fn set_phase(&self, phase: CallPhase) {
        self.phase.store(phase_code(phase), Ordering::Relaxed);
    }

    pub fn muted(&self) -> bool {
        self.muted.load(Ordering::Relaxed)
    }

    pub fn set_muted(&self, muted: bool) {
        self.muted.store(muted, Ordering::Relaxed);
    }
}

enum Msg {
    Frames { data: Vec<f32>, rate: f64 },
    /// Envelope (one level per `FRAME_MS`) of the file now playing.
    Env(Arc<Vec<f32>>),
    /// A report of the recognition task with this id.
    Heard(u64, Heard),
    /// The microphone path changed: echo cancellation on or off.
    Input { voice_processing: bool },
    /// Whether talking over the Master cuts it off.
    Barge(bool),
    /// The mic was muted or unmuted: drop the turn in progress.
    Reset,
    Quit,
}

/// Append `incoming` to `acc` and take out every complete 20 ms frame.
pub fn split_frames(acc: &mut Vec<f32>, incoming: &[f32], rate: f64) -> Vec<Vec<f32>> {
    acc.extend_from_slice(incoming);
    let n = ((rate * 0.02) as usize).max(1);
    let mut out = Vec::new();
    while acc.len() >= n {
        out.push(acc.drain(..n).collect());
    }
    out
}

fn run_worker(
    rx: Receiver<Msg>,
    tx: Sender<Msg>,
    events: UnboundedSender<AudioEvent>,
    engine: Arc<Engine>,
    levels: Arc<CallLevels>,
    vocabulary: Vec<String>,
) {
    let recognizer = AppleRecognizer::new(vocabulary, tx, Msg::Heard);
    let mut listener = Listener::new(recognizer, engine.voice_processing_active());
    let mut barge = false;
    let mut env: Arc<Vec<f32>> = Arc::new(Vec::new());
    let mut acc: Vec<f32> = Vec::new();
    let mut last_mic = Instant::now();
    loop {
        let playing_level = || engine.position_secs().map_or(0.0, |p| level_at(&env, FRAME_MS, p));
        match rx.recv_timeout(Duration::from_millis(FRAME_MS as u64)) {
            Ok(Msg::Frames { data, rate }) => {
                let echo_ref = level_rms(playing_level());
                for frame in split_frames(&mut acc, &data, rate) {
                    let level = rms(&frame);
                    levels.set_mic(norm_level(dbfs(level)));
                    for ear in listener.frame(&frame, rate, level, echo_ref, levels.phase(), barge) {
                        let _ = events.send(AudioEvent::Ear(ear));
                    }
                }
                last_mic = Instant::now();
            }
            Ok(Msg::Heard(id, heard)) => {
                if let Some(ear) = listener.heard(id, heard) {
                    let _ = events.send(AudioEvent::Ear(ear));
                }
            }
            Ok(Msg::Env(e)) => env = e,
            Ok(Msg::Input { voice_processing }) => {
                acc.clear();
                listener.set_voice_processing(voice_processing);
                listener.reset();
            }
            Ok(Msg::Barge(allowed)) => barge = allowed,
            Ok(Msg::Reset) => {
                acc.clear();
                listener.reset();
            }
            Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            // Muted or silent device: the mic reads zero.
            Err(RecvTimeoutError::Timeout) => {
                if last_mic.elapsed() > Duration::from_millis(100) {
                    levels.set_mic(0.0);
                }
            }
        }
        let out = engine.position_secs().map_or(0.0, |p| level_at(&env, FRAME_MS, p));
        levels.set_out(out);
    }
}

/// The running call audio. Dropping it stops the engine (do it off the UI thread: stopping can take a moment).
pub struct CallAudio {
    engine: Arc<Engine>,
    voice_processing: AtomicBool,
    pub levels: Arc<CallLevels>,
    tx: Sender<Msg>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl CallAudio {
    /// Ask for the microphone, start the engine and the worker. `vocabulary` helps the
    /// recognition with names it cannot guess. Blocking.
    pub fn start(voice_processing: bool, vocabulary: Vec<String>) -> Result<(CallAudio, UnboundedReceiver<AudioEvent>), String> {
        agentdeck_voice_io::authorize_mic()?;
        if !french_recognizer().is_available() {
            return Err(RECOGNIZER_UNAVAILABLE.into());
        }
        let (tx, rx) = mpsc::channel::<Msg>();
        let (etx, erx) = unbounded_channel::<AudioEvent>();
        let input_tx = tx.clone();
        let playback_tx = etx.clone();
        let event_msg_tx = tx.clone();
        let engine = Engine::start(
            voice_processing,
            move |frames, rate| {
                let _ = input_tx.send(Msg::Frames { data: frames.to_vec(), rate });
            },
            move |event| {
                let event = match event {
                    EngineEvent::PlaybackDone { id } => AudioEvent::PlaybackDone { id },
                    EngineEvent::InputChanged { voice_processing } => {
                        let _ = event_msg_tx.send(Msg::Input { voice_processing });
                        AudioEvent::InputChanged { voice_processing }
                    }
                    EngineEvent::InputDead => AudioEvent::InputDead,
                };
                let _ = playback_tx.send(event);
            },
        )?;
        let engine = Arc::new(engine);
        let levels = Arc::new(CallLevels::default());
        let worker = {
            let (engine, levels, tx) = (engine.clone(), levels.clone(), tx.clone());
            std::thread::Builder::new()
                .name("call-audio".into())
                .spawn(move || run_worker(rx, tx, etx, engine, levels, vocabulary))
                .map_err(|e| e.to_string())?
        };
        let voice_processing = AtomicBool::new(engine.voice_processing_active());
        Ok((CallAudio { engine, voice_processing, levels, tx, worker: Mutex::new(Some(worker)) }, erx))
    }

    pub fn voice_processing_active(&self) -> bool {
        self.voice_processing.load(Ordering::Relaxed)
    }

    pub fn set_voice_processing_active(&self, on: bool) {
        self.voice_processing.store(on, Ordering::Relaxed);
    }

    /// Play `path` now; `env` is its level envelope for the meter.
    pub fn play(&self, path: &Path, env: Vec<f32>, id: u64) -> Result<(), String> {
        let _ = self.tx.send(Msg::Env(Arc::new(env)));
        self.engine.play_file(path, id)
    }

    pub fn stop_playback(&self, fade_ms: u32) {
        self.engine.stop_playback(fade_ms);
    }

    /// Seconds played of the current file; `None` when nothing plays.
    pub fn position_secs(&self) -> Option<f64> {
        self.engine.position_secs()
    }

    pub fn set_barge_allowed(&self, allowed: bool) {
        let _ = self.tx.send(Msg::Barge(allowed));
    }

    pub fn set_muted(&self, muted: bool) {
        self.levels.set_muted(muted);
        self.engine.set_muted(muted);
        let _ = self.tx.send(Msg::Reset);
    }
}

impl Drop for CallAudio {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        if let Some(worker) = self.worker.lock().ok().and_then(|mut w| w.take()) {
            let _ = worker.join();
        }
        // The engine stops when the last `Arc` goes, right after this.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_round_trip_through_atomics() {
        let l = CallLevels::default();
        l.set_mic(0.25);
        l.set_out(0.75);
        l.set_phase(CallPhase::Speaking);
        l.set_muted(true);
        assert_eq!((l.mic(), l.out(), l.phase(), l.muted()), (0.25, 0.75, CallPhase::Speaking, true));
    }

    #[test]
    fn phase_codes_round_trip() {
        for p in [
            CallPhase::Idle,
            CallPhase::Ringing,
            CallPhase::Listening,
            CallPhase::Thinking,
            CallPhase::Speaking,
            CallPhase::Ended,
        ] {
            assert_eq!(phase_from_code(phase_code(p)), p);
        }
    }

    #[test]
    fn frames_are_cut_every_20_ms_and_the_rest_waits() {
        let mut acc = Vec::new();
        // 48 kHz: 960 samples per frame. 1024 gives one frame and keeps 64.
        let frames = split_frames(&mut acc, &[0.5f32; 1024], 48_000.0);
        assert_eq!((frames.len(), frames[0].len(), acc.len()), (1, 960, 64));
        // 896 more samples complete exactly one more frame.
        assert_eq!(split_frames(&mut acc, &[0.0; 896], 48_000.0).len(), 1);
        assert!(acc.is_empty());
    }
}
