//! Stand-in for the macOS `speech` crate on other platforms (only compiled there), so `cargo test` builds.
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

#[derive(Debug, Clone, Copy)]
pub enum TaskHint {
    Dictation,
}

pub struct CallbackQueue;

impl CallbackQueue {
    pub fn background() -> Self {
        Self
    }
}

#[derive(Default)]
pub struct RecognitionRequestOptions;

impl RecognitionRequestOptions {
    pub fn new() -> Self {
        Self
    }
    pub fn with_should_report_partial_results(self, _on: bool) -> Self {
        self
    }
    pub fn with_task_hint(self, _hint: TaskHint) -> Self {
        self
    }
    pub fn with_adds_punctuation(self, _on: bool) -> Self {
        self
    }
    pub fn with_contextual_strings(self, _strings: impl IntoIterator<Item = String>) -> Self {
        self
    }
}

#[derive(Default)]
pub struct AudioBufferRecognitionRequest;

impl AudioBufferRecognitionRequest {
    pub fn new() -> Self {
        Self
    }
    pub fn with_options(self, _options: RecognitionRequestOptions) -> Self {
        self
    }
}

pub struct TranscriptionSegment {
    pub timestamp: f64,
    pub duration: f64,
}

pub struct Transcription {
    pub formatted_string: String,
    pub segments: Vec<TranscriptionSegment>,
}

pub struct DetailedRecognitionResult {
    pub best_transcription: Transcription,
}

pub enum RecognitionTaskEvent {
    DidDetectSpeech,
    DidHypothesizeTranscription(Transcription),
    DidFinishRecognition(DetailedRecognitionResult),
    WasCancelled,
    DidFinishSuccessfully(bool),
}

pub struct AudioBufferRecognitionTask;

impl AudioBufferRecognitionTask {
    pub fn append_interleaved_f32(&self, _rate: f64, _channels: usize, _samples: &[f32]) -> Result<(), SpeechError> {
        Ok(())
    }
    pub fn end_audio(&self) {}
}

impl SpeechRecognizer {
    pub fn new() -> Self {
        Self
    }

    pub fn with_locale(_locale_id: &str) -> Result<Self, SpeechError> {
        Ok(Self)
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

    pub fn with_callback_queue(self, _queue: CallbackQueue) -> Self {
        self
    }

    pub fn start_audio_buffer_task<F>(
        &self,
        _request: &AudioBufferRecognitionRequest,
        _callback: F,
    ) -> Result<AudioBufferRecognitionTask, SpeechError>
    where
        F: Fn(RecognitionTaskEvent) + Send + Sync + 'static,
    {
        Err(SpeechError::RecognizerUnavailable("linux".into()))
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
