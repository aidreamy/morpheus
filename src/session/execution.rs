//! Durable execution choices for a conversation and its agent panes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::harness::Mode;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentTransport {
    Acp,
    Native,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PrimaryHarness {
    #[default]
    Morpheus,
    External {
        agent: String,
        transport: AgentTransport,
    },
}

pub fn primary_mode_for_harness(mode: Mode, external: bool) -> Mode {
    if external && mode == Mode::Ask {
        Mode::Build
    } else {
        mode
    }
}

pub fn next_primary_mode(mode: Mode, external: bool, manager_available: bool) -> Mode {
    match mode {
        Mode::Build if !external => Mode::Ask,
        Mode::Build | Mode::Ask => Mode::Yolo,
        Mode::Yolo if manager_available => Mode::Manager,
        Mode::Yolo | Mode::Manager => Mode::Command,
        Mode::Command => Mode::Build,
    }
}

pub fn scope_worker_label(agent: &str, label: &str, cwd: &Path, owner: Option<&str>) -> String {
    let name = morpheus_agents::palette::display_name(agent);
    let worker = label
        .strip_prefix(agent)
        .filter(|_| name.eq_ignore_ascii_case(agent))
        .map_or_else(
            || format!("{name} ({label})"),
            |suffix| format!("{name}{suffix}"),
        );
    let location = crate::agent_cwd::label(cwd);
    if let Some(owner) = owner {
        format!("{worker} (reassign from {owner}) · {location}")
    } else {
        format!("{worker} · {location}")
    }
}

/// The provider session and prompts needed to locate the native fork point.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct NativeFork {
    pub parent_session_id: String,
    pub workspace: PathBuf,
    pub kept_prompts: Vec<String>,
}

/// Pending history work for the next external turn. A native fork must be
/// confirmed before a turn can be sent, while a summary primes the next fresh
/// provider session and stays pending until that session is bound.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
pub enum PrimaryRewind {
    Fork { fork: NativeFork },
    ForkUnavailable { fork_error: String },
    Summary { summary: String },
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct ExternalRewind {
    harness: PrimaryHarness,
    #[serde(flatten)]
    rewind: PrimaryRewind,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
struct ExternalBinding {
    harness: PrimaryHarness,
    workspace: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    picks: BTreeMap<String, String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ManagerScope {
    Unassigned,
    Workers { ids: BTreeSet<String> },
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct SessionExecution {
    pub primary_harness: PrimaryHarness,
    /// Legacy sessions leave this unset and use the surface's existing mode.
    pub primary_mode: Option<Mode>,
    /// Latest headless turn, persisted before the service acknowledges it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) station_turn: Option<crate::server::protocol::TurnState>,
    /// Whether an Issues report created this session.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub issue_origin: bool,
    external_bindings: Vec<ExternalBinding>,
    /// Origin workspace of a chat projected from an independent native history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_workspace: Option<PathBuf>,
    /// Kept transcript summary for the fresh provider session opened after a
    /// revert, fork, or rollback abandoned the bound one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    external_rewind: Option<ExternalRewind>,
    /// Keys and worker IDs are durable pane instance IDs.
    pane_managers: BTreeMap<String, ManagerScope>,
    pub(crate) receipts: BTreeMap<String, CoordinationReceipt>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct CoordinationReceipt {
    pub request_id: String,
    pub owner: String,
    pub target: String,
    pub task: String,
    pub report: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<CoordinationWorkflow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<crate::harness::agent_coworkers::PeerUpdate>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct CoordinationWorkflow {
    pub id: String,
    pub parent_task: Option<String>,
    pub members: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct CoordinationLog {
    store: super::store::SessionStore,
    session_id: String,
}

impl std::fmt::Debug for CoordinationLog {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CoordinationLog")
            .field("session_id", &self.session_id)
            .finish_non_exhaustive()
    }
}

impl CoordinationLog {
    pub(crate) fn new(store: super::store::SessionStore, session_id: String) -> Self {
        Self { store, session_id }
    }

    pub(crate) fn matches(&self, session_id: &str) -> bool {
        self.session_id == session_id
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(crate) async fn record(&self, receipt: CoordinationReceipt) -> bool {
        let history = self.clone();
        tokio::task::spawn_blocking(move || {
            history
                .store
                .record_coordination(&history.session_id, receipt)
        })
        .await
        .unwrap_or(false)
    }

    pub(crate) async fn receipt(&self, id: String) -> Option<CoordinationReceipt> {
        let history = self.clone();
        tokio::task::spawn_blocking(move || {
            history
                .store
                .load_session(&history.session_id)?
                .execution
                .receipts
                .remove(&id)
        })
        .await
        .ok()
        .flatten()
    }

    pub(crate) async fn update(
        self,
        request_id: String,
        update: crate::harness::agent_coworkers::PeerUpdate,
    ) -> bool {
        tokio::task::spawn_blocking(move || {
            self.store
                .record_coordination_update(&self.session_id, &request_id, update)
        })
        .await
        .unwrap_or(false)
    }
}

impl SessionExecution {
    pub fn allows_primary_manager(&self) -> bool {
        self.pane_managers
            .values()
            .all(|scope| matches!(scope, ManagerScope::Workers { .. }))
    }

    pub fn restore_primary_mode(&mut self, fallback: Mode) -> Mode {
        let external = self.primary_harness != PrimaryHarness::Morpheus;
        let mode = primary_mode_for_harness(self.primary_mode.unwrap_or(fallback), external);
        let mode = if mode == Mode::Manager && !self.allows_primary_manager() {
            Mode::Build
        } else {
            mode
        };
        if external || self.primary_mode.is_some() {
            self.primary_mode = Some(mode);
        }
        mode
    }

    pub(crate) fn choices(&self) -> Self {
        Self {
            primary_harness: self.primary_harness.clone(),
            primary_mode: self.primary_mode,
            station_turn: self.station_turn.clone(),
            issue_origin: self.issue_origin,
            external_bindings: self.external_bindings.clone(),
            native_workspace: self.native_workspace.clone(),
            external_rewind: self.external_rewind.clone(),
            pane_managers: self.pane_managers.clone(),
            receipts: BTreeMap::new(),
        }
    }
    pub fn native_workspace(&self) -> Option<&Path> {
        self.native_workspace.as_deref()
    }

    pub(super) fn set_native_workspace(&mut self, workspace: PathBuf) {
        self.native_workspace = Some(workspace);
    }

    fn selected_binding(&self, workspace: &Path) -> Option<&ExternalBinding> {
        self.external_bindings.iter().find(|binding| {
            binding.harness == self.primary_harness && binding.workspace == workspace
        })
    }

    pub fn primary_binding(&self, workspace: &Path) -> Option<&str> {
        self.selected_binding(workspace)
            .and_then(|binding| binding.session_id.as_deref())
            .filter(|session_id| !session_id.is_empty())
    }

    /// Forget the external provider session bound for the selected harness at
    /// `workspace`, so the next turn opens a fresh context instead of resuming
    /// history the user rewound away.
    pub fn clear_primary_binding(&mut self, workspace: &Path) -> bool {
        let harness = self.primary_harness.clone();
        if !matches!(harness, PrimaryHarness::External { .. }) {
            return false;
        }
        let before = self.external_bindings.len();
        self.external_bindings
            .retain(|binding| !(binding.harness == harness && binding.workspace == workspace));
        self.external_bindings.len() != before
    }

    /// Schedule the handoff block for the next fresh external session. It
    /// remains pending until that provider session is bound. `None` or an
    /// empty summary clears any pending handoff.
    pub fn set_primary_rewind(&mut self, summary: Option<String>) {
        self.set_primary_rewind_with(
            summary
                .filter(|summary| !summary.trim().is_empty())
                .map(|summary| PrimaryRewind::Summary { summary }),
        );
    }

    pub(super) fn set_primary_rewind_with(&mut self, rewind: Option<PrimaryRewind>) {
        self.external_rewind = match (&self.primary_harness, rewind) {
            (PrimaryHarness::External { .. }, Some(rewind)) => Some(ExternalRewind {
                harness: self.primary_harness.clone(),
                rewind,
            }),
            _ => None,
        };
    }

    /// Return the pending handoff for the next turn. Keep both native forks
    /// and summary handoffs pending until their provider session is bound, so
    /// a turn that fails before opening one can be retried without losing the
    /// retained context.
    pub fn primary_rewind_for_turn(&self, harness: &PrimaryHarness) -> Option<PrimaryRewind> {
        let pending = self.external_rewind.as_ref()?;
        (&pending.harness == harness).then(|| pending.rewind.clone())
    }

    pub fn primary_config_picks(&self, workspace: &Path) -> Vec<(String, String)> {
        self.selected_binding(workspace)
            .map(|binding| {
                binding
                    .picks
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn select_primary_config(
        &mut self,
        workspace: &Path,
        option: String,
        value: String,
    ) -> bool {
        let harness = self.primary_harness.clone();
        if !matches!(harness, PrimaryHarness::External { .. }) {
            return false;
        }
        if let Some(binding) = self
            .external_bindings
            .iter_mut()
            .find(|binding| binding.harness == harness && binding.workspace == workspace)
        {
            binding.picks.insert(option, value);
            return true;
        }
        self.external_bindings.push(ExternalBinding {
            harness,
            workspace: workspace.to_path_buf(),
            session_id: None,
            picks: BTreeMap::from([(option, value)]),
        });
        true
    }

    /// Stamp the confirmed session on the harness that opened it. The current
    /// selection may already have changed by the time the turn finishes.
    pub fn bind_external(
        &mut self,
        harness: PrimaryHarness,
        workspace: PathBuf,
        session_id: String,
    ) {
        if !matches!(harness, PrimaryHarness::External { .. }) {
            return;
        }
        if self.external_rewind.as_ref().is_some_and(|pending| {
            pending.harness == harness
                && match &pending.rewind {
                    PrimaryRewind::Summary { .. } => true,
                    PrimaryRewind::Fork { fork } => fork.workspace == workspace,
                    PrimaryRewind::ForkUnavailable { .. } => false,
                }
        }) {
            self.external_rewind = None;
        }
        if let Some(binding) = self
            .external_bindings
            .iter_mut()
            .find(|binding| binding.harness == harness && binding.workspace == workspace)
        {
            binding.session_id = Some(session_id);
        } else {
            self.external_bindings.push(ExternalBinding {
                harness,
                workspace,
                session_id: Some(session_id),
                picks: BTreeMap::new(),
            });
        }
    }

    pub fn is_pane_manager(&self, pane: &str) -> bool {
        self.pane_managers.contains_key(pane)
    }

    pub fn retain_panes<'a>(&mut self, panes: impl IntoIterator<Item = &'a str>) {
        let panes: BTreeSet<_> = panes.into_iter().collect();
        let had_managers = !self.pane_managers.is_empty();
        self.pane_managers.retain(|pane, scope| {
            if let ManagerScope::Workers { ids } = scope {
                ids.retain(|id| panes.contains(id.as_str()));
            }
            panes.contains(pane.as_str())
        });
        if had_managers && self.pane_managers.is_empty() {
            self.primary_mode = Some(Mode::Manager);
        }
    }

    pub fn toggle_pane_manager(&mut self, pane: &str) {
        if self.pane_managers.remove(pane).is_some() {
            if self.pane_managers.is_empty() {
                self.primary_mode = Some(Mode::Manager);
            }
            return;
        }
        self.pane_managers.clear();
        self.pane_managers
            .insert(pane.to_owned(), ManagerScope::Unassigned);
        if self.primary_mode.is_none_or(|mode| mode == Mode::Manager) {
            self.primary_mode = Some(Mode::Build);
        }
    }

    /// Assign the selected workers to this manager in one transition.
    /// The caller resolves live recipients and confirms any reassignment.
    pub fn set_manager_workers(
        &mut self,
        pane: &str,
        workers: BTreeSet<String>,
    ) -> Result<(), &'static str> {
        if workers.is_empty() {
            return Err("Select at least one worker for this manager.");
        }
        if workers
            .iter()
            .any(|worker| worker == pane || self.is_pane_manager(worker))
        {
            return Err("A manager cannot be assigned as a worker.");
        }
        for scope in self.pane_managers.values_mut() {
            if let ManagerScope::Workers { ids } = scope {
                ids.retain(|id| !workers.contains(id) && id != pane);
            }
        }
        self.pane_managers
            .insert(pane.to_owned(), ManagerScope::Workers { ids: workers });
        Ok(())
    }

    pub fn manager_workers(&self, pane: &str) -> Option<&BTreeSet<String>> {
        match self.pane_managers.get(pane) {
            Some(ManagerScope::Workers { ids }) => Some(ids),
            _ => None,
        }
    }

    pub fn worker_owner(&self, worker: &str) -> Option<&str> {
        self.pane_managers
            .iter()
            .find_map(|(pane, scope)| match scope {
                ManagerScope::Workers { ids } if ids.contains(worker) => Some(pane.as_str()),
                _ => None,
            })
    }

    pub fn may_delegate(&self, manager: Option<&str>, worker: &str) -> bool {
        if self.is_pane_manager(worker) {
            return false;
        }
        let owner = self.worker_owner(worker);
        match manager {
            Some(pane) => match self.pane_managers.get(pane) {
                Some(ManagerScope::Workers { .. }) => owner == Some(pane),
                Some(ManagerScope::Unassigned) => {
                    self.primary_mode != Some(Mode::Manager) && owner.is_none()
                }
                None => false,
            },
            None => self.primary_mode == Some(Mode::Manager) && owner.is_none(),
        }
    }

    pub(crate) fn reset_for_fork(&mut self) {
        self.external_bindings.clear();
        self.external_rewind = None;
        self.pane_managers.clear();
        self.receipts.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_modes_follow_the_selected_harness() {
        assert_eq!(primary_mode_for_harness(Mode::Ask, true), Mode::Build);
        assert_eq!(primary_mode_for_harness(Mode::Ask, false), Mode::Ask);
        assert_eq!(next_primary_mode(Mode::Build, false, false), Mode::Ask);
        assert_eq!(next_primary_mode(Mode::Yolo, false, false), Mode::Command);
        assert_eq!(next_primary_mode(Mode::Yolo, false, true), Mode::Manager);
        for (current, next) in [
            (Mode::Build, Mode::Yolo),
            (Mode::Yolo, Mode::Manager),
            (Mode::Manager, Mode::Command),
            (Mode::Command, Mode::Build),
        ] {
            assert_eq!(next_primary_mode(current, true, true), next);
        }
    }

    #[test]
    fn primary_manager_becomes_available_once_the_exclusive_pane_has_a_scope() {
        let mut state = SessionExecution::default();
        state.toggle_pane_manager("manager");
        assert!(!state.allows_primary_manager());
        assert_eq!(
            next_primary_mode(Mode::Yolo, true, state.allows_primary_manager()),
            Mode::Command
        );
        state.primary_mode = Some(Mode::Manager);
        assert_eq!(state.restore_primary_mode(Mode::Build), Mode::Build);
        assert!(state.may_delegate(Some("manager"), "worker"));
        state
            .set_manager_workers("manager", BTreeSet::from(["worker".into()]))
            .unwrap();
        assert!(state.allows_primary_manager());
        assert_eq!(
            next_primary_mode(Mode::Yolo, true, state.allows_primary_manager()),
            Mode::Manager
        );
    }

    #[test]
    fn demoting_a_pane_restores_primary_only_when_no_other_manager_remains() {
        let mut state = SessionExecution::default();
        state.toggle_pane_manager("a");
        assert_eq!(state.primary_mode, Some(Mode::Build));
        state
            .set_manager_workers("b", BTreeSet::from(["worker".into()]))
            .unwrap();
        state.toggle_pane_manager("a");
        assert_eq!(state.primary_mode, Some(Mode::Build));
        assert!(state.is_pane_manager("b"));
        state.toggle_pane_manager("b");
        assert_eq!(state.primary_mode, Some(Mode::Manager));
        assert!(state.may_delegate(None, "worker"));
    }

    #[test]
    fn each_worker_has_one_dispatch_owner() {
        let mut state = SessionExecution {
            primary_mode: Some(Mode::Manager),
            ..Default::default()
        };
        state
            .set_manager_workers("a", BTreeSet::from(["worker".into()]))
            .unwrap();
        assert!(state.may_delegate(Some("a"), "worker"));
        assert!(!state.may_delegate(None, "worker"));
        assert!(state.may_delegate(None, "another-worker"));
        assert!(
            state
                .set_manager_workers("b", BTreeSet::from(["a".into()]))
                .is_err()
        );
        state
            .set_manager_workers("b", BTreeSet::from(["worker".into()]))
            .unwrap();
        assert!(!state.may_delegate(Some("a"), "worker"));
        assert!(state.may_delegate(Some("b"), "worker"));
        state.toggle_pane_manager("c");
        assert!(!state.is_pane_manager("b"));
        assert!(!state.may_delegate(None, "another-worker"));
        assert!(state.may_delegate(Some("c"), "worker"));
    }

    #[test]
    fn primary_bindings_are_scoped_to_backend_and_workspace() {
        let acp = PrimaryHarness::External {
            agent: "opencode".into(),
            transport: AgentTransport::Acp,
        };
        let native = PrimaryHarness::External {
            agent: "opencode".into(),
            transport: AgentTransport::Native,
        };
        let mut state = SessionExecution {
            primary_harness: acp.clone(),
            ..Default::default()
        };
        let workspace = Path::new("/workspace");
        state.bind_external(acp.clone(), workspace.into(), "acp-1".into());
        state.bind_external(native.clone(), workspace.into(), "native-1".into());
        assert_eq!(state.primary_binding(workspace), Some("acp-1"));
        assert!(state.select_primary_config(workspace, "model".into(), "example".into()));
        assert_eq!(
            state.primary_config_picks(workspace),
            vec![("model".into(), "example".into())]
        );
        state.primary_harness = native;
        assert_eq!(state.primary_binding(workspace), Some("native-1"));
        assert!(state.primary_config_picks(workspace).is_empty());
        assert_eq!(state.primary_binding(Path::new("/other")), None);
        state.primary_harness = acp;
        state.reset_for_fork();
        assert_eq!(state.primary_binding(workspace), None);
    }

    #[test]
    fn primary_config_picks_before_the_first_turn_survive_binding() {
        let acp = PrimaryHarness::External {
            agent: "opencode".into(),
            transport: AgentTransport::Acp,
        };
        let mut state = SessionExecution {
            primary_harness: acp.clone(),
            ..Default::default()
        };
        let workspace = Path::new("/workspace");
        assert!(state.select_primary_config(workspace, "model".into(), "example".into()));
        let serialized = serde_json::to_string(&state).unwrap();
        let mut state: SessionExecution = serde_json::from_str(&serialized).unwrap();
        assert_eq!(state.primary_binding(workspace), None);
        assert_eq!(
            state.primary_config_picks(workspace),
            vec![("model".into(), "example".into())]
        );
        state.bind_external(acp, workspace.into(), "acp-1".into());
        assert_eq!(state.primary_binding(workspace), Some("acp-1"));
        assert_eq!(
            state.primary_config_picks(workspace),
            vec![("model".into(), "example".into())]
        );
    }

    #[test]
    fn clearing_a_binding_and_scheduling_a_rewind_are_scoped_to_the_harness() {
        let acp = PrimaryHarness::External {
            agent: "opencode".into(),
            transport: AgentTransport::Acp,
        };
        let native = PrimaryHarness::External {
            agent: "opencode".into(),
            transport: AgentTransport::Native,
        };
        let mut state = SessionExecution {
            primary_harness: acp.clone(),
            ..Default::default()
        };
        let workspace = Path::new("/workspace");
        state.bind_external(acp.clone(), workspace.into(), "acp-1".into());
        state.bind_external(native.clone(), workspace.into(), "native-1".into());

        assert!(state.clear_primary_binding(workspace));
        assert_eq!(state.primary_binding(workspace), None);
        state.primary_harness = native.clone();
        assert_eq!(state.primary_binding(workspace), Some("native-1"));
        state.primary_harness = acp.clone();

        state.set_primary_rewind(Some("user: keep me".into()));
        assert_eq!(state.primary_rewind_for_turn(&native), None);
        assert_eq!(
            state.primary_rewind_for_turn(&acp),
            Some(PrimaryRewind::Summary {
                summary: "user: keep me".into(),
            })
        );
        assert_eq!(
            state.primary_rewind_for_turn(&acp),
            Some(PrimaryRewind::Summary {
                summary: "user: keep me".into(),
            })
        );
        state.bind_external(acp.clone(), workspace.into(), "acp-2".into());
        assert_eq!(state.primary_rewind_for_turn(&acp), None);

        state.primary_harness = native.clone();
        let rewind = PrimaryRewind::Fork {
            fork: NativeFork {
                parent_session_id: "ses_parent".into(),
                workspace: workspace.to_path_buf(),
                kept_prompts: vec!["keep me".into()],
            },
        };
        state.set_primary_rewind_with(Some(rewind.clone()));
        assert_eq!(state.primary_rewind_for_turn(&acp), None);
        assert_eq!(state.primary_rewind_for_turn(&native), Some(rewind.clone()));
        assert_eq!(state.primary_rewind_for_turn(&native), Some(rewind));
        state.bind_external(native.clone(), workspace.into(), "ses_fork".into());
        assert_eq!(state.primary_rewind_for_turn(&native), None);

        state.primary_harness = acp.clone();
        state.set_primary_rewind(Some("   ".into()));
        assert_eq!(state.primary_rewind_for_turn(&acp), None);
        state.primary_harness = PrimaryHarness::Morpheus;
        state.set_primary_rewind(Some("ignored".into()));
        assert_eq!(
            state.primary_rewind_for_turn(&PrimaryHarness::Morpheus),
            None
        );
    }
}
