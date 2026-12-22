//! Persisted speech-to-text settings and shared settings editor fields.

use serde::{Deserialize, Serialize};

/// Whisper checkpoint precision. Each choice falls back to the other
/// precision when a bundle only provides one version of a checkpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SttPrecision {
    Int8,
    Fp32,
}

impl SttPrecision {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Int8 => "int8",
            Self::Fp32 => "fp32",
        }
    }
}

/// Speech-to-text preferences persisted even in builds without `listen`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SttConfig {
    /// Use the prompt corrector for finalized dictation.
    pub correct_transcript: bool,
    pub model_dir: String,
    pub language: String,
    pub precision: Option<SttPrecision>,
    pub vad_model: String,
    pub num_threads: i32,
    pub idle_timeout_secs: Option<u64>,
}

impl Default for SttConfig {
    fn default() -> Self {
        Self {
            correct_transcript: false,
            model_dir: String::new(),
            language: String::new(),
            precision: None,
            vad_model: String::new(),
            num_threads: 2,
            idle_timeout_secs: None,
        }
    }
}

impl SttConfig {
    pub(super) fn merge_changes(&self, baseline: &Self, disk: &mut Self) {
        if self.correct_transcript != baseline.correct_transcript {
            disk.correct_transcript = self.correct_transcript;
        }
        if self.model_dir != baseline.model_dir {
            disk.model_dir.clone_from(&self.model_dir);
        }
        if self.language != baseline.language {
            disk.language.clone_from(&self.language);
        }
        if self.precision != baseline.precision {
            disk.precision = self.precision;
        }
        if self.vad_model != baseline.vad_model {
            disk.vad_model.clone_from(&self.vad_model);
        }
        if self.num_threads != baseline.num_threads {
            disk.num_threads = self.num_threads;
        }
        if self.idle_timeout_secs != baseline.idle_timeout_secs {
            disk.idle_timeout_secs = self.idle_timeout_secs;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SttSetting {
    ModelDir,
    Language,
    Precision,
    VadModel,
    NumThreads,
    IdleTimeout,
}

impl SttSetting {
    pub const fn key(self) -> &'static str {
        match self {
            Self::ModelDir => "stt_model_dir",
            Self::Language => "stt_language",
            Self::Precision => "stt_precision",
            Self::VadModel => "stt_vad_model",
            Self::NumThreads => "stt_num_threads",
            Self::IdleTimeout => "stt_idle_timeout_secs",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::ModelDir => "Whisper model directory",
            Self::Language => "Spoken language",
            Self::Precision => "Checkpoint precision",
            Self::VadModel => "Silero VAD model file",
            Self::NumThreads => "Inference threads",
            Self::IdleTimeout => "Daemon idle timeout",
        }
    }

    pub const fn hint(self) -> &'static str {
        match self {
            Self::ModelDir => "Bundle directory. Blank uses the default.",
            Self::Language => "Whisper code (pt, en, es) or auto. Blank uses the default.",
            Self::Precision => "int8 uses less RAM. fp32 prefers full precision.",
            Self::VadModel => "Silero ONNX file. Blank uses the default.",
            Self::NumThreads => "Positive whole number. Blank restores the default.",
            Self::IdleTimeout => "Seconds before unloading the daemon. Blank uses the default.",
        }
    }

    pub fn input(self, stt: &SttConfig) -> String {
        match self {
            Self::ModelDir => stt.model_dir.clone(),
            Self::Language => stt.language.clone(),
            Self::Precision => stt.precision.map_or("", SttPrecision::as_str).into(),
            Self::VadModel => stt.vad_model.clone(),
            Self::NumThreads => stt.num_threads.to_string(),
            Self::IdleTimeout => stt
                .idle_timeout_secs
                .map(|secs| secs.to_string())
                .unwrap_or_default(),
        }
    }

    pub fn summary(self, stt: &SttConfig) -> String {
        let input = self.input(stt);
        if input.trim().is_empty() {
            return "Default".into();
        }
        if self == Self::IdleTimeout {
            return format!("{input} s");
        }
        input
    }

    pub fn apply(self, stt: &mut SttConfig, input: &str) -> Result<(), String> {
        let input = input.trim();
        match self {
            Self::ModelDir => stt.model_dir = input.into(),
            Self::Language => {
                let language = input.to_ascii_lowercase();
                if !language.is_empty() && language != "auto" && !whisper_language(&language) {
                    return Err(
                        "Enter a supported Whisper language code such as pt or en, or auto.".into(),
                    );
                }
                stt.language = language;
            }
            Self::Precision => {
                stt.precision = match input.to_ascii_lowercase().as_str() {
                    "" => None,
                    "int8" => Some(SttPrecision::Int8),
                    "fp32" => Some(SttPrecision::Fp32),
                    _ => return Err("Enter int8 or fp32, or leave this field blank.".into()),
                };
            }
            Self::VadModel => stt.vad_model = input.into(),
            Self::NumThreads => {
                stt.num_threads = if input.is_empty() {
                    SttConfig::default().num_threads
                } else {
                    input
                        .parse::<i32>()
                        .ok()
                        .filter(|threads| *threads > 0)
                        .ok_or("Enter a positive whole number of threads.")?
                };
            }
            Self::IdleTimeout => {
                stt.idle_timeout_secs = if input.is_empty() {
                    None
                } else {
                    Some(
                        input
                            .parse()
                            .map_err(|_| "Enter a non-negative whole number of seconds.")?,
                    )
                };
            }
        }
        Ok(())
    }
}

/// Language codes defined by OpenAI Whisper's tokenizer.
pub(crate) fn whisper_language(code: &str) -> bool {
    // https://github.com/openai/whisper/blob/main/whisper/tokenizer.py
    const CODES: &str = "en zh de es ru ko fr ja pt tr pl ca nl ar sv it id hi fi vi he uk el ms cs
        ro da hu ta no th ur hr bg lt la mi ml cy sk te fa lv bn sr az sl kn et mk br eu is hy ne mn
        bs kk sq sw gl mr pa si km sn yo so af oc ka be tg sd gu am yi lo uz fo ht ps tk nn mt sa
        lb my bo tl mg as tt haw ln ha ba jw su yue";
    CODES
        .split_ascii_whitespace()
        .any(|candidate| candidate == code)
}

#[cfg(feature = "listen")]
pub(crate) fn configured_path(value: &str) -> Option<std::path::PathBuf> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let home = directories::BaseDirs::new();
    let home = home.as_ref().and_then(|dirs| dirs.home_dir().to_str());
    Some(super::expand_tilde_with(value, home).map_or_else(|| value.into(), Into::into))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::setup::Setup;

    #[test]
    fn dictation_settings_roundtrip_and_validate() {
        let mut setup: Setup = serde_json::from_str("{}").unwrap();
        assert_eq!(setup.stt, SttConfig::default());
        assert!(!setup.stt.correct_transcript);
        setup.stt.correct_transcript = true;
        for (setting, value) in [
            (SttSetting::ModelDir, "/models/whisper-medium"),
            (SttSetting::Language, "PT"),
            (SttSetting::Precision, "fp32"),
            (SttSetting::VadModel, "/models/silero_vad.onnx"),
            (SttSetting::NumThreads, "4"),
            (SttSetting::IdleTimeout, "120"),
        ] {
            setting.apply(&mut setup.stt, value).unwrap();
        }
        let reloaded: Setup =
            serde_json::from_value(serde_json::to_value(&setup).unwrap()).unwrap();
        assert_eq!(reloaded.stt, setup.stt);
        assert_eq!(reloaded.stt.language, "pt");
        let before = setup.stt.clone();
        assert!(SttSetting::Language.apply(&mut setup.stt, "xx").is_err());
        assert!(SttSetting::Precision.apply(&mut setup.stt, "fp16").is_err());
        assert!(SttSetting::NumThreads.apply(&mut setup.stt, "0").is_err());
        assert!(SttSetting::IdleTimeout.apply(&mut setup.stt, "-1").is_err());
        assert_eq!(setup.stt, before);
        SttSetting::Precision.apply(&mut setup.stt, "").unwrap();
        assert_eq!(setup.stt.precision, None);
    }

    #[test]
    fn dictation_merge_keeps_other_processes_field_edits() {
        let baseline = Setup::default();
        let mut local = baseline.clone();
        let mut disk = baseline.clone();
        local.stt.language = "pt".into();
        disk.stt.precision = Some(SttPrecision::Fp32);
        let merged = local.merged_over(&baseline, disk);
        assert_eq!(merged.stt.language, "pt");
        assert_eq!(merged.stt.precision, Some(SttPrecision::Fp32));
    }
}
