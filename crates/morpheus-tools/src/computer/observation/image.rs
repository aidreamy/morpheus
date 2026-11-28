use xa11y::{Element, Point, Rect, Screenshot, screenshot_region};

use super::Frame;

const PATCH_RADIUS: i32 = 16;
const CROP_RADIUS: i32 = 144;

pub(crate) struct Capture {
    frame: Frame,
    bounds: Rect,
    original: Screenshot,
    delivered: Option<Screenshot>,
}

pub(crate) struct PixelFailure {
    pub(crate) message: String,
    pub(crate) crop: Option<(Screenshot, Element)>,
}

impl From<String> for PixelFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            crop: None,
        }
    }
}

impl From<&str> for PixelFailure {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

impl Capture {
    pub(crate) fn new(
        frame: Frame,
        bounds: Option<Rect>,
        original: Screenshot,
        delivered: Option<Screenshot>,
    ) -> Option<Self> {
        if !original.mapping_available()
            || delivered
                .as_ref()
                .is_some_and(|image| !image.mapping_available())
        {
            return None;
        }
        let delivered = delivered.map(|mut mapping| {
            mapping.pixels = Vec::new();
            mapping
        });
        Some(Self {
            frame,
            bounds: bounds?,
            original,
            delivered,
        })
    }

    pub(super) fn scope(&self) -> &super::Scope {
        &self.frame.scope
    }

    pub(crate) fn bytes(&self) -> usize {
        self.original.pixels.len()
    }

    pub(crate) fn resolve(&self, target: &super::ObservedPoint) -> Result<Point, PixelFailure> {
        let delivered = self.delivered.as_ref().unwrap_or(&self.original);
        let point = delivered
            .image_to_desktop(Point::new(target.image_x, target.image_y))
            .map_err(|error| format!("invalid point in the observed image: {error}"))?;
        if !contains(self.bounds, point) {
            return Err(
                "the image point is outside the window or surface of the observation.".into(),
            );
        }
        let window = self.frame.live_window()?;
        self.frame.check_pointer_scope(&window)?;
        let bounds = window
            .bounds
            .ok_or("the observed window has no verified bounds.")?;
        let translated = Point::new(
            point
                .x
                .saturating_sub(self.bounds.x)
                .saturating_add(bounds.x),
            point
                .y
                .saturating_sub(self.bounds.y)
                .saturating_add(bounds.y),
        );
        let retry = |reason: &str| {
            let crop = region_around(clamp_to(translated, bounds), bounds, CROP_RADIUS)
                .and_then(|rect| screenshot_region(rect).ok())
                .map(|image| (image, window.clone()));
            PixelFailure {
                message: format!(
                    "{reason} No pointer input was sent. Inspect the fresh crop or take another screenshot."
                ),
                crop,
            }
        };
        if let Err(reason) = self.frame.check_context(&window, &[]) {
            return Err(retry(&reason));
        }
        if bounds.width != self.bounds.width || bounds.height != self.bounds.height {
            return Err(retry("The observed window was resized."));
        }
        let old_region = region_around(point, self.bounds, PATCH_RADIUS)
            .ok_or_else(|| retry("The original target region cannot be verified."))?;
        let Some(original) = patch(&self.original, old_region) else {
            return Err(retry(
                "The screenshot does not cover the full target region.",
            ));
        };
        let live_region = Rect {
            x: old_region
                .x
                .saturating_sub(self.bounds.x)
                .saturating_add(bounds.x),
            y: old_region
                .y
                .saturating_sub(self.bounds.y)
                .saturating_add(bounds.y),
            ..old_region
        };
        let current = screenshot_region(live_region)
            .ok()
            .and_then(|image| patch(&image, live_region));
        if !current.is_some_and(|image| same_patch(&original, &image)) {
            return Err(retry(
                "The pixels around the target changed or could not be verified.",
            ));
        }
        super::super::pointer_target::verify(
            &window,
            translated,
            super::super::pointer_target::PointSource::Image,
        )?;
        Ok(translated)
    }
}

fn patch(image: &Screenshot, region: Rect) -> Option<Screenshot> {
    let rects = image.desktop_rect_to_image(region).ok()?;
    let [rect] = rects.as_slice() else {
        return None;
    };
    let crop = image.crop(*rect).ok()?;
    // The backend can clip a region at the monitor or capture boundary.
    // Both corners must still be represented by this single patch.
    let end = Point::new(
        region
            .x
            .saturating_add(i32::try_from(region.width).ok()? - 1),
        region
            .y
            .saturating_add(i32::try_from(region.height).ok()? - 1),
    );
    crop.desktop_to_image(Point::new(region.x, region.y)).ok()?;
    crop.desktop_to_image(end).ok()?;
    Some(crop)
}

fn same_patch(original: &Screenshot, current: &Screenshot) -> bool {
    if original.width != current.width || original.height != current.height {
        return false;
    }
    let Some(first) = original.pixels.get(..3) else {
        return false;
    };
    // Native redraws can round blended colors one unit differently after
    // a move. Require the same spatial pattern and meaningful contrast.
    let pixels = original.pixels.chunks_exact(4);
    pixels.clone().any(|pixel| {
        pixel[..3]
            .iter()
            .zip(first)
            .any(|(a, b)| a.abs_diff(*b) > 2)
    }) && pixels
        .zip(current.pixels.chunks_exact(4))
        .all(|(a, b)| a[..3].iter().zip(&b[..3]).all(|(a, b)| a.abs_diff(*b) <= 1))
}

fn clamp_to(point: Point, bounds: Rect) -> Point {
    let right = bounds
        .x
        .saturating_add(bounds.width.saturating_sub(1) as i32);
    let bottom = bounds
        .y
        .saturating_add(bounds.height.saturating_sub(1) as i32);
    Point::new(
        point.x.clamp(bounds.x, right),
        point.y.clamp(bounds.y, bottom),
    )
}

fn region_around(point: Point, bounds: Rect, radius: i32) -> Option<Rect> {
    if !contains(bounds, point) {
        return None;
    }
    let start = clamp_to(
        Point::new(
            point.x.saturating_sub(radius),
            point.y.saturating_sub(radius),
        ),
        bounds,
    );
    let end = clamp_to(
        Point::new(
            point.x.saturating_add(radius),
            point.y.saturating_add(radius),
        ),
        bounds,
    );
    Some(Rect {
        x: start.x,
        y: start.y,
        width: u32::try_from(i64::from(end.x) - i64::from(start.x) + 1).ok()?,
        height: u32::try_from(i64::from(end.y) - i64::from(start.y) + 1).ok()?,
    })
}

pub(in crate::computer) fn contains(bounds: Rect, point: Point) -> bool {
    let x = i64::from(point.x) - i64::from(bounds.x);
    let y = i64::from(point.y) - i64::from(bounds.y);
    (0..i64::from(bounds.width)).contains(&x) && (0..i64::from(bounds.height)).contains(&y)
}
