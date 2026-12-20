//! The decision-model daemon (`morpheus-decisiond`).
//!
//! One process owns the resident decision model (the ~1.3 GB ONNX graph and
//! its ORT session); every morpheus instance shares it over the daemon IPC
//! layer. This is the `c89c6e5` residency generalized: the resident model
//! lived in per-process statics, which still duplicated the graph per open
//! app - the daemon owns it once for all of them.
//!
//! - [`protocol`] - the wire schema (methods, params, results, error codes).
//! - [`model`] - the resident registry: one model at a time, the 60s retry
//!   window on failed loads.
//! - [`server`] - the accept loop, routing, the single inference slot, drain.
//! - `main` (the binary) - bind the socket, serve, idle-exit.

pub(crate) mod model;
pub(crate) mod protocol;
pub(crate) mod server;

pub(crate) mod client;

// The public surface the app binary (and future consumers) attaches with:
// the daemon-backed Checkup and the wire kind. The transport, the server
// and the registry stay internal - they are the daemon's implementation.
pub use client::IpcCheckup;
pub use protocol::Kind;

/// The binary entrypoint (`morpheus-decisiond`): bind the daemon's socket and
/// serve until idle or drained.
///
/// Losing the bind race (a live daemon already owns the socket) is a
/// SUCCESS outcome - the spawning process that lost the race exits 0, the
/// winner serves. Only a real bind failure is an error.
pub fn run() -> i32 {
    // Daemon-side logging FIRST: the daemon is a separate PROCESS (spawned
    // on demand by whichever client lost the activation race) - without
    // this, every `log::` call in the daemon modules went nowhere, and the
    // decision model's failures (load errors, failed-open reviews) were a
    // black box. `try_init` (never `init`): losing a logger race or a
    // read-only temp dir must never stop the daemon from serving.
    let _ = crate::util::logger::try_init("decisiond");

    // The shared bind takes the activation lock first and keeps it alive for
    // the daemon's lifetime, making the stale-socket probe/remove/bind
    // race-free. `Ok(None)` means a live daemon already owns the path: this
    // spawner lost the activation race and exits 0 without touching it.
    let bound = match crate::daemon::server::bind(protocol::NAME, "morpheus-decisiond") {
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

    let idle_timeout = crate::daemon::server::idle_timeout("MORPHEUS_DECISIOND_IDLE_SECS");

    log::info!("decision daemon: serving at {}", path.display());
    let server = std::sync::Arc::new(crate::daemon::server::DaemonServer::new(
        server::Server::new(),
    ));
    server.serve(listener, idle_timeout);

    // Clean exit: the socket goes with us (the bind removes any stale file
    // on the next activation anyway, but leaving no file is tidier).
    let _ = std::fs::remove_file(&path);
    0
}
