//! The speech-to-text daemon's protocol: methods, params, results, error
//! codes.
//!
//! The surface mirrors the voice daemon: `hello`, `stt/transcribe`, `health`
//! and `shutdown`. Microphone capture stays with the client; the daemon owns
//! the resident recognition model and transcribes the audio the client sends.
//!
//! Audio travels as base64 of the little-endian `f32` PCM bytes at
//! [`TranscribeParams::sample_rate`]. Base64 keeps the frame compact (JSON
//! floats would be several times larger) while staying inside the shared JSON
//! framing.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

/// Shared handshake and shutdown wire types, re-exported at this protocol's
/// usual path.
pub use crate::daemon::protocol::{HelloParams, HelloResult, ShutdownResult};

/// The daemon's name - the socket file stem and the activation key.
pub const NAME: &str = "stt";

/// Protocol version. Monotonic; a major bump means an incompatible change.
pub const PROTOCOL: u32 = 1;

/// Method names on the wire.
pub mod method {
    pub use crate::daemon::protocol::method::{HEALTH, HELLO, SHUTDOWN};
    pub const TRANSCRIBE: &str = "stt/transcribe";
}

/// Application error codes (JSON-RPC reserved codes live in `ipc::RpcError`).
pub mod code {
    /// A method arrived before `hello`, or the protocol is incompatible.
    pub const HANDSHAKE: i32 = -32201;
    /// The speech model could not be loaded (missing bundle, bad files, ...).
    /// Later requests retry after the daemon's own retry window.
    pub const MODEL: i32 = -32202;
    /// Another transcription held the engine beyond the queue window.
    pub const BUSY: i32 = -32203;
    /// The model ran and failed, or the audio could not be processed.
    pub const TRANSCRIBE: i32 = -32204;
    /// The daemon is draining for shutdown; the next call re-activates it.
    pub const DRAINING: i32 = -32205;
}

/// `stt/transcribe` params.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscribeParams {
    /// Base64 of the mono `f32` PCM samples in little-endian byte order.
    pub samples: String,
    /// Sample rate of `samples` in Hz.
    pub sample_rate: u32,
}

/// `stt/transcribe` result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscribeResult {
    /// Recognized text (may be empty for silence or noise).
    pub text: String,
    /// Model tokens for the utterance, in order.
    pub tokens: Vec<String>,
}

/// `health` result - proves the resident model is shared.
#[derive(Debug, Serialize, Deserialize)]
pub struct HealthResult {
    /// Seconds since daemon start.
    pub uptime_secs: u64,
    /// Whether the model is currently resident.
    pub loaded: bool,
    /// Transcriptions served since start.
    pub requests_served: u64,
    /// Failed loads + failed transcriptions since start.
    pub failed: u64,
}

/// Encode mono `f32` samples for [`TranscribeParams::samples`].
pub(crate) fn encode_samples(samples: &[f32]) -> String {
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    STANDARD.encode(bytes)
}

/// Decode [`TranscribeParams::samples`] back into mono `f32` samples.
pub(crate) fn decode_samples(encoded: &str) -> Result<Vec<f32>, String> {
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|error| format!("invalid base64: {error}"))?;
    if bytes.len() % 4 != 0 {
        return Err("sample payload is not a whole number of f32 values".to_string());
    }
    Ok(bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_roundtrip_through_base64() {
        let samples = vec![0.0, 0.5, -1.0, 0.125];
        let encoded = encode_samples(&samples);
        let decoded = decode_samples(&encoded).unwrap();
        assert_eq!(decoded, samples);
        assert!(decode_samples(&encode_samples(&[])).unwrap().is_empty());
    }

    #[test]
    fn malformed_audio_is_rejected() {
        assert!(decode_samples("not base64!").is_err());
        let misaligned = STANDARD.encode([1u8, 2, 3]);
        assert!(decode_samples(&misaligned).is_err());
    }

    #[test]
    fn transcribe_result_roundtrips() {
        let result = TranscribeResult {
            text: "olá mundo".into(),
            tokens: vec!["olá".into(), "mundo".into()],
        };
        let value = serde_json::to_value(&result).unwrap();
        let parsed: TranscribeResult = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.text, result.text);
        assert_eq!(parsed.tokens, result.tokens);
    }
}
