use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use gpui::Context;
use morpheus::{
    assembly::{agent_runtime, build_manual_compaction_harness},
    github::issues,
    harness::ManualCompactionOutcome,
    session::export::write_transcript,
};
use tokio::sync::{Notify, mpsc};

use super::{Chat, usage};
use crate::component::toast::{Toast, ToastVariant};

pub(super) struct Compaction {
    pub(super) cancel: Arc<Notify>,
    pub(super) stopping: bool,
}

impl Drop for Compaction {
    fn drop(&mut self) {
        self.cancel.notify_one();
    }
}

impl Chat {
    pub(crate) fn compact(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            self.toast(
                Toast::new(
                    "The agent is working - /compact runs between messages.",
                    ToastVariant::Warning,
                )
                .title("Compact")
                .duration(std::time::Duration::from_secs(4)),
                cx,
            );
            return;
        }
        let Some(context) = self.context.clone() else {
            self.toast(
                Toast::new("Nothing to compact yet.", ToastVariant::Warning)
                    .title("Compact")
                    .duration(std::time::Duration::from_secs(4)),
                cx,
            );
            return;
        };
        let has_report = issues::has_report_context(&context);
        let config = self.config.clone();
        let cache_key = self.session.id.clone();
        let cancel = Arc::new(Notify::new());
        self.compaction = Some(Compaction {
            cancel: cancel.clone(),
            stopping: false,
        });
        let session_lease = self.session_store.clone();
        self.notice = None;
        self.prompt.update(cx, |prompt, cx| {
            prompt.set_busy(true, cx);
            prompt.set_queueable(true, None, cx);
        });
        cx.notify();

        let worker = agent_runtime().spawn(async move {
            let _session_lease = session_lease;
            let summary = if has_report {
                Vec::new()
            } else if config.summarization_models.is_empty() && config.model.as_deref() == Some("auto") {
                config.fallbacks.clone()
            } else {
                config.summarization_models.clone()
            };
            let mut harness = build_manual_compaction_harness(
                &config.provider, config.model.as_deref(), config.base_url.clone(), summary,
                config.local_base_urls.clone(), config.anthropic_ttl_1h, config.openai_cache_retention.clone(),
                config.reasoning.clone(), &cache_key, &config.cwd,
            )?;
            if has_report {
                harness = issues::guard_harness(harness, false);
            }
            harness.context_manager.restore_state(&context);
            let (events, mut receiver) = mpsc::unbounded_channel();
            let outcome = tokio::select! {
                biased;
                _ = cancel.notified() => None,
                outcome = harness.compact_on_demand(&events, Arc::new(AtomicBool::new(false))) => Some(outcome),
            };
            while let Ok(event) = receiver.try_recv() {
                if let Some(record) = usage::record(&cache_key, &event) {
                    usage::append(&record);
                }
            }
            Ok::<_, String>(outcome.map(|outcome| (outcome, harness.context_manager.save_state())))
        });
        cx.spawn(async move |chat, cx| {
            let result = worker.await;
            let _ = chat.update(cx, |chat, cx| {
                chat.compaction = None;
                chat.prompt.update(cx, |prompt, cx| {
                    prompt.set_busy(false, cx);
                    prompt.set_queueable(false, None, cx);
                });
                let toast = match result {
                    Ok(Ok(Some((ManualCompactionOutcome::Compacted, state)))) => {
                        chat.persist(Some(state));
                        Toast::new("Session context summarized.", ToastVariant::Success)
                            .title("Compacted")
                            .duration(std::time::Duration::from_secs(4))
                    }
                    Ok(Ok(Some((ManualCompactionOutcome::NothingToCompact, _)))) => {
                        Toast::new("Nothing to compact yet.", ToastVariant::Info)
                            .title("Compact")
                            .duration(std::time::Duration::from_secs(4))
                    }
                    Ok(Ok(None)) => Toast::new("Compaction stopped.", ToastVariant::Info)
                        .title("Compact")
                        .duration(std::time::Duration::from_secs(4)),
                    Ok(Err(error)) => Toast::new(
                        format!("Could not compact context: {error}"),
                        ToastVariant::Error,
                    )
                    .title("Compact failed")
                    .duration(std::time::Duration::from_secs(8)),
                    _ => Toast::new(
                        "The summarization call did not complete.",
                        ToastVariant::Error,
                    )
                    .title("Compact failed")
                    .duration(std::time::Duration::from_secs(8)),
                };
                chat.toast(toast, cx);
                chat.pump_queue(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn export(&mut self, cx: &mut Context<Self>) {
        let Some(context) = self.context.clone() else {
            self.toast(
                Toast::new("No active session.", ToastVariant::Warning)
                    .title("Export")
                    .duration(std::time::Duration::from_secs(4)),
                cx,
            );
            return;
        };
        let cwd = PathBuf::from(&self.config.cwd);
        let title = self.session.title.clone();
        let in_progress = self.turn.is_some() || self.compaction.is_some();
        let worker =
            agent_runtime().spawn_blocking(move || write_transcript(&context, &title, &cwd));
        cx.spawn(async move |chat, cx| {
            let result = worker.await;
            let _ = chat.update(cx, |chat, cx| {
                let toast = match result {
                    Ok(Ok(path)) if in_progress => Toast::new(
                        format!(
                            "Export: transcript written to {}. (snapshot as of the last \
                             persisted turn; the agent is still working)",
                            path.display()
                        ),
                        ToastVariant::Info,
                    )
                    .title("Export")
                    .duration(std::time::Duration::from_secs(8)),
                    Ok(Ok(path)) => Toast::new(
                        format!("Export: transcript written to {}.", path.display()),
                        ToastVariant::Info,
                    )
                    .title("Export")
                    .duration(std::time::Duration::from_secs(8)),
                    Ok(Err(error)) => Toast::new(
                        format!("Export: could not write the transcript: {error}"),
                        ToastVariant::Warning,
                    )
                    .title("Export")
                    .duration(std::time::Duration::from_secs(8)),
                    Err(_) => Toast::new(
                        "Export: could not write the transcript.",
                        ToastVariant::Warning,
                    )
                    .title("Export")
                    .duration(std::time::Duration::from_secs(8)),
                };
                chat.toast(toast, cx);
                cx.notify();
            });
        })
        .detach();
    }
}
