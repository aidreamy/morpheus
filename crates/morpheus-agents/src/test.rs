//! Tests for the `subagent` module: the [`SubAgent`] wrapper (schema,
//! input reuse, note interpolation) and the ACP engine (agent registry,
//! name validation, launcher building, and the full
//! in-memory ACP client turn driven through `Channel::duplex()`).

// Items from the sibling engine module: some are `pub(crate)` precisely
// because they are exercised here.
use super::SubAgent;
use super::acp::{
    ACP_AGENTS, Agent, acp_error, agent_launcher, ensure_path_within, install_hint,
    run_replay_session, run_session, session_model_info, stop_reason_str, validate_agent,
};
use super::events::SubagentEvent;

use agent_client_protocol::schema::v1::{
    ContentBlock, InitializeRequest, NewSessionRequest, PromptRequest, ReadTextFileRequest,
    SessionNotification, SessionUpdate, TextContent, WriteTextFileRequest,
};
#[cfg(unix)]
use std::path::Path;
use std::sync::{Arc, Mutex};

#[test]
fn fresh_instance_without_input_errors() {
    let sub = SubAgent::new();
    let err = sub.resolve_input(None).unwrap_err();
    assert!(err.contains("no stored sub-agent message"), "{err}");
}

#[test]
fn fresh_instance_with_empty_input_errors() {
    let sub = SubAgent::new();
    let err = sub.resolve_input(Some(String::new())).unwrap_err();
    assert!(err.contains("no stored sub-agent message"), "{err}");
}

#[test]
fn first_call_stores_input_and_returns_it() {
    let sub = SubAgent::new();
    let resolved = sub
        .resolve_input(Some("review this PR".to_string()))
        .unwrap();
    assert_eq!(resolved, "review this PR");
}

#[test]
fn omitted_input_reuses_last_message() {
    let sub = SubAgent::new();
    let first = sub
        .resolve_input(Some("review this PR".to_string()))
        .unwrap();
    assert_eq!(first, "review this PR");

    let reused = sub.resolve_input(None).unwrap();
    assert_eq!(reused, "review this PR");
}

#[test]
fn empty_input_after_a_call_reuses_last_message() {
    let sub = SubAgent::new();
    sub.resolve_input(Some("review this PR".to_string()))
        .unwrap();

    let reused = sub.resolve_input(Some(String::new())).unwrap();
    assert_eq!(reused, "review this PR");
}

#[test]
fn new_input_overwrites_stored_message() {
    let sub = SubAgent::new();
    sub.resolve_input(Some("first message".to_string()))
        .unwrap();
    sub.resolve_input(Some("second message".to_string()))
        .unwrap();

    let reused = sub.resolve_input(None).unwrap();
    assert_eq!(reused, "second message");
}

#[test]
fn instances_do_not_share_stored_input() {
    // Each session owns its SubAgent, so stored input never leaks
    // across instances (no .clean() needed).
    let first = SubAgent::new();
    let second = SubAgent::new();
    first
        .resolve_input(Some("first session".to_string()))
        .unwrap();

    assert!(second.resolve_input(None).is_err());
}

#[test]
fn empty_note_keeps_original_description() {
    let fresh = SubAgent::new();
    let mut with_note = SubAgent::new();
    with_note.set_note("");
    assert_eq!(with_note.description_call, fresh.description_call);
}

#[test]
fn note_is_interpolated_inside_the_description_flow() {
    let mut sub = SubAgent::new();
    let fresh = sub.description_call.clone();
    let before = fresh["description"].as_str().unwrap();
    assert!(
        !before.contains("internal agent runs the task instead"),
        "the note must be absent by default"
    );

    sub.set_note(
        "When the `agent` argument is omitted or empty, an internal \
         agent runs the task instead.",
    );
    let after = sub.description_call["description"].as_str().unwrap();

    // Interpolated as the tail of the FIRST paragraph: right after the
    // opening sentence and BEFORE the `input` paragraph - not prepended
    // at the top.
    assert!(after.contains(
        "return its output. When the `agent` argument is omitted or \
         empty, an internal agent runs the task instead.\n`input` is \
         optional"
    ));
    assert!(
        after.starts_with("Call a supported agent ACP harness"),
        "the description must still start with the original prose"
    );
}

#[test]
fn schema_agent_is_optional_and_required_is_empty() {
    let sub = SubAgent::new();
    let schema = &sub.description_call["inputSchema"];
    let required = schema["required"].as_array().unwrap();
    assert!(
        required.is_empty(),
        "neither `agent` nor `input` is required (empty required array)"
    );
    assert!(
        schema["properties"]["agent"]["enum"].is_array(),
        "the agent enum (installed ACP harnesses) must still be present"
    );
}

#[test]
fn input_parses_without_agent_as_none() {
    let input: super::SubAgentCallInput =
        serde_json::from_value(serde_json::json!({ "input": "hi" })).unwrap();
    assert!(input.agent.is_none());
    assert_eq!(input.input.as_deref(), Some("hi"));
}

#[test]
fn input_parses_empty_agent_as_some_empty() {
    let input: super::SubAgentCallInput =
        serde_json::from_value(serde_json::json!({ "agent": "" })).unwrap();
    assert_eq!(input.agent.as_deref(), Some(""));
}

#[test]
fn input_parses_with_agent() {
    let input: super::SubAgentCallInput = serde_json::from_value(serde_json::json!({
        "agent": "gemini",
        "input": "review this"
    }))
    .unwrap();
    assert_eq!(input.agent.as_deref(), Some("gemini"));
    assert_eq!(input.input.as_deref(), Some("review this"));
}

// -------------------------------------------------------------------------
// ACP engine (`acp.rs`)
// -------------------------------------------------------------------------

fn agent(name: &str) -> &'static Agent {
    ACP_AGENTS
        .iter()
        .find(|a| a.name == name)
        .expect("known agent")
}

/// A minimal in-memory ACP agent fixture: answers `initialize`, echoes
/// the prompt back as one `AgentMessageChunk`, and ends the turn. Driven
/// through `Channel::duplex()`, it exercises `run_session` end-to-end
/// (handshake → session → prompt → streaming → stop) with no subprocess,
/// no network and no authentication.
#[tokio::test(flavor = "current_thread")]
async fn run_session_drives_a_full_acp_turn_end_to_end() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeResponse, PromptResponse,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};

    let (client_side, agent_side) = Channel::duplex();

    // The fixture agent side: type-driven dispatch over the channel pair.
    // `connect_to` drives the connection loop until the transport closes,
    // so it runs on its own task alongside the client turn.
    let agent_task = tokio::spawn(async move {
        AgentRole
            .builder()
            .name("echo-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<
                    agent_client_protocol::schema::v1::NewSessionResponse,
                >,
                            _cx| {
                    responder.respond(agent_client_protocol::schema::v1::NewSessionResponse::new(
                        agent_client_protocol::schema::v1::SessionId::new("fixture-session"),
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    // Echo the prompt back as an agent message chunk, then
                    // end the turn - mirroring what a real harness streams.
                    let echoed = request
                        .prompt
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::Text(text) => Some(text.text.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    let _ = _cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(
                            agent_client_protocol::schema::v1::ContentChunk::new(
                                ContentBlock::Text(TextContent::new(echoed)),
                            ),
                        ),
                    ));
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await
    });

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));

    let (turn, _, (badge, modes, streamed)) = tokio::join!(
        run_session(
            client_side,
            "hello from acp".to_string(),
            None,
            std::env::temp_dir(),
            &[],
            None,
            None,
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        agent_task,
        async {
            (
                chunk_rx.recv().await,
                chunk_rx.recv().await,
                chunk_rx.recv().await,
            )
        },
    );

    let (stop_reason, _session_id) = turn.unwrap();
    assert_eq!(stop_reason, "end_turn");
    assert_eq!(accumulated.lock().unwrap().output(), "hello from acp");
    // The badge leads: the session report (no options advertised here)
    // arrives before the first streamed chunk.
    assert!(matches!(
        badge.unwrap(),
        SubagentEvent::SessionModel {
            model: None,
            model_label: None,
            provider: None,
            provider_label: None,
            reasoning: None,
        }
    ));
    // The MODE state follows the badge (this fixture advertises none - the
    // empty event confirms the emission contract).
    assert!(matches!(
        modes.unwrap(),
        SubagentEvent::Modes {
            modes: empty,
            current,
        } if empty.is_empty() && current.is_empty()
    ));
    assert!(matches!(
        streamed.unwrap(),
        SubagentEvent::Message { text } if text == "hello from acp"
    ));
}

/// The fixture agent drives the client's inbound-request handlers over
/// the same channel pair: it asks for `fs/read_text_file` (1-based
/// line/limit slicing), `fs/write_text_file`, and two permission
/// decisions (with and without options). The report it streams back is
/// asserted against what the client actually served.
#[tokio::test(flavor = "current_thread")]
async fn run_session_serves_fs_requests_and_auto_approves_permissions() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeResponse, NewSessionResponse, PermissionOption,
        PermissionOptionId, PermissionOptionKind, PromptResponse, RequestPermissionOutcome,
        RequestPermissionRequest, SessionId, ToolCallId, ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};

    let scratch = tempfile::tempdir().unwrap();
    let read_path = scratch.path().join("read.txt");
    std::fs::write(&read_path, "l1\nl2\nl3\n").unwrap();
    let write_path = scratch.path().join("write.txt");

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        AgentRole
            .builder()
            .name("fs-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(NewSessionResponse::new(SessionId::new("fs-fixture")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    // The dispatch loop cannot process new messages while
                    // this handler runs, so the round trips below (whose
                    // responses arrive on that very loop) must escape it
                    // via `spawn`. The prompt is answered from the spawned
                    // task after the report chunk has been streamed, so
                    // the client observes the chunk before `EndTurn`.
                    cx.spawn({
                        let connection = cx.clone();
                        let read_path = read_path.clone();
                        let write_path = write_path.clone();
                        async move {
                            // 1. fs/read_text_file: line 2 (1-based), limit 1 → "l2".
                            let read = connection
                                .send_request(
                                    ReadTextFileRequest::new(
                                        request.session_id.clone(),
                                        read_path.clone(),
                                    )
                                    .line(2u32)
                                    .limit(1u32),
                                )
                                .block_task()
                                .await?
                                .content;

                            // 2. Permission with one option → first option selected.
                            let permission = connection
                                .send_request(RequestPermissionRequest::new(
                                    request.session_id.clone(),
                                    ToolCallUpdate::new(
                                        ToolCallId::new("tc-1"),
                                        ToolCallUpdateFields::new(),
                                    ),
                                    vec![PermissionOption::new(
                                        PermissionOptionId::new("allow-yes"),
                                        "Allow",
                                        PermissionOptionKind::AllowOnce,
                                    )],
                                ))
                                .block_task()
                                .await?;
                            let perm_report = match permission.outcome {
                                RequestPermissionOutcome::Selected(selected) => {
                                    format!("perm: {}", selected.option_id.0)
                                }
                                RequestPermissionOutcome::Cancelled => {
                                    "perm: Cancelled".to_string()
                                }
                                other => format!("perm: other({other:?})"),
                            };

                            // 3. Permission with NO options → Cancelled per spec.
                            let empty = connection
                                .send_request(RequestPermissionRequest::new(
                                    request.session_id.clone(),
                                    ToolCallUpdate::new(
                                        ToolCallId::new("tc-2"),
                                        ToolCallUpdateFields::new(),
                                    ),
                                    vec![],
                                ))
                                .block_task()
                                .await?;
                            let empty_report = match empty.outcome {
                                RequestPermissionOutcome::Selected(_) => "perm-empty: selected",
                                RequestPermissionOutcome::Cancelled => "perm-empty: Cancelled",
                                _ => "perm-empty: other",
                            };

                            // 4. fs/write_text_file: served against the real file.
                            connection
                                .send_request(WriteTextFileRequest::new(
                                    request.session_id.clone(),
                                    write_path.clone(),
                                    "written-by-client".to_string(),
                                ))
                                .block_task()
                                .await?;
                            let written = std::fs::read_to_string(&write_path)
                                .unwrap_or_else(|e| format!("read-back failed: {e}"));

                            // Stream the whole report back as one agent chunk.
                            let report = format!(
                                "read: {read}\n{perm_report}\n{empty_report}\nwrite: {written}"
                            );
                            let _ = connection.send_notification(SessionNotification::new(
                                request.session_id.clone(),
                                SessionUpdate::AgentMessageChunk(
                                    agent_client_protocol::schema::v1::ContentChunk::new(
                                        ContentBlock::Text(TextContent::new(report)),
                                    ),
                                ),
                            ));
                            let _ = responder.respond(PromptResponse::new(
                                agent_client_protocol::schema::v1::StopReason::EndTurn,
                            ));
                            Ok(())
                        }
                    })
                    .map_err(|e| acp_error(format!("fs-fixture prompt failed: {e}")))
                    .ok();
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await
    });

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));

    let (turn, _, (badge, modes, streamed)) = tokio::join!(
        run_session(
            client_side,
            "exercise handlers".to_string(),
            None,
            scratch.path().to_path_buf(),
            &[],
            None,
            None,
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        agent_task,
        async {
            (
                chunk_rx.recv().await,
                chunk_rx.recv().await,
                chunk_rx.recv().await,
            )
        },
    );

    let (stop_reason, _session_id) = turn.unwrap();
    assert_eq!(stop_reason, "end_turn");
    assert_eq!(
        accumulated.lock().unwrap().output(),
        "read: l2\nperm: allow-yes\nperm-empty: Cancelled\nwrite: written-by-client"
    );
    // The badge leads the stream (no options advertised here); the report
    // follows as the second event.
    assert!(matches!(
        badge.unwrap(),
        SubagentEvent::SessionModel {
            model: None,
            model_label: None,
            provider: None,
            provider_label: None,
            reasoning: None,
        }
    ));
    // The MODE state follows the badge (this fixture advertises none - the
    // empty event confirms the emission contract).
    assert!(matches!(
        modes.unwrap(),
        SubagentEvent::Modes {
            modes: empty,
            current,
        } if empty.is_empty() && current.is_empty()
    ));
    assert!(matches!(
        streamed.unwrap(),
        SubagentEvent::Message { text } if text == accumulated.lock().unwrap().output()
    ));
}

/// The fixture harness advertises a `model` config option whose default
/// differs from the preferred model. `run_session` must issue
/// `session/set_config_option` before the prompt - the kilo contract, where
/// the ACP default is a paid-tier model that fails the prompt with "You
/// need to sign in".
#[tokio::test(flavor = "current_thread")]
async fn run_session_selects_the_preferred_session_model() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeResponse, NewSessionResponse, PromptResponse, SessionConfigId,
        SessionConfigOption, SessionConfigOptionValue, SessionConfigSelectOption,
        SessionConfigValueId, SessionId, SetSessionConfigOptionRequest,
        SetSessionConfigOptionResponse,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};

    const PREFERRED: &str = "kilo/nvidia/nemotron-3-ultra-550b-a55b:free";

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        AgentRole
            .builder()
            .name("model-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(
                        NewSessionResponse::new(SessionId::new("model-fixture")).config_options(
                            vec![SessionConfigOption::select(
                                SessionConfigId::new("model"),
                                "Model",
                                // Default differs from PREFERRED: must be switched.
                                SessionConfigValueId::new("kilo/google/gemini-3-pro-image"),
                                vec![SessionConfigSelectOption::new(
                                    SessionConfigValueId::new(PREFERRED),
                                    "Nemotron free",
                                )],
                            )],
                        ),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            _cx| {
                    // The switch must carry the preferred model value.
                    assert_eq!(request.config_id.0.as_ref(), "model");
                    match &request.value {
                        SessionConfigOptionValue::ValueId { value } => {
                            assert_eq!(value.0.as_ref(), PREFERRED);
                        }
                        other => panic!("unexpected config value: {other:?}"),
                    }
                    responder.respond(SetSessionConfigOptionResponse::new(vec![
                        SessionConfigOption::select(
                            SessionConfigId::new("model"),
                            "Model",
                            SessionConfigValueId::new(PREFERRED),
                            vec![SessionConfigSelectOption::new(
                                SessionConfigValueId::new(PREFERRED),
                                "Nemotron free",
                            )],
                        ),
                    ]))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    let _ = _cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(
                            agent_client_protocol::schema::v1::ContentChunk::new(
                                ContentBlock::Text(TextContent::new("model-ok")),
                            ),
                        ),
                    ));
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await
    });

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));

    // Bound to a local: the join!'s future borrows the picks, so they
    // cannot be an inline temporary (E0716).
    let preferred_picks = [("model".to_string(), PREFERRED.to_string())];
    let (turn, _, (badge, modes, streamed)) = tokio::join!(
        run_session(
            client_side,
            "check model".to_string(),
            None,
            std::env::temp_dir(),
            &preferred_picks,
            None,
            None,
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        agent_task,
        async {
            (
                chunk_rx.recv().await,
                chunk_rx.recv().await,
                chunk_rx.recv().await,
            )
        },
    );

    let (stop_reason, _session_id) = turn.unwrap();
    assert_eq!(stop_reason, "end_turn");
    assert_eq!(accumulated.lock().unwrap().output(), "model-ok");
    // The badge leads with the SELECTED model (not the advertised
    // default) and its human label.
    assert!(matches!(
        badge.unwrap(),
        SubagentEvent::SessionModel {
            model: Some(model),
            model_label: Some(label),
            provider: None,
            provider_label: None,
            reasoning: None
        } if model == PREFERRED && label == "Nemotron free"
    ));
    // The MODE state follows the badge (this fixture advertises none - the
    // empty event confirms the emission contract).
    assert!(matches!(
        modes.unwrap(),
        SubagentEvent::Modes {
            modes: empty,
            current,
        } if empty.is_empty() && current.is_empty()
    ));
    assert!(matches!(
        streamed.unwrap(),
        SubagentEvent::Message { text } if text == "model-ok"
    ));
}

/// The typed event stream (Phase 2): the fixture harness streams a thought,
/// a tool call, its update, a plan, a usage snapshot, and a mode change -
/// plus one update with no display mapping (`UserMessageChunk`). All mapped
/// variants must arrive as typed events, only message text feeds the turn's
/// closure, and the unmapped update must be ignored (logged, not emitted).
#[tokio::test(flavor = "current_thread")]
async fn run_session_maps_session_updates_into_typed_events() {
    use agent_client_protocol::schema::v1 as acp1;
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeResponse, PromptResponse, ToolCallUpdateFields,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};

    let (client_side, agent_side) = Channel::duplex();

    let agent_task = tokio::spawn(async move {
        AgentRole
            .builder()
            .name("event-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<
                    agent_client_protocol::schema::v1::NewSessionResponse,
                >,
                            _cx| {
                    responder.respond(agent_client_protocol::schema::v1::NewSessionResponse::new(
                        agent_client_protocol::schema::v1::SessionId::new("event-fixture"),
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    let notify = |update| {
                        _cx.send_notification(SessionNotification::new(
                            request.session_id.clone(),
                            update,
                        ))
                    };

                    // The user's echoed prompt → SubagentEvent::UserMessage
                    // (live it feeds the right panel only; a REPLAY pass
                    // relies on exactly this mapping to rebuild both sides
                    // of the conversation).
                    let _ = notify(SessionUpdate::UserMessageChunk(acp1::ContentChunk::new(
                        ContentBlock::Text(TextContent::new("user-echo")),
                    )));
                    // Thought chunk → SubagentEvent::Thought.
                    let _ = notify(SessionUpdate::AgentThoughtChunk(acp1::ContentChunk::new(
                        ContentBlock::Text(TextContent::new("thinking hard")),
                    )));
                    // Tool call announcement → SubagentEvent::ToolCall.
                    let _ = notify(SessionUpdate::ToolCall(
                        acp1::ToolCall::new("call-1", "Reading config")
                            .kind(acp1::ToolKind::Read)
                            .status(acp1::ToolCallStatus::InProgress)
                            .raw_input(serde_json::json!({"path": "config.toml"})),
                    ));
                    // Tool call update → SubagentEvent::ToolCallUpdate
                    // (status + text content). The fields struct is
                    // `#[non_exhaustive]`, so build it through the builder.
                    let _ = notify(SessionUpdate::ToolCallUpdate(acp1::ToolCallUpdate::new(
                        "call-1",
                        ToolCallUpdateFields::new()
                            .status(acp1::ToolCallStatus::Completed)
                            .content(Some(vec![acp1::ToolCallContent::Content(
                                acp1::Content::new(ContentBlock::Text(TextContent::new(
                                    "port=8080",
                                ))),
                            )])),
                    )));
                    // Plan → SubagentEvent::Plan (full replacement list).
                    let _ = notify(SessionUpdate::Plan(acp1::Plan::new(vec![
                        acp1::PlanEntry::new(
                            "read config",
                            acp1::PlanEntryPriority::High,
                            acp1::PlanEntryStatus::Completed,
                        ),
                        acp1::PlanEntry::new(
                            "write tests",
                            acp1::PlanEntryPriority::Medium,
                            acp1::PlanEntryStatus::InProgress,
                        ),
                    ])));
                    // Usage → SubagentEvent::Usage.
                    let _ = notify(SessionUpdate::UsageUpdate(acp1::UsageUpdate::new(
                        2048, 8192,
                    )));
                    // Mode change → SubagentEvent::Mode.
                    let _ = notify(SessionUpdate::CurrentModeUpdate(
                        acp1::CurrentModeUpdate::new("code-mode"),
                    ));
                    // The agent's actual answer → SubagentEvent::Message (and
                    // the turn's closure).
                    let _ = notify(SessionUpdate::AgentMessageChunk(acp1::ContentChunk::new(
                        ContentBlock::Text(TextContent::new("all done")),
                    )));
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await
    });

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));

    // Drain events until the turn ends (the sender drops with the session).
    let collector = async {
        let mut events = Vec::new();
        while let Some(event) = chunk_rx.recv().await {
            events.push(event);
        }
        events
    };

    let (turn, _, events) = tokio::join!(
        run_session(
            client_side,
            "do the thing".to_string(),
            None,
            std::env::temp_dir(),
            &[],
            None,
            None,
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        agent_task,
        collector,
    );

    let (stop_reason, _session_id) = turn.unwrap();
    assert_eq!(stop_reason, "end_turn");
    // Only message text enters the accumulator - no thoughts, no tool
    // titles, no plan entries.
    assert_eq!(accumulated.lock().unwrap().output(), "all done");

    use super::events::{PlanEntry, PlanEntryPriority, PlanEntryStatus, ToolCallStatus, ToolKind};
    assert_eq!(
        events,
        vec![
            // The badge leads, followed by the MODE state (this fixture
            // advertises no config options and no modes, so every slot is
            // empty).
            SubagentEvent::SessionModel {
                model: None,
                model_label: None,
                provider: None,
                provider_label: None,
                reasoning: None,
            },
            SubagentEvent::Modes {
                modes: Vec::new(),
                current: String::new(),
            },
            SubagentEvent::UserMessage {
                text: "user-echo".to_string(),
            },
            SubagentEvent::Thought {
                text: "thinking hard".to_string(),
            },
            SubagentEvent::ToolCall {
                id: "call-1".to_string(),
                title: "Reading config".to_string(),
                kind: ToolKind::Read,
                status: ToolCallStatus::InProgress,
                raw_input: Some(serde_json::json!({"path": "config.toml"})),
                tool: None,
                result: None,
            },
            SubagentEvent::ToolCallUpdate {
                id: "call-1".to_string(),
                status: Some(ToolCallStatus::Completed),
                title: None,
                raw_output: None,
                content: Some(super::events::ToolOutputBlock {
                    text: "port=8080".to_string(),
                    skipped: 0,
                    diff: None,
                    additional_diffs: Vec::new(),
                }),
                properties: None,
                output_delta: None,
            },
            SubagentEvent::Plan {
                entries: vec![
                    PlanEntry {
                        content: "read config".to_string(),
                        priority: PlanEntryPriority::High,
                        status: PlanEntryStatus::Completed,
                    },
                    PlanEntry {
                        content: "write tests".to_string(),
                        priority: PlanEntryPriority::Medium,
                        status: PlanEntryStatus::InProgress,
                    },
                ],
            },
            SubagentEvent::Usage {
                context_window: 8192,
                tokens_in_context: 2048,
            },
            SubagentEvent::Mode {
                id: "code-mode".to_string(),
            },
            SubagentEvent::Message {
                text: "all done".to_string(),
            },
        ]
    );
}

/// The typed events serialize to stable snake_case tagged JSON and
/// deserialize back losslessly - the persistence/rehydration contract for
/// Phase 6. Unknown protocol enum values round-trip through the `Unknown`
/// fallbacks instead of failing.
#[test]
fn subagent_events_round_trip_through_json() {
    use super::events::{PlanEntry, PlanEntryPriority, PlanEntryStatus, ToolCallStatus, ToolKind};

    let event = SubagentEvent::ToolCall {
        id: "call-7".to_string(),
        title: "Running tests".to_string(),
        kind: ToolKind::Execute,
        status: ToolCallStatus::InProgress,
        raw_input: Some(serde_json::json!({"cmd": "cargo test"})),
        tool: None,
        result: None,
    };
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "type": "tool_call",
            "id": "call-7",
            "title": "Running tests",
            "kind": "execute",
            "status": "in_progress",
            "raw_input": {"cmd": "cargo test"}
        })
    );
    assert_eq!(
        serde_json::from_value::<SubagentEvent>(json).unwrap(),
        event
    );

    // Unknown enum values (future spec kinds) deserialize to the `Unknown`
    // fallback instead of erroring.
    let unknown = serde_json::json!({
        "type": "tool_call",
        "id": "call-8",
        "title": "t",
        "kind": "brand_new_kind",
        "status": "frobnicating",
        "raw_input": null
    });
    let parsed = serde_json::from_value::<SubagentEvent>(unknown).unwrap();
    assert_eq!(
        parsed,
        SubagentEvent::ToolCall {
            id: "call-8".to_string(),
            title: "t".to_string(),
            kind: ToolKind::Unknown,
            status: ToolCallStatus::Unknown,
            raw_input: None,
            tool: None,
            result: None,
        }
    );

    // Plan entries and usage round-trip too.
    let plan = SubagentEvent::Plan {
        entries: vec![PlanEntry {
            content: "step".to_string(),
            priority: PlanEntryPriority::Low,
            status: PlanEntryStatus::Pending,
        }],
    };
    assert_eq!(
        serde_json::from_value::<SubagentEvent>(serde_json::to_value(&plan).unwrap()).unwrap(),
        plan
    );
    let usage = SubagentEvent::Usage {
        context_window: 100,
        tokens_in_context: 25,
    };
    assert_eq!(
        serde_json::from_value::<SubagentEvent>(serde_json::to_value(&usage).unwrap()).unwrap(),
        usage
    );

    // The remaining variants pin their serialized tag/field names too - the
    // Phase 6 persistence contract depends on all of them staying stable.
    let thought = SubagentEvent::Thought {
        text: "pondering".to_string(),
    };
    assert_eq!(
        serde_json::to_value(&thought).unwrap(),
        serde_json::json!({"type": "thought", "text": "pondering"})
    );
    let update = SubagentEvent::ToolCallUpdate {
        id: "call-9".to_string(),
        status: Some(ToolCallStatus::Completed),
        title: Some("Renamed".to_string()),
        raw_output: Some(serde_json::json!({"exit": 0})),
        content: Some(super::events::ToolOutputBlock {
            text: "done".to_string(),
            skipped: 2,
            diff: None,
            additional_diffs: Vec::new(),
        }),
        properties: None,
        output_delta: None,
    };
    assert_eq!(
        serde_json::to_value(&update).unwrap(),
        serde_json::json!({
            "type": "tool_call_update",
            "id": "call-9",
            "status": "completed",
            "title": "Renamed",
            "raw_output": {"exit": 0},
            "content": {"text": "done", "skipped": 2, "diff": null}
        })
    );
    assert_eq!(
        serde_json::from_value::<SubagentEvent>(serde_json::to_value(&update).unwrap()).unwrap(),
        update
    );
    let mode = SubagentEvent::Mode {
        id: "code".to_string(),
    };
    assert_eq!(
        serde_json::to_value(&mode).unwrap(),
        serde_json::json!({"type": "mode", "id": "code"})
    );
    let info = SubagentEvent::SessionInfo {
        title: Some("Fixing the bug".to_string()),
    };
    assert_eq!(
        serde_json::to_value(&info).unwrap(),
        serde_json::json!({"type": "session_info", "title": "Fixing the bug"})
    );
    let message = SubagentEvent::Message {
        text: "hi".to_string(),
    };
    assert_eq!(
        serde_json::to_value(&message).unwrap(),
        serde_json::json!({"type": "message", "text": "hi"})
    );
}

#[test]
fn invocation_matches_documented_acp_commands() {
    let expected: &[(&str, &str)] = &[
        ("gemini", "gemini --experimental-acp"),
        ("goose", "goose acp"),
        ("opencode", "opencode acp"),
        ("kilo", "kilo acp"),
        ("cline", "cline --acp"),
        ("devin", "devin acp"),
        ("copilot", "copilot --acp"),
        ("qwen", "qwen --acp"),
        (
            "claude",
            "npx -y @agentclientprotocol/claude-agent-acp@latest",
        ),
        ("codex", "npx -y @agentclientprotocol/codex-acp@latest"),
    ];
    assert_eq!(
        ACP_AGENTS.len(),
        expected.len(),
        "registry must stay in sync"
    );
    for (name, expected_inv) in expected {
        let agent = ACP_AGENTS
            .iter()
            .find(|a| a.name == *name)
            .unwrap_or_else(|| panic!("agent '{name}' missing from registry"));
        assert_eq!(agent.invocation(), *expected_inv, "agent '{name}'");
    }
    // Regression guard: every registered agent is covered above exactly once.
    for a in ACP_AGENTS {
        assert!(
            expected.iter().any(|(n, _)| *n == a.name),
            "agent '{}' missing from the expected table",
            a.name
        );
    }
}

#[test]
fn only_acp_capable_agents_are_registered() {
    // Agents without ACP support were removed: any registered agent must
    // launch a harness in ACP server mode (documented command/flag).
    for agent in ACP_AGENTS {
        assert!(
            agent
                .args
                .iter()
                .any(|arg| { arg.contains("acp") || arg.contains("agentclientprotocol") }),
            "agent '{}' does not launch an ACP harness",
            agent.name
        );
    }
}

#[test]
fn removed_agents_are_not_registered() {
    for name in ["cursor", "aider", "interpreter"] {
        assert!(
            validate_agent(name).is_err(),
            "agent '{name}' has no ACP support and must not be registered"
        );
    }
}

#[test]
fn validate_agent_accepts_registered_and_rejects_unknown() {
    assert!(validate_agent("gemini").is_ok());
    let err = validate_agent("nope").unwrap_err();
    assert!(err.contains("Supported agents (ACP)"), "{err}");
}

#[test]
fn adapter_entries_require_their_engine_and_npx() {
    // The claude/codex adapters run through npx: both the engine and the
    // adapter runtime must be present for detection to offer them.
    assert_eq!(agent("claude").requires, &["claude", "npx"]);
    assert_eq!(agent("codex").requires, &["codex", "npx"]);
    assert_eq!(agent("gemini").requires, &["gemini"]);
}

#[test]
fn launcher_builds_for_every_registered_agent() {
    for agent in ACP_AGENTS {
        assert!(
            agent_launcher(agent).is_ok(),
            "agent '{}' must build a valid ACP launcher",
            agent.name
        );
    }
}

#[test]
#[cfg(windows)]
fn npx_launcher_routes_through_cmd_detour_on_windows() {
    // The claude/codex launch commands are npm shims (npx.cmd), which
    // `CreateProcessW` cannot spawn directly; agent_launcher must wrap them
    // in `cmd /d /s /c …` when npx resolves to a batch shim. When no shim is
    // present (e.g. a real npx.exe on PATH) the direct command is kept -
    // either way the launcher must build and carry a valid command.
    for name in ["claude", "codex"] {
        let entry = ACP_AGENTS
            .iter()
            .find(|a| a.name == name)
            .unwrap_or_else(|| panic!("agent '{name}' missing from registry"));
        let launcher = agent_launcher(entry).expect("launcher must build");
        let command = launcher.config().command().to_string_lossy().to_lowercase();
        assert!(
            command.ends_with("cmd.exe") || command.ends_with("\\cmd") || command == "cmd",
            "agent '{name}' launcher should route through cmd (got '{command}')"
        );
    }
}

#[test]
fn install_hint_resolves_only_registered_agents() {
    assert!(!install_hint("gemini").is_empty());
    assert_eq!(install_hint("nope"), "");
}

// -------------------------------------------------------------------------
// Phase 1: fs path sandbox + stable stop reasons
// -------------------------------------------------------------------------

#[test]
fn stop_reasons_are_stable_snake_case_strings() {
    // The persisted `SubAgentCallOutput.stop_reason` must not depend on
    // `Debug` formatting: the wire snake_case names are stable across
    // crate versions.
    use agent_client_protocol::schema::v1::StopReason;
    assert_eq!(stop_reason_str(StopReason::EndTurn), "end_turn");
    assert_eq!(stop_reason_str(StopReason::MaxTokens), "max_tokens");
    assert_eq!(
        stop_reason_str(StopReason::MaxTurnRequests),
        "max_turn_requests"
    );
    assert_eq!(stop_reason_str(StopReason::Refusal), "refusal");
    assert_eq!(stop_reason_str(StopReason::Cancelled), "cancelled");
}

#[test]
fn ensure_path_within_accepts_paths_inside_the_workspace() {
    let root = tempfile::tempdir().unwrap();
    let inside = root.path().join("sub").join("file.txt");
    let resolved = ensure_path_within(root.path(), &inside).unwrap();
    // Existing or not, an in-workspace path resolves under the root.
    // Compare against the CANONICAL root: `/tmp` is a symlink on macOS
    // (`/private/tmp`), so the raw tempdir path is not the resolved prefix.
    assert!(resolved.starts_with(root.path().canonicalize().unwrap()));
}

#[test]
fn ensure_path_within_rejects_paths_outside_the_workspace() {
    let root = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let outside = scratch.path().join("secret.txt");
    let err = ensure_path_within(root.path(), &outside)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
}

#[test]
fn ensure_path_within_rejects_parent_dir_escapes() {
    let root = tempfile::tempdir().unwrap();
    // Same absolute prefix, but climbing out through `..`.
    let escaping = root.path().join("..").join("elsewhere.txt");
    let err = ensure_path_within(root.path(), &escaping)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn ensure_path_within_rejects_escapes_through_a_symlinked_directory() {
    // A symlink INSIDE the workspace pointing OUTSIDE it must be rejected,
    // even when the target file does not exist yet (a write that would
    // create it): canonicalizing the deepest existing ancestor (the
    // symlinked directory itself) catches what a plain prefix check cannot
    // see.
    let root = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let link = root.path().join("link");
    std::os::unix::fs::symlink(scratch.path(), &link).unwrap();
    let through_link = link.join("new-file.txt");

    let err = ensure_path_within(root.path(), &through_link)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn ensure_path_within_rejects_dangling_symlinks() {
    // A symlink whose target does not exist cannot be verified to stay
    // inside the workspace: it must fail CLOSED (a `canonicalize`-based
    // check would silently miss it, since `canonicalize` errors on
    // dangling links too).
    let root = tempfile::tempdir().unwrap();
    let link = root.path().join("dangling");
    std::os::unix::fs::symlink("/nonexistent/target/dir", &link).unwrap();
    let through = link.join("file.txt");

    let err = ensure_path_within(root.path(), &through)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn ensure_path_within_rejects_symlink_escapes() {
    // A symlink INSIDE the workspace pointing OUTSIDE it must be rejected:
    // the on-disk canonicalize pass catches what the lexical prefix check
    // cannot see.
    let root = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let secret = scratch.path().join("secret.txt");
    std::fs::write(&secret, "top secret").unwrap();
    let link = root.path().join("link.txt");
    std::os::unix::fs::symlink(&secret, &link).unwrap();

    let err = ensure_path_within(root.path(), &link).unwrap_err().message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
}

#[test]
fn ensure_path_within_resolves_an_existing_file_to_its_real_path() {
    let root = tempfile::tempdir().unwrap();
    let inside = root.path().join("real.txt");
    std::fs::write(&inside, "content").unwrap();
    let resolved = ensure_path_within(root.path(), &inside).unwrap();
    assert_eq!(resolved, inside.canonicalize().unwrap());
}

// -------------------------------------------------------------------------
// Phase 1 (fix rounds 2-3): kernel-pinned fs sandbox (`sandbox::read/write`)
// - the path the production Unix handlers actually take.
// -------------------------------------------------------------------------

#[cfg(unix)]
fn pinned_root(root: &Path) -> super::sandbox::PinnedRoot {
    super::sandbox::PinnedRoot::acquire(root).unwrap()
}

#[cfg(unix)]
#[test]
fn pinned_sandbox_round_trips_reads_and_writes() {
    use super::sandbox;
    let root = tempfile::tempdir().unwrap();
    let pinned = pinned_root(root.path());
    // Write through the pinned walk, including a NOT-YET-EXISTING
    // intermediate directory (the write must create it).
    sandbox::write(
        &pinned,
        &root.path().join("nested/dir/file.txt"),
        "one\ntwo\nthree\n",
    )
    .unwrap();
    // Full read.
    assert_eq!(
        sandbox::read(
            &pinned,
            &root.path().join("nested/dir/file.txt"),
            None,
            None
        )
        .unwrap(),
        "one\ntwo\nthree\n"
    );
    // 1-based line window: line 2, limit 1 → "two" (protocol contract).
    assert_eq!(
        sandbox::read(
            &pinned,
            &root.path().join("nested/dir/file.txt"),
            Some(2),
            Some(1)
        )
        .unwrap(),
        "two"
    );
}

#[cfg(unix)]
#[test]
fn pinned_sandbox_rejects_paths_outside_the_workspace() {
    use super::sandbox;
    let root = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let outside = scratch.path().join("secret.txt");
    std::fs::write(&outside, "top secret").unwrap();
    let pinned = pinned_root(root.path());

    let err = sandbox::read(&pinned, &outside, None, None)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
    let err = sandbox::write(&pinned, &outside, "x").unwrap_err().message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
    // The outside file was NOT touched by the attempted write.
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "top secret");
}

#[cfg(unix)]
#[test]
fn pinned_sandbox_rejects_relative_paths() {
    use super::sandbox;
    let root = tempfile::tempdir().unwrap();
    let pinned = pinned_root(root.path());
    // The ACP spec requires absolute paths: a relative request is refused
    // (it would resolve against the process CWD, not the workspace).
    let err = sandbox::read(&pinned, Path::new("file.txt"), None, None)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn pinned_sandbox_rejects_symlink_escapes_at_open_time() {
    use super::sandbox;
    let root = tempfile::tempdir().unwrap();
    let scratch = tempfile::tempdir().unwrap();
    let pinned = pinned_root(root.path());
    // 1. Symlink FILE inside → outside: fails closed.
    let secret = scratch.path().join("secret.txt");
    std::fs::write(&secret, "top secret").unwrap();
    let file_link = root.path().join("link.txt");
    std::os::unix::fs::symlink(&secret, &file_link).unwrap();
    let err = sandbox::read(&pinned, &file_link, None, None)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
    // 2. Symlinked DIRECTORY inside → outside: fails closed on write (the
    //    target cannot be proven to stay inside).
    let dir_link = root.path().join("link");
    std::os::unix::fs::symlink(scratch.path(), &dir_link).unwrap();
    let err = sandbox::write(&pinned, &dir_link.join("new.txt"), "x")
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
    assert!(!scratch.path().join("new.txt").exists(), "no outside write");
    // 3. Dangling symlink: fails closed.
    let dangling = root.path().join("dangling");
    std::os::unix::fs::symlink("/nonexistent/target/dir", &dangling).unwrap();
    let err = sandbox::read(&pinned, &dangling.join("f.txt"), None, None)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
}

#[cfg(unix)]
#[test]
fn pinned_sandbox_write_never_follows_a_final_symlink() {
    use super::sandbox;
    let root = tempfile::tempdir().unwrap();
    let pinned = pinned_root(root.path());
    // A write THROUGH a final-entry symlink fails closed - it must not
    // truncate an existing target nor materialize one through a dangling
    // link (classic no-follow semantics).
    std::fs::write(root.path().join("real.txt"), "precious").unwrap();
    let alias = root.path().join("alias.txt");
    std::os::unix::fs::symlink(root.path().join("real.txt"), &alias).unwrap();
    let err = sandbox::write(&pinned, &alias, "overwritten")
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(root.path().join("real.txt")).unwrap(),
        "precious"
    );

    let missing = root.path().join("missing.txt");
    let link = root.path().join("to-missing.txt");
    std::os::unix::fs::symlink(&missing, &link).unwrap();
    let err = sandbox::write(&pinned, &link, "created?")
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
    assert!(!missing.exists(), "no file materialized through the link");
}

#[cfg(unix)]
#[test]
fn pinned_sandbox_allows_symlinks_that_stay_inside() {
    use super::sandbox;
    let root = tempfile::tempdir().unwrap();
    let pinned = pinned_root(root.path());
    std::fs::write(root.path().join("real.txt"), "inside").unwrap();
    let link = root.path().join("alias.txt");
    std::os::unix::fs::symlink(root.path().join("real.txt"), &link).unwrap();
    // A symlink pointing INSIDE the workspace is legitimate and served.
    assert_eq!(sandbox::read(&pinned, &link, None, None).unwrap(), "inside");
    // An ABSOLUTE target resets the walk base to the pinned root: it must
    // resolve from the workspace root, not from the symlink's directory.
    let subdir = root.path().join("sub");
    std::fs::create_dir_all(&subdir).unwrap();
    let absolute_link = subdir.join("abs.txt");
    std::os::unix::fs::symlink(
        root.path().canonicalize().unwrap().join("real.txt"),
        &absolute_link,
    )
    .unwrap();
    assert_eq!(
        sandbox::read(&pinned, &absolute_link, None, None).unwrap(),
        "inside"
    );
}

#[cfg(unix)]
#[test]
fn pinned_sandbox_rejects_symlink_targets_climbing_out_with_parent_dirs() {
    use super::sandbox;
    let root = tempfile::tempdir().unwrap();
    let pinned = pinned_root(root.path());
    // A relative target climbing out of the workspace via `..` is rejected
    // regardless of where it actually points.
    let link = root.path().join("up.txt");
    std::os::unix::fs::symlink("../elsewhere/secret.txt", &link).unwrap();
    let err = sandbox::read(&pinned, &link, None, None)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );

    // Same for an ABSOLUTE target inside the workspace prefix whose stripped
    // remainder carries `..`: without the check it would reach
    // `openat(root_fd, "..")` and open the workspace's parent.
    let abs_link = root.path().join("abs-up.txt");
    std::os::unix::fs::symlink(
        root.path().join("sub/../../../elsewhere/secret.txt"),
        &abs_link,
    )
    .unwrap();
    let err = sandbox::read(&pinned, &abs_link, None, None)
        .unwrap_err()
        .message;
    assert!(
        err.contains("resolves outside the session workspace"),
        "{err}"
    );
}

// ── Diff summaries (Phase 3b.2) ───────────────────────────────────────

use super::events::diff_summary;

#[test]
fn diff_summary_new_file_counts_everything_as_added() {
    let s = diff_summary("src/new.rs", None, "a\nb\nc\n");
    assert_eq!(s.added, 3);
    assert_eq!(s.removed, 0);
    assert_eq!(s.path, "src/new.rs");
}

#[test]
fn diff_summary_set_difference_counts_changed_lines() {
    let old = "keep\nchange-me\nremove\n";
    let new = "keep\nchanged\nadd\n";
    let s = diff_summary("f.rs", Some(old), new);
    // added: changed, add (2) - removed: change-me, remove (2).
    assert_eq!(s.added, 2);
    assert_eq!(s.removed, 2);
}

#[test]
fn diff_summary_identical_content_is_zero_on_both_sides() {
    let s = diff_summary("f.rs", Some("same\nlines\n"), "same\nlines\n");
    assert_eq!(s.added, 0);
    assert_eq!(s.removed, 0);
}

#[test]
fn diff_summary_degrades_to_length_delta_past_the_cap() {
    let big_old: String =
        std::iter::repeat_n("x\n", super::events::DIFF_SUMMARY_LINE_CAP + 10).collect();
    let big_new = format!("{big_old}extra\n");
    // Either side past the cap → raw line-count delta, no O(n) set scan.
    let s = diff_summary("huge.rs", Some(&big_old), &big_new);
    assert_eq!(s.added, 1);
    assert_eq!(s.removed, 0);
}

#[test]
fn extract_content_text_joins_texts_and_preserves_all_diffs() {
    use super::events::extract_content_text;
    use agent_client_protocol::schema::v1::{
        Content, ContentBlock, Diff as AcpDiff, ImageContent, TextContent, ToolCallContent,
    };

    let blocks = vec![
        ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new("first")))),
        // A non-text content block is SKIPPED, not rendered.
        ToolCallContent::Content(Content::new(ContentBlock::Image(ImageContent::new(
            "data:img",
            "image/png",
        )))),
        ToolCallContent::Diff(AcpDiff::new("a.rs", "one\ntwo\n").old_text("one\n")),
        ToolCallContent::Diff(AcpDiff::new("b.rs", "new file, all added\nlines\n")),
        ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new("second")))),
    ];

    let block = extract_content_text(blocks);
    // Text chunks are newline-joined in order.
    assert_eq!(block.text, "first\nsecond");
    // Exactly one skipped block (the image); terminals also count here.
    assert_eq!(block.skipped, 1);
    assert_eq!(block.diff.as_ref().unwrap().path, "a.rs");
    let [diff] = block.additional_diffs.as_slice() else {
        panic!("missing second diff")
    };
    assert_eq!(diff.path, "b.rs");
    assert!(
        diff.unified
            .as_deref()
            .unwrap()
            .starts_with("--- /dev/null")
    );
    assert_eq!(diff.added, 2);
    assert_eq!(diff.removed, 0);
}

#[test]
fn acp_tool_events_keep_initial_diffs_and_terminal_metadata() {
    use super::events::ToolCallStatus;

    let map =
        |json| SubagentEvent::from_session_update(serde_json::from_value(json).unwrap()).unwrap();
    let start = map(serde_json::json!({
        "sessionUpdate": "tool_call", "toolCallId": "file", "kind": "edit",
        "title": "Editing files", "status": "in_progress",
        "content": [{ "type": "diff", "path": "/tmp/example.txt", "newText": "example\n" }]
    }));
    assert!(matches!(
        start,
        SubagentEvent::ToolCall { result: Some(result), .. }
            if result.content.diff.as_ref().is_some_and(|diff| diff.path == "/tmp/example.txt")
    ));
    let update = map(serde_json::json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "shell",
        "_meta": { "terminal_output_delta": { "terminal_id": "shell", "data": "example" } }
    }));
    assert!(matches!(
        update,
        SubagentEvent::ToolCallUpdate { content: None, status: None, output_delta: Some(text), .. }
            if text == "example"
    ));
    let complete = map(serde_json::json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "file", "status": "completed"
    }));
    assert!(matches!(
        complete,
        SubagentEvent::ToolCallUpdate {
            content: None,
            status: Some(ToolCallStatus::Completed),
            ..
        }
    ));
}

// ── Session-load replay (cold restore) ────────────────────────────────

/// Spawn an ACP fixture harness that advertises the given capabilities,
/// logs every session-lifecycle request it receives, and - when it accepts
/// a `session/load` - REPLAYS the given conversation as `session/update`
/// notifications before responding (the v1 `session/load` contract).
/// Returns the CLIENT side plus the agent task handle.
fn spawn_replay_fixture(
    capabilities: agent_client_protocol::schema::v1::AgentCapabilities,
    log: RequestLog,
    replay: &[agent_client_protocol::schema::v1::SessionUpdate],
) -> (agent_client_protocol::Channel, tokio::task::JoinHandle<()>) {
    use agent_client_protocol::schema::v1::{
        InitializeRequest, InitializeResponse, LoadSessionRequest, LoadSessionResponse,
        NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, SessionId,
    };
    use agent_client_protocol::{Agent as AgentRole, Responder};

    let (client_side, agent_side) = agent_client_protocol::Channel::duplex();
    let init_log = log.clone();
    let new_log = log.clone();
    let load_log = log.clone();
    let prompt_log = log.clone();
    let replay = replay.to_vec();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("replay-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    init_log.lock().unwrap().push("init".to_string());
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(capabilities.clone()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    new_log.lock().unwrap().push("new".to_string());
                    responder.respond(NewSessionResponse::new(SessionId::new("fresh-1")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: LoadSessionRequest,
                            responder: Responder<LoadSessionResponse>,
                            cx| {
                    load_log
                        .lock()
                        .unwrap()
                        .push(format!("load:{}", request.session_id.0));
                    // The load contract: replay ALL retained history via
                    // `session/update` BEFORE the response lands.
                    for update in &replay {
                        let _ = cx.send_notification(SessionNotification::new(
                            request.session_id.clone(),
                            update.clone(),
                        ));
                    }
                    responder.respond(LoadSessionResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    prompt_log.lock().unwrap().push("PROMPT".to_string());
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });
    (client_side, agent_task)
}

/// Drive one `run_replay_session` pass against a fixture channel,
/// collecting every mapped event until the sender drops.
async fn drive_replay(
    client_side: agent_client_protocol::Channel,
    session_id: &str,
) -> (Result<(), String>, Vec<SubagentEvent>) {
    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let pass = run_replay_session(
        client_side,
        session_id.to_string(),
        std::env::temp_dir(),
        chunk_tx,
    );
    let collector = async {
        let mut events = Vec::new();
        while let Some(event) = chunk_rx.recv().await {
            events.push(event);
        }
        events
    };
    let (result, events) = tokio::join!(pass, collector);
    (result, events)
}

#[tokio::test(flavor = "current_thread")]
async fn replay_loads_the_session_and_streams_the_history_without_prompting() {
    use agent_client_protocol::schema::v1 as acp1;
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, Content, ContentBlock, ImageContent, ToolCallContent,
        ToolCallUpdateFields,
    };

    let replay = vec![
        // The user's retained prompt - a `user_message_chunk`.
        SessionUpdate::UserMessageChunk(acp1::ContentChunk::new(ContentBlock::Text(
            TextContent::new("hello agent"),
        ))),
        SessionUpdate::UserMessageChunk(acp1::ContentChunk::new(ContentBlock::Image(
            ImageContent::new("AQID", "image/png"),
        ))),
        SessionUpdate::UserMessageChunk(acp1::ContentChunk::new(ContentBlock::Text(
            TextContent::new("[@image](data:image/png;base64,BAUG)"),
        ))),
        // An agent reply, then a tool call with its completing update -
        // replay carries the SAME variants a live turn streams.
        SessionUpdate::AgentMessageChunk(acp1::ContentChunk::new(ContentBlock::Text(
            TextContent::new("working on it"),
        ))),
        SessionUpdate::ToolCall(
            acp1::ToolCall::new("call-1", "Reading config").kind(acp1::ToolKind::Read),
        ),
        SessionUpdate::ToolCallUpdate(acp1::ToolCallUpdate::new(
            "call-1",
            ToolCallUpdateFields::new()
                .status(acp1::ToolCallStatus::Completed)
                .content(Some(vec![ToolCallContent::Content(Content::new(
                    ContentBlock::Text(TextContent::new("port=8080")),
                ))])),
        )),
        SessionUpdate::AgentMessageChunk(acp1::ContentChunk::new(ContentBlock::Text(
            TextContent::new("all done"),
        ))),
    ];

    let log: RequestLog = Arc::default();
    let (client_side, agent_task) = spawn_replay_fixture(
        AgentCapabilities::new().load_session(true),
        log.clone(),
        &replay,
    );
    let (result, events) = drive_replay(client_side, "sess-42").await;
    agent_task.abort();

    result.unwrap();
    // The load targeted the STORED id, no `session/new` and - the core
    // invariant - NO prompt was ever sent: a rehydrate pass must not
    // append to the agent's history.
    assert_eq!(
        log.lock().unwrap().as_slice(),
        ["init", "load:sess-42"],
        "exactly initialize + session/load; no new, no prompt"
    );
    // The mapped events reconstruct the two-sided conversation.
    use super::events::{ToolCallStatus, ToolKind};
    assert_eq!(
        events,
        vec![
            SubagentEvent::UserMessage {
                text: "hello agent".to_string(),
            },
            SubagentEvent::UserImage {
                mime_type: "image/png".to_string(),
                data: "AQID".to_string(),
            },
            SubagentEvent::UserImage {
                mime_type: "image/png".to_string(),
                data: "BAUG".to_string(),
            },
            SubagentEvent::Message {
                text: "working on it".to_string(),
            },
            SubagentEvent::ToolCall {
                id: "call-1".to_string(),
                title: "Reading config".to_string(),
                kind: ToolKind::Read,
                status: ToolCallStatus::Pending,
                raw_input: None,
                tool: None,
                result: None,
            },
            SubagentEvent::ToolCallUpdate {
                id: "call-1".to_string(),
                status: Some(ToolCallStatus::Completed),
                title: None,
                raw_output: None,
                content: Some(super::events::extract_content_text(vec![
                    ToolCallContent::Content(Content::new(ContentBlock::Text(TextContent::new(
                        "port=8080"
                    ),))),
                ])),
                properties: None,
                output_delta: None,
            },
            SubagentEvent::Message {
                text: "all done".to_string(),
            },
            // The badge trails the replay: the config options arrive WITH
            // the load response, after the replayed history already
            // streamed. This fixture loads no options, so every slot is
            // empty.
            SubagentEvent::SessionModel {
                model: None,
                model_label: None,
                provider: None,
                provider_label: None,
                reasoning: None,
            },
        ],
        "replay maps into the same typed stream a live turn produces"
    );
}

/// A LIVE turn against a harness that resumes through `session/load`
/// (goose advertises `loadSession` WITHOUT `session/resume`) must not let
/// the load's history replay reach the pane's timeline or the turn's
/// closure. The v1 load contract streams the ENTIRE retained conversation
/// as ordinary `session/update` notifications BEFORE the load response -
/// measured live on `goose acp` - and unfiltered those old chunks used to
/// mix previous turns into the new one (the reported prompt-pane symptom:
/// "mistura entradas de momentos diferentes").
#[tokio::test(flavor = "current_thread")]
async fn run_session_drops_the_load_replay_history_from_a_live_turn() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, ContentChunk, InitializeResponse, LoadSessionRequest,
        LoadSessionResponse, PromptResponse, StopReason,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("load-replay-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            // The goose shape: loadSession YES, no
                            // `session/resume` - every live turn opens
                            // through `session/load` and eats the replay.
                            .agent_capabilities(AgentCapabilities::new().load_session(true)),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: LoadSessionRequest,
                            responder: Responder<LoadSessionResponse>,
                            cx| {
                    // The load contract: replay ALL retained history as
                    // ordinary session/update notifications BEFORE the
                    // response lands - old user prompt and old answer both.
                    let _ = cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::UserMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("OLD prompt"),
                        ))),
                    ));
                    let _ = cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("OLD answer"),
                        ))),
                    ));
                    responder.respond(LoadSessionResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    // The LIVE turn's own work streams after the load.
                    let sid = agent_client_protocol::schema::v1::SessionId::new("fixture");
                    let _ = cx.send_notification(SessionNotification::new(
                        sid,
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("NEW answer"),
                        ))),
                    ));
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));

    let (turn, streamed) = tokio::join!(
        run_session(
            client_side,
            "NEW prompt".to_string(),
            // The stored session id: a load-resume, exactly the goose path.
            Some("fixture".to_string()),
            std::env::temp_dir(),
            &[],
            None,
            None,
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        async {
            let mut events = Vec::new();
            while let Some(event) = chunk_rx.recv().await {
                events.push(event);
            }
            events
        },
    );
    agent_task.abort();

    let (stop_reason, _session_id) = turn.unwrap();
    assert_eq!(stop_reason, "end_turn");
    // The CLOSURE saw only this turn's work: the replayed OLD answer never
    // entered the report the caller receives.
    assert_eq!(
        accumulated.lock().unwrap().output(),
        "NEW answer",
        "the load's history replay must not mix into the live turn's report"
    );
    // The STREAM (the pane's timeline) carries no replayed content either -
    // no old user prompt, no old answer. Chrome (badge, modes, usage) is
    // free to pass; only content is asserted absent.
    assert!(
        !streamed
            .iter()
            .any(|e| matches!(e, SubagentEvent::UserMessage { text } if text.contains("OLD"))),
        "the replayed OLD prompt reached the live pane's timeline"
    );
    assert!(
        !streamed
            .iter()
            .any(|e| matches!(e, SubagentEvent::Message { text } if text.contains("OLD"))),
        "the replayed OLD answer reached the live pane's timeline"
    );
    assert!(
        streamed
            .iter()
            .any(|e| matches!(e, SubagentEvent::Message { text } if text == "NEW answer")),
        "the live turn's own answer still streamed"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn replay_fails_when_the_harness_does_not_advertise_load_session() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeRequest, InitializeResponse, LoadSessionRequest,
        LoadSessionResponse,
    };
    use agent_client_protocol::{Agent as AgentRole, Responder};

    // A harness that accepts the connection but does NOT implement
    // `session/load` (no `loadSession` capability): the unknown method
    // comes back as a JSON-RPC error, and the pass must fail on it - NOT
    // silently fall back to `session/new`, which would discard the user's
    // history and rebind the pane to an empty context.
    let (client_side, agent_side) = agent_client_protocol::Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("no-load-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: LoadSessionRequest,
                            responder: Responder<LoadSessionResponse>,
                            _cx| {
                    let _ = responder.respond_with_internal_error("method not found");
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });
    let (result, events) = drive_replay(client_side, "sess-9").await;
    agent_task.abort();

    let err = result.unwrap_err();
    assert!(err.contains("session/load failed"), "{err}");
    assert!(
        events.is_empty(),
        "a failed pass must not deliver a partial transcript"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn replay_of_a_stale_session_id_fails_instead_of_silently_resetting() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeRequest, InitializeResponse, LoadSessionRequest,
        LoadSessionResponse,
    };
    use agent_client_protocol::{Agent as AgentRole, Responder};

    // The harness advertises `loadSession` but ERRORS on the id (it
    // restarted and lost its sessions): the pass must fail - the caller
    // degrades to an empty live pane, never to a fresh session binding.
    let (client_side, agent_side) = agent_client_protocol::Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("stale-load-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new().load_session(true)),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: LoadSessionRequest,
                            responder: Responder<LoadSessionResponse>,
                            _cx| {
                    let _ = responder.respond_with_internal_error("session gone");
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });
    let (result, events) = drive_replay(client_side, "lost-1").await;
    agent_task.abort();

    assert!(result.unwrap_err().contains("session/load failed"));
    assert!(events.is_empty());
}

#[tokio::test(flavor = "current_thread")]
async fn replay_fails_when_initialize_fails() {
    use agent_client_protocol::schema::v1::{InitializeRequest, InitializeResponse};
    use agent_client_protocol::{Agent as AgentRole, Responder};

    // A harness that cannot even be initialized (crashed binary wrapper,
    // auth wall) fails the whole pass - no partial state.
    let (client_side, agent_side) = agent_client_protocol::Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("init-fail-fixture")
            .on_receive_request(
                async move |_request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    let _ = responder.respond_with_internal_error("broken");
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });
    let (result, events) = drive_replay(client_side, "sess-1").await;
    agent_task.abort();

    assert!(result.unwrap_err().contains("ACP initialize failed"));
    assert!(events.is_empty());
}

// ── Session resume (Phase 4) ──────────────────────────────────────────

#[test]
fn input_defaults_continue_session_to_true() {
    use super::SubAgentCallInput;
    // Omitted → resume (the token-efficient default).
    let input: SubAgentCallInput = serde_json::from_value(serde_json::json!({})).unwrap();
    assert!(input.continue_session);
    // Explicit opt-out → fresh session.
    let input: SubAgentCallInput =
        serde_json::from_value(serde_json::json!({"continue_session": false})).unwrap();
    assert!(!input.continue_session);
}

#[test]
fn subagent_stores_sessions_per_agent() {
    let sub = super::SubAgent::new();
    assert_eq!(sub.stored_session("gemini"), None);
    // Per-agent keys do not interfere.
    sub.store_session("gemini", "s-1".to_string());
    sub.store_session("opencode", "s-2".to_string());
    assert_eq!(sub.stored_session("gemini").as_deref(), Some("s-1"));
    assert_eq!(sub.stored_session("opencode").as_deref(), Some("s-2"));
    // A later successful turn REPLACES the stored id.
    sub.store_session("gemini", "s-3".to_string());
    assert_eq!(sub.stored_session("gemini").as_deref(), Some("s-3"));
}

/// The dispatch-level flag→id mapping (`continue_session` → the `resume`
/// argument): resume-by-default hands over the stored id, the opt-out and
/// the nothing-stored case produce `None` (→ `session/new`).
#[test]
fn resume_id_maps_continue_session_to_the_stored_id() {
    let sub = super::SubAgent::new();
    // Nothing stored: both the default and the opt-out open a fresh session.
    assert_eq!(sub.resume_id("gemini", true), None);
    assert_eq!(sub.resume_id("gemini", false), None);
    // With an id stored: the default resumes it, the opt-out ignores it.
    sub.store_session("gemini", "s-1".to_string());
    assert_eq!(sub.resume_id("gemini", true).as_deref(), Some("s-1"));
    assert_eq!(sub.resume_id("gemini", false), None);
    // The mapping is per agent: another agent's id is not leaked.
    sub.store_session("opencode", "s-2".to_string());
    assert_eq!(sub.resume_id("opencode", true).as_deref(), Some("s-2"));
    assert_eq!(sub.resume_id("gemini", true).as_deref(), Some("s-1"));
}

/// Which session-lifecycle request the fixture received, in order.
type RequestLog = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

/// Spawn an ACP fixture harness for the resume tests: it advertises the
/// given agent capabilities, logs every session-lifecycle request it
/// receives (order preserved), and ends the prompt turn immediately.
/// Returns the CLIENT side of the duplex channel (to hand to
/// [`drive_turn`]) plus the agent task handle (abort it when done).
fn spawn_resume_fixture(
    capabilities: agent_client_protocol::schema::v1::AgentCapabilities,
    log: RequestLog,
) -> (agent_client_protocol::Channel, tokio::task::JoinHandle<()>) {
    spawn_resume_fixture_with_mcp(capabilities, log, Vec::new())
}

fn spawn_resume_fixture_with_mcp(
    capabilities: agent_client_protocol::schema::v1::AgentCapabilities,
    log: RequestLog,
    expected_servers: Vec<super::acp::McpServer>,
) -> (agent_client_protocol::Channel, tokio::task::JoinHandle<()>) {
    use agent_client_protocol::schema::v1::{
        InitializeRequest, InitializeResponse, LoadSessionRequest, LoadSessionResponse,
        NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, ResumeSessionRequest,
        ResumeSessionResponse, SessionId,
    };
    use agent_client_protocol::{Agent as AgentRole, Responder};

    let (client_side, agent_side) = agent_client_protocol::Channel::duplex();
    let new_log = log.clone();
    let resume_log = log.clone();
    let load_log = log.clone();
    let new_servers = expected_servers.clone();
    let resume_servers = expected_servers.clone();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("resume-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    // The handler closure may fire more than once: clone
                    // the capabilities instead of moving them out.
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(capabilities.clone()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    assert_eq!(request.mcp_servers, new_servers);
                    new_log.lock().unwrap().push("new".to_string());
                    responder.respond(NewSessionResponse::new(SessionId::new("fresh-1")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: ResumeSessionRequest,
                            responder: Responder<ResumeSessionResponse>,
                            _cx| {
                    assert_eq!(request.mcp_servers, resume_servers);
                    resume_log
                        .lock()
                        .unwrap()
                        .push(format!("resume:{}", request.session_id.0));
                    responder.respond(ResumeSessionResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: LoadSessionRequest,
                            responder: Responder<LoadSessionResponse>,
                            _cx| {
                    assert_eq!(request.mcp_servers, expected_servers);
                    load_log
                        .lock()
                        .unwrap()
                        .push(format!("load:{}", request.session_id.0));
                    responder.respond(LoadSessionResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });
    (client_side, agent_task)
}

#[tokio::test(flavor = "current_thread")]
async fn manager_mcp_registration_survives_open_load_and_resume() {
    use super::acp::{McpServer, McpServerStdio, open_session_with_transport_and_mcp};
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, SessionCapabilities, SessionResumeCapabilities,
    };
    let cwd = std::env::temp_dir();
    let servers = vec![McpServer::Stdio(
        McpServerStdio::new("coordination", std::env::current_exe().unwrap())
            .args(vec!["stdio-fixture".into()]),
    )];
    for (caps, resume, expected) in [
        (AgentCapabilities::new(), None, "new"),
        (
            AgentCapabilities::new().load_session(true),
            Some("saved"),
            "load:saved",
        ),
        (
            AgentCapabilities::new().session_capabilities(
                SessionCapabilities::new().resume(SessionResumeCapabilities::new()),
            ),
            Some("saved"),
            "resume:saved",
        ),
    ] {
        let log = RequestLog::default();
        let (transport, fixture) =
            spawn_resume_fixture_with_mcp(caps, log.clone(), servers.clone());
        let live = open_session_with_transport_and_mcp(
            transport,
            "gemini",
            resume.map(str::to_owned),
            cwd.clone(),
            servers.clone(),
        );
        let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let outcome = live
            .run_turn(
                "probe".into(),
                Vec::new(),
                &[],
                None,
                None,
                Arc::new(std::sync::atomic::AtomicBool::new(false)),
                events,
            )
            .await;
        assert!(!outcome.failed, "{outcome:?}");
        assert_eq!(log.lock().unwrap().as_slice(), [expected]);
        live.shutdown();
        fixture.await.unwrap();
    }
}

/// Drive one `run_session` turn against a fixture channel, returning
/// `(stop_reason, session_id)`.
async fn drive_turn(
    client_side: agent_client_protocol::Channel,
    input: &str,
    resume: Option<String>,
) -> (String, String) {
    let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));
    let (turn, _, _) = tokio::join!(
        run_session(
            client_side,
            input.to_string(),
            resume,
            std::env::temp_dir(),
            &[],
            None,
            None,
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        std::future::ready(()),
        std::future::ready(()),
    );
    turn.unwrap()
}

#[tokio::test(flavor = "current_thread")]
async fn run_session_resumes_the_stored_session_when_advertised() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, SessionCapabilities, SessionResumeCapabilities,
    };
    let resume_caps = || {
        AgentCapabilities::new().session_capabilities(
            SessionCapabilities::new().resume(SessionResumeCapabilities::new()),
        )
    };

    let log: RequestLog = Arc::default();
    // First turn: no stored session → plain `session/new`, and the id the
    // harness handed out is returned to the caller for storage.
    let (client_side, agent_task) = spawn_resume_fixture(resume_caps(), log.clone());
    let (reason, session_id) = drive_turn(client_side, "first", None).await;
    agent_task.abort();
    assert_eq!(reason, "end_turn");
    assert_eq!(session_id, "fresh-1");
    assert_eq!(log.lock().unwrap().as_slice(), ["new"]);

    // Second turn (fresh fixture, shared log): the stored id + an
    // advertised resume capability → `session/resume` carrying that id;
    // the resumed session id is what the next call would store again.
    let (client_side, agent_task) = spawn_resume_fixture(resume_caps(), log.clone());
    let (reason, session_id) = drive_turn(client_side, "second", Some(session_id)).await;
    agent_task.abort();
    assert_eq!(reason, "end_turn");
    assert_eq!(session_id, "fresh-1");
    assert_eq!(log.lock().unwrap().as_slice(), ["new", "resume:fresh-1"]);
}

#[tokio::test(flavor = "current_thread")]
async fn fresh_session_opt_out_opens_a_new_session_even_when_resume_works() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, SessionCapabilities, SessionResumeCapabilities,
    };

    // The dispatch layer maps `continue_session: false` to `resume: None`
    // at this boundary: even with resume support and a stored id, a fresh
    // session must be opened.
    let log: RequestLog = Arc::default();
    let (client_side, agent_task) = spawn_resume_fixture(
        AgentCapabilities::new().session_capabilities(
            SessionCapabilities::new().resume(SessionResumeCapabilities::new()),
        ),
        log.clone(),
    );
    let (reason, session_id) = drive_turn(client_side, "fresh please", None).await;
    agent_task.abort();
    assert_eq!(reason, "end_turn");
    assert_eq!(session_id, "fresh-1");
    assert_eq!(log.lock().unwrap().as_slice(), ["new"]);
}

#[tokio::test(flavor = "current_thread")]
async fn resume_without_advertised_capability_falls_back_to_new() {
    use agent_client_protocol::schema::v1::AgentCapabilities;

    // A stored id handed to a harness WITHOUT resume support must not
    // abort the turn: it silently falls back to `session/new`.
    let log: RequestLog = Arc::default();
    let (client_side, agent_task) = spawn_resume_fixture(AgentCapabilities::new(), log.clone());
    let (reason, session_id) =
        drive_turn(client_side, "no resume", Some("stored-9".to_string())).await;
    agent_task.abort();
    assert_eq!(reason, "end_turn");
    assert_eq!(session_id, "fresh-1");
    assert_eq!(log.lock().unwrap().as_slice(), ["new"]);
}

#[tokio::test(flavor = "current_thread")]
async fn failed_resume_falls_back_to_a_fresh_session() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeRequest, InitializeResponse, NewSessionRequest,
        NewSessionResponse, PromptRequest, PromptResponse, ResumeSessionRequest,
        ResumeSessionResponse, SessionCapabilities, SessionId, SessionResumeCapabilities,
    };
    use agent_client_protocol::{Agent as AgentRole, Responder};

    // A fixture whose `session/resume` handler ERRORS (e.g. the harness
    // restarted and lost the session): the turn must still succeed via
    // `session/new`.
    let log: RequestLog = Arc::default();
    let (client_side, agent_side) = agent_client_protocol::Channel::duplex();
    let resume_log = log.clone();
    let new_log = log.clone();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("resume-error-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version).agent_capabilities(
                            AgentCapabilities::new().session_capabilities(
                                SessionCapabilities::new().resume(SessionResumeCapabilities::new()),
                            ),
                        ),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: ResumeSessionRequest,
                            responder: Responder<ResumeSessionResponse>,
                            _cx| {
                    resume_log.lock().unwrap().push("resume-error".to_string());
                    let _ = responder.respond_with_internal_error("session gone");
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    new_log.lock().unwrap().push("new".to_string());
                    responder.respond(NewSessionResponse::new(SessionId::new("fresh-1")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let (reason, session_id) = drive_turn(client_side, "retry", Some("stored-9".to_string())).await;
    agent_task.abort();
    assert_eq!(reason, "end_turn");
    assert_eq!(session_id, "fresh-1");
    assert_eq!(log.lock().unwrap().as_slice(), ["resume-error", "new"]);
}

/// 4.4 on a RESUMED session: the `session/resume` response may carry
/// `config_options` whose `model` default differs from the preferred
/// model - the same set-before-prompt contract as `session/new` must
/// apply (the kilo paid-tier default would fail the prompt otherwise).
#[tokio::test(flavor = "current_thread")]
async fn resumed_session_selects_the_preferred_session_model() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, ContentBlock, ContentChunk, InitializeRequest, InitializeResponse,
        PromptRequest, PromptResponse, ResumeSessionRequest, ResumeSessionResponse,
        SessionCapabilities, SessionConfigId, SessionConfigOption, SessionConfigOptionValue,
        SessionConfigSelectOption, SessionConfigValueId, SessionNotification,
        SessionResumeCapabilities, SessionUpdate, SetSessionConfigOptionRequest,
        SetSessionConfigOptionResponse, TextContent,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};

    const PREFERRED: &str = "kilo/nvidia/nemotron-3-ultra-550b-a55b:free";

    let log: RequestLog = Arc::default();
    let (client_side, agent_side) = Channel::duplex();
    let resume_log = log.clone();
    let set_log = log.clone();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("resume-model-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version).agent_capabilities(
                            AgentCapabilities::new().session_capabilities(
                                SessionCapabilities::new().resume(SessionResumeCapabilities::new()),
                            ),
                        ),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: ResumeSessionRequest,
                            responder: Responder<ResumeSessionResponse>,
                            _cx| {
                    resume_log
                        .lock()
                        .unwrap()
                        .push(format!("resume:{}", request.session_id.0));
                    responder.respond(ResumeSessionResponse::new().config_options(vec![
                        SessionConfigOption::select(
                            SessionConfigId::new("model"),
                            "Model",
                            // Default differs from PREFERRED: must be switched.
                            SessionConfigValueId::new("kilo/google/gemini-3-pro-image"),
                            vec![SessionConfigSelectOption::new(
                                SessionConfigValueId::new(PREFERRED),
                                "Nemotron free",
                            )],
                        ),
                    ]))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            _cx| {
                    // Client-side proof the request was actually SENT: the
                    // assertions below only run when the client issues the
                    // switch, so this log entry makes the test falsifiable
                    // if model selection were skipped for resumed sessions.
                    set_log
                        .lock()
                        .unwrap()
                        .push(format!("set-config:{}", request.config_id.0));
                    // The switch must carry the preferred model value.
                    assert_eq!(request.config_id.0.as_ref(), "model");
                    match &request.value {
                        SessionConfigOptionValue::ValueId { value } => {
                            assert_eq!(value.0.as_ref(), PREFERRED);
                        }
                        other => panic!("unexpected config value: {other:?}"),
                    }
                    responder.respond(SetSessionConfigOptionResponse::new(vec![
                        SessionConfigOption::select(
                            SessionConfigId::new("model"),
                            "Model",
                            SessionConfigValueId::new(PREFERRED),
                            vec![SessionConfigSelectOption::new(
                                SessionConfigValueId::new(PREFERRED),
                                "Nemotron free",
                            )],
                        ),
                    ]))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    let _ = _cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("model-resumed-ok"),
                        ))),
                    ));
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));
    // Bound to a local: the join!'s future borrows the picks, so they
    // cannot be an inline temporary (E0716).
    let preferred_picks = [("model".to_string(), PREFERRED.to_string())];
    let (turn, _, (badge, modes, streamed)) = tokio::join!(
        run_session(
            client_side,
            "check resumed model".to_string(),
            Some("stored-9".to_string()),
            std::env::temp_dir(),
            &preferred_picks,
            None,
            None,
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        agent_task,
        async {
            (
                chunk_rx.recv().await,
                chunk_rx.recv().await,
                chunk_rx.recv().await,
            )
        },
    );

    let (stop_reason, session_id) = turn.unwrap();
    assert_eq!(stop_reason, "end_turn");
    // The RESUMED id (the requested one) is preserved - not a fresh id.
    assert_eq!(session_id, "stored-9");
    assert_eq!(
        log.lock().unwrap().as_slice(),
        // The set-config entry proves model selection ran on the RESUMED
        // session: skipping `apply_session_picks` for resumes would leave
        // the log at just ["resume:stored-9"] and fail this assertion.
        ["resume:stored-9", "set-config:model"],
        "the turn must resume AND switch the model before prompting"
    );
    assert_eq!(accumulated.lock().unwrap().output(), "model-resumed-ok");
    // The badge leads on a resumed session too, with the SELECTED model.
    assert!(matches!(
        badge.unwrap(),
        SubagentEvent::SessionModel {
            model: Some(model),
            model_label: Some(label),
            provider: None,
            provider_label: None,
            reasoning: None
        } if model == PREFERRED && label == "Nemotron free"
    ));
    // The MODE state follows the badge (this fixture advertises none - the
    // empty event confirms the emission contract).
    assert!(matches!(
        modes.unwrap(),
        SubagentEvent::Modes {
            modes: empty,
            current,
        } if empty.is_empty() && current.is_empty()
    ));
    assert!(matches!(
        streamed.unwrap(),
        SubagentEvent::Message { text } if text == "model-resumed-ok"
    ));
}

/// Phase 5.4: a user stop during a running sub-agent turn sends ACP
/// `session/cancel` and the turn ends with the spec-mandated
/// `StopReason::Cancelled` - with the output streamed so far preserved
/// and the (still valid) session id propagated.
///
/// The fixture's prompt handler spawns its answering task via `cx.spawn`
/// (a handler that awaited inline would block the dispatch loop and the
/// `CancelNotification` could never be processed - deadlock). The spawned
/// task streams one message chunk, waits for the cancel notification, and
/// only then answers.
#[tokio::test(flavor = "current_thread")]
async fn run_session_cancels_the_remote_turn_on_the_stop_signal() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, CancelNotification, ContentBlock, ContentChunk, InitializeRequest,
        InitializeResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
        SessionId, SessionNotification, SessionUpdate, StopReason, TextContent,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::{AtomicBool, Ordering};

    const PARTIAL: &str = "partial output so far";

    let (client_side, agent_side) = Channel::duplex();
    // Shared between the prompt task and the cancel-notification handler.
    let cancel_received = Arc::new(tokio::sync::Notify::new());
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let notify = cancel_received.clone();
    let flag = cancel_flag.clone();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("cancel-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(NewSessionResponse::new(SessionId::new("cancel-fixture")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                async move |_notification: CancelNotification, _cx| {
                    flag.store(true, Ordering::Relaxed);
                    // `notify_one` (not `notify_waiters`): it stores a permit
                    // when no waiter is registered yet, so a cancel that
                    // arrives before the spawned responder task's first poll
                    // cannot be lost (which would hang the test instead of
                    // failing it).
                    notify.notify_one();
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    // Stream one chunk immediately, then park the answer on
                    // the cancel signal: the client must see the partial
                    // output BEFORE the stop, mirroring a real long turn.
                    let _ = cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new(PARTIAL),
                        ))),
                    ));
                    let notify = cancel_received.clone();
                    cx.spawn(async move {
                        notify.notified().await;
                        responder.respond(PromptResponse::new(StopReason::Cancelled))
                    })?;
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));

    // Simulate the user hitting ESC as soon as the first chunk arrives.
    let stop_signal = Arc::new(AtomicBool::new(false));
    let stop_driver = {
        let stop_signal = stop_signal.clone();
        async move {
            if chunk_rx.recv().await.is_some() {
                stop_signal.store(true, Ordering::Relaxed);
            }
        }
    };

    let (turn, _, _) = tokio::join!(
        run_session(
            client_side,
            "long running task".to_string(),
            None,
            std::env::temp_dir(),
            &[],
            None,
            None,
            accumulated.clone(),
            stop_signal.clone(),
            chunk_tx,
        ),
        agent_task,
        stop_driver,
    );

    let (stop_reason, session_id) = turn.unwrap();
    assert_eq!(stop_reason, "cancelled");
    // Partial output streamed before the stop survives.
    assert_eq!(accumulated.lock().unwrap().output(), PARTIAL);
    // The turn ended protocol-clean, so the session id IS propagated.
    assert_eq!(session_id, "cancel-fixture");
    // The fixture actually received the ACP cancel notification.
    assert!(cancel_flag.load(Ordering::Relaxed));
}

/// CAPTURE (`#[ignore]`d): run a REAL opencode turn through
/// [`acp::call`] and dump every typed event with its millisecond timestamp
/// to the TUI's regression testdata
/// (`src/tui/routes/session/right_panel/testdata/
/// subagent_stream_capture2.json`), which the TUI replay tests embed via
/// `include_str!`. This variant drives a MULTI-TOOL turn with narration
/// between calls (the user-reported overlap scenario).
///
/// Run with: `cargo test -p morpheus-agents
/// capture_real_opencode_stream_multi_tool -- --ignored --nocapture`, then
/// commit the refreshed JSON together with any code change that needs it.
#[tokio::test(flavor = "current_thread")]
#[ignore = "live harness capture: needs an installed, authenticated opencode"]
async fn capture_real_opencode_stream_multi_tool() {
    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let start = std::time::Instant::now();
    let handle = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("capture runtime");
        rt.block_on(crate::acp::call(
            "opencode",
            "In three separate steps, each with its own tool call and a \
             one-sentence narration BEFORE and AFTER every call: (1) read \
             crates/morpheus-agents/src/closure.rs and report its first \
             line; (2) grep the workspace for 'TurnClosure' and report how \
             many files mention it; (3) list the files in \
             crates/morpheus-agents/src/ and count them. Think step by \
             step; narrate between the steps.",
            None,
            // No user picks or mode binding: the registry defaults apply.
            &[],
            None,
            None,
            std::path::PathBuf::from("/home/inky/morpheus"),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ))
    });
    let mut captured: Vec<serde_json::Value> = Vec::new();
    while let Some(event) = chunk_rx.recv().await {
        let shape = match &event {
            SubagentEvent::UserMessage { text } => serde_json::json!({
                "kind": "UserMessage", "text": text,
            }),
            SubagentEvent::UserImage { .. } => continue,
            SubagentEvent::AgentMessage { text } => serde_json::json!({
                "kind": "AgentMessage", "text": text,
            }),
            SubagentEvent::Message { text } => serde_json::json!({
                "kind": "Message", "text": text,
            }),
            SubagentEvent::Thought { text } => serde_json::json!({
                "kind": "Thought", "text": text,
            }),
            SubagentEvent::ToolCall {
                id,
                title,
                kind,
                status,
                raw_input,
                tool,
                ..
            } => serde_json::json!({
                "kind": "ToolCall", "id": id, "title": title,
                "tool_kind": format!("{kind:?}"), "status": format!("{status:?}"),
                "raw_input": raw_input, "tool": tool,
            }),
            SubagentEvent::ToolCallUpdate {
                id,
                status,
                title,
                raw_output,
                content,
                ..
            } => serde_json::json!({
                "kind": "ToolCallUpdate", "id": id, "status": status.map(|s| format!("{s:?}")),
                "title": title, "raw_output": raw_output, "content": content,
            }),
            SubagentEvent::Plan { entries } => serde_json::json!({
                "kind": "Plan",
                "entries": entries.iter().map(|e| serde_json::json!({
                    "content": e.content,
                    "status": format!("{:?}", e.status),
                    "priority": format!("{:?}", e.priority),
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::Usage {
                context_window,
                tokens_in_context,
            } => serde_json::json!({
                "kind": "Usage", "context_window": context_window,
                "tokens_in_context": tokens_in_context,
            }),
            SubagentEvent::Mode { id } => serde_json::json!({
                "kind": "Mode", "id": id,
            }),
            SubagentEvent::SessionInfo { title } => serde_json::json!({
                "kind": "SessionInfo", "title": title,
            }),
            SubagentEvent::SessionModel {
                model,
                model_label,
                provider,
                provider_label,
                reasoning,
            } => serde_json::json!({
                "kind": "SessionModel", "model": model,
                "model_label": model_label, "provider": provider,
                "provider_label": provider_label, "reasoning": reasoning,
            }),
            SubagentEvent::Commands { commands } => serde_json::json!({
                "kind": "Commands",
                "commands": commands.iter().map(|c| serde_json::json!({
                    "name": c.name, "description": c.description,
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::ConfigOptions { options } => serde_json::json!({
                "kind": "ConfigOptions",
                "options": options.iter().map(|o| serde_json::json!({
                    "id": o.id, "name": o.name, "current": o.current,
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::Modes { modes, current } => serde_json::json!({
                "kind": "Modes", "current": current,
                "modes": modes.iter().map(|m| serde_json::json!({
                    "id": m.id, "name": m.name,
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::PermissionRequest {
                call_id,
                title,
                kind,
                raw_input,
                options,
            } => serde_json::json!({
                "kind": "PermissionRequest", "call_id": call_id,
                "title": title, "tool_kind": format!("{kind:?}"),
                "raw_input": raw_input,
                "options": options.iter().map(|o| serde_json::json!({
                    "id": o.id, "name": o.name, "kind": o.kind,
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::NativeQuestion { questions, .. } => serde_json::json!({
                "kind": "NativeQuestion",
                "questions": questions.iter().map(|q| serde_json::json!({
                    "header": q.header, "question": q.question,
                    "options": q.options.iter().map(|o| o.label.clone()).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            }),
            // No catch-all: a new SubagentEvent variant must be added here
            // explicitly so captures never silently drop it.
        };
        captured.push(serde_json::json!({
            "ms": start.elapsed().as_millis() as u64,
            "event": shape,
        }));
    }
    let (result,) = tokio::join!(handle);
    let Ok((report, stop_reason, session_id)) = result.expect("capture join failed") else {
        panic!("capture call failed");
    };
    eprintln!(
        "CAPTURE done: {} events, stop_reason={stop_reason}, session_id={session_id:?}",
        captured.len()
    );
    eprintln!(
        "CAPTURE report tail: {}",
        &report[report.len().saturating_sub(200)..]
    );
    let out = serde_json::json!({ "events": captured, "report": report });
    let manifest = env!("CARGO_MANIFEST_DIR");
    let out_path = format!(
        "{manifest}/../../src/tui/routes/session/right_panel/testdata/subagent_stream_capture2.json"
    );
    std::fs::write(
        &out_path,
        serde_json::to_string_pretty(&out).expect("serialize capture"),
    )
    .unwrap_or_else(|e| panic!("write capture to {out_path}: {e}"));
}
/// CAPTURE (`#[ignore]`d): run a REAL opencode turn through
/// [`acp::call`] and dump every typed event with its millisecond timestamp
/// to the TUI's regression testdata
/// (`src/tui/routes/session/right_panel/testdata/
/// subagent_stream_capture.json`), which the TUI replay tests embed via
/// `include_str!`. Requires the opencode harness to be installed and
/// authenticated.
///
/// Run with: `cargo test -p morpheus-agents
/// capture_real_opencode_stream -- --ignored --nocapture`, then commit the
/// refreshed JSON together with any code change that needs it.
#[tokio::test(flavor = "current_thread")]
#[ignore = "live harness capture: needs an installed, authenticated opencode"]
async fn capture_real_opencode_stream() {
    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let start = std::time::Instant::now();
    let handle = tokio::task::spawn_blocking(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("capture runtime");
        rt.block_on(crate::acp::call(
            "opencode",
            "Read the file crates/morpheus-agents/src/events.rs and, \
             in one short sentence each: (1) say what module it defines, \
             (2) list the first three event variants you saw, \
             (3) state how many lines the file has. Think step by step \
             before answering, then answer.",
            None,
            // No user picks or mode binding: the registry defaults apply.
            &[],
            None,
            None,
            std::path::PathBuf::from("/home/inky/morpheus"),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ))
    });
    let mut captured: Vec<serde_json::Value> = Vec::new();
    while let Some(event) = chunk_rx.recv().await {
        let shape = match &event {
            SubagentEvent::UserMessage { text } => serde_json::json!({
                "kind": "UserMessage", "text": text,
            }),
            SubagentEvent::UserImage { .. } => continue,
            SubagentEvent::AgentMessage { text } => serde_json::json!({
                "kind": "AgentMessage", "text": text,
            }),
            SubagentEvent::Message { text } => serde_json::json!({
                "kind": "Message", "text": text,
            }),
            SubagentEvent::Thought { text } => serde_json::json!({
                "kind": "Thought", "text": text,
            }),
            SubagentEvent::ToolCall {
                id,
                title,
                kind,
                status,
                raw_input,
                tool,
                ..
            } => serde_json::json!({
                "kind": "ToolCall", "id": id, "title": title,
                "tool_kind": format!("{kind:?}"), "status": format!("{status:?}"),
                "raw_input": raw_input, "tool": tool,
            }),
            SubagentEvent::ToolCallUpdate {
                id,
                status,
                title,
                raw_output,
                content,
                ..
            } => serde_json::json!({
                "kind": "ToolCallUpdate", "id": id, "status": status.map(|s| format!("{s:?}")),
                "title": title, "raw_output": raw_output, "content": content,
            }),
            SubagentEvent::Plan { entries } => serde_json::json!({
                "kind": "Plan",
                "entries": entries.iter().map(|e| serde_json::json!({
                    "content": e.content,
                    "status": format!("{:?}", e.status),
                    "priority": format!("{:?}", e.priority),
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::Usage {
                context_window,
                tokens_in_context,
            } => serde_json::json!({
                "kind": "Usage", "context_window": context_window,
                "tokens_in_context": tokens_in_context,
            }),
            SubagentEvent::Mode { id } => serde_json::json!({
                "kind": "Mode", "id": id,
            }),
            SubagentEvent::SessionInfo { title } => serde_json::json!({
                "kind": "SessionInfo", "title": title,
            }),
            SubagentEvent::SessionModel {
                model,
                model_label,
                provider,
                provider_label,
                reasoning,
            } => serde_json::json!({
                "kind": "SessionModel", "model": model,
                "model_label": model_label, "provider": provider,
                "provider_label": provider_label, "reasoning": reasoning,
            }),
            SubagentEvent::Commands { commands } => serde_json::json!({
                "kind": "Commands",
                "commands": commands.iter().map(|c| serde_json::json!({
                    "name": c.name, "description": c.description,
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::ConfigOptions { options } => serde_json::json!({
                "kind": "ConfigOptions",
                "options": options.iter().map(|o| serde_json::json!({
                    "id": o.id, "name": o.name, "current": o.current,
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::Modes { modes, current } => serde_json::json!({
                "kind": "Modes", "current": current,
                "modes": modes.iter().map(|m| serde_json::json!({
                    "id": m.id, "name": m.name,
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::PermissionRequest {
                call_id,
                title,
                kind,
                raw_input,
                options,
            } => serde_json::json!({
                "kind": "PermissionRequest", "call_id": call_id,
                "title": title, "tool_kind": format!("{kind:?}"),
                "raw_input": raw_input,
                "options": options.iter().map(|o| serde_json::json!({
                    "id": o.id, "name": o.name, "kind": o.kind,
                })).collect::<Vec<_>>(),
            }),
            SubagentEvent::NativeQuestion { questions, .. } => serde_json::json!({
                "kind": "NativeQuestion",
                "questions": questions.iter().map(|q| serde_json::json!({
                    "header": q.header, "question": q.question,
                    "options": q.options.iter().map(|o| o.label.clone()).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            }),
            // No catch-all: a new SubagentEvent variant must be added here
            // explicitly so captures never silently drop it.
        };
        captured.push(serde_json::json!({
            "ms": start.elapsed().as_millis() as u64,
            "event": shape,
        }));
    }
    let (result,) = tokio::join!(handle);
    let Ok((report, stop_reason, session_id)) = result.expect("capture join failed") else {
        panic!("capture call failed");
    };
    eprintln!(
        "CAPTURE done: {} events, stop_reason={stop_reason}, session_id={session_id:?}",
        captured.len()
    );
    eprintln!(
        "CAPTURE report tail: {}",
        &report[report.len().saturating_sub(200)..]
    );
    let out = serde_json::json!({ "events": captured, "report": report });
    let manifest = env!("CARGO_MANIFEST_DIR");
    let out_path = format!(
        "{manifest}/../../src/tui/routes/session/right_panel/testdata/subagent_stream_capture.json"
    );
    std::fs::write(
        &out_path,
        serde_json::to_string_pretty(&out).expect("serialize capture"),
    )
    .unwrap_or_else(|e| panic!("write capture to {out_path}: {e}"));
}

/// `session_model_info` reads the badge triple from the session config
/// options: the effective model id (+ human label), the provider (+
/// label, when advertised) and the thought level (only when a real
/// choice).
#[test]
fn session_model_info_reads_model_provider_and_thought_level() {
    use agent_client_protocol::schema::v1::{
        SessionConfigId, SessionConfigOption, SessionConfigOptionCategory,
        SessionConfigSelectOption, SessionConfigValueId,
    };

    let options = vec![
        SessionConfigOption::select(
            SessionConfigId::new("model"),
            "Model",
            SessionConfigValueId::new("kilo/google/gemini-3-pro-image"),
            vec![
                SessionConfigSelectOption::new(
                    SessionConfigValueId::new("kilo/google/gemini-3-pro-image"),
                    "Gemini Pro",
                ),
                SessionConfigSelectOption::new(
                    SessionConfigValueId::new("kilo/nvidia/nemotron-3-ultra-550b-a55b:free"),
                    "Nemotron free",
                ),
            ],
        )
        .category(SessionConfigOptionCategory::Model),
        SessionConfigOption::select(
            SessionConfigId::new("provider"),
            "Provider",
            SessionConfigValueId::new("nvidia"),
            vec![
                SessionConfigSelectOption::new(SessionConfigValueId::new("nvidia"), "Nvidia"),
                SessionConfigSelectOption::new(SessionConfigValueId::new("google"), "Google"),
            ],
        ),
        SessionConfigOption::select(
            SessionConfigId::new("reasoning"),
            "Reasoning",
            SessionConfigValueId::new("high"),
            vec![
                SessionConfigSelectOption::new(SessionConfigValueId::new("low"), "Low"),
                SessionConfigSelectOption::new(SessionConfigValueId::new("high"), "High"),
            ],
        )
        .category(SessionConfigOptionCategory::ThoughtLevel),
    ];
    assert!(matches!(
        session_model_info(Some(&options), ""),
        SubagentEvent::SessionModel {
            model: Some(model),
            model_label: Some(label),
            provider: Some(provider),
            provider_label: Some(provider_label),
            reasoning: Some(reasoning),
        } if model == "kilo/google/gemini-3-pro-image"
            && label == "Gemini Pro"
            && provider == "nvidia"
            && provider_label == "Nvidia"
            && reasoning == "High"
    ));
}

/// A selected preferred model wins over the advertised current value, and
/// its label resolves from the offered values.
#[test]
fn session_model_info_prefers_the_selected_model() {
    use agent_client_protocol::schema::v1::{
        SessionConfigId, SessionConfigOption, SessionConfigSelectOption, SessionConfigValueId,
    };

    const PREFERRED: &str = "kilo/nvidia/nemotron-3-ultra-550b-a55b:free";
    let options = vec![SessionConfigOption::select(
        SessionConfigId::new("model"),
        "Model",
        SessionConfigValueId::new("kilo/google/gemini-3-pro-image"),
        vec![SessionConfigSelectOption::new(
            SessionConfigValueId::new(PREFERRED),
            "Nemotron free",
        )],
    )];
    // No category set: the `model` id fallback still finds the option.
    assert!(matches!(
        session_model_info(Some(&options), PREFERRED),
        SubagentEvent::SessionModel {
            model: Some(model),
            model_label: Some(label),
            provider: None,
            provider_label: None,
            reasoning: None,
        } if model == PREFERRED && label == "Nemotron free"
    ));
}

/// A single offered thought value is a fixed marker, not a level: kilo's
/// `thinking` stays empty instead of showing a bogus level.
#[test]
fn session_model_info_hides_a_single_valued_thought_level() {
    use agent_client_protocol::schema::v1::{
        SessionConfigId, SessionConfigOption, SessionConfigOptionCategory,
        SessionConfigSelectOption, SessionConfigValueId,
    };

    let options = vec![
        SessionConfigOption::select(
            SessionConfigId::new("effort"),
            "Effort",
            SessionConfigValueId::new("thinking"),
            vec![SessionConfigSelectOption::new(
                SessionConfigValueId::new("thinking"),
                "Thinking",
            )],
        )
        .category(SessionConfigOptionCategory::ThoughtLevel),
    ];
    assert!(matches!(
        session_model_info(Some(&options), ""),
        SubagentEvent::SessionModel {
            reasoning: None,
            ..
        }
    ));
}

/// No options (or no model/thought among them) leaves every slot empty -
/// the badge shows only the agent name until a report arrives.
#[test]
fn session_model_info_empty_without_advertised_options() {
    assert!(matches!(
        session_model_info(None, ""),
        SubagentEvent::SessionModel {
            model: None,
            model_label: None,
            provider: None,
            provider_label: None,
            reasoning: None,
        }
    ));
    assert!(matches!(
        session_model_info(Some(&[]), ""),
        SubagentEvent::SessionModel { model: None, .. }
    ));
}
// ── Session mode binding (session/set_mode before the prompt) ────────
/// The client's mode binding: the fixture harness advertises TWO session
/// modes in its `session/new` response (`code` current + `plan`), logs the
/// `session/set_mode` request, and the turn must bind the requested mode id
/// before prompting. The pane-chrome `Modes` event carries the advertised
/// list, and a turn with a STALE mode id (the harness no longer advertises
/// it) issues no `session/set_mode` at all - the skip is client-side.
#[tokio::test(flavor = "current_thread")]
async fn run_session_binds_the_requested_mode_before_prompting() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, ContentBlock, ContentChunk, InitializeRequest, InitializeResponse,
        NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, SessionId,
        SessionMode, SessionModeState, SetSessionModeRequest, SetSessionModeResponse, TextContent,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};

    let set_mode_log: RequestLog = Arc::default();
    let set_mode_log_agent = set_mode_log.clone();
    let prompt_log: RequestLog = Arc::default();
    let prompt_log_agent = prompt_log.clone();
    let prompt_log_agent_2 = prompt_log.clone();
    // `code` current, with `code` and `plan` offered.
    let mode_state = || {
        SessionModeState::new(
            agent_client_protocol::schema::v1::SessionModeId::new("code"),
            vec![
                SessionMode::new(
                    agent_client_protocol::schema::v1::SessionModeId::new("code"),
                    "Code",
                ),
                SessionMode::new(
                    agent_client_protocol::schema::v1::SessionModeId::new("plan"),
                    "Plan",
                ),
            ],
        )
    };

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("mode-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(
                        NewSessionResponse::new(SessionId::new("mode-fixture")).modes(mode_state()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: SetSessionModeRequest,
                            responder: Responder<SetSessionModeResponse>,
                            _cx| {
                    set_mode_log_agent
                        .lock()
                        .unwrap()
                        .push(format!("set-mode:{}", request.mode_id.0));
                    responder.respond(SetSessionModeResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    prompt_log_agent
                        .lock()
                        .unwrap()
                        .push(format!("prompt:{}", request.session_id.0));
                    let _ = _cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("mode-ok"),
                        ))),
                    ));
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));
    let collector = |mut chunk_rx: tokio::sync::mpsc::UnboundedReceiver<SubagentEvent>| async move {
        let mut events = Vec::new();
        while let Some(event) = chunk_rx.recv().await {
            events.push(event);
        }
        events
    };

    // Turn 1: the mapped mode id arrives from the TUI's similarity match -
    // it MUST be bound before the prompt (the per-connection contract).
    let (chunk_tx, chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let (turn1, _, events1) = tokio::join!(
        run_session(
            client_side,
            "turn one".to_string(),
            None,
            std::env::temp_dir(),
            &[],
            Some("plan".to_string()),
            None,
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        agent_task,
        collector(chunk_rx),
    );
    let (stop_reason, _) = turn1.unwrap();
    assert_eq!(stop_reason, "end_turn");
    assert_eq!(
        set_mode_log.lock().unwrap().as_slice(),
        ["set-mode:plan"],
        "the mapped mode must be bound through session/set_mode before prompting"
    );
    assert_eq!(
        prompt_log.lock().unwrap().as_slice(),
        ["prompt:mode-fixture"]
    );
    // The pane-chrome Modes event leads the stream with the ADVERTISED list.
    assert!(events1.iter().any(
        |event| matches!(event, SubagentEvent::Modes { modes, current }
            if current == "code"
                && modes.len() == 2
                && modes[0].id == "code"
                && modes[1].id == "plan")
    ));

    // Turn 2: a STALE mapping - the harness no longer advertises `gone`.
    // The skip is client-side: no `session/set_mode` reaches the wire (the
    // log stays at turn 1's single entry) and the turn still completes.
    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("mode-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(
                        NewSessionResponse::new(SessionId::new("mode-fixture")).modes(mode_state()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    prompt_log_agent_2
                        .lock()
                        .unwrap()
                        .push(format!("prompt:{}", request.session_id.0));
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });
    let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let (turn2, _, _) = tokio::join!(
        run_session(
            client_side,
            "turn two".to_string(),
            None,
            std::env::temp_dir(),
            &[],
            Some("gone".to_string()),
            None,
            accumulated,
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        agent_task,
        async {},
    );
    let (stop_reason, _) = turn2.unwrap();
    assert_eq!(stop_reason, "end_turn");
    // No second set-mode entry: the stale id never reached the wire.
    assert_eq!(
        set_mode_log.lock().unwrap().as_slice(),
        ["set-mode:plan"],
        "a stale mode id must be skipped client-side, without a request"
    );
    assert_eq!(prompt_log.lock().unwrap().as_slice().len(), 2);
}

// ── Permission routing (interactive box vs. headless auto-approve) ──
/// The split's Yolo contract, made mode-aware: with a permission channel
/// the `session/request_permission` request surfaces as a
/// `PermissionRequest` event and AWAITS the user's pick - the selected
/// option id goes back verbatim, a channel close / dismiss answers
/// `Cancelled` per the spec. Without a channel the request is
/// auto-approved (AllowAlways preferred over AllowOnce over first-listed).
#[tokio::test(flavor = "current_thread")]
async fn run_session_routes_permissions_by_mode() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeRequest, InitializeResponse, NewSessionRequest,
        NewSessionResponse, PermissionOption, PermissionOptionId, PermissionOptionKind,
        PromptRequest, PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
        RequestPermissionResponse, SessionId, SessionUpdate, ToolCall, ToolCallUpdate,
        ToolCallUpdateFields, ToolKind,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};

    let decision_log: RequestLog = Arc::default();
    let decision_log_agent = decision_log.clone();
    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("perm-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(NewSessionResponse::new(SessionId::new("perm-fixture")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: RequestPermissionRequest,
                            responder: Responder<RequestPermissionResponse>,
                            _cx| {
                    // The client's own handler responds; the fixture only
                    // keeps the dispatch loop alive here (a no-op respond is
                    // never reached - but the handler must exist so the
                    // request routes to the CLIENT, not the fixture).
                    responder.respond(RequestPermissionResponse::new(
                        RequestPermissionOutcome::Cancelled,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    // Announce the tool call, then ask for permission to
                    // run it - the exact shape a real harness produces. The
                    // request SPAWNS (`cx.spawn`): an inline send would
                    // block the dispatch loop (the same contract the cancel
                    // fixture documents), and the outcome is awaited before
                    // the turn ends.
                    let decision_log_agent = decision_log_agent.clone();
                    let _ = cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::ToolCall(
                            ToolCall::new(
                                agent_client_protocol::schema::v1::ToolCallId::new("call-1"),
                                "write the file",
                            )
                            .kind(ToolKind::Edit),
                        ),
                    ));
                    let connection = cx.clone();
                    let _ = cx.spawn(async move {
                        let decision = connection
                            .send_request(RequestPermissionRequest::new(
                                request.session_id.clone(),
                                ToolCallUpdate::new(
                                    agent_client_protocol::schema::v1::ToolCallId::new("call-1"),
                                    ToolCallUpdateFields::new(),
                                ),
                                vec![
                                    PermissionOption::new(
                                        PermissionOptionId::new("opt-allow-always"),
                                        "Allow always",
                                        PermissionOptionKind::AllowAlways,
                                    ),
                                    PermissionOption::new(
                                        PermissionOptionId::new("opt-allow-once"),
                                        "Allow once",
                                        PermissionOptionKind::AllowOnce,
                                    ),
                                    PermissionOption::new(
                                        PermissionOptionId::new("opt-reject"),
                                        "Reject",
                                        PermissionOptionKind::RejectOnce,
                                    ),
                                ],
                            ))
                            .block_task()
                            .await;
                        // Log the OUTCOME: what the client actually picked -
                        // the wire-level proof of the routing.
                        decision_log_agent.lock().unwrap().push(match decision {
                            Ok(response) => match response.outcome {
                                RequestPermissionOutcome::Selected(selected) => {
                                    format!("picked:{}", selected.option_id.0)
                                }
                                RequestPermissionOutcome::Cancelled => {
                                    "picked:cancelled".to_string()
                                }
                                // `#[non_exhaustive]`: a future outcome
                                // carries no name of its own here.
                                _ => "picked:other".to_string(),
                            },
                            Err(e) => format!("failed:{e}"),
                        });
                        let _ = responder.respond(PromptResponse::new(
                            agent_client_protocol::schema::v1::StopReason::EndTurn,
                        ));
                        Ok::<(), agent_client_protocol::Error>(())
                    });
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    // INTERACTIVE: the channel rides the call; the user picks the FIRST
    // option's id. The turn must surface the PermissionRequest event and
    // complete only after the answer.
    let (answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));
    let (turn, _, ()) = tokio::join!(
        run_session(
            client_side,
            "needs permission".to_string(),
            None,
            std::env::temp_dir(),
            &[],
            None,
            Some(answer_rx),
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        agent_task,
        async {
            // Drain until the PermissionRequest lands, then answer with the
            // allow-always option id (what the TUI's box does).
            while let Some(event) = chunk_rx.recv().await {
                if let SubagentEvent::PermissionRequest { options, .. } = &event {
                    let id = options
                        .iter()
                        .find(|o| o.kind == "allow_always")
                        .map(|o| o.id.clone())
                        .expect("the allow-always option must be offered");
                    let _ = answer_tx.send(super::events::PanePermissionAnswer::Selected(id));
                    return;
                }
            }
        },
    );
    let (stop_reason, _) = turn.unwrap();
    assert_eq!(stop_reason, "end_turn");
    // The wire-level proof: the client answered the fixture's request and
    // the fixture saw the picked option id (the allow-always one the
    // drained event's first allow-kind option carries).
    assert!(
        decision_log
            .lock()
            .unwrap()
            .iter()
            .any(|e| e == "picked:opt-allow-always"),
        "the interactive turn must surface the request AND the user's pick must reach the agent (got {:?})",
        decision_log.lock().unwrap()
    );
}

// ── Lazy authentication (auth_required → authenticate → retry) ───────
/// The lazy-auth contract: the client NEVER authenticates proactively.
/// The fixture advertises an agent auth method and rejects the FIRST
/// `session/new` with `auth_required` (-32000); the turn must then send
/// exactly one `authenticate`, retry `session/new`, and complete the
/// prompt - mirroring `devin acp`, where a proactive `authenticate`
/// forces a browser login on every session while a lazy one never does.
#[tokio::test(flavor = "current_thread")]
async fn run_session_authenticates_lazily_only_after_auth_required() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, AuthMethod, AuthMethodAgent, AuthenticateRequest, AuthenticateResponse,
        InitializeResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
        SessionId,
    };
    use agent_client_protocol::{
        Agent as AgentRole, Channel, Error as AcpError, ErrorCode, Responder,
    };
    // Not a `const`: `From<ErrorCode>` is not const-callable.
    let auth_required = i32::from(ErrorCode::AuthRequired);
    let (client_side, agent_side) = Channel::duplex();
    let auth_log: RequestLog = Arc::default();
    let new_log = auth_log.clone();
    let authenticate_log = auth_log.clone();
    let prompt_log = auth_log.clone();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("auth-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new())
                            .auth_methods(vec![AuthMethod::Agent(AuthMethodAgent::new(
                                "fixture-auth",
                                "Log in with fixture",
                            ))]),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    // First `session/new` is rejected with auth_required;
                    // after the client authenticates, the retry succeeds.
                    let first = !new_log.lock().unwrap().iter().any(|e| e.starts_with("new"));
                    new_log
                        .lock()
                        .unwrap()
                        .push(if first { "new-rejected" } else { "new" }.to_string());
                    if first {
                        let _ = responder.respond_with_error(AcpError::new(
                            auth_required,
                            "Please log in to use the fixture",
                        ));
                    } else {
                        let _ = responder
                            .respond(NewSessionResponse::new(SessionId::new("auth-fixture")));
                    }
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: AuthenticateRequest,
                            responder: Responder<AuthenticateResponse>,
                            _cx| {
                    authenticate_log
                        .lock()
                        .unwrap()
                        .push(format!("authenticate:{}", request.method_id.0));
                    responder.respond(AuthenticateResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    prompt_log.lock().unwrap().push("PROMPT".to_string());
                    let _ = _cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(
                            agent_client_protocol::schema::v1::ContentChunk::new(
                                ContentBlock::Text(TextContent::new("authenticated turn")),
                            ),
                        ),
                    ));
                    responder.respond(PromptResponse::new(
                        agent_client_protocol::schema::v1::StopReason::EndTurn,
                    ))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });
    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));
    let (turn, _, (_badge, modes, streamed)) = tokio::join!(
        run_session(
            client_side,
            "lazy auth please".to_string(),
            None,
            std::env::temp_dir(),
            &[],
            None,
            None,
            accumulated.clone(),
            std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            chunk_tx,
        ),
        agent_task,
        async {
            (
                chunk_rx.recv().await,
                chunk_rx.recv().await,
                chunk_rx.recv().await,
            )
        },
    );
    let (stop_reason, session_id) = turn.unwrap();
    assert_eq!(stop_reason, "end_turn");
    assert_eq!(session_id, "auth-fixture");
    assert_eq!(accumulated.lock().unwrap().output(), "authenticated turn");
    // The full lazy-auth dance, in order: rejected new → ONE authenticate →
    // retried new → prompt. The core regression guard: authenticate must
    // NOT precede the first session/new (the proactive-auth bug).
    assert_eq!(
        auth_log.lock().unwrap().as_slice(),
        ["new-rejected", "authenticate:fixture-auth", "new", "PROMPT"],
    );
    // The MODE state follows the badge (this fixture advertises none - the
    // empty event confirms the emission contract).
    assert!(matches!(
        modes.unwrap(),
        SubagentEvent::Modes {
            modes: empty,
            current,
        } if empty.is_empty() && current.is_empty()
    ));
    assert!(matches!(
        streamed.unwrap(),
        SubagentEvent::Message { text } if text == "authenticated turn"
    ));
}

/// A pane's persistent session must open ONCE and reuse the same session for
/// consecutive turns (guarantees N2/N4 of the persistent-session contract).
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_reuses_one_session_across_turns() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeResponse, NewSessionResponse, PromptResponse, SessionId,
        StopReason,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let (client_side, agent_side) = Channel::duplex();
    let new_sessions = Arc::new(AtomicUsize::new(0));
    let counted = new_sessions.clone();
    let agent_task = tokio::spawn(async move {
        AgentRole
            .builder()
            .name("reuse-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    responder.respond(NewSessionResponse::new(SessionId::new("reuse-session")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    let text = request
                        .prompt
                        .iter()
                        .filter_map(|block| match block {
                            ContentBlock::Text(text) => Some(text.text.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    let _ = cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(
                            agent_client_protocol::schema::v1::ContentChunk::new(
                                ContentBlock::Text(TextContent::new(text)),
                            ),
                        ),
                    ));
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await
    });

    let handle =
        super::acp::open_session_with_transport(client_side, "gemini", None, std::env::temp_dir());

    let mut outputs = Vec::new();
    for input in ["first", "second"] {
        let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = handle
            .run_turn(
                input.to_string(),
                Vec::new(),
                &[],
                None,
                None,
                Arc::new(AtomicBool::new(false)),
                chunk_tx,
            )
            .await;
        assert!(!outcome.failed, "{outcome:?}");
        assert_eq!(outcome.stop_reason, "end_turn");
        assert_eq!(outcome.session_id.as_deref(), Some("reuse-session"));
        while chunk_rx.try_recv().is_ok() {}
        outputs.push(outcome.output);
    }

    assert_eq!(outputs, ["first", "second"]);
    assert_eq!(
        new_sessions.load(Ordering::SeqCst),
        1,
        "the second turn must reuse the session, not open a new one"
    );
    handle.shutdown();
    let _ = agent_task.await;
}

/// Persistent session applies config picks and mode only when they change
/// between turns (guarantee N19): the second identical turn must not issue
/// another `session/set_config_option` or `session/set_mode`.
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_applies_picks_and_mode_only_on_change() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, ContentBlock, ContentChunk, InitializeRequest, InitializeResponse,
        NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, SessionConfigId,
        SessionConfigOption, SessionConfigSelectOption, SessionConfigValueId, SessionId,
        SessionMode, SessionModeState, SetSessionConfigOptionRequest, SetSessionModeRequest,
        StopReason, TextContent,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    type Counter = Arc<AtomicUsize>;
    let config_calls: Counter = Arc::new(AtomicUsize::new(0));
    let mode_calls: Counter = Arc::new(AtomicUsize::new(0));
    let config_calls_a = config_calls.clone();
    let mode_calls_a = mode_calls.clone();

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        AgentRole
            .builder()
            .name("picks-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(
                        NewSessionResponse::new(SessionId::new("picks-session"))
                            .config_options(vec![SessionConfigOption::select(
                                SessionConfigId::new("model"),
                                "Model",
                                SessionConfigValueId::new("other-model"),
                                vec![
                                    SessionConfigSelectOption::new(
                                        SessionConfigValueId::new("default-model"),
                                        "Default",
                                    ),
                                    SessionConfigSelectOption::new(
                                        SessionConfigValueId::new("preferred-model"),
                                        "Preferred",
                                    ),
                                ],
                            )])
                            .modes(SessionModeState::new(
                                agent_client_protocol::schema::v1::SessionModeId::new("code"),
                                vec![SessionMode::new(
                                    agent_client_protocol::schema::v1::SessionModeId::new("code"),
                                    "Code",
                                )],
                            )),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: SetSessionConfigOptionRequest,
                            responder: Responder<
                    agent_client_protocol::schema::v1::SetSessionConfigOptionResponse,
                >,
                            _cx| {
                    config_calls_a.fetch_add(1, Ordering::SeqCst);
                    // The set response is AUTHORITATIVE and carries the full
                    // option set with the new current value: both models stay
                    // offered, so the next pick is judged against it (N19).
                    let current = request
                        .value
                        .as_value_id()
                        .map(|id| id.0.to_string())
                        .unwrap_or_default();
                    responder.respond(
                        agent_client_protocol::schema::v1::SetSessionConfigOptionResponse::new(
                            vec![SessionConfigOption::select(
                                SessionConfigId::new("model"),
                                "Model",
                                SessionConfigValueId::new(current),
                                vec![
                                    SessionConfigSelectOption::new(
                                        SessionConfigValueId::new("default-model"),
                                        "Default",
                                    ),
                                    SessionConfigSelectOption::new(
                                        SessionConfigValueId::new("preferred-model"),
                                        "Preferred",
                                    ),
                                ],
                            )],
                        ),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: SetSessionModeRequest,
                            responder: Responder<
                    agent_client_protocol::schema::v1::SetSessionModeResponse,
                >,
                            _cx| {
                    mode_calls_a.fetch_add(1, Ordering::SeqCst);
                    responder
                        .respond(agent_client_protocol::schema::v1::SetSessionModeResponse::new())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    let _ = cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("ok".to_string()),
                        ))),
                    ));
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await
    });

    let handle =
        super::acp::open_session_with_transport(client_side, "gemini", None, std::env::temp_dir());

    let picks = [("model".to_string(), "preferred-model".to_string())];
    for _ in 0..2 {
        let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = handle
            .run_turn(
                "hi".to_string(),
                Vec::new(),
                &picks,
                Some("code"),
                None,
                Arc::new(AtomicBool::new(false)),
                chunk_tx,
            )
            .await;
        assert!(!outcome.failed, "{outcome:?}");
        assert_eq!(outcome.stop_reason, "end_turn");
        while chunk_rx.try_recv().is_ok() {}
    }

    assert_eq!(
        config_calls.load(Ordering::SeqCst),
        1,
        "identical picks must not re-issue set_config_option on the second turn"
    );
    assert_eq!(
        mode_calls.load(Ordering::SeqCst),
        1,
        "identical mode must not re-issue set_mode on the second turn"
    );

    // Changing the picks must trigger a new apply.
    let picks2 = [("model".to_string(), "default-model".to_string())];
    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = handle
        .run_turn(
            "hi2".to_string(),
            Vec::new(),
            &picks2,
            Some("code"),
            None,
            Arc::new(AtomicBool::new(false)),
            chunk_tx,
        )
        .await;
    assert!(!outcome.failed, "{outcome:?}");
    while chunk_rx.try_recv().is_ok() {}
    assert_eq!(
        config_calls.load(Ordering::SeqCst),
        2,
        "changed picks must re-issue set_config_option"
    );

    handle.shutdown();
    let _ = agent_task.await;
}

/// A cancelled persistent turn yields a `cancelled` stop reason, streams the
/// partial output, and leaves the handle alive + reusable (N7/N13).
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_cancel_yields_cancelled_and_reuses_session() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, CancelNotification, ContentBlock, ContentChunk, InitializeRequest,
        InitializeResponse, NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse,
        SessionId, SessionNotification, SessionUpdate, StopReason, TextContent,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    const PARTIAL: &str = "partial output so far";

    let new_sessions = Arc::new(AtomicUsize::new(0));
    let counted = new_sessions.clone();
    let cancel_received = Arc::new(tokio::sync::Notify::new());
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let notify = cancel_received.clone();
    let flag = cancel_flag.clone();
    let notify2 = cancel_received.clone();

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("cancel-persistent")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    counted.fetch_add(1, Ordering::SeqCst);
                    responder.respond(NewSessionResponse::new(SessionId::new(
                        "cancel-persistent-session",
                    )))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_notification(
                async move |_notification: CancelNotification, _cx| {
                    flag.store(true, Ordering::Relaxed);
                    notify.notify_one();
                    Ok(())
                },
                agent_client_protocol::on_receive_notification!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    let _ = cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new(PARTIAL),
                        ))),
                    ));
                    let notify = notify2.clone();
                    cx.spawn(async move {
                        notify.notified().await;
                        responder.respond(PromptResponse::new(StopReason::Cancelled))
                    })?;
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let handle =
        super::acp::open_session_with_transport(client_side, "gemini", None, std::env::temp_dir());

    // First turn: cancelled.
    let stop_signal = Arc::new(AtomicBool::new(false));
    let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let driver = {
        let stop_signal = stop_signal.clone();
        async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            stop_signal.store(true, Ordering::Relaxed);
        }
    };
    let turn_fut = handle.run_turn(
        "long task".to_string(),
        Vec::new(),
        &[],
        None,
        None,
        stop_signal.clone(),
        chunk_tx,
    );
    let (outcome, _) = tokio::join!(turn_fut, driver);
    assert!(!outcome.failed, "{outcome:?}");
    assert_eq!(outcome.stop_reason, "cancelled");
    assert_eq!(outcome.output, PARTIAL);
    assert_eq!(
        outcome.session_id.as_deref(),
        Some("cancel-persistent-session")
    );
    assert!(handle.is_alive(), "handle must survive a cancelled turn");

    handle.shutdown();
    let _ = agent_task.await;
}

/// A protocol-level failure on a turn (prompt rejected) yields a failed
/// `TurnOutcome` with `session_id: None`, breaks the supervisor loop, and
/// drops the handle (N8/N9).
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_protocol_failure_fails_and_drops_handle() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeRequest, InitializeResponse, NewSessionRequest,
        NewSessionResponse, PromptRequest, PromptResponse, SessionId,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::AtomicBool;

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("fail-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(NewSessionResponse::new(SessionId::new("fail-session")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: PromptRequest, responder: Responder<PromptResponse>, _cx| {
                    responder.respond_with_internal_error("boom")
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let handle =
        super::acp::open_session_with_transport(client_side, "gemini", None, std::env::temp_dir());

    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = handle
        .run_turn(
            "hi".to_string(),
            Vec::new(),
            &[],
            None,
            None,
            Arc::new(AtomicBool::new(false)),
            chunk_tx,
        )
        .await;
    assert!(outcome.failed, "{outcome:?}");
    assert_eq!(outcome.stop_reason, "error");
    assert!(outcome.session_id.is_none(), "{outcome:?}");
    while chunk_rx.try_recv().is_ok() {}

    // The supervisor closed the session after the failure.
    // Give it a moment to tear down.
    for _ in 0..50 {
        if !handle.is_alive() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        !handle.is_alive(),
        "handle must be dead after a protocol failure"
    );

    // A turn that arrives after the fatal failure reports the CAUSE that closed
    // the session, not the generic "closed before answering the turn"
    // (G9/G22).
    let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let after = handle
        .run_turn(
            "again".to_string(),
            Vec::new(),
            &[],
            None,
            None,
            Arc::new(AtomicBool::new(false)),
            chunk_tx,
        )
        .await;
    assert!(after.failed, "{after:?}");
    assert!(
        after.output.contains("boom"),
        "the reason that closed the session must survive it, got {:?}",
        after.output
    );

    let _ = agent_task.await;
}

/// Chrome published while no turn is running (session-open window) is cached
/// and replayed on the next turn; ordinary content published outside a turn
/// is dropped (guarantee N5).
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_caches_chrome_and_drops_stray_content() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, AvailableCommand, AvailableCommandsUpdate, ContentBlock, ContentChunk,
        InitializeRequest, InitializeResponse, NewSessionRequest, NewSessionResponse,
        PromptRequest, PromptResponse, SessionId, SessionNotification, SessionUpdate, StopReason,
        TextContent,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::AtomicBool;

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        AgentRole
            .builder()
            .name("chrome-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            cx| {
                    let sid = SessionId::new("chrome-session");
                    // Chrome published during the open window (no live turn):
                    // must be cached and replayed on the next turn.
                    let _ = cx.send_notification(SessionNotification::new(
                        sid.clone(),
                        SessionUpdate::AvailableCommandsUpdate(AvailableCommandsUpdate::new(vec![
                            AvailableCommand::new("do_thing", "does a thing"),
                        ])),
                    ));
                    let _ = cx.send_notification(SessionNotification::new(
                        sid.clone(),
                        SessionUpdate::ConfigOptionUpdate(
                            agent_client_protocol::schema::v1::ConfigOptionUpdate::new(vec![]),
                        ),
                    ));
                    // Stray content published outside a turn must be dropped.
                    let _ = cx.send_notification(SessionNotification::new(
                        sid.clone(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("stray content".to_string()),
                        ))),
                    ));
                    responder.respond(NewSessionResponse::new(sid))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    let _ = cx.send_notification(SessionNotification::new(
                        request.session_id.clone(),
                        SessionUpdate::AgentMessageChunk(ContentChunk::new(ContentBlock::Text(
                            TextContent::new("turn answer".to_string()),
                        ))),
                    ));
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await
    });

    let handle =
        super::acp::open_session_with_transport(client_side, "gemini", None, std::env::temp_dir());

    // First turn: collects chrome replay + turn answer.
    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = handle
        .run_turn(
            "hi".to_string(),
            Vec::new(),
            &[],
            None,
            None,
            Arc::new(AtomicBool::new(false)),
            chunk_tx,
        )
        .await;
    assert!(!outcome.failed, "{outcome:?}");
    let mut events = Vec::new();
    while let Ok(ev) = chunk_rx.try_recv() {
        events.push(ev);
    }
    // Chrome replayed.
    assert!(
        events
            .iter()
            .any(|e| matches!(e, super::events::SubagentEvent::Commands { .. })),
        "commands chrome must be replayed: {events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, super::events::SubagentEvent::ConfigOptions { .. })),
        "config options chrome must be replayed: {events:?}"
    );
    // Stray content dropped.
    assert!(
        !events.iter().any(|e| matches!(e, super::events::SubagentEvent::Message { text } if text == "stray content")),
        "stray content must not leak into the turn: {events:?}"
    );
    // Turn answer present.
    assert!(
        events.iter().any(
            |e| matches!(e, super::events::SubagentEvent::Message { text } if text == "turn answer")
        ),
        "turn answer must arrive: {events:?}"
    );

    // Second turn: chrome already drained, must NOT replay again.
    let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = handle
        .run_turn(
            "hi2".to_string(),
            Vec::new(),
            &[],
            None,
            None,
            Arc::new(AtomicBool::new(false)),
            chunk_tx,
        )
        .await;
    assert!(!outcome.failed, "{outcome:?}");
    let mut events2 = Vec::new();
    while let Ok(ev) = chunk_rx.try_recv() {
        events2.push(ev);
    }
    assert!(
        !events2
            .iter()
            .any(|e| matches!(e, super::events::SubagentEvent::Commands { .. })),
        "chrome must not replay twice: {events2:?}"
    );

    handle.shutdown();
    let _ = agent_task.await;
}

/// `shutdown()` closes the handle; subsequent turns report a closed session
/// and `is_alive()` is false (G14/N15).
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_shutdown_closes_handle() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeRequest, InitializeResponse, NewSessionRequest,
        NewSessionResponse, SessionId,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::AtomicBool;

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("shutdown-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(NewSessionResponse::new(SessionId::new("shutdown-session")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let handle =
        super::acp::open_session_with_transport(client_side, "gemini", None, std::env::temp_dir());
    assert!(handle.is_alive());

    handle.shutdown();
    for _ in 0..50 {
        if !handle.is_alive() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(!handle.is_alive(), "handle must be dead after shutdown");

    let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = handle
        .run_turn(
            "hi".to_string(),
            Vec::new(),
            &[],
            None,
            None,
            Arc::new(AtomicBool::new(false)),
            chunk_tx,
        )
        .await;
    assert!(outcome.failed, "{outcome:?}");
    assert_eq!(outcome.stop_reason, "error");
    assert!(outcome.session_id.is_none());

    let _ = agent_task.await;
}

/// `matches_cwd` is true for the same workspace and false for a different
/// one (N16 rebuild trigger).
#[tokio::test(flavor = "current_thread")]
async fn session_handle_matches_cwd_distinguishes_workspaces() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeRequest, InitializeResponse, NewSessionRequest,
        NewSessionResponse, SessionId,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("cwd-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(NewSessionResponse::new(SessionId::new("cwd-session")))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let handle = super::acp::open_session_with_transport(
        client_side,
        "gemini",
        None,
        dir_a.path().to_path_buf(),
    );
    assert!(handle.matches_cwd(dir_a.path()));
    assert!(!handle.matches_cwd(dir_b.path()));

    handle.shutdown();
    let _ = agent_task.await;
}

/// N6: a permission request that arrives AFTER the turn ended is answered
/// `Cancelled` - never auto-approved. `interactive` is the PANE's mode, so it
/// survives the turn boundary; the auto-approve path (G18) belongs to
/// Yolo/manager panes only, which never install a permission channel.
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_answers_a_late_permission_as_cancelled() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeRequest, InitializeResponse, NewSessionRequest,
        NewSessionResponse, PermissionOption, PermissionOptionKind, PromptRequest, PromptResponse,
        RequestPermissionRequest, SessionId, StopReason, ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::AtomicBool;

    let (client_side, agent_side) = Channel::duplex();
    let after_turn = Arc::new(tokio::sync::Notify::new());
    let notify = after_turn.clone();
    let (answer_tx, mut answer_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("late-permission-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    responder.respond(NewSessionResponse::new(SessionId::new(
                        "late-permission-session",
                    )))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    let session_id = request.session_id.clone();
                    // The turn ends FIRST; the permission request goes out once
                    // the client already reported the turn outcome (so its
                    // routing is definitively closed).
                    let _ = responder.respond(PromptResponse::new(StopReason::EndTurn));
                    let asker = cx.clone();
                    let notify = notify.clone();
                    let answer_tx = answer_tx.clone();
                    cx.spawn(async move {
                        notify.notified().await;
                        let response = asker
                            .send_request(RequestPermissionRequest::new(
                                session_id,
                                ToolCallUpdate::new(
                                    "late-tool-call",
                                    ToolCallUpdateFields::default(),
                                ),
                                vec![PermissionOption::new(
                                    "allow-always",
                                    "Always allow",
                                    PermissionOptionKind::AllowAlways,
                                )],
                            ))
                            .block_task()
                            .await?;
                        let _ = answer_tx.send(format!("{:?}", response.outcome));
                        Ok(())
                    })?;
                    Ok(())
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let handle =
        super::acp::open_session_with_transport(client_side, "gemini", None, std::env::temp_dir());

    // An INTERACTIVE pane: the channel exists and the user simply never used
    // it (no request arrived during the turn).
    let (permission_tx, permission_rx) = tokio::sync::mpsc::unbounded_channel();
    let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = handle
        .run_turn(
            "hi".to_string(),
            Vec::new(),
            &[],
            None,
            Some(permission_rx),
            Arc::new(AtomicBool::new(false)),
            chunk_tx,
        )
        .await;
    assert!(!outcome.failed, "{outcome:?}");
    assert_eq!(outcome.stop_reason, "end_turn");

    after_turn.notify_one();
    let answer = tokio::time::timeout(std::time::Duration::from_secs(5), answer_rx.recv())
        .await
        .expect("the fixture must receive an answer to its late permission")
        .expect("the answer channel");
    assert_eq!(
        answer, "Cancelled",
        "N6: a permission from an already-ended turn must be cancelled, not auto-approved"
    );

    drop(permission_tx);
    handle.shutdown();
    let _ = agent_task.await;
}

/// G9: a failed handshake surfaces the harness's REAL error on the first turn
/// instead of the generic "closed before answering the turn".
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_handshake_failure_reports_the_real_error() {
    use agent_client_protocol::schema::v1::{InitializeRequest, InitializeResponse};
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::AtomicBool;

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("refusing-fixture")
            .on_receive_request(
                async move |_request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond_with_internal_error("fixture refused the handshake")
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let handle =
        super::acp::open_session_with_transport(client_side, "gemini", None, std::env::temp_dir());
    let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = handle
        .run_turn(
            "hi".to_string(),
            Vec::new(),
            &[],
            None,
            None,
            Arc::new(AtomicBool::new(false)),
            chunk_tx,
        )
        .await;

    assert!(outcome.failed, "{outcome:?}");
    assert_eq!(outcome.stop_reason, "error");
    assert_eq!(
        outcome.session_id, None,
        "G9: a failure must not bind a session"
    );
    assert!(
        outcome.output.contains("fixture refused the handshake"),
        "G9: the harness error must reach the pane, got {:?}",
        outcome.output
    );
    assert!(!handle.is_alive(), "a failed handshake closes the session");

    let _ = agent_task.await;
}

/// G22: an unpinnable workspace fails loudly on the first turn with the
/// sandbox's own reason (never a silent home substitution, never the generic
/// closed message).
#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_unpinnable_workspace_reports_the_real_error() {
    use agent_client_protocol::Channel;
    use std::sync::atomic::AtomicBool;

    let missing = std::env::temp_dir().join(format!(
        "morpheus-acp-missing-workspace-{}",
        std::process::id()
    ));
    // `prepare_session_cwd(Strict)` passes a vanished path through on purpose;
    // the pin is what refuses it, inside the supervisor thread.
    assert!(!missing.exists());

    let (client_side, agent_side) = Channel::duplex();
    let handle = super::acp::open_session_with_transport(client_side, "gemini", None, missing);
    let _agent_side = agent_side;
    let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = handle
        .run_turn(
            "hi".to_string(),
            Vec::new(),
            &[],
            None,
            None,
            Arc::new(AtomicBool::new(false)),
            chunk_tx,
        )
        .await;

    assert!(outcome.failed, "{outcome:?}");
    assert_eq!(outcome.session_id, None);
    assert!(
        outcome.output.contains("session workspace") && outcome.output.contains("not accessible"),
        "G22: the sandbox reason must reach the pane, got {:?}",
        outcome.output
    );
    handle.shutdown();
}

/// N19: a live session validates each new pick against the harness's CURRENT
/// config options (the last `session/set_config_option` response), not against
/// the session-open snapshot. A value the harness only starts offering after
/// the first change must still be applied.
#[tokio::test(flavor = "current_thread")]
async fn persistent_session_revalidates_picks_against_the_latest_options() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, ContentBlock, ContentChunk, InitializeRequest, InitializeResponse,
        NewSessionRequest, NewSessionResponse, PromptRequest, PromptResponse, SessionConfigId,
        SessionConfigOption, SessionConfigSelectOption, SessionConfigValueId, SessionId,
        SetSessionConfigOptionRequest, SetSessionConfigOptionResponse, StopReason, TextContent,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::sync::atomic::AtomicBool;

    let applied_values: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let values = applied_values.clone();

    let (client_side, agent_side) = Channel::duplex();
    let agent_task = tokio::spawn(async move {
        let _ = AgentRole
            .builder()
            .name("fresh-options-fixture")
            .on_receive_request(
                async move |request: InitializeRequest,
                            responder: Responder<InitializeResponse>,
                            _cx| {
                    responder.respond(
                        InitializeResponse::new(request.protocol_version)
                            .agent_capabilities(AgentCapabilities::new()),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |_request: NewSessionRequest,
                            responder: Responder<NewSessionResponse>,
                            _cx| {
                    // The session OPENS with two models: the third one
                    // ("second-model") only becomes offered after a change.
                    responder.respond(
                        NewSessionResponse::new(SessionId::new("fresh-options-session"))
                            .config_options(vec![SessionConfigOption::select(
                                SessionConfigId::new("model"),
                                "Model",
                                SessionConfigValueId::new("other-model"),
                                vec![
                                    SessionConfigSelectOption::new(
                                        SessionConfigValueId::new("default-model"),
                                        "Default",
                                    ),
                                    SessionConfigSelectOption::new(
                                        SessionConfigValueId::new("preferred-model"),
                                        "Preferred",
                                    ),
                                ],
                            )]),
                    )
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: SetSessionConfigOptionRequest,
                            responder: Responder<SetSessionConfigOptionResponse>,
                            _cx| {
                    let value = request
                        .value
                        .as_value_id()
                        .map(|id| id.0.to_string())
                        .unwrap_or_default();
                    values.lock().unwrap().push(value.clone());
                    // The response answers with the FULL new option set: the
                    // newly selected value plus one the snapshot never had.
                    responder.respond(SetSessionConfigOptionResponse::new(vec![
                        SessionConfigOption::select(
                            SessionConfigId::new("model"),
                            "Model",
                            SessionConfigValueId::new(value.clone()),
                            vec![
                                SessionConfigSelectOption::new(
                                    SessionConfigValueId::new("second-model"),
                                    "Second",
                                ),
                                SessionConfigSelectOption::new(
                                    SessionConfigValueId::new(value.as_str()),
                                    "Current",
                                ),
                            ],
                        ),
                    ]))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .on_receive_request(
                async move |request: PromptRequest, responder: Responder<PromptResponse>, cx| {
                    let _ = cx.send_notification(
                        agent_client_protocol::schema::v1::SessionNotification::new(
                            request.session_id.clone(),
                            agent_client_protocol::schema::v1::SessionUpdate::AgentMessageChunk(
                                ContentChunk::new(ContentBlock::Text(TextContent::new(
                                    "ok".to_string(),
                                ))),
                            ),
                        ),
                    );
                    responder.respond(PromptResponse::new(StopReason::EndTurn))
                },
                agent_client_protocol::on_receive_request!(),
            )
            .connect_to(agent_side)
            .await;
    });

    let handle =
        super::acp::open_session_with_transport(client_side, "gemini", None, std::env::temp_dir());

    for value in ["preferred-model", "second-model"] {
        let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
        let outcome = handle
            .run_turn(
                "hi".to_string(),
                Vec::new(),
                &[("model".to_string(), value.to_string())],
                None,
                None,
                Arc::new(AtomicBool::new(false)),
                chunk_tx,
            )
            .await;
        assert!(!outcome.failed, "{outcome:?}");
        while chunk_rx.try_recv().is_ok() {}
    }

    assert_eq!(
        applied_values.lock().unwrap().as_slice(),
        ["preferred-model", "second-model"],
        "the second pick must validate against the set response, not the open snapshot"
    );
    handle.shutdown();
    let _ = agent_task.await;
}

/// Concurrent permission calls in an interactive pane must never be mistaken
/// for headless mode or replace the request already awaiting the user.
#[tokio::test(flavor = "current_thread")]
async fn concurrent_interactive_permissions_are_cancelled_in_both_acp_paths() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeResponse, NewSessionResponse, PermissionOption,
        PermissionOptionKind, PromptResponse, RequestPermissionOutcome, RequestPermissionRequest,
        SessionId, StopReason, ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

    for (persistent, stop_before_answer) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let stop = Arc::new(AtomicBool::new(false));
        let driver_stop = stop.clone();
        let (client_side, agent_side) = Channel::duplex();
        let second_ready = Arc::new(tokio::sync::Notify::new());
        let fixture_ready = second_ready.clone();
        let (second_tx, mut second_rx) = tokio::sync::mpsc::unbounded_channel();
        let fixture = tokio::spawn(async move {
            let _ = AgentRole
                .builder()
                .name("concurrent-permissions")
                .on_receive_request(
                    async move |request: InitializeRequest,
                                responder: Responder<InitializeResponse>,
                                _| {
                        responder.respond(
                            InitializeResponse::new(request.protocol_version)
                                .agent_capabilities(AgentCapabilities::new()),
                        )
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_: NewSessionRequest,
                                responder: Responder<NewSessionResponse>,
                                _| {
                        responder.respond(NewSessionResponse::new(SessionId::new(
                            "permission-session",
                        )))
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx| {
                        let connection = cx.clone();
                        let second_ready = fixture_ready.clone();
                        let second_tx = second_tx.clone();
                        cx.spawn(async move {
                            let ask = |id: &'static str| {
                                RequestPermissionRequest::new(
                                    request.session_id.clone(),
                                    ToolCallUpdate::new(id, ToolCallUpdateFields::default()),
                                    vec![PermissionOption::new(
                                        "allow",
                                        "Allow",
                                        PermissionOptionKind::AllowAlways,
                                    )],
                                )
                            };
                            let first = connection.send_request(ask("first")).block_task();
                            let second = async {
                                second_ready.notified().await;
                                let result =
                                    connection.send_request(ask("second")).block_task().await;
                                let outcome =
                                    result.map(|response| format!("{:?}", response.outcome));
                                let _ = second_tx.send(outcome);
                            };
                            let (first, ()) = tokio::join!(first, second);
                            let first = first.unwrap().outcome;
                            if stop_before_answer {
                                assert!(matches!(first, RequestPermissionOutcome::Cancelled));
                            } else {
                                assert!(matches!(first, RequestPermissionOutcome::Selected(_)));
                            }
                            responder.respond(PromptResponse::new(StopReason::EndTurn))?;
                            Ok(())
                        })?;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(agent_side)
                .await;
        });
        let (permission_tx, permission_rx) = tokio::sync::mpsc::unbounded_channel();
        let (chunk_tx, mut chunk_rx) = tokio::sync::mpsc::unbounded_channel();
        let driver = async {
            loop {
                match tokio::time::timeout(Duration::from_secs(10), chunk_rx.recv())
                    .await
                    .unwrap()
                {
                    Some(SubagentEvent::PermissionRequest { call_id, .. }) => {
                        assert_eq!(call_id, "first");
                        break;
                    }
                    Some(_) => {}
                    None => panic!("first permission was not displayed"),
                }
            }
            second_ready.notify_one();
            let outcome = tokio::time::timeout(Duration::from_secs(10), second_rx.recv())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            assert_eq!(
                outcome, "Cancelled",
                "concurrent request must not be auto-approved"
            );
            while let Ok(event) = chunk_rx.try_recv() {
                assert!(
                    !matches!(event, SubagentEvent::PermissionRequest { .. }),
                    "a cancelled concurrent request must not be displayed"
                );
            }
            if stop_before_answer {
                driver_stop.store(true, Ordering::Relaxed);
            }
            let sent = permission_tx.send(super::events::PanePermissionAnswer::Selected(
                "allow".into(),
            ));
            assert!(stop_before_answer || sent.is_ok());
        };
        if persistent {
            let handle = super::acp::open_session_with_transport(
                client_side,
                "gemini",
                None,
                std::env::temp_dir(),
            );
            let (outcome, ()) = tokio::join!(
                handle.run_turn(
                    "hi".into(),
                    Vec::new(),
                    &[],
                    None,
                    Some(permission_rx),
                    stop,
                    chunk_tx
                ),
                driver
            );
            assert!(!outcome.failed, "{outcome:?}");
            handle.shutdown();
        } else {
            let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));
            let (outcome, ()) = tokio::join!(
                run_session(
                    client_side,
                    "hi".into(),
                    None,
                    std::env::temp_dir(),
                    &[],
                    None,
                    Some(permission_rx),
                    accumulated,
                    stop,
                    chunk_tx
                ),
                driver
            );
            assert!(outcome.is_ok());
        }
        tokio::time::timeout(Duration::from_secs(10), fixture)
            .await
            .unwrap()
            .unwrap();
        while let Ok(event) = chunk_rx.try_recv() {
            assert!(
                !matches!(event, SubagentEvent::PermissionRequest { .. }),
                "a cancelled concurrent request must not be displayed"
            );
        }
    }
}

/// Headless auto-approval is allowed only while the originating turn is active.
#[tokio::test(flavor = "current_thread")]
async fn headless_permissions_respect_stop_in_both_acp_paths() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeResponse, NewSessionResponse, PermissionOption,
        PermissionOptionKind, PromptResponse, RequestPermissionRequest, SessionId, StopReason,
        ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

    for (persistent, stopped) in [(false, false), (true, false), (false, true), (true, true)] {
        let (client_side, agent_side) = Channel::duplex();
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel();
        let (result_tx, mut result_rx) = tokio::sync::mpsc::unbounded_channel();
        let gate = Arc::new(tokio::sync::Notify::new());
        let fixture_gate = gate.clone();
        let fixture = tokio::spawn(async move {
            let _ = AgentRole
                .builder()
                .name("headless-permission")
                .on_receive_request(
                    async move |request: InitializeRequest,
                                responder: Responder<InitializeResponse>,
                                _| {
                        responder.respond(
                            InitializeResponse::new(request.protocol_version)
                                .agent_capabilities(AgentCapabilities::new()),
                        )
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_: NewSessionRequest,
                                responder: Responder<NewSessionResponse>,
                                _| {
                        responder
                            .respond(NewSessionResponse::new(SessionId::new("headless-session")))
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx| {
                        let connection = cx.clone();
                        let gate = fixture_gate.clone();
                        let started = started_tx.clone();
                        let result = result_tx.clone();
                        cx.spawn(async move {
                            let _ = started.send(());
                            gate.notified().await;
                            let response = connection
                                .send_request(RequestPermissionRequest::new(
                                    request.session_id,
                                    ToolCallUpdate::new(
                                        "headless",
                                        ToolCallUpdateFields::default(),
                                    ),
                                    vec![PermissionOption::new(
                                        "allow",
                                        "Allow",
                                        PermissionOptionKind::AllowAlways,
                                    )],
                                ))
                                .block_task()
                                .await?;
                            let _ = result.send(format!("{:?}", response.outcome));
                            responder.respond(PromptResponse::new(StopReason::EndTurn))?;
                            Ok(())
                        })?;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(agent_side)
                .await;
        });
        let stop = Arc::new(AtomicBool::new(false));
        let driver_stop = stop.clone();
        let (chunk_tx, _chunks) = tokio::sync::mpsc::unbounded_channel();
        let driver = async {
            tokio::time::timeout(Duration::from_secs(10), started_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if stopped {
                driver_stop.store(true, Ordering::Relaxed);
            }
            gate.notify_one();
            let outcome = tokio::time::timeout(Duration::from_secs(10), result_rx.recv())
                .await
                .unwrap()
                .unwrap();
            if stopped {
                assert_eq!(outcome, "Cancelled");
            } else {
                assert!(outcome.starts_with("Selected"), "{outcome}");
            }
        };
        if persistent {
            let handle = super::acp::open_session_with_transport(
                client_side,
                "gemini",
                None,
                std::env::temp_dir(),
            );
            let (outcome, ()) = tokio::join!(
                handle.run_turn("hi".into(), Vec::new(), &[], None, None, stop, chunk_tx),
                driver
            );
            assert!(!outcome.failed, "{outcome:?}");
            handle.shutdown();
        } else {
            let accumulated = Arc::new(Mutex::new(super::closure::TurnClosure::default()));
            let (outcome, ()) = tokio::join!(
                run_session(
                    client_side,
                    "hi".into(),
                    None,
                    std::env::temp_dir(),
                    &[],
                    None,
                    None,
                    accumulated,
                    stop,
                    chunk_tx
                ),
                driver
            );
            assert!(outcome.is_ok(), "{outcome:?}");
        }
        tokio::time::timeout(Duration::from_secs(10), fixture)
            .await
            .unwrap()
            .unwrap();
    }
}

/// Neither ACP path may authorize a different session or a request sent
/// before the prompt begins, even in headless mode.
#[tokio::test(flavor = "current_thread")]
async fn permissions_require_the_active_prompt_and_session() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeResponse, NewSessionResponse, PermissionOption,
        PermissionOptionKind, PromptResponse, RequestPermissionRequest, SessionId, StopReason,
        ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::{sync::atomic::AtomicBool, time::Duration};

    for persistent in [false, true] {
        let (client_side, agent_side) = Channel::duplex();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let before_prompt = observed.clone();
        let during_prompt = observed.clone();
        let fixture = tokio::spawn(async move {
            let _ = AgentRole
                .builder()
                .name("permission-window")
                .on_receive_request(
                    async move |request: InitializeRequest,
                                responder: Responder<InitializeResponse>,
                                _| {
                        responder.respond(
                            InitializeResponse::new(request.protocol_version)
                                .agent_capabilities(AgentCapabilities::new()),
                        )
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_: NewSessionRequest,
                                responder: Responder<NewSessionResponse>,
                                cx| {
                        let connection = cx.clone();
                        let observed = before_prompt.clone();
                        cx.spawn(async move {
                            let response = connection
                                .send_request(RequestPermissionRequest::new(
                                    SessionId::new("session"),
                                    ToolCallUpdate::new("before", ToolCallUpdateFields::default()),
                                    vec![PermissionOption::new(
                                        "allow",
                                        "Allow",
                                        PermissionOptionKind::AllowAlways,
                                    )],
                                ))
                                .block_task()
                                .await?;
                            observed
                                .lock()
                                .unwrap()
                                .push(format!("{:?}", response.outcome));
                            responder
                                .respond(NewSessionResponse::new(SessionId::new("session")))?;
                            Ok(())
                        })?;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx| {
                        let connection = cx.clone();
                        let observed = during_prompt.clone();
                        cx.spawn(async move {
                            for (session, id) in [
                                (SessionId::new("other"), "wrong"),
                                (request.session_id, "valid"),
                            ] {
                                let response = connection
                                    .send_request(RequestPermissionRequest::new(
                                        session,
                                        ToolCallUpdate::new(id, ToolCallUpdateFields::default()),
                                        vec![PermissionOption::new(
                                            "allow",
                                            "Allow",
                                            PermissionOptionKind::AllowAlways,
                                        )],
                                    ))
                                    .block_task()
                                    .await?;
                                observed
                                    .lock()
                                    .unwrap()
                                    .push(format!("{:?}", response.outcome));
                            }
                            responder.respond(PromptResponse::new(StopReason::EndTurn))?;
                            Ok(())
                        })?;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(agent_side)
                .await;
        });
        let (chunk_tx, _chunk_rx) = tokio::sync::mpsc::unbounded_channel();
        if persistent {
            let handle = super::acp::open_session_with_transport(
                client_side,
                "gemini",
                None,
                std::env::temp_dir(),
            );
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                handle.run_turn(
                    "hi".into(),
                    Vec::new(),
                    &[],
                    None,
                    None,
                    Arc::new(AtomicBool::new(false)),
                    chunk_tx,
                ),
            )
            .await
            .expect("ACP test timed out");
            assert!(!result.failed, "{result:?}");
            handle.shutdown();
        } else {
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                run_session(
                    client_side,
                    "hi".into(),
                    None,
                    std::env::temp_dir(),
                    &[],
                    None,
                    None,
                    Arc::new(Mutex::new(super::closure::TurnClosure::default())),
                    Arc::new(AtomicBool::new(false)),
                    chunk_tx,
                ),
            )
            .await
            .expect("ACP test timed out");
            assert!(result.is_ok(), "{result:?}");
        }
        let outcomes = observed.lock().unwrap();
        assert_eq!(outcomes.len(), 3);
        assert_eq!(outcomes[0], "Cancelled");
        assert_eq!(outcomes[1], "Cancelled");
        assert!(outcomes[2].starts_with("Selected"), "{:?}", outcomes[2]);
        drop(outcomes);
        tokio::time::timeout(Duration::from_secs(10), fixture)
            .await
            .unwrap()
            .unwrap();
    }
}

/// An agent may finish its prompt before the user answers a permission. The
/// permission task must not keep the connection alive or leak into a new turn.
#[tokio::test(flavor = "current_thread")]
async fn permission_wait_ends_when_prompt_finishes() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, InitializeResponse, NewSessionResponse, PermissionOption,
        PermissionOptionKind, PromptResponse, RequestPermissionRequest, SessionId, StopReason,
        ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::{Agent as AgentRole, Channel, Responder};
    use std::{sync::atomic::AtomicBool, time::Duration};

    for persistent in [false, true] {
        let (client_side, agent_side) = Channel::duplex();
        let gate = Arc::new(tokio::sync::Notify::new());
        let fixture_gate = gate.clone();
        let (result_tx, mut result_rx) = tokio::sync::mpsc::unbounded_channel();
        let fixture = tokio::spawn(async move {
            let _ = AgentRole
                .builder()
                .name("permission-prompt-ended")
                .on_receive_request(
                    async move |request: InitializeRequest,
                                responder: Responder<InitializeResponse>,
                                _| {
                        responder.respond(
                            InitializeResponse::new(request.protocol_version)
                                .agent_capabilities(AgentCapabilities::new()),
                        )
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_: NewSessionRequest,
                                responder: Responder<NewSessionResponse>,
                                _| {
                        responder.respond(NewSessionResponse::new(SessionId::new("session")))
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx| {
                        let connection = cx.clone();
                        let gate = fixture_gate.clone();
                        let result = result_tx.clone();
                        cx.spawn(async move {
                            let waiting = connection
                                .send_request(RequestPermissionRequest::new(
                                    request.session_id,
                                    ToolCallUpdate::new("pending", ToolCallUpdateFields::default()),
                                    vec![PermissionOption::new(
                                        "allow",
                                        "Allow",
                                        PermissionOptionKind::AllowOnce,
                                    )],
                                ))
                                .block_task();
                            connection.spawn(async move {
                                let response = waiting
                                    .await
                                    .map(|response| format!("{:?}", response.outcome));
                                let _ = result.send(response);
                                Ok(())
                            })?;
                            gate.notified().await;
                            responder.respond(PromptResponse::new(StopReason::EndTurn))?;
                            Ok(())
                        })?;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(agent_side)
                .await;
        });
        let (answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (chunk_tx, mut chunks) = tokio::sync::mpsc::unbounded_channel();
        let driver = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(event) = chunks.recv().await {
                    if matches!(event, SubagentEvent::PermissionRequest { .. }) {
                        gate.notify_one();
                        return;
                    }
                }
                panic!("permission was not emitted");
            })
            .await
            .expect("permission request timed out");
        };
        if persistent {
            let handle = super::acp::open_session_with_transport(
                client_side,
                "gemini",
                None,
                std::env::temp_dir(),
            );
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(
                    handle.run_turn(
                        "hi".into(),
                        Vec::new(),
                        &[],
                        None,
                        Some(answer_rx),
                        Arc::new(AtomicBool::new(false)),
                        chunk_tx
                    ),
                    driver
                )
            })
            .await
            .expect("turn hung on the unanswered permission");
            assert!(!result.failed, "{result:?}");
            let outcome = tokio::time::timeout(Duration::from_secs(5), result_rx.recv())
                .await
                .expect("permission task remained pending")
                .expect("fixture ended unexpectedly")
                .expect("permission request failed");
            assert_eq!(outcome, "Cancelled");
            handle.shutdown();
        } else {
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(
                    run_session(
                        client_side,
                        "hi".into(),
                        None,
                        std::env::temp_dir(),
                        &[],
                        None,
                        Some(answer_rx),
                        Arc::new(Mutex::new(super::closure::TurnClosure::default())),
                        Arc::new(AtomicBool::new(false)),
                        chunk_tx
                    ),
                    driver
                )
            })
            .await
            .expect("turn hung on the unanswered permission");
            assert!(result.is_ok(), "{result:?}");
            // The one-shot connection may close before the cancellation response
            // reaches the fixture; either cancellation or closure is acceptable.
            if let Some(Ok(outcome)) =
                tokio::time::timeout(Duration::from_secs(5), result_rx.recv())
                    .await
                    .expect("permission task remained pending")
            {
                assert_eq!(outcome, "Cancelled");
            }
        }
        tokio::time::timeout(Duration::from_secs(5), answer_tx.closed())
            .await
            .expect("receiver must not outlive its turn");
        drop(answer_tx);
        tokio::time::timeout(Duration::from_secs(5), fixture)
            .await
            .unwrap()
            .unwrap();
    }
}

/// An auth retry cannot reuse a permission channel while an old question may
/// still receive an uncorrelated response from the UI.
#[tokio::test(flavor = "current_thread")]
async fn auth_required_after_permission_does_not_retry_with_stale_answers() {
    use agent_client_protocol::schema::v1::{
        AgentCapabilities, AuthMethod, AuthMethodAgent, AuthenticateRequest, AuthenticateResponse,
        InitializeResponse, NewSessionResponse, PermissionOption, PermissionOptionKind,
        PromptResponse, RequestPermissionOutcome, RequestPermissionRequest, SessionId, StopReason,
        ToolCallUpdate, ToolCallUpdateFields,
    };
    use agent_client_protocol::{
        Agent as AgentRole, Channel, Error as AcpError, ErrorCode, Responder,
    };
    use std::{
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
        time::Duration,
    };

    for (persistent, published) in [(false, true), (true, true), (false, false), (true, false)] {
        let (client_side, agent_side) = Channel::duplex();
        let gate = Arc::new(tokio::sync::Notify::new());
        let fixture_gate = gate.clone();
        let auth_count = Arc::new(AtomicUsize::new(0));
        let fixture_auth_count = auth_count.clone();
        let prompt_count = Arc::new(AtomicUsize::new(0));
        let fixture_prompt_count = prompt_count.clone();
        let fixture = tokio::spawn(async move {
            let _ = AgentRole
                .builder()
                .name("auth-after-permission")
                .on_receive_request(
                    async move |request: InitializeRequest,
                                responder: Responder<InitializeResponse>,
                                _| {
                        responder.respond(
                            InitializeResponse::new(request.protocol_version)
                                .agent_capabilities(AgentCapabilities::new())
                                .auth_methods(vec![AuthMethod::Agent(AuthMethodAgent::new(
                                    "auth", "Sign in",
                                ))]),
                        )
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_: NewSessionRequest,
                                responder: Responder<NewSessionResponse>,
                                _| {
                        responder.respond(NewSessionResponse::new(SessionId::new("session")))
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |_: AuthenticateRequest,
                                responder: Responder<AuthenticateResponse>,
                                _| {
                        fixture_auth_count.fetch_add(1, Ordering::Relaxed);
                        responder.respond(AuthenticateResponse::new())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .on_receive_request(
                    async move |request: PromptRequest,
                                responder: Responder<PromptResponse>,
                                cx| {
                        let attempt = fixture_prompt_count.fetch_add(1, Ordering::Relaxed);
                        if !published && attempt == 0 {
                            return responder.respond_with_error(AcpError::new(
                                i32::from(ErrorCode::AuthRequired),
                                "Sign in required",
                            ));
                        }
                        let connection = cx.clone();
                        let gate = fixture_gate.clone();
                        cx.spawn(async move {
                            let waiting = connection
                                .send_request(RequestPermissionRequest::new(
                                    request.session_id,
                                    ToolCallUpdate::new("pending", ToolCallUpdateFields::default()),
                                    vec![PermissionOption::new(
                                        "allow",
                                        "Allow",
                                        PermissionOptionKind::AllowOnce,
                                    )],
                                ))
                                .block_task();
                            if published {
                                connection.spawn(async move {
                                    let _ = waiting.await;
                                    Ok(())
                                })?;
                                gate.notified().await;
                                responder.respond_with_error(AcpError::new(
                                    i32::from(ErrorCode::AuthRequired),
                                    "Sign in required",
                                ))?;
                            } else {
                                let answer = waiting.await?;
                                assert!(matches!(
                                    answer.outcome,
                                    RequestPermissionOutcome::Selected(_)
                                ));
                                responder.respond(PromptResponse::new(StopReason::EndTurn))?;
                            }
                            Ok(())
                        })?;
                        Ok(())
                    },
                    agent_client_protocol::on_receive_request!(),
                )
                .connect_to(agent_side)
                .await;
        });
        let (answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (chunk_tx, mut chunks) = tokio::sync::mpsc::unbounded_channel();
        let driver = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while let Some(event) = chunks.recv().await {
                    if matches!(event, SubagentEvent::PermissionRequest { .. }) {
                        if published {
                            gate.notify_one();
                        } else {
                            answer_tx
                                .send(super::events::PanePermissionAnswer::Selected(
                                    "allow".into(),
                                ))
                                .unwrap();
                        }
                        return;
                    }
                }
                panic!("permission was not emitted");
            })
            .await
            .expect("permission timed out");
        };
        if persistent {
            let handle = super::acp::open_session_with_transport(
                client_side,
                "gemini",
                None,
                std::env::temp_dir(),
            );
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(
                    handle.run_turn(
                        "hi".into(),
                        Vec::new(),
                        &[],
                        None,
                        Some(answer_rx),
                        Arc::new(AtomicBool::new(false)),
                        chunk_tx
                    ),
                    driver
                )
            })
            .await
            .expect("auth failure with pending permission must terminate");
            assert_eq!(
                result.failed, published,
                "unexpected auth result: {result:?}"
            );
            handle.shutdown();
        } else {
            let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
                tokio::join!(
                    run_session(
                        client_side,
                        "hi".into(),
                        None,
                        std::env::temp_dir(),
                        &[],
                        None,
                        Some(answer_rx),
                        Arc::new(Mutex::new(super::closure::TurnClosure::default())),
                        Arc::new(AtomicBool::new(false)),
                        chunk_tx
                    ),
                    driver
                )
            })
            .await
            .expect("auth failure with pending permission must terminate");
            assert_eq!(
                result.is_err(),
                published,
                "unexpected auth result: {result:?}"
            );
        }
        assert_eq!(auth_count.load(Ordering::Relaxed), usize::from(!published));
        assert_eq!(
            prompt_count.load(Ordering::Relaxed),
            if published { 1 } else { 2 }
        );
        tokio::time::timeout(Duration::from_secs(5), answer_tx.closed())
            .await
            .expect("receiver must close");
        drop(answer_tx);
        tokio::time::timeout(Duration::from_secs(5), fixture)
            .await
            .unwrap()
            .unwrap();
    }
}
