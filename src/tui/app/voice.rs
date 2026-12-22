//! App wiring for voice input (microphone toggle and live transcription).

use super::{App, AppMode};
use crate::ui::toast::{ToastOptions, ToastVariant};

impl App {
    pub(crate) fn toggle_voice_input(&mut self) {
        if !matches!(self.mode(), AppMode::Session) {
            return;
        }
        self.prompt_view.focus();
        #[cfg(feature = "listen")]
        let corrector = (!self.voice.is_busy() && self.setup.stt.correct_transcript)
            .then(|| self.prompt_corrector());
        self.voice.toggle(
            &mut self.prompt_view,
            #[cfg(feature = "listen")]
            self.state.current_session_id.as_deref(),
            #[cfg(feature = "listen")]
            corrector,
        );
    }

    /// Drain voice-input events into the prompt and report failures.
    pub(super) fn poll_voice_input(&mut self) {
        if let Some(error) = self.voice.tick(
            &mut self.prompt_view,
            #[cfg(feature = "listen")]
            self.state.current_session_id.as_deref(),
        ) {
            self.toast_state.show(ToastOptions {
                title: Some("Voice input".into()),
                message: error,
                variant: ToastVariant::Warning,
                duration_ms: 6000,
            });
        }
    }
}
