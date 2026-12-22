use gpui::{Bounds, CursorStyle, Pixels, Point, Size, point, px, size};

const INITIAL_FIT: f32 = 0.72;
const MIN_RESIZED_FRACTION: f32 = 0.05;
const EDGE_HIT_SLOP: Pixels = px(6.);
const PREVIEW_PADDING: Pixels = EDGE_HIT_SLOP;

pub(super) fn preview_frame(bounds: Bounds<Pixels>, viewport: Size<Pixels>) -> Bounds<Pixels> {
    let available = size(
        (bounds.size.width - PREVIEW_PADDING * 2.).max(px(0.)),
        (bounds.size.height - PREVIEW_PADDING * 2.).max(px(0.)),
    );
    let fitted = if viewport.width > px(0.) && viewport.height > px(0.) {
        let scale = (available.width / viewport.width).min(available.height / viewport.height);
        size(viewport.width * scale, viewport.height * scale)
    } else {
        available
    };
    Bounds::centered_at(bounds.center(), fitted)
}

pub(super) fn artwork_bounds(
    frame: Bounds<Pixels>,
    original: Size<Pixels>,
    position: [f32; 2],
    dimensions: Option<[f32; 2]>,
) -> Bounds<Pixels> {
    let artwork = match dimensions {
        Some([width, height]) => size(frame.size.width * width, frame.size.height * height),
        None => {
            let fit = (frame.size.width / original.width).min(frame.size.height / original.height);
            size(
                original.width * fit * INITIAL_FIT,
                original.height * fit * INITIAL_FIT,
            )
        }
    };
    Bounds::new(
        frame.origin
            + point(
                (frame.size.width - artwork.width) * position[0],
                (frame.size.height - artwork.height) * position[1],
            ),
        artwork,
    )
}

pub(super) fn alignment(
    frame: Bounds<Pixels>,
    artwork: Bounds<Pixels>,
    previous: [f32; 2],
) -> [f32; 2] {
    let local = artwork.origin - frame.origin;
    let axis = |start: Pixels, free: Pixels, previous| {
        if free > px(f32::EPSILON) {
            (start / free).clamp(0., 1.)
        } else {
            previous
        }
    };
    [
        axis(local.x, frame.size.width - artwork.size.width, previous[0]),
        axis(
            local.y,
            frame.size.height - artwork.size.height,
            previous[1],
        ),
    ]
}

#[derive(Clone, Copy)]
pub(super) struct Preview {
    pub frame: Bounds<Pixels>,
    pub artwork: Bounds<Pixels>,
}

#[derive(Clone, Copy)]
enum Edge {
    Start,
    End,
}

#[derive(Clone, Copy)]
pub(super) struct ResizeEdges {
    horizontal: Option<Edge>,
    vertical: Option<Edge>,
}

impl ResizeEdges {
    pub(super) fn at(bounds: Bounds<Pixels>, pointer: Point<Pixels>) -> Option<Self> {
        let end = bounds.bottom_right();
        let tolerance = EDGE_HIT_SLOP;
        let nearest = |value: Pixels, start, end| {
            let start = (value - start).abs();
            let end = (value - end).abs();
            if start.min(end) > tolerance {
                None
            } else if start <= end {
                Some(Edge::Start)
            } else {
                Some(Edge::End)
            }
        };
        let horizontal = (pointer.y >= bounds.origin.y - tolerance
            && pointer.y <= end.y + tolerance)
            .then(|| nearest(pointer.x, bounds.origin.x, end.x))
            .flatten();
        let vertical = (pointer.x >= bounds.origin.x - tolerance && pointer.x <= end.x + tolerance)
            .then(|| nearest(pointer.y, bounds.origin.y, end.y))
            .flatten();
        (horizontal.is_some() || vertical.is_some()).then_some(Self {
            horizontal,
            vertical,
        })
    }

    pub(super) fn cursor(self) -> CursorStyle {
        match (self.horizontal, self.vertical) {
            (Some(Edge::Start), Some(Edge::Start)) | (Some(Edge::End), Some(Edge::End)) => {
                CursorStyle::ResizeUpLeftDownRight
            }
            (Some(_), Some(_)) => CursorStyle::ResizeUpRightDownLeft,
            (Some(_), None) => CursorStyle::ResizeLeftRight,
            _ => CursorStyle::ResizeUpDown,
        }
    }

    fn resize(self, preview: Preview, delta: Point<Pixels>) -> Bounds<Pixels> {
        let axis = |edge, start: Pixels, end: Pixels, delta, low, high: Pixels| {
            // A very thin image can keep its original size when the gesture starts.
            let minimum = ((high - low) * MIN_RESIZED_FRACTION).min(end - start);
            match edge {
                Some(Edge::Start) => ((start + delta).clamp(low, end - minimum), end),
                Some(Edge::End) => (start, (end + delta).clamp(start + minimum, high)),
                None => (start, end),
            }
        };
        let start = preview.artwork.origin;
        let end = preview.artwork.bottom_right();
        let low = preview.frame.origin;
        let high = preview.frame.bottom_right();
        let (left, right) = axis(self.horizontal, start.x, end.x, delta.x, low.x, high.x);
        let (top, bottom) = axis(self.vertical, start.y, end.y, delta.y, low.y, high.y);
        Bounds::from_corners(point(left, top), point(right, bottom))
    }
}

pub(super) struct Drag {
    pub preview: Preview,
    pub pointer: Point<Pixels>,
    pub edges: Option<ResizeEdges>,
}

impl Drag {
    pub(super) fn bounds_at(&self, pointer: Point<Pixels>) -> Bounds<Pixels> {
        let delta = pointer - self.pointer;
        if let Some(edges) = self.edges {
            return edges.resize(self.preview, delta);
        }
        let start = self.preview.artwork.origin + delta;
        let frame = self.preview.frame;
        let artwork = self.preview.artwork;
        let limit = frame.bottom_right() - point(artwork.size.width, artwork.size.height);
        Bounds::new(
            point(
                start.x.clamp(frame.origin.x, limit.x.max(frame.origin.x)),
                start.y.clamp(frame.origin.y, limit.y.max(frame.origin.y)),
            ),
            artwork.size,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_uses_the_chat_aspect_and_full_size_wallpaper_fills_its_frame() {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(320.), px(148.)));
        for viewport in [size(px(1200.), px(600.)), size(px(500.), px(1000.))] {
            let frame = preview_frame(bounds, viewport);
            let aspect_error =
                frame.size.width / frame.size.height - viewport.width / viewport.height;
            assert!(aspect_error.abs() < 0.001);
            assert_eq!(frame.center(), bounds.center());
            assert_eq!(
                artwork_bounds(frame, size(px(640.), px(480.)), [0.5, 0.5], Some([1., 1.])),
                frame,
            );
        }
    }

    #[test]
    fn dragging_an_edge_keeps_the_opposite_edge_fixed() {
        let frame = Bounds::new(point(px(8.), px(8.)), size(px(200.), px(120.)));
        let artwork = Bounds::new(point(px(48.), px(28.)), size(px(100.), px(60.)));
        let pointer = point(px(48.), px(58.));
        let drag = Drag {
            preview: Preview { frame, artwork },
            pointer,
            edges: ResizeEdges::at(artwork, pointer),
        };
        assert!(drag.edges.is_some());

        let resized = drag.bounds_at(point(px(-80.), px(64.)));
        assert_eq!(resized.origin, point(px(8.), px(28.)));
        assert_eq!(resized.bottom_right(), artwork.bottom_right());

        let position = alignment(frame, resized, [0.5, 0.5]);
        let dimensions = Some([
            resized.size.width / frame.size.width,
            resized.size.height / frame.size.height,
        ]);
        assert_eq!(
            artwork_bounds(frame, artwork.size, position, dimensions),
            resized
        );
    }

    #[test]
    fn dragging_a_corner_can_stretch_both_axes() {
        let frame = Bounds::new(point(px(0.), px(0.)), size(px(100.), px(100.)));
        let artwork = Bounds::new(point(px(25.), px(25.)), size(px(50.), px(50.)));
        let pointer = artwork.bottom_right();
        let drag = Drag {
            preview: Preview { frame, artwork },
            pointer,
            edges: ResizeEdges::at(artwork, pointer),
        };
        assert_eq!(
            drag.bounds_at(point(px(90.), px(60.))),
            Bounds::new(artwork.origin, size(px(65.), px(35.)))
        );
    }
}
