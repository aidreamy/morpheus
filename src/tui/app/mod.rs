use std::io;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crossterm::event::{self};

use ratatui::layout::Rect;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use morpheus::{harness::HarnessEvent, prompt_eye::EyeMotion};
use morpheus_tui::core::lib::rgba::RGBA;

use crate::component::any_spinner::AnySpinner as AgentSpinner;
use crate::component::prompt::PromptView;
use crate::component::prompt_avatar;
use crate::component::sparkle::SparkleState;
use crate::config::{LlmConfig, TuiConfig};
use crate::fallback;
use crate::keymap::KeyMap;
use crate::left_panel::explorer_status::{GitWatcher, StatusIndex};
use crate::left_panel::file_explorer::FileExplorerView;
use crate::left_panel::sessions::SessionsView;
use crate::left_panel::{LEFT_PANEL_WIDTH, MIN_WIDTH_FOR_LEFT_PANEL, Mode};
use crate::routes::add_provider::AddProviderView;
use crate::routes::download::DownloadView;
use crate::routes::router::RouterView;
use crate::routes::session::SessionView;
use crate::routes::session::free_gateway_recommendation::FreeGatewayRecommendationDialog;
use crate::routes::session::permission::PermissionDialog;
use crate::routes::session::question::QuestionDialog;
use crate::routes::session::queue_choice::QueueChoiceDialog;
use crate::routes::session::queue_choice::QueueTarget;
use crate::routes::session::right_panel::should_show_right_panel;
use crate::routes::settings::SettingsView;
use crate::routes::tools::InternalToolsView;
use crate::session::store::SessionStore;
use crate::state::AppState;
use crate::theme::{Theme, ThemeRegistry};
use crate::ui::dialogs::DialogState;
use crate::ui::toast::ToastState;

mod agent_loop;
mod agents_dispatch;
mod commands;
mod compaction;
mod dialogs;
mod download;
pub(crate) mod events;
mod explorer_menu;
mod gateway_recommendation;
mod issues;
mod keys;
mod local_catalog;
/// Right Panel feed for the MAIN agent in `/agents` mode: translates main-
/// loop `HarnessEvent`s into the `SubagentEvent`s the subagent window
/// viewer already renders (the mirror is a display-only `PtySession` in
/// `RightPanelState` fed exclusively through this module's hooks).
mod main_mirror;
mod mouse;
mod native_history;
mod paste_burst;
mod prompt_correction;
mod providers;
mod rag;
pub(crate) mod render;
mod terminal;
mod voice;

#[cfg(test)]
mod tests;

use terminal::{init_terminal, restore_terminal};

/// The opaque cache-affinity session id (`x-session-id` / `x-session-affinity`)
/// now lives in the library's harness assembly (`morpheus::assembly`), which is
/// what puts it on every connector. Re-exported here so the TUI's own
/// header paths and tests keep the short `app::session_affinity_id` path.
pub(crate) use morpheus::assembly::session_affinity_id;

/// The editable prompt text of a message: its non-synthetic text parts
/// joined by a space (mirrors opencode's Revert/Copy text reconstruction).
pub(crate) fn message_prompt_text(msg: &crate::types::Message) -> String {
    msg.parts
        .iter()
        .filter_map(|p| match p {
            crate::types::Part::Text(t) if !t.synthetic => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// One-line, control-character-free preview of a text for the Message
/// Actions / Queue Actions boxes. The box renders the preview with
/// `draw_text_line`, which writes characters into the ratatui buffer
/// directly - a raw `\n` (multiline prompt) or any other control char in
/// the source text panics ratatui's `cell_width`, so they never reach it.
pub(crate) fn dialog_preview_text(text: &str) -> String {
    text.lines()
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(36)
        .collect()
}

/// Zero the alpha of a theme's base background when transparent mode is on
/// (the `/background` toggle). RGB channels are preserved so luminance
/// derivations keep working and toggling off restores the exact registry
/// color. The diff-panel fill (a morpheus-only snapshot of `background`, see
/// `Theme::diff_panel_background`) follows the same treatment so the diff
/// box stays invisible in transparent mode too.
fn apply_background_preference(mut t: Theme, transparent_background: bool) -> Theme {
    if transparent_background {
        let (r, g, b, _) = t.background.to_ints();
        t.background = RGBA::from_ints(r, g, b, 0);
        if let Some(bg) = t.diff_panel_background {
            let (r, g, b, _) = bg.to_ints();
            t.diff_panel_background = Some(RGBA::from_ints(r, g, b, 0));
        }
    }
    t
}

/// Header back button label.
const BACK_LINK_TEXT: &str = "← esc";

/// When the session is empty (no messages), the prompt is centered horizontally
/// with a width of `RATIO * main_area` but at least `MIN_WIDTH` characters wide.
const EMPTY_SESSION_PROMPT_MIN_WIDTH: u16 = 50;
const EMPTY_SESSION_PROMPT_RATIO: f64 = 0.4;
/// Rows always reserved for the conversation (or logo) above the prompt, so the
/// responsive prompt limit never swallows the whole screen even on a very short
/// terminal.
const MIN_PROMPT_RESERVE_ROWS: u16 = 4;

enum AppMode {
    Session,
    InternalTools,
    AddProvider,
    Settings,
    Issues,
    Download,
    Router,
    #[cfg(feature = "embed")]
    Rag,
}

/// Keep interactive frames smooth while leaving headroom for the agent when
/// drawing a large transcript becomes expensive. Hysteresis avoids switching
/// rates on every frame near the threshold.
#[derive(Default)]
struct FramePacer {
    average_draw_ms: f64,
    economical: bool,
}

impl FramePacer {
    fn interval(&self) -> Duration {
        if self.economical {
            Duration::from_micros(33_333)
        } else {
            Duration::from_micros(16_667)
        }
    }

    fn record_draw(&mut self, elapsed: Duration) {
        let draw_ms = elapsed.as_secs_f64() * 1_000.0;
        self.average_draw_ms = if self.average_draw_ms == 0.0 {
            draw_ms
        } else {
            self.average_draw_ms * 0.875 + draw_ms * 0.125
        };
        if self.average_draw_ms > 8.0 {
            self.economical = true;
        } else if self.average_draw_ms < 6.0 {
            self.economical = false;
        }
    }
}

/// Result of `App::session_main_area`: the session chat's content area plus
/// the left panel/right-panel widths that were subtracted, so `render` and the
/// mouse dispatch cannot drift apart.
struct SessionArea {
    main: Rect,
    sidebar_w: u16,
    right_panel_w: u16,
}

/// Where an edited queued message came from, so it can return to its exact
/// slot ([`App::enqueue_pending_message`]). Bound to the owning session -
/// the hint is meaningless (and dropped) anywhere else.
#[derive(Debug)]
pub(super) struct EditRequeueHint {
    pub(super) session_id: String,
    pub(super) queue: QueueTarget,
    pub(super) index: usize,
}

/// What the currently open Confirm dialog is asking to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PendingSessionDelete {
    /// One specific session.
    One(String),
    /// Current workspace catalog IDs captured when the confirmation opened.
    AllOfCwd(Vec<String>),
    /// One file or directory tree from the explorer's context menu.
    File(std::path::PathBuf),
}

pub struct App {
    pub state: AppState,
    pub theme: Theme,
    pub theme_registry: ThemeRegistry,
    /// `/background` toggle: when on, the active theme's base background is
    /// painted with the terminal default ([`ratatui::style::Color::Reset`])
    /// instead of the theme color. Persisted in `setup.json`.
    pub transparent_background: bool,
    pub session_view: SessionView,
    /// ASCII art painted behind the session, centered and dimmed to the
    /// theme's watermark slot. `None` when `/wallpaper off` removed it.
    pub wallpaper: Option<crate::wallpaper::Wallpaper>,
    pub prompt_view: PromptView,
    pub sidebar: SessionsView,
    local_catalog: Option<local_catalog::LocalCatalog>,
    native_history: native_history::NativeHistory,
    /// Ctrl+F file explorer shown in the left panel while `left_panel` is
    /// [`Mode::Explorer`]. Built lazily on first open so a user who
    /// never touches Ctrl+F pays no directory-read cost.
    pub file_explorer: Option<FileExplorerView>,
    /// Right-click menu over an explorer row. `None` when closed; it floats
    /// above the panel, below the modal dialog stack.
    pub explorer_menu: Option<crate::left_panel::explorer_menu::ExplorerMenu>,
    /// Git + LSP status index feeding the explorer's row colors. Refreshed
    /// from render only while the explorer is visible, and only when one of
    /// its sources (LSP diagnostics version, git snapshot revision) moved.
    explorer_statuses: StatusIndex,
    /// Background `git status` poller started with the explorer (first
    /// Ctrl+F); `None` until then.
    explorer_git_watcher: Option<GitWatcher>,
    pub dialog: DialogState,
    pub permission_dialog: PermissionDialog,
    pub question_dialog: QuestionDialog,
    pub queue_choice_dialog: QueueChoiceDialog,
    pub free_gateway_dialog: FreeGatewayRecommendationDialog,
    pub internal_tools_view: InternalToolsView,
    pub show_internal_tools: bool,
    pub add_provider_view: AddProviderView,
    pub show_add_provider: bool,
    pub settings_view: SettingsView,
    /// Station for the current draft/session. `/stations` changes this
    /// only; the global default for new sessions lives in Settings.
    pub(in crate::app) current_station: String,
    issues_view: crate::routes::issues::IssuesView,
    issues_handoff: Option<issues::HandoffTarget>,
    background_issue_turn: bool,
    show_issues: bool,
    download_view: DownloadView,
    show_download: bool,
    /// None: agent picker; Some(None): add summarizer; Some(Some(i)): edit.
    pub summarization_model_edit: Option<Option<usize>>,
    /// The focused pane whose per-pane model dialog is open: `Some(pane)`
    /// while the model picker serves a focused morpheus pane (the commit lands
    /// on THAT pane only), `None` for the global picker. Same redirect
    /// pattern as `summarization_model_edit`.
    pub pane_model_edit: Option<usize>,
    pub show_settings: bool,
    /// Draft of the MCP registration box that survives an accidental
    /// close: `open_mcp_form` prefills from it, every edit keeps it in
    /// sync, and a successful save (Enter) clears it. See
    /// [`crate::routes::settings::McpFormDraft`].
    pub(crate) mcp_form_draft: Option<crate::routes::settings::McpFormDraft>,
    pub router_view: RouterView,
    pub show_router: bool,
    #[cfg(feature = "embed")]
    pub rag_view: crate::routes::rag::RagView,
    #[cfg(feature = "embed")]
    pub show_rag: bool,
    pub keymap: KeyMap,
    pub config: TuiConfig,
    pub toast_state: ToastState,
    /// Prevent overlapping one-off prompt-correction requests. The original
    /// draft remains editable while this is true and is never cleared first.
    prompt_correction_active: bool,
    /// One-off correction activity indicator. It only renders while the
    /// agent-loop spinner is not using the shared row above the prompt.
    prompt_correction_spinner: Option<AgentSpinner>,
    /// Handle of the in-flight prompt-correction task. Aborted by Esc so the
    /// correction can be cancelled before the model's answer arrives (the
    /// draft is never mutated, so aborting alone already restores it).
    prompt_correction_task: Option<tokio::task::JoinHandle<()>>,
    /// Cooperative cancel flag shared with that task. The ACP route spawns a
    /// nested blocking runtime whose future ignores the ambient runtime's
    /// abort, so the fallback loop polls this flag between routes and the
    /// spawned task itself exits without emitting a late `PromptCorrection`.
    prompt_correction_cancel: Arc<AtomicBool>,
    pub slash_menu: crate::ui::slash_menu::SlashMenu,
    /// Context of an open [`DialogType::AgentConfigList`]: the split
    /// generation (`agents_pane_epoch`), pane index, agent name and ACP
    /// config option id the box was opened FOR - all captured at OPEN time.
    /// Confirm re-validates epoch + agent against the live split, so a
    /// teardown-and-rebuild under an open box can never dispatch a stale
    /// config id into a rebuilt pane that merely shares the index.
    agent_config_edit: Option<(u64, usize, String, String)>,
    confidence_edit: Option<dialogs::ConfidenceEdit>,
    manager_scope_edit: Option<dialogs::ManagerScopeEdit>,
    issues_setting_choices: Option<Vec<morpheus::github::issues::routing::Choice>>,
    primary_harness_choices: Option<Vec<morpheus::session::execution::PrimaryHarness>>,
    primary_config_edit: Option<String>,
    external_primary: Option<agent_loop::PrimaryExternalConnection>,
    external_primary_snapshot: Option<agent_loop::PrimaryExternalSnapshot>,
    external_primary_snapshot_loading: Option<agent_loop::PrimarySnapshotKey>,
    external_primary_pending_slash: Option<agent_loop::PendingPrimarySlash>,
    external_primary_turn_start: Option<usize>,
    /// Multi-select dialog behind `/agents`: picks which agent CLIs receive
    /// delegated work. Owns its own visibility (`visible` flag) and mark
    /// state; `None` fields below mean the picker is not on screen.
    pub agents_picker: crate::ui::agents_picker::AgentsPicker,
    /// The `/agents` split-pane mode. `Some` while the chat area is divided
    /// into one pane per chosen agent instance; the normal single-agent
    /// session view renders untouched when `None`.
    pub agents_split: Option<crate::routes::session::agents_split::AgentsSplitState>,
    /// Monotonic generation of the split slots: bumped on EVERY replacement,
    /// supersede or teardown of a split (parked slot included). Dispatch
    /// snapshots it into every pane event, so a turn cancelled by a slot
    /// swap delivers its terminal `AgentsPaneDone` against a stale epoch and
    /// the handler drops it - a stopped pane can never bind its OLD agent
    /// session into a NEW pane (or a NEW session's metadata) that merely
    /// shares the pane index. Park/attach do NOT bump: they keep the SAME
    /// pane objects alive, so a running turn's events (and its Done) stay
    /// valid across the round trip.
    agents_pane_epoch: u64,
    /// A split PARKED by an Esc leave (the `/agents` mode closed, the agent
    /// set kept): running turns continue streaming into it and a later
    /// `/agents` re-attaches it as-is - same panes, same timelines, same
    /// bound sessions. Parking is session-scoped by construction: it is dropped
    /// when the session changes (the pane set lives on in the session
    /// metadata for a later rebuild).
    pub parked_agents_split: Option<crate::routes::session::agents_split::AgentsSplitState>,
    /// Bridge state for the main-agent mirror (`app::main_mirror`): pairs
    /// the synthesized tool-call ids of ONE main-agent turn with their
    /// results. Reset per turn by the mirror's input/done hooks.
    main_mirror_bridge: main_mirror::MirrorBridge,
    /// The parked `agents_worktree` op awaiting the user's permission
    /// (the pane's binding was `AssignedBy::User` and the ask would change
    /// or clear it - the user's supremacy holds even in Yolo mode). Only
    /// the OP is kept - its `pane` field IS the registry id, and the pane
    /// INDEX is re-resolved from it when the user answers (a split that
    /// changed while the dialog was open must never redirect the binding
    /// to a different pane). `None` when no ask is pending. The ask renders
    /// in the SESSION permission box (`routes::session::permission`), whose
    /// Up/Down/Enter/Esc and click resolution routes here instead of the
    /// harness `perm_tx` while this is `Some` - the ask is resolved
    /// App-side, never by the running loop.
    pending_worktree_confirmation: Option<morpheus::harness::agent_coworkers::WorktreeOp>,
    /// Session-wide grant recorded when the user answers an
    /// `agents_worktree` permission box with "Allow": later agent asks may
    /// rebind User-assigned panes for the rest of this app run without
    /// reopening the box. In-memory only - a restart asks again.
    worktree_agent_grant: bool,
    /// A harness `PermissionRequest` that arrived while an `agents_worktree`
    /// ask held the session permission box: parked here and re-shown the
    /// moment the worktree ask resolves, so the main loop's own permission
    /// gate is answered through the box it is waiting on (never dropped).
    pending_permission_request: Option<crate::routes::session::permission::PermissionRequest>,
    pub should_quit: bool,
    pub tokio_handle: Handle,
    pub event_tx: mpsc::UnboundedSender<HarnessEvent>,
    event_rx: mpsc::UnboundedReceiver<HarnessEvent>,
    /// Sender for question answers back to the harness.
    answer_tx:
        mpsc::UnboundedSender<Result<Vec<morpheus_tools::question::types::AnswerItem>, String>>,
    /// Sender for permission responses back to the harness.
    perm_tx: mpsc::UnboundedSender<morpheus::harness::PermissionAction>,
    /// Handle to the SHARED "next request" queue of the running agent loop
    /// (the harness drains it before every request and acknowledges each
    /// injection via `UserMessageInjected`). The TUI keeps ownership of every
    /// entry until injection, so a queue Delete/Edit of a still-pending
    /// message is honored by the loop (`remove`/`replace` retract it before
    /// the model ever sees it). Empty while no loop runs. `pub(crate)`:
    /// cleared by the session route's deletion lifecycle
    /// (`routes::session::delete`) when it stops a deleted session's loop.
    pub(crate) queued_input: morpheus::harness::queued_input::QueuedInput,
    /// True while the running main loop is parked in its pre-Done wait for
    /// `/agents` pane reports (`HarnessEvent::AwaitingCoworkerReports`).
    ///
    /// The status stays `Working`, but the agent is idle: a submitted prompt
    /// must go straight to it, not into a queue. The harness's wait wakes on
    /// a pending queued message, so "send now" is honoured within one poll.
    pub(crate) awaiting_pane_reports: bool,
    /// The open-items listing the LAST pending-todos auto-wake was fired with.
    /// The wake fires again only when the open list has CHANGED since - a
    /// turn that stopped without reconciling anything must not be re-woken
    /// forever (the same bounded-recovery contract every loop-guard shares).
    todo_wake_last_items: Option<String>,
    /// Remaining pending-todos auto-wakes for the current interaction. The
    /// changed-listing dedup alone cannot bound an agent that rewrites its
    /// open items every turn (a status toggle or a reworded description
    /// reads as "changed"): the budget caps the synthetic turns, and any
    /// non-wake loop start (a user prompt, a queued message, a wake
    /// promise) resets it - fresh steering outranks the stale list.
    todo_wakes_left: u32,
    /// Set by the pending-todos wake immediately before its
    /// `start_agent_loop` call, so the reset inside `start_agent_loop` can
    /// tell the wake's own start (keep the state) from any other start
    /// (reset it) without string-sniffing the input.
    todo_wake_in_flight: bool,
    /// Session id that owns the currently running agent loop - guards the
    /// queue auto-start against mid-run session switches. `pub(crate)`: read
    /// by `routes::session::delete` to decide whether a deleted session
    /// owns the running loop.
    pub(crate) active_loop_session_id: Option<String>,
    /// Set when the running loop's owner is deleted: late events from that
    /// loop must be dropped - never rerouted to the viewed session as the
    /// legacy no-owner fallback would. Cleared when a fresh loop starts.
    pub(crate) deleted_loop_session_id: Option<String>,
    /// Pending-queue row (render order: next-loop rows first, then
    /// next-request rows) currently under the mouse cursor - drives the
    /// opencode-style hover highlight above the prompt. Identifies the
    /// MESSAGE that owns the row as `(queue_index, message_index)`: the
    /// message's own padding rows resolve to it too, so hovering any row of
    /// a message highlights its whole band.
    pub(super) hovered_queue_row: Option<(usize, usize)>,
    /// Until when the agent loop may not consume the next queued message.
    /// Set to `now + QUEUE_ACTIONS_GRACE` whenever a Queue Actions box is
    /// opened; while a Queue Actions box is open the hold applies regardless
    /// (queued indexes must stay stable until the action runs).
    pub(super) queue_actions_grace_until: Option<Instant>,
    /// The queue whose head the user is currently EDITING - the loop chain
    /// must wait for the edit to be submitted before consuming that head:
    /// * `Some(NextRequest)` - the head would be delivered to the running
    ///   loop next: the pump may not forward anything until the edit lands.
    /// * `Some(NextLoop)` - the head would start the next loop: the
    ///   auto-start (including the deferred one at loop closure) waits,
    ///   while "next request" deliveries continue untouched.
    ///
    /// `None` when no head edit is in flight. Cleared by
    /// [`App::enqueue_pending_message`] (the edited message returned to its
    /// slot), the ESC stop and the queue-clear paths.
    pub(super) edit_hold_queue: Option<QueueTarget>,
    /// True while the head of `next_request` has been handed to the running
    /// loop's channel but not yet acknowledged via `UserMessageInjected`.
    /// The deque entry is only retired on acknowledgment so the message can
    /// never be lost if the loop ends before injecting it. `pub(crate)`:
    /// reset by `routes::session::delete` when it stops a loop.
    pub(crate) next_request_in_flight: bool,
    /// Origin of an edited queued message: the owning session, its queue and
    /// the original position. Re-submitting into the SAME queue re-inserts at
    /// that (tracked) position; choosing the other queue appends at the end
    /// and drops the hint. Invalid outside the owning session.
    pub(super) edit_requeue_hint: Option<EditRequeueHint>,
    /// Session that owned the queue when the Queue Actions box was opened -
    /// actions from a box left open across a session switch are rejected.
    active_queue_actions_session: Option<String>,
    llm_config: LlmConfig,
    /// Shared stop flag handed to the running agent loop. `pub(crate)`:
    /// raised by `routes::session::delete` when the loop's session is
    /// deleted (same mechanism as the ESC stop).
    pub(crate) stop_signal: Arc<AtomicBool>,
    /// Re-entry guard for the user-triggered `/compact`: true while the
    /// one-off compaction task runs (there is no loop status to read -
    /// between loops the app is Idle). Cleared by the CompactOnDemand event.
    manual_compaction_active: bool,
    /// The session whose `/compact` was started. The compaction task runs
    /// outside the agent loop, so a failure must be written back HERE even
    /// if the user switched sessions while it ran.
    manual_compaction_session_id: Option<String>,
    /// Windows paste-burst coalescer state (see `paste_burst` module docs):
    /// tracks the cadence of plain character keys so an Enter arriving in the
    /// middle of a console-paste burst is classified as a paste artifact
    /// (newline) instead of a user submit.
    paste_burst: paste_burst::PasteBurstState,
    /// The streaming attempt of every session, keyed by session id: which
    /// transcript message the session's current attempt owns and the text/
    /// reasoning staged before the first visible delta. Kept next to the
    /// session so a session switch naturally yields the right attempt - no
    /// session-id guard and no cross-session bleed. Removed by
    /// `routes::session::delete` when it stops a deleted session's loop.
    pub(crate) replies: std::collections::HashMap<String, morpheus::session::reply::ReplyAttempt>,
    terminal_focused: bool,
    pub(crate) agent_spinner: Option<AgentSpinner>,
    /// Voice controls at the end of the chat: generation state, the player
    /// handle and the equalizer driven by the real bass of the speech. See
    /// [`crate::speech`] for the layout contract.
    pub(crate) speech: crate::speech::SpeechState,
    /// Microphone toggle and live speech transcription into the prompt.
    pub(crate) voice: crate::voice::VoiceState,
    /// What the running agent loop is doing right now (drives the spinner
    /// label). Set at loop start, narrowed by the event intake as harness
    /// events arrive, and re-derived at the NEXT loop start (loop end only
    /// drops the spinner; the state is invisible while status ≠ Working).
    /// Last event wins - parallel tool calls are not refcounted; a label
    /// that overshot self-corrects within one further event.
    pub(crate) agent_activity: crate::types::AgentActivity,
    /// Latest context manager info for the budget bar (None if no data yet).
    context_info: Option<morpheus::harness::ContextDisplayInfo>,
    /// What the left panel shows (history vs dashboard) and its dashboard
    /// period selection.
    left_panel: Mode,
    usage_period: crate::usage::UsagePeriod,
    /// Every usage record loaded from disk (for period/provider aggregation).
    /// Kept in RAM and refreshed on new events so the dashboard never re-reads
    /// the JSONL per frame.
    usage_records: Vec<crate::usage::UsageRecord>,
    /// Global usage log persistence (append per request, read for aggregates).
    usage_store: crate::usage::UsageStore,
    /// Monotonic id assigned to each usage record (runtime-only correlation;
    /// never persisted).
    usage_next_id: u64,
    /// Account's REMAINING prepaid balance (Charm Hypercredits) as of the
    /// last completed request - the user-facing ◆ figure in the session
    /// header. Decreases as the user spends. `None` until the provider
    /// reports one (never for USD-billed providers).
    hypercredit_balance: Option<f64>,
    /// Stores the theme name that was active when the theme dialog opened (for cancel/restore)
    theme_dialog_original: Option<String>,
    /// Stores the model that was active when the model dialog opened (for cancel/restore)
    model_dialog_original: Option<String>,
    /// Stores the reasoning level that was active when the model dialog opened
    /// (for cancel/restore).
    reasoning_dialog_original: Option<String>,
    /// Stale-while-revalidate cache for model listings, keyed by provider.
    model_cache: crate::util::cache::StaleCache<String, Vec<morpheus::ModelEntry>>,
    /// Structured user preferences (theme, tools, routing) persisted in
    /// `~/.config/morpheus/setup.json`.
    setup: morpheus::setup::Setup,
    /// The persisted per-agent model picks (the CLI-parity "remember my last
    /// model"): agent name → model id, written ONLY on a real user pick in a
    /// config box and read at turn dispatch to seed pane-less agents. The
    /// directory resolves from the data-dir override; the store itself lives
    /// in the sub-agent domain (morpheus-tools), which takes the directory as an
    /// argument and owns nothing about morpheus's paths.
    agents_model_picks: morpheus_agents::model_picks::ModelPicks,
    /// Telemetry facade: consent-resolved state (setup.json flag + env
    /// override + CI hard-off) plus the local event queue.
    telemetry: morpheus::telemetry::Telemetry,
    /// Per-session aggregate accumulator - one `session_summary` at exit.
    session_telemetry: morpheus::telemetry::session::SessionTelemetry,
    /// Last rendered route; repeated frames must not inflate feature counts.
    telemetry_last_feature: Option<morpheus::telemetry::schema::Feature>,
    /// Persistent random install id (`None`: entropy/fs failed - events are
    /// dropped, fail closed, audit F04).
    telemetry_install_id: Option<morpheus::telemetry::events::UuidId>,
    /// Session persistence store (JSONL files on disk). `pub(crate)`: the
    /// session route's deletion lifecycle removes the session file from it.
    pub(crate) session_store: SessionStore,
    /// What the current Confirm dialog is asking to delete, if any: one
    /// session, or every session of the current working directory.
    pending_delete: Option<PendingSessionDelete>,
    /// Message captured while the one-time free-gateway prompt was open;
    /// replayed through `start_agent_loop` when the user opts in.
    pending_gateway_message: Option<String>,
    /// Images attached to the pending user prompt, to be sent with the next
    /// agent loop (transport-only).
    pub(crate) pending_user_images: Vec<aiface::connector::ImageBlock>,
    /// Original pasted locations for the images of the last submitted turn,
    /// used to retry as text-only if the provider rejects the image payload.
    pub(crate) last_image_sources: Vec<String>,
    /// Text of the last submitted prompt (for the image-failure retry path).
    pub(crate) last_submitted_msg: String,
    /// Whether the last submitted turn carried images.
    pub(crate) turn_had_images: bool,
    /// Whether an image-failure retry has already been attempted this turn.
    pub(crate) image_retry_done: bool,
    /// Gateway device sign-in in flight (opt-in accepted, token not stored
    /// yet). While set, no new recommendation is offered and the prompt is
    /// busy. Provider-neutral: Charm, GitHub Copilot, any offered gateway.
    gateway_signing_in: bool,
    /// The user declined the gateway recommendation this run: never ask
    /// again until the app restarts.
    gateway_declined: bool,
    /// The model picker currently on screen was opened BY the gateway
    /// `Authorized` event with a parked message waiting: when the picker
    /// resolves (commit or cancel) the message replays - never under the
    /// dialog (the original code sent it the same instant the picker
    /// opened, so the reply streamed with the default model).
    gateway_model_pick: bool,
    /// (tx, rx) for device sign-in outcomes (gateway offer OR ADD Provider
    /// Login button - the event's `origin` tells them apart) into the UI
    /// thread. The rx half is drained by [`App::pump_gateway_events`] once
    /// per frame.
    gateway_event_tx: tokio::sync::mpsc::UnboundedSender<gateway_recommendation::DeviceSignInEvent>,
    gateway_event_rx:
        tokio::sync::mpsc::UnboundedReceiver<gateway_recommendation::DeviceSignInEvent>,
    /// Whether a title has already been generated for the current session.
    /// Set to `false` when a new session is created; set to `true` after
    /// the async title generation task is spawned.
    title_generated: bool,
    /// The turn being finished was a Command-mode execution (the TUI as a
    /// plain terminal). The Done handler uses it to skip ALL LLM work -
    /// notably the async title generation - without latching
    /// [`Self::title_generated`], so a session that later receives real
    /// agent turns still gets its semantic title.
    command_mode_turn: bool,
    /// When set, the current Confirm dialog is asking about deleting a RAG database.
    #[cfg(feature = "embed")]
    pending_delete_db_name: Option<String>,
    /// Handle for the async URL fetch task, aborted on Esc.
    #[cfg(feature = "embed")]
    rag_fetch_handle: Option<tokio::task::JoinHandle<()>>,
    /// Handle for the async embed task, aborted on Esc.
    #[cfg(feature = "embed")]
    rag_embed_handle: Option<tokio::task::JoinHandle<()>>,

    // Mouse drag / selection tracking
    /// Position where the mouse was pressed down (for detecting drag selections).
    mouse_down_pos: Option<(u16, u16)>,
    /// Whether the current/last mouse press began inside the left panel
    /// (x < LEFT_PANEL_WIDTH). Checked on release so a text-selection drag
    /// that started in the chat can never act on the left panel (a stray
    /// click there could otherwise launch the editor).
    press_started_in_sidebar: bool,
    /// Whether the current left press began INSIDE the prompt area. A
    /// prompt drag keeps its owner for the whole gesture: the selection
    /// keeps extending while the pointer is over the prompt rows, and the
    /// release is consumed by the prompt's copy path instead of falling
    /// through to the chat's drag extraction (the old per-event re-derivation
    /// handed the drag to the chat the moment the pointer left the box, which
    /// destroyed every selection anchored at the prompt's tail).
    press_started_in_prompt: bool,
    /// Whether the last release was a drag (moved since the press). Set in
    /// the release handler, consulted by the left panel dispatch below it.
    release_was_drag: bool,
    /// Whether a drag-selection is in progress.
    mouse_drag_active: bool,
    /// User-dragged width of the right panel (0 = use the built-in default).
    right_panel_width: u16,
    /// Whether a drag on the right panel's left edge is in progress.
    right_panel_resizing: bool,
    /// Set when a mouse Up was a drag (even if it selected nothing), so the
    /// session click dispatch skips opening Message Actions.
    mouse_up_was_drag: bool,
    /// Test-only record of the last prompt-selection copy the mouse release
    /// performed: gesture tests assert the copied TEXT without touching the
    /// real (often absent, on CI) clipboard.
    #[cfg(test)]
    last_prompt_copy: Option<String>,
    /// A left press that began on the scroll-to-bottom pill: the matching
    /// release is swallowed so the chat content under the pill's row never
    /// sees the click (the pill is gone by then - the jump re-attached the
    /// bottom and the next frame cleared its hit rect).
    scroll_pill_pressed: bool,
    /// A left press that began on one of the prompt's control-band buttons:
    /// the matching release is swallowed (the button already fired on the
    /// press) so it can neither click nor blur the prompt.
    control_band_pressed: bool,
    /// A left press that began on the prompt's microphone button: the matching
    /// release is swallowed (the toggle already fired on the press).
    voice_button_pressed: bool,
    /// A left press that resolved a registration-panel field click: the
    /// matching release is swallowed so it cannot hit-test against the
    /// viewport that the press itself changed.
    form_field_pressed: bool,
    /// Visual highlight: anchor (sx,sy) and focus (x,y) - stored without normalisation
    /// so the renderer can apply flow-based selection highlighting (top line from `start_x`
    /// to end, bottom line from start to `end_x`, middle lines fully highlighted).
    drag_selection: Option<(u16, u16, u16, u16)>,

    // Auto-scroll on selection drag
    /// Direction of the Shortcuts dialog's drag auto-scroll (-1 up, 0 off,
    /// +1 down) and its per-frame row accumulator.
    shortcuts_auto_scroll_dir: i32,
    shortcuts_auto_scroll_accumulator: f64,
    /// When true, the render loop keeps running even without input events.
    live_requested: bool,
    /// Timestamp of the previous frame (for delta_time calculation).
    last_frame_time: std::time::Instant,
    /// Fractional 30 Hz animation tick, independent of the draw cadence.
    animation_tick_remainder: f64,
    prompt_eye: EyeMotion,
    prompt_eye_area: Option<Rect>,
    prompt_eye_pressed: bool,
    prompt_eye_mouse_at: Option<Instant>,
    /// Rate-limited resolver for the git branch shown in the session footer.
    branch_tracker: morpheus::git::branch::BranchTracker,
    /// Per-frame counter - rate-limits the PERF debug logs in the render hot
    /// path (bg_fill etc.) to one sample per ~60 frames (~1/sec) instead of
    /// one write per frame.
    perf_frame: u64,
    /// Last known mouse X position (for keyboard scroll targeting).
    last_mouse_x: u16,
    /// Last known mouse Y position (for keyboard scroll targeting).
    last_mouse_y: u16,
    /// Double-click detector for the `/agents` panes: the pane index the
    /// last left PRESS landed in plus its instant. A press inside the SAME
    /// pane within the double-click window toggles the pane's expansion
    /// (`agents_split::AgentsSplitState::toggle_maximized`) and disarms the
    /// detector; any other press re-arms it.
    last_pane_click: Option<(usize, Instant)>,
    /// Timestamp of last scroll wheel event (for debouncing rapid scrolls).
    last_scroll_time: Instant,
    /// Set after the external editor returned: the next frame must be a
    /// full repaint (the editor wrote arbitrary content over the screen).
    needs_full_redraw: bool,
    /// Whether the left panel is focused to receive scroll events.
    /// Set to true when the user clicks inside the left panel; false on outside clicks.
    sidebar_focused: bool,
    /// Clickable area of the header's back/escape button (None when not drawn).
    back_link_area: Option<Rect>,
    /// Version of the announced release (e.g. `0.1.2`), without the `v`
    /// prefix. `None` = up to date / no check result - the session footer
    /// then shows only the running version.
    update_latest_version: Option<String>,
    /// Raw git tag of the announced release (e.g. `v0.1.2`), exactly as
    /// published on GitHub - the value `spawn_update_pipeline` pins the
    /// installer script and `MORPHEUS_VERSION` to (kept verbatim: a tag
    /// published without the `v` prefix must survive reconstruction-free
    /// into the pipeline, reconstruction-free).
    update_latest_tag: Option<String>,
    /// Clickable area of the session footer's update button (`v0.1.2` in
    /// `v0.1.1 → v0.1.2`). Refreshed by every frame; None when not drawn.
    footer_update_area: Option<Rect>,
    /// Astra-style starfield flourish in the session header (see
    /// `component/sparkle.rs`). Session-router-only: armed per session id,
    /// drawn exclusively on blank cells of the header row.
    sparkle: SparkleState,
    /// Receiver for update-related background tasks: the boot-time GitHub
    /// release check and the completion of the update pipeline.
    update_event_rx: tokio::sync::mpsc::UnboundedReceiver<crate::update::UpdateEvent>,
    /// Sender half of [`Self::update_event_rx`], kept (and cloned) so the
    /// spawned update tasks can always send - dropped only with the app.
    update_event_tx: tokio::sync::mpsc::UnboundedSender<crate::update::UpdateEvent>,
    /// Changelog URL of the announced release (from the GitHub API response).
    /// Kept outside the banner so the view stays pure display state.
    update_changelog_url: Option<String>,
    /// Whether the terminal bell rings when an agent loop finishes.
    bell_enabled: bool,
    /// Test-only fixed terminal size. `Some(rect)` makes `terminal_size()`
    /// return it instead of querying the real console - mouse hit-testing
    /// tests must not depend on the ambient terminal's actual geometry
    /// (a `cargo test` run inside a 100x30 Windows Terminal would otherwise
    /// misplace dialogs whose click coordinates assume 80x24).
    #[cfg(test)]
    test_size_override: Option<Rect>,
}

impl App {
    pub fn new(cwd: String) -> Self {
        Self::initialize(cwd, true, None, SessionStore::new(), None)
    }

    pub(crate) fn new_for_launch(
        cwd: String,
        run_startup_services: bool,
        store: SessionStore,
        startup_session: Option<crate::types::Session>,
    ) -> Self {
        let catalog = run_startup_services.then(local_catalog::LocalCatalog::new);
        Self::initialize(cwd, run_startup_services, catalog, store, startup_session)
    }

    fn initialize(
        cwd: String,
        run_startup_services: bool,
        local_catalog: Option<local_catalog::LocalCatalog>,
        store: SessionStore,
        startup_session: Option<crate::types::Session>,
    ) -> Self {
        let mut state = AppState::new();
        state.working_directory = cwd.clone();

        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let (answer_tx, _answer_rx) = mpsc::unbounded_channel();
        let (perm_tx, _perm_rx) = mpsc::unbounded_channel();

        // Load session summaries derived from the immutable histories.
        // Full sessions are loaded lazily into the LRU cache on demand.
        let session_store = store.with_notify(event_tx.clone());
        if local_catalog.is_none() {
            state.session_summaries = session_store.list_sessions();
        }

        let theme_registry = ThemeRegistry::new();
        let setup = morpheus::setup::Setup::load();
        let current_station = setup.stations.default.clone();
        setup.native_transport.apply();
        // Captured before `setup` moves into the App: voice auto-generation is
        // enabled by config, and the state seeds its toggle from it.
        let voice_auto_generate = setup.tts.auto_generate;

        // Publish the user-registered ACP harnesses into the sub-agent
        // registry BEFORE any harness (or its tool description) is built:
        // the enum the model sees must match what `subagent_call` can
        // actually spawn. Bad entries never block startup - each invalid
        // stored registration is skipped with its own warning and the
        // working ones are still published (an all-or-nothing failure here
        // would disable every harness because one entry rotted).
        for error in morpheus_agents::acp::register_custom_agents_lossy(&setup.acp_agent_pairs()) {
            log::warn!("user-registered ACP agent skipped: {error}");
        }

        // Publish the user-registered custom providers into the connector
        // registry before any connector (or model listing) is built: the
        // model picker and every `Connector::new` resolve through the same
        // merged table. Bad entries never block startup - the registrar is
        // all-or-nothing by contract, so a single rotted entry surfaces as
        // one warning and the built-in registry keeps working.
        if let Err(error) = aiface::connector::register_custom_providers(
            setup
                .custom_provider_triples()
                .into_iter()
                .map(|(name, base_url, family)| (name, base_url, family.sdk_family()))
                .collect(),
        ) {
            log::warn!("user-registered providers not published: {error}");
        }

        // Load saved fallback chain from setup config
        let saved_fallbacks = fallback::load_fallbacks(&setup);
        let saved_prompt_corrector_fallbacks = fallback::load_prompt_corrector_fallbacks(&setup);
        let saved_issue_fallbacks = fallback::load_issue_fallbacks(&setup);

        // Load saved disabled tools for the scope persisted in setup.json
        // (project by default: `<cwd>/.morpheus-tools.json`; global: setup.json).
        let scope_is_global = setup.tools.is_global();
        let saved_disabled_tools =
            crate::routes::tools::load_disabled_tools(&setup, &cwd, scope_is_global);
        // Persisted tool-call mode overrides the env default for the session.
        let saved_tool_call_mode = crate::routes::tools::load_tool_call_mode(&setup);

        // Load saved theme from setup config, honoring the /background toggle:
        // when enabled the base background is swapped for a fully transparent
        // RGBA (alpha 0 → Color::Reset at draw time) so the terminal's own
        // background shows through.
        let transparent_background = setup.appearance.transparent_background;
        let theme = {
            let base = if setup.appearance.theme.is_empty() {
                theme_registry.default_theme().clone()
            } else {
                theme_registry
                    .get(&setup.appearance.theme)
                    .cloned()
                    .unwrap_or_else(|| theme_registry.default_theme().clone())
            };
            apply_background_preference(base, transparent_background)
        };

        let saved_bell = setup.appearance.bell_enabled;
        let saved_right_panel_width = setup.appearance.right_panel_width;

        // Restore the globally persisted agent mode (the last one the user
        // cycled to) so new sessions start in the mode they most likely
        // want again. Absent selection keeps the Build default.
        if let Some(mode) = setup.persisted_mode() {
            state.mode = mode;
        }

        // Restore the globally persisted model selection (the last one the
        // user picked) so new sessions start with it - a stored selection
        // wins over the env-var defaults. `auto` is a REAL selection the
        // picker persists deliberately with an empty provider: it restores
        // as-is (empty provider = fallback chain routes at send time). A
        // CONCRETE selection whose provider lost its credential (key
        // removed from the keyring, charm tokens forgotten) must NOT come
        // back as the live model: the footer would show a provider that
        // can no longer authenticate.
        let mut llm_config = LlmConfig {
            tool_call_mode: saved_tool_call_mode,
            ..LlmConfig::from_env()
        };
        if let Some(model) = setup.persisted_model() {
            let provider = setup.model.provider.clone();
            let still_credentialed =
                provider.is_empty() || crate::app::providers::provider_has_credential(&provider);
            if still_credentialed {
                llm_config.model = Some(model.to_string());
                llm_config.provider = provider;
                llm_config.reasoning = setup.model.reasoning.clone();
            }
        }

        // Propagate the persisted LSP switch to the process-wide flag the
        // harness consults when building language servers, and seed the app
        // state so the prompt footer reflects it even before the first agent
        // loop emits an LSP event.
        morpheus::harness::lsp::set_lsp_enabled(setup.lsp);
        state.lsp_available = setup.lsp;

        let usage_store = crate::usage::UsageStore::new();

        // Telemetry: resolve consent (setup.json flag + env override + CI
        // hard-off) and load the persistent install id. Every capture point
        // is gated on `telemetry.enabled()`; nothing records when off.
        let telemetry = morpheus::telemetry::Telemetry::resolve(setup.telemetry);
        let telemetry_install_id = run_startup_services
            .then(morpheus::telemetry::install_id)
            .flatten();

        // (tx, rx) for update-related background tasks, created here so both
        // halves can be moved into the struct below.
        let (update_event_tx, update_event_rx) = tokio::sync::mpsc::unbounded_channel();

        // (tx, rx) for Charm device sign-in outcomes (gateway recommendation
        // opt-in): the worker on the shared agent runtime sends Authorized /
        // Failed; the UI thread drains it once per frame.
        let (gateway_event_tx, gateway_event_rx) = tokio::sync::mpsc::unbounded_channel();

        if run_startup_services {
            // Both background jobs leave the existing UI or cached catalog
            // usable if the network is unavailable.
            tokio::runtime::Handle::current().spawn({
                let update_event_tx = update_event_tx.clone();
                async move {
                    let release = crate::update::fetch_latest_release().await;
                    let _ =
                        update_event_tx.send(crate::update::UpdateEvent::CheckFinished(release));
                }
            });
            tokio::runtime::Handle::current().spawn(async {
                if !aiface::connector::refresh_pricing_catalog(crate::usage::MODELS_DEV_CACHE_DIR)
                    .await
                {
                    log::info!("models.dev catalog refresh at boot failed; keeping cached copy");
                }
            });
        }

        // Records loaded from disk get fresh unique runtime ids (see
        // UsageStore::load) so they never collide in in-memory maps.
        let usage_records = usage_store.load();
        let usage_next_id = usage_records.len() as u64;

        let mut app = Self {
            hypercredit_balance: None,
            state,
            theme_registry,
            theme,
            transparent_background,
            session_view: SessionView::new(),
            // Restore the persisted wallpaper choice (path in setup.json).
            // Missing/invalid file falls back to the embedded default.
            wallpaper: match setup.appearance.wallpaper.as_str() {
                "off" => None,
                "" => crate::wallpaper::Wallpaper::embedded().ok(),
                path => crate::wallpaper::Wallpaper::from_path(std::path::Path::new(path))
                    .ok()
                    .or_else(|| crate::wallpaper::Wallpaper::embedded().ok()),
            },
            sparkle: SparkleState::new(),
            main_mirror_bridge: main_mirror::MirrorBridge::default(),
            pending_worktree_confirmation: None,
            worktree_agent_grant: false,
            pending_permission_request: None,
            internal_tools_view: {
                let mut v = InternalToolsView::new();
                v.disabled = saved_disabled_tools;
                v.global = scope_is_global;
                v
            },
            show_internal_tools: false,
            add_provider_view: AddProviderView::new(),
            show_add_provider: false,
            settings_view: SettingsView::new(),
            issues_view: crate::routes::issues::IssuesView::default(),
            issues_handoff: None,
            background_issue_turn: false,
            show_issues: false,
            download_view: DownloadView::new(),
            show_download: false,
            summarization_model_edit: None,
            pane_model_edit: None,
            show_settings: false,
            mcp_form_draft: None,
            router_view: {
                let mut rv = RouterView::new();
                rv.set_fallbacks(saved_fallbacks);
                rv.set_prompt_corrector_fallbacks(saved_prompt_corrector_fallbacks);
                rv.set_issue_fallbacks(saved_issue_fallbacks);
                rv
            },
            show_router: false,
            #[cfg(feature = "embed")]
            rag_view: crate::routes::rag::RagView::new(),
            #[cfg(feature = "embed")]
            show_rag: false,
            prompt_view: PromptView::new(),
            voice: crate::voice::VoiceState::default(),
            sidebar: SessionsView::new(),
            local_catalog,
            native_history: native_history::NativeHistory::default(),
            file_explorer: None,
            explorer_menu: None,
            explorer_statuses: StatusIndex::default(),
            explorer_git_watcher: None,
            dialog: DialogState::new(),
            permission_dialog: PermissionDialog::new(),
            question_dialog: QuestionDialog::new(),
            queue_choice_dialog: QueueChoiceDialog::new(),
            free_gateway_dialog: FreeGatewayRecommendationDialog::new(),
            keymap: KeyMap::default_vim(),
            config: TuiConfig::default(),
            toast_state: ToastState::new(),
            prompt_correction_active: false,
            prompt_correction_spinner: None,
            prompt_correction_task: None,
            prompt_correction_cancel: Arc::new(AtomicBool::new(false)),
            slash_menu: crate::ui::slash_menu::SlashMenu::new(),
            agent_config_edit: None,
            confidence_edit: None,
            manager_scope_edit: None,
            issues_setting_choices: None,
            primary_harness_choices: None,
            primary_config_edit: None,
            external_primary: None,
            external_primary_snapshot: None,
            external_primary_snapshot_loading: None,
            external_primary_pending_slash: None,
            external_primary_turn_start: None,
            agents_picker: crate::ui::agents_picker::AgentsPicker::new(),
            agents_split: None,
            parked_agents_split: None,
            agents_pane_epoch: 0,
            theme_dialog_original: None,
            model_dialog_original: None,
            reasoning_dialog_original: None,
            model_cache: crate::util::cache::StaleCache::new("cache", "model.json"),
            agents_model_picks: {
                // CLI parity for the panes' model picks: one global surface,
                // separate from setup.json (domain state, not morpheus config).
                // The data-dir override resolves the root (test isolation and
                // portability stay one knob); the store itself lives in the
                // sub-agent domain and takes the directory as an argument.
                let dir = morpheus::setup::data_dir_override().join("agents");
                morpheus_agents::model_picks::ModelPicks::new(&dir)
            },
            setup,
            current_station,
            telemetry,
            session_telemetry: morpheus::telemetry::session::SessionTelemetry::new(),
            telemetry_last_feature: None,
            telemetry_install_id,
            session_store,
            pending_delete: None,
            pending_gateway_message: None,
            pending_user_images: Vec::new(),
            last_image_sources: Vec::new(),
            last_submitted_msg: String::new(),
            turn_had_images: false,
            image_retry_done: false,
            gateway_signing_in: false,
            gateway_declined: false,
            gateway_model_pick: false,
            gateway_event_tx: gateway_event_tx.clone(),
            gateway_event_rx,
            title_generated: false,
            command_mode_turn: false,
            manual_compaction_active: false,
            manual_compaction_session_id: None,
            paste_burst: paste_burst::PasteBurstState::default(),
            replies: std::collections::HashMap::new(),
            #[cfg(feature = "embed")]
            pending_delete_db_name: None,
            #[cfg(feature = "embed")]
            rag_fetch_handle: None,
            #[cfg(feature = "embed")]
            rag_embed_handle: None,
            should_quit: false,
            tokio_handle: Handle::current(),
            event_tx,
            event_rx,
            answer_tx,
            perm_tx,
            queued_input: morpheus::harness::queued_input::QueuedInput::default(),
            awaiting_pane_reports: false,
            todo_wake_last_items: None,
            todo_wakes_left: crate::types::TODO_WAKE_BUDGET,
            todo_wake_in_flight: false,
            active_loop_session_id: None,
            deleted_loop_session_id: None,
            hovered_queue_row: None,
            queue_actions_grace_until: None,
            edit_hold_queue: None,
            next_request_in_flight: false,
            edit_requeue_hint: None,
            active_queue_actions_session: None,
            llm_config,
            stop_signal: Arc::new(AtomicBool::new(false)),
            terminal_focused: true,
            agent_spinner: None,
            speech: crate::speech::SpeechState::new(voice_auto_generate),
            agent_activity: crate::types::AgentActivity::Working,
            context_info: None,
            left_panel: Mode::default(),
            usage_period: crate::usage::UsagePeriod::default(),
            usage_records,
            usage_store,
            usage_next_id,
            mouse_down_pos: None,
            press_started_in_prompt: false,
            press_started_in_sidebar: false,
            release_was_drag: false,
            mouse_drag_active: false,
            right_panel_width: saved_right_panel_width,
            right_panel_resizing: false,
            mouse_up_was_drag: false,
            #[cfg(test)]
            last_prompt_copy: None,
            scroll_pill_pressed: false,
            control_band_pressed: false,
            voice_button_pressed: false,
            form_field_pressed: false,
            drag_selection: None,
            shortcuts_auto_scroll_dir: 0,
            shortcuts_auto_scroll_accumulator: 0.0,
            live_requested: false,
            last_frame_time: std::time::Instant::now(),
            animation_tick_remainder: 0.0,
            prompt_eye: EyeMotion::default(),
            prompt_eye_area: None,
            prompt_eye_pressed: false,
            prompt_eye_mouse_at: None,
            branch_tracker: morpheus::git::branch::BranchTracker::default(),
            perf_frame: 0,
            last_mouse_x: 0,
            last_mouse_y: 0,
            last_pane_click: None,
            last_scroll_time: Instant::now(),
            needs_full_redraw: false,
            sidebar_focused: false,
            back_link_area: None,
            update_latest_version: None,
            update_latest_tag: None,
            footer_update_area: None,
            update_event_rx,
            update_event_tx,
            update_changelog_url: None,
            bell_enabled: saved_bell,
            #[cfg(test)]
            test_size_override: None,
        };
        // The app must never be modeless: boot straight into a live session
        // (tests construct `App::new` directly, so the invariant lives here
        // rather than in `main`).
        if let Some(session) = startup_session {
            app.restore_session_at_startup(session);
        } else {
            app.start_new_session();
        }
        app
    }

    /// Welcome toast, shown only the first time the TUI runs: a marker
    /// file in the local data dir (`~/.local/share/morpheus/welcome`) records
    /// that it has already been displayed.
    pub fn show_welcome_toast(&mut self) {
        use crate::ui::toast::{ToastOptions, ToastVariant};
        use directories::BaseDirs;
        let marker = BaseDirs::new().map(|d| d.data_local_dir().join("morpheus/welcome"));
        let Some(marker) = marker.filter(|m| !m.exists()) else {
            return;
        };
        let _ = std::fs::create_dir_all(marker.parent().unwrap_or(&marker));
        let _ = std::fs::write(&marker, b"");
        self.toast_state.show(ToastOptions {
            title: Some("morpheus".to_string()),
            message: "Welcome!".to_string(),
            variant: ToastVariant::Info,
            duration_ms: 5000,
        });
    }

    /// Apply the `/background` preference to a theme: when the toggle is on,
    /// zero the alpha of the base background (keeping its RGB channels so
    /// luminance-based derivations keep working). At draw time the shared
    /// [`crate::theme::rgba_color`] maps alpha 0 to the terminal default.
    pub(in crate::app) fn themed(&self, t: &Theme) -> Theme {
        apply_background_preference(t.clone(), self.transparent_background)
    }

    /// Install a new active theme (honoring the background preference) and
    /// bump the render-cache generation so cached cells repaint. Every
    /// `self.theme` mutation must go through here - including previews and
    /// cancels in the theme dialog - or the toggle would silently drop.
    pub(in crate::app) fn set_theme(&mut self, t: &Theme) {
        self.theme = self.themed(t);
        self.config.theme_gen += 1;
        // Update the active spinner's colours to reflect the new theme
        if let Some(spinner) = &mut self.agent_spinner {
            spinner.update_theme(&self.theme);
        }
        if let Some(spinner) = &mut self.prompt_correction_spinner {
            spinner.update_theme(&self.theme);
        }
    }

    /// Apply the loop's current activity to the spinner label. The harness-
    /// event intake calls this as events arrive; a repeated activity is a
    /// no-op so streaming tokens don't churn the label. With no live spinner
    /// (loop just ended / session switched) only the tracked state changes -
    /// the next `start_agent_loop` labels a fresh spinner from it.
    pub(crate) fn set_agent_activity(&mut self, activity: crate::types::AgentActivity) {
        if self.agent_activity == activity {
            return;
        }
        self.agent_activity = activity;
        if let Some(spinner) = &mut self.agent_spinner {
            spinner.set_activity(activity);
        }
    }

    fn agent_spinner_active(&self) -> bool {
        self.any_agent_running()
            || agents_dispatch::either_split(&self.agents_split, &self.parked_agents_split)
                .is_some_and(
                    crate::routes::session::agents_split::AgentsSplitState::any_rehydrating,
                )
    }

    fn sync_agent_spinner(&mut self) {
        if !self.agent_spinner_active() {
            self.agent_spinner = None;
        } else if self.agent_spinner.is_none() {
            self.agent_spinner = Some(AgentSpinner::new(
                self.agent_activity.label(),
                &self.theme,
                self.setup.appearance.spinner,
            ));
        }
    }

    // RAG helper methods (cfg-gated at method level, always compiles)
    fn mode(&self) -> AppMode {
        if self.show_issues {
            return AppMode::Issues;
        }
        #[cfg(feature = "embed")]
        if self.show_rag {
            return AppMode::Rag;
        }
        if self.show_router {
            AppMode::Router
        } else if self.show_internal_tools {
            AppMode::InternalTools
        } else if self.show_add_provider {
            AppMode::AddProvider
        } else if self.show_settings {
            AppMode::Settings
        } else if self.show_download {
            AppMode::Download
        } else {
            AppMode::Session
        }
    }

    pub fn run(&mut self) -> io::Result<()> {
        let mut terminal = init_terminal()?;
        self.refresh_local_catalog();
        let mut pacer = FramePacer::default();

        'main: while !self.should_quit {
            // ESC sovereign: pre-render event check
            // During streaming, terminal.draw() can take hundreds of milliseconds.
            // Do a quick non-blocking poll for pending events BEFORE spending time
            // on rendering. If events are available, handle them via the full
            // handle_events() path (which is fast because event::poll() returns
            // immediately when events are already buffered). This ensures ESC and
            // other critical keys are processed with minimal latency.
            if self.live_requested && event::poll(Duration::from_millis(0))? {
                if self.handle_events()? {
                    break;
                }
                // An agent stop can still be set when the issues route opens.
                if !self.show_issues && self.stop_signal.load(Ordering::Relaxed) {
                    self.poll_events();
                    continue;
                }
            }

            // Wait for the next frame while still handling input immediately.
            // A costly transcript draw switches to 30 fps; light draws get 60.
            if self.live_requested {
                let deadline = self.last_frame_time + pacer.interval();
                loop {
                    let wait = deadline.saturating_duration_since(Instant::now());
                    if wait.is_zero() {
                        break;
                    }
                    if event::poll(wait)? && self.handle_events()? {
                        break 'main;
                    }
                    if !self.show_issues && self.stop_signal.load(Ordering::Relaxed) {
                        self.poll_events();
                        continue 'main;
                    }
                }
            }

            let now = std::time::Instant::now();
            let delta = now.duration_since(self.last_frame_time);
            self.last_frame_time = now;
            let delta_secs = delta.as_secs_f64();

            // Tick time-based UI with the REAL frame delta. Toast
            // auto-dismiss must track wall-clock time, not input events:
            // during the agent loop `handle_events()` is only reached when
            // input events are pending, so a fixed 50 ms tick there let
            // toasts outlive their programmed duration while streaming
            // (no input -> no ticks). Ticking on the measured delta keeps
            // the lifetime exact at any frame rate.
            self.toast_state.tick(delta.as_millis() as u64);

            // Voice playback: reap a finished player / receive a finished
            // synthesis and, on success, link the WAV into the session's
            // closure so it can be replayed from any later point.
            if let Some(finished) = self.speech.tick() {
                self.on_speech_finished(finished);
            }
            self.poll_voice_input();
            // Pane voices: reap finished players and surface synthesis
            // failures (a pane keeps its WAV locally, so success has
            // nothing to persist).
            let voice_errors: Vec<String> = [
                self.agents_split.as_mut(),
                self.parked_agents_split.as_mut(),
            ]
            .into_iter()
            .flatten()
            .flat_map(crate::routes::session::agents_split::AgentsSplitState::tick_voices)
            .collect();
            for error in voice_errors {
                self.toast_state.show(crate::ui::toast::ToastOptions {
                    title: Some("Voice".into()),
                    message: error,
                    variant: crate::ui::toast::ToastVariant::Warning,
                    duration_ms: 6000,
                });
            }

            // The /agents queue service: queued `agents_call` requests whose
            // pane freed (or idled all along) dispatch here - the frame tick
            // is the only guaranteed heartbeat, so a request can never wait
            // on a pane event that never comes while every pane idles.
            self.serve_agents_pane_stop_ops();
            if self.agents_split.is_some() || self.parked_agents_split.is_some() {
                self.serve_agents_pane_worktree_ops();
                self.serve_agents_pane_compact_ops();
                // The USER's per-pane queue is served BEFORE the agents' one:
                // a human waiting on a pane outranks an `agents_call` ask.
                self.serve_agents_pane_user_queues();
                self.serve_agents_pane_queues();
            }
            // The gate-free session-binding facts drain here too (unconditionally:
            // a fact may belong to a HIDDEN pane - no split owns it, the frame
            // tick is still the only guaranteed heartbeat). A no-op pass is
            // one empty-map lock; facts only exist while a pane turn is landing.
            self.absorb_pane_session_bindings();

            // Refresh the footer's git branch at its own rate-limited cadence
            // (the tracker internally throttles disk reads to twice a second).
            // The badge reports where the MAIN AGENT works, so it follows the
            // `/worktree` binding (unlike the session store root below, which
            // locates the session and must stay on the startup cwd).
            let agent_cwd = agents_dispatch::main_agent_effective_cwd(self);
            self.state.git_branch = self.branch_tracker.current(&agent_cwd.to_string_lossy());

            if self.needs_full_redraw {
                // The external editor scribbled over the screen: force a
                // complete repaint instead of a cell diff.
                self.needs_full_redraw = false;
                terminal.clear()?;
            }

            self.poll_local_catalog();
            let draw_started = Instant::now();
            // Synchronized Output (DEC 2026): the frame diff is emitted while
            // the terminal suppresses visual updates, so Windows Terminal (and
            // other conforming terminals) paints the WHOLE frame atomically
            // instead of applying escape sequences line-by-line - the visible
            // "gradual painting" during streaming on Windows. Unsupported
            // terminals ignore the marker, so this is safe everywhere.
            let _ = terminal.backend_mut().write_all(b"\x1b[?2026h");
            // `.map(|_| ())`: `draw` returns a `CompletedFrame` that borrows
            // the terminal - dropping it before the `EndSynchronizedUpdate`
            // write keeps the borrow checker (and the frame alive) happy.
            let draw_result = terminal
                .draw(|frame| {
                    self.render(frame, delta_secs);
                })
                .map(|_| ());
            let _ = terminal.backend_mut().write_all(b"\x1b[?2026l");
            let _ = terminal.backend_mut().flush();
            pacer.record_draw(draw_started.elapsed());
            draw_result?;

            if self.live_requested
                || self.session_view.pill_animating()
                || self
                    .agents_split
                    .as_ref()
                    .is_some_and(|split| split.pill_animating())
            {
                // When auto-scroll is active, don't block on event::poll.
                // Same for the scroll-to-bottom pill's slide/fade: it advances
                // per rendered frame, so blocking on input here would freeze
                // it half-drawn (the top-of-render live gate reads progress
                // BEFORE the frame that advances it, so it alone is one frame
                // late for the frame that first shows the pill).
                if event::poll(Duration::from_millis(8))? && self.handle_events()? {
                    break;
                }
            } else if self.handle_events_with_wait(self.idle_wait())? {
                break;
            }

            self.poll_events();
            // Windows paste-burst: no key arrived within the burst window →
            // the buffered paste lands atomically in the prompt (through the
            // normal `handle_paste` path) instead of trickling char by char.
            self.paste_burst_flush_if_due();
            self.pump_queued_messages();
            self.pump_agents_pane_queued_requests();
            self.pump_update_events();
            self.pump_gateway_events();
        }

        // The panes' live ACP sessions are closed with the app: dropping the
        // handles ends the supervisor loops and their harness processes.
        self.shutdown_agents_sessions();
        restore_terminal()?;
        Ok(())
    }

    /// The session view's content area: full terminal minus the open left panel
    /// and (in Session mode) the visible right panel. Shared by `render` and
    /// the mouse dispatch so click hit-testing uses the EXACT width the view
    /// rendered at - a wider mouse area would re-wrap every message, shifting
    /// `prefix_y` and making tool-box clicks land on the wrong row.
    fn session_main_area(&self, area: Rect) -> SessionArea {
        let sidebar_w = if self.sidebar.open && area.width >= MIN_WIDTH_FOR_LEFT_PANEL {
            self.left_panel_width()
        } else {
            0
        };
        let right_panel_w =
            if matches!(self.mode(), AppMode::Session) && self.right_panel_visible(area.width) {
                self.right_panel_width()
                    .min(area.width.saturating_sub(40))
                    .max(20)
            } else {
                0
            };
        SessionArea {
            main: Rect::new(
                area.x + sidebar_w,
                area.y,
                area.width.saturating_sub(sidebar_w + right_panel_w),
                area.height,
            ),
            sidebar_w,
            right_panel_w,
        }
    }

    /// The main content area for mouse/keyboard hit-testing on every
    /// non-session route (home, RAG, settings, …): full terminal minus the
    /// open left panel - the right panel only overlays Session mode.
    /// Mirrors the `main` rect of [`Self::session_main_area`] without the
    /// right-panel subtraction.
    fn main_content_area(&self, area: Rect) -> Rect {
        let sidebar_w = if self.sidebar.open && area.width >= MIN_WIDTH_FOR_LEFT_PANEL {
            self.left_panel_width()
        } else {
            0
        };
        Rect::new(
            area.x + sidebar_w,
            area.y,
            area.width.saturating_sub(sidebar_w),
            area.height,
        )
    }

    fn settings_route_area(&self, terminal: Rect) -> Rect {
        let main = self.main_content_area(terminal);
        Rect::new(
            main.x,
            main.y.saturating_add(1),
            main.width,
            main.height.saturating_sub(4),
        )
    }

    /// Width of the left panel. The usage dashboard and the file explorer
    /// share the sessions list's width, so geometry is consistent regardless
    /// of view. Shared by render and mouse dispatch for exact click
    /// hit-testing.
    fn left_panel_width(&self) -> u16 {
        LEFT_PANEL_WIDTH
    }

    /// Assemble the snapshot the usage dashboard renders. The session block
    /// comes from the live per-session records (each already carries the
    /// cost the provider reported); the spend-by-period block aggregates the
    /// full on-disk log.
    fn dashboard_data(&self) -> crate::left_panel::dashboard::DashboardData {
        use crate::usage::summarize;
        use std::time::{SystemTime, UNIX_EPOCH};

        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        // Iterate by reference - cloning the session's records every frame
        // (this panel repaints each frame while open) showed up as a
        // per-frame allocation proportional to the session's request count.
        let session_iter = || {
            self.usage_records
                .iter()
                .filter(|r| Some(r.session_id.as_str()) == self.state.current_session_id.as_deref())
        };
        let session_tokens = crate::usage::total_tokens_iter(session_iter());
        let session_cost = Self::sum_cost_iter(session_iter());

        let period = summarize(&self.usage_records, self.usage_period, now_ms);

        crate::left_panel::dashboard::DashboardData {
            session_tokens,
            session_cost,
            period_enum: self.usage_period,
            period,
        }
    }

    /// The usage records belonging to the current session.
    fn session_records(&self) -> Vec<crate::usage::UsageRecord> {
        let Some(sid) = self.state.current_session_id.as_deref() else {
            return Vec::new();
        };
        self.usage_records
            .iter()
            .filter(|r| r.session_id == sid)
            .cloned()
            .collect()
    }

    /// Total real cost (USD) of the current session's recorded API usage.
    ///
    /// `None` when no record resolved a price yet (no provider-reported cost
    /// and no catalog estimate) - a guessed `$0` is never reported.
    fn session_cost(&self) -> Option<f64> {
        let sid = self.state.current_session_id.as_deref()?;
        // Runs on the render hot path (header, every frame): iterate by
        // reference instead of cloning the session's records into a Vec.
        Self::sum_cost_iter(self.usage_records.iter().filter(|r| r.session_id == sid))
    }

    /// Sum the resolved costs of an iterator of records; `None` when none
    /// resolved.
    fn sum_cost_iter<'a, I>(records: I) -> Option<f64>
    where
        I: IntoIterator<Item = &'a crate::usage::UsageRecord>,
    {
        let mut total = 0.0;
        let mut has = false;
        for r in records {
            if let Some(c) = r.cost_usd {
                total += c;
                has = true;
            }
        }
        has.then_some(total)
    }

    /// Resolve a request's recorded cost as `(value, reported)`.
    ///
    /// The provider-reported REAL cost (`usage.cost`) is the ONLY source:
    /// it is recorded verbatim, never re-priced locally. When the provider
    /// does not report a cost the record stays `None` (unpriced) - the TUI
    /// no longer estimates spend from price tables: providers without cost
    /// reporting simply show no price (see
    /// `aiface::connector::supports_cost_reporting`).
    fn resolve_recorded_cost(reported_cost: Option<f64>) -> Option<f64> {
        reported_cost
    }

    /// Persist one real API request's usage for the current session.
    ///
    /// Cost policy: the REAL cost the provider reported in its usage object
    /// (`usage.cost` - OpenRouter, Charm Hyper, OpenCode Zen/Go) is recorded
    /// verbatim and is the ONLY price the dashboard ever shows. Providers
    /// that do not report a cost stay unpriced and are EXCLUDED from dollar
    /// totals - no models.dev estimate is applied anymore (estimates
    /// misrepresent gateway discounts/subscription rates; the provider is
    /// the only source of truth for its own billing).
    fn record_usage(
        &mut self,
        usage: aiface::connector::TokenUsage,
        provider: &str,
        model: &str,
        reported_cost: Option<f64>,
        reported_cost_credits: Option<f64>,
    ) {
        use std::time::{SystemTime, UNIX_EPOCH};

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        // Scope the record to the loop's OWNING session, exactly like every
        // other asynchronous event handler (ContextItemRecorded, Done, …):
        // a Usage event arrives while the user may have switched sessions,
        // and attributing it to the merely-VIEWED session puts
        // that loop's spend on the wrong session's dashboard - and `""` (the
        // old `unwrap_or_default`) made it vanish from every session block.
        let session_id = self
            .active_loop_session_id
            .clone()
            .or_else(|| self.state.current_session_id.clone())
            .unwrap_or_default();
        let id = self.usage_next_id;
        self.usage_next_id = self.usage_next_id.wrapping_add(1);

        let cost = Self::resolve_recorded_cost(reported_cost);

        let record = crate::usage::UsageRecord {
            id,
            ts,
            session_id,
            provider: provider.to_owned(),
            model: model.to_owned(),
            usage,
            cost_usd: cost,
            cost_credits: reported_cost_credits,
        };

        self.usage_records.push(record.clone());
        self.usage_store.append(&record);
    }

    // Telemetry capture points (plan §4). Every helper is a NO-OP while
    // consent is off; only allowlisted/aggregated data is retained - never
    // raw tool output, error text, paths or prompts (audit F01).

    /// Feature aggregate: a top-level screen was opened.
    fn telemetry_feature(&mut self, feature: morpheus::telemetry::schema::Feature) {
        if self.telemetry.enabled() {
            self.session_telemetry.record_feature(feature);
        }
    }

    /// Count route visits at the shared render boundary (keyboard and mouse).
    fn telemetry_view(&mut self) {
        use morpheus::telemetry::schema::Feature;
        if !self.telemetry.enabled() {
            return;
        }
        let feature = match self.mode() {
            AppMode::Session => Feature::Session,
            AppMode::InternalTools => Feature::Tools,
            AppMode::AddProvider => Feature::AddProvider,
            AppMode::Settings => Feature::Settings,
            AppMode::Download | AppMode::Issues => Feature::Other,
            AppMode::Router => Feature::Other,
            #[cfg(feature = "embed")]
            AppMode::Rag => Feature::Rag,
        };
        if self.telemetry_last_feature != Some(feature) {
            self.telemetry_feature(feature);
            self.telemetry_last_feature = Some(feature);
        }
        self.telemetry_mcp_count();
    }

    fn telemetry_mcp_count(&mut self) {
        if self.telemetry.enabled() {
            self.session_telemetry
                .set_mcp_server_count(self.setup.mcp.servers.len().min(u32::MAX as usize) as u32);
        }
    }

    /// Tool aggregate: one tool call dispatched.
    fn telemetry_tool_call(&mut self, tool: &str) {
        if self.telemetry.enabled() {
            self.session_telemetry.record_tool_call(tool);
        }
    }

    /// Error aggregate: a tool failed. The raw message is fingerprinted
    /// (xxh64) and discarded inside the accumulator; the source must be on
    /// the internal allowlist or the record is dropped.
    fn telemetry_tool_error(&mut self, raw_error: &str) {
        if self.telemetry.enabled() {
            self.session_telemetry.record_error(
                morpheus::telemetry::schema::ErrorCategory::ToolFailed,
                "harness::core",
                None,
                raw_error,
            );
        }
    }

    /// Usage aggregate: one served LLM request (allowlisted provider,
    /// hashed model, saturating token counters, provider-reported cost).
    fn telemetry_llm_usage(
        &mut self,
        provider: &str,
        model: &str,
        usage: &aiface::connector::TokenUsage,
        reported_cost: Option<f64>,
    ) {
        if self.telemetry.enabled() {
            self.session_telemetry.record_llm_request(provider, model);
            self.session_telemetry.record_usage(
                usage.total_input_tokens(),
                u64::from(usage.output_tokens),
                reported_cost,
            );
        }
    }

    /// Turn aggregate: one user submission starts an agent loop.
    fn telemetry_turn(&mut self) {
        if self.telemetry.enabled() {
            self.session_telemetry.record_turn();
        }
    }

    /// Telemetry shutdown: build + enqueue the session summary and flush the
    /// queue. Awaited from `main` AFTER the terminal is restored, so the
    /// bounded upload never races process exit and never blocks the render
    /// loop. No-op without consent; the flush itself re-checks consent and
    /// requires a configured ingest endpoint.
    pub(crate) async fn telemetry_shutdown(&mut self) {
        if !self.telemetry.enabled() {
            return;
        }
        self.telemetry_mcp_count();
        let Some(install_id) = self.telemetry_install_id.clone() else {
            return;
        };
        let Some(version) =
            morpheus::telemetry::events::AppVersion::validate(env!("CARGO_PKG_VERSION"))
        else {
            return;
        };
        // finish() consumes the accumulator - swap in a fresh one.
        let accumulator = std::mem::replace(
            &mut self.session_telemetry,
            morpheus::telemetry::session::SessionTelemetry::new(),
        );
        let envelope = morpheus::telemetry::events::EventEnvelope::new(
            morpheus::telemetry::schema::EventType::SessionSummary,
            &version,
            None,
            &install_id,
            None,
            morpheus::telemetry::events::OccurredAt::now(),
            morpheus::telemetry::events::EventPayload::SessionSummary(accumulator.finish()),
        );
        if let Some(envelope) = envelope {
            // enqueue re-validates and silently drops when disabled.
            self.telemetry.enqueue(&envelope);
        }
        // Upload through the facade: consent re-checked at call time,
        // hardened HTTPS-only client, unforgeable consent token (re-audit
        // C02). Without ingest configuration nothing leaves the machine.
        if let Some(config) = morpheus::telemetry::sink::SinkConfig::from_env() {
            self.telemetry.flush(&config).await;
        }
    }
    /// Ctrl+U: always open the left panel showing the usage dashboard. Not a
    /// toggle - pressing it again keeps showing the dashboard, so the user
    /// never has to know a matching "other" shortcut.
    fn show_dashboard(&mut self) {
        self.left_panel = Mode::Dashboard;
        self.sidebar.open = true;
        self.explorer_menu = None;
    }

    /// Ctrl+S and /sessions both open the left panel on the session history.
    fn show_session_history(&mut self) {
        self.left_panel = Mode::History;
        if self.native_history.source.is_some() {
            self.refresh_native_history();
        } else {
            self.refresh_local_catalog();
        }
        self.sidebar.open = true;
        self.explorer_menu = None;
    }

    /// Ctrl+F: always open the left panel showing the file explorer rooted
    /// at where the MAIN AGENT works (its `/worktree` checkout when pinned,
    /// the startup cwd otherwise). Not a toggle - same one-key-shows-it
    /// contract as Ctrl+U/Ctrl+S.
    fn show_file_explorer(&mut self) {
        self.left_panel = Mode::Explorer;
        self.sidebar.open = true;
        self.explorer_menu = None;
        if self.file_explorer.is_none() {
            // The explorer must browse the tree the agent edits: while
            // `/worktree` is pinned, rooting it at the startup cwd would show
            // a different checkout than the one turns read and write.
            let root = self.state.main_agent_cwd();
            let root = if root.is_dir() {
                root
            } else {
                // Placeholder/missing cwd (e.g. demo state): the process
                // cwd is the next-best explorer root.
                std::env::current_dir().unwrap_or(root)
            };
            self.file_explorer = Some(FileExplorerView::new(root));
            // The status colors need `git status` in the background; the
            // poller starts once, with the tree, and outlives panel
            // toggles.
            if self.explorer_git_watcher.is_none()
                && let Some(explorer) = self.file_explorer.as_ref()
            {
                self.explorer_git_watcher = Some(GitWatcher::start(explorer.root.clone()));
            }
        }
    }

    /// Open `path` in the configured terminal editor (Settings → Editor),
    /// falling back to the first of nvim → vim → nano found on `$PATH`.
    ///
    /// The editor temporarily takes over the terminal: raw mode, mouse
    /// capture and the alternate screen are torn down before spawning and
    /// re-established afterwards, so Morpheus resumes in exactly the state it
    /// had. When no editor can be launched (or the handover fails) this
    /// silently does nothing - the explorer remains useful for navigation.
    fn open_file_in_editor(&mut self, path: &std::path::Path) {
        let Some(command) = crate::util::editor::resolve_editor_command(&self.setup.editor) else {
            return;
        };
        // Command form "vim -u NONE": first token is the binary, the rest
        // are its arguments. The file path is always appended last.
        let mut tokens = command.split_whitespace();
        let Some(program) = tokens.next() else {
            return;
        };
        let args: Vec<String> = tokens.map(str::to_string).collect();

        // Hand the terminal over. A failed teardown means the editor could
        // not get a usable screen - skip the spawn, but re-establish the
        // TUI's own state so rendering continues from a known-good base.
        if restore_terminal().is_ok() {
            // "--" keeps the editor from parsing a file named like a flag.
            let launched = std::process::Command::new(program)
                .args(&args)
                .arg("--")
                .arg(path)
                .status();
            // A failed spawn (binary vanished since the check) stays silent
            // by design: no toast, no error - the explorer keeps working.
            let _ = launched;
        }

        // Take the terminal back no matter how the editor exited.
        if init_terminal().is_err() {
            // The TUI cannot be resumed safely (no raw mode / alt screen):
            // quit instead of rendering into a broken terminal.
            self.should_quit = true;
            return;
        }
        // The editor (or the failed teardown) left arbitrary content on the
        // screen: force the next frame to repaint everything.
        self.needs_full_redraw = true;
    }

    /// Tab/Shift+Tab on the dashboard: advance (or go back) through the
    /// period selector - day → week → month → year → total.
    fn cycle_usage_period(&mut self, forward: bool) {
        self.usage_period = if forward {
            self.usage_period.next()
        } else {
            self.usage_period.prev()
        };
    }

    /// Whether the voice controls belong on the transcript right now.
    ///
    /// Finalized answers keep their controls even while the agent works: the
    /// answers already closed are still replayable, and their audio does not
    /// depend on the turn in flight. Only the answer still streaming is
    /// withheld (see [`Self::streaming_answer_slot`]). Dialogs cover the
    /// transcript, and the /agents split replaces it, so neither paints
    /// controls. The renderer and the mouse hit-test read this same predicate.
    pub(crate) fn speech_controls_visible(&self) -> bool {
        self.speech.is_visible()
            && self.agents_split.is_none()
            && !self
                .parked_agents_split
                .as_ref()
                .is_some_and(crate::routes::session::agents_split::AgentsSplitState::any_running)
            && !self.question_dialog.visible
            && !self.permission_dialog.visible
            && !self.queue_choice_dialog.visible
            && !self.free_gateway_dialog.visible
    }

    /// The slot of the answer still streaming in the viewed session, if any.
    ///
    /// Its voice controls are withheld until the turn finalizes: speaking a
    /// half-written answer would synthesize the partial text. A stream that
    /// belongs to another session (a background loop) suppresses nothing here.
    pub(crate) fn streaming_answer_slot(&self) -> Option<usize> {
        let session_id = self.state.current_session_id.as_deref()?;
        let message_id = self.replies.get(session_id)?.streaming_message_id()?;
        self.state
            .current_session()?
            .messages
            .iter()
            .position(|message| &message.id == message_id)
    }

    /// Point the voice controls at the current session's answers.
    ///
    /// Every closure's persisted `audio` link is read from the stored
    /// context, so reopening a session after a restart still shows the
    /// controls (and can replay any of the files) without regenerating them.
    pub(crate) fn refresh_speech_targets(&mut self) {
        let Some(session_id) = self.state.current_session_id.clone() else {
            self.speech.clear_targets();
            return;
        };
        let context = self.session_store.load_context(&session_id);
        let targets = self
            .state
            .current_session()
            .map(|session| speech_targets(&session.messages, context.as_ref()))
            .unwrap_or_default();
        self.speech.set_targets(&session_id, targets);
    }

    /// Start (or replay) the tail's audio on demand. The Speak button and
    /// Ctrl+Y both land here.
    pub(crate) fn speak_tail(&mut self) {
        self.speech.speak_tail(&self.session_store);
    }

    /// Speak the focused `/agents` pane's last report. `false` when no pane
    /// holds the focus or has an answer to speak, so the caller can fall
    /// back to the main session's tail.
    pub(crate) fn speak_agents_pane_tail(&mut self) -> bool {
        let store = &self.session_store;
        self.agents_split
            .as_mut()
            .is_some_and(|split| split.speak_focused_tail(store))
    }

    /// `/voice`: toggle background generation and persist the choice.
    pub(crate) fn toggle_voice_auto(&mut self) {
        let auto_generate = !self.speech.auto_generate();
        self.speech.set_auto_generate(auto_generate);
        self.setup.tts.auto_generate = auto_generate;
        self.setup.save();
        self.toast_state.show(crate::ui::toast::ToastOptions {
            title: Some("Voice".into()),
            message: if auto_generate {
                "Automatic generation enabled - every final answer gets audio.".into()
            } else {
                "Automatic generation disabled - use the Speak button.".into()
            },
            variant: crate::ui::toast::ToastVariant::Info,
            duration_ms: 4000,
        });
    }

    /// A synthesis finished: persist the WAV link into the closure (so any
    /// part of the timeline can be replayed later) and surface failures.
    fn on_speech_finished(&mut self, finished: crate::speech::SpeechFinished) {
        if let Some(error) = finished.error.as_deref() {
            self.toast_state.show(crate::ui::toast::ToastOptions {
                title: Some("Voice".into()),
                message: error.to_owned(),
                variant: crate::ui::toast::ToastVariant::Warning,
                duration_ms: 6000,
            });
        }
        let (Some(wav), Some(closure_id)) = (finished.wav, finished.closure_id) else {
            return;
        };
        let Some(mut context) = self.session_store.load_context(&finished.session_id) else {
            return;
        };
        if !context.set_closure_audio(closure_id, wav.to_string_lossy().into_owned()) {
            return;
        }
        if let Some(session) = self.state.session_cache.get_mut(&finished.session_id) {
            self.session_store
                .save_session_async_with_context(session, context);
        }
    }

    /// Whether the cursor rests on the prompt's control band - its only
    /// focus, and what lifts it to its full height. The band's footprint
    /// comes from the prompt module so the layout reserved here and the
    /// chrome painted there can never disagree.
    pub(super) fn prompt_band_hovered(&self) -> bool {
        self.compute_prompt_area().is_some_and(|area| {
            crate::component::prompt::control_band_contains(
                area,
                self.last_mouse_x,
                self.last_mouse_y,
            )
        })
    }

    /// Height of the prompt's control band (`0` while the prompt is
    /// hidden): short at rest, full height while the cursor is on it. The
    /// band is chrome of the prompt, so every geometry helper that anchors
    /// rows ABOVE the prompt (transcript end, spinner, pending strip, pill)
    /// must step over it; the prompt box itself never moves.
    pub(super) fn prompt_band_h(&self) -> u16 {
        let hidden = self.question_dialog.visible
            || self.permission_dialog.visible
            || self.queue_choice_dialog.visible
            || self.free_gateway_dialog.visible;
        if matches!(self.mode(), AppMode::Session) && !hidden {
            crate::component::prompt::control_band_height(self.prompt_band_hovered())
        } else {
            0
        }
    }

    /// The session transcript viewport (shared by render and the mouse
    /// dispatch): the main area minus header, prompt, spinner and question
    /// rows. Used for click hit-testing AND hover tracking so both map
    /// cursor positions with the exact geometry the view rendered at.
    fn session_viewport_area(&self) -> Rect {
        let area = self.terminal_size();
        let SessionArea {
            main: main_area, ..
        } = self.session_main_area(area);
        let footer_y = main_area.bottom().saturating_sub(1);
        let prompt_budget = footer_y
            .saturating_sub(area.y + 1)
            .saturating_sub(MIN_PROMPT_RESERVE_ROWS);
        let (_, prompt_width, _) = self.prompt_horizontal_layout(main_area, false);
        let prompt_h = self
            .prompt_view
            .required_height(prompt_width, prompt_budget);
        let question_h = if self.question_dialog.visible {
            self.question_dialog
                .required_height(main_area.width.saturating_sub(4))
        } else {
            0
        };
        // Same predicate the renderer uses for the visible spinner row: the
        // /agents split keeps the spinner alive while ANY pane streams, and
        // the mouse geometry must match what was drawn (a 1-row drift here
        // skews every hit-test below the panes). A rehydrating pane counts
        // too - its replay streams through the same layout contract.
        let agent_spinner_active = self.agent_spinner_active();
        let voice_spinner_active = self.voice.is_active() && !agent_spinner_active;
        let correction_spinner_active =
            self.prompt_correction_active && !agent_spinner_active && !voice_spinner_active;
        let spinner_h = u16::from(
            (agent_spinner_active || voice_spinner_active || correction_spinner_active)
                && !self.question_dialog.visible,
        );
        let prompt_area_y = footer_y.saturating_sub(prompt_h);
        // The spinner and the question dialog ride above the control band,
        // never on it - its rows belong to the prompt.
        let prompt_top_y = prompt_area_y.saturating_sub(self.prompt_band_h());
        let spinner_area_y = prompt_top_y.saturating_sub(spinner_h);
        let question_h = question_h.min(spinner_area_y.saturating_sub(area.y + 1));
        let question_area_y = spinner_area_y.saturating_sub(question_h);
        let session_bottom = question_area_y;
        Rect::new(
            main_area.x,
            area.y + 1,
            main_area.width,
            session_bottom.saturating_sub(area.y + 1),
        )
    }
    /// Whether the right panel occupies the screen right now.
    ///
    /// - NORMAL mode (no `/agents` split): the shared content/width/
    ///   user-hidden predicate - unchanged behavior.
    /// - `/agents` mode: the panel shows ONLY when the main-agent mirror
    ///   was explicitly opened (Ctrl+P). There is NO auto-open trigger in
    ///   agent mode, and while the mirror is open it is the panel's SOLE
    ///   OWNER: `count_sections` hides every normal-mode section (todo,
    ///   bash) and the Subagent section renders exactly the mirror window.
    ///   Because opening the mirror IS an explicit "show the panel", it also
    ///   overrides a `user_hidden` flag set by an earlier Ctrl+P in normal
    ///   chat (the flag is left untouched, so leaving the mode restores the
    ///   normal-mode panel state verbatim).
    ///   Closing the mirror (Ctrl+P again, or the mode parking/closing)
    ///   removes the mirror and restores the panel exactly as it is today.
    ///
    /// Render (via `session_main_area`) and every mouse hit-test route
    /// through THIS predicate, so the drawn layout and the hit geometry
    /// can never disagree about the panel's presence.
    /// Effective right-panel width: the user-dragged value when set, else the
    /// built-in default. Clamped to a sane minimum so a drag can never
    /// collapse the panel into nothing.
    pub(crate) fn right_panel_width(&self) -> u16 {
        let w = if self.right_panel_width > 0 {
            self.right_panel_width
        } else {
            crate::routes::session::right_panel::RIGHT_PANEL_WIDTH
        };
        w.max(20)
    }

    pub(crate) fn right_panel_visible(&self, terminal_width: u16) -> bool {
        if self.agents_split.is_some() {
            // Agent mode: explicit open only, and the mirror must exist -
            // the pane mirrors alone (bound windows in the shared list)
            // never summon the panel over the split screen.
            return self.main_mirror_open()
                && should_show_right_panel(terminal_width, &self.state.right_panel);
        }
        should_show_right_panel(terminal_width, &self.state.right_panel)
    }

    /// Check if a mouse x-coordinate is within the right panel area - and
    /// the panel is actually VISIBLE (content + width + not user-hidden via
    /// Ctrl+P + no `/agents` split owning the main area). When hidden, its
    /// band belongs to the chat, so scroll/click events there must fall
    /// through to the chat instead of being swallowed.
    fn is_in_right_panel(&self, x: u16) -> bool {
        let terminal_size = self.terminal_size();
        if !self.right_panel_visible(terminal_size.width) {
            return false;
        }
        let right_panel_x = terminal_size.width.saturating_sub(
            self.right_panel_width()
                .min(terminal_size.width.saturating_sub(40))
                .max(20),
        );
        x >= right_panel_x
    }

    /// Vertical layout of the prompt for the session screen. An empty
    /// session centers the prompt vertically (the wallpaper fills the space
    /// behind it); once the transcript has content the prompt stays
    /// bottom-anchored above the footer. Shared by the renderer (`render.rs`)
    /// and the mouse hit-testing helpers below so clicks always land on the
    /// row that was actually drawn.
    fn prompt_vertical_layout(
        top_y: u16,
        footer_y: u16,
        prompt_h: u16,
        is_empty_session: bool,
    ) -> u16 {
        let header_y = top_y + 1;
        let available = footer_y.saturating_sub(header_y);
        if is_empty_session && prompt_h > 0 && prompt_h <= available {
            header_y + (available - prompt_h) / 2
        } else {
            footer_y.saturating_sub(prompt_h)
        }
    }

    fn prompt_horizontal_layout(&self, main_area: Rect, raised: bool) -> (u16, u16, u16) {
        let full_width = main_area.width.saturating_sub(4);
        if raised {
            let width = EMPTY_SESSION_PROMPT_MIN_WIDTH
                .max((main_area.width as f64 * EMPTY_SESSION_PROMPT_RATIO) as u16)
                .min(full_width);
            return (main_area.x + (main_area.width - width) / 2, width, 0);
        }

        let avatar_space = if full_width >= 46
            && main_area.height >= 10
            && self
                .state
                .current_session()
                .is_some_and(|session| !session.messages.is_empty())
        {
            prompt_avatar::WIDTH + 2
        } else {
            0
        };
        (
            main_area.x + 2 + avatar_space,
            full_width - avatar_space,
            avatar_space,
        )
    }

    fn compute_prompt_area(&self) -> Option<Rect> {
        if !matches!(self.mode(), AppMode::Session) {
            return None;
        }
        // When an inline dialog is visible the prompt is hidden (like
        // OpenCode). Without the free-gateway/queue-choice gates the
        // layout helper still returns the PHANTOM prompt rect it would
        // have had - bottom-anchored over the dialog's code/URL rows -
        // and the mouse prompt-click branch steals presses meant for the
        // dialog's copyable regions.
        if self.question_dialog.visible
            || self.permission_dialog.visible
            || self.queue_choice_dialog.visible
            || self.free_gateway_dialog.visible
        {
            return None;
        }
        let area = self.terminal_size();
        let sidebar_w = if self.sidebar.open && area.width >= MIN_WIDTH_FOR_LEFT_PANEL {
            self.left_panel_width()
        } else {
            0
        };

        let right_panel_w =
            if matches!(self.mode(), AppMode::Session) && self.right_panel_visible(area.width) {
                self.right_panel_width()
                    .min(area.width.saturating_sub(40))
                    .max(20)
            } else {
                0
            };

        let main_area = Rect::new(
            area.x + sidebar_w,
            area.y,
            area.width.saturating_sub(sidebar_w + right_panel_w),
            area.height,
        );
        let footer_y = main_area.bottom().saturating_sub(1);

        // Same predicate the renderer uses: the /agents split suppresses the
        // landing treatment (full-width prompt, no centered logo), so the
        // mouse geometry must see the split too - a click on the rendered
        // full-width prompt would otherwise land outside the phantom
        // narrow rect and never focus the prompt.
        let is_empty_session = self.agents_split.is_none()
            && self
                .state
                .current_session()
                .is_none_or(|s| s.messages.is_empty());

        let (prompt_area_x, prompt_area_w, _) =
            self.prompt_horizontal_layout(main_area, is_empty_session);

        // Same responsive budget as `render()` so mouse mapping matches the
        // actually-rendered prompt height on every screen size.
        let prompt_budget = footer_y
            .saturating_sub(area.y + 1)
            .saturating_sub(MIN_PROMPT_RESERVE_ROWS);
        let prompt_h = self
            .prompt_view
            .required_height(prompt_area_w, prompt_budget);

        // Shared with `render()` so mouse mapping matches the drawn layout,
        // including the empty-session centered prompt.
        let prompt_area_y =
            Self::prompt_vertical_layout(area.y, footer_y, prompt_h, is_empty_session);

        Some(Rect::new(
            prompt_area_x,
            prompt_area_y,
            prompt_area_w,
            prompt_h,
        ))
    }

    /// Compute the pending-queued-messages strip rectangle (same calculation
    /// as in `render()`): the rows above the prompt, growing upward from it.
    /// Shared by hover tracking and click hit-testing so both map cursor
    /// positions onto the exact rows that were drawn.
    pub(super) fn compute_pending_queues_area(&self) -> Option<Rect> {
        if !matches!(self.mode(), AppMode::Session) {
            return None;
        }
        // When an inline dialog covers the prompt region, the pending rows
        // are not rendered (matches the `hide_prompt_and_spinner` logic in
        // `render()`, which also hides the strip behind the recommendation
        // dialog).
        if self.question_dialog.visible
            || self.permission_dialog.visible
            || self.queue_choice_dialog.visible
            || self.free_gateway_dialog.visible
        {
            return None;
        }
        let area = self.terminal_size();
        let SessionArea {
            main: main_area, ..
        } = self.session_main_area(area);
        // Rows are word-wrapped, so a single queued message may occupy
        // several visual lines - count the same rows the renderer draws.
        // The layout already carries each message's own internal padding
        // (one pad row above and below its text), so the strip height is
        // simply the number of layout rows. Empty queues still reserve
        // nothing.
        let pending_w = main_area.width.saturating_sub(4);
        let pending_h = self
            .state
            .current_pending_queues()
            .map_or(0, |q| App::pending_queue_layout(q, pending_w).len() as u16);
        if pending_h == 0 {
            return None;
        }
        let footer_y = main_area.bottom().saturating_sub(1);

        // Same predicate the renderer uses (see compute_prompt_area): the
        // split suppresses the landing treatment, so the strip must anchor
        // to the full-width prompt the split actually renders.
        let is_empty_session = self.agents_split.is_none()
            && self
                .state
                .current_session()
                .is_none_or(|s| s.messages.is_empty());
        let (_, prompt_area_w, _) = self.prompt_horizontal_layout(main_area, is_empty_session);

        // Same responsive budget as `render()` so mouse mapping matches the
        // actually-rendered prompt height on every screen size.
        let prompt_budget = footer_y
            .saturating_sub(area.y + 1)
            .saturating_sub(MIN_PROMPT_RESERVE_ROWS);
        let prompt_h = self
            .prompt_view
            .required_height(prompt_area_w, prompt_budget);

        // Shared with `render()` so the strip grows upward from the exact row
        // the prompt is drawn at, including the empty-session centered prompt.
        let prompt_area_y =
            Self::prompt_vertical_layout(area.y, footer_y, prompt_h, is_empty_session);

        // Same clamp as `render()`: the wrapped strip never covers the header
        // and never sits on the prompt's control band.
        let prompt_top_y = prompt_area_y.saturating_sub(self.prompt_band_h());
        let pending_h = pending_h.min(prompt_top_y.saturating_sub(area.y + 1));
        let pending_area_y = prompt_top_y.saturating_sub(pending_h);
        Some(Rect::new(
            main_area.x + 2,
            pending_area_y,
            main_area.width.saturating_sub(4),
            pending_h,
        ))
    }

    fn terminal_size(&self) -> Rect {
        // Test injection first: hit-testing tests must be deterministic
        // regardless of the console `cargo test` happens to run inside.
        #[cfg(test)]
        if let Some(rect) = self.test_size_override {
            return rect;
        }
        // We don't store the terminal size, but ratatui's Terminal::size is not accessible here.
        // Use a reasonable fallback: assume crossterm's terminal size.
        let (w, h) = crossterm::terminal::size().unwrap_or((80, 24));
        Rect::new(0, 0, w, h)
    }

    /// Test-only: pin the terminal geometry used by every mouse hit-test.
    #[cfg(test)]
    pub(crate) fn set_test_size(&mut self, width: u16, height: u16) {
        self.test_size_override = Some(Rect::new(0, 0, width, height));
    }

    fn terminal_height(&self) -> u16 {
        self.terminal_size().height
    }
}

/// The visible final text of an assistant message: the last real (non
/// synthetic) text part, which is the answer its closure carries.
fn final_answer_text(message: &crate::types::Message) -> Option<String> {
    if message.role != crate::types::MessageRole::Assistant {
        return None;
    }
    message.parts.iter().rev().find_map(|part| match part {
        crate::types::Part::Text(text) if !text.synthetic && !text.text.trim().is_empty() => {
            Some(text.text.clone())
        }
        _ => None,
    })
}

/// The answers of `messages` the voice controls attach to: every closure whose
/// audio was persisted, plus the tail (which can be generated on demand).
///
/// Closures and assistant messages are matched by their final text: the
/// context keeps the audio link, the transcript keeps the display rows. A
/// closure is paired at most once, so a repeated answer still gets its own
/// controls.
fn speech_targets(
    messages: &[crate::types::Message],
    context: Option<&morpheus::harness::ContextManagerState>,
) -> Vec<crate::speech::VoiceTarget> {
    let mut closures = context
        .map(morpheus::harness::ContextManagerState::audible_closures)
        .unwrap_or_default();
    let mut targets = Vec::new();
    for (slot, message) in messages.iter().enumerate() {
        let Some(text) = final_answer_text(message) else {
            continue;
        };
        let Some(index) = closures
            .iter()
            .position(|(_, content, _)| content.trim() == text.trim())
        else {
            continue;
        };
        let (id, _, audio) = closures.remove(index);
        targets.push(crate::speech::VoiceTarget {
            slot,
            closure_id: Some(id),
            text,
            audio: Some(std::path::PathBuf::from(audio)),
        });
    }

    // The tail keeps its controls even before any audio exists, so the user
    // can ask for it on demand and watch the generation spinner there.
    let tail = messages
        .iter()
        .enumerate()
        .rev()
        .find_map(|(slot, message)| final_answer_text(message).map(|text| (slot, text)));
    if let Some((slot, text)) = tail
        && !targets.iter().any(|target| target.slot == slot)
    {
        let closure = context
            .and_then(morpheus::harness::ContextManagerState::last_closure_audio)
            .filter(|(_, content, _)| content.trim() == text.trim());
        let (closure_id, audio) = match closure {
            Some((id, _, audio)) => (Some(id), audio),
            None => (None, None),
        };
        targets.push(crate::speech::VoiceTarget {
            slot,
            closure_id,
            text,
            audio: audio.map(std::path::PathBuf::from),
        });
    }

    targets.sort_by_key(|target| target.slot);
    targets
}

// Embedding helpers (feature-gated)

#[cfg(test)]
#[path = "../bench/bench_e2e.rs"]
mod bench_e2e;
#[cfg(test)]
#[path = "../bench/probe_drain.rs"]
mod probe_drain;
#[cfg(test)]
#[path = "../bench/probe_real.rs"]
mod probe_real;
#[cfg(test)]
#[path = "../bench/stress_rebuild.rs"]
mod stress_rebuild;
#[cfg(test)]
#[path = "../bench/stress_streaming.rs"]
mod stress_streaming;
