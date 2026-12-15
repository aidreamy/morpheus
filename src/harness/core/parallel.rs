//! Bounded execution of consecutive, independent local reads. The main
//! dispatch loop still publishes each call and result in queue order.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;

use morpheus_sdk::extract_action::ToolCallData;
use tokio::sync::mpsc;
use tokio_util::task::AbortOnDropHandle;

use super::loop_state::INTERRUPTED_TOOL_RESULT;
use super::{Harness, MAX_TOOL_RETRIES};
use crate::harness::guardrails::{PermissionCheck, check_tool_permission, permission_needs_io};
use crate::harness::{
    HarnessEvent,
    tools::{ParallelRead, is_tool_disabled, relay_tool_events},
};

const MAX_PARALLEL_READS: usize = 4;

pub(super) struct ReadTask {
    job: AbortOnDropHandle<Result<String, String>>,
    progress: mpsc::UnboundedReceiver<HarnessEvent>,
}

impl ReadTask {
    fn start(read: ParallelRead, arguments: serde_json::Value) -> Self {
        Self::spawn(|events| read.run(arguments, Some(events)))
    }

    fn spawn<F>(read: impl FnOnce(mpsc::UnboundedSender<HarnessEvent>) -> F) -> Self
    where
        F: Future<Output = Result<String, String>> + Send + 'static,
    {
        let (tx, progress) = mpsc::unbounded_channel();
        Self {
            job: AbortOnDropHandle::new(tokio::spawn(read(tx))),
            progress,
        }
    }

    pub(super) async fn result(
        &mut self,
        events: Option<&mpsc::UnboundedSender<HarnessEvent>>,
    ) -> Result<String, String> {
        relay_tool_events(&mut self.job, &mut self.progress, events)
            .await
            .map_err(|error| format!("Read task failed: {error}"))?
    }
}

impl Harness {
    pub(super) async fn interrupt_dispatch(
        &mut self,
        active: Option<ReadTask>,
        traced_id: Option<&str>,
        name: &str,
        scheduled: &mut VecDeque<ReadTask>,
        events: &mpsc::UnboundedSender<HarnessEvent>,
    ) {
        if let Some(task) = active {
            self.settle_interrupted_reads(Some((task, traced_id)), scheduled, events)
                .await;
        } else {
            self.interrupt_tool_call(traced_id, name);
        }
    }

    /// Close every admitted call in queue order. Preserve finished results and
    /// abort unfinished work before publishing anything from this batch.
    pub(super) async fn settle_interrupted_reads(
        &mut self,
        active: Option<(ReadTask, Option<&str>)>,
        scheduled: &mut VecDeque<ReadTask>,
        events: &mpsc::UnboundedSender<HarnessEvent>,
    ) {
        let settled: Vec<_> = active
            .into_iter()
            .chain(scheduled.drain(..).map(|task| (task, None)))
            .collect();
        for (task, _) in &settled {
            task.job.abort();
        }

        for (mut task, traced_id) in settled {
            let Some(call) = self.tool_issuer.pop_front() else {
                break;
            };
            let id = match traced_id {
                Some(id) => id.to_owned(),
                None => {
                    let id = self.record_tool_call(
                        &call.id,
                        &call.name,
                        &call.arguments,
                        &call.thought_signature,
                    );
                    let _ = events.send(HarnessEvent::ToolCall {
                        tool: call.name.clone(),
                        input: call.arguments,
                        call_ref: Some(id.clone()),
                    });
                    id
                }
            };
            // A running task may finish while abort is being delivered.
            // Joining distinguishes that outcome from an actual cancellation.
            let result = match (&mut task.job).await {
                Ok(result) => {
                    result.map_err(|error| self.enrich_with_schema_hint(&call.name, error))
                }
                Err(error) if error.is_cancelled() => Err(INTERRUPTED_TOOL_RESULT.into()),
                Err(error) => Err(format!("Read task failed: {error}")),
            };
            let completion = match result {
                Ok(output) => {
                    self.record_tool_result(&id, &call.name, &output);
                    HarnessEvent::ToolResult {
                        output,
                        call_ref: Some(id),
                    }
                }
                Err(error) => {
                    self.record_tool_result(&id, &call.name, &error);
                    HarnessEvent::ToolError {
                        error,
                        call_ref: Some(id),
                    }
                }
            };
            let _ = events.send(completion);
        }
        self.tool_issuer.clear();
    }

    pub(super) fn permits_parallel_read(&self, name: &str) -> bool {
        // Hooks may rewrite an input, prevent execution or depend on earlier
        // tool results. Keep their complete lifecycle in the serial path.
        self.hook_runner
            .as_ref()
            .is_none_or(|hooks| !hooks.applies_to(name))
    }

    fn parallel_read_limit(&self) -> usize {
        // Even if every read fails, do not start work beyond the retry guard.
        MAX_PARALLEL_READS.min(MAX_TOOL_RETRIES.saturating_sub(self.tool_failure_count))
    }

    fn parallel_read_for(&self, call: &ToolCallData) -> Option<ParallelRead> {
        let tools = self.morpheus_tools.as_ref()?;
        let read = tools.parallel_read(&call.name)?;
        #[cfg(test)]
        if self
            .test_tools
            .iter()
            .any(|schema| schema.name == call.name)
        {
            return None;
        }
        // Resolve filesystem permissions in the active slot. A slow
        // path later in the queue must not delay an admitted search.
        if !call.arguments.is_object()
            || !self.permits_parallel_read(&call.name)
            || permission_needs_io(&call.name, &call.arguments, self.mode)
            || is_tool_disabled(&call.name, &self.disabled_tools)
            || !matches!(
                check_tool_permission(
                    &call.name,
                    &call.arguments,
                    self.mode,
                    Some(tools.project_root()),
                ),
                PermissionCheck::Allowed
            )
        {
            return None;
        }
        Some(read)
    }

    /// Start the next validated local read while the provider is still
    /// streaming. Each task owns a private channel until its dispatch slot.
    pub(super) fn start_stream_read(&self, scheduled: &mut VecDeque<ReadTask>) {
        if self.tool_issuer.len() != scheduled.len() + 1
            || scheduled.len() >= self.parallel_read_limit()
            || self
                .stop_signal
                .as_ref()
                .is_some_and(|stop| stop.load(Ordering::Relaxed))
        {
            return;
        }
        let call = self
            .tool_issuer
            .back()
            .expect("one more call than started reads");
        // A failed attempt can be replayed. Only local searches can run
        // before acceptance without repeating an external request.
        if let Some(read @ (ParallelRead::Glob(_) | ParallelRead::Grep(_))) =
            self.parallel_read_for(call)
        {
            scheduled.push_back(ReadTask::start(read, call.arguments.clone()));
        }
    }

    pub(super) fn extend_parallel_reads(&self, scheduled: &mut VecDeque<ReadTask>) {
        let limit = self.tool_issuer.len().min(self.parallel_read_limit());
        if limit < 2 || scheduled.len() >= limit {
            return;
        }
        let reads: Vec<_> = self
            .tool_issuer
            .iter()
            .take(limit)
            .skip(scheduled.len())
            .map_while(|call| Some((self.parallel_read_for(call)?, &call.arguments)))
            .collect();
        if scheduled.len() + reads.len() >= 2 {
            scheduled.extend(
                reads
                    .into_iter()
                    .map(|(read, args)| ReadTask::start(read, args.clone())),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{ContextManager, Mode, MorpheusTools, context::ContextItem};
    use serde_json::json;
    use std::sync::{Arc, atomic::AtomicBool};
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot};

    fn read(path: &std::path::Path) -> ToolCallData {
        ToolCallData {
            id: String::new(),
            name: "find_glob".into(),
            arguments: json!({"path": path, "pattern": "*.txt"}),
            thought_signature: String::new(),
        }
    }

    #[tokio::test]
    async fn a_finished_read_does_not_wait_for_the_earlier_read_to_run() {
        let (release, wait) = oneshot::channel();
        let mut first = ReadTask::spawn(|_| async move {
            wait.await.unwrap();
            Ok("first".into())
        });
        let (done, finished) = oneshot::channel();
        let mut second = ReadTask::spawn(|events| async move {
            let _ = events.send(HarnessEvent::ToolOutput {
                tool: "find_glob".into(),
                output: "second: match".into(),
                finished: false,
                agent: None,
                call_ref: None,
            });
            done.send(()).unwrap();
            Ok("second".into())
        });
        tokio::time::timeout(Duration::from_secs(2), finished)
            .await
            .unwrap()
            .unwrap();
        release.send(()).unwrap();
        let (events, mut output) = mpsc::unbounded_channel();
        assert_eq!(first.result(Some(&events)).await.unwrap(), "first");
        assert!(output.try_recv().is_err());
        assert_eq!(second.result(Some(&events)).await.unwrap(), "second");
        assert!(
            matches!(output.try_recv().unwrap(), HarnessEvent::ToolOutput { output, .. } if output == "second: match")
        );

        let (mut keep, dropped) = oneshot::channel::<()>();
        let cancelled = ReadTask::spawn(|_| async move {
            keep.closed().await;
            Ok(String::new())
        });
        drop(cancelled);
        assert!(
            tokio::time::timeout(Duration::from_secs(2), dropped)
                .await
                .unwrap()
                .is_err()
        );
    }

    #[tokio::test]
    async fn stop_keeps_a_finished_read_behind_an_interrupted_read() {
        let mut harness = Harness::new_test();
        for id in ["active", "completed", "pending", "unadmitted"] {
            let mut call = read(std::path::Path::new("."));
            call.id = id.into();
            harness.push_tool_call(call);
        }
        let call = harness.tool_issuer.front().unwrap().clone();
        let active_id = harness.record_tool_call(&call.id, &call.name, &call.arguments, "");
        let active = ReadTask::spawn(|_| std::future::pending());
        let pending = ReadTask::spawn(|_| std::future::pending());
        let (finished, wait) = oneshot::channel();
        let completed = ReadTask::spawn(|_| async move {
            finished.send(()).unwrap();
            Ok("saved result".into())
        });
        tokio::time::timeout(Duration::from_secs(2), wait)
            .await
            .unwrap()
            .unwrap();
        assert!(completed.job.is_finished());

        let (events, mut observer) = mpsc::unbounded_channel();
        let mut scheduled = VecDeque::from([completed, pending]);
        tokio::time::timeout(
            Duration::from_secs(2),
            harness.interrupt_dispatch(
                Some(active),
                Some(&active_id),
                &call.name,
                &mut scheduled,
                &events,
            ),
        )
        .await
        .unwrap();

        let items = harness.context_manager.items_snapshot();
        let trace: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                ContextItem::ToolCall { call_id, .. } => Some((call_id.as_str(), "call")),
                ContextItem::ToolResult {
                    call_id, content, ..
                } => Some((call_id.as_str(), content.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            trace,
            [
                ("active", "call"),
                ("active", INTERRUPTED_TOOL_RESULT),
                ("completed", "call"),
                ("completed", "saved result"),
                ("pending", "call"),
                ("pending", INTERRUPTED_TOOL_RESULT),
            ]
        );
        let results: Vec<_> = std::iter::from_fn(|| observer.try_recv().ok())
            .filter_map(|event| match event {
                HarnessEvent::ToolCall { call_ref, .. } => Some((call_ref.unwrap(), "call")),
                HarnessEvent::ToolResult { call_ref, .. } => Some((call_ref.unwrap(), "result")),
                HarnessEvent::ToolError { call_ref, .. } => Some((call_ref.unwrap(), "error")),
                _ => None,
            })
            .collect();
        assert_eq!(
            results,
            [
                ("active".into(), "error"),
                ("completed".into(), "call"),
                ("completed".into(), "result"),
                ("pending".into(), "call"),
                ("pending".into(), "error")
            ]
        );
        assert!(harness.tool_issuer.is_empty() && scheduled.is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stop_joins_a_read_that_returns_from_its_current_poll() {
        let mut harness = Harness::new_test();
        let mut call = read(std::path::Path::new("."));
        call.id = "finishing".into();
        harness.push_tool_call(call);
        let (release, wait) = std::sync::mpsc::channel();
        let (started, ready) = oneshot::channel();
        let task = ReadTask::spawn(|_| async move {
            started.send(()).unwrap();
            // Hold this poll open until settlement has sent the abort request.
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
            Ok("result at abort boundary".into())
        });
        tokio::time::timeout(Duration::from_secs(3), ready)
            .await
            .unwrap()
            .unwrap();
        let mut scheduled = VecDeque::from([task]);
        let (events, mut observer) = mpsc::unbounded_channel();
        let mut finish = Box::pin(harness.settle_interrupted_reads(None, &mut scheduled, &events));
        std::future::poll_fn(|cx| {
            assert!(finish.as_mut().poll(cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), finish)
            .await
            .unwrap();
        assert!(matches!(
            observer.try_recv().unwrap(),
            HarnessEvent::ToolCall { .. }
        ));
        assert!(
            matches!(observer.try_recv().unwrap(), HarnessEvent::ToolResult { output, call_ref: Some(id) }
            if output == "result at abort boundary" && id == "finishing")
        );
    }

    #[tokio::test]
    async fn admission_stops_at_approval_and_respects_failure_budget() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        let mut harness = Harness::new_test();
        harness.morpheus_tools = Some(MorpheusTools::new(dir.path().to_str().unwrap()));
        for path in [
            std::path::Path::new("a"),
            std::path::Path::new("b"),
            outside.path(),
            std::path::Path::new("c"),
        ] {
            harness.push_tool_call(read(path));
        }
        let scheduled_count = |harness: &Harness| {
            let mut scheduled = VecDeque::new();
            harness.extend_parallel_reads(&mut scheduled);
            scheduled.len()
        };
        assert_eq!(scheduled_count(&harness), 2);
        let hook = crate::harness::HookConfig {
            name: "match tool".into(),
            matcher: "^fs_write$".into(),
            command: "true".into(),
            timeout: None,
        };
        let root = dir.path().to_str().unwrap();
        harness = harness.with_hooks(&[], std::slice::from_ref(&hook), root);
        assert_eq!(scheduled_count(&harness), 2);
        harness = harness.with_hooks(
            &[crate::harness::HookConfig {
                matcher: "^find_glob$".into(),
                ..hook
            }],
            &[],
            root,
        );
        assert_eq!(scheduled_count(&harness), 0);
        harness.hook_runner = None;
        harness.tool_failure_count = MAX_TOOL_RETRIES - 1;
        assert_eq!(scheduled_count(&harness), 0);
        harness.tool_failure_count = 0;
        harness.disabled_tools.insert("find".into());
        assert_eq!(scheduled_count(&harness), 0);
    }

    #[tokio::test]
    async fn stream_prefix_extends_after_acceptance_without_crossing_a_write() {
        let dir = tempfile::tempdir().unwrap();
        let mut harness = Harness::new_test();
        harness.morpheus_tools = Some(MorpheusTools::new(dir.path().to_str().unwrap()));
        let mut scheduled = VecDeque::new();
        let local_read = read(std::path::Path::new("."));
        harness.push_tool_call(local_read.clone());
        harness.start_stream_read(&mut scheduled);
        assert_eq!(scheduled.len(), 1);

        for (name, arguments) in [
            ("web_search", json!({"query": "query"})),
            ("find_glob", local_read.arguments.clone()),
            ("fs_write", json!({"path": "file.txt", "content": "new"})),
            ("find_glob", local_read.arguments),
        ] {
            harness.push_tool_call(ToolCallData {
                id: String::new(),
                name: name.into(),
                arguments,
                thought_signature: String::new(),
            });
            harness.start_stream_read(&mut scheduled);
            assert_eq!(scheduled.len(), 1);
        }
        harness.extend_parallel_reads(&mut scheduled);
        assert_eq!(scheduled.len(), 3);
    }

    #[tokio::test]
    async fn stop_during_stream_discards_private_tool_events() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("file.txt"), "").unwrap();
        let mut h = Harness::new_test()
            .with_mock_stream(Ok(vec![
                "Hello",
                r#"{"name":"find_glob","arguments":{"pattern":"*.txt"}}"#,
                " world",
                " more",
                " done",
            ]))
            .with_mock_stream_delay_ms(25);
        h.morpheus_tools = Some(MorpheusTools::new(dir.path().to_str().unwrap()));

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (_answer_tx, answer_rx) = tokio::sync::mpsc::unbounded_channel();
        let (_perm_tx, perm_rx) = tokio::sync::mpsc::unbounded_channel();
        let stop_signal = Arc::new(AtomicBool::new(false));

        let stop_for_loop = stop_signal.clone();
        let handle = tokio::spawn(async move {
            h.run_agent_loop("hi", tx, answer_rx, perm_rx, stop_for_loop)
                .await;
            h
        });

        tokio::time::timeout(tokio::time::Duration::from_secs(5), async {
            while let Some(event) = rx.recv().await {
                match event {
                    // The read has been parsed, and the provider has more text.
                    HarnessEvent::Token { text } if text == " world" => {
                        stop_signal.store(true, Ordering::Relaxed);
                    }
                    HarnessEvent::Stopped { .. } => return,
                    HarnessEvent::Done { .. }
                    | HarnessEvent::Error { .. }
                    | HarnessEvent::ToolCall { .. }
                    | HarnessEvent::ToolOutput { .. }
                    | HarnessEvent::ToolResult { .. }
                    | HarnessEvent::ToolError { .. } => panic!("unexpected event: {event:?}"),
                    _ => {}
                }
            }
            panic!("stream ended without Stopped");
        })
        .await
        .unwrap();
        let h = handle.await.unwrap();
        assert!(!h.has_pending_tools());
    }

    #[tokio::test]
    async fn read_batches_preserve_text_order_and_wait_for_writes() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("existing.txt"), "original").unwrap();
        let mut harness = Harness::new_test().with_mode(Mode::Yolo).with_mock_streams(vec![
            Ok(vec![
                "Vou conferir ",
                r#"{"name":"find_glob","arguments":{"pattern":"existing*.txt"}}"#,
                "os arquivos.",
                r#"{"name":"find_glob","arguments":{"pattern":"created*.txt"}}"#,
                r#"{"name":"fs_write","arguments":{"path":"created.txt","content":"after write"}}"#,
                r#"{"name":"find_glob","arguments":{"pattern":"created*.txt"}}"#,
                r#"{"name":"find_glob","arguments":{"pattern":"existing*.txt"}}"#,
            ]),
            Ok(vec!["Finished."]),
        ]);
        harness.morpheus_tools = Some(MorpheusTools::new(dir.path().to_str().unwrap()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (_answers, answer_rx) = mpsc::unbounded_channel();
        let (_permissions, perm_rx) = mpsc::unbounded_channel();
        tokio::time::timeout(
            Duration::from_secs(5),
            harness.run_agent_loop(
                "Observe the files",
                tx,
                answer_rx,
                perm_rx,
                Arc::new(AtomicBool::new(false)),
            ),
        )
        .await
        .unwrap();

        let mut rendered_text = String::new();
        let mut tool_events = 0;
        let terminal = std::iter::from_fn(|| rx.try_recv().ok())
            .find_map(|event| match event {
                HarnessEvent::Token { text } if tool_events == 0 => {
                    rendered_text.push_str(&text);
                    None
                }
                HarnessEvent::ToolCall { .. } => {
                    assert_eq!(rendered_text, "Vou conferir os arquivos.");
                    tool_events += 1;
                    None
                }
                HarnessEvent::ToolOutput { .. } | HarnessEvent::ToolResult { .. } => {
                    assert!(tool_events > 0, "tool output appeared before any call");
                    None
                }
                HarnessEvent::ToolError { error, .. } => panic!("tool failed: {error}"),
                HarnessEvent::Done { context, .. } => Some(context),
                _ => None,
            })
            .expect("turn completed");
        assert_eq!(tool_events, 5);
        let mut restored = ContextManager::new(10_000);
        restored.restore_state(&terminal);
        let items = restored.items_snapshot();
        let calls: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                ContextItem::ToolCall { call_id, name, .. } => Some((call_id, name.as_str())),
                _ => None,
            })
            .collect();
        let results: Vec<_> = items
            .iter()
            .filter_map(|item| match item {
                ContextItem::ToolResult {
                    call_id, content, ..
                } => Some((call_id, content)),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls.iter().map(|(_, name)| *name).collect::<Vec<_>>(),
            [
                "find_glob",
                "find_glob",
                "fs_write",
                "find_glob",
                "find_glob"
            ]
        );
        assert_eq!(
            calls.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
            results.iter().map(|(id, _)| *id).collect::<Vec<_>>()
        );
        let matches = |index: usize| {
            let output: serde_json::Value = serde_json::from_str(results[index].1).unwrap();
            output["matches"].clone()
        };
        assert_eq!(matches(0)[0]["path"], "existing.txt");
        assert_eq!(matches(1), json!([]));
        assert_eq!(matches(3)[0]["path"], "created.txt");
        assert_eq!(matches(4)[0]["path"], "existing.txt");
    }

    #[tokio::test]
    async fn native_batch_matches_serial_tool_events_and_results() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("first.txt"), "one").unwrap();
        std::fs::write(dir.path().join("second.txt"), "two").unwrap();
        let mut traces = Vec::new();
        // The same absolute, in-workspace input passes both modes. Build
        // defers its path check to the active slot and executes it serially.
        for mode in [Mode::Build, Mode::Yolo] {
            let calls =
                [("call-1", "first*.txt"), ("call-2", "second*.txt")].map(|(id, pattern)| {
                    aiface::NativeToolCall {
                        id: id.into(),
                        name: "find_glob".into(),
                        arguments: json!({"path": dir.path(), "pattern": pattern}).to_string(),
                        thought_signature: format!("signature-{id}"),
                    }
                });
            let mut harness = Harness::new_test()
                .with_mode(mode)
                .with_tool_call_mode(aiface::connector::ToolCallMode::Native)
                .with_mock_streams(vec![Ok(vec![]), Ok(vec!["Finished."])])
                .with_mock_finish_reason(Some("tool_calls"))
                .with_mock_native_calls(calls.to_vec());
            harness.morpheus_tools = Some(MorpheusTools::new(dir.path().to_str().unwrap()));
            let (tx, mut events) = mpsc::unbounded_channel();
            let (_answers, answer_rx) = mpsc::unbounded_channel();
            let (_permissions, perm_rx) = mpsc::unbounded_channel();

            tokio::time::timeout(
                Duration::from_secs(5),
                harness.run_agent_loop(
                    "Find the files",
                    tx,
                    answer_rx,
                    perm_rx,
                    Arc::new(AtomicBool::new(false)),
                ),
            )
            .await
            .unwrap();

            let trace: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
                .filter_map(|event| match event {
                    HarnessEvent::ToolCall { call_ref, .. } => Some(("call", call_ref.unwrap())),
                    HarnessEvent::ToolOutput { output, .. } => Some(("progress", output)),
                    HarnessEvent::ToolResult { output, call_ref } => {
                        Some(("result", format!("{} {output}", call_ref.unwrap())))
                    }
                    HarnessEvent::ToolError { error, .. } => panic!("tool failed: {error}"),
                    _ => None,
                })
                .collect();
            let messages: Vec<_> = harness
                .context_manager
                .build_messages("")
                .into_iter()
                .filter(|message| message.tool_calls.is_some() || message.role == "tool")
                .collect();
            assert_eq!(messages.len(), 4);
            for (exchange, (expected_id, expected_path)) in messages
                .chunks_exact(2)
                .zip([("call-1", "first.txt"), ("call-2", "second.txt")])
            {
                let call = &exchange[0].tool_calls.as_ref().unwrap()[0];
                assert_eq!(call.id, expected_id);
                assert_eq!(
                    call.thought_signature,
                    Some(format!("signature-{expected_id}"))
                );
                assert_eq!(exchange[1].tool_call_id.as_deref(), Some(expected_id));
                let result: serde_json::Value =
                    serde_json::from_str(exchange[1].content.as_deref().unwrap()).unwrap();
                assert_eq!(result["matches"][0]["path"], expected_path);
            }
            assert_eq!(
                trace.iter().map(|(event, _)| *event).collect::<Vec<_>>(),
                ["call", "progress", "result", "call", "progress", "result"]
            );
            traces.push((trace, serde_json::to_value(messages).unwrap()));
        }
        assert_eq!(traces[0], traces[1]);
    }
}
