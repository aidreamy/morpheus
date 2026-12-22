//! The desktop download router: local speech models, grouped by direction.
//!
//! The terminal router is the reference for the categories, row copy and
//! install semantics. The desktop uses a route instead of a dialog so a
//! download keeps its progress and install state visible while it runs.
#![cfg_attr(
    not(any(feature = "speak", feature = "listen")),
    allow(
        dead_code,
        unreachable_code,
        unused_assignments,
        unused_mut,
        unused_variables
    )
)]

use std::sync::mpsc::{self, TryRecvError};
use std::time::Duration;

use gpui::{Context, EventEmitter, FocusHandle, ScrollHandle, Window, div, prelude::*, px};
use morpheus::assembly::agent_runtime;

use super::{Saved, activate, button, content, handle_tab, message, row, section, titled_section};
use crate::component::spinner::spinner;
use crate::theme;

#[derive(Clone, PartialEq, Eq)]
enum DownloadKind {
    #[cfg(feature = "speak")]
    TextToSpeech(&'static morpheus::speak::install::Bundle),
    #[cfg(feature = "listen")]
    SpeechToText(&'static morpheus::listen::install::Bundle),
    #[cfg(feature = "listen")]
    SpeechVad,
}

enum DownloadEvent {
    Progress { done: u64, total: u64 },
    Finished(Result<(), String>),
}

struct DownloadModel {
    label: String,
    detail: String,
    installed: bool,
    kind: DownloadKind,
}

struct DownloadCategory {
    title: &'static str,
    description: &'static str,
    models: Vec<DownloadModel>,
}

struct DownloadJob {
    kind: DownloadKind,
    label: String,
    progress: Option<(u64, u64)>,
}

pub(crate) struct Download {
    focus: FocusHandle,
    scroll: ScrollHandle,
    categories: Vec<DownloadCategory>,
    job: Option<DownloadJob>,
    feedback: Option<String>,
}

impl EventEmitter<Saved> for Download {}

impl Download {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            categories: build_categories(),
            job: None,
            feedback: None,
        }
    }

    pub(crate) fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }

    fn refresh(&mut self) {
        self.categories = build_categories();
    }

    fn start(&mut self, kind: DownloadKind, label: String, cx: &mut Context<Self>) {
        if self.job.is_some() {
            self.feedback = Some("A model download is already running.".into());
            cx.notify();
            return;
        }
        let (tx, rx) = mpsc::channel();
        let worker_kind = kind.clone();
        // The worker only talks through the channel; dropping the handle
        // detaches the task, and the channel closing is reported as a failed
        // download below.
        let _ = agent_runtime().spawn_blocking(move || {
            let result = install_model(worker_kind, tx.clone());
            let _ = tx.send(DownloadEvent::Finished(result));
        });
        self.job = Some(DownloadJob {
            kind,
            label,
            progress: None,
        });
        self.feedback = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            loop {
                let mut finished = None;
                loop {
                    match rx.try_recv() {
                        Ok(DownloadEvent::Progress { done, total }) => {
                            let alive = this
                                .update(cx, |this, cx| {
                                    if let Some(job) = &mut this.job {
                                        job.progress = Some((done, total));
                                    }
                                    cx.notify();
                                })
                                .is_ok();
                            if !alive {
                                return;
                            }
                        }
                        Ok(DownloadEvent::Finished(result)) => {
                            finished = Some(result);
                            break;
                        }
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            finished = Some(Err("the download stopped unexpectedly".into()));
                            break;
                        }
                    }
                }
                if let Some(result) = finished {
                    let _ = this.update(cx, |this, cx| {
                        if let Some(job) = this.job.take() {
                            this.feedback = Some(match result {
                                Ok(()) => format!("{} installed.", job.label),
                                Err(reason) => format!("{}: {reason}", job.label),
                            });
                        }
                        this.refresh();
                        cx.notify();
                    });
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(100)).await;
            }
        })
        .detach();
    }
}

fn build_categories() -> Vec<DownloadCategory> {
    let categories: [Option<DownloadCategory>; _] = [
        #[cfg(feature = "speak")]
        Some(DownloadCategory {
            title: "Text-to-speech",
            description: "Kokoro bundles with model weights and speaker data",
            models: morpheus::speak::install::BUNDLES
                .iter()
                .map(|bundle| DownloadModel {
                    label: bundle.label.into(),
                    detail: format!("{} voices, {}", bundle.voices, bundle.languages),
                    installed: bundle.is_installed_anywhere(),
                    kind: DownloadKind::TextToSpeech(bundle),
                })
                .collect(),
        }),
        #[cfg(feature = "listen")]
        Some(DownloadCategory {
            title: "Speech-to-text",
            description: "Whisper models for local dictation and voice input",
            models: morpheus::listen::install::BUNDLES
                .iter()
                .map(|bundle| DownloadModel {
                    label: bundle.label.into(),
                    detail: bundle.detail.into(),
                    installed: bundle.is_installed_anywhere(),
                    kind: DownloadKind::SpeechToText(bundle),
                })
                .chain(std::iter::once(DownloadModel {
                    label: morpheus::listen::install::VAD_LABEL.into(),
                    detail: morpheus::listen::install::VAD_DETAIL.into(),
                    installed: morpheus::listen::install::is_vad_installed_anywhere(),
                    kind: DownloadKind::SpeechVad,
                }))
                .collect(),
        }),
    ];
    categories.into_iter().flatten().collect()
}

fn install_model(kind: DownloadKind, events: mpsc::Sender<DownloadEvent>) -> Result<(), String> {
    let progress = move |done, total| {
        let _ = events.send(DownloadEvent::Progress { done, total });
    };
    match kind {
        #[cfg(feature = "speak")]
        DownloadKind::TextToSpeech(bundle) => {
            morpheus::speak::install::download(bundle, &morpheus::speak::models_dir(), progress)?;
            let _ = morpheus::daemon::tts::TtsClient::new().shutdown();
            Ok(())
        }
        #[cfg(feature = "listen")]
        DownloadKind::SpeechToText(bundle) => {
            morpheus::listen::install::download(
                bundle,
                &morpheus::listen::models_dir(),
                progress,
            )?;
            let _ = morpheus::daemon::stt::SttClient::new().shutdown();
            Ok(())
        }
        #[cfg(feature = "listen")]
        DownloadKind::SpeechVad => {
            morpheus::listen::install::download_vad(
                &morpheus::listen::install::vad_models_dir(),
                progress,
            )?;
            let _ = morpheus::daemon::stt::SttClient::new().shutdown();
            Ok(())
        }
    }
}

fn download_status(progress: Option<(u64, u64)>) -> String {
    match progress {
        Some((done, total)) if total > 0 => {
            let percent = u128::from(done.min(total)) * 100 / u128::from(total);
            format!("downloading {percent}%")
        }
        Some((done, _)) => format!("downloading {} MiB", done / (1024 * 1024)),
        None => "downloading".into(),
    }
}

impl Render for Download {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let mut body = section();
        if let Some(feedback) = &self.feedback {
            body = body.child(message(&theme, feedback.clone()));
        }
        if self.categories.is_empty() {
            body = body.child(message(
                &theme,
                "This build has no local models to download.",
            ));
        }
        for category in &self.categories {
            let mut group = div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(category.title),
                )
                .child(message(&theme, category.description));
            for model in &category.models {
                let label = model.label.clone();
                let detail = model.detail.clone();
                let kind = model.kind.clone();
                let installed = model.installed;
                let status = self
                    .job
                    .as_ref()
                    .filter(|job| job.kind == model.kind)
                    .map(|job| download_status(job.progress));
                let mut row = row(&theme, format!("{label} · {detail}"));
                if let Some(status) = status {
                    row = row.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(spinner(theme.action, 14.))
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(theme.muted)
                                    .child(status),
                            ),
                    );
                } else if installed {
                    row = row.child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.success)
                            .child("Installed"),
                    );
                } else {
                    let button_label = label.clone();
                    row = row.child(activate(
                        cx,
                        button(&theme, format!("download-{label}"), "Download"),
                        move |this, cx| this.start(kind.clone(), button_label.clone(), cx),
                    ));
                }
                group = group.child(row);
            }
            body = body.child(group);
        }

        content()
            .track_focus(&self.focus)
            .track_scroll(&self.scroll)
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                handle_tab(event, window, cx);
            }))
            .child(titled_section("Download", body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_handles_unknown_totals_and_large_downloads() {
        assert_eq!(download_status(None), "downloading");
        assert_eq!(
            download_status(Some((2 * 1024 * 1024, 0))),
            "downloading 2 MiB"
        );
        assert_eq!(
            download_status(Some((u64::MAX, u64::MAX))),
            "downloading 100%"
        );
        assert_eq!(download_status(Some((200, 100))), "downloading 100%");
    }
}
