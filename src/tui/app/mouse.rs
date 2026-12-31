use std::io;
use std::time::{Duration, Instant};

use crossterm::event::{
    KeyCode, KeyModifiers, MouseButton as CrosstermMouseButton, MouseEvent as CrosstermMouseEvent,
    MouseEventKind,
};
use morpheus_tui::core::types::MouseEvent;
use morpheus_tui::core::types::{MouseButton, MouseEventType, MouseModifiers};
use ratatui::layout::Rect;

use super::{App, AppMode, MIN_PROMPT_RESERVE_ROWS, PendingSessionDelete};
use crate::component::prompt::ControlBandButton;
use crate::fallback;
use crate::left_panel::sessions::SessionsAction;
use crate::left_panel::{LEFT_PANEL_WIDTH, MIN_WIDTH_FOR_LEFT_PANEL, Mode};
use crate::routes::router::FocusTarget;
use crate::routes::session::queue_choice::QueueTarget;
use crate::ui::dialogs::{ConfirmAction, DialogAction, DialogType};
use crate::ui::toast::{ToastOptions, ToastVariant};
use crate::util::selection;

impl App {
    /// Handle a crossterm mouse event by converting it to a morpheus-tui `MouseEvent`
    /// and dispatching to the appropriate component based on current layout.
    #[allow(clippy::too_many_lines, clippy::unnecessary_wraps)]
    pub(super) fn handle_mouse_event(&mut self, evt: CrosstermMouseEvent) -> io::Result<bool> {
        let x = evt.column;
        let y = evt.row;
        self.last_mouse_x = x;
        self.last_mouse_y = y;
        self.prompt_eye_mouse_at = Some(Instant::now());

        let modifiers = MouseModifiers {
            shift: evt.modifiers.contains(KeyModifiers::SHIFT),
            alt: evt.modifiers.contains(KeyModifiers::ALT),
            ctrl: evt.modifiers.contains(KeyModifiers::CONTROL),
        };

        let (button, event_type) = match evt.kind {
            MouseEventKind::Down(btn) | MouseEventKind::Drag(btn) => {
                let b = match btn {
                    CrosstermMouseButton::Left => MouseButton::Left,
                    CrosstermMouseButton::Right => MouseButton::Right,
                    CrosstermMouseButton::Middle => MouseButton::Middle,
                };
                let t = match evt.kind {
                    MouseEventKind::Down(_) => MouseEventType::Down,
                    _ => MouseEventType::Drag,
                };
                (b, t)
            }
            MouseEventKind::Up(btn) => {
                let b = match btn {
                    CrosstermMouseButton::Left => MouseButton::Left,
                    CrosstermMouseButton::Right => MouseButton::Right,
                    CrosstermMouseButton::Middle => MouseButton::Middle,
                };
                (b, MouseEventType::Up)
            }
            MouseEventKind::Moved => (MouseButton::Left, MouseEventType::Move),
            MouseEventKind::ScrollDown => (MouseButton::Left, MouseEventType::ScrollDown),
            MouseEventKind::ScrollUp => (MouseButton::Left, MouseEventType::ScrollUp),
            MouseEventKind::ScrollLeft | MouseEventKind::ScrollRight => {
                return Ok(true);
            }
        };

        let mouse = MouseEvent::new(event_type, button, x, y, modifiers);

        if self.download_picker_visible() {
            self.handle_download_picker_mouse(&mouse);
            return Ok(true);
        }

        // ANY open dialog box owns the mouse before everything else: the
        // exit confirm (ctrl+c), question/permission/queue-choice boxes all
        // float above the session surface, and a click meant for one of them
        // must never fall through to the /agents picker or a split pane
        // behind it (that is how the exit box lost clicks to the panes).
        // Clicks only return to the background when no box is open.
        let dialog_box_open = self.dialog.visible()
            || self.question_dialog.visible
            || self.permission_dialog.visible
            || self.queue_choice_dialog.visible
            || self.free_gateway_dialog.visible;

        // The Shortcuts overlay supports drag-to-copy like the question and
        // gateway dialogs: press anchors on a shortcut row, drag extends (and
        // auto-scrolls at the list edges), release copies and clears. A plain
        // click clears the anchor and falls through to the dialog's click
        // scroll handling below.
        if self.is_shortcuts_dialog_visible() {
            let area = self.terminal_size();
            match (event_type, button) {
                (MouseEventType::Down, MouseButton::Left) => {
                    self.shortcuts_auto_scroll_dir = 0;
                    self.shortcuts_auto_scroll_accumulator = 0.0;
                    if self.dialog.shortcuts_begin_selection(x, y, area) {
                        return Ok(true);
                    }
                }
                (MouseEventType::Drag, MouseButton::Left) => {
                    if self.dialog.shortcuts_has_selection_anchor() {
                        self.dialog.shortcuts_extend_selection(x, y, area);
                        let dir = crate::ui::dialogs::shortcuts_auto_scroll_direction(area, y);
                        if dir != self.shortcuts_auto_scroll_dir {
                            self.shortcuts_auto_scroll_accumulator = 0.0;
                        }
                        self.shortcuts_auto_scroll_dir = dir;
                        return Ok(true);
                    }
                }
                (MouseEventType::Up, MouseButton::Left) => {
                    self.shortcuts_auto_scroll_dir = 0;
                    self.shortcuts_auto_scroll_accumulator = 0.0;
                    if self.dialog.shortcuts_has_selection_anchor() {
                        if self.dialog.shortcuts_has_selection() {
                            let text = self.dialog.shortcuts_selected_text();
                            selection::copy_selection(&text, &mut self.toast_state);
                            self.dialog.shortcuts_clear_selection();
                            return Ok(true);
                        }
                        self.dialog.shortcuts_clear_selection();
                    }
                }
                _ => {}
            }
        }

        if matches!(self.mode(), AppMode::Issues) && !self.dialog.visible() {
            let terminal = self.terminal_size();
            if self.permission_dialog.visible {
                self.issues_view.leave_pointer(event_type);
                if button == MouseButton::Left {
                    match event_type {
                        MouseEventType::Down => {
                            self.mouse_down_pos = self
                                .issues_permission_area(terminal)
                                .filter(|area| area.contains((x, y).into()))
                                .map(|_| (x, y));
                        }
                        MouseEventType::Up => {
                            let pressed = self.mouse_down_pos.take();
                            if pressed == Some((x, y))
                                && let Some(area) = self.issues_permission_area(terminal)
                                && let Some(action) =
                                    self.permission_dialog
                                        .handle_mouse(&mouse, area, &self.theme)
                            {
                                self.resolve_permission_dialog(action);
                            }
                        }
                        _ => {}
                    }
                }
                return Ok(true);
            }
            let captures_mouse = self.issues_view.captures_mouse();
            let header = !captures_mouse
                && event_type == MouseEventType::Up
                && button == MouseButton::Left
                && self
                    .back_link_area
                    .is_some_and(|area| area.contains((x, y).into()));
            if header {
                self.run_issues_action(crate::routes::issues::Action::Back);
                return Ok(true);
            }
            if captures_mouse
                || self.issues_route_area(terminal).contains((x, y).into())
                || (y == terminal.y && !self.is_over_open_sidebar(x))
            {
                if event_type == MouseEventType::Up {
                    self.mouse_down_pos = None;
                }
                if let Some(action) = self.issues_view.mouse(&mouse, |text| {
                    selection::copy_selection(text, &mut self.toast_state);
                }) {
                    self.run_issues_action(action);
                }
                return Ok(true);
            }
            self.issues_view.leave_pointer(event_type);
            if !dialog_box_open
                && self.is_over_open_sidebar(x)
                && matches!(
                    event_type,
                    MouseEventType::ScrollUp | MouseEventType::ScrollDown
                )
            {
                self.sidebar_focused = true;
            }
        }

        // The explorer's context menu floats above the panel and the chat:
        // while it is open it owns the pointer, and any modal box above it
        // simply closes it. A right press outside is deliberately NOT
        // consumed, so the explorer reopens the menu on the row under the
        // new pointer position in the same event.
        if self.explorer_menu.is_some() {
            if dialog_box_open {
                self.explorer_menu = None;
            } else if self.handle_explorer_menu_mouse(&mouse) {
                return Ok(true);
            }
        }

        // Right-panel resize: grabbing the panel's left edge (a 3-cell grab
        // zone) starts a drag that rewrites the panel width live; the value
        // is persisted on release. Handled before everything else so the
        // drag never starts a text selection or steals a pane click.
        if matches!(self.mode(), AppMode::Session) && !dialog_box_open {
            let terminal_width = self.terminal_size().width;
            if self.right_panel_visible(terminal_width) {
                let panel_x = terminal_width.saturating_sub(
                    self.right_panel_width()
                        .min(terminal_width.saturating_sub(40))
                        .max(20),
                );
                let on_edge = x >= panel_x.saturating_sub(1) && x <= panel_x.saturating_add(1);
                match evt.kind {
                    MouseEventKind::Down(CrosstermMouseButton::Left) if on_edge => {
                        self.right_panel_resizing = true;
                        self.mouse_down_pos = Some((x, y));
                        return Ok(true);
                    }
                    MouseEventKind::Drag(CrosstermMouseButton::Left)
                        if self.right_panel_resizing =>
                    {
                        let new_w = terminal_width
                            .saturating_sub(x)
                            .clamp(20, terminal_width.saturating_sub(40).max(20));
                        self.right_panel_width = new_w;
                        return Ok(true);
                    }
                    MouseEventKind::Up(CrosstermMouseButton::Left) if self.right_panel_resizing => {
                        self.right_panel_resizing = false;
                        self.setup.appearance.right_panel_width = self.right_panel_width;
                        self.setup.save();
                        self.mouse_down_pos = None;
                        return Ok(true);
                    }
                    _ => {}
                }
            }
        }

        let eye_under_mouse = !dialog_box_open
            && !self.agents_picker.visible
            && !self.slash_menu.visible
            && matches!(self.mode(), AppMode::Session)
            && self
                .prompt_eye_area
                .is_some_and(|area| area.contains((x, y).into()));
        if button == MouseButton::Left {
            match event_type {
                MouseEventType::Down if eye_under_mouse => {
                    self.prompt_eye_pressed = true;
                    return Ok(true);
                }
                MouseEventType::Up if std::mem::take(&mut self.prompt_eye_pressed) => {
                    if eye_under_mouse {
                        self.cycle_harness_mode();
                        self.prompt_view.focus();
                        self.prompt_view.note_activity();
                    }
                    return Ok(true);
                }
                MouseEventType::Drag if self.prompt_eye_pressed => return Ok(true),
                _ => {}
            }
        }

        // Voice controls are painted after each answer's final word. Their
        // rectangles come from the last rendered frame, so a click always
        // lands on the label the user saw; they are checked before the
        // transcript so a click on them never starts a selection.
        if !dialog_box_open
            && event_type == MouseEventType::Down
            && button == MouseButton::Left
            && self.speech_controls_visible()
            && let Some((button, slot)) = self.speech.button_at(x, y)
        {
            self.speech.activate(button, slot, &self.session_store);
            return Ok(true);
        }

        // Pane voice controls: the same inline cluster, painted by each
        // pane's own render. Only the LIVE split paints them, so only it
        // can be hit (a parked split's rects are stale).
        if !dialog_box_open
            && event_type == MouseEventType::Down
            && button == MouseButton::Left
            && let Some(split) = self.agents_split.as_mut()
            && let Some((pane, voice_button, slot)) = split.voice_button_at(x, y)
        {
            split.activate_voice(pane, voice_button, slot, &self.session_store);
            return Ok(true);
        }

        // The /agents picker is a top-most modal: it owns clicks over its
        // centered box (toggle the row, wheel to navigate) before the split
        // panes, the slash menu or the transcript can react - but never
        // before an open dialog box (see `dialog_box_open` above).
        if !dialog_box_open && self.agents_picker.visible {
            match self
                .agents_picker
                .handle_mouse(&mouse, self.terminal_size())
            {
                crate::ui::agents_picker::AgentsPickerAction::Confirmed(agents) => {
                    self.open_agents_split(agents);
                    return Ok(true);
                }
                crate::ui::agents_picker::AgentsPickerAction::Cancelled => return Ok(true),
                crate::ui::agents_picker::AgentsPickerAction::None => {}
                // Toggled/Consumed: the picker stays open over the prompt.
                _ => return Ok(true),
            }
        }

        // /agents split panes own the mouse over their rects: a left press
        // starts a copy-by-selection drag (the chat's contract) AND moves
        // prompt focus to that pane, a release inside the pane copies the
        // selection, and the wheel scrolls the pane under the pointer (the
        // right panel's per-section scroll contract - the other panes stay
        // put). Checked before the slash menu and selection logic - the
        // panes replace the transcript while the split mode is active - but
        // AFTER any open dialog box: an exit confirm floating over the
        // panes keeps its clicks.
        if !dialog_box_open
            && matches!(
                event_type,
                MouseEventType::Down
                    | MouseEventType::Up
                    | MouseEventType::ScrollUp
                    | MouseEventType::ScrollDown
            )
        {
            // Resolve the target pane against the LAST frame's hit rects
            // BEFORE any mutable access: the read-only probe borrows
            // nothing, so the branches below can take `&mut` freely.
            let target = self.agents_split.as_ref().and_then(|split| {
                let index = split.pane_rects.iter().position(|rect| {
                    x >= rect.x
                        && x < rect.x + rect.width
                        && y >= rect.y
                        && y < rect.y + rect.height
                })?;
                let rect = *split.pane_rects.get(index)?;
                Some((index, rect))
            });
            if let Some((index, rect)) = target {
                // A pending permission box owns the click FIRST (a button
                // band over the pane's tail, like the scroll pill): only the
                // FOCUSED pane's box is answerable; a click on another
                // pane's box just focuses that pane (its box becomes
                // answerable).
                if matches!(event_type, MouseEventType::Down)
                    && button == MouseButton::Left
                    && self
                        .agents_split
                        .as_ref()
                        .is_some_and(|split| split.pending_permission(index).is_some())
                {
                    let clicked = self.agents_split.as_ref().and_then(|split| {
                        let request = split.pending_permission(index)?;
                        let dialog = crate::routes::session::permission::PanePermissionDialog {
                            tool: String::new(),
                            description: request.title.clone(),
                            args: String::new(),
                            options: request.options.iter().map(|o| o.name.clone()).collect(),
                            option_kinds: request.options.iter().map(|o| o.kind.clone()).collect(),
                            selected: request.selected,
                        };
                        dialog.clicked_option(y, rect)
                    });
                    if let Some(row) = clicked
                        && self
                            .agents_split
                            .as_ref()
                            .is_some_and(|split| split.focused == Some(index))
                    {
                        let option_id = self
                            .agents_split
                            .as_ref()
                            .and_then(|split| split.pending_permission(index))
                            .and_then(|req| req.options.get(row))
                            .map(|o| o.id.clone());
                        if let Some(id) = option_id {
                            if let Some(split) = self.agents_split.as_mut() {
                                split.answer_pending_permission(
                                    index,
                                    morpheus_agents::events::PanePermissionAnswer::Selected(id),
                                );
                            }
                            return Ok(true);
                        }
                    }
                    // Outside any option row (or a non-focused pane): fall
                    // through - the focus/selection handling below runs and
                    // the click focuses the pane (its box becomes
                    // answerable).
                }
                // Per-pane scroll pill (the shared `⮟` component): a click
                // jumps that pane back to the live tail and re-engages its
                // auto-follow. Checked before focus/selection - the pill is
                // a button, not a selection anchor.
                if matches!(event_type, MouseEventType::Down)
                    && button == MouseButton::Left
                    && let Some(split) = &mut self.agents_split
                    && split.click_pill(x, y)
                {
                    self.scroll_pill_pressed = true;
                    return Ok(true);
                }
                match event_type {
                    MouseEventType::ScrollUp | MouseEventType::ScrollDown => {
                        // Three wheel rows per notch, the session's cadence.
                        let delta = if matches!(event_type, MouseEventType::ScrollUp) {
                            -3
                        } else {
                            3
                        };
                        if let Some(split) = &mut self.agents_split {
                            split.scroll_at(x, y, delta);
                        }
                        return Ok(true);
                    }
                    MouseEventType::Down if button == MouseButton::Left => {
                        // Double-click on a pane toggles its EXPANSION: the
                        // pane takes the session area, the others keep
                        // running off-screen (the events never stopped) -
                        // and the second press inside the expanded pane
                        // restores the grid. Detector: the same pane
                        // pressed twice within the double-click window.
                        // The toggle consumes the click (no second drag
                        // anchor; the FIRST press already focused the pane,
                        // so Ctrl+O and the double-click stay in sync).
                        const DOUBLE_CLICK: Duration = Duration::from_millis(400);
                        // A click on a pane's INPUT box (the sent-prompt
                        // box) is a deliberate target - never a maximize
                        // gesture: the double-click detector MUST NOT
                        // consume it. Without this guard a user re-clicking
                        // inside the box within 400ms (e.g. aiming at the
                        // smaller box) has the press swallowed by
                        // `toggle_maximized` instead of landing - the
                        // "needs several clicks" report. Focus and the box
                        // click coexist: both fire below as usual.
                        let on_input_box = self.agents_split.as_ref().is_some_and(|split| {
                            split
                                .panes
                                .get(index)
                                .is_some_and(|pane| pane.input_box_at(rect, x, y).is_some())
                        });
                        let double = !on_input_box
                            && self
                                .last_pane_click
                                .take_if(|(pane, at)| {
                                    *pane == index && at.elapsed() <= DOUBLE_CLICK
                                })
                                .is_some();
                        if double && let Some(split) = &mut self.agents_split {
                            split.toggle_maximized();
                            return Ok(true);
                        }
                        // A box click also CONSUMES any pending double-click
                        // memory (a box press is never part of a maximize
                        // sequence), then re-arms the tracker for panes.
                        self.last_pane_click = Some((index, Instant::now()));
                        if let Some(split) = &mut self.agents_split {
                            split.focused = Some(index);
                            // A pane click always ends any in-flight
                            // selection (it belongs to the anchor pane);
                            // a NEW drag starts here with the content row
                            // resolved through the pane's render scroll.
                            if split.has_selection() {
                                split.cancel_selection();
                            }
                            // A press ON the input box arms the action
                            // candidate (the chat's
                            // pending_message_action contract: Down arms,
                            // a drag-less Up fires); a press elsewhere
                            // drops any stale candidate.
                            if on_input_box {
                                split.click_input_at(x, y);
                            } else {
                                split.clear_input_action();
                            }
                            let content_y = split
                                .panes
                                .get(index)
                                .map_or(0, |pane| pane.content_row_at(rect, y));
                            split.begin_selection(index, x, y, content_y);
                            // Clicking a pane is the chat's click-on-content
                            // contract: the prompt BLURS so the scroll keys
                            // (arrows, vim j/k) drive the pane. Dispatch
                            // routing stays on `split.focused`.
                            self.prompt_view.blur();
                        }
                        // The click also FOCUSES the pane: the slash menu's
                        // source switches to the pane's own commands (and
                        // the snapshot probe seeds on first focus), the
                        // same switch the digit hotkeys perform.
                        super::agents_dispatch::ensure_pane_snapshot(self, index);
                        super::agents_dispatch::sync_slash_source(self);
                        return Ok(true);
                    }
                    MouseEventType::Up if button == MouseButton::Left => {
                        // A release over a pane belongs to the split ONLY
                        // while a pane selection is in flight (press started
                        // in a pane). Otherwise it belongs to whatever
                        // surface the press started on (prompt/chat drag
                        // ending over a pane): fall through to the generic
                        // dispatch so it copies and clears instead of dying
                        // silently here - and leave the focus alone (a
                        // foreign release must not steal it).
                        if let Some(split) = &mut self.agents_split
                            && split.has_selection()
                        {
                            let was_drag = split.is_drag();
                            // Copy only a REAL drag range (the chat's
                            // rule: a bare click never copies the one
                            // glyph under it); either way the selection
                            // is consumed here.
                            if was_drag {
                                let text = split.extract_selected_text();
                                if !text.is_empty() {
                                    crate::util::selection::copy_selection(
                                        &text,
                                        &mut self.toast_state,
                                    );
                                }
                            }
                            split.cancel_selection();
                            // A drag-less release over the armed input box
                            // FIRES the click: the Message Actions dialog
                            // (Revert/Fork/Copy on the pane session), the
                            // chat's pending_message_action contract.
                            if !was_drag && let Some((pane, hit)) = split.take_input_action() {
                                self.open_pane_message_actions(pane, hit);
                            }
                            return Ok(true);
                        }
                    }
                    _ => {}
                }
            } else if matches!(event_type, MouseEventType::Down)
                && button == MouseButton::Left
                && let Some(split) = &mut self.agents_split
                && split.has_selection()
            {
                // A press OUTSIDE every pane disarms the pane selection:
                // without this a stale anchor survives and a later drag
                // starting on the prompt would extend the old band.
                split.cancel_selection();
            }
        }

        // The slash menu owns its visible rows for hover, click, and wheel
        // input. Route it before the generic session selection/scroll logic so
        // those events cannot leak through to the transcript or prompt.
        if self.slash_menu.visible
            && !self.dialog.visible()
            && matches!(self.mode(), AppMode::Session)
            && let Some(prompt_area) = self.compute_prompt_area()
        {
            match self
                .slash_menu
                .handle_mouse(&mouse, prompt_area, &self.theme)
            {
                crate::ui::slash_menu::SlashMenuMouseAction::Execute => {
                    self.prompt_view.note_activity();
                    if let Some(cmd) = self.slash_menu.get_selected_command().cloned() {
                        self.run_slash_command(&cmd);
                    }
                    return Ok(true);
                }
                crate::ui::slash_menu::SlashMenuMouseAction::Consumed => return Ok(true),
                crate::ui::slash_menu::SlashMenuMouseAction::None => {}
            }
        }

        // The control band's buttons are real controls: a press runs its
        // action ON THE SPOT (the band sits above the box, so the prompt's
        // own press/anchor bookkeeping below must never see this click), and
        // the matching release is swallowed by the left-Up arm so it cannot
        // blur the prompt the press just focused.
        if event_type == MouseEventType::Down
            && button == MouseButton::Left
            && matches!(self.mode(), AppMode::Session)
            && !dialog_box_open
            && !self.slash_menu.visible
            && let Some(prompt_area) = self.compute_prompt_area()
            && let Some(control) =
                crate::component::prompt::control_band_button_at(prompt_area, x, y)
        {
            self.control_band_pressed = true;
            self.prompt_view.focus();
            self.prompt_view.note_activity();
            match control {
                ControlBandButton::Models => {
                    // The same dispatch a picked `/models` goes through, so a
                    // focused agent pane still gets its own picker.
                    let cmd = crate::ui::slash_menu::SlashCommand::from(
                        morpheus::commands::Command::Models,
                    );
                    self.run_slash_command(&cmd);
                }
                ControlBandButton::Correct => {
                    if self.prompt_view.input.is_empty() {
                        self.toast_state.show(ToastOptions {
                            title: Some("Prompt correction".into()),
                            message: "Write a prompt before correcting it.".into(),
                            variant: ToastVariant::Warning,
                            duration_ms: 3000,
                        });
                    } else {
                        self.start_prompt_correction();
                    }
                }
                ControlBandButton::Shortcuts => {
                    // The same shortcuts panel the Ctrl+K toggle opens.
                    self.dialog.show(DialogType::Shortcuts {
                        scroll: 0,
                        selection: None,
                        sel_width: 0,
                    });
                }
            }
            return Ok(true);
        }

        // Selection / drag tracking
        // We must handle Down and Drag events for the prompt area INSIDE this match
        // because they return early below and never reach the component dispatch section.
        match (event_type, button) {
            (MouseEventType::Down, MouseButton::Left) => {
                // A missed Up (terminal quirk) must never let a stale press
                // flag swallow an unrelated future release.
                self.scroll_pill_pressed = false;
                self.control_band_pressed = false;
                self.voice_button_pressed = false;
                self.form_field_pressed = false;
                // Scroll-to-bottom pill: a press on the `↓` button jumps back
                // to the latest content and re-engages the sticky auto-follow.
                // Checked before any selection/prompt bookkeeping - the pill
                // is a button, not a selection anchor. Skipped while a modal
                // dialog or the slash menu is visible: both paint ABOVE the
                // pill, so a click there belongs to them.
                if matches!(self.mode(), AppMode::Session)
                    && !self.dialog.visible()
                    && !self.slash_menu.visible
                    // Inline dialogs replace the prompt (and the pill's row):
                    // the renderer clears the pill while they are visible, so
                    // ignore a rect that is stale because a dialog opened
                    // between the last draw and this press.
                    && !self.question_dialog.visible
                    && !self.permission_dialog.visible
                    && !self.queue_choice_dialog.visible
                    && !self.free_gateway_dialog.visible
                    && let Some(pill) = self.session_view.pill.area
                    && x >= pill.x
                    && x < pill.right()
                    && y >= pill.y
                    && y < pill.bottom()
                {
                    self.session_view.jump_to_live();
                    self.scroll_pill_pressed = true;
                    return Ok(true);
                }
                self.mouse_down_pos = Some((x, y));
                // NOTE: `press_started_in_prompt` is NOT armed here - it is
                // armed by the anchor blocks below, only when a prompt text
                // anchor was actually created (a click on the box's
                // border/label rows or on the left padding creates none, and
                // that press keeps behaving as an ordinary chat press).
                self.press_started_in_sidebar = x < LEFT_PANEL_WIDTH;
                self.release_was_drag = false;
                self.mouse_drag_active = false;
                self.drag_selection = None;

                // Clear any leftover right-panel selection from a previous drag.
                self.state.right_panel.cancel_selection();

                // Reset session selection values until we know this is NOT a prompt click.
                // They will be set below for non-prompt clicks.
                self.session_view.selection_anchor_content_y = 0;
                self.session_view.selection_focus_content_y = 0;
                self.session_view.mouse_down_scroll_y = self.session_view.scroll_y;

                // If the click is inside the prompt area, start a text selection.
                // We must skip the session-content-space computation below so that
                // drag_selection / selection_*_content_y never get values from the
                // prompt row (which sits below the session viewport and would cause
                // a spurious full-width highlight bar at the bottom of the session area).
                if matches!(self.mode(), AppMode::Session)
                    && !self.dialog.visible()
                    && let Some(prompt_area) = self.compute_prompt_area()
                    && x >= prompt_area.x
                    && x < prompt_area.right()
                    && y >= prompt_area.y
                    && y < prompt_area.bottom()
                {
                    self.prompt_view.focus();
                    self.prompt_view.note_activity();
                    // Clicking back into the prompt hands keyboard control
                    // over from the right panel.
                    self.state.right_panel.panel_focus = None;
                    if self.prompt_view.voice_button_at(x, y) {
                        self.voice_button_pressed = true;
                        self.toggle_voice_input();
                        return Ok(true);
                    }
                    // Preview `✗`: remove the clicked image instead of starting
                    // a text selection.
                    if self.prompt_view.remove_image_at(x, y, prompt_area) {
                        return Ok(true);
                    }
                    if let Some(pos) = self.prompt_view.char_pos_at_mouse(x, y, prompt_area) {
                        self.prompt_view.begin_selection(pos, false);
                        // The anchor was really created: the drag belongs to
                        // the prompt for its WHOLE life, even when the pointer
                        // leaves the box (below it, the only direction that
                        // extends from the prompt's tail). Re-deriving
                        // ownership per drag event from the CURRENT pointer
                        // row handed the gesture to the chat mid-drag and
                        // destroyed the tail selection.
                        self.press_started_in_prompt = true;
                    }
                    return Ok(true);
                }
                // Click outside prompt area → blur for scroll mode
                if matches!(self.mode(), AppMode::Session) {
                    self.prompt_view.blur();
                    // Clicking anywhere else in the chat also releases the
                    // right-panel keyboard focus.
                    if !self.is_in_right_panel(x) {
                        self.state.right_panel.panel_focus = None;
                    }
                }

                // Press inside the question dialog's copyable regions
                // (question text, Text answer, custom draft) anchors a mouse
                // copy selection, mirroring the chat prompt's press-and-drag.
                // Option labels, gaps, tab bar and footer fall through to the
                // dialog's ordinary click dispatch on release - they never
                // anchor one; a press there just drops a lingering selection.
                if matches!(self.mode(), AppMode::Session) && self.question_dialog.visible {
                    let qa = self.question_dialog_area();
                    if let Some((region, pos)) = self.question_dialog.selection_target_at(x, y, qa)
                    {
                        self.question_dialog.begin_selection(region, pos);
                        return Ok(true);
                    }
                    self.question_dialog.clear_selection();
                }

                // Press inside the free-gateway dialog's copyable regions
                // (explanation body, device code, verification URL) anchors a
                // copy selection - same pattern as the question dialog. Any
                // press inside the drawn box is CONSUMED: on a non-copyable
                // cell (gap row, padding) it just clears the selection, it
                // never arms the chat's drag selection underneath.
                if self.gateway_dialog_contains(x, y) {
                    let ga = self.free_gateway_dialog_area();
                    if let Some(pos) = self.free_gateway_dialog.selection_target_at(x, y, ga) {
                        self.free_gateway_dialog
                            .begin_selection(pos, ga.width.saturating_sub(5));
                    } else {
                        self.free_gateway_dialog.clear_selection();
                    }
                    return Ok(true);
                }
                // A press OUTSIDE the box heals a sticky anchor: if a
                // mouse-Up was ever lost, the orphaned anchor would keep
                // `gateway_dialog_owns_drag` true and swallow every drag
                // on screen until the user clicked inside the box again.
                if self.free_gateway_dialog.has_selection_anchor() {
                    self.free_gateway_dialog.clear_selection();
                }

                // Click inside a create-db field (RAG) starts a drag selection,
                // mirroring the chat prompt's press-and-drag text selection.
                #[cfg(feature = "embed")]
                if matches!(self.mode(), AppMode::Rag) {
                    let area = self.terminal_size();
                    let main_area = self.main_content_area(area);
                    let tools_area = Rect::new(
                        main_area.x,
                        area.y + 1,
                        main_area.width,
                        main_area.height.saturating_sub(4),
                    );
                    let mouse = MouseEvent::new(event_type, button, x, y, modifiers);
                    if self.rag_view.show_create_db
                        && let Some((focus, byte)) = self.rag_view.field_byte_at(&mouse, tools_area)
                    {
                        self.rag_view.start_field_selection(focus, byte);
                        return Ok(true);
                    }
                }

                // Press inside a registration-panel value row (hook, MCP
                // server) anchors a drag selection, mirroring the
                // create-db fields. Labels, padding and outside clicks
                // fall through to the dialog click dispatch on release.
                if self.is_registration_form_open() && self.start_form_selection_at(x, y) {
                    self.form_field_pressed = true;
                    return Ok(true);
                }

                // Click in the visible right panel → focus that slot (bash
                // toggle / a specific agent queue) and start a drag
                // selection on the bash / subagent section under the cursor.
                // `is_in_right_panel` carries the FULL visibility predicate
                // (content/width/user-hidden + no `/agents` split).
                if matches!(self.mode(), AppMode::Session) && self.is_in_right_panel(x) {
                    // A corner-hint click maximizes/restores a section and
                    // must NOT start a drag selection or focus a slot.
                    // Remember the cursor too, so the hint lights even for
                    // clicks without a prior move event.
                    self.state.right_panel.set_hint_hover(x, y);
                    if self.state.right_panel.header_click(x, y) {
                        return Ok(true);
                    }
                    // List mode: a click on a list row selects AND expands
                    // it (classic single-window view) instead of starting a
                    // drag selection; a click outside any row falls through
                    // to the normal focus/selection flow.
                    if self.state.right_panel.subagent_list_click_at(y) {
                        return Ok(true);
                    }
                    self.state.right_panel.focus_at(y);
                    self.state.right_panel.begin_selection(x, y);
                    return Ok(true);
                }

                // Store anchor and focus in content space so the visual highlight
                // moves with content during auto-scroll drag.  Only reached when
                // the click is NOT inside the prompt area.
                if let Some(session_area) = self.session_view.session_area {
                    let vp_top = i32::from(session_area.1);
                    let content_y = (y as i32) - vp_top + self.session_view.mouse_down_scroll_y;
                    self.session_view.selection_anchor_content_y = content_y;
                    self.session_view.selection_focus_content_y = content_y;
                }
            }
            (MouseEventType::Down, MouseButton::Right) => {
                // A right-button drag owns only the prompt's correction
                // selection. It deliberately does not enter the ordinary
                // session/right-panel copy-selection paths below.
                if matches!(self.mode(), AppMode::Session)
                    && let Some(prompt_area) = self.compute_prompt_area()
                    && x >= prompt_area.x
                    && x < prompt_area.right()
                    && y >= prompt_area.y
                    && y < prompt_area.bottom()
                    && let Some(pos) = self.prompt_view.char_pos_at_mouse(x, y, prompt_area)
                {
                    self.prompt_view.focus();
                    self.prompt_view.note_activity();
                    self.state.right_panel.panel_focus = None;
                    self.prompt_view.begin_selection(pos, true);
                    // Same anchor-ownership contract as the left press: the
                    // correction drag stays the prompt's for its whole life.
                    self.press_started_in_prompt = true;
                    return Ok(true);
                }
            }
            (MouseEventType::Drag, MouseButton::Left) => {
                // Dragging inside a create-db field (RAG) extends the selection.
                #[cfg(feature = "embed")]
                if matches!(self.mode(), AppMode::Rag) && self.rag_view.field_selection.is_some() {
                    let area = self.terminal_size();
                    let main_area = self.main_content_area(area);
                    let tools_area = Rect::new(
                        main_area.x,
                        area.y + 1,
                        main_area.width,
                        main_area.height.saturating_sub(4),
                    );
                    let mouse = MouseEvent::new(event_type, button, x, y, modifiers);
                    if self.rag_view.extend_field_selection_at(&mouse, tools_area) {
                        return Ok(true);
                    }
                }
                // Drag with a registration-panel selection active extends
                // it (same contract as the create-db fields).
                if self.is_registration_form_open() && self.extend_form_selection_at(x, y) {
                    return Ok(true);
                }
                // Drag with a /agents pane selection active extends it, scoped
                // to the ANCHOR pane (the content row is resolved through the
                // pane's render scroll, so the band follows scrolling) and
                // re-arms drag auto-scroll for the pointer's edge zone.
                if self.agents_split.as_ref().is_some_and(
                    crate::routes::session::agents_split::AgentsSplitState::has_selection,
                ) {
                    if let Some(split) = &mut self.agents_split {
                        split.update_selection_at(x, y);
                        split.update_auto_scroll(y);
                    }
                    return Ok(true);
                }
                // Drag with a question-dialog selection active extends it -
                // but only while the pointer stays over the SAME copyable
                // region the press anchored on (the dialog's extend ignores
                // foreign regions; option rows yield None and keep the
                // anchor intact).
                if matches!(self.mode(), AppMode::Session)
                    && self.question_dialog.visible
                    && self.question_dialog.has_selection_anchor()
                {
                    let qa = self.question_dialog_area();
                    if let Some((region, pos)) = self.question_dialog.selection_target_at(x, y, qa)
                    {
                        self.question_dialog.extend_selection(region, pos);
                        return Ok(true);
                    }
                }
                // The free-gateway dialog's regions (body, device code,
                // verification URL). A drag belongs to the box when it was
                // ANCHORED in it (gap rows only pause the extension) OR the
                // PRESS started inside it (the options row, the question row
                // and the footer are click targets, not copy anchors - but
                // their drags must never spill into the chat's selection
                // either). Both cases consume unconditionally.
                let press_started_in_box = self
                    .mouse_down_pos
                    .is_some_and(|(sx, sy)| self.gateway_dialog_contains(sx, sy));
                if press_started_in_box || self.gateway_dialog_owns_drag() {
                    if self.gateway_dialog_owns_drag() {
                        let ga = self.free_gateway_dialog_area();
                        if let Some(pos) = self.free_gateway_dialog.selection_target_at(x, y, ga) {
                            self.free_gateway_dialog.extend_selection(pos);
                        }
                    }
                    return Ok(true);
                }
                if self.state.right_panel.has_selection() {
                    self.state.right_panel.update_drag_selection(x, y);
                    return Ok(true);
                }
                if self.mouse_down_pos.is_some() {
                    self.mouse_drag_active = true;

                    // Determine whether we are dragging inside the prompt area.
                    // We need prompt_area to be in scope below, so compute it first.
                    let prompt_area = self.compute_prompt_area();
                    // Ownership first: a drag that ANCHORED inside the prompt
                    // stays the prompt's for its whole life - even when the
                    // pointer leaves the box (below it: the only direction
                    // that extends a selection from the prompt's tail).
                    // Re-deriving ownership per event from the CURRENT pointer
                    // row handed the gesture to the chat mid-drag, which
                    // destroyed every tail selection (the user could never
                    // copy the end of the prompt without re-anchoring at the
                    // head or mid-text).
                    let is_prompt_drag = matches!(self.mode(), AppMode::Session)
                        && self.prompt_view.sel_start.is_some()
                        && (self.press_started_in_prompt
                            || prompt_area.is_some_and(|pa| y >= pa.y && y < pa.bottom()));

                    if !is_prompt_drag {
                        // Update visual selection rectangle (session content).
                        if let Some((sx, sy)) = self.mouse_down_pos {
                            // Store anchor (sx,sy) and focus (x,y) WITHOUT normalising,
                            // so the renderer can apply flow-based selection highlighting.
                            self.drag_selection = Some((sx, sy, x, y));
                            // Store focus in content space so the visual highlight follows
                            // content during auto-scroll drag.
                            if let Some(session_area) = self.session_view.session_area {
                                let vp_top = i32::from(session_area.1);
                                self.session_view.selection_focus_content_y =
                                    (y as i32) - vp_top + self.session_view.scroll_y;
                            }
                        }
                    }

                    // If drag is within the prompt area, extend the text selection.
                    // `drag_pos_at_mouse` clamps rows outside the visible
                    // text window to the nearest text edge (standard editor
                    // drag semantics): a tail-anchored drag keeps extending
                    // to the end of the draft when the pointer drops below
                    // the box instead of stalling on the anchor.
                    if is_prompt_drag
                        && let Some(pa) = prompt_area
                        && let Some(pos) = self.prompt_view.drag_pos_at_mouse(x, y, pa)
                    {
                        self.prompt_view.cursor_pos = pos;
                        self.prompt_view.sel_end = Some(pos);
                    }

                    // Update auto-scroll on selection drag in the session view
                    // (only when NOT dragging in the prompt).
                    if matches!(self.mode(), AppMode::Session) && !is_prompt_drag {
                        self.session_view.update_auto_scroll(x, y);
                    }
                }
                return Ok(true);
            }
            (MouseEventType::Drag, MouseButton::Right) => {
                // Same anchor-ownership contract as the left drag: the
                // correction drag extends while the pointer is over the
                // prompt rows, and stays owned by the prompt (never leaks
                // into other surfaces) after it leaves the box. The same
                // edge clamp applies: dragging below the box grabs to the
                // end of the draft (the easiest way to cover it all).
                if matches!(self.mode(), AppMode::Session)
                    && self.prompt_view.correction_selection
                    && let Some(prompt_area) = self.compute_prompt_area()
                    && let Some(pos) = self.prompt_view.drag_pos_at_mouse(x, y, prompt_area)
                {
                    self.prompt_view.cursor_pos = pos;
                    self.prompt_view.sel_end = Some(pos);
                }
                return Ok(true);
            }
            (MouseEventType::Up, MouseButton::Left) => {
                // Capture and retire the gesture's anchor ownership: it is
                // meaningful only between Down and Up.
                let started_in_prompt = self.press_started_in_prompt;
                self.press_started_in_prompt = false;
                let started_in_form = self.form_field_pressed;
                self.form_field_pressed = false;
                // Release of a control-band press: the action already ran on
                // the press, so the release is swallowed here - it is not a
                // click on the prompt row behind the band, and it must not
                // blur the prompt the press focused.
                if self.control_band_pressed {
                    self.control_band_pressed = false;
                    return Ok(true);
                }
                // Release of a microphone-button press: the toggle already
                // ran on the press.
                if self.voice_button_pressed {
                    self.voice_button_pressed = false;
                    return Ok(true);
                }
                // Release of a scroll-to-bottom pill press: swallow it so the
                // chat content underneath the pill's old row never sees the
                // click (the pill is gone by now - the jump re-attached the
                // bottom and a fresh frame cleared its hit rect).
                if self.scroll_pill_pressed {
                    self.scroll_pill_pressed = false;
                    return Ok(true);
                }
                // Stop auto-scroll on any mouse up.
                self.session_view.stop_auto_scroll();
                self.state.right_panel.stop_auto_scroll();
                let _rect = self.drag_selection.take();
                let drag_start = self.mouse_down_pos.take();
                let drag_start_x = drag_start.map(|(sx, _)| sx);
                let is_drag =
                    self.mouse_drag_active || drag_start.is_some_and(|(sx, sy)| sx != x || sy != y);
                self.mouse_drag_active = false;
                self.release_was_drag = is_drag;

                // A PLAIN click (no drag) on a copyable cell anchored a
                // selection the drag-only copy block below never consumes -
                // the leftover anchor would then swallow the NEXT chat drag
                // (the drag arm routes every event to the box while it
                // lives). Drop it now; the click continues to the ordinary
                // dispatch below.
                if !is_drag && self.gateway_dialog_owns_drag() {
                    self.free_gateway_dialog.clear_selection();
                }

                // Clicks that start and land over the open session-list
                // left panel belong to the left panel - never to whatever occupies
                // the same row in the chat (the prompt input or a user
                // message). Route them there before any chat handling below
                // so a session click is not stolen by the prompt's focus
                // logic or opens Message actions, even when the click
                // arrived as a tiny drag.
                let started_in_sidebar = drag_start_x.is_none_or(|sx| sx < LEFT_PANEL_WIDTH);
                if self.is_over_open_sidebar(x)
                    && started_in_sidebar
                    && !self.dialog.visible()
                    && !self.question_dialog.visible
                    && !self.permission_dialog.visible
                {
                    self.sidebar_focused = true;
                    self.dispatch_sidebar_up(button, x, y, modifiers);
                    return Ok(true);
                }

                // A drag that began inside the prompt/chat but was released
                // over the open left panel must not leave the prompt focused:
                // the cursor is now outside the prompt's area.
                if self.is_over_open_sidebar(x) && !started_in_sidebar {
                    self.prompt_view.blur();
                }

                if is_drag {
                    // Auto-copy a create-db field drag selection on release.
                    #[cfg(feature = "embed")]
                    if matches!(self.mode(), AppMode::Rag) && self.rag_view.has_field_selection() {
                        let text = self.rag_view.selected_field_text();
                        selection::copy_selection(&text, &mut self.toast_state);
                        self.rag_view.clear_field_selection();
                        return Ok(true);
                    }

                    // Auto-copy a registration-panel drag selection on
                    // release. A plain click (no range) falls through to
                    // the dialog click dispatch below (focus/dismiss).
                    if self.copy_form_selection_on_release() {
                        return Ok(true);
                    }

                    // Auto-copy a question-dialog drag selection on release
                    // (question text / Text answer / custom draft). The bare
                    // anchor - a drag that never re-entered a copyable region
                    // - also consumes the release: it started inside the
                    // dialog and must not act as a click on whatever row the
                    // pointer is over now.
                    if matches!(self.mode(), AppMode::Session)
                        && self.question_dialog.visible
                        && self.question_dialog.has_selection_anchor()
                    {
                        if self.question_dialog.has_selection() {
                            let text = self.question_dialog.selected_text();
                            selection::copy_selection(&text, &mut self.toast_state);
                        }
                        self.question_dialog.clear_selection();
                        return Ok(true);
                    }

                    // Auto-copy a free-gateway dialog drag selection on
                    // release (body / device code / URL) - the SAME drag
                    // pattern as the question dialog. The bare anchor also
                    // consumes the release so it never clicks through. A
                    // drag that STARTED in the box without an anchor (press
                    // on the options/question row) is consumed too - it
                    // must never reach the session-view copy below.
                    if self.free_gateway_dialog.visible
                        && self.gateway_dialog_route()
                        && (self.free_gateway_dialog.has_selection_anchor()
                            || drag_start
                                .is_some_and(|(sx, sy)| self.gateway_dialog_contains(sx, sy)))
                    {
                        if self.free_gateway_dialog.has_selection() {
                            let text = self.free_gateway_dialog.selected_text();
                            selection::copy_selection(&text, &mut self.toast_state);
                        }
                        self.free_gateway_dialog.clear_selection();
                        return Ok(true);
                    }

                    // Auto-copy prompt selection on mouse release after drag.
                    if started_in_prompt || self.prompt_view.has_selection() {
                        // A prompt-anchored drag is consumed HERE even when
                        // the selection collapsed empty (the drag left the
                        // box and never re-entered a text row): falling
                        // through would hand the release to the chat's drag
                        // extraction below.
                        let text = self.prompt_view.selected_text();
                        self.prompt_view.clear_selection();
                        if !text.is_empty() {
                            #[cfg(test)]
                            {
                                self.last_prompt_copy = Some(text.clone());
                            }
                            selection::copy_selection(&text, &mut self.toast_state);
                        }
                        return Ok(true);
                    }

                    // Auto-copy a right-panel (bash / subagent) drag selection.
                    if matches!(self.mode(), AppMode::Session)
                        && self.state.right_panel.has_selection()
                    {
                        let text = self.state.right_panel.extract_selected_text();
                        self.state.right_panel.cancel_selection();
                        if !text.is_empty() {
                            selection::copy_selection(&text, &mut self.toast_state);
                        }
                        return Ok(true);
                    }

                    // Auto-copy a /agents pane drag selection released OUTSIDE
                    // its anchor pane (releases INSIDE the pane are consumed
                    // by the pane branch above). The drag rule applies: a bare
                    // click never copies, and the selection is always consumed.
                    if self.agents_split.as_ref().is_some_and(
                        crate::routes::session::agents_split::AgentsSplitState::has_selection,
                    ) {
                        if let Some(split) = &mut self.agents_split {
                            if split.is_drag() {
                                let text = split.extract_selected_text();
                                if !text.is_empty() {
                                    selection::copy_selection(&text, &mut self.toast_state);
                                }
                            }
                            split.cancel_selection();
                        }
                        return Ok(true);
                    }

                    // Extract selected text from the session view by drag region.
                    if matches!(self.mode(), AppMode::Session)
                        && let Some((sx, sy)) = drag_start
                    {
                        let session_area = self.session_viewport_area();

                        let margin = 2u16;
                        let inner_area = Rect::new(
                            session_area.x + margin,
                            session_area.y,
                            session_area.width.saturating_sub(margin * 2),
                            session_area.height,
                        );
                        let max_w = inner_area.width.saturating_sub(6);

                        if let Some(session) = self.state.current_session() {
                            // Sync the height caches first: this path runs
                            // between render frames, and a message appended
                            // since the last paint (agent emitted one
                            // mid-drag) would otherwise leave
                            // `msg_height_cache` shorter than the session's
                            // messages and panic the region walk below.
                            // PaintedOnly keeps the painted-geometry contract:
                            // it only rebuilds on structural staleness.
                            self.session_view.sync_layout_for_selection(
                                session,
                                max_w,
                                &self.config,
                                self.state.status == crate::types::SessionStatus::Working,
                            );
                            // Build regions for the whole content span between
                            // anchor and focus, not just the currently visible
                            // window - the drag may have auto-scrolled across
                            // scroll boundaries.
                            let (cs_start, cs_end) =
                                self.session_view.selection_content_range(sy, y);
                            self.session_view.build_text_regions_for_content_range(
                                session,
                                inner_area,
                                max_w,
                                &self.config,
                                &self.theme,
                                (cs_start, cs_end + 1),
                            );
                        }

                        // Pass anchor (sx,sy) and focus (x,y) directly for flow selection.
                        let text = self.session_view.get_text_in_region(sx, sy, x, y);
                        if !text.is_empty() {
                            selection::copy_selection(&text, &mut self.toast_state);
                            return Ok(true);
                        }
                    }
                }
                // A plain click (down+up without moving) on a right-panel
                // section leaves a stale single-cell selection highlighted;
                // clear it (drag-copy paths already returned above).
                self.state.right_panel.cancel_selection();
                // The press already resolved the registration-panel field
                // click against its viewport; never re-hit the release
                // against a viewport that may have scrolled since.
                if started_in_form {
                    self.clear_form_selection();
                    return Ok(true);
                }
            }
            (MouseEventType::Up, MouseButton::Right) if self.prompt_view.correction_selection => {
                // The model sees a correction request only after the entire
                // prompt was selected. Partial right drags do not write to the
                // clipboard, issue a request, or mutate the prompt.
                // The right gesture also retires the prompt-press anchor flag
                // (same invariant as the left Up arm: the flag is meaningful
                // only between Down and Up).
                self.press_started_in_prompt = false;
                let is_complete = self.prompt_view.has_complete_correction_selection();
                self.prompt_view.clear_selection();
                if is_complete {
                    self.start_prompt_correction();
                } else {
                    self.toast_state.show(ToastOptions {
                        title: Some("Operation cancelled".into()),
                        message: "Select the entire prompt to correct it.".into(),
                        variant: ToastVariant::Warning,
                        duration_ms: 3000,
                    });
                }
                return Ok(true);
            }
            _ => {}
        }

        // Auto-scroll stops on any mouse action (up, scroll, etc.) outside of drag.
        if event_type != MouseEventType::Drag {
            self.session_view.stop_auto_scroll();
            self.state.right_panel.stop_auto_scroll();
        }

        // Mouse wheel scrolling
        // Debounce: ignore scroll events that arrive within 50ms of the last one.
        // Different terminal emulators emit different numbers of events per physical
        // scroll tick (e.g. tmux/kitty emit 2-3, gnome-terminal emits 1). Without
        // debouncing, fast-emitters cause list navigation to skip items.
        //
        // NOTE: `last_scroll_time` must only be reset when a scroll is actually
        // processed. Resetting it on ANY mouse event (Move/Down/Up) made the
        // first wheel notch after moving the mouse land inside the 50ms window
        // and get dropped - the visible "lag" when starting to scroll after idle.
        let now = Instant::now();
        let scroll_elapsed = now.duration_since(self.last_scroll_time);
        if matches!(
            event_type,
            MouseEventType::ScrollUp | MouseEventType::ScrollDown
        ) && scroll_elapsed >= Duration::from_millis(50)
        {
            self.last_scroll_time = now;
            match event_type {
                MouseEventType::ScrollUp => {
                    if let Some(d) = self.dialog.current_mut() {
                        match &d.dialog_type {
                            DialogType::ModelList { .. } => {
                                self.handle_model_dialog_key(KeyCode::Up);
                            }
                            DialogType::ReasoningList { .. } => {
                                self.handle_reasoning_dialog_key(KeyCode::Up);
                            }
                            DialogType::ThemeList { .. } => {
                                self.handle_theme_dialog_key(KeyCode::Up);
                            }
                            DialogType::ToolCallList { .. } => {
                                self.handle_tool_call_dialog_key(KeyCode::Up);
                            }
                            DialogType::SpinnerList { .. } => {
                                self.handle_spinner_dialog_key(KeyCode::Up);
                            }
                            DialogType::AgentConfigList { .. } => {
                                self.handle_agent_config_dialog_key(KeyCode::Up);
                            }
                            DialogType::CheckupModelList { .. } => {
                                self.handle_checkup_model_dialog_key(KeyCode::Up);
                            }
                            DialogType::MessageActions { .. } => {
                                self.handle_message_actions_dialog_key(KeyCode::Up);
                            }
                            DialogType::UndoList { .. } => {
                                self.handle_undo_dialog_key(KeyCode::Up);
                            }
                            DialogType::QueueActions { .. } => {
                                self.handle_queue_actions_dialog_key(KeyCode::Up);
                            }
                            DialogType::StationList { .. } => {
                                self.handle_station_dialog_key(KeyCode::Up);
                            }
                            #[cfg(feature = "speak")]
                            DialogType::VoiceList { .. } => {
                                self.handle_voice_dialog_key(KeyCode::Up);
                            }
                            _ => {}
                        }
                    } else if self.sidebar_focused
                        && matches!(self.left_panel, Mode::History)
                        && self.sidebar.open
                        && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
                        && x < LEFT_PANEL_WIDTH
                        && self.state.status == crate::types::SessionStatus::Idle
                    {
                        if self.native_history.source.is_some()
                            && matches!(self.left_panel, Mode::History)
                        {
                            self.native_history
                                .view
                                .select_prev(self.native_history.rows.len());
                        } else {
                            self.sidebar.select_prev(self.state.session_summaries.len());
                        }
                    } else if self.sidebar_focused
                        && matches!(self.left_panel, Mode::Explorer)
                        && self.sidebar.open
                        && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
                        && x < LEFT_PANEL_WIDTH
                    {
                        // Explorer navigation works while the agent runs:
                        // it is pure UI, it never touches the session.
                        if let Some(explorer) = &mut self.file_explorer {
                            explorer.select_prev();
                        }
                    } else if matches!(self.mode(), AppMode::Session) && self.is_in_right_panel(x) {
                        self.state.right_panel.scroll_up_at(y, 3);
                    } else if matches!(self.mode(), AppMode::Session)
                        && self.question_dialog.visible
                    {
                        // Region-routed: over the options it walks focus
                        // through them, elsewhere it scrolls the text.
                        let area = self.question_dialog_area();
                        self.question_dialog.handle_wheel(y, area, false);
                    } else if matches!(self.mode(), AppMode::Session) {
                        self.session_view.scroll_by(-1.0);
                    } else if matches!(self.mode(), AppMode::InternalTools) {
                        self.internal_tools_view.select_prev();
                    } else if matches!(self.mode(), AppMode::Router) {
                        match self.router_view.focus {
                            FocusTarget::Fallbacks => self.router_view.select_prev_fallback(),
                            FocusTarget::Models => {
                                let all_models = self.collect_cached_models();
                                self.router_view.select_prev(&all_models);
                            }
                            FocusTarget::PromptCorrectorModels => {
                                let all_models = self.collect_cached_models();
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
                    } else if matches!(self.mode(), AppMode::AddProvider) {
                        self.add_provider_view.select_prev();
                    } else if matches!(self.mode(), AppMode::Settings) {
                        self.settings_view.select_prev(20, &self.setup);
                    } else if matches!(self.mode(), AppMode::Download) {
                        self.download_view.select_prev();
                    } else if self.try_rag_scroll_up() {
                    }
                    return Ok(true);
                }
                MouseEventType::ScrollDown => {
                    if let Some(d) = self.dialog.current_mut() {
                        match &d.dialog_type {
                            DialogType::ModelList { .. } => {
                                self.handle_model_dialog_key(KeyCode::Down);
                            }
                            DialogType::ReasoningList { .. } => {
                                self.handle_reasoning_dialog_key(KeyCode::Down);
                            }
                            DialogType::ThemeList { .. } => {
                                self.handle_theme_dialog_key(KeyCode::Down);
                            }
                            DialogType::ToolCallList { .. } => {
                                self.handle_tool_call_dialog_key(KeyCode::Down);
                            }
                            DialogType::SpinnerList { .. } => {
                                self.handle_spinner_dialog_key(KeyCode::Down);
                            }
                            DialogType::AgentConfigList { .. } => {
                                self.handle_agent_config_dialog_key(KeyCode::Down);
                            }
                            DialogType::CheckupModelList { .. } => {
                                self.handle_checkup_model_dialog_key(KeyCode::Down);
                            }
                            DialogType::MessageActions { .. } => {
                                self.handle_message_actions_dialog_key(KeyCode::Down);
                            }
                            DialogType::UndoList { .. } => {
                                self.handle_undo_dialog_key(KeyCode::Down);
                            }
                            DialogType::QueueActions { .. } => {
                                self.handle_queue_actions_dialog_key(KeyCode::Down);
                            }
                            DialogType::StationList { .. } => {
                                self.handle_station_dialog_key(KeyCode::Down);
                            }
                            #[cfg(feature = "speak")]
                            DialogType::VoiceList { .. } => {
                                self.handle_voice_dialog_key(KeyCode::Down);
                            }
                            _ => {}
                        }
                    } else if self.sidebar_focused
                        && matches!(self.left_panel, Mode::History)
                        && self.sidebar.open
                        && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
                        && x < LEFT_PANEL_WIDTH
                        && self.state.status == crate::types::SessionStatus::Idle
                    {
                        if self.native_history.source.is_some()
                            && matches!(self.left_panel, Mode::History)
                        {
                            self.native_history
                                .view
                                .select_next(self.native_history.rows.len());
                        } else {
                            self.sidebar.select_next(self.state.session_summaries.len());
                        }
                    } else if self.sidebar_focused
                        && matches!(self.left_panel, Mode::Explorer)
                        && self.sidebar.open
                        && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
                        && x < LEFT_PANEL_WIDTH
                    {
                        if let Some(explorer) = &mut self.file_explorer {
                            explorer.select_next();
                        }
                    } else if matches!(self.mode(), AppMode::Session) && self.is_in_right_panel(x) {
                        self.state.right_panel.scroll_down_at(y, 3);
                    } else if matches!(self.mode(), AppMode::Session)
                        && self.question_dialog.visible
                    {
                        // Region-routed: over the options it walks focus
                        // through them, elsewhere it scrolls the text.
                        let area = self.question_dialog_area();
                        self.question_dialog.handle_wheel(y, area, true);
                    } else if matches!(self.mode(), AppMode::Session) {
                        self.session_view.scroll_by(1.0);
                    } else if matches!(self.mode(), AppMode::InternalTools) {
                        self.internal_tools_view.select_next();
                    } else if matches!(self.mode(), AppMode::Router) {
                        match self.router_view.focus {
                            FocusTarget::Fallbacks => self.router_view.select_next_fallback(),
                            FocusTarget::Models => {
                                let all_models = self.collect_cached_models();
                                self.router_view.select_next(&all_models);
                            }
                            FocusTarget::PromptCorrectorModels => {
                                let all_models = self.collect_cached_models();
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
                    } else if matches!(self.mode(), AppMode::AddProvider) {
                        self.add_provider_view.select_next();
                    } else if matches!(self.mode(), AppMode::Settings) {
                        self.settings_view.select_next(20, &self.setup);
                    } else if matches!(self.mode(), AppMode::Download) {
                        self.download_view.select_next();
                    } else if self.try_rag_scroll_down() {
                    }
                    return Ok(true);
                }
                _ => {}
            }
        }

        // Model picker hover owns its non-release events too. The regular
        // dialog click dispatch below intentionally runs only on release, so
        // without this path the model highlight could never follow the mouse.
        // The /agents config box and the voice picker ride the same contract
        // (their row highlight follows the mouse through the shared
        // list-dialog component).
        if matches!(
            event_type,
            MouseEventType::Move | MouseEventType::Drag | MouseEventType::Down
        ) && self.dialog.current().is_some_and(|d| match &d.dialog_type {
            DialogType::ModelList { .. }
            | DialogType::AgentConfigList { .. }
            | DialogType::StationList { .. } => true,
            #[cfg(feature = "speak")]
            DialogType::VoiceList { .. } => true,
            _ => false,
        }) {
            let area = self.terminal_size();
            self.dialog.handle_mouse(&mouse, area, &self.theme);
            return Ok(true);
        }

        // Flat-list route pickers (Internal Tools, ADD Provider) own their
        // non-release hover events too - same contract as the model picker
        // above: the regular dispatch below runs only on release, so without
        // this path the row highlight could never follow the mouse.
        if matches!(
            event_type,
            MouseEventType::Move | MouseEventType::Drag | MouseEventType::Down
        ) && !self.dialog.visible()
            && matches!(self.mode(), AppMode::InternalTools | AppMode::AddProvider)
        {
            // The bool result is intentionally discarded: a Move that misses
            // the list simply keeps the current selection.
            let _ = match self.mode() {
                AppMode::InternalTools => {
                    let area = self.internal_tools_mouse_area();
                    self.internal_tools_view.follow_hover(&mouse, area)
                }
                AppMode::AddProvider => {
                    let area = self.add_provider_mouse_area();
                    self.add_provider_view.follow_hover(&mouse, area)
                }
                _ => false,
            };
            return Ok(true);
        }

        // Right-button presses on the open left panel belong to it too:
        // the explorer opens its context menu on the row under the pointer.
        // The block below returns early for every non-left-Up event, so
        // without this route a right click could never reach its row.
        if event_type == MouseEventType::Down
            && button == MouseButton::Right
            && !dialog_box_open
            && matches!(self.left_panel, Mode::Explorer)
            && self.is_over_open_sidebar(x)
        {
            self.sidebar_focused = true;
            if self.dispatch_sidebar_up(button, x, y, modifiers) {
                return Ok(true);
            }
        }

        // Only handle left-click UP events (standard "click" action)
        // Exception: mouse wheel scroll events should be handled for dialogs
        if event_type != MouseEventType::Up || button != MouseButton::Left {
            // Forward scroll events to dialogs (especially Shortcuts dialog)
            if matches!(
                event_type,
                MouseEventType::ScrollUp | MouseEventType::ScrollDown
            ) && self.dialog.visible()
            {
                let area = self.terminal_size();
                self.dialog.handle_mouse(&mouse, area, &self.theme);
                return Ok(true);
            }
            // Hover tracking for user messages and pending-queue rows
            // (opencode-style highlight). Moving over the left panel clears any
            // leftover chat highlight instead of leaving it "lit".
            if matches!(event_type, MouseEventType::Move) {
                // Router mode: remember the cursor so the block under it
                // lightens on the next frame (see `RouterView::update_hover`).
                // Cleared while a dialog owns the input surface so no block
                // stays lit behind the overlay.
                if matches!(self.mode(), AppMode::Router) {
                    if self.dialog.visible() {
                        self.router_view.clear_hover();
                    } else {
                        self.router_view.update_hover(x, y);
                    }
                }
                if matches!(event_type, MouseEventType::Move)
                    && matches!(self.mode(), AppMode::Session)
                    && !self.dialog.visible()
                    && !self.question_dialog.visible
                {
                    if self.is_over_open_sidebar(x) {
                        self.session_view.clear_hover();
                        self.hovered_queue_row = None;
                        self.state.right_panel.clear_hint_hover();
                        // LIST: cursor movement follows the selection (the
                        // same hover-follow contract as the subagent list,
                        // the model picker and the internal-tools list). A
                        // miss keeps the current selection; hover never
                        // switches, deletes, expands, or opens anything.
                        self.follow_left_panel_hover(&mouse);
                    } else if matches!(self.mode(), AppMode::Session) && self.is_in_right_panel(x) {
                        // The cursor is over the right panel, not chat content:
                        // clear any leftover chat highlight.
                        self.session_view.clear_hover();
                        self.hovered_queue_row = None;
                        // Subagent LIST: cursor movement follows the selection
                        // (the same hover-follow contract as the model picker
                        // and the internal-tools list).
                        self.state.right_panel.subagent_list_hover_at(y);
                        // Corner hints (f1/f2/f3/f4) light white under the
                        // cursor - hover focus, equal for every hint.
                        self.state.right_panel.set_hint_hover(x, y);
                    } else if let Some(split) = self.agents_split.as_mut() {
                        // The /agents split owns the session surface: the
                        // chat's hover must never stay lit under the panes,
                        // and the input-box hover (the click cue) is the
                        // split's own contract.
                        self.session_view.clear_hover();
                        let _changed = split.update_hover(x, y);
                    } else {
                        // The cursor left the right panel: no hint stays lit.
                        self.state.right_panel.clear_hint_hover();
                        let session_area = self.session_viewport_area();
                        self.session_view.update_hover(
                            x,
                            y,
                            session_area,
                            &self.state,
                            &self.config,
                        );
                        // Hover tracking for the pending queued rows above the prompt.
                        self.hovered_queue_row =
                            if self.state.status == crate::types::SessionStatus::Idle {
                                match self.compute_pending_queues_area() {
                                    Some(area)
                                        if x >= area.x
                                            && x < area.right()
                                            && y >= area.y
                                            && y < area.bottom() =>
                                    {
                                        // Map the hovered visual row onto the
                                        // MESSAGE that owns it (the layout
                                        // carries each message's own padding
                                        // rows, and pads resolve to their
                                        // owner too). Hovering any row of a
                                        // message highlights its whole band.
                                        let row = (y - area.y) as usize;
                                        self.state.current_pending_queues().and_then(|q| {
                                            App::pending_queue_layout(q, area.width)
                                                .get(row)
                                                .map(|entry| entry.owner())
                                        })
                                    }
                                    _ => None,
                                }
                            } else {
                                None
                            };
                    }
                }
            }
            // Left-panel follow for routes WITHOUT a session surface
            // (home): the left panel overlays every route, but the
            // Session-gated hover block above never fires there - without
            // this the same lists follow the cursor in session and ignore
            // it on home. Same contract: a miss keeps the current
            // selection, hover never switches, deletes, expands, or opens
            // anything.
            if matches!(event_type, MouseEventType::Move)
                && !matches!(self.mode(), AppMode::Session)
                && self.is_over_open_sidebar(x)
                && !self.dialog.visible()
                && !self.question_dialog.visible
            {
                self.follow_left_panel_hover(&mouse);
            }
            return Ok(true);
        }

        // Header back button - invoke the same Esc pipeline used by the
        // keyboard so every route keeps its existing return/close behavior.
        // Handle on release so one click cannot execute Esc twice (Down + Up).
        if event_type == MouseEventType::Up
            && button == MouseButton::Left
            && self.back_link_area.is_some_and(|link_area| {
                x >= link_area.x
                    && x < link_area.right()
                    && y >= link_area.y
                    && y < link_area.bottom()
            })
        {
            self.process_key_event(crossterm::event::KeyEvent::new(
                KeyCode::Esc,
                KeyModifiers::NONE,
            ))?;
            return Ok(true);
        }

        // ⧉ copy button of a copyable toast (e.g. the update announcement) -
        // copy the payload to the clipboard. Toasts render on top of all
        // chrome, so their button outranks the links below in z-order; the
        // toast's own lifetime clears the hitbox when it is dismissed.
        if let Some(text) = self.toast_state.copy_button_hit(x, y) {
            let copied = crate::util::selection::copy_to_clipboard(&text);
            use crate::ui::toast::{ToastOptions, ToastVariant};
            self.toast_state.show(ToastOptions {
                title: None,
                message: if copied {
                    "Command copied to clipboard".to_string()
                } else {
                    "Clipboard write unavailable".to_string()
                },
                variant: if copied {
                    ToastVariant::Success
                } else {
                    ToastVariant::Warning
                },
                duration_ms: 2500,
            });
            return Ok(true);
        }

        // Session footer's update button (`v0.1.2` in `v0.1.1 → v0.1.2`) -
        // run the release install pipeline.
        // Guarded by dialog visibility: this click INSTALLS software and
        // closes the app, so it must never fire through a modal dialog
        // (the header links above are inert by comparison).
        if let Some(link_area) = self.footer_update_area
            && !self.dialog.visible()
            && x >= link_area.x
            && x < link_area.right()
            && y >= link_area.y
            && y < link_area.bottom()
        {
            self.click_footer_update();
            return Ok(true);
        }

        // 1. Dialogs (highest z-order)
        if self.dialog.visible() {
            let area = self.terminal_size();
            match self.dialog.handle_mouse(&mouse, area, &self.theme) {
                DialogAction::Confirmed if self.is_confirm_dialog_visible() => {
                    if let Some((message_id, allowed)) =
                        self.dialog.current().and_then(|d| match &d.confirm_action {
                            ConfirmAction::NativeSnapshotRestore { message_id } => {
                                Some((message_id.clone(), d.selected == 0))
                            }
                            _ => None,
                        })
                    {
                        self.resolve_native_snapshot_confirm(&message_id, allowed);
                        return Ok(true);
                    }
                    if let Some(d) = self.dialog.current() {
                        if d.confirm_action == ConfirmAction::TelemetryConsent {
                            let allowed = d.selected == 0;
                            self.resolve_telemetry_consent(allowed);
                            return Ok(true);
                        }
                        if d.selected == 0 {
                            // Confirm stacked over the provider-key picker:
                            // "forget key" resolves (and pops) itself.
                            if self.resolve_forget_key_confirmation() {
                                return Ok(true);
                            }
                            match self.pending_delete.take() {
                                Some(PendingSessionDelete::One(session_id)) => {
                                    self.delete_session(&session_id);
                                }
                                Some(PendingSessionDelete::AllOfCwd(ids)) => {
                                    self.delete_catalog_sessions(ids);
                                }
                                Some(PendingSessionDelete::File(path)) => {
                                    self.delete_explorer_path(&path);
                                }
                                None if self.handle_rag_confirm_delete() => {}
                                None => {
                                    self.should_quit = true;
                                }
                            }
                        } else {
                            self.pending_delete = None;
                            self.clear_rag_pending_state();
                        }
                        self.dialog.pop();
                    }
                    return Ok(true);
                }
                DialogAction::Login => {
                    // The API-key dialog's Login button: swap the box for
                    // the device sign-in display and start the background
                    // flow. The provider comes from the dialog's own state -
                    // nothing else in the stack carries it. The shared
                    // entry keeps click and Tab on one code path.
                    if let Some(d) = self.dialog.current()
                        && let DialogType::ApiKeyInput { provider, .. } = &d.dialog_type
                    {
                        let provider = provider.clone();
                        self.begin_device_login(&provider);
                    }
                    return Ok(true);
                }
                DialogAction::CopyCode => {
                    // The device sign-in box's code row: copy the user code
                    // so the paste at the verification URL is one click.
                    if let Some(d) = self.dialog.current()
                        && let DialogType::DeviceLogin {
                            phase:
                                crate::ui::dialogs::DeviceLoginPhase::Authorizing { user_code, .. },
                            ..
                        } = &d.dialog_type
                    {
                        let copied = crate::util::selection::copy_to_clipboard(user_code);
                        use crate::ui::toast::{ToastOptions, ToastVariant};
                        self.toast_state.show(ToastOptions {
                            title: None,
                            message: if copied {
                                "Device code copied to clipboard".to_string()
                            } else {
                                "Clipboard write unavailable".to_string()
                            },
                            variant: if copied {
                                ToastVariant::Success
                            } else {
                                ToastVariant::Warning
                            },
                            duration_ms: 2500,
                        });
                    }
                    return Ok(true);
                }
                DialogAction::Confirmed => {
                    if let Some(d) = self.dialog.current() {
                        match &d.dialog_type {
                            DialogType::ThemeList { .. } => {
                                self.apply_filtered_theme_preview();
                                self.theme_dialog_original = None;
                                // Persist theme choice from the dialog selection
                                let filtered = self.theme_dialog_filtered();
                                if let Some(d) = self.dialog.current() {
                                    let sel = d.selected.min(filtered.len().saturating_sub(1));
                                    if sel < filtered.len() {
                                        self.setup.appearance.theme = filtered[sel].clone();
                                        self.setup.save();
                                    }
                                }
                            }
                            DialogType::ModelList { .. } => {
                                let selection =
                                    if let DialogType::ModelList { models, filter, .. } =
                                        &d.dialog_type
                                    {
                                        App::model_dialog_flat_entries(models, filter)
                                            .get(d.selected)
                                            .map(|entry| {
                                                (entry.model.clone(), entry.provider.clone())
                                            })
                                    } else {
                                        None
                                    };
                                if let Some((model, provider)) = selection {
                                    // Applies the model - or pushes the reasoning
                                    // sub-dialog when the model supports it.
                                    self.confirm_model_entry(&model, &provider);
                                }
                                // confirm_model_entry pops the dialog itself (or
                                // stacked a reasoning dialog on top) - skip the
                                // unconditional pop below in that case.
                                return Ok(true);
                            }
                            DialogType::ReasoningList { .. } => {
                                self.handle_reasoning_dialog_key(KeyCode::Enter);
                                return Ok(true);
                            }
                            DialogType::ToolCallList { .. } => {
                                self.handle_tool_call_dialog_key(KeyCode::Enter);
                                return Ok(true);
                            }
                            DialogType::SpinnerList { .. } => {
                                self.handle_spinner_dialog_key(KeyCode::Enter);
                                return Ok(true);
                            }
                            DialogType::AgentConfigList { .. } => {
                                self.confirm_agent_config_from_mouse();
                                return Ok(true);
                            }
                            DialogType::StationList { .. } => {
                                self.handle_station_dialog_key(KeyCode::Enter);
                                return Ok(true);
                            }
                            #[cfg(feature = "speak")]
                            DialogType::VoiceList { .. } => {
                                self.handle_voice_dialog_key(KeyCode::Enter);
                                return Ok(true);
                            }
                            DialogType::CheckupModelList { .. } => {
                                self.handle_checkup_model_dialog_key(KeyCode::Enter);
                                return Ok(true);
                            }
                            DialogType::MessageActions {
                                message_id,
                                is_user_message,
                                has_diff,
                                pane_action,
                                ..
                            } => {
                                let max_options = (usize::from(*is_user_message) * 2 + 1)
                                    + 2 * usize::from(*has_diff);
                                let selected = d.selected.min(max_options - 1);
                                let action = App::message_action_index(
                                    selected,
                                    *is_user_message,
                                    *has_diff,
                                );
                                // Copy EVERYTHING out of the immutable
                                // `d` borrow before popping the dialog.
                                let message_id = message_id.clone();
                                let pane_action = *pane_action;
                                self.dialog.pop();
                                match pane_action {
                                    Some((pane, timeline_index, user_ordinal)) => {
                                        self.run_pane_message_action(
                                            action,
                                            pane,
                                            user_ordinal,
                                            timeline_index,
                                        );
                                    }
                                    None => self.run_message_action(action, &message_id),
                                }
                                return Ok(true);
                            }
                            DialogType::UndoList {
                                session_id,
                                versions,
                                pane,
                            } => {
                                let (session_id, versions, pane) =
                                    (session_id.clone(), versions.clone(), *pane);
                                let selected = d.selected.min(versions.len().saturating_sub(1));
                                self.dialog.pop();
                                let (label, _) = &versions[selected];
                                match pane {
                                    Some(pane) => self.restore_pane_checkpoint(pane, label),
                                    None => self.restore_undo_version(&session_id, label),
                                }
                                return Ok(true);
                            }
                            DialogType::QueueActions { queue, index, .. } => {
                                let options = crate::ui::dialogs::queue_action_options();
                                let action = options[d.selected.min(options.len() - 1)].0;
                                let (queue, index) = (*queue, *index);
                                self.dialog.pop();
                                self.run_queue_action(action, queue, index);
                                return Ok(true);
                            }
                            DialogType::ApiKeyInput { .. } | DialogType::LocalUrlInput { .. } => {
                                // Keep the dialog open when the input was
                                // rejected (e.g. invalid local URL) - matches
                                // the Enter-key behavior.
                                if self.save_text_input_dialog() {
                                    self.dialog.pop();
                                }
                                return Ok(true);
                            }
                            DialogType::ProviderKeyChoice { .. } => {
                                self.resolve_provider_key_choice();
                                return Ok(true);
                            }

                            _ => {}
                        }
                    }
                    self.dialog.pop();
                    return Ok(true);
                }
                DialogAction::Dismissed if self.is_telemetry_consent_visible() => {
                    // A click outside the consent box dismisses it; like Esc,
                    // that is a "No" - the box asks permission, so an
                    // accidental dismissal must never leave collection on.
                    self.resolve_telemetry_consent(false);
                    return Ok(true);
                }
                DialogAction::Dismissed => {
                    // The /agents config box dismissed by click: drop its
                    // dispatch context with the box (no restore semantics
                    // like the model/theme pickers - nothing to revert).
                    if self.is_agent_config_dialog_visible() {
                        self.agent_config_edit = None;
                        self.confidence_edit = None;
                        self.manager_scope_edit = None;
                        self.primary_harness_choices = None;
                        self.issues_setting_choices = None;
                        self.dialog.pop();
                        return Ok(true);
                    }
                    // Reasoning sub-dialog dismissed (click outside): pop back
                    // to the model list, keeping the restore state intact.
                    if self.is_reasoning_dialog_visible() {
                        self.dialog.pop();
                        return Ok(true);
                    }
                    // Restore original if needed
                    if self.is_theme_dialog_visible()
                        && let Some(ref orig) = self.theme_dialog_original
                        && let Some(t) = self.theme_registry.get(orig)
                    {
                        self.theme = t.clone();
                        self.config.theme_gen += 1;
                    }
                    if self.is_model_dialog_visible() {
                        self.restore_model_dialog();
                        return Ok(true);
                    }
                    self.theme_dialog_original = None;
                    self.model_dialog_original = None;
                    self.reasoning_dialog_original = None;
                    self.dialog.pop();
                    return Ok(true);
                }
                DialogAction::Consumed => {
                    // Selection changed, apply preview for theme dialog
                    if self.is_theme_dialog_visible() {
                        self.apply_filtered_theme_preview();
                    }
                    // A click on the MCP registration form moved the field
                    // focus / cursor: keep the accidental-close draft in
                    // sync (no-op for every other dialog).
                    self.sync_mcp_form_draft();
                    return Ok(true);
                }
                DialogAction::None => {}
            }
        }

        // 4. Question dialog (inline, between session and prompt)
        if self.question_dialog.visible && matches!(self.mode(), AppMode::Session) {
            // Same geometry as render (`session_main_area` + helper): a
            // left panel-only rect would admit clicks over the right panel and
            // mis-offset the hit-test against the drawn rows.
            let question_area = self.question_dialog_area();
            // Don't dispatch to question dialog if text selection is in progress
            if !self.mouse_drag_active && self.drag_selection.is_none() {
                let consumed = self.question_dialog.handle_mouse(&mouse, question_area);
                if consumed && self.question_dialog.submitted {
                    self.submit_question_dialog();
                } else if consumed && !self.question_dialog.visible {
                    self.dismiss_question_dialog(true);
                }
                return Ok(true);
            }
        }

        // 4b. Queue-choice dialog (inline, shown while the agent loop runs)
        if self.queue_choice_dialog.visible && matches!(self.mode(), AppMode::Session) {
            let area = self.terminal_size();
            let main_area = self.main_content_area(area);
            let footer_y = main_area.bottom().saturating_sub(1);
            let queue_choice_h = self
                .queue_choice_dialog
                .required_height(main_area.width.saturating_sub(4));
            let queue_choice_h = queue_choice_h.min(footer_y.saturating_sub(area.y + 1));
            let queue_choice_area_y = footer_y.saturating_sub(queue_choice_h);
            let queue_choice_area = Rect::new(
                main_area.x + 2,
                queue_choice_area_y,
                main_area.width.saturating_sub(4),
                queue_choice_h,
            );
            if !self.mouse_drag_active && self.drag_selection.is_none() {
                let consumed = self
                    .queue_choice_dialog
                    .handle_mouse(&mouse, queue_choice_area);
                if consumed && self.queue_choice_dialog.submitted {
                    self.commit_queue_choice();
                }
                return Ok(true);
            }
        }

        // 5b. Free-gateway recommendation dialog (inline, Session only -
        // every trigger lives in a session). The rect comes from
        // `free_gateway_dialog_area` - the SAME geometry render draws with
        // (`session_main_area` already handles the right-panel subtraction
        // per mode), so click rows and drawn rows can never disagree.
        if self.free_gateway_dialog.visible && self.gateway_dialog_route() {
            let rec_area = self.free_gateway_dialog_area();
            if !self.mouse_drag_active && self.drag_selection.is_none() {
                let consumed = self
                    .free_gateway_dialog
                    .handle_mouse(&mouse, rec_area, &self.theme);
                if consumed {
                    if self.free_gateway_dialog.submitted {
                        self.commit_gateway_choice();
                    } else if !self.free_gateway_dialog.visible {
                        self.restore_pending_gateway_message();
                        self.prompt_view.focus();
                    }
                    return Ok(true);
                }
            }
        }

        // 5. Permission dialog
        if self.permission_dialog.visible {
            let area = self.terminal_size();
            if let Some(action) = self
                .permission_dialog
                .handle_mouse(&mouse, area, &self.theme)
            {
                // A pending `agents_worktree` ask RESOLVES FIRST: while it
                // is parked, this box belongs to it (the ask is the
                // agent's, the answer is the user's, resolved App-side -
                // never sent into the main loop's `perm_tx`).
                if self.pending_worktree_confirmation.is_some() {
                    self.resolve_pending_worktree_permission(action);
                }
                return Ok(true);
            }
        }

        // 6. Left panel
        // Focus management: clicking the left panel focuses it for scroll;
        // clicking anywhere else unfocuses it.
        if matches!(event_type, MouseEventType::Down) || matches!(event_type, MouseEventType::Up) {
            self.sidebar_focused = self.sidebar.open
                && matches!(self.left_panel, Mode::History | Mode::Explorer)
                && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
                && x < LEFT_PANEL_WIDTH;
        }

        // A press that began in the chat must not act on the left panel when
        // released there (e.g. a text-selection drag): the explorer branch
        // would otherwise toggle directories or even launch the editor.
        let drag_started_in_chat = self.release_was_drag && !self.press_started_in_sidebar;
        if !drag_started_in_chat && self.dispatch_sidebar_up(button, x, y, modifiers) {
            return Ok(true);
        }

        // 6b. Pending queued-message rows (Queue Actions): clicking a row
        // opens the Edit/Delete/Copy box for that specific queued message
        // and grants the 5-second hold on the next effective message.
        if matches!(self.mode(), AppMode::Session)
            && !self.mouse_drag_active
            && self.drag_selection.is_none()
            && let Some(pending_area) = self.compute_pending_queues_area()
            && y >= pending_area.y
            && y < pending_area.bottom()
        {
            if let Some(queues) = self.state.current_pending_queues() {
                // Map the clicked visual row back to the message that owns it
                // using the same layout the renderer draws - including each
                // message's own padding rows, which resolve to their owner.
                let row = (y - pending_area.y) as usize;
                let Some((queue_idx, msg_idx)) =
                    App::pending_queue_layout(queues, pending_area.width)
                        .get(row)
                        .map(|entry| entry.owner())
                else {
                    return Ok(true);
                };
                let (queue, index, text) = if queue_idx == 0 {
                    match queues.next_loop.get(msg_idx) {
                        Some(text) => (QueueTarget::NextLoop, msg_idx, text.clone()),
                        None => return Ok(true),
                    }
                } else {
                    match queues.next_request.get(msg_idx) {
                        Some(text) => (QueueTarget::NextRequest, msg_idx, text.clone()),
                        None => return Ok(true),
                    }
                };
                self.open_queue_actions_for(queue, index, &text);
            }
            return Ok(true);
        }

        // 7. Session view (tool expand/collapse)
        if matches!(self.mode(), AppMode::Session) {
            let was_drag = std::mem::take(&mut self.mouse_up_was_drag);
            let session_area = self.session_viewport_area();
            if !was_drag
                && self
                    .session_view
                    .handle_mouse(&mouse, session_area, &self.state, &self.config)
            {
                if let Some(message_id) = self.session_view.pending_message_action.take() {
                    let session = self.state.current_session();
                    // Any USER message offers Revert/Fork (append-only context
                    // makes the mapping valid for the whole timeline) - legacy
                    // rule was "last user message only". Assistant messages
                    // keep Copy-only.
                    let is_user_message = session
                        .and_then(|s| s.messages.iter().find(|m| m.id == message_id))
                        .is_some_and(|m| m.role == crate::types::MessageRole::User);

                    let preview = session
                        .and_then(|s| s.messages.iter().find(|m| m.id == message_id))
                        .map(super::message_prompt_text)
                        .unwrap_or_default();
                    let preview = super::dialog_preview_text(&preview);
                    let has_diff =
                        session.is_some_and(morpheus::session::native_history::is_native_session);
                    self.dialog.replace(DialogType::MessageActions {
                        message_id,
                        preview,
                        is_user_message,
                        has_diff,
                        // The chat's own path: the action keys by message_id.
                        pane_action: None,
                    });
                    self.session_view.hovered_msg_idx = None;
                }
                return Ok(true);
            }
        }

        // 8c. Router view - the prompt-correction fields own their mouse
        // rows before the existing agent-loop fallback router sees a click.
        if matches!(self.mode(), AppMode::Router) && !self.dialog.visible() {
            let area = self.terminal_size();
            let main_area = self.session_main_area(area).main;
            // Match `App::render` exactly: the router starts ON the header
            // row (its tab buttons share the line with the "← esc" hint) and
            // reserves the footer row and the router's final spacer row.
            let router_area = Rect::new(
                main_area.x,
                main_area.y,
                main_area.width,
                main_area.height.saturating_sub(3),
            );
            let all_models = self.collect_cached_models();
            if event_type == MouseEventType::Up
                && button == MouseButton::Left
                && let Some(action) =
                    self.router_view
                        .handle_prompt_corrector_mouse(&all_models, &mouse, router_area)
            {
                match action {
                    crate::routes::router::PromptCorrectorAction::Changed => {
                        fallback::save_prompt_corrector_fallbacks(
                            &mut self.setup,
                            &self.router_view.prompt_corrector_fallbacks,
                        );
                    }
                    crate::routes::router::PromptCorrectorAction::Selected => {
                        self.toast_state.show(ToastOptions {
                            title: Some("Backspace to remove".into()),
                            message: "Select an item and press Backspace".into(),
                            variant: ToastVariant::Info,
                            duration_ms: 3000,
                        });
                    }
                    crate::routes::router::PromptCorrectorAction::Consumed => {}
                }
                return Ok(true);
            }
            if event_type == MouseEventType::Up
                && button == MouseButton::Left
                && let Some(action) = self
                    .router_view
                    .handle_issue_fallback_mouse(&mouse, router_area)
            {
                match action {
                    crate::routes::router::IssueFallbackAction::Changed => {
                        fallback::save_issue_fallbacks(
                            &mut self.setup,
                            &self.router_view.issue_fallbacks,
                        );
                    }
                    crate::routes::router::IssueFallbackAction::Selected => {
                        self.toast_state.show(ToastOptions {
                            title: Some("Backspace to remove".into()),
                            message: "Select an item and press Backspace".into(),
                            variant: ToastVariant::Info,
                            duration_ms: 3000,
                        });
                    }
                    crate::routes::router::IssueFallbackAction::Consumed => {}
                }
                return Ok(true);
            }
            if self
                .router_view
                .handle_mouse(&all_models, &mouse, router_area)
            {
                fallback::save_fallbacks(&mut self.setup, &self.router_view.fallbacks);
                if self.router_view.focus == FocusTarget::Fallbacks
                    && !self.router_view.fallbacks.is_empty()
                {
                    use crate::ui::toast::{ToastOptions, ToastVariant};
                    self.toast_state.show(ToastOptions {
                        title: Some("Backspace to remove".into()),
                        message: "Select an item and press Backspace".into(),
                        variant: ToastVariant::Info,
                        duration_ms: 3000,
                    });
                }
                return Ok(true);
            }
        }

        // 8a. Settings view - mouse click on a setting row toggles it
        if matches!(self.mode(), AppMode::Settings) && !self.dialog.visible() {
            let settings_area = self.settings_route_area(self.terminal_size());
            if let Some(clicked_idx) =
                self.settings_view
                    .handle_mouse(&mouse, settings_area, &self.setup)
            {
                self.settings_view.selection.selected_index = clicked_idx;
                match self
                    .settings_view
                    .activate_mouse(&mouse, settings_area, &mut self.setup)
                {
                    Some(crate::routes::settings::SettingsAction::OpenSummarizationModel {
                        index,
                    }) => {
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
                    Some(crate::routes::settings::SettingsAction::VoiceAutoToggled) => {
                        // The switch has an in-memory mirror: without this
                        // the turn-end hook keeps the old mode until a
                        // restart.
                        self.speech.set_auto_generate(self.setup.tts.auto_generate);
                        self.setup.save();
                    }
                    Some(crate::routes::settings::SettingsAction::LspToggled) => {
                        morpheus::harness::lsp::set_lsp_enabled(self.setup.lsp);
                        self.state.lsp_available = self.setup.lsp;
                        // Disabling is the one user-driven invalidation: drop
                        // the visible servers now instead of waiting for the
                        // next turn.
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
                    Some(crate::routes::settings::SettingsAction::OpenCacheInput { setting }) => {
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
                    #[cfg(not(feature = "speak"))]
                    Some(crate::routes::settings::SettingsAction::OpenVoicePicker) => {}
                    Some(crate::routes::settings::SettingsAction::OpenSpeechInput(setting)) => {
                        self.open_speech_input(setting);
                    }
                    Some(crate::routes::settings::SettingsAction::OpenAllowlistInput { list }) => {
                        self.open_allowlist_input(list);
                    }
                    #[cfg(feature = "onnx")]
                    Some(crate::routes::settings::SettingsAction::OpenCheckupModelDialog) => {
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
                    Some(crate::routes::settings::SettingsAction::RemoveSelected) => {
                        if self.release_was_drag
                            && matches!(
                                crate::routes::settings::selectable_rows(&self.setup)
                                    .get(clicked_idx),
                                Some(crate::routes::settings::SettingsRow::AllowlistEntry {
                                    list: crate::ui::dialogs::Allowlist::GitHub,
                                    ..
                                })
                            )
                        {
                            return Ok(true);
                        }
                        self.remove_selected_settings_entry();
                    }
                    Some(crate::routes::settings::SettingsAction::TelemetryToggled) => {
                        // Consent persisted; the facade re-resolves it
                        // (env override + CI hard-off) on next launch.
                        self.setup.save();
                        self.toast_restart_required("Telemetry");
                    }
                    Some(crate::routes::settings::SettingsAction::OpenMcpForm) => {
                        self.open_mcp_form();
                    }
                    Some(crate::routes::settings::SettingsAction::OpenAcpFormFor { index }) => {
                        self.open_acp_form(index);
                    }
                    Some(crate::routes::settings::SettingsAction::OpenProviderFormFor {
                        index,
                    }) => {
                        self.open_provider_form(index);
                    }
                    Some(crate::routes::settings::SettingsAction::OpenDefaultStationPicker) => {
                        self.open_default_station_dialog();
                    }
                    Some(crate::routes::settings::SettingsAction::OpenStationFormFor { index }) => {
                        self.open_station_form(index);
                    }
                    None => {}
                }
                return Ok(true);
            }
        }

        if matches!(self.mode(), AppMode::Download)
            && !self.dialog.visible()
            && self.handle_download_mouse(x, y)
        {
            return Ok(true);
        }

        // 8b. Internal Tools view - mouse click on a tool row toggles it
        if matches!(self.mode(), AppMode::InternalTools) && !self.dialog.visible() {
            let tools_area = self.internal_tools_mouse_area();
            if let Some(clicked_idx) = self.internal_tools_view.handle_mouse(&mouse, tools_area) {
                self.internal_tools_view.selection.selected_index = clicked_idx;
                let cwd = self.state.working_directory.clone();
                crate::routes::tools::toggle_entry(
                    &mut self.internal_tools_view,
                    &mut self.setup,
                    &cwd,
                );
                return Ok(true);
            }
        } // 8ba. Rag view - mouse click on DB list row or Create DB button
        if self.handle_rag_mouse_click(&mouse) {
            return Ok(true);
        }

        // 8c. AddProvider view - mouse click on a provider row opens API key input
        if matches!(self.mode(), AppMode::AddProvider) && !self.dialog.visible() {
            let tools_area = self.add_provider_mouse_area();
            if let Some(clicked_idx) = self.add_provider_view.handle_mouse(&mouse, tools_area) {
                self.add_provider_view.selection.selected_index = clicked_idx;
                if let Some(entry) = self.add_provider_view.selected_provider() {
                    self.open_provider_dialog(&entry);
                }
                return Ok(true);
            }
        }

        // 9. Prompt area - click/drag to focus and select text
        if matches!(self.mode(), AppMode::Session)
            && let Some(prompt_area) = self.compute_prompt_area()
        {
            if x >= prompt_area.x
                && x < prompt_area.right()
                && y >= prompt_area.y
                && y < prompt_area.bottom()
            {
                self.prompt_view.focus();
                self.prompt_view.note_activity();
                return Ok(true);
            }
            // Click outside prompt → blur for scroll mode
            self.prompt_view.blur();
        }

        Ok(true)
    }

    /// Hit-test area of the ADD Provider route - the single source of truth
    /// shared by the hover-follow path and the click path, so both agree with
    /// what the render drew (the route occupies everything below the header).
    fn add_provider_mouse_area(&self) -> Rect {
        let area = self.terminal_size();
        let main_area = self.main_content_area(area);
        Rect::new(
            main_area.x,
            area.y + 1,
            main_area.width,
            main_area.height.saturating_sub(3),
        )
    }

    /// Hit-test area of the Internal Tools route - the same shared-geometry
    /// contract as [`Self::add_provider_mouse_area`]: one rect for hover and
    /// click so both agree with what the render drew.
    fn internal_tools_mouse_area(&self) -> Rect {
        let area = self.terminal_size();
        let main_area = self.main_content_area(area);
        Rect::new(
            main_area.x,
            area.y + 1,
            main_area.width,
            main_area.height.saturating_sub(4),
        )
    }

    /// Geometry of the inline question dialog - the single source of truth
    /// shared by the wheel arms, the click path and `render.rs`, so region
    /// routing always agrees with what is drawn. Only meaningful while
    /// `question_dialog.visible`: render then hides the prompt, pending
    /// queues and spinner, which is exactly the layout assumed here.
    pub(crate) fn question_dialog_area(&self) -> Rect {
        let area = self.terminal_size();
        // The same content area render uses (open left panel AND right panel
        // subtracted) so the rect always matches the drawn geometry - a
        // left panel-only main area would draw and hit-test over the panel.
        let main_area = self.session_main_area(area).main;
        // When question dialog is visible, prompt is hidden (like OpenCode)
        let footer_y = main_area.bottom().saturating_sub(1);
        let prompt_h = if self.question_dialog.visible {
            0
        } else {
            let prompt_budget = footer_y
                .saturating_sub(area.y + 1)
                .saturating_sub(MIN_PROMPT_RESERVE_ROWS);
            self.prompt_view
                .required_height(main_area.width.saturating_sub(4), prompt_budget)
        };
        let question_h = self
            .question_dialog
            .required_height(main_area.width.saturating_sub(4));
        let prompt_area_y = footer_y.saturating_sub(prompt_h);
        let question_h = question_h.min(prompt_area_y.saturating_sub(area.y + 1));
        let question_area_y = prompt_area_y.saturating_sub(question_h);
        Rect::new(
            main_area.x + 2,
            question_area_y,
            main_area.width.saturating_sub(4),
            question_h,
        )
    }

    /// Whether the point lies inside the free-gateway dialog's DRAWN rect
    /// (visible + routed + within `free_gateway_dialog_area`). Shared by the
    /// press/drag arms so a press on ANY cell of the box - copyable or not -
    /// is consumed by the box and never reaches the chat underneath. A
    /// MODAL stacked on top owns the input first: the box can stay visible
    /// underneath another dialog, and its hit-test must not steal presses
    /// from the modal that actually covers the screen.
    pub(crate) fn gateway_dialog_contains(&self, x: u16, y: u16) -> bool {
        self.free_gateway_dialog.visible
            && self.gateway_dialog_route()
            && !self.dialog.visible()
            && {
                let ga = self.free_gateway_dialog_area();
                x >= ga.x && x < ga.x + ga.width && y >= ga.y && y < ga.y + ga.height
            }
    }

    /// Whether an in-flight mouse drag BELONGS to the free-gateway dialog:
    /// it was anchored inside the box, so it must never spill into the
    /// chat's drag selection - even when the cursor crosses gap rows,
    /// padding or leaves the rect mid-drag (the hit-test yields `None`
    /// there and the extension just pauses). NOT the same check as
    /// [`Self::gateway_dialog_contains`] (which tests a point): this one
    /// tests drag ownership and deliberately ignores the cursor position.
    /// A modal that opened mid-drag takes over: ownership yields so the
    /// modal's own dispatch handles the gesture.
    pub(crate) fn gateway_dialog_owns_drag(&self) -> bool {
        self.free_gateway_dialog.visible
            && self.gateway_dialog_route()
            && !self.dialog.visible()
            && self.free_gateway_dialog.has_selection_anchor()
    }

    /// Rect of the free-gateway recommendation dialog, using the SAME
    /// geometry the renderer draws with (shared content area, prompt hidden
    /// while the box is up). Selection hit-tests read this, so clicks always
    /// land on the rows that were actually drawn.
    pub(crate) fn free_gateway_dialog_area(&self) -> Rect {
        let area = self.terminal_size();
        let main_area = self.session_main_area(area).main;
        let footer_y = main_area.bottom().saturating_sub(1);
        // Prompt is hidden while the dialog is visible (like OpenCode).
        let rec_h = self
            .free_gateway_dialog
            .required_height(main_area.width.saturating_sub(4));
        let rec_h = rec_h.min(footer_y.saturating_sub(area.y + 1));
        let rec_area_y = footer_y.saturating_sub(rec_h);
        Rect::new(
            main_area.x + 2,
            rec_area_y,
            main_area.width.saturating_sub(4),
            rec_h,
        )
    }

    /// Cursor-follow for whichever list is active in the open left panel:
    /// the session list moves its selection onto the row under the pointer
    /// (only while idle), the explorer always does (it is pure UI). A miss
    /// keeps the current selection.
    fn follow_left_panel_hover(&mut self, mouse: &MouseEvent) {
        let sidebar_area = Rect::new(0, 0, LEFT_PANEL_WIDTH, self.terminal_height());
        match self.left_panel {
            Mode::History if self.native_history.source.is_some() => {
                self.native_history.view.follow_hover(
                    mouse,
                    sidebar_area,
                    &self.native_history.rows,
                    &self.state.status,
                );
            }
            Mode::History => {
                let status = self.session_navigation_status();
                let _ = self.sidebar.follow_hover(
                    mouse,
                    sidebar_area,
                    &self.state.session_summaries,
                    &status,
                );
            }
            Mode::Explorer => {
                if let Some(explorer) = &mut self.file_explorer {
                    let _ = explorer.follow_hover(mouse, sidebar_area);
                }
            }
            Mode::Dashboard => {}
        }
    }

    /// Whether the given column lies over the open session-list left panel.
    fn is_over_open_sidebar(&self, x: u16) -> bool {
        self.sidebar.open
            && matches!(self.left_panel, Mode::History | Mode::Explorer)
            && self.terminal_size().width >= MIN_WIDTH_FOR_LEFT_PANEL
            && x < LEFT_PANEL_WIDTH
    }

    /// Route a left-click to the left panel if it landed on a session.
    /// Returns `true` when the click was consumed by the left panel.
    fn dispatch_sidebar_up(
        &mut self,
        button: MouseButton,
        x: u16,
        y: u16,
        modifiers: MouseModifiers,
    ) -> bool {
        if !self.is_over_open_sidebar(x) {
            return false;
        }
        // Mirror the key path's dialog gate: a modal owns the screen, so a
        // click on the explorer must not expand directories or launch the
        // editor underneath it.
        if self.dialog.visible()
            || self.question_dialog.visible
            || self.permission_dialog.visible
            || self.queue_choice_dialog.visible
            || self.free_gateway_dialog.visible
        {
            return false;
        }
        let mouse = MouseEvent::new(MouseEventType::Up, button, x, y, modifiers);
        let sidebar_area = Rect::new(0, 0, LEFT_PANEL_WIDTH, self.terminal_height());
        if matches!(self.left_panel, Mode::Explorer) {
            // Right-click on a row opens the context menu at the pointer
            // (and selects the row, like VS Code): a right-click never
            // expands a directory or opens a file. Clicking empty panel
            // space closes any open menu instead.
            if button == MouseButton::Right {
                let hit = self.file_explorer.as_mut().and_then(|explorer| {
                    let hit = explorer.entry_at_mouse(&mouse, sidebar_area);
                    if let Some((index, _)) = &hit {
                        explorer.select_index(*index);
                    }
                    hit
                });
                match hit {
                    Some((_, entry)) => {
                        let root = self
                            .file_explorer
                            .as_ref()
                            .map(|explorer| explorer.root.clone())
                            .unwrap_or_default();
                        self.open_explorer_menu(root, entry.path, entry.is_dir, (x, y));
                    }
                    None => self.explorer_menu = None,
                }
                return true;
            }
            // Explorer click: expand/collapse a directory or open a file
            // in the editor. Clicks never steal focus semantics from the
            // session list - the explorer owns the panel while active.
            let action = self
                .file_explorer
                .as_mut()
                .map(|e| e.handle_mouse(&mouse, sidebar_area))
                .unwrap_or(crate::left_panel::file_explorer::ExplorerAction::None);
            if let crate::left_panel::file_explorer::ExplorerAction::OpenFile(path) = action {
                self.open_file_in_editor(&path);
            }
            return true;
        }
        if self.native_history.source.is_some() {
            if button == MouseButton::Left
                && let SessionsAction::SwitchTo(id) = self.native_history.view.handle_mouse(
                    &mouse,
                    sidebar_area,
                    &self.native_history.rows,
                    &self.state.status,
                )
            {
                self.open_native_history_row(&id);
            }
            return true;
        }
        let status = self.session_navigation_status();
        match self.sidebar.handle_mouse(
            &mouse,
            sidebar_area,
            &self.state.session_summaries,
            &status,
        ) {
            SessionsAction::SwitchTo(session_id) => {
                if status != crate::types::SessionStatus::Idle {
                    use crate::ui::toast::{ToastOptions, ToastVariant};
                    self.toast_state.show(ToastOptions {
                        title: Some("Switch session".into()),
                        message: "The agent is working - wait for it to finish.".into(),
                        variant: ToastVariant::Warning,
                        duration_ms: 4000,
                    });
                    return true;
                }
                if !self.switch_session_locked(&session_id) {
                    return true;
                }
                if self.show_issues {
                    self.close_issues();
                }
                // Returning to a session restores the last model used there.
                self.restore_current_session_model();
                true
            }
            SessionsAction::RequestDelete(session_id) => {
                self.pending_delete = Some(PendingSessionDelete::One(session_id));
                self.dialog.show(DialogType::Confirm {
                    message: "Delete this session?".into(),
                });
                if let Some(d) = self.dialog.current_mut() {
                    d.selected = 1;
                }
                true
            }
            SessionsAction::RequestDeleteAll => {
                if !self.local_catalog_complete() {
                    return true;
                }
                // cwd-scoped by construction: the store's sessions dir is
                // `{data_dir}/sessions/{cwd_hash}`, so "all" never reaches
                // other directories' sessions.
                let ids = self
                    .state
                    .session_summaries
                    .iter()
                    .map(|row| row.session_id.clone())
                    .collect();
                self.pending_delete = Some(PendingSessionDelete::AllOfCwd(ids));
                self.dialog.show(DialogType::Confirm {
                    message: "Delete ALL sessions".into(),
                });
                if let Some(d) = self.dialog.current_mut() {
                    d.selected = 1;
                }
                true
            }
            SessionsAction::None => false,
        }
    }
}
