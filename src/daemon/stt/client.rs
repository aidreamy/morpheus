//! Client side of the speech-to-text daemon: one round trip per utterance.
//!
//! The client captures or receives audio in its own process, encodes the mono
//! samples and asks the resident daemon to transcribe them. The daemon owns
//! the model; the client keeps no state between calls.

use std::time::Duration;

use crate::daemon::client::DaemonClient;
use crate::daemon::ipc;
use crate::daemon::ipc_error::Ipc;

use super::protocol::{self, ShutdownResult, TranscribeParams, TranscribeResult, code, method};

/// Draining is a flag flip plus a response; a short budget is enough. The
/// server joins in-flight connections before exiting.
const SHUTDOWN_BUDGET: Duration = Duration::from_secs(5);

/// The first transcription may load the model (multi-second) plus run it.
const TRANSCRIBE_BUDGET: Duration = Duration::from_secs(180);

/// How long to sleep before the single BUSY retry.
const BUSY_RETRY_BACKOFF: Duration = Duration::from_millis(250);

/// Transcription client for the resident speech daemon.
pub struct SttClient {
    client: DaemonClient,
}

impl Default for SttClient {
    fn default() -> Self {
        Self::new()
    }
}

impl SttClient {
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: DaemonClient::new(protocol::NAME, protocol::PROTOCOL),
        }
    }

    /// Transcribe mono `samples` at `sample_rate` Hz.
    ///
    /// A busy engine or a daemon draining after a settings change is retried once.
    pub fn transcribe(
        &self,
        samples: &[f32],
        sample_rate: u32,
    ) -> Result<TranscribeResult, String> {
        let params = TranscribeParams {
            samples: protocol::encode_samples(samples),
            sample_rate,
        };
        match self.call(method::TRANSCRIBE, &params) {
            Err(error)
                if DaemonClient::remote_error(&error)
                    .is_some_and(|e| matches!(e.code, code::BUSY | code::DRAINING)) =>
            {
                std::thread::sleep(BUSY_RETRY_BACKOFF);
                self.call(method::TRANSCRIBE, &params)
            }
            other => other,
        }
        .map_err(|error| error.to_string())
    }

    /// Ask the resident daemon to drain and exit.
    ///
    /// The next request activates a fresh daemon, so this is also how a
    /// model-directory or language change is picked up.
    pub fn shutdown(&self) -> Result<ShutdownResult, String> {
        let value = self
            .client
            .call_if_running(
                method::SHUTDOWN,
                serde_json::Value::Object(serde_json::Map::new()),
                SHUTDOWN_BUDGET,
            )
            .map_err(|error| error.to_string())?;
        match value {
            Some(value) => ipc::from_value(value).map_err(|error| error.to_string()),
            None => Ok(ShutdownResult { draining: false }),
        }
    }

    /// Apply saved settings on the next activation without blocking a settings screen.
    pub fn settings_changed() {
        std::thread::spawn(|| {
            if let Err(error) = Self::new().shutdown() {
                log::warn!("could not restart the STT daemon after saving settings: {error}");
            }
        });
    }

    fn call(&self, method: &str, params: &TranscribeParams) -> Result<TranscribeResult, Ipc> {
        let value =
            self.client
                .call_with_budget(method, ipc::to_value(params)?, TRANSCRIBE_BUDGET)?;
        ipc::from_value(value)
    }
}
