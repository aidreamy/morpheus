//! Voice input for the TUI: shared live session plus prompt integration.
//!
//! The capture and transcription worker lives in [`morpheus::listen`]; this
//! module applies its transcripts to the TUI prompt and feeds the prompt-row
//! equalizer.

use ratatui::buffer::Buffer;

#[cfg(feature = "listen")]
use crate::component::agent_spinner_bass::AgentSpinnerBass;
use crate::component::prompt::PromptView;
use crate::theme::Theme;
use morpheus_tui::core::lib::rgba::RGBA;

/// Equalizer bars requested from the bass spinner.
pub const VOICE_BARS: usize = 8;

const AVAILABLE: bool = cfg!(feature = "listen");

/// Voice-input state attached to the App.
pub struct VoiceState {
    enabled: bool,
    #[cfg(feature = "listen")]
    session: Option<morpheus::listen::VoiceSession>,
    #[cfg(feature = "listen")]
    bass: Option<AgentSpinnerBass>,
    #[cfg(feature = "listen")]
    levels: Vec<f32>,
    #[cfg(feature = "listen")]
    draft: morpheus::listen::VoiceDraft,
}

impl Default for VoiceState {
    fn default() -> Self {
        Self {
            enabled: false,
            #[cfg(feature = "listen")]
            session: None,
            #[cfg(feature = "listen")]
            bass: None,
            #[cfg(feature = "listen")]
            levels: vec![0.0; VOICE_BARS],
            #[cfg(feature = "listen")]
            draft: morpheus::listen::VoiceDraft::default(),
        }
    }
}

impl VoiceState {
    #[must_use]
    pub const fn is_active(&self) -> bool {
        self.enabled
    }

    /// Whether a worker is still running (recording or finalizing the stop).
    #[must_use]
    pub fn is_busy(&self) -> bool {
        #[cfg(feature = "listen")]
        {
            self.session.is_some()
        }
        #[cfg(not(feature = "listen"))]
        {
            false
        }
    }

    pub fn toggle(&mut self, prompt: &mut PromptView) {
        if !AVAILABLE {
            let _ = prompt;
            return;
        }
        #[cfg(feature = "listen")]
        {
            if self.enabled {
                self.stop();
                return;
            }
            if self.session.is_some() {
                return;
            }
            self.enabled = true;
            self.draft.reset(prompt.cursor_pos);
            self.levels = vec![0.0; VOICE_BARS];
            self.session = Some(morpheus::listen::VoiceSession::start());
        }
    }

    fn stop(&mut self) {
        self.enabled = false;
        #[cfg(feature = "listen")]
        if let Some(session) = &self.session {
            session.stop();
        }
    }

    /// Apply worker events to the prompt; returns an error to show as a toast.
    pub fn tick(&mut self, prompt: &mut PromptView) -> Option<String> {
        #[cfg(feature = "listen")]
        {
            let mut finished = None;
            let mut error = None;
            let events = self
                .session
                .as_ref()
                .map(|session| session.events())
                .unwrap_or_default();
            for event in events {
                match event {
                    morpheus::listen::VoiceEvent::Levels(levels) => self.levels = levels,
                    morpheus::listen::VoiceEvent::Transcript(text) => {
                        self.apply_live(prompt, &text);
                    }
                    morpheus::listen::VoiceEvent::Commit(text) => {
                        self.commit_live(prompt, &text);
                    }
                    morpheus::listen::VoiceEvent::Finished(result) => {
                        finished = Some(result);
                        break;
                    }
                }
            }
            if let Some(result) = finished {
                match result {
                    Ok(text) => self.apply_live(prompt, &text),
                    Err(message) => error = Some(message),
                }
                self.draft.reset(prompt.cursor_pos);
                self.enabled = false;
                self.session = None;
                self.levels = vec![0.0; VOICE_BARS];
                if let Some(spinner) = &mut self.bass {
                    spinner.set_bass_levels(None);
                }
            }
            error
        }
        #[cfg(not(feature = "listen"))]
        {
            let _ = prompt;
            None
        }
    }

    /// Replace the previous live transcript with `text`, preserving the rest
    /// of the draft.
    fn apply_live(&mut self, prompt: &mut PromptView, text: &str) {
        #[cfg(feature = "listen")]
        if let Some(edit) = self
            .draft
            .apply_live(&prompt.input, prompt.cursor_pos, text)
        {
            prompt.replace_range(edit.start, edit.end, &edit.text);
        }
        #[cfg(not(feature = "listen"))]
        let _ = (prompt, text);
    }

    /// Freeze the current utterance in the prompt so the next one is appended
    /// after it.
    fn commit_live(&mut self, prompt: &mut PromptView, text: &str) {
        #[cfg(feature = "listen")]
        if let Some(edit) = self
            .draft
            .commit_live(&prompt.input, prompt.cursor_pos, text)
        {
            prompt.replace_range(edit.start, edit.end, &edit.text);
        }
        #[cfg(not(feature = "listen"))]
        let _ = (prompt, text);
    }

    /// Advance the equalizer animation by `ticks` 30-fps frames.
    pub fn advance(&mut self, ticks: u32) {
        #[cfg(feature = "listen")]
        if let Some(spinner) = &mut self.bass {
            for _ in 0..ticks {
                spinner.advance();
            }
        }
        #[cfg(not(feature = "listen"))]
        let _ = ticks;
    }

    /// Draw the voice equalizer at the shared spinner row position.
    pub fn render_spinner(
        &mut self,
        buf: &mut Buffer,
        x: u16,
        y: u16,
        theme: &Theme,
        color: RGBA,
    ) {
        #[cfg(feature = "listen")]
        {
            let levels = self.levels.clone();
            let spinner = self.bass.get_or_insert_with(|| {
                let mut spinner = AgentSpinnerBass::new("", theme);
                spinner.set_mode_color(color);
                spinner
            });
            spinner.set_mode_color(color);
            spinner.set_bass_levels(Some(levels));
            spinner.render(buf, x, y);
        }
        #[cfg(not(feature = "listen"))]
        let _ = (buf, x, y, theme, color);
    }
}


#[cfg(all(test, feature = "listen"))]
mod tests {
    use super::VoiceState;
    use crate::component::prompt::PromptView;

    fn delete_all(prompt: &mut PromptView) {
        while !prompt.input.is_empty() {
            prompt.backspace();
        }
    }

    #[test]
    fn deleted_live_text_does_not_reappear() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        // First utterance is transcribed and inserted into the prompt.
        state.apply_live(&mut prompt, "olá");
        assert_eq!(prompt.input, "olá");

        // The user manually deletes the inserted text.
        delete_all(&mut prompt);

        // A later transcription of the accumulated audio still contains the
        // old utterance; it must not reappear in the prompt.
        state.apply_live(&mut prompt, "olá mundo");
        assert_eq!(prompt.input, "mundo");
        assert!(!prompt.input.contains("olá"));
    }

    #[test]
    fn deleted_live_text_stays_gone_across_later_transcripts() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        delete_all(&mut prompt);

        // Every later transcript is cumulative and still starts with the
        // deleted text, so all of them must be stripped.
        state.apply_live(&mut prompt, "olá mundo");
        state.apply_live(&mut prompt, "olá mundo feliz");
        assert_eq!(prompt.input, "mundo feliz");
        assert!(!prompt.input.contains("olá"));
    }

    #[test]
    fn deleting_again_consumes_the_latest_transcript() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        delete_all(&mut prompt);
        state.apply_live(&mut prompt, "olá mundo");
        delete_all(&mut prompt);

        state.apply_live(&mut prompt, "olá mundo feliz");
        assert_eq!(prompt.input, "feliz");
    }

    #[test]
    fn intact_live_range_still_replaces_with_full_transcript() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        state.apply_live(&mut prompt, "olá mundo");
        assert_eq!(prompt.input, "olá mundo");
    }

    #[test]
    fn live_transcript_preserves_untouched_draft() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        prompt.type_char('x');
        state.draft.reset(prompt.cursor_pos);

        state.apply_live(&mut prompt, "olá");
        state.apply_live(&mut prompt, "olá mundo");
        assert_eq!(prompt.input, "x olá mundo");
    }

    #[test]
    fn pause_commits_then_appends_next_utterance() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        state.commit_live(&mut prompt, "olá");
        assert_eq!(prompt.input, "olá");

        state.apply_live(&mut prompt, "mundo");
        state.apply_live(&mut prompt, "mundo feliz");
        assert_eq!(prompt.input, "olá mundo feliz");
    }

    #[test]
    fn commit_after_delete_keeps_deleted_text_out() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        delete_all(&mut prompt);
        state.commit_live(&mut prompt, "olá mundo");
        assert_eq!(prompt.input, "mundo");

        state.apply_live(&mut prompt, "tudo bem");
        assert_eq!(prompt.input, "mundo tudo bem");
    }

    #[test]
    fn new_utterance_follows_cursor_after_commit() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        state.commit_live(&mut prompt, "olá");

        prompt.type_char('x');
        state.apply_live(&mut prompt, "mundo");
        assert_eq!(prompt.input, "oláx mundo");
    }

    #[test]
    fn empty_transcript_does_not_change_the_prompt() {
        let mut state = VoiceState::default();
        let mut prompt = PromptView::new();

        state.apply_live(&mut prompt, "olá");
        state.apply_live(&mut prompt, "");
        assert_eq!(prompt.input, "olá");

        state.commit_live(&mut prompt, "");
        assert_eq!(prompt.input, "olá");
    }
}
