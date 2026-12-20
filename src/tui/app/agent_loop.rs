use std::io;
use std::io::Write as _;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use tokio::sync::mpsc;

use super::App;
use crate::component::any_spinner::AnySpinner as AgentSpinner;
use crate::routes::session::queue_choice::QueueTarget;
use crate::types::SessionStatus;
use morpheus::harness::HarnessEvent;
use morpheus::session::{
    execution::{PrimaryHarness, PrimaryRewind},
    external::{ExternalMetadata, ExternalPrimary, ExternalPrompt},
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct PrimarySnapshotKey {
    pub(super) session_id: String,
    pub(super) harness: PrimaryHarness,
    pub(super) workspace: std::path::PathBuf,
}

#[derive(Clone)]
pub(super) struct PrimaryExternalSnapshot {
    pub(super) key: PrimarySnapshotKey,
    pub(super) metadata: Arc<ExternalMetadata>,
}

#[derive(Clone)]
pub(super) struct PendingPrimarySlash {
    pub(super) key: PrimarySnapshotKey,
    pub(super) command: crate::ui::slash_menu::SlashCommand,
    pub(super) input: String,
}

pub(super) struct PrimaryExternalConnection {
    session_id: String,
    harness: PrimaryHarness,
    workspace: std::path::PathBuf,
    manager: Option<morpheus::mcp_server::ManagerEndpoint>,
    live: ExternalPrimary,
}

impl Drop for PrimaryExternalConnection {
    fn drop(&mut self) {
        self.live.shutdown();
    }
}

impl PrimaryExternalConnection {
    pub(super) fn revoke_manager(&self) {
        if let Some(manager) = &self.manager {
            manager.revoke();
        }
    }

    pub(super) fn manager_discovery(&self) -> Option<bool> {
        self.manager
            .as_ref()
            .map(morpheus::mcp_server::ManagerEndpoint::tools_discovered)
    }
}

/// Grace window granted to the user when a Queue Actions box is opened:
/// during the next 5 seconds the TUI may not hand the next queued message
/// to the running loop nor auto-start a new one, giving the user time to
/// edit or delete a message that sits ahead of the effective send order.
pub(super) use morpheus::harness::queued_input::QUEUED_ACTIONS_GRACE as QUEUE_ACTIONS_GRACE;

/// One tokio runtime for the whole process, shared by the agent loop, the
/// Command-mode executor and background device sign-ins (gateway
/// recommendation): the LSP singleton's ingestion/auto-discovery tasks and
/// the language servers' transport tasks must outlive individual turns -
/// a per-turn runtime would kill them (and, via `kill_on_drop`, the server
/// processes) the moment a turn ends. It lives in the library's harness
/// assembly (`morpheus::assembly`) and is re-exported here for the TUI's own
/// spawners.
pub(super) use morpheus::assembly::AGENT_RUNTIME;

#[cfg(test)]
pub(super) use morpheus::github::issues::guard_harness as github_report_harness;

impl App {
    pub(in crate::app) fn ensure_harness_session(&mut self) -> Result<(), String> {
        if self.state.current_session().is_none() {
            let (id, created_at) = self
                .session_store
                .claim_fresh_session_id()
                .ok_or("Could not create a session.")?;
            let title = crate::session::store::format_session_timestamp(created_at);
            self.state.add_empty_session(id.clone(), title, created_at);
            self.state.current_session_id = Some(id);
        }
        Ok(())
    }

    pub(in crate::app) fn select_primary_harness(&mut self, harness: PrimaryHarness) {
        if self.state.status == SessionStatus::Working
            || self.manual_compaction_active
            || self
                .state
                .current_pending_queues()
                .is_some_and(|queues| !queues.is_empty())
        {
            self.primary_harness_notice(
                "Finish the current turn and queued prompts before changing harness.",
            );
            return;
        }
        if self
            .agents_split
            .as_ref()
            .and_then(|split| split.focused_pane())
            .is_some()
        {
            return;
        }
        use morpheus::session::native_history::Source;
        if let Some(source) = Source::from_harness(&harness) {
            if self
                .state
                .current_session_id
                .as_deref()
                .and_then(Source::for_session_id)
                == Some(source)
            {
                self.show_native_history(Some(source));
            } else {
                self.start_native_history_draft(source);
            }
            self.left_panel = crate::left_panel::Mode::History;
            self.sidebar.open = true;
            return;
        }
        if self
            .state
            .current_session_id
            .as_deref()
            .and_then(Source::for_session_id)
            .is_some()
        {
            self.return_to_local_history(&harness);
            if harness == PrimaryHarness::Morpheus
                || self
                    .state
                    .current_session_id
                    .as_deref()
                    .and_then(Source::for_session_id)
                    .is_some()
            {
                return;
            }
        }
        if let Err(error) = self.ensure_harness_session() {
            self.primary_harness_notice(&error);
            return;
        }
        let mode = morpheus::session::execution::primary_mode_for_harness(
            self.state.mode,
            harness != PrimaryHarness::Morpheus,
        );
        let Some(session) = self.state.current_session_mut() else {
            return;
        };
        if session.execution.primary_harness == harness {
            return;
        }
        session.execution.primary_harness = harness;
        session.execution.primary_mode = Some(mode);
        self.external_primary = None;
        self.external_primary_snapshot = None;
        self.external_primary_snapshot_loading = None;
        self.external_primary_pending_slash = None;
        self.session_store.save_session(session);
        let id = session.id.clone();
        self.state.mode = mode;
        self.state.ensure_session_summary(&id);
        self.sync_agents_pane_registry();
        super::agents_dispatch::sync_slash_source(self);
    }

    pub(in crate::app) fn primary_harness_notice(&mut self, message: &str) {
        self.toast_state.show(crate::ui::toast::ToastOptions {
            title: Some("Primary harness".into()),
            message: message.into(),
            variant: crate::ui::toast::ToastVariant::Warning,
            duration_ms: 4000,
        });
    }

    pub(super) fn external_primary_agent(&self) -> Option<&str> {
        let session = self.state.current_session()?;
        match &session.execution.primary_harness {
            PrimaryHarness::External { agent, .. } => Some(agent),
            PrimaryHarness::Morpheus => None,
        }
    }

    pub(in crate::app) fn external_primary_focused(&self) -> bool {
        self.agents_split
            .as_ref()
            .and_then(|split| split.focused_pane())
            .is_none()
            && self.state.current_session().is_some_and(|session| {
                session.execution.primary_harness != PrimaryHarness::Morpheus
            })
    }

    pub(in crate::app) fn external_primary_snapshot_key(&self) -> Option<PrimarySnapshotKey> {
        if self.state.mode == morpheus::harness::Mode::Command {
            return None;
        }
        let session = self.state.current_session()?;
        if !matches!(
            session.execution.primary_harness,
            PrimaryHarness::External { .. }
        ) {
            return None;
        }
        Some(PrimarySnapshotKey {
            session_id: session.id.clone(),
            harness: session.execution.primary_harness.clone(),
            workspace: self.state.main_agent_cwd(),
        })
    }

    pub(super) fn external_primary_metadata(
        &self,
    ) -> Option<Arc<morpheus::session::external::ExternalMetadata>> {
        let key = self.external_primary_snapshot_key()?;
        let live = self.external_primary.as_ref().filter(|live| {
            live.session_id == key.session_id
                && live.harness == key.harness
                && live.workspace == key.workspace
        });
        let snapshot = self
            .external_primary_snapshot
            .as_ref()
            .filter(|snapshot| snapshot.key == key);
        if let Some(live) = live {
            let metadata = live.live.metadata();
            if let Some(snapshot) = snapshot {
                return Some(metadata.with_snapshot(&snapshot.metadata));
            }
            return Some(metadata);
        }
        snapshot.map(|snapshot| snapshot.metadata.clone())
    }

    pub(in crate::app) fn ensure_external_primary_snapshot(&mut self) {
        if !self.external_primary_focused() {
            return;
        }
        let Some(key) = self.external_primary_snapshot_key() else {
            return;
        };
        if self
            .external_primary_snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.key == key)
            || self.external_primary_snapshot_loading.as_ref() == Some(&key)
        {
            return;
        }
        if self.external_primary.as_ref().is_some_and(|live| {
            live.session_id == key.session_id
                && live.harness == key.harness
                && live.workspace == key.workspace
                && live.live.is_alive()
        }) {
            return;
        }
        let Some((agent, transport, resume)) = self.state.current_session().and_then(|session| {
            let PrimaryHarness::External { agent, transport } = &session.execution.primary_harness
            else {
                return None;
            };
            Some((
                agent.clone(),
                *transport,
                session
                    .execution
                    .primary_binding(&key.workspace)
                    .map(str::to_owned),
            ))
        }) else {
            return;
        };
        self.external_primary_snapshot_loading = Some(key.clone());
        let cwd = key.workspace.clone();
        let event_tx = self.event_tx.clone();
        let event_key = key;
        self.tokio_handle.spawn(async move {
            let result = match transport {
                morpheus::session::execution::AgentTransport::Native => {
                    morpheus_agents::opencode::snapshot(&agent, resume, cwd).await
                }
                morpheus::session::execution::AgentTransport::Acp => {
                    morpheus_agents::acp::session_snapshot_acp(&agent, resume, cwd).await
                }
            };
            let (commands, options) = match result {
                Ok(snapshot) => (snapshot.commands, snapshot.config_options),
                Err(err) => {
                    let _ = event_tx.send(HarnessEvent::Toast {
                        message: format!("Command list for {agent} unavailable: {err}"),
                        variant: morpheus::harness::events::ToastVariant::Info,
                    });
                    (Vec::new(), Vec::new())
                }
            };
            let _ = event_tx.send(HarnessEvent::ExternalPrimarySnapshot {
                session_id: event_key.session_id,
                harness: event_key.harness,
                workspace: event_key.workspace,
                commands,
                options,
            });
        });
    }

    fn start_external_primary_turn(&mut self, input: String) {
        use morpheus::harness::{
            Mode,
            agent_coworkers::{CoworkerRegistry, PRIMARY_MANAGER_ID},
        };
        use morpheus::mcp_server::ManagerEndpoint;
        use morpheus::types::{Message, MessageRole, Part, TextPart};

        let Some(session) = self.state.current_session() else {
            return;
        };
        let mode = self.state.mode;
        if mode == Mode::Ask {
            self.primary_harness_notice(
                "Select Build, Yolo, or Manager to use the external harness.",
            );
            return;
        }
        let session_id = session.id.clone();
        let harness = session.execution.primary_harness.clone();
        let workspace = self.state.main_agent_cwd();
        let picks = session.execution.primary_config_picks(&workspace);
        let managing = mode == Mode::Manager;
        if self.external_primary.as_ref().is_none_or(|connection| {
            connection.session_id != session_id
                || connection.harness != harness
                || connection.workspace != workspace
                || connection.manager.is_some() != managing
                || connection
                    .manager
                    .as_ref()
                    .is_some_and(|manager| !manager.is_active())
                || !connection.live.is_alive()
        }) {
            self.external_primary = None;
            let resume = session
                .execution
                .primary_binding(&workspace)
                .map(str::to_owned);
            let opened = (|| {
                let manager = managing
                    .then(|| {
                        ManagerEndpoint::bind_for_session(
                            &self.tokio_handle,
                            CoworkerRegistry::current(),
                            PRIMARY_MANAGER_ID,
                            morpheus::mcp_server::ManagerHistory::new(
                                self.session_store.clone(),
                                session_id.clone(),
                                "primary".into(),
                            ),
                        )
                    })
                    .transpose()
                    .map_err(|error| error.to_string())?;
                let registration = manager
                    .as_ref()
                    .map(ManagerEndpoint::registration)
                    .transpose()
                    .map_err(|error| error.to_string())?;
                let live = ExternalPrimary::open(
                    &harness,
                    resume,
                    workspace.clone(),
                    registration,
                    session.execution.native_workspace().is_some(),
                )?;
                Ok::<_, String>(PrimaryExternalConnection {
                    session_id: session_id.clone(),
                    harness: harness.clone(),
                    workspace: workspace.clone(),
                    manager,
                    live,
                })
            })();
            match opened {
                Ok(connection) => self.external_primary = Some(connection),
                Err(error) => {
                    self.primary_harness_notice(&error);
                    self.pending_user_images.clear();
                    return;
                }
            }
        }
        let Some(connection) = &self.external_primary else {
            return;
        };
        let live = connection.live.clone();
        let images = std::mem::take(&mut self.pending_user_images);
        let Some(session) = self.state.current_session_mut() else {
            return;
        };
        let rewind = session.execution.primary_rewind_for_turn(&harness);
        let mut parts = vec![Part::Text(TextPart {
            text: input.clone(),
            synthetic: false,
        })];
        parts.extend(images.iter().map(|image| {
            Part::File(morpheus::types::FilePart {
                filename: "Image".into(),
                mime: image.media_type.clone(),
                image_data: Some(image.data.as_str().into()),
            })
        }));
        session.messages.push(Message {
            id: format!("msg-{}", session.messages.len()),
            role: MessageRole::User,
            parts,
            created_at: 0,
            agent: None,
            model: None,
        });
        self.external_primary_turn_start = Some(session.messages.len());
        if matches!(rewind, Some(PrimaryRewind::Summary { .. })) {
            // Persist the one-shot summary consumption.
            self.session_store.save_session(session);
        }
        self.session_view.scroll_to_bottom();
        self.mirror_main_input(&input);
        self.stop_signal.store(false, Ordering::Relaxed);
        self.state.status = SessionStatus::Working;
        self.agent_activity = crate::types::AgentActivity::Working;
        self.agent_spinner = Some(AgentSpinner::new(
            self.agent_activity.label(),
            &self.theme,
            self.setup.appearance.spinner,
        ));
        let (perm_tx, approvals) = mpsc::unbounded_channel();
        self.perm_tx = perm_tx;
        let (answer_tx, answers) = mpsc::unbounded_channel();
        self.answer_tx = answer_tx;
        self.active_loop_session_id = Some(session_id.clone());
        self.deleted_loop_session_id = None;
        self.state.pin_session(&session_id);
        let stop = self.stop_signal.clone();
        let events = self.event_tx.clone();
        self.tokio_handle.spawn(async move {
            let outcome = live
                .run(
                    ExternalPrompt {
                        text: input,
                        images,
                        picks,
                        mode,
                        rewind,
                    },
                    approvals,
                    answers,
                    stop,
                    events.clone(),
                )
                .await;
            let _ = events.send(HarnessEvent::ExternalPrimaryDone {
                session_id,
                harness,
                workspace,
                binding: outcome.session_id,
                output: outcome.output,
                stop_reason: outcome.stop_reason,
                model: live.metadata().model.clone(),
            });
        });
    }

    /// True while the loop must not consume the next queued message: either
    /// a Queue Actions box is open (the queued indexes it carries must stay
    /// stable until its action runs), the user is still inside the
    /// [`QUEUE_ACTIONS_GRACE`] window granted when the box was opened, or
    /// the user is editing the head of a queue (the head hold - see
    /// [`App::edit_hold_queue`]).
    pub(super) fn queue_actions_hold_active(&self) -> bool {
        if self.is_queue_actions_dialog_visible() || self.edit_hold_queue.is_some() {
            return true;
        }
        self.queue_actions_grace_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// Promote leftover "next request" messages into the "next agent loop"
    /// queue (FIFO, appended behind its existing items). An outstanding
    /// edit-requeue hint pointing at `next_request` - and an open Queue
    /// Actions box targeting it - are remapped so they keep identifying the
    /// same message after the promotion.
    pub(super) fn promote_next_request_to_next_loop(&mut self, id: &str) {
        let old_loop_len;
        {
            let queues = self.state.pending_queues.entry(id.to_string()).or_default();
            old_loop_len = queues.next_loop.len();
            while let Some(text) = queues.next_request.pop_front() {
                queues.next_loop.push_back(text);
            }
        }
        if let Some(hint) = &mut self.edit_requeue_hint
            && hint.session_id == id
            && hint.queue == QueueTarget::NextRequest
        {
            hint.index += old_loop_len;
            hint.queue = QueueTarget::NextLoop;
        }
        if let Some(d) = self.dialog.current_mut()
            && let crate::ui::dialogs::DialogType::QueueActions { queue, index, .. } =
                &mut d.dialog_type
            && *queue == QueueTarget::NextRequest
        {
            *index += old_loop_len;
            *queue = QueueTarget::NextLoop;
        }
    }

    /// Resume the pending queue chain: promote leftover "next request"
    /// messages and start a fresh loop with the head of "next agent loop".
    /// Returns true when a loop was started.
    fn resume_pending_chain(&mut self, id: &str) -> bool {
        self.promote_next_request_to_next_loop(id);
        let next = self
            .state
            .pending_queues
            .get_mut(id)
            .and_then(|q| q.next_loop.pop_front());
        match next {
            Some(msg) => {
                self.start_agent_loop(msg);
                true
            }
            None => false,
        }
    }

    /// Mirror the TUI-side HARD holds (open Queue Actions box, grace window)
    /// into the shared queued-input queue: while held, the harness's
    /// before-request drain returns nothing, so a message the user is
    /// deleting or editing in the Queue Actions box can never be injected in
    /// that window (the delete/edit race of the old fire-and-forget channel
    /// is closed by construction). The NEXT-queue head-edit hold
    /// deliberately does NOT block the drain: a running loop keeps consuming
    /// "next request" messages - only its closure waits.
    pub(super) fn sync_queued_input_hold(&self) {
        let hard_hold = self.is_queue_actions_dialog_visible()
            || self
                .queue_actions_grace_until
                .is_some_and(|until| Instant::now() < until);
        self.queued_input.set_hold(hard_hold);
    }

    /// Deliver queued messages to the running agent loop and start deferred
    /// loops - but only while the queue-actions hold
    /// ([`App::queue_actions_hold_active`]) is not active.
    ///
    /// "Next request" messages are forwarded ONE PER CALL so the next
    /// effective message is always the head of the queue and can be held,
    /// edited or deleted before it ever reaches the running loop. The deque
    /// entry is only retired when the harness acknowledges the injection
    /// (`UserMessageInjected`), so a message already sitting in the shared
    /// queue can never be lost if the loop ends before injecting it.
    /// Called once per main-loop iteration from `run()`.
    pub(super) fn pump_queued_messages(&mut self) {
        // Keep the shared queue's hold in sync BEFORE anything moves: this
        // runs every main-loop iteration, so grace-window expiry is noticed
        // here too.
        self.sync_queued_input_hold();
        // Full hold: a Queue Actions box or the grace window - nothing may
        // move until they clear. (A NEXT-queue head edit only pauses the
        // chain START below, never these deliveries.)
        if self.is_queue_actions_dialog_visible()
            || self
                .queue_actions_grace_until
                .is_some_and(|until| Instant::now() < until)
        {
            return;
        }

        // A clean loop end wanted to auto-start the first "next loop"
        // message but was held; run it now that the hold expired. The
        // promotion of leftover "next request" messages happens here too -
        // never while a Queue Actions box holds indexes into the deque.
        if self.queue_actions_deferred_start
            && self.state.status == SessionStatus::Idle
            && !self.manual_compaction_active
        {
            // The user is editing the head of the NEXT queue: the chain may
            // not start until the edited message is back in its slot (the
            // submit clears the hold and this branch fires).
            if self.edit_hold_queue.is_some() {
                return;
            }
            let current = self.state.current_session_id.clone();
            if self
                .active_loop_session_id
                .as_ref()
                .is_some_and(|owner| current.as_ref() != Some(owner))
            {
                // The user switched sessions - keep the flag armed so the
                // owning session's auto-start still fires when it (or any
                // session without a live owner) is back in front.
                return;
            }
            self.queue_actions_deferred_start = false;
            let Some(id) = current else {
                return;
            };
            self.resume_pending_chain(&id);
            return;
        }

        // Forward the head of the "next request" queue into the SHARED queue
        // the live loop drains before its next request. FIFO is preserved:
        // one in-flight message at a time, both sides are queues, and the
        // deque entry retires on acknowledgment (`UserMessageInjected`).
        if self.state.status == SessionStatus::Working
            && self.external_primary_turn_start.is_none()
            && !self.next_request_in_flight
            && let Some(owner) = self.active_loop_session_id.clone()
            && self.state.current_session_id.as_deref() == Some(owner.as_str())
            && let Some(text) = self
                .state
                .pending_queues
                .get(&owner)
                .and_then(|q| q.next_request.front().cloned())
        {
            self.queued_input.push(text);
            self.next_request_in_flight = true;
        }
    }

    /// Start a full agent loop for `msg` (a user message that was just sent
    /// or dequeued from the pending "next agent loop" queue). Creates the
    /// session + history entry, spins the working state, and spawns the
    /// harness thread. Messages still pending in the "next request" queue
    /// stay queued: [`App::pump_queued_messages`] hands them to the loop's
    /// queued-input channel one at a time (honoring the queue-actions hold).
    pub(super) fn start_agent_loop(&mut self, msg: String) {
        self.start_agent_loop_with_context(msg, None);
    }

    pub(super) fn start_agent_loop_with_context(
        &mut self,
        msg: String,
        context: Option<morpheus::harness::ContextManagerState>,
    ) {
        self.start_turn(msg, context, None);
    }

    pub(super) fn start_github_report_turn(
        &mut self,
        report: crate::routes::issues::ReportHandoff,
    ) {
        self.start_turn(report.title(), None, Some(report));
    }

    fn start_turn(
        &mut self,
        msg: String,
        context: Option<morpheus::harness::ContextManagerState>,
        report: Option<crate::routes::issues::ReportHandoff>,
    ) {
        use morpheus::github::issues;
        use morpheus::harness::Mode;

        if report.is_some() && !matches!(self.state.mode, Mode::Ask | Mode::Build) {
            return;
        }
        // A manual `/compact` owns the session's context stream. Starting a
        // main turn (or a command turn) alongside it would interleave two
        // `ContextSnapshot`/`Error` producers the app cannot tell apart, so a
        // compaction checkpoint could be saved into this session and a loop
        // error could be written into the compaction's session. Defer the
        // turn instead: `submit_prompt_message` queues prompts, pane/todo
        // wakes keep their reports parked, and the gateway keeps its message
        // until the compaction ends.
        if self.manual_compaction_active {
            return;
        }
        // The pending-todos wake budget: the wake flags its OWN start so the
        // state survives it; ANY other start (a user prompt, a queued
        // message, a wake promise) is fresh steering - it resets the budget
        // and the listing dedup, so the stale list may wake again after it.
        // The flag ALSO marks the input as system-injected: a wake turn
        // carries no visible prompt - the harness note goes to the MODEL
        // only, and the transcript stays silent (the user asked to be left
        // alone; a synthetic user bubble saying "continue" would contradict
        // that).
        let is_todo_wake = self.todo_wake_in_flight;
        if self.todo_wake_in_flight {
            self.todo_wake_in_flight = false;
        } else {
            self.todo_wakes_left = crate::types::TODO_WAKE_BUDGET;
            self.todo_wake_last_items = None;
        }

        // A real agent turn: the Done handler may do LLM work again (title
        // generation) - the per-turn Command-mode suppression ends here.
        self.command_mode_turn = false;

        // Command mode: the TUI is a plain terminal. The input is dispatched
        // straight to the bash tool - the agent loop (and with it the LLM)
        // never runs, so there is no connector to build either.
        if self.state.mode == morpheus::harness::Mode::Command {
            self.start_command_execution(msg);
            return;
        }
        if report.is_none()
            && self.state.current_session().is_some_and(|session| {
                session.execution.primary_harness != PrimaryHarness::Morpheus
            })
        {
            self.start_external_primary_turn(msg);
            return;
        }

        // Free gateway recommendation gate: a keyless send that would hit
        // a provider without credentials asks ONCE whether to use the free
        // gateway. The message is parked and only replayed on opt-in;
        // Esc closes without recording anything. The offer marker is burned
        // on display, so it never reappears on a later send.
        // A reviewed report is bound to the selected provider. A gateway
        // offer would park it as ordinary text and might reroute the turn.
        if report.is_none()
            && let Some(offers) = self.gateway_recommendation_offers(false)
        {
            self.pending_gateway_message = Some(msg);
            self.show_gateway_offer(offers);
            return;
        }

        if self.state.current_session_id.is_none() {
            // Entry funnel: the fresh session must be locked at creation,
            // not left claimable by another morpheus process (see
            // `claim_fresh_session_id` - the switch guard only refuses
            // EXISTING claims, and a brand-new id has none).
            let Some((id, now_ms)) = self.session_store.claim_fresh_session_id() else {
                log::error!("could not claim a fresh session id: agent turn aborted");
                return;
            };
            let title: String = msg.chars().take(40).collect();
            self.state.add_empty_session(id.clone(), title, now_ms);
            self.state.current_session_id = Some(id);
            // Fresh session: the header's cost widget starts clean - no
            // balance carried over from the previous session.
            self.hypercredit_balance = None;
            // First message after a fresh boot/a deletion: the fresh session
            // starts with a CLEAN right panel, like every other session-
            // selection path (deleting the previous session left a stale,
            // populated panel behind on AppState).
            self.state.right_panel =
                crate::routes::session::right_panel::types::RightPanelState::new();
            // The session inherits the ACTIVE model config. Forcing the global
            // slot here would clobber a selection from the just-fired gateway
            // reroute (the replayed first message must go out on the free
            // model) or from the current UI state. At startup the active
            // config already IS the global selection (`App::new`), and
            // `/new` restores it explicitly.
            self.title_generated = false;
        }

        // Display transcript: the submitted prompt as a user message - a
        // pending-todos WAKE turn is system-injected and stays OFF the
        // transcript entirely (model-only steering; nothing to show).
        if !is_todo_wake && let Some(session) = self.state.current_session_mut() {
            if self.telemetry.enabled() {
                self.session_telemetry.record_message();
            }
            session.messages.push(crate::types::Message {
                id: format!("msg-{}", session.messages.len()),
                role: crate::types::MessageRole::User,
                parts: vec![crate::types::Part::Text(crate::types::TextPart {
                    text: msg.clone(),
                    synthetic: false,
                })],
                created_at: 0,
                agent: None,
                model: None,
            });

            // Scroll to bottom when user sends a message (matches OpenCode's `toBottom()` on submit)
            self.session_view.scroll_to_bottom();
        }

        // MAIN-AGENT MIRROR: echo the submitted prompt as the mirror's turn
        // input (and reset the projection bridge for the new turn). A no-op
        // while the mirror is closed or the `/agents` split is not open.
        // A system-injected wake turn clears the PREVIOUS turn's echo
        // instead of echoing a prompt nobody sent - the wake's steering is
        // model-only, and its streamed output must not sit under a stale
        // prompt rail.
        if is_todo_wake {
            if self.agents_split.is_some() && self.main_mirror_open() {
                self.state.right_panel.set_main_mirror_input_echo(None);
                self.state.right_panel.scroll_to_bottom();
            }
        } else {
            self.mirror_main_input(&msg);
        }

        self.stop_signal.store(false, Ordering::Relaxed);
        self.state.status = crate::types::SessionStatus::Working;
        // Telemetry aggregate: one full user-request → final-answer cycle.
        self.telemetry_turn();
        self.telemetry_feature(morpheus::telemetry::schema::Feature::Prompt);
        // The loop starts in the generic state; the event intake narrows it
        // (pondering / searching / recalling) as harness events arrive.
        self.agent_activity = crate::types::AgentActivity::Working;
        self.agent_spinner = Some(AgentSpinner::new(
            crate::types::AgentActivity::Working.label(),
            &self.theme,
            self.setup.appearance.spinner,
        ));

        let event_tx = self.event_tx.clone();
        let provider = self.llm_config.provider.clone();
        let model = self.llm_config.model.clone();
        let reasoning = self.llm_config.reasoning.clone();
        let tool_call_mode = self.llm_config.tool_call_mode;
        let base_url = self.base_url_for(&provider);
        let local_base_urls = self.configured_local_base_urls();
        let fallbacks = self.router_view.fallbacks.clone();
        let summarization_models = if report.is_some() {
            // A handoff may force compaction before the first request.
            // Keep that work on the provider selected for the report too.
            Vec::new()
        } else {
            self.setup
                .routing
                .summarization_models
                .iter()
                .map(|entry| (entry.provider.clone(), entry.model.clone()))
                .collect()
        };
        // Auto-rotate: move the first working fallback to the front so the
        // next message tries the provider that actually worked before wasting
        // time on failing ones. Rotation is in-memory only (not persisted).
        let fallbacks = if model.as_deref() == Some("auto") {
            let working = fallbacks
                .iter()
                .position(|fb| aiface::connector::Connector::new(&fb.provider).is_ok());
            match working {
                Some(0) | None => fallbacks,
                Some(idx) => {
                    let mut rotated = fallbacks;
                    rotated.rotate_left(idx);
                    self.router_view.fallbacks = rotated.clone();
                    rotated
                }
            }
        } else {
            fallbacks
        };
        // The assembly consumes the fallback chain as plain (provider, model)
        // pairs.
        let fallbacks: Vec<(String, String)> = fallbacks
            .into_iter()
            .map(|fb| (fb.provider, fb.model))
            .collect();
        let stop_signal = self.stop_signal.clone();
        let dispatching_report = report.is_some();
        let user_images = std::mem::take(&mut self.pending_user_images);
        // The main agent's EFFECTIVE cwd: its `/worktree` binding when
        // pinned, the startup cwd otherwise. The harness assembly and the
        // sandbox root both derive from this, so pinning the main agent
        // really does move its turns into the checkout.
        let cwd = super::agents_dispatch::main_agent_effective_cwd(self)
            .to_string_lossy()
            .into_owned();
        let mode = self.state.mode;

        // Session-level prompt-cache settings: the user's TTL/retention
        // choices (Settings screen) and the session id as the OpenAI
        // cache-affinity key - a routing hint, never user data.
        let anthropic_ttl_1h = self.setup.anthropic_cache_ttl_1h();
        let openai_cache_retention = self.setup.openai_cache_retention().map(String::from);
        let cache_key = self.state.current_session_id.clone();

        // Create a fresh answer channel for this agent loop invocation
        let (answer_tx, answer_rx) = mpsc::unbounded_channel();
        self.answer_tx = answer_tx;

        // Create a fresh permission channel for this agent loop invocation
        let (perm_tx, perm_rx) = mpsc::unbounded_channel();
        self.perm_tx = perm_tx;

        // Shared queued-input queue for the "next request" queue. The
        // harness drains it before every request of THIS loop. Queued
        // messages are forwarded by `pump_queued_messages`, one at a time,
        // so an open Queue Actions box can always hold them back; the TUI
        // keeps ownership of every entry until injection, so a queue Delete
        // or Edit reaches the loop (`QueuedInput::remove`/`replace`).
        // The reset MUST precede the clone: the thread gets the fresh queue,
        // never leftovers from the previous loop.
        self.queued_input = morpheus::harness::queued_input::QueuedInput::default();
        let queued_input = self.queued_input.clone();
        self.active_loop_session_id = self.state.current_session_id.clone();
        // A fresh loop clears the deleted-owner tombstone (late events of the
        // old loop were already dropped) and pins its owner in the session
        // cache for the whole turn: LRU eviction must never make the loop's
        // by-id event routing and terminal save lose their transcript.
        self.deleted_loop_session_id = None;
        if let Some(owner) = &self.active_loop_session_id {
            self.state.pin_session(owner);
        }

        let mut disabled_tools = self.internal_tools_view.disabled.clone();

        // Alt+0 (no pane focused) does NOT change this loop: the main
        // agent runs its own mode's normal prompt and tool set whether or
        // not the `/agents` split is open - the manager/pane prompts and
        // the coordinator blocklist are gone. Coordination stays available
        // through `agents_call`, and the anti-replication invariants live
        // in the harness itself (`with_own_coworker_id` + the dispatch guards),
        // never in the main loop's assembly.

        // Registered MCP servers (Settings screen → setup.json). Cloned
        // into the agent thread; the boot `connect_all` isolates
        // per-server failures, so one bad server never blocks the turn.
        let mcp_config = self.setup.mcp.clone();

        // Skill-discovery config (Settings screen → setup.json). Cloned
        // into the agent thread; resolved (tilde expansion + existence
        // check) when the wrapper is built below, inside the thread.
        let skills_config = self.setup.skills.clone();

        // Effective-context toggle (Settings screen → setup.json). Cloned
        // into the agent thread; sizes the budget at loop start.
        let effective_context = self.setup.effective_context;

        // Decision-model checkup config (Settings screen → setup.json).
        // Cloned into the agent thread; the resident model loads at
        // harness assembly time (never hot), inside the thread, exactly
        // once per assembly - fail-open disables the audit on load error.
        #[cfg(feature = "onnx")]
        let checkup_config = self.setup.decision.clone();
        // RAG recall context
        // 1) Description suffix (what the model sees in the tool doc)
        #[cfg(feature = "embed")]
        let recall_suffix = self.recall_suffix();
        #[cfg(not(feature = "embed"))]
        let _recall_suffix = String::new();

        // 2) DB registry (what the dispatch uses to resolve db_name → connect)
        #[cfg(feature = "embed")]
        let recall_dbs: Vec<morpheus::harness::tools::RecallDb> = self.recall_dbs_vec();
        #[cfg(not(feature = "embed"))]
        let _recall_dbs = std::vec::Vec::<()>::new();

        // 3) Auto-exclude tool if no databases exist at all
        self.maybe_disable_recall_tool(&mut disabled_tools);

        let event_tx_panic = event_tx.clone();

        // Load the session's persisted context state (the `Item` records of
        // the session JSONL) for session resumption. This is the ONLY
        // model-facing history source: the display transcript is never parsed
        // into the context. No context records (a fresh session, or a file
        // that is missing/corrupt) means the loop starts with an empty
        // context.
        let ctx_state = context.or_else(|| {
            self.state
                .current_session_id
                .as_ref()
                .and_then(|id| self.session_store.load_context(id))
        });
        let has_report =
            dispatching_report || ctx_state.as_ref().is_some_and(issues::has_report_context);

        std::thread::spawn(move || {
            use std::panic::AssertUnwindSafe;

            let rt = morpheus::assembly::agent_runtime();

            let result = std::panic::catch_unwind(AssertUnwindSafe(|| {
                rt.block_on(async {
                    use morpheus::assembly::{HarnessAssembly, assemble, run_assembled_loop};

                    // ONE assembly (morpheus::assembly): the connector,
                    // cache headers, MCP, RAG, effective-context budget and
                    // skills are decided here and built by the shared
                    // assembler - the main loop adds only its own session
                    // identity (the mode's normal prompt comes with the
                    // mode; no instruction override).
                    let assembly = HarnessAssembly {
                        provider,
                        model,
                        reasoning,
                        tool_call_mode,
                        base_url,
                        local_base_urls,
                        fallbacks,
                        summarization_models,
                        cwd,
                        mode,
                        disabled_tools,
                        // The mode's OWN instructions (None = the harness
                        // applies the mode's default prompt): manager-mode
                        // overrides are gone - Alt+0 with no focused pane
                        // runs the plain normal-mode agent, coordination
                        // rides `agents_call` and the anti-replication
                        // invariants live in the harness itself.
                        instructions: None,
                        anthropic_ttl_1h,
                        openai_cache_retention,
                        cache_key,
                        mcp_config,
                        skills_config,
                        effective_context,
                        #[cfg(feature = "onnx")]
                        checkup: Some(checkup_config),
                        #[cfg(feature = "embed")]
                        recall: Some((recall_suffix, recall_dbs)),
                        ctx_state,
                        // The MAIN loop: MAIN requester tag, owns no pane
                        // (keeps `agents_call`).
                        as_pane: false,
                        own_coworker_id: None,
                        user_images,
                    };

                    let mut harness = match assemble(assembly, &event_tx).await {
                        Ok(harness) => harness,
                        // An assembly failure IS the turn's error: surface
                        // it through the same channel the loop's own errors
                        // ride (the pane closes its turn with it instead).
                        Err(message) => {
                            let _ = event_tx.send(HarnessEvent::Error {
                                message,
                                context: None,
                                checkup_verdict: None,
                            });
                            return;
                        }
                    };
                    if has_report {
                        harness = issues::guard_harness(harness, dispatching_report);
                    }
                    let input = if let Some(report) = report {
                        let stopped = || {
                            if stop_signal.load(Ordering::Relaxed) {
                                let _ = event_tx.send(HarnessEvent::Stopped {
                                    context: harness.context_manager.save_state(),
                                });
                                true
                            } else {
                                false
                            }
                        };
                        if stopped() {
                            return;
                        }
                        let verified = tokio::select! {
                            biased;
                            () = morpheus::harness::core::wait_for_stop_signal(Some(stop_signal.clone())) => {
                                stopped();
                                return;
                            }
                            verified = report.model_input() => verified,
                        };
                        if stopped() {
                            return;
                        }
                        match verified {
                            Ok(input) => input,
                            Err(message) => {
                                let _ = event_tx.send(HarnessEvent::Error {
                                    message,
                                    context: None,
                                    checkup_verdict: None,
                                });
                                return;
                            }
                        }
                    } else {
                        msg
                    };

                    run_assembled_loop(
                        &mut harness,
                        &input,
                        event_tx,
                        answer_rx,
                        perm_rx,
                        stop_signal,
                        Some(queued_input.clone()),
                    )
                    .await;
                });
            }));

            if let Err(panic) = result {
                let msg = if let Some(s) = panic.downcast_ref::<&str>() {
                    s.to_string()
                } else if let Some(s) = panic.downcast_ref::<String>() {
                    s.clone()
                } else {
                    "unknown panic".to_string()
                };
                let _ = event_tx_panic.send(HarnessEvent::Error {
                    message: format!("panic: {msg}"),
                    context: None,
                    checkup_verdict: None,
                });
            }
        });
    }

    /// Command-mode executor: the TUI as a plain terminal. Dispatches the
    /// user-typed input straight to the bash tool - NO LLM call, no agent
    /// loop, no connector. The command and its output are recorded in the
    /// session context as HIDDEN items (persisted to the JSONL, never shown
    /// to the model), and the TUI renders the run through the existing
    /// bash_run event flow (ToolCall → ToolOutput stream → ToolResult).
    pub(super) fn start_command_execution(&mut self, cmd: String) {
        // Session bootstrap identical to the agent-loop path: the first
        // command still needs a session to live in.
        if self.state.current_session_id.is_none() {
            // Entry funnel (command-mode path): same rule as the agent-loop
            // bootstrap - the fresh session must carry this process's
            // open-lock from birth, or another morpheus process could adopt it.
            let Some((id, now_ms)) = self.session_store.claim_fresh_session_id() else {
                log::error!("could not claim a fresh session id: command aborted");
                return;
            };
            let title: String = cmd.chars().take(40).collect();
            self.state.add_empty_session(id.clone(), title, now_ms);
            self.state.current_session_id = Some(id);
            self.hypercredit_balance = None;
            self.state.right_panel =
                crate::routes::session::right_panel::types::RightPanelState::new();
        }
        // Command-mode turn: the Done handler skips ALL LLM work (notably
        // the async title generation - the mode's contract is that NO LLM
        // call is ever made) via `command_mode_turn`, WITHOUT latching
        // `title_generated`: a session that later receives real agent turns
        // still gets its semantic title.
        self.command_mode_turn = true;
        self.telemetry_feature(morpheus::telemetry::schema::Feature::Prompt);

        // C1: route the Done save to THIS session. Without an owner the
        // handler falls back to a stale `active_loop_session_id` from a
        // previous agent loop and would write this session's context records
        // into that unrelated session's JSONL.
        self.active_loop_session_id = self.state.current_session_id.clone();
        self.deleted_loop_session_id = None;
        if let Some(owner) = &self.active_loop_session_id {
            self.state.pin_session(owner);
        }

        // Display transcript: the command line as a user message (the
        // "terminal echo").
        if let Some(session) = self.state.current_session_mut() {
            if self.telemetry.enabled() {
                self.session_telemetry.record_message();
            }
            session.messages.push(crate::types::Message {
                id: format!("msg-{}", session.messages.len()),
                role: crate::types::MessageRole::User,
                parts: vec![crate::types::Part::Text(crate::types::TextPart {
                    text: cmd.clone(),
                    synthetic: false,
                })],
                created_at: 0,
                agent: None,
                model: None,
            });
            self.session_view.scroll_to_bottom();
        }

        self.stop_signal.store(false, Ordering::Relaxed);
        self.state.status = SessionStatus::Working;
        self.agent_activity = crate::types::AgentActivity::for_tool("bash_run");
        self.agent_spinner = Some(AgentSpinner::new(
            crate::types::AgentActivity::for_tool("bash_run").label(),
            &self.theme,
            self.setup.appearance.spinner,
        ));
        // The PTY panel entry is created by the ToolCall event handler below
        // (exactly like an agent-loop bash_run) - starting it here too would
        // leave a second, forever-Running entry in the panel.

        let event_tx = self.event_tx.clone();
        let stop_signal = self.stop_signal.clone();
        // Same rule as the turn's assembly: a shell the agent/consumer runs
        // inside the main agent's session lands in its worktree when pinned.
        let cwd = super::agents_dispatch::main_agent_effective_cwd(self)
            .to_string_lossy()
            .into_owned();
        let session_id = self.state.current_session_id.clone();
        let command = cmd;
        let ctx_state = session_id
            .as_ref()
            .and_then(|id| self.session_store.load_context(id));
        let rt = AGENT_RUNTIME
            .get_or_init(|| tokio::runtime::Runtime::new().expect("shared agent runtime"));
        rt.spawn(morpheus::harness::command::run(
            command,
            cwd,
            ctx_state,
            event_tx,
            stop_signal,
        ));
    }

    /// Called when an agent loop terminates. Leftover "next request"
    /// messages that were never injected are promoted to the "next agent
    /// loop" queue (they behave like it: they wait for the next run). When
    /// `start_next` is true (the run ended cleanly - Done or Stopped) the
    /// first queued next-loop message starts a fresh loop (FIFO). If the
    /// queue-actions hold is active, that start is deferred instead:
    /// [`App::pump_queued_messages`] starts it once the user closes the
    /// actions box and the grace window expires. On Error the queues
    /// stay parked: the user decides when to resend (e.g. after switching the
    /// model) - a later manual message rolls them in.
    pub(super) fn handle_loop_end(&mut self, start_next: bool) -> bool {
        // Reset the shared queued-input queue: a finished loop drained
        // everything it injected; anything left must not leak into the next.
        self.queued_input = morpheus::harness::queued_input::QueuedInput::default();
        let Some(id) = self.state.current_session_id.clone() else {
            return false;
        };
        if self.active_loop_session_id.is_some()
            && self.active_loop_session_id.as_deref() != Some(id.as_str())
        {
            // The user switched sessions while the loop ran - leave the queues
            // untouched for the session that owns them (and do NOT touch the
            // viewed session's deferred-start flag).
            return false;
        }
        // Any in-flight message was never confirmed injected: its deque
        // entry is still the head, so it simply takes part in whatever
        // happens to the queue below.
        self.next_request_in_flight = false;
        if start_next && self.queue_actions_hold_active() {
            // The user is operating on queued messages: neither the
            // promotion nor the auto-start may touch the queues (stored
            // indexes must stay valid until the action runs). The pump
            // performs both once the hold expires.
            let pending = self
                .state
                .pending_queues
                .get(&id)
                .is_some_and(|q| q.queued_count() > 0);
            self.queue_actions_deferred_start = pending;
            return pending;
        }
        self.queue_actions_deferred_start = false;
        // Promotion also remaps an open Queue Actions box / edit hint, so
        // stored indexes stay valid on both paths.
        self.promote_next_request_to_next_loop(&id);
        let next = if start_next {
            self.state
                .pending_queues
                .get_mut(&id)
                .and_then(|q| q.next_loop.pop_front())
        } else {
            // Error path: park the queues - no auto-start.
            None
        };
        // Row indexes shifted after the promotion - drop the highlight.
        self.hovered_queue_row = None;
        match next {
            Some(msg) => {
                self.start_agent_loop(msg);
                true
            }
            None => false,
        }
    }

    /// Rings the terminal bell (BEL) so the user notices the agent loop ended.
    pub(super) fn trigger_bell(&self) {
        if !self.bell_enabled {
            return;
        }
        let mut out = io::stdout();
        let _ = out.write_all(b"\x07");
        let _ = out.flush();
    }
}
