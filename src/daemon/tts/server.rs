//! The voice daemon's service: protocol routing, the resident model and the
//! single synthesis slot. The accept loop, handshake, client liveness and
//! drain live in the shared `daemon::server` runtime.
//!
//! The engine state is a mutex that holds BOTH the lazily-loaded [`Speak`] and
//! the synthesis slot - two syntheses would only contend for the same cores,
//! so serializing at the engine is free. A call that cannot acquire the
//! engine within the queue window answers [`code::BUSY`]; the client retries
//! once.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::daemon::ipc::{self, Message, RpcError};
use crate::daemon::server::{DaemonService, acquire_lock};
use crate::speak::{BassEnvelope, KokoroConfig, Phonemizer, Speak, SpeakConfig};

use super::protocol::{self, HealthResult, SynthesizeParams, SynthesizeResult, code, method};

/// How long a synthesis waits for the engine before BUSY.
const SYNTH_QUEUE_WINDOW: Duration = Duration::from_secs(30);

/// Per-call read/write budget. The first call may load the model (seconds).
const REQUEST_BUDGET: Duration = Duration::from_secs(180);

/// Load-time settings the daemon reads from `setup.json` at startup.
#[derive(Debug, Clone)]
pub(crate) struct Settings {
    pub voice: i32,
    pub speed: f32,
    pub num_threads: i32,
    #[cfg_attr(not(feature = "speak-phonemize"), allow(dead_code))]
    pub language: String,
    pub model_dir: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self::from(&crate::setup::TtsConfig::default())
    }
}

impl From<&crate::setup::TtsConfig> for Settings {
    fn from(tts: &crate::setup::TtsConfig) -> Self {
        Self {
            voice: tts.speaker,
            speed: tts.speed(),
            num_threads: tts.num_threads,
            language: tts.language.clone(),
            model_dir: tts.model_dir.clone(),
        }
    }
}

impl Settings {
    /// The bundle directory the engine loads (the configured one, or the
    /// `speak` default when `setup.json` leaves `tts.model_dir` empty).
    fn model_dir(&self) -> PathBuf {
        if self.model_dir.trim().is_empty() {
            crate::speak::default_model_dir()
        } else {
            PathBuf::from(self.model_dir.trim())
        }
    }

    /// The language the text frontend should use, without having to repeat it
    /// in `setup.json`: an explicit `tts.language` wins, otherwise the
    /// language is the one the selected speaker was trained for. English and
    /// Chinese voices keep the bundle's lexicon (`None`).
    fn phonemizer_language(&self, model_dir: &Path) -> Option<String> {
        let explicit = self.language.trim();
        if !explicit.is_empty() {
            self.warn_on_language_mismatch(model_dir, explicit);
            // A consistent pair whose language the bundle covers with a
            // lexicon (`en-us`, `en-gb`, `zh`) stays on that lexicon: the
            // picker used to persist the language of every voice, which
            // pushed English and Chinese onto the external espeak-ng
            // frontend even though the bundle ships the phonemes those
            // voices were built around.
            let native_lexicon = crate::speak::voice_entry(model_dir, self.voice)
                .is_some_and(|entry| entry.language == explicit && !entry.needs_phonemize());
            if !native_lexicon {
                return Some(explicit.to_string());
            }
        }
        crate::speak::espeak_language(model_dir, self.voice).map(str::to_string)
    }

    /// A `speaker` and `language` that disagree speak the right id with the
    /// wrong phonemes, so the screenshot of a manual `setup.json` edit is
    /// logged once per model load instead of failing silently.
    fn warn_on_language_mismatch(&self, model_dir: &Path, language: &str) {
        let Some(entry) = crate::speak::voice_entry(model_dir, self.voice) else {
            return;
        };
        if entry.language != language {
            log::warn!(
                "tts daemon: tts.speaker {} is `{}` ({}), but tts.language is `{}`; \
                 the voice will sound wrong. Set tts.language to `{}` or empty to derive it",
                self.voice,
                entry.name,
                entry.language_label,
                language,
                entry.language
            );
        }
    }

    fn speak_config(&self) -> SpeakConfig {
        let model_dir = self.model_dir();
        let backend = crate::speak::Backend::Kokoro(KokoroConfig {
            model_dir: model_dir.clone(),
            ..KokoroConfig::default()
        });
        let language = self.phonemizer_language(&model_dir);
        let phonemizer = match language {
            #[cfg(feature = "speak-phonemize")]
            Some(lang) => Phonemizer::Piper { lang },
            // Without the external frontend the language cannot be honored;
            // the bundle lexicon still produces audio, so the engine keeps
            // working and the log names the build feature to enable.
            #[cfg(not(feature = "speak-phonemize"))]
            Some(lang) => {
                log::warn!(
                    "tts daemon: voice language `{lang}` needs the `speak-phonemize` cargo \
                     feature (espeak-ng or the Japanese dictionary); this build uses \
                     the bundle lexicon instead"
                );
                Phonemizer::Lexicon
            }
            None => Phonemizer::Lexicon,
        };
        SpeakConfig {
            backend,
            voice: self.voice,
            speed: self.speed,
            phonemizer,
            num_threads: self.num_threads,
        }
    }
}

/// The resident engine plus the in-flight synthesis slot.
struct Engine {
    speak: Option<Speak>,
    /// When a load failed, the retry window before trying again.
    failed_at: Option<Instant>,
}

impl Engine {
    const LOAD_RETRY: Duration = Duration::from_secs(60);
}

pub(crate) struct Server {
    settings: Settings,
    engine: Mutex<Engine>,
    requests_served: AtomicU64,
    failed: AtomicU64,
}

impl Server {
    pub(crate) fn new(settings: Settings) -> Self {
        Self {
            settings,
            engine: Mutex::new(Engine {
                speak: None,
                failed_at: None,
            }),
            requests_served: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        }
    }

    fn synthesize(&self, id: Value, params: Option<Value>) -> Message {
        let params: SynthesizeParams = match params.map(ipc::from_value) {
            Some(Ok(params)) => params,
            _ => {
                return Message::err(
                    id,
                    RpcError::new(RpcError::INVALID_PARAMS, "synthesize params required"),
                );
            }
        };
        if params.text.trim().is_empty() {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Message::err(
                id,
                RpcError::new(code::SYNTHESIS, "nothing to synthesize: empty text"),
            );
        }

        let Some(mut engine) = acquire_lock(&self.engine, SYNTH_QUEUE_WINDOW) else {
            return Message::err(
                id,
                RpcError::new(code::BUSY, "synthesis slot not acquired in time"),
            );
        };

        // Lazy load, with a retry window after a failure so one broken bundle
        // does not pay a multi-second load attempt on every turn.
        if engine.speak.is_none() {
            if engine
                .failed_at
                .is_some_and(|at| at.elapsed() < Engine::LOAD_RETRY)
            {
                self.failed.fetch_add(1, Ordering::Relaxed);
                return Message::err(
                    id,
                    RpcError::new(code::MODEL, "voice model unavailable; retry is throttled"),
                );
            }
            let config = self.settings.speak_config();
            // The three load-time knobs a wrong-sounding voice comes from:
            // bundle, speaker and text frontend. A log line makes "English
            // with a Portuguese speaker" obvious without re-reading
            // setup.json.
            let frontend = match &config.phonemizer {
                #[cfg(feature = "speak-phonemize")]
                Phonemizer::Piper { lang } => format!("phonemize/{lang}"),
                Phonemizer::Lexicon => "lexicon".to_string(),
            };
            log::info!(
                "tts daemon: loading speaker {} from {} ({frontend})",
                config.voice,
                self.settings.model_dir().display()
            );
            match Speak::load(config) {
                Ok(speak) => {
                    log::info!(
                        "tts daemon: voice model loaded ({} speakers, {} Hz)",
                        speak.num_speakers(),
                        speak.sample_rate()
                    );
                    engine.speak = Some(speak);
                    engine.failed_at = None;
                }
                Err(error) => {
                    log::warn!("tts daemon: voice model load failed: {error}");
                    engine.failed_at = Some(Instant::now());
                    self.failed.fetch_add(1, Ordering::Relaxed);
                    return Message::err(
                        id,
                        RpcError::new(code::MODEL, format!("voice model load failed: {error}")),
                    );
                }
            }
        }
        let Some(speak) = engine.speak.as_mut() else {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Message::err(id, RpcError::new(code::MODEL, "voice model unavailable"));
        };

        // Per-request voice/speed overrides: the engine keeps one resident
        // model, the session settings only change its knobs.
        if let Some(voice) = params.voice
            && let Err(error) = speak.set_voice(voice)
        {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Message::err(
                id,
                RpcError::new(code::SYNTHESIS, format!("invalid voice: {error}")),
            );
        }
        if let Some(speed) = params.speed
            && let Err(error) = speak.set_speed(speed)
        {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Message::err(
                id,
                RpcError::new(code::SYNTHESIS, format!("invalid speed: {error}")),
            );
        }

        let speech = match speak.synthesize(&params.text) {
            Ok(speech) => speech,
            Err(error) => {
                self.failed.fetch_add(1, Ordering::Relaxed);
                return Message::err(
                    id,
                    RpcError::new(code::SYNTHESIS, format!("synthesis failed: {error}")),
                );
            }
        };

        let output = PathBuf::from(&params.output);
        if let Some(parent) = output.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Message::err(
                id,
                RpcError::new(
                    code::SYNTHESIS,
                    format!("cannot create {}: {error}", parent.display()),
                ),
            );
        }
        if let Err(error) = speech.save_wav(&output) {
            let _ = std::fs::remove_file(&output);
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Message::err(
                id,
                RpcError::new(code::SYNTHESIS, format!("cannot write wav: {error}")),
            );
        }

        let fps = params.fps.max(1);
        let bars = params.bars.max(1);
        let envelope: BassEnvelope =
            crate::speak::bass_envelope(speech.samples(), speech.sample_rate(), fps, bars as usize);
        self.requests_served.fetch_add(1, Ordering::Relaxed);
        Message::ok(
            id,
            ipc::to_value(&SynthesizeResult {
                wav: output.to_string_lossy().into_owned(),
                duration_ms: speech.duration().as_millis() as u64,
                sample_rate: speech.sample_rate(),
                bars,
                fps,
                bass: envelope.values,
            })
            .unwrap_or(Value::Null),
        )
    }
}

impl DaemonService for Server {
    const NAME: &'static str = protocol::NAME;
    const PROTOCOL: u32 = protocol::PROTOCOL;
    const LOG_NAME: &'static str = "tts daemon";
    const HANDSHAKE_CODE: i32 = code::HANDSHAKE;
    const DRAINING_CODE: i32 = code::DRAINING;
    const CONNECTION_BUDGET: Duration = REQUEST_BUDGET;

    fn dispatch(&self, name: &str, id: Value, params: Option<Value>) -> Option<Message> {
        if name != method::SYNTHESIZE {
            return None;
        }
        Some(self.synthesize(id, params))
    }

    fn health(&self, id: Value, uptime_secs: u64) -> Message {
        let loaded = self
            .engine
            .lock()
            .map(|engine| engine.speak.is_some())
            .unwrap_or(false);
        Message::ok(
            id,
            ipc::to_value(&HealthResult {
                uptime_secs,
                loaded,
                requests_served: self.requests_served.load(Ordering::Relaxed),
                failed: self.failed.load(Ordering::Relaxed),
            })
            .unwrap_or(Value::Null),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::speak::Backend;

    #[test]
    fn persisted_tts_settings_reach_the_engine() {
        let setup: crate::setup::Setup = serde_json::from_value(serde_json::json!({
            "tts": {
                "speaker": 42,
                "speed": 0.9,
                "num_threads": 4,
                "language": "pt-br",
                "model_dir": r"C:\models\kokoro-multi-lang-v1_0"
            }
        }))
        .unwrap();
        let config = Settings::from(&setup.tts).speak_config();
        assert_eq!(config.voice, 42);
        assert_eq!(config.speed, 0.9);
        assert_eq!(config.num_threads, 4);
        let Backend::Kokoro(kokoro) = config.backend;
        assert_eq!(
            kokoro.model_dir,
            PathBuf::from(r"C:\models\kokoro-multi-lang-v1_0")
        );
        #[cfg(feature = "speak-phonemize")]
        assert_eq!(
            config.phonemizer,
            Phonemizer::Piper {
                lang: "pt-br".to_string()
            }
        );
        #[cfg(not(feature = "speak-phonemize"))]
        assert_eq!(config.phonemizer, Phonemizer::Lexicon);
    }

    /// An empty `model_dir` means "the default bundle", not the current
    /// directory: the engine must keep its own default path.
    #[test]
    fn an_empty_model_dir_keeps_the_default_bundle() {
        let config = Settings::default().speak_config();
        assert_eq!(config.backend, Backend::default());
        // No language selected: the bundle's own lexicon frontend.
        assert_eq!(config.phonemizer, Phonemizer::Lexicon);
    }

    /// `setup.json` does not have to repeat what the speaker already says: a
    /// Portuguese/Spanish/Japanese/... id alone selects its frontend language, while
    /// an English or Chinese id keeps the lexicon frontend.
    #[test]
    fn an_empty_language_is_derived_from_the_speaker() {
        let portuguese = Settings {
            voice: 42, // pf_dora
            language: String::new(),
            model_dir: "/models/kokoro-multi-lang-v1_0".into(),
            ..Settings::default()
        };
        let config = portuguese.speak_config();
        #[cfg(feature = "speak-phonemize")]
        assert_eq!(
            config.phonemizer,
            Phonemizer::Piper {
                lang: "pt-br".into()
            }
        );
        #[cfg(not(feature = "speak-phonemize"))]
        assert_eq!(config.phonemizer, Phonemizer::Lexicon);

        // af_heart (3) and zf_xiaobei (45) are English/Chinese: no external
        // frontend, exactly as before.
        for voice in [3, 45] {
            let settings = Settings {
                voice,
                language: String::new(),
                model_dir: "/models/kokoro-multi-lang-v1_0".into(),
                ..Settings::default()
            };
            assert_eq!(settings.speak_config().phonemizer, Phonemizer::Lexicon);
        }

        // An explicit language still wins over the derived one.
        let explicit = Settings {
            voice: 42,
            language: "es".into(),
            model_dir: "/models/kokoro-multi-lang-v1_0".into(),
            ..Settings::default()
        };
        #[cfg(feature = "speak-phonemize")]
        assert_eq!(
            explicit.speak_config().phonemizer,
            Phonemizer::Piper { lang: "es".into() }
        );
        #[cfg(not(feature = "speak-phonemize"))]
        assert_eq!(explicit.speak_config().phonemizer, Phonemizer::Lexicon);
    }

    /// An explicit language that is the voice's own is not a request to swap
    /// frontends: English and Chinese voices keep the bundle lexicon, while a
    /// genuinely mismatched language is still honored for manual overrides.
    #[test]
    fn an_explicit_lexicon_language_keeps_the_bundle_lexicon() {
        let english = Settings {
            voice: 3, // af_heart (en-us)
            language: "en-us".into(),
            model_dir: "/models/kokoro-multi-lang-v1_0".into(),
            ..Settings::default()
        };
        assert_eq!(english.speak_config().phonemizer, Phonemizer::Lexicon);

        let mismatched = Settings {
            voice: 3,
            language: "pt-br".into(),
            ..english
        };
        #[cfg(feature = "speak-phonemize")]
        assert_eq!(
            mismatched.speak_config().phonemizer,
            Phonemizer::Piper {
                lang: "pt-br".into()
            }
        );
        #[cfg(not(feature = "speak-phonemize"))]
        assert_eq!(mismatched.speak_config().phonemizer, Phonemizer::Lexicon);
    }

    /// One speaker per supported language, checked against the frontend the
    /// daemon must pick: English and Chinese stay on the bundle lexicon, every
    /// other language is routed to the external phonemizer with its own code.
    /// A new advertised language cannot ship without passing here.
    #[test]
    fn every_supported_language_selects_its_frontend() {
        let cases = [
            (3, "en-us", true),
            (20, "en-gb", true),
            (45, "zh", true),
            (28, "es", false),
            (30, "fr", false),
            (31, "hi", false),
            (35, "it", false),
            (37, "ja", false),
            (42, "pt-br", false),
        ];
        for (voice, language, lexicon) in cases {
            let settings = Settings {
                voice,
                language: String::new(),
                model_dir: "/models/kokoro-multi-lang-v1_0".into(),
                ..Settings::default()
            };
            let config = settings.speak_config();
            if lexicon {
                assert_eq!(config.phonemizer, Phonemizer::Lexicon, "{language}");
            } else {
                #[cfg(feature = "speak-phonemize")]
                assert_eq!(
                    config.phonemizer,
                    Phonemizer::Piper {
                        lang: language.into()
                    },
                    "{language}"
                );
                #[cfg(not(feature = "speak-phonemize"))]
                assert_eq!(config.phonemizer, Phonemizer::Lexicon, "{language}");
            }
        }
    }
}
