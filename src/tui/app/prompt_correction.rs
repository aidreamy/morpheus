//! One-off, non-streaming prompt correction.
//!
//! This intentionally lives outside the agent loop: correcting a draft must
//! neither create a transcript message nor alter the running agent's context.

use super::App;
use morpheus::harness::HarnessEvent;
use morpheus::prompt_correction;

impl App {
    /// Start a normal REST completion that improves the complete prompt draft.
    /// The draft stays visible and editable until the event handler receives a
    /// successful response whose `original` snapshot still matches it.
    pub(super) fn start_prompt_correction(&mut self) {
        if self.prompt_correction_active || self.prompt_view.input.is_empty() {
            return;
        }

        let original = self.prompt_view.input.clone();
        let text = self.prompt_view.expand_pasted_text(&original);
        let request = prompt_correction::request(&text);
        let fallbacks = self.router_view.prompt_corrector_fallbacks.clone();
        let session_route = self.session_correction_route();
        let local_base_urls = self.configured_local_base_urls();
        // The corrector runs as part of the main agent's turn, so it sees the
        // same workspace the agent does (the worktree when pinned).
        let cwd = super::agents_dispatch::main_agent_effective_cwd(self)
            .to_string_lossy()
            .into_owned();
        let event_tx = self.event_tx.clone();
        let cancelled = self.prompt_correction_cancel.clone();

        self.prompt_correction_active = true;
        self.prompt_correction_cancel
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.prompt_correction_spinner = Some(crate::component::any_spinner::AnySpinner::new(
            "",
            &self.theme,
            self.setup.appearance.spinner,
        ));
        self.prompt_correction_task = Some(self.tokio_handle.spawn(async move {
            let route = session_route
                .as_ref()
                .map(|(provider, model)| (provider.as_str(), model.as_str()));
            let result = prompt_correction::correct(
                &request,
                &fallbacks,
                route,
                &cwd,
                &local_base_urls,
                &cancelled,
            )
            .await;
            // A cancelled correction must never surface: the flag is checked
            // right before the event is published so a response that arrived
            // in the same poll cycle as the cancel is dropped.
            if cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let _ = event_tx.send(HarnessEvent::PromptCorrection { original, result });
        }));
    }

    /// Cancel the in-flight prompt correction (the Esc path). Only effective
    /// while the correction is still running - once the model's answer has
    /// been applied the flag is already down and this is a no-op.
    ///
    /// The original draft is the thing being "restored":
    /// `start_prompt_correction` never mutates the prompt (the draft stays
    /// visible and editable for the whole request), so cancelling never
    /// needs to write text back - it only aborts the task, clears the
    /// spinner and lowers the flag. Any response the model still manages to
    /// emit is dropped by the cancel-flag check in the spawned task and by
    /// the event handler.
    pub(super) fn cancel_prompt_correction(&mut self) {
        if !self.prompt_correction_active {
            return;
        }
        self.prompt_correction_cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(task) = self.prompt_correction_task.take() {
            task.abort();
        }
        self.prompt_correction_active = false;
        self.prompt_correction_spinner = None;
        self.toast_state.show(crate::ui::toast::ToastOptions {
            title: Some("Prompt correction".into()),
            message: "Correction cancelled; the original prompt was kept.".into(),
            variant: crate::ui::toast::ToastVariant::Info,
            duration_ms: 3000,
        });
    }
}

impl App {
    /// Build the default correction route from the session's own agent-loop
    /// selection (the same `provider`/`model` the next agent turn would use).
    /// `None` when the session has no concrete model (empty provider or the
    /// symbolic `auto` - the router's fallback list is the contract there).
    pub(super) fn session_correction_route(&self) -> Option<(String, String)> {
        let provider = self.llm_config.provider.trim();
        if provider.is_empty() {
            return None;
        }
        let model = self.llm_config.model.as_deref()?.trim();
        if model.is_empty() || model == "auto" {
            return None;
        }
        Some((provider.to_string(), model.to_string()))
    }
}
