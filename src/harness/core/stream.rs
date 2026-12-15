//! LLM streaming: one model turn end-to-end - chunk dispatch, tool-call
//! extraction funnels and mid-stream retry handling.

use std::{collections::VecDeque, sync::atomic::Ordering};

use tokio::time::Duration;

use aiface::NativeToolCall;
use aiface::connector::ChatMessage;
use aiface::connector::ConnectorError;
use morpheus_sdk::extract_action::{ExtractAction, StreamAction, ToolCallData};

use super::parallel::ReadTask;
use super::{
    CONTEXT_WINDOW_MARKER, Harness, IMAGE_UNSUPPORTED_MARKER, INTERRUPTED_MARKER, StreamEvent,
    ToolCallMode,
};

impl Harness {
    /// Stream a chat completion using a proper messages array (native tool-call
    /// format). This is the replacement for the old text-based
    /// [`stream_chat`](Self::stream_chat) when using the native tool API.
    ///
    /// The `system` parameter is the system context (instructions + tool
    /// definitions, no history). The `messages` array contains the
    /// conversation history with roles (user, assistant with `tool_calls`,
    /// tool with `tool_call_id`).
    ///
    /// # Errors
    ///
    /// Returns an error if the connector stream fails to start.
    pub async fn stream_chat_with_messages(
        &mut self,
        system: &str,
        messages: &[ChatMessage],
        on_event: impl FnMut(StreamEvent),
    ) -> Result<String, String> {
        self.stream_chat_with_reads(system, messages, None, on_event)
            .await
    }

    pub(super) async fn stream_chat_with_reads(
        &mut self,
        system: &str,
        messages: &[ChatMessage],
        mut scheduled: Option<&mut VecDeque<ReadTask>>,
        mut on_event: impl FnMut(StreamEvent),
    ) -> Result<String, String> {
        // Reset the truncation signal and the thinking-block stash for this
        // stream before anything else. The reasoning accumulator belongs to
        // the CURRENT attempt: a reset (or a fresh stream) must not leak the
        // previous attempt's thinking into this one's context item.
        self.last_finish_reason = None;
        self.last_stream_unfinished = false;
        // Typed-classification slot: reset per attempt, like the truncation
        // signal - a stale error from a previous stream must never drive this
        // attempt's recovery decision.
        self.last_connector_error = None;
        self.pending_thinking_blocks.clear();
        self.attempt_reasoning.clear();
        self.last_failed_raw.clear();

        // A queued TYPED error takes precedence over the scripted response: it
        // rides the same classification the real connector path uses, so the
        // recovery policies see the exact variant a provider would produce.
        #[cfg(test)]
        if let Some(error) = self.mock_connector_error_queue.pop_front() {
            return Err(self.classify_connector_error(error));
        }

        #[cfg(test)]
        if let Some(response) = self.mock_stream_queue.pop_front() {
            // Mock reasoning chunks ride the SAME accumulation + event path
            // as the real stream: emitted as `HarnessEvent::Reasoning`
            // deltas BEFORE the text tokens and accumulated on
            // `attempt_reasoning`, so tests drive the reasoning-persistence
            // contract end to end without a real provider.
            for chunk in self.mock_reasoning_queue.pop_front().unwrap_or_default() {
                self.attempt_reasoning.push_str(&chunk);
                if let Some(ref rtx) = self.reasoning_tx {
                    let _ = rtx.send(super::events::HarnessEvent::Reasoning { text: chunk });
                }
            }
            match response {
                Ok(tokens) => {
                    let mut extractor = self.build_extractor();
                    // Simulate the SDK's mid-stream retry marker: the consumer
                    // must discard any partial content and restart.
                    if self.mock_stream_resets.pop_front() == Some(true) {
                        self.handle_mid_stream_reset(&mut extractor, scheduled.as_deref_mut());
                        on_event(StreamEvent::Reset);
                        // The RETRIED segment streams its own reasoning: emit
                        // the next queue entry AFTER the marker, riding the
                        // same accumulation + event path - so a test can pin
                        // that the reset discarded the failed attempt's
                        // thinking while the retry's survives.
                        for chunk in self.mock_reasoning_queue.pop_front().unwrap_or_default() {
                            self.attempt_reasoning.push_str(&chunk);
                            if let Some(ref rtx) = self.reasoning_tx {
                                let _ = rtx
                                    .send(super::events::HarnessEvent::Reasoning { text: chunk });
                            }
                        }
                    }
                    for token in &tokens {
                        // Mid-stream stop: an interrupted mock turn must
                        // surface the INTERRUPTED_MARKER error exactly like
                        // the real stream path - never a silent `Ok("done")`
                        // that makes the loop treat the truncation as a
                        // completed turn.
                        if self
                            .stop_signal
                            .as_ref()
                            .is_some_and(|s| s.load(Ordering::Relaxed))
                        {
                            return Err(INTERRUPTED_MARKER.to_string());
                        }
                        if self.mock_stream_delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(self.mock_stream_delay_ms))
                                .await;
                        }
                        self.dispatch_chunk(
                            token,
                            None,
                            &mut extractor,
                            scheduled.as_deref_mut(),
                            &mut on_event,
                        );
                    }
                    // Test-only: route structured native tool calls through the
                    // same funnel the real-stream branch uses (a provider
                    // emitting `tool_calls`/`tool_use`/`functionCall` parts).
                    if let Some(calls) = self.mock_native_stream_queue.pop_front() {
                        for call in calls {
                            self.dispatch_chunk(
                                "",
                                Some(&call),
                                &mut extractor,
                                scheduled.as_deref_mut(),
                                &mut on_event,
                            );
                        }
                    }
                    // Tests can simulate a provider-side truncation by queueing
                    // a finish_reason per stream (consumed one at a time).
                    // Match the OUTER option first: an explicitly queued
                    // `None` (EOF without a finish frame - the whitelist's
                    // silent "none" continuation path) stays testable; an
                    // unqueued mock stream ends deliberately (`stop`).
                    self.last_finish_reason = match self.mock_finish_reasons.pop_front() {
                        Some(reason) => reason,
                        None => Some("stop".to_string()),
                    };
                    // Mock-path parity with the real stream: freeze the
                    // extractor's end-of-stream state for the natural-stop
                    // gate (a parked call or unclosed JSON object = a cut).
                    self.last_stream_unfinished = extractor.has_unfinished_stream();
                    self.last_failed_raw = extractor.take_last_failed_raw();
                    return Ok("done".into());
                }
                Err(msg) => {
                    return Err(msg);
                }
            }
        }

        use tokio_stream::StreamExt;

        // A fresh real stream: forget any stashed context-window size from a
        // previous attempt (the mock path returns before this and sets its
        // own expectations).
        self.last_context_window = None;

        log::debug!("stream_chat_with_messages messages={}", messages.len());

        let mut stream = tokio::select! {
            result = self.connector.stream_chat_with_messages(system, messages) => {
                match result {
                    Ok(s) => s,
                    Err(e) => {
                        log::debug!("stream_chat_with_messages CONNECTOR_ERR={e}");
                        return Err(self.classify_connector_error(e));
                    }
                }
            }
            _ = async {
                loop {
                    if self
                        .stop_signal
                        .as_ref()
                        .is_some_and(|s| s.load(Ordering::Relaxed))
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } => {
                // log::debug!("stream_chat_with_messages STOPPED during connect");
                return Err(INTERRUPTED_MARKER.to_string());
            }
        };

        let mut extractor = self.build_extractor();
        let mut token_count = 0u64;

        loop {
            {
                let stop = self
                    .stop_signal
                    .as_ref()
                    .is_some_and(|s| s.load(Ordering::Relaxed));
                if stop {
                    log::debug!("stream_chat_with_messages STOPPED by signal");
                    // Surface the interruption as the marker error - NOT as a
                    // completed turn. Falling through to `Ok("done")` here
                    // made the agent loop treat the truncated response as a
                    // finished assistant turn and CONTINUE (Done → queued
                    // loop auto-restart) instead of stopping.
                    return Err(INTERRUPTED_MARKER.to_string());
                }
            }

            let chunk = {
                let poll = tokio::select! {
                    chunk = stream.next() => chunk,
                    () = tokio::time::sleep(Duration::from_millis(50)) => {
                        continue;
                    }
                };
                match poll {
                    Some(Ok(c)) => c,
                    // Mid-stream failures are typed too (a provider's SSE
                    // error frame can be the image rejection on backends that
                    // validate after the stream opened), so they take the SAME
                    // classification path as the connect-time error.
                    Some(Err(e)) => return Err(self.classify_connector_error(e)),
                    None => break,
                }
            };
            let token = chunk.token();
            let fr = chunk.finish_reason();
            token_count += 1;
            // Capture the stream's terminal finish_reason so run_agent_loop can
            // detect max-token truncation ("length") and continue the loop
            // instead of treating the cut-off turn as finished.
            if let Some(f) = fr {
                self.last_finish_reason = Some(f.to_owned());
            }
            // Log only the first few tokens and every 100th - logging every
            // token costs a mutex + file write per token in debug builds.
            if token_count <= 5 || token_count.is_multiple_of(100) || fr.is_some() {
                log::debug!(
                    "stream_chat_with_messages token#{} len={} fr={:?} first_50={:?}",
                    token_count,
                    token.len(),
                    fr,
                    &token[..token.floor_char_boundary(token.len().min(50))]
                );
            }
            // The SDK retried a mid-stream failure: drop the partial content
            // of the failed attempt - the extractor buffer, the thinking
            // blocks stashed from it, and any finish reason it carried - and
            // tell the consumer (agent loop / TUI) to discard what it
            // rendered, so the retried response restarts clean.
            if chunk.is_reset() {
                log::debug!("stream_chat_with_messages RESET after retry");
                self.handle_mid_stream_reset(&mut extractor, scheduled.as_deref_mut());
                on_event(StreamEvent::Reset);
                continue;
            }
            self.dispatch_chunk(
                token,
                chunk.tool_call(),
                &mut extractor,
                scheduled.as_deref_mut(),
                &mut on_event,
            );
            // Stream reasoning/thinking deltas to the TUI so the user sees the
            // model "think" while it works (never echoed back to the model).
            // The same deltas accumulate on `attempt_reasoning` so the loop
            // can record them with the response's context item (DISPLAY-ONLY
            // payload - the model never receives it back). Accumulated even
            // when no reasoning channel is wired, so a harness without a TUI
            // listener still persists the thinking.
            let reasoning = chunk.reasoning();
            if !reasoning.is_empty() {
                self.attempt_reasoning.push_str(reasoning);
                if let Some(ref rtx) = self.reasoning_tx {
                    let _ = rtx.send(super::events::HarnessEvent::Reasoning {
                        text: reasoning.to_string(),
                    });
                }
            }
            // Stash Claude thinking blocks (emitted at turn end when the turn
            // ended with a tool call) so `push_tool_history` can replay them
            // verbatim on the follow-up request.
            if let Some(blocks) = chunk.thinking_blocks() {
                self.pending_thinking_blocks = blocks.to_vec();
            }
        }

        self.last_failed_raw = extractor.take_last_failed_raw();
        // Freeze the extractor's end-of-stream state for the agent loop's
        // natural-stop gate: a parked tool call or an unclosed JSON object at
        // stream end proves the response was CUT, whatever `finish_reason`
        // claims.
        self.last_stream_unfinished = extractor.has_unfinished_stream();
        // Stream accounting (file log, target `morpheus::harness`): what THIS
        // attempt produced - streamed token count, reasoning bytes, finish
        // reason and the cut flag. The reasoning bytes are the promotion
        // fuel: if the reasoning-only veto fires repeatedly on the same
        // turn, this line shows how much thinking gets re-sent each retry.
        log::info!(
            target: "morpheus::harness",
            "stream done: tokens={} reasoning_bytes={} finish_reason={:?} cut={}",
            token_count,
            self.attempt_reasoning.len(),
            self.last_finish_reason,
            self.last_stream_unfinished,
        );

        // log::debug!("stream_chat_with_messages DONE total_tokens={token_count}");
        self.emit_usage(&mut stream).await;
        Ok("done".into())
    }

    /// Turn a typed connector error into the string the loop compares, while
    /// preserving the classification the two recovery policies need.
    ///
    /// The loop matches identity MARKERS for the recoverable cases (the same
    /// contract [`CONTEXT_WINDOW_MARKER`] and [`INTERRUPTED_MARKER`] follow)
    /// and keeps the typed error in [`Harness::last_connector_error`] so the
    /// transient-retry policy can ask aiface's own `is_retryable_error`
    /// instead of re-deriving a taxonomy from text.
    fn classify_connector_error(&mut self, error: ConnectorError) -> String {
        let message = match &error {
            ConnectorError::ContextWindowExceeded { window_tokens, .. } => {
                if let Some(window) = *window_tokens {
                    self.remember_error_window(window);
                }
                CONTEXT_WINDOW_MARKER.to_string()
            }
            // A positive, in-body statement that the model cannot read
            // images. Only aiface's strict classifier produces this variant;
            // a bare 400 never lands here.
            e if e.is_image_input_unsupported() => IMAGE_UNSUPPORTED_MARKER.to_string(),
            other => other.to_string(),
        };
        self.last_connector_error = Some(error);
        message
    }

    /// Dispatch one stream chunk to the correct tool-call path, honoring the
    /// active [`ToolCallMode`]:
    /// - a native (structured) chunk always routes to the extractor's native
    ///   validation funnel ([`Self::process_native_tool_call`]), in both
    ///   modes;
    /// - text chunks are parsed for inline-JSON tool calls ONLY in
    ///   [`ToolCallMode::Inline`] - in `Native` mode (default) the text is
    ///   the model's answer and is emitted verbatim, never parsed (the crush
    ///   contract: tool calls arrive only as structured parts).
    fn dispatch_chunk(
        &mut self,
        token: &str,
        native: Option<&NativeToolCall>,
        extractor: &mut ExtractAction,
        scheduled: Option<&mut VecDeque<ReadTask>>,
        on_event: &mut dyn FnMut(StreamEvent),
    ) {
        let queued = self.tool_issuer.len();
        if let Some(native) = native {
            self.process_native_tool_call(native, extractor);
        } else if self.connector.tool_call_mode() == ToolCallMode::Inline {
            self.process_stream_chunk(token, extractor, on_event);
        } else {
            on_event(StreamEvent::Token(token.to_string()));
        }
        if self.tool_issuer.len() > queued
            && let Some(scheduled) = scheduled
        {
            self.start_stream_read(scheduled);
        }
    }

    /// Process a stream chunk through the extractor, routing tool calls and
    /// yielding text via the callback.
    fn process_stream_chunk(
        &mut self,
        token: &str,
        extractor: &mut ExtractAction,
        on_event: &mut dyn FnMut(StreamEvent),
    ) {
        let action = extractor.extract_stream(token);
        self.tool_extraction_failure_count += extractor.take_tool_failures();
        match action {
            StreamAction::Text(text) => {
                on_event(StreamEvent::Token(text));
            }
            StreamAction::ToolCall(tc) => self.route_tool_call(tc),
            StreamAction::Pending => {}
        }
    }

    /// Route a validated tool call: consume it if it is a harness tool,
    /// otherwise queue it for dispatch. Shared by the inline-JSON path
    /// ([`Self::process_stream_chunk`]) and the native structured path
    /// ([`Self::process_native_tool_call`]).
    pub(crate) fn route_tool_call(&mut self, tc: ToolCallData) {
        match self.handle_harness_tool(&tc) {
            None => {
                self.tool_issuer.push_back(tc);
            }
            Some(result) if !result.is_empty() => {
                self.push_tool_history(
                    &tc.id,
                    &tc.name,
                    &tc.arguments,
                    &tc.thought_signature,
                    &result,
                );
            }
            _ => {}
        }
    }

    /// Drop every trace of a failed stream attempt when the SDK emits a
    /// mid-stream retry marker: the extractor's half-parsed buffer, stashed
    /// thinking blocks, queued calls, private read tasks and the finish reason.
    fn handle_mid_stream_reset(
        &mut self,
        extractor: &mut ExtractAction,
        scheduled: Option<&mut VecDeque<ReadTask>>,
    ) {
        extractor.reset_stream_state();
        self.pending_thinking_blocks.clear();
        self.tool_issuer.clear();
        if let Some(scheduled) = scheduled {
            scheduled.clear();
        }
        self.last_finish_reason = None;
        // The retried attempt restarts clean: the discarded partial content
        // takes its reasoning with it (the TUI drops the streaming message's
        // reasoning part on the same reset).
        self.attempt_reasoning.clear();
    }

    /// Validate a provider-native call and keep any rejection on that call's
    /// own tool result. A UI warning never becomes assistant history.
    fn process_native_tool_call(&mut self, native: &NativeToolCall, extractor: &ExtractAction) {
        let native = morpheus_sdk::extract_action::NativeToolCall {
            id: native.id.clone(),
            name: native.name.clone(),
            arguments: native.arguments.clone(),
            thought_signature: native.thought_signature.clone(),
        };
        match extractor.validate_native_call(&native) {
            Ok(call) => self.route_tool_call(call),
            Err(reason) => {
                // The loop must ask for another response even when every
                // call in this response was rejected before dispatch.
                self.tool_extraction_failure_count += 1;
                let arguments = serde_json::from_str::<serde_json::Value>(&native.arguments)
                    .ok()
                    .filter(serde_json::Value::is_object)
                    .unwrap_or_else(|| serde_json::json!({}));
                let tool_id = self.record_tool_call(
                    &native.id,
                    &native.name,
                    &arguments,
                    &native.thought_signature,
                );
                let reason = reason.trim_end();
                self.record_tool_result(&tool_id, &native.name, reason);
                if let Some(tx) = &self.reasoning_tx {
                    let _ = tx.send(super::events::HarnessEvent::Toast {
                        message: format!("Tool call rejected before dispatch: {reason}"),
                        variant: super::events::ToastVariant::Warning,
                    });
                }
            }
        }
    }

    /// Stream a chat completion, calling `on_token` with each text delta.
    ///
    /// Use this when streaming is enabled - tokens are delivered in real time
    /// via the callback. Returns `Ok("done".into())` when the stream finishes.
    ///
    /// # Errors
    ///
    /// Returns an error if the connector stream fails to start or a chunk is malformed.
    pub async fn stream_chat(
        &mut self,
        input: &str,
        mut on_event: impl FnMut(StreamEvent),
    ) -> Result<String, String> {
        // Reset the truncation signal for this stream before anything else.
        self.last_finish_reason = None;

        #[cfg(test)]
        if let Some(response) = self.mock_stream_queue.pop_front() {
            match response {
                Ok(tokens) => {
                    let mut extractor = self.build_extractor();
                    for token in &tokens {
                        self.dispatch_chunk(token, None, &mut extractor, None, &mut on_event);
                    }
                    // Tests can simulate a provider-side truncation by queueing
                    // a finish_reason per stream (consumed one at a time).
                    // Same outer-option match as `stream_chat_with_messages`:
                    // an unqueued mock stream ends deliberately (`stop`), an
                    // explicitly queued `None` stays `None`.
                    self.last_finish_reason = match self.mock_finish_reasons.pop_front() {
                        Some(reason) => reason,
                        None => Some("stop".to_string()),
                    };
                    return Ok("done".into());
                }
                Err(msg) => {
                    return Err(msg);
                }
            }
        }

        use tokio_stream::StreamExt;

        let context = self.build_chat_context();
        log::debug!("stream_chat context_len={}", context.len());

        let mut stream = tokio::select! {
            result = self.connector.stream_chat_with_system(input, &context) => {
                match result {
                    Ok(s) => s,
                    Err(e) => {
                        // log::debug!("stream_chat CONNECTOR_ERR={e}");
                        return Err(e.to_string());
                    }
                }
            }
            _ = async {
                loop {
                    if self
                        .stop_signal
                        .as_ref()
                        .is_some_and(|s| s.load(Ordering::Relaxed))
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            } => {
                // log::debug!("stream_chat STOPPED during connect");
                return Err(INTERRUPTED_MARKER.to_string());
            }
        };

        let mut extractor = self.build_extractor();
        let mut token_count = 0u64;

        loop {
            {
                let stop = self
                    .stop_signal
                    .as_ref()
                    .is_some_and(|s| s.load(Ordering::Relaxed));
                if stop {
                    // log::debug!("stream_chat STOPPED by signal");
                    // Same contract as [`Self::stream_chat_with_messages`]:
                    // an interrupted stream must surface the marker error -
                    // the compaction caller maps it to
                    // `CompactionErr::Interrupted` (a silent `Ok` would make
                    // the truncation look like a finished summary).
                    return Err(INTERRUPTED_MARKER.to_string());
                }
            }

            let chunk = {
                let poll = tokio::select! {
                    chunk = stream.next() => chunk.map(|c| c.map_err(|e| {
                        // log::debug!("stream_chat STREAM_ERR={e}");
                        e.to_string()
                    })),
                    () = tokio::time::sleep(Duration::from_millis(50)) => {
                        continue;
                    }
                };
                match poll {
                    Some(Ok(c)) => c,
                    Some(Err(e)) => return Err(e),
                    None => break,
                }
            };
            let token = chunk.token();
            let fr = chunk.finish_reason();
            token_count += 1;
            // Capture the stream's terminal finish_reason so run_agent_loop can
            // detect max-token truncation ("length") and continue the loop
            // instead of treating the cut-off turn as finished.
            if let Some(f) = fr {
                self.last_finish_reason = Some(f.to_owned());
            }
            // Log only the first few tokens and every 100th - logging every
            // token costs a mutex + file write per token in debug builds.
            if token_count <= 5 || token_count.is_multiple_of(100) || fr.is_some() {
                log::debug!(
                    "stream_chat token#{} len={} fr={:?} first_50={:?}",
                    token_count,
                    token.len(),
                    fr,
                    &token[..token.floor_char_boundary(token.len().min(50))]
                );
            }
            // The SDK retried a mid-stream failure: drop the partial content
            // of the failed attempt and tell the consumer to do the same, so
            // the retried response restarts clean (see
            // [`Self::stream_chat_with_messages`]).
            if chunk.is_reset() {
                self.handle_mid_stream_reset(&mut extractor, None);
                on_event(StreamEvent::Reset);
                continue;
            }
            self.dispatch_chunk(
                token,
                chunk.tool_call(),
                &mut extractor,
                None,
                &mut on_event,
            );
            // Stream reasoning/thinking deltas to the TUI so the user sees the
            // model "think" while it works (never echoed back to the model).
            // The same deltas accumulate on `attempt_reasoning` so the loop
            // can record them with the response's context item (DISPLAY-ONLY
            // payload - the model never receives it back). Accumulated even
            // when no reasoning channel is wired, so a harness without a TUI
            // listener still persists the thinking.
            let reasoning = chunk.reasoning();
            if !reasoning.is_empty() {
                self.attempt_reasoning.push_str(reasoning);
                if let Some(ref rtx) = self.reasoning_tx {
                    let _ = rtx.send(super::events::HarnessEvent::Reasoning {
                        text: reasoning.to_string(),
                    });
                }
            }
        }

        // Capture the last failed tool call raw JSON for correction feedback
        self.last_failed_raw = extractor.take_last_failed_raw();

        // log::debug!("stream_chat DONE total_tokens={token_count}");
        self.emit_usage(&mut stream).await;
        Ok("done".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{Mode, MorpheusTools};

    #[tokio::test]
    async fn a_local_read_completes_inside_the_stream_and_reset_discards_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("first.txt"), "").unwrap();
        std::fs::write(dir.path().join("retry.txt"), "").unwrap();
        let mut harness = Harness::new_test().with_mode(Mode::Yolo);
        harness.morpheus_tools = Some(MorpheusTools::new(dir.path().to_str().unwrap()));
        let mut extractor = harness.build_extractor();
        let mut scheduled = VecDeque::new();
        let mut events = Vec::new();
        let mut on_event = |event| events.push(event);
        let call = |pattern| NativeToolCall {
            id: "call-1".into(),
            name: "find_glob".into(),
            arguments: serde_json::json!({"pattern": pattern}).to_string(),
            thought_signature: String::new(),
        };

        // The complete item is delivered while the provider still has text
        // to send. The read can finish before that next stream item.
        harness.dispatch_chunk(
            "",
            Some(&call("first*.txt")),
            &mut extractor,
            Some(&mut scheduled),
            &mut on_event,
        );
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            scheduled
                .front_mut()
                .expect("read started on the item")
                .result(None),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(result.contains("first.txt"));
        assert!(harness.context_manager.items_snapshot().is_empty());

        harness.handle_mid_stream_reset(&mut extractor, Some(&mut scheduled));
        assert!(scheduled.is_empty());
        assert!(harness.tool_issuer.is_empty());

        harness.dispatch_chunk(
            "",
            Some(&call("retry*.txt")),
            &mut extractor,
            Some(&mut scheduled),
            &mut on_event,
        );
        assert_eq!(harness.tool_issuer.front().unwrap().id, "call-1");
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            scheduled
                .front_mut()
                .expect("retry started a new read")
                .result(None),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(result.contains("retry.txt"));
        assert!(events.is_empty());
    }
}
