//! `computer_screenshot` - capture the screen (or a region / element) and deliver
//! the PNG inline as base64 through the connector's multimodal channel.
//!
//! Every xa11y capture is blocking (pixel copy from the compositor), so it
//! runs on tokio's blocking pool. Encoding to PNG happens on the same
//! blocking task - a full-screen RGBA buffer is large and the encode is
//! CPU-bound.
use std::fmt::Write as _;
use std::time::Duration;

use aiface::connector::{ChatMessage, ImageBlock, tool_result_message_with_images};
use xa11y::{
    Annotated, Element, Locator, Rect, Role, Screenshot, screenshot as xa11y_screenshot,
    screenshot_annotated, screenshot_element, screenshot_region as xa11y_screenshot_region,
};

use super::observation::{Capture, Frame, Observations, Scope, TreeCapture, actionable, parents};
use super::snapshot::DEFAULT_TIMEOUT_MS;
use super::types::{
    ComputerScreenshot, LegendEntryOutput, ObservedPoint, OmissionOutput, ScreenshotOutput,
};

/// Default maximum width of the delivered image, in pixels.
///
/// Coordinates travel in the DELIVERED image's pixel space, so the output
/// always reports the final dimensions and the touch tool maps them back
/// to desktop coordinates using the reported `desktop_origin` and
/// `desktop_scale`. The cap keeps the base64 payload inside a tool-result
/// budget on HiDPI displays (a 4K+ Retina capture would otherwise exceed
/// it).
const DEFAULT_MAX_WIDTH: u32 = 1568;

/// Capture the screen and deliver the PNG inline (base64) for multimodal
/// models.
///
/// Three mutually exclusive modes: full display (no arguments), an explicit
/// display `region` (`[x, y, width, height]` in desktop pixels), or an
/// element capture (`app`/`pid` + `selector` - the pixels under the
/// matched element's current bounds; no auto-raise, so an occluded element
/// yields whatever pixels sit at those coordinates). Oversized captures
/// are downscaled to `max_width` (default 1568), preserving aspect ratio;
/// the output reports the DELIVERED dimensions plus the desktop-space
/// origin and scale so coordinate-based touch can map image points back
/// to the screen.
///
/// # Errors
///
/// Returns `Err` for invalid input (`region` with the wrong arity, element
/// capture without `selector`, `nth` of 0), when the app or selector does
/// not resolve, or when capture/encode fails (e.g. missing screen-recording
/// permission).
pub async fn screenshot(input: &ComputerScreenshot) -> Result<ScreenshotOutput, String> {
    screenshot_with(input, None).await
}

pub(super) async fn screenshot_with(
    input: &ComputerScreenshot,
    observations: Option<Observations>,
) -> Result<ScreenshotOutput, String> {
    super::surface::validate_screenshot(input)?;
    if let Some(region) = &input.region {
        if let Some(window) = &input.window {
            if !input.annotate
                || input.surface.is_some()
                || (input.app.is_none() && input.pid.is_none())
            {
                return Err(
                    "computer_screenshot: `window` requires `annotate` and an application".into(),
                );
            }
            let selector = super::recovery::scoped_selector(window)?;
            if selector.segments.len() != 1 {
                return Err("computer_screenshot: `window` requires a single selector".into());
            }
        }
        if input.annotate {
            return Err(
                "computer_screenshot: `annotate` boxes the app's matched elements and is \
                 mutually exclusive with `region`; omit `region` to capture the full display"
                    .into(),
            );
        }
        if region.len() != 4 {
            return Err(format!(
                "computer_screenshot: `region` takes exactly 4 numbers [x, y, width, height], got {}",
                region.len()
            ));
        }
        if input.app.is_some()
            || input.pid.is_some()
            || input.selector.is_some()
            || input.surface.is_some()
        {
            return Err(
                "computer_screenshot: use `region` OR element capture (`app`/`pid`/`surface` + `selector`), not both"
                    .into(),
            );
        }
    }
    // Annotated capture: each annotation group must be scoped to one root
    // (app or shell surface), so it requires a target, and the legend
    // covers every match - `nth` (which would pick one) has no meaning
    // there.
    if input.annotate {
        if input.app.is_none() && input.pid.is_none() && input.surface.is_none() {
            return Err(
                "computer_screenshot: `annotate` requires `app`, `pid` or `surface` - annotation \
                 groups must be scoped to one root"
                    .into(),
            );
        }
        if input.nth.is_some() {
            return Err(
                "computer_screenshot: `nth` does not apply to annotated captures - the \
                 legend covers every match; narrow `selector` instead"
                    .into(),
            );
        }
    }
    // Element capture REQUIRES a selector - `app`/`pid`/`surface` alone
    // must not silently fall back to a full-display capture (scope leak:
    // the model asked for one root and would receive pixels of everything
    // on screen). Annotated captures are exempt: they default `selector`
    // to `"*"` - box every element of the root - which is their whole
    // point.
    if !input.annotate
        && input.selector.is_none()
        && (input.app.is_some() || input.pid.is_some() || input.surface.is_some())
    {
        return Err(
            "computer_screenshot: element capture requires `selector` together with `app`, \
             `pid` or `surface`; omit all of them to capture the full display"
                .into(),
        );
    }
    // Comma alternations are rejected before anything runs: appending
    // `:nth(n)` to an alternation would bind to its last clause alone, so
    // the legend's selectors would name a different element than the box
    // they label (xa11y refuses them too, but only after the app resolves).
    // One selector per intent - each gets its own tag colour anyway.
    // Commas inside quotes are attribute values, not clause separators, so
    // quoted spans are blanked out before looking for a separator.
    if input
        .selector
        .as_deref()
        .map(without_quoted_spans)
        .is_some_and(|s| s.contains(','))
    {
        return Err(
            "computer_screenshot: comma alternation selectors (`\"button, link\"`) are \
             not supported - pass one selector per intent"
                .into(),
        );
    }
    if input.selector.is_some()
        && input.app.is_none()
        && input.pid.is_none()
        && input.surface.is_none()
    {
        return Err(
            "computer_screenshot: element capture requires `app`, `pid` or `surface` together with `selector`".into(),
        );
    }
    if input.nth == Some(0) {
        return Err("computer_screenshot: `nth` is 1-based; use 1 for the first match".into());
    }
    if input.nth.is_some() && input.selector.is_none() && !input.annotate {
        return Err("computer_screenshot: `nth` requires `selector`".into());
    }
    if input
        .save_path
        .as_deref()
        .map(str::trim)
        .is_some_and(str::is_empty)
    {
        return Err(
            "computer_screenshot: `save_path` cannot be blank - give the file path \
             where the PNG bytes are written (relative paths resolve against \
             morpheus's working directory)"
                .into(),
        );
    }

    let input = input.clone();
    tokio::task::spawn_blocking(move || screenshot_blocking(&input, observations.as_ref()))
        .await
        .map_err(|e| format!("computer_screenshot: blocking task failed: {e}"))?
}

fn screenshot_blocking(
    input: &ComputerScreenshot,
    observations: Option<&Observations>,
) -> Result<ScreenshotOutput, String> {
    if input.annotate {
        annotated_blocking(input, observations)
    } else {
        plain_blocking(input, observations)
    }
}

/// Persist PNG bytes to `save_path`, creating parent directories as
/// needed. The CALLER-ISSUED path is echoed back verbatim (surrounding
/// whitespace is stripped for the I/O only - the `saved_to` field reports
/// the path exactly as the model named it); canonicalizing it would report
/// a path the model did not issue (difference without a purpose). The
/// image ALSO stays inline: the harness replays it in the conversation, so
/// saving to disk never costs the model its eyes on the screen.
///
/// # Errors
///
/// Returns `Err` when the parent directory cannot be created or the file
/// itself cannot be written (missing permission, full disk).
pub(crate) fn save_png(path: &str, png: &[u8]) -> Result<String, String> {
    const TOOL: &str = "computer_screenshot";
    let target = std::path::Path::new(path.trim());
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!("{TOOL}: save_path: cannot create parent directory for `{path}`: {e}")
        })?;
    }
    std::fs::write(target, png)
        .map_err(|e| format!("{TOOL}: save_path: cannot write `{path}`: {e}"))?;
    Ok(path.to_string())
}

/// Annotated capture: boxes + tags drawn on the matched elements, legend
/// mapping every tag back to a round-trippable selector.
///
/// By default the capture covers the display. A window selector bounds the
/// captured pixels and keeps legend selectors relative to the application; the selector
/// defaults to `"*"` - box every element of the app. Selectors resolve
/// before the capture, so a bad selector costs no pixels.
fn annotated_blocking(
    input: &ComputerScreenshot,
    observations: Option<&Observations>,
) -> Result<ScreenshotOutput, String> {
    let selector = input
        .selector
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("*");
    let (root, scope) = target_root(input)?;
    let region = input
        .window
        .as_deref()
        .map(|window_selector| -> Result<Rect, String> {
            let scope = scope
                .as_ref()
                .ok_or("the application is missing a verifiable scope")?;
            let windows = scope.windows()?;
            let parsed = super::recovery::scoped_selector(window_selector)?;
            let simple = &parsed.segments[0].simple;
            let mut matching = windows.iter().filter(|window| {
                window.states.visible && xa11y_core::selector::matches_simple(window.data(), simple)
            });
            let window = matching
                .next()
                .ok_or("no visible window matches the capture selector")?;
            if matching.next().is_some() {
                return Err("multiple windows match the capture selector".into());
            }
            window
                .bounds
                .filter(|bounds| bounds.width > 0 && bounds.height > 0)
                .ok_or("the selected window has no capture bounds".into())
        })
        .transpose()?;
    let app = (root.role == Role::Application)
        .then(|| root.name.clone())
        .flatten();
    let locator = locator(&root, selector);
    let mut tree = observations
        .zip(scope)
        .map(|(_, scope)| TreeCapture::new(scope, &root));
    let targets = if tree.is_some() {
        locator.elements().unwrap_or_default()
    } else {
        Vec::new()
    };
    let annotated: Annotated = screenshot_annotated(region, &[locator])
        .map_err(|e| super::errors::render("computer_screenshot", "annotated capture", &e))?;

    // Downscale oversized captures exactly like the plain path; xa11y's
    // resize preserves the desktop mapping (tags are drawn before the
    // downscale, at capture resolution, so they stay legible).
    let max_width = input.max_width.unwrap_or(DEFAULT_MAX_WIDTH).max(256);
    let shot: Screenshot = if annotated.screenshot.width > max_width {
        let target_height = ((f64::from(annotated.screenshot.height) * f64::from(max_width)
            / f64::from(annotated.screenshot.width))
        .round() as u32)
            .max(1);
        annotated
            .screenshot
            .resize(max_width, target_height)
            .map_err(|e| super::errors::render("computer_screenshot", "resize capture", &e))?
    } else {
        annotated.screenshot
    };

    let (origin, desktop_scale) = delivered_mapping(&shot);
    let png = shot
        .to_png()
        .map_err(|e| super::errors::render("computer_screenshot", "encode PNG", &e))?;
    let saved_to = match &input.save_path {
        Some(path) => Some(save_png(path, &png)?),
        None => None,
    };

    let legend = annotated
        .legend
        .iter()
        .map(|entry| {
            let element = if entry.selector == selector {
                // A trailing :nth already reduced the query to one match.
                targets.first()
            } else {
                entry
                    .index
                    .checked_sub(1)
                    .and_then(|index| targets.get(index))
            };
            let element_id = element
                .filter(|element| {
                    element.bounds == Some(entry.bounds)
                        && actionable(element.data())
                        && element.name == entry.name
                        && element.role.to_snake_case() == entry.role
                })
                .and_then(|element| {
                    let mut path = parents(element);
                    path.push(element.clone());
                    tree.as_mut()?.record(&path, true)
                });
            LegendEntryOutput {
                element_id,
                tag: entry.tag.clone(),
                selector: entry.selector.clone(),
                role: entry.role.clone(),
                name: entry.name.clone(),
                color: entry.color,
            }
        })
        .collect();
    Ok(ScreenshotOutput {
        app,
        observation_id: observations
            .zip(tree)
            .and_then(|(store, tree)| store.tree(tree)),
        width: shot.width,
        height: shot.height,
        desktop_origin: origin,
        desktop_scale,
        bytes: png.len(),
        legend,
        omitted: annotated
            .omitted
            .iter()
            .map(|o| OmissionOutput {
                selector: o.selector.clone(),
                role: o.role.clone(),
                name: o.name.clone(),
                reason: o.reason.as_str().to_string(),
            })
            .collect(),
        truncated: annotated.truncated,
        images: vec![ImageBlock::png(&png)],
        saved_to,
    })
}

fn target_root(input: &ComputerScreenshot) -> Result<(Element, Option<Scope>), String> {
    let timeout = Duration::from_millis(input.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS));
    if let Some(kind) = input.surface {
        let surface = super::surface::resolve(kind, timeout)
            .map_err(|e| format!("computer_screenshot: {e}"))?;
        Ok((surface.as_element(), Some(Scope::Surface(kind))))
    } else {
        let app = super::resolve_app(
            input.app.as_deref(),
            input.pid,
            timeout,
            "computer_screenshot",
        )?;
        Ok((app.as_element(), Scope::app(&app)))
    }
}

fn locator(root: &Element, selector: &str) -> Locator {
    if root.role == Role::Application {
        Locator::new_for_app(root.provider().clone(), root.data().clone(), selector)
    } else {
        Locator::new(root.provider().clone(), Some(root.data().clone()), selector)
    }
}

fn plain_blocking(
    input: &ComputerScreenshot,
    observations: Option<&Observations>,
) -> Result<ScreenshotOutput, String> {
    let mut frame = None;
    let mut app = None;
    let original = match (&input.region, &input.selector) {
        (Some(region), _) => {
            if observations.is_some() {
                frame = Frame::foreground();
            }
            let rect = Rect {
                x: region[0],
                y: region[1],
                width: u32::try_from(region[2])
                    .map_err(|_| "computer_screenshot: region width must be >= 0".to_string())?,
                height: u32::try_from(region[3])
                    .map_err(|_| "computer_screenshot: region height must be >= 0".to_string())?,
            };
            xa11y_screenshot_region(rect)
        }
        (None, Some(selector)) => {
            let (root, scope) = target_root(input)?;
            if root.role == Role::Application {
                app.clone_from(&root.name);
            }
            let element = locator(&root, selector)
                .nth(input.nth.unwrap_or(1))
                .element()
                .map_err(|e| {
                    super::errors::render("computer_screenshot", "resolve selector", &e)
                })?;
            if let Some((_, scope)) = observations.zip(scope) {
                let anchor = if matches!(scope, Scope::Surface(_)) {
                    &root
                } else {
                    &element
                };
                frame = Frame::for_element(scope, anchor);
            }
            screenshot_element(&element)
        }
        (None, None) => {
            if observations.is_some() {
                frame = Frame::foreground();
            }
            xa11y_screenshot()
        }
    }
    .map_err(|e| super::errors::render("computer_screenshot", "capture", &e))?;

    let max_width = input.max_width.unwrap_or(DEFAULT_MAX_WIDTH).max(256);
    let resized = if original.width > max_width {
        let height = ((f64::from(original.height) * f64::from(max_width)
            / f64::from(original.width))
        .round() as u32)
            .max(1);
        Some(
            original
                .resize(max_width, height)
                .map_err(|e| super::errors::render("computer_screenshot", "resize capture", &e))?,
        )
    } else {
        None
    };

    let mut output = image_output(
        resized.as_ref().unwrap_or(&original),
        input.save_path.as_deref(),
    )?;
    output.app = app;
    if let Some((store, (frame, window))) = observations.zip(frame)
        && frame.check_pointer_scope(&window).is_ok()
        && let Some(capture) = Capture::new(frame, window.bounds, original, resized)
    {
        output.observation_id = store.image(capture);
    }
    Ok(output)
}

pub(super) fn retry_crop(
    store: &Observations,
    target: &ObservedPoint,
    capture: Screenshot,
    frame: &Element,
) -> Result<ScreenshotOutput, String> {
    let mut output = image_output(&capture, None)?;
    output.observation_id = store.retry_image(target, capture, frame);
    Ok(output)
}

fn image_output(capture: &Screenshot, save_path: Option<&str>) -> Result<ScreenshotOutput, String> {
    let (origin, desktop_scale) = delivered_mapping(capture);
    let png = capture
        .to_png()
        .map_err(|e| super::errors::render("computer_screenshot", "encode PNG", &e))?;
    let saved_to = save_path.map(|path| save_png(path, &png)).transpose()?;

    Ok(ScreenshotOutput {
        app: None,
        observation_id: None,
        width: capture.width,
        height: capture.height,
        desktop_origin: origin,
        desktop_scale,
        bytes: png.len(),
        legend: Vec::new(),
        omitted: Vec::new(),
        truncated: 0,
        images: vec![ImageBlock::png(&png)],
        saved_to,
    })
}

/// Desktop-space origin and scale of a DELIVERED capture, derived from the
/// capture's own mapping when available (xa11y preserves it through resize),
/// falling back to the capture's scale factor. Pixel-center mapping: the
/// span between the centers of the first and last image pixel covers
/// (dim-1) pixels, so divide by dim-1 - dividing by dim would
/// systematically underestimate the scale.
fn delivered_mapping(capture: &Screenshot) -> ((i32, i32), (f64, f64)) {
    if !capture.mapping_available() {
        return ((0, 0), (f64::from(capture.scale), f64::from(capture.scale)));
    }
    let origin = capture
        .image_to_desktop(xa11y::Point::new(0, 0))
        .map(|p| (p.x, p.y))
        .unwrap_or((0, 0));
    let corner = capture.image_to_desktop(xa11y::Point::new(
        i32::try_from(capture.width.saturating_sub(1)).unwrap_or(i32::MAX),
        i32::try_from(capture.height.saturating_sub(1)).unwrap_or(i32::MAX),
    ));
    match corner {
        Ok(corner) => {
            let dx = (corner.x - origin.0).abs().max(1);
            let dy = (corner.y - origin.1).abs().max(1);
            (
                origin,
                (
                    f64::from(dx) / f64::from(capture.width.saturating_sub(1).max(1)),
                    f64::from(dy) / f64::from(capture.height.saturating_sub(1).max(1)),
                ),
            )
        }
        Err(_) => ((0, 0), (f64::from(capture.scale), f64::from(capture.scale))),
    }
}
/// Build the connector message for a screenshot tool result: short text
/// plus the inline PNG (the harness replays this in the conversation so a
/// multimodal model sees the image). Annotated captures append the legend -
/// one `TAG  selector  role 'name'` line per box - so the model can act on
/// a tag it read off the image without any other tool call; omissions and
/// truncation are reported so picture and legend cannot silently disagree.
#[must_use]
pub fn screenshot_tool_result(tool_call_id: &str, output: &ScreenshotOutput) -> ChatMessage {
    let mut text = format!(
        "screenshot {}x{} px ({} bytes base64 PNG), covering desktop pixels \
         from ({}, {}) at {:.3}x{:.3} desktop px per image px (dx, dy). \
         Pointer coordinates are in THIS image's pixel space; map to the \
         display as desktop = origin + image_coord * scale.",
        output.width,
        output.height,
        output.bytes,
        output.desktop_origin.0,
        output.desktop_origin.1,
        output.desktop_scale.0,
        output.desktop_scale.1,
    );
    if let Some(id) = &output.observation_id {
        let _ = writeln!(text, "\nobservation_id={id}");
    }
    if let Some(saved) = &output.saved_to {
        let _ = writeln!(text, "saved to: {saved}");
    }
    if !output.legend.is_empty() {
        text.push_str(
            "\n\nAnnotated elements - act on a box by passing its \
selector to computer_act:\n",
        );
        for entry in &output.legend {
            let _ = write!(text, "{}  {}  {}", entry.tag, entry.selector, entry.role);
            if let Some(name) = &entry.name {
                let _ = write!(text, " '{name}'");
            }
            if let Some(id) = entry.element_id {
                let _ = write!(text, "  element_id={id}");
            }
            text.push('\n');
        }
    }
    // Omission and truncation reporting sits OUTSIDE the legend block: a
    // capture whose every match was omitted (or capped) has an empty legend
    // but must still say why - the picture and the legend cannot silently
    // disagree.
    for omission in &output.omitted {
        let _ = writeln!(
            text,
            "not drawn: {}  {}  ({})",
            omission.selector, omission.role, omission.reason
        );
    }
    if output.truncated > 0 {
        let _ = writeln!(
            text,
            "legend truncated: {} more matched elements are not described - \
narrow the selector",
            output.truncated
        );
    }
    tool_result_message_with_images(tool_call_id, &text, output.images.clone())
}

/// Blank out `'…'` / `"…"` quoted spans of a selector, leaving clause
/// structure only. A comma inside quotes is an attribute value
/// (`button[name='Save, As']`), not an alternation separator.
pub(crate) fn without_quoted_spans(selector: &str) -> String {
    let mut out = String::with_capacity(selector.len());
    let mut quote: Option<char> = None;
    for ch in selector.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => out.push(' '),
            None => {
                if ch == '\'' || ch == '"' {
                    quote = Some(ch);
                    out.push(' ');
                } else {
                    out.push(ch);
                }
            }
        }
    }
    out
}
