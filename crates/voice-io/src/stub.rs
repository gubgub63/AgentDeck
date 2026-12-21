//! Non-macOS build: no audio engine.

use std::path::Path;

use crate::{EngineEvent, UNSUPPORTED};

pub fn authorize_mic() -> Result<(), String> {
    Err(UNSUPPORTED.into())
}

pub struct Engine;

impl Engine {
    pub fn start(
        _voice_processing: bool,
        _on_input: impl FnMut(&[f32], f64) + Send + 'static,
        _on_event: impl Fn(EngineEvent) + Send + Sync + 'static,
    ) -> Result<Engine, String> {
        Err(UNSUPPORTED.into())
    }

    pub fn voice_processing_active(&self) -> bool {
        false
    }

    pub fn play_file(&self, _path: &Path, _id: u64) -> Result<(), String> {
        Err(UNSUPPORTED.into())
    }

    pub fn stop_playback(&self, _fade_ms: u32) {}

    pub fn position_secs(&self) -> Option<f64> {
        None
    }

    pub fn set_muted(&self, _muted: bool) {}
}
