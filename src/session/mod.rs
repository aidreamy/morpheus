//! Session persistence: the conversation domain model, its event history,
//! the JSONL store and the rebuildable view snapshots.
//!
//! Split out of the TUI: the harness consumes these types directly, so the
//! conversation data model belongs to the library, not to an interface
//! layer.

pub mod execution;
pub mod export;
pub mod external;
pub mod history;
pub mod native_history;
pub mod reply;
pub mod rewind;
pub mod snapshots;
pub mod store;
