//! The speech-to-text daemon's service: protocol routing, the resident
//! recognition model and the single transcription slot. The accept loop,
//! handshake, client liveness and drain live in the shared `daemon::server`
//! runtime.
//!
//! The engine state is a mutex that holds BOTH the lazily-loaded [`Listen`]
//! and the transcription slot - recognition is CPU-bound, so two calls would
//! only contend for the same cores. A call that cannot acquire the engine
//! within the queue window answers [`code::BUSY`]; the client retries once.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::daemon::ipc::{self, Message, RpcError};
use crate::daemon::server::{DaemonService, acquire_lock};
use crate::listen::{Listen, ListenConfig};

use super::protocol::{
    self, HealthResult, TranscribeParams, TranscribeResult, code, method,
};

/// How long a transcription waits for the engine before BUSY.
const TRANSCRIBE_QUEUE_WINDOW: Duration = Duration::from_secs(30);

/// Per-call read/write budget. The first call may load the model (seconds).
const REQUEST_BUDGET: Duration = Duration::from_secs(180);

/// The resident engine plus the retry window after a failed load.
struct Engine {
    listen: Option<Listen>,
    failed_at: Option<Instant>,
}

impl Engine {
    const LOAD_RETRY: Duration = Duration::from_secs(60);
}

pub(crate) struct Server {
    config: ListenConfig,
    engine: Mutex<Engine>,
    requests_served: AtomicU64,
    failed: AtomicU64,
}

impl Server {
    pub(crate) fn new(config: ListenConfig) -> Self {
        Self {
            config,
            engine: Mutex::new(Engine {
                listen: None,
                failed_at: None,
            }),
            requests_served: AtomicU64::new(0),
            failed: AtomicU64::new(0),
        }
    }

    fn transcribe(&self, id: Value, params: Option<Value>) -> Message {
        let params: TranscribeParams = match params.map(ipc::from_value) {
            Some(Ok(params)) => params,
            _ => {
                return Message::err(
                    id,
                    RpcError::new(RpcError::INVALID_PARAMS, "transcribe params required"),
                );
            }
        };
        let samples = match protocol::decode_samples(&params.samples) {
            Ok(samples) => samples,
            Err(error) => {
                return Message::err(
                    id,
                    RpcError::new(
                        RpcError::INVALID_PARAMS,
                        format!("invalid audio samples: {error}"),
                    ),
                );
            }
        };
        if samples.is_empty() {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Message::err(
                id,
                RpcError::new(
                    code::TRANSCRIBE,
                    "nothing to recognize: the recording is empty",
                ),
            );
        }
        if params.sample_rate == 0 || params.sample_rate > i32::MAX as u32 {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Message::err(
                id,
                RpcError::new(
                    code::TRANSCRIBE,
                    "the recording has an invalid sample rate",
                ),
            );
        }

        let Some(mut engine) = acquire_lock(&self.engine, TRANSCRIBE_QUEUE_WINDOW) else {
            return Message::err(
                id,
                RpcError::new(code::BUSY, "transcription slot not acquired in time"),
            );
        };

        // Lazy load, with a retry window after a failure so one broken bundle
        // does not pay a multi-second load attempt on every request.
        if engine.listen.is_none() {
            if engine
                .failed_at
                .is_some_and(|at| at.elapsed() < Engine::LOAD_RETRY)
            {
                self.failed.fetch_add(1, Ordering::Relaxed);
                return Message::err(
                    id,
                    RpcError::new(
                        code::MODEL,
                        "speech model unavailable; retry is throttled",
                    ),
                );
            }
            log::info!("stt daemon: loading speech model");
            match Listen::load(self.config.clone()) {
                Ok(listen) => {
                    log::info!("stt daemon: speech model loaded");
                    engine.listen = Some(listen);
                    engine.failed_at = None;
                }
                Err(error) => {
                    log::warn!("stt daemon: speech model load failed: {error}");
                    engine.failed_at = Some(Instant::now());
                    self.failed.fetch_add(1, Ordering::Relaxed);
                    return Message::err(
                        id,
                        RpcError::new(
                            code::MODEL,
                            format!("speech model load failed: {error}"),
                        ),
                    );
                }
            }
        }
        let Some(listen) = engine.listen.as_ref() else {
            self.failed.fetch_add(1, Ordering::Relaxed);
            return Message::err(id, RpcError::new(code::MODEL, "speech model unavailable"));
        };

        match listen.transcribe(&samples, params.sample_rate) {
            Ok(transcript) => {
                self.requests_served.fetch_add(1, Ordering::Relaxed);
                Message::ok(
                    id,
                    ipc::to_value(&TranscribeResult {
                        text: transcript.text().to_owned(),
                        tokens: transcript.tokens().to_vec(),
                    })
                    .unwrap_or(Value::Null),
                )
            }
            Err(error) => {
                self.failed.fetch_add(1, Ordering::Relaxed);
                Message::err(
                    id,
                    RpcError::new(
                        code::TRANSCRIBE,
                        format!("transcription failed: {error}"),
                    ),
                )
            }
        }
    }
}

impl DaemonService for Server {
    const NAME: &'static str = protocol::NAME;
    const PROTOCOL: u32 = protocol::PROTOCOL;
    const LOG_NAME: &'static str = "stt daemon";
    const HANDSHAKE_CODE: i32 = code::HANDSHAKE;
    const DRAINING_CODE: i32 = code::DRAINING;
    const CONNECTION_BUDGET: Duration = REQUEST_BUDGET;

    fn dispatch(&self, name: &str, id: Value, params: Option<Value>) -> Option<Message> {
        if name != method::TRANSCRIBE {
            return None;
        }
        Some(self.transcribe(id, params))
    }

    fn health(&self, id: Value, uptime_secs: u64) -> Message {
        let loaded = self
            .engine
            .lock()
            .map(|engine| engine.listen.is_some())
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
    use crate::daemon::ipc::RpcError;
    use crate::listen::{Backend, WhisperConfig};

    fn missing_model_config() -> ListenConfig {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("not-downloaded");
        ListenConfig {
            backend: Backend::Whisper(WhisperConfig {
                model_dir: missing,
                language: None,
                ..WhisperConfig::default()
            }),
            ..ListenConfig::default()
        }
    }

    fn transcribe_params() -> Option<Value> {
        Some(
            ipc::to_value(&TranscribeParams {
                samples: protocol::encode_samples(&[0.0; 16]),
                sample_rate: 16_000,
            })
            .unwrap(),
        )
    }

    fn error_code(message: Message) -> i32 {
        match message {
            Message::Response {
                error: Some(RpcError { code, .. }),
                ..
            } => code,
            other => panic!("expected an error response, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_recording_is_refused_before_loading_the_model() {
        let server = Server::new(ListenConfig::default());
        let params = Some(
            ipc::to_value(&TranscribeParams {
                samples: protocol::encode_samples(&[]),
                sample_rate: 16_000,
            })
            .unwrap(),
        );
        let response = server.transcribe(Value::from(1), params);
        assert_eq!(error_code(response), code::TRANSCRIBE);
        assert_eq!(server.failed.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_missing_model_reports_the_model_code_and_throttles_retries() {
        let server = Server::new(missing_model_config());
        let first = server.transcribe(Value::from(1), transcribe_params());
        assert_eq!(error_code(first), code::MODEL);

        let second = server.transcribe(Value::from(2), transcribe_params());
        match second {
            Message::Response {
                error: Some(error), ..
            } => {
                assert_eq!(error.code, code::MODEL);
                assert!(error.message.contains("throttled"), "{}", error.message);
            }
            other => panic!("expected a throttled model error, got {other:?}"),
        }
        assert_eq!(server.failed.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn health_reports_an_unloaded_model_with_the_given_uptime() {
        let server = Server::new(ListenConfig::default());
        let response = DaemonService::health(&server, Value::from(1), 42);
        let value = match response {
            Message::Response {
                result: Some(value),
                ..
            } => value,
            other => panic!("expected a health result, got {other:?}"),
        };
        let health: HealthResult = ipc::from_value(value).unwrap();
        assert!(!health.loaded);
        assert_eq!(health.uptime_secs, 42);
        assert_eq!(health.requests_served, 0);
    }
}
