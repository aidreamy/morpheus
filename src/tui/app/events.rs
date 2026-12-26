use std::io;
use std::time::Duration;

use crossterm::event::{self, Event, KeyEventKind};
use morpheus_tui::core::lib::rgba::RGBA;
use ratatui::style::Color;

use super::agents_dispatch::{either_split, either_split_mut};
use super::{App, AppMode, speech_targets};
use crate::component::spinner_highlight::HighlightSpinner;
use crate::notification;
use crate::routes::session::delete::terminated_loop_save_target;
use crate::routes::session::queue_choice::QueueTarget;
use crate::session::store::is_valid_session;
use crate::types::{Part, Session, SessionStatus, ToolPart, ToolStatus};
use crate::ui::dialogs::DialogType;
use morpheus::harness::HarnessEvent;
use morpheus::harness::context::ContextManagerState;
use morpheus::session::reply::{ReplyAttempt, ReplyEffect};
use morpheus_agents::events::SubagentEvent;

/// Process-wide sequence for live-created tool parts' `tool_call_id`s. The
/// id is the identity per-box UI state (expand/collapse, LSP-notes toggle)
/// AND the spinner map key - unique per part across the WHOLE app run,
/// stable once assigned.
///
/// The counter is SEEDED above every id a restored session already carries:
/// persisted parts keep their `call-N` ids from the previous process run
/// (`ensure_tool_call_ids` only fills blanks, it does not renumber), so an
/// unseeded counter would restart at `call-0` on every app start and
/// collide with the transcript's historical ids - the new call would share
/// a spinner/expansion key with an old row, resurrecting the very
/// re-animation bug the call-id keying was introduced to fix. Seeding is
/// idempotent per run: each seed advances the counter past the observed
/// maximum, and the atomic takes the largest value seen.
pub(crate) static TOOL_CALL_SEQ: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Display IDs keep their local sequence for persisted UI state. The suffix
/// correlates an external update with the running call, even out of order.
fn external_tool_part<'a>(session: &'a mut Session, reference: &str) -> Option<&'a mut ToolPart> {
    session
        .messages
        .iter_mut()
        .rev()
        .flat_map(|message| message.parts.iter_mut().rev())
        .find_map(|part| match part {
            Part::Tool(tool)
                if tool.status == ToolStatus::Running
                    && tool
                        .tool_call_id
                        .as_deref()
                        .and_then(|id| id.split_once(':'))
                        .is_some_and(|(_, id)| id == reference) =>
            {
                Some(tool)
            }
            _ => None,
        })
}

/// Advance [`TOOL_CALL_SEQ`] past every `call-N` id carried by the given
/// session's tool parts. Called when a persisted session becomes current
/// (and again whenever any session is loaded), so the next live `call-N`
/// allocation can never reuse an id already present in a restored
/// transcript.
pub fn seed_tool_call_seq_beyond_session(session: &Session) {
    let mut max_seen: u64 = TOOL_CALL_SEQ.load(std::sync::atomic::Ordering::Relaxed);
    for msg in &session.messages {
        for part in &msg.parts {
            if let Part::Tool(t) = part
                && let Some(id) = &t.tool_call_id
                && let Some(digits) = id.strip_prefix("call-")
                && let Ok(n) = digits.split(':').next().unwrap_or_default().parse::<u64>()
            {
                max_seen = max_seen.max(n);
            }
        }
    }
    // `fetch_max` keeps the highest value across all seeds; the next
    // `fetch_add` then returns an id STRICTLY above every seen one.
    TOOL_CALL_SEQ.fetch_max(max_seen + 1, std::sync::atomic::Ordering::Relaxed);
}

impl App {
    pub(super) fn handle_events(&mut self) -> io::Result<bool> {
        self.handle_events_with_wait(Duration::from_millis(50))
    }

    /// How long the idle loop may block waiting for input before redrawing.
    ///
    /// Every animation in the TUI is time-based (cursor blink, toast
    /// auto-dismiss, sparkle, paste-burst window, dialog spinners), so an
    /// idle frame only needs to happen when the next one of those deadlines
    /// arrives. Blocking until then instead of the fixed 50 ms drops the
    /// idle redraw rate from ~20 fps to the animation cadence - on mid-range
    /// Windows laptops that removes a permanent CPU/thermal tax that made
    /// every other frame feel slow. Live frames (streaming, spinners,
    /// auto-scroll) never reach this path: `run()` bypasses it entirely via
    /// the frame-pacer wait.
    pub(super) fn idle_wait(&self) -> Duration {
        const DEFAULT: Duration = Duration::from_millis(200);
        const MIN: Duration = Duration::from_millis(16);

        // Candidate deadlines, composed with `min()` - NEVER early-returned.
        // An early return here lets the FIRST matching animation dictate the
        // idle cadence for everything else: in the session router the prompt
        // cursor is always present, so its blink deadline (up to 500 ms) used
        // to shadow the header sparkle's 33 ms animation wait entirely - the
        // starfield stepped at the cursor blink rate (~2 fps) and looked
        // frozen/laggy even though each frame renders in well under a
        // millisecond. Every animation that needs wakeups contributes its own
        // deadline; the loop redraws at the fastest one actually due.
        let mut wait = DEFAULT;

        // Toast countdown: repaint as soon as the remaining lifetime can
        // still change the visible state (its progress is not animated
        // frame-by-frame, so the expiry tick is the only deadline).
        if let Some(toast) = &self.toast_state.current {
            wait = wait.min(Duration::from_millis(
                toast.duration_ms.saturating_sub(self.toast_state.elapsed),
            ));
        }

        // Cursor blink: the prompt cursor is On for the first 500 ms after
        // activity, then toggles every 500 ms - wake at the next toggle.
        let now = std::time::SystemTime::now();
        let blink_deadline = |cursor: &crate::component::cursor::Cursor| -> Option<Duration> {
            let idle_ms = now.duration_since(cursor.last_input_at).ok()?.as_millis() as u64;
            if idle_ms < 500 {
                // Steady-on until the blink cycle starts.
                return Some(Duration::from_millis(500 - idle_ms));
            }
            let into_cycle = now.duration_since(cursor.blink_start).ok()?.as_millis() as u64 % 1000;
            Some(Duration::from_millis(1000 - into_cycle))
        };
        if matches!(self.mode(), AppMode::Session)
            && !self.question_dialog.visible
            && !self.permission_dialog.visible
            && !self.queue_choice_dialog.visible
            && !self.free_gateway_dialog.visible
            && let Some(blink) = blink_deadline(&self.prompt_view.cursor)
        {
            wait = wait.min(blink);
        }
        if self.prompt_eye_area.is_some() {
            let cadence = if self.prompt_eye.changing(std::time::Instant::now()) {
                super::prompt_avatar::INTERACTIVE_INTERVAL
            } else {
                super::prompt_avatar::FRAME_INTERVAL
            };
            wait = wait.min(cadence);
        }
        // Modal dialog stack cursors blink too.
        if let Some(d) = self.dialog.current()
            && let Some(blink) = blink_deadline(&d.cursor)
        {
            wait = wait.min(blink);
        }

        // RAG input and AddProvider search bar have blinking cursors as well
        // (neither route activates the live-render gate on its own).
        if let Some(blink) = blink_deadline(&self.add_provider_view.search_bar.cursor) {
            wait = wait.min(blink);
        }
        #[cfg(feature = "embed")]
        if let Some(blink) = blink_deadline(&self.rag_view.url_input.cursor) {
            wait = wait.min(blink);
        }

        // Paste burst in flight: the flush is due BURST_WINDOW after the
        // last absorbed key - wake exactly then so a long paste lands
        // atomically at the right moment instead of up to 200 ms late.
        if self.paste_burst_pending_flush_deadline() {
            wait = wait.min(MIN);
        }

        // Header sparkle flourish: time-driven starfield - keep redraws at
        // animation cadence while it plays.
        if self.sparkle.is_animating() {
            wait = wait.min(Duration::from_millis(33));
        }

        // ModelList loading spinner on top of the dialog stack: frame-counted
        // (advanced per rendered frame), so it needs regular idle frames.
        if let Some(d) = self.dialog.current()
            && matches!(d.dialog_type, DialogType::ModelList { loading: true, .. })
        {
            wait = wait.min(Duration::from_millis(33));
        }
        if self.slash_menu.visible && self.slash_menu.loading {
            wait = wait.min(Duration::from_millis(33));
        }

        wait.max(MIN)
    }

    pub(super) fn handle_events_with_wait(&mut self, wait: Duration) -> io::Result<bool> {
        // NOTE: no toast tick here. `handle_events*()` is only reached when
        // input events are pending (during the agent loop it can be skipped
        // for whole seconds while the user watches the stream), so a tick
        // with a fixed step would let toasts outlive their programmed
        // duration. The tick runs once per frame in `run()` using the real
        // measured frame delta instead.

        // Block briefly for the FIRST event, then drain everything already
        // buffered. Input events (mouse drag during a copy selection, mouse
        // wheel, key auto-repeat) arrive in bursts far faster than one per
        // frame - consuming exactly one event per loop iteration let the
        // internal event queue back up, so the selection highlight / cursor
        // visibly lagged behind the mouse and then "normalized" once the
        // burst ended. Draining the whole buffer per call applies every
        // pending input BEFORE the next render, keeping the cursor speed
        // constant at any event rate.
        if !event::poll(wait)? {
            return Ok(false);
        }

        let mut quit = false;
        loop {
            let evt = event::read()?;
            if self.process_event(evt)? {
                quit = true;
                break;
            }
            if !event::poll(Duration::from_millis(0))? {
                break;
            }
        }
        Ok(quit)
    }

    /// Dispatch a single input event. Returns `Ok(true)` when the app should
    /// quit. Extracted from `handle_events` so a whole buffered batch can be
    /// drained with the same per-event semantics.
    pub(super) fn process_event(&mut self, event: Event) -> io::Result<bool> {
        match event {
            Event::Key(key) => {
                if key.kind == KeyEventKind::Press {
                    return self.process_key_event(key);
                }
            }
            Event::FocusGained => {
                self.terminal_focused = true;
            }
            Event::FocusLost => {
                self.terminal_focused = false;
                self.prompt_eye_mouse_at = None;
                self.prompt_eye_pressed = false;
            }
            Event::Resize(_w, _h) => {}
            Event::Paste(text) => {
                // A registration panel (hook, MCP server) owns the
                // keyboard while open: paste into its active field.
                if self.is_registration_form_open() {
                    self.paste_registration_form(&text);
                } else if self.is_text_input_visible() {
                    self.paste_text_input(&text);
                } else if matches!(self.mode(), AppMode::Issues) {
                    self.issues_view.paste_draft(&text);
                } else if self.question_dialog.visible && matches!(self.mode(), AppMode::Session) {
                    // Paste into the inline question dialog's text answer.
                    self.question_dialog.handle_paste(&text);
                } else if self.is_rag_mode() {
                    self.handle_rag_paste(&text);
                } else {
                    self.prompt_view.note_activity();
                    self.prompt_view.handle_paste(&text);
                    self.slash_menu_refresh();
                }
            }
            Event::Mouse(crossterm_mouse) => {
                self.handle_mouse_event(crossterm_mouse)?;
            }
        }

        Ok(false)
    }

    /// The session the running main loop's events belong to.
    ///
    /// The loop's events carry no session id - the harness thread sends into
    /// one app-wide channel - so the owner is the session the loop was started
    /// for (`active_loop_session_id`), falling back to the viewed session when
    /// no loop owner is recorded (legacy/terminal-less paths). The app runs at
    /// most one main loop at a time (the global `Working` status is the submit
    /// gate), which is what makes this mapping unambiguous.
    ///
    /// Every main-loop handler MUST resolve both the transcript and the reply
    /// attempt through this one value: resolving the VIEWED session instead is
    /// how a background turn's deltas, tool cards, find output and errors
    /// ended up in whichever chat the user had switched to.
    ///
    /// A loop whose owner was deleted is rejected outright: the legacy
    /// no-owner fallback must not reroute its late events to the viewed
    /// session.
    fn reply_owner(&self) -> Option<String> {
        if self.deleted_loop_session_id.is_some() {
            return None;
        }
        self.active_loop_session_id
            .clone()
            .or_else(|| self.state.current_session_id.clone())
    }

    /// Close the running turn's owner bookkeeping: release the cache pin
    /// (the turn is over) and, when the owner was left in the background,
    /// its session open-lock - the viewed owner keeps its own lock.
    fn end_loop_owner_turn(&mut self) {
        self.background_issue_turn = false;
        self.state.unpin_session();
        if let Some(owner) = self.active_loop_session_id.clone()
            && self.state.current_session_id.as_deref() != Some(owner.as_str())
        {
            self.session_store.release_session_lock_after_writes(&owner);
        }
    }

    /// The turn is over (`Done`/`Stopped`/`Error`): finish the attempt of the
    /// sessions it could belong to - flushing the whitespace its last delta
    /// staged and discarding a retried partial that never re-streamed - and
    /// drop it. A background loop's owner is sealed alongside the viewed
    /// session so a late terminal event cannot leave a staged partial behind.
    fn seal_stream_attempt(&mut self) {
        let mut owners: Vec<String> = Vec::new();
        if let Some(sid) = self.state.current_session_id.clone() {
            owners.push(sid);
        }
        if let Some(sid) = self.active_loop_session_id.clone()
            && !owners.contains(&sid)
        {
            owners.push(sid);
        }
        for sid in owners {
            if let Some(mut attempt) = self.replies.remove(&sid) {
                if let Some(session) = self.state.session_cache.get_mut(&sid) {
                    attempt.finish(session);
                }
            }
        }
    }

    fn close_native_question(&mut self) {
        if self.question_dialog.visible && self.question_dialog.is_native() {
            self.question_dialog.visible = false;
            self.question_dialog.submitted = false;
            if self.active_loop_session_id.is_some()
                && self.active_loop_session_id == self.state.current_session_id
            {
                self.prompt_view.focus();
            }
        }
    }

    pub(super) fn submit_question_dialog(&mut self) {
        let _ = self
            .answer_tx
            .send(Ok(self.question_dialog.build_answers()));
        self.question_dialog.visible = false;
        self.question_dialog.submitted = false;
        self.prompt_view.focus();
    }

    pub(super) fn dismiss_question_dialog(&mut self, stop_local: bool) {
        let rejection = if self.question_dialog.is_native() {
            self.question_dialog
                .native_question_id()
                .map(morpheus::session::external::native_question_rejection)
        } else {
            if stop_local {
                self.stop_signal
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Some("User dismissed the question dialog".into())
        };
        self.question_dialog.visible = false;
        self.question_dialog.submitted = false;
        if let Some(rejection) = rejection {
            let _ = self.answer_tx.send(Err(rejection));
        }
        self.prompt_view.focus();
    }

    pub(super) fn poll_events(&mut self) {
        self.poll_native_history();
        use crate::types::{
            Message, MessageRole, Part, SessionStatus, TextPart, ToolPart, ToolStatus,
        };
        use crate::ui::toast::{ToastOptions, ToastVariant};

        while let Ok(event) = self.event_rx.try_recv() {
            // MAIN-AGENT MIRROR: while the `/agents` split is open AND the
            // main-agent mirror was explicitly opened (Ctrl+P), project
            // main-loop events into the Right Panel's subagent-window
            // viewer. A no-op otherwise (see `mirror_main_event`). The
            // projection runs BEFORE the match because the chat handlers
            // below consume the event by value. `running` follows the
            // loop status AT ARRIVAL - the terminal arms below seal the
            // mirror explicitly, before they flip the status.
            self.mirror_main_event(
                &event,
                self.state.status == crate::types::SessionStatus::Working,
            );
            match event {
                // /agents split: a pane streamed a live event. The pane's
                // own SubagentActivity does all the coalescing - the same
                // state machine the right-panel sub-agent box uses. A split
                // PARKED in the background (user left the mode with the
                // turn running) is an equal sink: the stream follows the
                // pane objects, not the screen.
                HarnessEvent::AgentsPaneEvent {
                    mut pane,
                    pane_id,
                    epoch,
                    turn,
                    event,
                } => {
                    // Route by the pane's stable identity FIRST: a pane set
                    // rebuilt around a running turn (a fresh picker confirm
                    // that keeps the pane) moved the pane to a new index -
                    // the id still finds it, so the stream follows the pane
                    // instead of dying or corrupting a replacement. The
                    // epoch gate below only judges events that name no live
                    // pane.
                    match either_split(&self.agents_split, &self.parked_agents_split)
                        .and_then(|split| split.pane_index_by_id(pane_id))
                    {
                        Some(resolved) => pane = resolved,
                        // The pane is gone (dropped by a rebuild, or the
                        // whole set torn down): its turn was cancelled with
                        // it - the event must never land in a replacement
                        // pane that merely shares the index.
                        None if pane_id != 0 => continue,
                        // Unstamped senders (`pane_id == 0` - the zero is
                        // reserved, no live pane carries it): the split
                        // generation still guards them - a stale epoch means
                        // the set was replaced or torn down while the turn
                        // was being cancelled.
                        None if epoch != self.agents_pane_epoch => continue,
                        None => {}
                    }
                    // The turn gate: an event of a turn this pane is no
                    // longer running (a stop retired it, best-effort - the
                    // thread keeps winding down) must never paint into the
                    // turn that replaced it. Unstamped senders (chrome
                    // refreshes, replay) always pass.
                    if turn != 0
                        && either_split(&self.agents_split, &self.parked_agents_split)
                            .is_some_and(|split| split.turn_id(pane) != turn)
                    {
                        continue;
                    }
                    let mut profiles_changed = false;
                    let target =
                        either_split_mut(&mut self.agents_split, &mut self.parked_agents_split);
                    // Pane chrome, not timeline content: the session's
                    // serving pair lands on the pane (the prompt badge
                    // reads it), everything else streams into the
                    // activity as before.
                    if let SubagentEvent::SessionModel {
                        model,
                        model_label,
                        provider,
                        provider_label,
                        reasoning,
                    } = &event
                    {
                        if let Some(split) = target {
                            split.set_session_info(
                                pane,
                                crate::routes::session::agents_split::AgentSessionInfo {
                                    model: model.clone(),
                                    model_label: model_label.clone(),
                                    provider: provider.clone(),
                                    provider_label: provider_label.clone(),
                                    reasoning: reasoning.clone(),
                                },
                            );
                            profiles_changed = true;
                        }
                    } else if let SubagentEvent::Commands { commands } = &event {
                        // Pane chrome like `SessionModel`: the agent's own
                        // slash commands cache on the pane (the focused
                        // pane's slash menu reads it through `slash_source`).
                        if let Some(split) = target {
                            split.set_agent_commands(pane, commands.clone());
                            profiles_changed = true;
                        }
                    } else if let SubagentEvent::ConfigOptions { options } = &event {
                        // Pane chrome like `SessionModel`: the config options
                        // cache on the pane (the standardized config boxes
                        // the mapped command groups open read it). The model
                        // option's `current` is the HARNESS default - every
                        // fresh connection reports it regardless of the
                        // persisted pick - so the persisted per-agent pick is
                        // seeded OVER it: the box's selected dot and the
                        // badge must show the model that will actually serve
                        // the turn (dispatch seeds the same pick; this keeps
                        // the visible truth aligned with it). A pick the
                        // option's own value list no longer offers is left
                        // out: the harness dropped that model, and a stale
                        // badge would lie about the serving default. Seeding
                        // is unconditional - a real `session/new` reports the
                        // harness default as a NON-empty `current`, so guarding
                        // on emptiness would skip the seed and the dot would
                        // show the default instead of the persisted pick.
                        // Every user confirm rewrites the store, so the
                        // persisted record always IS the user's freshest
                        // choice - except on a SIBLING pane of the same
                        // agent: there the pane's own confirm recorded a
                        // pane-local pick (`picked_config_ids`) that
                        // dispatch serves, so the seed must not stomp it
                        // (the same precedence `turn_picks` applies).
                        if let Some(split) = target {
                            let mut options = options.clone();
                            // The model option's id, resolved the SAME
                            // two-pass way dispatch resolves it
                            // (`model_option_id`): cline carries BOTH a
                            // provider and a model option under category
                            // `model`, and a flat id-or-category scan would
                            // seed the provider option's badge.
                            let model_id = morpheus::coordinator::turn::model_option_id(&options)
                                .map(str::to_string);
                            if let Some(p) = split.panes.get(pane) {
                                // The seed value in precedence order - the
                                // same order `turn_picks` applies: the
                                // pane's OWN pick (its cached current, when
                                // it confirmed this very option) outranks
                                // the global record. A sibling pane's
                                // confirm rewrote the store; seeding that
                                // record over THIS pane's fresher choice
                                // would show a dot the turn will not serve.
                                // When the pane's pick is missing from the
                                // cache or the value list, the seed falls
                                // through (empty current filters out of the
                                // output picks in dispatch, so the persisted
                                // record; a dropped value skips the seed and
                                // the dot shows what the turn will really
                                // serve) - display and dispatch stay aligned.
                                let pane_picked_current = model_id
                                    .as_ref()
                                    .filter(|id| {
                                        p.picked_config_ids.iter().any(|picked| picked == *id)
                                    })
                                    .and_then(|id| {
                                        p.config_options
                                            .as_ref()
                                            .and_then(|opts| opts.iter().find(|o| &o.id == id))
                                            .map(|o| o.current.clone())
                                    })
                                    .filter(|current| !current.is_empty());
                                let persisted =
                                    self.agents_model_picks.get(&p.agent).map(str::to_string);
                                if let Some(seed) = pane_picked_current.or(persisted)
                                    && let Some(model_id) = model_id.as_deref()
                                    && let Some(option) =
                                        options.iter_mut().find(|o| o.id == model_id)
                                    && option.values.iter().any(|v| v.value == seed)
                                {
                                    option.current = seed;
                                }
                            }
                            split.set_agent_config_options(pane, options);
                            profiles_changed = true;
                        }
                    } else if let SubagentEvent::Modes { modes, current } = &event {
                        // Pane chrome like `SessionModel`: the advertised
                        // session modes cache on the pane (the client's own
                        // mode maps onto one of them for the NEXT turn's
                        // `session/set_mode` binding).
                        if let Some(split) = target {
                            split.set_agent_modes(pane, modes.clone(), current.clone());
                            profiles_changed = true;
                        }
                    } else if let SubagentEvent::PermissionRequest {
                        call_id,
                        title,
                        kind,
                        raw_input,
                        options,
                    } = &event
                    {
                        // The pane's OWN pending permission (the non-Yolo
                        // modes route `session/request_permission` here):
                        // the box opens over the pane and the user's answer
                        // flows back through the pane's channel. Default
                        // selection: the first allow-kind option (mirrors
                        // the main dialog's "Allow Once" default). Two
                        // guards keep the box honest:
                        // - only a RUNNING pane opens a box (a request the
                        //   turn thread emitted microseconds before the stop
                        //   landed must not paint a dead box over an idle
                        //   pane - the ACP handler already answered
                        //   `Cancelled` on the closed channel);
                        // - an existing pending request is never
                        //   overwritten (a pipelined second request whose
                        //   handler already got `Cancelled` would otherwise
                        //   show a dead box and cross-wire the first
                        //   request's answer).
                        if let Some(split) = target
                            && split.panes.get(pane).is_some_and(|p| p.running)
                            && split.pending_permission(pane).is_none()
                        {
                            let selected = options
                                .iter()
                                .position(|o| o.kind == "allow_always")
                                .or_else(|| options.iter().position(|o| o.kind == "allow_once"))
                                .unwrap_or(0);
                            split.set_pending_permission(
                                pane,
                                crate::routes::session::agents_split::PanePermissionRequest {
                                    call_id: call_id.clone(),
                                    title: title.clone(),
                                    kind: *kind,
                                    raw_input: raw_input.clone(),
                                    options: options.clone(),
                                    selected,
                                },
                            );
                        }
                    } else if let Some(split) = target {
                        if let SubagentEvent::ToolCall { kind, tool, .. } = &event
                            && let Some(category) = morpheus::agent_profiles::observed_capability(
                                *kind,
                                tool.as_deref(),
                            )
                            && let Some(pane) = split.panes.get_mut(pane)
                        {
                            profiles_changed = pane.observed_tools.insert(category);
                        }
                        split.apply_event(pane, &event);
                    }
                    if profiles_changed {
                        self.sync_agents_pane_registry();
                    }
                    // A Commands/ConfigOptions landing on the FOCUSED pane
                    // swaps the slash menu's spinner row for the real list
                    // (idempotent no-op for every other pane).
                    if matches!(
                        &event,
                        SubagentEvent::Commands { .. } | SubagentEvent::ConfigOptions { .. }
                    ) {
                        super::agents_dispatch::sync_slash_source(self);
                    }
                    // The pane's mirror in the shared subagent list follows
                    // the same stream (pane-index routed; see
                    // `sync_agents_pane_mirrors`).
                    self.sync_agents_pane_mirrors();
                }
                // /agents split: a pane's turn ENDED. The final report is
                // appended to the pane's activity so it is the last thing
                // visible; the session id seeds the pane's next resume.
                HarnessEvent::AgentsPaneDone {
                    mut pane,
                    pane_id,
                    epoch,
                    turn,
                    output,
                    stop_reason,
                    session,
                } => {
                    // The same identity routing the streamed events apply:
                    // the Done belongs to the pane its id names. A rebuilt
                    // set that kept the pane retargets the index (the turn
                    // SURVIVED the re-pick - its report lands in the pane's
                    // new slot); a pane the rebuild dropped delivers
                    // nothing - its terminal report must never seed a
                    // replacement pane's session id, seal the retargeted
                    // mirror, or bind into the CURRENT session's metadata
                    // under a same-named pane. The epoch gate only judges
                    // unstamped senders.
                    match either_split(&self.agents_split, &self.parked_agents_split)
                        .and_then(|split| split.pane_index_by_id(pane_id))
                    {
                        Some(resolved) => pane = resolved,
                        None if pane_id != 0 => continue,
                        None if epoch != self.agents_pane_epoch => continue,
                        None => {}
                    }
                    // The turn gate FIRST: a force-closed turn was closed
                    // synthetically (Ctrl+X), and its thread keeps winding
                    // down - if the pane's next turn (a queued message, or a
                    // prompt sent right after the stop) already began, this
                    // Done closes THAT turn. It used to: `running` went
                    // false and the new turn's stop signal was dropped, so
                    // the agent kept working behind an idle-looking pane and
                    // every further Ctrl+X returned early on `!p.running` -
                    // the "uninterruptible pane" bug. Unstamped (0) senders
                    // keep the old behaviour.
                    if turn != 0
                        && either_split(&self.agents_split, &self.parked_agents_split)
                            .is_some_and(|split| split.turn_id(pane) != turn)
                    {
                        log::info!(
                            target: "laya",
                            "a stale /agents pane Done (turn {turn}) is dropped: the pane already \
                             began another turn"
                        );
                        continue;
                    }
                    // A pane whose turn was already force-closed (the
                    // Ctrl+X interrupt's synthetic Done) or reset
                    // by a slot swap is NOT running: a late real Done from
                    // the winding-down turn thread must not append a
                    // second closure into the timeline, rebind a session,
                    // or re-resolve registry work already settled.
                    let pane_idle = either_split(&self.agents_split, &self.parked_agents_split)
                        .and_then(|split| split.panes.get(pane))
                        .is_none_or(|p| !p.running);
                    if pane_idle {
                        continue;
                    }
                    // Take the session id up front: the pane bookkeeping and
                    // the persistence below both want it, and the match-arm
                    // binding owns the value (no Copy).
                    let binding = session;
                    // How the turn ended, parsed ONCE from the wire spelling
                    // and shared by every consumer below (the pane timeline,
                    // the registry delivery, the mirror). The pane produces the
                    // reason from its own terminal event now, so a guard stop
                    // or a cut stream arrives as `incomplete`/`partial` and
                    // can never be mistaken for a deliberate interrupt.
                    let mut end = morpheus::harness::agent_coworkers::AgentCoworkerTurnEnd::parse(
                        &stop_reason,
                    );
                    // A request-budget stop with NO assistant text produced
                    // nothing the requester can use: that is an incomplete
                    // turn, not a truncation with a report. With report text
                    // present the `Partial` reading stands.
                    if stop_reason == "max_turn_requests" && output.trim().is_empty() {
                        end = morpheus::harness::agent_coworkers::AgentCoworkerTurnEnd::Incomplete;
                    }
                    let target =
                        either_split_mut(&mut self.agents_split, &mut self.parked_agents_split);
                    if let Some(split) = target {
                        morpheus::harness::agent_coworkers::set_coworker_active_turn(
                            split.panes[pane].id,
                            None,
                        );
                        split.set_running(pane, false);
                        split.set_stop_signal(pane, None);
                        // The turn is over: any still-pending permission
                        // request belongs to a turn the ACP handler just
                        // saw end (the closed receiver answers `Cancelled`
                        // per the spec) - the box must not outlive it.
                        split.clear_permission(pane);
                        // A failed ACP turn (`session = None`) leaves the
                        // session unusable: drop the handle so the next
                        // dispatch opens a fresh one. The last known id stays
                        // in `session_id` and is still offered as the resume
                        // attempt, exactly like the per-turn path's
                        // degradation. The native OpenCode transport reports
                        // the id even on failure (its server persists the
                        // session), so that path keeps the binding and the
                        // next dispatch rebuilds the dead handle from it.
                        if binding.is_none()
                            && let Some(handle) =
                                split.panes.get_mut(pane).and_then(|p| p.acp_session.take())
                        {
                            handle.shutdown();
                        }
                        if let (Some(id), Some(p)) = (binding.as_ref(), split.panes.get_mut(pane)) {
                            // The session id seeds the pane's next resume.
                            p.session_id = Some(id.clone());
                        }
                        // The report closes the pane's turn THROUGH the
                        // pane's own deduplication (`finish_turn`): the
                        // stream already played the final message into the
                        // timeline, and appending the report raw would let
                        // the coalescer merge it into that same entry -
                        // the "answer twice" bug.
                        split.finish_turn(pane, &output, end);
                        // The pane's report now has voice controls; with
                        // auto-generation on, prepare its audio in the
                        // background (never playing it unasked).
                        if self.speech.auto_generate() {
                            split.generate_pane_voice(pane, &self.session_store);
                        }
                    }
                    self.sync_agents_pane_registry();
                    // The bridge's completion half: a pane turn the
                    // `agents_call` registry was tracking resolves HERE,
                    // keyed by the pane's registry id (the App never knows
                    // request ids). Wait-mode callers unblock with the
                    // report; background callers park it for their drain.
                    // The pane id is computed from the live-or-parked split
                    // BEFORE the mutable borrow below - a pane that left
                    // the set resolves nothing (its requests were failed by
                    // `set_coworkers` already).
                    let registry_id = either_split(&self.agents_split, &self.parked_agents_split)
                        .and_then(|split| split.pane_registry_id(pane));
                    let requester = registry_id.and_then(|id| {
                        // A failure's text IS the reason; a successful turn's
                        // text is the report. `end` rides along so the
                        // requester can qualify it (see `report_block`).
                        let report = if end.is_failure() {
                            Err(output.clone())
                        } else {
                            Ok(output.clone())
                        };
                        morpheus::harness::agent_coworkers::complete_request(
                            &id,
                            morpheus::harness::agent_coworkers::AgentCoworkerReport::new(
                                report, end,
                            ),
                        )
                    });
                    // The pane just freed: the user's OWN queues are served
                    // first (the human outranks an agent's queued
                    // `agents_call`, and inside that pass "next request"
                    // outranks "next loop" - it is the delivery an ACP pane's
                    // turn could not take mid-prompt, so it goes out the
                    // moment that prompt completes), then the queue service
                    // may dispatch its next queued agent message in this same
                    // frame - the user turn, when it started, leaves the pane
                    // running so the agent request keeps waiting its turn.
                    // Independent of the registry: a pane with no registry id
                    // (a set rebuilt under the turn) still owns its queues.
                    self.serve_agents_pane_user_queues();
                    self.serve_agents_pane_queues();
                    // The wake promise (issue: the main agent must be woken by
                    // the report of a pane turn IT initiated, and never
                    // disturbed by a user-initiated pane turn): a
                    // MAIN-requested pane turn that completed while the main
                    // loop is idle starts a fresh main-agent turn carrying the
                    // report.
                    self.wake_main_agent_if_promised(requester);
                    // The mirror finishes: it inherits the pane's ALREADY-CLOSED
                    // timeline (`close_turn` ran in `finish_turn` above - the
                    // report is its LAST chronological entry) and the list
                    // entry stops spinning. Runs even when the split is gone
                    // (no pane to read from - the sync would no-op; the
                    // binding below still persists).
                    self.finish_agents_pane_mirror(pane, end.is_failure());
                    // Persist the binding for the NEXT open: a `Name` pane
                    // promotes to `Bound { agent, session_id }` in the
                    // session metadata, so a mode switch or app restart
                    // resumes THIS agent context. (Only for the CURRENT
                    // epoch: a set replaced or torn down mid-turn delivers
                    // its terminal Done stale and was already dropped
                    // above - its session id belongs to a pane set that no
                    // longer exists.)
                    if let Some(id) = binding {
                        self.bind_agents_pane_session(pane, id);
                    }
                }
                // /agents split: a pane's cold-restore REPLAY ended. The
                // replay stream (if any) already landed through the event
                // arm above; this terminal event clears the pane's
                // rehydrating flag and re-syncs its mirror out of the
                // spinner. A failed pass is surfaced on the pane itself -
                // the transcript is empty and the pane input works as
                // usual, so a toast would only shout at a degraded,
                // self-healing state.
                HarnessEvent::AgentsPaneReplayed {
                    mut pane,
                    pane_id,
                    epoch,
                    ok,
                    error,
                } => {
                    // Identity routing, same as the streamed events: the
                    // replay belongs to the pane its id names, wherever a
                    // rebuild moved it. The epoch gate only judges
                    // unstamped senders.
                    match either_split(&self.agents_split, &self.parked_agents_split)
                        .and_then(|split| split.pane_index_by_id(pane_id))
                    {
                        Some(resolved) => pane = resolved,
                        None if pane_id != 0 => continue,
                        None if epoch != self.agents_pane_epoch => continue,
                        None => {}
                    }
                    let target =
                        either_split_mut(&mut self.agents_split, &mut self.parked_agents_split);
                    if let Some(split) = target
                        && let Some(p) = split.panes.get_mut(pane)
                    {
                        p.rehydrating = false;
                        if !ok {
                            p.activity.apply(&SubagentEvent::Message {
                                text: format!("[replay failed] {error}"),
                            });
                        }
                    }
                    self.sync_agents_pane_mirrors();
                }
                HarnessEvent::ContextItemRecorded {
                    item_id,
                    user,
                    call_item_id,
                    tool_name,
                    compaction,
                } => {
                    // Count committed checkpoints, not lifecycle Finished
                    // notifications: nested fallbacks may emit several of
                    // those for a single applied compaction.
                    if compaction && self.telemetry.enabled() {
                        self.session_telemetry.record_compaction();
                    }
                    let owner = self
                        .active_loop_session_id
                        .as_ref()
                        .or(self.state.current_session_id.as_ref())
                        .cloned();
                    let stream_message = owner
                        .as_ref()
                        .and_then(|owner| self.replies.get(owner))
                        .and_then(ReplyAttempt::streaming_message_id)
                        .cloned();
                    if let Some(owner) = owner
                        && let Some(session) = self.state.session_cache.get_mut(&owner)
                    {
                        let message_id = if let Some(call_id) = call_item_id {
                            session
                                .ctx_ids
                                .iter()
                                .find(|(_, ids)| ids.contains(&call_id))
                                .map(|(id, _)| id.clone())
                        } else if let Some(tool_name) = tool_name {
                            // Heuristic fallback: with parallel calls of the SAME
                            // tool this can pick the wrong message. Harmless for
                            // the model (semantic identity comes from the native
                            // call_id groups); ctx_ids here is display bookkeeping.
                            session.messages.iter().rev().find(|m| m.parts.iter().any(|p| matches!(p, Part::Tool(t) if t.tool == tool_name && t.status == ToolStatus::Running))).map(|m| m.id.clone())
                        } else if compaction {
                            session
                                .messages
                                .iter()
                                .rev()
                                .find(|m| {
                                    m.parts
                                        .iter()
                                        .any(|p| matches!(p, Part::Compaction(c) if c.is_running()))
                                })
                                .map(|m| m.id.clone())
                        } else if user {
                            session
                                .messages
                                .iter()
                                .rev()
                                .find(|m| m.role == MessageRole::User)
                                .map(|m| m.id.clone())
                        } else {
                            stream_message.or_else(|| {
                                session
                                    .messages
                                    .iter()
                                    .rev()
                                    .find(|m| m.role == MessageRole::Assistant)
                                    .map(|m| m.id.clone())
                            })
                        };
                        if let Some(message_id) = message_id {
                            let ids = session.ctx_ids.entry(message_id).or_default();
                            if !ids.contains(&item_id) {
                                ids.push(item_id);
                            }
                        }
                    }
                }
                HarnessEvent::BeginAssistant => {
                    // A new streaming attempt starts: what follows belongs to
                    // THIS attempt. ClearAssistant may later discard only the
                    // message opened here - never older transcript content.
                    // The attempt is keyed by the loop's owner, so a
                    // background turn never opens a bubble in the viewed chat.
                    if let Some(sid) = self.reply_owner()
                        && let Some(session) = self.state.session_cache.get_mut(&sid)
                    {
                        self.replies.entry(sid).or_default().begin(session);
                    }
                }
                HarnessEvent::ClearAssistant => {
                    // The SDK retried a mid-stream failure: the retried
                    // response would otherwise concatenate with the partial
                    // one. Instead of REMOVING the partial message (which
                    // made the whole chat block vanish and reappear on every
                    // retry - the "blinking chat" symptom during long
                    // reasoning phases, where mid-stream resets are most
                    // likely), KEEP it staged: the retried stream's first
                    // delta clears the partial in place and re-streams into
                    // the same bubble (same id, same position, no reflow
                    // jump). Scoped to the message the attempt opened
                    // (BeginAssistant) AND to the session the attempt
                    // belongs to - a session switch during a background loop
                    // must never let a late reset reach another session's
                    // transcript. If no delta ever arrives, the terminal
                    // handlers prune the stale partial.
                    if let Some(sid) = self.reply_owner() {
                        self.replies.entry(sid).or_default().retry();
                    }
                }
                HarnessEvent::Token { text } => {
                    // The attempt machine decides whether this delta is noise
                    // (staged whitespace) or visible; the surface only reacts
                    // to a visible change.
                    let Some(sid) = self.reply_owner() else {
                        continue;
                    };
                    let Some(session) = self.state.session_cache.get_mut(&sid) else {
                        continue;
                    };
                    let effect = self.replies.entry(sid).or_default().append(&text, session);
                    if effect == ReplyEffect::Unchanged {
                        continue;
                    }
                    if effect == ReplyEffect::Opened && self.telemetry.enabled() {
                        self.session_telemetry.record_message();
                    }
                    // Streaming text means the model is generating a response:
                    // the default spinner state (also restores it after a
                    // reasoning segment). Skipped for noise deltas, so
                    // whitespace never restarts the status glyph at frame 0
                    // (which froze the pondering animation mid-stream).
                    self.set_agent_activity(crate::types::AgentActivity::Working);
                }

                HarnessEvent::ToolCall {
                    tool,
                    input,
                    call_ref,
                } => {
                    // Telemetry aggregate: allowlisted/normalized tool name.
                    self.telemetry_tool_call(&tool);
                    // The spinner label follows the tool now running; the
                    // matching ToolResult/ToolError restores the default.
                    self.set_agent_activity(crate::types::AgentActivity::for_tool(&tool));
                    // The attempt ended - its message is now transcript
                    // history (tool parts attach below); a future reset must
                    // never reach it. A retried partial whose replacement
                    // arrived as this tool call is discarded now, not left on
                    // screen until the turn ends.
                    if let Some(sid) = self.reply_owner()
                        && let Some(session) = self.state.session_cache.get_mut(&sid)
                    {
                        self.replies.entry(sid).or_default().tool_call(session);
                    }
                    // Start PTY tracking for bash calls
                    let external_ref = call_ref.as_deref().filter(|id| id.starts_with("external:"));
                    if tool == "bash_run" && external_ref.is_none() {
                        let command = input.get("command").and_then(|v| v.as_str()).unwrap_or("");
                        self.state.right_panel.start_pty(command.to_string(), None);
                        self.state.right_panel.scroll_to_bottom();
                    }
                    // Start PTY tracking for subagent calls
                    if tool == "subagent_call" {
                        let agent = input.get("agent").and_then(|v| v.as_str()).unwrap_or("");
                        let msg = input.get("input").and_then(|v| v.as_str()).unwrap_or("");
                        // A new session of the same agent CLI supersedes the
                        // queue's previous entries inside `start_pty` (they
                        // leave the default display but stay reachable via
                        // ← navigation). Different agents coexist.
                        let cmd = format!("subagent: {agent}");
                        self.state.right_panel.start_pty(cmd, None);
                        // WINDOW BINDING (the cross-pairing fix): this
                        // call_ref is the routing identity every stream,
                        // report and notification of THIS call carries back.
                        // The echo below lands in the window bound HERE -
                        // two parallel spawns of the same CLI each bind
                        // their own window, so input1 can never pair with
                        // output2.
                        self.state
                            .right_panel
                            .bind_last_pty_call_ref(call_ref.clone());
                        // List-entry metadata: the task description (required
                        // for non-review calls - validated at dispatch - and
                        // inferred as `code-review-NN` for a review call that
                        // omitted it) plus the review flag.
                        self.state.right_panel.set_last_subagent_meta(
                            agent,
                            input.get("description").and_then(|v| v.as_str()),
                            input
                                .get("code_review")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                        );
                        // Show the input message as the first lines of the
                        // dialogue: the linear chat flow - prompt, then
                        // the subagent's answer. The echo is stored
                        // VERBATIM on the window (`input_echo` field) and
                        // wears the `│` input rail at paint time; the
                        // section scrolls, so a long prompt never buries
                        // anything.
                        self.state
                            .right_panel
                            .set_last_subagent_input_echo(agent, Some(msg));
                        self.state.right_panel.scroll_to_bottom();
                    }

                    // Save a clone of input before it moves into the ToolPart
                    let input_clone = input.clone();

                    let Some(owner) = self.reply_owner() else {
                        continue;
                    };
                    let Some(session) = self.state.session_cache.get_mut(&owner) else {
                        continue;
                    };
                    let mut tool_call_id = format!(
                        "call-{}",
                        TOOL_CALL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    );
                    if let Some(reference) = external_ref {
                        tool_call_id.push(':');
                        tool_call_id.push_str(reference);
                    }
                    let part = Part::Tool(ToolPart {
                        tool: tool.clone(),
                        input,
                        output: None,
                        status: ToolStatus::Running,
                        // Unique per-part identity: the key that per-box
                        // expand/collapse state is keyed by. Without it all
                        // boxes of a tool type shared one key and toggled
                        // together (live parts used to be created with None).
                        tool_call_id: Some(tool_call_id.clone()),
                        is_start: true,
                        is_streaming: false,
                        cached_line_count: None,
                        lsp_notes: None,
                    });
                    match session.messages.last_mut() {
                        Some(msg) if msg.role == MessageRole::Assistant => msg.parts.push(part),
                        _ => {
                            if self.telemetry.enabled() {
                                self.session_telemetry.record_message();
                            }
                            session.messages.push(Message {
                                id: format!("msg-{}", session.messages.len()),
                                role: MessageRole::Assistant,
                                parts: vec![part],
                                created_at: std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .unwrap_or_default()
                                    .as_millis() as u64,
                                agent: None,
                                model: None,
                            });
                        }
                    }
                    // Session borrow dropped; pre-create the spinner for the
                    // new tool call so the beam is visible even if ToolResult
                    // arrives before the next render (fast tools like read).
                    // Pre-create ONLY under the key the part's renderer will
                    // actually use (render_generic-managed tools pre-create
                    // under the generic key; spinner-less renderers skip - a
                    // pre-created entry under a key no renderer reads leaks
                    // one forever-Active spinner per call).
                    // A background turn's tool never enters the VIEWED
                    // session's render state: its card is drawn from its own
                    // transcript when the user returns to that session.
                    if self.state.current_session_id.as_deref() != Some(owner.as_str()) {
                        continue;
                    }
                    let display = crate::routes::session::tool_render::tool_display(&tool);
                    let part_idx = self
                        .state
                        .current_session()
                        .and_then(|s| s.messages.last())
                        .map(|m| m.parts.len().saturating_sub(1))
                        .unwrap_or(0);
                    let tool_id = crate::routes::session::tool_render::renderer_spinner_key(
                        display,
                        Some(tool_call_id.as_str()),
                        part_idx as u16,
                    );
                    if let Some(tool_id) = tool_id {
                        let text = {
                            let temp_part = ToolPart {
                                tool: tool.clone(),
                                input: input_clone,
                                output: None,
                                status: ToolStatus::Running,
                                tool_call_id: None,
                                is_start: false,
                                is_streaming: false,
                                cached_line_count: None,
                                lsp_notes: None,
                            };
                            crate::routes::session::tool_render::tool_inline_text(&temp_part)
                        };
                        let highlight = crate::routes::session::tool_render::tool_color(display)
                            .map(|c| {
                                let (r, g, b) = match c {
                                    Color::Rgb(r, g, b) => (r, g, b),
                                    _ => (128, 128, 128),
                                };
                                RGBA::from_ints(r, g, b, 255)
                            })
                            .unwrap_or(RGBA::from_ints(128, 128, 128, 255));
                        let base = self.theme.text;
                        let mut spinner = HighlightSpinner::new(&text, highlight, base);
                        spinner.set_beam_pos(0.0);
                        self.session_view
                            .tool_state
                            .tool_spinners
                            .insert(tool_id, spinner);
                    }
                }

                HarnessEvent::ExternalToolUpdate {
                    call_ref,
                    tool,
                    input,
                    output,
                } => {
                    if let Some(owner) = self.reply_owner()
                        && let Some(session) = self.state.session_cache.get_mut(&owner)
                        && let Some(part) = external_tool_part(session, &call_ref)
                    {
                        part.tool = tool;
                        if let Some(input) = input {
                            part.input = input;
                        }
                        if let Some(output) = output {
                            part.output = Some(output);
                        }
                    }
                }
                HarnessEvent::ToolResult { output, call_ref } => {
                    // The tool is done - back to the default working state
                    // (the model's next response or tool call re-narrows it).
                    // Before the session borrow: the cache lookup below holds
                    // `self.state` for the rest of the block.
                    self.set_agent_activity(crate::types::AgentActivity::Working);
                    if let Some(call_ref) =
                        call_ref.as_deref().filter(|id| id.starts_with("external:"))
                    {
                        if let Some(owner) = self.reply_owner()
                            && let Some(session) = self.state.session_cache.get_mut(&owner)
                            && let Some(part) = external_tool_part(session, call_ref)
                        {
                            part.status = ToolStatus::Completed;
                            part.output = Some(output);
                        }
                        continue;
                    }
                    let Some(owner) = self.reply_owner() else {
                        // The owning loop is gone (its session was deleted):
                        // settle the bash PTY anyway so the panel cannot keep
                        // a Running window with no matching tool behind it.
                        self.state
                            .right_panel
                            .complete_last_bash_pty(output.clone());
                        continue;
                    };
                    let Some(session) = self.state.session_cache.get_mut(&owner) else {
                        self.state
                            .right_panel
                            .complete_last_bash_pty(output.clone());
                        continue;
                    };

                    // Find and complete the running tool part, capture its name
                    let mut completed_tool_name: Option<String> = None;
                    // The sub-agent CLI of the completed `subagent_call`
                    // part (from its INPUT): routes the panel completion to
                    // the right window (see `complete_last_pty_for_agent`).
                    let mut agent_hint: Option<String> = None;
                    'find_running: for msg in session.messages.iter_mut().rev() {
                        for part in msg.parts.iter_mut().rev() {
                            if let Part::Tool(tp) = part
                                && tp.status == ToolStatus::Running
                            {
                                completed_tool_name = Some(tp.tool.clone());
                                if tp.tool == "subagent_call" {
                                    // A MISSING agent means internal: the
                                    // window was created with the same
                                    // `unwrap_or("")` (blank CLI name), so
                                    // the hint is ALWAYS Some - `Some("")`
                                    // targets THAT window exactly and can
                                    // never land on a bash window or a
                                    // sibling background turn's window.
                                    agent_hint = Some(
                                        tp.input
                                            .get("agent")
                                            .and_then(|v| v.as_str())
                                            .unwrap_or("")
                                            .to_string(),
                                    );
                                }
                                tp.status = ToolStatus::Completed;
                                tp.output = Some(output.clone());
                                break 'find_running;
                            }
                        }
                    }

                    // Update the right panel TODO list when a plan write
                    // completed (applied below: `session` still borrows here).
                    let todo_update = if completed_tool_name.as_deref() == Some("plan_todo_write") {
                        crate::routes::session::right_panel::types::parse_todo_output(&output)
                    } else {
                        None
                    };

                    // Deduplicate plan_todo_write: only the LAST completed one keeps its output.
                    // Previous completed plan_todo_write parts get cleared so they render
                    // inline ("☰ TODO Write") instead of as full block TODOs.
                    if completed_tool_name.as_deref() == Some("plan_todo_write") {
                        let mut found_current = false;
                        for msg in session.messages.iter_mut().rev() {
                            for part in msg.parts.iter_mut().rev() {
                                if let Part::Tool(tp) = part
                                    && tp.tool == "plan_todo_write"
                                {
                                    if !found_current {
                                        // Skip the current (latest) plan_todo_write
                                        found_current = true;
                                    } else if tp.status == ToolStatus::Completed {
                                        // Clear output of previous completed plan_todo_write
                                        tp.output = None;
                                    }
                                }
                            }
                            // Only search the current assistant message
                            if msg.role == crate::types::MessageRole::User {
                                break;
                            }
                        }
                    }

                    if !self.state.right_panel.is_scrolled_up() {
                        self.state.right_panel.scroll_to_bottom();
                    }
                    // Harmless for subagent_call (PTY already Completed via finished:true,
                    // complete_last_pty is a no-op for non-Running sessions).
                    // Required for bash_run which only completes via ToolResult.
                    //
                    // Sub-agent guard (the leak fix, ToolResult twin): a
                    // `subagent_status` RESULT (the model's own poll) must
                    // never complete a window at all - a poll of a RUNNING
                    // task is pure JSON status, and completing the
                    // last-Running subagent window with it would both leak
                    // the JSON and mark a live turn finished. Same for a
                    // `subagent_call` result, which routes by the event's
                    // agent hint instead of the last-Running guess.
                    if completed_tool_name.as_deref() == Some("subagent_status") {
                        if let Some(todos) = todo_update {
                            self.state.right_panel.set_todos(todos);
                        }
                        continue;
                    }
                    if completed_tool_name.as_deref() == Some("subagent_call") {
                        // Per-call routing when the ref is present: the
                        // completion closes the window BOUND to the call -
                        // never a sibling's (two parallel spawns share the
                        // hint, never the ref). The routed variant falls
                        // back to the hint when the ref matches nothing.
                        self.state.right_panel.complete_last_pty_routed(
                            output.clone(),
                            call_ref.as_deref(),
                            agent_hint.as_deref(),
                        );
                        if let Some(todos) = todo_update {
                            self.state.right_panel.set_todos(todos);
                        }
                        continue;
                    }
                    // BASH-scoped completion: a main-agent tool result
                    // (`bash_run`, `plan_todo_write`, …) must never close a
                    // RUNNING background subagent window - with a parallel
                    // background turn, the subagent window IS the
                    // last-Running session, and the untargeted completion
                    // used to stamp the other tool's output into its body
                    // AND mark it Completed, so the later completion
                    // notification found no Running window and DROPPED the
                    // sub-agent's real report (the plan-JSON leak). The
                    // `subagent_call`/`subagent_status` arms above carry
                    // their own routing; everything else is a bash window.
                    self.state
                        .right_panel
                        .complete_last_bash_pty(output.clone());

                    if let Some(todos) = todo_update {
                        self.state.right_panel.set_todos(todos);
                    }
                }

                HarnessEvent::ToolError { error, call_ref } => {
                    // Telemetry aggregate: fingerprint-only representation,
                    // raw message discarded inside the accumulator.
                    self.telemetry_tool_error(&error);
                    // The failed tool is done - back to the default state.
                    // Before the session borrow (like ToolResult above): the
                    // reset must also run when the owning session is gone
                    // (cache lookup → None) - a deleted session must not
                    // leave the label stuck on the failed tool's state.
                    self.set_agent_activity(crate::types::AgentActivity::Working);
                    if let Some(call_ref) =
                        call_ref.as_deref().filter(|id| id.starts_with("external:"))
                    {
                        if let Some(owner) = self.reply_owner()
                            && let Some(session) = self.state.session_cache.get_mut(&owner)
                            && let Some(part) = external_tool_part(session, call_ref)
                        {
                            part.status = ToolStatus::Failed(error.clone());
                            if part.output.is_none() {
                                part.output = Some(error);
                            }
                        }
                        continue;
                    }
                    let Some(owner) = self.reply_owner() else {
                        // The owning loop is gone (its session was deleted):
                        // fail the bash PTY anyway so the panel cannot keep a
                        // Running window with no matching tool behind it.
                        self.state.right_panel.fail_last_bash_pty(error.clone());
                        continue;
                    };
                    let Some(session) = self.state.session_cache.get_mut(&owner) else {
                        self.state.right_panel.fail_last_bash_pty(error.clone());
                        continue;
                    };
                    // The failing tool's name routes the panel failure: a
                    // `subagent_call` whose dispatch failed must fail ITS
                    // OWN window (the agent hint comes from its input),
                    // while any other tool's error must never kill a
                    // RUNNING background subagent window (the bash-scoped
                    // variant keeps the last-Running bash choice only).
                    let mut failed_agent_hint: Option<String> = None;
                    for part in session.messages.iter_mut().rev().flat_map(|m| &mut m.parts) {
                        if let Part::Tool(tp) = part
                            && tp.status == ToolStatus::Running
                        {
                            if tp.tool == "subagent_call" {
                                // Same normalization as the ToolResult arm:
                                // a missing agent means internal - the hint
                                // is ALWAYS Some, so the failure targets the
                                // calling subagent's own window and can never
                                // land on a bash window or a sibling turn.
                                failed_agent_hint = Some(
                                    tp.input
                                        .get("agent")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                );
                            }
                            tp.status = ToolStatus::Failed(error.clone());
                            break;
                        }
                    }
                    if let Some(hint) = failed_agent_hint.as_deref() {
                        // The hint is only set for `subagent_call`:
                        // `Some("")` matches the blank-CLI internal window
                        // directly (is_window_of); a named agent routes to
                        // its own window. Both are exact matches. With the
                        // ref present the routed variant targets the window
                        // BOUND to the failed call instead. The BASH branch
                        // below stays REF-FREE: bash windows are never
                        // bound, so a ref there could only leak into a
                        // subagent window through the fallback.
                        self.state.right_panel.fail_last_pty_routed(
                            error.clone(),
                            call_ref.as_deref(),
                            Some(hint),
                        );
                    } else {
                        // Any other tool's failure (or no Running part at
                        // all): BASH-scoped - a main-agent tool error must
                        // never kill a RUNNING background subagent window.
                        self.state.right_panel.fail_last_bash_pty(error.clone());
                    }
                }
                HarnessEvent::ToolOutput {
                    tool,
                    output,
                    finished,
                    agent,
                    call_ref,
                } => {
                    // Streaming find results (glob/grep matches) are appended to
                    // the running tool part so the chat shows a live counter.
                    // Everything else (bash, subagent) streams into the right
                    // panel PTY.
                    if matches!(tool.as_str(), "find_glob" | "find_grep") {
                        let Some(owner) = self.reply_owner() else {
                            continue;
                        };
                        let Some(session) = self.state.session_cache.get_mut(&owner) else {
                            continue;
                        };
                        let mut appended = false;
                        'find_part: for msg in session.messages.iter_mut().rev() {
                            for part in msg.parts.iter_mut().rev() {
                                if let Part::Tool(tp) = part
                                    && tp.status == ToolStatus::Running
                                    && tp.tool == tool
                                {
                                    let out = tp.output.get_or_insert_with(String::new);
                                    let added_lines = output.lines().count() as u32;
                                    out.push_str(&output);
                                    // Update cached line count for efficient display
                                    tp.cached_line_count = Some(
                                        tp.cached_line_count
                                            .unwrap_or(0)
                                            .saturating_add(added_lines),
                                    );
                                    appended = true;
                                    break 'find_part;
                                }
                            }
                        }
                        if !appended {
                            log::debug!(
                                "ToolOutput for {tool} with no running part; dropping chunk"
                            );
                        }
                        continue;
                    }
                    // Sub-agent routing (the leak fix): a `subagent_status`
                    // event is a BACKGROUND sub-agent's completion
                    // notification - its wrapper carries the owning agent,
                    // so resolve the hint before any window consumes the
                    // text. A `subagent_call` event's routing hint travels
                    // in the event itself. Everything else (bash) is
                    // untargeted.
                    let routing_hint: Option<String> = match tool.as_str() {
                        "subagent_call" => agent.clone(),
                        "subagent_status" => {
                            crate::routes::session::right_panel::types::subagent_notification_agent(
                                &output,
                            )
                        }
                        _ => None,
                    };
                    let hint_ref = routing_hint.as_deref();
                    // Per-call routing wins over the agent hint: the ref
                    // identifies the EXACT call (two parallel same-CLI
                    // spawns share the hint but never the ref), so its
                    // stream/report can never land in a sibling's window.
                    let call_ref_str = call_ref.as_deref();
                    // A notification is NEVER a live chunk: appending it
                    // through `update_last_pty` would double-parse it (the
                    // completion below classifies the same text again) and
                    // an UNIDENTIFIED one (malformed wrapper, no agent
                    // hint) would land verbatim in the last-Running window
                    // - possibly a bash run (the pre-fix leak shape). So
                    // `subagent_status` output only ever reaches the panel
                    // as a routed COMPLETION; without a hint it is dropped
                    // from the panel entirely (the injected user turn still
                    // renders it in the chat).
                    if tool == "subagent_status" {
                        if finished {
                            self.state.right_panel.complete_last_pty_routed(
                                output.clone(),
                                call_ref_str,
                                hint_ref,
                            );
                        }
                        continue;
                    }
                    if tool == "subagent_call" {
                        self.state.right_panel.update_last_pty_routed(
                            output.clone(),
                            call_ref_str,
                            hint_ref,
                        );
                        // Auto-follow if user is at the bottom
                        if !self.state.right_panel.is_scrolled_up() {
                            self.state.right_panel.scroll_to_bottom();
                        }
                        if finished {
                            self.state.right_panel.complete_last_pty_routed(
                                output.clone(),
                                call_ref_str,
                                hint_ref,
                            );
                        }
                    } else {
                        // Bash (and any other streaming tool): BASH-scoped -
                        // a main-agent tool's live chunks must never append
                        // into a RUNNING background subagent window (with a
                        // parallel background turn, the subagent window IS
                        // the last-Running session, and the untargeted
                        // append grafted the other tool's output into the
                        // mini-chat - the plan/stream leak family).
                        self.state.right_panel.update_last_bash_pty(output.clone());
                        // Auto-follow if user is at the bottom
                        if !self.state.right_panel.is_scrolled_up() {
                            self.state.right_panel.scroll_to_bottom();
                        }
                        if finished {
                            self.state
                                .right_panel
                                .complete_last_bash_pty(output.clone());
                        }
                    }
                }

                // Typed sub-agent activity (message text, thoughts, tool
                // calls, plans, usage) feeds the chronological mini-chat
                // timeline of the running subagent window (Phase 3a/3b) and
                // auto-follows the scroll like any other streamed output -
                // the box behaves as a small chat that climbs as content
                // arrives, unless the user scrolled away. NOTE: the `tool`
                // field is always "subagent_call" today and is intentionally
                // ignored; typed events carry no session id, so concurrent
                // subagents of the SAME agent CLI interleave into one window
                // (a pre-existing harness limitation).
                HarnessEvent::SubagentEvent {
                    call_ref, event, ..
                } => {
                    if self
                        .state
                        .right_panel
                        .update_subagent_activity(&event, call_ref.as_deref())
                        && !self.state.right_panel.is_scrolled_up()
                    {
                        self.state.right_panel.scroll_to_bottom();
                    }
                }

                HarnessEvent::ToolDiagnostics { tool, notes } => {
                    // Emitted right before the matching ToolResult, while the
                    // fs tool part is still Running: attach the findings so
                    // the renderer can draw them below the output block.
                    let Some(owner) = self.reply_owner() else {
                        continue;
                    };
                    let Some(session) = self.state.session_cache.get_mut(&owner) else {
                        continue;
                    };
                    for part in session.messages.iter_mut().rev().flat_map(|m| &mut m.parts) {
                        if let Part::Tool(tp) = part
                            && tp.status == ToolStatus::Running
                            && tp.tool == tool
                        {
                            tp.lsp_notes = Some(notes);
                            break;
                        }
                    }
                }

                HarnessEvent::Reasoning { text } => {
                    let Some(sid) = self.reply_owner() else {
                        continue;
                    };
                    let Some(session) = self.state.session_cache.get_mut(&sid) else {
                        continue;
                    };
                    let effect = self
                        .replies
                        .entry(sid)
                        .or_default()
                        .reasoning(&text, session);
                    if effect == ReplyEffect::Unchanged {
                        continue;
                    }
                    if effect == ReplyEffect::Opened && self.telemetry.enabled() {
                        self.session_telemetry.record_message();
                    }
                    // A reasoning block is streaming: the model is thinking.
                    self.set_agent_activity(crate::types::AgentActivity::Pondering);
                }

                HarnessEvent::ExternalPrimaryMetadata => {
                    super::agents_dispatch::sync_slash_source(self);
                }
                HarnessEvent::ExternalPrimarySnapshot {
                    session_id,
                    harness,
                    workspace,
                    commands,
                    options,
                } => {
                    let key = super::agent_loop::PrimarySnapshotKey {
                        session_id,
                        harness,
                        workspace,
                    };
                    if self.external_primary_snapshot_loading.as_ref() == Some(&key) {
                        self.external_primary_snapshot_loading = None;
                    }
                    let current_key = self.external_primary_snapshot_key();
                    if current_key.as_ref() == Some(&key) {
                        let metadata = std::sync::Arc::new(
                            morpheus::session::external::ExternalMetadata::from_snapshot(
                                commands, options,
                            ),
                        );
                        self.external_primary_snapshot =
                            Some(super::agent_loop::PrimaryExternalSnapshot {
                                key: key.clone(),
                                metadata,
                            });
                    }
                    super::agents_dispatch::sync_slash_source(self);
                    if self
                        .external_primary_pending_slash
                        .as_ref()
                        .is_some_and(|pending| pending.key == key)
                        && let Some(pending) = self.external_primary_pending_slash.take()
                        && current_key.as_ref() == Some(&key)
                        && self.external_primary_focused()
                        && self.prompt_view.input.is_empty()
                    {
                        self.prompt_view.set_draft(pending.input);
                        self.run_slash_command(&pending.command);
                    }
                }
                HarnessEvent::ExternalPrimaryDone {
                    session_id,
                    harness,
                    workspace,
                    binding,
                    output,
                    stop_reason,
                    model,
                } => {
                    let deleted =
                        self.deleted_loop_session_id.as_deref() == Some(session_id.as_str());
                    if !deleted
                        && self.active_loop_session_id.as_deref() != Some(session_id.as_str())
                    {
                        continue;
                    }
                    self.close_native_question();
                    // `None` means the start marker was lost (for example a
                    // second terminal event after a queued turn). The turn is
                    // still over: never leave the status Working, or the
                    // spinner would run forever.
                    let start = self.external_primary_turn_start.take();
                    let failed = stop_reason == "error";
                    let cancelled = stop_reason == "cancelled";
                    if !deleted && self.is_background_issue() {
                        morpheus::github::issues::append_background_log(
                            &session_id,
                            &format!("=== {stop_reason} ===\n{output}"),
                        );
                    }
                    use morpheus::harness::agent_coworkers::{
                        AgentCoworkerReport, AgentCoworkerTurnEnd, PRIMARY_MANAGER_QUEUE,
                        complete_request,
                    };
                    if !deleted && !self.is_background_issue() {
                        let _ = complete_request(
                            PRIMARY_MANAGER_QUEUE,
                            AgentCoworkerReport::new(
                                if failed {
                                    Err(output.clone())
                                } else {
                                    Ok(output.clone())
                                },
                                AgentCoworkerTurnEnd::parse(&stop_reason),
                            ),
                        );
                    }
                    if !deleted {
                        self.seal_stream_attempt();
                        self.mirror_main_done(failed || cancelled);
                    }
                    if !deleted && let Some(session) = self.state.session_cache.get_mut(&session_id)
                    {
                        if let (
                            Some(start),
                            morpheus::session::execution::PrimaryHarness::External {
                                agent, ..
                            },
                        ) = (start, &harness)
                        {
                            if !failed
                                && !output.trim().is_empty()
                                && !session.messages.iter().skip(start).any(|message| {
                                    message.role == MessageRole::Assistant
                                        && message
                                            .parts
                                            .iter()
                                            .any(|part| matches!(part, Part::Text(_)))
                                })
                            {
                                session.messages.push(Message {
                                    id: format!("msg-{}", session.messages.len()),
                                    role: MessageRole::Assistant,
                                    parts: vec![Part::Text(TextPart {
                                        text: output.clone(),
                                        synthetic: false,
                                    })],
                                    created_at: 0,
                                    agent: Some(agent.clone()),
                                    model: None,
                                });
                            }
                            for message in session.messages.iter_mut().skip(start) {
                                if message.role == MessageRole::Assistant {
                                    message.agent = Some(agent.clone());
                                    message.model.clone_from(&model);
                                }
                            }
                            if !failed
                                && !cancelled
                                && self.state.current_session_id.as_deref() == Some(&session_id)
                            {
                                let context = self.session_store.load_context(&session_id);
                                let targets = speech_targets(&session.messages, context.as_ref());
                                if targets.last().is_some_and(|target| target.slot >= start) {
                                    self.speech.prepare_turn_audio(
                                        &session_id,
                                        targets,
                                        &self.session_store,
                                    );
                                }
                            }
                        }
                        if let Some(binding) = binding {
                            session.execution.bind_external(harness, workspace, binding);
                        }
                        self.session_store.save_session_async(session);
                        self.state.ensure_session_summary(&session_id);
                    }
                    if failed && !deleted {
                        self.toast_state.show(ToastOptions {
                            title: Some("External harness".into()),
                            message: output,
                            variant: ToastVariant::Error,
                            duration_ms: 5000,
                        });
                    } else if !cancelled
                        && self.state.current_session_id.as_deref() == Some(&session_id)
                        && self.state.mode == morpheus::harness::Mode::Manager
                        && self
                            .external_primary
                            .as_ref()
                            .and_then(|connection| connection.manager_discovery())
                            == Some(false)
                    {
                        self.primary_harness_notice(
                            "The harness did not discover the Manager tools during this turn.",
                        );
                    }
                    self.permission_dialog.visible = false;
                    self.state.status = SessionStatus::Idle;
                    self.refresh_native_history();
                    // The external turn ended, so no pane report wait survives
                    // it (same contract as the Morpheus Done handler).
                    self.awaiting_pane_reports = false;
                    self.set_agent_activity(crate::types::AgentActivity::Working);
                    self.end_loop_owner_turn();
                    if deleted {
                        self.external_primary = None;
                    } else {
                        self.release_external_background_turn();
                    }
                    let started_next = self.handle_loop_end(!failed);
                    if deleted {
                        self.deleted_loop_session_id = None;
                    } else if !started_next && !self.any_agent_running() {
                        self.trigger_bell();
                    }
                }
                HarnessEvent::Done {
                    context,
                    checkup_verdict,
                } => {
                    use morpheus::harness::agent_coworkers::{
                        AgentCoworkerReport, AgentCoworkerTurnEnd, PRIMARY_MANAGER_QUEUE,
                        complete_request, serving_manager_request,
                    };
                    if !self.is_background_issue() && serving_manager_request(PRIMARY_MANAGER_QUEUE)
                    {
                        use morpheus::harness::context::ContextItem;
                        let output = context
                            .items
                            .iter()
                            .rev()
                            .take_while(|item| !matches!(item, ContextItem::User { .. }))
                            .find_map(|item| match item {
                                ContextItem::Closure { content, .. }
                                    if !content.trim().is_empty() =>
                                {
                                    Some((content.clone(), AgentCoworkerTurnEnd::EndTurn))
                                }
                                ContextItem::Assistant { original, .. }
                                    if !original.trim().is_empty() =>
                                {
                                    Some((original.clone(), AgentCoworkerTurnEnd::Partial))
                                }
                                _ => None,
                            });
                        let (output, end) = match output {
                            Some((output, end)) => (Ok(output), end),
                            None => (
                                Err("The primary Manager ended without a report.".into()),
                                AgentCoworkerTurnEnd::Incomplete,
                            ),
                        };
                        let _ = complete_request(
                            PRIMARY_MANAGER_QUEUE,
                            AgentCoworkerReport::new(output, end),
                        );
                    }
                    if self.is_background_issue()
                        && let Some(id) = self.active_loop_session_id.as_deref()
                    {
                        let output = morpheus::github::issues::final_answer_text(&context)
                            .unwrap_or_else(|| "(no final answer)".into());
                        morpheus::github::issues::append_background_log(
                            id,
                            &format!("=== Done ===\n{output}"),
                        );
                    }
                    // Capture the plan BEFORE `context` is consumed by the
                    // save below: the pending-todos wake (fired after the
                    // persist) reads this snapshot.
                    let owner_is_viewed =
                        !self.primary_turn_is_offscreen() && self.deleted_loop_session_id.is_none();
                    let todo_snapshot = context.todo.clone();
                    let resume_context = self.coworker_resume_context(&context);
                    // The main-agent mirror seals its turn BEFORE the status
                    // flips: success closes the marker as Completed.
                    self.mirror_main_done(false);
                    // The decision model's audit of a heuristic guard stop:
                    // an improper stop is never silent.
                    // Record-everywhere, toast-on-disagreement: the verdict
                    // is on the terminal event for observability, but a
                    // guard stop the model AGREES with needs no toast.
                    if let Some(verdict) = checkup_verdict.filter(|v| v.contains("not-terminated"))
                    {
                        self.toast_state.show(crate::ui::toast::ToastOptions {
                            title: Some("Termination checkup".into()),
                            message: verdict,
                            variant: crate::ui::toast::ToastVariant::Info,
                            duration_ms: 6000,
                        });
                    }
                    self.state.status = SessionStatus::Idle;
                    // The loop is gone, so the "only waiting for reports"
                    // state is gone with it. The harness emits `false` when
                    // its wait ends, but a loop that ends WITHOUT entering
                    // that wait in this pass - or that dies mid-wait - never
                    // gets to; a stale flag would make the submit gate treat
                    // a genuinely idle agent as still awaiting reports.
                    self.awaiting_pane_reports = false;
                    self.set_agent_activity(crate::types::AgentActivity::Working);
                    self.seal_stream_attempt();
                    // opencode model: the LSP engine is session-scoped (the
                    // process-wide singleton keeps servers alive between
                    // turns), so the footer keeps showing the last snapshot.
                    // It is refreshed by the next turn's opening snapshot.
                    // Safety net: a "Summarizing" line interrupted at its start
                    // must not stay running (the stopwatch would tick forever).
                    self.finalize_stale_compaction_lines();

                    // Persist the OWNING session (TUI-A), never the viewed
                    // one. Owner gone (deleted mid-run) → skip save/title.
                    let done_target = if self.deleted_loop_session_id.is_some() {
                        None
                    } else {
                        match self.active_loop_session_id.clone() {
                            Some(owner) => {
                                terminated_loop_save_target(Some(owner.as_str()), |id| {
                                    self.state.session_cache.contains(id)
                                })
                            }
                            None => self.state.current_session_id.clone(),
                        }
                    };
                    // Persist session to disk if it has valid dialog
                    if let Some(id) = done_target
                        && let Some(session) = self.state.session_cache.get_mut(&id)
                        && is_valid_session(session)
                    {
                        // Capture the answers the voice controls point at
                        // before `context` is moved into the save: every
                        // closure that already carries audio keeps its
                        // controls, and the new tail gets its own.
                        let speech_targets = speech_targets(&session.messages, Some(&context));
                        self.session_store
                            .save_session_async_with_context(session, context);

                        // Voice follows the finalized answer: show the
                        // controls always, generate in the background only
                        // when the user enabled it. Generation never starts
                        // playback - the audio waits for Speak / Ctrl+Y.
                        self.speech
                            .prepare_turn_audio(&id, speech_targets, &self.session_store);

                        // Trigger async title generation for the first response.
                        // The session title starts as a timestamp; the LLM produces
                        // a semantic title from the first user message.
                        // Command-mode turns are LLM work and are NEVER
                        // generated here (the TUI is a plain terminal there);
                        // the flag is per-turn, so a later real agent turn in
                        // the same session still gets its semantic title.
                        if !session.title_generated
                            && !self.title_generated
                            && !self.command_mode_turn
                        {
                            // Extract the first user message text.
                            let first_user = session.messages.iter().find_map(|m| {
                                if m.role == MessageRole::User {
                                    let text: String = m
                                        .parts
                                        .iter()
                                        .filter_map(|p| match p {
                                            Part::Text(t) => Some(t.text.as_str()),
                                            _ => None,
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n");
                                    if text.is_empty() { None } else { Some(text) }
                                } else {
                                    None
                                }
                            });
                            if let Some(user_prompt) = first_user
                                && let Some(claim) = self.session_store.active_edit_claim(&id)
                            {
                                let expected = session.title.clone();
                                let provider = self.llm_config.provider.clone();
                                let model = self.llm_config.model.clone();
                                let base_url = self.base_url_for(&provider);
                                let session_id = id.clone();
                                let session_store = self.session_store.clone();
                                let event_tx = self.event_tx.clone();
                                self.tokio_handle.spawn(async move {
                                    let Ok(mut connector) =
                                        aiface::connector::Connector::new(&provider).map(|c| {
                                            c.with_service_keyring(morpheus::KEYRING_SERVICE)
                                        })
                                    else {
                                        return;
                                    };
                                    if let Some(ref m) = model {
                                        connector = connector.with_model(m);
                                    }
                                    if let Some(ref url) = base_url {
                                        connector = connector.with_base_url(url.clone());
                                    }
                                    // Cache-affinity routing: the title call
                                    // belongs to this session, so it carries
                                    // the same opaque affinity hash as the
                                    // main loop (pins it to the warm backend).
                                    connector = connector
                                        .with_session_id(super::session_affinity_id(&session_id));
                                    // Disable tools and retry for the title call -
                                    // it is a simple chat completion.
                                    connector = connector
                                        .with_tool_call_mode(
                                            aiface::connector::ToolCallMode::Native,
                                        )
                                        .with_retry(false);
                                    if let Some(title) =
                                        morpheus::harness::generate_title(&connector, &user_prompt)
                                            .await
                                    {
                                        let edit_claim = claim.clone();
                                        let edit_id = session_id.clone();
                                        let edit_title = title.clone();
                                        let saved = tokio::task::spawn_blocking(move || {
                                            session_store.update_generated_title(
                                                &edit_id,
                                                &edit_claim,
                                                expected,
                                                edit_title,
                                            )
                                        })
                                        .await
                                        .unwrap_or(false);
                                        if saved {
                                            let _ = event_tx.send(HarnessEvent::TitleGenerated {
                                                session_id,
                                                claim,
                                                title,
                                            });
                                        }
                                    }
                                });
                                self.title_generated = true;
                            }
                        }
                        // Ensure the sidebar shows the session (must happen
                        // after the immutable borrow of session is released).
                        self.state.ensure_session_summary(&id);
                    }

                    // The loop ended: release the turn pin/lock BEFORE any
                    // queued next loop starts (a fresh loop pins its own
                    // owner).
                    self.end_loop_owner_turn();
                    // The loop ended: leftover "next request" messages become
                    // "next agent loop" candidates, and the first one starts a
                    // fresh loop (FIFO). If nothing is queued, the work is
                    // complete - ring the terminal bell to call the user back.
                    let started_new_loop = self.handle_loop_end(true)
                        || resume_context.is_some_and(|context| {
                            self.wake_main_agent_with_reports(Some(context))
                        });
                    if !started_new_loop && !self.any_agent_running() {
                        self.trigger_bell();
                        // Send a desktop notification if the terminal
                        // window is not focused (user switched away).
                        notification::notify_done(self.terminal_focused);
                        // The pending-todos wake: a turn that ended while the
                        // agent's OWN todo list still shows open work is
                        // re-woken with the SAME message the harness's
                        // natural-stop gate resumes a report-owing turn with.
                        // Runs only when nothing else starts (a queued
                        // next-loop message outranks the stale list) and no
                        // agent is running anywhere.
                        if owner_is_viewed {
                            self.wake_main_agent_if_pending_todos(todo_snapshot.as_ref());
                        }
                    }
                }

                HarnessEvent::UserMessageInjected { text } => {
                    self.telemetry_feature(morpheus::telemetry::schema::Feature::Prompt);
                    // The running loop consumed a "next request" message:
                    // retire the in-flight marker and pop the deque head
                    // (FIFO - the harness drains the channel in order).
                    // Popping only on acknowledgment guarantees a message
                    // already handed to the loop can never be lost.
                    //
                    // The ack always belongs to the OWNING session's queue -
                    // pop from there, never from whichever session is being
                    // viewed after a mid-run switch.
                    if self.next_request_in_flight {
                        self.next_request_in_flight = false;
                        let owner = self.active_loop_session_id.clone();
                        let queues = match &owner {
                            Some(id) => self.state.pending_queues.get_mut(id),
                            None => self.state.current_pending_queues_mut(),
                        };
                        // Pop the head ONLY when it is still the acked
                        // message. A queue Delete/Edit that raced the
                        // injection already removed it (and reopened the
                        // delivery lane); popping blindly here would retire
                        // the FOLLOWING message instead.
                        if let Some(queues) = queues
                            && queues
                                .next_request
                                .front()
                                .is_some_and(|head| *head == text)
                        {
                            queues.next_request.pop_front();
                        }
                        // A delivered head shifts the edited message's home
                        // position one slot closer to the front.
                        if let Some(hint) = &mut self.edit_requeue_hint
                            && hint.queue == QueueTarget::NextRequest
                            && self.active_loop_session_id.as_deref()
                                == Some(hint.session_id.as_str())
                            && hint.index > 0
                        {
                            hint.index -= 1;
                        }
                    }
                    // Mirror the message into the owning session's history -
                    // never into whichever session happens to be selected
                    // after a mid-run switch. The prompt is acknowledged (and
                    // therefore recorded) in its OWNER even while another
                    // session is viewed; only the scroll follows the view.
                    let owner = self.active_loop_session_id.clone();
                    let target = if self.deleted_loop_session_id.is_some() {
                        None
                    } else {
                        owner
                            .clone()
                            .or_else(|| self.state.current_session_id.clone())
                    };
                    let owner_is_viewed = owner
                        .as_ref()
                        .is_none_or(|owner| self.state.current_session_id.as_ref() == Some(owner));
                    if let Some(id) = target
                        && let Some(session) = self.state.session_cache.get_mut(&id)
                    {
                        if self.telemetry.enabled() {
                            self.session_telemetry.record_message();
                        }
                        session.messages.push(Message {
                            id: format!("msg-{}", session.messages.len()),
                            role: MessageRole::User,
                            parts: vec![Part::Text(TextPart {
                                text,
                                synthetic: false,
                            })],
                            created_at: std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis() as u64,
                            agent: None,
                            model: None,
                        });
                    }
                    if owner_is_viewed {
                        self.session_view.scroll_to_bottom();
                    }
                }

                HarnessEvent::Stopped { context } => {
                    use morpheus::harness::agent_coworkers::{
                        AgentCoworkerReport, AgentCoworkerTurnEnd, PRIMARY_MANAGER_QUEUE,
                        complete_request,
                    };
                    if !self.is_background_issue() {
                        let _ = complete_request(
                            PRIMARY_MANAGER_QUEUE,
                            AgentCoworkerReport::new(
                                Err("The primary Manager was stopped.".into()),
                                AgentCoworkerTurnEnd::Cancelled,
                            ),
                        );
                    }
                    if self.is_background_issue()
                        && let Some(id) = self.active_loop_session_id.as_deref()
                    {
                        let output = morpheus::github::issues::final_answer_text(&context)
                            .unwrap_or_else(|| "(stopped without a final answer)".into());
                        morpheus::github::issues::append_background_log(
                            id,
                            &format!("=== Stopped ===\n{output}"),
                        );
                    }
                    let resume_context = self.coworker_resume_context(&context);
                    // The main-agent mirror seals its interrupted turn as
                    // Failed, with the interruption notice as the transcript's
                    // last line (the same rule `close_turn` applies to a
                    // failed pane turn) - BEFORE the status flips.
                    self.mirror_main_message("The agent loop was stopped.");
                    self.mirror_main_done(true);
                    self.state.status = SessionStatus::Idle;
                    // The loop is gone: the "only waiting for reports" state
                    // cannot outlive it. (The harness also emits `false` when
                    // the wait ends, but a loop that dies mid-wait - a stop,
                    // an error - never gets to.)
                    self.awaiting_pane_reports = false;
                    self.set_agent_activity(crate::types::AgentActivity::Working);
                    self.seal_stream_attempt();
                    // Session-scoped servers (see the Done handler): keep the
                    // last LSP snapshot; the next turn refreshes it.
                    self.finalize_stale_compaction_lines();
                    // Route the save by loop owner, never by the viewed
                    // session (TUI-A): deleting background owner A while
                    // viewing B must not write A's context into B. When the
                    // owner is gone (deleted mid-run) skip save + toast.
                    // `None` owner = legacy path without owner tracking:
                    // fall back to the current session to preserve behavior.
                    let save_target = if self.deleted_loop_session_id.is_some() {
                        None
                    } else {
                        match self.active_loop_session_id.clone() {
                            Some(owner) => {
                                terminated_loop_save_target(Some(owner.as_str()), |id| {
                                    self.state.session_cache.contains(id)
                                })
                            }
                            None => self.state.current_session_id.clone(),
                        }
                    };
                    if save_target.is_some() {
                        self.toast_state.show(ToastOptions {
                            title: Some("Interrupted".into()),
                            message: "Agent loop was stopped.".into(),
                            variant: ToastVariant::Warning,
                            duration_ms: 3000,
                        });
                    }

                    // Persist session to disk even when stopped (partial dialog is still valuable)
                    if let Some(id) = save_target
                        && let Some(session) = self.state.session_cache.get_mut(&id)
                        && is_valid_session(session)
                    {
                        self.session_store
                            .save_session_async_with_context(session, context);
                        self.state.ensure_session_summary(&id);
                    }

                    // Release the turn pin/lock before a queued next loop may
                    // start (it pins its own owner).
                    self.end_loop_owner_turn();
                    let started_new_loop = self.handle_loop_end(true)
                        || resume_context.is_some_and(|context| {
                            self.wake_main_agent_with_reports(Some(context))
                        });
                    if !started_new_loop {
                        // Send a desktop notification if the terminal
                        // window is not focused (user switched away).
                        notification::notify_stopped(self.terminal_focused);
                    }
                }
                HarnessEvent::AwaitingCoworkerReports { awaiting } => {
                    // The main loop is only waiting for pane reports: it
                    // finished its own work and is idle as far as the user is
                    // concerned. Recorded so the submit path can send a
                    // prompt straight through instead of asking which queue
                    // it should join - the wait wakes on the message.
                    self.awaiting_pane_reports = awaiting;
                }

                HarnessEvent::ContextInfo { info } => {
                    self.context_info = Some(info);
                }

                HarnessEvent::LspServers { available, servers } => {
                    // Snapshot of the LSP status for the prompt footer.
                    // Session-scoped (opencode model): the list persists
                    // across turns until a newer snapshot, the user disables
                    // LSP, or the process ends - it is never cleared by loop
                    // lifecycle events.
                    self.state.lsp_available = available;
                    self.state.lsp_servers = servers;
                }

                HarnessEvent::McpStatus { servers } => {
                    // Same session-scoped model as LSP: the footer counts
                    // persist across turns until a newer snapshot arrives.
                    self.state.mcp_count = morpheus::mcp::ready_count(&servers);
                    self.state.mcp_errors = morpheus::mcp::failed_count(&servers);
                }

                HarnessEvent::ContextSnapshot { context } => {
                    // Incremental persistence: the harness emits a throttled
                    // context snapshot mid-run so a crash/restart does not lose
                    // the in-flight run. Persist the session log here, mirroring
                    // the Done/Stopped handlers.
                    self.persist_incrementally(context);
                }

                HarnessEvent::LlmCompaction { event } => {
                    self.handle_llm_compaction_event(event);
                }

                HarnessEvent::LlmCompactionToken { text } => {
                    self.handle_llm_compaction_token(&text);
                }

                HarnessEvent::CompactOnDemand { outcome } => {
                    use crate::ui::toast::{ToastOptions, ToastVariant};
                    use morpheus::harness::ManualCompactionOutcome as Outcome;
                    self.manual_compaction_active = false;
                    let manual_id = self.manual_compaction_session_id.take();
                    if let Some(id) = manual_id.as_ref()
                        && self.state.pinned_session_id() == Some(id.as_str())
                    {
                        self.state.unpin_session();
                    }
                    if let Some(id) = manual_id
                        && self.state.current_session_id.as_deref() != Some(id.as_str())
                    {
                        self.session_store.release_session_lock_after_writes(&id);
                    }
                    let (title, message, variant) = match outcome {
                        Outcome::Compacted => (
                            "Compacted",
                            "Session context summarized.".into(),
                            ToastVariant::Success,
                        ),
                        Outcome::NothingToCompact => (
                            "Compact",
                            "Nothing to compact yet.".into(),
                            ToastVariant::Info,
                        ),
                        Outcome::Cancelled => {
                            ("Compact", "Compaction stopped.".into(), ToastVariant::Info)
                        }
                        Outcome::Failed => (
                            "Compact failed",
                            "The summarization call did not complete.".into(),
                            ToastVariant::Error,
                        ),
                    };
                    self.toast_state.show(ToastOptions {
                        title: Some(title.into()),
                        message,
                        variant,
                        duration_ms: 4000,
                    });
                }

                HarnessEvent::Toast { message, variant } => {
                    // Route harness notifications (context-window overflow,
                    // exhausted retries) through the existing toast system.
                    use crate::ui::toast::{ToastOptions, ToastVariant as TuiToastVariant};
                    use morpheus::harness::events::ToastVariant as HarnessToastVariant;
                    let variant = match variant {
                        HarnessToastVariant::Info => TuiToastVariant::Info,
                        HarnessToastVariant::Success => TuiToastVariant::Success,
                        HarnessToastVariant::Warning => TuiToastVariant::Warning,
                        HarnessToastVariant::Error => TuiToastVariant::Error,
                    };
                    self.toast_state.show(ToastOptions {
                        title: None,
                        message,
                        variant,
                        duration_ms: 8000,
                    });
                }

                HarnessEvent::PromptCorrection { original, result } => {
                    // A cancelled correction never applies: Esc drops the
                    // flag (and aborts the task) BEFORE this event can be
                    // drained, so any response that raced the cancel is
                    // dropped here instead of overwriting the draft.
                    if !self.prompt_correction_active {
                        continue;
                    }
                    self.prompt_correction_active = false;
                    self.prompt_correction_spinner = None;
                    // The task finished on its own: drop its handle so the
                    // field keeps meaning "in-flight task" (not last task).
                    self.prompt_correction_task = None;
                    match result {
                        Ok(corrected) if corrected.trim().is_empty() => {
                            self.toast_state.show(ToastOptions {
                                title: Some("Prompt correction".into()),
                                message:
                                    "The model returned an empty correction; the prompt was kept."
                                        .into(),
                                variant: ToastVariant::Error,
                                duration_ms: 5000,
                            });
                        }
                        Ok(corrected) if self.prompt_view.input == original => {
                            self.prompt_view.replace_with_correction(corrected);
                            self.slash_menu_refresh();
                        }
                        Ok(_) => {
                            // The user edited or sent the draft while the
                            // request was in flight. Never overwrite newer
                            // input with an obsolete correction.
                        }
                        Err(error) => {
                            self.toast_state.show(ToastOptions {
                                title: Some("Prompt correction".into()),
                                message: format!("Could not correct the prompt: {error}"),
                                variant: ToastVariant::Error,
                                duration_ms: 8000,
                            });
                        }
                    }
                }

                HarnessEvent::Error {
                    message,
                    context,
                    checkup_verdict,
                } => {
                    // A manual `/compact` runs OUTSIDE the agent loop and
                    // targets the session that STARTED it. A loop error
                    // belongs to the loop owner. Main starts are deferred
                    // while the guard is set (`start_agent_loop_with_context`),
                    // so the flag cannot misclassify a concurrent loop error.
                    let manual = self.manual_compaction_active;
                    let background_issue = self.is_background_issue();
                    if background_issue
                        && let Some(id) = self.active_loop_session_id.as_deref()
                    {
                        morpheus::github::issues::append_background_log(
                            id,
                            &format!("=== Error ===\n{message}"),
                        );
                    }
                    let error_target = if manual {
                        self.manual_compaction_session_id.clone()
                    } else {
                        self.reply_owner()
                    };
                    if self.telemetry.enabled() {
                        // This event has no typed cause. Preserve Unknown rather
                        // than guessing a provider category from free-form text.
                        self.session_telemetry.record_error(
                            morpheus::telemetry::schema::ErrorCategory::Unknown,
                            "harness::core",
                            None,
                            &message,
                        );
                    }
                    let error_text = format!("Error: {message}");
                    // The loop terminal handling belongs ONLY to errors that
                    // ended the agent loop. A manual compaction failure keeps
                    // the app Idle and does not park/requeue the loop queues.
                    if !manual {
                        use morpheus::harness::agent_coworkers::{
                            PRIMARY_MANAGER_QUEUE, fail_serving,
                        };
                        if !background_issue {
                            fail_serving(PRIMARY_MANAGER_QUEUE, message.clone());
                        }
                        // The decision model's audit of a heuristic guard stop:
                        // an improper stop is never silent.
                        // Record-everywhere, toast-on-disagreement: the verdict
                        // is on the terminal event for observability, but a
                        // guard stop the model AGREES with needs no toast.
                        if let Some(verdict) =
                            checkup_verdict.filter(|v| v.contains("not-terminated"))
                        {
                            self.toast_state.show(crate::ui::toast::ToastOptions {
                                title: Some("Termination checkup".into()),
                                message: verdict,
                                variant: crate::ui::toast::ToastVariant::Info,
                                duration_ms: 6000,
                            });
                        }
                        // Push error as an assistant message so it appears inline in the chat
                        // The main-agent mirror records the loop error inline
                        // (the same `Message` entry a failed pane turn shows)
                        // and seals the turn as Failed - BEFORE the status
                        // flips.
                        self.mirror_main_message(&error_text);
                        self.mirror_main_done(true);
                        self.state.status = if background_issue {
                            self.toast_state.show(ToastOptions {
                                title: Some("Issues".into()),
                                message: format!("The background issue session failed. {message}"),
                                variant: ToastVariant::Error,
                                duration_ms: 5000,
                            });
                            SessionStatus::Idle
                        } else {
                            SessionStatus::Retry {
                                message: message.clone(),
                                action: None,
                            }
                        };
                        self.set_agent_activity(crate::types::AgentActivity::Working);
                        self.seal_stream_attempt();
                        // The loop died mid-flight, so any pending "only
                        // waiting for reports" state is gone with it. (Status
                        // becomes `Retry`, not `Idle`, so the submit gate could
                        // not fire on a stale flag anyway - but the flag must
                        // never describe a wait that no longer exists.)
                        self.awaiting_pane_reports = false;
                    }

                    // The error line belongs to the target's own transcript:
                    // pushing it into the VIEWED session would stamp another
                    // chat with a failure that is not its own.
                    if let Some(owner) = error_target.as_ref()
                        && let Some(session) = self.state.session_cache.get_mut(owner)
                    {
                        if self.telemetry.enabled() {
                            self.session_telemetry.record_message();
                        }
                        session.messages.push(Message {
                            id: format!("msg-err-{}", session.messages.len()),
                            role: MessageRole::Assistant,
                            parts: vec![Part::Text(TextPart {
                                text: error_text,
                                synthetic: false,
                            })],
                            created_at: std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis() as u64,
                            agent: None,
                            model: self.llm_config.model.clone(),
                        });
                        if let Some(morpheus::harness::context::ContextItem::Error { id, .. }) =
                            context.as_ref().and_then(|ctx| ctx.items.back())
                            && let Some(message) = session.messages.last()
                        {
                            session.ctx_ids.insert(message.id.clone(), vec![*id]);
                        }
                    }

                    // Persist the styled error line NOW: the loop is over, no
                    // `Done` snapshot follows, so without this save the error
                    // would vanish after a restart. Harness paths carry the
                    // snapshot with the display-only Error item already
                    // recorded (the model-facing timeline stays clean); a
                    // TUI-side failure (thread runtime, connector
                    // construction, panic) has nothing to persist into the
                    // context - the display JSONL alone carries the styled
                    // error line and the context records on disk stay
                    // untouched. Gated on `is_valid_session` exactly like
                    // Done/Stopped/snapshot: a prompt that never got a real
                    // answer is NOT dialog and must not pollute the sidebar
                    // with empty sessions.
                    if let Some(id) = error_target.as_ref() {
                        let should_save = self
                            .state
                            .session_cache
                            .get(id)
                            .is_some_and(crate::session::store::is_valid_session);
                        if should_save && let Some(session) = self.state.session_cache.get_mut(id) {
                            match context {
                                Some(ctx) => self
                                    .session_store
                                    .save_session_async_with_context(session, ctx),
                                None => self.session_store.save_session_async(session),
                            }
                        }
                    }

                    // Only a loop error is a loop end: release the turn
                    // pin/lock and leave the queues parked (promote leftover
                    // next-request messages to next-loop semantics but never
                    // auto-start - the user decides when to resend).
                    if !manual {
                        self.end_loop_owner_turn();
                        self.handle_loop_end(false);

                        // First failure of the keyless OpenCode path (missing key
                        // or auth rejection): offer the one-time free-gateway
                        // recommendation. Write-once - never offered again once answered.
                        if !background_issue {
                            self.maybe_offer_gateway_on_error(&message);
                        }

                        // Image-failure retry: if this turn carried images and the
                        // provider rejected the payload, retry once with the
                        // original locations as plain text (no image attached).
                        if !background_issue
                            && self.turn_had_images
                            && !self.image_retry_done
                            && !self.last_image_sources.is_empty()
                        {
                            self.image_retry_done = true;
                            self.turn_had_images = false;
                            self.pending_user_images.clear();
                            let sources = self.last_image_sources.join("\n");
                            let retry_msg = if self.last_submitted_msg.trim().is_empty() {
                                sources
                            } else {
                                format!("{}\n{}", self.last_submitted_msg, sources)
                            };
                            self.last_image_sources.clear();
                            self.start_agent_loop(retry_msg);
                        }
                    }
                }

                HarnessEvent::ModelsLoaded { models, current } => {
                    // Update cache with the freshly fetched models
                    self.update_model_cache(&models);

                    // Prepend "auto" entry
                    let auto_entry = morpheus::ModelEntry {
                        provider: String::new(),
                        model: "auto".to_string(),
                    };
                    let mut models_with_auto = vec![auto_entry];
                    models_with_auto.extend(models);
                    if self.summarization_model_edit.is_some() {
                        models_with_auto
                            .retain(|entry| entry.model != "auto" && !entry.provider.is_empty());
                    }

                    let auto_current = if current == "auto" {
                        current
                    } else {
                        String::new()
                    };

                    // Update the dialog with the loaded models (and stop
                    // the loading spinner, even when the fetch found
                    // nothing, so the empty list renders as before). Look
                    // past the top of the stack: the user may have pushed
                    // the reasoning sub-dialog on top of the ModelList
                    // while the fetch was in flight. `replace()` clears
                    // the stack before showing the picker, so a single
                    // ModelList can exist: take it and move the payload in
                    // without cloning it.
                    if let Some(d) = self
                        .dialog
                        .stack
                        .iter_mut()
                        .find(|d| matches!(d.dialog_type, DialogType::ModelList { .. }))
                        && let DialogType::ModelList {
                            models: dialog_models,
                            current: dialog_current,
                            loading: dialog_loading,
                            ..
                        } = &mut d.dialog_type
                    {
                        *dialog_models = models_with_auto;
                        *dialog_current = auto_current;
                        *dialog_loading = false;
                    }
                }

                HarnessEvent::NativeQuestionClosed => self.close_native_question(),

                HarnessEvent::NativeQuestionRequest {
                    questions,
                    allow_custom,
                } => {
                    if self.active_loop_session_id.is_some()
                        && self.active_loop_session_id == self.state.current_session_id
                    {
                        self.question_dialog
                            .show_native_questions(questions, allow_custom);
                        self.prompt_view.blur();
                        notification::notify_question(self.terminal_focused);
                    } else if let Some(question) = questions.first() {
                        let rejection =
                            morpheus::session::external::native_question_rejection(&question.id);
                        let _ = self.answer_tx.send(Err(rejection));
                    }
                }

                HarnessEvent::QuestionRequest { questions } => {
                    // Show the question dialog with real questions from the harness
                    self.question_dialog.show_questions(questions);
                    // Blur the prompt when questions appear (like OpenCode hides the prompt)
                    self.prompt_view.blur();
                    // Send a desktop notification if the terminal
                    // window is not focused (user switched away): the
                    // dialog blocks the loop until answered.
                    notification::notify_question(self.terminal_focused);
                }

                HarnessEvent::PermissionRequest {
                    tool,
                    description,
                    args,
                } => {
                    // Send a desktop notification if the terminal
                    // window is not focused (user switched away): the
                    // dialog blocks the loop until answered. Even when a
                    // worktree ask currently holds the box (the request
                    // parks below), the loop IS blocked on it - notify.
                    notification::notify_permission(self.terminal_focused, &tool, &description);
                    // An `agents_worktree` ask renders in this box ONLY
                    // through the App drain (`serve_agents_pane_worktree_
                    // ops`), which resolves it App-side - never by the
                    // running loop. A harness PermissionRequest arriving
                    // while such an ask is parked would otherwise
                    // OVERWRITE its box content (and its answer would go
                    // into the main loop's `perm_tx`); hold the incoming
                    // request and answer it AFTER the worktree ask is
                    // resolved (the loop stays blocked meanwhile - the
                    // permission gate is its own wait). Only ONE request
                    // can be held: the producer blocks on its own gate
                    // until the current one is answered.
                    if self.pending_worktree_confirmation.is_some() {
                        debug_assert!(
                            self.pending_permission_request.is_none(),
                            "a second permission request arrived while one was already held"
                        );
                        self.pending_permission_request =
                            Some(crate::routes::session::permission::PermissionRequest {
                                tool,
                                description,
                                args,
                            });
                        continue;
                    }
                    // Show the permission dialog with details from the harness
                    self.permission_dialog.request =
                        Some(crate::routes::session::permission::PermissionRequest {
                            tool,
                            description,
                            args,
                        });
                    if self.show_issues {
                        self.mouse_down_pos = None;
                    }
                    self.permission_dialog.visible = true;
                    // Default to "Allow Once" (index 1)
                    self.permission_dialog.selected = 1;
                }

                HarnessEvent::TitleGenerated {
                    session_id,
                    claim,
                    title,
                } => {
                    if self.session_store.owns_edit_claim(&session_id, &claim)
                        && let Some(session) = self.state.session_cache.get_mut(&session_id)
                        && !session.title_generated
                    {
                        session.title = title.clone();
                        session.title_generated = true;
                        if let Some(summary) = self
                            .state
                            .session_summaries
                            .iter_mut()
                            .find(|summary| summary.session_id == session_id)
                        {
                            summary.title = title;
                            summary.title_generated = true;
                        }
                    }
                }
                HarnessEvent::Usage {
                    usage,
                    provider,
                    model,
                    reported_cost,
                    reported_cost_credits,
                    remaining_credits,
                } => {
                    self.record_usage(
                        usage,
                        &provider,
                        &model,
                        reported_cost,
                        reported_cost_credits,
                    );
                    // Telemetry aggregate: hashed model, allowlisted
                    // provider, saturating token counters, real cost.
                    self.telemetry_llm_usage(&provider, &model, &usage, reported_cost);
                    // The provider's remaining prepaid balance (Charm
                    // Hypercredits) - the user-facing ◆ figure in the
                    // session header. Latest request wins. Its PRESENCE is
                    // what switches the header to credits mode (only Charm
                    // reports it), so no provider-name matching happens.
                    if remaining_credits.is_some() {
                        self.hypercredit_balance = remaining_credits;
                    }
                }
            }
        }
        self.sync_agent_spinner();
    }

    /// A pane report can arrive while the main loop's terminal event is
    /// still queued. Use its latest context even if the async save is pending.
    /// A user interrupt leaves the report for the next regular turn.
    fn coworker_resume_context(
        &self,
        context: &ContextManagerState,
    ) -> Option<ContextManagerState> {
        use morpheus::harness::agent_coworkers::{MAIN, has_wake_reports};

        (!self.is_background_issue()
            && !self.stop_signal.load(std::sync::atomic::Ordering::Relaxed)
            && has_wake_reports(MAIN))
        .then(|| context.clone())
    }

    /// Incremental persistence: called on each throttled `ContextSnapshot`
    /// event so a crash/restart mid-run resumes from the latest context
    /// instead of the session-start state. Mirrors the Done/Stopped save
    /// logic and skips sessions with no valid dialog yet.
    ///
    /// The snapshot is the LOOP's context: it saves the loop owner's
    /// transcript, never the viewed one - a switch mid-run must not write the
    /// running turn's context into another session's JSONL.
    pub(super) fn persist_incrementally(&mut self, context: ContextManagerState) {
        if self.state.status != SessionStatus::Working && !self.manual_compaction_active {
            return;
        }
        // A manual compaction runs OUTSIDE the agent loop: its snapshot
        // targets the session being compacted (the one that STARTED it, not
        // whatever the user switched to since), not the loop owner. Main
        // starts are deferred while the guard is set
        // (`start_agent_loop_with_context`), so every snapshot here belongs
        // to the compaction.
        let owner = if self.manual_compaction_active {
            self.manual_compaction_session_id
                .clone()
                .or_else(|| self.state.current_session_id.clone())
        } else {
            self.reply_owner()
        };
        if let Some(id) = owner
            && let Some(session) = self.state.session_cache.get_mut(&id)
            && is_valid_session(session)
        {
            self.session_store
                .save_session_async_with_context(session, context);
            self.state.ensure_session_summary(&id);
        }
    }
}
