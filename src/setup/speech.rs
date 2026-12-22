//! Speech settings shared by the terminal and graphical editors.

use super::{Setup, stt::SttSetting};

pub(crate) const DEFAULT_INFERENCE_THREADS: i32 = 2;
pub(super) const THREADS_LABEL: &str = "Inference threads";
pub(super) const THREADS_HINT: &str = "Positive whole number. Blank restores the default.";
pub(super) const IDLE_LABEL: &str = "Daemon idle timeout";
pub(super) const IDLE_HINT: &str =
    "Seconds before the daemon exits while idle. Blank uses the default.";

pub(super) fn parse_threads(input: &str) -> Result<i32, String> {
    if input.is_empty() {
        return Ok(DEFAULT_INFERENCE_THREADS);
    }
    input
        .parse::<i32>()
        .ok()
        .filter(|threads| *threads > 0)
        .ok_or_else(|| "Enter a positive whole number of threads.".into())
}

pub(super) fn parse_idle_timeout(input: &str) -> Result<Option<u64>, String> {
    if input.is_empty() {
        return Ok(None);
    }
    input
        .parse()
        .map(Some)
        .map_err(|_| "Enter a non-negative whole number of seconds.".into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeechSetting {
    TtsPace,
    TtsThreads,
    TtsIdleTimeout,
    Stt(SttSetting),
}

impl SpeechSetting {
    pub const fn is_tts(self) -> bool {
        !matches!(self, Self::Stt(_))
    }

    pub const fn key(self) -> &'static str {
        match self {
            Self::TtsPace => "tts_speed",
            Self::TtsThreads => "tts_num_threads",
            Self::TtsIdleTimeout => "tts_idle_timeout_secs",
            Self::Stt(setting) => setting.key(),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::TtsPace => "Speech pace",
            Self::TtsThreads => THREADS_LABEL,
            Self::TtsIdleTimeout => IDLE_LABEL,
            Self::Stt(setting) => setting.label(),
        }
    }

    pub const fn hint(self) -> &'static str {
        match self {
            Self::TtsPace => "Pace factor. Blank restores the natural pace (1.0).",
            Self::TtsThreads => THREADS_HINT,
            Self::TtsIdleTimeout => IDLE_HINT,
            Self::Stt(setting) => setting.hint(),
        }
    }

    pub fn input(self, setup: &Setup) -> String {
        match self {
            Self::TtsPace => setup.tts.speed().to_string(),
            Self::TtsThreads => setup.tts.num_threads.to_string(),
            Self::TtsIdleTimeout => setup
                .tts
                .idle_timeout_secs
                .map(|secs| secs.to_string())
                .unwrap_or_default(),
            Self::Stt(setting) => setting.input(&setup.stt),
        }
    }

    pub fn summary(self, setup: &Setup) -> String {
        match self {
            Self::TtsPace => format!("{:.2}×", setup.tts.speed()),
            Self::TtsIdleTimeout => idle_timeout_summary(setup.tts.idle_timeout_secs),
            Self::Stt(setting) => setting.summary(&setup.stt),
            Self::TtsThreads => self.input(setup),
        }
    }

    pub fn apply(self, setup: &mut Setup, input: &str) -> Result<(), String> {
        let input = input.trim();
        match self {
            Self::TtsPace => {
                setup.tts.speed = if input.is_empty() {
                    super::TtsConfig::default().speed
                } else {
                    input
                        .parse::<f32>()
                        .ok()
                        .filter(|pace| *pace > 0.0 && pace.is_finite())
                        .ok_or("Enter a pace greater than zero.")?
                };
            }
            Self::TtsThreads => setup.tts.num_threads = parse_threads(input)?,
            Self::TtsIdleTimeout => setup.tts.idle_timeout_secs = parse_idle_timeout(input)?,
            Self::Stt(setting) => setting.apply(&mut setup.stt, input)?,
        }
        Ok(())
    }
}

pub(super) fn idle_timeout_summary(value: Option<u64>) -> String {
    value.map_or_else(|| "Default".into(), |secs| format!("{secs} s"))
}
