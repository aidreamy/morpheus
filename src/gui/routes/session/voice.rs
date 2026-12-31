//! Live voice input for the GUI chat prompt, backed by the shared voice
//! session consumer in [`morpheus::listen`].

use std::time::Duration;

use gpui::Context;

use super::Chat;
#[cfg(feature = "listen")]
use crate::component::toast::{Toast, ToastVariant};

/// How often the active session is polled for worker events.
const POLL_INTERVAL: Duration = Duration::from_millis(33);

/// Voice-input state attached to a chat.
#[derive(Default)]
pub(super) struct Voice {
    enabled: bool,
    processing: bool,
    /// Bumped on every start or teardown so a stale polling task exits.
    generation: usize,
    #[cfg(feature = "listen")]
    session: Option<morpheus::listen::VoiceSession>,
    #[cfg(feature = "listen")]
    draft: morpheus::listen::VoiceDraft,
}

impl Voice {
    pub(super) const fn is_active(&self) -> bool {
        self.enabled
    }

    pub(super) const fn is_processing(&self) -> bool {
        self.processing
    }
}

impl Chat {
    /// Toggle live voice input for the chat prompt.
    pub(crate) fn toggle_voice(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "listen")]
        {
            if self.voice.enabled {
                self.stop_voice(cx);
                return;
            }
            if self.voice.session.is_some() {
                return;
            }
            let cursor = self.prompt.read(cx).caret_pos();
            self.voice.generation = self.voice.generation.wrapping_add(1);
            self.voice.enabled = true;
            self.voice.draft.reset(cursor);
            let setup = morpheus::setup::Setup::load();
            let corrector = setup
                .stt
                .correct_transcript
                .then(|| self.prompt_corrector(&setup));
            self.voice.session = Some(morpheus::listen::VoiceSession::start_with_correction(
                corrector,
            ));
            self.sync_voice_state(cx);
            let generation = self.voice.generation;
            cx.spawn(async move |chat, cx| {
                loop {
                    cx.background_executor().timer(POLL_INTERVAL).await;
                    let keep = chat.update(cx, |chat, cx| {
                        if chat.voice.generation != generation {
                            return false;
                        }
                        chat.poll_voice(cx);
                        chat.voice.session.is_some()
                    });
                    if !matches!(keep, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
        }
        #[cfg(not(feature = "listen"))]
        self.toast(
            Toast::new(
                "Live voice input requires a build with voice support.",
                ToastVariant::Warning,
            )
            .title("Voice"),
            cx,
        );
    }

    fn stop_voice(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "listen")]
        {
            self.voice.enabled = false;
            if let Some(session) = &self.voice.session {
                session.stop();
            }
            self.sync_voice_state(cx);
        }
        #[cfg(not(feature = "listen"))]
        let _ = cx;
    }

    /// Stop and drop an active voice session when the chat leaves the screen.
    pub(crate) fn leave_voice(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "listen")]
        if self.voice.session.is_some() || self.voice.enabled {
            self.voice.generation = self.voice.generation.wrapping_add(1);
            self.voice.session = None;
            self.voice.enabled = false;
            self.voice.processing = false;
            self.voice.draft.reset(0);
            self.sync_voice_state(cx);
        }
        #[cfg(not(feature = "listen"))]
        let _ = cx;
    }

    fn poll_voice(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "listen")]
        {
            let Some(session) = &self.voice.session else {
                return;
            };
            let events = session.events();
            if events.is_empty() {
                return;
            }
            let mut finished = None;
            let mut changed = false;
            for event in events {
                match event {
                    morpheus::listen::VoiceEvent::Levels(_) => {}
                    morpheus::listen::VoiceEvent::Processing(active) => {
                        self.voice.processing = active;
                        changed = true;
                    }
                    morpheus::listen::VoiceEvent::Transcript(text) => {
                        self.edit_voice(cx, |draft, value, cursor| {
                            draft.apply_live(value, cursor, &text)
                        });
                    }
                    morpheus::listen::VoiceEvent::Commit(utterance) => {
                        self.edit_voice(cx, |draft, value, cursor| {
                            draft.commit_utterance(value, cursor, &utterance)
                        });
                    }
                    morpheus::listen::VoiceEvent::Finished(result) => {
                        finished = Some(result);
                        break;
                    }
                }
            }
            if let Some(result) = finished {
                match result {
                    Ok(utterance) => self.edit_voice(cx, |draft, value, cursor| {
                        draft.commit_utterance(value, cursor, &utterance)
                    }),
                    Err(message) => {
                        self.toast(
                            Toast::new(message, ToastVariant::Warning).title("Voice input"),
                            cx,
                        );
                    }
                }
                let cursor = self.prompt.read(cx).caret_pos();
                self.voice.draft.reset(cursor);
                self.voice.session = None;
                self.voice.enabled = false;
                self.voice.processing = false;
                changed = true;
            }
            if changed {
                self.sync_voice_state(cx);
            }
        }
        #[cfg(not(feature = "listen"))]
        let _ = cx;
    }

    #[cfg(feature = "listen")]
    fn sync_voice_state(&mut self, cx: &mut Context<Self>) {
        let active = self.voice.enabled;
        let processing = self.voice.processing;
        self.prompt.update(cx, |prompt, cx| {
            prompt.set_voice_state(active, processing, cx)
        });
        cx.notify();
    }

    #[cfg(feature = "listen")]
    fn edit_voice(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(
            &mut morpheus::listen::VoiceDraft,
            &str,
            usize,
        ) -> Option<morpheus::listen::DraftEdit>,
    ) {
        let draft = &mut self.voice.draft;
        self.prompt.update(cx, |prompt, cx| {
            if let Some(edit) = edit(draft, prompt.value(), prompt.caret_pos())
                && prompt.voice_replace(edit.start, edit.end, &edit.text)
            {
                cx.notify();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::Voice;

    #[test]
    fn voice_is_inactive_by_default() {
        let voice = Voice::default();
        assert!(!voice.is_active());
    }
}
