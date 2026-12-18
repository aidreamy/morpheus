//! The recognition engine: one loaded model, shared by its callers.
//!
//! [`Listen`] owns a backend engine behind [`BackendEngine`] and a
//! [`ListenConfig`]. It keeps the backend-agnostic parts - validating the
//! audio input, recording a fixed span and owning the resulting text - and
//! delegates model work to the backend selected in the configuration.
//!
//! A sherpa-onnx recognizer is `Send + Sync`, so one [`Listen`] can serve the
//! TUI's worker threads. Each [`transcribe`](Listen::transcribe) call creates
//! its own offline stream, so calls do not share mutable decoder state.

use std::thread;
use std::time::Duration;

use super::backend::BackendEngine;
use super::capture::Recorder;
use super::config::{ListenConfig, ListenError};
use super::{quality, speech::SpeechGate};

/// A speech-to-text engine bound to one model configuration.
///
/// Loading is the expensive step (a Whisper model is tens to hundreds of
/// megabytes), so build one and keep it; recognition calls only touch the
/// loaded engine.
pub struct Listen {
    engine: Box<dyn BackendEngine>,
    gate: SpeechGate,
    config: ListenConfig,
}

impl Listen {
    /// Load the backend selected in [`ListenConfig::backend`].
    ///
    /// The backend resolves and checks its own files before calling into the
    /// native engine, so a missing piece reports its own path instead of a
    /// generic failure.
    pub fn load(config: ListenConfig) -> Result<Self, ListenError> {
        let engine = config.backend.load(&config)?;
        let gate = SpeechGate::load();
        Ok(Self {
            engine,
            gate,
            config,
        })
    }

    /// The configuration this engine was loaded with.
    #[must_use]
    pub fn config(&self) -> &ListenConfig {
        &self.config
    }

    /// Recognize one complete utterance of mono `samples` at `sample_rate` Hz.
    ///
    /// The audio does not have to be 16 kHz: sherpa-onnx resamples it to the
    /// feature rate before decoding. Silence and non-speech audio are filtered
    /// before the backend runs, so returning an empty [`Transcript`] is normal;
    /// an empty buffer is [`ListenError::NoAudio`].
    pub fn transcribe(&self, samples: &[f32], sample_rate: u32) -> Result<Transcript, ListenError> {
        if samples.is_empty() {
            return Err(ListenError::NoAudio);
        }
        if sample_rate == 0 || sample_rate > i32::MAX as u32 {
            return Err(ListenError::BadSampleRate);
        }
        let Some((speech, rate)) = self.gate.filter(samples, sample_rate) else {
            return Ok(Transcript::empty());
        };
        let mut transcript = self.engine.transcribe(&speech, rate)?;
        let cleaned = quality::clean_text(transcript.text());
        transcript.text = cleaned;
        if transcript.text.is_empty() {
            transcript.tokens.clear();
        }
        Ok(transcript)
    }

    /// Record the default input device for `duration`, then transcribe it.
    ///
    /// This blocks for the recording plus the inference time; call it from a
    /// worker thread. For push-to-talk, keep the [`Recorder`] open yourself
    /// and call [`transcribe`](Listen::transcribe) after [`Recorder::stop`].
    pub fn listen_for(&self, duration: Duration) -> Result<Transcript, ListenError> {
        let recorder = Recorder::start()?;
        thread::sleep(duration);
        let recording = recorder.stop()?;
        self.transcribe(recording.samples(), recording.sample_rate())
    }
}

/// One recognized utterance, owned and movable across threads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    text: String,
    tokens: Vec<String>,
}

impl Transcript {
    /// Wrap the text and tokens returned by a backend.
    pub(crate) fn new(text: String, tokens: Vec<String>) -> Self {
        Self { text, tokens }
    }

    /// No speech recognized.
    pub(crate) fn empty() -> Self {
        Self {
            text: String::new(),
            tokens: Vec::new(),
        }
    }

    /// The recognized text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Model tokens for the utterance, in order.
    #[must_use]
    pub fn tokens(&self) -> &[String] {
        &self.tokens
    }

    /// Whether the model recognized nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Consume the transcript and take the text.
    #[must_use]
    pub fn into_text(self) -> String {
        self.text
    }
}
