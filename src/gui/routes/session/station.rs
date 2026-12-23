use gpui::Context;
use morpheus::{
    assembly::{agent_runtime, config::AgentConfig},
    harness::{Mode, PermissionAction},
    server::{
        client::{self, Change, Remote},
        protocol::{self, Answer, Request, Start, Status, Update},
    },
    session::reply::ReplyAttempt,
    types::AgentActivity,
};
use std::sync::{Arc, atomic::AtomicBool};
use tokio::sync::{Notify, mpsc};

use super::{Approval, Chat, Turn};
use crate::routes::session::{AttentionChanged, TitleChanged, question};

pub(in crate::routes::session) struct StationChat {
    id: String,
    session: Option<String>,
    known: bool,
    turn: Option<String>,
    question: Option<u64>,
}

impl Chat {
    pub(crate) fn new_station(
        config: Arc<AgentConfig>,
        id: String,
        session: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut chat = Self::new(config, cx);
        chat.session.id =
            morpheus::station::session_key(&id, session.as_deref().unwrap_or("draft"));
        chat.session.title = format!("Station {id}");
        chat.station = Some(StationChat {
            id,
            known: session.is_some(),
            session,
            turn: None,
            question: None,
        });
        if chat.station.as_ref().is_some_and(|station| station.known) {
            chat.run_station(None, Mode::Build, cx);
        }
        chat
    }

    pub(crate) fn station_id(&self) -> Option<&str> {
        self.station.as_ref().map(|station| station.id.as_str())
    }

    pub(crate) fn reload_station(&mut self, cx: &mut Context<Self>) {
        if !self.is_busy()
            && self
                .station
                .as_ref()
                .is_some_and(|station| station.session.is_some())
        {
            self.run_station(None, self.prompt.read(cx).main_mode(), cx);
        }
    }

    pub(crate) fn station_error(&mut self, error: String, cx: &mut Context<Self>) {
        self.error(error);
        cx.notify();
    }

    pub(in crate::routes::session) fn station_submit(
        &mut self,
        text: String,
        images: Vec<Vec<u8>>,
        mode: Mode,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() {
            self.prompt
                .update(cx, |prompt, cx| prompt.restore_submission(text, images, cx));
            return;
        }
        let Some(station) = &mut self.station else {
            return;
        };
        let start = (|| {
            let session = match &station.session {
                Some(id) => id.clone(),
                None => protocol::new_id()?,
            };
            let turn = protocol::new_id()?;
            station.session = Some(session.clone());
            station.turn = Some(turn.clone());
            Ok::<_, String>(Start {
                session,
                turn,
                new: !station.known,
                text,
                mode: Some(mode),
                interactive: true,
                images: images
                    .iter()
                    .map(|image| aiface::connector::ImageBlock::png(image).into())
                    .collect(),
            })
        })();
        match start {
            Ok(start) => self.run_station(Some(start), mode, cx),
            Err(error) => self.station_error(error, cx),
        }
    }

    fn run_station(&mut self, start: Option<Start>, mode: Mode, cx: &mut Context<Self>) {
        let Some(station) = self.station.as_ref() else {
            return;
        };
        let Some(session) = station.session.clone() else {
            return;
        };
        let id = station.id.clone();
        let (out, mut changes) = mpsc::channel(128);
        let worker =
            agent_runtime().spawn(async move { client::session(&id, &session, start, &out).await });
        self.turn = Some(Turn {
            stop: Arc::new(AtomicBool::new(false)),
            cancel_assembly: Arc::new(Notify::new()),
            answer: mpsc::unbounded_channel().0,
            permission: mpsc::unbounded_channel().0,
            approval: None,
            question: None,
            activity: AgentActivity::Working,
            stopping: false,
            mode,
            queued_input: None,
            config: self.config.clone(),
            reply: ReplyAttempt::new(),
            coworker: None,
            external_start: None,
        });
        self.prompt.update(cx, |prompt, cx| {
            prompt.set_busy(true, cx);
            prompt.set_queueable(false, None, cx);
        });
        cx.spawn(async move |chat, cx| {
            while let Some(change) = changes.recv().await {
                if chat
                    .update(cx, |chat, cx| chat.station_change(change, cx))
                    .is_err()
                {
                    return;
                }
            }
            let result = worker
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = chat.update(cx, |chat, cx| {
                chat.turn = None;
                if let Some(station) = &mut chat.station {
                    station.question = None;
                }
                chat.prompt
                    .update(cx, |prompt, cx| prompt.set_busy(false, cx));
                if let Err(error) = result {
                    chat.error(error);
                }
                cx.emit(AttentionChanged);
                cx.notify();
            });
        })
        .detach();
    }

    fn station_change(&mut self, change: Change, cx: &mut Context<Self>) {
        let (Some(station), Some(turn)) = (&mut self.station, &mut self.turn) else {
            return;
        };
        match change {
            Change::Snapshot(snapshot) => {
                let snapshot = *snapshot;
                let mut session = snapshot.session;
                session.id = morpheus::station::session_key(&station.id, &session.id);
                self.session = session;
                station.known = true;
                if let Some(active) = snapshot.turn {
                    station.turn = Some(active.id);
                }
                turn.reply = snapshot
                    .streaming_message
                    .as_deref()
                    .map_or_else(ReplyAttempt::new, ReplyAttempt::for_message);
                if let Some(mode) = self.session.execution.primary_mode {
                    self.prompt.update(cx, |prompt, _| {
                        prompt.set_primary_harness(false, Some(mode))
                    });
                }
                turn.approval = None;
                turn.question = None;
                station.question = None;
                self.reset_transcript();
                cx.emit(AttentionChanged);
                cx.emit(TitleChanged);
                if let Some(update) = snapshot.pending {
                    self.station_change(Change::Update(update), cx);
                }
            }
            Change::Update(Update::Permission {
                request,
                tool,
                description,
                args,
            }) => {
                turn.approval = Some(Approval {
                    id: request,
                    tool,
                    description,
                    args,
                });
                cx.emit(AttentionChanged);
            }
            Change::Update(Update::Question { request, questions }) => {
                station.question = Some(request);
                turn.question = Some(question::Form::new(request, questions, cx));
                cx.emit(AttentionChanged);
            }
            Change::Update(Update::InteractionClosed { request }) => {
                if turn
                    .approval
                    .as_ref()
                    .is_some_and(|approval| approval.id == request)
                {
                    turn.approval = None;
                }
                if station.question == Some(request) {
                    station.question = None;
                    turn.question = None;
                }
                cx.emit(AttentionChanged);
            }
            Change::Update(Update::Finished(Status::Failed(error))) => self.error(error),
            Change::Update(Update::Finished(Status::Interrupted)) => {
                self.error("The Station restarted during this turn. Its latest saved history was recovered.".into());
            }
            Change::Update(update) => {
                if morpheus::server::projection::apply(
                    &mut self.session,
                    &mut turn.reply,
                    station.turn.as_deref().unwrap_or(""),
                    &update,
                ) {
                    self.reset_transcript();
                }
            }
        }
        self.stream_redraw.schedule(cx);
    }

    fn station_control(&mut self, answer: Option<(u64, Answer)>, cx: &mut Context<Self>) {
        let Some(station) = &self.station else { return };
        let (Some(session), Some(turn)) = (station.session.clone(), station.turn.clone()) else {
            return;
        };
        let request = match answer {
            Some((request, answer)) => Request::Respond {
                session,
                turn,
                request,
                answer,
            },
            None => Request::Cancel { session, turn },
        };
        let id = station.id.clone();
        let worker = agent_runtime()
            .spawn(async move { Remote::connect(&id).await?.request(request).await });
        cx.spawn(async move |chat, cx| {
            let result = worker
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            if let Err(error) = result {
                let _ = chat.update(cx, |chat, cx| chat.station_error(error, cx));
            }
        })
        .detach();
    }

    pub(super) fn station_cancel(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            self.station_control(None, cx);
        }
    }

    pub(super) fn station_approve(
        &mut self,
        id: u64,
        action: PermissionAction,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.station.is_none() {
            return false;
        }
        if self
            .turn
            .as_ref()
            .and_then(|turn| turn.approval.as_ref())
            .is_some_and(|approval| approval.id == id)
        {
            let answer = match action {
                PermissionAction::Allow => Answer::Permit,
                PermissionAction::AllowOnce => Answer::PermitOnce,
                PermissionAction::Deny => Answer::Deny,
            };
            self.station_control(Some((id, answer)), cx);
        }
        true
    }

    pub(in crate::routes::session) fn station_questions(
        &mut self,
        answers: Result<Vec<morpheus_tools::question::types::AnswerItem>, String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.station.as_ref().and_then(|station| station.question) {
            self.station_control(
                Some((id, answers.map_or(Answer::Dismiss, Answer::Questions))),
                cx,
            );
        }
    }
}
