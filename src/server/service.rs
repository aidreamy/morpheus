use std::{
    collections::{HashMap, VecDeque},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use aiface::connector::ImageBlock;
use parking_lot::Mutex;
use tokio::sync::{Semaphore, mpsc, watch};

use crate::{
    assembly::{
        agent_runtime, assemble, config::AgentConfig, run_assembled_loop, session_affinity_id,
    },
    harness::{
        ContextManagerState, HarnessEvent, PermissionAction, agent_coworkers::CoworkerRegistry,
    },
    session::{
        reply::ReplyAttempt,
        store::{SessionStore, workspace_hash},
    },
    setup::{Setup, data_dir_override, settings::enabled_hooks},
    station,
    types::{FilePart, Message, MessageRole, Part, Session, TextPart, ToolStatus, now_ms},
};

use super::protocol::{
    Answer, ErrorCode, Event, Failure, Request, Response, Snapshot, Start, Status, TurnState,
    Update, VERSION,
};

const RETAINED_EVENTS: usize = 1024;
const RETAINED_TURNS: usize = 64;
const MAX_EVENT_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
pub struct Service(Arc<Host>);

struct Host {
    id: String,
    config: AgentConfig,
    hooks: crate::setup::Hooks,
    store: SessionStore,
    turns: Mutex<HashMap<String, Arc<Turn>>>,
    work: Arc<Semaphore>,
    closing: AtomicBool,
}

pub(super) struct Turn {
    id: String,
    data: Mutex<TurnData>,
    revision: watch::Sender<u64>,
    stop: Arc<AtomicBool>,
    answers: mpsc::UnboundedSender<
        std::result::Result<Vec<morpheus_tools::question::types::AnswerItem>, String>,
    >,
    permissions: mpsc::UnboundedSender<PermissionAction>,
}

struct TurnData {
    session: Session,
    status: Status,
    events: VecDeque<(Event, usize)>,
    bytes: usize,
    sequence: u64,
    pending: Option<Update>,
    ended: Option<std::time::Instant>,
    streaming_message: Option<String>,
}

type Result<T> = std::result::Result<T, Failure>;

fn failure(code: ErrorCode, message: impl Into<String>) -> Failure {
    Failure {
        code,
        message: message.into(),
    }
}

impl Service {
    pub fn new(id: String, workspace: &Path, setup: &Setup) -> std::result::Result<Self, String> {
        if !station::valid_id(&id) {
            return Err("Invalid Station ID".into());
        }
        let workspace = workspace
            .canonicalize()
            .map_err(|error| format!("Workspace {}: {error}", workspace.display()))?;
        if !workspace.is_dir() {
            return Err("The workspace must be a directory".into());
        }
        let hash = workspace_hash(&workspace);
        let mut base = data_dir_override();
        if id != station::LOCAL {
            base = base.join("stations").join(&id);
        }
        let cwd = workspace.to_str().ok_or("Workspace path must be UTF-8")?;
        setup.native_transport.apply();
        Ok(Self(Arc::new(Host {
            id,
            config: AgentConfig::initialize(setup, cwd),
            hooks: setup.hooks.clone(),
            store: SessionStore::with_dir(base.join("sessions").join(&hash), hash)
                .with_workspace(workspace),
            turns: Mutex::default(),
            work: Arc::new(Semaphore::new(8)),
            closing: AtomicBool::new(false),
        })))
    }

    pub async fn request(&self, request: Request) -> Result<Response> {
        match request {
            Request::Initialize => Ok(Response::Initialized {
                station: self.0.id.clone(),
                version: VERSION,
            }),
            Request::List => {
                let store = self.0.store.clone();
                let rows = blocking(move || {
                    let mut rows = store.list_sessions();
                    rows.sort_by(station::compare_rows);
                    Ok(rows)
                })
                .await?;
                Ok(Response::Sessions(rows))
            }
            Request::Read { session } => {
                check_id(&session)?;
                if let Some(turn) = self.0.turns.lock().get(&session).cloned() {
                    let data = turn.data.lock();
                    return Ok(Response::Session(Box::new(Snapshot {
                        session: data.session.clone(),
                        turn: Some(TurnState {
                            id: turn.id.clone(),
                            status: data.status.clone(),
                        }),
                        cursor: data.sequence,
                        pending: data.pending.clone(),
                        streaming_message: data.streaming_message.clone(),
                    })));
                }
                let store = self.0.store.clone();
                let snapshot = blocking(move || {
                    let session = store.load_session(&session).ok_or_else(missing_session)?;
                    let mut turn = session.execution.station_turn.clone();
                    if let Some(turn) = &mut turn
                        && turn.status == Status::Running
                    {
                        turn.status = Status::Interrupted;
                    }
                    Ok(Snapshot {
                        session,
                        turn,
                        cursor: 0,
                        pending: None,
                        streaming_message: None,
                    })
                })
                .await?;
                Ok(Response::Session(Box::new(snapshot)))
            }
            Request::Start(start) => self.start(start).await,
            Request::Cancel { session, turn } => {
                let turn = self.turn(&session, &turn)?;
                turn.stop.store(true, Ordering::Relaxed);
                Ok(Response::Accepted)
            }
            Request::Respond {
                session,
                turn,
                request,
                answer,
            } => {
                self.turn(&session, &turn)?.respond(request, answer)?;
                Ok(Response::Accepted)
            }
        }
    }

    pub(super) fn turn(&self, session: &str, turn: &str) -> Result<Arc<Turn>> {
        self.0
            .turns
            .lock()
            .get(session)
            .filter(|active| active.id == turn)
            .cloned()
            .ok_or_else(|| {
                failure(
                    ErrorCode::NotFound,
                    "Turn stream expired or the Station restarted. Read the session to recover.",
                )
            })
    }

    pub async fn shutdown(&self) {
        self.0.closing.store(true, Ordering::Release);
        let turns: Vec<_> = self.0.turns.lock().values().cloned().collect();
        for turn in &turns {
            turn.stop.store(true, Ordering::Relaxed);
        }
        for turn in turns {
            let mut changes = turn.revision.subscribe();
            while turn.data.lock().status == Status::Running {
                if changes.changed().await.is_err() {
                    break;
                }
            }
        }
    }

    async fn start(&self, start: Start) -> Result<Response> {
        check_id(&start.session)?;
        check_id(&start.turn)?;
        if start.text.trim().is_empty() && start.images.is_empty() {
            return Err(failure(ErrorCode::Invalid, "A turn needs text or an image"));
        }
        let host = self.clone();
        // Once admitted this task owns the execution even if the POST or
        // parent subscription disappears before reading the acknowledgement.
        let turn = start.turn.clone();
        blocking(move || host.admit(start)).await?;
        Ok(Response::Started { turn })
    }

    fn admit(&self, start: Start) -> Result<()> {
        let mut turns = self.0.turns.lock();
        if self.0.closing.load(Ordering::Acquire) {
            return Err(failure(ErrorCode::Unavailable, "Station is shutting down"));
        }
        if let Some(turn) = turns.get(&start.session) {
            if turn.id == start.turn {
                return check_submission(&turn.data.lock().session, &start);
            }
            if turn.data.lock().status == Status::Running {
                return Err(failure(
                    ErrorCode::Conflict,
                    "A turn is already running in this session",
                ));
            }
        }
        let store = &self.0.store;
        let (session, context) = match store.load_session_with_context(&start.session) {
            Some((session, context)) => {
                if session
                    .execution
                    .station_turn
                    .as_ref()
                    .is_some_and(|turn| turn.id == start.turn)
                {
                    return check_submission(&session, &start);
                }
                if session
                    .messages
                    .iter()
                    .any(|message| message.id == format!("msg-{}", start.turn))
                {
                    return Err(failure(
                        ErrorCode::Conflict,
                        "This turn ID was already used in the session",
                    ));
                }
                if start.new {
                    return Err(failure(ErrorCode::Conflict, "Session ID already exists"));
                }
                (session, context)
            }
            None if start.new => (new_session(&start), None),
            None => return Err(missing_session()),
        };
        let mode = start
            .mode
            .or(session.execution.primary_mode)
            .unwrap_or(self.0.config.initial_mode);
        if !mode.is_agent()
            || session.execution.primary_harness
                != crate::session::execution::PrimaryHarness::Morpheus
            || session.agents_mode_open
            || session.main_agent_worktree.is_some()
        {
            return Err(failure(
                ErrorCode::Invalid,
                "This Station currently supports Morpheus turns in Build, Ask and Yolo modes",
            ));
        }
        let images = start
            .images
            .into_iter()
            .map(|image| {
                ImageBlock::encoded(&image.media_type, image.data)
                    .map_err(|error| failure(ErrorCode::Invalid, error))
            })
            .collect::<Result<Vec<_>>>()?;
        let capacity = self
            .0
            .work
            .clone()
            .try_acquire_owned()
            .map_err(|_| failure(ErrorCode::Unavailable, "The Station is at capacity"))?;
        if !store.try_lock_session(&start.session) {
            return Err(failure(
                ErrorCode::Conflict,
                "Session is open in another process",
            ));
        }

        let mut session = session;
        session.provider = Some(self.0.config.provider.clone());
        session.model.clone_from(&self.0.config.model);
        session.reasoning.clone_from(&self.0.config.reasoning);
        session.execution.primary_mode = Some(mode);
        session.execution.station_turn = Some(TurnState {
            id: start.turn.clone(),
            status: Status::Running,
        });
        let mut parts = vec![Part::Text(TextPart {
            text: start.text.clone(),
            synthetic: false,
        })];
        parts.extend(images.iter().map(|image| {
            Part::File(FilePart {
                filename: "Image".into(),
                mime: image.media_type.clone(),
                image_data: Some(image.data.clone().into()),
            })
        }));
        session.input_history.push(start.text.clone());
        session.messages.push(Message {
            id: format!("msg-{}", start.turn),
            role: MessageRole::User,
            parts,
            created_at: now_ms(),
            agent: None,
            model: None,
        });
        if !store.commit_session(&session, None) {
            store.release_session_lock(&start.session);
            return Err(failure(
                ErrorCode::Unavailable,
                "Could not persist the accepted turn",
            ));
        }

        let (answers, answer_rx) = mpsc::unbounded_channel();
        let (permissions, permission_rx) = mpsc::unbounded_channel();
        let turn = Arc::new(Turn {
            id: start.turn,
            revision: watch::channel(0).0,
            stop: Arc::new(AtomicBool::new(false)),
            data: Mutex::new(TurnData {
                session,
                status: Status::Running,
                events: VecDeque::new(),
                bytes: 0,
                sequence: 0,
                pending: None,
                ended: None,
                streaming_message: None,
            }),
            answers,
            permissions,
        });
        if turns.len() >= RETAINED_TURNS {
            let oldest = turns
                .iter()
                .filter_map(|(id, turn)| turn.data.lock().ended.map(|ended| (id.clone(), ended)))
                .min_by_key(|(_, ended)| *ended);
            if let Some((id, _)) = oldest {
                turns.remove(&id);
            }
        }
        turns.insert(start.session.clone(), turn.clone());
        let host = self.clone();
        let mut assembly =
            self.0
                .config
                .assembly(mode, context, Some(session_affinity_id(&start.session)));
        assembly.user_images = images;
        if !start.interactive {
            assembly.disabled_tools.insert("ask_questions".into());
        }
        agent_runtime().spawn(async move {
            let _capacity = capacity;
            let (out, mut events) = mpsc::unbounded_channel();
            let stop = turn.stop.clone();
            let hooks = host.0.hooks.clone();
            let cwd = host.0.config.cwd.clone();
            let id = start.session;
            let worker = tokio::spawn(async move {
                let registry = CoworkerRegistry::default();
                registry
                    .run(async move {
                        match assemble(assembly, &out).await {
                            Ok(harness) => {
                                let mut harness = harness
                                    .with_hooks(
                                        &enabled_hooks(
                                            &hooks,
                                            crate::setup::settings::PRE_TOOL_USE_EVENT,
                                        ),
                                        &enabled_hooks(
                                            &hooks,
                                            crate::setup::settings::POST_TOOL_USE_EVENT,
                                        ),
                                        &cwd,
                                    )
                                    .with_background_session(id);
                                run_assembled_loop(
                                    &mut harness,
                                    &start.text,
                                    out,
                                    answer_rx,
                                    permission_rx,
                                    stop,
                                    None,
                                )
                                .await;
                            }
                            Err(message) => {
                                let _ = out.send(HarnessEvent::Error {
                                    message,
                                    context: None,
                                    checkup_verdict: None,
                                });
                            }
                        }
                    })
                    .await;
            });
            let mut reply = ReplyAttempt::new();
            let mut terminal = Status::Interrupted;
            let mut context = None;
            while let Some(event) = events.recv().await {
                match event {
                    HarnessEvent::Done {
                        context: snapshot, ..
                    } => {
                        context = Some(snapshot);
                        terminal = Status::Completed;
                        break;
                    }
                    HarnessEvent::Stopped { context: snapshot } => {
                        context = Some(snapshot);
                        terminal = Status::Cancelled;
                        break;
                    }
                    HarnessEvent::Error {
                        message,
                        context: snapshot,
                        ..
                    } => {
                        context = snapshot.or(context);
                        terminal = Status::Failed(message);
                        break;
                    }
                    HarnessEvent::ContextSnapshot { context: snapshot } => {
                        let session = turn.data.lock().session.clone();
                        if !host.commit(session, Some(snapshot)).await {
                            log::warn!("Could not checkpoint Station turn {}", turn.id);
                        }
                    }
                    event => turn.event(&mut reply, event, start.interactive),
                }
            }
            if let Err(error) = worker.await {
                terminal = Status::Failed(format!("Station worker stopped: {error}"));
            }
            let snapshot = {
                let mut data = turn.data.lock();
                reply.finish(&mut data.session);
                for part in data
                    .session
                    .messages
                    .iter_mut()
                    .flat_map(|message| &mut message.parts)
                {
                    if let Part::Tool(tool) = part
                        && tool.status == ToolStatus::Running
                    {
                        tool.status = ToolStatus::Failed("Interrupted".into());
                        tool.is_streaming = false;
                    }
                }
                data.session.execution.station_turn = Some(TurnState {
                    id: turn.id.clone(),
                    status: terminal.clone(),
                });
                data.session.clone()
            };
            let session_id = snapshot.id.clone();
            if !host.commit(snapshot, context).await {
                terminal = Status::Failed("Could not persist the final Station turn".into());
            }
            let mut data = turn.data.lock();
            host.0.store.release_session_lock(&session_id);
            data.status = terminal.clone();
            data.pending = None;
            data.streaming_message = None;
            data.ended = Some(std::time::Instant::now());
            turn.emit(&mut data, Update::Finished(terminal));
        });
        Ok(())
    }

    async fn commit(&self, session: Session, context: Option<ContextManagerState>) -> bool {
        let store = self.0.store.clone();
        tokio::task::spawn_blocking(move || store.commit_session(&session, context.as_ref()))
            .await
            .unwrap_or(false)
    }
}

fn check_submission(session: &Session, start: &Start) -> Result<()> {
    let id = format!("msg-{}", start.turn);
    let matching = session.messages.iter().find(|message| message.id == id).is_some_and(|message| {
        matches!(message.parts.first(), Some(Part::Text(text)) if text.text == start.text)
            && message.parts.len() == start.images.len() + 1
            && message.parts.iter().skip(1).zip(&start.images).all(|(part, image)| {
                matches!(part, Part::File(file) if file.mime == image.media_type && file.image_data.as_deref() == Some(image.data.as_str()))
            })
            && start.mode.is_none_or(|mode| session.execution.primary_mode == Some(mode))
    });
    if matching {
        Ok(())
    } else {
        Err(failure(
            ErrorCode::Conflict,
            "This turn ID was used with a different submission",
        ))
    }
}

fn missing_session() -> Failure {
    failure(ErrorCode::NotFound, "Session was not found on its Station")
}

fn check_id(id: &str) -> Result<()> {
    if !station::valid_id(id) {
        return Err(failure(ErrorCode::Invalid, "Invalid session or turn ID"));
    }
    Ok(())
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|error| failure(ErrorCode::Unavailable, error.to_string()))?
}

fn new_session(start: &Start) -> Session {
    let title = start.text.split_whitespace().collect::<Vec<_>>().join(" ");
    Session {
        id: start.session.clone(),
        title: if title.is_empty() {
            "Image".into()
        } else {
            title.chars().take(80).collect()
        },
        created_at: now_ms(),
        title_generated: false,
        messages: Vec::new(),
        provider: None,
        model: None,
        reasoning: None,
        agents_panes: None,
        agents_mode_open: false,
        agents_hidden: Vec::new(),
        input_history: Vec::new(),
        ctx_ids: Default::default(),
        main_agent_worktree: None,
        execution: Default::default(),
    }
}

impl Turn {
    fn emit(&self, data: &mut TurnData, update: Update) {
        let bytes =
            serde_json::to_vec(&update).map_or(MAX_EVENT_BYTES + 1, |encoded| encoded.len());
        data.sequence += 1;
        let event = if bytes > MAX_EVENT_BYTES {
            data.events.clear();
            data.bytes = 0;
            (Update::Resync, 0)
        } else {
            (update, bytes)
        };
        data.bytes += event.1;
        data.events.push_back((
            Event {
                sequence: data.sequence,
                update: event.0,
            },
            event.1,
        ));
        while data.events.len() > RETAINED_EVENTS || data.bytes > MAX_EVENT_BYTES {
            if let Some((_, size)) = data.events.pop_front() {
                data.bytes -= size;
            }
        }
        self.revision.send_replace(data.sequence);
    }

    pub(super) fn subscribe(
        self: Arc<Self>,
        mut cursor: u64,
        closing: tokio_util::sync::CancellationToken,
    ) -> impl tokio_stream::Stream<Item = Event> {
        async_stream::stream! {
            let mut changes = self.revision.subscribe();
            loop {
                let (updates, done) = self.since(cursor);
                for update in updates {
                    cursor = update.sequence;
                    yield update;
                }
                if done {
                    break;
                }
                tokio::select! {
                    _ = closing.cancelled() => break,
                    result = changes.changed() => if result.is_err() { break },
                }
            }
        }
    }

    fn since(&self, cursor: u64) -> (Vec<Event>, bool) {
        let data = self.data.lock();
        let ended = data.status != Status::Running;
        if cursor > data.sequence
            || data
                .events
                .front()
                .is_some_and(|(event, _)| cursor.saturating_add(1) < event.sequence)
        {
            let mut updates = vec![Event {
                sequence: data.sequence,
                update: Update::Resync,
            }];
            if ended {
                updates.push(Event {
                    sequence: data.sequence,
                    update: Update::Finished(data.status.clone()),
                });
            } else if let Some(update) = &data.pending {
                updates.push(Event {
                    sequence: data.sequence,
                    update: update.clone(),
                });
            }
            return (updates, ended);
        }
        (
            data.events
                .iter()
                .filter(|(event, _)| event.sequence > cursor)
                .map(|(event, _)| event.clone())
                .collect(),
            ended,
        )
    }

    fn respond(&self, request: u64, answer: Answer) -> Result<()> {
        let mut data = self.data.lock();
        let (id, permission) = match &data.pending {
            Some(Update::Permission { request, .. }) => (*request, true),
            Some(Update::Question { request, .. }) => (*request, false),
            _ => {
                return Err(failure(
                    ErrorCode::Conflict,
                    "Interaction is no longer pending",
                ));
            }
        };
        if id != request {
            return Err(failure(
                ErrorCode::Conflict,
                "Interaction is no longer pending",
            ));
        }
        let delivered = match answer {
            Answer::Permit if permission => self.permissions.send(PermissionAction::Allow).is_ok(),
            Answer::PermitOnce if permission => {
                self.permissions.send(PermissionAction::AllowOnce).is_ok()
            }
            Answer::Deny | Answer::Dismiss if permission => {
                self.permissions.send(PermissionAction::Deny).is_ok()
            }
            Answer::Questions(answers) if !permission => self.answers.send(Ok(answers)).is_ok(),
            Answer::Dismiss if !permission => {
                self.answers.send(Err("Question dismissed".into())).is_ok()
            }
            _ => {
                return Err(failure(
                    ErrorCode::Invalid,
                    "Answer does not match the pending interaction",
                ));
            }
        };
        data.pending = None;
        self.emit(&mut data, Update::InteractionClosed { request });
        if !delivered {
            return Err(failure(
                ErrorCode::Conflict,
                "Turn is no longer accepting responses",
            ));
        }
        Ok(())
    }

    fn event(&self, reply: &mut ReplyAttempt, event: HarnessEvent, interactive: bool) {
        let mut data = self.data.lock();
        let update = match event {
            HarnessEvent::BeginAssistant => Update::Begin,
            HarnessEvent::ClearAssistant => Update::Retry,
            HarnessEvent::Token { text } => Update::Text(text),
            HarnessEvent::Reasoning { text } => Update::Reasoning(text),
            HarnessEvent::ToolCall {
                tool,
                input,
                call_ref,
            } => Update::ToolCall {
                tool,
                input,
                call_ref,
            },
            HarnessEvent::ToolResult { output, call_ref } => Update::ToolResult {
                call_ref,
                result: Ok(output),
            },
            HarnessEvent::ToolError { error, call_ref } => Update::ToolResult {
                call_ref,
                result: Err(error),
            },
            HarnessEvent::ToolOutput {
                tool,
                output,
                call_ref,
                finished,
                ..
            } => Update::ToolOutput {
                tool,
                output,
                call_ref,
                finished,
            },
            HarnessEvent::PermissionRequest {
                tool,
                description,
                args,
            } if interactive => {
                let request = data.sequence + 1;
                let update = Update::Permission {
                    request,
                    tool,
                    description,
                    args,
                };
                data.pending = Some(update.clone());
                update
            }
            HarnessEvent::QuestionRequest { questions } if interactive => {
                let request = data.sequence + 1;
                let update = Update::Question { request, questions };
                data.pending = Some(update.clone());
                update
            }
            HarnessEvent::PermissionRequest { .. } => {
                let _ = self.permissions.send(PermissionAction::Deny);
                return;
            }
            HarnessEvent::QuestionRequest { .. } => {
                let _ = self
                    .answers
                    .send(Err("Questions are unavailable on this client".into()));
                return;
            }
            _ => return,
        };
        if super::projection::apply(&mut data.session, reply, &self.id, &update) {
            data.streaming_message = reply.streaming_message_id().cloned();
        }
        self.emit(&mut data, update);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_admitted_turn_survives_the_request_and_can_be_recovered() {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().to_str().unwrap();
        let mut setup = Setup::default();
        setup.model.provider = "station-test-invalid-provider".into();
        let store = SessionStore::with_dir(root.path().join("sessions"), "test".into());
        let service = Service(Arc::new(Host {
            id: "test".into(),
            config: AgentConfig::from_setup(&setup, workspace),
            hooks: setup.hooks,
            store: store.clone(),
            turns: Mutex::default(),
            work: Arc::new(Semaphore::new(1)),
            closing: AtomicBool::new(false),
        }));
        let start = || {
            Request::Start(Start {
                session: "session-a".into(),
                turn: "turn-a".into(),
                new: true,
                text: "test".into(),
                mode: Some(crate::harness::Mode::Build),
                images: Vec::new(),
                interactive: false,
            })
        };
        assert!(matches!(
            service.request(start()).await.unwrap(),
            Response::Started { .. }
        ));
        assert!(matches!(
            service.request(start()).await.unwrap(),
            Response::Started { .. }
        ));
        let turn = service.turn("session-a", "turn-a").unwrap();
        let mut revisions = turn.revision.subscribe();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let (events, terminal) = turn.since(0);
                if terminal {
                    assert!(
                        events.iter().any(|event| matches!(
                            event.update,
                            Update::Finished(Status::Failed(_))
                        ))
                    );
                    break;
                }
                revisions.changed().await.unwrap();
            }
        })
        .await
        .unwrap();
        let saved = store.load_session("session-a").unwrap();
        assert_eq!(saved.messages.len(), 1);
        assert!(matches!(
            saved.execution.station_turn.unwrap().status,
            Status::Failed(_)
        ));
        let Response::Session(snapshot) = service
            .request(Request::Read {
                session: "session-a".into(),
            })
            .await
            .unwrap()
        else {
            panic!("Expected a session snapshot");
        };
        assert_eq!(snapshot.session.id, "session-a");
        assert_eq!(snapshot.session.input_history, ["test"]);
    }
}
