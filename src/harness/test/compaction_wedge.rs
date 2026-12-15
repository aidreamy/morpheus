//! Regression tests for automatic and manual compaction after interruption.
//!
//! A failed automatic compaction latches for the rest of the turn. Tool
//! dispatches can keep growing the context above the trigger until a new turn.
//! An already-set stop signal ends the agent turn before input ingestion or
//! automatic compaction. Manual compaction clears a stale signal on entry.
//!
//! Recovery cases drive the SDK streaming path with a local HTTP/SSE server.

use super::super::context::{ContextItem, ContextManager, RunOutcome};
use super::super::core::{Harness, INTERRUPTED_MARKER, ManualCompactionOutcome};
use super::super::events::HarnessEvent;
use crate::harness::events::LlmCompactionEvent;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Over-trigger history with nothing for the useless-chain sweep to remove,
/// so `run()` keeps demanding LLM compaction after every dispatch.
fn over_trigger_harness() -> Harness {
    let mut h = Harness::new_test();
    h.context_manager = ContextManager::new(2000); // trigger = 1600
    h = h.with_history(&[
        ("user".into(), "u ".repeat(1100)),
        ("assistant".into(), "a ".repeat(1100)),
    ]);
    h.context_manager.close_loop();
    h
}

/// A local HTTP/SSE summarizer endpoint with a delayed response.
async fn streaming_server() -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    // Drain the request HEADERS *and BODY* before answering.
                    // Stopping at the header terminator (the old logic) left
                    // the ~9 KB summarizer prompt mid-flight: the socket
                    // closed under the client, which got an RST and failed
                    // the request with "error sending request" - before the
                    // 200 ms reply window below ever mattered.
                    let header_end = bytes
                        .windows(4)
                        .position(|part| part == b"\r\n\r\n")
                        .map(|i| i + 4);
                    if let Some(end) = header_end {
                        let content_length = String::from_utf8_lossy(&bytes[..end])
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.trim()
                                    .eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())
                                    .flatten()
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + content_length {
                            break;
                        }
                    }
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => bytes.extend_from_slice(&buffer[..n]),
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"## Objective\\n- compacted\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    (address, server)
}

/// A connector pointed at the local server - the production streaming path
/// (`stream_chat_with_system_no_tools`) with no test mocks in the way.
fn local_connector(address: std::net::SocketAddr) -> aiface::connector::Connector {
    aiface::connector::Connector::new("openrouter")
        .unwrap()
        .with_base_url(format!("http://{address}/v1"))
        .with_api_key("test-only")
        .with_model("glm-5.3-flash")
        .with_tool_call_mode(aiface::connector::ToolCallMode::Inline)
}

#[tokio::test]
async fn a_pre_stopped_turn_preserves_over_budget_history() {
    let mut h = over_trigger_harness()
        .with_mock_chat(Err(INTERRUPTED_MARKER))
        .with_mock_stream(Ok(vec!["final answer"]));
    assert!(matches!(
        h.context_manager.run(),
        RunOutcome::NeedsLlmCompaction
    ));
    let before = serde_json::to_value(h.context_manager.save_state()).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();

    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        h.run_agent_loop(
            "cancelled input",
            tx,
            answer_rx,
            perm_rx,
            Arc::new(AtomicBool::new(true)),
        ),
    )
    .await
    .expect("the agent loop must terminate");

    let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok())
        .filter(|event| {
            !matches!(
                event,
                HarnessEvent::LspServers { .. } | HarnessEvent::McpStatus { .. }
            )
        })
        .collect();
    let [HarnessEvent::Stopped { context }] = events.as_slice() else {
        panic!("expected only Stopped after startup snapshots, got {events:?}");
    };
    assert!(h.mock_compaction_calls().is_empty());
    assert_eq!(serde_json::to_value(context).unwrap(), before);
    assert_eq!(
        serde_json::to_value(h.context_manager.save_state()).unwrap(),
        before
    );
}

/// PROVES the turn-level latch: once one compaction attempt failed (here the
/// silent `Interrupted` classification - e.g. ESC during the Summarizing
/// box), the 80% trigger is abandoned for the REST of the turn - even when a
/// perfectly working summarizer is queued. Repeated dispatches push the
/// budget past 100% with zero further attempts: "o budget passou dos 100%".
#[tokio::test]
async fn repro_budget_climbs_past_100pct_after_one_silent_death() {
    let mut h = over_trigger_harness();
    // First summarizer attempt fails as Interrupted; everything after would
    // succeed - but the turn is already poisoned.
    h = h
        .with_mock_chats(vec![
            Err(INTERRUPTED_MARKER),
            Ok("## Objective\n- compacted"),
            Ok("## Objective\n- compacted"),
        ])
        .with_test_tool(
            "test_tool",
            serde_json::json!({
                "type": "object",
                "properties": { "x": { "type": "string" } },
                "required": ["x"]
            }),
        );
    // Two tool dispatches follow: each pushes the total further past the
    // trigger. Without the latch, the second attempt would succeed.
    h.mock_stream_queue.push_back(Ok(vec![format!(
        r#"{{"name": "test_tool", "arguments": {{"x": "{}"}}}}"#,
        "a".repeat(4_000)
    )]));
    h.mock_stream_queue.push_back(Ok(vec![format!(
        r#"{{"name": "test_tool", "arguments": {{"x": "{}"}}}}"#,
        "b".repeat(4_000)
    )]));
    h.mock_stream_queue
        .push_back(Ok(vec!["final answer".to_string()]));

    let stop_signal = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();

    tokio::time::timeout(
        std::time::Duration::from_secs(15),
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal),
    )
    .await
    .expect("the agent loop must terminate");

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }

    // Exactly ONE summarizer call was made (the aborted one). The later
    // over-trigger dispatches - where a working summarizer was queued -
    // never ran: the turn-level latch ate them.
    assert_eq!(
        h.mock_compaction_calls().len(),
        1,
        "after one silent failure the trigger must stay dead for the turn; calls={:?}",
        h.mock_compaction_calls()
    );
    // No committed checkpoint: the budget bar keeps climbing…
    assert!(
        !h.context_manager
            .items_snapshot()
            .iter()
            .any(|item| matches!(item, ContextItem::Compaction { .. })),
        "no summary may be committed while the latch is set"
    );
    // …past 100% of the budget, exactly as reported.
    let info = h.context_manager.display_info();
    assert!(
        info.total_tokens > info.max_tokens,
        "the budget must blow past 100% (total={}, max={})",
        info.total_tokens,
        info.max_tokens
    );
    assert_eq!(
        info.budget_pct, 100,
        "the bar clamps at 100% while overflowing"
    );
    // The only compaction event is the one dead call (Failed) - nothing
    // ongoing explains the climbing budget.
    let failures = events
        .iter()
        .filter(|e| {
            matches!(
                e,
                HarnessEvent::LlmCompaction {
                    event: LlmCompactionEvent::Failed
                }
            )
        })
        .count();
    assert_eq!(
        failures, 1,
        "one dead attempt, then silence; events={events:?}"
    );
}

/// PROVES the `/compact` fix: even with the TUI's shared stop flag still
/// set from an earlier ESC, `compact_on_demand` now clears it before the
/// summarizer's pre-connect race, so the manual pass reaches the real SDK
/// streaming path and commits the checkpoint. "Ao tentar forçar a
/// sumarização usando o /compact, a sumarização não funcionava" - agora
/// funciona na primeira tentativa, sem depender do chamador ter limpado.
#[tokio::test]
async fn fixed_compact_on_demand_clears_the_wedged_flag() {
    let (address, server) = streaming_server().await;
    let mut h = over_trigger_harness();
    h = h.with_connector(local_connector(address));
    h = h.with_mock_stream(Ok(vec!["final answer"]));

    // The TUI's shared flag - still set from the ESC wedge. The TUI clears
    // its copy in `start_manual_compaction`; this test passes it NOT cleared
    // to pin the harness-side half of the contract on its own.
    let stop_signal = Arc::new(AtomicBool::new(true));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        h.compact_on_demand(&tx, stop_signal),
    )
    .await
    .expect("compact_on_demand must terminate");
    server.abort();

    // The slash command succeeds despite the wedged flag…
    assert_eq!(outcome, ManualCompactionOutcome::Compacted);
    // …and the summarizer reached the real endpoint and committed the
    // checkpoint.
    assert!(
        h.context_manager
            .items_snapshot()
            .iter()
            .any(|item| matches!(item, ContextItem::Compaction { .. })),
        "the manual pass must survive a flag wedged by an earlier ESC"
    );
    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Finished
            }
        )),
        "the manual pass reports its completed call; events={events:?}"
    );
    assert!(
        h.context_manager.display_info().budget_pct < 80,
        "the budget drops back under the trigger"
    );
}

/// PROVES the reboot is what revives the mechanism: a FRESH flag (what an
/// app restart produces) makes the very same over-trigger history compact
/// successfully through the same real streaming path. The wedge was never
/// about the context or the model - it was the orphaned process-global flag.
#[tokio::test]
async fn repro_fresh_flag_after_reboot_revives_summarization() {
    let (address, server) = streaming_server().await;
    let mut h = over_trigger_harness();
    h = h.with_connector(local_connector(address));
    h = h.with_mock_stream(Ok(vec!["final answer"]));

    // The reboot: a brand-new flag, cleared - exactly what a process restart
    // hands the next turn.
    let stop_signal = Arc::new(AtomicBool::new(false));
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();

    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_signal),
    )
    .await
    .expect("the agent loop must terminate");

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    server.abort();

    // The summarizer ran against the real endpoint and committed the
    // checkpoint.
    assert!(
        events.iter().any(|e| matches!(
            e,
            HarnessEvent::LlmCompaction {
                event: LlmCompactionEvent::Finished
            }
        )),
        "the compaction completes; events={events:?}"
    );
    assert!(
        h.context_manager
            .items_snapshot()
            .iter()
            .any(|item| matches!(item, ContextItem::Compaction { .. })),
        "the checkpoint is committed after the reboot-equivalent fresh start"
    );
    assert!(
        h.context_manager.display_info().budget_pct < 80,
        "the budget drops back under the trigger"
    );
}
