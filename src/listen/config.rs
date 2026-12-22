//! Engine configuration and errors for the `listen` module.
//!
//! [`ListenConfig`] holds the model family to load and the inference thread
//! count. Model files, language and other family-specific settings live in
//! [`WhisperConfig`]. No native handles are kept here.

use std::path::PathBuf;

use crate::setup::stt::SttConfig;

use super::backend::{Backend, WhisperConfig};
use super::speech::vad_model_override;

/// One speech-to-text engine configuration.
///
/// [`Default`] selects the Whisper backend pointed at its
/// [`default_model_dir`](super::default_model_dir), with automatic language
/// detection (overridable through `MORPHEUS_WHISPER_LANGUAGE`) and two
/// inference threads.
#[derive(Debug, Clone, PartialEq)]
pub struct ListenConfig {
    /// Which model family to load and where its files are. See [`Backend`].
    pub backend: Backend,
    /// ONNX Runtime inference threads. Two is a good default on a laptop.
    pub num_threads: i32,
    /// Explicit Silero VAD model, or automatic discovery when unset.
    pub vad_model: Option<PathBuf>,
    /// Filter background noise before recognition. When false, raw audio is
    /// sent to the STT model without the energy/VAD gate.
    pub noise_filter: bool,
}

impl Default for ListenConfig {
    fn default() -> Self {
        Self::from(&SttConfig::default())
    }
}

impl From<&SttConfig> for ListenConfig {
    fn from(stt: &SttConfig) -> Self {
        Self {
            backend: Backend::Whisper(WhisperConfig::from(stt)),
            num_threads: stt.num_threads.max(1),
            vad_model: vad_model_override(stt),
            noise_filter: stt.noise_filter,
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
        "model directory `{path}` does not exist. Download a {backend} bundle from \
         https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models and extract \
         it there, or set `stt.model_dir` in Settings → STT (environment fallback: `{env}`)"
    )]
    ModelDir {
        backend: &'static str,
        path: PathBuf,
        env: &'static str,
    },
    #[error(
        "`{0}` is missing from `{1}`. Expected a Whisper bundle with \
         *-encoder.onnx, *-decoder.onnx and *-tokens.txt"
    )]
    ModelFile(String, PathBuf),
    #[error("path `{0}` is not valid UTF-8; sherpa-onnx takes file paths as UTF-8")]
    NonUtf8Path(PathBuf),
    #[error("sherpa-onnx could not load the model in `{0}` (see its log above)")]
    Engine(PathBuf),
    #[error("unsupported Whisper language `{0}`; set a Whisper language code or use auto")]
    Language(String),
    #[error("sherpa-onnx returned no recognition result")]
    NoResult,
    #[error("nothing to recognize: the recording is empty")]
    NoAudio,
    #[error("the recording has an invalid sample rate (expected 1 to 2147483647 Hz)")]
    BadSampleRate,
    #[error("could not use the input audio device: {0}")]
    Capture(String),
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::stt::SttPrecision;

    #[test]
    fn listen_uses_persisted_preferences() {
        let stt = SttConfig {
            correct_transcript: false,
            noise_filter: false,
            model_dir: "/models/whisper-medium".into(),
            language: "auto".into(),
            precision: Some(SttPrecision::Fp32),
            vad_model: "/models/silero_vad.onnx".into(),
            num_threads: 3,
            idle_timeout_secs: Some(60),
        };
        let config = ListenConfig::from(&stt);
        let Backend::Whisper(whisper) = config.backend;
        assert_eq!(whisper.model_dir, PathBuf::from(&stt.model_dir));
        assert_eq!(whisper.language, None);
        assert_eq!(whisper.precision, SttPrecision::Fp32);
        assert_eq!(config.vad_model, Some(PathBuf::from(&stt.vad_model)));
        assert_eq!(config.num_threads, 3);
        assert!(!config.noise_filter);

        let stt = SttConfig {
            language: "pt".into(),
            ..stt
        };
        let Backend::Whisper(whisper) = ListenConfig::from(&stt).backend;
        assert_eq!(whisper.language.as_deref(), Some("pt"));
    }
}
