#[cfg(target_os = "macos")]
use speech::{AuthorizationStatus, LiveRecognition, LiveUpdate, SpeechError, SpeechRecognizer};
use tokio::sync::mpsc::UnboundedSender;

#[cfg(target_os = "macos")]
pub use speech::{LiveRecognition, LiveUpdate};

/// Linux / non-macOS stand-in so the crate still typechecks; dictation stays macOS-only.
#[cfg(not(target_os = "macos"))]
#[derive(Clone, Debug)]
pub struct LiveUpdate {
    pub transcript: String,
}

#[cfg(not(target_os = "macos"))]
#[derive(Debug)]
pub struct LiveRecognition;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dictation {
    Idle,
    Starting,
    Listening,
    Blocked { message: String },
}

pub const SPEECH_DENIED: &str =
    "Speech recognition is denied. Enable it in System Settings > Privacy & Security.";
pub const MICROPHONE_DENIED: &str =
    "Microphone access failed. Enable the microphone in System Settings > Privacy & Security.";
pub const RECOGNIZER_UNAVAILABLE: &str = "Speech recognition is unavailable.";

pub fn click(state: Dictation) -> Dictation {
    match state {
        Dictation::Idle | Dictation::Blocked { .. } => Dictation::Starting,
        Dictation::Starting | Dictation::Listening => Dictation::Idle,
    }
}

pub fn composed(prefix: &str, spoken: &str) -> String {
    if prefix.is_empty() {
        spoken.to_string()
    } else if spoken.is_empty() {
        prefix.to_string()
    } else if prefix.chars().last().is_some_and(char::is_whitespace) {
        format!("{prefix}{spoken}")
    } else {
        format!("{prefix} {spoken}")
    }
}

#[cfg(target_os = "macos")]
pub fn blocked_from_auth(status: AuthorizationStatus) -> Option<String> {
    match status {
        AuthorizationStatus::Denied | AuthorizationStatus::Restricted => Some(SPEECH_DENIED.into()),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
pub fn blocked_from_error(error: &SpeechError) -> String {
    match error {
        SpeechError::NotAuthorized(_) => SPEECH_DENIED.into(),
        SpeechError::AudioLoadFailed(_) => MICROPHONE_DENIED.into(),
        SpeechError::RecognizerUnavailable(_) => RECOGNIZER_UNAVAILABLE.into(),
        other => format!("Dictation failed: {other}"),
    }
}

pub fn spoken_update(transcript: &str) -> Result<&str, String> {
    if let Some(rest) = transcript.strip_prefix("error: ") {
        let lower = rest.to_ascii_lowercase();
        if lower.contains("microphone")
            || lower.contains("audio")
            || lower.contains("input")
            || lower.contains("record")
        {
            Err(MICROPHONE_DENIED.into())
        } else if lower.contains("authoriz") || lower.contains("denied") {
            Err(SPEECH_DENIED.into())
        } else {
            Err(RECOGNIZER_UNAVAILABLE.into())
        }
    } else {
        Ok(transcript)
    }
}

pub fn authorize() -> Result<(), String> {
    #[cfg(not(target_os = "macos"))]
    {
        return Err(RECOGNIZER_UNAVAILABLE.into());
    }
    #[cfg(target_os = "macos")]
    {
        let mut status = SpeechRecognizer::authorization_status();
        if let Some(message) = blocked_from_auth(status) {
            return Err(message);
        }
        if !status.is_authorized() {
            status = SpeechRecognizer::request_authorization().map_err(|e| blocked_from_error(&e))?;
        }
        if let Some(message) = blocked_from_auth(status) {
            return Err(message);
        }
        if !status.is_authorized() {
            return Err(SPEECH_DENIED.into());
        }
        Ok(())
    }
}

pub fn start_live(tx: UnboundedSender<LiveUpdate>) -> Result<LiveRecognition, String> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = tx;
        return Err(RECOGNIZER_UNAVAILABLE.into());
    }
    #[cfg(target_os = "macos")]
    {
        let recognizer = SpeechRecognizer::new();
        if !recognizer.is_available() {
            return Err(RECOGNIZER_UNAVAILABLE.into());
        }
        LiveRecognition::start_accumulated(&recognizer, move |update| {
            let _ = tx.send(update);
        })
        .map_err(|e| blocked_from_error(&e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictation_click_toggles_start_and_stop() {
        assert_eq!(click(Dictation::Idle), Dictation::Starting);
        assert_eq!(click(Dictation::Starting), Dictation::Idle);
        assert_eq!(click(Dictation::Listening), Dictation::Idle);
        assert_eq!(
            click(Dictation::Blocked { message: SPEECH_DENIED.into() }),
            Dictation::Starting
        );
        let kept = composed("draft", "hello");
        assert_eq!(click(Dictation::Listening), Dictation::Idle);
        assert_eq!(kept, "draft hello");
    }

    #[test]
    fn dictation_appends_partials_onto_existing_draft_without_duplication() {
        let prefix = "Please review";
        assert_eq!(composed("", "hello"), "hello");
        assert_eq!(composed(prefix, ""), prefix);
        assert_eq!(composed("Please review ", "this"), "Please review this");
        assert_eq!(composed(prefix, "this"), "Please review this");
        let first = composed(prefix, "this change");
        let second = composed(prefix, "this change carefully");
        assert_eq!(first, "Please review this change");
        assert_eq!(second, "Please review this change carefully");
        assert_ne!(second, "Please review this change this change carefully");
        let after_final = composed(prefix, "this change carefully");
        assert_eq!(after_final, second);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn speech_denial_maps_to_blocked_message() {
        let denied = blocked_from_auth(AuthorizationStatus::Denied).expect("denied");
        let restricted = blocked_from_auth(AuthorizationStatus::Restricted).expect("restricted");
        assert!(denied.contains("denied"));
        assert!(denied.contains("System Settings > Privacy & Security"));
        assert_eq!(denied, restricted);
        assert_eq!(blocked_from_auth(AuthorizationStatus::Authorized), None);
        assert_eq!(
            blocked_from_error(&SpeechError::NotAuthorized("no".into())),
            SPEECH_DENIED
        );
        assert_eq!(
            blocked_from_error(&SpeechError::AudioLoadFailed("no input".into())),
            MICROPHONE_DENIED
        );
        assert_eq!(
            blocked_from_error(&SpeechError::RecognizerUnavailable("offline".into())),
            RECOGNIZER_UNAVAILABLE
        );
        assert!(MICROPHONE_DENIED.to_lowercase().contains("microphone"));
        assert!(RECOGNIZER_UNAVAILABLE.to_lowercase().contains("unavailable"));
    }

    #[test]
    fn live_error_transcript_maps_to_blocked_instead_of_composer_text() {
        assert_eq!(spoken_update("hello there").unwrap(), "hello there");
        let mic = spoken_update("error: audio engine start failed").unwrap_err();
        assert_eq!(mic, MICROPHONE_DENIED);
        let denied = spoken_update("error: Speech recognition not authorized").unwrap_err();
        assert_eq!(denied, SPEECH_DENIED);
    }

    #[test]
    fn bundle_script_declares_microphone_and_speech_usage() {
        let script = include_str!("../../../scripts/bundle.sh");
        assert!(script.contains("NSMicrophoneUsageDescription"));
        assert!(script.contains("NSSpeechRecognitionUsageDescription"));
        assert!(script.contains("dictation"));
        assert!(script.contains("chat input"));
    }
}
