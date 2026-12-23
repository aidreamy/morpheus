use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};

use gpui::{App, Context, Div, Stateful, Task, div, prelude::*, px};
use morpheus::{
    assembly::agent_runtime,
    daemon::tts::TtsClient,
    harness::{ContextManagerState, context::ContextItem},
    speak::Playback,
    types::{Message, MessageRole, Part},
};

use super::Chat;
use crate::{
    component::toast::{Toast, ToastVariant},
    theme::Theme,
    ui::button,
};

#[derive(Default)]
pub(super) struct Speech {
    tracks: HashMap<String, Track>,
    generation: usize,
    play_when_ready: Option<String>,
    active: Option<(String, Playback)>,
    playback_task: Option<Task<()>>,
}

struct Track {
    text: String,
    closure: Option<u64>,
    audio: Audio,
}

enum Audio {
    Pending,
    Generating,
    Ready(PathBuf),
    Failed(String),
}

impl Track {
    fn new(text: String, closure: Option<u64>, path: Option<String>) -> Self {
        let audio = path
            .map(PathBuf::from)
            .filter(|path| path.is_file())
            .map_or(Audio::Pending, Audio::Ready);
        Self {
            text,
            closure,
            audio,
        }
    }
}

fn answer(message: &Message) -> Option<&str> {
    if message.role != MessageRole::Assistant || message.id.starts_with("msg-err-") {
        return None;
    }
    message.parts.iter().rev().find_map(|part| match part {
        Part::Text(part) if !part.synthetic && !part.text.trim().is_empty() => {
            Some(part.text.as_str())
        }
        _ => None,
    })
}

impl Speech {
    /// A turn may have started before its predecessor's synthesis finished.
    /// Carry completed links into the next snapshot if the closure survived.
    pub(super) fn with_audio_links(&self, mut state: ContextManagerState) -> ContextManagerState {
        let links: HashMap<_, _> = self
            .tracks
            .values()
            .filter_map(|track| match (track.closure, &track.audio) {
                (Some(id), Audio::Ready(path)) => Some((id, (track.text.as_str(), path))),
                _ => None,
            })
            .collect();
        for item in &mut state.items {
            if let ContextItem::Closure {
                id, content, audio, ..
            } = item
                && let Some((text, path)) = links.get(id)
                && content.trim() == text.trim()
            {
                *audio = Some(path.to_string_lossy().into_owned());
            }
        }
        state
    }
}

impl Chat {
    pub(super) fn restore_audio(&mut self) {
        self.speech = Speech {
            generation: self.speech.generation + 1,
            ..Speech::default()
        };
        let mut closures = HashMap::<_, Vec<_>>::new();
        if let Some(context) = &self.context {
            for item in &context.items {
                if let ContextItem::Closure {
                    id, content, audio, ..
                } = item
                {
                    closures
                        .entry(content.trim())
                        .or_default()
                        .push((*id, audio));
                }
            }
        }
        let bound_ids: HashSet<_> = self.session.ctx_ids.values().flatten().copied().collect();
        for (index, (message, text)) in self
            .session
            .messages
            .iter()
            .rev()
            .filter_map(|message| answer(message).map(|text| (message, text)))
            .enumerate()
        {
            let closure = closures.get_mut(text.trim()).and_then(|matches| {
                let bound = self
                    .session
                    .ctx_ids
                    .get(&message.id)
                    .and_then(|ids| matches.iter().rposition(|(id, _)| ids.contains(id)));
                let index = bound
                    .or_else(|| matches.iter().rposition(|(id, _)| !bound_ids.contains(id)))?;
                Some(matches.remove(index))
            });
            let track = match closure {
                Some((id, path)) => Track::new(text.to_owned(), Some(id), path.clone()),
                None if index == 0 => Track::new(text.to_owned(), None, None),
                None => continue,
            };
            self.speech.tracks.insert(message.id.clone(), track);
        }
    }

    pub(super) fn prepare_audio(
        &mut self,
        first_message: usize,
        context: Option<&ContextManagerState>,
        cx: &mut Context<Self>,
    ) {
        let Some((index, message, text)) = self
            .session
            .messages
            .iter()
            .enumerate()
            .skip(first_message)
            .rev()
            .find_map(|(index, message)| answer(message).map(|text| (index, message, text)))
        else {
            return;
        };
        let id = message.id.clone();
        if self.speech.tracks.contains_key(&id) {
            return;
        }
        let (closure, path) = context
            .and_then(ContextManagerState::last_closure_audio)
            .filter(|(closure, content, _)| {
                content.trim() == text.trim()
                    && self
                        .session
                        .ctx_ids
                        .get(&id)
                        .is_none_or(|ids| ids.contains(closure))
            })
            .map_or((None, None), |(id, _, path)| (Some(id), path));
        self.speech
            .tracks
            .insert(id.clone(), Track::new(text.to_owned(), closure, path));
        self.transcript.get_mut().invalidate(index);
        if self.config.voice_auto_generate {
            self.generate_audio(&id, cx);
        }
    }

    fn generate_audio(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(store) = self.session_store.clone() else {
            return;
        };
        let Some(track) = self.speech.tracks.get_mut(id) else {
            return;
        };
        if !matches!(track.audio, Audio::Pending | Audio::Failed(_)) {
            return;
        }
        let directory = store.audio_dir(&self.session.id);
        // A revert can reuse a closure ID for a different answer. Keep
        // both WAVs available to the history branches that refer to them.
        let content_hash = xxhash_rust::xxh64::xxh64(track.text.trim().as_bytes(), 0);
        let file = track.closure.map_or_else(
            || format!("answer-{content_hash:016x}.wav"),
            |closure| format!("closure-{closure}-{content_hash:016x}.wav"),
        );
        let text = track.text.clone();
        let id = id.to_owned();
        let generation = self.speech.generation;
        track.audio = Audio::Generating;
        self.invalidate_transcript_message(&id);
        let worker = agent_runtime().spawn_blocking(move || {
            let _lease = store;
            std::fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
            let result =
                TtsClient::new().synthesize(&text, &directory.join(file), None, None, 1, 1)?;
            Ok(PathBuf::from(result.wav))
        });
        cx.spawn(async move |chat, cx| {
            let result = worker
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result);
            let _ = chat.update(cx, |chat, cx| {
                if chat.speech.generation != generation {
                    return;
                }
                chat.invalidate_transcript_message(&id);
                let Some(track) = chat.speech.tracks.get_mut(&id) else {
                    return;
                };
                let play = chat.speech.play_when_ready.as_deref() == Some(&id);
                if play {
                    chat.speech.play_when_ready = None;
                }
                match result {
                    Ok(path) => {
                        track.audio = Audio::Ready(path.clone());
                        if track.closure.is_some()
                            && let Some(state) = chat.context.clone()
                        {
                            chat.persist(Some((*state).clone()));
                        }
                        if play {
                            chat.play_clip(id, path, cx);
                        }
                    }
                    Err(error) => track.audio = Audio::Failed(error),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn speak_latest(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self
            .session
            .messages
            .iter()
            .rev()
            .find(|message| self.speech.tracks.contains_key(&message.id))
            .map(|message| message.id.clone())
        {
            self.speak_answer(&id, cx);
        }
    }

    fn speak_answer(&mut self, id: &str, cx: &mut Context<Self>) {
        self.stop_speech();
        if let Some(track) = self.speech.tracks.get_mut(id) {
            if let Audio::Ready(path) = &track.audio {
                if path.is_file() {
                    let path = path.clone();
                    self.play_clip(id.to_owned(), path, cx);
                    return;
                }
                track.audio = Audio::Pending;
            }
            self.speech.play_when_ready = Some(id.to_owned());
            self.generate_audio(id, cx);
            cx.notify();
        }
    }

    fn play_clip(&mut self, id: String, path: PathBuf, cx: &mut Context<Self>) {
        self.stop_speech();
        let worker = agent_runtime().spawn_blocking(move || Playback::start(&path));
        self.speech.playback_task = Some(cx.spawn(async move |chat, cx| {
            let result = worker
                .await
                .map_err(|error| error.to_string())
                .and_then(|result| result.map_err(|error| error.to_string()));
            let playing = chat.update(cx, |chat, cx| {
                match result {
                    Ok(playback) => {
                        chat.invalidate_transcript_message(&id);
                        chat.speech.active = Some((id, playback));
                    }
                    Err(error) => {
                        chat.toast(Toast::new(error, ToastVariant::Warning).title("Voice"), cx)
                    }
                }
                cx.notify();
                chat.speech.active.is_some()
            });
            if !matches!(playing, Ok(true)) {
                return;
            }
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
                let playing = chat.update(cx, |chat, cx| {
                    if chat
                        .speech
                        .active
                        .as_mut()
                        .is_some_and(|(_, playback)| playback.is_finished())
                    {
                        if let Some((id, _)) = chat.speech.active.take() {
                            chat.invalidate_transcript_message(&id);
                        }
                        cx.notify();
                    }
                    chat.speech.active.is_some()
                });
                if !matches!(playing, Ok(true)) {
                    break;
                }
            }
        }));
        cx.notify();
    }

    pub(crate) fn leave_speech(&mut self, cx: &mut Context<Self>) {
        self.stop_speech();
        for pane in &self.agents.panes {
            if let super::agents_split::AgentPane::Morpheus(pane) = pane {
                pane.update(cx, |pane, cx| {
                    pane.stop_speech();
                    cx.notify();
                });
            }
        }
        cx.notify();
    }

    fn stop_speech(&mut self) {
        self.speech.play_when_ready = None;
        self.speech.playback_task = None;
        if let Some((id, _)) = self.speech.active.take() {
            self.invalidate_transcript_message(&id);
        }
    }
}

pub(super) fn control(
    theme: &Theme,
    speech: &Speech,
    id: &str,
    chat: &gpui::WeakEntity<Chat>,
) -> Option<Stateful<Div>> {
    let track = speech.tracks.get(id)?;
    let container = div()
        .id("answer-audio")
        .flex()
        .items_center()
        .flex_wrap()
        .gap(px(8.));
    let click = {
        let chat = chat.clone();
        let id = id.to_owned();
        move |_: &gpui::ClickEvent, _: &mut gpui::Window, cx: &mut App| {
            let _ = chat.update(cx, |chat, cx| chat.speak_answer(&id, cx));
        }
    };
    if let Some((_, playback)) = speech.active.as_ref().filter(|(active, _)| active == id) {
        let pause = if playback.is_paused() {
            "Resume"
        } else {
            "Pause"
        };
        let chat = chat.clone();
        let id = id.to_owned();
        return Some(
            container
                .child(
                    button(theme, "pause-audio", pause).on_click(move |_, _, cx| {
                        let _ = chat.update(cx, |chat, cx| {
                            if let Some((_, playback)) = &mut chat.speech.active {
                                if playback.is_paused() {
                                    playback.resume();
                                } else {
                                    playback.pause();
                                }
                                chat.invalidate_transcript_message(&id);
                                cx.notify();
                            }
                        });
                    }),
                )
                .child(button(theme, "restart-audio", "Restart").on_click(click)),
        );
    }
    Some(match &track.audio {
        Audio::Generating => container
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.muted)
                    .child("Generating audio…"),
            )
            .when(speech.play_when_ready.as_deref() != Some(id), |row| {
                row.child(button(theme, "play-generated-audio", "Play when ready").on_click(click))
            }),
        Audio::Pending => container.child(button(theme, "speak", "Speak").on_click(click)),
        Audio::Ready(_) => container.child(button(theme, "play", "Play audio").on_click(click)),
        Audio::Failed(error) => container
            .child(button(theme, "retry", "Retry audio").on_click(click))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.error)
                    .child(error.clone()),
            ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_survives_a_new_snapshot_only_for_the_same_closure() {
        let mut speech = Speech::default();
        let wav = "closure-1.wav";
        speech.tracks.insert(
            "answer".into(),
            Track {
                text: "Original answer".into(),
                closure: Some(1),
                audio: Audio::Ready(PathBuf::from(wav)),
            },
        );
        let snapshot = |content: &str| {
            let mut state = ContextManagerState::default();
            state.items.push_back(ContextItem::Closure {
                id: 1,
                content: content.into(),
                reasoning: None,
                audio: None,
            });
            state
        };

        let expected = speech.with_audio_links(snapshot("Original answer"));
        assert_eq!(
            expected.last_closure_audio().unwrap().2.as_deref(),
            Some(wav)
        );
        let changed = speech.with_audio_links(snapshot("An answer after reverting"));
        assert_eq!(changed.last_closure_audio().unwrap().2, None);
    }
}
