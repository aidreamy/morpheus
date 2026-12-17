//! Engine configuration and errors for the `listen` module.
//!
//! [`ListenConfig`] holds the model family to load and the inference thread
//! count. Model files, language and other family-specific settings live in
//! [`WhisperConfig`]. No native handles are kept here.

use std::path::PathBuf;

use super::backend::{Backend, MODEL_DIR_ENV};

/// One speech-to-text engine configuration.
///
/// [`Default`] selects the Whisper backend pointed at its
/// [`default_model_dir`](super::default_model_dir), with automatic language
/// detection and two inference threads.
#[derive(Debug, Clone, PartialEq)]
pub struct ListenConfig {
    /// Which model family to load and where its files are. See [`Backend`].
    pub backend: Backend,
    /// ONNX Runtime inference threads. Two is a good default on a laptop.
    pub num_threads: i32,
}

impl Default for ListenConfig {
    fn default() -> Self {
        Self {
            backend: Backend::default(),
            num_threads: 2,
        }
    }
}

/// Everything `listen` can fail with.
///
/// Model errors carry the offending path so the message names what the user
/// has to fix instead of only which step failed.
#[derive(Debug, thiserror::Error)]
pub enum ListenError {
    #[error(
        "model directory `{0}` does not exist. Download a Whisper bundle from \
         https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models and extract \
         it there, or point `{env}` at an existing extracted bundle",
        env = MODEL_DIR_ENV
    )]
    ModelDir(PathBuf),
    #[error(
        "`{0}` is missing from `{1}`. Expected a Whisper bundle with \
         *-encoder.onnx, *-decoder.onnx and *-tokens.txt"
    )]
    ModelFile(String, PathBuf),
    #[error("path `{0}` is not valid UTF-8; sherpa-onnx takes file paths as UTF-8")]
    NonUtf8Path(PathBuf),
    #[error("sherpa-onnx could not load the model in `{0}` (see its log above)")]
    Engine(PathBuf),
    #[error("sherpa-onnx returned no recognition result")]
    NoResult,
    #[error("nothing to recognize: the recording is empty")]
    NoAudio,
    #[error("the recording has a sample rate of zero")]
    BadSampleRate,
    #[error("could not use the input audio device: {0}")]
    Capture(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}
