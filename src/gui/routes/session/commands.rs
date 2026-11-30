use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicBool},
};

use gpui::Context;
use morpheus::{
    assembly::{agent_runtime, build_manual_compaction_harness},
    harness::{ContextManagerState, ManualCompactionOutcome},
    session::export::write_transcript,
};
use tokio::sync::{Notify, mpsc};

use super::{Chat, usage};

pub(super) struct Compaction {
    pub(super) cancel: Arc<Notify>,
}

impl Drop for Compaction {
    fn drop(&mut self) {
        self.cancel.notify_one();
    }
}

impl Chat {
    pub(crate) fn compact(&mut self, cx: &mut Context<Self>) {
        if self.is_busy() {
            self.notice = Some("Context compaction runs between turns.".into());
            cx.notify();
            return;
        }
        let Some(context) = self.context.clone() else {
            self.notice = Some("Nothing to compact yet.".into());
            cx.notify();
            return;
        };
        let config = self.config.clone();
        let cache_key = self.session.id.clone();
        let cancel = Arc::new(Notify::new());
        self.compaction = Some(Compaction {
            cancel: cancel.clone(),
        });
        self.notice = None;
        self.prompt
            .update(cx, |prompt, cx| prompt.set_busy(true, cx));
        cx.notify();

        let worker = agent_runtime().spawn(async move {
            let summary = if config.summarization_models.is_empty() && config.model.as_deref() == Some("auto") {
                config.fallbacks.clone()
            } else {
                config.summarization_models.clone()
            };
            let mut harness = build_manual_compaction_harness(
                &config.provider, config.model.as_deref(), config.base_url.clone(), summary,
                config.local_base_urls.clone(), config.anthropic_ttl_1h, config.openai_cache_retention.clone(),
                config.reasoning.clone(), &cache_key, &config.cwd,
            )?;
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
                chat.prompt
                    .update(cx, |prompt, cx| prompt.set_busy(false, cx));
                chat.notice = Some(match result {
                    Ok(Ok(Some((ManualCompactionOutcome::Compacted, state)))) => {
                        chat.context = Some(state.clone());
                        chat.persist(Some(state));
                        "Context compacted.".into()
                    }
                    Ok(Ok(Some((ManualCompactionOutcome::NothingToCompact, _)))) => {
                        "Nothing to compact yet.".into()
                    }
                    Ok(Ok(None)) => "Compaction stopped.".into(),
                    Ok(Err(error)) => format!("Could not compact context: {error}"),
                    _ => "Could not compact context.".into(),
                });
                chat.start_queued_input(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(crate) fn export(&mut self, cx: &mut Context<Self>) {
        let store = self.session_store.clone();
        let session_id = self.session.id.clone();
        if self.context.is_none() && store.is_none() {
            self.notice = Some("Nothing to export yet.".into());
            cx.notify();
            return;
        }
        let cwd = PathBuf::from(&self.config.cwd);
        let title = self.session.title.clone();
        let context = self.context.clone();
        let in_progress = self.turn.is_some() || self.compaction.is_some();
        let worker = agent_runtime().spawn_blocking(move || {
            let context =
                context_for_export(context, store.as_ref(), &session_id).ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "the session has no recorded agent context yet",
                    )
                })?;
            write_transcript(&context, &title, &cwd)
        });
        cx.spawn(async move |chat, cx| {
            let result = worker.await;
            let _ = chat.update(cx, |chat, cx| {
                chat.notice = Some(match result {
                    Ok(Ok(path)) if in_progress => {
                        format!("Exported the last completed context to {}.", path.display())
                    }
                    Ok(Ok(path)) => format!("Exported transcript to {}.", path.display()),
                    Ok(Err(error)) => format!("Could not export transcript: {error}"),
                    Err(_) => "The transcript export failed.".into(),
                });
                cx.notify();
            });
        })
        .detach();
    }
}

fn context_for_export(
    context: Option<ContextManagerState>,
    store: Option<&morpheus::session::store::SessionStore>,
    session_id: &str,
) -> Option<ContextManagerState> {
    context.or_else(|| store.and_then(|store| store.load_context(session_id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use morpheus::types::Session;

    #[test]
    fn export_loads_persisted_context_when_no_live_snapshot_exists() {
        let dir = tempfile::tempdir().unwrap();
        let store = morpheus::session::store::SessionStore::with_dir(
            dir.path().join("sessions"),
            "test".into(),
        );
        let session = Session {
            id: "export-session".into(),
            title: "Export".into(),
            messages: Vec::new(),
            created_at: 0,
            title_generated: false,
            provider: None,
            model: None,
            reasoning: None,
            agents_panes: None,
            agents_mode_open: false,
            agents_hidden: Vec::new(),
            input_history: Vec::new(),
            ctx_ids: Default::default(),
            main_agent_worktree: None,
        };
        let state = ContextManagerState::default();
        store.save_session_with_context(&session, &state);

        assert!(context_for_export(None, Some(&store), &session.id).is_some());
        assert!(context_for_export(None, None, &session.id).is_none());
    }
}
