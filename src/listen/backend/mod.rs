//! STT backends: one module per model family.
//!
//! [`Backend`] is the public selector carried by [`ListenConfig`];
//! [`BackendEngine`] is what [`Listen`](super::Listen) talks to once the model
//! is loaded. Capture, [`Transcript`], the error type and the public API of
//! `Listen` know nothing about any particular model.
//!
//! # Adding a model family
//!
//! 1. Add `mod family;` below and write the loader in `family.rs`.
//! 2. Add a variant to [`Backend`] carrying that family's config type.
//! 3. Add the one match arm in [`Backend::load`].
//!
//! Its config type implements [`Default`] the same way [`WhisperConfig`] does,
//! and its engine implements [`BackendEngine`]. No other file changes.

mod whisper;

use super::config::{ListenConfig, ListenError};
use super::engine::Transcript;

pub use whisper::{
    DEFAULT_MODEL_DIR_NAME, MODEL_DIR_ENV, WhisperConfig, default_model_dir, is_complete,
    model_roots, models_dir,
};
pub(crate) use whisper::cache_models_dir;

/// Which model family a [`Listen`](super::Listen) loads, with that family's
/// own settings.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Backend {
    /// Whisper through sherpa-onnx (`sherpa-onnx-whisper-tiny`,
    /// `sherpa-onnx-whisper-base`, ...).
    Whisper(WhisperConfig),
}

impl Default for Backend {
    fn default() -> Self {
        Self::Whisper(WhisperConfig::default())
    }
}

impl Backend {
    /// Load the selected model. The per-session setting (`num_threads`) comes
    /// from `config`.
    pub(crate) fn load(
        &self,
        config: &ListenConfig,
    ) -> Result<Box<dyn BackendEngine>, ListenError> {
        match self {
            Self::Whisper(model) => model.load(config).map(|engine| Box::new(engine) as _),
        }
    }
}

/// What a model family has to provide: recognition plus the facts about the
/// loaded engine that callers ask for. Everything backend-specific stops at
/// this boundary.
pub(crate) trait BackendEngine: Send + Sync {
    /// Recognize one complete utterance of mono `samples` at `sample_rate` Hz.
    fn transcribe(&self, samples: &[f32], sample_rate: u32) -> Result<Transcript, ListenError>;
}
