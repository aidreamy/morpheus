//! The internal sub-agent: a nested full harness running on its own thread,
//! bridging events to the parent's ToolOutput stream.

use std::sync::atomic::Ordering;

use super::{Harness, INSTRUCTIONS_SUBAGENT, Mode, SUBAGENT_BLOCKED_TOOLS, background};

impl Harness {
    /// Spawn a worker on a dedicated thread because its harness owns a
    /// non-Send MCP manager. The task ID is also the owner of its children.
    #[allow(clippy::unwrap_used)]
    pub(super) fn run_internal_subagent(
        &self,
        input: String,
        is_review: bool,
        task: background::RegisteredTask,
        call_ref: Option<String>,
    ) -> String {
        // The sub-agent cannot ask the user questions, capture the live
        // terminal, or stop the loop on its own (it must end with a written
        // report - see SUBAGENT_BLOCKED_TOOLS); those tools are disabled so
        // the model never sees them.
        let mut disabled = self.disabled_tools.clone();
        disabled.extend(SUBAGENT_BLOCKED_TOOLS.iter().map(|t| t.to_string()));

        let cwd = self
            .morpheus_tools
            .as_ref()
            .map(|c| c.project_root().to_string_lossy().to_string())
            .unwrap_or_else(|| ".".to_string());
        let connector = self.connector.clone();
        let fallbacks = self.fallbacks.clone();
        let summarization_models = self.summarization_models.clone();
        let local_base_urls = self.local_base_urls.clone();
        let parent_skills = self.morpheus_tools.as_ref().map(|c| c.skills());
        let parent_tx = self.morpheus_tools.as_ref().and_then(|c| c.event_tx());
        let receipt = task.receipt("internal");
        let task_id = task.id.clone();
        let owner = background::Owner::Task(task.id);
        let worker_id = task_id.clone();
        let stop_signal = task.stop;
        let stop_check = stop_signal.clone();
        let internal_call_ref = call_ref;

        let worker = std::thread::Builder::new().spawn(move || {
            use std::panic::AssertUnwindSafe;

            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    background::complete(
                        &worker_id,
                        None,
                        Some(format!("internal sub-agent runtime: {e}")),
                    );
                    return;
                }
            };
            // A panic in the nested loop must not take down the parent:
            // catch it and surface it as a tool error instead.
            let worker_owner = owner.clone();
            let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
                rt.block_on(async move {
                    let mut nested = Harness::new(connector, &cwd, disabled)
                        .with_mode(Mode::Yolo)
                        .with_instructions(INSTRUCTIONS_SUBAGENT)
                        .as_nested()
                        .with_background_owner(worker_owner)
                        .with_fallbacks(fallbacks)
                        .with_summarization_models(summarization_models)
                        .with_local_base_urls(local_base_urls)
                        // Same skill sources as the parent harness.
                        .with_skills(parent_skills.unwrap_or_default());
                    // The header (instructions + tool list) is NOT built by
                    // run_agent_loop itself - the TUI does it before every
                    // loop. Build it here so the sub-agent sees its own
                    // prompt and its own (blocklisted) tool set.
                    nested.format_header_context();

                    // Bridge: translate the nested loop's plain event stream
                    // into the SAME typed SubagentEvent stream the external
                    // ACP path emits - message and thought chunks, tool
                    // calls with their results/errors (FIFO-paired: the
                    // harness guarantees the Nth result matches the Nth
                    // call), the plan_todo_write TODO as the plan, and the
                    // context budget as the usage footer. The TUI sub-agent
                    // box renders both sub-agent flavors identically. Nested
                    // usage and explicit summarization routing notices still
                    // pass through unchanged (nested accounting); snapshots,
                    // compaction and Done are dropped; the loop's fatal
                    // Error (if any) is captured so a failure is surfaced
                    // instead of masked. No per-chunk ToolOutput mirror: the
                    // report reaches the chat through the ONE final
                    // `ToolOutput { finished: true }` below, exactly like
                    // the ACP path.
                    let (nested_tx, mut nested_rx) =
                        tokio::sync::mpsc::unbounded_channel::<super::events::HarnessEvent>();
                    let bridge_tx = parent_tx.clone();
                    // The bridge task owns its own copy: `internal_call_ref`
                    // stays available for the final report emission below.
                    let bridge_call_ref = internal_call_ref.clone();
                    let last_error = std::sync::Arc::new(std::sync::Mutex::new(None::<String>));
                    let err_capture = last_error.clone();
                    let bridge = tokio::spawn(async move {
                        use morpheus_agents::internal::InternalEventBridge;
                        let mut internal = InternalEventBridge::new();
                        while let Some(event) = nested_rx.recv().await {
                            if Harness::forward_nested_accounting(&event, bridge_tx.as_ref()) {
                                continue;
                            }
                            let subagent_events: Vec<morpheus_agents::events::SubagentEvent> =
                                match event {
                                    super::events::HarnessEvent::Token { text } => {
                                        vec![InternalEventBridge::message(text)]
                                    }
                                    super::events::HarnessEvent::Reasoning { text } => {
                                        vec![InternalEventBridge::thought(text)]
                                    }
                                    super::events::HarnessEvent::ToolCall {
                                        tool, input, ..
                                    } => {
                                        let mut events = vec![internal.tool_call(&tool, &input)];
                                        if tool == "plan_todo_write"
                                            && let Some(plan) =
                                                InternalEventBridge::plan_from_todo_write(&input)
                                        {
                                            events.push(plan);
                                        }
                                        events
                                    }
                                    super::events::HarnessEvent::ToolResult { output, .. } => {
                                        internal.tool_result(&output).into_iter().collect()
                                    }
                                    super::events::HarnessEvent::ToolOutput {
                                        tool,
                                        output,
                                        finished: true,
                                        ..
                                    } if tool == "subagent_status" => {
                                        vec![morpheus_agents::events::SubagentEvent::UserMessage {
                                            text: output,
                                        }]
                                    }
                                    super::events::HarnessEvent::ToolError { error, .. } => {
                                        internal.tool_error(&error).into_iter().collect()
                                    }
                                    super::events::HarnessEvent::ContextInfo { info } => {
                                        vec![InternalEventBridge::usage(
                                            info.total_tokens,
                                            info.max_tokens,
                                        )]
                                    }
                                    super::events::HarnessEvent::Error { message, .. } => {
                                        *err_capture.lock().unwrap() = Some(message);
                                        Vec::new()
                                    }
                                    _ => Vec::new(),
                                };
                            if let Some(tx) = &bridge_tx {
                                for event in subagent_events {
                                    let _ = tx.send(super::events::HarnessEvent::SubagentEvent {
                                        tool: "subagent_call".to_string(),
                                        call_ref: bridge_call_ref.clone(),
                                        event,
                                    });
                                }
                            }
                        }
                    });

                    let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
                    let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
                    nested
                        .run_agent_loop(&input, nested_tx, answer_rx, perm_rx, stop_signal)
                        .await;

                    // The nested loop already closes its own context on every
                    // normal exit; the defensive call is idempotent (a no-op
                    // when the last item is not an assistant draft). The
                    // report is the Closure content.
                    nested.context_manager.close_loop();
                    let final_answer = nested.context_manager.final_answer();
                    // Release the nested harness (and its event-tx clones) so
                    // the bridge drains every buffered event, then join it.
                    drop(nested);
                    let _ = bridge.await;

                    if stop_check.load(Ordering::Relaxed) {
                        return Err("internal sub-agent was cancelled".to_string());
                    }
                    if let Some(error) = last_error.lock().unwrap().take() {
                        return Err(format!("internal sub-agent failed: {error}"));
                    }
                    match final_answer {
                        Some(report) => {
                            // A finished review gets the mandatory header.
                            let report = if is_review && !report.trim().is_empty() {
                                morpheus_agents::severity::enforce_severity_header(&report, true)
                            } else {
                                report
                            };
                            if let Some(tx) = &parent_tx {
                                let _ = tx.send(super::events::HarnessEvent::ToolOutput {
                                    tool: "subagent_call".to_string(),
                                    output: report.clone(),
                                    finished: true,
                                    // The internal window registers as a
                                    // BLANK agent CLI (`subagent: `); the
                                    // literal `internal` name routes through
                                    // `is_window_of`.
                                    agent: Some("internal".to_string()),
                                    call_ref: internal_call_ref.clone(),
                                });
                            }
                            Ok(report)
                        }
                        None => Err("internal sub-agent ended without a final report".into()),
                    }
                })
            }));
            // Normal exits join in the loop. On panic, finish the same
            // cleanup before publishing the worker's failure to its parent.
            if outcome.is_err() {
                rt.block_on(background::cancel_and_join(&owner));
            }
            drop(rt);
            background::forget_task_children(&owner);
            match outcome {
                Ok(Ok(report)) => background::complete(&worker_id, Some(report), None),
                Ok(Err(error)) => background::complete(&worker_id, None, Some(error)),
                Err(panic) => {
                    let message = panic
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| panic.downcast_ref::<&str>().copied())
                        .unwrap_or("unknown panic");
                    background::complete(
                        &worker_id,
                        None,
                        Some(format!("internal sub-agent panicked: {message}")),
                    );
                }
            }
        });
        if let Err(error) = worker {
            background::complete(
                &task_id,
                None,
                Some(format!("could not start internal sub-agent: {error}")),
            );
        }
        receipt
    }
}
