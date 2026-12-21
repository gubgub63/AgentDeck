//! One `AVAudioEngine` for the Master voice call: microphone frames in, files played out,
//! Apple voice processing (echo cancellation) in between. macOS only; elsewhere every call
//! reports "unsupported".

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::{authorize_mic, Engine};

#[cfg(not(target_os = "macos"))]
mod stub;
#[cfg(not(target_os = "macos"))]
pub use stub::{authorize_mic, Engine};

/// Events the engine reports from its audio threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineEvent {
    /// The file started with this id played to its end (not reported after a stop).
    PlaybackDone { id: u64 },
    /// The microphone path was rebuilt (device change, or voice processing gave silence).
    InputChanged { voice_processing: bool },
    /// The microphone gives no sound at all.
    InputDead,
}

/// Event codes of the C ABI.
pub(crate) const EVENT_PLAYBACK_DONE: i32 = 1;
pub(crate) const EVENT_INPUT_CHANGED: i32 = 2;
pub(crate) const EVENT_INPUT_DEAD: i32 = 3;

pub(crate) fn decode_event(kind: i32, id: u64) -> Option<EngineEvent> {
    match kind {
        EVENT_PLAYBACK_DONE => Some(EngineEvent::PlaybackDone { id }),
        EVENT_INPUT_CHANGED => Some(EngineEvent::InputChanged { voice_processing: id != 0 }),
        EVENT_INPUT_DEAD => Some(EngineEvent::InputDead),
        _ => None,
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) const UNSUPPORTED: &str = "unsupported";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_known_events_only() {
        assert_eq!(decode_event(1, 7), Some(EngineEvent::PlaybackDone { id: 7 }));
        assert_eq!(decode_event(2, 1), Some(EngineEvent::InputChanged { voice_processing: true }));
        assert_eq!(decode_event(2, 0), Some(EngineEvent::InputChanged { voice_processing: false }));
        assert_eq!(decode_event(3, 0), Some(EngineEvent::InputDead));
        assert_eq!(decode_event(0, 7), None);
        assert_eq!(decode_event(99, 7), None);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn stub_reports_unsupported() {
        assert_eq!(authorize_mic(), Err(UNSUPPORTED.to_string()));
        assert!(Engine::start(false, |_, _| {}, |_| {}).is_err());
    }
}
