//! Startup session resolution for `-c` / `--continue` and `-s` / `--session`.
//!
//! The store is per directory (`{data}/sessions/{cwd-hash}/`), so "continue"
//! means "the most recently active session of the directory morpheus was started
//! in" - the same isolation the TUI's session list has. Resolution happens
//! before the terminal is initialized, which is why the messages are plain
//! stderr lines instead of toasts.

use morpheus::server::LocalClient;

use crate::cli::LaunchOptions;

/// The session id to open on startup, if the command line asked for one.
///
/// `Ok(None)` means "start normally" (no flag, or `-c` with nothing to
/// continue - a warning is printed and a fresh session is the right place to
/// land).
/// An explicit ID is passed to the authoritative editable open. A lookup
/// error here means that the app server could not resolve `--continue`.
pub async fn resolve(options: &LaunchOptions) -> Result<Option<String>, String> {
    if let Some(id) = &options.session_id {
        return Ok(Some(id.clone()));
    }

    if !options.continue_last {
        return Ok(None);
    }

    let cwd = working_directory();
    let workspace = std::env::current_dir().map_err(|error| error.to_string())?;
    let client =
        LocalClient::for_current_executable(workspace).map_err(|error| error.to_string())?;
    let result = client.latest_session_id().await;
    if let Err(error) = client.shutdown().await {
        log::warn!("could not reap the local app server after session lookup: {error}");
    }
    match result.map_err(|error| format!("could not look up the last session in {cwd}: {error}"))? {
        Some(id) => Ok(Some(id)),
        None => {
            eprintln!(
                "morpheus: nothing to continue in {cwd} yet - starting a new session.\n  Sessions are stored per directory, so `-c` only resumes sessions started here."
            );
            Ok(None)
        }
    }
}

fn working_directory() -> String {
    std::env::current_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "?".to_string())
}
