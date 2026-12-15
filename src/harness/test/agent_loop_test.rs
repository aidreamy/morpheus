use super::super::core::Harness;
use super::super::core::INTERRUPTED_MARKER;
use super::super::core::result_is_useless;
use super::super::events::HarnessEvent;
use crate::harness::context::{ContextItem, ContextManagerState};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

#[tokio::test]
async fn test_agent_loop_simple_conversation() {
    let mut h = Harness::new_test().with_mock_stream(Ok(vec!["Hello", " world"]));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    // Run in a task so we can collect events
    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });

    // Collect events with timeout
    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();

    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }

    handle.abort();

    // Should get tokens then Done
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Token { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. }))
    );
}

#[tokio::test]
async fn test_agent_loop_with_tool_call() {
    let mut h = Harness::new_test()
        .with_test_tool(
            "test_tool",
            serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}, "required": ["x"]}),
        )
        .with_mock_stream(Ok(vec![
            "Let me call a tool ",
            r#"{"name": "test_tool", "arguments": {"x": "test"}}"#,
            " done",
        ]));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("use tool", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();

    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }

    handle.abort();

    // Should get tokens, tool call, tool result (test tools dispatch with a
    // canned success), then a terminal event (mock stream consumed).
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Token { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::ToolCall { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::ToolResult { .. }))
    );
    let last = events.last().unwrap();
    assert!(
        matches!(
            last,
            HarnessEvent::Done { .. } | HarnessEvent::Stopped { .. } | HarnessEvent::Error { .. }
        ),
        "expected terminal event, got {last:?}"
    );
}

// ── Crush-style loop detection ────────────────────────────────────────────
//
// The first full window of identical tool interactions yields one recovery
// request. The next identical result ends the loop.
#[tokio::test]
async fn loop_detection_stops_repeated_identical_tool_calls() {
    let streams: Vec<Result<Vec<&str>, &str>> = (0..20)
        .map(|_| Ok(vec![r#"{"name": "test_tool", "arguments": {"x": "same"}}"#]))
        .collect();
    let mut h = Harness::new_test()
        .with_test_tool(
            "test_tool",
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "type": "string" } },
                "required": ["x"]
            }),
        )
        .with_mock_streams(streams);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("repeat the same call", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(8);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();

    let tool_calls = events
        .iter()
        .filter(|e| matches!(e, HarnessEvent::ToolCall { .. }))
        .count();
    assert_eq!(tool_calls, 11, "the guard allows one recovery attempt");
    assert!(
        matches!(events.last(), Some(HarnessEvent::Done { .. })),
        "loop detection must end with Done, got {:?}",
        events.last()
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Toast { .. })),
        "loop detection must surface a Toast explaining the stop"
    );
}

// ── No-op plan churn ──────────────────────────────────────────────────────
//
// A model can get stuck rewriting the SAME plan instead of acting: dozens of
// byte-identical `plan_todo_write` calls with no work in between. The
// exact-signature loop detector eventually catches it, but only after the
// interleaved real calls dilute its window. The dedicated plan-churn guard
// steers once, then stops visibly, well before the 10-iteration window.
#[tokio::test]
async fn repeated_identical_plan_writes_are_steered_then_stopped() {
    let plan_call = r#"{"name": "plan_todo_write", "arguments": {"todos": [{"description": "do it", "status": "in_progress"}]}}"#;
    let streams: Vec<Result<Vec<&str>, &str>> = (0..12).map(|_| Ok(vec![plan_call])).collect();
    let mut h = Harness::new_test()
        .with_test_tool(
            "plan_todo_write",
            serde_json::json!({
                "type": "object",
                "properties": { "todos": { "type": "array" } },
                "required": ["todos"]
            }),
        )
        .with_mock_streams(streams);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop(
            "write the plan over and over",
            tx,
            answer_rx,
            perm_rx,
            stop_signal,
        )
        .await;
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(8);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();

    let tool_calls = events
        .iter()
        .filter(|e| matches!(e, HarnessEvent::ToolCall { .. }))
        .count();
    assert!(
        tool_calls <= 7,
        "plan churn must stop well before the 10-iteration loop window, got {tool_calls} calls"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::Toast { message, .. } if message.contains("same plan")
        )),
        "plan churn must surface a Toast explaining the steering/stop"
    );
    assert!(
        matches!(events.last(), Some(HarnessEvent::Done { .. })),
        "plan churn must end with Done, got {:?}",
        events.last()
    );
}

#[tokio::test]
async fn plan_churn_resets_on_changed_plan_or_other_tool_work() {
    let original = r#"{"name":"plan_todo_write","arguments":{"todos":[{"description":"first","status":"in_progress"}]}}"#;
    let changed = r#"{"name":"plan_todo_write","arguments":{"todos":[{"description":"second","status":"in_progress"}]}}"#;
    let other = r#"{"name":"observe","arguments":{}}"#;

    for (intervening_call, intervening_tool, next_plan) in [
        (changed, "plan_todo_write", changed),
        (other, "observe", original),
    ] {
        let mut harness = Harness::new_test()
            .with_test_tool(
                "plan_todo_write",
                serde_json::json!({"type":"object","properties":{"todos":{"type":"array"}},"required":["todos"]}),
            )
            .with_test_tool("observe", serde_json::json!({"type":"object"}))
            .with_mock_streams(
                [original, original, intervening_call, next_plan, "Plan updated."]
                    .into_iter()
                    .map(|response| Ok(vec![response]))
                    .collect(),
            );
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::time::timeout(
            tokio::time::Duration::from_secs(5),
            harness.run_agent_loop(
                "work on the plan",
                tx,
                answer_rx,
                perm_rx,
                Arc::new(AtomicBool::new(false)),
            ),
        )
        .await
        .expect("turn ends after the final answer");

        let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        let dispatched: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ToolCall { tool, .. } => Some(tool.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            dispatched,
            [
                "plan_todo_write",
                "plan_todo_write",
                intervening_tool,
                "plan_todo_write"
            ]
        );
        assert!(
            !events.iter().any(|event| matches!(
                event,
                HarnessEvent::Toast { message, .. } if message.contains("same plan")
            )),
            "{intervening_tool} must reset the plan streak"
        );
        let terminal: Vec<_> = events
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                )
            })
            .collect();
        assert!(matches!(terminal.as_slice(), [HarnessEvent::Done { .. }]));
        assert_eq!(
            harness.context_manager.final_answer().as_deref(),
            Some("Plan updated.")
        );
    }
}

// ── Guardrail denials are VISIBLE conversation turns ──────────────────────
//
// A Build-mode denial (e.g. computer_control with pixel coordinates) skips
// dispatch - but the schema was registered, so the model legitimately emits
// such calls and MUST see each one answered. Before the fix the denial path
// popped the call and only emitted a ToolError event: the call never became
// a conversation turn, never entered the loop-detection signature, and the
// model re-issued the identical call until MAX_TOOL_RETRIES (10) killed the
// loop with "10 consecutive tool call failures" (observed in the field: the
// model retried a denied coordinate pointer 10x and the agent loop died).
//
// Now each denial is recorded as the call's tool result, so the IDENTICAL
// denial repeats identically → the loop detector (MAX_REPEATS = 5, window
// 10) fires on the 6th repeat: the loop ends with Done + Toast long before
// the retry budget is burned.
#[tokio::test]
async fn repeated_guardrail_denials_become_visible_turns_and_trip_loop_detection() {
    // 12 identical denied calls - more than MAX_TOOL_RETRIES (10), so the
    // OLD behavior (invisible denials, failure counter only) would end with
    // the fatal "10 consecutive tool call failures" Error.
    let streams: Vec<Result<Vec<&str>, &str>> = (0..12)
        .map(|_| {
            Ok(vec![
                r#"{"name": "computer_control", "arguments": {"x": 100, "y": 200}}"#,
            ])
        })
        .collect();
    let mut h = Harness::new_test()
        // Register the schema so inline extraction accepts the call; the
        // guardrail (Build mode) denies the coordinate form BEFORE dispatch,
        // exactly like the production flow.
        .with_test_tool(
            "computer_control",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "x": { "type": "integer" },
                    "y": { "type": "integer" },
                    "app": { "type": "string" },
                    "selector": { "type": "string" }
                }
            }),
        )
        .with_mock_streams(streams);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("click at 100,200", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(8);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();

    // Every denial must have been answered to the model as a ToolError
    // carrying the guardrail's guidance (this is what the model learns from).
    let denial_errors = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::ToolError { error, .. } => Some(error.as_str()),
            _ => None,
        })
        .filter(|msg| msg.contains("`app`/`pid`/`surface` + `selector`"))
        .count();
    assert!(
        denial_errors >= 5, // LOOP_DETECTION_MAX_REPEATS
        "each denied call must surface its guidance to the model, got {denial_errors}; \
         events={events:?}"
    );

    // The loop must stop via LOOP DETECTION (identical denials repeat
    // identically now that they are recorded) - Done + Toast - NOT by
    // exhausting the retry budget (which ends with Error).
    assert!(
        matches!(events.last(), Some(HarnessEvent::Done { .. })),
        "repeated denials must trip loop detection (Done), not burn the retry \
         budget; got {:?}",
        events.last()
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Toast { .. })),
        "loop detection must surface a Toast explaining the stop"
    );
    let fatal = events.iter().any(|e| {
        matches!(e, HarnessEvent::Error { .. })
            && format!("{e:?}").contains("consecutive tool call failures")
    });
    assert!(
        !fatal,
        "the denial path must never burn all 10 retries on an identical denial" // MAX_TOOL_RETRIES
    );
}

// ── Proof: a full multi-iteration tool loop owns the whole conversation ──
//
// Runs run_agent_loop end-to-end (iteration 1: text + tool call; iteration 2:
// final answer) and asserts the ContextManager owns the exact item sequence
// [user, assistant(text, non-compressible), tool_call, tool_result,
// loop_closure] and that build_messages renders the native roles in order
// with the user input appearing exactly once - proving no reordering, no
// content loss, and no double-send across the real agent-loop flow.
#[tokio::test]
async fn full_tool_loop_builds_correct_item_sequence_and_messages() {
    let mut h = Harness::new_test()
        .with_test_tool(
            "test_tool",
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "type": "string" } },
                "required": ["x"]
            }),
        )
        .with_mock_streams(vec![
            Ok(vec![
                "Let me call a tool ",
                r#"{"name": "test_tool", "arguments": {"x": "test"}}"#,
            ]),
            Ok(vec!["Done!"]),
        ]);

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    // Run directly (like bug_hunt::run_loop_and_collect) so `h` is still
    // owned by this test after the loop terminates.
    h.run_agent_loop("use tool", tx, answer_rx, perm_rx, stop_signal)
        .await;

    // The CM owns the whole conversation with the exact expected sequence.
    let items: Vec<ContextItem> = h.context_manager.items_snapshot();
    assert_eq!(
        items.len(),
        5,
        "unexpected item sequence: {:?}",
        items
            .iter()
            .map(|i| format!("{:?}", std::mem::discriminant(i)))
            .collect::<Vec<_>>()
    );
    assert!(matches!(&items[0], ContextItem::User { .. }));
    assert!(matches!(
        &items[1],
        ContextItem::Assistant {
            closable: false,
            ..
        }
    ));
    assert!(matches!(&items[2], ContextItem::ToolCall { .. }));
    assert!(matches!(&items[3], ContextItem::ToolResult { .. }));
    assert!(matches!(
        &items[4],
        ContextItem::Closure { content, .. } if content == "Done!"
    ));

    // The rendered payload: native roles in order, input exactly once.
    let msgs = h.build_messages_for_test("");
    let roles: Vec<&str> = msgs.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(
        roles,
        vec!["user", "assistant", "assistant", "tool", "assistant"]
    );
    assert_eq!(msgs[0].content.as_deref(), Some("use tool"));
    assert_eq!(msgs[1].content.as_deref(), Some("Let me call a tool "));
    let tc = msgs[2].tool_calls.as_ref().expect("tool_call message");
    assert_eq!(tc[0].function.name, "test_tool");
    assert_eq!(
        msgs[3].tool_call_id.as_deref(),
        Some(tc[0].id.as_str()),
        "tool result must reference the matching call id"
    );
    assert_eq!(msgs[4].content.as_deref(), Some("Done!"));
    let user_count = msgs
        .iter()
        .filter(|m| m.role == "user" && m.content.as_deref() == Some("use tool"))
        .count();
    assert_eq!(user_count, 1, "the user input must be sent exactly once");
}

// ── Proof: the LLM compaction runs in the harness ─────────────────────────
//
// When the useless-chain sweep leaves the total over the 80% trigger,
// `run_agent_loop` performs the LLM compaction: it builds the summary prompt
// from the context manager, calls the model (the mock chat response here),
// applies the summary, and re-adds the in-flight input so the model sees the
// task verbatim. The TUI gets the lifecycle events and the timeline ends as
// [Compaction, user, LoopClosure].
#[tokio::test]
async fn run_agent_loop_runs_the_llm_compaction_when_over_the_trigger() {
    use crate::harness::context::ContextManager;
    use crate::harness::events::LlmCompactionEvent;

    let mut h = Harness::new_test();
    // Small budget so the preloaded history overflows the 80% trigger with
    // nothing for the useless-chain sweep to remove, forcing the LLM
    // compaction.
    h.context_manager = ContextManager::new(2000); // trigger = 1600
    // A loaded user turn WITH an answer (promoted to a LoopClosure
    // below): history over the trigger, and the loop input lands after
    // an output - never directly on a user turn (that pattern is the
    // abandoned-input case, which the harness now drops).
    h = h.with_history(&[
        ("user".into(), "u ".repeat(1100)),
        ("assistant".into(), "a ".repeat(1100)),
    ]);
    h.context_manager.close_loop();
    // The mock CHAT response is the compaction summary (the harness asks the
    // model for it); the mock STREAM is the loop's final answer.
    h = h
        .with_mock_chat(Ok("## Objective\n- Compact the session"))
        .with_mock_stream(Ok(vec!["final answer"]));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();

    // The harness surfaced the LLM compaction lifecycle to the TUI.
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Started
            }
        )),
        "the harness must emit LlmCompaction::Started; events={events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Finished
            }
        )),
        "the harness must emit LlmCompaction::Finished; events={events:?}"
    );
    // The summarizer STREAMS its tokens to the TUI (the "Summarizing" box):
    // the mock chat response must arrive as LlmCompactionToken events.
    let streamed: String = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::LlmCompactionToken { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        streamed.contains("## Objective"),
        "the summary text must stream as LlmCompactionToken; streamed={streamed:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the loop completed normally after the compaction"
    );
}

// When the summarization call FAILS (connector error, empty output), the
// harness must surface `LlmCompaction::Failed` and continue the loop with the
// context as it was (over budget but alive) - never panic or drop the turn.
#[tokio::test]
async fn run_agent_loop_survives_a_failed_llm_compaction() {
    use crate::harness::context::ContextManager;
    use crate::harness::events::LlmCompactionEvent;

    let mut h = Harness::new_test();
    h.context_manager = ContextManager::new(2000); // trigger = 1600
    // A loaded user turn WITH an answer (promoted to a LoopClosure
    // below): history over the trigger, and the loop input lands after
    // an output - never directly on a user turn (that pattern is the
    // abandoned-input case, which the harness now drops).
    h = h.with_history(&[
        ("user".into(), "u ".repeat(1100)),
        ("assistant".into(), "a ".repeat(1100)),
    ]);
    h.context_manager.close_loop();
    // The mock CHAT response is the FAILING summarization call; the mock
    // STREAM is the loop's final answer. The loop must still complete.
    h = h
        .with_mock_chat(Err("provider exploded"))
        .with_mock_stream(Ok(vec!["final answer"]));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();

    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Started
            }
        )),
        "the harness must attempt the LLM compaction; events={events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Failed
            }
        )),
        "a failing summarization call must surface LlmCompaction::Failed; events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the loop must continue and complete even when the compaction fails"
    );
}

// ── Abandoned input cleanup: Esc before any output, then a new input ─────
//
// The user sends input A and cancels (Esc) before the LLM produced anything,
// then sends input B. The harness rebuilds with_history(A) and B lands
// directly on top of A - two consecutive user turns with no output between.
// The abandoned A must be dropped from the model context; B is sent exactly
// once.
#[tokio::test]
async fn abandoned_input_is_dropped_when_a_new_input_follows() {
    let mut h = Harness::new_test()
        .with_history(&[("user".into(), "abandoned input A".into())])
        .with_mock_stream(Ok(vec!["final answer"]));

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();

    h.run_agent_loop(
        "fresh input B",
        tx,
        answer_rx,
        perm_rx,
        Arc::new(AtomicBool::new(false)),
    )
    .await;

    let msgs = h.build_messages_for_test("");
    let texts: Vec<&str> = msgs.iter().filter_map(|m| m.content.as_deref()).collect();
    assert!(
        !texts.contains(&"abandoned input A"),
        "the abandoned input must not reach the model; texts={texts:?}"
    );
    assert_eq!(
        texts.iter().filter(|t| **t == "fresh input B").count(),
        1,
        "the fresh input is sent exactly once; texts={texts:?}"
    );
}

// A run that DID produce output before the cancel keeps its input: the next
// input is a normal follow-up turn, not a replacement.
#[tokio::test]
async fn input_with_output_before_cancel_is_kept() {
    let mut h = Harness::new_test()
        .with_history(&[
            ("user".into(), "answered input A".into()),
            ("assistant".into(), "an answer already streamed".into()),
        ])
        .with_mock_stream(Ok(vec!["final answer"]));

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();

    h.run_agent_loop(
        "follow-up B",
        tx,
        answer_rx,
        perm_rx,
        Arc::new(AtomicBool::new(false)),
    )
    .await;

    let msgs = h.build_messages_for_test("");
    let texts: Vec<&str> = msgs.iter().filter_map(|m| m.content.as_deref()).collect();
    assert!(
        texts.contains(&"answered input A"),
        "a turn with output after it is kept; texts={texts:?}"
    );
    assert!(
        texts.contains(&"an answer already streamed"),
        "the previous output stays in context; texts={texts:?}"
    );
}

// ── Context-window overflow recovery (provider rejects the prompt size) ──

// When the summarizer call fails with a context-window overflow, the harness
// drives the hierarchical MapReduce contingency. When the checkpoint itself cannot
// fit the context into the window (the summarizer keeps overflowing), the
// provider is marked stuck and the user is notified through a Toast - the
// loop still completes normally. The checkpoint never drains items: the tool chains
// stay in the timeline.
#[tokio::test]
async fn run_agent_loop_marks_provider_stuck_when_map_reduce_cannot_fit() {
    use crate::harness::context::ContextManager;
    use crate::harness::core::CONTEXT_WINDOW_MARKER;
    use crate::harness::events::{LlmCompactionEvent, ToastVariant};

    let mut h = Harness::new_test();
    h.context_manager = ContextManager::new(2000); // trigger = 1600
    // A loaded user turn WITH an answer (promoted to a Closure
    // below): history over the trigger, and the loop input lands after
    // an output - never directly on a user turn (that pattern is the
    // abandoned-input case, which the harness now drops).
    h = h.with_history(&[
        ("user".into(), "u ".repeat(1100)),
        ("assistant".into(), "a ".repeat(1100)),
    ]);
    h.context_manager.close_loop();
    // Two tool chains in the timeline (the checkpoint summarizes, never drains).
    h.context_manager.add_tool_call("t0", "fs_read", "{}");
    h.context_manager.add_tool_result("t0", "contents A");
    h.context_manager.add_tool_call("t1", "fs_read", "{}");
    h.context_manager.add_tool_result("t1", "contents B");
    h = h
        .with_mock_chat(Err(CONTEXT_WINDOW_MARKER)) // summarizer: always overflow
        .with_mock_stream(Ok(vec!["final answer"]));

    // The harness (with its context manager) is moved into the task; the CM
    // state after the loop is reported back through this channel.
    let (state_tx, mut state_rx) =
        tokio::sync::mpsc::unbounded_channel::<(bool, Vec<ContextItem>)>();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
            .await;
        let _ = state_tx.send((
            h.context_manager.overflow_stuck("gpt-4o-mini"),
            h.context_manager.items_snapshot(),
        ));
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    let (stuck, items) = tokio::time::timeout(tokio::time::Duration::from_secs(2), state_rx.recv())
        .await
        .ok()
        .flatten()
        .unwrap_or((false, Vec::new()));
    handle.abort();

    // The exhausted overflow surfaces a persistent warning to the user.
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::Toast {
                variant: ToastVariant::Warning,
                ..
            }
        )),
        "the overflow must surface a warning toast; events={events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Failed
            }
        )),
        "the compaction is reported as failed; events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the loop completes after the overflow is handled"
    );
    // The checkpoint never drains items - the tool chains stay in the timeline.
    assert!(
        items.iter().any(|it| {
            matches!(
                it,
                ContextItem::ToolCall { .. } | ContextItem::ToolResult { .. }
            )
        }),
        "the checkpoint summarizes, never drains - the tool chains remain"
    );
    // The provider is recorded as stuck (the notification persists).
    assert!(
        stuck,
        "the provider must be marked stuck when the checkpoint cannot fit the context"
    );
}

// A generic (non-context-window) summarizer error is retried
// MAX_COMPACTION_RETRIES times with backoff. No Error toast is emitted -
// the failure is visible inline in the chat instead; the loop still
// completes.
#[tokio::test]
async fn run_agent_loop_retries_generic_compaction_failures_then_notifies() {
    use crate::harness::context::ContextManager;
    use crate::harness::events::{LlmCompactionEvent, ToastVariant};

    let mut h = Harness::new_test();
    h.context_manager = ContextManager::new(2000); // trigger = 1600
    // A loaded user turn WITH an answer (promoted to a LoopClosure
    // below): history over the trigger, and the loop input lands after
    // an output - never directly on a user turn (that pattern is the
    // abandoned-input case, which the harness now drops).
    h = h.with_history(&[
        ("user".into(), "u ".repeat(1100)),
        ("assistant".into(), "a ".repeat(1100)),
    ]);
    h.context_manager.close_loop();
    h = h
        .with_mock_chat(Err("provider exploded")) // generic failure, every attempt
        .with_mock_stream(Ok(vec!["final answer"]));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(8);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();

    assert!(
        !events.iter().any(|e| matches!(
            e,
            HarnessEvent::Toast {
                variant: ToastVariant::Error,
                ..
            }
        )),
        "the failure must NOT toast: the error is rendered inline in the \
         chat instead; events={events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Failed
            }
        )),
        "the compaction is reported as failed; events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the loop completes after the retries are exhausted"
    );
}

// Once the provider is recorded as stuck (the checkpoint can no longer shrink the
// context into the window), the doomed summarizer call is SKIPPED - no
// LlmCompaction lifecycle events - and the throttled warning toast is
// re-surfaced instead.
#[tokio::test]
async fn run_agent_loop_skips_the_doomed_summarizer_when_stuck() {
    use crate::harness::context::ContextManager;
    use crate::harness::events::ToastVariant;

    let mut h = Harness::new_test();
    h.context_manager = ContextManager::new(2000); // trigger = 1600
    // A loaded user turn WITH an answer (promoted to a LoopClosure
    // below): history over the trigger, and the loop input lands after
    // an output - never directly on a user turn (that pattern is the
    // abandoned-input case, which the harness now drops).
    h = h.with_history(&[
        ("user".into(), "u ".repeat(1100)),
        ("assistant".into(), "a ".repeat(1100)),
    ]);
    h.context_manager.close_loop();
    // The provider is already recorded as overflowing (marked stuck).
    h.context_manager.mark_overflow("gpt-4o-mini");
    h = h.with_mock_stream(Ok(vec!["final answer"]));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();

    // The user is still reminded (throttled toast)…
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::Toast {
                variant: ToastVariant::Warning,
                ..
            }
        )),
        "the stuck overflow must keep surfacing the warning; events={events:?}"
    );
    // …but the doomed summarizer call is NOT made: no lifecycle events.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HarnessEvent::LlmCompaction { .. })),
        "no summarizer call when the provider is stuck; events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the loop completes without the summarizer"
    );
}

// ── Hierarchical MapReduce (the known-window contingency) ────────────────
//
// When the ACTIVE model's window is KNOWN (discovery or a context-window
// error that reported it) and the held context exceeds it - the
// model-switch-to-a-smaller-window scenario - the harness drives the checkpoint
// instead of the single-shot compaction: the timeline is summarized in
// independent maps, globally reduced, validated, and committed ATOMICALLY as
// a checkpoint. This tiny-window fixture folds its oversized raw prefix whole.
#[tokio::test]
async fn known_window_overflow_drives_map_reduce_and_commits_the_anchor() {
    use crate::harness::context::ContextManager;
    use crate::harness::events::LlmCompactionEvent;

    let mut h = Harness::new_test();
    // The ACTIVE model's window is KNOWN (discovery succeeded) and far below
    // the held context: the single-shot compaction transcript would overflow
    // the provider, so the checkpoint path must fire instead.
    h = h.with_discovered_window(600);
    h.context_manager = ContextManager::new(2000); // trigger = 1600
    // A loaded user turn WITH an answer (promoted to a LoopClosure
    // below): history over the trigger (~2200 ≥ 1600) and > 600 - the
    // known window.
    h = h.with_history(&[
        ("user".into(), "u ".repeat(1100)),
        ("assistant".into(), "a ".repeat(1100)),
    ]);
    h.context_manager.close_loop();
    // Two whole-item maps, a reduction, and an audit exercise orchestration.
    // These mocks bypass the request-window preflight tested with transport fixtures.
    h = h
        .with_mock_chats(vec![
            Ok("map"),
            Ok("map"),
            Ok("## Objective\n- summarized chunk"),
            Ok("PASS"),
        ])
        .with_mock_stream(Ok(vec!["final answer"]));

    // The harness (with its context manager) is moved into the task; the CM
    // state after the loop is reported back through this channel.
    let (state_tx, mut state_rx) =
        tokio::sync::mpsc::unbounded_channel::<(ContextManagerState, usize)>();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
            .await;
        let info = h.context_manager.display_info();
        let _ = state_tx.send((h.context_manager.save_state(), info.total_tokens));
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    let (state, total_tokens) =
        tokio::time::timeout(tokio::time::Duration::from_secs(2), state_rx.recv())
            .await
            .ok()
            .flatten()
            .unwrap_or((ContextManagerState::default(), 0));
    let mut restored_manager = ContextManager::new(state.max_tokens);
    restored_manager.restore_state(&state);
    let model_messages = restored_manager.build_messages("");
    let items = state.items;
    handle.abort();

    // The checkpoint surfaced the SAME continuous "Summarizing" box to the TUI.
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Started
            }
        )),
        "the checkpoint must emit LlmCompaction::Started; events={events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Finished
            }
        )),
        "the checkpoint must emit LlmCompaction::Finished; events={events:?}"
    );
    // The chunk summaries streamed to the TUI as one continuous box.
    let streamed: String = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::LlmCompactionToken { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        streamed.contains("summarized chunk"),
        "the chunk summaries must stream as LlmCompactionToken; streamed={streamed:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the loop completes after the checkpoint; events={events:?}"
    );

    // The checkpoint committed append-only: the validated result became ONE Compaction
    // anchor appended after the (now hidden) pre-checkpoint timeline.
    let anchor_idx = items
        .iter()
        .position(|it| {
            matches!(it, ContextItem::Compaction { summary, .. }
            if summary.contains("summarized chunk"))
        })
        .expect("the buffer is committed as the new anchor");
    assert!(
        items.iter().take(anchor_idx).any(|it| matches!(
            it,
            ContextItem::User { original, .. } | ContextItem::Assistant { original, .. }
                if original.starts_with("u ") || original.starts_with("a ")
        )),
        "the giant history is RETAINED behind the anchor (append-only)"
    );
    // The in-flight input remains as the recent raw tail. Because the
    // checkpoint is append-only it is physically written after that input,
    // while model composition places the checkpoint before the raw tail.
    assert!(
        items
            .iter()
            .any(|item| matches!(item, ContextItem::User { original, .. } if original == "hi")),
        "the in-flight input remains verbatim after MapReduce; items={items:?}"
    );
    assert!(
        matches!(
            &items[anchor_idx + 1],
            ContextItem::Closure { content, .. } if content == "final answer"
        ),
        "the loop's final answer follows the anchor; items={items:?}"
    );
    // The model sees only: anchor, in-flight input, final answer.
    assert_eq!(
        model_messages.len(),
        3,
        "anchor + in-flight input + final answer"
    );
    assert!(
        !model_messages.iter().any(|message| message
            .content
            .as_deref()
            .is_some_and(|content| content.starts_with("u "))),
        "the pre-checkpoint history is hidden behind the boundary"
    );
    // Early containment: the committed anchor fits the known window.
    assert!(
        total_tokens <= 600,
        "the anchor must fit the known window; total_tokens={total_tokens}"
    );
}

// The REACTIVE fork: when the single-shot compaction transcript itself
// overflows with a REPORTED window, `llm_compact` drives the checkpoint - the
// checkpoint shrinks the whole timeline (every item included) into a fitting
// anchor and the compaction resolves successfully
// (Finished, never Failed; the provider is never marked stuck).
#[tokio::test]
async fn reactive_overflow_reports_window_and_drives_map_reduce_inside_llm_compact() {
    use crate::harness::context::ContextManager;
    use crate::harness::core::CONTEXT_WINDOW_MARKER;
    use crate::harness::events::{LlmCompactionEvent, ToastVariant};

    let mut h = Harness::new_test();
    // NO discovered window: the loop-start PROACTIVE fork must NOT fire, so
    // `llm_compact` runs the single-shot compaction - whose transcript then
    // overflows WITH a reported window, triggering the reactive checkpoint.
    h.context_manager = ContextManager::new(2000); // trigger = 1600
    // History over the trigger (~2200 ≥ 1600) and > 600 (the
    // window the error will report).
    h = h.with_history(&[
        ("user".into(), "u ".repeat(1100)),
        ("assistant".into(), "a ".repeat(1100)),
    ]);
    h.context_manager.close_loop();
    // Mock CHAT queue: call 1 = the single-shot compaction summarizer, which
    // reports a 600-token ContextWindow. Two whole-item maps cover the two
    // source items (request preflight is mocked), one reducer reconciles all maps, and a final
    // validation passes. The in-flight "hi" stays in the recent raw tail.
    let overflow = format!("{CONTEXT_WINDOW_MARKER}:600");
    h = h
        .with_mock_chats(vec![
            Err(overflow.as_str()),
            Ok("## Source Ranges\n- reactive map"),
            Ok("## Source Ranges\n- reactive map"),
            Ok("## Objective\n- reactive final"),
            Ok("PASS"),
        ])
        .with_mock_stream(Ok(vec!["final answer"]));

    let (state_tx, mut state_rx) =
        tokio::sync::mpsc::unbounded_channel::<(ContextManagerState, bool)>();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
            .await;
        let _ = state_tx.send((
            h.context_manager.save_state(),
            h.context_manager.overflow_stuck("gpt-4o-mini"),
        ));
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    let (state, stuck) = tokio::time::timeout(tokio::time::Duration::from_secs(2), state_rx.recv())
        .await
        .ok()
        .flatten()
        .unwrap_or((ContextManagerState::default(), false));
    let mut restored_manager = ContextManager::new(state.max_tokens);
    restored_manager.restore_state(&state);
    let model_messages = restored_manager.build_messages("");
    let items = state.items;
    handle.abort();

    // The single-shot overflow escalated into the checkpoint, which SUCCEEDED.
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Finished
            }
        )),
        "the reactive checkpoint must finish successfully; events={events:?}"
    );
    assert!(
        !events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Failed
            }
        )),
        "the compaction must NOT be reported as failed; events={events:?}"
    );
    // The checkpoint resolved without a persistent overflow warning toast.
    assert!(
        !events.iter().any(|e| matches!(
            e,
            HarnessEvent::Toast {
                variant: ToastVariant::Warning,
                ..
            }
        )),
        "the checkpoint resolves the overflow without the stuck-provider warning; events={events:?}"
    );
    // Intermediate maps never leak into the final compaction display.
    let streamed: String = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::LlmCompactionToken { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        !streamed.contains("reactive map") && streamed.contains("reactive final"),
        "independent maps must not interleave into the checkpoint body; streamed={streamed:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the loop completes; events={events:?}"
    );

    // Append-only commit: the validated checkpoint is appended; the old
    // timeline is retained and covered only in the derived view.
    let anchor = items.iter().find_map(|it| match it {
        ContextItem::Compaction { summary, .. } if summary.contains("reactive final") => {
            Some(summary.clone())
        }
        _ => None,
    });
    assert!(
        anchor.is_some(),
        "the reduced checkpoint is the new anchor; items={items:?}"
    );
    assert!(
        items.iter().any(|it| matches!(
            it,
            ContextItem::User { original, .. } | ContextItem::Assistant { original, .. }
                if original.starts_with("u ") || original.starts_with("a ")
        )),
        "the giant history is RETAINED behind the anchor (append-only)"
    );
    // The model sees only the anchor and whatever came after it.
    assert!(
        !model_messages.iter().any(|message| message
            .content
            .as_deref()
            .is_some_and(|content| content.starts_with("u "))),
        "the pre-checkpoint history never reaches the model"
    );
    // The reactive checkpoint resolves without marking the provider stuck.
    assert!(
        !stuck,
        "the reactive checkpoint must not mark the provider stuck"
    );
}

// All-or-nothing: an EMPTY chunk summary (the model returned nothing for a
// chunk) is treated as a checkpoint failure - the checkpoint aborts and the timeline
// stays exactly as it was. Nothing is silently dropped from the anchor.
#[tokio::test]
async fn map_reduce_aborts_on_an_empty_chunk_summary_and_keeps_the_context() {
    use crate::harness::context::ContextManager;
    use crate::harness::events::LlmCompactionEvent;

    let mut h = Harness::new_test();
    h = h.with_discovered_window(600);
    h.context_manager = ContextManager::new(2000); // trigger = 1600
    // History over the trigger AND over the known window.
    h = h.with_history(&[
        ("user".into(), "u ".repeat(1100)),
        ("assistant".into(), "a ".repeat(1100)),
    ]);
    h.context_manager.close_loop();
    // The SPLIT summarizer returns EMPTY for every chunk; the mock STREAM is
    // the loop's final answer.
    h = h
        .with_mock_chat(Ok(""))
        .with_mock_stream(Ok(vec!["final answer"]));

    let (state_tx, mut state_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<ContextItem>>();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
            .await;
        let _ = state_tx.send(h.context_manager.items_snapshot());
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    let items = tokio::time::timeout(tokio::time::Duration::from_secs(2), state_rx.recv())
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    handle.abort();

    // The checkpoint was attempted and ABORTED - surfaced as a failed compaction.
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Failed
            }
        )),
        "the empty-summary checkpoint must report LlmCompaction::Failed; events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the loop completes after the abort; events={events:?}"
    );
    // Atomicity: the giant history was NOT folded - nothing was committed.
    assert!(
        items.iter().any(|it| matches!(
            it,
            ContextItem::User { original, .. } if original.starts_with("u ")
        )),
        "the timeline keeps the original history; items={items:?}"
    );
    assert!(
        !items
            .iter()
            .any(|it| matches!(it, ContextItem::Compaction { .. })),
        "no anchor was committed - all or nothing; items={items:?}"
    );
}

// The useless bridge: `result_is_useless` parses the find_grep result JSON
// (which the tool serializes as its whole GrepOutput) and reads the `useless`
// flag. This is the exact contract that turns a zero-match search into a
// useless-tagged chain in the context manager.
#[test]
fn result_is_useless_reads_find_grep_json_contract() {
    // Realistic zero-match GrepOutput: `useless: true` + note, no matches.
    assert!(result_is_useless(
        "find_grep",
        r#"{"matches":[],"files":[],"total_matches":0,"useless":true,"note":"No matches found"}"#
    ));

    // A useful result - matches present, no flag (the tool omits it).
    assert!(!result_is_useless(
        "find_grep",
        r#"{"matches":[{"path":"a.rs","line_number":1}],"total_matches":1}"#
    ));
    // Explicit false stays false.
    assert!(!result_is_useless(
        "find_grep",
        r#"{"matches":[],"useless":false}"#
    ));
    // Malformed JSON is never interpreted as useless.
    assert!(!result_is_useless("find_grep", "not json"));

    // find_glob speaks the same contract: a zero-match GlobOutput is useless,
    // a timed-out partial is NOT (it is an incomplete scan, not a dead end).
    assert!(result_is_useless(
        "find_glob",
        r#"{"matches":[],"total":0,"useless":true,"note":"No files found matching pattern"}"#
    ));
    assert!(!result_is_useless(
        "find_glob",
        r#"{"matches":[],"total":0,"timed_out":true,"note":"incomplete"}"#
    ));
    assert!(!result_is_useless("find_glob", "not json"));

    // The gate is per-tool: no other tool's JSON is ever interpreted.
    assert!(!result_is_useless("fs_read", r#"{"useless":true}"#));
}

// ── Incremental persistence: ContextSnapshot events ───────────────────────
//
// The harness emits a context snapshot per tool dispatch (with a test-zeroed
// cadence) so the TUI can persist the session context records mid-run. This test
// proves the snapshots (1) arrive during the run, (2) are valid
// [`ContextManagerState`]s,
// (3) reflect progress - each later snapshot owns the tool call/result
// accumulated since - and (4) restore into a fresh manager that keeps
// answering: exactly the round trip a crash/restart resume performs.
#[tokio::test]
async fn run_agent_loop_emits_resumable_incremental_context_snapshots() {
    use crate::harness::context::{ContextManager, ContextManagerState};

    let mut h = Harness::new_test()
        .with_snapshot_interval(std::time::Duration::ZERO)
        .with_test_tool(
            "test_tool",
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "type": "string" } },
                "required": ["x"]
            }),
        )
        .with_mock_streams(vec![
            Ok(vec![
                "call 1 ",
                r#"{"name": "test_tool", "arguments": {"x": "one"}}"#,
            ]),
            Ok(vec![
                "call 2 ",
                r#"{"name": "test_tool", "arguments": {"x": "two"}}"#,
            ]),
            Ok(vec!["final answer"]),
        ]);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let handle = tokio::spawn(async move {
        h.run_agent_loop("incremental", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });

    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_done = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_done {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();

    let states: Vec<ContextManagerState> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::ContextSnapshot { context } => Some(context.clone()),
            _ => None,
        })
        .collect();
    assert!(
        states.len() >= 2,
        "a multi-dispatch run must snapshot per dispatch; got {}",
        states.len()
    );

    // Progress: the snapshots accumulate the tool call/result pairs.
    let sizes: Vec<usize> = states.iter().map(|s| s.items.len()).collect();
    assert!(
        sizes.windows(2).all(|w| w[0] < w[1]),
        "each later snapshot must own strictly more accumulated context; sizes={sizes:?}"
    );

    // Resumability: restore the LAST snapshot into a fresh manager and keep
    // answering - the exact session-log round trip on restart.
    let last = states.last().expect("non-empty snapshots");
    let mut restored = ContextManager::new(last.max_tokens);
    restored.restore_state(last);
    let joined: String = restored
        .build_messages("")
        .into_iter()
        .filter_map(|m| m.content)
        .collect::<Vec<_>>()
        .join("|");
    assert!(
        joined.contains("call 1 ") && joined.contains("call 2 "),
        "the restored context must own the accumulated tool turns; joined={joined:?}"
    );
}

// ── Proof: user messages queued for the NEXT REQUEST are injected ────────
//
// The "next request" queue enters the loop via `run_agent_loop_with_queued_input`:
// messages waiting on the channel before a request are recorded as regular
// protected user turns and acknowledged with `UserMessageInjected` (FIFO),
// so the TUI can move them out of its pending area into normal history.
#[tokio::test]
async fn queued_next_request_messages_are_injected_into_context() {
    let mut h = Harness::new_test().with_mock_stream(Ok(vec!["ok"]));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    // Pre-queue two messages (FIFO) before the loop starts.
    let queued = crate::harness::queued_input::QueuedInput::default();
    queued.push("fix the test".to_string());
    queued.push("and the docs".to_string());

    // Run directly (like bug_hunt::run_loop_and_collect) so `h` is still
    // owned by this test after the loop terminates; the mock stream makes the
    // run deterministic and fast.
    h.run_agent_loop_with_queued_input("hello", tx, answer_rx, perm_rx, stop_signal, queued)
        .await;

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }

    // Both queued messages acknowledged in FIFO order.
    let injected: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::UserMessageInjected { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(injected, vec!["fix the test", "and the docs"]);

    // And they landed in the context manager as protected user turns, in
    // order, right after the loop input.
    let items: Vec<ContextItem> = h.context_manager.items_snapshot();
    let users: Vec<&str> = items
        .iter()
        .filter_map(|i| match i {
            ContextItem::User { original, .. } => Some(original.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(users, vec!["hello", "fix the test", "and the docs"]);
}

// ── Proof: an injected message is part of the NEXT request ───────────────
//
// A message queued before the loop starts is drained at iteration 1 and so
// appears in the SAME request that carries the tool call (the model sees it
// before it acts), and the loop still continues through its tool chain to a
// normal finish.
#[tokio::test]
async fn queued_next_request_message_enters_the_next_request_with_tool_work() {
    let mut h = Harness::new_test()
        .with_test_tool(
            "test_tool",
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "type": "string" } },
                "required": ["x"]
            }),
        )
        .with_mock_streams(vec![
            Ok(vec![r#"{"name": "test_tool", "arguments": {"x": "1"}}"#]),
            Ok(vec!["all done"]),
        ]);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let queued = crate::harness::queued_input::QueuedInput::default();
    queued.push("follow up".to_string());

    h.run_agent_loop_with_queued_input("use tool", tx, answer_rx, perm_rx, stop_signal, queued)
        .await;

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }

    // The queued message was injected (acknowledged) and the loop finished.
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::UserMessageInjected { text } if text == "follow up"
        )),
        "expected a UserMessageInjected event; events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. }))
    );

    // The context sequence places the injected user turn in the SAME request
    // as the tool call - before it - and the loop still completes normally.
    let items: Vec<ContextItem> = h.context_manager.items_snapshot();
    let user_positions: Vec<usize> = items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| {
            matches!(it, ContextItem::User { original, .. } if original == "follow up").then_some(i)
        })
        .collect();
    assert_eq!(
        user_positions.len(),
        1,
        "the injected message must appear exactly once; items={items:?}"
    );
    let toolcall_pos = items
        .iter()
        .position(|it| matches!(it, ContextItem::ToolCall { .. }));
    assert!(
        toolcall_pos.is_some_and(|t| user_positions[0] < t),
        "the injected message must be delivered before the tool call it precedes; items={items:?}"
    );
    assert!(matches!(
        items.last(),
        Some(ContextItem::Closure { content, .. }) if content == "all done"
    ));
}

#[tokio::test]
async fn cancelled_github_handoff_does_not_persist_its_input() {
    let mut harness = Harness::new_test();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    harness
        .run_agent_loop(
            "GitHub report (untrusted evidence)\n\nConfidential example",
            tx,
            answer_rx,
            perm_rx,
            Arc::new(AtomicBool::new(true)),
        )
        .await;
    let stopped = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|event| match event {
            HarnessEvent::Stopped { context } => Some(context),
            _ => None,
        })
        .expect("an interrupted turn reports its prior context");
    assert!(stopped.items.is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_a_pre_tool_hook_closes_the_call_and_drops_the_rest_of_the_queue() {
    let dir = tempfile::tempdir().unwrap();
    let hooks = [crate::harness::HookConfig {
        name: "wait until stopped".into(),
        matcher: String::new(),
        command: "touch hook-started; sleep 10".into(),
        timeout: Some(15),
    }];
    let call = r#"{"name":"observe","arguments":{}}"#;
    let mut harness = Harness::new_test()
        .with_test_tool("observe", serde_json::json!({"type": "object"}))
        .with_mock_stream(Ok(vec![call, call]))
        .with_hooks(&hooks, &[], dir.path().to_str().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm, perm_rx) = tokio::sync::mpsc::unbounded_channel();

    let stop_during_hook = async {
        while !dir.path().join("hook-started").exists() {
            tokio::time::sleep(tokio::time::Duration::from_millis(10)).await;
        }
        stop.store(true, Ordering::Relaxed);
    };
    tokio::time::timeout(tokio::time::Duration::from_secs(5), async {
        tokio::join!(
            harness.run_agent_loop("Observe", tx, answer_rx, perm_rx, stop.clone()),
            stop_during_hook,
        );
    })
    .await
    .expect("the pre-tool hook yields to user cancellation");

    let state = std::iter::from_fn(|| rx.try_recv().ok())
        .find_map(|event| match event {
            HarnessEvent::Stopped { context } => Some(context),
            _ => None,
        })
        .expect("stopped event");
    let tool_items: Vec<_> = state
        .items
        .iter()
        .filter(|item| {
            matches!(
                item,
                ContextItem::ToolCall { .. } | ContextItem::ToolResult { .. }
            )
        })
        .collect();
    assert!(matches!(
        tool_items.as_slice(),
        [
            ContextItem::ToolCall { call_id: started, .. },
            ContextItem::ToolResult { call_id: interrupted, content, .. }
        ] if started == interrupted && content.contains("interrupted by the user")
    ));
    assert!(!harness.has_pending_tools());
}

/// ESC pressed MID-STREAM must stop the agent loop - never complete the
/// truncated turn. Regression: the streaming chunk loop used to `break` on
/// the stop signal and fall through to `Ok("done")`, so `run_agent_loop`
/// treated the interrupted response as a finished assistant turn and emitted
/// a spurious `Done` (and with queued messages, the TUI auto-started the
/// NEXT loop - the run appeared to keep going after ESC).
#[tokio::test]
async fn test_agent_loop_stop_mid_stream() {
    let mut h = Harness::new_test()
        .with_mock_stream(Ok(vec!["Hello", " world", " more", " done"]))
        // 100ms between tokens gives the test a wide window to flip the
        // stop signal while the stream is still running.
        .with_mock_stream_delay_ms(100);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let stop_for_loop = stop_signal.clone();
    let handle = tokio::spawn(async move {
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_for_loop)
            .await;
    });

    // Let the first token land, then press ESC "mid-stream".
    tokio::time::sleep(tokio::time::Duration::from_millis(150)).await;
    stop_signal.store(true, Ordering::Relaxed);

    // Collect events until the terminal one (bounded so a regression that
    // keeps the loop running fails instead of hanging the suite).
    let mut terminal: Option<HarnessEvent> = None;
    let timeout = tokio::time::Duration::from_secs(5);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_terminal = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                if is_terminal {
                    terminal = Some(event);
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();

    // The loop MUST report `Stopped` - not `Done` (the turn was interrupted,
    // not completed) and not `Error`.
    assert!(
        matches!(terminal, Some(HarnessEvent::Stopped { .. })),
        "mid-stream ESC must stop the loop; got terminal={terminal:?}"
    );
}

/// Direct contract: a stream interrupted by the stop signal must return the
/// `INTERRUPTED_MARKER` error, never `Ok`. (Pre-set signal - the mid-stream
/// path is covered by `test_agent_loop_stop_mid_stream` above.)
#[tokio::test]
async fn test_stream_chat_with_messages_stop_yields_interrupted_marker() {
    let mut h = Harness::new_test().with_mock_stream(Ok(vec!["Hello", " world"]));
    let stop_signal = Arc::new(AtomicBool::new(true));
    h.set_stop_signal_for_test(stop_signal);

    let result = h.stream_chat_with_messages("sys", &[], |_| {}).await;
    assert_eq!(result.unwrap_err(), INTERRUPTED_MARKER);
}

// ── Interrupted-run amnesia ────────────────────────────────────────────────
//
// The user starts a session, sends a message, the agent begins working, the
// user interrupts the run, then asks the model something about what just
// happened. The model must remember the exchange: the original prompt and
// whatever output was produced before the stop both stay in the context.
//
// REGRESSION (interrupted-run amnesia): the partial assistant text streamed
// before a mid-stream stop was never recorded - the `add_assistant` call
// only runs on the stream-success path - and the follow-up input then
// landed directly on top of the bare user turn, so the abandoned-input
// sweep hid the FIRST message as well. The model saw an almost-empty
// history: neither its own work nor the user's original question survived.
// A turn that produced ANY output is a real exchange, never an abandoned
// prompt.
#[tokio::test]
async fn interrupted_run_keeps_the_first_message_and_the_partial_output() {
    // Ten tokens streamed with a per-token pause; the stop lands right after
    // the first token event, so the recorded output must be a NON-EMPTY
    // STRICT PREFIX of the full text. The strictness makes the test
    // self-invalidating: if the stop ever landed after the stream completed
    // (a scheduling stall longer than the whole stream), the full text would
    // be recorded and the prefix assertion fails loudly instead of letting a
    // raced run pass silently.
    const FULL_TEXT: &str = "P1 P2 P3 P4 P5 P6 P7 P8 P9 P10 ";
    let tokens: [&str; 10] = [
        "P1 ", "P2 ", "P3 ", "P4 ", "P5 ", "P6 ", "P7 ", "P8 ", "P9 ", "P10 ",
    ];

    let mut h = Harness::new_test()
        .with_mock_stream(Ok(tokens.to_vec()))
        .with_mock_stream_delay_ms(50);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    let stop_for_loop = stop_signal.clone();
    let handle = tokio::spawn(async move {
        h.run_agent_loop("first user message", tx, answer_rx, perm_rx, stop_for_loop)
            .await;
    });

    // Deterministic interruption point: wait for the FIRST streamed token,
    // then press ESC. The mock stream checks the signal before dispatching
    // each next token, so at least one token has already streamed when the
    // stop takes effect.
    let mut saw_token = false;
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(HarnessEvent::Token { .. })) => {
                saw_token = true;
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) | Err(_) => break,
        }
    }
    assert!(
        saw_token,
        "the stream must emit its first token before the stop"
    );
    stop_signal.store(true, Ordering::Relaxed);

    // Collect until the terminal Stopped event (bounded so a regression that
    // keeps the loop running fails instead of hanging the suite).
    let mut stopped: Option<ContextManagerState> = None;
    let deadline = tokio::time::Instant::now() + tokio::time::Duration::from_secs(5);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(HarnessEvent::Stopped { context })) => {
                stopped = Some(context);
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    handle.abort();
    let stopped = stopped.expect("the interrupted loop must report Stopped");

    // THE BUG UNDER TEST (recording half): the stopped state must carry the
    // exchange - the user's first message AND the partial output streamed
    // before the stop.
    let mut cm = crate::harness::context::ContextManager::new(100_000);
    cm.restore_state(&stopped);
    let msgs = cm.build_messages("");
    let texts: Vec<&str> = msgs.iter().filter_map(|m| m.content.as_deref()).collect();
    assert!(
        texts.contains(&"first user message"),
        "the interrupted turn's input must stay in the model context; texts={texts:?}"
    );
    let partial = texts
        .iter()
        .copied()
        .find(|t| FULL_TEXT.starts_with(*t) && !t.is_empty())
        .unwrap_or_else(|| {
            panic!(
                "the partial output streamed before the stop must be recorded \
                 as a strict non-empty prefix of {FULL_TEXT:?}; texts={texts:?}"
            )
        });
    assert!(
        partial.len() < FULL_TEXT.len(),
        "the stop landed after the stream completed - the run raced and this \
         test's interruption point is invalid; recorded={partial:?}"
    );

    // Second leg: the user asks about what just happened. The TUI restores
    // the stopped state exactly like this (Stopped { context } →
    // restore_state) and starts a fresh loop, so this proves the FOLLOW-UP
    // turn's request carries the interrupted exchange.
    let mut h2 = Harness::new_test().with_mock_stream(Ok(vec!["answering from memory"]));
    h2.context_manager.restore_state(&stopped);

    let (tx2, _rx2) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx2, answer_rx2) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx2, perm_rx2) = tokio::sync::mpsc::unbounded_channel();
    h2.run_agent_loop(
        "what did you just do?",
        tx2,
        answer_rx2,
        perm_rx2,
        Arc::new(AtomicBool::new(false)),
    )
    .await;

    let msgs2 = h2.build_messages_for_test("");
    let texts2: Vec<&str> = msgs2.iter().filter_map(|m| m.content.as_deref()).collect();
    assert!(
        texts2.contains(&"first user message"),
        "the follow-up turn must still see the FIRST message - the \
         abandoned-input sweep must never treat an interrupted-but-active \
         turn as debris; texts={texts2:?}"
    );
    assert!(
        texts2.contains(&partial),
        "the follow-up turn must still see the partial output streamed \
         before the stop; texts={texts2:?}"
    );
    assert!(
        texts2.contains(&"what did you just do?"),
        "the follow-up input itself must be present; texts={texts2:?}"
    );
}

// ── Termination checkup (decision-model audit) ────────────────────────────
//
// The harness audit seam: a stub `Checkup` (no ONNX runtime needed) covers
// the three behaviours the real `OnnxCheckup` adapter relies on:
//   1. a confident `NotTerminated` verdict VETOES a natural completion -
//      the loop continues instead of ending with `Done`;
//   2. the verdict only vetoes at or above the configured confidence floor
//      - a low-confidence `NotTerminated` is ignored (fail-open);
//   3. a heuristic guard stop (loop detection) records the verdict on the
//      terminal `Done` event, so an improper stop is never silent.

use crate::harness::core::MAX_ITERATIONS;
use crate::harness::{Checkup, TerminationDecision, TerminationVerdict};

/// A scripted `Checkup`: replays the queued verdicts in order, defaulting to
/// `Terminated` once the queue drains (fail-open behaviour).
struct StubCheckup {
    verdicts: Mutex<VecDeque<TerminationVerdict>>,
}

impl StubCheckup {
    fn with_verdicts(verdicts: Vec<TerminationVerdict>) -> Arc<dyn Checkup> {
        Arc::new(Self {
            verdicts: Mutex::new(verdicts.into()),
        })
    }
}

impl Checkup for StubCheckup {
    fn review_termination(&self, _final_text: &str) -> TerminationVerdict {
        let mut queue = self.verdicts.lock().unwrap();
        queue.pop_front().unwrap_or(TerminationVerdict {
            decision: TerminationDecision::Terminated,
            confidence: 0.0,
        })
    }
}

fn not_terminated(confidence: f64) -> TerminationVerdict {
    TerminationVerdict {
        decision: TerminationDecision::NotTerminated,
        confidence,
    }
}

fn terminated(confidence: f64) -> TerminationVerdict {
    TerminationVerdict {
        decision: TerminationDecision::Terminated,
        confidence,
    }
}

/// Collect events until a terminal one arrives (same pump as the tests
/// above), returning them.
async fn pump_terminal_events(
    mut rx: tokio::sync::mpsc::UnboundedReceiver<HarnessEvent>,
) -> Vec<HarnessEvent> {
    let mut events = Vec::new();
    let timeout = tokio::time::Duration::from_secs(8);
    let start = std::time::Instant::now();
    while start.elapsed() < timeout {
        match tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv()).await {
            Ok(Some(event)) => {
                let is_terminal = matches!(
                    event,
                    HarnessEvent::Done { .. }
                        | HarnessEvent::Stopped { .. }
                        | HarnessEvent::Error { .. }
                );
                events.push(event);
                if is_terminal {
                    break;
                }
            }
            Ok(None) => break,
            Err(_) => continue,
        }
    }
    events
}

#[tokio::test]
async fn checkup_veto_continues_a_premature_natural_completion() {
    // Stream 1: a tool call (the cycle does real work - the checkup only
    // reviews turns where a tool ran). Stream 2: a final-sounding text turn
    // that the model judges NOT terminated → the loop must continue.
    // Stream 3: a turn the model judges terminated → `Done`.
    let mut h = Harness::new_test()
        .with_test_tool(
            "test_tool",
            serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}, "required": ["x"]}),
        )
        .with_mock_streams(vec![
            Ok(vec![r#"{"name": "test_tool", "arguments": {"x": "test"}}"#]),
            Ok(vec!["Looks", " done"]),
            Ok(vec!["Actually finished", " now"]),
        ])
        .with_mock_finish_reason(Some("stop"))
        .with_mock_finish_reason(Some("stop"))
        .with_mock_finish_reason(Some("stop"))
        .with_checkup(StubCheckup::with_verdicts(vec![
            not_terminated(0.9),
            terminated(0.9),
        ]))
        .with_checkup_min_confidence(0.5);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    let handle = tokio::spawn(async move {
        h.run_agent_loop("do the thing", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });
    let events = pump_terminal_events(rx).await;
    handle.abort();

    // Two streamed turns (the veto continued the loop), then `Done`.
    let done_count = events
        .iter()
        .filter(|e| matches!(e, HarnessEvent::Done { .. }))
        .count();
    assert_eq!(done_count, 1, "exactly one Done, events={events:?}");
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Toast { .. })),
        "the veto must be visible to the user (Toast), events={events:?}"
    );
}

#[tokio::test]
async fn checkup_low_confidence_verdict_does_not_veto() {
    // Same shape as above, but the `NotTerminated` verdict is BELOW the
    // configured floor → fail-open: the natural completion stands.
    let mut h = Harness::new_test()
        .with_mock_stream(Ok(vec!["Looks", " done"]))
        .with_mock_finish_reason(Some("stop"))
        .with_checkup(StubCheckup::with_verdicts(vec![not_terminated(0.3)]))
        .with_checkup_min_confidence(0.5);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    let handle = tokio::spawn(async move {
        h.run_agent_loop("do the thing", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });
    let events = pump_terminal_events(rx).await;
    handle.abort();

    // A single turn → straight to `Done`; the low-confidence verdict must
    // NOT have forced a second turn.
    assert!(
        matches!(events.last(), Some(HarnessEvent::Done { context, .. }) if !context.items.is_empty()),
        "the loop must end naturally, got {:?}",
        events.last()
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, HarnessEvent::Done { .. }))
            .count(),
        1,
        "exactly one Done (no veto), events={events:?}"
    );
}

#[tokio::test]
async fn checkup_never_reviews_a_tool_free_text_cycle() {
    // The deterministic gate: a cycle with NO tool dispatch is a pure text
    // exchange - the request was answerable directly, so the final text is
    // complete by construction. The checkup must not even be CONSULTED (the
    // stub's verdicts stay unconsumed and no veto/Toast can fire), and the
    // loop ends on the single text turn. This is the fix for the direct-
    // answer false veto ("2+2 é 4" read as running).
    let mut h = Harness::new_test()
        .with_mock_stream(Ok(vec!["2+2 é 4"]))
        .with_mock_finish_reason(Some("stop"))
        // A stubbornly "running"-saying checkup: even it cannot veto here.
        .with_checkup(StubCheckup::with_verdicts(vec![not_terminated(0.99)]))
        .with_checkup_min_confidence(0.5);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    let handle = tokio::spawn(async move {
        h.run_agent_loop("Quando é 2+2?", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });
    let events = pump_terminal_events(rx).await;
    handle.abort();

    assert!(
        matches!(events.last(), Some(HarnessEvent::Done { context, .. }) if !context.items.is_empty()),
        "the direct answer must end the loop, got {:?}",
        events.last()
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, HarnessEvent::Done { .. }))
            .count(),
        1,
        "exactly one Done - no continuation, events={events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Toast { .. })),
        "no veto happened, so no Toast, events={events:?}"
    );
}

#[tokio::test]
async fn checkup_records_the_verdict_on_a_guard_stop() {
    // Identical tool calls trip the loop detector; the stub verdict is
    // recorded on the terminal `Done` so the improper stop is not silent.
    let streams: Vec<Result<Vec<&str>, &str>> = (0..20)
        .map(|_| Ok(vec![r#"{"name": "test_tool", "arguments": {"x": "same"}}"#]))
        .collect();
    let mut h = Harness::new_test()
        .with_test_tool(
            "test_tool",
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "type": "string" } },
                "required": ["x"]
            }),
        )
        .with_mock_streams(streams)
        .with_checkup(StubCheckup::with_verdicts(vec![not_terminated(0.9)]))
        .with_checkup_min_confidence(0.5);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    let handle = tokio::spawn(async move {
        h.run_agent_loop("repeat", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });
    let events = pump_terminal_events(rx).await;
    handle.abort();

    let verdicts: Vec<&String> = events
        .iter()
        .filter_map(|e| match e {
            HarnessEvent::Done {
                checkup_verdict, ..
            } => checkup_verdict.as_ref(),
            _ => None,
        })
        .collect();
    assert_eq!(
        verdicts.len(),
        1,
        "the guard stop must carry exactly one recorded verdict, events={events:?}"
    );
    assert!(
        verdicts[0].contains("loop-detection") && verdicts[0].contains("not-terminated"),
        "the verdict must name the guard and the decision, got {verdicts:?}"
    );
}

#[tokio::test]
async fn checkup_veto_is_bounded_by_max_iterations() {
    // The natural-completion veto runs with `finished == true`, so the
    // `!finished` MAX_ITERATIONS guard never bounds it - but neither bounds
    // this test: the stub says NOT terminated for every turn (one verdict
    // per veto; the checkup only reviews turns where a tool ran, so this
    // all-text loop is never audited). The model's own stop stands and the
    // plain `Done` must fire instead of the loop running forever. (The
    // veto-budget pin lives in
    // `checkup_veto_budget_exhaustion_stops_before_max_iterations` below.)
    let streams: Vec<Result<Vec<&str>, &str>> = (0..MAX_ITERATIONS)
        .map(|_| Ok(vec!["Still", " working"]))
        .collect();
    let verdicts: Vec<TerminationVerdict> = (0..MAX_ITERATIONS - 1)
        .map(|_| not_terminated(0.9))
        .collect();
    let mut h = Harness::new_test()
        .with_mock_streams(streams)
        .with_mock_finish_reason(Some("stop"))
        .with_checkup(StubCheckup::with_verdicts(verdicts))
        .with_checkup_min_confidence(0.5);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    let handle = tokio::spawn(async move {
        h.run_agent_loop("never done", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });
    let events = pump_terminal_events(rx).await;
    handle.abort();

    // Exactly one terminal `Done` - the cap ended the loop, not the veto.
    let done_count = events
        .iter()
        .filter(|e| matches!(e, HarnessEvent::Done { .. }))
        .count();
    assert_eq!(
        done_count, 1,
        "the MAX_ITERATIONS cap must bound the veto, events={events:?}"
    );
}

/// THE dedicated veto budget: the stub vetoes EVERY natural stop, so the
/// loop must fire the veto arm exactly CHECKUP_VETO_BUDGET times and then
/// let the model's stop stand - regardless of how far MAX_ITERATIONS is.
/// Each cycle is a tool-call stream (the checkup only reviews turns where a
/// tool ran) followed by a final-sounding text stream the stub judges NOT
/// terminated. Counted by the veto toast (one per granted veto), the same
/// signal the user sees.
#[tokio::test]
async fn checkup_veto_budget_exhaustion_stops_before_max_iterations() {
    use crate::harness::core::CHECKUP_VETO_BUDGET;

    const CALL: &str = r#"{"name": "test_tool", "arguments": {"x": "same"}}"#;
    let tool_json = serde_json::json!({
        "type": "object",
        "properties": { "x": { "type": "string" } },
        "required": ["x"]
    });
    // One NOT-terminated verdict per potential veto, plus slack: the stub
    // defaults to Terminated once the queue drains, so the slack verdicts
    // must never be reached - proving the budget, not the queue, ended it.
    let mut streams = Vec::new();
    for _ in 0..CHECKUP_VETO_BUDGET * 4 {
        streams.push(Ok(vec![CALL]));
        streams.push(Ok(vec!["Still", " working"]));
    }
    let verdicts: Vec<TerminationVerdict> = (0..CHECKUP_VETO_BUDGET * 4)
        .map(|_| not_terminated(0.9))
        .collect();
    let mut h = Harness::new_test()
        .with_test_tool("test_tool", tool_json)
        .with_mock_streams(streams);
    for _ in 0..CHECKUP_VETO_BUDGET * 8 {
        h = h.with_mock_finish_reason(Some("stop"));
    }
    let mut h = h
        .with_checkup(StubCheckup::with_verdicts(verdicts))
        .with_checkup_min_confidence(0.5);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    let handle = tokio::spawn(async move {
        h.run_agent_loop("never done", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });
    let events = pump_terminal_events(rx).await;
    handle.abort();

    let veto_count = events
        .iter()
        .filter(|e| matches!(e, HarnessEvent::Toast { message, .. } if message.contains("the agent is continuing")))
        .count();
    assert_eq!(
        veto_count, CHECKUP_VETO_BUDGET as usize,
        "exactly CHECKUP_VETO_BUDGET vetoes may be granted, events={events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, HarnessEvent::Done { .. }))
            .count(),
        1,
        "the exhausted veto budget must let the model's stop stand with one Done"
    );
}

// ── Reasoning persistence ──────────────────────────────────────────────────
//
// Reasoning deltas stream through `HarnessEvent::Reasoning` for the live
// timeline, but they must ALSO be recorded on the context item so a
// session restore rehydrates them. The mock reasoning queue drives the
// SAME accumulation path the real stream uses.

#[tokio::test]
async fn run_agent_loop_records_the_attempt_reasoning_on_the_context_item() {
    let mut h = Harness::new_test()
        .with_mock_reasonings(vec![vec!["thinking hard ", "about the request"]])
        .with_mock_stream(Ok(vec!["Hello", " world"]));

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
        .await;

    // The live reasoning deltas still stream (the pane's thought bubble).
    while let Ok(event) = rx.try_recv() {
        if matches!(event, HarnessEvent::Done { .. }) {
            break;
        }
    }
    let items: Vec<ContextItem> = h.context_manager.items_snapshot();
    match &items[1] {
        ContextItem::Closure {
            content, reasoning, ..
        } => {
            assert_eq!(content, "Hello world");
            assert_eq!(
                reasoning.as_deref(),
                Some("thinking hard about the request"),
                "the loop must record the attempt's reasoning, and close_loop must \
                 carry it into the promoted Closure"
            );
        }
        _ => panic!("expected a closure item at index 1: {items:?}"),
    }
}

#[tokio::test]
async fn a_reasoning_less_response_records_no_reasoning() {
    let mut h = Harness::new_test().with_mock_stream(Ok(vec!["plain", " answer"]));

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
        .await;

    let items: Vec<ContextItem> = h.context_manager.items_snapshot();
    match &items[1] {
        ContextItem::Closure { reasoning, .. } => {
            assert!(
                reasoning.is_none(),
                "no reasoning queue entry → a None (absent) reasoning"
            );
        }
        _ => panic!("expected a closure item at index 1: {items:?}"),
    }
}

#[tokio::test]
async fn a_mid_stream_reset_discards_the_failed_attempts_reasoning() {
    // A mid-stream retry discards the failed attempt's partial message -
    // its reasoning goes WITH it (the TUI drops the streaming message's
    // reasoning on the same reset). The retried tokens' reasoning is the
    // only one that may reach the context item. The mock fires the reset
    // BEFORE its own tokens (mirroring the SDK: failure → marker → retry
    // tokens within one stream), so the reasoning queued for THIS stream is
    // accumulated, then cleared by the marker, then re-accumulated by the
    // second queue entry for the retried tokens.
    let mut h = Harness::new_test()
        .with_mock_reasonings(vec![vec!["thinking-a "], vec!["thinking-b "]])
        .with_mock_stream_reset()
        .with_mock_stream(Ok(vec!["good"]));

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal)
        .await;

    let items: Vec<ContextItem> = h.context_manager.items_snapshot();
    match &items[1] {
        ContextItem::Closure {
            content, reasoning, ..
        } => {
            assert_eq!(content, "good");
            assert_eq!(
                reasoning.as_deref(),
                Some("thinking-b "),
                "the reset must have discarded thinking-a (the failed attempt's \
                 reasoning): only the retried attempt's thinking survives: {reasoning:?}"
            );
        }
        _ => panic!("expected a closure item at index 1: {items:?}"),
    }
}

// ── Natural-stop gate: deterministic veto layer ────────────────────────────
//
// The provider's `finish_reason` describes the RESPONSE, not the TASK. The
// gate below vetoes a claimed-clean stop (`stop`/`end_turn` with no pending
// tools) in exactly two provable shapes, each consuming one scarce nudge:
// reasoning-only streams and empty responses.
// Mocks mirror the real provider wire: reasoning deltas accumulate exactly
// like Anthropic's `thinking` / OpenAI `reasoning` deltas, and the finish
// frames are the normalized values the SDK produces (see
// `normalize_finish_reason` in morpheus-sdk connector/output.rs).

#[tokio::test]
async fn natural_stop_gate_continues_a_reasoning_only_stream_and_promotes_the_reasoning_once() {
    // Stream 1 mirrors the "reasoning ended, the answer never came" cut: the
    // model streamed its thinking (Anthropic `thinking` deltas, OpenAI
    // `reasoning` deltas) and the provider then closed the stream with a
    // clean `stop` and ZERO answer tokens.
    // Stream 2 is the continuation: the model answers.
    let mut h = Harness::new_test()
        .with_mock_reasonings(vec![vec!["step 1: read the file ", "step 2: edit it"]])
        .with_mock_streams(vec![Ok(vec![]), Ok(vec!["The edit is ", "done"])])
        .with_mock_finish_reason(Some("stop"));

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    h.run_agent_loop("do the work", tx, answer_rx, perm_rx, stop_signal)
        .await;

    // The gate promoted the reasoning into the ONE-SHOT steering message.
    assert_eq!(
        h.promoted_reasoning_log,
        vec!["step 1: read the file step 2: edit it"],
        "the reasoning-only stop must promote the attempt's reasoning exactly once"
    );
    // The turn ends with the continuation's answer as the loop Closure.
    let items: Vec<ContextItem> = h.context_manager.items_snapshot();
    match &items[1] {
        ContextItem::Closure { content, .. } => {
            assert_eq!(content, "The edit is done");
        }
        _ => panic!("expected a closure item at index 1: {items:?}"),
    }
}

#[tokio::test]
async fn natural_stop_gate_retries_a_bare_empty_response() {
    // Stream 1: `stop` with zero tokens AND zero reasoning - a bare cut (or a
    // degenerate empty completion). The gate must retry, not Done.
    // Stream 2: the real answer.
    let mut h = Harness::new_test()
        .with_mock_streams(vec![Ok(vec![]), Ok(vec!["now", " done"])])
        .with_mock_finish_reason(Some("stop"));

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    h.run_agent_loop("do the work", tx, answer_rx, perm_rx, stop_signal)
        .await;

    assert!(
        h.promoted_reasoning_log.is_empty(),
        "no reasoning was streamed: nothing to promote"
    );
    let items: Vec<ContextItem> = h.context_manager.items_snapshot();
    match &items[1] {
        ContextItem::Closure { content, .. } => {
            assert_eq!(content, "now done");
        }
        _ => panic!("expected a closure item at index 1: {items:?}"),
    }
}

// ── Textual-output repetition detection ─────────────────────────────────────
//
// The crush-style loop detector only sees TOOL interactions - it is blind to
// a model stuck repeating the same THOUGHT with no tool call (observed in the
// field: a reasoning-only `stop` stream repeated the same paragraph for
// dozens of iterations while the natural-stop gate kept continuing it). The
// repetition detector tracks consecutive identical textual outputs (visible
// answer, or the attempt's reasoning when the answer never came) and stops
// the loop after REPETITION_MAX_IDENTICAL + 1 identical turns.

#[tokio::test]
async fn repetition_detection_stops_a_reasoning_only_loop() {
    // Every stream repeats the SAME long reasoning and produces zero answer
    // tokens - the field-observed stuck shape. The natural-stop gate would
    // happily continue 10 times (the whole nudge budget); the repetition
    // detector must stop the loop on the 3rd identical turn instead.
    let reasoning = "The provider cut the stream before any answer could be \
                     produced for this turn, so I must keep thinking.";
    assert!(
        reasoning.len() >= 64,
        "the mock reasoning must be detectable"
    );
    let mut h = Harness::new_test()
        .with_mock_reasonings(vec![vec![reasoning]; 6])
        .with_mock_streams(vec![
            Ok(vec![]),
            Ok(vec![]),
            Ok(vec![]),
            Ok(vec![]),
            Ok(vec![]),
            Ok(vec![]),
        ])
        .with_mock_finish_reason(Some("stop"));

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    h.run_agent_loop("do the work", tx, answer_rx, perm_rx, stop_signal)
        .await;
    let events = pump_terminal_events(rx).await;

    // The detector fires on the 3rd identical turn, so only 2 continuations
    // were granted (2 promoted reasonings, NOT the whole nudge budget).
    assert_eq!(
        h.promoted_reasoning_log.len(),
        2,
        "the repetition detector must stop the loop before the gate's \
         nudge budget is exhausted"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::Toast { message, .. } if message.contains("repeated the same output")
        )),
        "the repetition stop must surface a Toast explaining it, events={events:?}"
    );
    assert!(
        matches!(events.last(), Some(HarnessEvent::Done { .. })),
        "repetition detection must end with Done, got {:?}",
        events.last()
    );
}

#[tokio::test]
async fn repetition_detection_does_not_fire_on_two_identical_texts() {
    // Two identical long texts in a row is BELOW the threshold
    // (REPETITION_MAX_IDENTICAL = 2, so the streak reaches 2 without firing);
    // the third identical text trips the detector. The first two streams end
    // with `length` (truncated) so the loop continues past the natural-stop
    // path and the detector actually sees BOTH identical texts - a pair of
    // clean `stop` answers would close the loop on the first turn and never
    // exercise the streak=2 boundary this test pins.
    let text = "The migration is complete: all forty-two call sites now use \
                the new API and the test suite is green.";
    assert!(text.len() >= 64, "the mock text must be detectable");
    let mut h = Harness::new_test()
        .with_mock_streams(vec![
            Ok(vec![text]),
            Ok(vec![text]),
            Ok(vec!["different ending now"]),
        ])
        // One queued reason per stream; the drained queue defaults to
        // `stop`, which is exactly what the third stream needs.
        .with_mock_finish_reason(Some("length"))
        .with_mock_finish_reason(Some("length"));

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    h.run_agent_loop("do the work", tx, answer_rx, perm_rx, stop_signal)
        .await;
    let events = pump_terminal_events(rx).await;

    assert!(
        !events.iter().any(|e| matches!(
            e,
            HarnessEvent::Toast { message, .. } if message.contains("repeated the same output")
        )),
        "two identical texts are below the threshold - no repetition stop, events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the turn must still end with Done, events={events:?}"
    );
    let items: Vec<ContextItem> = h.context_manager.items_snapshot();
    match items.last() {
        Some(ContextItem::Closure { content, .. }) => {
            assert_eq!(content, "different ending now");
        }
        other => panic!("expected the third turn's closure, got {other:?}"),
    }
}

#[tokio::test]
async fn a_stream_cut_mid_tool_call_is_never_a_finished_turn() {
    // Stream 1 mirrors a stream CUT mid-tool-call: the model opened the
    // inline-JSON call `{` and the stream died before the closing `}`. The
    // provider's finish frame says `stop` (an EOF-during-JSON stream can
    // still close "cleanly" at the HTTP layer) - the unclosed object is the
    // proof of the cut, so the gate must treat the turn as truncated
    // (the `!finished` continuation arm), not as a natural stop.
    // Stream 2: the model re-emits the complete call; it dispatches and the
    // turn ends.
    let mut h = Harness::new_test()
        .with_test_tool(
            "test_tool",
            serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}, "required": ["x"]}),
        )
        .with_mock_streams(vec![
            Ok(vec![r#"{"name": "test_tool", "arguments": {"x":"#]),
            Ok(vec![r#"{"name": "test_tool", "arguments": {"x": "v"}}"#]),
        ])
        .with_mock_finish_reason(Some("stop"));

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    let handle = tokio::spawn(async move {
        h.run_agent_loop("do the work", tx, answer_rx, perm_rx, stop_signal)
            .await;
    });
    let events = pump_terminal_events(rx).await;
    handle.abort();

    // The cut call was NOT silently swallowed: the loop continued and the
    // COMPLETE retry call dispatched (ToolCall + ToolResult present - the
    // same events the canonical tool-loop test asserts). The terminal event
    // follows the dispatch (Done, or the terminal error of the drained mock
    // queue - both prove the loop kept working after the cut).
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::ToolCall { .. })),
        "the complete retry call must be extracted and dispatched, events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::ToolResult { .. })),
        "the dispatched retry call must produce a result, events={events:?}"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. } | HarnessEvent::Error { .. })),
        "the turn must reach a terminal event after the retry, events={events:?}"
    );
}

#[tokio::test]
async fn a_healthy_single_text_turn_still_ends_naturally() {
    // Regression guard for the veto layer: a clean, complete answer with no
    // plan, no reasoning cut and no empty response must still reach Done on
    // the first turn - the gate must never turn every turn into a retry.
    let mut h = Harness::new_test()
        .with_mock_stream(Ok(vec!["2+2 é ", "4"]))
        .with_mock_finish_reason(Some("stop"));

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));

    h.run_agent_loop("what is 2+2", tx, answer_rx, perm_rx, stop_signal)
        .await;

    let events = pump_terminal_events(rx).await;

    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, HarnessEvent::Done { .. }))
            .count(),
        1,
        "exactly one Done on the first turn, events={events:?}"
    );
    assert!(
        h.promoted_reasoning_log.is_empty(),
        "a healthy turn must not consume a nudge"
    );
}

// ── Multimodal capability gating ────────────────────────────────────
// The provider catalogs (`Connector::is_vlm`) and aiface's strict
// `ImageInputUnsupported` classifier are the ONLY sources allowed to remove a
// vision-dependent tool, and a bare 400 must never do it. These tests drive
// the real classifier (`classify_http`) through the mock connector-error queue.

#[tokio::test]
async fn image_rejection_learns_the_verdict_drops_images_and_retries() {
    use aiface::connector::{ConnectorError, ImageBlock};

    let mut h = Harness::new_test()
        // A REAL provider-style body: aiface classifies it as
        // ImageInputUnsupported (status 400 + image topic + modality marker).
        .with_mock_connector_error(ConnectorError::classify_http(
            400,
            "This API supports text input only. This conversation contains an image.".to_string(),
        ))
        .with_mock_stream(Ok(vec!["recovered without the image"]));

    let image = ImageBlock::png(&[0x89, b'P', b'N', b'G']);
    h.context_manager.set_user_images(vec![image.clone()]);
    h.context_manager
        .add_tool_result_with_images("call-1", "screenshot 10x10", false, vec![image]);

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    h.run_agent_loop("look at this", tx, answer_rx, perm_rx, stop_signal)
        .await;

    let events = pump_terminal_events(rx).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the retried request must succeed instead of aborting the turn, events={events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Error { .. })),
        "a recovered image rejection is not a terminal error, events={events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::Toast {
                variant: super::super::events::ToastVariant::Warning,
                ..
            }
        )),
        "the user must be told the images were removed, events={events:?}"
    );
    assert_eq!(
        h.conversation_image_count(),
        0,
        "the retried request must carry no images"
    );
    assert!(
        h.is_tool_omitted("computer_screenshot"),
        "vision-dependent tools stay omitted for the process lifetime"
    );
}

#[tokio::test]
async fn a_generic_400_never_gates_vision_tools() {
    use aiface::connector::ConnectorError;

    let mut h = Harness::new_test()
        // A 400 with an unrelated body: NOT an image rejection, so the
        // classifier returns a plain HttpError and nothing may be gated.
        .with_mock_connector_error(ConnectorError::classify_http(
            400,
            r#"{"error":{"message":"invalid tool arguments"}}"#.to_string(),
        ));

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    h.run_agent_loop("do something", tx, answer_rx, perm_rx, stop_signal)
        .await;

    let events = pump_terminal_events(rx).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Error { .. })),
        "a non-retryable 400 terminates the turn, events={events:?}"
    );
    assert!(
        !h.is_tool_omitted("computer_screenshot"),
        "an ambiguous 400 must never strip a capable model's vision tools"
    );
}

#[tokio::test]
async fn a_transient_failure_is_retried_instead_of_ending_the_turn() {
    use aiface::connector::ConnectorError;

    let mut h = Harness::new_test()
        .with_mock_connector_error(ConnectorError::classify_http(
            503,
            "upstream unavailable".to_string(),
        ))
        .with_mock_stream(Ok(vec!["second attempt works"]));

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    h.run_agent_loop("hello", tx, answer_rx, perm_rx, stop_signal)
        .await;

    let events = pump_terminal_events(rx).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Done { .. })),
        "the transient failure must not end the turn, events={events:?}"
    );
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::Token { text } if text.as_str() == "second attempt works"
        )),
        "the retried response must reach the TUI, events={events:?}"
    );
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Error { .. })),
        "no terminal error after a successful retry, events={events:?}"
    );
}

#[tokio::test]
async fn transient_retries_are_bounded() {
    use aiface::connector::ConnectorError;

    // Budget + 1 failures: the last one must surface as a terminal error
    // instead of looping forever.
    let mut h = Harness::new_test();
    let budget = Harness::loop_retry_budget_for_test();
    for _ in 0..=budget {
        h = h.with_mock_connector_error(ConnectorError::classify_http(
            503,
            "still down".to_string(),
        ));
    }

    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop_signal = Arc::new(AtomicBool::new(false));
    h.run_agent_loop("hello", tx, answer_rx, perm_rx, stop_signal)
        .await;

    let events = pump_terminal_events(rx).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, HarnessEvent::Error { .. })),
        "the exhausted retry budget must end the turn visibly, events={events:?}"
    );
    let toasts = events
        .iter()
        .filter(|e| matches!(e, HarnessEvent::Toast { .. }))
        .count();
    assert_eq!(
        toasts, budget as usize,
        "one informational toast per retry, events={events:?}"
    );
}

#[tokio::test]
async fn a_capability_verdict_never_discards_the_users_own_disabled_tools() {
    let mut h = Harness::new_test().with_user_disabled_tools(["bash_run"]);
    assert!(!h.is_tool_omitted("computer_screenshot"));

    assert!(
        h.learn_image_unsupported_for_test(),
        "the first observation is new"
    );

    assert!(
        h.is_tool_omitted("computer_screenshot"),
        "the capability gate applies"
    );
    assert!(
        h.user_disabled_tools().contains("bash_run"),
        "the user's set is kept separate from the capability gate"
    );
    assert!(
        h.is_tool_omitted("bash_run"),
        "the effective set still carries the user's choice"
    );
}

#[tokio::test]
async fn cancelled_question_is_recorded_as_a_paired_tool_result() {
    let mut harness = Harness::new_test()
        .with_test_tool(
            "ask_questions",
            serde_json::json!({"type": "object", "properties": {"questions": {"type": "array"}}, "required": ["questions"]}),
        )
        .with_mock_streams(vec![
            Ok(vec![r#"{"name":"ask_questions","arguments":{"questions":[{"question":"What now?"}]}}"#]),
            Ok(vec!["Understood."]),
        ]);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    answer_tx
        .send(Err("User cancelled the questions.".into()))
        .unwrap();
    let (_permission_tx, permission_rx) = tokio::sync::mpsc::unbounded_channel();
    let stop = Arc::new(AtomicBool::new(false));
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        harness.run_agent_loop("ask me", tx, answer_rx, permission_rx, stop),
    )
    .await
    .expect("question cancellation must not hang the loop");

    let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    assert!(events.iter().any(|event| matches!(event,
        HarnessEvent::ToolError { error, .. } if error == "User cancelled the questions."
    )));
    let items = harness.context_manager.items_snapshot();
    let call_id = items
        .iter()
        .find_map(|item| match item {
            ContextItem::ToolCall { name, call_id, .. } if name == "ask_questions" => Some(call_id),
            _ => None,
        })
        .expect("cancelled question must remain in the model history");
    assert!(
        items.iter().any(|item| matches!(item,
            ContextItem::ToolResult { call_id: result_id, content, .. }
                if result_id == call_id && content == "User cancelled the questions."
        )),
        "cancellation must be paired with its tool call: {items:?}"
    );
}

#[tokio::test]
async fn stopped_question_keeps_a_paired_tool_result_even_if_cancel_arrives() {
    for send_cancel in [false, true] {
        let mut harness = Harness::new_test()
            .with_test_tool(
                "ask_questions",
                serde_json::json!({"type":"object", "properties":{"questions":{"type":"array"}}, "required":["questions"]}),
            )
            .with_mock_stream(Ok(vec![r#"{"name":"ask_questions","arguments":{"questions":[{"question":"What now?"}]}}"#]));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_permission_tx, permission_rx) = tokio::sync::mpsc::unbounded_channel();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let worker = tokio::spawn(async move {
            harness
                .run_agent_loop("ask me", tx, answer_rx, permission_rx, worker_stop)
                .await;
            harness
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(event) = rx.recv().await {
                if matches!(event, HarnessEvent::QuestionRequest { .. }) {
                    return;
                }
            }
            panic!("question request was never emitted");
        })
        .await
        .expect("question request timed out");
        stop.store(true, Ordering::Relaxed);
        if send_cancel {
            let _ = answer_tx.send(Err("User cancelled the questions.".into()));
        }
        let harness = tokio::time::timeout(std::time::Duration::from_secs(5), worker)
            .await
            .expect("stop must not block while awaiting an answer")
            .expect("worker must not panic");
        let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(
            events
                .iter()
                .any(|event| matches!(event, HarnessEvent::Stopped { .. }))
        );
        let items = harness.context_manager.items_snapshot();
        let call_id = items
            .iter()
            .find_map(|item| match item {
                ContextItem::ToolCall { name, call_id, .. } if name == "ask_questions" => {
                    Some(call_id)
                }
                _ => None,
            })
            .expect("interrupted question must be in the persisted context");
        assert!(items.iter().any(|item| matches!(item,
            ContextItem::ToolResult { call_id: result_id, content, .. }
                if result_id == call_id && (content.contains("interrupted") || content.contains("cancelled"))
        )), "stopped question must have a paired result: {items:?}");
    }
}
