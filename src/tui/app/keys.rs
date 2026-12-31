use std::io;
use std::sync::atomic::Ordering;
use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::{App, AppMode, PendingSessionDelete};
use crate::fallback;
use crate::left_panel::sessions::SessionsAction;
use crate::left_panel::{MIN_WIDTH_FOR_LEFT_PANEL, Mode};
use crate::routes::router::FocusTarget;
use crate::routes::session::agents_split::AgentsSplitState;
use crate::routes::session::permission::PermissionAction as DialogPermission;
use crate::routes::session::queue_choice::QueueTarget;
use crate::ui::dialogs::{ConfirmAction, DialogType};
use crate::ui::slash_menu::SlashCommand;
use crate::util::edit_history::{RedoOutcome, UndoOutcome};
use crate::util::selection;

/// Re-encode the draft's attached images to PNG, the byte format both pane
/// transports declare (`prompt_blocks`/`prompt_parts` label every attachment
/// `image/png`). Attachments that cannot be decoded are skipped, matching the
/// main-agent submit path.
fn png_attachment_bytes(attached: Vec<crate::component::prompt::AttachedImage>) -> Vec<Vec<u8>> {
    attached
        .into_iter()
        .filter_map(|img| {
            let decoded = image::load_from_memory(&img.bytes).ok()?;
            let mut buf = Vec::new();
            decoded
                .write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
                .ok()?;
            Some(buf)
        })
        .collect()
}

impl App {
    pub(super) fn cycle_harness_mode(&mut self) {
        if !matches!(self.mode(), AppMode::Session) {
            return;
        }
        // Tab belongs to the FOCUSED pane while the split is open: each pane
        // runs its own mode, so cycling the session-wide one would change
        // nothing it does. A pane's cycle never enters Manager/Command - those
        // describe the workspace, not an agent turn.
        let session_mode = self.state.mode;
        let cycled = match self
            .agents_split
            .as_mut()
            .and_then(|split| split.focused.and_then(|index| split.panes.get_mut(index)))
        {
            Some(pane) => {
                pane.cycle_mode(session_mode);
                true
            }
            None => false,
        };
        if cycled {
            // The mode is part of the pane's durable identity, so the pane set
            // is written back at once: a restart resumes the pane under the
            // mode the user chose, not the session's.
            super::agents_dispatch::persist_pane_refs(self);
            return;
        }
        let external = self.external_primary_focused();
        let manager_available = self.state.current_session().is_some_and(|session| {
            (external || session.agents_panes.is_some())
                && session.execution.allows_primary_manager()
        });
        self.state.mode = morpheus::session::execution::next_primary_mode(
            session_mode,
            external,
            manager_available,
        );
        self.setup.set_mode_selection(self.state.mode);
        let mode = self.state.mode;
        if let Some(session) = self.state.current_session_mut()
            && session.execution.primary_mode.is_some()
        {
            session.execution.primary_mode = Some(mode);
            self.session_store.save_session(session);
        }
        self.sync_agents_pane_registry();
    }

    fn handle_permission_key(&mut self, key: KeyCode) -> bool {
        let action = match key {
            KeyCode::Up => {
                self.permission_dialog.selected = (self.permission_dialog.selected + 2) % 3;
                return true;
            }
            KeyCode::Down => {
                self.permission_dialog.selected = (self.permission_dialog.selected + 1) % 3;
                return true;
            }
            KeyCode::Enter => match self.permission_dialog.selected {
                0 => DialogPermission::Allow,
                1 => DialogPermission::AllowOnce,
                _ => DialogPermission::Deny,
            },
            KeyCode::Esc => DialogPermission::Deny,
            _ => return false,
        };
        self.resolve_permission_dialog(action);
        true
    }

    pub(super) fn resolve_permission_dialog(&mut self, action: DialogPermission) {
        self.mouse_down_pos = None;
        if self.pending_worktree_confirmation.is_some() {
            self.resolve_pending_worktree_permission(action);
        } else {
            use morpheus::harness::PermissionAction;
            self.permission_dialog.visible = false;
            let _ = self.perm_tx.send(match action {
                DialogPermission::Allow => PermissionAction::Allow,
                DialogPermission::AllowOnce => PermissionAction::AllowOnce,
                DialogPermission::Deny => PermissionAction::Deny,
            });
            self.prompt_view.focus();
        }
    }

    /// Process a single key press (the press-only branch of
    /// `handle_events`). Extracted so tests can dispatch synthetic keys.
    pub(super) fn process_key_event(&mut self, key: KeyEvent) -> io::Result<bool> {
        if key.kind == KeyEventKind::Press {
            // Windows paste-burst coalescing (see `paste_burst` module docs):
            // legacy-console fallback for pastes that arrive as one Char key
            // per character plus one Enter per line break (modern consoles
            // deliver a real `Event::Paste` via the patched crossterm, which
            // bypasses this gate entirely). Each streamed Enter used to
            // submit the prompt - splitting a large paste into one message
            // per line. Characters are NEVER withheld: they stream into the
            // prompt in real time
            // while being mirrored into the coalescer's shadow; only Enters
            // within the burst window are absorbed, and at burst end the run
            // is replayed through `PromptView::handle_paste` with its real
            // line breaks (`[Pasted ~N lines]` compression, exactly like the
            // Unix Event::Paste path). The gate is a no-op unless the bare
            // prompt owns the keyboard.
            //
            // Land any pending run BEFORE this key is classified: the gate
            // below mirrors the key's own character into the shadow, so a
            // flush AFTER it would count this key's char in the retraction
            // length before it is typed (an off-by-one that duplicated the
            // first char after a mid-paste console stall). Flushing first
            // guarantees the shadow mirrors exactly the chars already in the
            // prompt; the gate's own fall-through paths (non-text keys,
            // outside-burst Enters) flush again after classification, which
            // is idempotent and never double-counts.
            self.paste_burst_flush_if_due();
            let burst_now = Instant::now();
            if self.paste_burst_handle_key(&key, burst_now) {
                return Ok(false);
            }

            // Modal sovereignty: while a Confirm dialog is on screen it owns
            // the ENTIRE keyboard - the slash menu, the prompt, the left panel
            // and every panel must not react to any key until the user
            // decides. Left/Right/Enter/Esc drive the dialog; any other key
            // is swallowed. (Without this gate a "/"-open slash menu used to
            // steal Enter from the "Quit morpheus?" confirm and run a command.)
            if self.is_confirm_dialog_visible() {
                self.handle_confirm_dialog_key(key.code);
                return Ok(false);
            }

            // Same sovereignty for the provider-key forget/overwrite picker:
            // while it is open nothing else may react to the keyboard.
            if self.is_provider_key_choice_visible() {
                self.handle_provider_key_choice_key(key.code);
                return Ok(false);
            }

            if matches!(self.mode(), AppMode::Issues)
                && !self.dialog.visible()
                && self.permission_dialog.visible
                && !(key.code == KeyCode::Char('c')
                    && key.modifiers.contains(KeyModifiers::CONTROL))
            {
                // Esc can deny an off-screen request. Approval still needs a visible box.
                if key.code == KeyCode::Esc
                    || self.issues_permission_area(self.terminal_size()).is_some()
                {
                    self.handle_permission_key(key.code);
                }
                return Ok(false);
            }

            // The dashboard owns ordinary navigation while it covers the
            // session. Chat selections and pane focus keep their state.
            if matches!(self.mode(), AppMode::Issues)
                && !self.dialog.visible()
                && (!key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    || self.issues_view.handles_shortcut(key))
            {
                if let Some(action) = self.issues_view.key(key) {
                    self.run_issues_action(action);
                }
                return Ok(false);
            }

            // Explorer right-click menu: a light popup, so modal boxes (and
            // the question/permission requests, which are not part of
            // `modal_box_open`) outrank it. Arrow keys move, Enter picks,
            // Esc closes; any other key closes the menu and continues.
            if self.explorer_menu.is_some() {
                if self.modal_box_open()
                    || self.question_dialog.visible
                    || self.permission_dialog.visible
                {
                    self.explorer_menu = None;
                } else if self.handle_explorer_menu_key(key.code) {
                    return Ok(false);
                }
            }

            // /agents split: pane hotkeys are SOVEREIGN. `Alt+0` unfocuses
            // every pane (the shared prompt then targets the MAIN agent)
            // and `Alt+1..Alt+9` move prompt focus to the numbered pane
            // (1-based, picker order). Alt is the ONLY chorded form on
            // purpose: Ctrl+digits have no legacy byte encoding (the C0
            // control bytes turn into Ctrl+letters/space/Backspace/Tab
            // before crossterm ever sees a digit), so a Ctrl shape could
            // never be trusted across terminals. The gate sits ABOVE the
            // modal boxes and the slash menu on purpose: with the /agents
            // picker or the slash menu open, the key used to be swallowed
            // there and the pane never switched. Agent names never contain
            // digits and the picker filter matches names only, so the
            // digits are dead keys to every modal below - the split may
            // have them.
            // CTRL+ALT is excluded (AltGr), and the paste-burst gate above
            // already absorbed burst digits, so the plain-digit fallback
            // cannot corrupt a Windows-console paste. Unreachable pane indexes
            // still CONSUME the key (same rule as the split gate below):
            // nothing else owns Alt+digit.
            if self.focus_pane_hotkey(&key) {
                return Ok(false);
            }

            // /agents split: Ctrl+X INTERRUPTS the FOCUSED pane's turn.
            // With split Esc park-only (issue 3), a pane whose stream
            // stalls silently (a lost provider connection, an agent that
            // never answers) had NO keyboard path out: the pane sat
            // `running` forever and the dispatch gate refused every new
            // prompt. Ctrl+X is the pane's ONLY stop path - the pane's
            // own stop signal is stored (a live turn winds down through
            // its normal Done path) and the pane state is closed
            // unconditionally (a dead turn whose thread can no longer
            // deliver never recovers on its own) - then the pane accepts
            // prompts again. The gate sits beside `focus_pane_hotkey`
            // ABOVE the modal chain: `x` is dead to every modal, and the
            // recovery must work even with the slash menu or a dialog
            // open.
            if key.code == KeyCode::Char('x')
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
                && self.agents_split.is_some()
            {
                self.interrupt_focused_pane();
                return Ok(false);
            }

            if self.download_picker_visible() && self.handle_download_key(key) {
                return Ok(false);
            }

            // ESC clears a question-dialog copy selection BEFORE the loop
            // interrupt and the dialog dispatch: the question dialog's own
            // Esc is a semantic REJECT of the pending tool call (it dismisses
            // the dialog and stops the agent loop), so a mere selection-clear
            // must consume the key instead. A second Esc then reaches the
            // dialog and keeps its reject meaning.
            if key.code == KeyCode::Esc && self.question_dialog.has_selection() {
                self.question_dialog.clear_selection();
                return Ok(false);
            }

            // ESC sovereign while an agent loop is running: with NO modal
            // box on screen, whatever incidental UI state is active (a
            // prompt/field text selection, the left panel focus, the slash
            // menu, the permission dialog, an overlay), the FIRST job of
            // ESC is to interrupt the loop. Flag the shared stop signal
            // here - before any gate below can swallow the key - then let
            // ESC fall through so it still performs its normal local
            // action (clear selection, close menu/dialog). Regression:
            // those gates used to consume ESC without setting
            // `stop_signal`, so the loop kept running. (Idle
            // no-op: the flag is reset by `start_agent_loop`.)
            //
            // PRIORITY RULE: when a modal box IS open (model picker,
            // theme picker, reasoning sub-dialog, message/queue actions,
            // text inputs, registration forms, the queue-choice and
            // free-gateway dialogs, …) ESC belongs to the BOX first -
            // its own handler below closes it and the loop keeps
            // running. Interrupting the loop is the SECOND Esc's job,
            // once no box is open. The Confirm dialog and the
            // provider-key picker never reach this point (their
            // sovereignty gates above consume every key), and the
            // question / permission dialogs are exempt on purpose: their
            // Esc is a semantic REJECT of the pending tool call /
            // permission request, not a mere close.
            // ONLY `Working`: a live loop is the only thing this fast-stop
            // exists for. `SessionStatus::Retry` is terminal - the
            // `HarnessEvent::Error` handler already ran `handle_loop_end`
            // and the harness thread has exited (the documented contract in
            // `routes/session/delete.rs::deletion_stops_running_loop`) - so
            // raising the shared stop signal for it would stop a dead loop.
            if key.code == KeyCode::Esc
                && self.state.status == crate::types::SessionStatus::Working
                && !self.primary_turn_is_offscreen()
                && !self.modal_box_open()
                // Only the Session screen owns the "Esc interrupts the
                // running agent" gesture. Overlay routers (settings, tools,
                // router, …) opened via slash commands must NOT stop the
                // pane loop - Esc there only closes the overlay and
                // returns to the same session, whose turn keeps running.
                && matches!(self.mode(), AppMode::Session)
                // The /agents split owns Esc FIRST (issue 3): its Esc is
                // PARK - leave the split with every turn (the main loop
                // included) still running. Flagging the shared stop here
                // would kill the main loop the user is walking away from
                // to WATCH, not to interrupt.
                && self.agents_split.is_none()
                // A focused right-panel block owns Esc FIRST (issue 4):
                // its Esc folds the block back into the list - the stop
                // belongs to a LATER Esc, once focus is out of the block.
                && self.state.right_panel.panel_focus.is_none()
                // A native question's Esc rejects only that request; the
                // provider turn keeps running.
                && !(self.question_dialog.visible && self.question_dialog.is_native())
            {
                self.stop_signal.store(true, Ordering::Relaxed);
            }

            // ESC cancels an in-flight prompt correction the same way it
            // interrupts the agent loop: abort the request, drop the spinner
            // and keep the draft exactly as it is (the correction never
            // mutates the prompt before its answer is applied, so "restoring
            // the original text" is the natural result of the abort). Only
            // effective while the request is still running - after the
            // model's answer arrived the flag is already down and Esc keeps
            // its normal meanings below.
            //
            // Priority note: this gate sits BEFORE the selection-clearing
            // gate on purpose. A left-drag selection made while the
            // correction is in flight survives the first Esc (cancel is the
            // more urgent action); a second Esc then clears the selection,
            // mirroring how the agent-loop stop block above composes with
            // the same gates.
            if key.code == KeyCode::Esc && self.prompt_correction_active {
                self.cancel_prompt_correction();
                return Ok(false);
            }

            // Escape clears selection if there is one.
            if key.code == KeyCode::Esc && self.prompt_view.has_selection() {
                self.prompt_view.clear_selection();
                return Ok(false);
            }

            // Escape also clears a lingering create-db field selection.
            #[cfg(feature = "embed")]
            if key.code == KeyCode::Esc && self.rag_view.field_selection.is_some() {
                self.rag_view.clear_field_selection();
                return Ok(false);
            }

            // Escape also unfocuses the left panel.
            if key.code == KeyCode::Esc && self.sidebar_focused {
                self.sidebar_focused = false;
                return Ok(false);
            }

            // Escape also unfocuses the right panel slot - WITHOUT
            // consuming the key: Esc keeps its normal meanings
            // (interrupt generation, cancel, close dialogs) even
            // while a panel slot is focused. When the mouse cursor sits
            // over the subagent section of the right panel, Esc FIRST
            // folds an expanded subagent back into the list - the slower
            // alternative to Ctrl+Alt+L (it depends on the cursor being
            // over the subagent block; the F-key works from anywhere).
            // The fold CONSUMES the Esc (and runs only with no modal box
            // open - a visible box owns Esc first, like everywhere else):
            // otherwise, with the agent Idle, the same keypress would fall
            // through to the cancel path and LEAVE the session - the fold
            // would only ever "work" while the model was running (the
            // Working branch below already returned, swallowing the fall-
            // through). Fold + leave in one Esc is never intended.
            if key.code == KeyCode::Esc
                && !self.modal_box_open()
                && self.is_in_right_panel(self.last_mouse_x)
                && self.state.right_panel.section_at(self.last_mouse_y)
                    == Some(crate::routes::session::right_panel::types::SectionKind::Subagent)
                && self.state.right_panel.subagent_list_open()
            {
                // Parity with the pre-consume flow: the fold used to fall
                // through to the unfocus line below, which a consumed Esc
                // now skips - so the slot focus is released HERE, exactly
                // once, when the fold actually happened.
                self.state.right_panel.panel_focus = None;
                return Ok(false);
            }

            // Issue 4: a FOCUSED right-panel block owns this Esc - fold it
            // back into the list, release the focus, CONSUME the key. The
            // old flow cleared the focus but let the Esc fall through, so
            // the same keystroke reached the agent-loop stop below: one
            // press both left the block and killed the loop. Two distinct
            // actions share one key only across TWO presses: this Esc
            // returns to the list, the NEXT Esc (focus already clear) runs
            // the normal stop/cancel semantics.
            //
            // The fold only applies when an EXPANDED view exists (same
            // guard as the Ctrl+Alt+L chord): with the list already
            // showing, latching `subagent_list_mode = Some(true)` would
            // force the FIRST future subagent into a one-row list. Either
            // way the focus is released and the key consumed.
            if key.code == KeyCode::Esc
                && !self.modal_box_open()
                && self.state.right_panel.panel_focus.is_some()
            {
                if self.state.right_panel.subagent_list_mode == Some(false) {
                    self.state.right_panel.subagent_list_open();
                }
                self.state.right_panel.panel_focus = None;
                return Ok(false);
            }

            // AltGr exclusion: Char + CTRL+ALT is the Windows-console
            // signature of an AltGr character (`@ # $` on ABNT layouts -
            // crossterm's parser reports it exactly that way), NEVER a
            // Ctrl+C hotkey. Without this guard, pasting text containing
            // the letter `c` through an ABNT layout quits the app
            // mid-paste (the quit-confirm dialog opening where a letter
            // was expected).
            if key.code == KeyCode::Char('c')
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
            {
                // A drag selection in the Shortcuts overlay copies instead of
                // asking to quit, like every other dialog's copy selection.
                if self.is_shortcuts_dialog_visible() && self.dialog.shortcuts_has_selection() {
                    let text = self.dialog.shortcuts_selected_text();
                    selection::copy_selection(&text, &mut self.toast_state);
                    self.dialog.shortcuts_clear_selection();
                    self.shortcuts_auto_scroll_dir = 0;
                    self.shortcuts_auto_scroll_accumulator = 0.0;
                    return Ok(false);
                }
                // If there is a drag selection in a create-db field, copy it.
                #[cfg(feature = "embed")]
                if matches!(self.mode(), AppMode::Rag) && self.rag_view.has_field_selection() {
                    let text = self.rag_view.selected_field_text();
                    selection::copy_selection(&text, &mut self.toast_state);
                    self.rag_view.clear_field_selection();
                    return Ok(false);
                }
                // While the question dialog is open (it hides the prompt) a
                // drag selection on its question text or answer fields copies
                // through the same shared clipboard helper as every other
                // copy path.
                if matches!(self.mode(), AppMode::Session) && self.question_dialog.has_selection() {
                    let text = self.question_dialog.selected_text();
                    selection::copy_selection(&text, &mut self.toast_state);
                    self.question_dialog.clear_selection();
                    return Ok(false);
                }
                // Same for the free-gateway dialog's Authorizing regions:
                // the device code, the verification URL and the explanation
                // body are all drag-copyable (the code is the whole point -
                // the Charm page asks for it after login). The dialog must
                // still OWN the screen (visible + routed, no modal stacked
                // on top): an Esc'd dialog keeps a stale selection alive -
                // copy it here and every later Ctrl+C would silently copy
                // dead text instead of quitting.
                if self.free_gateway_dialog.visible
                    && self.gateway_dialog_route()
                    && !self.dialog.visible()
                    && self.free_gateway_dialog.has_selection()
                {
                    let text = self.free_gateway_dialog.selected_text();
                    selection::copy_selection(&text, &mut self.toast_state);
                    self.free_gateway_dialog.clear_selection();
                    return Ok(false);
                }
                // Same gate, no selection: Ctrl+C wipes the focused answer
                // field (readline-style kill, same as the prompt below). The
                // clear is recorded as ONE atomic Replace step, so a single
                // Ctrl+Z brings the field back exactly. The key is consumed
                // while the dialog owns the keyboard either way - Esc is the
                // dialog's dismissal, the quit-confirm stays out of reach.
                if matches!(self.mode(), AppMode::Session) && self.question_dialog.visible {
                    self.question_dialog.clear_focused_field();
                    return Ok(false);
                }
                // If there is text selected in the prompt, copy it instead of quitting.
                if matches!(self.mode(), AppMode::Session) && self.prompt_view.has_selection() {
                    let text = self.prompt_view.selected_text();
                    selection::copy_selection(&text, &mut self.toast_state);
                    self.prompt_view.clear_selection();
                    return Ok(false);
                }
                // While a registration panel (hook, MCP server) owns the
                // keyboard, Ctrl+C copies the active field instead of
                // quitting - Esc already discards the panel.
                if self.is_registration_form_open() {
                    self.copy_registration_form_field();
                    return Ok(false);
                }
                // While the bare prompt owns the keyboard AND holds actual
                // content, Ctrl+C clears the whole draft (readline-style
                // kill) instead of asking to quit. An empty (or
                // whitespace-only) draft has nothing to kill, so the key
                // falls through to the quit-confirm below - that way a
                // double Ctrl+C still leaves the app naturally: the first
                // press wipes the draft, the second quits. The clear is
                // recorded as ONE atomic Replace step, so a single Ctrl+Z
                // brings the draft back exactly. Sits AFTER the selection
                // gates on purpose: a live selection still copies
                // (universal convention); the clear only fires with
                // nothing selected.
                if self.prompt_owns_keyboard()
                    && !self.prompt_view.has_selection()
                    && !self.prompt_view.input.trim().is_empty()
                {
                    self.prompt_clear();
                    return Ok(false);
                }
                self.pending_delete = None;
                // Deliberately NOT status-gated, unlike Esc's quit offer:
                // Ctrl+C is the explicit, double-press exit idiom (empty
                // draft → confirm). An "accidental" live-loop kill cannot
                // happen the way Esc's could - the first Ctrl+C kills the
                // prompt draft, and reaching this branch takes a deliberate
                // second press on an empty draft; "Yes" in the confirm then
                // quits while the loop runs by explicit choice.
                self.dialog.show(DialogType::Confirm {
                    message: "Quit morpheus?".into(),
                });
                if let Some(d) = self.dialog.current_mut() {
                    d.selected = 1;
                }
                return Ok(false);
            }

            // Ctrl+V = clipboard paste (opencode mini-port, prompt-only): Windows
            // terminals do not reliably emit a bracketed paste for Ctrl+V
            // (many never emit one at all - crossterm's Windows backend has
            // no paste support whatsoever), so the key event IS the paste
            // signal. Read the system clipboard and route the text through
            // the normal paste path. A terminal that DOES intercept Ctrl+V
            // never delivers this key event, so there is no double-paste
            // path. The key is consumed even when the clipboard is empty -
            // a fall-through would type a stray `v` into the prompt (the
            // same reason opentui ignores ctrl-modified keys). Guarded
            // against AltGr (CTRL+ALT is an AltGr character on Windows
            // consoles, never a hotkey).
            //
            // SCOPE: only the chat prompt - the motivating bug is pasting a
            // multi-line message into it. The Unix `Event::Paste` router
            // (events.rs) additionally dispatches into registration fields,
            // the question dialog and RAG inputs; extending Ctrl+V to those
            // surfaces is a follow-up that should mirror that ownership
            // chain. Until then this gate's `prompt_owns_keyboard()` check
            // deliberately leaves those surfaces alone.
            if key.code == KeyCode::Char('v')
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && !key.modifiers.contains(KeyModifiers::ALT)
                && self.prompt_owns_keyboard()
            {
                self.paste_clipboard_into_prompt();
                return Ok(false);
            }

            // Check theme dialog FIRST, before action lookup
            if self.is_theme_dialog_visible() && self.handle_theme_dialog_key(key.code) {
                return Ok(false);
            }

            // Check the tool-call mode dialog (standalone, like theme)
            if self.is_tool_call_dialog_visible() && self.handle_tool_call_dialog_key(key.code) {
                return Ok(false);
            }

            // Check the spinner-style dialog (standalone, like tool-call)
            if self.is_spinner_dialog_visible() && self.handle_spinner_dialog_key(key.code) {
                return Ok(false);
            }

            // Check the /agents standardized config box (standalone, like
            // tool-call): the focused pane's own ACP config options.
            if self.is_agent_config_dialog_visible()
                && self.handle_agent_config_dialog_key(key.code)
            {
                return Ok(false);
            }

            // Check the checkup-model picker (standalone, like tool-call)
            #[cfg(feature = "onnx")]
            if self.is_checkup_model_dialog_visible()
                && self.handle_checkup_model_dialog_key(key.code)
            {
                return Ok(false);
            }

            // Check the per-message actions dialog
            if self.is_message_actions_dialog_visible()
                && self.handle_message_actions_dialog_key(key.code)
            {
                return Ok(false);
            }

            // Check the /undo versions dialog
            if self.is_undo_dialog_visible() && self.handle_undo_dialog_key(key.code) {
                return Ok(false);
            }

            // The /agents picker is a standalone modal like the dialogs
            // above: while visible it owns the keyboard (multi-select marks
            // must not leak into the prompt), so it is checked before the
            // slash menu gate below. `handle_key` already closes the picker
            // on Confirm/Cancel - here we only route the outcome.
            if self.agents_picker.visible {
                use crate::ui::agents_picker::AgentsPickerAction;
                match self.agents_picker.handle_key(key.code, key.modifiers) {
                    AgentsPickerAction::Confirmed(agents) => {
                        self.open_agents_split(agents);
                        return Ok(false);
                    }
                    AgentsPickerAction::Cancelled => return Ok(false),
                    AgentsPickerAction::None => {}
                    // Toggled/Consumed: the picker stays open over the prompt.
                    _ => return Ok(false),
                }
            }

            // Check the per-queued-message actions dialog
            if self.is_queue_actions_dialog_visible()
                && self.handle_queue_actions_dialog_key(key.code)
            {
                return Ok(false);
            }

            // Check reasoning sub-dialog SECOND (pushed on top of the
            // model list), before the model dialog.
            if self.is_reasoning_dialog_visible() && self.handle_reasoning_dialog_key(key.code) {
                return Ok(false);
            }

            // Voice picker (Settings → TTS): same list mechanics as the
            // model picker, checked before the generic action lookup.
            #[cfg(feature = "speak")]
            if self.is_voice_dialog_visible() && self.handle_voice_dialog_key(key.code) {
                return Ok(false);
            }

            // Station picker (`/stations`): shares the model list mechanics.
            if self.is_station_dialog_visible() && self.handle_station_dialog_key(key.code) {
                return Ok(false);
            }

            // Check model dialog THIRD, before action lookup
            if self.is_model_dialog_visible() && self.handle_model_dialog_key(key.code) {
                return Ok(false);
            }

            // Check question dialog THIRD (inline)
            if self.question_dialog.visible && matches!(self.mode(), AppMode::Session) {
                let consumed = self.question_dialog.handle_key_event(key);
                if consumed {
                    if self.question_dialog.submitted {
                        self.submit_question_dialog();
                    } else if !self.question_dialog.visible {
                        self.dismiss_question_dialog(true);
                    }
                    return Ok(false);
                }
            }

            // Check the queue-choice dialog (inline, shown when the user
            // sends a message while the agent loop is running).
            if self.queue_choice_dialog.visible && matches!(self.mode(), AppMode::Session) {
                let consumed = self.queue_choice_dialog.handle_key_event(key);
                if consumed {
                    if self.queue_choice_dialog.submitted {
                        self.commit_queue_choice();
                    } else if !self.queue_choice_dialog.visible {
                        // Dismissed via Esc: re-focus the prompt (the
                        // message stays in the input, nothing was queued).
                        self.prompt_view.focus();
                    }
                    return Ok(false);
                }
            }

            // (Confirm dialog keys are handled by the sovereignty gate at the
            // top of this function - nothing here can run while it decides.)

            // Free-gateway recommendation dialog (inline, shown when a
            // message is sent without credentials, or after an auth-shaped
            // error). Session only - every trigger lives in a session.
            if self.free_gateway_dialog.visible && self.gateway_dialog_route() {
                let consumed = self.free_gateway_dialog.handle_key_event(key);
                if consumed {
                    if self.free_gateway_dialog.submitted {
                        self.commit_gateway_choice();
                    } else if !self.free_gateway_dialog.visible {
                        // Dismissed via Esc: put the parked message back
                        self.restore_pending_gateway_message();
                        self.prompt_view.focus();
                    }
                    return Ok(false);
                }
            }

            // Registration panels (hook, MCP server): handled with the full
            // key event so ctrl-combos (word jumps) reach them intact.
            if self.is_registration_form_open() && self.handle_registration_form_key(key) {
                return Ok(false);
            }

            // Device sign-in display: a passive progress box that owns the
            // keyboard (Esc pops it; every other key is swallowed) - the
            // same sovereignty the other modal boxes have, so typing never
            // leaks into whatever sits beneath the stack.
            if self.is_device_login_visible() {
                self.handle_device_login_key(key.code);
                return Ok(false);
            }

            // Check ApiKey/LocalUrl input dialog
            if self.is_text_input_visible() {
                let handled = self.handle_text_input_dialog_key(key.code);
                if handled {
                    return Ok(false);
                }
            }

            // Native message diff: scroll with arrows, j/k or PageUp/PageDown.
            if let Some(d) = self.dialog.current()
                && matches!(d.dialog_type, DialogType::DiffView { .. })
            {
                match key.code {
                    KeyCode::Up | KeyCode::Char('k') => {
                        if let Some(d) = self.dialog.current_mut()
                            && let DialogType::DiffView { scroll, .. } = &mut d.dialog_type
                        {
                            *scroll = scroll.saturating_sub(1);
                        }
                        return Ok(false);
                    }
                    KeyCode::Down | KeyCode::Char('j') => {
                        if let Some(d) = self.dialog.current_mut()
                            && let DialogType::DiffView { scroll, .. } = &mut d.dialog_type
                        {
                            *scroll = scroll.saturating_add(1);
                        }
                        return Ok(false);
                    }
                    KeyCode::PageUp => {
                        if let Some(d) = self.dialog.current_mut()
                            && let DialogType::DiffView { scroll, .. } = &mut d.dialog_type
                        {
                            *scroll = scroll.saturating_sub(10);
                        }
                        return Ok(false);
                    }
                    KeyCode::PageDown => {
                        if let Some(d) = self.dialog.current_mut()
                            && let DialogType::DiffView { scroll, .. } = &mut d.dialog_type
                        {
                            *scroll = scroll.saturating_add(10);
                        }
                        return Ok(false);
                    }
                    _ => {}
                }
            }

            // Check Shortcuts dialog for scrolling
            if self.is_shortcuts_dialog_visible() {
                match key.code {
                    KeyCode::Up => {
                        if let Some(d) = self.dialog.current_mut()
                            && let DialogType::Shortcuts { scroll, .. } = &mut d.dialog_type
                        {
                            // Clamp to the top: an unbounded decrement is
                            // harmless visually, but the DOWN arm below
                            // would then need just as many presses to
                            // crawl back under the ceiling before the
                            // list visibly moves again.
                            *scroll = scroll.saturating_sub(1);
                        }
                        return Ok(false);
                    }
                    KeyCode::Down => {
                        // The bound is read BEFORE the mutable dialog
                        // borrow: terminal_size() takes &self, which would
                        // conflict with current_mut() held across the call.
                        let max_scroll =
                            crate::ui::dialogs::shortcuts_max_scroll(self.terminal_size());
                        if let Some(d) = self.dialog.current_mut()
                            && let DialogType::Shortcuts { scroll, .. } = &mut d.dialog_type
                        {
                            *scroll = (*scroll + 1).min(max_scroll);
                        }
                        return Ok(false);
                    }
                    KeyCode::Char('k') => {
                        // Only handle 'k' for scrolling if not Ctrl+K (which toggles the dialog)
                        if !key.modifiers.contains(KeyModifiers::CONTROL)
                            && let Some(d) = self.dialog.current_mut()
                            && let DialogType::Shortcuts { scroll, .. } = &mut d.dialog_type
                        {
                            *scroll = scroll.saturating_sub(1);
                        }
                        // Let Ctrl+K pass through to the action handler
                        if !key.modifiers.contains(KeyModifiers::CONTROL) {
                            return Ok(false);
                        }
                    }
                    KeyCode::Char('j') => {
                        let max_scroll =
                            crate::ui::dialogs::shortcuts_max_scroll(self.terminal_size());
                        if let Some(d) = self.dialog.current_mut()
                            && let DialogType::Shortcuts { scroll, .. } = &mut d.dialog_type
                        {
                            *scroll = (*scroll + 1).min(max_scroll);
                        }
                        return Ok(false);
                    }
                    KeyCode::Esc => {
                        // Esc drops a live copy selection; the dialog itself
                        // stays open - Ctrl+K toggles it closed.
                        self.dialog.shortcuts_clear_selection();
                        self.shortcuts_auto_scroll_dir = 0;
                        self.shortcuts_auto_scroll_accumulator = 0.0;
                        return Ok(false);
                    }
                    _ => {}
                }
            }

            // The /agents pane's permission box (a pane tool call awaiting
            // the user's decision - the non-Yolo modes route
            // `session/request_permission` here): sovereign over every other
            // handler, exactly like the main permission dialog below. Any
            // key while a box is pending is consumed by it (Up/Down
            // navigate, Enter picks, Esc cancels per the ACP spec); text
            // keys are swallowed, never typed into the prompt behind it.
            if self.agents_split.is_some() && self.pane_permission_key(key.code) {
                return Ok(false);
            }

            if self.permission_dialog.visible && self.handle_permission_key(key.code) {
                return Ok(false);
            }

            // Shift/Ctrl/Alt+Enter inserts a newline instead of sending.
            // (A modified Enter arriving within the paste-burst window never
            // reaches here: the coalescer gate above absorbs it as a paste
            // line break so the shadow stays in sync with the prompt.)
            if key.code == KeyCode::Enter && key.modifiers != KeyModifiers::NONE {
                // In RAG mode with the create-db form open, the newline
                // goes into the focused field instead of the prompt. The
                // key is consumed even when the form is at its growth
                // limit (handle_insert_newline then does nothing), so it
                // never leaks into the hidden prompt.
                #[cfg(feature = "embed")]
                if self.is_rag_mode() && !self.dialog.visible() && self.rag_view.show_create_db {
                    self.rag_view.handle_insert_newline();
                    return Ok(false);
                }
                self.insert_newline_in_prompt();
                return Ok(false);
            }

            // Left-panel-focused arrow key scrolling (runs for ALL modes)
            // Must come before mode-specific handlers (InternalTools,
            // Session) which also consume Up/Down before the action dispatch.
            if self.sidebar_focused
                && self.sidebar.open
                && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
            {
                let history_active = matches!(self.left_panel, Mode::History)
                    && !self.dialog.visible()
                    && !self.slash_menu.visible
                    && !self.question_dialog.visible
                    && !self.permission_dialog.visible
                    && !self.queue_choice_dialog.visible
                    && !self.free_gateway_dialog.visible;
                if history_active {
                    if matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
                        && (key.modifiers - KeyModifiers::SHIFT).is_empty()
                        && self.cycle_history_source(key.code == KeyCode::Tab)
                    {
                        return Ok(false);
                    }
                    if self.native_history.source.is_some() {
                        let count = self.native_history.rows.len();
                        match key.code {
                            KeyCode::Up => self.native_history.view.select_prev(count),
                            KeyCode::Down => self.native_history.view.select_next(count),
                            KeyCode::Home => self.native_history.view.select_first(count),
                            KeyCode::End => self.native_history.view.select_last(count),
                            KeyCode::Enter => {
                                if let Some(id) = self
                                    .native_history
                                    .rows
                                    .get(self.native_history.view.selection.selected_index)
                                    .map(|row| row.session_id.clone())
                                {
                                    self.open_native_history_row(&id);
                                }
                            }
                            KeyCode::Backspace => return Ok(false),
                            _ => {}
                        }
                        if matches!(
                            key.code,
                            KeyCode::Up
                                | KeyCode::Down
                                | KeyCode::Home
                                | KeyCode::End
                                | KeyCode::Enter
                        ) {
                            return Ok(false);
                        }
                    }
                }
                // File explorer (Ctrl+F): the panel owns the keys while it
                // is the active left-panel view - but never while a modal
                // dialog is open (Enter on a file must not launch the
                // editor under a dialog). Navigation works while the agent
                // runs; it never touches session state.
                if matches!(self.left_panel, Mode::Explorer)
                    && !self.dialog.visible()
                    && !self.question_dialog.visible
                    && !self.permission_dialog.visible
                    && !self.queue_choice_dialog.visible
                {
                    match key.code {
                        KeyCode::Up => {
                            if let Some(explorer) = &mut self.file_explorer {
                                explorer.select_prev();
                            }
                            return Ok(false);
                        }
                        KeyCode::Down => {
                            if let Some(explorer) = &mut self.file_explorer {
                                explorer.select_next();
                            }
                            return Ok(false);
                        }
                        KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right => {
                            if let Some(explorer) = &mut self.file_explorer {
                                match explorer.handle_key(key.code) {
                                    crate::left_panel::file_explorer::ExplorerAction::OpenFile(
                                        path,
                                    ) => {
                                        self.open_file_in_editor(&path);
                                    }
                                    crate::left_panel::file_explorer::ExplorerAction::None => {}
                                }
                            }
                            return Ok(false);
                        }
                        _ => {}
                    }
                    // Other keys (typing, shortcuts) fall through to the
                    // normal dispatch below.
                }
                match key.code {
                    _ if self.native_history.source.is_some()
                        && matches!(self.left_panel, Mode::History) => {}
                    KeyCode::Up => {
                        if self.session_navigation_status() == crate::types::SessionStatus::Idle {
                            self.sidebar.select_prev(self.state.session_summaries.len());
                        }
                        return Ok(false);
                    }
                    KeyCode::Down => {
                        if self.session_navigation_status() == crate::types::SessionStatus::Idle {
                            self.sidebar.select_next(self.state.session_summaries.len());
                        }
                        return Ok(false);
                    }
                    // Backspace on the selected row = 🗑 click. Gated on the
                    // sessions list being the active panel view: in Explorer
                    // mode the hidden list's selection must not be deleted.
                    // Falls through when it maps to no action so Backspace
                    // still edits the prompt (empty list, etc.).
                    KeyCode::Backspace if !matches!(self.left_panel, Mode::Explorer) => {
                        if let SessionsAction::RequestDelete(session_id) = self
                            .sidebar
                            .handle_key(key.code, &self.state.session_summaries)
                        {
                            // Same confirm dialog the 🗑 click opens.
                            self.pending_delete = Some(PendingSessionDelete::One(session_id));
                            self.dialog.show(DialogType::Confirm {
                                message: "Delete this session?".into(),
                            });
                            if let Some(d) = self.dialog.current_mut() {
                                d.selected = 1;
                            }
                            return Ok(false);
                        }
                    }
                    KeyCode::Enter => match self
                        .sidebar
                        .handle_key(key.code, &self.state.session_summaries)
                    {
                        SessionsAction::SwitchTo(session_id) => {
                            if self.session_navigation_status() != crate::types::SessionStatus::Idle
                            {
                                use crate::ui::toast::{ToastOptions, ToastVariant};
                                self.toast_state.show(ToastOptions {
                                    title: Some("Switch session".into()),
                                    message: "The agent is working - wait for it to finish.".into(),
                                    variant: ToastVariant::Warning,
                                    duration_ms: 4000,
                                });
                                return Ok(false);
                            }
                            if !self.switch_session_locked(&session_id) {
                                return Ok(false);
                            }
                            // Returning to a session restores the last model
                            // used there.
                            self.restore_current_session_model();
                            // The panel content belongs to the session: rebuild
                            // it from the newly selected session's history.
                            self.rehydrate_right_panel();
                            self.session_view.hovered_msg_idx = None;
                            self.title_generated = true;
                            self.finalize_stale_compaction_lines();
                            return Ok(false);
                        }
                        SessionsAction::RequestDelete(_)
                        | SessionsAction::RequestDeleteAll
                        | SessionsAction::None => {}
                    },
                    _ => {}
                }
            }

            let action = self.keymap.lookup(key.code, key.modifiers).cloned();

            // InternalTools mode: navigation and toggle keys
            // Each matched arm returns early so unmatched keys fall through
            // to the keymap action dispatch (e.g. Ctrl+B, Ctrl+K).
            if matches!(self.mode(), AppMode::InternalTools) && !self.dialog.visible() {
                match key.code {
                    KeyCode::Up => {
                        self.internal_tools_view.select_prev();
                        return Ok(false);
                    }
                    KeyCode::Down => {
                        self.internal_tools_view.select_next();
                        return Ok(false);
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        let cwd = self.state.working_directory.clone();
                        crate::routes::tools::toggle_entry(
                            &mut self.internal_tools_view,
                            &mut self.setup,
                            &cwd,
                        );
                        return Ok(false);
                    }
                    KeyCode::Esc => {
                        self.show_internal_tools = false;
                        return Ok(false);
                    }
                    _ => {}
                }
            }

            if matches!(self.mode(), AppMode::Download)
                && !self.dialog.visible()
                && !self.download_view.is_picker_open()
                && self.handle_download_key(key)
            {
                return Ok(false);
            }

            // Settings mode: navigation and activation keys
            // Each matched arm returns early so unmatched keys fall through
            // to the keymap action dispatch (e.g. Ctrl+B, Ctrl+K).
            if matches!(self.mode(), AppMode::Settings) && !self.dialog.visible() {
                let operation = match key.code {
                    KeyCode::Delete => Some("remove"),
                    KeyCode::Up if key.modifiers.contains(KeyModifiers::ALT) => Some("up"),
                    KeyCode::Down if key.modifiers.contains(KeyModifiers::ALT) => Some("down"),
                    _ => None,
                };
                if let Some(operation) = operation {
                    if self
                        .settings_view
                        .change_summarizer(&mut self.setup, operation)
                    {
                        self.setup.save();
                    } else if operation == "remove" && self.remove_selected_settings_entry() {
                        // Removal (keyring purge / registry re-publish)
                        // happened inside the shared helper; nothing else
                        // to do here.
                    }
                    return Ok(false);
                }
                match key.code {
                    KeyCode::Up => {
                        self.settings_view.select_prev(20, &self.setup);
                        return Ok(false);
                    }
                    KeyCode::Down => {
                        self.settings_view.select_next(20, &self.setup);
                        return Ok(false);
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        match self.settings_view.activate_selected(&mut self.setup) {
                            Some(
                                crate::routes::settings::SettingsAction::OpenSummarizationModel {
                                    index,
                                },
                            ) => {
                                self.open_summarization_model_dialog(index);
                            }
                            Some(crate::routes::settings::SettingsAction::ToggleSaved) => {
                                self.setup.save();
                            }
                            #[cfg(feature = "listen")]
                            Some(crate::routes::settings::SettingsAction::SttConfigChanged) => {
                                if self.setup.save() {
                                    morpheus::daemon::stt::SttClient::settings_changed();
                                }
                            }
                            Some(
                                crate::routes::settings::SettingsAction::VoiceAutoToggled,
                            ) => {
                                // The switch has an in-memory mirror: without
                                // this the turn-end hook keeps the old mode
                                // until a restart.
                                self.speech
                                    .set_auto_generate(self.setup.tts.auto_generate);
                                self.setup.save();
                            }
                            Some(crate::routes::settings::SettingsAction::LspToggled) => {
                                // Keep the harness's process-wide LSP flag and
                                // the prompt footer in sync with the new switch.
                                morpheus::harness::lsp::set_lsp_enabled(self.setup.lsp);
                                self.state.lsp_available = self.setup.lsp;
                                // Disabling is the one user-driven
                                // invalidation: drop the visible servers now
                                // instead of waiting for the next turn.
                                if !self.setup.lsp {
                                    self.state.lsp_servers.clear();
                                }
                                self.setup.save();
                            }
                            Some(crate::routes::settings::SettingsAction::OpenHookForm {
                                event,
                                index,
                            }) => {
                                self.open_hook_form(event, index);
                            }
                            Some(crate::routes::settings::SettingsAction::OpenCacheInput {
                                setting,
                            }) => {
                                self.open_cache_ttl_input(setting);
                            }
                            Some(crate::routes::settings::SettingsAction::OpenEditorInput) => {
                                self.open_editor_input();
                            }
                            Some(crate::routes::settings::SettingsAction::OpenGitHubRepositoryInput) => {
                                self.open_github_repository_input();
                            }
                            Some(crate::routes::settings::SettingsAction::OpenGitHubAccount) => {
                                self.open_github_account();
                            }
                            Some(crate::routes::settings::SettingsAction::OpenIssuesSetting(setting)) => {
                                self.open_issues_setting(setting);
                            }
                            Some(crate::routes::settings::SettingsAction::ToggleGitHubApproval) => {
                                self.toggle_github_approval();
                            }
                            Some(crate::routes::settings::SettingsAction::OpenSkillsInput) => {
                                self.open_skills_input();
                            }
                            #[cfg(feature = "speak")]
                            Some(crate::routes::settings::SettingsAction::OpenVoicePicker) => {
                                self.open_voice_dialog();
                            }
                            // The picker only exists in `speak` builds (the
                            // Settings row is absent too); keep the match
                            // exhaustive without the module.
                            #[cfg(not(feature = "speak"))]
                            Some(crate::routes::settings::SettingsAction::OpenVoicePicker) => {}
                            Some(crate::routes::settings::SettingsAction::OpenSpeechInput(setting)) => {
                                self.open_speech_input(setting);
                            }
                            Some(
                                crate::routes::settings::SettingsAction::OpenAllowlistInput {
                                    list,
                                },
                            ) => {
                                self.open_allowlist_input(list);
                            }
                            #[cfg(feature = "onnx")]
                            Some(
                                crate::routes::settings::SettingsAction::OpenCheckupModelDialog,
                            ) => {
                                self.open_checkup_model_dialog();
                            }
                            #[cfg(feature = "onnx")]
                            Some(
                                crate::routes::settings::SettingsAction::OpenCheckupMinConfidenceInput,
                            ) => {
                                self.open_checkup_min_confidence_input();
                            }
                            Some(crate::routes::settings::SettingsAction::McpToggled) => {
                                self.setup.save();
                            }
                            // Exhaustiveness only: `RemoveSelected` is
                            // produced by the 🗑 glyph click
                            // (`activate_mouse`) alone - Enter on an
                            // MCP/ACP row opens the edit form, it never
                            // removes.
                            Some(crate::routes::settings::SettingsAction::RemoveSelected) => {}
                            Some(crate::routes::settings::SettingsAction::TelemetryToggled) => {
                                // Consent persisted; the facade re-resolves it
                                // (env override + CI hard-off) on next launch.
                                self.setup.save();
                                self.toast_restart_required("Telemetry");
                            }
                            Some(crate::routes::settings::SettingsAction::OpenMcpForm) => {
                                self.open_mcp_form();
                            }
                            Some(
                                crate::routes::settings::SettingsAction::OpenAcpFormFor {
                                    index,
                                },
                            ) => {
                                self.open_acp_form(index);
                            }
                            Some(
                                crate::routes::settings::SettingsAction::OpenProviderFormFor {
                                    index,
                                },
                            ) => {
                                self.open_provider_form(index);
                            }
                            Some(
                                crate::routes::settings::SettingsAction::OpenDefaultStationPicker,
                            ) => {
                                self.open_default_station_dialog();
                            }
                            Some(
                                crate::routes::settings::SettingsAction::OpenStationFormFor {
                                    index,
                                },
                            ) => {
                                self.open_station_form(index);
                            }
                            None => {}
                        }
                        return Ok(false);
                    }
                    KeyCode::Esc => {
                        self.show_settings = false;
                        return Ok(false);
                    }
                    // Backspace on an MCP/ACP/provider/WhatsApp-entry row
                    // mirrors the 🗑 glyph click
                    // (the sessions-list pairing). It must come BEFORE the
                    // fallthrough so the prompt editor never eats the key,
                    // and only claims it on rows the removal applies to -
                    // everywhere else Backspace still edits the prompt.
                    KeyCode::Backspace
                        if matches!(
                            crate::routes::settings::selectable_rows(&self.setup)
                                .get(self.settings_view.selection.selected_index),
                            Some(
                                crate::routes::settings::SettingsRow::McpServer(_)
                                    | crate::routes::settings::SettingsRow::AcpAgent(_)
                                    | crate::routes::settings::SettingsRow::Provider(_)
                                    | crate::routes::settings::SettingsRow::Station(_)
                                    | crate::routes::settings::SettingsRow::AllowlistEntry {
                                        list: crate::ui::dialogs::Allowlist::WhatsAppContacts
                                            | crate::ui::dialogs::Allowlist::WhatsAppGroups,
                                        ..
                                    }
                            )
                        ) =>
                    {
                        self.remove_selected_settings_entry();
                        return Ok(false);
                    }
                    _ => {}
                }
            }
            // RAG mode: handle Ctrl+Backspace, Ctrl+Left, Ctrl+Right
            // before passing key.code (which loses modifier info).
            #[cfg(feature = "embed")]
            if self.is_rag_mode() && !self.dialog.visible() {
                match key.code {
                    KeyCode::Backspace if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.rag_view.handle_ctrl_backspace();
                        return Ok(false);
                    }
                    KeyCode::Left if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.rag_view.handle_ctrl_left();
                        return Ok(false);
                    }
                    KeyCode::Right if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.rag_view.handle_ctrl_right();
                        return Ok(false);
                    }
                    // Ctrl+W = delete word before cursor (universal terminal shortcut)
                    KeyCode::Char('w') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        self.rag_view.handle_ctrl_backspace();
                        return Ok(false);
                    }
                    // Ctrl+J = newline (universal ^J) in the create-db
                    // fields. Consumed whenever the form is open, even at
                    // its growth limit, so it never falls through and
                    // types a literal 'j'.
                    KeyCode::Char('j')
                        if key.modifiers.contains(KeyModifiers::CONTROL)
                            && self.rag_view.show_create_db =>
                    {
                        self.rag_view.handle_insert_newline();
                        return Ok(false);
                    }
                    _ => {}
                }
            }

            // Router mode: navigation and add/remove agent-loop fallbacks,
            // plus the independent ordered prompt-correction route.
            if matches!(self.mode(), AppMode::Router) && !self.dialog.visible() {
                let all_models = self.collect_cached_models();
                match key.code {
                    KeyCode::Up => {
                        match self.router_view.focus {
                            FocusTarget::Fallbacks => self.router_view.select_prev_fallback(),
                            FocusTarget::Models => self.router_view.select_prev(&all_models),
                            FocusTarget::PromptCorrectorModels => {
                                self.router_view
                                    .select_prev_prompt_corrector_model(&all_models);
                            }
                            FocusTarget::PromptCorrectorAcp => {
                                self.router_view.select_prev_prompt_corrector_acp();
                            }
                            FocusTarget::PromptCorrectorFallbacks => {
                                self.router_view.select_prev_prompt_corrector_fallback();
                            }
                            FocusTarget::IssueHarnesses => {
                                self.router_view.select_prev_issue_harness();
                            }
                            FocusTarget::IssueFallbacks => {
                                self.router_view.select_prev_issue_fallback();
                            }
                        }
                        return Ok(false);
                    }
                    KeyCode::Down => {
                        match self.router_view.focus {
                            FocusTarget::Fallbacks => self.router_view.select_next_fallback(),
                            FocusTarget::Models => self.router_view.select_next(&all_models),
                            FocusTarget::PromptCorrectorModels => {
                                self.router_view
                                    .select_next_prompt_corrector_model(&all_models);
                            }
                            FocusTarget::PromptCorrectorAcp => {
                                self.router_view.select_next_prompt_corrector_acp();
                            }
                            FocusTarget::PromptCorrectorFallbacks => {
                                self.router_view.select_next_prompt_corrector_fallback();
                            }
                            FocusTarget::IssueHarnesses => {
                                self.router_view.select_next_issue_harness();
                            }
                            FocusTarget::IssueFallbacks => {
                                self.router_view.select_next_issue_fallback();
                            }
                        }
                        return Ok(false);
                    }
                    KeyCode::Enter => {
                        match self.router_view.focus {
                            FocusTarget::Models => {
                                self.router_view.add_selected_to_fallback(&all_models);
                                fallback::save_fallbacks(
                                    &mut self.setup,
                                    &self.router_view.fallbacks,
                                );
                            }
                            FocusTarget::PromptCorrectorModels => {
                                if self
                                    .router_view
                                    .toggle_selected_prompt_corrector_model(&all_models)
                                {
                                    fallback::save_prompt_corrector_fallbacks(
                                        &mut self.setup,
                                        &self.router_view.prompt_corrector_fallbacks,
                                    );
                                }
                            }
                            FocusTarget::PromptCorrectorAcp => {
                                if self.router_view.toggle_selected_acp_agent() {
                                    fallback::save_prompt_corrector_fallbacks(
                                        &mut self.setup,
                                        &self.router_view.prompt_corrector_fallbacks,
                                    );
                                }
                            }
                            FocusTarget::IssueHarnesses => {
                                if self.router_view.add_selected_issue_to_fallback() {
                                    fallback::save_issue_fallbacks(
                                        &mut self.setup,
                                        &self.router_view.issue_fallbacks,
                                    );
                                }
                            }
                            FocusTarget::Fallbacks => {}
                            FocusTarget::PromptCorrectorFallbacks => {}
                            FocusTarget::IssueFallbacks => {}
                        }
                        return Ok(false);
                    }
                    KeyCode::Backspace | KeyCode::Delete => {
                        if self.router_view.focus == FocusTarget::Fallbacks {
                            if self.router_view.remove_selected_fallback().is_some() {
                                fallback::save_fallbacks(
                                    &mut self.setup,
                                    &self.router_view.fallbacks,
                                );
                            }
                        } else if matches!(
                            self.router_view.focus,
                            FocusTarget::PromptCorrectorFallbacks
                        ) {
                            if self.router_view.remove_selected_prompt_corrector() {
                                fallback::save_prompt_corrector_fallbacks(
                                    &mut self.setup,
                                    &self.router_view.prompt_corrector_fallbacks,
                                );
                            }
                        } else if self.router_view.focus == FocusTarget::Models
                            && !self.router_view.search_bar.is_empty()
                        {
                            self.router_view.pop_filter_char();
                        } else if self.router_view.focus == FocusTarget::PromptCorrectorModels
                            && !self.router_view.prompt_model_search_bar.is_empty()
                        {
                            self.router_view.pop_prompt_model_filter_char();
                        } else if self.router_view.focus == FocusTarget::IssueHarnesses
                            && !self.router_view.issue_search_bar.is_empty()
                        {
                            self.router_view.pop_issue_filter_char();
                        } else if self.router_view.focus == FocusTarget::IssueFallbacks {
                            if self.router_view.remove_selected_issue_fallback() {
                                fallback::save_issue_fallbacks(
                                    &mut self.setup,
                                    &self.router_view.issue_fallbacks,
                                );
                            }
                        } else if matches!(
                            self.router_view.focus,
                            FocusTarget::Models | FocusTarget::Fallbacks
                        ) && let Some(selected) = self.router_view.selected_model(&all_models)
                        {
                            let idx = self.router_view.fallbacks.iter().position(|f| {
                                f.provider == selected.provider && f.model == selected.model
                            });
                            if let Some(i) = idx {
                                self.router_view.remove_fallback(i);
                                fallback::save_fallbacks(
                                    &mut self.setup,
                                    &self.router_view.fallbacks,
                                );
                            }
                        }
                        return Ok(false);
                    }
                    KeyCode::Esc => {
                        if self.router_view.acp_picker_open() {
                            self.router_view.close_acp_picker();
                            return Ok(false);
                        }
                        self.router_view.clear_num_buffer();
                        // Leave no stale hover wash behind: the route is gone
                        // from the screen, so the block highlight must be too.
                        self.router_view.clear_hover();
                        self.show_router = false;
                        return Ok(false);
                    }
                    KeyCode::Tab => {
                        self.router_view.cycle_focus();
                        return Ok(false);
                    }
                    // Left/Right switch the visible section; the active
                    // tab's lists own Up/Down.
                    KeyCode::Left => {
                        self.router_view.select_prev_tab();
                        return Ok(false);
                    }
                    KeyCode::Right => {
                        self.router_view.select_next_tab();
                        return Ok(false);
                    }
                    KeyCode::Char(ch) => match self.router_view.focus {
                        FocusTarget::Models => {
                            if ch.is_ascii_digit() {
                                self.router_view.handle_number_input(ch);
                            } else {
                                self.router_view.push_filter_char(ch);
                            }
                        }
                        FocusTarget::PromptCorrectorModels => {
                            self.router_view.push_prompt_model_filter_char(ch);
                        }
                        FocusTarget::IssueHarnesses => {
                            if ch.is_ascii_digit() {
                                self.router_view.handle_number_input(ch);
                            } else {
                                self.router_view.push_issue_filter_char(ch);
                            }
                        }
                        _ => {}
                    },
                    _ => {}
                }
            }

            // RAG mode: handle via RagView
            if self.handle_rag_key_event(key.code) {
                return Ok(false);
            }

            // AddProvider mode: navigation and select
            // Each matched arm returns early so unmatched keys fall through
            // to the keymap action dispatch (e.g. Ctrl+B, Ctrl+K).
            if matches!(self.mode(), AppMode::AddProvider) && !self.dialog.visible() {
                match key.code {
                    KeyCode::Up => {
                        self.add_provider_view.select_prev();
                        return Ok(false);
                    }
                    KeyCode::Down => {
                        self.add_provider_view.select_next();
                        return Ok(false);
                    }
                    KeyCode::Enter => {
                        if let Some(entry) = self.add_provider_view.selected_provider() {
                            self.open_provider_dialog(&entry);
                        }
                        return Ok(false);
                    }
                    KeyCode::Esc => {
                        self.show_add_provider = false;
                        return Ok(false);
                    }
                    KeyCode::Char(ch) => {
                        self.add_provider_view.push_filter_char(ch);
                        return Ok(false);
                    }
                    KeyCode::Backspace => {
                        self.add_provider_view.pop_filter_char();
                        return Ok(false);
                    }
                    _ => {}
                }
            }

            // If the slash menu is visible, let it CLAIM its own keys and
            // decline the rest: the menu stays open while the arguments of
            // an argument-taking command are typed, so anything it did not
            // claim must still reach the normal prompt handling below.
            if self.slash_menu.visible
                && let Some(quit) = self.handle_slash_menu_key(key)?
            {
                return Ok(quit);
            }

            // When the usage dashboard is open, Tab / Shift+Tab cycle the
            // period selector instead of toggling mode focus. (Shift+Tab
            // arrives as BackTab, which the keymap doesn't bind.)
            if self.sidebar.open
                && matches!(self.left_panel, Mode::Dashboard)
                && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
                && self.state.right_panel.panel_focus.is_none()
            {
                match key.code {
                    KeyCode::Tab => {
                        self.cycle_usage_period(true);
                        return Ok(false);
                    }
                    KeyCode::BackTab => {
                        self.cycle_usage_period(false);
                        return Ok(false);
                    }
                    _ => {}
                }
            }

            // Function-key owner switches for the right panel header (the
            // F1–F4 hints the buttons advertise): maximize one section or
            // restore the mixed view - the same state change a header click
            // performs. Session-scoped so the other routes never react to them.
            use crate::routes::session::right_panel::types::SectionKind;
            match action {
                Some(crate::keymap::Action::MaximizeSubagent) => {
                    if matches!(self.mode(), AppMode::Session) {
                        self.state.right_panel.maximized_section = Some(SectionKind::Subagent);
                        return Ok(false);
                    }
                }
                Some(crate::keymap::Action::MaximizeBash) => {
                    if matches!(self.mode(), AppMode::Session) {
                        self.state.right_panel.maximized_section = Some(SectionKind::Bash);
                        return Ok(false);
                    }
                }
                Some(crate::keymap::Action::MaximizeTodo) => {
                    if matches!(self.mode(), AppMode::Session) {
                        self.state.right_panel.maximized_section = Some(SectionKind::Todo);
                        return Ok(false);
                    }
                }
                Some(crate::keymap::Action::MaximizeMixedView) => {
                    if matches!(self.mode(), AppMode::Session) {
                        self.state.right_panel.maximized_section = None;
                        return Ok(false);
                    }
                }
                Some(crate::keymap::Action::TogglePaneZoom) => {
                    // Toggle the FOCUSED pane's expansion (Ctrl+O): the
                    // pane takes the session area, the others keep
                    // running off-screen (the events never stopped).
                    // The MAIN agent holds the focus (`Alt+0`) or no
                    // split is open: nothing to zoom - the key then does
                    // nothing rather than expanding an unfocused target.
                    if matches!(self.mode(), AppMode::Session) && self.agents_split.is_some() {
                        let focused = self.agents_split.as_ref().and_then(|split| split.focused);
                        if focused.is_some() {
                            let zoomed = self
                                .agents_split
                                .as_mut()
                                .map(AgentsSplitState::toggle_maximized)
                                .unwrap_or(false);
                            if zoomed {
                                // A fresh focus on a pane that never
                                // probed: seed its command/config
                                // snapshot (the same contract the pane
                                // hotkeys run).
                                if let Some(index) = focused {
                                    super::agents_dispatch::ensure_pane_snapshot(self, index);
                                }
                                super::agents_dispatch::sync_slash_source(self);
                            }
                        }
                        return Ok(false);
                    }
                }
                Some(crate::keymap::Action::ScrollUpPage) => {
                    if self.sidebar_focused
                        && self.sidebar.open
                        && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
                    {
                        self.sidebar
                            .select_first(self.state.session_summaries.len());
                    } else if self.is_in_right_panel(self.last_mouse_x) {
                        let vh = self.state.right_panel.visible_height.max(1);
                        self.state
                            .right_panel
                            .scroll_up_at(self.last_mouse_y, vh / 2);
                    } else if let Some(split) = self.agents_split.as_mut() {
                        // /agents split: half the focused pane's own body per
                        // page step (the pane IS the viewport here).
                        let vh = split
                            .focused_pane()
                            .map_or(1, |p| p.body_height.max(1) as u32)
                            as i32;
                        split.scroll_focused_by(-vh / 2);
                    } else {
                        let vh = self.session_view.visible_height.max(1);
                        let delta = -(vh as f64 / 2.0);
                        self.session_view.scroll_by_raw(delta);
                        self.session_view.reset_scroll_accumulator();
                    }
                }
                Some(crate::keymap::Action::ScrollDownPage) => {
                    if self.sidebar_focused
                        && self.sidebar.open
                        && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
                    {
                        self.sidebar.select_last(self.state.session_summaries.len());
                    } else if self.is_in_right_panel(self.last_mouse_x) {
                        let vh = self.state.right_panel.visible_height.max(1);
                        self.state
                            .right_panel
                            .scroll_down_at(self.last_mouse_y, vh / 2);
                    } else if let Some(split) = self.agents_split.as_mut() {
                        // /agents split: half the focused pane's own body per
                        // page step (the pane IS the viewport here).
                        let vh = split
                            .focused_pane()
                            .map_or(1, |p| p.body_height.max(1) as u32)
                            as i32;
                        split.scroll_focused_by(vh / 2);
                    } else {
                        let vh = self.session_view.visible_height.max(1);
                        let delta = vh as f64 / 2.0;
                        self.session_view.scroll_by_raw(delta);
                        self.session_view.reset_scroll_accumulator();
                    }
                }
                Some(crate::keymap::Action::ToggleSidebar) => {
                    // Ctrl+B: toggle the left panel open/closed.
                    self.sidebar.open = !self.sidebar.open;
                    if self.sidebar.open
                        && self.left_panel == Mode::History
                        && self.native_history.source.is_none()
                    {
                        self.refresh_local_catalog();
                    }
                }
                Some(crate::keymap::Action::ToggleRightPanel) => {
                    // Ctrl+P: toggle the right panel open/closed.
                    //
                    // `/agents` mode routes to the MAIN-AGENT mirror
                    // instead: the panel has NO auto-open trigger here and
                    // shows only when the main agent's mirror window was
                    // explicitly opened. First press opens the mirror (and
                    // the panel with it); a second press closes it AND the
                    // panel, restoring the normal-mode panel state verbatim
                    // (`user_hidden` is never flipped in agent mode, so a
                    // later leave of the mode shows the panel exactly as
                    // normal mode left it).
                    if self.agents_split.is_some() {
                        if self.main_mirror_open() {
                            self.close_main_mirror();
                        } else {
                            self.open_main_mirror();
                        }
                    } else {
                        self.state.right_panel.toggle_hidden();
                        if self.state.right_panel.user_hidden {
                            // A hidden panel cannot hold keyboard focus.
                            self.state.right_panel.panel_focus = None;
                        }
                    }
                }
                Some(crate::keymap::Action::ToggleUsage) => {
                    // Ctrl+U: always open the left panel showing the dashboard.
                    self.show_dashboard();
                }
                Some(crate::keymap::Action::ShowSessionHistory) => {
                    // Ctrl+S: always open the left panel showing session history.
                    self.show_session_history();
                }
                Some(crate::keymap::Action::ShowFileExplorer) => {
                    // Ctrl+F: always open the left panel showing the file
                    // explorer rooted at the working directory.
                    self.show_file_explorer();
                }
                Some(crate::keymap::Action::ToggleHelp) => {
                    if self.dialog.visible()
                        && matches!(self.dialog.current(), Some(d) if matches!(d.dialog_type, DialogType::Shortcuts { .. }))
                    {
                        self.dialog.clear();
                    } else {
                        self.dialog.show(DialogType::Shortcuts {
                            scroll: 0,
                            selection: None,
                            sel_width: 0,
                        });
                    }
                }
                Some(crate::keymap::Action::SendMessage | crate::keymap::Action::Confirm) => {
                    if let Some(dialog) = self.dialog.current()
                        && matches!(dialog.dialog_type, DialogType::Confirm { .. })
                    {
                        if let ConfirmAction::NativeSnapshotRestore { message_id } =
                            dialog.confirm_action.clone()
                        {
                            self.resolve_native_snapshot_confirm(&message_id, dialog.selected == 0);
                            return Ok(false);
                        }
                        // First-run consent: keep this legacy Confirm path
                        // from routing "Yes" into the quit/delete fallback.
                        if dialog.confirm_action == ConfirmAction::TelemetryConsent {
                            let allowed = dialog.selected == 0;
                            self.resolve_telemetry_consent(allowed);
                            return Ok(false);
                        }
                        if dialog.selected == 0 {
                            match self.pending_delete.take() {
                                Some(PendingSessionDelete::One(session_id)) => {
                                    self.delete_session(&session_id);
                                    self.dialog.pop();
                                }
                                Some(PendingSessionDelete::AllOfCwd(ids)) => {
                                    self.delete_catalog_sessions(ids);
                                    self.dialog.pop();
                                }
                                Some(PendingSessionDelete::File(path)) => {
                                    self.delete_explorer_path(&path);
                                    self.dialog.pop();
                                }
                                None if self.handle_rag_confirm_delete() => {
                                    // handled
                                }
                                None => {
                                    self.should_quit = true;
                                }
                            }
                        } else {
                            self.pending_delete = None;
                            self.clear_rag_pending_state();
                            self.dialog.pop();
                        }
                        return Ok(false);
                    }
                    self.prompt_view.note_activity();
                    // A built-in slash command submitted without the slash
                    // menu claiming the Enter (dismissed, or carrying a
                    // trailing argument tail) is still an app command. It
                    // must never fall through as prose to an external
                    // harness that does not advertise it.
                    if let Some(name) = self.typed_slash_name() {
                        let lower = name.to_ascii_lowercase();
                        if let Some(command) = morpheus::commands::Command::from_name(&lower) {
                            self.run_slash_command(&command.into());
                            return Ok(false);
                        }
                        if morpheus::skill_command::name_from_command(name).is_some() {
                            self.run_slash_command(&crate::ui::slash_menu::SlashCommand {
                                name: name.to_string(),
                                desc: String::new(),
                            });
                            return Ok(false);
                        }
                    }
                    if let Some(command) = self.typed_external_slash() {
                        self.run_slash_command(&command);
                        return Ok(false);
                    }
                    // The /agents split intercepts the shared prompt: the
                    // FOCUSED pane receives the message as its own turn -
                    // EVEN WHILE the main agent is working (issue 3:
                    // delegating to an idle pane mid-run must work; the
                    // main loop keeps streaming untouched). When NO pane
                    // holds the focus (`Alt+0`, the MAIN agent), the
                    // Working branch below keeps its queue-choice dialog -
                    // the message targets the main loop, which is exactly
                    // what the queue serves.
                    if let Some(message) = self.remote_station_message() {
                        use crate::ui::toast::{ToastOptions, ToastVariant};
                        self.toast_state.show(ToastOptions {
                            title: Some("Station".into()),
                            message,
                            variant: ToastVariant::Warning,
                            duration_ms: 5000,
                        });
                        return Ok(false);
                    }
                    let split_pane_focused = self
                        .agents_split
                        .as_ref()
                        .and_then(|split| split.focused)
                        .is_some()
                        // A mid-paste-burst Enter is a STREAMED line break,
                        // not a submission (the coalescer replays the whole
                        // run with its real line breaks at burst end):
                        // dispatching here would start the pane's turn on
                        // the partial text and strand the rest of the paste
                        // in the prompt for a second, unintended send. The
                        // keystroke falls through to the queue branch (the
                        // pre-issue-3 behavior for every Working Enter).
                        && !self.paste_burst_pending_flush_deadline();
                    if split_pane_focused {
                        // The focused pane is BUSY (its own turn, a
                        // compaction, or a replay still arriving): the
                        // message queues for THAT pane through the same
                        // two-queue dialog the main agent gets, instead of
                        // being refused. The dialog reads the prompt and
                        // only a confirm consumes it.
                        if let Some((pane_id, live_loop)) = self.focused_busy_pane() {
                            let preview = self.prompt_view.input.clone();
                            if preview.trim().is_empty() {
                                return Ok(false);
                            }
                            self.queue_choice_dialog
                                .open_for_pane(preview, pane_id, live_loop);
                            return Ok(false);
                        }
                        // Capture the draft's images BEFORE `send_message`
                        // clears them: they ride the focused pane's turn, not
                        // the main loop's. The old `Vec::new()` here silently
                        // dropped every attachment submitted from a pane.
                        let attached = self.prompt_view.take_images();
                        let pane_images = png_attachment_bytes(attached);
                        let msg = self.prompt_view.send_message();
                        if msg.trim().is_empty() && pane_images.is_empty() {
                            return Ok(false);
                        }
                        self.dispatch_to_agents_split(msg, pane_images);
                        return Ok(false);
                    }
                    // The loop is still `Working`, but it is parked on
                    // `/agents` pane reports - its pre-Done wait, or an
                    // `agents_call` tool call that paused for the answer - so
                    // it is idle as far as the user is concerned. A message
                    // sent now is meant for the agent, so it skips the queue
                    // dialog.
                    //
                    // It enters the "next request" queue rather than starting
                    // a loop: a loop IS running, and `start_agent_loop` would
                    // begin a second one. From there the ordinary pump hands
                    // it to the shared `queued_input`, and the harness's wait
                    // wakes on it instead of sleeping out the reports - the
                    // message reaches the agent within one poll, which is
                    // what "the agent is idle, send it now" has to mean.
                    //
                    // The async `awaiting_pane_reports` event can lag the
                    // harness by an event-loop iteration; the live registry
                    // predicate closes that window (see
                    // `main_awaiting_pane_reports`).
                    if self.state.status == crate::types::SessionStatus::Working
                        && self.main_awaiting_pane_reports()
                    {
                        let msg = self.prompt_view.send_message();
                        if msg.trim().is_empty() {
                            return Ok(false);
                        }
                        self.enqueue_pending_message(QueueTarget::NextRequest, msg);
                        return Ok(false);
                    }
                    if self.state.status == crate::types::SessionStatus::Working {
                        // The agent loop is running: ask which queue the
                        // message should join instead of sending it now.
                        let preview = self.prompt_view.input.clone();
                        if preview.trim().is_empty() {
                            return Ok(false);
                        }
                        self.queue_choice_dialog.open(preview);
                        return Ok(false);
                    }

                    // A focused /agents pane that is still working (the
                    // shared prompt keeps serving it while the MAIN loop
                    // idles) QUEUES the message rather than refusing it -
                    // the same dialog the Working branch above shows. An
                    // outstanding edited-queue re-submit wins: it belongs
                    // to its own slot, not to the pane.
                    if self.edit_requeue_hint.is_none()
                        && let Some((pane_id, live_loop)) = self.focused_busy_pane()
                    {
                        let preview = self.prompt_view.input.clone();
                        if preview.trim().is_empty() {
                            return Ok(false);
                        }
                        self.queue_choice_dialog
                            .open_for_pane(preview, pane_id, live_loop);
                        return Ok(false);
                    }

                    if self.native_history.restore_pending() {
                        use crate::ui::toast::{ToastOptions, ToastVariant};
                        self.toast_state.show(ToastOptions {
                            title: Some("Restore snapshot".into()),
                            message: "Wait for the snapshot restore to finish.".into(),
                            variant: ToastVariant::Warning,
                            duration_ms: 4000,
                        });
                        return Ok(false);
                    }
                    // Capture any images attached to the draft BEFORE send_message
                    // clears them, so they ride along with this turn.
                    let attached = self.prompt_view.take_images();
                    // The pane turn needs the encoded bytes: an ACP agent gets
                    // them as image content blocks, a morpheus pane as the
                    // harness's user images.
                    let pane_images: Vec<Vec<u8>> =
                        attached.iter().map(|img| img.bytes.clone()).collect();
                    let sources: Vec<String> =
                        attached.iter().map(|img| img.source.clone()).collect();
                    let image_blocks: Vec<aiface::connector::ImageBlock> =
                        png_attachment_bytes(attached)
                            .iter()
                            .map(|png| aiface::connector::ImageBlock::png(png))
                            .collect();
                    self.pending_user_images = image_blocks.clone();
                    self.last_image_sources = sources;
                    self.turn_had_images = !image_blocks.is_empty();
                    self.image_retry_done = false;
                    let msg = self.prompt_view.send_message();
                    self.last_submitted_msg = msg.clone();
                    if msg.trim().is_empty() && self.pending_user_images.is_empty() {
                        self.pending_user_images.clear();
                        return Ok(false);
                    }
                    // No pane focused: the MAIN agent itself (the
                    // normal-mode loop as manager).
                    if self.agents_split.is_some() {
                        self.dispatch_to_agents_split(msg, pane_images);
                        return Ok(false);
                    }
                    // An edited queued message outstanding? It goes back to
                    // its queue slot (never a direct provider input) and the
                    // queue chain resumes FIFO. Otherwise: normal send.
                    self.submit_prompt_message(msg);
                }
                Some(crate::keymap::Action::Interrupt) => {
                    // PRIORITY RULE: a modal box owns ESC first - dismiss
                    // it and leave the agent loop running. Only with no
                    // box open does ESC interrupt the loop (the top gate
                    // already flagged the stop signal in that case; the
                    // question / permission dialogs keep their semantic
                    // REJECT semantics - an answer is sent to the model).
                    if self.queue_choice_dialog.visible {
                        self.queue_choice_dialog.hide();
                        self.prompt_view.focus();
                        return Ok(false);
                    } else if self.question_dialog.visible {
                        self.dismiss_question_dialog(false);
                        return Ok(false);
                    } else if self.free_gateway_dialog.visible {
                        // Esc yields the box in EVERY phase - offer AND
                        // mid-sign-in. The device flow keeps polling in the
                        // background and ends itself (Authorized/Failed hide
                        // + toast); dismissing here only gives the screen
                        // back (the code was already shown and is
                        // drag-copyable before Esc).
                        self.free_gateway_dialog.hide();
                        self.restore_pending_gateway_message();
                        return Ok(false);
                    } else if self.dialog.visible() {
                        self.pending_delete = None;
                        self.clear_rag_pending_state();
                        self.dialog.pop();
                        return Ok(false);
                    } else if self
                        .agents_split
                        .as_mut()
                        .is_some_and(AgentsSplitState::restore_maximized)
                    {
                        // /agents split, EXPANDED: the first Esc only
                        // restores the grid (the pane falls back into the
                        // split with its turn still running) - the park is
                        // the NEXT Esc's job. (`restore_maximized`, not the
                        // toggle: with the grid already up an Esc must fall
                        // through to the park, never re-expand.)
                        return Ok(false);
                    } else if self.agents_split.is_some() {
                        // /agents split ESC semantics (issue 3): Esc ONLY
                        // PARKS the split - leave the mode with every turn
                        // still running (a pane's stream and the MAIN loop
                        // alike). Interrupting a turn is the focused pane's
                        // own affordance, never this key's side effect; the
                        // main loop keeps streaming behind the park and is
                        // interrupted from the normal view exactly as
                        // before.
                        self.park_agents_split();
                        return Ok(false);
                    } else if matches!(self.mode(), AppMode::Session)
                        && self.state.status == crate::types::SessionStatus::Working
                        && !self.primary_turn_is_offscreen()
                    {
                        // ONLY `Working` - same contract as the Cancel arm
                        // below: `Retry` is a terminal state (the harness
                        // thread already exited), never a winding-down loop.
                        // Only on the Session screen: overlay routers must
                        // never stop the pane loop on Esc.
                        self.stop_signal.store(true, Ordering::Relaxed);
                    }
                }
                Some(crate::keymap::Action::Cancel) => {
                    // PRIORITY RULE (same as Interrupt above): a modal box
                    // owns ESC first - dismiss it and leave the agent loop
                    // running. Clearing the queues is only the
                    // no-box-open cancel of a running loop. Each dismissal
                    // RETURNS: the box was the Esc's target, so the key
                    // must never continue into the no-box paths below
                    // (which include the session-quit confirm).
                    if self.queue_choice_dialog.visible {
                        self.queue_choice_dialog.hide();
                        self.prompt_view.focus();
                        return Ok(false);
                    } else if self.question_dialog.visible {
                        self.dismiss_question_dialog(false);
                        return Ok(false);
                    } else if self.free_gateway_dialog.visible {
                        // Esc yields the box in EVERY phase - offer AND
                        // mid-sign-in. The device flow keeps polling in the
                        // background and ends itself (Authorized/Failed hide
                        // + toast); dismissing here only gives the screen
                        // back (the code was already shown and is
                        // drag-copyable before Esc).
                        self.free_gateway_dialog.hide();
                        self.restore_pending_gateway_message();
                        return Ok(false);
                    } else if self.dialog.visible() {
                        self.pending_delete = None;
                        self.clear_rag_pending_state();
                        self.dialog.pop();
                        return Ok(false);
                    } else if self.agents_split.is_some() {
                        // Same park contract as the Interrupt ESC above
                        // (issue 3): Esc ONLY leaves the mode - every turn
                        // (panes AND the main loop) keeps running behind
                        // the park; nothing is stopped here, nothing is
                        // destroyed. With a pane EXPANDED, the first Esc
                        // only restores the grid (see the Interrupt arm) -
                        // the park is the next Esc.
                        if self
                            .agents_split
                            .as_mut()
                            .is_some_and(AgentsSplitState::restore_maximized)
                        {
                            return Ok(false);
                        }
                        self.park_agents_split();
                        return Ok(false);
                    } else if matches!(self.mode(), AppMode::Session)
                        && self.state.status == crate::types::SessionStatus::Working
                        && !self.primary_turn_is_offscreen()
                    {
                        // ONLY `Working`: a live loop owns Esc here.
                        // `SessionStatus::Retry` is deliberately excluded -
                        // it is TERMINAL (the `HarnessEvent::Error` handler
                        // already ran `handle_loop_end` and the harness
                        // thread has exited; see `deletion_stops_running_loop`
                        // in `routes/session/delete.rs` for the documented
                        // contract). Stopping a dead loop is meaningless, and
                        // the Error path intentionally leaves the pending
                        // queues PARKED for the user to decide - wiping them
                        // here would silently destroy queued follow-ups.
                        self.stop_signal.store(true, Ordering::Relaxed);
                        // Clear pending queues: the user explicitly
                        // cancelled, so queued follow-ups should not
                        // auto-start a new loop - and nothing still parked in
                        // the SHARED queue may reach the dying loop either.
                        if let Some(id) = self.state.current_session_id.clone()
                            && let Some(queues) = self.state.pending_queues.get_mut(&id)
                        {
                            queues.clear();
                        }
                        self.queued_input.clear();
                        self.next_request_in_flight = false;
                        self.edit_requeue_hint = None;
                        self.edit_hold_queue = None;
                        self.hovered_queue_row = None;
                        return Ok(false);
                    }
                    if matches!(self.mode(), AppMode::Session) {
                        // Esc suggests quitting the app. This is the
                        // LOWEST-priority Esc job by STRUCTURE, not by a
                        // status gate: every claimant above (modal boxes,
                        // panel folds, split park, and the `Working`
                        // loop-stop branch) already returned, so this branch
                        // runs only when nothing else claims Esc. Do NOT gate
                        // it on `SessionStatus::Idle`: `Retry` is a TERMINAL
                        // state (the harness thread already exited - see
                        // `deletion_stops_running_loop` in
                        // `routes/session/delete.rs`), it never transitions
                        // back to `Idle` on its own, and after an error this
                        // confirm is the only exit path - gating it there
                        // would strand the user.
                        self.pending_delete = None;
                        self.dialog.show(DialogType::Confirm {
                            message: if self.state.status == crate::types::SessionStatus::Working
                                && self.primary_turn_is_offscreen()
                            {
                                "A background session is running. Quit Morpheus?".into()
                            } else {
                                "Quit morpheus?".into()
                            },
                        });
                        if let Some(d) = self.dialog.current_mut() {
                            d.selected = 1;
                        }
                    } else if matches!(self.mode(), AppMode::AddProvider) {
                        self.show_add_provider = false;
                    } else if matches!(self.mode(), AppMode::Settings) {
                        self.show_settings = false;
                    } else if matches!(self.mode(), AppMode::Download) {
                        self.dismiss_download();
                    } else if self.is_rag_mode() {
                        self.handle_rag_cancel_action();
                    }
                }
                Some(crate::keymap::Action::ToggleConceal) => {
                    self.config.conceal = !self.config.conceal;
                }
                Some(crate::keymap::Action::ToggleThinking) => {
                    self.config.thinking_mode = !self.config.thinking_mode;
                }
                Some(crate::keymap::Action::ToggleDiagnostics) => {
                    self.config.diagnostics_mode = !self.config.diagnostics_mode;
                }
                Some(crate::keymap::Action::ToggleToolDetails) => {
                    // Context split for Ctrl+D: with an `/agents` pane
                    // focused (the prompt is blurred by the pane click) it
                    // HIDES that pane - the same contract Backspace used to
                    // carry, moved here so the prompt keeps its own editing
                    // keys without the risk of deleting a pane by accident.
                    // Everywhere else (the main chat, the prompt focused)
                    // it toggles tool details.
                    if self
                        .agents_split
                        .as_ref()
                        .is_some_and(|split| split.focused.is_some())
                        && !self.prompt_view.is_focused
                    {
                        self.hide_focused_agents_pane();
                        return Ok(false);
                    }
                    self.config.show_tool_details = !self.config.show_tool_details;
                }
                Some(crate::keymap::Action::ToggleGenericToolOutput) => {
                    self.config.show_generic_tool_output = !self.config.show_generic_tool_output;
                }
                Some(crate::keymap::Action::CycleReasoning) => {
                    if matches!(self.mode(), AppMode::Session) {
                        self.cycle_reasoning();
                        return Ok(false);
                    }
                }
                Some(crate::keymap::Action::ToggleMode) => self.cycle_harness_mode(),
                Some(crate::keymap::Action::ToggleVoiceInput) => {
                    if matches!(self.mode(), AppMode::Session) {
                        self.toggle_voice_input();
                        return Ok(false);
                    }
                }
                Some(crate::keymap::Action::HistoryUp) => {
                    self.prompt_view.note_activity();
                    let user_msgs = self.input_history();
                    self.prompt_view.history_up(&user_msgs);
                }
                Some(crate::keymap::Action::HistoryDown) => {
                    self.prompt_view.note_activity();
                    let user_msgs = self.input_history();
                    self.prompt_view.history_down(&user_msgs);
                }
                None => {
                    // Same ownership contract as the call site above: the
                    // menu claims its keys and declines the rest, which then
                    // fall through to the normal prompt handling.
                    if self.slash_menu.visible
                        && let Some(quit) = self.handle_slash_menu_key(key)?
                    {
                        return Ok(quit);
                    }

                    if matches!(self.mode(), AppMode::Session) {
                        match key.code {
                            KeyCode::Up => {
                                if self.prompt_view.is_focused {
                                    // History takes over ONLY at the head of
                                    // the prompt (cursor on the first visual
                                    // line): anywhere else the arrow moves the
                                    // cursor within the text - a draft recalled
                                    // via Ctrl+Up (which leaves `history_index`
                                    // set) stays fully editable with Up/Down.
                                    let text_w = self.prompt_view.input_text_width.get().max(1);
                                    if self.prompt_view.input.is_empty()
                                        || self.prompt_view.cursor_at_head(text_w)
                                    {
                                        let user_msgs = self.input_history();
                                        self.prompt_view.history_up(&user_msgs);
                                    } else {
                                        self.prompt_view.note_activity();
                                        self.prompt_view.cursor_up(text_w);
                                    }
                                } else if self.is_in_right_panel(self.last_mouse_x) {
                                    self.state.right_panel.scroll_up_at(self.last_mouse_y, 3);
                                } else if let Some(split) = self.agents_split.as_mut() {
                                    // /agents split: arrows scroll the FOCUSED
                                    // pane (the click-on-pane contract blurs
                                    // the prompt so these keys reach here).
                                    split.scroll_focused_by(-3);
                                } else {
                                    let vh = self.session_view.visible_height.max(1);
                                    let delta = -(vh as f64 / 5.0);
                                    self.session_view.scroll_by_raw(delta);
                                    self.session_view.reset_scroll_accumulator();
                                }
                            }
                            KeyCode::Down => {
                                if self.prompt_view.is_focused {
                                    // Mirror of the ArrowUp rule: history
                                    // continues ONLY from the tail of the
                                    // prompt (cursor on the last visual
                                    // line); inside the text the arrow
                                    // keeps moving the cursor.
                                    let text_w = self.prompt_view.input_text_width.get().max(1);
                                    if self.prompt_view.input.is_empty()
                                        || self.prompt_view.cursor_at_tail(text_w)
                                    {
                                        let user_msgs = self.input_history();
                                        self.prompt_view.history_down(&user_msgs);
                                    } else {
                                        self.prompt_view.note_activity();
                                        self.prompt_view.cursor_down(text_w);
                                    }
                                } else if self.is_in_right_panel(self.last_mouse_x) {
                                    self.state.right_panel.scroll_down_at(self.last_mouse_y, 3);
                                } else if let Some(split) = self.agents_split.as_mut() {
                                    // /agents split: arrows scroll the FOCUSED
                                    // pane (the click-on-pane contract blurs
                                    // the prompt so these keys reach here).
                                    split.scroll_focused_by(3);
                                } else {
                                    let vh = self.session_view.visible_height.max(1);
                                    let delta = vh as f64 / 5.0;
                                    self.session_view.scroll_by_raw(delta);
                                    self.session_view.reset_scroll_accumulator();
                                }
                            }
                            KeyCode::Left => {
                                if self.state.right_panel.panel_focus.is_some() {
                                    // Focused panel slot: bash toggles history
                                    // mode, an agent queue steps back one entry
                                    // (in the EXPANDED subagent view this walks
                                    // the displayed windows without folding
                                    // back to the list - see
                                    // `panel_left`'s list-mode handling).
                                    self.state.right_panel.panel_left();
                                } else if key.modifiers.contains(KeyModifiers::CONTROL) {
                                    self.prompt_view.cursor_word_left();
                                } else {
                                    self.prompt_view.note_activity();
                                    if self.prompt_view.cursor_pos > 0 {
                                        self.prompt_view.cursor_pos = self
                                            .prompt_view
                                            .input
                                            .floor_char_boundary(self.prompt_view.cursor_pos - 1);
                                    }
                                }
                            }
                            KeyCode::Right => {
                                if self.state.right_panel.panel_focus.is_some() {
                                    // Focused panel slot: bash returns to live,
                                    // an agent queue steps forward (live at
                                    // newest) - in the EXPANDED subagent view
                                    // this walks the displayed windows without
                                    // folding back to the list.
                                    self.state.right_panel.panel_right();
                                } else if key.modifiers.contains(KeyModifiers::CONTROL) {
                                    self.prompt_view.cursor_word_right();
                                } else {
                                    self.prompt_view.note_activity();
                                    let len = self.prompt_view.input.len();
                                    if self.prompt_view.cursor_pos < len {
                                        let c = self.prompt_view.input
                                            [self.prompt_view.cursor_pos..]
                                            .chars()
                                            .next()
                                            .unwrap();
                                        self.prompt_view.cursor_pos += c.len_utf8();
                                    }
                                }
                            }
                            KeyCode::Home => {
                                // Split mode, prompt blurred (a pane click
                                // blurred it): Home scrolls the FOCUSED pane
                                // to its oldest content instead of moving an
                                // invisible prompt cursor.
                                if self.agents_split.is_some() && !self.prompt_view.is_focused {
                                    if let Some(split) = self.agents_split.as_mut() {
                                        split.scroll_focused_to_top();
                                    }
                                } else {
                                    self.prompt_view.note_activity();
                                    self.prompt_view.cursor_pos = 0;
                                }
                            }
                            KeyCode::End => {
                                // Same split contract: End jumps the focused
                                // pane back to its newest content.
                                if self.agents_split.is_some() && !self.prompt_view.is_focused {
                                    if let Some(split) = self.agents_split.as_mut() {
                                        split.scroll_focused_to_bottom();
                                    }
                                } else {
                                    self.prompt_view.note_activity();
                                    self.prompt_view.cursor_pos = self.prompt_view.input.len();
                                }
                            }
                            KeyCode::Delete => {
                                self.prompt_view.delete();
                            }
                            KeyCode::PageUp => {
                                if self.is_in_right_panel(self.last_mouse_x) {
                                    let vh = self.state.right_panel.visible_height.max(1);
                                    self.state
                                        .right_panel
                                        .scroll_up_at(self.last_mouse_y, vh / 2);
                                } else if let Some(split) = self.agents_split.as_mut() {
                                    // /agents split: half the focused pane's
                                    // body per page step (the pane IS the
                                    // viewport here).
                                    let vh = split
                                        .focused_pane()
                                        .map_or(1, |p| p.body_height.max(1) as u32)
                                        as i32;
                                    split.scroll_focused_by(-vh / 2);
                                } else {
                                    let vh = self.session_view.visible_height.max(1);
                                    let delta = -(vh as f64 / 2.0);
                                    self.session_view.scroll_by_raw(delta);
                                    self.session_view.reset_scroll_accumulator();
                                }
                            }
                            KeyCode::PageDown => {
                                if self.is_in_right_panel(self.last_mouse_x) {
                                    let vh = self.state.right_panel.visible_height.max(1);
                                    self.state
                                        .right_panel
                                        .scroll_down_at(self.last_mouse_y, vh / 2);
                                } else if let Some(split) = self.agents_split.as_mut() {
                                    // /agents split: half the focused pane's
                                    // body per page step (the pane IS the
                                    // viewport here).
                                    let vh = split
                                        .focused_pane()
                                        .map_or(1, |p| p.body_height.max(1) as u32)
                                        as i32;
                                    split.scroll_focused_by(vh / 2);
                                } else {
                                    let vh = self.session_view.visible_height.max(1);
                                    let delta = vh as f64 / 2.0;
                                    self.session_view.scroll_by_raw(delta);
                                    self.session_view.reset_scroll_accumulator();
                                }
                            }
                            KeyCode::Backspace => {
                                // Ctrl+Backspace = delete word before cursor
                                if key.modifiers.contains(KeyModifiers::CONTROL) {
                                    self.prompt_view.delete_word_before_cursor();
                                } else {
                                    self.prompt_view.backspace();
                                }
                            }
                            // Shift+B / Shift+N cycle agent queues while the
                            // right panel owns the keyboard - their SHIFT
                            // modifier survives every terminal encoding
                            // (crossterm derives it from the uppercase
                            // letter). Without panel
                            // focus the guards fail and the letters fall
                            // through to normal typing below.
                            KeyCode::Char('B')
                                if key.modifiers.contains(KeyModifiers::SHIFT)
                                    && self.state.right_panel.panel_focus.is_some() =>
                            {
                                self.state.right_panel.cycle_agent_queue(-1);
                            }
                            KeyCode::Char('N')
                                if key.modifiers.contains(KeyModifiers::SHIFT)
                                    && self.state.right_panel.panel_focus.is_some() =>
                            {
                                self.state.right_panel.cycle_agent_queue(1);
                            }
                            KeyCode::Char(ch) => {
                                self.prompt_view.note_activity();

                                // Ctrl+Alt+L: fold an expanded subagent back
                                // into the subagent list. Raw-matched here
                                // (NOT via the keymap) so an AltGr CHARACTER
                                // keeps flowing into the typing path below:
                                // on Windows consoles AltGr arrives encoded
                                // exactly as Char+CTRL|ALT, and during a
                                // paste burst (text within BURST_WINDOW) this
                                // chord IS that character, never the
                                // shortcut - a human cannot hit a chord
                                // within 80 ms of typing text.
                                if ch == 'l'
                                    && key.modifiers == (KeyModifiers::CONTROL | KeyModifiers::ALT)
                                    && !self.paste_burst_text_recent()
                                {
                                    // Only fold when an EXPANDED view exists:
                                    // with the list already showing (or zero
                                    // subagents) the chord must not latch
                                    // `subagent_list_mode = Some(true)` - that
                                    // would force the FIRST future subagent
                                    // into a one-row list instead of the
                                    // documented expanded window. The chord is
                                    // still consumed: like every other
                                    // Ctrl-chord here, typing `l` underneath
                                    // would be the worse surprise.
                                    if self.state.right_panel.subagent_list_mode == Some(false) {
                                        self.state.right_panel.subagent_list_open();
                                    }
                                    return Ok(false);
                                }

                                // Ctrl+J is the universal newline (^J = \n) - works in every terminal
                                if ch == 'j' && key.modifiers.contains(KeyModifiers::CONTROL) {
                                    self.prompt_view.insert_newline();
                                    return Ok(false);
                                }

                                // Ctrl+W = delete word before cursor (universal terminal shortcut)
                                if ch == 'w' && key.modifiers.contains(KeyModifiers::CONTROL) {
                                    self.prompt_view.delete_word_before_cursor();
                                    return Ok(false);
                                }

                                // Ctrl+Z / Ctrl+Y: prompt edit-history undo /
                                // redo. Raw mode means the terminal never maps
                                // ^Z to SIGTSTP - the key always reaches this
                                // handler, so the universal convention works
                                // with NO Shift fallback needed. A Ctrl+Z right
                                // after a prompt correction restores the
                                // ORIGINAL pre-correction draft (the correction
                                // is one atomic history step); the toast
                                // reports that transition, Ctrl+Y reapplies.
                                if key.modifiers.contains(KeyModifiers::CONTROL) {
                                    if ch == 'z' {
                                        // /agents split, prompt blurred, a
                                        // pane hidden: Ctrl+Z restores the
                                        // MOST RECENTLY hidden pane (LIFO).
                                        // An auto-closed split (its last
                                        // pane was hidden) has no live
                                        // state - the restore RE-OPENS it,
                                        // so no live split is required,
                                        // only no parked one (a parked
                                        // split owns the set; the old
                                        // early-return applies there). The
                                        // prompt keeps its edit-history
                                        // undo whenever it holds the focus.
                                        if !self.prompt_view.is_focused
                                            && self.parked_agents_split.is_none()
                                            && self.state.current_session().is_some_and(|session| {
                                                !session.agents_hidden.is_empty()
                                            })
                                        {
                                            self.restore_last_hidden_agents_pane();
                                        } else {
                                            self.prompt_undo();
                                        }
                                        return Ok(false);
                                    }
                                    if ch == 'y' {
                                        // Ctrl+Y already means "redo prompt
                                        // edit". Redo keeps precedence while
                                        // it has something to restore; at the
                                        // end of the edit history the same
                                        // key replays the tail's audio.
                                        if self.prompt_view.can_redo() {
                                            self.prompt_redo();
                                        } else if !self.speak_agents_pane_tail()
                                            && self.speech.is_visible()
                                        {
                                            self.speak_tail();
                                        }
                                        return Ok(false);
                                    }
                                }

                                // Vim-style scroll: j/k scroll the chat view only when
                                // the prompt is NOT focused. When focused, all characters
                                // type normally so the user can start messages with j/k.
                                // /agents split: the FOCUSED pane is the viewport -
                                // the same whole-row cadence the wheel uses.
                                if (ch == 'j' || ch == 'k') && !self.prompt_view.is_focused {
                                    if let Some(split) = self.agents_split.as_mut() {
                                        split.scroll_focused_by(if ch == 'j' { 3 } else { -3 });
                                        return Ok(false);
                                    }
                                    let vh = self.session_view.visible_height.max(1);
                                    let delta = if ch == 'j' {
                                        vh as f64 / 5.0
                                    } else {
                                        -(vh as f64 / 5.0)
                                    };
                                    self.session_view.scroll_by_raw(delta);
                                    self.session_view.reset_scroll_accumulator();
                                    return Ok(false);
                                }

                                // Split mode: a pane click blurs the prompt, so
                                // the FIRST printable key re-focuses it before
                                // typing - the cursor becomes visible again
                                // and Esc acts on the prompt draft instead of
                                // silently closing the split behind an
                                // invisible edit. j/k above keeps its
                                // vim-scroll contract while blurred (it
                                // returns before reaching this point).
                                if self.agents_split.is_some() && !self.prompt_view.is_focused {
                                    self.prompt_view.focus();
                                }

                                // Insert character normally - recorded into
                                // the edit history (one Ctrl+Z undoes the
                                // coalesced burst; len_utf8() keeps the cursor
                                // on a valid UTF-8 boundary for multi-byte
                                // chars, e.g. á, é, emoji).
                                self.prompt_view.type_char(ch);

                                // Typing modifies input, exit history browsing
                                self.prompt_view.reset_history_index();

                                // Check if "/" menu should open
                                self.slash_menu_refresh();
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        Ok(false)
    }

    /// Sovereign pane-hotkey dispatch for the `/agents` split (see the
    /// gate above `process_key_event`'s modal chain). Consumes the key when
    /// the split exists and the press is a digit hotkey in one of two
    /// shapes: `Alt+0` unfocuses every pane (the MAIN agent takes the
    /// shared prompt) and `Alt+1..Alt+9` focus the numbered pane (1-based,
    /// picker order) - Alt is the RELIABLE form because ESC+digit survives
    /// every terminal encoding, while Ctrl+digits have no legacy byte
    /// encoding (Ctrl+0/1/2/3/8/9 turn into other keys before crossterm
    /// sees a digit); or a plain `0..9` while the draft is empty (the
    /// /agents picker hid the keyboard, so digit typing had nowhere to
    /// live - the pane jump restores the number keys' meaning there).
    /// Pane switching is the ONLY action: the split mode never changes,
    /// the prompt draft never changes, running turns keep running.
    fn focus_pane_hotkey(&mut self, key: &KeyEvent) -> bool {
        let KeyCode::Char(ch) = key.code else {
            return false;
        };
        if !ch.is_ascii_digit() || self.agents_split.is_none() {
            return false;
        }
        // Two accepted shapes: a bare ALT+digit (any extra modifier -
        // CONTROL for AltGr, SHIFT/SUPER from shift-reporting terminals -
        // disqualifies it, so only a bare Alt+digit jumps), or the raw
        // unmodified digit
        // while the prompt holds nothing AND no modal box is open. The
        // plain fallback YIELDS to the /agents picker: with it open the
        // digits are that dialog's count input / filter, so pane jumping
        // stays on the Alt shape there. Every other MODAL that accepts
        // plain text (model filter, rename, router number input, …)
        // yields the same way - their digits are real input, not dead
        // keys, so the fallback must never swallow them. The slash menu
        // is NOT a text modal (it lists commands), so the fallback still
        // fires with it open.
        let alt = key.modifiers == KeyModifiers::ALT;
        let no_text_modal = !self.dialog.visible()
            && !self.question_dialog.visible
            && !self.permission_dialog.visible
            && !self.queue_choice_dialog.visible
            && !self.free_gateway_dialog.visible;
        let plain_fallback = key.modifiers == KeyModifiers::NONE
            && !self.agents_picker.visible
            && no_text_modal
            && self.prompt_view.input.trim().is_empty();
        if !alt && !plain_fallback {
            return false;
        }
        // Out-of-range digits consume without moving - the split may not
        // own pane 7 today; something else might tomorrow.
        if ch.is_ascii_digit() && self.agents_split.is_some() {
            // The focus IS the slash-menu source switch: the focused pane's
            // own command list takes over (fetching its snapshot on first
            // focus), unfocusing (`0`) restores the morpheus set. The snapshot
            // probe only seeds when a pane actually took the focus.
            let focused = self
                .agents_split
                .as_mut()
                .and_then(|split| split.focus_hotkey(ch));
            if let Some(index) = focused {
                super::agents_dispatch::ensure_pane_snapshot(self, index);
            }
            super::agents_dispatch::sync_slash_source(self);
        }
        true
    }

    /// Insert a newline at the prompt cursor (Shift/Ctrl/Alt+Enter, and the
    /// paste-burst Enter suppression route through here so both paths keep
    /// identical cursor/activity semantics).
    fn insert_newline_in_prompt(&mut self) {
        self.prompt_view.note_activity();
        self.prompt_view.insert_newline();
    }

    /// Ctrl+C on the chat prompt: wipe the whole draft. Mirrors `prompt_undo`
    /// bookkeeping - activity note plus slash-menu re-sync - because the draft
    /// text changed under the menu.
    fn prompt_clear(&mut self) {
        self.prompt_view.clear_all();
        self.prompt_view.note_activity();
        self.slash_menu_refresh();
    }

    /// Ctrl+Z on the chat prompt: step back one edit-history step (last
    /// typing/deletion burst, paste, programmatic load, or a WHOLE prompt
    /// correction back to the original draft). The slash menu re-syncs
    /// because the draft text just changed under it.
    fn prompt_undo(&mut self) {
        let outcome = self.prompt_view.undo();
        if outcome != UndoOutcome::Noop {
            self.prompt_view.note_activity();
        }
        if outcome == UndoOutcome::OriginalBeforeCorrection {
            self.toast_state.show(crate::ui::toast::ToastOptions {
                title: Some("Prompt correction".into()),
                message: "Original prompt restored - Ctrl+Y reapplies the correction.".into(),
                variant: crate::ui::toast::ToastVariant::Info,
                duration_ms: 3000,
            });
        }
        self.slash_menu_refresh();
    }

    /// Ctrl+Y on the chat prompt: reapply the most recently undone edit -
    /// including the corrector's rewrite, reported with a toast.
    fn prompt_redo(&mut self) {
        let outcome = self.prompt_view.redo();
        if outcome != RedoOutcome::Noop {
            self.prompt_view.note_activity();
        }
        if outcome == RedoOutcome::Correction {
            self.toast_state.show(crate::ui::toast::ToastOptions {
                title: Some("Prompt correction".into()),
                message: "Correction reapplied.".into(),
                variant: crate::ui::toast::ToastVariant::Info,
                duration_ms: 3000,
            });
        }
        self.slash_menu_refresh();
    }

    /// Paste the system clipboard into the chat prompt. Images are tried
    /// first, then text.
    ///
    /// IMAGE: when the clipboard holds pixels (an image copied from a
    /// screenshot tool, browser or file manager), attach them to the draft as
    /// a PNG preview. Such clipboards usually carry no useful path for the
    /// text-only `try_load_image` route, so the pixels are read directly with
    /// `selection::clipboard_image`.
    ///
    /// TEXT: route through the normal paste path
    /// (`PromptView::handle_paste`), a mini-port of opencode's Windows fix
    /// (anomalyco/opencode#13871). Windows terminals do not reliably emit a
    /// bracketed paste for Ctrl+V, so the handler reads the clipboard itself
    /// and sends the text through the same pipeline as a terminal paste: line
    /// endings are normalized and long pastes are compressed into
    /// `[Pasted ~N lines]`.
    ///
    /// No-op (not an error) when the clipboard has neither an image nor text:
    /// the caller consumes the key either way, so an empty clipboard never
    /// leaks a stray `v` into the prompt. Whitespace-only clipboards are
    /// dropped by the same guard; a lone `\n` pasted verbatim looks identical
    /// to nothing but would leave the "is the prompt dirty" heuristics set.
    ///
    /// NOTE: `selection::clipboard_text`/`clipboard_image` are synchronous IPC
    /// round-trips on Linux (X11/Wayland), and a hung clipboard owner can stall
    /// the UI thread. Accepted for now because Windows, the motivating
    /// platform, uses a fast local API, but a worker-thread read with a timeout
    /// is the hardening path if that ever bites.
    fn paste_clipboard_into_prompt(&mut self) {
        if let Some(bytes) = selection::clipboard_image() {
            self.prompt_view.note_activity();
            if self.prompt_view.wallpaper_command_pending() {
                // Composing `/wallpaper`: the clipboard image is the
                // command's argument. It becomes the wallpaper right away
                // and the draft is consumed with it, so a following Enter
                // can never reset the art or send the image to the agent.
                self.set_wallpaper_from_image(&bytes, "clipboard.png");
                self.prompt_view.clear_all();
                self.slash_menu.visible = false;
                return;
            }
            // A copied image has no on-disk location, so the source stays
            // empty and the provider-rejection retry has no bogus path to
            // echo back.
            self.prompt_view
                .add_image(bytes, "clipboard.png".to_string(), String::new());
            self.slash_menu_refresh();
            return;
        }
        let Some(text) = selection::clipboard_text() else {
            return;
        };
        if text.trim().is_empty() {
            return;
        }
        self.prompt_view.note_activity();
        self.prompt_view.handle_paste(&text);
        self.slash_menu_refresh();
    }

    /// Key handling while the slash menu is visible: menu navigation,
    /// editing of the filtered command, and handoff back to the prompt.
    ///
    /// OWNERSHIP: this handler CLAIMS only the keys that are its own - the
    /// navigation/edit set the menu implements - and DECLINES everything
    /// else so the caller falls through to the normal prompt path:
    ///
    /// - owned: `Up`, `Down`, `Enter`, `Esc`, `Backspace` (plain and Ctrl),
    ///   plain `Char` (typing into the filter), and the four Ctrl combos the
    ///   menu genuinely implements (Ctrl+Z undo, Ctrl+Y redo, Ctrl+J
    ///   newline, Ctrl+W delete-word);
    /// - declined: every other key - cursor movement (`Left`/`Right`,
    ///   `Home`/`End`, Ctrl+Left/Right word movement), `Delete`,
    ///   `PageUp`/`PageDown`, `Tab`, and any Ctrl+`<letter>` the menu does
    ///   not implement.
    ///
    /// The distinction matters because the menu STAYS VISIBLE while the
    /// user types the arguments of an argument-taking command (`/worktree
    /// add feat` keeps it open, filtering on the name part). When this
    /// handler consumed every key it did not match, the prompt editor lost
    /// that whole key set for as long as the menu was up. Declining is the
    /// structural fix: the next prompt key somebody adds is reachable
    /// without touching this match.
    ///
    /// Runs BEFORE the mode-specific Char handler. Returns `Ok(None)` when
    /// the key is not the menu's (the caller continues), `Ok(Some(quit))`
    /// when it is - `quit` carries the same meaning as
    /// [`Self::process_key_event`]'s return value.
    fn handle_slash_menu_key(&mut self, key: KeyEvent) -> io::Result<Option<bool>> {
        match key.code {
            KeyCode::Up => {
                self.slash_menu.select_prev();
                Ok(Some(false))
            }
            KeyCode::Down => {
                self.slash_menu.select_next();
                Ok(Some(false))
            }
            KeyCode::Enter => {
                self.prompt_view.note_activity();
                let command = self.slash_menu.get_selected_command().cloned().or_else(|| {
                    if self.slash_menu.loading && self.external_primary_focused() {
                        self.typed_slash_name().map(|name| SlashCommand {
                            name: name.to_ascii_lowercase(),
                            desc: String::new(),
                        })
                    } else {
                        self.typed_external_slash()
                    }
                });
                if let Some(cmd) = command {
                    self.run_slash_command(&cmd);
                }
                Ok(Some(false))
            }
            KeyCode::Esc => {
                self.prompt_view.note_activity();
                // Draft context ends: the edit history is dropped
                // with it (nothing to undo back to).
                self.prompt_view.clear_draft();
                self.slash_menu.visible = false;
                if self.slash_menu.loading {
                    self.external_primary_pending_slash = None;
                    self.slash_menu.set_loading(false);
                }
                Ok(Some(false))
            }
            KeyCode::Backspace => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    self.prompt_view.delete_word_before_cursor();
                    self.slash_menu_refresh();
                } else {
                    self.prompt_view.note_activity();
                    if !self.prompt_view.input.is_empty() {
                        // Route through `backspace()` so a pasted
                        // virtual-text placeholder is still removed
                        // atomically instead of chipped char by char.
                        self.prompt_view.backspace();
                        self.slash_menu_refresh();
                    }
                }
                Ok(Some(false))
            }
            KeyCode::Char(ch) => {
                if key.modifiers.contains(KeyModifiers::CONTROL) {
                    // Only the combos the menu implements are claimed. The
                    // rest (Ctrl+B, Ctrl+A, Ctrl+P, …) belong to the prompt
                    // or the app: claiming them here silently ate them -
                    // the same ownership trap as the movement keys.
                    match ch {
                        'z' => self.prompt_undo(),
                        'y' => self.prompt_redo(),
                        'j' => self.prompt_view.insert_newline(),
                        'w' => self.prompt_view.delete_word_before_cursor(),
                        _ => return Ok(None),
                    }
                    return Ok(Some(false));
                }
                // Typing hands keyboard control back
                // from the right panel to the prompt.
                self.state.right_panel.panel_focus = None;
                self.prompt_view.note_activity();
                self.prompt_view.type_char(ch);
                let was_visible = self.slash_menu.visible;
                self.slash_menu_refresh();
                // If menu closed (e.g., user typed space), remove the leading "/"
                if was_visible
                    && !self.slash_menu.visible
                    && self.prompt_view.input.starts_with('/')
                {
                    self.prompt_view.strip_leading_slash();
                }
                Ok(Some(false))
            }
            // Not the menu's key: let the caller's normal handling have it.
            _ => Ok(None),
        }
    }

    pub(super) fn typed_slash_name(&self) -> Option<&str> {
        let input = self.prompt_view.input.trim();
        if input.contains(['\n', '\r']) {
            return None;
        }
        input
            .strip_prefix('/')?
            .split(char::is_whitespace)
            .next()
            .filter(|name| !name.is_empty())
    }

    pub(super) fn typed_external_slash(&self) -> Option<SlashCommand> {
        use morpheus::coordinator::agent_commands::{is_blocked, resolve_external};

        let name = self.typed_slash_name()?.to_ascii_lowercase();
        let known = if let Some(pane) = self
            .agents_split
            .as_ref()
            .and_then(|split| split.focused_pane())
        {
            if is_blocked(&pane.agent, &name) {
                return None;
            }
            resolve_external(
                &name,
                pane.config_options.as_deref().unwrap_or_default(),
                pane.commands.as_deref().unwrap_or_default(),
            )
            .is_some()
        } else {
            let agent = self.external_primary_agent()?;
            if is_blocked(agent, &name) {
                return None;
            }
            let metadata = self.external_primary_metadata()?;
            resolve_external(&name, &metadata.options, &metadata.commands).is_some()
        };
        known.then_some(SlashCommand {
            name,
            desc: String::new(),
        })
    }
}
