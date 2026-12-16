use std::sync::Arc;

use gpui::{App, Image, ObjectFit, Window, img, prelude::*};

#[derive(IntoElement)]
pub(crate) struct ImagePreview(pub(crate) Arc<Image>);

impl RenderOnce for ImagePreview {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        // GPUI shares one decoded asset for identical images. Release it when
        // the last preview leaves the rendered tree, including inactive tabs.
        window.use_keyed_state(("image-preview", self.0.id()), cx, |_, cx| {
            self.0.claim_asset(cx);
            cx.on_release(|image: &mut Arc<Image>, cx| image.clone().release_asset(cx))
                .detach();
            self.0.clone()
        });
        img(self.0).object_fit(ObjectFit::Contain).w_full().h_full()
    }
}
