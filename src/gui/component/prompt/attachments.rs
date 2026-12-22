//! Image attachments for the chat prompt.
//!
//! Two paste routes produce an attachment:
//!
//! - an image location (local path, `file://` URL or http(s) URL) pasted as
//!   text is loaded and attached instead of being inserted, matching the TUI;
//! - pixels copied straight to the clipboard (a screenshot tool, browser or
//!   file manager) are read from the GPUI clipboard and attached as PNG.
//!
//! Both end up as [`Attachment`]s rendered as thumbnails above the editor and
//! consumed on submit as base64 PNG blocks for the agent turn - the main
//! agent's own turn or, when a delegated pane owns the prompt, that pane's
//! ACP/native turn.

use std::{ops::Range, sync::Arc};

use gpui::{
    ClipboardEntry, Context, Div, Image, ImageFormat, MouseButton, Pixels, div, prelude::*, px,
};

use super::Prompt;
use crate::theme;

const THUMBNAIL: Pixels = px(64.);
/// Matches the TUI clipboard cap: a hostile or accidental giant clipboard must
/// not blow up the UI thread or the outgoing request.
const MAX_PNG_BYTES: usize = 10 * 1024 * 1024;

pub(super) struct Attachment {
    /// PNG bytes sent to the model (the clipboard format is normalized once,
    /// on attach, so submit stays cheap).
    pub(super) png: Vec<u8>,
    /// GPUI image backing the thumbnail.
    pub(super) preview: Arc<Image>,
}

impl Prompt {
    /// A pasted text that is an image location becomes an attachment instead
    /// of draft text. Everything else takes the normal paste path.
    pub(super) fn paste_text(&mut self, range: Range<usize>, text: &str, cx: &mut Context<Self>) {
        if let Some(args) = crate::ui::slash_menu::wallpaper_argument(&self.text)
            && self.model_draft.is_none()
        {
            if args.is_empty() && range.start == self.text.len() {
                // Keep a pasted image path in the command instead of attaching it to the draft.
                let text = text.trim();
                let separator = if self.text.ends_with(char::is_whitespace) {
                    ""
                } else {
                    " "
                };
                let is_path = image::ImageFormat::from_path(text)
                    .is_ok_and(|format| format.reading_enabled());
                let argument =
                    if is_path && text.contains(char::is_whitespace) && !text.contains('"') {
                        format!("{separator}\"{text}\"")
                    } else {
                        format!("{separator}{text}")
                    };
                self.replace(range, &argument);
            } else {
                self.replace(range, text);
            }
            return;
        }
        if self.accepts_images()
            && self.marked.is_none()
            && morpheus::util::image_attach::try_load_image(text)
                .is_some_and(|(bytes, _name)| self.attach_png(bytes, cx))
        {
            return;
        }
        self.replace(range, text);
    }

    /// Ctrl+V / Cmd+V: image pixels win over text (clipboards holding a copied
    /// screenshot usually carry no usable path), then text is pasted normally.
    pub(super) fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        if self.accepts_images()
            && let Some(image) = item.entries().iter().find_map(|entry| match entry {
                ClipboardEntry::Image(image) => Some(image),
                ClipboardEntry::String(_) | ClipboardEntry::ExternalPaths(_) => None,
            })
            && let Some(png) = clipboard_png(image)
        {
            self.attach_png(png, cx);
            return;
        }
        if let Some(text) = item.text() {
            self.paste_text(self.selection(), &text, cx);
        }
    }

    /// Store an already-encoded PNG as an attachment and repaint the thumbnails.
    fn attach_png(&mut self, png: Vec<u8>, cx: &mut Context<Self>) -> bool {
        if png.len() > MAX_PNG_BYTES {
            return false;
        }
        let preview = Arc::new(Image::from_bytes(ImageFormat::Png, png.clone()));
        self.images.push(Attachment { png, preview });
        self.layout = None;
        cx.notify();
        true
    }

    pub(super) fn remove_image(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.images.len() {
            self.images.remove(index);
            self.layout = None;
            cx.notify();
        }
    }

    /// Consume the attachments of the draft (on submit). The caller turns each
    /// PNG into an `ImageBlock` for the turn.
    pub(crate) fn take_images(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.images)
            .into_iter()
            .map(|attachment| attachment.png)
            .collect()
    }

    pub(crate) fn restore_submission(
        &mut self,
        text: String,
        images: Vec<Vec<u8>>,
        cx: &mut Context<Self>,
    ) {
        self.set_text(text, cx);
        for png in images {
            self.attach_png(png, cx);
        }
    }

    /// The prompt opted in and is not searching a model. A prompt addressed to
    /// a delegated pane accepts them too: the pane turns them into its own
    /// image content blocks.
    fn accepts_images(&self) -> bool {
        self.allow_images && self.model_draft.is_none()
    }

    pub(crate) fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

    /// One thumbnail per attached image, with a click target that removes it.
    pub(super) fn render_attachments(&self, cx: &mut Context<Self>) -> Option<Div> {
        if !self.accepts_images() || !self.has_images() {
            return None;
        }
        let theme = *theme::current(cx);
        Some(div().flex().flex_wrap().gap(px(8.)).mb(px(8.)).children(
            self.images.iter().enumerate().map(|(index, attachment)| {
                let remove = cx.listener(move |prompt, _, _, cx| {
                    cx.stop_propagation();
                    prompt.remove_image(index, cx);
                });
                div()
                    .id(("prompt-image", index))
                    .relative()
                    .w(THUMBNAIL)
                    .h(THUMBNAIL)
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .overflow_hidden()
                    .child(crate::component::image_preview::ImagePreview(
                        attachment.preview.clone(),
                    ))
                    .child(
                        div()
                            .id(("prompt-image-remove", index))
                            .absolute()
                            .top(px(2.))
                            .right(px(2.))
                            .w(px(18.))
                            .h(px(18.))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.prompt.fill)
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .cursor_pointer()
                            .child("×")
                            .on_mouse_down(MouseButton::Left, remove),
                    )
            }),
        ))
    }
}

/// Normalize a clipboard image to PNG bytes: screenshots are usually already
/// PNG, other formats go through the `image` crate once.
fn clipboard_png(image: &Image) -> Option<Vec<u8>> {
    if image.format == ImageFormat::Png {
        return image::load_from_memory(&image.bytes)
            .ok()
            .map(|_| image.bytes.clone());
    }
    let decoded = image::load_from_memory(&image.bytes).ok()?;
    let mut png = Vec::new();
    decoded
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}
