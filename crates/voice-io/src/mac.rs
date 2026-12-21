//! Safe wrapper over the `AudioBridge` Swift static library.

use std::ffi::{c_char, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::Mutex;

use crate::{decode_event, EngineEvent};

type InputCb = extern "C" fn(*mut c_void, *const f32, i32, f64);
type EventCb = extern "C" fn(*mut c_void, i32, u64);

unsafe extern "C" {
    fn ab_free_string(p: *mut c_char);
    fn ab_mic_authorize() -> i32;
    fn ab_engine_start(
        voice_processing: i32,
        ctx: *mut c_void,
        input_cb: InputCb,
        event_cb: EventCb,
        out_vp_active: *mut i32,
        out_err: *mut *mut c_char,
    ) -> *mut c_void;
    fn ab_engine_play_file(tok: *mut c_void, path: *const c_char, id: u64) -> i32;
    fn ab_engine_stop_playback(tok: *mut c_void, fade_ms: u32);
    fn ab_engine_position(tok: *mut c_void) -> f64;
    fn ab_engine_set_muted(tok: *mut c_void, muted: i32);
    fn ab_engine_stop(tok: *mut c_void);
}

/// Ask for the microphone (prompts the first time). Blocks until the user answers.
pub fn authorize_mic() -> Result<(), String> {
    // SAFETY: plain call with no arguments.
    if unsafe { ab_mic_authorize() } == 1 {
        Ok(())
    } else {
        Err("Accès au micro refusé. Active AgentDeck dans Réglages Système > Confidentialité et sécurité > Microphone.".into())
    }
}

type OnInput = Box<dyn FnMut(&[f32], f64) + Send>;
type OnEvent = Box<dyn Fn(EngineEvent) + Send + Sync>;

struct Callbacks {
    on_input: Mutex<OnInput>,
    on_event: OnEvent,
}

extern "C" fn input_trampoline(ctx: *mut c_void, ptr: *const f32, frames: i32, rate: f64) {
    if ctx.is_null() || ptr.is_null() || frames <= 0 {
        return;
    }
    // A panic must never unwind into Swift.
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `ctx` is the `Callbacks` box kept alive until `ab_engine_stop` returned,
        // and Swift gives `frames` valid samples at `ptr` for the duration of the call.
        let cb = unsafe { &*(ctx as *const Callbacks) };
        let frames = unsafe { std::slice::from_raw_parts(ptr, frames as usize) };
        if let Ok(mut f) = cb.on_input.lock() {
            f(frames, rate);
        }
    }));
}

extern "C" fn event_trampoline(ctx: *mut c_void, kind: i32, id: u64) {
    if ctx.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: as in `input_trampoline`.
        let cb = unsafe { &*(ctx as *const Callbacks) };
        if let Some(event) = decode_event(kind, id) {
            (cb.on_event)(event);
        }
    }));
}

pub struct Engine {
    token: *mut c_void,
    ctx: *mut Callbacks,
    /// Voice processing when the engine started; `InputChanged` reports what follows.
    vp_active: bool,
}

// SAFETY: the Swift side serializes every call behind its own lock; `Callbacks` is Send + Sync.
unsafe impl Send for Engine {}
unsafe impl Sync for Engine {}

impl Engine {
    /// Start the engine. `on_input` gets mono mic frames and their sample rate on an audio
    /// thread; `on_event` runs on an audio thread too. Neither may call back into the engine.
    pub fn start(
        voice_processing: bool,
        on_input: impl FnMut(&[f32], f64) + Send + 'static,
        on_event: impl Fn(EngineEvent) + Send + Sync + 'static,
    ) -> Result<Engine, String> {
        let ctx = Box::into_raw(Box::new(Callbacks {
            on_input: Mutex::new(Box::new(on_input)),
            on_event: Box::new(on_event),
        }));
        let mut vp_active = 0i32;
        let mut err: *mut c_char = std::ptr::null_mut();
        // SAFETY: `ctx` outlives the engine (freed in `Drop` after `ab_engine_stop`); the out
        // pointers are valid locals.
        let token = unsafe {
            ab_engine_start(
                i32::from(voice_processing),
                ctx.cast(),
                input_trampoline,
                event_trampoline,
                &mut vp_active,
                &mut err,
            )
        };
        if token.is_null() {
            let message = if err.is_null() {
                "le moteur audio n'a pas démarré".to_string()
            } else {
                // SAFETY: Swift returned a NUL-terminated string from `strdup`.
                let s = unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned();
                unsafe { ab_free_string(err) };
                s
            };
            // SAFETY: the engine never started: nothing else holds `ctx`.
            drop(unsafe { Box::from_raw(ctx) });
            return Err(message);
        }
        Ok(Engine { token, ctx, vp_active: vp_active != 0 })
    }

    pub fn voice_processing_active(&self) -> bool {
        self.vp_active
    }

    /// Play `path` now (replacing what plays); `id` comes back in `PlaybackDone`.
    pub fn play_file(&self, path: &Path, id: u64) -> Result<(), String> {
        let c = CString::new(path.to_string_lossy().as_bytes()).map_err(|_| "chemin invalide".to_string())?;
        // SAFETY: `token` is live until `Drop`; `c` is NUL-terminated.
        match unsafe { ab_engine_play_file(self.token, c.as_ptr(), id) } {
            0 => Ok(()),
            -2 => Err(format!("fichier audio illisible : {}", path.display())),
            code => Err(format!("lecture impossible (code {code})")),
        }
    }

    /// Stop what plays, fading out over `fade_ms`. No `PlaybackDone` follows.
    pub fn stop_playback(&self, fade_ms: u32) {
        // SAFETY: `token` is live until `Drop`.
        unsafe { ab_engine_stop_playback(self.token, fade_ms) }
    }

    /// Seconds played of the current file; `None` when nothing plays.
    pub fn position_secs(&self) -> Option<f64> {
        // SAFETY: `token` is live until `Drop`.
        let p = unsafe { ab_engine_position(self.token) };
        (p >= 0.0).then_some(p)
    }

    /// While muted the mic frames are not delivered.
    pub fn set_muted(&self, muted: bool) {
        // SAFETY: `token` is live until `Drop`.
        unsafe { ab_engine_set_muted(self.token, i32::from(muted)) }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: after `ab_engine_stop` returns no callback runs, so `ctx` can be freed.
        unsafe {
            ab_engine_stop(self.token);
            drop(Box::from_raw(self.ctx));
        }
    }
}
