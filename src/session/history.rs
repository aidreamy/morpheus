//! Immutable session-history events and their derived projections.
//!
//! This module deliberately contains no filesystem writes. A JSONL history is
//! replayed into [`HistoryProjection`]; the projection is disposable and the
//! ordered [`HistoryEvent`] values remain the only source of truth.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use crate::harness::context::{ContextItem, ContextManagerState, MapReduceState, SplitState};
use morpheus_tools::plan::types::TodoList;
use serde::{Deserialize, Serialize};

use crate::types::{Message, MessageRole, Part, Session};

pub(crate) const HISTORY_SCHEMA_VERSION: u32 = 1;
pub(crate) const LEGACY_HEAD_EVENT_ID: u64 = 0;

/// One immutable JSONL event. IDs are monotonically increasing within the
/// physical history file and are stable reference targets.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct HistoryEvent {
    pub schema_version: u32,
    pub event_id: u64,
    pub branch_id: String,
    pub delta: Delta,
}

impl HistoryEvent {
    pub(crate) fn new(event_id: u64, branch_id: impl Into<String>, delta: Delta) -> Self {
        Self {
            schema_version: HISTORY_SCHEMA_VERSION,
            event_id,
            branch_id: branch_id.into(),
            delta,
        }
    }
}

/// A stable selection of a reconstructable point in the event history.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct Reference {
    pub branch_id: String,
    pub event_id: u64,
    pub selection: Selection,
}

impl Reference {
    pub(crate) fn head(branch_id: impl Into<String>, event_id: u64) -> Self {
        Self {
            branch_id: branch_id.into(),
            event_id,
            selection: Selection::AtEvent,
        }
    }
}

/// Optional refinement of an event state for display message actions.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "message_id", rename_all = "snake_case")]
pub(crate) enum Selection {
    AtEvent,
    BeforeMessage(String),
    ThroughMessage(String),
    /// Frozen semantic boundary, independent of mutable display bookkeeping.
    ContextView {
        message_id: String,
        group_id: u64,
        inclusive: bool,
    },
}

/// Immutable metadata needed to begin a root history or identify a branch.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BranchMetadata {
    pub session_id: String,
    pub title: String,
    pub title_generated: bool,
    pub created_at: u64,
    pub cwd: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning: Option<String>,
}

impl BranchMetadata {
    /// The bin tolerated unused helpers via a root-level allow; keep the
    /// same tolerance here without silencing the whole library.
    #[allow(dead_code)]
    pub(crate) fn from_session(session: &Session, cwd: String) -> Self {
        Self {
            session_id: session.id.clone(),
            title: session.title.clone(),
            title_generated: session.title_generated,
            created_at: session.created_at,
            cwd,
            provider: session.provider.clone(),
            model: session.model.clone(),
            reasoning: session.reasoning.clone(),
        }
    }
}

/// A session state transition. Every variant is applied only during replay;
/// none of them mutates an earlier event.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Delta {
    Genesis {
        metadata: BranchMetadata,
    },
    Metadata {
        change: MetadataDelta,
    },
    Message {
        change: MessageDelta,
    },
    Context {
        change: ContextDelta,
    },
    /// A named reference marker. It carries no projected state and is always
    /// optional/rebuildable metadata rather than an authoritative snapshot.
    Snapshot {
        name: String,
        target: Reference,
    },
    Revert {
        target: Reference,
        undo_label: String,
        /// One-line preview of the prompt that triggered the revert. Purely a
        /// display aid for the `/undo` box; older files deserialize without it.
        #[serde(default)]
        prompt_preview: String,
    },
    Rollback {
        target: Reference,
        undo_label: String,
    },
    Fork {
        parent: Reference,
        metadata: BranchMetadata,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<std::path::PathBuf>,
    },
    Tombstone,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "field", rename_all = "snake_case")]
pub(crate) enum MetadataDelta {
    Title {
        title: String,
        title_generated: bool,
    },
    Model {
        provider: Option<String>,
        model: Option<String>,
        reasoning: Option<String>,
    },
    Execution {
        state: super::execution::SessionExecution,
    },
    CoordinationReceipt {
        receipt: super::execution::CoordinationReceipt,
    },
    CoordinationUpdate {
        request_id: String,
        update: crate::harness::agent_coworkers::PeerUpdate,
    },
    /// The `/agents` split-pane mode left on this session: `Some` carries
    /// the chosen pane set (morpheus only when the user marked it) so reopening
    /// the session restores the mode with the same panes - and, for panes
    /// that already ran, the SAME agent sessions (`AgentPaneRef` is
    /// serialized untagged: a bare name is byte-identical with the
    /// pre-binding deltas, so old histories replay as fresh `Name` panes).
    /// `None` records the mode being closed. `mode_open` distinguishes the
    /// split SCREEN being left open (`true`) from a PARKED set (`false`,
    /// pane list retained but the mode left the screen) - persisted only
    /// with newer deltas; older payloads default to `false`, so a session
    /// an old build left open reopens parked (one `/agents` re-attaches).
    /// UI-only bookkeeping - never model-facing data.
    Agents {
        panes: Option<Vec<crate::types::AgentPaneRef>>,
        #[serde(default)]
        mode_open: bool,
        /// The LIFO stack of panes the user HID (Ctrl+D) but did not
        /// delete - carried alongside the visible `panes` so a Ctrl+Z
        /// restores the most recently hidden pane. Older payloads default
        /// to empty (nothing was ever hidden). UI-only bookkeeping - never
        /// model-facing data.
        #[serde(default)]
        hidden: Vec<crate::types::HiddenPane>,
        /// The MAIN agent's worktree binding (`/worktree` with no split
        /// open). Carried on the same delta as the pane set because it is
        /// the same kind of fact - where an agent works - and it saves a
        /// second delta shape. Older payloads default to `None` (the main
        /// agent worked in the session's startup cwd), so old histories
        /// replay unchanged. UI-only bookkeeping - never model-facing data.
        #[serde(default)]
        main_worktree: Option<crate::git::worktree::PaneWorktree>,
    },
    /// The durable input history (see `Session::input_history`) REPLACED
    /// wholesale: a fork inheriting the parent's list, or a reconciliation
    /// after a load. UI-only bookkeeping - never model-facing data.
    InputHistory { entries: Vec<String> },
    /// The durable input history EXTENDED with the user's newest inputs, in
    /// send order - the normal case, so the history file grows by one short
    /// delta per prompt instead of a full copy of the list. Replayed by
    /// appending; older payloads never carry it (no history existed).
    /// UI-only bookkeeping - never model-facing data.
    InputHistoryAppend { entries: Vec<String> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
pub(crate) enum MessageDelta {
    Upsert {
        message: Message,
        #[serde(default)]
        context_item_ids: Vec<u64>,
    },
    Remove {
        message_id: String,
    },
}

/// Degrades a persisted plan to `None` when its shape is no longer
/// compatible (e.g. sessions recorded before the flat-list TODO contract).
fn deserialize_todo_lossy<'de, D>(de: D) -> Result<Option<TodoList>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value: Option<serde_json::Value> = serde::Deserialize::deserialize(de)?;
    Ok(value.and_then(|v| serde_json::from_value(v).ok()))
}

/// Fine-grained persisted transitions for the context-manager projection.
///
/// The `todo` fields use a lossy deserializer: a session recorded by an
/// older binary with an incompatible plan shape degrades to `None` (plan
/// dropped) instead of failing the whole delta replay.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "field", rename_all = "snake_case")]
pub(crate) enum ContextDelta {
    /// Only a context save can bind a message to its semantic group.
    MessageBoundary {
        message_id: String,
        boundary: ContextBoundary,
    },
    Initialize {
        next_id: u64,
        max_tokens: usize,
        overflow_model: Option<String>,
        split: Option<SplitState>,
        #[serde(default)]
        map_reduce: Box<Option<MapReduceState>>,
        visible_from: Option<u64>,
        hidden: HashSet<u64>,
        #[serde(default)]
        masked: HashSet<u64>,
        #[serde(default, deserialize_with = "deserialize_todo_lossy")]
        todo: Option<TodoList>,
        /// Last context item recorded with this plan (zero precedes all items).
        /// Absent in older histories, which have no historical plan binding.
        #[serde(default)]
        todo_after_item_id: Option<u64>,
        /// The effective tool set first recorded by the harness. Absent in
        /// older histories (no tool-set drift tracking).
        #[serde(default)]
        last_tool_set: Option<Vec<String>>,
    },
    /// The effective tool set the model was offered changed between turns
    /// (mode switch, disabled-tool change, or MCP server drift).
    LastToolSet {
        value: Option<Vec<String>>,
    },
    ItemUpsert {
        item: ContextItem,
    },
    ItemRemove {
        item_id: u64,
    },
    NextId {
        value: u64,
    },
    MaxTokens {
        value: usize,
    },
    OverflowModel {
        value: Option<String>,
    },
    Split {
        value: Option<SplitState>,
    },
    MapReduce {
        value: Box<Option<MapReduceState>>,
    },
    /// One accepted map summary appended incrementally. Replayed onto the
    /// current staging; ignored when the structure no longer matches (the
    /// next whole-state delta corrects the projection).
    MapSegmentAccepted {
        ordinal: usize,
        summary: String,
    },
    /// Exact bytes appended to a split buffer, with the fields that changed
    /// alongside. Replayed without re-serializing the whole buffer.
    SplitBufferAppend {
        appended: String,
        cursor: Option<u64>,
        continuity: String,
        buffer_tokens: usize,
    },
    Todo {
        #[serde(default, deserialize_with = "deserialize_todo_lossy")]
        value: Option<TodoList>,
        #[serde(default)]
        after_item_id: Option<u64>,
    },
    VisibleFrom {
        value: Option<u64>,
    },
    Hidden {
        item_ids: Vec<u64>,
        hidden: bool,
    },
    Masked {
        item_ids: Vec<u64>,
        masked: bool,
    },
}

/// Current state of one logical branch, derived by replay.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct BranchProjection {
    pub session: Session,
    pub cwd: String,
    pub context: Option<ContextManagerState>,
    pub head_event_id: u64,
    pub deleted: bool,
    /// Derived (context item boundary, plan event ID) references, not plan copies.
    todo_points: Vec<(u64, u64)>,
    #[serde(default)]
    pub(crate) message_boundaries: HashMap<String, ContextBoundary>,
    #[serde(skip)]
    message_positions: HashMap<String, usize>,
    #[serde(skip)]
    item_positions: HashMap<u64, usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ContextBoundary {
    pub first_group: u64,
    pub last_group: u64,
}

impl BranchProjection {
    fn from_metadata(metadata: BranchMetadata, head_event_id: u64) -> Self {
        Self {
            session: Session {
                id: metadata.session_id,
                title: metadata.title,
                messages: Vec::new(),
                created_at: metadata.created_at,
                title_generated: metadata.title_generated,
                provider: metadata.provider,
                model: metadata.model,
                reasoning: metadata.reasoning,
                agents_panes: None,
                agents_mode_open: false,
                agents_hidden: Vec::new(),
                input_history: Vec::new(),
                ctx_ids: HashMap::new(),
                main_agent_worktree: None,
                execution: Default::default(),
            },
            cwd: metadata.cwd,
            context: None,
            head_event_id,
            deleted: false,
            todo_points: Vec::new(),
            message_boundaries: HashMap::new(),
            message_positions: HashMap::new(),
            item_positions: HashMap::new(),
        }
    }

    fn apply_selection(&mut self, selection: &Selection) -> Result<(), ReplayError> {
        if let Selection::ContextView {
            message_id,
            group_id,
            inclusive,
        } = selection
        {
            return self.select_context_view(message_id, *group_id, *inclusive);
        }
        let (message_id, keep_through) = match selection {
            Selection::AtEvent => return Ok(()),
            Selection::BeforeMessage(message_id) => (message_id, false),
            Selection::ThroughMessage(message_id) => (message_id, true),
            Selection::ContextView { .. } => unreachable!(),
        };
        let Some(index) = self
            .session
            .messages
            .iter()
            .position(|message| message.id == *message_id)
        else {
            return Err(ReplayError::MissingMessage(message_id.clone()));
        };

        let split = index + usize::from(keep_through);
        let kept_ids: HashSet<u64> = self.session.messages[..split]
            .iter()
            .flat_map(|message| {
                self.session
                    .ctx_ids
                    .get(&message.id)
                    .into_iter()
                    .flatten()
                    .copied()
            })
            .collect();
        let removed_ids: HashSet<u64> = self.session.messages[split..]
            .iter()
            .flat_map(|message| {
                self.session
                    .ctx_ids
                    .get(&message.id)
                    .into_iter()
                    .flatten()
                    .copied()
            })
            .collect();
        let last_kept_item = kept_ids.iter().copied().max().unwrap_or(0);
        self.todo_points
            .retain(|(after_item_id, _)| *after_item_id <= last_kept_item);
        self.session.messages.truncate(split);
        let retained_messages: HashSet<&str> = self
            .session
            .messages
            .iter()
            .map(|message| message.id.as_str())
            .collect();
        self.session
            .ctx_ids
            .retain(|message_id, _| retained_messages.contains(message_id.as_str()));
        // Selection materializes a new disposable view; positional indexes
        // from the source branch are no longer valid after truncation.
        self.message_positions.clear();
        self.item_positions.clear();

        if let Some(context) = self.context.as_mut() {
            if keep_through {
                context.items.retain(|item| kept_ids.contains(&item.id()));
            } else {
                context
                    .items
                    .retain(|item| !removed_ids.contains(&item.id()));
            }
            repair_context_visibility(context);
        }
        Ok(())
    }

    /// Resolve before appending the action, while the source view is intact.
    /// Missing historical identity is an error, never a positional guess.
    pub(crate) fn context_selection(
        &self,
        message_id: &str,
        inclusive: bool,
    ) -> Result<Selection, ReplayError> {
        if self.context.is_none() {
            return Ok(if inclusive {
                Selection::ThroughMessage(message_id.into())
            } else {
                Selection::BeforeMessage(message_id.into())
            });
        }
        let boundary = self
            .message_boundaries
            .get(message_id)
            .copied()
            .ok_or_else(|| ReplayError::MissingContextBoundary(message_id.into()))?;
        let group_id = if inclusive {
            boundary.last_group
        } else {
            boundary.first_group
        };
        if self.context.as_ref().is_some_and(|context| {
            !context_groups(&context.items)
                .values()
                .any(|id| *id == group_id)
        }) {
            return Err(ReplayError::MissingContextBoundary(message_id.into()));
        }
        Ok(Selection::ContextView {
            message_id: message_id.into(),
            group_id,
            inclusive,
        })
    }

    /// Catches a positional index that drifted from its collection (a
    /// mutation that forgot to invalidate). Debug builds only; the indexes
    /// are lazily rebuilt when empty, so an empty index is always valid.
    fn debug_assert_positional_indexes(&self) {
        debug_assert!(
            self.message_positions.is_empty()
                || (self.message_positions.len() == self.session.messages.len()
                    && self.message_positions.iter().all(|(id, i)| self
                        .session
                        .messages
                        .get(*i)
                        .is_some_and(|m| &m.id == id))),
            "message_positions out of sync with session.messages"
        );
        debug_assert!(
            self.item_positions.is_empty()
                || self
                    .context
                    .as_ref()
                    .is_none_or(|c| self.item_positions.len() == c.items.len()
                        && self
                            .item_positions
                            .iter()
                            .all(|(id, i)| c.items.get(*i).is_some_and(|item| &item.id() == id))),
            "item_positions out of sync with context items"
        );
    }

    fn select_context_view(
        &mut self,
        message_id: &str,
        group_id: u64,
        inclusive: bool,
    ) -> Result<(), ReplayError> {
        let index = self
            .session
            .messages
            .iter()
            .position(|m| m.id == message_id)
            .ok_or_else(|| ReplayError::MissingMessage(message_id.into()))?;
        let keep = |id: u64| id < group_id || inclusive && id == group_id;
        if let Some(context) = self.context.as_mut() {
            let groups = context_groups(&context.items);
            if !groups.values().any(|id| *id == group_id) {
                return Err(ReplayError::MissingContextBoundary(message_id.into()));
            }
            // Materialize a disposable view; archived items are never edited.
            // A result belongs to its call even when it occurs after the cut.
            context.items.retain(|item| keep(groups[&item.id()]));
            let live: HashSet<u64> = context.items.iter().map(ContextItem::id).collect();
            self.todo_points
                .retain(|(id, _)| *id == 0 || live.contains(id));
            // A split buffer can contain the excluded future. Its source view
            // remains available for rollback, but this prefix must rebuild it.
            context.split = None;
            if context
                .map_reduce
                .as_ref()
                .is_some_and(|s| s.source_item_ids.iter().any(|id| !live.contains(id)))
            {
                context.map_reduce = None;
            }
            repair_context_visibility(context);
        }
        self.session
            .messages
            .truncate(index + usize::from(inclusive));
        let messages: HashSet<&str> = self
            .session
            .messages
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        self.session
            .ctx_ids
            .retain(|id, _| messages.contains(id.as_str()));
        self.message_boundaries
            .retain(|id, _| messages.contains(id.as_str()));
        self.message_positions.clear();
        self.item_positions.clear();
        Ok(())
    }
}

/// Semantic ownership comes from native call IDs, not display positions.
pub(crate) fn context_groups(items: &VecDeque<ContextItem>) -> HashMap<u64, u64> {
    let calls: HashMap<&str, u64> = items
        .iter()
        .filter_map(|item| match item {
            ContextItem::ToolCall { id, call_id, .. } => Some((call_id.as_str(), *id)),
            _ => None,
        })
        .collect();
    items
        .iter()
        .map(|item| {
            let group = match item {
                ContextItem::ToolResult { call_id, .. } => {
                    calls.get(call_id.as_str()).copied().unwrap_or(item.id())
                }
                _ => item.id(),
            };
            (item.id(), group)
        })
        .collect()
}

/// All live branch heads plus the event-point states needed to resolve future
/// references. Both maps are derived and may be discarded at any time.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct HistoryProjection {
    pub branches: HashMap<String, Arc<BranchProjection>>,
    #[serde(with = "reference_states")]
    event_states: HashMap<(String, u64), Arc<BranchProjection>>,
    #[serde(skip)]
    reference_targets: HashSet<(String, u64)>,
    /// One derived value per plan event, shared by all branch references.
    todo_values: HashMap<u64, Option<TodoList>>,
    pub snapshots: Vec<(String, String, Reference)>,
    pub reverts: Vec<RevertRecord>,
    pub last_event_id: u64,
    /// Count of events skipped for having a non-monotonic id (stale-writer
    /// collisions). Per-id first-writer-wins is the finest sound granularity:
    /// the log records no save boundaries, so when the first writer's block
    /// was shorter, the stale writer's trailing deltas merge deterministically
    /// (pinned by `unequal_collision_blocks_merge_deterministically`).
    pub skipped_non_monotonic: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct RevertRecord {
    pub branch_id: String,
    pub undo_label: String,
    /// One-line preview of the prompt that triggered the revert, shown in the
    /// `/undo` box so the user can tell the branches apart at a glance.
    /// Defaulted so cached view-commit projections written before the field
    /// existed still deserialize.
    #[serde(default)]
    pub prompt_preview: String,
    pub previous: Reference,
}

// JSON object keys cannot be tuples; snapshots encode reference roots as a
// sequence while keeping the in-memory lookup O(1).
mod reference_states {
    use super::*;
    type StoredStates = HashMap<(String, u64), Arc<BranchProjection>>;
    pub fn serialize<S: serde::Serializer>(
        value: &StoredStates,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.iter().collect::<Vec<_>>().serialize(serializer)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<StoredStates, D::Error> {
        Ok(
            Vec::<((String, u64), Arc<BranchProjection>)>::deserialize(deserializer)?
                .into_iter()
                .collect(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ReplayError {
    UnsupportedVersion(u32),
    NonMonotonicEvent { previous: u64, next: u64 },
    DuplicateBranch(String),
    MissingBranch(String),
    MissingReference(Reference),
    MissingMessage(String),
    MissingContextBoundary(String),
    CrossBranchReference { branch: String, target: String },
    InvalidGenesisBranch { envelope: String, metadata: String },
}

impl HistoryProjection {
    pub(crate) fn replay(
        legacy: Option<BranchProjection>,
        events: &[HistoryEvent],
    ) -> Result<Self, ReplayError> {
        let mut projection = Self {
            reference_targets: events
                .iter()
                .filter_map(|event| match &event.delta {
                    Delta::Snapshot { target, .. }
                    | Delta::Revert { target, .. }
                    | Delta::Rollback { target, .. } => Some(target),
                    Delta::Fork { parent, .. } => Some(parent),
                    _ => None,
                })
                .map(|reference| (reference.branch_id.clone(), reference.event_id))
                .collect(),
            ..Self::default()
        };
        if let Some(mut branch) = legacy {
            branch.head_event_id = LEGACY_HEAD_EVENT_ID;
            let branch_id = branch.session.id.clone();
            let branch = Arc::new(branch);
            if projection
                .reference_targets
                .contains(&(branch_id.clone(), LEGACY_HEAD_EVENT_ID))
            {
                projection
                    .event_states
                    .insert((branch_id.clone(), LEGACY_HEAD_EVENT_ID), branch.clone());
            }
            projection.branches.insert(branch_id, branch);
        }

        for event in events {
            match projection.apply_event(event) {
                Ok(()) => {}
                Err(ReplayError::NonMonotonicEvent { previous, next }) => {
                    // A stale concurrent writer once produced colliding event
                    // ids (two processes appending the same next id). The
                    // store lock prevents new collisions, but files damaged
                    // before it existed must still load: the first writer's
                    // event wins, the duplicate is skipped, and every byte
                    // stays on disk. Skipping keeps replay deterministic.
                    log::warn!("session history skips non-monotonic event {next} after {previous}");
                    projection.skipped_non_monotonic += 1;
                }
                Err(error) => return Err(error),
            }
        }
        if projection.skipped_non_monotonic > 0 {
            // The log records no save boundaries, so per-id first-writer-wins
            // is the finest sound healing granularity: when the first
            // writer's block was SHORTER than the stale writer's, the stale
            // writer's trailing deltas merge deterministically on top of the
            // first writer's state. Make that outcome visible, not silent.
            log::warn!(
                "session history healed {} stale-writer duplicate event(s); a shorter first-writer block lets the stale writer's trailing deltas merge (no save boundaries exist in the log)",
                projection.skipped_non_monotonic
            );
        }
        for branch in projection.branches.values_mut() {
            if let Some(context) = Arc::make_mut(branch).context.as_mut() {
                repair_context_visibility(context);
            }
        }
        for branch in projection.branches.values() {
            branch.debug_assert_positional_indexes();
        }
        Ok(projection)
    }

    /// Extend a cached/snapshotted projection. References to current roots are
    /// captured before mutation. A reference to an unavailable older root asks
    /// the store to fall back to a full replay; it is never approximated.
    pub(crate) fn extend(&mut self, events: &[HistoryEvent]) -> Result<(), ReplayError> {
        for event in events {
            let target = match &event.delta {
                Delta::Snapshot { target, .. }
                | Delta::Revert { target, .. }
                | Delta::Rollback { target, .. } => Some(target),
                Delta::Fork { parent, .. } => Some(parent),
                _ => None,
            };
            if let Some(target) = target {
                self.reference_targets
                    .insert((target.branch_id.clone(), target.event_id));
                if let Some(branch) = self.branches.get(&target.branch_id)
                    && branch.head_event_id == target.event_id
                {
                    self.event_states
                        .insert((target.branch_id.clone(), target.event_id), branch.clone());
                }
            }
        }
        for event in events {
            match self.apply_event(event) {
                Err(ReplayError::NonMonotonicEvent { .. }) => self.skipped_non_monotonic += 1,
                result => result?,
            }
        }
        let touched: HashSet<&str> = events
            .iter()
            .map(|event| event.branch_id.as_str())
            .collect();
        for id in touched {
            if let Some(branch) = self.branches.get_mut(id)
                && let Some(context) = Arc::make_mut(branch).context.as_mut()
            {
                repair_context_visibility(context);
            }
        }
        for branch in self.branches.values() {
            branch.debug_assert_positional_indexes();
        }
        Ok(())
    }

    fn apply_event(&mut self, event: &HistoryEvent) -> Result<(), ReplayError> {
        if event.schema_version != HISTORY_SCHEMA_VERSION {
            return Err(ReplayError::UnsupportedVersion(event.schema_version));
        }
        if event.event_id <= self.last_event_id && event.event_id != LEGACY_HEAD_EVENT_ID {
            return Err(ReplayError::NonMonotonicEvent {
                previous: self.last_event_id,
                next: event.event_id,
            });
        }

        let mut state = match &event.delta {
            Delta::Genesis { metadata } => {
                if event.branch_id != metadata.session_id {
                    return Err(ReplayError::InvalidGenesisBranch {
                        envelope: event.branch_id.clone(),
                        metadata: metadata.session_id.clone(),
                    });
                }
                if self.branches.contains_key(&event.branch_id) {
                    return Err(ReplayError::DuplicateBranch(event.branch_id.clone()));
                }
                BranchProjection::from_metadata(metadata.clone(), event.event_id)
            }
            Delta::Fork {
                parent,
                metadata,
                workspace,
            } => {
                if self.branches.contains_key(&event.branch_id) {
                    return Err(ReplayError::DuplicateBranch(event.branch_id.clone()));
                }
                let mut branch = self.resolve(parent)?;
                branch.session.id = metadata.session_id.clone();
                branch.session.title = metadata.title.clone();
                branch.session.title_generated = metadata.title_generated;
                branch.session.created_at = metadata.created_at;
                branch.session.provider = metadata.provider.clone();
                branch.session.model = metadata.model.clone();
                branch.session.reasoning = metadata.reasoning.clone();
                let fork = workspace.as_deref().and_then(|workspace| {
                    super::rewind::native_fork_for(&branch.session, workspace)
                });
                branch.session.execution.reset_for_fork();
                if branch.session.execution.primary_harness
                    != super::execution::PrimaryHarness::Morpheus
                {
                    let summary = super::rewind::conversation_summary(&branch.session.messages);
                    branch.session.execution.set_primary_rewind_with(Some(
                        super::execution::PrimaryRewind { summary, fork },
                    ));
                }
                branch.session.agents_panes = None;
                branch.session.agents_mode_open = false;
                branch.session.agents_hidden.clear();
                branch.cwd = metadata.cwd.clone();
                branch.deleted = false;
                branch
            }
            Delta::Revert {
                target,
                undo_label,
                prompt_preview,
            } => {
                if target.branch_id != event.branch_id {
                    return Err(ReplayError::CrossBranchReference {
                        branch: event.branch_id.clone(),
                        target: target.branch_id.clone(),
                    });
                }
                let previous = Reference::head(
                    event.branch_id.clone(),
                    self.branches
                        .get(&event.branch_id)
                        .ok_or_else(|| ReplayError::MissingBranch(event.branch_id.clone()))?
                        .head_event_id,
                );
                let previous_state = self.branches[&event.branch_id].clone();
                self.event_states
                    .insert((event.branch_id.clone(), previous.event_id), previous_state);
                self.reverts.push(RevertRecord {
                    branch_id: event.branch_id.clone(),
                    undo_label: undo_label.clone(),
                    prompt_preview: prompt_preview.clone(),
                    previous,
                });
                let mut reverted = self.resolve(target)?;
                reverted.session.execution =
                    self.branches[&event.branch_id].session.execution.clone();
                reverted
            }
            Delta::Rollback { target, .. } => {
                if target.branch_id != event.branch_id {
                    return Err(ReplayError::CrossBranchReference {
                        branch: event.branch_id.clone(),
                        target: target.branch_id.clone(),
                    });
                }
                let mut restored = self.resolve(target)?;
                restored.session.execution = self
                    .branches
                    .get(&event.branch_id)
                    .ok_or_else(|| ReplayError::MissingBranch(event.branch_id.clone()))?
                    .session
                    .execution
                    .clone();
                restored
            }
            _ => self
                .branches
                .remove(&event.branch_id)
                .map(Arc::unwrap_or_clone)
                .ok_or_else(|| ReplayError::MissingBranch(event.branch_id.clone()))?,
        };

        match &event.delta {
            Delta::Genesis { .. }
            | Delta::Fork { .. }
            | Delta::Revert { .. }
            | Delta::Rollback { .. } => {}
            Delta::Metadata { change } => apply_metadata(&mut state, change),
            Delta::Message { change } => apply_message(&mut state, change),
            Delta::Context { change } => {
                let plan = match change {
                    ContextDelta::Initialize {
                        todo,
                        todo_after_item_id,
                        ..
                    } => {
                        state.todo_points.clear();
                        Some((todo, todo_after_item_id))
                    }
                    ContextDelta::Todo {
                        value,
                        after_item_id,
                    } => Some((value, after_item_id)),
                    _ => None,
                };
                if let Some((value, Some(after_item_id))) = plan {
                    self.todo_values.insert(event.event_id, value.clone());
                    state.todo_points.push((*after_item_id, event.event_id));
                }
                apply_context(&mut state, change);
            }
            Delta::Snapshot { name, target } => {
                self.snapshots
                    .push((event.branch_id.clone(), name.clone(), target.clone()))
            }
            Delta::Tombstone => state.deleted = true,
        }
        state.head_event_id = event.event_id;
        self.last_event_id = event.event_id;
        let state = Arc::new(state);
        if self
            .reference_targets
            .contains(&(event.branch_id.clone(), event.event_id))
        {
            self.event_states
                .insert((event.branch_id.clone(), event.event_id), state.clone());
        }
        self.branches.insert(event.branch_id.clone(), state);
        Ok(())
    }

    pub(crate) fn resolve(&self, reference: &Reference) -> Result<BranchProjection, ReplayError> {
        let mut state = self
            .event_states
            .get(&(reference.branch_id.clone(), reference.event_id))
            .or_else(|| {
                self.branches
                    .get(&reference.branch_id)
                    .filter(|s| s.head_event_id == reference.event_id)
            })
            .map(|state| state.as_ref().clone())
            .ok_or_else(|| ReplayError::MissingReference(reference.clone()))?;
        if let Some(context) = state.context.as_mut() {
            repair_context_visibility(context);
        }
        state.apply_selection(&reference.selection)?;
        if !matches!(reference.selection, Selection::AtEvent)
            && let Some(context) = state.context.as_mut()
        {
            context.todo = state
                .todo_points
                .last()
                .and_then(|(_, event_id)| self.todo_values.get(event_id))
                .cloned()
                .flatten();
        }
        Ok(state)
    }
}

fn apply_metadata(state: &mut BranchProjection, change: &MetadataDelta) {
    match change {
        MetadataDelta::Title {
            title,
            title_generated,
        } => {
            state.session.title = title.clone();
            state.session.title_generated = *title_generated;
        }
        MetadataDelta::Model {
            provider,
            model,
            reasoning,
        } => {
            state.session.provider = provider.clone();
            state.session.model = model.clone();
            state.session.reasoning = reasoning.clone();
        }
        MetadataDelta::Agents {
            panes,
            mode_open,
            hidden,
            main_worktree,
        } => {
            state.session.agents_panes = panes.clone();
            state.session.agents_mode_open = *mode_open;
            state.session.agents_hidden = hidden.clone();
            state.session.main_agent_worktree = main_worktree.clone();
        }
        MetadataDelta::Execution { state: execution } => {
            let receipts = std::mem::take(&mut state.session.execution.receipts);
            state.session.execution = execution.clone();
            state.session.execution.receipts = receipts;
        }
        MetadataDelta::CoordinationReceipt { receipt } => {
            let stored = state
                .session
                .execution
                .receipts
                .entry(receipt.request_id.clone())
                .or_insert_with(|| receipt.clone());
            if let Some(report) = &receipt.report {
                stored.report = Some(report.clone());
            }
        }
        MetadataDelta::CoordinationUpdate { request_id, update } => {
            if let Some(receipt) = state.session.execution.receipts.get_mut(request_id)
                && !receipt.updates.contains(update)
            {
                receipt.updates.push(update.clone());
            }
        }
        MetadataDelta::InputHistory { entries } => {
            state.session.input_history = entries.clone();
        }
        MetadataDelta::InputHistoryAppend { entries } => {
            state.session.input_history.extend(entries.iter().cloned());
        }
    }
}

fn apply_message(state: &mut BranchProjection, change: &MessageDelta) {
    match change {
        MessageDelta::Upsert {
            message,
            context_item_ids,
        } => {
            // Import explicit associations from older logs once. A later
            // display-only save with [] cannot erase the durable boundary.
            if let (Some(first_group), Some(last_group)) =
                (context_item_ids.iter().min(), context_item_ids.iter().max())
            {
                state
                    .message_boundaries
                    .entry(message.id.clone())
                    .or_insert(ContextBoundary {
                        first_group: *first_group,
                        last_group: *last_group,
                    });
            }
            if state.message_positions.len() != state.session.messages.len() {
                state.message_positions = state
                    .session
                    .messages
                    .iter()
                    .enumerate()
                    .map(|(i, m)| (m.id.clone(), i))
                    .collect();
            }
            match state.message_positions.get(&message.id).copied() {
                Some(index) => state.session.messages[index] = message.clone(),
                None => {
                    state
                        .message_positions
                        .insert(message.id.clone(), state.session.messages.len());
                    state.session.messages.push(message.clone());
                }
            }
            if context_item_ids.is_empty() {
                state.session.ctx_ids.remove(&message.id);
            } else {
                state
                    .session
                    .ctx_ids
                    .insert(message.id.clone(), context_item_ids.clone());
            }
        }
        MessageDelta::Remove { message_id } => {
            state
                .session
                .messages
                .retain(|message| message.id != *message_id);
            state.session.ctx_ids.remove(message_id);
            state.message_boundaries.remove(message_id);
            state.message_positions.clear();
        }
    }
}

fn context_or_default(state: &mut BranchProjection) -> &mut ContextManagerState {
    state
        .context
        .get_or_insert_with(ContextManagerState::default)
}

fn apply_context(state: &mut BranchProjection, change: &ContextDelta) {
    match change {
        ContextDelta::MessageBoundary {
            message_id,
            boundary,
        } => {
            state
                .message_boundaries
                .insert(message_id.clone(), *boundary);
        }
        ContextDelta::Initialize {
            next_id,
            max_tokens,
            overflow_model,
            split,
            map_reduce,
            visible_from,
            hidden,
            masked,
            todo,
            last_tool_set,
            ..
        } => {
            state.item_positions.clear();
            state.context = Some(ContextManagerState {
                items: VecDeque::new(),
                next_id: *next_id,
                max_tokens: *max_tokens,
                overflow_model: overflow_model.clone(),
                split: split.clone(),
                map_reduce: map_reduce.as_ref().clone(),
                visible_from: *visible_from,
                hidden: hidden.clone(),
                masked: masked.clone(),
                todo: todo.clone(),
                last_tool_set: last_tool_set.clone(),
            });
        }
        ContextDelta::LastToolSet { value } => {
            context_or_default(state).last_tool_set = value.clone();
        }
        ContextDelta::ItemUpsert { item } => {
            let context = state
                .context
                .get_or_insert_with(ContextManagerState::default);
            if state.item_positions.len() != context.items.len() {
                state.item_positions = context
                    .items
                    .iter()
                    .enumerate()
                    .map(|(i, item)| (item.id(), i))
                    .collect();
            }
            match state.item_positions.get(&item.id()).copied() {
                Some(index) => context.items[index] = item.clone(),
                None => {
                    state.item_positions.insert(item.id(), context.items.len());
                    context.items.push_back(item.clone());
                }
            }
        }
        ContextDelta::ItemRemove { item_id } => {
            state.item_positions.clear();
            let context = context_or_default(state);
            context.items.retain(|item| item.id() != *item_id);
            repair_context_visibility(context);
        }
        ContextDelta::NextId { value } => context_or_default(state).next_id = *value,
        ContextDelta::Todo { value, .. } => context_or_default(state).todo = value.clone(),
        ContextDelta::MaxTokens { value } => context_or_default(state).max_tokens = *value,
        ContextDelta::OverflowModel { value } => {
            context_or_default(state).overflow_model = value.clone();
        }
        ContextDelta::Split { value } => context_or_default(state).split = value.clone(),
        ContextDelta::MapReduce { value } => {
            context_or_default(state).map_reduce = value.as_ref().clone();
        }
        ContextDelta::MapSegmentAccepted { ordinal, summary } => {
            if let Some(segment) = context_or_default(state)
                .map_reduce
                .as_mut()
                .and_then(|staging| staging.segments.iter_mut().find(|s| s.ordinal == *ordinal))
                && segment.summary.is_none()
            {
                segment.summary = Some(summary.clone());
            }
        }
        ContextDelta::SplitBufferAppend {
            appended,
            cursor,
            continuity,
            buffer_tokens,
        } => {
            if let Some(split) = context_or_default(state).split.as_mut() {
                split.buffer.push_str(appended);
                split.cursor = *cursor;
                split.continuity = continuity.clone();
                split.buffer_tokens = *buffer_tokens;
            }
        }
        ContextDelta::VisibleFrom { value } => context_or_default(state).visible_from = *value,
        ContextDelta::Hidden { item_ids, hidden } => {
            let context = context_or_default(state);
            for id in item_ids {
                if *hidden {
                    context.hidden.insert(*id);
                } else {
                    context.hidden.remove(id);
                }
            }
        }
        ContextDelta::Masked { item_ids, masked } => {
            let context = context_or_default(state);
            for id in item_ids {
                if *masked {
                    context.masked.insert(*id);
                } else {
                    context.masked.remove(id);
                }
            }
        }
    }
}

fn repair_context_visibility(context: &mut ContextManagerState) {
    if let Some(boundary) = context.visible_from
        && !context.items.iter().any(|item| item.id() == boundary)
    {
        context.visible_from = None;
    }
    let live: HashSet<u64> = context.items.iter().map(ContextItem::id).collect();
    if context
        .map_reduce
        .as_ref()
        .is_some_and(|state| state.source_item_ids.iter().any(|id| !live.contains(id)))
    {
        context.map_reduce = None;
    }
    let live_results: HashSet<u64> = context
        .items
        .iter()
        .filter_map(|item| match item {
            ContextItem::ToolResult { id, .. } => Some(*id),
            _ => None,
        })
        .collect();
    context.hidden.retain(|id| live.contains(id));
    context.masked.retain(|id| live_results.contains(id));
}

/// Result of decoding a physical JSONL file. Legacy records become one
/// synthetic event-zero projection; appended modern events remain ordinary
/// immutable deltas.
#[derive(Default)]
pub(crate) struct ParsedHistory {
    pub legacy: Option<BranchProjection>,
    pub events: Vec<HistoryEvent>,
    pub corrupt_lines: Vec<usize>,
}

pub(crate) fn parse_jsonl(session_id: &str, contents: &str) -> ParsedHistory {
    let mut parsed = ParsedHistory::default();
    let mut legacy_header: Option<LegacyHeader> = None;
    let mut legacy_messages = Vec::new();
    let mut legacy_items = VecDeque::new();

    for (index, raw) in contents.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<HistoryEvent>(line) {
            parsed.events.push(event);
            continue;
        }
        // Derived snapshot pages/commits are not history events. Full replay
        // deliberately ignores them and remains the source of truth.
        if line.starts_with("{\"view_page\":")
            || line.starts_with("{\"view_commit\":")
            || line.starts_with("{\"view_head\":")
        {
            continue;
        }
        if index == 0
            && let Ok(header) = serde_json::from_str::<LegacyHeader>(line)
        {
            legacy_header = Some(header);
            continue;
        }
        match serde_json::from_str::<LegacyRecord>(line) {
            Ok(LegacyRecord::Message(message)) => legacy_messages.push(message),
            Ok(LegacyRecord::Item(item)) => legacy_items.push_back(item),
            Err(_) => parsed.corrupt_lines.push(index + 1),
        }
    }

    if let Some(header) = legacy_header {
        let mut session = Session {
            id: session_id.to_string(),
            title: header.title,
            messages: Vec::with_capacity(legacy_messages.len()),
            created_at: header.created_at,
            title_generated: header.title_generated,
            provider: header.provider,
            model: header.model,
            reasoning: header.reasoning,
            agents_panes: None,
            agents_mode_open: false,
            agents_hidden: Vec::new(),
            input_history: Vec::new(),
            ctx_ids: HashMap::new(),
            main_agent_worktree: None,
            execution: Default::default(),
        };
        for stored in legacy_messages {
            if !stored.ctx_ids.is_empty() {
                session
                    .ctx_ids
                    .insert(stored.id.clone(), stored.ctx_ids.clone());
            }
            session.messages.push(stored.into_message());
        }
        let context = header.context.map(|bookkeeping| {
            let mut context = bookkeeping.into_state(legacy_items);
            repair_context_visibility(&mut context);
            context
        });
        parsed.legacy = Some(BranchProjection {
            message_positions: HashMap::new(),
            item_positions: HashMap::new(),
            message_boundaries: session
                .ctx_ids
                .iter()
                .filter_map(|(id, items)| {
                    Some((
                        id.clone(),
                        ContextBoundary {
                            first_group: *items.iter().min()?,
                            last_group: *items.iter().max()?,
                        },
                    ))
                })
                .collect(),
            session,
            cwd: header.cwd,
            context,
            head_event_id: LEGACY_HEAD_EVENT_ID,
            deleted: false,
            todo_points: Vec::new(),
        });
    }
    parsed
}

#[derive(Deserialize)]
struct LegacyHeader {
    title: String,
    title_generated: bool,
    created_at: u64,
    cwd: String,
    provider: Option<String>,
    model: Option<String>,
    reasoning: Option<String>,
    #[serde(default, deserialize_with = "deserialize_legacy_context")]
    context: Option<LegacyContextBookkeeping>,
}

fn deserialize_legacy_context<'de, D>(
    deserializer: D,
) -> Result<Option<LegacyContextBookkeeping>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(value.and_then(|value| serde_json::from_value(value).ok()))
}

#[derive(Deserialize)]
struct LegacyContextBookkeeping {
    next_id: u64,
    max_tokens: usize,
    overflow_model: Option<String>,
    split: Option<SplitState>,
    #[serde(default)]
    map_reduce: Option<MapReduceState>,
    visible_from: Option<u64>,
    hidden: HashSet<u64>,
    #[serde(default)]
    masked: HashSet<u64>,
}

impl LegacyContextBookkeeping {
    fn into_state(self, items: VecDeque<ContextItem>) -> ContextManagerState {
        ContextManagerState {
            items,
            next_id: self.next_id,
            max_tokens: self.max_tokens,
            overflow_model: self.overflow_model,
            split: self.split,
            map_reduce: self.map_reduce,
            visible_from: self.visible_from,
            hidden: self.hidden,
            masked: self.masked,
            todo: None,
            last_tool_set: None,
        }
    }
}

#[derive(Deserialize)]
enum LegacyRecord {
    Message(LegacyStoredMessage),
    Item(ContextItem),
}

#[derive(Deserialize)]
struct LegacyStoredMessage {
    id: String,
    role: String,
    parts: Vec<Part>,
    created_at: u64,
    agent: Option<String>,
    model: Option<String>,
    #[serde(default)]
    ctx_ids: Vec<u64>,
}

impl LegacyStoredMessage {
    fn into_message(self) -> Message {
        Message {
            id: self.id,
            role: if self.role == "assistant" {
                MessageRole::Assistant
            } else {
                MessageRole::User
            },
            parts: self.parts,
            created_at: self.created_at,
            agent: self.agent,
            model: self.model,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TextPart;

    fn metadata(id: &str) -> BranchMetadata {
        BranchMetadata {
            session_id: id.into(),
            title: "Session".into(),
            title_generated: false,
            created_at: 10,
            cwd: "/work".into(),
            provider: None,
            model: None,
            reasoning: None,
        }
    }

    fn message(id: &str, role: MessageRole, text: &str) -> Message {
        Message {
            id: id.into(),
            role,
            parts: vec![Part::Text(TextPart {
                text: text.into(),
                synthetic: false,
            })],
            created_at: 10,
            agent: None,
            model: None,
        }
    }

    fn user_item(id: u64, text: &str) -> ContextItem {
        ContextItem::User {
            id,
            original: text.into(),
            synthetic: false,
        }
    }

    #[test]
    fn genesis_and_mutations_replay_into_a_projection() {
        let events = vec![
            HistoryEvent::new(
                1,
                "root",
                Delta::Genesis {
                    metadata: metadata("root"),
                },
            ),
            HistoryEvent::new(
                2,
                "root",
                Delta::Message {
                    change: MessageDelta::Upsert {
                        message: message("m1", MessageRole::User, "hello"),
                        context_item_ids: vec![1],
                    },
                },
            ),
            HistoryEvent::new(
                3,
                "root",
                Delta::Context {
                    change: ContextDelta::Initialize {
                        next_id: 2,
                        max_tokens: 100,
                        overflow_model: None,
                        split: None,
                        map_reduce: Box::new(None),
                        visible_from: None,
                        hidden: HashSet::new(),
                        masked: HashSet::new(),
                        todo: None,
                        todo_after_item_id: None,
                        last_tool_set: None,
                    },
                },
            ),
            HistoryEvent::new(
                4,
                "root",
                Delta::Context {
                    change: ContextDelta::ItemUpsert {
                        item: user_item(1, "hello"),
                    },
                },
            ),
            HistoryEvent::new(
                5,
                "root",
                Delta::Metadata {
                    change: MetadataDelta::Title {
                        title: "Renamed".into(),
                        title_generated: true,
                    },
                },
            ),
        ];
        let projection = HistoryProjection::replay(None, &events).unwrap();
        let root = &projection.branches["root"];
        assert_eq!(root.session.title, "Renamed");
        assert_eq!(root.session.messages.len(), 1);
        assert_eq!(root.session.ctx_ids["m1"], vec![1]);
        assert_eq!(root.context.as_ref().unwrap().items.len(), 1);
        assert_eq!(root.head_event_id, 5);
    }

    #[test]
    fn revert_rollback_and_fork_resolve_references_without_losing_history() {
        let events = vec![
            HistoryEvent::new(
                1,
                "root",
                Delta::Genesis {
                    metadata: metadata("root"),
                },
            ),
            HistoryEvent::new(
                2,
                "root",
                Delta::Message {
                    change: MessageDelta::Upsert {
                        message: message("m1", MessageRole::User, "one"),
                        context_item_ids: vec![1],
                    },
                },
            ),
            HistoryEvent::new(
                3,
                "root",
                Delta::Message {
                    change: MessageDelta::Upsert {
                        message: message("m2", MessageRole::Assistant, "two"),
                        context_item_ids: vec![2],
                    },
                },
            ),
            HistoryEvent::new(
                4,
                "root",
                Delta::Message {
                    change: MessageDelta::Upsert {
                        message: message("m3", MessageRole::User, "three"),
                        context_item_ids: vec![3],
                    },
                },
            ),
            HistoryEvent::new(
                5,
                "root",
                Delta::Revert {
                    target: Reference {
                        branch_id: "root".into(),
                        event_id: 4,
                        selection: Selection::BeforeMessage("m3".into()),
                    },
                    undo_label: "v1".into(),
                    prompt_preview: "three".into(),
                },
            ),
            HistoryEvent::new(
                6,
                "fork",
                Delta::Fork {
                    workspace: None,
                    parent: Reference {
                        branch_id: "root".into(),
                        event_id: 4,
                        selection: Selection::ThroughMessage("m1".into()),
                    },
                    metadata: BranchMetadata {
                        session_id: "fork".into(),
                        title: "Fork".into(),
                        ..metadata("root")
                    },
                },
            ),
            HistoryEvent::new(
                7,
                "root",
                Delta::Rollback {
                    target: Reference::head("root", 4),
                    undo_label: "v1".into(),
                },
            ),
        ];
        let projection = HistoryProjection::replay(None, &events).unwrap();
        assert_eq!(projection.branches["root"].session.messages.len(), 3);
        assert_eq!(projection.branches["fork"].session.messages.len(), 1);
        assert_eq!(projection.branches["fork"].session.title, "Fork");
        assert_eq!(projection.reverts.len(), 1);
        assert_eq!(projection.reverts[0].previous, Reference::head("root", 4));
    }

    #[test]
    fn prefix_selection_repairs_context_visibility() {
        let mut legacy = BranchProjection::from_metadata(metadata("root"), 0);
        legacy.session.messages = vec![
            message("m1", MessageRole::User, "one"),
            message("m2", MessageRole::Assistant, "summary"),
        ];
        legacy.session.ctx_ids.insert("m1".into(), vec![1]);
        legacy.session.ctx_ids.insert("m2".into(), vec![2]);
        legacy.context = Some(ContextManagerState {
            items: VecDeque::from([
                user_item(1, "one"),
                ContextItem::Compaction {
                    id: 2,
                    summary: "summary".into(),
                    covered_ranges: Vec::new(),
                },
            ]),
            next_id: 3,
            max_tokens: 100,
            overflow_model: None,
            split: None,
            map_reduce: None,
            visible_from: Some(2),
            hidden: HashSet::from([1]),
            masked: HashSet::new(),
            todo: None,
            last_tool_set: None,
        });
        let projection = HistoryProjection::replay(
            Some(legacy),
            &[HistoryEvent::new(
                1,
                "root",
                Delta::Revert {
                    target: Reference {
                        branch_id: "root".into(),
                        event_id: 0,
                        selection: Selection::BeforeMessage("m2".into()),
                    },
                    undo_label: "v1".into(),
                    prompt_preview: "two".into(),
                },
            )],
        )
        .unwrap();
        let context = projection.branches["root"].context.as_ref().unwrap();
        assert_eq!(context.items.len(), 1);
        assert_eq!(context.visible_from, None);
        assert_eq!(context.hidden, HashSet::from([1]));
    }

    #[test]
    fn revert_and_fork_apply_their_distinct_context_prefix_rules() {
        let mut legacy = BranchProjection::from_metadata(metadata("root"), 0);
        legacy.session.messages = vec![
            message("m1", MessageRole::User, "one"),
            message("m2", MessageRole::Assistant, "two"),
        ];
        legacy.session.ctx_ids.insert("m1".into(), vec![1]);
        legacy.session.ctx_ids.insert("m2".into(), vec![2]);
        legacy.context = Some(ContextManagerState {
            items: VecDeque::from([
                user_item(1, "one"),
                user_item(99, "unmapped"),
                user_item(2, "two"),
            ]),
            next_id: 100,
            max_tokens: 100,
            overflow_model: None,
            split: None,
            map_reduce: None,
            visible_from: None,
            hidden: HashSet::new(),
            masked: HashSet::new(),
            todo: None,
            last_tool_set: None,
        });
        let events = [
            HistoryEvent::new(
                1,
                "root",
                Delta::Revert {
                    target: Reference {
                        branch_id: "root".into(),
                        event_id: 0,
                        selection: Selection::BeforeMessage("m2".into()),
                    },
                    undo_label: "v1".into(),
                    prompt_preview: "two".into(),
                },
            ),
            HistoryEvent::new(
                2,
                "fork",
                Delta::Fork {
                    workspace: None,
                    parent: Reference {
                        branch_id: "root".into(),
                        event_id: 0,
                        selection: Selection::ThroughMessage("m1".into()),
                    },
                    metadata: metadata("fork"),
                },
            ),
        ];
        let projection = HistoryProjection::replay(Some(legacy), &events).unwrap();
        let reverted_ids: Vec<u64> = projection.branches["root"]
            .context
            .as_ref()
            .unwrap()
            .items
            .iter()
            .map(ContextItem::id)
            .collect();
        let forked_ids: Vec<u64> = projection.branches["fork"]
            .context
            .as_ref()
            .unwrap()
            .items
            .iter()
            .map(ContextItem::id)
            .collect();
        assert_eq!(reverted_ids, vec![1, 99]);
        assert_eq!(forked_ids, vec![1]);
    }

    #[test]
    fn replay_caches_only_states_named_by_references() {
        let mut events = vec![HistoryEvent::new(
            1,
            "root",
            Delta::Genesis {
                metadata: metadata("root"),
            },
        )];
        for event_id in 2..=100 {
            events.push(HistoryEvent::new(
                event_id,
                "root",
                Delta::Metadata {
                    change: MetadataDelta::Title {
                        title: format!("title-{event_id}"),
                        title_generated: false,
                    },
                },
            ));
        }
        events.push(HistoryEvent::new(
            101,
            "root",
            Delta::Snapshot {
                name: "middle".into(),
                target: Reference::head("root", 50),
            },
        ));

        let projection = HistoryProjection::replay(None, &events).unwrap();
        assert_eq!(projection.event_states.len(), 1);
        assert_eq!(
            projection
                .resolve(&Reference::head("root", 50))
                .unwrap()
                .session
                .title,
            "title-50"
        );
        assert_eq!(projection.branches["root"].session.title, "title-100");
    }

    #[test]
    fn tombstone_hides_only_the_selected_branch_projection() {
        let events = vec![
            HistoryEvent::new(
                1,
                "root",
                Delta::Genesis {
                    metadata: metadata("root"),
                },
            ),
            HistoryEvent::new(2, "root", Delta::Tombstone),
        ];
        let projection = HistoryProjection::replay(None, &events).unwrap();
        assert!(projection.branches["root"].deleted);
        assert_eq!(projection.branches["root"].head_event_id, 2);
    }

    #[test]
    fn snapshot_is_a_reference_marker_not_a_state_source() {
        let events = vec![
            HistoryEvent::new(
                1,
                "root",
                Delta::Genesis {
                    metadata: metadata("root"),
                },
            ),
            HistoryEvent::new(
                2,
                "root",
                Delta::Snapshot {
                    name: "checkpoint".into(),
                    target: Reference::head("root", 1),
                },
            ),
        ];
        let projection = HistoryProjection::replay(None, &events).unwrap();
        assert_eq!(projection.snapshots.len(), 1);
        assert_eq!(projection.snapshots[0].1, "checkpoint");
        assert!(projection.branches["root"].session.messages.is_empty());
    }

    #[test]
    fn corrupt_lines_are_reported_while_legacy_state_and_events_survive() {
        let legacy = r#"{"title":"Old","title_generated":false,"created_at":10,"cwd":"/work","provider":null,"model":null,"reasoning":null,"context":null}
{"Message":{"id":"m1","role":"user","parts":[{"type":"Text","text":"hi","synthetic":false}],"created_at":10,"agent":null,"model":null,"ctx_ids":[]}}
not-json"#;
        let event = serde_json::to_string(&HistoryEvent::new(
            1,
            "old-id",
            Delta::Metadata {
                change: MetadataDelta::Title {
                    title: "New".into(),
                    title_generated: true,
                },
            },
        ))
        .unwrap();
        let parsed = parse_jsonl("old-id", &format!("{legacy}\n{event}\n"));
        assert_eq!(parsed.corrupt_lines, vec![3]);
        let projection = HistoryProjection::replay(parsed.legacy, &parsed.events).unwrap();
        assert_eq!(projection.branches["old-id"].session.title, "New");
        assert_eq!(projection.branches["old-id"].session.messages.len(), 1);
    }

    #[test]
    fn replay_rejects_forward_or_missing_references() {
        let events = vec![
            HistoryEvent::new(
                1,
                "root",
                Delta::Genesis {
                    metadata: metadata("root"),
                },
            ),
            HistoryEvent::new(
                2,
                "fork",
                Delta::Fork {
                    workspace: None,
                    parent: Reference::head("root", 99),
                    metadata: metadata("fork"),
                },
            ),
        ];
        assert!(matches!(
            HistoryProjection::replay(None, &events),
            Err(ReplayError::MissingReference(_))
        ));
    }

    /// A `MetadataDelta::Agents` carrying a hidden stack replays into the
    /// projection: the visible panes AND the hidden stack both land on the
    /// session (hiding never deletes the pane - it only moves it here).
    #[test]
    fn agents_delta_replays_the_visible_set_and_the_hidden_stack() {
        let hidden = vec![crate::types::HiddenPane {
            pane: crate::types::AgentPaneRef::Bound {
                agent: "claude".into(),
                session_id: "sess-1".into(),
                worktree: None,
            },
            index: 1,
            pane_id: 0,
        }];
        let events = vec![
            HistoryEvent::new(
                1,
                "root",
                Delta::Genesis {
                    metadata: metadata("root"),
                },
            ),
            HistoryEvent::new(
                2,
                "root",
                Delta::Metadata {
                    change: MetadataDelta::Agents {
                        panes: Some(vec![crate::types::AgentPaneRef::Name("kilo".into())]),
                        mode_open: true,
                        hidden: hidden.clone(),
                        main_worktree: None,
                    },
                },
            ),
        ];
        let projection = HistoryProjection::replay(None, &events).unwrap();
        let session = &projection.branches["root"].session;
        assert_eq!(
            session.agents_panes,
            Some(vec![crate::types::AgentPaneRef::Name("kilo".into())])
        );
        assert!(session.agents_mode_open);
        assert_eq!(session.agents_hidden, hidden);
    }

    /// A payload written before the hidden stack existed (no `hidden` key)
    /// replays as an empty stack - the visible set is untouched.
    #[test]
    fn legacy_agents_delta_without_hidden_defaults_to_empty() {
        let event = HistoryEvent::new(
            2,
            "root",
            Delta::Metadata {
                change: MetadataDelta::Agents {
                    panes: Some(vec![crate::types::AgentPaneRef::Name("kilo".into())]),
                    mode_open: true,
                    hidden: vec![],
                    main_worktree: None,
                },
            },
        );
        // Drop the `hidden` key exactly as an older writer never emitted it.
        let mut value = serde_json::to_value(&event).unwrap();
        value["delta"]["change"]
            .as_object_mut()
            .unwrap()
            .remove("hidden");
        let legacy_event: HistoryEvent = serde_json::from_value(value).unwrap();
        let events = vec![
            HistoryEvent::new(
                1,
                "root",
                Delta::Genesis {
                    metadata: metadata("root"),
                },
            ),
            legacy_event,
        ];
        let projection = HistoryProjection::replay(None, &events).unwrap();
        let session = &projection.branches["root"].session;
        assert_eq!(
            session.agents_panes,
            Some(vec![crate::types::AgentPaneRef::Name("kilo".into())])
        );
        assert!(
            session.agents_hidden.is_empty(),
            "no hidden key → empty stack"
        );
    }
}
