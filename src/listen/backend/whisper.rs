//! Whisper backend: one loaded `sherpa-onnx` offline recognizer.
//!
//! This module owns everything that is true of Whisper bundles only: where
//! they live, how the encoder, decoder and tokens files are found, and the
//! sherpa-onnx model configuration. `sherpa_onnx::OfflineRecognizer` is
//! `Send + Sync`, so the engine built here can serve the TUI's worker threads.

use std::env;
use std::path::{Path, PathBuf};

use sherpa_onnx::{OfflineRecognizer, OfflineRecognizerConfig, OfflineWhisperModelConfig};

use super::BackendEngine;
use crate::listen::config::{ListenConfig, ListenError};
use crate::listen::engine::Transcript;
use crate::listen::{capture::rms, quality};
use crate::setup::stt::{SttConfig, SttPrecision, configured_path, whisper_language};

// sherpa-onnx drops audio after 29.5 s. Leave room for its feature padding.
const MAX_AUDIO_SECONDS: usize = 28;
// Fast dictation and technical terms can exceed the native default of six
// tokens per second. Keep a limit to bound decoding of unclear audio.
const MAX_TOKENS_PER_SECOND: &str = "12";

/// Environment variable that overrides [`default_model_dir`].
pub const MODEL_DIR_ENV: &str = "MORPHEUS_WHISPER_MODEL_DIR";

const PRECISION_ENV: &str = "MORPHEUS_WHISPER_PRECISION";

/// Bundle name of the default Whisper model: multilingual small, a balance
/// between accuracy and size for dictation. The loader prefers the int8
/// checkpoints when a bundle carries both precisions.
pub const DEFAULT_MODEL_DIR_NAME: &str = "sherpa-onnx-whisper-small";

/// Where the Whisper bundle is expected when no explicit directory is given:
/// `$MORPHEUS_WHISPER_MODEL_DIR` when set, otherwise
/// `<user cache>/morpheus/models/sherpa-onnx-whisper-small`.
///
/// When the recommended small bundle is not installed, another complete
/// Whisper bundle in the model cache is used instead. This keeps a downloaded
/// tiny or base model usable without an environment override.
#[must_use]
pub fn default_model_dir() -> PathBuf {
    if let Some(dir) = env::var_os(MODEL_DIR_ENV).filter(|value| !value.is_empty()) {
        return PathBuf::from(dir);
    }
    let preferred = models_dir().join(DEFAULT_MODEL_DIR_NAME);
    if is_complete(&preferred) {
        return preferred;
    }
    let mut installed: Vec<PathBuf> = model_roots()
        .into_iter()
        .flat_map(|root| installed_bundles(&root))
        .collect();
    installed.sort();
    if let Some(default) = installed.iter().find(|path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == DEFAULT_MODEL_DIR_NAME)
    }) {
        return default.clone();
    }
    installed.into_iter().next().unwrap_or(preferred)
}

/// Directories searched for installed Whisper bundles, preferred first.
///
/// An explicit [`MODEL_DIR_ENV`] contributes its parent, followed by the
/// current cache root. Legacy locations are not relevant here because the
/// speech-input module is newer than the rename.
#[must_use]
pub fn model_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(dir) = env::var_os(MODEL_DIR_ENV).filter(|value| !value.is_empty())
        && let Some(parent) = Path::new(&dir).parent()
    {
        roots.push(parent.to_path_buf());
    }
    let current = cache_models_dir();
    if !roots.contains(&current) {
        roots.push(current);
    }
    roots
}

/// Root where new model bundles live: the parent of an explicit
/// [`MODEL_DIR_ENV`] override, otherwise `<user cache>/morpheus/models`.
#[must_use]
pub fn models_dir() -> PathBuf {
    if let Some(dir) = env::var_os(MODEL_DIR_ENV).filter(|value| !value.is_empty()) {
        let dir = PathBuf::from(dir);
        return dir.parent().map_or_else(|| dir.clone(), Path::to_path_buf);
    }
    cache_models_dir()
}

/// Shared model cache root, also used for models that are not Whisper bundles
/// (such as the Silero VAD model). It intentionally ignores [`MODEL_DIR_ENV`].
pub(crate) fn cache_models_dir() -> PathBuf {
    let root = directories::BaseDirs::new()
        .map(|dirs| dirs.cache_dir().to_path_buf())
        .unwrap_or_else(env::temp_dir);
    root.join("morpheus").join("models")
}

/// Complete Whisper bundles directly under `root`.
fn installed_bundles(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("sherpa-onnx-whisper"))
                && is_complete(path)
        })
        .collect()
}

/// Whether `dir` has the files the Whisper loader requires: an encoder, a
/// decoder and a token table. Shared with the download router, which only
/// reports a fresh bundle as installed when this passes.
#[must_use]
pub fn is_complete(dir: &Path) -> bool {
    let config = WhisperConfig {
        model_dir: dir.to_path_buf(),
        language: None,
        precision: SttPrecision::Int8,
    };
    ModelFiles::resolve(&config).is_ok()
}

/// Settings for the Whisper backend.
///
/// [`Default`] points at [`default_model_dir`] and lets the model detect the
/// spoken language.
#[derive(Debug, Clone, PartialEq)]
pub struct WhisperConfig {
    /// Directory holding the extracted bundle (`*-encoder.onnx`,
    /// `*-decoder.onnx`, `*-tokens.txt`).
    pub model_dir: PathBuf,
    /// Spoken language code, e.g. `"pt"`, `"en"`. `None` detects the language
    /// from the audio; this works only with multilingual models. The default
    /// reads `MORPHEUS_WHISPER_LANGUAGE` when set.
    pub language: Option<String>,
    /// Preferred checkpoint precision.
    pub precision: SttPrecision,
}

impl Default for WhisperConfig {
    fn default() -> Self {
        Self::from(&SttConfig::default())
    }
}

impl From<&SttConfig> for WhisperConfig {
    fn from(stt: &SttConfig) -> Self {
        let language = if stt.language.trim().is_empty() {
            env::var("MORPHEUS_WHISPER_LANGUAGE").unwrap_or_default()
        } else {
            stt.language.clone()
        };
        let language = language.trim().to_ascii_lowercase();
        let precision = stt.precision.unwrap_or_else(|| {
            if env::var(PRECISION_ENV).is_ok_and(|value| value.trim() == "fp32") {
                SttPrecision::Fp32
            } else {
                SttPrecision::Int8
            }
        });
        Self {
            model_dir: configured_path(&stt.model_dir).unwrap_or_else(default_model_dir),
            language: (!language.is_empty() && language != "auto").then_some(language),
            precision,
        }
    }
}

impl WhisperConfig {
    /// Resolve the bundle files and load the model.
    ///
    /// All files are checked before sherpa-onnx is called, so a missing piece
    /// reports its own path instead of a generic engine failure.
    pub(crate) fn load(&self, config: &ListenConfig) -> Result<WhisperEngine, ListenError> {
        let files = ModelFiles::resolve(self)?;
        if let Some(language) = &self.language
            && !whisper_language(language)
        {
            return Err(ListenError::Language(language.clone()));
        }
        log::info!(
            "listen: loading Whisper encoder {} and decoder {} (language: {})",
            files.encoder,
            files.decoder,
            self.language.as_deref().unwrap_or("auto")
        );

        let mut recognizer_config = OfflineRecognizerConfig::default();
        recognizer_config.model_config.whisper = OfflineWhisperModelConfig {
            encoder: Some(files.encoder),
            decoder: Some(files.decoder),
            task: Some("transcribe".into()),
            ..Default::default()
        };
        recognizer_config.model_config.tokens = Some(files.tokens);
        recognizer_config.model_config.num_threads = config.num_threads.max(1);

        let recognizer = OfflineRecognizer::create(&recognizer_config)
            .ok_or_else(|| ListenError::Engine(self.model_dir.clone()))?;

        Ok(WhisperEngine {
            recognizer,
            language: self.language.clone(),
        })
    }
}

/// The loaded Whisper engine. `Listen` drives it through [`BackendEngine`].
pub(crate) struct WhisperEngine {
    recognizer: OfflineRecognizer,
    language: Option<String>,
}

impl BackendEngine for WhisperEngine {
    fn transcribe(&self, samples: &[f32], sample_rate: u32) -> Result<Transcript, ListenError> {
        let mut text = String::new();
        let mut tokens = Vec::new();
        let mut remaining = samples;
        while !remaining.is_empty() {
            let end = chunk_end(remaining, sample_rate);
            let (chunk, rest) = remaining.split_at(end);
            remaining = rest;

            let stream = self.recognizer.create_stream();
            // The stream option validates the language against the loaded model.
            if let Some(language) = &self.language {
                stream.set_option("language", language);
            }
            stream.set_option("max_tokens_per_second", MAX_TOKENS_PER_SECOND);
            stream.accept_waveform(sample_rate as i32, chunk);
            self.recognizer.decode(&stream);
            let result = stream.get_result().ok_or(ListenError::NoResult)?;
            let chunk_text = quality::clean_text(&result.text);
            if chunk_text.is_empty() {
                continue;
            }
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&chunk_text);
            tokens.extend(result.tokens);
        }
        Ok(Transcript::new(text, tokens))
    }
}

/// Prefer a quiet frame near the window limit to avoid cutting mid-word.
fn chunk_end(samples: &[f32], sample_rate: u32) -> usize {
    let rate = sample_rate as usize;
    let limit = rate.saturating_mul(MAX_AUDIO_SECONDS);
    if samples.len() <= limit {
        return samples.len();
    }
    let search_start = limit - rate;
    let frame_len = (rate / 50).max(1);
    let (index, frame) = samples[search_start..limit]
        .chunks(frame_len)
        .enumerate()
        .rev()
        .min_by(|(_, left), (_, right)| rms(left).total_cmp(&rms(right)))
        .expect("the search window contains audio");
    search_start + index * frame_len + frame.len().div_ceil(2)
}

/// The bundle files, resolved and validated before the model is loaded.
#[derive(Debug)]
struct ModelFiles {
    encoder: String,
    decoder: String,
    tokens: String,
}

impl ModelFiles {
    fn resolve(config: &WhisperConfig) -> Result<Self, ListenError> {
        let prefer_fp32 = config.precision == SttPrecision::Fp32;
        let dir = &config.model_dir;
        if !dir.is_dir() {
            return Err(ListenError::ModelDir {
                backend: "Whisper",
                path: dir.clone(),
                env: MODEL_DIR_ENV,
            });
        }
        if dir.to_str().is_none() {
            return Err(ListenError::NonUtf8Path(dir.clone()));
        }

        let mut names: Vec<String> = std::fs::read_dir(dir)?
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();

        let prefixes = encoder_prefixes(&names);
        let (prefix, encoder, decoder) = prefixes
            .into_iter()
            .find_map(|prefix| {
                let encoder = pick(&names, &prefix, "encoder", prefer_fp32)?;
                let decoder = pick(&names, &prefix, "decoder", prefer_fp32)?;
                Some((prefix, encoder, decoder))
            })
            .ok_or_else(|| {
                ListenError::ModelFile("*-encoder.onnx and *-decoder.onnx".into(), dir.clone())
            })?;

        let tokens = pick_tokens(&names, &prefix).ok_or_else(|| {
            ListenError::ModelFile(format!("{prefix}-tokens.txt or tokens.txt"), dir.clone())
        })?;

        Ok(Self {
            encoder: utf8(&dir.join(encoder))?,
            decoder: utf8(&dir.join(decoder))?,
            tokens: utf8(&dir.join(tokens))?,
        })
    }
}

/// Prefixes of every `*-encoder.onnx` or `*-encoder.int8.onnx` file, sorted.
fn encoder_prefixes(names: &[String]) -> Vec<String> {
    let mut prefixes: Vec<String> = names
        .iter()
        .filter_map(|name| {
            name.strip_suffix("-encoder.onnx")
                .or_else(|| name.strip_suffix("-encoder.int8.onnx"))
                .map(str::to_owned)
        })
        .collect();
    prefixes.sort();
    prefixes.dedup();
    prefixes
}

/// Pick the requested precision first, falling back for single-precision bundles.
fn pick(names: &[String], prefix: &str, part: &str, prefer_fp32: bool) -> Option<String> {
    let stem = format!("{prefix}-{part}");
    let mut candidates = [format!("{stem}.int8.onnx"), format!("{stem}.onnx")];
    if prefer_fp32 {
        candidates.reverse();
    }
    candidates
        .into_iter()
        .find(|candidate| names.binary_search(candidate).is_ok())
}

/// `{prefix}-tokens.txt`, falling back to a plain `tokens.txt`.
fn pick_tokens(names: &[String], prefix: &str) -> Option<String> {
    let named = format!("{prefix}-tokens.txt");
    [named, "tokens.txt".into()]
        .into_iter()
        .find(|candidate| names.binary_search(candidate).is_ok())
}

fn utf8(path: &Path) -> Result<String, ListenError> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| ListenError::NonUtf8Path(path.to_path_buf()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory shaped like an extracted Whisper bundle, without the huge
    /// model files.
    fn bundle(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for name in files {
            std::fs::write(dir.path().join(name), b"").unwrap();
        }
        dir
    }

    fn resolve(dir: &Path) -> Result<ModelFiles, ListenError> {
        let config = WhisperConfig {
            model_dir: dir.to_path_buf(),
            precision: SttPrecision::Int8,
            ..WhisperConfig::default()
        };
        ModelFiles::resolve(&config)
    }

    #[test]
    fn a_missing_directory_is_named_in_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not-downloaded");
        let error = resolve(&missing).unwrap_err();
        assert!(matches!(
            error,
            ListenError::ModelDir { ref path, .. } if path == &missing
        ));
        let message = error.to_string();
        assert!(message.contains("releases/tag/asr-models"));
        assert!(message.contains(MODEL_DIR_ENV));
    }

    #[test]
    fn a_standard_bundle_resolves_encoder_decoder_and_tokens() {
        let dir = bundle(&[
            "base-encoder.onnx",
            "base-decoder.onnx",
            "base-tokens.txt",
            "README.md",
        ]);
        let files = resolve(dir.path()).unwrap();
        assert!(files.encoder.ends_with("base-encoder.onnx"));
        assert!(files.decoder.ends_with("base-decoder.onnx"));
        assert!(files.tokens.ends_with("base-tokens.txt"));
    }

    #[test]
    fn the_int8_checkpoints_are_accepted() {
        let dir = bundle(&[
            "tiny.en-encoder.int8.onnx",
            "tiny.en-decoder.int8.onnx",
            "tiny.en-tokens.txt",
        ]);
        let files = resolve(dir.path()).unwrap();
        assert!(files.encoder.ends_with("tiny.en-encoder.int8.onnx"));
        assert!(files.decoder.ends_with("tiny.en-decoder.int8.onnx"));
    }

    #[test]
    fn the_int8_checkpoint_wins_over_full_precision() {
        let dir = bundle(&[
            "base-encoder.int8.onnx",
            "base-encoder.onnx",
            "base-decoder.int8.onnx",
            "base-decoder.onnx",
            "base-tokens.txt",
        ]);
        let files = resolve(dir.path()).unwrap();
        assert!(files.encoder.ends_with("base-encoder.int8.onnx"));
        assert!(files.decoder.ends_with("base-decoder.int8.onnx"));
    }

    #[test]
    fn fp32_preference_uses_existing_full_precision_weights() {
        let names = [
            "medium-encoder.int8.onnx".to_owned(),
            "medium-encoder.onnx".to_owned(),
        ];
        assert_eq!(
            pick(&names, "medium", "encoder", true).as_deref(),
            Some("medium-encoder.onnx")
        );
        assert_eq!(
            pick(&names[..1], "medium", "encoder", true).as_deref(),
            Some("medium-encoder.int8.onnx")
        );
    }

    #[test]
    fn long_audio_splits_at_a_quiet_frame_without_dropping_samples() {
        let rate = 16_000;
        let mut audio = vec![0.3; rate * 32];
        let pause = rate * MAX_AUDIO_SECONDS - rate / 2;
        audio[pause..pause + rate / 5].fill(0.0);
        let end = chunk_end(&audio, rate as u32);
        assert!((pause..pause + rate / 5).contains(&end));
        assert_eq!(chunk_end(&audio[end..], rate as u32), audio.len() - end);
    }

    #[test]
    fn the_default_bundle_is_whisper_small() {
        assert_eq!(DEFAULT_MODEL_DIR_NAME, "sherpa-onnx-whisper-small");
    }

    #[test]
    fn a_plain_tokens_file_is_accepted() {
        let dir = bundle(&["base-encoder.onnx", "base-decoder.onnx", "tokens.txt"]);
        let files = resolve(dir.path()).unwrap();
        assert!(files.tokens.ends_with("tokens.txt"));
    }

    #[test]
    fn an_encoder_without_a_matching_decoder_is_reported() {
        let dir = bundle(&["base-encoder.onnx", "other-decoder.onnx", "tokens.txt"]);
        let error = resolve(dir.path()).unwrap_err();
        assert!(
            matches!(error, ListenError::ModelFile(ref missing, _) if missing.contains("decoder"))
        );
    }

    #[test]
    fn a_bundle_without_tokens_is_reported() {
        let dir = bundle(&["base-encoder.onnx", "base-decoder.onnx"]);
        let error = resolve(dir.path()).unwrap_err();
        assert!(
            matches!(error, ListenError::ModelFile(ref missing, _) if missing.contains("tokens"))
        );
    }

    #[test]
    fn the_main_config_defaults_to_whisper() {
        let config = ListenConfig::default();
        assert!(matches!(config.backend, super::super::Backend::Whisper(_)));
    }
}
