//! Server-owned turns: one harness loop per claimed session, with a
//! sequenced event log a client can poll or replay after reconnecting.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Duration, Instant, timeout_at};

use crate::assembly::{self, config::AgentConfig};
use crate::harness::context::{ContextDisplayInfo, ContextManagerState};
use crate::harness::events::ToastVariant;
use crate::harness::{
    HarnessEvent, Mode, PermissionAction, queued_input::QueuedInput,
};
use crate::session::reply::ReplyAttempt;
use crate::session::store::{SessionStore, format_session_timestamp};
use crate::types::{
    Message, MessageRole, Part, Session, TextPart, ToolPart, ToolStatus,
};
use crate::util::rpc_error::RpcError;
use morpheus_tools::question::types::AnswerItem;

use super::MAX_RESPONSE_BYTES;
use super::edit::validate_id;
use super::history::{ITEM_TOO_LARGE, SESSION_NOT_FOUND};

const TURN_BUSY: i32 = -32020;
const TURN_UNAVAILABLE: i32 = -32021;
const MAX_RETAINED_TURNS: usize = 64;
const TURN_EVENT_ENVELOPE_BYTES: usize = 4096;

/// A wire event of one server-owned turn. The shape is stable across the
/// STDIO and WSS transports; unknown harness events are omitted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TurnEvent {
    Token {
        text: String,
    },
    BeginAssistant,
    ClearAssistant,
    ToolCall {
        tool: String,
        input: Value,
        call_ref: Option<String>,
    },
    ToolResult {
        output: String,
        call_ref: Option<String>,
    },
    ToolError {
        error: String,
        call_ref: Option<String>,
    },
    Reasoning {
        text: String,
    },
    ToolOutput {
        tool: String,
        output: String,
        finished: bool,
        agent: Option<String>,
        call_ref: Option<String>,
    },
    ContextItemRecorded {
        item_id: u64,
        user: bool,
        call_item_id: Option<u64>,
        tool_name: Option<String>,
        compaction: bool,
    },
    UserMessageInjected {
        text: String,
    },
    QuestionRequest {
        request_id: u64,
        questions: Value,
    },
    NativeQuestionRequest {
        request_id: u64,
        questions: Value,
        allow_custom: Vec<bool>,
    },
    NativeQuestionClosed,
    PermissionRequest {
        request_id: u64,
        tool: String,
        description: String,
        args: String,
    },
    ContextInfo {
        total_tokens: usize,
        budget_pct: u8,
        max_tokens: usize,
    },
    ContextSnapshot {
        context: ContextManagerState,
    },
    Done {
        context: ContextManagerState,
        checkup_verdict: Option<String>,
    },
    Stopped {
        context: ContextManagerState,
    },
    Error {
        message: String,
        context: Option<ContextManagerState>,
        checkup_verdict: Option<String>,
    },
    Toast {
        message: String,
        variant: String,
    },
    AwaitingCoworkerReports {
        awaiting: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SequencedTurnEvent {
    pub seq: u64,
    pub event: TurnEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnEvents {
    pub events: Vec<SequencedTurnEvent>,
    /// The cursor to send as `after` on the next poll.
    pub next: u64,
    pub done: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnStartResult {
    pub turn_id: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnPermission {
    Allow,
    Deny,
    AllowOnce,
}

impl From<TurnPermission> for PermissionAction {
    fn from(value: TurnPermission) -> Self {
        match value {
            TurnPermission::Allow => Self::Allow,
            TurnPermission::Deny => Self::Deny,
            TurnPermission::AllowOnce => Self::AllowOnce,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnAnswer {
    /// `Some` answers the question; `None` rejects it with `error`.
    pub answers: Option<Vec<AnswerItem>>,
    pub error: Option<String>,
}

impl TurnAnswer {
    fn into_result(self) -> Result<Vec<AnswerItem>, String> {
        match (self.answers, self.error) {
            (Some(answers), None) => Ok(answers),
            (None, Some(error)) => Err(error),
            (None, None) => Err("The question was rejected.".into()),
            (Some(_), Some(_)) => Err("Invalid question answer.".into()),
        }
    }
}

struct TurnLog {
    events: Vec<SequencedTurnEvent>,
    next_seq: u64,
    finished: bool,
    done: bool,
    pending_answer: Option<u64>,
    pending_permission: Option<u64>,
}

impl TurnLog {
    fn new() -> Self {
        Self {
            events: Vec::new(),
            next_seq: 1,
            finished: false,
            done: false,
            pending_answer: None,
            pending_permission: None,
        }
    }

    fn push(&mut self, mut event: TurnEvent) {
        let seq = self.next_seq;
        self.next_seq += 1;
        match &mut event {
            TurnEvent::QuestionRequest { request_id, .. }
            | TurnEvent::NativeQuestionRequest { request_id, .. } => {
                *request_id = seq;
                self.pending_answer = Some(seq);
            }
            TurnEvent::NativeQuestionClosed => self.pending_answer = None,
            TurnEvent::PermissionRequest { request_id, .. } => {
                *request_id = seq;
                self.pending_permission = Some(seq);
            }
            TurnEvent::Done { .. } | TurnEvent::Stopped { .. } | TurnEvent::Error { .. } => {
                self.pending_answer = None;
                self.pending_permission = None;
            }
            _ => {}
        }
        self.events.push(SequencedTurnEvent { seq, event });
    }

    fn finish(&mut self, persisted: bool) {
        self.finished = true;
        if persisted {
            self.done = true;
        }
    }

    fn take_answer(&mut self, request_id: u64) -> bool {
        if self.pending_answer != Some(request_id) {
            return false;
        }
        self.pending_answer = None;
        true
    }

    fn take_permission(&mut self, request_id: u64) -> bool {
        if self.pending_permission != Some(request_id) {
            return false;
        }
        self.pending_permission = None;
        true
    }
}

struct ActiveTurn {
    session_id: String,
    stop: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    queue: QueuedInput,
    answer: mpsc::UnboundedSender<Result<Vec<AnswerItem>, String>>,
    permission: mpsc::UnboundedSender<PermissionAction>,
    log: Arc<Mutex<TurnLog>>,
}

impl Drop for ActiveTurn {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.shutdown.store(true, Ordering::Relaxed);
        self.queue.clear();
    }
}

#[derive(Clone)]
struct TurnControl {
    stop: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    queue: QueuedInput,
}

#[derive(Default)]
struct LifecycleState {
    stopping: bool,
    dispatches: usize,
    turns: HashMap<u64, TurnControl>,
    next_turn: u64,
}

impl LifecycleState {
    fn idle(&self) -> bool {
        self.dispatches == 0 && self.turns.is_empty()
    }
}

/// Tracks blocking dispatches and active turns so bounded shutdown can wait for
/// final persistence even when the connection is inside a blocking request.
pub(super) struct ConnectionLifecycle {
    state: Mutex<LifecycleState>,
    idle: Notify,
}

impl ConnectionLifecycle {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(LifecycleState::default()),
            idle: Notify::new(),
        })
    }

    pub(super) fn begin_dispatch(self: &Arc<Self>) -> Option<DispatchGuard> {
        let mut state = self.state.lock().expect("connection lifecycle");
        if state.stopping {
            return None;
        }
        state.dispatches += 1;
        drop(state);
        Some(DispatchGuard {
            lifecycle: Arc::clone(self),
        })
    }

    fn begin_turn(self: &Arc<Self>, control: TurnControl) -> Option<TurnGuard> {
        let mut state = self.state.lock().expect("connection lifecycle");
        if state.stopping {
            control.stop.store(true, Ordering::Relaxed);
            control.shutdown.store(true, Ordering::Relaxed);
            control.queue.clear();
            return None;
        }
        let id = state.next_turn;
        state.next_turn += 1;
        state.turns.insert(id, control);
        drop(state);
        Some(TurnGuard {
            lifecycle: Arc::clone(self),
            id,
        })
    }

    fn release_dispatch(&self) {
        let mut state = self.state.lock().expect("connection lifecycle");
        state.dispatches -= 1;
        let idle = state.idle();
        drop(state);
        if idle {
            self.idle.notify_waiters();
        }
    }

    fn release_turn(&self, id: u64) {
        let mut state = self.state.lock().expect("connection lifecycle");
        state.turns.remove(&id);
        let idle = state.idle();
        drop(state);
        if idle {
            self.idle.notify_waiters();
        }
    }

    /// Prevent new dispatches and turns and cancel active turns.
    pub(super) fn begin_shutdown(&self) {
        let mut state = self.state.lock().expect("connection lifecycle");
        state.stopping = true;
        for control in state.turns.values() {
            control.stop.store(true, Ordering::Relaxed);
            control.shutdown.store(true, Ordering::Relaxed);
            control.queue.clear();
        }
    }

    pub(super) fn is_idle(&self) -> bool {
        self.state.lock().expect("connection lifecycle").idle()
    }

    /// Stop accepting work and wait for active dispatches and turns to persist
    /// until `deadline`. Returns `false` if work remains at the deadline.
    pub(super) async fn shutdown_until(&self, deadline: Instant) -> bool {
        self.begin_shutdown();
        timeout_at(deadline, self.wait_idle()).await.is_ok()
    }

    async fn wait_idle(&self) {
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_idle() {
                break;
            }
            notified.await;
        }
    }
}

pub(super) struct DispatchGuard {
    lifecycle: Arc<ConnectionLifecycle>,
}

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        self.lifecycle.release_dispatch();
    }
}

struct TurnGuard {
    lifecycle: Arc<ConnectionLifecycle>,
    id: u64,
}

impl Drop for TurnGuard {
    fn drop(&mut self) {
        self.lifecycle.release_turn(self.id);
    }
}

/// Claim target information the editor reports before a turn starts.
pub(super) struct TurnTarget {
    pub(super) store: SessionStore,
    pub(super) created_at: Option<u64>,
}

/// One connection's server-owned turns.
pub(super) struct TurnService {
    workspace: PathBuf,
    lifecycle: Arc<ConnectionLifecycle>,
    turns: HashMap<String, ActiveTurn>,
    sessions: HashMap<String, String>,
    order: VecDeque<String>,
    next_turn: u64,
}

impl TurnService {
    pub(super) fn with_lifecycle(
        workspace: PathBuf,
        lifecycle: Arc<ConnectionLifecycle>,
    ) -> Self {
        Self {
            workspace,
            lifecycle,
            turns: HashMap::new(),
            sessions: HashMap::new(),
            order: VecDeque::new(),
            next_turn: 1,
        }
    }

    pub(super) fn lifecycle(&self) -> Arc<ConnectionLifecycle> {
        Arc::clone(&self.lifecycle)
    }

    pub(super) fn active_session(&self, session_id: &str) -> bool {
        self.sessions.contains_key(session_id)
    }

    /// Stop active turns and wait for their final transcript and context saves
    /// until `deadline`. Returns `false` if work remains at the deadline.
    pub(super) async fn shutdown_until(&mut self, deadline: Instant) -> bool {
        let complete = self.lifecycle.shutdown_until(deadline).await;
        self.turns.clear();
        self.sessions.clear();
        self.order.clear();
        complete
    }

    /// Sessions whose newest turn finished since the last check.
    pub(super) fn poll_completed(&mut self) -> Vec<String> {
        let completed: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, turn_id)| {
                self.turns
                    .get(*turn_id)
                    .is_some_and(|turn| turn.log.lock().expect("turn log").finished)
            })
            .map(|(session, _)| session.clone())
            .collect();
        for session in &completed {
            self.sessions.remove(session);
        }
        completed
    }

    pub(super) fn start(
        &mut self,
        session_id: String,
        prompt: String,
        mode: Option<Mode>,
        target: TurnTarget,
    ) -> Result<TurnStartResult, RpcError> {
        validate_id(&session_id)?;
        if prompt.trim().is_empty() {
            return Err(RpcError::new(
                RpcError::INVALID_PARAMS,
                "Turn prompt cannot be empty",
            ));
        }
        if self.sessions.contains_key(&session_id) {
            return Err(RpcError::new(
                TURN_BUSY,
                "Session already has an active turn",
            ));
        }
        self.evict_finished();
        let turn_id = format!("turn-{}-{}", crate::types::now_ms(), self.next_turn);
        self.next_turn += 1;
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(AtomicBool::new(false));
        let queue = QueuedInput::default();
        let Some(turn_guard) = self.lifecycle.begin_turn(TurnControl {
            stop: Arc::clone(&stop),
            shutdown: Arc::clone(&shutdown),
            queue: queue.clone(),
        }) else {
            return Err(RpcError::new(
                TURN_UNAVAILABLE,
                "The connection is shutting down",
            ));
        };
        let (answer, answer_rx) = mpsc::unbounded_channel();
        let (permission, permission_rx) = mpsc::unbounded_channel();
        let log = Arc::new(Mutex::new(TurnLog::new()));

        // The turn keeps the editor's claim alive if the WSS peer times out.
        let TurnTarget { store, created_at } = target;
        let workspace = self.workspace.clone();
        let task_session = session_id.clone();
        let task_log = Arc::clone(&log);
        let task_stop = Arc::clone(&stop);
        let task_shutdown = Arc::clone(&shutdown);
        let task_queue = queue.clone();
        assembly::agent_runtime().spawn(async move {
            let _turn_guard = turn_guard;
            run_turn(
                store,
                workspace,
                task_session,
                prompt,
                mode,
                created_at,
                task_log,
                task_stop,
                task_shutdown,
                task_queue,
                answer_rx,
                permission_rx,
            )
            .await;
        });

        self.sessions.insert(session_id.clone(), turn_id.clone());
        self.order.push_back(turn_id.clone());
        self.turns.insert(
            turn_id.clone(),
            ActiveTurn {
                session_id,
                stop,
                shutdown,
                queue,
                answer,
                permission,
                log,
            },
        );
        Ok(TurnStartResult { turn_id })
    }

    fn evict_finished(&mut self) {
        while self.turns.len() >= MAX_RETAINED_TURNS {
            let Some(index) = self.order.iter().position(|turn_id| {
                self.turns.get(turn_id).is_some_and(|turn| {
                    !self.sessions.contains_key(&turn.session_id)
                        && turn.log.lock().expect("turn log").finished
                })
            }) else {
                return;
            };
            if let Some(turn_id) = self.order.remove(index) {
                self.turns.remove(&turn_id);
            }
        }
    }

    fn turn_mut(&mut self, turn_id: &str) -> Result<&mut ActiveTurn, RpcError> {
        self.turns
            .get_mut(turn_id)
            .ok_or_else(|| RpcError::new(SESSION_NOT_FOUND, "Turn is unavailable"))
    }

    pub(super) fn input(&mut self, turn_id: &str, text: String) -> Result<(), RpcError> {
        if text.trim().is_empty() {
            return Err(RpcError::new(
                RpcError::INVALID_PARAMS,
                "Queued input cannot be empty",
            ));
        }
        let turn = self.turn_mut(turn_id)?;
        if turn.log.lock().expect("turn log").done {
            return Err(RpcError::new(
                TURN_UNAVAILABLE,
                "The turn already finished",
            ));
        }
        turn.queue.push(text);
        Ok(())
    }

    pub(super) fn cancel(&mut self, turn_id: &str) -> Result<(), RpcError> {
        let turn = self.turn_mut(turn_id)?;
        turn.stop.store(true, Ordering::Relaxed);
        Ok(())
    }

    pub(super) fn permission(
        &mut self,
        turn_id: &str,
        request_id: u64,
        action: TurnPermission,
    ) -> Result<(), RpcError> {
        let turn = self.turn_mut(turn_id)?;
        if !turn
            .log
            .lock()
            .expect("turn log")
            .take_permission(request_id)
        {
            return Err(RpcError::new(
                TURN_UNAVAILABLE,
                "Turn is not waiting for that approval",
            ));
        }
        turn.permission
            .send(action.into())
            .map_err(|_| RpcError::new(TURN_UNAVAILABLE, "Turn is no longer waiting for approval"))
    }

    pub(super) fn answer(
        &mut self,
        turn_id: &str,
        request_id: u64,
        answer: TurnAnswer,
    ) -> Result<(), RpcError> {
        let turn = self.turn_mut(turn_id)?;
        if !turn.log.lock().expect("turn log").take_answer(request_id) {
            return Err(RpcError::new(
                TURN_UNAVAILABLE,
                "Turn is not waiting for that answer",
            ));
        }
        turn.answer
            .send(answer.into_result())
            .map_err(|_| RpcError::new(TURN_UNAVAILABLE, "Turn is no longer waiting for an answer"))
    }

    pub(super) fn events(
        &self,
        turn_id: &str,
        after: Option<u64>,
    ) -> Result<TurnEvents, RpcError> {
        let turn = self
            .turns
            .get(turn_id)
            .ok_or_else(|| RpcError::new(SESSION_NOT_FOUND, "Turn is unavailable"))?;
        let log = turn.log.lock().expect("turn log");
        page_turn_events(
            &log,
            after.unwrap_or(0),
            MAX_RESPONSE_BYTES as usize - TURN_EVENT_ENVELOPE_BYTES,
        )
    }
}

fn page_turn_events(log: &TurnLog, after: u64, budget: usize) -> Result<TurnEvents, RpcError> {
    let mut used = 0usize;
    let mut events = Vec::new();
    let mut next = after;
    for event in log.events.iter().filter(|event| event.seq > after) {
        let size = event_json_size(event)?;
        let needed = size + usize::from(!events.is_empty());
        if used + needed > budget {
            if events.is_empty() {
                return Err(RpcError::new(
                    ITEM_TOO_LARGE,
                    "A turn event exceeds the response size limit",
                ));
            }
            break;
        }
        used += needed;
        next = event.seq;
        events.push(event.clone());
    }
    let last_seq = log.events.last().map_or(0, |event| event.seq);
    Ok(TurnEvents {
        events,
        next,
        done: log.done && next >= last_seq,
    })
}

fn new_session(session_id: &str, created_at: u64) -> Session {
    serde_json::from_value(json!({
        "id": session_id,
        "title": format_session_timestamp(created_at),
        "created_at": created_at,
        "title_generated": false,
        "messages": [],
    }))
    .expect("valid session fixture")
}

fn wire_event(event: &HarnessEvent) -> Option<TurnEvent> {
    Some(match event {
        HarnessEvent::Token { text } => TurnEvent::Token { text: text.clone() },
        HarnessEvent::BeginAssistant => TurnEvent::BeginAssistant,
        HarnessEvent::ClearAssistant => TurnEvent::ClearAssistant,
        HarnessEvent::ToolCall {
            tool,
            input,
            call_ref,
        } => TurnEvent::ToolCall {
            tool: tool.clone(),
            input: input.clone(),
            call_ref: call_ref.clone(),
        },
        HarnessEvent::ToolResult { output, call_ref } => TurnEvent::ToolResult {
            output: output.clone(),
            call_ref: call_ref.clone(),
        },
        HarnessEvent::ToolError { error, call_ref } => TurnEvent::ToolError {
            error: error.clone(),
            call_ref: call_ref.clone(),
        },
        HarnessEvent::Reasoning { text } => TurnEvent::Reasoning { text: text.clone() },
        HarnessEvent::ToolOutput {
            tool,
            output,
            finished,
            agent,
            call_ref,
        } => TurnEvent::ToolOutput {
            tool: tool.clone(),
            output: output.clone(),
            finished: *finished,
            agent: agent.clone(),
            call_ref: call_ref.clone(),
        },
        HarnessEvent::ContextItemRecorded {
            item_id,
            user,
            call_item_id,
            tool_name,
            compaction,
        } => TurnEvent::ContextItemRecorded {
            item_id: *item_id,
            user: *user,
            call_item_id: *call_item_id,
            tool_name: tool_name.clone(),
            compaction: *compaction,
        },
        HarnessEvent::UserMessageInjected { text } => TurnEvent::UserMessageInjected {
            text: text.clone(),
        },
        HarnessEvent::QuestionRequest { questions } => TurnEvent::QuestionRequest {
            request_id: 0,
            questions: serde_json::to_value(questions).unwrap_or(Value::Null),
        },
        HarnessEvent::NativeQuestionRequest {
            questions,
            allow_custom,
        } => TurnEvent::NativeQuestionRequest {
            request_id: 0,
            questions: serde_json::to_value(questions).unwrap_or(Value::Null),
            allow_custom: allow_custom.clone(),
        },
        HarnessEvent::NativeQuestionClosed => TurnEvent::NativeQuestionClosed,
        HarnessEvent::PermissionRequest {
            tool,
            description,
            args,
        } => TurnEvent::PermissionRequest {
            request_id: 0,
            tool: tool.clone(),
            description: description.clone(),
            args: args.clone(),
        },
        HarnessEvent::ContextInfo { info } => context_info(info),
        HarnessEvent::ContextSnapshot { context } => TurnEvent::ContextSnapshot {
            context: context.clone(),
        },
        HarnessEvent::Done {
            context,
            checkup_verdict,
        } => TurnEvent::Done {
            context: context.clone(),
            checkup_verdict: checkup_verdict.clone(),
        },
        HarnessEvent::Stopped { context } => TurnEvent::Stopped {
            context: context.clone(),
        },
        HarnessEvent::Error {
            message,
            context,
            checkup_verdict,
        } => TurnEvent::Error {
            message: message.clone(),
            context: context.clone(),
            checkup_verdict: checkup_verdict.clone(),
        },
        HarnessEvent::Toast { message, variant } => TurnEvent::Toast {
            message: message.clone(),
            variant: toast_variant(*variant).to_string(),
        },
        HarnessEvent::AwaitingCoworkerReports { awaiting } => {
            TurnEvent::AwaitingCoworkerReports {
                awaiting: *awaiting,
            }
        }
        _ => return None,
    })
}

fn context_info(info: &ContextDisplayInfo) -> TurnEvent {
    TurnEvent::ContextInfo {
        total_tokens: info.total_tokens,
        budget_pct: info.budget_pct,
        max_tokens: info.max_tokens,
    }
}

fn toast_variant(variant: ToastVariant) -> &'static str {
    match variant {
        ToastVariant::Info => "info",
        ToastVariant::Success => "success",
        ToastVariant::Warning => "warning",
        ToastVariant::Error => "error",
    }
}

/// Persist the display transcript as the turn's events arrive.
struct Transcript {
    store: SessionStore,
    session: Session,
    reply: ReplyAttempt,
    pending_terminal: Option<TerminalSave>,
}

enum TerminalSave {
    DisplayOnly,
    WithContext(Box<ContextManagerState>),
}

enum Absorbed {
    Continue,
    SnapshotFailed,
    Terminal,
}

impl Transcript {
    fn new(store: SessionStore, session_id: &str, created_at: u64, prompt: &str) -> (Self, bool) {
        let session = store
            .load_session(session_id)
            .filter(|session| !crate::session::native_history::is_native_session(session))
            .unwrap_or_else(|| new_session(session_id, created_at));
        let mut transcript = Self {
            store,
            session,
            reply: ReplyAttempt::new(),
            pending_terminal: None,
        };
        transcript.push_user_message(prompt);
        let saved = transcript.store.save_session(&transcript.session);
        (transcript, saved)
    }

    fn push_user_message(&mut self, text: &str) {
        self.session.messages.push(Message {
            id: format!("msg-{}", self.session.messages.len()),
            role: MessageRole::User,
            parts: vec![Part::Text(TextPart {
                text: text.to_string(),
                synthetic: false,
            })],
            created_at: 0,
            agent: None,
            model: None,
        });
    }

    fn absorb(&mut self, event: &TurnEvent) -> Absorbed {
        match event {
            TurnEvent::Token { text } => {
                self.reply.append(text, &mut self.session);
            }
            TurnEvent::BeginAssistant => self.reply.begin(&mut self.session),
            TurnEvent::ClearAssistant => self.reply.retry(),
            TurnEvent::Reasoning { text } => {
                self.reply.reasoning(text, &mut self.session);
            }
            TurnEvent::ToolCall { tool, input, .. } => {
                self.reply.tool_call(&mut self.session);
                let part = Part::Tool(ToolPart {
                    tool: tool.clone(),
                    input: input.clone(),
                    output: None,
                    status: ToolStatus::Running,
                    tool_call_id: None,
                    is_start: true,
                    is_streaming: false,
                    cached_line_count: None,
                    lsp_notes: None,
                });
                match self.session.messages.last_mut() {
                    Some(message) if message.role == MessageRole::Assistant => {
                        message.parts.push(part);
                    }
                    _ => self.session.messages.push(Message {
                        id: format!("msg-{}", self.session.messages.len()),
                        role: MessageRole::Assistant,
                        parts: vec![part],
                        created_at: 0,
                        agent: None,
                        model: None,
                    }),
                }
            }
            TurnEvent::ToolResult { output, .. } => {
                if let Some(part) = self.running_tool() {
                    part.status = ToolStatus::Completed;
                    part.output = Some(output.clone());
                }
            }
            TurnEvent::ToolError { error, .. } => {
                if let Some(part) = self.running_tool() {
                    part.status = ToolStatus::Failed(error.clone());
                    part.output = Some(error.clone());
                }
            }
            TurnEvent::UserMessageInjected { text } => {
                self.reply.finish(&mut self.session);
                self.reply = ReplyAttempt::new();
                self.push_user_message(text);
            }
            TurnEvent::ContextItemRecorded {
                item_id,
                user,
                call_item_id,
                tool_name,
                compaction,
            } => {
                let streaming = self.reply.streaming_message_id().cloned();
                let message_id = if let Some(call_id) = call_item_id {
                    self.session
                        .ctx_ids
                        .iter()
                        .find(|(_, ids)| ids.contains(call_id))
                        .map(|(id, _)| id.clone())
                } else if let Some(tool_name) = tool_name {
                    self.session
                        .messages
                        .iter()
                        .rev()
                        .find(|message| {
                            message.parts.iter().any(|part| {
                                matches!(part, Part::Tool(tool) if tool.tool == *tool_name && tool.status == ToolStatus::Running)
                            })
                        })
                        .map(|message| message.id.clone())
                } else if *compaction {
                    self.session
                        .messages
                        .iter()
                        .rev()
                        .find(|message| {
                            message
                                .parts
                                .iter()
                                .any(|part| matches!(part, Part::Compaction(c) if c.is_running()))
                        })
                        .map(|message| message.id.clone())
                } else if *user {
                    self.session
                        .messages
                        .iter()
                        .rev()
                        .find(|message| message.role == MessageRole::User)
                        .map(|message| message.id.clone())
                } else {
                    streaming.or_else(|| {
                        self.session
                            .messages
                            .iter()
                            .rev()
                            .find(|message| message.role == MessageRole::Assistant)
                            .map(|message| message.id.clone())
                    })
                };
                if let Some(message_id) = message_id {
                    let ids = self.session.ctx_ids.entry(message_id).or_default();
                    if !ids.contains(item_id) {
                        ids.push(*item_id);
                    }
                }
            }
            TurnEvent::ContextSnapshot { context } => {
                self.session.ensure_tool_call_ids();
                if !self.store.save_session_with_context(&self.session, context) {
                    return Absorbed::SnapshotFailed;
                }
            }
            TurnEvent::Done { context, .. } => {
                self.reply.finish(&mut self.session);
                self.session.ensure_tool_call_ids();
                self.pending_terminal = Some(TerminalSave::WithContext(Box::new(context.clone())));
                return Absorbed::Terminal;
            }
            TurnEvent::Stopped { context } => {
                self.reply.finish(&mut self.session);
                self.session.ensure_tool_call_ids();
                self.pending_terminal = Some(TerminalSave::WithContext(Box::new(context.clone())));
                return Absorbed::Terminal;
            }
            TurnEvent::Error { message, context, .. } => {
                self.reply.finish(&mut self.session);
                self.pending_terminal = Some(if let Some(context) = context {
                    self.session.ensure_tool_call_ids();
                    TerminalSave::WithContext(Box::new(context.clone()))
                } else {
                    let text = format!("Error: {message}");
                    match self.session.messages.last_mut() {
                        Some(message) if message.role == MessageRole::Assistant => {
                            message.parts.push(Part::Text(TextPart {
                                text,
                                synthetic: false,
                            }));
                        }
                        _ => self.session.messages.push(Message {
                            id: format!("msg-{}", self.session.messages.len()),
                            role: MessageRole::Assistant,
                            parts: vec![Part::Text(TextPart {
                                text,
                                synthetic: false,
                            })],
                            created_at: 0,
                            agent: None,
                            model: None,
                        }),
                    }
                    self.session.ensure_tool_call_ids();
                    TerminalSave::DisplayOnly
                });
                return Absorbed::Terminal;
            }
            _ => {}
        }
        Absorbed::Continue
    }

    fn flush_terminal(&self) -> bool {
        match self.pending_terminal.as_ref() {
            Some(TerminalSave::WithContext(context)) => {
                self.store.save_session_with_context(&self.session, context)
            }
            Some(TerminalSave::DisplayOnly) => self.store.save_session(&self.session),
            None => true,
        }
    }

    fn running_tool(&mut self) -> Option<&mut ToolPart> {
        self.session
            .messages
            .iter_mut()
            .rev()
            .flat_map(|message| message.parts.iter_mut().rev())
            .find_map(|part| match part {
                Part::Tool(tool) if tool.status == ToolStatus::Running => Some(tool),
                _ => None,
            })
    }
}

struct ByteCounter(usize);

impl io::Write for ByteCounter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn event_json_size(event: &SequencedTurnEvent) -> Result<usize, RpcError> {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, event).map_err(|error| {
        log::error!("Failed to serialize app server turn event: {error}");
        RpcError::new(RpcError::INTERNAL, "Internal error")
    })?;
    Ok(counter.0)
}

enum Flow {
    Continue,
    Terminal,
    Failed,
}

async fn persist_terminal_with_retry(
    transcript: &Transcript,
    log: &Arc<Mutex<TurnLog>>,
    shutdown: &AtomicBool,
) -> bool {
    let mut reported = false;
    loop {
        if transcript.flush_terminal() {
            return true;
        }
        if !reported {
            log.lock().expect("turn log").push(TurnEvent::Toast {
                message: "Could not save the turn. Retrying while the session remains open."
                    .to_string(),
                variant: "error".to_string(),
            });
            reported = true;
        }
        if shutdown.load(Ordering::Relaxed) {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn record_event(
    event: TurnEvent,
    transcript: &mut Transcript,
    log: &Arc<Mutex<TurnLog>>,
    shutdown: &AtomicBool,
) -> Flow {
    match transcript.absorb(&event) {
        Absorbed::Continue => {
            log.lock().expect("turn log").push(event);
            Flow::Continue
        }
        Absorbed::SnapshotFailed => {
            let mut log = log.lock().expect("turn log");
            log.push(TurnEvent::Toast {
                message: "Could not save the turn snapshot. Retrying on the next save.".to_string(),
                variant: "error".to_string(),
            });
            log.push(event);
            Flow::Continue
        }
        Absorbed::Terminal => {
            if !persist_terminal_with_retry(transcript, log, shutdown).await {
                return Flow::Failed;
            }
            log.lock().expect("turn log").push(event);
            Flow::Terminal
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_turn(
    store: SessionStore,
    workspace: PathBuf,
    session_id: String,
    prompt: String,
    mode: Option<Mode>,
    created_at: Option<u64>,
    log: Arc<Mutex<TurnLog>>,
    stop: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    queue: QueuedInput,
    answer_rx: mpsc::UnboundedReceiver<Result<Vec<AnswerItem>, String>>,
    permission_rx: mpsc::UnboundedReceiver<PermissionAction>,
) {
    let created_at = created_at.unwrap_or_else(crate::types::now_ms);
    let (mut transcript, initial_saved) =
        Transcript::new(store.clone(), &session_id, created_at, &prompt);
    if !initial_saved {
        log.lock().expect("turn log").push(TurnEvent::Toast {
            message: "Could not save the start of the turn. Retrying on the next save.".to_string(),
            variant: "error".to_string(),
        });
    }
    let context = store.load_context(&session_id);
    let config = AgentConfig::load(&workspace.to_string_lossy());
    let mode = mode.unwrap_or(config.initial_mode);

    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<HarnessEvent>();
    let (done_tx, done_rx) = oneshot::channel::<()>();
    let loop_events = event_tx.clone();
    let loop_session = session_id.clone();
    let loop_stop = Arc::clone(&stop);
    let mut loop_task = assembly::agent_runtime().spawn(async move {
        if mode == Mode::Command {
            crate::harness::command::run(
                prompt,
                config.cwd,
                context,
                loop_events,
                loop_stop,
            )
            .await;
        } else {
            let assembly =
                config.assembly(mode, context, Some(assembly::session_affinity_id(&loop_session)));
            match assembly::assemble(assembly, &loop_events).await {
                Ok(mut harness) => {
                    assembly::run_assembled_loop(
                        &mut harness,
                        &prompt,
                        loop_events,
                        answer_rx,
                        permission_rx,
                        loop_stop,
                        Some(queue),
                    )
                    .await;
                }
                Err(message) => {
                    let _ = loop_events.send(HarnessEvent::Error {
                        message,
                        context: None,
                        checkup_verdict: None,
                    });
                }
            }
        }
        let _ = done_tx.send(());
    });
    let mut loop_done = Box::pin(done_rx);

    let mut terminal = false;
    let mut failed = false;
    loop {
        tokio::select! {
            biased;
            event = event_rx.recv() => {
                let Some(event) = event else { break };
                if let Some(wire) = wire_event(&event) {
                    match record_event(wire, &mut transcript, &log, &shutdown).await {
                        Flow::Continue => {}
                        Flow::Terminal => {
                            terminal = true;
                            break;
                        }
                        Flow::Failed => {
                            failed = true;
                            break;
                        }
                    }
                }
            }
            _ = &mut loop_done => {
                break;
            }
        }
    }
    if !terminal && !failed {
        while let Ok(event) = event_rx.try_recv() {
            if let Some(wire) = wire_event(&event) {
                match record_event(wire, &mut transcript, &log, &shutdown).await {
                    Flow::Continue => {}
                    Flow::Terminal => {
                        terminal = true;
                        break;
                    }
                    Flow::Failed => {
                        failed = true;
                        break;
                    }
                }
            }
        }
    }
    if !terminal && !failed {
        let context = transcript.store.load_context(&session_id);
        let message = "The agent ended without completing the turn.".to_string();
        let wire = TurnEvent::Error {
            message,
            context,
            checkup_verdict: None,
        };
        match record_event(wire, &mut transcript, &log, &shutdown).await {
            Flow::Continue => {}
            Flow::Terminal => terminal = true,
            Flow::Failed => failed = true,
        }
    }
    let _ = (&mut loop_task).await;
    log.lock()
        .expect("turn log")
        .finish(terminal && !failed);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toast(message: &str) -> TurnEvent {
        TurnEvent::Toast {
            message: message.into(),
            variant: "info".into(),
        }
    }

    #[test]
    fn pending_answer_and_permission_require_the_current_request_id() {
        let mut log = TurnLog::new();
        log.push(TurnEvent::QuestionRequest {
            request_id: 0,
            questions: Value::Null,
        });
        match &log.events[0].event {
            TurnEvent::QuestionRequest { request_id, .. } => assert_eq!(*request_id, 1),
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(!log.take_answer(0));
        assert!(!log.take_answer(2));
        assert!(log.take_answer(1));
        assert!(!log.take_answer(1));

        log.push(TurnEvent::PermissionRequest {
            request_id: 0,
            tool: "bash".into(),
            description: "run".into(),
            args: "{}".into(),
        });
        match &log.events[1].event {
            TurnEvent::PermissionRequest { request_id, .. } => assert_eq!(*request_id, 2),
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(!log.take_permission(1));
        assert!(log.take_permission(2));
        assert!(!log.take_permission(2));
    }

    #[test]
    fn question_close_and_terminal_events_clear_pending_requests() {
        let mut log = TurnLog::new();
        log.push(TurnEvent::NativeQuestionRequest {
            request_id: 0,
            questions: Value::Null,
            allow_custom: Vec::new(),
        });
        assert_eq!(log.pending_answer, Some(1));
        log.push(TurnEvent::NativeQuestionClosed);
        assert_eq!(log.pending_answer, None);
        assert!(!log.take_answer(1));

        log.push(TurnEvent::QuestionRequest {
            request_id: 0,
            questions: Value::Null,
        });
        log.push(TurnEvent::PermissionRequest {
            request_id: 0,
            tool: "bash".into(),
            description: "run".into(),
            args: "{}".into(),
        });
        log.push(TurnEvent::Done {
            context: ContextManagerState::default(),
            checkup_verdict: None,
        });
        assert_eq!(log.pending_answer, None);
        assert_eq!(log.pending_permission, None);
        assert!(!log.take_answer(3));
        assert!(!log.take_permission(4));
    }

    #[test]
    fn event_pages_respect_the_budget_and_only_report_done_after_the_last_seq() {
        let mut log = TurnLog::new();
        log.push(toast("one"));
        log.push(toast("two"));
        log.push(toast("end"));
        log.done = true;
        let first_size = log
            .events
            .iter()
            .map(|event| event_json_size(event).unwrap())
            .max()
            .unwrap();
        let page = page_turn_events(&log, 0, first_size + 1).unwrap();
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.next, 1);
        assert!(!page.done);

        let rest = page_turn_events(&log, page.next, first_size + 1).unwrap();
        assert_eq!(rest.events.len(), 1);
        assert_eq!(rest.next, 2);
        assert!(!rest.done);

        let rest = page_turn_events(&log, rest.next, first_size + 1).unwrap();
        assert_eq!(rest.events.len(), 1);
        assert_eq!(rest.next, 3);
        assert!(rest.done);

        let empty = page_turn_events(&log, 3, first_size + 1).unwrap();
        assert!(empty.events.is_empty());
        assert_eq!(empty.next, 3);
        assert!(empty.done);
    }

    #[test]
    fn oversized_first_event_is_rejected_without_a_partial_page() {
        let mut log = TurnLog::new();
        log.push(toast("too large"));
        let error = page_turn_events(&log, 0, 1).unwrap_err();
        assert_eq!(error.code, ITEM_TOO_LARGE);
    }

    #[test]
    fn poll_completed_tracks_task_termination_separately_from_durable_completion() {
        let mut service =
            TurnService::with_lifecycle(PathBuf::new(), ConnectionLifecycle::new());
        let (answer, _answer_rx) = mpsc::unbounded_channel();
        let (permission, _permission_rx) = mpsc::unbounded_channel();
        let log = Arc::new(Mutex::new(TurnLog::new()));
        log.lock().expect("turn log").finish(false);
        service
            .sessions
            .insert("session-1".into(), "turn-1".into());
        service.turns.insert(
            "turn-1".into(),
            ActiveTurn {
                session_id: "session-1".into(),
                stop: Arc::new(AtomicBool::new(false)),
                shutdown: Arc::new(AtomicBool::new(false)),
                queue: QueuedInput::default(),
                answer,
                permission,
                log: Arc::clone(&log),
            },
        );

        assert_eq!(service.poll_completed(), vec!["session-1".to_string()]);
        assert!(!log.lock().expect("turn log").done);
    }

    fn blocked_terminal_transcript() -> (tempfile::TempDir, PathBuf, Transcript) {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions");
        std::fs::write(&sessions, "blocked").unwrap();
        let store = SessionStore::with_dir(sessions.clone(), "test-workspace".into());
        let (mut transcript, initial_saved) =
            Transcript::new(store, "turn-save-test", 1, "hello");
        assert!(!initial_saved);
        assert!(matches!(
            transcript.absorb(&TurnEvent::Done {
                context: ContextManagerState::default(),
                checkup_verdict: None,
            }),
            Absorbed::Terminal
        ));
        (dir, sessions, transcript)
    }

    #[tokio::test]
    async fn terminal_save_retries_after_user_cancellation_until_shutdown() {
        let (_dir, sessions, transcript) = blocked_terminal_transcript();
        let log = Arc::new(Mutex::new(TurnLog::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let task = {
            let log = Arc::clone(&log);
            let shutdown = Arc::clone(&shutdown);
            tokio::spawn(async move {
                persist_terminal_with_retry(&transcript, &log, &shutdown).await
            })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !task.is_finished(),
            "user cancellation must not stop terminal save retries"
        );

        std::fs::remove_file(&sessions).unwrap();
        std::fs::create_dir_all(&sessions).unwrap();
        let saved = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("terminal save retry did not finish")
            .unwrap();
        assert!(saved);
    }

    #[tokio::test]
    async fn connection_shutdown_stops_terminal_save_retries() {
        let (_dir, _sessions, transcript) = blocked_terminal_transcript();
        let log = Arc::new(Mutex::new(TurnLog::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let task = {
            let log = Arc::clone(&log);
            let shutdown = Arc::clone(&shutdown);
            tokio::spawn(async move {
                persist_terminal_with_retry(&transcript, &log, &shutdown).await
            })
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        shutdown.store(true, Ordering::Relaxed);
        let saved = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("shutdown did not stop terminal save retries")
            .unwrap();
        assert!(!saved);
        assert!(!log.lock().expect("turn log").done);
    }
}
