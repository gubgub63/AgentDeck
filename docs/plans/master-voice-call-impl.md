# Phase 1 implementation plan — Master voice call (macOS)

Designed by Opus, 2026-12-21. Product plan: `master-voice-call.md`. Out of scope: Grok TTS, background sessions.

## Key decisions
1. **No cpal/rodio** (not in offline registry; cannot do Apple echo cancellation; would make 3 audio clients). Use **one Swift shim** (`crates/voice-io`) with one `AVAudioEngine`, `inputNode.setVoiceProcessingEnabled(true)`. All Master audio (voice rendered by `say -o` to WAV, chimes) plays through that engine's `AVAudioPlayerNode` so VPIO cancels it. Build pattern copied from `~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/speech-0.10.0/build.rs` (SwiftPM static lib, `rustc-link-lib=static=…`, rpath `/usr/lib/swift`). Fallback: if VP fails, restart without it; barge-in only when user picks "casque". Echo gate always: mic dB > output dB + 6.
2. **Recognition from our buffers**: `speech` 0.10 `SpeechRecognizer::start_audio_buffer_task(&AudioBufferRecognitionRequest, cb)` → `AudioBufferRecognitionTask::append_interleaved_f32(rate, ch, &[f32])` / `end_audio()` (src/recognizer/mod.rs:378, src/task.rs). Events: `DidHypothesizeTranscription(Transcription{formatted_string, segments{timestamp,duration}})`, `DidFinishRecognition`. One task per user turn, 1 s pre-roll. Port `TranscriptAccumulator` (Speech.swift:162) to Rust.
3. **Streaming**: `claude -p --output-format stream-json --verbose --include-partial-messages`; text deltas `{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":…}}}` (see crates/backend-claude/src/parse.rs:93-115); final `{"type":"result",…,"usage"}` parsed by `master::parse_cli_output`.
4. **Meter** = own `Entity<CallMeter>` using `window.request_animation_frame()` during a call; never re-render all of Workspace at 30 fps.

## Steps (each builds + passes `cargo test --workspace`)

### S0. Sonnet default
`master.rs`: `MODELS: [MasterModel; 3]` = sonnet, opus, fable; `DEFAULT_MODEL="sonnet"`; `model()` falls back to DEFAULT_MODEL entry. settings `sanitize` already maps haiku→sonnet. Tests: `model("nope").id=="sonnet"`; settings test expects sonnet + saved `{"master_model":"haiku"}` loads sonnet; `cli_args` test uses sonnet.

### S1. `call.rs` pure state machine
```rust
pub enum CallPhase { Idle, Ringing, Listening, Thinking, Speaking, Ended }
pub enum CallInput { Start, ChimeDone, TurnEnded, Reply, SpeechDone, BargeIn, Resume, Failed, HangUp, EndChimeDone }
pub enum CallEffect { PlayStartChime, Listen, StopListen, Submit, CancelModel, StopVoice, PlayEndChime, PushRecap, Close }
pub fn step(phase: CallPhase, input: CallInput) -> (CallPhase, Vec<CallEffect>);
pub enum Speaker { User, Master }
pub struct Turn { pub who: Speaker, pub text: String, pub interrupted: bool }
pub struct CallSession { pub phase, pub started: Instant, pub muted: bool, pub transcript: Vec<Turn>, pub partial: String,
  pub agents_launched: u32, pub tokens: u64, pub pending_merge: Option<String>, pub speaking_since: Option<Instant>, pub gen: u64 }
pub fn recap_label(secs: u64, agents: u32, tokens: u64) -> String; // "Appel terminé · 4 min 12 · 2 agents lancés · 1,8k tokens Master"
pub fn resume_window(speaking_for: Duration) -> bool; // < 2 s
```
Tests: happy path; HangUp from any phase → Ended + PlayEndChime + PushRecap; BargeIn only in Speaking; Resume from Thinking → CancelModel; invalid input = no-op; recap wording (plural, 0 token). `mod call;` in main.rs.

### S2. Separate call from chat
- Move call glue from `master_panel.rs` to new `master_call.rs` (`impl Workspace`).
- `FeedItem::Event { kind: EventKind, pane: Option<usize>, project: Option<String>, text: String }`, `enum EventKind { Launched, Sent, Finished, Waiting, CallEnded }`. `FeedItem::Proposal` gets `compact: bool` (chip "Proposition · <title> · <projet> — dis « go »" with small Lancer/Annuler).
- `MasterState`: replace `voice_mode/call_started/call_muted/call_tick_gen` with `call: Option<CallSession>`, `fn in_call()`. Remove `dictating`, `dictation_prefix`, `toggle_master_dictation`. `call_transcript` default false = drawer open.
- Pure `fn sink(in_call, &FeedItem) -> Sink { Feed, Transcript }`: in call, User/Master → transcript; Event/Approval/Error/Proposal{compact} → feed. Test it.
- `master_submit`/`master_ask` use `master_record_user`/`master_record_reply`. `master_launch`/`master_send_to_pane` push Event in call, Sent otherwise. `master_on_turn_finished` → Event::Finished in call, From otherwise. `run_proposal` increments `agents_launched`; `master_ask` adds tokens to call.
- Mic button (`master-voice-mode`) starts/hangs up. `master-plus` loses dictation, opens settings popover. Hang-up pushes `Event::CallEnded` with `recap_label`.
- Render: remove "Appel en cours" swap (`hide_transcript`, ~l.940-963); feed (chips only) stays visible. Right drawer (~340 px, absolute, toggled by `master-call-transcript`) shows turns + live partial in italics. `render_item` handles Event via `marker()`, clickable when pane set.
- Audio unchanged in this step (still `dictation::start_live` + `voice::Utterance`), routed through `call::step`. Typing outside a call unchanged.

### S3. `chime.rs` (runtime-synthesized, original sounds)
```rust
pub enum Chime { Start, End }
pub const RATE: u32 = 22_050;
pub fn synth(kind: Chime) -> Vec<f32>; // 2 sine notes (Start 659→880 Hz, End 880→587 Hz), ~150 ms each, 8 ms attack/exp release, peak 0.35, light 2nd harmonic
pub fn wav_i16_mono(samples: &[f32], rate: u32) -> Vec<u8>;
pub fn path(kind: Chime) -> std::io::Result<PathBuf>; // OnceLock, temp_dir()/agentdeck-sounds/call_{start,end}.wav
```
Play with `/usr/bin/afplay` for now (poll 50 ms → ChimeDone/EndChimeDone); moved to engine in S6. Setting `master_call_sounds: bool` (serde default true) + toggle row. Tests: RIFF header, data len = 2×samples, duration 250–400 ms, peak ≤ 0.5, first/last 2 ms < 0.01, Start≠End, missing field loads true.

### S4. `audio_dsp.rs` (pure)
```rust
pub fn rms(x: &[f32]) -> f32; pub fn dbfs(rms: f32) -> f32; pub fn norm_level(db: f32) -> f32; // -50..0 dB → 0..1
pub struct LevelRing { bars: VecDeque<f32>, smooth: f32 } // 24 bars; push(level): attack 0.6 / release 0.15
pub fn envelope(samples: &[f32], rate: u32, frame_ms: u32) -> Vec<f32>;
pub fn read_wav_mono(bytes: &[u8]) -> Result<(Vec<f32>, u32), String>; // walks chunks, LEI16 mono/stereo→mono
pub fn level_at(env: &[f32], frame_ms: u32, pos_secs: f64) -> f32;
```
Tests: sine RMS ≈ A/√2; dB clamp; ring fast attack/slow release; WAV round-trip with chime writer + extra LIST chunk; level_at clamps.

### S5. Crate `crates/voice-io` (`agentdeck-voice-io`) + Swift shim
Workspace member + workspace dep; app depends on it. Files: `build.rs` (copy of speech build.rs, no-op unless target macos; link AVFoundation + `static=AudioBridge`; rpath /usr/lib/swift), `swift/Package.swift` (macOS 13), `swift/Sources/AudioBridge/AudioBridge.swift`, `src/lib.rs`, `src/stub.rs` (non-macOS Err("unsupported")).
C ABI (`@_cdecl`): `ab_mic_authorize() -> i32` (AVCaptureDevice.requestAccess + semaphore); `ab_engine_start(vp, ctx, input_cb, event_cb, out_vp_active, out_err) -> *mut c_void`; `ab_engine_play_file(tok, path, id: u64) -> i32` (player.stop, scheduleFile completion `.dataPlayedBack`, play); `ab_engine_stop_playback(tok, fade_ms)`; `ab_engine_position(tok) -> f64` (-1 if idle); `ab_engine_set_muted(tok, bool)`; `ab_engine_stop(tok)` (remove tap, stop, alive=false under lock: no callback after return); `ab_free_string`.
Swift: `setVoiceProcessingEnabled(vp)` in do/catch before reading formats; macOS 14+: `voiceProcessingOtherAudioDuckingConfiguration = .init(enableAdvancedDucking: false, duckingLevel: .min)`; 0-channel input → error; tap bufferSize 1024, channel 0 → `input_cb(ctx, ptr, frames, sampleRate)`; `AVAudioPlayerNode` → mainMixer at 22 050 Hz mono float; VP failure → start without, `*out_vp_active=false`.
```rust
pub struct Engine { /* token, Box<Callbacks> */ } // Send + Sync
pub enum EngineEvent { PlaybackDone { id: u64 } }
pub fn authorize_mic() -> Result<(), String>;
impl Engine {
  pub fn start(voice_processing: bool, on_input: impl FnMut(&[f32], f64) + Send + 'static,
               on_event: impl Fn(EngineEvent) + Send + Sync + 'static) -> Result<Engine, String>;
  pub fn voice_processing_active(&self) -> bool;
  pub fn play_file(&self, path: &Path, id: u64) -> Result<(), String>;
  pub fn stop_playback(&self, fade_ms: u32);
  pub fn position_secs(&self) -> Option<f64>;
  pub fn set_muted(&self, muted: bool);
} // Drop = ab_engine_stop then free ctx
```
Stub tests on all OS; example `cargo run -p agentdeck-voice-io --example meter` (5 s mic dB + plays a WAV). **Link spike first**: SpeechBridge + AudioBridge static libs in one binary; build full app and `scripts/bundle.sh`, check duplicate symbols / rpath.

### S6. Real meter, voice and chimes through the engine
- `call_audio.rs`: `CallAudio { engine: Arc<Engine>, levels: Arc<CallLevels>, tx_cmd, worker }`; `CallLevels { mic: AtomicU32 (f32 bits), out: AtomicU32, phase: AtomicU8, muted: AtomicBool }`. Worker thread gets input over std mpsc, 20 ms frames, stores mic level and out level = `level_at(env, 20, engine.position_secs())`. Events to UI via tokio `unbounded_channel<AudioEvent>` (same `spawn_in` loop as `master_start_listening`). Start in `background_spawn` (authorize + Engine::start) in parallel with start chime.
- `tts.rs`: `Rendered { path, secs, env, text }`; `render(text, voice, speed)` runs `say -v V -r WPM -o <tmp>.wav --file-format=WAVE --data-format=LEI16@22050 -f -` (stdin `voice::speakable`), then `read_wav_mono` + `envelope`; blocking, background. Pure `args(voice, wpm, out)` with test.
- In call, `master_speak_text` renders then `engine.play_file(id=++gen)`; `PlaybackDone{id}` drives queue; render next while current plays. Outside a call keep `voice::Utterance`.
- Chimes via `engine.play_file`; end chime: wait PlaybackDone then drop CallAudio.
- `CallMeter` entity (Workspace field near `master_input`, workspace.rs ~l.363): `Option<Arc<CallLevels>>` + `LevelRing`; each 50 ms push mic or out level per phase; `request_animation_frame()` while in call. 24 bars, 3 px, height 4+18·lvl; amber user, `theme::primary()` Master, `white(0.18)` muted. Replaces `dotted_meter` and `master_tick_call`.
- In this step recognition still uses `dictation::start_live`; engine runs `vp=false`.

### S7. `turn.rs` (pure)
```rust
pub struct Vad { floor_db: f32, voiced_ms: u32, silent_ms: u32 } // EMA noise floor on unvoiced; voiced if db > max(floor+10, -45)
impl Vad { pub fn frame(&mut self, rms: f32, echo_ref: f32) -> VadState } // echo gate: db > dbfs(echo_ref)+6
pub fn end_of_turn_silence(text: &str) -> Duration; // 0.6 s route word (go/stop/non/oui…), 0.8 s ends .?!, 2.5 s trailing ',' or hanging FR word (et, ou, mais, donc, alors, puis, euh, heu, genre, parce, que, qui, de, du, des, le, la, les, un, une, sur, dans, avec, pour, par, en, au, aux, à, mon, ton, ce, cette, si, comme, exemple), else 1.2 s
pub enum TurnSignal { SpeechStarted, BargeIn, EndOfTurn }
pub struct TurnDetector { .. } // clock = audio sample time f64 s
impl TurnDetector {
  pub fn on_frame(&mut self, t: f64, rms: f32, echo_ref: f32, phase: CallPhase, barge_allowed: bool) -> Option<TurnSignal>;
  pub fn on_partial(&mut self, t: f64, text: &str);
  // EndOfTurn: text non-empty && silence ≥ end_of_turn_silence(text) && t-last_partial ≥ 0.6·that
  // SpeechStarted (Listening/Thinking) ≥ 300 ms voiced; BargeIn (Speaking) ≥ 300 ms (≥ 450 ms if !vp)
}
pub fn spoken_prefix(text: &str, played: f64, total: f64) -> &str; // char ratio snapped to word boundary
pub fn merge_resume(prev: &str, new: &str) -> String; // drop duplicated overlap words
pub struct Accumulator { .. } // Rust port of TranscriptAccumulator, 0.15 s tolerance
impl Accumulator { pub fn update(&mut self, formatted: &str, segs: &[(f64, f64)]) -> String; }
```
Tests: "lance un agent sur"→2.5 s, "fais le point."→0.8 s, "go"→0.6 s; floor adapts; echo gate; barge-in needs 300 ms continuous; pause after hanging word doesn't end turn; spoken_prefix 0/50/100 %; merge overlap; accumulator keeps earlier region after reset.

### S8. Recognition from buffers, echo cancellation, barge-in, resume
- Worker: 1 s pre-roll; on Listening or SpeechStarted/BargeIn start `recognizer.start_audio_buffer_task(&req, cb)` with `should_report_partial_results(true)`, `task_hint(Dictation)`, `adds_punctuation(true)`, `with_callback_queue(CallbackQueue::background())`. Append pre-roll then frames. Callback: Accumulator → `TurnDetector::on_partial` + `AudioEvent::Partial`. EndOfTurn: `end_audio()`, drop task, `AudioEvent::Turn(text)`. No task during Speaking/Thinking unless barge-in.
- macOS cfg for speech import; extend `speech_stub.rs` with `AudioBufferRecognitionRequest` + task stub.
- Engine `vp=true`; store `vp_active`. Remove `dictation::start_live` from Master (chat panes keep it).
- UI `master_call.rs::on_audio_event`: Turn(text) in Listening → `merge_resume(pending_merge.take(), text)` → `master_submit`. SpeechStarted in Thinking → kill claude, bump gens, `pending_merge = last request`, Listening. BargeIn in Speaking: if `resume_window` → stop voice, cancel reply's proposal, `pending_merge = last request`, Listening; else `stop_playback(100)`, prefix = `spoken_prefix` summed over played segments, `last_exchange=(req, prefix, interrupted=true)`, turn marked interrupted, Listening. Agent announcements queued until Listening with no live partial.
- Killable call (`master.rs`): `pub struct CallHandle(Arc<AtomicI32>)` pid; spawn with `CommandExt::process_group(0)`; `kill()` → `libc::kill(-pgid, SIGTERM)`; `master::call` takes `&CallHandle`.
- Setting `master_interrupt: Interrupt { Auto, Headphones, Off }` (lenient serde, default Auto), segmented control. `barge_allowed = Off→false, Headphones→true, Auto→vp_active`.
- Stop chat-pane dictation when a call starts.
- Manual check: built-in speakers no self-trigger; talking over stops within ~400 ms; pause after "sur" doesn't cut; speaking while thinking resends merged.

### S9. Streaming reply
- `cli_args`: `--output-format stream-json --verbose --include-partial-messages` (update test).
- `pub struct SayStream { buf: String, emitted: usize }`, `push(&mut self, delta) -> Vec<String>`: find `"say"`→`:`→`"`, decode JSON string incrementally (`\" \\ \n \uXXXX`, split escapes), emit completed sentences (`.?!…` + space, or closing quote).
- `pub fn call_streaming(model, user, handle: &CallHandle, on_sentence: impl FnMut(String)) -> Result<CallOutcome, String>`: line by line; stream_event text deltas → SayStream; `type=="result"` line → `parse_cli_output`.
- UI: sentences via tokio channel to speak queue; at end `parse_reply(full)`, speak only unspoken remainder (normalized prefix compare); proposal pushed after full parse. Typed path same; speak only in call.
- Tests: deltas split mid-word/escape/key; fenced ```json; empty say; full fixture with result line tokens.

### S10. Multi-project
- `master.rs`: `pub struct ProjectLine { pub key: String /*"P1"*/, pub name: String, pub branch: Option<String> }`; `pub fn resolve_project(raw: Option<&str>, projects: &[ProjectLine], selected: Option<usize>) -> Result<usize, ProjectPick>`, `enum ProjectPick { Ambiguous(Vec<usize>), Unknown }`; order: key ("P2","2") → exact normalized name → prefix/contains → word overlap via `normalize()`; none → selected or only project. `project: Option<String>` in `RawAction` and `MasterAction::Launch`.
- `master_panel.rs`: `master_launch(project_ix, …)` instead of `self.selected`; card shows project; ambiguous → local "Sur quel projet : A ou B ?" with no proposal.
- ProjectLines built on main thread from `self.projects` (sidebar order); branches read in `background_spawn` via `agentdeck_core::worktree::current_branch`; cap 20.
- Tests: key, name, fuzzy, ambiguous, default selected; `parse_reply` with project.

### S11. English prompt, stable context, RESULT line
- `SYSTEM_PROMPT` from product plan §5 with: project must be a PROJECTS key; model does NOT write the RESULT footer (app appends); add "Input is a voice transcript and may contain recognition errors; infer intent."; "If LAST shows you were interrupted, do not repeat yourself; answer the new request." ~450 tokens. `say` stays French.
- `user_message` English, fixed order: `PROJECTS:` (`P1 · name · branch`), `SESSIONS:` (`1. [Claude · working · worktree · P2] title — snippet`), `SELECTED: P2`, `LAST: user: … / you: …` or `you (interrupted after): "…"`, `REQUEST: …`. `last_exchange` becomes `(String, String, bool)`.
- `pub fn with_result_footer(prompt) -> String` appends "End your final message with one line: RESULT: <what changed, ≤2 sentences, in French>." if missing; only in `master_launch`.
- `pub fn result_line(text) -> Option<String>`: last line matching `RESULT:` (case-insensitive, ignore `**`/backticks), ≤ ~220 chars.
- `ChatPane::last_assistant_text(&self) -> Option<String>` in chat_pane.rs.
- `finished_briefing(a, files, adds, dels, result: Option<&str>)`: "{who} a terminé : {result}" + ", N fichiers" if files>0.
- Tests: update `user_message_is_one_line_per_session`; prefix byte-identical when only SELECTED/LAST/REQUEST change; footer idempotent; result_line variants; briefing with RESULT.
- Prefix ~600 tokens < cache minimum (~1024 Sonnet): don't pad.

## Risks
- Two static Swift libs in one binary → S5 spike first.
- VPIO side effects: ducks other apps (min on macOS 14+), quieter output, AirPods drop to call profile. Test built-in mic+speakers, wired headphones, AirPods.
- Apple partials lag 300–700 ms → EndOfTurn needs VAD silence + partial quiet; merge/resend covers early cuts.
- Killed `claude` may still bill input tokens; no result line → not counted. Mention in recap tooltip.
- Speech locale = system locale; possible follow-up `with_locale("fr-FR")`.
- Needs Xcode Swift (Swift 6.3.3, SDK 26.5 installed). Linux CI uses stubs.
