//! App wiring for voice input (microphone toggle and live transcription).

use super::{App, AppMode};
use crate::ui::toast::{ToastOptions, ToastVariant};

impl App {
    /// Toggle the microphone from the prompt button or Alt+V.
    pub(crate) fn toggle_voice_input(&mut self) {
        if !matches!(self.mode(), AppMode::Session) {
            return;
        }
        self.prompt_view.focus();
        self.voice.toggle(&mut self.prompt_view);
    }

    /// Drain voice-input events into the prompt and report failures.
    pub(super) fn poll_voice_input(&mut self) {
        if let Some(error) = self.voice.tick(&mut self.prompt_view) {
            self.toast_state.show(ToastOptions {
                title: Some("Voice input".into()),
                message: error,
                variant: ToastVariant::Warning,
                duration_ms: 6000,
            });
        }
    }
}
