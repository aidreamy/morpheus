//! Settings → TTS: the searchable voice picker.
//!
//! The picker lists the installed Kokoro bundle's published voices (name,
//! language, gender and model) through the SAME shared list component as
//! `/models`. Picking one applies the speaker id AND the espeak-ng language
//! together, so the user never has to know an id or a language code.

use crossterm::event::KeyCode;

use crate::ui::dialogs::DialogType;
use crate::ui::voice_list;
pub(in crate::app) use morpheus::setup::voice::voice_choices;

use super::super::App;

impl App {
    /// Open the voice picker for the configured bundle, with the current
    /// speaker preselected so an immediate Enter is a no-op instead of a
    /// silent switch to the first catalog row.
    pub(in crate::app) fn open_voice_dialog(&mut self) {
        let voices = voice_choices(self.setup.tts.model_dir.trim());
        let current = self.setup.tts.speaker;
        // Rows of the configured bundle have `model_dir: None`; preferring
        // them keeps the preselection stable when the same id also exists in
        // another installed bundle.
        let selected = voices
            .iter()
            .position(|voice| voice.speaker == current && voice.model_dir.is_none())
            .or_else(|| voices.iter().position(|voice| voice.speaker == current))
            .unwrap_or(0);
        self.dialog.show(DialogType::VoiceList {
            voices,
            current,
            filter: crate::component::list_dialog::FilterState {
                selected,
                ..Default::default()
            },
        });
    }

    pub(in crate::app) fn is_voice_dialog_visible(&self) -> bool {
        self.dialog
            .current()
            .is_some_and(|d| matches!(d.dialog_type, DialogType::VoiceList { .. }))
    }

    /// Keyboard handling while the VoiceList is on top: Up/Down walk the
    /// FILTERED voices (wrapping), Enter applies the highlighted one, Esc
    /// closes, and typing/Backspace edits the shared Search filter. The
    /// selection is a voice index, so headers can never be confirmed.
    pub(in crate::app) fn handle_voice_dialog_key(&mut self, key: KeyCode) -> bool {
        if !self.is_voice_dialog_visible() {
            return false;
        }
        match key {
            KeyCode::Up => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::VoiceList { voices, filter, .. } = &mut d.dialog_type
                {
                    let len = voice_list::filtered(voices, &filter.filter).len();
                    filter.select_prev(len);
                }
                true
            }
            KeyCode::Down => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::VoiceList { voices, filter, .. } = &mut d.dialog_type
                {
                    let len = voice_list::filtered(voices, &filter.filter).len();
                    filter.select_next(len);
                }
                true
            }
            KeyCode::Enter => {
                self.confirm_voice_selection();
                true
            }
            KeyCode::Esc => {
                self.dialog.pop();
                true
            }
            KeyCode::Backspace => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::VoiceList { filter, .. } = &mut d.dialog_type
                {
                    filter.pop_char();
                }
                true
            }
            KeyCode::Char(ch) => {
                if let Some(d) = self.dialog.current_mut()
                    && let DialogType::VoiceList { filter, .. } = &mut d.dialog_type
                {
                    filter.push_char(ch);
                }
                true
            }
            _ => false,
        }
    }

    /// Apply the highlighted voice: speaker + language from the SAME row,
    /// persisted together so the daemon (which reads setup.json at startup)
    /// is restarted with a consistent pair.
    fn confirm_voice_selection(&mut self) {
        let selected = self.dialog.current().and_then(|d| match &d.dialog_type {
            DialogType::VoiceList { voices, filter, .. } => {
                let matching = voice_list::filtered(voices, &filter.filter);
                matching
                    .get(filter.clamped(matching.len()))
                    .map(|voice| (*voice).clone())
            }
            _ => None,
        });
        let Some(voice) = selected else {
            self.dialog.pop();
            return;
        };
        let mut next = self.setup.clone();
        voice.apply(&mut next.tts);
        if !next.save() {
            self.toast_state.show(crate::ui::toast::ToastOptions {
                title: Some("Speaker not saved".into()),
                message: "Could not write settings. Try again.".into(),
                variant: crate::ui::toast::ToastVariant::Error,
                duration_ms: 6000,
            });
            return;
        }
        self.setup = next;
        self.dialog.pop();
        morpheus::daemon::tts::TtsClient::settings_changed();
        // The language comes from a catalog entry, but a build without the
        // external frontend cannot honor it. Say so instead of letting the
        // first synthesis fail to the lexicon without an explanation.
        let (message, variant) = if voice.needs_phonemize && !cfg!(feature = "speak-phonemize") {
            (
                format!(
                    "{} · {} · {} - this build has no external phonemizer; rebuild with \
                     `--features speak-phonemize` to hear it in this language",
                    voice.name, voice.language_label, voice.model
                ),
                crate::ui::toast::ToastVariant::Warning,
            )
        } else {
            (
                format!(
                    "{} · {} · {}",
                    voice.name, voice.language_label, voice.model
                ),
                crate::ui::toast::ToastVariant::Info,
            )
        };
        self.toast_state.show(crate::ui::toast::ToastOptions {
            title: Some("Voice".into()),
            message,
            variant,
            duration_ms: 4000,
        });
    }
}
