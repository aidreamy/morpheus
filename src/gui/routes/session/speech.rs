use std::{collections::HashMap, path::PathBuf, sync::Arc};

use gpui::{App, ClickEvent, Context, Div, Stateful, Window, prelude::*, px};
use morpheus::{
    assembly::agent_runtime,
    daemon::tts::TtsClient,
    types::{MessageRole, Part},
};

use super::Chat;
use crate::{
    component::toast::{Toast, ToastVariant},
    theme::Theme,
    ui::button,
};

#[derive(Default)]
pub(super) struct Speech {
    pub(super) audio: HashMap<String, Audio>,
    output: Option<Arc<tempfile::TempDir>>,
}

pub(super) enum Audio {
    Pending(String),
    Generating,
    Ready(PathBuf),
    Failed { text: String, error: String },
}

impl Chat {
    pub(super) fn prepare_audio(&mut self, answer: &str, cx: &mut Context<Self>) {
        let Some(message) = self.session.messages.last().filter(|message| {
            message.role == MessageRole::Assistant
                && message.parts.iter().any(|part| matches!(part, Part::Text(part) if !part.synthetic && !part.text.trim().is_empty()))
        }) else {
            return;
        };
        let id = message.id.clone();
        if answer.trim().is_empty() || self.speech.audio.contains_key(&id) {
            return;
        }
        self.speech
            .audio
            .insert(id.clone(), Audio::Pending(answer.into()));
        if self.config.voice_auto_generate {
            self.use_audio(&id, cx);
        }
    }

    pub(super) fn use_audio(&mut self, id: &str, cx: &mut Context<Self>) {
        match self.speech.audio.get(id) {
            Some(Audio::Pending(text) | Audio::Failed { text, .. }) => {
                let text = text.clone();
                if self.speech.output.is_none() {
                    match tempfile::Builder::new().prefix("morpheus-audio-").tempdir() {
                        Ok(dir) => self.speech.output = Some(Arc::new(dir)),
                        Err(error) => {
                            self.speech.audio.insert(
                                id.into(),
                                Audio::Failed {
                                    text,
                                    error: error.to_string(),
                                },
                            );
                            cx.notify();
                            return;
                        }
                    }
                }
                let output = self
                    .speech
                    .output
                    .as_ref()
                    .expect("audio directory exists")
                    .clone();
                self.speech.audio.insert(id.into(), Audio::Generating);
                let message = id.to_owned();
                let worker = agent_runtime().spawn_blocking({
                    let text = text.clone();
                    let message = message.clone();
                    move || {
                        let wav = output.path().join(format!("{message}.wav"));
                        TtsClient::new().synthesize(&text, &wav, None, None, 1, 1)?;
                        Ok(wav)
                    }
                });
                cx.spawn(async move |chat, cx| {
                    let result = worker
                        .await
                        .map_err(|error| error.to_string())
                        .and_then(|result| result);
                    let _ = chat.update(cx, |chat, cx| {
                        let audio = match result {
                            Ok(wav) => Audio::Ready(wav),
                            Err(error) => Audio::Failed { text, error },
                        };
                        chat.speech.audio.insert(message, audio);
                        cx.notify();
                    });
                })
                .detach();
                cx.notify();
            }
            Some(Audio::Ready(wav)) => {
                if let Err(error) = open::that_detached(wav) {
                    self.toast(
                        Toast::new(
                            format!("Could not open the audio file ({error})."),
                            ToastVariant::Error,
                        ),
                        cx,
                    );
                }
            }
            _ => {}
        }
    }
}

pub(super) fn control(
    theme: &Theme,
    audio: &Audio,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    let container = gpui::div()
        .id("answer-audio")
        .mt(px(8.))
        .flex()
        .items_center()
        .gap(px(8.));
    match audio {
        Audio::Generating => container
            .text_size(px(12.))
            .text_color(theme.muted)
            .child("Generating audio…"),
        Audio::Pending(_) => {
            container.child(button(theme, "speak", "Generate audio").on_click(on_click))
        }
        Audio::Ready(_) => container.child(button(theme, "play", "Open audio").on_click(on_click)),
        Audio::Failed { error, .. } => container
            .flex_wrap()
            .child(button(theme, "retry", "Retry audio").on_click(on_click))
            .child(
                gpui::div()
                    .text_size(px(12.))
                    .text_color(theme.error)
                    .child(error.clone()),
            ),
    }
}
