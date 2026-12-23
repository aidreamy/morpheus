pub const KEYRING_SERVICE: &str = "morpheus";

pub mod agent_cwd;
pub mod agent_profiles;
pub mod assembly;
#[cfg(any(feature = "speak", feature = "listen"))]
pub mod bass;
pub mod commands;
pub mod config;
pub mod coordinator;
pub mod daemon;
pub mod fallback;
pub mod git;
pub mod github;
pub mod harness;
/// Local voice input (microphone capture through `cpal` and Whisper speech
/// recognition through sherpa-onnx). Gated behind the `listen` feature:
/// sherpa-onnx statically links ONNX Runtime.
#[cfg(feature = "listen")]
pub mod listen;
pub mod mcp;
#[path = "mcp-server/mod.rs"]
pub mod mcp_server;
pub mod models;
pub mod notification;
pub mod project;
pub mod prompt_correction;
pub mod prompt_eye;
pub mod providers;
pub mod server;
pub mod session;
pub mod setup;
pub mod skill_command;
/// Local voice output (Kokoro TTS through sherpa-onnx). Gated behind the
/// `speak` feature: sherpa-onnx statically links ONNX Runtime.
#[cfg(feature = "speak")]
pub mod speak;
pub mod station;
pub mod telemetry;
pub mod theme;
pub mod tools_config;
pub mod types;
pub mod uninstall;
pub mod update;
pub mod usage;
pub mod util;
pub mod wallpaper;
/// The weights installer's application side (config → install → events).
/// Only meaningful with the ONNX engine: without the feature the decision
/// model cannot load, so the module compiles empty.
#[cfg(feature = "onnx")]
pub mod weights;
pub mod whatsapp;
pub use harness::events::ModelEntry;
pub use morpheus_tools::{bash, fs, plan, skills, web};
