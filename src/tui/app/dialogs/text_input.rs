use super::super::App;
use super::super::providers::{is_valid_local_url, save_provider_api_key};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;

use crate::ui::dialogs::{Allowlist, DialogType};
use crate::util::field_selection::DragSelection;
use morpheus::setup::WhatsAppEntry;

fn text_input_parts(dialog: &mut DialogType) -> Option<(&mut String, &mut usize)> {
    match dialog {
        DialogType::ApiKeyInput {
            input, cursor_pos, ..
        }
        | DialogType::LocalUrlInput {
            input, cursor_pos, ..
        }
        | DialogType::CacheTtlInput {
            input, cursor_pos, ..
        }
        | DialogType::EditorInput { input, cursor_pos }
        | DialogType::GitHubRepositoryInput { input, cursor_pos }
        | DialogType::SkillsInput { input, cursor_pos }
        | DialogType::SpeechInput {
            input, cursor_pos, ..
        }
        | DialogType::AllowlistInput {
            input, cursor_pos, ..
        }
        | DialogType::CheckupMinConfidenceInput {
            input, cursor_pos, ..
        }
        | DialogType::RenameSession {
            input, cursor_pos, ..
        } => Some((input, cursor_pos)),
        _ => None,
    }
}

impl App {
    pub(in crate::app) fn is_text_input_visible(&self) -> bool {
        self.dialog.visible()
            && matches!(
                self.dialog.current().map(|d| &d.dialog_type),
                Some(
                    DialogType::ApiKeyInput { .. }
                        | DialogType::LocalUrlInput { .. }
                        | DialogType::CacheTtlInput { .. }
                        | DialogType::EditorInput { .. }
                        | DialogType::GitHubRepositoryInput { .. }
                        | DialogType::SkillsInput { .. }
                        | DialogType::SpeechInput { .. }
                        | DialogType::AllowlistInput { .. }
                        | DialogType::CheckupMinConfidenceInput { .. }
                        | DialogType::RenameSession { .. },
                )
            )
    }

    pub(in crate::app) fn handle_text_input_dialog_key(&mut self, key: KeyCode) -> bool {
        if !self.dialog.visible() {
            return false;
        }
        if let Some(d) = self.dialog.current_mut() {
            d.cursor.note_activity();
        }

        match key {
            KeyCode::Enter => {
                if self.save_text_input_dialog() {
                    self.dialog.pop();
                }
                true
            }
            KeyCode::Esc => {
                self.dialog.pop();
                true
            }
            KeyCode::Tab => {
                // The API-key dialog's Login button as a keyboard trigger
                // (the same start-the-device-flow path the button's click
                // runs): push the sign-in display over this box and begin.
                // OTHER text inputs have no use for Tab and must keep
                // treating it as unhandled - report handled ONLY here.
                if let Some(d) = self.dialog.current()
                    && let DialogType::ApiKeyInput {
                        provider,
                        device_login: true,
                        ..
                    } = &d.dialog_type
                {
                    let provider = provider.clone();
                    self.begin_device_login(&provider);
                    return true;
                }
                false
            }
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Home
            | KeyCode::End
            | KeyCode::Delete
            | KeyCode::Backspace
            | KeyCode::Char(_) => {
                let Some(dialog) = self.dialog.current_mut() else {
                    return true;
                };
                let is_checkup_threshold = matches!(
                    dialog.dialog_type,
                    DialogType::CheckupMinConfidenceInput { .. }
                );
                let Some((input, cursor)) = text_input_parts(&mut dialog.dialog_type) else {
                    return true;
                };
                match key {
                    KeyCode::Left if *cursor > 0 => {
                        *cursor = input.floor_char_boundary(*cursor - 1)
                    }
                    KeyCode::Right if !is_checkup_threshold && *cursor < input.len() => {
                        *cursor = input.ceil_char_boundary(*cursor + 1);
                    }
                    KeyCode::Home if !is_checkup_threshold => *cursor = 0,
                    KeyCode::End => *cursor = input.len(),
                    KeyCode::Delete if *cursor < input.len() => {
                        let next = input.ceil_char_boundary(*cursor + 1);
                        input.drain(*cursor..next);
                    }
                    KeyCode::Backspace if *cursor > 0 => {
                        *cursor = input.floor_char_boundary(*cursor - 1);
                        input.remove(*cursor);
                    }
                    KeyCode::Char(ch) => {
                        input.insert(*cursor, ch);
                        *cursor += ch.len_utf8();
                    }
                    _ => {}
                }
                true
            }
            _ => false,
        }
    }

    pub(in crate::app) fn paste_text_input(&mut self, text: &str) {
        let Some(dialog) = self.dialog.current_mut() else {
            return;
        };
        if matches!(
            dialog.dialog_type,
            DialogType::EditorInput { .. }
                | DialogType::SkillsInput { .. }
                | DialogType::AllowlistInput {
                    list: Allowlist::WhatsAppContacts | Allowlist::WhatsAppGroups,
                    ..
                }
        ) {
            return;
        }
        if let Some((input, cursor)) = text_input_parts(&mut dialog.dialog_type) {
            let cleaned: String = text
                .chars()
                .filter(|&ch| ch != '\n' && ch != '\r')
                .collect();
            input.insert_str(*cursor, &cleaned);
            *cursor += cleaned.len();
            dialog.cursor.note_activity();
        }
    }

    /// Whether a multi-field registration form (hook or MCP panel) is
    /// the active dialog. The form owns the keyboard while open, so the
    /// key and bracketed-paste dispatch both consult this.
    pub(in crate::app) fn is_registration_form_open(&self) -> bool {
        matches!(
            self.dialog.current().map(|d| &d.dialog_type),
            Some(DialogType::HookInput { .. })
                | Some(DialogType::McpForm { .. })
                | Some(DialogType::AcpForm { .. })
                | Some(DialogType::ProviderForm { .. })
                | Some(DialogType::StationForm { .. })
        )
    }

    /// Paste bracketed-paste text into the registration form's active
    /// field at the cursor. Fields are single-line, so newlines are
    /// stripped exactly like the single-line dialogs' paste handling in
    /// `process_event` and `QuestionDialog::handle_paste`. A drag
    /// selection is replaced by the pasted text.
    pub(in crate::app) fn paste_registration_form(&mut self, text: &str) {
        let cleaned: String = text.chars().filter(|&c| c != '\n' && c != '\r').collect();
        if cleaned.is_empty() {
            return;
        }
        let Some(d) = self.dialog.current_mut() else {
            return;
        };
        let (line, cursor, selection, owner): (
            &mut String,
            &mut usize,
            &mut Option<DragSelection<usize>>,
            usize,
        ) = match &mut d.dialog_type {
            DialogType::HookInput {
                name,
                matcher,
                command,
                timeout,
                field,
                cursor_pos,
                selection,
                ..
            } => match [name, matcher, command, timeout].into_iter().nth(*field) {
                Some(line) => (line, cursor_pos, selection, *field),
                None => return,
            },
            DialogType::McpForm {
                name,
                endpoint,
                timeout,
                api_key,
                field,
                cursor_pos,
                selection,
            } => match [name, endpoint, timeout, api_key].into_iter().nth(*field) {
                Some(line) => (line, cursor_pos, selection, *field),
                None => return,
            },
            DialogType::AcpForm {
                name,
                command,
                field,
                cursor_pos,
                selection,
                ..
            } => match [name, command].into_iter().nth(*field) {
                Some(line) => (line, cursor_pos, selection, *field),
                None => return,
            },
            DialogType::ProviderForm {
                name,
                base_url,
                family,
                model,
                api_key,
                field,
                cursor_pos,
                selection,
                ..
            } => match [name, base_url, family, model, api_key]
                .into_iter()
                .nth(*field)
            {
                Some(line) => (line, cursor_pos, selection, *field),
                None => return,
            },
            DialogType::StationForm {
                label,
                id,
                endpoint,
                installation_id,
                workspace_id,
                ca_certificate,
                token,
                field,
                cursor_pos,
                selection,
                ..
            } => match [
                label,
                id,
                endpoint,
                installation_id,
                workspace_id,
                ca_certificate,
                token,
            ]
            .into_iter()
            .nth(*field)
            {
                Some(line) => (line, cursor_pos, selection, *field),
                None => return,
            },
            _ => return,
        };
        if let Some((s, e)) = take_form_selection(owner, selection, line.len()) {
            line.drain(s..e);
            *cursor = s;
        }
        line.insert_str(*cursor, &cleaned);
        *cursor += cleaned.len();
        d.cursor.note_activity();
        self.sync_mcp_form_draft();
    }
    /// Copy the registration form's active field to the system clipboard
    /// through the shared selection helper (same toast contract as every
    /// other copy path). A drag selection copies its range; otherwise the
    /// whole field. Always consumes the key while a form is open, even
    /// for an empty field, which simply has nothing to copy.
    pub(in crate::app) fn copy_registration_form_field(&mut self) -> bool {
        let text = match self.dialog.current() {
            Some(d) => match &d.dialog_type {
                DialogType::HookInput {
                    name,
                    matcher,
                    command,
                    timeout,
                    field,
                    selection,
                    ..
                } => [name, matcher, command, timeout]
                    .get(*field)
                    .copied()
                    .map(|line| {
                        selection
                            .as_ref()
                            .and_then(|sel| sel.slice_of(*field, line))
                            .unwrap_or_else(|| line.to_string())
                    }),
                DialogType::McpForm {
                    name,
                    endpoint,
                    timeout,
                    api_key,
                    field,
                    selection,
                    cursor_pos: _,
                } => [name, endpoint, timeout, api_key]
                    .get(*field)
                    .copied()
                    .map(|line| {
                        selection
                            .as_ref()
                            .and_then(|sel| sel.slice_of(*field, line))
                            .unwrap_or_else(|| line.to_string())
                    }),
                DialogType::AcpForm {
                    name,
                    command,
                    field,
                    selection,
                    ..
                } => [name, command].get(*field).copied().map(|line| {
                    selection
                        .as_ref()
                        .and_then(|sel| sel.slice_of(*field, line))
                        .unwrap_or_else(|| line.to_string())
                }),
                DialogType::ProviderForm {
                    name,
                    base_url,
                    family,
                    model,
                    api_key,
                    field,
                    selection,
                    ..
                } => [name, base_url, family, model, api_key]
                    .get(*field)
                    .copied()
                    .map(|line| {
                        selection
                            .as_ref()
                            .and_then(|sel| sel.slice_of(*field, line))
                            .unwrap_or_else(|| line.to_string())
                    }),
                DialogType::StationForm {
                    label,
                    id,
                    endpoint,
                    installation_id,
                    workspace_id,
                    ca_certificate,
                    token,
                    field,
                    selection,
                    ..
                } => [
                    label,
                    id,
                    endpoint,
                    installation_id,
                    workspace_id,
                    ca_certificate,
                    token,
                ]
                .get(*field)
                .copied()
                .map(|line| {
                    selection
                        .as_ref()
                        .and_then(|sel| sel.slice_of(*field, line))
                        .unwrap_or_else(|| line.to_string())
                }),
                _ => None,
            },
            None => None,
        };
        let Some(text) = text else {
            return false;
        };
        if !text.is_empty() {
            crate::util::selection::copy_selection(&text, &mut self.toast_state);
        }
        true
    }

    /// Clear the registration form's drag selection, if any. Reports
    /// whether one was active (first-Esc semantics).
    pub(in crate::app) fn clear_form_selection(&mut self) -> bool {
        let Some(d) = self.dialog.current_mut() else {
            return false;
        };
        let selection = match &mut d.dialog_type {
            DialogType::HookInput { selection, .. } => selection,
            DialogType::McpForm { selection, .. } => selection,
            DialogType::AcpForm { selection, .. } => selection,
            DialogType::ProviderForm { selection, .. } => selection,
            DialogType::StationForm { selection, .. } => selection,
            _ => return false,
        };
        selection.take().is_some()
    }

    /// Anchor a drag selection on a registration-panel value row: focuses
    /// the field, parks the caret and anchors `(field, byte, byte)`,
    /// mirroring the create-db fields' press handling. Labels, padding
    /// and outside clicks return false so the existing click dispatch
    /// (focus/dismiss) runs untouched.
    pub(in crate::app) fn start_form_selection_at(&mut self, x: u16, y: u16) -> bool {
        use crate::ui::dialogs::{byte_at_char, dialog_panel_demand, form_panel_hit_field_at};
        let area = self.terminal_size();
        let hit: Option<(usize, usize)> = match self.dialog.current() {
            Some(d) => match &d.dialog_type {
                DialogType::HookInput {
                    name,
                    matcher,
                    command,
                    timeout,
                    field,
                    ..
                } => {
                    let values = [
                        name.as_str(),
                        matcher.as_str(),
                        command.as_str(),
                        timeout.as_str(),
                    ];
                    let demand = dialog_panel_demand(Some(&d.dialog_type));
                    form_panel_hit_field_at(area, demand, &values, *field, x, y)
                        .and_then(|(f, ci)| ci.map(|c| (f, byte_at_char(values[f], c))))
                }
                DialogType::McpForm {
                    name,
                    endpoint,
                    timeout,
                    api_key,
                    field,
                    ..
                } => {
                    let values = [
                        name.as_str(),
                        endpoint.as_str(),
                        timeout.as_str(),
                        api_key.as_str(),
                    ];
                    let demand = dialog_panel_demand(Some(&d.dialog_type));
                    form_panel_hit_field_at(area, demand, &values, *field, x, y)
                        .and_then(|(f, ci)| ci.map(|c| (f, byte_at_char(values[f], c))))
                }
                DialogType::AcpForm {
                    name,
                    command,
                    field,
                    ..
                } => {
                    let values = [name.as_str(), command.as_str()];
                    let demand = dialog_panel_demand(Some(&d.dialog_type));
                    form_panel_hit_field_at(area, demand, &values, *field, x, y)
                        .and_then(|(f, ci)| ci.map(|c| (f, byte_at_char(values[f], c))))
                }
                DialogType::ProviderForm {
                    name,
                    base_url,
                    family,
                    model,
                    api_key,
                    field,
                    ..
                } => {
                    let values = [
                        name.as_str(),
                        base_url.as_str(),
                        family.as_str(),
                        model.as_str(),
                        api_key.as_str(),
                    ];
                    let demand = dialog_panel_demand(Some(&d.dialog_type));
                    form_panel_hit_field_at(area, demand, &values, *field, x, y)
                        .and_then(|(f, ci)| ci.map(|c| (f, byte_at_char(values[f], c))))
                }
                DialogType::StationForm {
                    label,
                    id,
                    endpoint,
                    installation_id,
                    workspace_id,
                    ca_certificate,
                    token,
                    field,
                    ..
                } => {
                    let values = [
                        label.as_str(),
                        id.as_str(),
                        endpoint.as_str(),
                        installation_id.as_str(),
                        workspace_id.as_str(),
                        ca_certificate.as_str(),
                        token.as_str(),
                    ];
                    let demand = dialog_panel_demand(Some(&d.dialog_type));
                    form_panel_hit_field_at(area, demand, &values, *field, x, y)
                        .and_then(|(f, ci)| ci.map(|c| (f, byte_at_char(values[f], c))))
                }
                _ => None,
            },
            None => None,
        };
        let Some((field, byte)) = hit else {
            return false;
        };
        let Some(d) = self.dialog.current_mut() else {
            return false;
        };
        let slots = match &mut d.dialog_type {
            DialogType::HookInput {
                field: active,
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((active, cursor, sel)),
            DialogType::McpForm {
                field: active,
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((active, cursor, sel)),
            DialogType::AcpForm {
                field: active,
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((active, cursor, sel)),
            DialogType::ProviderForm {
                field: active,
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((active, cursor, sel)),
            DialogType::StationForm {
                field: active,
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((active, cursor, sel)),
            _ => None,
        };
        let Some((active, cursor, sel)) = slots else {
            return false;
        };
        *active = field;
        *cursor = byte;
        *sel = Some(DragSelection::anchor(field, byte));
        d.cursor.note_activity();
        true
    }

    /// Extend the active drag selection to the value cell under (`x`, `y`),
    /// clamped to the selected field's ends when the drag leaves its rows
    /// (mirrors the create-db `extend_field_selection_at`). The caret
    /// follows the drag end. Returns false when no selection is active.
    pub(in crate::app) fn extend_form_selection_at(&mut self, x: u16, y: u16) -> bool {
        let area = self.terminal_size();
        let demand = self.dialog.current().map_or(0, |d| {
            crate::ui::dialogs::dialog_panel_demand(Some(&d.dialog_type))
        });
        let target: Option<(usize, usize)> = match self.dialog.current() {
            Some(d) => match &d.dialog_type {
                DialogType::HookInput {
                    name,
                    matcher,
                    command,
                    timeout,
                    selection: Some(sel),
                    ..
                } => {
                    let values = [
                        name.as_str(),
                        matcher.as_str(),
                        command.as_str(),
                        timeout.as_str(),
                    ];
                    values.get(sel.field()).map(|_| {
                        (
                            sel.field(),
                            form_extend_byte(area, demand, &values, sel.field(), x, y),
                        )
                    })
                }
                DialogType::McpForm {
                    name,
                    endpoint,
                    timeout,
                    api_key,
                    selection: Some(sel),
                    ..
                } => {
                    let values = [
                        name.as_str(),
                        endpoint.as_str(),
                        timeout.as_str(),
                        api_key.as_str(),
                    ];
                    values.get(sel.field()).map(|_| {
                        (
                            sel.field(),
                            form_extend_byte(area, demand, &values, sel.field(), x, y),
                        )
                    })
                }
                DialogType::AcpForm {
                    name,
                    command,
                    selection: Some(sel),
                    ..
                } => {
                    let values = [name.as_str(), command.as_str()];
                    values.get(sel.field()).map(|_| {
                        (
                            sel.field(),
                            form_extend_byte(area, demand, &values, sel.field(), x, y),
                        )
                    })
                }
                DialogType::ProviderForm {
                    name,
                    base_url,
                    family,
                    model,
                    api_key,
                    selection: Some(sel),
                    ..
                } => {
                    let values = [
                        name.as_str(),
                        base_url.as_str(),
                        family.as_str(),
                        model.as_str(),
                        api_key.as_str(),
                    ];
                    values.get(sel.field()).map(|_| {
                        (
                            sel.field(),
                            form_extend_byte(area, demand, &values, sel.field(), x, y),
                        )
                    })
                }
                DialogType::StationForm {
                    label,
                    id,
                    endpoint,
                    installation_id,
                    workspace_id,
                    ca_certificate,
                    token,
                    selection: Some(sel),
                    ..
                } => {
                    let values = [
                        label.as_str(),
                        id.as_str(),
                        endpoint.as_str(),
                        installation_id.as_str(),
                        workspace_id.as_str(),
                        ca_certificate.as_str(),
                        token.as_str(),
                    ];
                    values.get(sel.field()).map(|_| {
                        (
                            sel.field(),
                            form_extend_byte(area, demand, &values, sel.field(), x, y),
                        )
                    })
                }
                _ => None,
            },
            None => None,
        };
        let Some((_, byte)) = target else {
            return false;
        };
        let Some(d) = self.dialog.current_mut() else {
            return false;
        };
        let slots = match &mut d.dialog_type {
            DialogType::HookInput {
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((cursor, sel)),
            DialogType::McpForm {
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((cursor, sel)),
            DialogType::AcpForm {
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((cursor, sel)),
            DialogType::ProviderForm {
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((cursor, sel)),
            DialogType::StationForm {
                cursor_pos: cursor,
                selection: sel,
                ..
            } => Some((cursor, sel)),
            _ => None,
        };
        let Some((cursor, sel)) = slots else {
            return false;
        };
        *cursor = byte;
        if let Some(s) = sel {
            s.extend(byte);
        }
        d.cursor.note_activity();
        true
    }

    /// Release after a drag over a registration panel: copy the selected
    /// range through the shared selection helper and clear the highlight,
    /// mirroring the create-db release path. Returns whether a non-empty
    /// selection was consumed - plain clicks fall through to the normal
    /// click dispatch (focus/dismiss).
    pub(in crate::app) fn copy_form_selection_on_release(&mut self) -> bool {
        let text: Option<String> = match self.dialog.current() {
            Some(d) => match &d.dialog_type {
                DialogType::HookInput {
                    name,
                    matcher,
                    command,
                    timeout,
                    field,
                    selection,
                    ..
                } => [name, matcher, command, timeout]
                    .get(*field)
                    .copied()
                    .and_then(|line| {
                        selection
                            .as_ref()
                            .and_then(|sel| sel.slice_of(*field, line))
                    }),
                DialogType::McpForm {
                    name,
                    endpoint,
                    timeout,
                    api_key,
                    field,
                    selection,
                    ..
                } => [name, endpoint, timeout, api_key]
                    .get(*field)
                    .copied()
                    .and_then(|line| {
                        selection
                            .as_ref()
                            .and_then(|sel| sel.slice_of(*field, line))
                    }),
                DialogType::AcpForm {
                    name,
                    command,
                    field,
                    selection,
                    ..
                } => [name, command].get(*field).copied().and_then(|line| {
                    selection
                        .as_ref()
                        .and_then(|sel| sel.slice_of(*field, line))
                }),
                DialogType::ProviderForm {
                    name,
                    base_url,
                    family,
                    model,
                    api_key,
                    field,
                    selection,
                    ..
                } => [name, base_url, family, model, api_key]
                    .get(*field)
                    .copied()
                    .and_then(|line| {
                        selection
                            .as_ref()
                            .and_then(|sel| sel.slice_of(*field, line))
                    }),
                DialogType::StationForm {
                    label,
                    id,
                    endpoint,
                    installation_id,
                    workspace_id,
                    ca_certificate,
                    token,
                    field,
                    selection,
                    ..
                } => [
                    label,
                    id,
                    endpoint,
                    installation_id,
                    workspace_id,
                    ca_certificate,
                    token,
                ]
                .get(*field)
                .copied()
                .and_then(|line| {
                    selection
                        .as_ref()
                        .and_then(|sel| sel.slice_of(*field, line))
                }),
                _ => None,
            },
            None => None,
        };
        let Some(text) = text else {
            return false;
        };
        crate::util::selection::copy_selection(&text, &mut self.toast_state);
        self.clear_form_selection();
        true
    }

    /// Editing keys shared by the multi-field registration forms (hook and
    /// MCP panels): the active line behaves like a single-line input,
    /// Up/Down move between visual lines first and only leave the field at
    /// its first/last line, Enter saves (invalid input keeps the panel open
    /// with an error toast), Esc drops a drag highlight first and discards
    /// on the next press. Typing, paste and deletions replace a selected
    /// range; navigation drops it. Ctrl+Left/Right jump by word and
    /// Ctrl+Backspace/Ctrl+W delete the word before the cursor, mirroring
    /// the chat prompt and the question dialog; any other Ctrl+letter is
    /// consumed but ignored so it never leaks into the field. Paste arrives
    /// through `paste_registration_form`, Ctrl+C through
    /// `copy_registration_form_field`. Returns whether the key was
    /// consumed; with no form open every key is refused.
    pub(in crate::app) fn handle_registration_form_key(&mut self, key: KeyEvent) -> bool {
        if !self.dialog.visible() {
            return false;
        }
        let is_form = matches!(
            self.dialog.current().map(|d| &d.dialog_type),
            Some(DialogType::HookInput { .. })
                | Some(DialogType::McpForm { .. })
                | Some(DialogType::AcpForm { .. })
                | Some(DialogType::ProviderForm { .. })
                | Some(DialogType::StationForm { .. })
        );
        if !is_form {
            return false;
        }
        if let Some(d) = self.dialog.current_mut() {
            d.cursor.note_activity();
        }
        let consumed = match key.code {
            KeyCode::Enter => {
                if self.save_registration_form() {
                    self.dialog.pop();
                }
                true
            }
            KeyCode::Esc => {
                // First Esc drops a drag highlight (prompt convention);
                // the next one discards the panel.
                if self.clear_form_selection() {
                    true
                } else {
                    self.dialog.pop();
                    true
                }
            }
            _ => {
                let demand = crate::ui::dialogs::dialog_panel_demand(
                    self.dialog.current().map(|d| &d.dialog_type),
                );
                let cols = crate::ui::dialogs::form_panel_content_w(
                    crate::ui::dialogs::form_panel_width(self.terminal_size(), demand),
                ) as usize;
                if let Some(d) = self.dialog.current_mut() {
                    match &mut d.dialog_type {
                        DialogType::HookInput {
                            name,
                            matcher,
                            command,
                            timeout,
                            field,
                            cursor_pos,
                            selection,
                            ..
                        } => drive_form_edit(
                            [name, matcher, command, timeout],
                            field,
                            cursor_pos,
                            selection,
                            key,
                            cols,
                        ),
                        DialogType::McpForm {
                            name,
                            endpoint,
                            timeout,
                            api_key,
                            field,
                            cursor_pos,
                            selection,
                        } => drive_form_edit(
                            [name, endpoint, timeout, api_key],
                            field,
                            cursor_pos,
                            selection,
                            key,
                            cols,
                        ),
                        DialogType::AcpForm {
                            name,
                            command,
                            field,
                            cursor_pos,
                            selection,
                            ..
                        } => drive_form_edit(
                            [name, command],
                            field,
                            cursor_pos,
                            selection,
                            key,
                            cols,
                        ),
                        DialogType::ProviderForm {
                            name,
                            base_url,
                            family,
                            model,
                            api_key,
                            field,
                            cursor_pos,
                            selection,
                            ..
                        } => drive_form_edit(
                            [name, base_url, family, model, api_key],
                            field,
                            cursor_pos,
                            selection,
                            key,
                            cols,
                        ),
                        DialogType::StationForm {
                            label,
                            id,
                            endpoint,
                            installation_id,
                            workspace_id,
                            ca_certificate,
                            token,
                            field,
                            cursor_pos,
                            selection,
                            ..
                        } => drive_form_edit(
                            [
                                label,
                                id,
                                endpoint,
                                installation_id,
                                workspace_id,
                                ca_certificate,
                                token,
                            ],
                            field,
                            cursor_pos,
                            selection,
                            key,
                            cols,
                        ),
                        _ => false,
                    }
                } else {
                    false
                }
            }
        };
        // Keep the accidental-close draft in sync with whatever is now on
        // the panel (a no-op unless the MCP form is still open - a save
        // or Esc has just popped it).
        self.sync_mcp_form_draft();
        consumed
    }

    /// Validate and persist whichever registration form is open.
    fn save_registration_form(&mut self) -> bool {
        match self.dialog.current().map(|d| &d.dialog_type) {
            Some(DialogType::HookInput { .. }) => self.save_hook_input_dialog(),
            Some(DialogType::McpForm { .. }) => self.save_mcp_form_dialog(),
            Some(DialogType::AcpForm { .. }) => self.save_acp_form_dialog(),
            Some(DialogType::ProviderForm { .. }) => self.save_provider_form_dialog(),
            Some(DialogType::StationForm { .. }) => self.save_station_form_dialog(),
            _ => false,
        }
    }

    /// Open the remote station form: blank for a new station, prefilled
    /// when editing the entry at `index`. The auth token is never loaded
    /// from the keyring back into the form; blank keeps the stored token.
    pub(in crate::app) fn open_station_form(&mut self, index: Option<usize>) {
        let entry = index.and_then(|i| self.setup.stations.remote.get(i));
        let (editing, label, id, endpoint, installation_id, workspace_id, ca_certificate) = entry
            .map_or(
                (
                    None,
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                    String::new(),
                ),
                |station| {
                    (
                        index,
                        station.label.clone(),
                        station.id.clone(),
                        station.endpoint.clone(),
                        station.identity.installation_id.clone(),
                        station.identity.workspace_id.clone(),
                        station.ca_certificate.clone(),
                    )
                },
            );
        self.dialog.show(DialogType::StationForm {
            editing,
            label,
            id,
            endpoint,
            installation_id,
            workspace_id,
            ca_certificate,
            token: String::new(),
            field: 0,
            cursor_pos: 0,
            selection: None,
        });
    }

    /// Validate and persist the remote station form. The auth token goes to
    /// the OS keyring under the station credential reference, never to
    /// setup.json. A new station requires a token; blank on edit keeps the
    /// stored token. Invalid input keeps the form open with an error toast.
    pub(in crate::app) fn save_station_form_dialog(&mut self) -> bool {
        use morpheus::setup::stations::{
            StationFields, forget_credential, load_credential, store_credential, validate_token,
        };
        let Some(d) = self.dialog.current() else {
            return false;
        };
        let DialogType::StationForm {
            editing,
            label,
            id,
            endpoint,
            installation_id,
            workspace_id,
            ca_certificate,
            token,
            ..
        } = &d.dialog_type
        else {
            return false;
        };
        let token = token.trim().to_string();
        let entry = match self.setup.stations.validate_station_fields(
            StationFields {
                label,
                id,
                endpoint,
                installation_id,
                workspace_id,
                ca_certificate,
            },
            *editing,
        ) {
            Ok(entry) => entry,
            Err(message) => {
                self.toast_form_error("Station not saved", message);
                return false;
            }
        };
        if editing.is_none() && token.is_empty() {
            self.toast_form_error(
                "Station not saved",
                "An auth token is required for a new station.".to_string(),
            );
            return false;
        }
        if !token.is_empty()
            && let Err(message) = validate_token(&token)
        {
            self.toast_form_error("Station not saved", message);
            return false;
        }
        let mut prospective = self.setup.stations.clone();
        let mut renamed_current = None;
        match *editing {
            Some(index) if index < prospective.remote.len() => {
                let old_id = prospective.remote[index].id.clone();
                if self.current_station == old_id {
                    renamed_current = Some(entry.id.clone());
                }
                if prospective.default == old_id {
                    prospective.default.clone_from(&entry.id);
                }
                prospective.remote[index] = entry.clone();
            }
            Some(_) => {
                self.toast_form_error(
                    "Station not saved",
                    "The station is no longer available. Try again.".to_string(),
                );
                return false;
            }
            None => prospective.remote.push(entry.clone()),
        }
        if let Err(message) = prospective.validate() {
            self.toast_form_error("Station not saved", message);
            return false;
        }
        let Some(lock) = self.setup.acquire_lock() else {
            self.toast_form_error(
                "Station not saved",
                "Could not write settings. Try again.".to_string(),
            );
            return false;
        };
        let previous_token = if token.is_empty() {
            None
        } else {
            match load_credential(&entry.credential_ref) {
                Ok(previous) => previous,
                Err(message) => {
                    self.toast_form_error("Station not saved", message);
                    return false;
                }
            }
        };
        let stored_ref = if token.is_empty() {
            None
        } else {
            if let Err(message) = store_credential(&entry.credential_ref, &token) {
                self.toast_form_error("Station not saved", message);
                return false;
            }
            Some(entry.credential_ref.clone())
        };
        let previous = self.setup.stations.clone();
        self.setup.stations = prospective;
        if !self.setup.save_locked(&lock) {
            self.setup.stations = previous;
            if let Some(credential_ref) = stored_ref.as_deref() {
                if let Some(previous) = previous_token.as_deref() {
                    let _ = store_credential(credential_ref, previous);
                } else {
                    let _ = forget_credential(credential_ref);
                }
            }
            self.toast_form_error(
                "Station not saved",
                "Could not write settings. Try again.".to_string(),
            );
            return false;
        }
        if let Some(id) = renamed_current {
            self.current_station = id;
        }
        self.toast_form_success(
            "Station saved",
            format!("“{}” is available in the station picker.", entry.label),
        );
        true
    }

    /// Validate and persist the custom provider registration box. Invalid
    /// input keeps the dialog open with an error toast (the shared
    /// registration-form contract). On success the setup is saved and the
    /// provider is published into the process-wide provider registry
    /// immediately, so the change reaches the running app without waiting
    /// for a restart.
    pub(in crate::app) fn save_provider_form_dialog(&mut self) -> bool {
        let Some(d) = self.dialog.current() else {
            return false;
        };
        let DialogType::ProviderForm {
            editing,
            name,
            base_url,
            family,
            model,
            api_key,
            ..
        } = &d.dialog_type
        else {
            return false;
        };
        let model = model.clone();
        let api_key = api_key.trim().to_string();
        let entry = match crate::routes::settings::validate_custom_provider(
            name,
            base_url,
            family,
            &self.setup.custom_providers,
            *editing,
        ) {
            Ok(entry) => entry,
            Err(message) => {
                self.toast_form_error("Provider not saved", message);
                return false;
            }
        };
        // Validate the whole prospective set against the SDK registry
        // before touching anything: the registry's checks (single word, no
        // built-in collision, http(s) URL) are the final authority, and a
        // set it would reject must never be persisted - otherwise the
        // entry would sit in setup.json skipped-with-a-warning at every
        // startup while the form reported success.
        let mut prospective = self.setup.custom_providers.clone();
        match editing {
            Some(i) if *i < prospective.len() => prospective[*i] = entry.clone(),
            _ => prospective.push(entry.clone()),
        }
        let entries = prospective
            .into_iter()
            .map(|provider| {
                (
                    provider.name,
                    provider.base_url,
                    provider.family.sdk_family(),
                )
            })
            .collect();
        if let Err(error) = aiface::connector::register_custom_providers(entries) {
            self.toast_form_error("Provider not saved", error);
            return false;
        }
        // A typed API key goes to the OS keyring (under the provider's
        // derived `<NAME>_API_KEY`), never to setup.json. Blank leaves any
        // previously stored credential untouched. The store happens before
        // the entry is persisted, so a failed keyring write can never leave
        // a saved provider that cannot authenticate.
        let env_var = crate::routes::add_provider::provider_env_var_name(&entry.name);
        if !api_key.is_empty() {
            if let Err(error) = save_provider_api_key(&env_var, &api_key) {
                self.toast_form_error(
                    "Provider not saved",
                    format!("Failed to store the API key in the OS keyring: {error}"),
                );
                return false;
            }
            aiface::connector::invalidate_api_key(&env_var);
            self.model_cache.invalidate(&entry.name);
        }
        let saved_provider_name = entry.name.clone();
        // Published (the call above already swapped the process registry).
        match editing {
            Some(i) if *i < self.setup.custom_providers.len() => {
                let mut providers = self.setup.custom_providers.clone();
                providers[*i] = entry;
                self.setup.set_custom_providers(providers);
            }
            _ => {
                let mut providers = self.setup.custom_providers.clone();
                providers.push(entry);
                self.setup.set_custom_providers(providers);
            }
        }
        if !model.trim().is_empty() {
            let provider = saved_provider_name.clone();
            let model = model.trim().to_string();
            self.set_llm_model(model.clone(), provider.clone(), None);
            self.setup.set_model_selection(&provider, &model, None);
            self.record_model_on_current_session();
            if let Some(session) = self.state.current_session() {
                self.session_store.save_session_async(session);
            }
        }
        self.toast_form_success(
            "Provider saved",
            "The endpoint is offered in the model picker on the next agent loop.".to_string(),
        );
        true
    }

    /// Open the custom provider registration box: blank for creation,
    /// prefilled with the current values when editing the entry at `index`.
    pub(in crate::app) fn open_provider_form(&mut self, index: Option<usize>) {
        let (editing, name, base_url, family, model) = index
            .and_then(|i| self.setup.custom_providers.get(i))
            .map_or(
                (
                    None,
                    String::new(),
                    String::new(),
                    morpheus::setup::CustomProviderFamily::default()
                        .label()
                        .to_string(),
                    String::new(),
                ),
                |entry| {
                    let model = if self.setup.model.provider == entry.name {
                        self.setup.model.model.clone()
                    } else {
                        String::new()
                    };
                    (
                        Some(index.expect("entry exists implies index")),
                        entry.name.clone(),
                        entry.base_url.clone(),
                        entry.family.label().to_string(),
                        model,
                    )
                },
            );
        self.dialog.show(DialogType::ProviderForm {
            editing,
            name,
            base_url,
            family,
            model,
            api_key: String::new(),
            field: 0,
            cursor_pos: 0,
            selection: None,
        });
    }

    /// Validate and persist the ACP harness registration box. Invalid input
    /// keeps the dialog open with an error toast (the shared registration-
    /// form contract). On success the setup is saved and the harness is
    /// published into the process-wide ACP registry immediately, so the
    /// change reaches the running app without waiting for a restart.
    pub(in crate::app) fn save_acp_form_dialog(&mut self) -> bool {
        let Some(d) = self.dialog.current() else {
            return false;
        };
        let DialogType::AcpForm {
            editing,
            name,
            command,
            ..
        } = &d.dialog_type
        else {
            return false;
        };
        let entry = match crate::routes::settings::validate_acp_agent(
            name,
            command,
            &self.setup.acp_agents,
            *editing,
        ) {
            Ok(entry) => entry,
            Err(message) => {
                self.toast_form_error("Agent not saved", message);
                return false;
            }
        };
        // Validate the whole prospective set against the registry before
        // touching anything: the registry's checks (single word, no
        // case-variant built-in collision) are the final authority, and a
        // set it would reject must never be persisted - otherwise the entry
        // would sit in setup.json skipped-with-a-warning at every startup
        // while the form reported success.
        let mut prospective = self.setup.acp_agents.clone();
        match editing {
            Some(i) if *i < prospective.len() => prospective[*i] = entry.clone(),
            _ => prospective.push(entry.clone()),
        }
        let prospective_pairs: Vec<(String, String)> = prospective
            .iter()
            .map(|agent| (agent.name.clone(), agent.command.clone()))
            .collect();
        if let Err(error) = morpheus_agents::acp::register_custom_agents(&prospective_pairs) {
            self.toast_form_error("Agent not saved", error);
            return false;
        }
        // Published (the call above already swapped the process registry).
        match editing {
            Some(i) if *i < self.setup.acp_agents.len() => {
                self.setup.acp_agents[*i] = entry;
            }
            _ => self.setup.acp_agents.push(entry),
        }
        self.setup.save();
        self.toast_form_success(
            "ACP agent saved",
            "The harness is offered to the model on the next agent loop.".to_string(),
        );
        true
    }

    /// Open the ACP harness registration box: blank for creation, prefilled
    /// with the current values when editing the entry at `index`.
    pub(in crate::app) fn open_acp_form(&mut self, index: Option<usize>) {
        let (editing, name, command) = index.and_then(|i| self.setup.acp_agents.get(i)).map_or(
            (None, String::new(), String::new()),
            |entry| {
                (
                    Some(index.expect("entry exists implies index")),
                    entry.name.clone(),
                    entry.command.clone(),
                )
            },
        );
        self.dialog.show(DialogType::AcpForm {
            editing,
            name,
            command,
            field: 0,
            cursor_pos: 0,
            selection: None,
        });
    }

    /// Validate and persist the hook registration box. Invalid input keeps
    /// the dialog open with an error toast (same contract as the local URL).
    pub(in crate::app) fn save_hook_input_dialog(&mut self) -> bool {
        let Some(d) = self.dialog.current() else {
            return false;
        };
        let DialogType::HookInput {
            event,
            editing_index,
            name,
            matcher,
            command,
            timeout,
            ..
        } = &d.dialog_type
        else {
            return false;
        };

        match crate::routes::settings::validate_hook(name, matcher, command, timeout) {
            Ok(entry) => {
                let list = self
                    .setup
                    .hooks
                    .events
                    .entry(event.to_string())
                    .or_default();
                match editing_index {
                    Some(i) if *i < list.len() => list[*i] = entry,
                    _ => list.push(entry),
                }
                self.setup.save();
                true
            }
            Err(message) => {
                use crate::ui::toast::{ToastOptions, ToastVariant};
                self.toast_state.show(ToastOptions {
                    title: Some("Hook not saved".into()),
                    message,
                    variant: ToastVariant::Error,
                    duration_ms: 6000,
                });
                false
            }
        }
    }

    /// Open the hook registration box for `event`: blank for creation,
    /// prefilled with the current values when editing the hook at `index`.
    pub(in crate::app) fn open_hook_form(&mut self, event: &'static str, index: Option<usize>) {
        let existing = index.and_then(|i| {
            crate::routes::settings::hook_entries(&self.setup, event)
                .get(i)
                .cloned()
        });
        let (name, matcher, command, timeout) = match &existing {
            Some(entry) => (
                entry.name.clone(),
                entry.matcher.clone(),
                entry.command.clone(),
                entry.timeout.map(|t| t.to_string()).unwrap_or_default(),
            ),
            None => (String::new(), String::new(), String::new(), String::new()),
        };
        self.dialog.show(DialogType::HookInput {
            event,
            editing_index: index.filter(|_| existing.is_some()),
            name,
            matcher,
            command,
            timeout,
            field: 0,
            cursor_pos: 0,
            selection: None,
        });
    }

    /// Open the cache-duration input box for `setting` (a Settings-item id),
    /// prefilled with the currently configured duration (blank = default).
    pub(in crate::app) fn open_cache_ttl_input(&mut self, setting: &'static str) {
        let minutes = match setting {
            "anthropic_cache_ttl" => self.setup.cache.anthropic_ttl_min,
            _ => self.setup.cache.openai_retention_min,
        };
        let current = morpheus::setup::format_cache_duration(minutes);
        let input = if current == "default" {
            String::new()
        } else {
            current
        };
        self.dialog.show(DialogType::CacheTtlInput {
            setting,
            cursor_pos: input.len(),
            input,
        });
    }

    /// Open the editor-command input box (Settings → Editor), prefilled
    /// with the configured command (blank = auto-detect fallback chain).
    pub(in crate::app) fn open_editor_input(&mut self) {
        self.dialog.show(DialogType::EditorInput {
            cursor_pos: self.setup.editor.len(),
            input: self.setup.editor.clone(),
        });
    }

    /// Open the skill-directories input box (Settings → Skill directories),
    /// prefilled with the configured list (blank = the `~/.skills` default).
    pub(in crate::app) fn open_skills_input(&mut self) {
        let input = self.setup.skills.dirs.join(":");
        self.dialog.show(DialogType::SkillsInput {
            cursor_pos: input.len(),
            input,
        });
    }

    pub(in crate::app) fn open_speech_input(
        &mut self,
        setting: morpheus::setup::speech::SpeechSetting,
    ) {
        let input = setting.input(&self.setup);
        self.dialog.show(DialogType::SpeechInput {
            setting,
            cursor_pos: input.len(),
            input,
        });
    }

    /// Add entries to the list shown in Settings.
    pub(in crate::app) fn open_allowlist_input(&mut self, list: Allowlist) {
        self.dialog.show(DialogType::AllowlistInput {
            list,
            cursor_pos: 0,
            input: String::new(),
        });
    }

    /// Perform the save for the current text input dialog (API key → keyring,
    /// local URL → setup.json). Returns `true` when the input was accepted.
    pub(in crate::app) fn save_text_input_dialog(&mut self) -> bool {
        let Some(d) = self.dialog.current() else {
            return false;
        };
        match &d.dialog_type {
            DialogType::RenameSession { input, .. } => {
                // An empty/whitespace title just closes the dialog without
                // touching the session (opencode behavior: cancel, not clear).
                let trimmed = input.trim();
                if !trimmed.is_empty()
                    && let Some(id) = self.state.current_session_id.clone()
                {
                    use crate::ui::toast::{ToastOptions, ToastVariant};
                    if let Some(session) = self.state.session_cache.get_mut(&id) {
                        session.title = trimmed.to_string();
                        session.title_generated = true;
                    }
                    // Update the sidebar summary.
                    if let Some(summary) = self
                        .state
                        .session_summaries
                        .iter_mut()
                        .find(|s| s.session_id == id)
                    {
                        summary.title = trimmed.to_string();
                        summary.title_generated = true;
                    }
                    self.session_store.update_title(&id, trimmed);
                    self.toast_state.show(ToastOptions {
                        title: Some("Renamed".into()),
                        message: format!("Session renamed to “{trimmed}”."),
                        variant: ToastVariant::Success,
                        duration_ms: 3000,
                    });
                }
                true
            }
            DialogType::GitHubRepositoryInput { input, .. } => {
                self.save_github_repository(input.trim().to_owned())
            }
            DialogType::ApiKeyInput { env_var, input, .. }
                if env_var == crate::routes::issues::GITHUB_TOKEN_KEY =>
            {
                self.save_github_token(input.trim().to_owned())
            }
            DialogType::ApiKeyInput {
                provider,
                env_var,
                input,
                ..
            } if !input.is_empty() => {
                if let Err(e) = save_provider_api_key(env_var, input) {
                    use crate::ui::toast::{ToastOptions, ToastVariant};
                    self.toast_state.show(ToastOptions {
                        title: Some("Key not saved".to_string()),
                        message: format!("Failed to store the API key in the OS keyring: {e}"),
                        variant: ToastVariant::Error,
                        duration_ms: 6000,
                    });
                } else {
                    aiface::connector::invalidate_api_key(env_var);
                }
                // Invalidate model cache for this provider so the next dialog
                // open fetches fresh models with the new key.
                self.model_cache.invalidate(provider);
                true
            }
            DialogType::LocalUrlInput {
                provider, input, ..
            } if !input.is_empty() => {
                let trimmed = input.trim();
                if !is_valid_local_url(trimmed) {
                    use crate::ui::toast::{ToastOptions, ToastVariant};
                    self.toast_state.show(ToastOptions {
                        title: Some("URL not saved".to_string()),
                        message: format!(
                            "Invalid server URL: \"{trimmed}\". Expected http://host:port"
                        ),
                        variant: ToastVariant::Error,
                        duration_ms: 6000,
                    });
                    false
                } else {
                    self.setup.set_local_base_url(provider, trimmed);
                    self.model_cache.invalidate(provider);
                    true
                }
            }
            DialogType::CacheTtlInput { setting, input, .. } => {
                match morpheus::setup::parse_cache_duration(input) {
                    Ok(minutes) => {
                        let minutes = minutes.unwrap_or(0);
                        match *setting {
                            "anthropic_cache_ttl" => {
                                self.setup.cache.anthropic_ttl_min = minutes;
                            }
                            _ => {
                                self.setup.cache.openai_retention_min = minutes;
                            }
                        }
                        self.setup.save();
                        true
                    }
                    Err(message) => {
                        use crate::ui::toast::{ToastOptions, ToastVariant};
                        self.toast_state.show(ToastOptions {
                            title: Some("Duration not saved".into()),
                            message,
                            variant: ToastVariant::Error,
                            duration_ms: 6000,
                        });
                        false
                    }
                }
            }
            DialogType::EditorInput { input, .. } => {
                // Any typed value is accepted verbatim (it may be a full
                // command like "vim -u NONE"); empty clears back to the
                // auto-detected fallback chain. Launch failures stay silent
                // by design, so there is nothing to validate here.
                self.setup.editor = input.trim().to_string();
                self.setup.save();
                true
            }
            DialogType::AllowlistInput {
                list: Allowlist::GitHub,
                input,
                ..
            } => self.add_github_allowlist_entries(input.clone()),
            DialogType::AllowlistInput { list, input, .. } => {
                // ADDITIVE on purpose: the box adds entries, the list rows
                // toggle and remove them. Comma-separated entries are stored
                // exactly as typed - the matcher ignores `@server`, `+`,
                // spaces and punctuation, so normalizing here would only
                // lose what the user wrote - skipping ones already listed so
                // the same origin never appears twice.
                let entries = match list {
                    Allowlist::WhatsAppContacts => &mut self.setup.whatsapp.contacts,
                    Allowlist::WhatsAppGroups => &mut self.setup.whatsapp.groups,
                    Allowlist::GitHub => unreachable!(),
                };
                for id in input.split(',').map(str::trim).filter(|id| !id.is_empty()) {
                    if !entries.iter().any(|entry| entry.id == id) {
                        entries.push(WhatsAppEntry::new(id));
                    }
                }
                self.setup.save();
                true
            }
            DialogType::SkillsInput { input, .. } => {
                // Colon-separated skill directories; empty restores the
                // ~/.skills default (an empty `dirs` list). Missing paths
                // are skipped silently at discovery time.
                self.setup.skills.dirs = input
                    .split(':')
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                    .map(String::from)
                    .collect();
                self.setup.save();
                true
            }
            DialogType::CheckupMinConfidenceInput { input, .. } => {
                // A 0–1 float; empty or "default" restores the measured
                // 0.6 floor. Out-of-range values are clamped (same clamp
                // the harness applies when consuming the floor) - any
                // other garbage keeps the dialog open with an error toast,
                // exactly like the cache-duration input.
                let trimmed = input.trim();
                let parsed = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
                    Ok(0.6)
                } else {
                    trimmed.parse::<f64>().map_err(|_| {
                        "Enter a number between 0 and 1 (e.g. 0.6), or \"default\"".to_string()
                    })
                };
                match parsed {
                    Ok(value) => {
                        self.setup.decision.termination.min_confidence = value.clamp(0.0, 1.0);
                        self.setup.save();
                        true
                    }
                    Err(message) => {
                        use crate::ui::toast::{ToastOptions, ToastVariant};
                        self.toast_state.show(ToastOptions {
                            title: Some("Confidence not saved".into()),
                            message,
                            variant: ToastVariant::Error,
                            duration_ms: 6000,
                        });
                        false
                    }
                }
            }
            DialogType::SpeechInput { setting, input, .. } => {
                let mut next = self.setup.clone();
                let result = setting.apply(&mut next, input).and_then(|()| {
                    if next.save() {
                        Ok(())
                    } else {
                        Err("Could not write settings. Try again.".into())
                    }
                });
                match result {
                    Ok(()) => {
                        let changed = setting.input(&self.setup) != setting.input(&next);
                        self.setup = next;
                        if changed {
                            if setting.is_tts() {
                                #[cfg(feature = "speak")]
                                morpheus::daemon::tts::TtsClient::settings_changed();
                            } else {
                                #[cfg(feature = "listen")]
                                morpheus::daemon::stt::SttClient::settings_changed();
                            }
                        }
                        true
                    }
                    Err(message) => {
                        use crate::ui::toast::{ToastOptions, ToastVariant};
                        self.toast_state.show(ToastOptions {
                            title: Some("Speech setting not saved".into()),
                            message,
                            variant: ToastVariant::Error,
                            duration_ms: 6000,
                        });
                        false
                    }
                }
            }
            DialogType::HookInput { .. } => self.save_hook_input_dialog(),
            DialogType::McpForm { .. } => self.save_mcp_form_dialog(),
            DialogType::AcpForm { .. } => self.save_acp_form_dialog(),
            DialogType::ProviderForm { .. } => self.save_provider_form_dialog(),
            DialogType::StationForm { .. } => self.save_station_form_dialog(),
            _ => false,
        }
    }
}

/// Byte offset of the drag end over a registration-panel field: the
/// clicked character inside its wrapped value rows, 0 above them and the
/// line end below them (mirrors the create-db drag clamping). `field`
/// always indexes `values` - the caller only extends the anchored field.
fn form_extend_byte(
    area: Rect,
    demand: usize,
    values: &[&str],
    field: usize,
    x: u16,
    y: u16,
) -> usize {
    use crate::ui::dialogs::{byte_at_char, form_panel_viewport};
    let layout = form_panel_viewport(area, demand, values, field);
    let g = &layout.geoms[field];
    let value = values[field];
    if y < layout.body_y {
        return 0;
    }
    let rel_y = (y - layout.body_y) as usize + layout.scroll;
    if rel_y < g.value_y as usize {
        0
    } else if rel_y >= g.value_y as usize + g.rows {
        value.len()
    } else {
        let line = rel_y - g.value_y as usize;
        let col = x.saturating_sub(layout.content_x) as usize;
        let ci = (line * layout.cols + col).min(value.chars().count());
        byte_at_char(value, ci)
    }
}

/// Take the drag selection owned by `field`, normalised to `(start, end)`
/// bytes clamped to `len`. Editing keys consume it (typing replaces the
/// range); navigation drops it without effect. Returns `None` - leaving
/// no selection behind either way - when there is nothing to take.
fn take_form_selection(
    field: usize,
    selection: &mut Option<DragSelection<usize>>,
    len: usize,
) -> Option<(usize, usize)> {
    let range = selection.as_ref()?.range_for(field, len);
    *selection = None;
    range
}

impl App {
    /// Error toast shared by the registration-form saves.
    fn toast_form_error(&mut self, title: &str, message: String) {
        use crate::ui::toast::{ToastOptions, ToastVariant};
        self.toast_state.show(ToastOptions {
            title: Some(title.into()),
            message,
            variant: ToastVariant::Error,
            duration_ms: 6000,
        });
    }

    /// Success toast shared by the registration-form saves.
    fn toast_form_success(&mut self, title: &str, message: String) {
        use crate::ui::toast::{ToastOptions, ToastVariant};
        self.toast_state.show(ToastOptions {
            title: Some(title.into()),
            message,
            variant: ToastVariant::Success,
            duration_ms: 4000,
        });
    }

    /// Generic "this setting needs a restart" toast, shared by any setting
    /// the running process cannot re-read (the value is resolved once at
    /// startup and never again). Generic on purpose - a future restart-only
    /// setting calls the same helper rather than growing its own copy.
    pub(in crate::app) fn toast_restart_required(&mut self, title: &str) {
        use crate::ui::toast::{ToastOptions, ToastVariant};
        self.toast_state.show(ToastOptions {
            title: Some(title.into()),
            message: "Restart morpheus for this to take effect.".into(),
            variant: ToastVariant::Info,
            duration_ms: 10_000,
        });
    }

    /// Remove the entry selected in the settings list - an MCP server (its
    /// keyring credential is purged too), a user-registered ACP agent (the
    /// process registry is re-published without it), a user-registered
    /// provider, or an allowlist entry. Shared by the
    /// Delete/Backspace key path and the 🗑 glyph click, exactly the
    /// sessions-list pairing. Returns whether anything was removed.
    pub(in crate::app) fn remove_selected_settings_entry(&mut self) -> bool {
        if let Some(name) = self
            .settings_view
            .remove_selected_mcp_server(&mut self.setup)
        {
            // Purge the keyring credential too: a forgotten server must
            // not leave a live secret behind. Failures are non-fatal -
            // the entry is gone either way, and the store may be locked.
            if let Err(err) = morpheus::mcp::auth::forget_key(&name) {
                log::warn!("keyring cleanup for removed MCP server failed: {}", err);
            }
            self.setup.save();
            return true;
        }
        if self
            .settings_view
            .remove_selected_acp_agent(&mut self.setup)
            .is_some()
        {
            self.setup.save();
            // Re-publish the surviving set immediately so the removed
            // harness stops being offered without a restart. Lossy - the
            // same tolerance as boot: one stale entry (e.g. a name that no
            // longer validates) must not sink the whole re-publish and
            // leave the just-removed agent still offered.
            let dropped =
                morpheus_agents::acp::register_custom_agents_lossy(&self.setup.acp_agent_pairs());
            for err in dropped {
                log::warn!("re-publishing user-registered ACP agents: {err}");
            }
            return true;
        }
        if let Some(name) = self
            .settings_view
            .remove_selected_custom_provider(&mut self.setup)
        {
            // Purge the keyring credential too: a forgotten endpoint must
            // not leave a live secret behind (same contract as MCP).
            if let Err(err) =
                aiface::connector::forget_provider_key(&name, morpheus::KEYRING_SERVICE)
            {
                log::warn!("keyring cleanup for removed provider failed: {}", err);
            }
            self.setup.save();
            // Re-publish the surviving set immediately so the removed
            // endpoint stops being offered without a restart. Lossy - the
            // same tolerance as boot.
            if let Err(err) = aiface::connector::register_custom_providers(
                self.setup
                    .custom_provider_triples()
                    .into_iter()
                    .map(|(name, base_url, family)| (name, base_url, family.sdk_family()))
                    .collect(),
            ) {
                log::warn!("re-publishing user-registered providers: {err}");
            }
            return true;
        }
        {
            let previous_stations = self.setup.stations.clone();
            let previous_current = self.current_station.clone();
            if let Some(credential_ref) =
                self.settings_view.remove_selected_station(&mut self.setup)
            {
                let Some(lock) = self.setup.acquire_lock() else {
                    self.setup.stations = previous_stations;
                    self.current_station = previous_current;
                    self.toast_state.show(crate::ui::toast::ToastOptions {
                        title: Some("Station not removed".into()),
                        message: "Could not write settings. Try again.".into(),
                        variant: crate::ui::toast::ToastVariant::Error,
                        duration_ms: 4000,
                    });
                    return true;
                };
                let current_removed = self.current_station != self.setup.stations.default
                    && !self
                        .setup
                        .stations
                        .remote
                        .iter()
                        .any(|station| station.id == self.current_station);
                if current_removed {
                    self.current_station = morpheus::setup::stations::LOCAL_STATION.into();
                }
                if !self.setup.save_locked(&lock) {
                    self.setup.stations = previous_stations;
                    self.current_station = previous_current;
                    self.toast_state.show(crate::ui::toast::ToastOptions {
                        title: Some("Station not removed".into()),
                        message: "Could not write settings. Try again.".into(),
                        variant: crate::ui::toast::ToastVariant::Error,
                        duration_ms: 4000,
                    });
                    return true;
                }
                if current_removed {
                    self.toast_state.show(crate::ui::toast::ToastOptions {
                        title: Some("Station".into()),
                        message: "The current station was removed. Switched to local.".into(),
                        variant: crate::ui::toast::ToastVariant::Warning,
                        duration_ms: 5000,
                    });
                }
                if let Err(err) = morpheus::setup::stations::forget_credential(&credential_ref) {
                    log::warn!("keyring cleanup for removed station failed: {}", err);
                }
                return true;
            }
        }
        let area = self.settings_route_area(self.terminal_size());
        let previous_github = self.setup.github.clone();
        match self
            .settings_view
            .remove_selected_allowlist_entry(&mut self.setup, area)
        {
            Some(Allowlist::GitHub) => {
                self.save_github_settings(previous_github, "GitHub identity removed.");
                true
            }
            Some(_) => {
                self.setup.save();
                true
            }
            None => false,
        }
    }

    /// Validate and persist the MCP registration form. `build_mcp_entry`
    /// owns every rule (endpoint shape, timeout range, entry validation),
    /// so the form only adds the duplicate-name check. A directly typed
    /// API key goes to the OS keyring (`mcp:<name>`), never to setup.json;
    /// a `$VAR` reference is stored in the entry and resolved at dial time.
    /// Invalid input keeps the panel open with an error toast.
    pub(in crate::app) fn save_mcp_form_dialog(&mut self) -> bool {
        let Some(d) = self.dialog.current() else {
            return false;
        };
        let DialogType::McpForm {
            name,
            endpoint,
            timeout,
            api_key,
            ..
        } = &d.dialog_type
        else {
            return false;
        };
        let draft = match morpheus::mcp::build_mcp_entry(name, endpoint, timeout, api_key) {
            Ok(draft) => draft,
            Err(message) => {
                self.toast_form_error("Server not saved", message);
                return false;
            }
        };
        if self
            .setup
            .mcp
            .servers
            .iter()
            .any(|s| s.name == draft.entry.name)
        {
            self.toast_form_error(
                "Server not saved",
                format!(
                    "A server named “{}” is already registered.",
                    draft.entry.name
                ),
            );
            return false;
        }
        // Keyring FIRST: the entry is only persisted once the credential is
        // safely stored, so a failed store can never leave a server that
        // connects without its key. The typed secret is dropped right after.
        if let Some(key) = &draft.secret
            && let Err(err) = morpheus::mcp::auth::store_key(&draft.entry.name, key)
        {
            self.toast_form_error(
                "Server not saved",
                format!("Failed to store the API key in the OS keyring: {err}"),
            );
            return false;
        }
        let saved = draft.entry.name.clone();
        self.setup.mcp.servers.push(draft.entry);
        self.setup.save();
        self.toast_form_success(
            "MCP server added",
            format!("“{saved}” connects on the next agent loop."),
        );
        // The user confirmed with Enter: the draft served its purpose and
        // must not leak into the next registration.
        self.mcp_form_draft = None;
        true
    }

    /// Open the MCP registration form: all four fields on one panel.
    /// Prefills from the accidental-close draft (see
    /// [`crate::routes::settings::McpFormDraft`]) so closing the box
    /// without Enter never loses typed content; the draft is only dropped
    /// by a successful save or by the user erasing the fields themselves.
    pub(in crate::app) fn open_mcp_form(&mut self) {
        let draft = self.mcp_form_draft.clone().unwrap_or_default();
        self.dialog.show(DialogType::McpForm {
            name: draft.name,
            endpoint: draft.endpoint,
            timeout: draft.timeout,
            api_key: draft.api_key,
            field: draft.field,
            cursor_pos: draft.cursor_pos,
            selection: None,
        });
    }

    /// Refresh the MCP registration draft from the open form so an
    /// accidental close (Esc, click outside) can be reopened with
    /// everything the user had typed. A no-op unless the topmost dialog
    /// is an MCP form - in particular it never touches the draft after a
    /// successful save has cleared it.
    pub(in crate::app) fn sync_mcp_form_draft(&mut self) {
        let draft = self.dialog.current().and_then(|d| match &d.dialog_type {
            DialogType::McpForm {
                name,
                endpoint,
                timeout,
                api_key,
                field,
                cursor_pos,
                ..
            } => Some(crate::routes::settings::McpFormDraft {
                name: name.clone(),
                endpoint: endpoint.clone(),
                timeout: timeout.clone(),
                api_key: api_key.clone(),
                field: *field,
                cursor_pos: *cursor_pos,
            }),
            _ => None,
        });
        if let Some(draft) = draft {
            self.mcp_form_draft = Some(draft);
        }
    }
}

/// One editing step of a registration form's active line. `lines` are the
/// field texts in field order, `field`/`cursor_pos` the active position
/// (`cursor_pos` is a byte index into the active line). The last field is
/// word-op-free (it is a timeout in the hook form, a masked API key in the
/// MCP form), so Ctrl word jumps apply to every field but the last.
/// Up/Down first move between the value's wrapped visual lines and only
/// change fields at the first/last line. A mouse drag selection owned by
/// the active field is replaced by typing, paste and deletions; navigation
/// drops it. Returns whether the key was consumed.
fn drive_form_edit<const N: usize>(
    lines: [&mut String; N],
    field: &mut usize,
    cursor_pos: &mut usize,
    selection: &mut Option<DragSelection<usize>>,
    key: KeyEvent,
    cols: usize,
) -> bool {
    debug_assert!(N > 0, "a registration form always has fields");
    let last = N - 1;
    let word_ops = *field != last;
    // A selection only lives on the field that owns it; a stale one from
    // another field dies before any key can observe it.
    if selection.is_some_and(|sel| sel.field() != *field) {
        *selection = None;
    }
    match key.code {
        KeyCode::Up | KeyCode::Down => {
            let up = key.code == KeyCode::Up;
            // Inside a wrapped value: move between visual lines and
            // only leave the field at its first/last line.
            let moved = {
                let target = &mut *lines[*field];
                crate::util::word_ops::move_visual_line(target, *cursor_pos, cols, up)
            };
            if moved != *cursor_pos {
                *cursor_pos = moved;
            } else {
                *field = if !up {
                    (*field + 1).min(last)
                } else {
                    field.saturating_sub(1)
                };
                *cursor_pos = lines[*field].len();
            }
            // A field switch (or a plain move) is a new caret.
            *selection = None;
            true
        }
        KeyCode::Left => {
            let target = &mut *lines[*field];
            if key.modifiers.contains(KeyModifiers::CONTROL) && word_ops {
                *cursor_pos = crate::util::word_ops::find_word_start(target, *cursor_pos);
            } else if *cursor_pos > 0 {
                *cursor_pos = target.floor_char_boundary(*cursor_pos - 1);
            }
            *selection = None;
            true
        }
        KeyCode::Right => {
            let target = &mut *lines[*field];
            if key.modifiers.contains(KeyModifiers::CONTROL) && word_ops {
                *cursor_pos = crate::util::word_ops::find_word_end(target, *cursor_pos);
            } else if *cursor_pos < target.len() {
                let next = target.ceil_char_boundary(*cursor_pos + 1).min(target.len());
                *cursor_pos = next;
            }
            *selection = None;
            true
        }
        KeyCode::Home => {
            *cursor_pos = 0;
            *selection = None;
            true
        }
        KeyCode::End => {
            *cursor_pos = lines[*field].len();
            *selection = None;
            true
        }
        KeyCode::Delete => {
            let target = &mut *lines[*field];
            if let Some((s, e)) = take_form_selection(*field, selection, target.len()) {
                target.drain(s..e);
                *cursor_pos = s;
            } else if *cursor_pos < target.len() {
                let next = target.ceil_char_boundary(*cursor_pos + 1).min(target.len());
                target.drain(*cursor_pos..next);
            }
            true
        }
        KeyCode::Backspace => {
            let target = &mut *lines[*field];
            if let Some((s, e)) = take_form_selection(*field, selection, target.len()) {
                target.drain(s..e);
                *cursor_pos = s;
            } else if *cursor_pos > 0 {
                if key.modifiers.contains(KeyModifiers::CONTROL) && word_ops {
                    let start = crate::util::word_ops::find_word_start(target, *cursor_pos);
                    target.drain(start..*cursor_pos);
                    *cursor_pos = start;
                } else {
                    let char_start = target.floor_char_boundary(*cursor_pos - 1);
                    target.remove(char_start);
                    *cursor_pos = char_start;
                }
            }
            true
        }
        KeyCode::Char(ch) => {
            let target = &mut *lines[*field];
            if key.modifiers.contains(KeyModifiers::CONTROL) {
                // Ctrl+W deletes the word before the cursor (universal
                // terminal shortcut, same as the chat prompt and the
                // question dialog) - or the selected range when one is
                // active. Every other Ctrl+letter is consumed but ignored
                // (dropping a lingering selection) so it never leaks a
                // bare letter into the field - again matching the question
                // dialog.
                if ch == 'w' && word_ops {
                    if let Some((s, e)) = take_form_selection(*field, selection, target.len()) {
                        target.drain(s..e);
                        *cursor_pos = s;
                    } else if *cursor_pos > 0 {
                        let start = crate::util::word_ops::find_word_start(target, *cursor_pos);
                        target.drain(start..*cursor_pos);
                        *cursor_pos = start;
                    }
                } else {
                    *selection = None;
                }
                true
            } else {
                // Typing replaces the selected range (standard editor
                // behavior, chosen over the RAG form's clear-and-type).
                if let Some((s, e)) = take_form_selection(*field, selection, target.len()) {
                    target.drain(s..e);
                    *cursor_pos = s;
                }
                target.insert(*cursor_pos, ch);
                *cursor_pos += ch.len_utf8();
                true
            }
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::form_extend_byte;
    use crate::ui::dialogs::{dialog_panel_demand, form_panel_viewport};
    use ratatui::layout::Rect;

    #[test]
    fn extending_above_a_scrolled_body_clamps_to_start() {
        let area = Rect::new(0, 0, 60, 7);
        let long = "a".repeat(220);
        let values = [long.as_str(), "second", "third", "fourth"];
        let demand = dialog_panel_demand(None);
        let layout = form_panel_viewport(area, demand, &values, 0);
        assert!(layout.scroll > 0, "the long first field must scroll");
        assert!(layout.scroll >= layout.geoms[0].value_y as usize);
        assert_eq!(
            form_extend_byte(area, demand, &values, 0, layout.content_x + 1, area.y),
            0,
            "a pointer above the visible body must stay at the field start"
        );
    }
}
