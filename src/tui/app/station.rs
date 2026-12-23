use morpheus::{
    server::{
        client::{self, Change, Remote},
        protocol::{self, Answer, Request, Start, Status, Update},
    },
    session::reply::ReplyAttempt,
    station::{self, LOCAL},
    types::{AgentActivity, Message, MessageRole, Part, SessionStatus, TextPart, now_ms},
};
use tokio::sync::{
    mpsc::{Receiver, error::TryRecvError},
    oneshot,
};

use super::App;
use crate::{
    component::list_dialog::FilterState,
    routes::session::permission::{PermissionAction, PermissionRequest},
    ui::dialogs::{ChoiceAction, DialogType},
};

#[derive(Default)]
pub(super) struct State {
    station: Option<String>,
    session: Option<String>,
    known: bool,
    turn: Option<String>,
    interaction: Option<u64>,
    changes: Option<Receiver<Change>>,
    runner: Option<oneshot::Receiver<Result<(), String>>>,
    index: Option<oneshot::Receiver<Vec<String>>>,
    control: Option<oneshot::Receiver<Result<(), String>>>,
    reply: ReplyAttempt,
}

impl App {
    pub(super) fn station_active(&self) -> bool {
        self.station.station.is_some()
    }

    pub(super) fn station_command(&mut self, id: &str) {
        let choices = match station::choices() {
            Ok(choices) => choices,
            Err(error) => {
                self.station_error(error);
                return;
            }
        };
        let id = id.trim();
        if id.is_empty() {
            self.show_station_choices(choices);
        } else if choices.iter().any(|(choice, _)| choice == id) {
            self.select_station(id);
        } else {
            self.station_error(format!("Station '{id}' is not configured"));
        }
    }

    fn show_station_choices(&mut self, options: Vec<(String, String)>) {
        let current = self.station.station.as_deref().unwrap_or(LOCAL);
        let mut filter = FilterState::new();
        filter.selected = options
            .iter()
            .position(|(id, _)| id == current)
            .unwrap_or_default();
        self.dialog.show(DialogType::ChoiceList {
            action: ChoiceAction::Station,
            title: "Stations".into(),
            subtitle: None,
            options,
            current: current.into(),
            search: true,
            filter,
        });
    }

    pub(super) fn select_station(&mut self, id: &str) {
        if !self.station_active() && self.state.status == SessionStatus::Working {
            self.station_error(
                "Wait for the current local turn to finish before switching Stations".into(),
            );
        } else if id == LOCAL {
            self.leave_station();
            self.start_new_local_session();
        } else {
            self.enter_station(id, None);
        }
    }

    pub(super) fn open_station_session(&mut self, key: &str) -> bool {
        let Some((station, id)) = station::split_key(key) else {
            return false;
        };
        if !self.station_active() && self.state.status == SessionStatus::Working {
            self.station_error(
                "Wait for the current local turn to finish before opening a Station session".into(),
            );
            return false;
        }
        self.enter_station(station, Some(id));
        self.run_station(None);
        true
    }

    pub(super) fn station_new_session(&mut self) -> bool {
        let Some(station) = self.station.station.clone() else {
            return false;
        };
        self.enter_station(&station, None);
        true
    }

    fn enter_station(&mut self, station: &str, session: Option<&str>) {
        if self.station_active() {
            self.leave_station();
        } else {
            self.persist_and_release_current_session();
            self.state.current_session_id = None;
        }
        self.close_agents_split();
        self.show_native_history(None);
        if self.left_panel == crate::left_panel::Mode::Explorer {
            self.left_panel = crate::left_panel::Mode::History;
            self.explorer_menu = None;
        }
        self.state.right_panel = crate::routes::session::right_panel::types::RightPanelState::new();
        self.speech.clear_targets();
        self.state.mode = self
            .setup
            .persisted_mode()
            .filter(|mode| mode.is_agent())
            .unwrap_or(morpheus::harness::Mode::Build);
        self.station.station = Some(station.into());
        self.station.session = session.map(str::to_owned);
        self.station.known = session.is_some();
        self.station_placeholder();
    }

    fn station_placeholder(&mut self) {
        let Some(station) = self.station.station.as_deref() else {
            return;
        };
        let key = station::session_key(station, self.station.session.as_deref().unwrap_or("draft"));
        self.state
            .add_empty_session(key.clone(), format!("Station {station}"), now_ms());
        self.state.current_session_id = Some(key);
        self.session_view.scroll_to_bottom();
        self.prompt_view.focus();
    }

    pub(super) fn leave_station(&mut self) {
        if !self.station_active() {
            return;
        }
        if let Some(id) = self.state.current_session_id.take() {
            self.state.session_cache.pop(&id);
        }
        self.station.runner = None;
        self.station.changes = None;
        self.station.station = None;
        self.station.session = None;
        self.station.turn = None;
        self.station.interaction = None;
        self.station.control = None;
        self.permission_dialog.visible = false;
        self.question_dialog.visible = false;
        self.station_idle();
    }

    pub(super) fn submit_station(&mut self, text: String) {
        if self.station.runner.is_some() {
            self.prompt_view.set_draft(text);
            return;
        }
        let result = (|| {
            let session = match &self.station.session {
                Some(id) => id.clone(),
                None => protocol::new_id()?,
            };
            let turn = protocol::new_id()?;
            self.station.session = Some(session.clone());
            self.station.turn = Some(turn.clone());
            let images = std::mem::take(&mut self.pending_user_images)
                .into_iter()
                .map(Into::into)
                .collect();
            self.run_station(Some(Start {
                session,
                turn,
                new: !self.station.known,
                text,
                mode: Some(self.state.mode),
                images,
                interactive: true,
            }));
            Ok::<_, String>(())
        })();
        if let Err(error) = result {
            self.station_error(error);
        }
    }

    fn run_station(&mut self, start: Option<Start>) {
        let (Some(station), Some(id)) =
            (self.station.station.clone(), self.station.session.clone())
        else {
            return;
        };
        let (sender, changes) = tokio::sync::mpsc::channel(128);
        self.station.changes = Some(changes);
        self.station.reply = ReplyAttempt::new();
        let (finished, task) = oneshot::channel();
        self.station.runner = Some(task);
        self.tokio_handle.spawn(async move {
            let result = client::session(&station, &id, start, &sender).await;
            drop(sender);
            let _ = finished.send(result);
        });
        self.state.status = SessionStatus::Working;
        self.session_view.scroll_to_bottom();
        self.set_agent_activity(AgentActivity::Working);
    }

    pub(super) fn refresh_station_index(&mut self) {
        if self.station.index.is_none()
            && (!self.setup.stations.is_empty() || std::env::var_os("MORPHEUS_STATIONS").is_some())
        {
            let (sender, index) = oneshot::channel();
            self.station.index = Some(index);
            self.tokio_handle.spawn(async move {
                let _ = sender.send(client::refresh_index().await);
            });
        }
    }

    pub(in crate::app) fn refresh_station_rows(&mut self) {
        self.state.session_summaries = station::session_rows(self.session_store.list_sessions());
    }

    pub(super) fn poll_station(&mut self) {
        if let Some(result) = finished(&mut self.station.index) {
            self.refresh_station_rows();
            if let Ok(errors) = result
                && !errors.is_empty()
            {
                self.station_error(errors.join("\n"));
            }
        }
        if let Some(Ok(Err(error))) = finished(&mut self.station.control) {
            self.station_error(error);
        }
        loop {
            match self.station.changes.as_mut().map(Receiver::try_recv) {
                Some(Ok(change)) => self.station_change(change),
                Some(Err(TryRecvError::Disconnected)) => {
                    self.station.changes = None;
                    break;
                }
                _ => break,
            }
        }
        if self.station.changes.is_none()
            && let Some(result) = finished(&mut self.station.runner)
        {
            self.station_idle();
            match result {
                Ok(Ok(())) => {}
                Ok(Err(error)) => self.station_error(error),
                Err(error) => self.station_error(error.to_string()),
            }
        }
    }

    fn station_change(&mut self, change: Change) {
        match change {
            Change::Snapshot(snapshot) => {
                let snapshot = *snapshot;
                self.station.reply = snapshot
                    .streaming_message
                    .as_deref()
                    .map_or_else(ReplyAttempt::new, ReplyAttempt::for_message);
                let mut session = snapshot.session;
                self.station.known = true;
                if let Some(turn) = snapshot.turn {
                    self.station.turn = Some(turn.id);
                }
                self.state.mode = session.execution.primary_mode.unwrap_or(self.state.mode);
                let Some(station) = self.station.station.as_deref() else {
                    return;
                };
                let key = station::session_key(station, &session.id);
                if let Some(previous) = self.state.current_session_id.replace(key.clone()) {
                    self.state.session_cache.pop(&previous);
                }
                session.id = key.clone();
                self.state.put_cached(key, session);
                self.refresh_station_rows();
                self.station.interaction = None;
                self.permission_dialog.visible = false;
                self.question_dialog.visible = false;
                if let Some(pending) = snapshot.pending {
                    self.station_change(Change::Update(pending));
                }
            }
            Change::Update(Update::Permission {
                request,
                tool,
                description,
                args,
            }) => {
                self.station.interaction = Some(request);
                self.permission_dialog.request = Some(PermissionRequest {
                    tool,
                    description,
                    args,
                });
                self.permission_dialog.visible = true;
                self.permission_dialog.selected = 1;
            }
            Change::Update(Update::Question { request, questions }) => {
                self.station.interaction = Some(request);
                self.question_dialog.show_questions(questions);
                self.prompt_view.blur();
            }
            Change::Update(Update::InteractionClosed { request }) => {
                if self.station.interaction == Some(request) {
                    self.station.interaction = None;
                    self.permission_dialog.visible = false;
                    self.question_dialog.visible = false;
                    self.prompt_view.focus();
                }
            }
            Change::Update(Update::Finished(status)) => {
                self.station_idle();
                match status {
                    Status::Failed(error) => self.station_error(error),
                    Status::Interrupted => self.station_error("The Station restarted during this turn. Its latest saved history was recovered.".into()),
                    _ => {}
                }
            }
            Change::Update(update) => {
                if let (Some(session), Some(turn)) = (
                    self.state.current_session_mut(),
                    self.station.turn.as_deref(),
                ) && morpheus::server::projection::apply(
                    session,
                    &mut self.station.reply,
                    turn,
                    &update,
                ) {
                    self.session_view.scroll_to_bottom();
                }
            }
        }
    }

    fn station_idle(&mut self) {
        self.state.status = SessionStatus::Idle;
        self.set_agent_activity(AgentActivity::Working);
        self.station.interaction = None;
        self.permission_dialog.visible = false;
        self.question_dialog.visible = false;
    }

    pub(super) fn station_error(&mut self, error: String) {
        if self.state.current_session_id.is_none() {
            let id = "remote:local:error".to_owned();
            self.state
                .add_empty_session(id.clone(), "Stations".into(), now_ms());
            self.state.current_session_id = Some(id);
        }
        if let Some(session) = self.state.current_session_mut() {
            session.messages.push(Message {
                id: format!("msg-err-station-{}", session.messages.len()),
                role: MessageRole::Assistant,
                parts: vec![Part::Text(TextPart {
                    text: format!("Error: {error}"),
                    synthetic: false,
                })],
                created_at: now_ms(),
                agent: None,
                model: None,
            });
        }
        self.session_view.scroll_to_bottom();
    }

    fn station_control(&mut self, request: Request) {
        let Some(station) = self.station.station.clone() else {
            return;
        };
        let (result, control) = oneshot::channel();
        self.station.control = Some(control);
        self.tokio_handle.spawn(async move {
            let response = async {
                Remote::connect(&station)
                    .await?
                    .request(request)
                    .await
                    .map(|_| ())
            }
            .await;
            let _ = result.send(response);
        });
    }

    pub(super) fn cancel_station_turn(&mut self) -> bool {
        if self.station.runner.is_none() {
            return false;
        }
        if let (Some(session), Some(turn)) =
            (self.station.session.clone(), self.station.turn.clone())
        {
            self.station_control(Request::Cancel { session, turn });
        }
        true
    }

    fn station_answer(&mut self, answer: Answer) -> bool {
        let (Some(session), Some(turn), Some(request)) = (
            self.station.session.clone(),
            self.station.turn.clone(),
            self.station.interaction,
        ) else {
            return false;
        };
        if self.station.control.is_some() {
            return true;
        }
        self.station_control(Request::Respond {
            session,
            turn,
            request,
            answer,
        });
        true
    }

    pub(super) fn station_permission_answer(&mut self, action: PermissionAction) -> bool {
        self.station_answer(match action {
            PermissionAction::Allow => Answer::Permit,
            PermissionAction::AllowOnce => Answer::PermitOnce,
            PermissionAction::Deny => Answer::Deny,
        })
    }

    pub(super) fn station_question_answer(
        &mut self,
        answer: Option<Vec<morpheus_tools::question::types::AnswerItem>>,
    ) -> bool {
        self.station_answer(answer.map_or(Answer::Dismiss, Answer::Questions))
    }
}

fn finished<T>(
    task: &mut Option<oneshot::Receiver<T>>,
) -> Option<Result<T, oneshot::error::TryRecvError>> {
    match task.as_mut()?.try_recv() {
        Err(oneshot::error::TryRecvError::Empty) => None,
        result => {
            *task = None;
            Some(result)
        }
    }
}
