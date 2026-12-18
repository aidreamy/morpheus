//! Local voice input: microphone capture through `cpal` and offline
//! speech-to-text through `sherpa-onnx`.
//!
//! [`Recorder`] opens the system input device and collects mono samples until
//! it is stopped. [`Listen`] owns one loaded recognition model and turns a
//! recorded buffer into a [`Transcript`]. The two halves are independent: a
//! caller can capture first, keep the [`Recording`] and transcribe later, or
//! hand audio from another source to [`Listen::transcribe`].
//!
//! # Enabling
//!
//! `listen` is behind the `listen` cargo feature because `sherpa-onnx` links a
//! static ONNX Runtime (`~100 MB`). `speak-and-listen` enables both voice
//! directions at once; `speak` and `listen` still work separately.
//!
//! # Daemon
//!
//! The speech daemon (`morpheus-sttd`, in `daemon::stt`) owns one resident
//! model shared by every app instance. Capture stays with the app; the app
//! sends mono samples to the daemon and gets a transcript back. Use
//! [`crate::daemon::stt::SttClient`] for that path, or [`Listen`] directly for
//! in-process use.
//!
//! # Model
//!
//! Install a Whisper bundle from
//! <https://github.com/k2-fsa/sherpa-onnx/releases/tag/asr-models> and extract
//! it to `<cache>/morpheus/models/sherpa-onnx-whisper-small`, or point
//! [`MODEL_DIR_ENV`] at the extracted directory. The bundle must contain
//! `*-encoder.onnx`, `*-decoder.onnx` and `*-tokens.txt`; when a bundle carries
//! both precisions, the int8 checkpoints are loaded.
//!
//! # Example
//!
//! ```no_run
//! use morpheus::listen::{Listen, ListenConfig, Recorder};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let listen = Listen::load(ListenConfig::default())?;
//! let recorder = Recorder::start()?;
//! // ... record until the caller presses stop ...
//! let recording = recorder.stop()?;
//! let transcript = listen.transcribe(recording.samples(), recording.sample_rate())?;
//! println!("{}", transcript.text());
//! # Ok(())
//! # }
//! ```
//!
//! # Threading
//!
//! `Listen` is `Send + Sync`, so one loaded model can serve worker threads.
//! Loading the model is the expensive step. [`Recorder::stop`],
//! [`Listen::transcribe`] and [`Listen::listen_for`] block while they run;
//! call them off the TUI event loop.

mod backend;
mod capture;
mod config;
mod engine;

pub use backend::{
    Backend, DEFAULT_MODEL_DIR_NAME, MODEL_DIR_ENV, WhisperConfig, default_model_dir,
};
pub use capture::{Recorder, Recording};
pub use config::{ListenConfig, ListenError};
pub use engine::{Listen, Transcript};
