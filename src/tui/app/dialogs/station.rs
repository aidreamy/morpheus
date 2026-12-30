//! `/stations` and Settings → Default station pickers.
//!
//! Both reuse the same searchable station list. `/stations` sets the
//! station for the current session/draft only; Settings changes the global
//! default used when a new session starts.

use crossterm::event::KeyCode;

use crate::component::list_dialog::FilterState;
use crate::ui::dialogs::{DialogType, StationTarget};
use crate::ui::station_list;

use super::super::App;

impl App {
    /// Open the station picker for the current session/draft (`/stations`).
    pub(in crate::app) fn open_station_dialog(&mut self) {
        self.open_station_picker(StationTarget::Session);
    }

    /// Open the global default-station picker (Settings → Servers).
    pub(in crate::app) fn open_default_station_dialog(&mut self) {
        self.open_station_picker(StationTarget::Default);
    }

    fn open_station_picker(&mut self, target: StationTarget) {
        let stations = &self.setup.stations;
        let current = match target {
            StationTarget::Session => self.current_station.clone(),
            StationTarget::Default => stations.default.clone(),
        };
        let rows: Vec<_> = stations.rows().collect();
        let selected = rows.iter().position(|row| row.id == current).unwrap_or(0);
        self.slash_menu.visible = false;
        self.prompt_view.clear_all();
        self.dialog.show(DialogType::StationList {
            rows,
            current,
            target,
            filter: FilterState {
                selected,
                ..FilterState::default()
            },
        });
    }

    pub(in crate::app) fn is_station_dialog_visible(&self) -> bool {
        self.dialog
            .current()
            .is_some_and(|d| matches!(d.dialog_type, DialogType::StationList { .. }))
    }

    /// Keyboard handling while the station picker is on top: Up/Down walk the
    /// filtered stations (wrapping), Enter applies the highlighted row to its
    /// target, Esc closes, and typing/Backspace edits the search.
    pub(in crate::app) fn handle_station_dialog_key(&mut self, key: KeyCode) -> bool {
        if !self.is_station_dialog_visible() {
            return false;
        }
        match key {
            KeyCode::Up => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::StationList { rows, filter, .. } = &mut d.dialog_type
                {
                    let len = station_list::filtered(rows, &filter.filter).len();
                    filter.select_prev(len);
                }
                true
            }
            KeyCode::Down => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::StationList { rows, filter, .. } = &mut d.dialog_type
                {
                    let len = station_list::filtered(rows, &filter.filter).len();
                    filter.select_next(len);
                }
                true
            }
            KeyCode::Enter => {
                let picked = self.dialog.current().and_then(|d| {
                    let DialogType::StationList {
                        rows,
                        target,
                        filter,
                        ..
                    } = &d.dialog_type
                    else {
                        return None;
                    };
                    station_list::filtered(rows, &filter.filter)
                        .get(filter.selected)
                        .map(|row| (*target, row.id.clone()))
                });
                if let Some((target, id)) = picked {
                    match target {
                        StationTarget::Session => {
                            self.current_station = id;
                            if self.current_station == morpheus::setup::stations::LOCAL_STATION
                                && self.primary_turn_slot_idle()
                                && self.edit_hold_queue.is_none()
                                && let Some(session) = self.state.current_session_id.clone()
                                && self
                                    .state
                                    .pending_queues
                                    .get(&session)
                                    .is_some_and(|queue| !queue.is_empty())
                            {
                                if self.queue_actions_hold_active() {
                                    if let Some(queue) = self.state.pending_queues.get_mut(&session)
                                    {
                                        queue.resume_when_idle = true;
                                    }
                                } else {
                                    self.resume_pending_chain(&session);
                                }
                            }
                        }
                        StationTarget::Default => self.save_default_station(id),
                    }
                }
                self.dialog.pop();
                true
            }
            KeyCode::Esc => {
                self.dialog.pop();
                true
            }
            KeyCode::Backspace => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::StationList { filter, .. } = &mut d.dialog_type
                {
                    filter.pop_char();
                }
                true
            }
            KeyCode::Char(ch) => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::StationList { filter, .. } = &mut d.dialog_type
                {
                    filter.push_char(ch);
                }
                true
            }
            _ => false,
        }
    }

    fn save_default_station(&mut self, id: String) {
        use crate::ui::toast::{ToastOptions, ToastVariant};

        let previous = self.setup.stations.default.clone();
        self.setup.stations.default.clone_from(&id);
        if let Err(error) = self.setup.stations.validate() {
            self.setup.stations.default = previous;
            self.toast_state.show(ToastOptions {
                title: Some("Default station".into()),
                message: error,
                variant: ToastVariant::Error,
                duration_ms: 4000,
            });
            return;
        }
        let Some(lock) = self.setup.acquire_lock() else {
            self.setup.stations.default = previous;
            self.toast_state.show(ToastOptions {
                title: Some("Default station".into()),
                message: "Could not save settings. Try again.".into(),
                variant: ToastVariant::Error,
                duration_ms: 4000,
            });
            return;
        };
        if !self.setup.save_locked(&lock) {
            self.setup.stations.default = previous;
            self.toast_state.show(ToastOptions {
                title: Some("Default station".into()),
                message: "Could not save settings. Try again.".into(),
                variant: ToastVariant::Error,
                duration_ms: 4000,
            });
        }
    }
}
