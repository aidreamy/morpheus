//! Live voice input for the GUI chat prompt, backed by the shared voice
//! session consumer in [`morpheus::listen`].

use std::time::Duration;

use gpui::Context;

use super::Chat;
use crate::component::toast::{Toast, ToastVariant};

/// How often the active session is polled for worker events.
const POLL_INTERVAL: Duration = Duration::from_millis(33);

/// Voice-input state attached to a chat.
#[derive(Default)]
pub(super) struct Voice {
    enabled: bool,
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
            self.voice.session = Some(morpheus::listen::VoiceSession::start());
            self.prompt
                .update(cx, |prompt, cx| prompt.set_voice_active(true, cx));
            let generation = self.voice.generation;
            cx.spawn(async move |chat, cx| {
                loop {
                    cx.background_executor().timer(POLL_INTERVAL).await;
                    let keep = chat.update(cx, |chat, cx| {
                        chat.poll_voice(cx);
                        chat.voice.session.is_some() && chat.voice.generation == generation
                    });
                    if !matches!(keep, Ok(true)) {
                        break;
                    }
                }
            })
            .detach();
            cx.notify();
        }
        #[cfg(not(feature = "listen"))]
        let _ = cx;
    }

    fn stop_voice(&mut self, cx: &mut Context<Self>) {
        #[cfg(feature = "listen")]
        {
            self.voice.enabled = false;
            if let Some(session) = &self.voice.session {
                session.stop();
            }
            self.prompt
                .update(cx, |prompt, cx| prompt.set_voice_active(false, cx));
            cx.notify();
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
            self.voice.draft.reset(0);
            self.prompt
                .update(cx, |prompt, cx| prompt.set_voice_active(false, cx));
            cx.notify();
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
                    morpheus::listen::VoiceEvent::Transcript(text) => {
                        self.apply_voice(&text, false, cx);
                        changed = true;
                    }
                    morpheus::listen::VoiceEvent::Commit(text) => {
                        self.apply_voice(&text, true, cx);
                        changed = true;
                    }
                    morpheus::listen::VoiceEvent::Finished(result) => {
                        finished = Some(result);
                        break;
                    }
                }
            }
            if let Some(result) = finished {
                match result {
                    Ok(text) => self.apply_voice(&text, false, cx),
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
                self.prompt
                    .update(cx, |prompt, cx| prompt.set_voice_active(false, cx));
                changed = true;
            }
            if changed {
                cx.notify();
            }
        }
        #[cfg(not(feature = "listen"))]
        let _ = cx;
    }

    fn apply_voice(&mut self, text: &str, commit: bool, cx: &mut Context<Self>) {
        #[cfg(feature = "listen")]
        {
            let prompt = self.prompt.clone();
            let draft = &mut self.voice.draft;
            prompt.update(cx, |prompt, cx| {
                let cursor = prompt.caret_pos();
                let edit = if commit {
                    draft.commit_live(prompt.value(), cursor, text)
                } else {
                    draft.apply_live(prompt.value(), cursor, text)
                };
                if let Some(edit) = edit {
                    prompt.voice_replace(edit.start, edit.end, &edit.text);
                    cx.notify();
                }
            });
        }
        #[cfg(not(feature = "listen"))]
        let _ = (text, commit, cx);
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
