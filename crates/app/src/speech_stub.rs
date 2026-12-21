//! Linux / CI stand-in for the macOS `speech` crate so `cargo test` compiles.
//! Dictation stays a macOS feature; these types keep the pane and tests building.

#![allow(dead_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuthorizationStatus {
    NotDetermined,
    Denied,
    Restricted,
    Authorized,
    Unknown,
}

impl AuthorizationStatus {
    pub const fn is_authorized(self) -> bool {
        matches!(self, Self::Authorized)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeechError {
    NotAuthorized(String),
    AudioLoadFailed(String),
    RecognizerUnavailable(String),
    Other(String),
}

impl std::fmt::Display for SpeechError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAuthorized(m) => write!(f, "speech recognition not authorized: {m}"),
            Self::AudioLoadFailed(m) => write!(f, "audio load failed: {m}"),
            Self::RecognizerUnavailable(m) => write!(f, "recognizer unavailable: {m}"),
            Self::Other(m) => write!(f, "{m}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveUpdate {
    pub transcript: String,
    pub is_final: bool,
}

pub struct LiveRecognition;

pub struct SpeechRecognizer;

impl SpeechRecognizer {
    pub fn new() -> Self {
        Self
    }

    pub fn authorization_status() -> AuthorizationStatus {
        AuthorizationStatus::Denied
    }

    pub fn request_authorization() -> Result<AuthorizationStatus, SpeechError> {
        Ok(AuthorizationStatus::Denied)
    }

    pub fn is_available(&self) -> bool {
        false
    }
}

impl LiveRecognition {
    pub fn start_accumulated(
        _recognizer: &SpeechRecognizer,
        _cb: impl Fn(LiveUpdate) + Send + Sync + 'static,
    ) -> Result<Self, SpeechError> {
        Err(SpeechError::RecognizerUnavailable("linux".into()))
    }
}
