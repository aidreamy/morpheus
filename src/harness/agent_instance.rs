//! A structured description of one live agent instance.
//!
//! The `/agents` split, the WhatsApp roster and any future surface all own
//! agent instances, but each of them used to hand the harness a different
//! ad-hoc shape of the same facts. [`AgentInstance`] is the neutral one:
//! what the instance is (identity, agent, role), what serves it (model,
//! provider, reasoning), the mode it runs in, where it works, and what it
//! has shown. It carries no UI state and no transport details, so a
//! consumer can build it once and render, compare or forward it without
//! knowing the surface it came from.

use std::{collections::BTreeSet, path::PathBuf};

use super::core::Mode;

/// Which loop backs an agent instance. External instances are driven
/// through their own CLI/transport; a Morpheus instance is this app's own
/// agent loop running in a pane.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentKind {
    #[default]
    External,
    Morpheus,
}

/// One agent instance as the rest of the app describes it.
///
/// Every field is optional or empty when the instance has not reported it
/// yet: an absent value means "unknown", never "none".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AgentInstance {
    /// Addressable id: the agent name, suffixed `name#k` when the surface
    /// runs several instances of the same agent.
    pub id: String,
    /// The agent CLI (or `morpheus` for this app's own agent) backing the instance.
    pub agent: String,
    pub kind: AgentKind,
    /// The model this instance is confirmed to serve.
    pub model: Option<String>,
    pub provider: Option<String>,
    pub reasoning: Option<String>,
    /// The mode the instance's turns run in, when it is known.
    pub mode: Option<Mode>,
    /// The mode the agent session advertises, if it advertises one.
    pub session_mode: Option<String>,
    /// The directory the instance works in (its worktree path when pinned).
    pub cwd: PathBuf,
    /// The worktree name the instance is pinned to, when isolated.
    pub worktree: Option<String>,
    /// A turn is running (or a replay is in flight) for this instance.
    pub busy: bool,
    /// The instance already carries a bound session.
    pub bound: bool,
    /// Commands the agent advertised for this instance.
    pub commands: Vec<String>,
    /// Capabilities the instance has already exercised.
    pub tools: BTreeSet<String>,
}

impl AgentInstance {
    /// Whether this instance runs this app's own Morpheus loop.
    #[must_use]
    pub fn is_morpheus(&self) -> bool {
        self.kind == AgentKind::Morpheus
    }
}
