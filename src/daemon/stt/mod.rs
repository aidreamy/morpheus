//! The speech-to-text daemon (`morpheus-sttd`).
//!
//! One process owns the loaded recognition model (Whisper through
//! sherpa-onnx) and serves transcription to every morpheus instance, so two
//! open sessions no longer pay for two copies of the model. The client keeps
//! microphone capture in its own process and sends mono samples; the daemon
//! loads the model lazily on the first request and keeps it resident.
//!
//! - [`protocol`] - the wire schema (methods, params, results, error codes).
//! - [`server`] - routing, the resident model and single transcription slot.
//! - [`client`] - the app-facing [`SttClient`].
//! - `main` (the binary) - bind the socket, serve, idle-exit.
//!
//! Capture deliberately does NOT live here: the app owns the microphone
//! recorder and decides when an utterance starts and stops.

pub(crate) mod client;
pub mod protocol;
pub(crate) mod server;

pub use client::SttClient;

/// The binary entrypoint (`morpheus-sttd`): bind the daemon's socket and serve
/// until idle or drained.
///
/// Losing the bind race (a live daemon already owns the socket) is a SUCCESS
/// outcome, exactly like the other daemons: the spawner that lost exits 0
/// and the winner serves.
pub fn run() -> i32 {
    let _ = crate::util::logger::try_init("sttd");

    // The shared bind holds the activation lock for the daemon's lifetime;
    // `Ok(None)` means a live daemon already owns the socket path, so this
    // spawner lost the race and exits without touching it.
    let bound = match crate::daemon::server::bind(protocol::NAME, "morpheus-sttd") {
        Ok(Some(bound)) => bound,
        Ok(None) => return 0,
        Err(message) => {
            eprintln!("{message}");
            return 1;
        }
    };
    let crate::daemon::server::Bound {
        listener,
        path,
        _lock,
    } = bound;

    let settings = crate::setup::Setup::load().stt;
    let idle_timeout = settings.idle_timeout_secs.map_or_else(
        || crate::daemon::server::idle_timeout("MORPHEUS_STTD_IDLE_SECS"),
        std::time::Duration::from_secs,
    );

    log::info!("stt daemon: serving at {}", path.display());
    let handler = server::Server::new(crate::listen::ListenConfig::from(&settings));
    let server = std::sync::Arc::new(crate::daemon::server::DaemonServer::new(handler));
    server.serve(listener, idle_timeout);

    let _ = std::fs::remove_file(&path);
    0
}
