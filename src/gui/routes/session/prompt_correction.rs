//! The composer band's `correct` control: one-shot, non-streaming correction
//! of the whole draft.
//!
//! The runner itself is shared with the TUI (`morpheus::prompt_correction`);
//! only the route it is given and how this surface reports the outcome live
//! here. The correction never enters the transcript and never touches the
//! running agent's context: the draft stays visible and editable until the
//! answer arrives, and an answer for a draft that moved on is dropped.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use gpui::Context;
use morpheus::assembly::agent_runtime;
use morpheus::fallback::load_prompt_corrector_fallbacks;
use morpheus::prompt_correction::Corrector;
use morpheus::setup::Setup;

use super::Chat;
use crate::component::toast::{Toast, ToastVariant};

impl Chat {
    /// Correct the composer's whole draft with the session's model (or the
    /// correction routes configured in Router Settings).
    pub(super) fn correct_prompt(&mut self, cx: &mut Context<Self>) {
        if self.prompt_correction.is_some() {
            return;
        }
        let prompt = self
            .shared_prompt
            .clone()
            .unwrap_or_else(|| self.prompt.clone());
        let original = prompt.read(cx).value().to_string();
        if original.trim().is_empty() {
            self.toast(
                Toast::new(
                    "Write a prompt before correcting it.",
                    ToastVariant::Warning,
                )
                .title("Prompt correction")
                .duration(Duration::from_secs(4)),
                cx,
            );
            return;
        }

        let corrector = self.prompt_corrector(&Setup::load());
        let cancelled = Arc::new(AtomicBool::new(false));
        let text = original.clone();
        let worker =
            agent_runtime().spawn(async move { corrector.correct_text(&text, &cancelled).await });

        self.prompt_correction = Some(cx.spawn(async move |chat, cx| {
            let result = match worker.await {
                Ok(result) => result,
                Err(error) => Err(error.to_string()),
            };
            let _ = chat.update(cx, |chat, cx| {
                chat.prompt_correction = None;
                match result {
                    Ok(corrected) if corrected.trim().is_empty() => {
                        chat.toast(
                            Toast::new(
                                "The model returned an empty correction; the prompt was kept.",
                                ToastVariant::Error,
                            )
                            .title("Prompt correction")
                            .duration(Duration::from_secs(5)),
                            cx,
                        );
                    }
                    Ok(corrected) => {
                        // The user may have kept typing (or sent the draft)
                        // while the request was in flight: never overwrite
                        // newer input with an obsolete correction.
                        prompt.update(cx, |prompt, cx| {
                            if prompt.value() == original {
                                prompt.set_text(corrected.trim().to_owned(), cx);
                            }
                        });
                    }
                    Err(error) => {
                        chat.toast(
                            Toast::new(
                                format!("Could not correct the prompt: {error}"),
                                ToastVariant::Error,
                            )
                            .title("Prompt correction")
                            .duration(Duration::from_secs(8)),
                            cx,
                        );
                    }
                }
            });
        }));
    }

    pub(super) fn prompt_corrector(&self, setup: &Setup) -> Corrector {
        let provider = self.config.provider.trim();
        let session_route = self
            .config
            .model
            .as_deref()
            .map(str::trim)
            .filter(|model| !provider.is_empty() && !model.is_empty() && *model != "auto")
            .map(|model| (provider.to_owned(), model.to_owned()));
        Corrector {
            fallbacks: load_prompt_corrector_fallbacks(setup),
            session_route,
            cwd: self.config.cwd.clone(),
            local_base_urls: self.config.local_base_urls.clone(),
        }
    }
}
