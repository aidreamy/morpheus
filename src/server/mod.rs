//! Morpheus application server over a local child process’s standard streams.

mod client;
mod edit;
mod history;
mod native;
mod protocol;
mod remote;
mod remote_client;
mod turn;

pub use client::{ClientError, DeleteSummary, LocalClient, LocalEditor};
pub use edit::{DeleteBatch, SessionDraft};
pub use native::{NativeCatalog, NativeEntry, NativeSource};
pub use history::{CatalogPage, CatalogSnapshot, TranscriptCursor, TranscriptPage};
pub use remote::{StationIdentity, WssOptions, WssTls, run_wss};
pub use remote_client::RemoteHistoryClient;
pub use turn::{
    SequencedTurnEvent, TurnAnswer, TurnEvent, TurnEvents, TurnPermission, TurnStartResult,
};

use std::io::{self, BufRead, Read, Write};
use std::time::Duration;

pub const CAPABILITY_HISTORY_READ: &str = "history.read";
pub const CAPABILITY_HISTORY_WRITE: &str = "history.write";
pub const CAPABILITY_SESSION_EXECUTE: &str = "session.execute";
pub const REMOTE_CAPABILITIES: [&str; 3] = [
    CAPABILITY_HISTORY_READ,
    CAPABILITY_HISTORY_WRITE,
    CAPABILITY_SESSION_EXECUTE,
];

use crate::session::store::SessionStore;

const MAX_REQUEST_BYTES: u64 = 64 * 1024;
// Allow space for the envelope, request ID, and catalog cursor.
const MAX_RESPONSE_BYTES: u64 = (2 * history::PAGE_BYTES) as u64 + MAX_REQUEST_BYTES + 1024;
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Handle the exact child-process command before starting either frontend.
pub fn run_stdio_subcommand() -> bool {
    if !std::env::args_os().skip(1).eq(["server", "--stdio"]) {
        return false;
    }
    dotenvy::dotenv().ok();
    if let Err(error) = crate::util::logger::try_init("app_server") {
        eprintln!("morpheus: logging disabled: {error}");
    }
    if let Err(error) = run_stdio() {
        eprintln!("morpheus server: {error}");
        std::process::exit(1);
    }
    true
}

/// Serve the session history scoped to the process's startup directory.
/// Standard output is reserved for newline-delimited JSON-RPC messages.
pub fn run_stdio() -> io::Result<()> {
    serve(
        io::stdin().lock(),
        io::stdout().lock(),
        &SessionStore::new(),
    )
}

fn serve(mut input: impl BufRead, mut output: impl Write, store: &SessionStore) -> io::Result<()> {
    let mut connection = protocol::Connection::new(store);
    let mut frame = Vec::new();

    loop {
        frame.clear();
        let read = (&mut input)
            .take(MAX_REQUEST_BYTES + 1)
            .read_until(b'\n', &mut frame)?;
        if read == 0 {
            let deadline = tokio::time::Instant::now() + SHUTDOWN_TIMEOUT;
            let drained =
                crate::assembly::agent_runtime().block_on(connection.shutdown_until(deadline));
            if !drained {
                log::warn!("STDIO connection shutdown deadline elapsed with in-flight work");
            }
            return Ok(());
        }
        if read as u64 > MAX_REQUEST_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "JSON-RPC request exceeds the STDIO size limit",
            ));
        }
        if let Some(response) = connection.receive(&frame) {
            serde_json::to_writer(&mut output, &response)?;
            output.write_all(b"\n")?;
            output.flush()?;
        }
    }
}

#[cfg(test)]
mod tests;
