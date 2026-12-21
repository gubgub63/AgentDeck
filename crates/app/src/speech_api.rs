//! Speech recognition types used by dictation.
//!
//! macOS binds Apple's Speech framework. Other platforms compile a stub so the
//! rest of AgentDeck can be type-checked and tested without Swift.

#[cfg(target_os = "macos")]
pub use speech::{AuthorizationStatus, LiveRecognition, LiveUpdate, SpeechError, SpeechRecognizer};

#[cfg(not(target_os = "macos"))]
#[allow(dead_code)]
mod stub {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum AuthorizationStatus {
        NotDetermined,
        Denied,
        Restricted,
        Authorized,
    }

    impl AuthorizationStatus {
        pub fn is_authorized(self) -> bool {
            matches!(self, Self::Authorized)
        }
    }

    #[derive(Debug, Clone)]
    pub enum SpeechError {
        NotAuthorized(String),
        AudioLoadFailed(String),
        RecognizerUnavailable(String),
    }

    impl std::fmt::Display for SpeechError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::NotAuthorized(s) | Self::AudioLoadFailed(s) | Self::RecognizerUnavailable(s) => f.write_str(s),
            }
        }
    }

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct LiveUpdate {
        pub transcript: String,
        pub is_final: bool,
    }

    pub struct LiveRecognition;

    impl LiveRecognition {
        pub fn start_accumulated<F>(_recognizer: &SpeechRecognizer, _cb: F) -> Result<Self, SpeechError>
        where
            F: Fn(LiveUpdate) + Send + Sync + 'static,
        {
            Err(SpeechError::RecognizerUnavailable("unavailable on this platform".into()))
        }
    }

    pub struct SpeechRecognizer;

    impl SpeechRecognizer {
        pub fn new() -> Self {
            Self
        }
        pub fn is_available(&self) -> bool {
            false
        }
        pub fn authorization_status() -> AuthorizationStatus {
            AuthorizationStatus::Denied
        }
        pub fn request_authorization() -> Result<AuthorizationStatus, SpeechError> {
            Ok(AuthorizationStatus::Denied)
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub use stub::{AuthorizationStatus, LiveRecognition, LiveUpdate, SpeechError, SpeechRecognizer};
