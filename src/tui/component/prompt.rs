use std::cell::Cell;
use std::time::SystemTime;

use morpheus_tui::core::lib::border::{BorderCharacters, BorderSidesConfig};
use morpheus_tui::core::lib::rgba::RGBA;
use morpheus_tui::core::renderable::Renderable;
use morpheus_tui::core::renderables::r#box::BoxRenderable;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use unicode_width::UnicodeWidthChar;

use crate::agent_colors::AgentColors;
use crate::component::cursor::{Cursor, CursorState, paint_cursor_cell};
use crate::component::wall;
use crate::lsp_colors;
use crate::state::AppState;
use crate::theme::{Theme, rgba_color};
use crate::types::{MessageRole, Part, Session};
use crate::util::draw::draw_text_line;
use crate::util::edit_history::{EditHistory, EditKind, RedoOutcome, UndoOutcome};
use crate::util::image_attach::try_load_image;

const BASE_H: u16 = 2;
/// Resting height of the control band drawn directly above the prompt box:
/// the future home of the TUI's control panel (the GUI panel's
/// counterpart). Shorter than the box on purpose - it is a mini band, not a
/// second input.
pub(crate) const CONTROL_BAND_H: u16 = 1;
/// Height the band grows to while the cursor rests on it: hover is the
/// band's only focus, so the cursor is what lifts it to its full size.
pub(crate) const CONTROL_BAND_FOCUS_H: u16 = 2;
/// Columns the control band is inset from the prompt box on each side: it
/// is narrower than the box, its rails lining up with the box's text gutter.
pub(crate) const CONTROL_BAND_INSET: u16 = 3;
/// How far the band's fill steps below the prompt box's `background_element`
/// per channel, on the 0-255 scale. Calibrated like `AGENTS_PANE_LIFT`: a
/// whisper of separation between the two stacked bands, never a second
/// surface.
const CONTROL_BAND_DARKEN: u8 = 2;
const AGENT_H: u16 = 1;
const CAP_H: u16 = 1;
const FOOTER_H: u16 = 1;
const PLACEHOLDER: &str = "let's go!";

/// Maximum number of wrapped lines the prompt box may grow to before it stops
/// growing and starts scrolling its content upward. Generous by design: a chat
/// message can span several lines, but the input box must never take over the
/// whole terminal with unbounded text / newlines.
const MAX_PROMPT_LINES: usize = 20;

/// Thresholds for triggering paste compression (matches opencode: >=3 lines or >150 chars).
pub(crate) const PASTE_MIN_LINES: usize = 3;
pub(crate) const PASTE_MIN_CHARS: usize = 150;

fn normalize_paste(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Whether `text` is long enough to be compressed into a `[Pasted ~N lines]`
/// placeholder by [`PromptView::handle_paste`]. Single source of truth for
/// the compression decision: the prompt path and the Windows paste-burst
/// coalescer (`app/paste_burst.rs`) must agree, otherwise a long single-line
/// paste compresses on Unix (`Event::Paste`) but stays as streamed text on
/// Windows (no absorbed Enter → no replay).
pub(crate) fn paste_would_compress(text: &str) -> bool {
    let normalized = normalize_paste(text);
    let trimmed = normalized.trim();
    let line_count = trimmed.matches('\n').count() + 1;
    line_count >= PASTE_MIN_LINES || trimmed.len() > PASTE_MIN_CHARS
}

/// A pasted text block that was compressed into a virtual-text placeholder.
#[derive(Clone, Debug)]
pub struct PastedPart {
    /// The short placeholder shown in the input (e.g. "[Pasted ~5 lines]").
    pub virtual_text: String,
    /// The original pasted text that will be expanded on submit/copy.
    pub actual_text: String,
}

/// An image attached to the prompt draft (pasted/dropped/detected link).
/// `thumb` is a small grid of cell colors used for the on-prompt preview.
#[derive(Clone, Debug)]
pub struct AttachedImage {
    /// Raw encoded bytes (PNG/JPEG/...) of the image.
    pub bytes: Vec<u8>,
    /// Display name (filename or URL tail).
    pub name: String,
    /// Original pasted location (path or URL) of this image.
    pub source: String,
    /// Thumbnail grid: `thumb[row][col]` -> cell background color.
    pub thumb: Vec<Vec<Color>>,
}

/// Thumbnail cell grid size for the prompt image preview.
const IMAGE_THUMB_W: u16 = 10;
const IMAGE_THUMB_H: u16 = 5;
/// Vertical rows reserved for the preview band below the prompt.
const IMAGE_PREVIEW_H: u16 = IMAGE_THUMB_H + 1;

/// Whether the voice-input button is compiled in.
const VOICE_AVAILABLE: bool = cfg!(feature = "listen");
const VOICE_LABEL: &str = "mic";

fn voice_button_width() -> u16 {
    if !VOICE_AVAILABLE {
        return 0;
    }
    VOICE_LABEL.chars().count() as u16 + 2
}

const fn prompt_border_chars() -> BorderCharacters {
    BorderCharacters {
        top_left: ' ',
        top_right: ' ',
        bottom_left: '╵',
        // Mirrors `bottom_left`: the right `│` terminates with the same
        // up-stub on the cap row, keeping the box symmetric left/right.
        bottom_right: '╵',
        horizontal: ' ',
        vertical: '│',
        top_t: ' ',
        bottom_t: ' ',
        left_t: '│',
        right_t: ' ',
        cross: ' ',
    }
}

/// Resolve the color used by the active mode indicator.
///
/// Keep this as the single source of truth for mode colors: the prompt,
/// pending-queue caps, and agent spinners all use the same value.
pub(crate) fn agent_mode_color(
    theme: &Theme,
    agent_colors: &AgentColors,
    unique_agents: &[String],
    mode: morpheus::harness::Mode,
) -> RGBA {
    match mode {
        // A theme-level override wins (morpheus: disabled tone, indigo: muted
        // periwinkle); otherwise the per-agent "build" color, as before.
        morpheus::harness::Mode::Build => theme
            .mode_build
            .unwrap_or_else(|| agent_colors.get("build", unique_agents)),
        morpheus::harness::Mode::Ask => theme.info,
        morpheus::harness::Mode::Yolo => theme.warning,
        morpheus::harness::Mode::Command => theme.success,
        morpheus::harness::Mode::Manager => agent_colors.get("manager", unique_agents),
    }
}

use crate::theme::contrast_color;

/// Draw the inline LSP status segment on the prompt footer: with servers
/// connected, a bold `◈` marker followed by one tag per server, each in its
/// language's logo color (theme's primary color fallback) and italic -
/// foreground paint only, never a background fill. The `LSP` word appears
/// solely for the bare (on, nothing running) and `disabled` states.
/// Servers without a dedicated language color fall back to the theme's
/// primary color. Draws up to `max_w` columns starting at `x`, returning the
/// next free column.
fn draw_lsp_segment(
    buf: &mut Buffer,
    available: bool,
    servers: &[String],
    mut x: u16,
    y: u16,
    max_w: u16,
    theme: &Theme,
) -> u16 {
    let muted_style = Style::default().fg(rgba_color(theme.text_muted));
    let label_style = muted_style.add_modifier(Modifier::BOLD);
    // When servers are connected the `LSP` word drops out entirely - only
    // the `◈` marker leads the tags: `◈ Rust`. The full `LSP` label appears
    // solely for the bare (nothing running) and `disabled` states.
    let label = if servers.is_empty() { "LSP " } else { "◈ " };

    // "disabled" means LSP itself is off - not "no server running". When LSP
    // is on but nothing is running, just show the bare `LSP` label, no tags.
    if !available {
        let text = format!("{label}disabled");
        draw_text_line(buf, &text, x, y, max_w, muted_style);
        return x + text.chars().count() as u16;
    }

    for (i, ch) in label.chars().enumerate() {
        if x + i as u16 >= x + max_w {
            break;
        }
        if let Some(cell) = buf.cell_mut((x + i as u16, y)) {
            cell.set_char(ch);
            cell.set_style(label_style);
        }
    }
    x += label.chars().count() as u16;

    for server in servers {
        // The lookup gives the short human label (e.g. "Rust" for
        // `rust-analyzer`); unknown servers keep their raw name. The
        // language's logo color paints the FONT, on the default background;
        // unknown servers use the theme's primary color instead.
        let (label, color) = match lsp_colors::lsp_tag(server) {
            Some((lbl, color)) => (lbl, color),
            None => (server.as_str(), theme.primary),
        };
        let tag_style = Style::default()
            .fg(rgba_color(color))
            .add_modifier(Modifier::ITALIC);
        // No leading space: the label already ends with one - `◈ Rust`,
        // not `◈  Rust`. The trailing space separates sibling tags.
        let tag = format!("{label} ");
        for (i, ch) in tag.chars().enumerate() {
            let cx = x + i as u16;
            if cx >= x + max_w {
                return cx;
            }
            if let Some(cell) = buf.cell_mut((cx, y)) {
                cell.set_char(ch);
                cell.set_style(tag_style);
            }
        }
        x += tag.chars().count() as u16;
    }
    x
}

/// Display name for a model: drop any lab/org prefix - e.g.
/// `deepseek.ai/deepseek-v4-pro` becomes `deepseek-v4-pro`. Display-only:
/// the configured model id keeps its full form for the model picker and API
/// calls. Note the lab prefix is unrelated to the gateway provider actually
/// being accessed (see `LlmConfig.provider`).
fn short_model_name(model: &str) -> &str {
    match model.rsplit_once('/') {
        Some((_, name)) if !name.is_empty() => name,
        _ => model,
    }
}

/// Truncate `text` to at most `max` characters, ending with an ellipsis when
/// clipping occurs.
fn truncate_with_ellipsis(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max.saturating_sub(1)).collect();
    clipped.push('\u{2026}');
    clipped
}

/// Badge of the focused `/agents` pane for the agent-label row: the
/// agent's display name in its brand sweep, drawn as the FIRST right-side
/// segment - ahead of the row's own `provider model level` triple, which
/// then carries the pane's serving triple instead of the gateway's. ACP
/// panes carry no provider unless the harness advertises one (the empty
/// segment drops out of the fit below); the model id is shortened and
/// truncated here, next to the normal-mode path.
///
/// `name_styles` is the header's own per-glyph sweep
/// (`agents_split::brand_name_styles`, resolved by the caller): the badge
/// logo IS the pane logo, painted over the row's fill. All other strings
/// are caller-resolved (`display_name`).
pub struct PanePromptInfo<'a> {
    /// Display name of the focused agent.
    pub name: &'a str,
    /// Per-glyph brand styles of the display name, header-identical.
    pub name_styles: &'a [Style],
    /// Effective model id of the pane's session.
    pub model: &'a str,
    /// Human model label, when the harness names the value.
    pub model_label: Option<&'a str>,
    /// Serving provider id, when advertised.
    pub provider: &'a str,
    /// Human provider label, when named.
    pub provider_label: Option<&'a str>,
    /// Reasoning level display, when the harness offers a real choice.
    pub reasoning: Option<&'a str>,
}

/// Height the control band occupies for the current hover: its full size
/// while the cursor rests on it, the shorter resting height otherwise.
pub(crate) const fn control_band_height(focused: bool) -> u16 {
    if focused {
        CONTROL_BAND_FOCUS_H
    } else {
        CONTROL_BAND_H
    }
}

/// Fill of the control band: the prompt box's own element surface, one
/// whisper darker so the two stacked bands read apart. Transparent themes
/// (alpha 0, painted as `Color::Reset`) stay transparent rather than
/// punching an opaque hole in the wallpaper.
fn control_band_fill(theme: &Theme) -> RGBA {
    let (r, g, b, a) = theme.background_element.to_ints();
    if a == 0 {
        return theme.background_element;
    }
    let shade = |c: u8| c.saturating_sub(CONTROL_BAND_DARKEN);
    RGBA::from_ints(shade(r), shade(g), shade(b), a)
}

/// One clickable control in the band above the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ControlBandButton {
    /// Opens the model picker through the `/models` command's own dispatch,
    /// so it lands exactly where typing the command would.
    Models,
    /// Corrects the whole prompt - the right-button gesture's second
    /// entrance.
    Correct,
    /// Opens the keyboard shortcuts helper panel.
    Shortcuts,
}

impl ControlBandButton {
    /// The control's own text: the slash command's spelling for `/models`.
    const fn label(self) -> &'static str {
        match self {
            Self::Models => "/models",
            Self::Correct => "correct",
            Self::Shortcuts => "shortcuts",
        }
    }
}

/// The band's controls, left to right.
const CONTROL_BAND_BUTTONS: [ControlBandButton; 3] = [
    ControlBandButton::Models,
    ControlBandButton::Correct,
    ControlBandButton::Shortcuts,
];
/// How many band controls there are.
const CONTROL_BAND_BUTTON_COUNT: usize = CONTROL_BAND_BUTTONS.len();
/// Padding a control keeps on each side of its label.
const CONTROL_BAND_BUTTON_PAD: u16 = 1;
/// Blank columns between two controls.
const CONTROL_BAND_BUTTON_GAP: u16 = 2;

/// The controls' rects, left to right along the band's BOTTOM row - the row
/// sitting on the prompt box, so the buttons keep their place while the
/// band grows upward on hover. A control that would cross the band's right
/// rail is dropped rather than drawn clipped.
fn control_band_button_rects(
    area: Rect,
) -> [Option<(ControlBandButton, Rect)>; CONTROL_BAND_BUTTON_COUNT] {
    let mut slots = [None; CONTROL_BAND_BUTTON_COUNT];
    let width = area.width.saturating_sub(CONTROL_BAND_INSET * 2);
    // Same guards as the band itself: no box, or a span too narrow to be
    // chrome, carries no controls either - and a box with no room above it
    // draws no band, so it has nothing to click.
    if area.height == 0 || width < 8 || area.y < CONTROL_BAND_H {
        return slots;
    }
    let row = area.y.saturating_sub(1);
    // One gutter between the band's left rail and its first control; the
    // rightmost control leaves the same gutter before the right rail.
    let left = area.x + CONTROL_BAND_INSET;
    let right_rail = left + width - 1;
    let mut x = left + 1 + CONTROL_BAND_BUTTON_PAD;
    for (slot, control) in slots.iter_mut().zip(CONTROL_BAND_BUTTONS) {
        let button_w = control.label().chars().count() as u16 + CONTROL_BAND_BUTTON_PAD * 2;
        if x + button_w >= right_rail {
            break;
        }
        *slot = Some((control, Rect::new(x, row, button_w, 1)));
        x += button_w + CONTROL_BAND_BUTTON_GAP;
    }
    slots
}

/// Whether a cell lies on the band's hover trigger: the band's own inset
/// span anchored on the prompt box's top edge, but only its RESTING row.
///
/// The band grows upward to [`CONTROL_BAND_FOCUS_H`] while hovered, but its
/// hover trigger stays on the single resting row so it can never reach into
/// the row above it - that row is owned by the scroll-to-bottom pill (and
/// other layers stacked above the prompt) and claiming it here made the band
/// swallow the pill's hover, expand, and push the pill away in an endless
/// loop that made the pill unclickable. One source of truth for the band's
/// render and for the app's geometry (`App::prompt_band_h`).
pub(crate) fn control_band_contains(area: Rect, x: u16, y: u16) -> bool {
    let width = area.width.saturating_sub(CONTROL_BAND_INSET * 2);
    if area.height == 0 || width < 8 {
        return false;
    }
    area.y.checked_sub(CONTROL_BAND_H).is_some_and(|top| {
        Rect::new(area.x + CONTROL_BAND_INSET, top, width, CONTROL_BAND_H).contains((x, y).into())
    })
}

/// The band control under a cell, if any. The single source of the
/// controls' placement: the renderer draws from the rects this hit-tests.
pub(crate) fn control_band_button_at(area: Rect, x: u16, y: u16) -> Option<ControlBandButton> {
    control_band_button_rects(area)
        .into_iter()
        .flatten()
        .find(|(_, rect)| rect.contains((x, y).into()))
        .map(|(control, _)| control)
}

/// Draw the band's controls along its bottom row: a plain label per button,
/// the body text's muted ink, brightened to the body ink while the pointer
/// rests on that control (the band itself already carries the hover).
fn render_control_band_buttons(
    buf: &mut Buffer,
    area: Rect,
    hovered: Option<ControlBandButton>,
    theme: &Theme,
) {
    for (control, rect) in control_band_button_rects(area).into_iter().flatten() {
        let style = if hovered == Some(control) {
            Style::default().fg(rgba_color(theme.text))
        } else {
            Style::default().fg(rgba_color(theme.text_muted))
        };
        draw_text_line(
            buf,
            control.label(),
            rect.x + CONTROL_BAND_BUTTON_PAD,
            rect.y,
            rect.width,
            style,
        );
    }
}

/// Draw the control band above the prompt box: the box's own wall chrome
/// (`│` rails on both sides, `background_element` fill between them), inset
/// [`CONTROL_BAND_INSET`] columns on each side and
/// [`control_band_height`] rows tall, with its controls on the bottom row.
/// The band ends exactly where the box starts, so the two read as one stack
/// while the box geometry itself is untouched.
fn render_control_band(
    buf: &mut Buffer,
    area: Rect,
    cursor: Option<(u16, u16)>,
    rail_color: RGBA,
    theme: &Theme,
) {
    let focused = cursor.is_some_and(|(x, y)| control_band_contains(area, x, y));
    let height = control_band_height(focused);
    let width = area.width.saturating_sub(CONTROL_BAND_INSET * 2);
    // No prompt box (a dialog owns the spot, or the session hides it) means
    // no chrome either; a band narrower than its rails would be noise; and
    // the band never rises above row 0.
    if area.height == 0 || width < 8 || area.y < height {
        return;
    }
    let band = Rect::new(area.x + CONTROL_BAND_INSET, area.y - height, width, height);
    wall::render(buf, band, rail_color, control_band_fill(theme));
    // The controls belong to the focused band only: at rest the band is a
    // bare strip again, and its labels appear as it grows under the cursor.
    if focused {
        let hovered = cursor.and_then(|(x, y)| control_band_button_at(area, x, y));
        render_control_band_buttons(buf, area, hovered, theme);
    }
}

pub struct PromptView {
    pub input: String,
    pub cursor_pos: usize,
    pub input_text_width: Cell<usize>,
    pub history_index: i32,
    pub is_focused: bool,
    pub cursor: Cursor,
    pub sel_start: Option<usize>,
    pub sel_end: Option<usize>,
    /// `true` while a right-button drag is selecting the whole prompt for
    /// model-assisted correction. The byte range is shared with ordinary
    /// copy selection; only its intent and visual treatment differ.
    pub correction_selection: bool,
    /// Pasted text parts that were compressed into virtual-text placeholders.
    /// Each entry maps a placeholder like `[Pasted ~N lines]` to the original text.
    pub pasted_parts: Vec<PastedPart>,
    /// Images attached to the current draft. Rendered as a preview band below
    /// the prompt; sent to the model only when it supports vision.
    pub attached_images: Vec<AttachedImage>,
    /// Edit history for the draft (Ctrl+Z / Ctrl+Y). Private on purpose:
    /// every draft mutation must go through the recording methods below so
    /// the mirror never diverges from `input` for longer than one operation.
    history: EditHistory,
    /// Index of the first visible wrapped line when the prompt content exceeds
    /// [`MAX_PROMPT_LINES`]. Kept from the last render so mouse hit-testing
    /// (`char_pos_at_mouse`) can map screen rows back to content lines.
    scroll_top: usize,
    voice_active: bool,
    voice_processing_frame: Option<char>,
    /// Painted microphone button, for mouse hit-testing.
    voice_button_rect: Option<Rect>,
}

impl PromptView {
    pub fn new() -> Self {
        Self {
            input: String::new(),
            cursor_pos: 0,
            input_text_width: Cell::new(0),
            history_index: -1,
            is_focused: true,
            cursor: Cursor::new(),
            sel_start: None,
            sel_end: None,
            correction_selection: false,
            pasted_parts: Vec::new(),
            attached_images: Vec::new(),
            history: EditHistory::new(),
            scroll_top: 0,
            voice_active: false,
            voice_processing_frame: None,
            voice_button_rect: None,
        }
    }

    pub const fn set_voice_state(&mut self, active: bool, processing_frame: Option<char>) {
        self.voice_active = active;
        self.voice_processing_frame = processing_frame;
    }

    #[must_use]
    pub fn voice_button_at(&self, x: u16, y: u16) -> bool {
        self.voice_button_rect
            .is_some_and(|rect| rect.contains((x, y).into()))
    }

    /// Replace `start..end` of the draft with `text`, moving the cursor to the
    /// end. Returns `false` for out-of-range or non-UTF-8-boundary positions.
    pub fn replace_range(&mut self, start: usize, end: usize, text: &str) -> bool {
        if start > end
            || end > self.input.len()
            || !self.input.is_char_boundary(start)
            || !self.input.is_char_boundary(end)
        {
            return false;
        }
        self.input.replace_range(start..end, text);
        self.cursor_pos = start + text.len();
        self.reset_history_index();
        self.clear_selection();
        self.record_edit(EditKind::Replace);
        self.note_activity();
        true
    }

    pub const fn focus(&mut self) {
        self.is_focused = true;
    }

    pub const fn blur(&mut self) {
        self.is_focused = false;
    }

    pub fn send_message(&mut self) -> String {
        // The draft context ends here: the edit history is dropped with it
        // (sent text stays reachable through the ↑/↓ message history).
        self.history.clear();
        let raw = self.input.clone();
        if !raw.is_empty() {
            // Expand any paste placeholders back to the original text before sending
            let msg = self.expand_pasted_text(&raw).trim().to_string();
            self.input.clear();
            self.cursor_pos = 0;
            self.history_index = -1;
            self.pasted_parts.clear();
            self.attached_images.clear();
            msg
        } else {
            self.input.clear();
            self.cursor_pos = 0;
            self.history_index = -1;
            self.pasted_parts.clear();
            self.attached_images.clear();
            String::new()
        }
    }

    /// Navigate up through user messages from the current session.
    /// `user_msgs` should be the text of all user messages in the session,
    /// oldest first (index 0 = first message).
    ///
    /// `history_index` is only reset by typing/sending, so it can survive a
    /// session switch and arrive here pointing past the NEW session's
    /// history (browse high in a long session, switch to a short one, press
    /// Ctrl+Up). Clamp the carried index into range before indexing - the
    /// single guard that covers every switch path (keyboard, mouse, fork
    /// and revert dialogs), each of which leaves the draft untouched.
    pub fn history_up(&mut self, user_msgs: &[String]) {
        if user_msgs.is_empty() {
            return;
        }
        let last = i32::try_from(user_msgs.len()).unwrap_or(i32::MAX) - 1;
        if self.history_index == -1 {
            self.history_index = last;
        } else if self.history_index > 0 {
            self.history_index -= 1;
        }
        // A carried index may already exceed the new session's history:
        // clamp it to the oldest entry instead of indexing out of bounds.
        if self.history_index > last {
            self.history_index = last;
        }
        self.input = user_msgs[usize::try_from(self.history_index).unwrap_or(0)].clone();
        self.cursor_pos = self.input.len();
        self.record_edit(EditKind::Replace);
    }

    /// Navigate down through user messages from the current session.
    pub fn history_down(&mut self, user_msgs: &[String]) {
        if self.history_index == -1 {
            return;
        }
        let last = i32::try_from(user_msgs.len()).unwrap_or(i32::MAX) - 1;
        // Same clamp as `history_up`: an index carried across a session
        // switch may already sit past this session's history. Rather than
        // step one further out of range, resume from the oldest entry so
        // the walk down continues within the new session.
        if self.history_index > last {
            self.history_index = last;
        }
        self.history_index += 1;
        if self.history_index >= i32::try_from(user_msgs.len()).unwrap_or(i32::MAX) {
            self.history_index = -1;
            self.input.clear();
        } else {
            self.input = user_msgs[usize::try_from(self.history_index).unwrap_or(0)].clone();
        }
        self.cursor_pos = self.input.len();
        self.record_edit(EditKind::Replace);
    }

    /// Reset history index so the next Ctrl+Down goes to the most recent
    /// history item instead of continuing from a previous browse position.
    /// Should be called whenever the user modifies the input directly
    /// (typing, backspace, delete, paste) after browsing history.
    pub fn reset_history_index(&mut self) {
        self.history_index = -1;
    }

    /// Extract the text content of all user messages from a session,
    /// in chronological order (oldest first). Used for history navigation.
    pub fn user_message_texts(session: &Session) -> Vec<String> {
        session
            .messages
            .iter()
            .filter(|m| m.role == MessageRole::User)
            .map(|m| {
                m.parts
                    .iter()
                    .filter_map(|p| {
                        if let Part::Text(t) = p {
                            Some(t.text.clone())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect()
    }

    pub fn note_activity(&mut self) {
        self.cursor.note_activity();
    }

    pub fn has_selection(&self) -> bool {
        self.sel_start.is_some() && self.sel_end.is_some() && self.sel_start != self.sel_end
    }

    /// Start a mouse selection. Both copy and correction use the same mature
    /// byte-offset selection machinery; `for_correction` only changes the
    /// highlight and what happens when the mouse button is released.
    pub fn begin_selection(&mut self, pos: usize, for_correction: bool) {
        self.cursor_pos = pos;
        self.sel_start = Some(pos);
        self.sel_end = Some(pos);
        self.correction_selection = for_correction;
    }

    /// A correction request is valid when the drag covers the whole trimmed
    /// prompt. Mouse offsets are character boundaries, so this byte check
    /// also safely covers UTF-8 input.
    ///
    /// The coverage is measured against the TRIMMED content, not the raw
    /// byte range: LLM-assisted typing and IMEs routinely leave a stray
    /// trailing (or leading) space in the input, and an exact `0..len()`
    /// match invalidates the correction for something a `.trim()` would
    /// have solved - the user dragged over every visible character, the
    /// whitespace is not content.
    pub fn has_complete_correction_selection(&self) -> bool {
        if !self.correction_selection || self.input.is_empty() {
            return false;
        }
        let trim_start = self.input.len() - self.input.trim_start().len();
        let trim_end = self.input.trim_end().len();
        if trim_start >= trim_end {
            // Whitespace-only prompt: nothing to correct.
            return false;
        }
        matches!(
            (self.sel_start, self.sel_end),
            (Some(start), Some(end))
                if start.min(end) <= trim_start && start.max(end) >= trim_end
        )
    }

    pub fn selected_text(&self) -> String {
        match (self.sel_start, self.sel_end) {
            (Some(s), Some(e)) if s != e => {
                let start = s.min(e);
                let end = s.max(e);
                let end = end.min(self.input.len());
                let raw = self.input[start..end].to_string();
                // Expand any paste placeholders so the user copies the real content
                self.expand_pasted_text(&raw)
            }
            _ => String::new(),
        }
    }

    pub const fn clear_selection(&mut self) {
        self.sel_start = None;
        self.sel_end = None;
        self.correction_selection = false;
    }

    /// Replace the complete editable draft with a successful model
    /// correction. A correction is plain text, so any compressed-paste
    /// placeholders from the old draft are no longer applicable.
    ///
    /// Attached images are NOT part of the corrected text: the corrector
    /// only rewrites the draft's text and never receives (or returns) the
    /// images, so the attachments must survive the rewrite. Dropping them
    /// here would make an image pasted before a correction disappear when
    /// the corrected prompt came back.
    pub fn replace_with_correction(&mut self, corrected: String) {
        self.input = corrected;
        self.cursor_pos = self.input.len();
        self.history_index = -1;
        self.pasted_parts.clear();
        self.clear_selection();
        // One atomic, marked step: the first Ctrl+Z after a correction
        // restores the exact pre-correction draft (never a mid-state), and
        // the marker lets the key handler toast the transition.
        self.history
            .record_correction(self.input.clone(), self.cursor_pos);
        self.note_activity();
    }

    /// Insert a character at the cursor - the normal typing path - and
    /// record it into the edit history as a typing-flow operation
    /// (consecutive typing coalesces by TIME into one undo step; see
    /// `EditHistory::record`).
    pub fn type_char(&mut self, ch: char) {
        let pos = self.cursor_pos;
        self.input.insert(pos, ch);
        // len_utf8() keeps the cursor on a valid UTF-8 boundary for
        // multi-byte chars (e.g. á, é, emoji).
        self.cursor_pos = pos + ch.len_utf8();
        self.record_edit(EditKind::Type);
    }

    /// Insert a newline at the cursor (Ctrl+J / Shift+Enter paths) and
    /// record it as a typing operation.
    pub fn insert_newline(&mut self) {
        let pos = self.cursor_pos;
        self.input.insert(pos, '\n');
        self.cursor_pos = pos + 1;
        self.record_edit(EditKind::Type);
    }

    /// Replace the whole draft programmatically (queue re-edit, message
    /// actions, slash command, gateway restore) and record it as one
    /// atomic Replace step - a single Ctrl+Z reverts the whole load.
    pub fn set_draft(&mut self, text: String) {
        self.input = text;
        self.cursor_pos = self.input.len();
        // The new draft is unrelated to the old one's compressed-paste
        // placeholders. The pre-load snapshot keeps the old mappings, so a
        // Ctrl+Z across the load still restores them correctly.
        self.pasted_parts.clear();
        self.attached_images.clear();
        self.record_edit(EditKind::Replace);
    }

    /// Ctrl+C while the prompt is focused: wipe the WHOLE draft - text,
    /// cursor, paste placeholders - as ONE atomic Replace step, so a
    /// single Ctrl+Z restores everything. Unlike `clear_draft` (the
    /// slash-menu dismiss path) the edit history is KEPT: the clear is a
    /// normal, reversible edit.
    pub fn clear_all(&mut self) {
        self.input.clear();
        self.cursor_pos = 0;
        self.history_index = -1;
        self.pasted_parts.clear();
        self.attached_images.clear();
        self.clear_selection();
        self.record_edit(EditKind::Replace);
    }

    /// Ctrl+Z: step back one recorded operation and apply the restored
    /// snapshot (text, cursor, paste mappings). Every step is a whole
    /// state; no intermediate state is ever surfaced.
    pub fn undo(&mut self) -> UndoOutcome {
        let outcome = self.history.undo();
        self.apply_snapshot();
        outcome
    }

    /// Whether Ctrl+Y has a redo step to apply. The key handler uses this to
    /// yield Ctrl+Y to the voice replay when the edit history is at its end.
    #[must_use]
    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    /// Ctrl+Y: step forward again and apply the restored snapshot.
    pub fn redo(&mut self) -> RedoOutcome {
        let outcome = self.history.redo();
        self.apply_snapshot();
        outcome
    }

    /// Copy the history's mirrored state back into the live draft fields.
    fn apply_snapshot(&mut self) {
        let (text, cursor, parts) = self.history.snapshot();
        self.input = text.to_string();
        self.cursor_pos = cursor.min(self.input.len());
        self.pasted_parts = parts
            .iter()
            .map(|(virtual_text, actual_text)| PastedPart {
                virtual_text: virtual_text.clone(),
                actual_text: actual_text.clone(),
            })
            .collect();
        self.clear_selection();
    }

    /// Dismiss-path clear (slash-menu Esc): the draft context ended, so the
    /// edit history is dropped with it - nothing to undo back to.
    pub fn clear_draft(&mut self) {
        self.input.clear();
        self.cursor_pos = 0;
        self.history_index = -1;
        self.pasted_parts.clear();
        self.attached_images.clear();
        self.history.clear();
    }

    /// Remove the leading `/` after the slash menu closes on a space
    /// (the key handler's command-typing flow). Recorded so the history
    /// mirror never drifts from the real draft.
    pub fn strip_leading_slash(&mut self) {
        if self.input.starts_with('/') {
            self.input.remove(0);
            self.cursor_pos = self.cursor_pos.saturating_sub(1);
            self.record_edit(EditKind::Delete);
        }
    }

    /// Record the current (post-mutation) draft state into the edit history.
    fn record_edit(&mut self, kind: EditKind) {
        let parts = self
            .pasted_parts
            .iter()
            .map(|p| (p.virtual_text.clone(), p.actual_text.clone()))
            .collect();
        self.history
            .record(self.input.clone(), self.cursor_pos, parts, kind);
    }

    /// Backspace: if the cursor is within or at the end of a pasted virtual-text placeholder,
    /// delete the entire placeholder at once (matching opencode's atomic-virtual-text behaviour).
    /// Otherwise, delete a single character before the cursor.
    pub fn backspace(&mut self) {
        self.reset_history_index();
        self.note_activity();
        if self.cursor_pos == 0 {
            return;
        }
        let char_start = self.input.floor_char_boundary(self.cursor_pos - 1);
        // Check whether the character we are about to delete belongs to a pasted virtual text.
        if let Some((vt_pos, vt_end, idx)) =
            self.find_paste_overlapping(char_start, self.cursor_pos)
        {
            // Delete the ENTIRE virtual-text placeholder atomically.
            self.input.drain(vt_pos..vt_end);
            self.cursor_pos = vt_pos;
            self.pasted_parts.remove(idx);
            self.record_edit(EditKind::Delete);
            return;
        }
        // Normal backspace: delete one character before the cursor.
        self.input.remove(char_start);
        self.cursor_pos = char_start;
        self.record_edit(EditKind::Delete);
    }

    /// Delete (forward): if the cursor is within or at the start of a pasted virtual-text
    /// placeholder, delete the entire placeholder at once. Otherwise delete one character
    /// at the cursor position.
    pub fn delete(&mut self) {
        self.reset_history_index();
        self.note_activity();
        let len = self.input.len();
        if self.cursor_pos >= len {
            return;
        }
        let next = self.input.floor_char_boundary(self.cursor_pos + 1).min(len);
        // Check whether the character at the cursor belongs to a pasted virtual text.
        if let Some((vt_pos, vt_end, idx)) = self.find_paste_overlapping(self.cursor_pos, next) {
            // Delete the ENTIRE virtual-text placeholder atomically.
            self.input.drain(vt_pos..vt_end);
            if self.cursor_pos > vt_pos {
                self.cursor_pos = vt_pos;
            }
            self.pasted_parts.remove(idx);
            self.record_edit(EditKind::Delete);
            return;
        }
        // Normal forward-delete: delete one character at the cursor.
        self.input.drain(self.cursor_pos..next);
        self.record_edit(EditKind::Delete);
    }

    /// Returns `(byte_start, byte_end, part_index)` if any pasted virtual-text placeholder
    /// overlaps with the byte range `[start, end)` in `self.input`.
    fn find_paste_overlapping(&self, start: usize, end: usize) -> Option<(usize, usize, usize)> {
        for (idx, part) in self.pasted_parts.iter().enumerate() {
            if let Some(pos) = self.input.find(&part.virtual_text) {
                let vt_end = pos + part.virtual_text.len();
                if start < vt_end && end > pos {
                    return Some((pos, vt_end, idx));
                }
            }
        }
        None
    }

    /// Delete the word (or run of whitespace then word) immediately before the cursor.
    /// Behaves like Ctrl+Backspace in most terminals/editors.
    /// If the deletion range touches a pasted virtual-text placeholder, the ENTIRE
    /// placeholder is removed atomically (matching the atomic-virtual-text behaviour
    /// of `backspace`/`delete`) so Ctrl+Backspace / Ctrl+W cannot chip it away
    /// character by character, bypassing the atomic rule.
    pub fn delete_word_before_cursor(&mut self) {
        if self.cursor_pos == 0 {
            return;
        }
        let start = crate::util::word_ops::find_word_start(&self.input, self.cursor_pos);
        if start < self.cursor_pos {
            self.reset_history_index();
            self.note_activity();
            let mut from = start;
            let mut to = self.cursor_pos;
            // Grow the deletion range to cover every pasted virtual-text placeholder
            // it touches, then drop their mappings so the placeholder cannot be
            // deleted piecemeal by repeated Ctrl+Backspace / Backspace keystrokes.
            while let Some((vt_pos, vt_end, idx)) = self.find_paste_overlapping(from, to) {
                self.pasted_parts.remove(idx);
                from = from.min(vt_pos);
                to = to.max(vt_end);
            }
            self.input.drain(from..to);
            self.cursor_pos = from;
            self.record_edit(EditKind::Delete);
        }
    }

    /// Handle pasted text. If the text is long (>=3 lines or >150 chars), compress it
    /// into a virtual-text placeholder like `[Pasted ~N lines]` and store the original
    /// text for later expansion. Otherwise, insert the text directly at the cursor.
    /// Matches the behaviour of opencode's `pasteInputText` + `pasteText`.
    pub fn handle_paste(&mut self, text: &str) {
        self.reset_history_index();
        // If the pasted text is an image location (local path or URL),
        // download/read it, attach it as an image and show the preview
        // instead of inserting the link into the prompt.
        //
        // While `/wallpaper` is being composed the location is that command's
        // argument: it stays TEXT so the command receives it as a tail and the
        // image can never ride to the agent as an attachment.
        let candidate = text.trim();
        let loaded = try_load_image(candidate);
        if self.wallpaper_command_pending() {
            if loaded.is_some() {
                self.paste_wallpaper_argument(candidate);
                return;
            }
        } else if let Some((bytes, name)) = loaded {
            self.add_image(bytes, name, candidate.to_string());
            self.note_activity();
            return;
        }
        // Normalize line endings (CRLF -> LF, CR -> LF), matching opencode
        let normalized = normalize_paste(text);
        let trimmed = normalized.trim().to_string();

        let line_count = trimmed.matches('\n').count() + 1;
        let is_long = paste_would_compress(text);

        if is_long {
            let virtual_text = format!("[Pasted ~{line_count} lines]");
            let actual_text = trimmed;

            // Insert virtual placeholder at cursor position
            let pos = self.cursor_pos;
            self.input.insert_str(pos, &virtual_text);
            self.cursor_pos = pos + virtual_text.len();

            // Store mapping for expansion on submit/copy
            self.pasted_parts.push(PastedPart {
                virtual_text,
                actual_text,
            });
        } else {
            // Short paste: insert text directly
            let pos = self.cursor_pos;
            self.input.insert_str(pos, &normalized);
            self.cursor_pos = pos + normalized.len();
        }
        // One atomic step per paste: a single Ctrl+Z removes the whole
        // inserted block (compressed or not).
        self.record_edit(EditKind::Paste);
    }

    /// Insert an image location as the argument of the `/wallpaper` command
    /// being composed. A location pasted right after the command name is
    /// separated by a space so `/wallpaper` + paste is not glued into
    /// `/wallpaper/path`.
    fn paste_wallpaper_argument(&mut self, location: &str) {
        self.note_activity();
        let at_end = self.cursor_pos == self.input.len();
        let needs_space = at_end
            && self
                .input
                .chars()
                .next_back()
                .is_some_and(|ch| !ch.is_whitespace());
        let mut inserted = String::new();
        if needs_space {
            inserted.push(' ');
        }
        inserted.push_str(location);
        let pos = self.cursor_pos;
        self.input.insert_str(pos, &inserted);
        self.cursor_pos = pos + inserted.len();
        self.record_edit(EditKind::Paste);
    }

    /// Expand any virtual-text placeholders in `input` back to their original pasted text.
    /// Applies replacements in insertion order (oldest first), matching opencode's
    /// `expandTrackedPastedText` semantics.
    pub fn expand_pasted_text(&self, input: &str) -> String {
        let mut result = input.to_string();
        for part in &self.pasted_parts {
            result = result.replace(&part.virtual_text, &part.actual_text);
        }
        result
    }

    /// Paste plain text without interpreting paths or creating placeholders.
    pub(crate) fn paste_plain_text(&mut self, text: &str) {
        let normalized = normalize_paste(text);
        let (start, end) = match (self.sel_start, self.sel_end) {
            (Some(start), Some(end)) if start != end => (start.min(end), start.max(end)),
            _ => (self.cursor_pos, self.cursor_pos),
        };
        self.input.replace_range(start..end, &normalized);
        self.cursor_pos = start + normalized.len();
        self.clear_selection();
        self.record_edit(EditKind::Paste);
    }

    /// Add an image to the draft, decoding a small thumbnail for the preview.
    pub fn add_image(&mut self, bytes: Vec<u8>, name: String, source: String) {
        let thumb = decode_image_thumb(&bytes);
        self.attached_images.push(AttachedImage {
            bytes,
            name,
            source,
            thumb,
        });
    }

    /// Remove the image at `idx` (if in range).
    pub fn remove_image(&mut self, idx: usize) {
        if idx < self.attached_images.len() {
            self.attached_images.remove(idx);
        }
    }

    /// Consume all attached images (e.g. on submit).
    pub fn take_images(&mut self) -> Vec<AttachedImage> {
        std::mem::take(&mut self.attached_images)
    }

    /// Try to remove an image whose preview `✗` marker is clicked.
    /// Returns `true` when an image was removed.
    pub fn remove_image_at(&mut self, x: u16, y: u16, area: Rect) -> bool {
        if self.attached_images.is_empty() {
            return false;
        }
        let preview_y = area
            .y
            .saturating_add(area.height.saturating_sub(IMAGE_PREVIEW_H + FOOTER_H));
        let gap: u16 = 2;
        let step = IMAGE_THUMB_W + gap;
        let cols = ((area.width as usize).saturating_sub(3)) / (step as usize);
        let cols = cols.max(1);
        let mut visible = self.attached_images.len().min(cols);
        if self.attached_images.len() > visible && visible == cols && cols > 1 {
            visible -= 1;
        }
        for i in 0..visible {
            let x0 = area.x + 3 + (i as u16) * step;
            // The `✗` sits on the top-right cell of the thumbnail.
            if x == x0 + IMAGE_THUMB_W - 1 && y == preview_y {
                self.attached_images.remove(i);
                return true;
            }
        }
        false
    }

    /// Whether any image is attached.
    pub fn has_images(&self) -> bool {
        !self.attached_images.is_empty()
    }

    /// Whether the draft is composing the `/wallpaper` command (`/wallpaper`
    /// alone or followed by its argument tail). While this holds, an image
    /// location is the COMMAND'S argument, not an attachment for the agent.
    pub fn wallpaper_command_pending(&self) -> bool {
        let trimmed = self.input.trim_start();
        let Some(rest) = trimmed.strip_prefix("/wallpaper") else {
            return false;
        };
        rest.is_empty() || rest.starts_with(char::is_whitespace)
    }

    pub fn cursor_word_left(&mut self) {
        if self.cursor_pos == 0 || self.input.is_empty() {
            return;
        }
        let new_pos = crate::util::word_ops::find_word_start(&self.input, self.cursor_pos);
        if new_pos < self.cursor_pos {
            self.note_activity();
            self.cursor_pos = new_pos;
        }
    }

    pub fn cursor_word_right(&mut self) {
        let len = self.input.len();
        if self.cursor_pos >= len || self.input.is_empty() {
            return;
        }
        let new_pos = crate::util::word_ops::find_word_end(&self.input, self.cursor_pos);
        if new_pos > self.cursor_pos {
            self.note_activity();
            self.cursor_pos = new_pos;
        }
    }

    /// Locate the cursor's visual (wrapped) line and column, or `None` when it
    /// cannot be placed (empty input). Shared by the head/tail extremity
    /// checks the plain ArrowUp / ArrowDown handler relies on: history
    /// navigation may take the arrow over ONLY at the matching edge of the
    /// prompt, never while the cursor is inside the text.
    pub(crate) fn visual_cursor_line(&self, text_w: usize) -> Option<(usize, usize)> {
        if self.input.is_empty() {
            return None;
        }
        let display_lines = Self::wrapped_lines(&self.input, text_w);
        let input_start = self.input.as_ptr() as usize;

        // When the cursor sits on a '\n', treat it as being at the end of
        // the preceding display line (visually the newline is at line end).
        let at_newline =
            self.cursor_pos < self.input.len() && self.input.as_bytes()[self.cursor_pos] == b'\n';

        for (i, line) in display_lines.iter().enumerate() {
            let line_start = line.as_ptr() as usize - input_start;
            let line_end = line_start + line.len();

            if at_newline && self.cursor_pos == line_end {
                return Some((i, line.chars().count()));
            }
            if self.cursor_pos >= line_start && self.cursor_pos < line_end {
                return Some((i, self.input[line_start..self.cursor_pos].chars().count()));
            }
            if i + 1 == display_lines.len() && self.cursor_pos >= line_end {
                // Cursor at the very end of input: it belongs to the last
                // visual line, at its last column.
                return Some((i, self.input[line_start..self.cursor_pos].chars().count()));
            }
        }
        None
    }

    /// Whether the cursor sits at the prompt's head - the edge from which
    /// plain ArrowUp hands over to history navigation (`None`-able visual
    /// position aside: an empty prompt is always at the head, and a cursor
    /// on byte 0 is at the head regardless of wrapping).
    pub fn cursor_at_head(&self, text_w: usize) -> bool {
        self.input.is_empty()
            || self.cursor_pos == 0
            || self
                .visual_cursor_line(text_w)
                .is_some_and(|(line, _)| line == 0)
    }

    /// Whether the cursor sits at the prompt's tail - the edge from which
    /// plain ArrowDown hands over to history navigation (end-of-input byte
    /// offsets short-circuit this, mirroring [`Self::cursor_at_head`]).
    pub fn cursor_at_tail(&self, text_w: usize) -> bool {
        self.input.is_empty()
            || self.cursor_pos >= self.input.len()
            || self
                .visual_cursor_line(text_w)
                .is_some_and(|(line, _)| line + 1 == Self::wrapped_lines(&self.input, text_w).len())
    }

    pub fn cursor_up(&mut self, text_w: usize) {
        if self.input.is_empty() || text_w == 0 {
            return;
        }
        let display_lines = Self::wrapped_lines(&self.input, text_w);
        if display_lines.len() <= 1 {
            return;
        }

        let input_start = self.input.as_ptr() as usize;

        // When the cursor sits on a '\n', treat it as being at the end of
        // the preceding display line (visually the newline is at line end).
        let at_newline =
            self.cursor_pos < self.input.len() && self.input.as_bytes()[self.cursor_pos] == b'\n';

        let mut cur_line = 0usize;
        let mut cur_col = 0usize;
        let mut found = false;

        for (i, line) in display_lines.iter().enumerate() {
            let line_start = line.as_ptr() as usize - input_start;
            let line_end = line_start + line.len();

            if at_newline && self.cursor_pos == line_end {
                cur_line = i;
                cur_col = line.chars().count();
                found = true;
                break;
            }

            if self.cursor_pos >= line_start && self.cursor_pos < line_end {
                cur_line = i;
                cur_col = self.input[line_start..self.cursor_pos].chars().count();
                found = true;
                break;
            }
        }

        if !found {
            // Cursor at the very end of input
            if let Some(last) = display_lines.last() {
                cur_line = display_lines.len() - 1;
                cur_col = last.chars().count();
            } else {
                return;
            }
        }

        if cur_line == 0 {
            return;
        }

        let prev_line = display_lines[cur_line - 1];
        let col = cur_col.min(prev_line.chars().count());
        let prev_start = prev_line.as_ptr() as usize - input_start;
        self.cursor_pos = prev_line
            .char_indices()
            .nth(col)
            .map_or(prev_start + prev_line.len(), |(i, _)| prev_start + i);
    }

    pub fn cursor_down(&mut self, text_w: usize) {
        if self.input.is_empty() || text_w == 0 {
            return;
        }
        let display_lines = Self::wrapped_lines(&self.input, text_w);
        if display_lines.is_empty() {
            return;
        }

        let input_start = self.input.as_ptr() as usize;

        let at_newline =
            self.cursor_pos < self.input.len() && self.input.as_bytes()[self.cursor_pos] == b'\n';

        let mut cur_line = 0usize;
        let mut cur_col = 0usize;
        let mut found = false;

        for (i, line) in display_lines.iter().enumerate() {
            let line_start = line.as_ptr() as usize - input_start;
            let line_end = line_start + line.len();

            if at_newline && self.cursor_pos == line_end {
                // At '\n' → visually at start of next line, column 0
                if i + 1 < display_lines.len() {
                    cur_line = i + 1;
                    cur_col = 0;
                    found = true;
                }
                break;
            }

            if self.cursor_pos >= line_start && self.cursor_pos < line_end {
                cur_line = i;
                cur_col = self.input[line_start..self.cursor_pos].chars().count();
                found = true;
                break;
            }
        }

        if !found {
            return;
        }

        if cur_line + 1 >= display_lines.len() {
            return;
        }

        let next_line = display_lines[cur_line + 1];
        let col = cur_col.min(next_line.chars().count());
        let next_start = next_line.as_ptr() as usize - input_start;
        self.cursor_pos = next_line
            .char_indices()
            .nth(col)
            .map_or(next_start + next_line.len(), |(i, _)| next_start + i);
    }

    /// Compute the prompt's height. `max_height` is the vertical budget the
    /// layout can afford (the available screen space above the footer), so the
    /// box never overflows a small terminal: the limit is **responsive** - a
    /// short screen caps the box low right away, while a tall screen lets it
    /// stretch up to the generous [`MAX_PROMPT_LINES`] hard cap.
    pub fn required_height(&self, area_width: u16, max_height: u16) -> u16 {
        // 6 columns of horizontal chrome: border + 2 padding on each side.
        let text_w = area_width.saturating_sub(6) as usize;
        let content_lines = if self.input.is_empty() || text_w == 0 {
            1
        } else {
            Self::wrapped_lines(&self.input, text_w).len()
        };
        let preview_h = if self.attached_images.is_empty() {
            0
        } else {
            IMAGE_PREVIEW_H
        };
        let overhead = BASE_H + AGENT_H + CAP_H + FOOTER_H + preview_h;
        let budget_lines = max_height.saturating_sub(overhead).max(1);
        let lines = content_lines
            .min(MAX_PROMPT_LINES)
            .min(budget_lines as usize);
        overhead + lines as u16
    }

    pub(crate) fn wrapped_lines(input: &str, max_w: usize) -> Vec<&str> {
        if input.is_empty() || max_w == 0 {
            return vec![input];
        }
        let mut result = Vec::new();
        for line in input.split('\n') {
            if line.is_empty() {
                result.push(line);
                continue;
            }
            let mut remaining = line;
            while !remaining.is_empty() {
                let mut last_space = None;
                let mut columns = 0;
                let mut end = remaining.len();
                for (i, ch) in remaining.char_indices() {
                    columns += ch.width().unwrap_or(0);
                    if columns > max_w {
                        // A wide character occupies its own line in a one-cell viewport.
                        end = last_space.unwrap_or(if i == 0 { ch.len_utf8() } else { i });
                        break;
                    }
                    if ch == ' ' {
                        last_space = Some(i + 1);
                    }
                }
                result.push(&remaining[..end]);
                remaining = &remaining[end..];
            }
        }
        if result.is_empty() {
            result.push(input);
        }
        result
    }

    /// Map a screen-space mouse coordinate (x, y) to a character index in `self.input`.
    /// Returns `None` if the position is outside the text area of the prompt.
    pub fn char_pos_at_mouse(&self, x: u16, y: u16, area: Rect) -> Option<usize> {
        if self.input.is_empty() {
            return None;
        }
        let text_w = area.width.saturating_sub(6) as usize;
        if text_w == 0 {
            return None;
        }
        let text_start = area.y + 1; // first content line
        let x_off = area.x + 3; // left margin within border
        let n = Self::wrapped_lines(&self.input, text_w).len();
        // The visible box is capped responsively (derive the same window as the
        // render does from the allocated `area.height`); clicks can only land on
        // the scrolled-in window, so remap the row to the content line using the
        // scroll offset from the last render.
        let preview_h = if self.attached_images.is_empty() {
            0
        } else {
            IMAGE_PREVIEW_H
        };
        let eff_cap = area
            .height
            .saturating_sub(BASE_H + AGENT_H + CAP_H + FOOTER_H + preview_h)
            .max(1);
        let bottom = text_start + n.min(eff_cap as usize) as u16;

        if y < text_start || y >= bottom || x < x_off {
            return None;
        }

        let visual_line = self.scroll_top + (y - text_start) as usize;
        let col = (x - x_off) as usize;

        let display_lines = Self::wrapped_lines(&self.input, text_w);

        if visual_line >= display_lines.len() {
            return None;
        }

        let line = display_lines[visual_line];
        let col = col.min(line.chars().count());

        // Compute byte offset of the visual line in the original input.
        // Uses pointer arithmetic: wrapped_lines returns sub-slices of
        // self.input, so line.as_ptr() - input_start gives the exact byte
        // offset including \n separators between logical lines.
        // This is the same approach used in the render method for selection
        // highlighting (see render() ~line 680).
        let input_start = self.input.as_ptr() as usize;
        let byte_off = line.as_ptr() as usize - input_start;
        // Add the column within the visual line.
        if let Some((off, _)) = line.char_indices().nth(col) {
            Some(byte_off + off)
        } else {
            Some(byte_off + line.len())
        }
    }

    /// Drag variant of [`Self::char_pos_at_mouse`]: rows OUTSIDE the visible
    /// text window clamp to the nearest text edge (standard editor drag
    /// semantics) instead of missing - a drag anchored at the prompt's tail
    /// keeps extending to the very end of the draft when the pointer drops
    /// below the window (the only direction that grows a tail selection).
    /// Plain presses never route through here: a click on the border, label
    /// or cap rows must stay inert (no cursor jump, no anchor).
    pub fn drag_pos_at_mouse(&self, x: u16, y: u16, area: Rect) -> Option<usize> {
        if self.input.is_empty() {
            return None;
        }
        let text_start = area.y + 1; // first content line
        let preview_h = if self.attached_images.is_empty() {
            0
        } else {
            IMAGE_PREVIEW_H
        };
        let eff_cap = area
            .height
            .saturating_sub(BASE_H + AGENT_H + CAP_H + FOOTER_H + preview_h)
            .max(1);
        let n = Self::wrapped_lines(&self.input, area.width.saturating_sub(6) as usize).len();
        let bottom = text_start + n.min(eff_cap as usize) as u16;
        if y >= bottom {
            return Some(self.input.len());
        }
        if y < text_start {
            return Some(0);
        }
        self.char_pos_at_mouse(x, y, area)
    }

    /// Render the prompt and draw the cursor - blinking when focused, dimmed when blurred.
    ///
    /// `mode` is the mode the indicator names and colors: the session mode,
    /// or the focused `/agents` pane's own mode while one holds the focus -
    /// the prompt targets that pane, so it must show the mode the pane's
    /// next turn runs under.
    ///
    /// `agent_slash_menu` is set when the slash menu is open while a pane
    /// holds the focus: the footer then carries the way back to the main
    /// agent's own menu, which is otherwise undiscoverable from the pane's
    /// command list.
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub fn render(
        &mut self,
        buf: &mut Buffer,
        area: Rect,
        state: &AppState,
        mode: morpheus::harness::Mode,
        theme: &Theme,
        agent_colors: &AgentColors,
        unique_agents: &[String],
        now: SystemTime,
        provider: &str,
        model_name: &str,
        reasoning: Option<&str>,
        agent_slash_menu: bool,
        control_band_cursor: Option<(u16, u16)>,
        pane: Option<PanePromptInfo<'_>>,
    ) {
        // 6 columns of horizontal chrome: border + 2 padding on each side.
        let text_w = area.width.saturating_sub(6) as usize;
        self.input_text_width.set(text_w);
        let display_placeholder = self.input.is_empty();
        let display_text = if display_placeholder {
            PLACEHOLDER
        } else {
            &self.input
        };

        let display_lines = if display_text.is_empty() {
            vec![""]
        } else {
            Self::wrapped_lines(display_text, text_w)
        };
        let n = display_lines.len() as u16;

        // Locate the cursor's visual (wrapped) line/column so the scroll window
        // below can always keep it visible.
        let (cursor_line_idx, cursor_col_idx) = if display_placeholder || self.input.is_empty() {
            (0usize, 0usize)
        } else {
            let input_start = self.input.as_ptr() as usize;
            let at_newline = self.cursor_pos < self.input.len()
                && self.input.as_bytes()[self.cursor_pos] == b'\n';
            let mut result = (0usize, 0usize);
            for (i, line) in display_lines.iter().enumerate() {
                let line_start = line.as_ptr() as usize - input_start;
                let line_end = line_start + line.len();
                if at_newline && self.cursor_pos == line_end {
                    result = (i, line.chars().count());
                    break;
                }
                if self.cursor_pos >= line_start && self.cursor_pos < line_end {
                    result = (i, self.input[line_start..self.cursor_pos].chars().count());
                    break;
                }
                if i + 1 == display_lines.len() && self.cursor_pos >= line_end {
                    result = (i, self.input[line_start..self.cursor_pos].chars().count());
                    break;
                }
            }
            result
        };

        self.voice_button_rect = None;

        // Growth limit + scroll-up window. The box height is already capped
        // responsively by `required_height` (`area.height` here); derive the
        // visible line count from it so a small screen caps the window low and
        // a tall screen allows up to `MAX_PROMPT_LINES`. When the content
        // overflows, only the window's lines ending at the cursor are drawn
        // (the older top lines visually leave the box upward as new lines
        // arrive - an LRU-like scroll-up, like the chat's summarizing box).
        let total_lines = n as usize;
        let eff_cap = area
            .height
            .saturating_sub(BASE_H + AGENT_H + CAP_H + FOOTER_H)
            .max(1);
        let eff_n = n.min(eff_cap);
        let scroll_top = prompt_scroll_top(cursor_line_idx, total_lines, eff_n as usize);
        self.scroll_top = scroll_top;

        let input_h = BASE_H + eff_n + AGENT_H;
        let input_area = Rect::new(area.x, area.y, area.width, input_h);
        let cap_y = input_area.bottom();
        let cap_area = Rect::new(area.x, cap_y, area.width, CAP_H);
        let footer_y = cap_y + CAP_H;

        let agent_name = match mode {
            morpheus::harness::Mode::Build => "build",
            morpheus::harness::Mode::Ask => "ask",
            morpheus::harness::Mode::Yolo => "yolo",
            morpheus::harness::Mode::Command => "command",
            morpheus::harness::Mode::Manager => "manager",
        };

        let agent_color = agent_mode_color(theme, agent_colors, unique_agents, mode);

        wall::render(buf, input_area, agent_color, theme.background_element);

        // The control band is prompt chrome: the same `│` rails and
        // `background_element` fill as the box below, stacked directly on
        // top of it - no border characters of its own, only fewer rows and
        // a narrower span, with its controls on the bottom row. It rests at
        // its shorter height and grows while the cursor is on it.
        render_control_band(buf, area, control_band_cursor, agent_color, theme);

        let x_off = input_area.x + 3;
        let text_start = input_area.y + 1;
        // Text width: left chrome (border + 2 padding = 3) and right chrome
        // (2 padding + border = 3) - symmetric now that the box has a right
        // `│` like the slash menu.
        let max_line_w = input_area.width.saturating_sub(6) as u16;

        // Pre-compute every byte range the paste placeholders occupy in the
        // draft - ALL occurrences of each virtual text (duplicated
        // placeholders are independent ranges). The placeholder color paints
        // per GLYPH below: the ordinary text around a placeholder keeps the
        // base style even when they share a wrapped line. The old per-line
        // overlap test painted whole lines and leaked the placeholder color
        // into the surrounding text.
        let mut paste_ranges: Vec<(usize, usize)> = Vec::new();
        if !display_placeholder {
            for part in &self.pasted_parts {
                let mut from = 0usize;
                while let Some(rel) = self.input[from..].find(&part.virtual_text) {
                    let pos = from + rel;
                    paste_ranges.push((pos, pos + part.virtual_text.len()));
                    from = pos + part.virtual_text.len();
                }
            }
        }

        for (idx, line) in display_lines.iter().enumerate().skip(scroll_top) {
            let ly = text_start + (idx - scroll_top) as u16;
            if ly >= input_area.bottom() {
                break;
            }
            let base_style = if display_placeholder && idx == 0 {
                Style::default().fg(rgba_color(theme.text_muted))
            } else {
                Style::default().fg(rgba_color(theme.text))
            };

            draw_text_line(buf, line, x_off, ly, max_line_w, base_style);

            // Recolor ONLY the glyphs that fall inside a placeholder range.
            // Wrapped-line slices are sub-slices of `input`, so pointer
            // arithmetic gives the exact byte offset of every glyph.
            if !paste_ranges.is_empty() && !line.is_empty() {
                let input_start = self.input.as_ptr() as usize;
                let line_byte_start = line.as_ptr() as usize - input_start;
                let secondary = rgba_color(theme.secondary);
                for (col, (within, _)) in line.char_indices().enumerate() {
                    let byte = line_byte_start + within;
                    if paste_ranges.iter().any(|&(s, e)| byte >= s && byte < e) {
                        let cx = x_off + col as u16;
                        if cx < input_area.right()
                            && let Some(cell) = buf.cell_mut((cx, ly))
                        {
                            cell.set_fg(secondary);
                        }
                    }
                }
            }
        }

        // ── Selection highlight ────────────────────────────────────────────────
        // Swap fg/bg on cells that fall within sel_start..sel_end so the user can
        // see which text they are dragging over.  Only applied when there is real
        // input text (not placeholder) and a non-empty selection range.
        if !display_placeholder
            && !self.input.is_empty()
            && let (Some(sel_s), Some(sel_e)) = (self.sel_start, self.sel_end)
            && sel_s != sel_e
        {
            let sel_a = sel_s.min(sel_e);
            let sel_b = sel_s.max(sel_e);
            let input_start = self.input.as_ptr() as usize;

            for (idx, line) in display_lines.iter().enumerate().skip(scroll_top) {
                let ly = text_start + (idx - scroll_top) as u16;
                if ly >= input_area.bottom() {
                    break;
                }
                if line.is_empty() {
                    continue;
                }
                let line_byte_start = line.as_ptr() as usize - input_start;
                let line_byte_end = line_byte_start + line.len();

                // Check whether the selection overlaps this display line.
                if sel_a < line_byte_end && sel_b > line_byte_start {
                    let overlap_a = sel_a.max(line_byte_start);
                    let overlap_b = sel_b.min(line_byte_end);
                    if overlap_a >= overlap_b {
                        continue;
                    }

                    // Convert the within-line byte range to a column range.
                    let within_start = overlap_a - line_byte_start;
                    let within_end = overlap_b - line_byte_start;
                    let col_start = line[..within_start].chars().count();
                    let col_end = line[..within_end].chars().count();

                    for col in col_start..col_end {
                        let cx = x_off + col as u16;
                        if cx < input_area.right()
                            && let Some(cell) = buf.cell_mut((cx, ly))
                        {
                            if self.correction_selection {
                                // Use the active theme's accent as a vivid,
                                // unmistakably different selection intended
                                // for correction. The prompt's normal copy
                                // selection remains the familiar inversion.
                                cell.set_fg(contrast_color(theme.accent));
                                cell.set_bg(rgba_color(theme.accent));
                            } else {
                                let fg = cell.fg;
                                let bg = cell.bg;
                                cell.set_fg(bg);
                                cell.set_bg(fg);
                            }
                        }
                    }
                }
            }
        }

        // Paint the label row (`Build … provider model high`) with the box
        // fill before drawing its text: the row sits inside the input box, so
        // its cells must carry the exact `background_element` color - stale
        // glyphs left by input lines that previously occupied this row would
        // otherwise stay visible through the fg-only styles below.
        // Mirrors the cap-band rule: on transparent themes (`background_element`
        // alpha 0 → `Color::Reset`) no fill is painted, only the glyph clear.
        let label_y = input_area.y + BASE_H + eff_n;
        let label_bg = rgba_color(theme.background_element);
        for cx in x_off..x_off + max_line_w {
            if let Some(cell) = buf.cell_mut((cx, label_y)) {
                cell.set_char(' ');
                if label_bg != Color::Reset {
                    cell.set_bg(label_bg);
                }
            }
        }
        // Row-scoped styles: every segment drawn on the label row carries the
        // box fill as its background so the text always reads over it.
        let row_bg = if label_bg != Color::Reset {
            Style::default().bg(label_bg)
        } else {
            Style::default()
        };
        let row_muted_style = row_bg.fg(rgba_color(theme.text_muted));

        let agent_label = capitalize(agent_name);
        let label_style = row_bg
            .fg(rgba_color(agent_color))
            .add_modifier(Modifier::ITALIC);
        draw_text_line(buf, &agent_label, x_off, label_y, max_line_w, label_style);

        let voice_button_w: u16 = voice_button_width();
        let mut voice_spinner_w = 0;
        if VOICE_AVAILABLE {
            let button_x = x_off.saturating_add(agent_label.chars().count() as u16 + 1);
            if button_x + voice_button_w <= input_area.right() {
                let button_style = if self.voice_active {
                    Style::default()
                        .fg(contrast_color(agent_color))
                        .bg(rgba_color(agent_color))
                } else {
                    row_bg.fg(rgba_color(theme.text_muted))
                }
                .add_modifier(Modifier::BOLD);
                for cx in button_x..button_x + voice_button_w {
                    if let Some(cell) = buf.cell_mut((cx, label_y)) {
                        cell.set_char(' ');
                        cell.set_style(button_style);
                    }
                }
                buf.set_string(button_x + 1, label_y, VOICE_LABEL, button_style);
                self.voice_button_rect =
                    Some(Rect::new(button_x, label_y, voice_button_w, 1));
                let spinner_x = button_x + voice_button_w + 1;
                if let Some(frame) = self.voice_processing_frame
                    && spinner_x < input_area.right()
                    && let Some(cell) = buf.cell_mut((spinner_x, label_y))
                {
                    cell.set_char(frame);
                    cell.set_style(row_bg.fg(rgba_color(agent_color)));
                    voice_spinner_w = 2;
                }
            }
        }

        let mut cap_border_box = BoxRenderable::new();
        cap_border_box.set_border_color(Some(agent_color.into()));
        cap_border_box.set_border_sides(BorderSidesConfig {
            left: true,
            top: false,
            right: true,
            bottom: true,
        });
        cap_border_box.set_custom_border_chars(prompt_border_chars());
        cap_border_box.render_self(buf, cap_area);

        let cap_fill_x = cap_area.x + 1;
        // Stop one column early so the `▀` band never covers the right `╵`
        // termination of the right border (mirrors the left `╵`).
        let cap_fill_right = cap_area.right().saturating_sub(1);
        // Only paint the blend band when the fill is a real color. On
        // transparent themes (`orng`; anywhere `background_element` has
        // alpha 0) `rgba_color` maps the fill to `Color::Reset`, and a `▀`
        // painted with a Reset foreground renders its upper half in the
        // terminal's *default* fg (usually white) - a bright band the input
        // box never shows (`BoxRenderable` skips alpha-0 fills entirely).
        // Mirror that "alpha 0 = no fill" rule here: skip the glyph so the
        // cap row stays as transparent as the box fill itself.
        if rgba_color(theme.background_element) != Color::Reset {
            let cap_style = Style::default()
                .fg(rgba_color(theme.background_element))
                .bg(rgba_color(theme.background));
            for cx in cap_fill_x..cap_fill_right {
                if let Some(cell) = buf.cell_mut((cx, cap_area.y)) {
                    cell.set_char('\u{2580}');
                    cell.set_style(cap_style);
                }
            }
        }

        let muted_style = Style::default().fg(rgba_color(theme.text_muted));
        // The LSP status only appears after the first user message lowers the
        // box from its initial position - while the session is empty (input
        // still raised) the footer shows only the mode hint.
        let has_conversation = state
            .current_session()
            .is_some_and(|s| !s.messages.is_empty());
        // Hide the `esc interrupt` / LSP hints while an image preview is
        // rendered below the prompt, to keep the footer from clashing with
        // the preview band.
        let has_images = !self.attached_images.is_empty();
        let footer_text = if has_images {
            ""
        } else if agent_slash_menu {
            "alt+0 main agent"
        } else if pane.is_some() {
            "esc park  ctrl+x stop pane"
        } else if has_conversation {
            "esc interrupt"
        } else {
            "tab change mode"
        };
        let mut footer_x = area.x + 1;
        let footer_max_w = area.width.saturating_sub(2);
        draw_text_line(
            buf,
            footer_text,
            footer_x,
            footer_y,
            footer_max_w,
            muted_style,
        );
        footer_x = footer_x.saturating_add(footer_text.chars().count() as u16);

        // Inline LSP status: ` LSP <tag> <tag>…`, label bold, tags in the
        // language's logo font color and italic (theme.primary fallback),
        // disabled when empty.
        // Omitted entirely while the input box is still raised (no message yet),
        // and while an image preview is shown below the prompt.
        if has_conversation && !has_images {
            footer_x = footer_x.saturating_add(3);
            let remaining = footer_max_w.saturating_sub(footer_x.saturating_sub(area.x));
            draw_lsp_segment(
                buf,
                state.lsp_available,
                &state.lsp_servers,
                footer_x,
                footer_y,
                remaining,
                theme,
            );
        }

        // Provider + model + reasoning level on the agent-label row - the
        // same line as Build/Ask/Yolo, inside the input box, right-aligned.
        // Layout is `provider model level`, e.g.
        // ` openrouter deepseek-v4-flash high`. The provider is the
        // gateway/API actually being accessed (from `LlmConfig.provider`,
        // unrelated to the model id's lab prefix) and stays muted so it reads
        // as a qualifier next to the bright model name, which uses the
        // theme's adaptive text color (a white tone on dark themes,
        // near-black on light ones such as sakura). The reasoning level is
        // bold and uses the same fixed muted color as the provider. Segments
        // are truncated so the row always respects the box interior and never
        // overlaps the agent label on the left.
        //
        // A focused `/agents` pane feeds the same segments with its own
        // serving triple - provider when advertised, else the pane's
        // model (human label when the harness names the value, else the
        // shortened id) and its reasoning level. An empty provider drops
        // out of the fit below. Before the pane's first report the model
        // side is empty and only the brand name shows; each turn's report
        // replaces the triple.
        let badge_model: &str = match &pane {
            Some(p) => p.model_label.unwrap_or_else(|| short_model_name(p.model)),
            None => short_model_name(model_name),
        };
        let badge_provider: &str = match &pane {
            Some(p) => p.provider_label.unwrap_or(p.provider),
            None => provider,
        };
        let (eff_provider, eff_reasoning) = match &pane {
            Some(p) => (badge_provider, p.reasoning),
            None => (provider, reasoning),
        };
        // The focused pane's brand name leads the right-side segments -
        // painted glyph by glyph with the header's own sweep (plus the
        // row's fill underneath, which the pre-fill above already
        // painted), one spacer column after it; its width is reserved
        // from the fit budget, so the cascade below still guarantees the
        // row fits.
        let agent_glyphs: Vec<(char, Style)> = match &pane {
            Some(p) => p
                .name
                .chars()
                .zip(p.name_styles.iter().copied())
                .map(|(ch, style)| {
                    let style = if label_bg != Color::Reset {
                        style.bg(label_bg)
                    } else {
                        style
                    };
                    (ch, style)
                })
                .collect(),
            None => Vec::new(),
        };
        let agent_w = if agent_glyphs.is_empty() {
            0
        } else {
            agent_glyphs.len() + 1
        };
        if pane.is_some() || !badge_model.is_empty() {
            // Bare model name, without the lab/org prefix (display only).
            let model_name = badge_model;
            let reason = eff_reasoning.filter(|r| !r.is_empty() && *r != "default");
            // Spacer before the level, only when a model precedes it (the
            // agent name carries its own trailing spacer).
            let sep = if reason.is_some() && !model_name.is_empty() {
                " "
            } else {
                ""
            };
            let model_style = row_bg.fg(rgba_color(theme.text));
            let reason_style = row_muted_style.add_modifier(Modifier::BOLD);

            // Gateway provider prefix, muted, followed by one spacer column.
            let prov_seg = if eff_provider.is_empty() {
                String::new()
            } else {
                format!("{eff_provider} ")
            };
            let prov_w = prov_seg.chars().count();
            let sep_w = sep.chars().count();
            let reason_w = reason.map(|r| r.chars().count()).unwrap_or(0);
            let model_w = model_name.chars().count();

            // Mirrors `max_line_w` chrome; reserve the mode label, voice
            // button and brand segment.
            let interior_w = input_area.width.saturating_sub(6) as usize;
            let label_w = agent_label.chars().count() + 1 + voice_button_w as usize + voice_spinner_w;
            let avail = interior_w.saturating_sub(label_w).saturating_sub(agent_w);

            // Fit order: drop the provider first, then shrink the model name
            // (ellipsis) - the reasoning level always stays fully visible.
            // When even the level alone would not fit, show only the level.
            let reason_text = reason.unwrap_or_default().to_string();
            let (prov_out, model_out, reason_out) = if prov_w + model_w + sep_w + reason_w <= avail
            {
                (prov_seg, model_name.to_string(), reason_text)
            } else if model_w + sep_w + reason_w <= avail {
                (String::new(), model_name.to_string(), reason_text)
            } else if avail > sep_w + reason_w {
                (
                    String::new(),
                    truncate_with_ellipsis(model_name, avail - sep_w - reason_w),
                    reason_text,
                )
            } else {
                (
                    String::new(),
                    String::new(),
                    reason
                        .map(|r| truncate_with_ellipsis(r, avail))
                        .unwrap_or_default(),
                )
            };

            let mut segments: Vec<(String, Style)> = Vec::new();
            // The brand name goes glyph by glyph (one style per column -
            // the header's gradient sweep), then one spacer column in the
            // last glyph's style.
            let mut glyphs = agent_glyphs.into_iter().peekable();
            while let Some((ch, style)) = glyphs.next() {
                let text = if glyphs.peek().is_none() {
                    format!("{ch} ")
                } else {
                    ch.to_string()
                };
                segments.push((text, style));
            }
            if !prov_out.is_empty() {
                segments.push((prov_out, row_muted_style));
            }
            if !model_out.is_empty() {
                segments.push((model_out, model_style));
            }
            if !reason_out.is_empty() {
                segments.push((sep.to_string(), row_muted_style));
                segments.push((reason_out, reason_style));
            }
            let total_w: usize = segments.iter().map(|(t, _)| t.chars().count()).sum();
            if total_w > 0 {
                let mut x = input_area.right().saturating_sub(3 + total_w as u16);
                for (text, style) in segments {
                    let w = text.chars().count() as u16;
                    if w > 0 {
                        draw_text_line(buf, &text, x, label_y, w, style);
                        x += w;
                    }
                }
            }
        }

        // `cursor_line_idx`/`cursor_col_idx` were computed above when the scroll
        // window was established; only the cursor's screen row needs the
        // scroll offset subtracted so it stays inside the visible window.
        let cursor_y = text_start + (cursor_line_idx - scroll_top) as u16;
        let cursor_x = x_off + cursor_col_idx as u16;

        if cursor_y < input_area.bottom()
            && cursor_line_idx < display_lines.len()
            && cursor_x < input_area.right()
            && let Some(cell) = buf.cell_mut((cursor_x, cursor_y))
        {
            // Transparent cursor (the shared look): invert the cell colors so
            // the character under the caret stays visible; Off/Blur dims it.
            let state = self.cursor.current_state(now);
            if self.is_focused {
                paint_cursor_cell(
                    cell,
                    state,
                    rgba_color(theme.background),
                    rgba_color(theme.text),
                    rgba_color(theme.text_muted),
                );
            } else {
                // Unfocused: always show dimmed
                paint_cursor_cell(
                    cell,
                    CursorState::Blur,
                    rgba_color(theme.background),
                    rgba_color(theme.text),
                    rgba_color(theme.text_muted),
                );
            }
        }

        // Preview band: attached images, drawn below the prompt (bottom-left,
        // growing to the right). Each thumbnail carries a `✗` on its top-right
        // cell that removes the image when clicked.
        if !self.attached_images.is_empty() {
            let preview_y = footer_y;
            let gap: u16 = 2;
            let step = IMAGE_THUMB_W + gap;
            let cols = ((area.width as usize).saturating_sub(3)) / (step as usize);
            let cols = cols.max(1);
            // Keep one slot free for the overflow counter when needed.
            let mut visible = self.attached_images.len().min(cols);
            if self.attached_images.len() > visible && visible == cols && cols > 1 {
                visible -= 1;
            }
            let err_style = Style::default()
                .fg(Color::Rgb(220, 80, 80))
                .add_modifier(Modifier::BOLD);
            for i in 0..visible {
                let x0 = area.x + 3 + (i as u16) * step;
                // Thumbnail cells.
                for (ry, row) in self.attached_images[i].thumb.iter().enumerate() {
                    for (rx, color) in row.iter().enumerate() {
                        let cx = x0 + rx as u16;
                        let cy = preview_y + ry as u16;
                        if cx < area.right()
                            && cy < area.bottom()
                            && let Some(cell) = buf.cell_mut((cx, cy))
                        {
                            cell.set_char(' ');
                            cell.set_style(Style::default().bg(*color));
                        }
                    }
                }
                // `✗` remove marker on the top-right cell.
                let mx = x0 + IMAGE_THUMB_W - 1;
                let my = preview_y;
                if mx < area.right()
                    && my < area.bottom()
                    && let Some(cell) = buf.cell_mut((mx, my))
                {
                    cell.set_char('✗');
                    cell.set_style(err_style);
                }
            }
            // Overflow indicator.
            if self.attached_images.len() > visible {
                let overflow = self.attached_images.len() - visible;
                let x0 = area.x + 3 + (visible as u16) * step;
                let text = format!("+{overflow}");
                if x0 < area.right() && preview_y < area.bottom() {
                    draw_text_line(
                        buf,
                        &text,
                        x0,
                        preview_y,
                        area.right().saturating_sub(x0),
                        err_style,
                    );
                }
            }
        }
    }
}

/// Index of the first visible wrapped line when the prompt content exceeds the
/// visible window (`window` is the responsive line cap - capped low on small
/// screens, up to [`MAX_PROMPT_LINES`] on tall ones). The window keeps the
/// cursor line visible: normally it sits at the bottom of the window (so new
/// lines push old ones off the top - the scroll-up effect), and it follows the
/// cursor if the user moves it up.
fn prompt_scroll_top(cursor_line: usize, total_lines: usize, window: usize) -> usize {
    if total_lines <= window {
        return 0;
    }
    let window = window as isize;
    let cursor_line = cursor_line as isize;
    let desired = (cursor_line - window + 1).max(0);
    (desired.min(total_lines as isize - window)).max(0) as usize
}

fn decode_image_thumb(bytes: &[u8]) -> Vec<Vec<Color>> {
    let w = IMAGE_THUMB_W as usize;
    let h = IMAGE_THUMB_H as usize;
    let mut grid = vec![vec![Color::Rgb(40, 40, 40); w]; h];
    if let Ok(img) = image::load_from_memory(bytes) {
        let resized = img.resize_exact(
            IMAGE_THUMB_W as u32,
            IMAGE_THUMB_H as u32,
            image::imageops::FilterType::Triangle,
        );
        let rgba = resized.to_rgba8();
        for (y, row) in grid.iter_mut().enumerate() {
            for (x, cell) in row.iter_mut().enumerate() {
                let p = rgba.get_pixel(x as u32, y as u32);
                *cell = Color::Rgb(p[0], p[1], p[2]);
            }
        }
    }
    grid
}

fn capitalize(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        None => String::new(),
        Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_height_caps_at_generous_limit() {
        let view = PromptView::new();
        // One wrapped line at width 200, unbounded budget.
        let base = view.required_height(200, 1000);
        // A single line: 1 wrapped line → BASE_H + 1 + AGENT_H + CAP_H + FOOTER_H.
        assert_eq!(base, BASE_H + 1 + AGENT_H + CAP_H + FOOTER_H);

        // Many newlines must not grow the box past the hard cap (tall screen).
        let mut huge = PromptView::new();
        huge.input = "line\n".repeat(500);
        assert_eq!(
            huge.required_height(200, 1000),
            BASE_H + MAX_PROMPT_LINES as u16 + AGENT_H + CAP_H + FOOTER_H,
            "required_height must be capped at MAX_PROMPT_LINES"
        );
    }

    #[test]
    fn required_height_respects_vertical_budget_on_small_screens() {
        let overhead = BASE_H + AGENT_H + CAP_H + FOOTER_H;
        let mut view = PromptView::new();
        view.input = "line\n".repeat(500);

        // A compressed screen hands a small budget: the box shrinks right away
        // instead of staying at the hard cap (which would overflow the screen).
        let small_budget = overhead + 3;
        assert_eq!(
            view.required_height(200, small_budget),
            overhead + 3,
            "small budget must cap the prompt low immediately"
        );

        // A large budget still hits the generous hard cap.
        assert_eq!(
            view.required_height(200, 1000),
            overhead + MAX_PROMPT_LINES as u16,
            "generous budget keeps the tall-screen behavior"
        );

        // Even when the budget is smaller than the box's fixed overhead, it
        // never collapses below a single usable line.
        assert_eq!(
            view.required_height(200, overhead.saturating_sub(1)),
            overhead + 1,
            "never collapse below one line"
        );
    }

    #[test]
    fn scroll_top_stays_zero_within_limit() {
        for total in 0..=MAX_PROMPT_LINES {
            assert_eq!(prompt_scroll_top(total, total, MAX_PROMPT_LINES), 0);
        }
        // Cursor at top of a fitting buffer.
        assert_eq!(prompt_scroll_top(0, MAX_PROMPT_LINES, MAX_PROMPT_LINES), 0);
    }

    #[test]
    fn scroll_top_keeps_bottom_visible_when_overflowing() {
        // Cursor at the last line → the last `window` lines are shown.
        let window = MAX_PROMPT_LINES;
        let total = MAX_PROMPT_LINES + 10;
        assert_eq!(
            prompt_scroll_top(total - 1, total, window),
            total - window,
            "bottom lines stay visible (scroll-up effect)"
        );
        // Cursor at the very top → the first lines are shown instead.
        assert_eq!(
            prompt_scroll_top(0, total, window),
            0,
            "cursor at top keeps the window at the top"
        );
        // Cursor in the middle → window follows so the cursor line is visible.
        let cursor = MAX_PROMPT_LINES + 4;
        let st = prompt_scroll_top(cursor, total, window);
        assert!(cursor >= st && cursor < st + window);
    }

    #[test]
    fn scroll_top_respects_a_small_responsive_window() {
        // Small screen → small window: overflow kicks in with far fewer lines.
        let window = 4;
        let total = 10;
        assert_eq!(prompt_scroll_top(total - 1, total, window), total - window);
        assert_eq!(prompt_scroll_top(0, total, window), 0);
    }

    #[test]
    fn correction_selection_requires_the_complete_prompt() {
        let mut view = PromptView::new();
        view.input = "Olá, mundó".into();

        // Selecting all but the final UTF-8 character is still incomplete.
        view.begin_selection(0, true);
        let last_char = view.input.floor_char_boundary(view.input.len() - 1);
        view.sel_end = Some(last_char);
        assert!(!view.has_complete_correction_selection());

        // Reversing the drag direction must still count as a complete range.
        view.begin_selection(view.input.len(), true);
        view.sel_end = Some(0);
        assert!(view.has_complete_correction_selection());

        view.clear_selection();
        assert!(!view.correction_selection);
        assert!(!view.has_complete_correction_selection());
    }

    #[test]
    fn correction_selection_tolerates_surrounding_whitespace() {
        // A stray trailing/leading space in the input must NOT invalidate a
        // drag that covers the whole visible prompt - the whitespace is not
        // content (IMEs and pasted text leave one behind routinely).
        let mut view = PromptView::new();
        view.input = "  corrija esse texto ".into();
        let len = view.input.len();
        let trim_start = len - view.input.trim_start().len();
        let trim_end = view.input.trim_end().len();

        // Drag over the exact trimmed range: complete.
        view.begin_selection(trim_start, true);
        view.sel_end = Some(trim_end);
        assert!(view.has_complete_correction_selection());

        // Full 0..len drag over a trailing space: complete (the old exact
        // byte match accepted this too - keep it).
        view.begin_selection(0, true);
        view.sel_end = Some(len);
        assert!(view.has_complete_correction_selection());

        // Missing a real character at the tail: still incomplete.
        view.begin_selection(trim_start, true);
        let before_last = view.input.floor_char_boundary(trim_end - 1);
        view.sel_end = Some(before_last);
        assert!(!view.has_complete_correction_selection());

        // Whitespace-only prompt: nothing to correct.
        view.input = "   ".into();
        view.begin_selection(0, true);
        view.sel_end = Some(view.input.len());
        assert!(!view.has_complete_correction_selection());
    }

    #[test]
    fn successful_correction_replaces_plain_text_and_drops_paste_mappings() {
        let mut view = PromptView::new();
        view.handle_paste("first\nsecond\nthird");
        assert!(!view.pasted_parts.is_empty());

        view.replace_with_correction("First, second, and third.".into());

        assert_eq!(view.input, "First, second, and third.");
        assert_eq!(view.cursor_pos, view.input.len());
        assert!(view.pasted_parts.is_empty());
        assert!(!view.has_selection());
    }

    #[test]
    fn correction_keeps_attached_images() {
        // Regression: an image pasted before a correction was dropped with
        // the corrected draft, because the correction reset every draft
        // field. Images are attachments, not draft text, so they survive.
        let mut view = PromptView::new();
        view.input = "descreva a imagem".into();
        view.cursor_pos = view.input.len();
        view.add_image(
            b"not-a-real-image".to_vec(),
            "photo.png".into(),
            "/tmp/photo.png".into(),
        );
        assert!(view.has_images());

        view.replace_with_correction("Descreva a imagem.".into());

        assert_eq!(view.input, "Descreva a imagem.");
        assert!(view.has_images());
        let images = view.take_images();
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].source, "/tmp/photo.png");
        assert_eq!(images[0].name, "photo.png");
    }

    fn write_test_png(path: &std::path::Path) {
        let image =
            image::RgbImage::from_fn(2, 2, |x, y| image::Rgb([x as u8 * 127, y as u8 * 127, 0]));
        image::DynamicImage::ImageRgb8(image).save(path).unwrap();
    }

    #[test]
    fn wallpaper_paste_keeps_the_image_location_as_an_argument() {
        // Regression: pasting the image location after `/wallpaper` attached
        // it to the draft, so the command never saw the path and the image
        // was left in the prompt as an agent attachment.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("art.png");
        write_test_png(&path);
        let location = format!("file://{}", path.display());

        let mut view = PromptView::new();
        for ch in "/wallpaper".chars() {
            view.type_char(ch);
        }
        view.handle_paste(&location);

        assert!(!view.has_images(), "the image must not attach to the draft");
        assert_eq!(
            view.input,
            format!("/wallpaper {location}"),
            "the location must stay in the command's argument tail"
        );
        // An existing separator is not doubled.
        let mut spaced = PromptView::new();
        for ch in "/wallpaper ".chars() {
            spaced.type_char(ch);
        }
        spaced.handle_paste(&location);
        assert_eq!(spaced.input, format!("/wallpaper {location}"));
        assert!(!spaced.has_images());
    }

    #[test]
    fn image_paste_outside_wallpaper_still_attaches() {
        // The command context is the ONLY exception: an ordinary prompt keeps
        // turning a pasted image location into an attachment.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.png");
        write_test_png(&path);

        let mut view = PromptView::new();
        view.handle_paste(&path.display().to_string());

        assert!(view.has_images());
        assert_eq!(view.input, "", "an attached image is not prompt text");
    }

    #[test]
    fn wallpaper_command_detection_needs_the_whole_command_name() {
        let mut view = PromptView::new();
        view.input = "/wallpaper".into();
        assert!(view.wallpaper_command_pending());
        view.input = "/wallpaper art.png 1,2".into();
        assert!(view.wallpaper_command_pending());
        // A prompt that merely starts with the word is not the command.
        view.input = "/wallpaperish text".into();
        assert!(!view.wallpaper_command_pending());
        view.input = "descreva /wallpaper art.png".into();
        assert!(!view.wallpaper_command_pending());
    }

    #[test]
    fn undo_after_a_correction_keeps_attached_images() {
        let mut view = PromptView::new();
        // Type the draft so the history holds the pre-correction state, the
        // same way the real typing path records it.
        for ch in "descreva a imagem".chars() {
            view.type_char(ch);
        }
        view.add_image(
            b"not-a-real-image".to_vec(),
            "photo.png".into(),
            "/tmp/photo.png".into(),
        );

        view.replace_with_correction("Descreva a imagem.".into());
        view.undo();

        assert_eq!(view.input, "descreva a imagem");
        assert!(view.has_images());
    }

    #[test]
    fn char_pos_at_mouse_maps_the_wrapped_tail_of_a_multibyte_history_prompt() {
        // Regression: a prompt pulled with Ctrl+Up (history) that wraps into
        // several visual lines carries multi-byte UTF-8 characters. A drag
        // that starts mid-way (or at the tail) of a later visual line used to
        // resolve to a non-char-boundary byte offset (raw column arithmetic),
        // so `begin_selection`/`sel_end` anchored INSIDE a character: the
        // subsequent `selected_text` slice panicked or returned garbage, and
        // the copy of the tail of the text was impossible.
        let mut view = PromptView::new();
        // Multi-byte content that wraps: each visual line below the width
        // starts mid-word, and `á`/`é` are 2 bytes in UTF-8.
        view.input = "ação explícaçãó ".repeat(12);
        let text_w = 20usize;

        // Click at the very tail of the LAST wrapped line: the offset must be
        // the exact input end (a valid boundary), not len+col drift.
        let lines = PromptView::wrapped_lines(&view.input, text_w);
        let area = Rect::new(0, 0, (text_w + 6) as u16, 40);
        let last_line = lines.last().unwrap();
        let tail_col = last_line.chars().count();
        let y = (1 + (lines.len() - 1)) as u16;
        let pos = view
            .char_pos_at_mouse(3 + tail_col as u16, y, area)
            .expect("tail click maps inside the input");
        assert!(
            view.input.is_char_boundary(pos),
            "tail click must land on a char boundary (got {pos})"
        );

        // Click at the tail of EVERY wrapped line: each resolved offset must
        // be a char boundary and monotonic - the anchors a drag needs.
        let mut prev = 0usize;
        for (i, line) in lines.iter().enumerate() {
            let col = line.chars().count();
            let pos = view
                .char_pos_at_mouse(3 + col as u16, (1 + i) as u16, area)
                .unwrap_or_else(|| panic!("line {i} tail click must map"));
            assert!(
                view.input.is_char_boundary(pos),
                "line {i} tail offset {pos} must be a char boundary"
            );
            assert!(
                pos >= prev,
                "line {i} tail offset {pos} regressed below line {}'s {prev}",
                i.wrapping_sub(1)
            );
            prev = pos;
        }
        assert_eq!(
            prev,
            view.input.len(),
            "the last line's tail is the input end"
        );

        // A mid-line click must also stay on a boundary and point AT the
        // character under the mouse (the byte offset of its start).
        let mid_line = &lines[lines.len() / 2];
        let mid_col = mid_line.chars().count() / 2;
        let li = lines.len() / 2;
        let pos = view
            .char_pos_at_mouse(3 + mid_col as u16, (1 + li) as u16, area)
            .expect("mid click maps");
        assert!(
            view.input.is_char_boundary(pos),
            "mid click must land on a char boundary (got {pos})"
        );
    }

    #[test]
    fn selection_over_a_multibyte_wrapped_prompt_slices_char_safe_and_expands_placeholders() {
        // Regression: with multi-byte content, `selected_text` used to slice
        // at raw byte offsets produced by the mouse mapping - the tail
        // selection (the copy that matters most) either panicked on a
        // non-boundary slice or silently clipped the text.
        let mut view = PromptView::new();
        view.input = "ação explícaçãó ".repeat(12);
        let text_w = 20usize;
        let lines = PromptView::wrapped_lines(&view.input, text_w);
        let area = Rect::new(0, 0, (text_w + 6) as u16, 40);

        // Drag from the tail of the second-to-last line to the very end of
        // the input (the "copy the tail" gesture).
        let anchor_line = lines.len() - 2;
        let anchor_col = lines[anchor_line].chars().count();
        let start = view
            .char_pos_at_mouse(3 + anchor_col as u16, (1 + anchor_line) as u16, area)
            .expect("anchor maps");
        view.begin_selection(start, false);
        view.sel_end = Some(view.input.len());

        let copied = view.selected_text();
        assert!(
            view.input.ends_with(&copied),
            "a tail selection must copy the actual tail, got {copied:?}"
        );
        assert!(
            !copied.is_empty(),
            "a tail drag must not collapse to an empty copy"
        );
        assert_eq!(
            view.expand_pasted_text(&copied),
            copied,
            "no placeholders in this draft: copy must pass through unchanged"
        );

        // The inverted direction (drag up) yields the same text.
        view.begin_selection(view.input.len(), false);
        view.sel_end = Some(start);
        assert_eq!(
            view.selected_text(),
            copied,
            "drag direction must not matter"
        );
    }

    #[test]
    fn selection_drag_across_a_pasted_placeholder_copies_the_expanded_text() {
        // Regression: a selection spanning a compressed-paste placeholder
        // must copy the EXPANDED text and never panic on the byte→char
        // conversion of the virtual-text range.
        let mut view = PromptView::new();
        view.handle_paste("primeira linha\nsegunda linha\nterceira linha");
        assert_eq!(view.input, "[Pasted ~3 lines]");
        view.type_char(' ');
        view.type_char('f');
        view.type_char('i');
        view.type_char('m');

        // Full-range drag: selection covers the placeholder + typed tail.
        view.begin_selection(0, false);
        view.sel_end = Some(view.input.len());
        let copied = view.selected_text();
        assert_eq!(
            copied, "primeira linha\nsegunda linha\nterceira linha fim",
            "the copy must expand the placeholder to the real content"
        );

        // A drag anchored at the TAIL (end → start, like grabbing the end of
        // the prompt and pulling back over the placeholder).
        view.begin_selection(view.input.len(), false);
        view.sel_end = Some(0);
        assert_eq!(view.selected_text(), copied);
    }

    /// Map every rendered prompt glyph cell to its byte offset in `input`:
    /// `(x, y, byte)`. Uses the same cumulative line tracking as the render
    /// (each wrapped line is a contiguous slice of `input`), so the test can
    /// assert a style against the exact draft byte under the cell.
    fn prompt_cells_by_byte(view: &PromptView, area: Rect) -> Vec<(u16, u16, usize)> {
        let text_w = area.width.saturating_sub(6) as usize;
        let lines = PromptView::wrapped_lines(&view.input, text_w);
        let x_off = area.x + 3;
        let mut cells = Vec::new();
        let mut line_byte_start = 0usize;
        for (i, line) in lines.iter().enumerate() {
            let y = area.y + 1 + i as u16;
            for (within, _) in line.char_indices() {
                let byte = line_byte_start + within;
                let col = view.input[line_byte_start..=byte].chars().count() - 1;
                cells.push((x_off + col as u16, y, byte));
            }
            line_byte_start += line.len();
        }
        assert_eq!(line_byte_start, view.input.len(), "lines cover the input");
        cells
    }

    #[test]
    fn paste_placeholder_color_stays_inside_the_placeholder() {
        // Regression: the `[Pasted ~N lines]` placeholder's secondary color
        // leaked into the surrounding text - the paint decision was made per
        // WRAPPED LINE, so any line that merely overlapped the placeholder
        // (including a line sharing it with ordinary text typed after it)
        // was painted entirely in the placeholder color.
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let state = AppState::new();

        // Ordinary text BEFORE the paste (cursor at the end), the placeholder
        // itself, then more ordinary text typed after it: both neighbors sit
        // on the placeholder's own visual line.
        let mut view = PromptView::new();
        for ch in "head ".chars() {
            view.type_char(ch);
        }
        view.handle_paste("linha um\nlinha dois\nlinha três");
        for ch in " tail".chars() {
            view.type_char(ch);
        }
        let placeholder = "[Pasted ~3 lines]";
        let ph_start = view.input.find(placeholder).unwrap();
        let ph_end = ph_start + placeholder.len();
        assert_eq!(
            &view.input[ph_start..ph_end],
            placeholder,
            "the placeholder sits mid-draft"
        );

        let area = Rect::new(0, 0, 80, 10);
        let mut buf = Buffer::empty(area);
        view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "",
            "",
            None,
            false,
            None,
            None,
        );

        let secondary = rgba_color(theme.secondary);
        let text_fg = rgba_color(theme.text);
        for (x, y, byte) in prompt_cells_by_byte(&view, area) {
            let cell = &buf[(x, y)];
            let want = if (ph_start..ph_end).contains(&byte) {
                secondary
            } else {
                text_fg
            };
            assert_eq!(
                cell.fg, want,
                "byte {byte} (cell {x},{y}) must wear the color of its own segment"
            );
        }
    }

    #[test]
    fn paste_placeholder_color_does_not_leak_to_wrapped_neighbors() {
        // Regression (second half): the leak also crossed WRAPPED lines -
        // when the line holding the placeholder wrapped, the continuation
        // line inherited the paste color because the decision was a per-line
        // overlap test.
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let state = AppState::new();

        // A narrow box forces the run of x's after the placeholder to wrap:
        // the placeholder's line holds its tail and the next line is
        // ordinary text entirely.
        let mut view = PromptView::new();
        view.handle_paste("linha um\nlinha dois\nlinha três");
        for _ in 0..24 {
            view.type_char('x');
        }
        assert!(view.input.starts_with("[Pasted ~3 lines]"));

        let area = Rect::new(0, 0, 40, 10);
        let mut buf = Buffer::empty(area);
        view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "",
            "",
            None,
            false,
            None,
            None,
        );

        let placeholder = "[Pasted ~3 lines]";
        let ph_start = 0usize;
        let ph_end = placeholder.len();
        let secondary = rgba_color(theme.secondary);
        let text_fg = rgba_color(theme.text);

        // The draft must actually wrap (otherwise the test proves nothing).
        let text_w = area.width.saturating_sub(6) as usize;
        assert!(
            PromptView::wrapped_lines(&view.input, text_w).len() > 1,
            "the draft must wrap for this regression to be exercised"
        );

        for (x, y, byte) in prompt_cells_by_byte(&view, area) {
            let cell = &buf[(x, y)];
            let want = if (ph_start..ph_end).contains(&byte) {
                secondary
            } else {
                text_fg
            };
            assert_eq!(
                cell.fg, want,
                "byte {byte} (cell {x},{y}) must wear the color of its own segment"
            );
        }
    }

    #[cfg(feature = "listen")]
    #[test]
    fn dictation_spinner_sits_to_the_right_of_the_mic_hitbox() {
        use crate::component::spinner::SpinnerState;
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let state = AppState::new();
        let mut view = PromptView::new();
        let frame = SpinnerState::new().current_char();
        view.set_voice_state(false, Some(frame));
        let area = Rect::new(0, 0, 80, 10);
        let mut buf = Buffer::empty(area);
        view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "provider",
            "model",
            None,
            false,
            None,
            None,
        );
        let button = view.voice_button_rect.unwrap();
        let spinner_x = button.right() + 1;
        assert_eq!(buf[(spinner_x, button.y)].symbol(), frame.to_string());
        assert!(!view.voice_button_at(spinner_x, button.y));
    }

    #[test]
    fn correction_selection_uses_the_theme_accent_background() {
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let state = AppState::new();
        let mut view = PromptView::new();
        view.input = "abc".into();
        view.cursor_pos = view.input.len();
        view.begin_selection(0, true);
        view.sel_end = Some(view.input.len());

        let area = Rect::new(0, 0, 80, 10);
        let mut buf = Buffer::empty(area);
        view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "",
            "",
            None,
            false,
            None,
            None,
        );

        // Prompt text starts three columns inside the left border.
        assert_eq!(buf[(3, 1)].bg, rgba_color(theme.accent));
    }

    #[test]
    fn lsp_segment_paints_the_font_not_the_background() {
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let servers = vec![
            "rust-analyzer".to_string(),
            "some-future-server".to_string(),
        ];
        let area = Rect::new(0, 0, 40, 1);
        let mut buf = Buffer::empty(area);
        let end = draw_lsp_segment(&mut buf, true, &servers, 0, 0, 40, &theme);

        // "◈ " (2) + "Rust " (5) + "some-future-server " (19): unknown
        // servers keep their raw name, single spaces throughout.
        assert_eq!(end, 26);
        let text: String = (0..end).map(|x| buf[(x, 0)].symbol().to_string()).collect();
        assert_eq!(text, "◈ Rust some-future-server ");

        // The `◈` marker is bold, muted, with no background fill.
        for x in 0..2 {
            let cell = &buf[(x, 0)];
            assert!(
                cell.modifier.contains(Modifier::BOLD),
                "label cell {x} must be bold"
            );
            assert_eq!(cell.fg, rgba_color(theme.text_muted));
            assert_eq!(cell.bg, Color::Reset, "label must not fill the background");
        }

        // A known server paints the FONT in its logo color, italic, no fill.
        let (_, rust) = lsp_colors::lsp_tag("rust-analyzer").expect("rust mapped");
        let cell = &buf[(2, 0)];
        assert_eq!(cell.symbol(), "R");
        assert_eq!(cell.fg, rgba_color(rust));
        assert!(
            cell.modifier.contains(Modifier::ITALIC),
            "server tag must be italic"
        );
        assert_eq!(cell.bg, Color::Reset, "tag must not fill the background");

        // An unknown server keeps its raw name in the primary color - also
        // italic, also font-only.
        let cell = &buf[(7, 0)];
        assert_eq!(cell.symbol(), "s");
        assert_eq!(cell.fg, rgba_color(theme.primary));
        assert!(
            cell.modifier.contains(Modifier::ITALIC),
            "unknown server tag must be italic too"
        );
        assert_eq!(cell.bg, Color::Reset, "tag must not fill the background");
    }

    #[test]
    fn lsp_segment_without_servers_shows_the_bare_label() {
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let area = Rect::new(0, 0, 40, 1);
        let mut buf = Buffer::empty(area);
        let end = draw_lsp_segment(&mut buf, true, &[], 0, 0, 40, &theme);

        // Bare `LSP ` with no chevron and no tags.
        assert_eq!(end, 4);
        let text: String = (0..4).map(|x| buf[(x, 0)].symbol().to_string()).collect();
        assert_eq!(text, "LSP ");
    }

    #[test]
    fn lsp_segment_disabled_stays_muted_and_not_bold() {
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let area = Rect::new(0, 0, 40, 1);
        let mut buf = Buffer::empty(area);
        let end = draw_lsp_segment(&mut buf, false, &[], 0, 0, 40, &theme);

        assert_eq!(end, "LSP disabled".chars().count() as u16);
        let cell = &buf[(0, 0)];
        assert_eq!(cell.fg, rgba_color(theme.text_muted));
        assert!(
            !cell.modifier.contains(Modifier::BOLD),
            "`disabled` keeps the plain muted style"
        );
    }

    #[test]
    fn cap_fill_skips_transparent_element_but_keeps_opaque_blend() {
        use crate::theme::ThemeRegistry;

        let registry = ThemeRegistry::new();
        // Transparent theme (`orng`): background_element has alpha 0, so the
        // cap `▀` band must NOT be painted - mirroring BoxRenderable's
        // "alpha 0 = no fill" rule. Painting it would render the glyph's
        // upper half in `Color::Reset` (terminal default, typically white).
        let orng = registry.get("orng").expect("orng theme registered");
        let state = AppState::new();

        let area = Rect::new(0, 0, 80, 10);
        // input_area.y + input_h (one content line) = cap row.
        let cap_y = BASE_H + 1 + AGENT_H;

        let mut transparent_view = PromptView::new();
        let mut buf = Buffer::empty(area);
        transparent_view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            orng,
            &AgentColors::from_theme(orng),
            &[],
            SystemTime::now(),
            "",
            "",
            None,
            false,
            None,
            None,
        );
        for x in 1..area.right() - 1 {
            let cell = &buf[(x, cap_y)];
            assert_ne!(
                cell.symbol(),
                "\u{2580}",
                "cap row on a transparent theme must stay glyph-free (x={x})"
            );
        }

        // Opaque themes keep the visual intent: the `▀` blend band is still
        // painted as the smooth gradient between box fill and background.
        let morpheus = registry.default_theme();
        let mut opaque_view = PromptView::new();
        let mut buf = Buffer::empty(area);
        opaque_view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            morpheus,
            &AgentColors::from_theme(morpheus),
            &[],
            SystemTime::now(),
            "",
            "",
            None,
            false,
            None,
            None,
        );
        for x in 1..area.right() - 1 {
            let cell = &buf[(x, cap_y)];
            assert_eq!(
                cell.symbol(),
                "\u{2580}",
                "opaque themes must keep painting the blend band (x={x})"
            );
        }
    }

    #[test]
    fn control_band_stacks_on_the_box_with_its_own_rails_only() {
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let state = AppState::new();
        let mut view = PromptView::new();

        // Headroom for the band's FOCUSED height so it can be drawn.
        let area = Rect::new(0, CONTROL_BAND_FOCUS_H, 80, 10);
        let mut buf = Buffer::empty(Rect::new(0, 0, 80, CONTROL_BAND_FOCUS_H + 10));
        view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "",
            "",
            None,
            false,
            Some((area.x + CONTROL_BAND_INSET, area.y - 1)),
            None,
        );

        // The band is narrower than the box: its rails line up with the
        // box's text gutter (three columns in), not with the box's rails.
        let band_left = area.x + CONTROL_BAND_INSET;
        let band_right = area.x + area.width - CONTROL_BAND_INSET - 1;
        assert!(
            band_left > area.x && band_right < area.right() - 1,
            "the band must be narrower than the prompt box"
        );
        // Focused, it is as tall as `CONTROL_BAND_FOCUS_H`, ending where the
        // box begins, and its fill is the box's, one whisper darker.
        let box_fill = buf[(area.x + 1, area.y)].bg;
        for y in area.y - CONTROL_BAND_FOCUS_H..area.y {
            assert_eq!(buf[(band_left, y)].symbol(), "│", "left rail at y={y}");
            assert_eq!(buf[(band_right, y)].symbol(), "│", "right rail at y={y}");
            assert_eq!(
                buf[(band_left + 1, y)].bg,
                rgba_color(control_band_fill(&theme)),
                "band fill at y={y}"
            );
            // No border CHARACTERS of its own: the box's wall chrome only.
            for x in band_left..=band_right {
                let glyph = buf[(x, y)].symbol();
                assert!(
                    !matches!(glyph, "╭" | "╮" | "─" | "╵" | "┌" | "┐"),
                    "the band must not draw a border of its own (x={x}, y={y})"
                );
            }
        }
        assert_ne!(
            buf[(band_left + 1, area.y - 1)].bg,
            box_fill,
            "the band's fill must separate from the box's"
        );
        // Columns outside the band are untouched (the box below spans wider).
        assert_eq!(buf[(area.x + 1, area.y - 1)].symbol(), " ");
        assert_eq!(buf[(area.right() - 2, area.y - 1)].symbol(), " ");

        // The controls ride the band's bottom row: `/models` reads as the
        // command it runs, and `correct` is the right-button gesture's
        // single-press twin.
        let controls_row = row_text(&buf, area.y - 1, area.width);
        // One gutter after the left rail, then the control's own padding.
        let models_x = (band_left + 1 + CONTROL_BAND_BUTTON_PAD * 2) as usize;
        assert!(
            controls_row.contains("/models"),
            "the band draws the /models control ({controls_row:?})"
        );
        assert!(
            controls_row.contains("correct"),
            "the band draws the correction control ({controls_row:?})"
        );
        assert!(
            controls_row.contains("shortcuts"),
            "the band draws the shortcuts control ({controls_row:?})"
        );
        let models_drawn: String = controls_row
            .chars()
            .skip(models_x)
            .take("/models".len())
            .collect();
        assert_eq!(
            models_drawn, "/models",
            "the control starts one gutter inside the band's left rail"
        );
        // Each control is hit-tested at its own rect, in order.
        for (control, rect) in control_band_button_rects(area).into_iter().flatten() {
            assert_eq!(
                control_band_button_at(area, rect.x, rect.y),
                Some(control),
                "the control at x={} is {:?}",
                rect.x,
                control
            );
        }
        assert_eq!(
            control_band_button_at(area, band_left + 2, area.y - 2),
            None,
            "the band's extra hover row belongs to no control"
        );

        // Resting (the cursor is elsewhere), it is one row shorter.
        let resting_y = CONTROL_BAND_FOCUS_H;
        let resting_area = Rect::new(0, resting_y, 80, 10);
        let mut resting = Buffer::empty(Rect::new(0, 0, 80, resting_y + 10));
        view.render(
            &mut resting,
            resting_area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "",
            "",
            None,
            false,
            None,
            None,
        );
        for y in resting_area.y - CONTROL_BAND_H..resting_area.y {
            assert_eq!(resting[(band_left, y)].symbol(), "│", "resting rail y={y}");
        }
        assert_eq!(
            resting[(band_left, resting_area.y - CONTROL_BAND_H - 1)].symbol(),
            " ",
            "the resting band must stop one row above the focused one"
        );
        // At rest the band carries no controls at all.
        let resting_row = row_text(
            &resting,
            resting_area.y - CONTROL_BAND_H,
            resting_area.width,
        );
        assert!(
            !resting_row.contains("/models")
                && !resting_row.contains("correct")
                && !resting_row.contains("shortcuts"),
            "the resting band must draw no controls ({resting_row:?})"
        );

        // The box keeps its own geometry: its rails still sit on its edges.
        for y in area.y..area.y + 2 {
            assert_eq!(buf[(area.x, y)].symbol(), "│", "box rail at y={y}");
            assert_eq!(buf[(area.right() - 1, y)].symbol(), "│");
        }
    }

    #[test]
    fn ctrl_backspace_deletes_pasted_placeholder_atomically() {
        let mut view = PromptView::new();
        view.input = "hey ".into();
        view.cursor_pos = view.input.len();
        view.handle_paste("line one\nline two\nline three");
        assert_eq!(view.input, "hey [Pasted ~3 lines]");
        assert_eq!(view.pasted_parts.len(), 1);

        // Ctrl+Backspace (delete word before cursor) must remove the WHOLE
        // placeholder in one keystroke, leaving no orphan mapping behind.
        view.delete_word_before_cursor();
        assert_eq!(view.input, "hey ");
        assert_eq!(view.cursor_pos, "hey ".len());
        assert!(view.pasted_parts.is_empty());

        // Afterwards, only normal characters remain: repeated backspaces just
        // erase them one by one and never resurrect the pasted text.
        while !view.input.is_empty() {
            view.backspace();
        }
        assert!(view.input.is_empty());
        assert!(view.pasted_parts.is_empty());
        assert_eq!(view.expand_pasted_text(&view.input), "");
    }

    #[test]
    fn ctrl_backspace_inside_pasted_placeholder_removes_it_whole() {
        let mut view = PromptView::new();
        view.handle_paste("a\nb\nc");
        assert_eq!(view.input, "[Pasted ~3 lines]");

        // Move the cursor into the MIDDLE of the placeholder (as if the user
        // arrowed left a few times), then Ctrl+Backspace: the entire
        // placeholder must go, not just the characters left of the cursor.
        let mid = view.input.find("Pasted").unwrap() + "Pasted".len();
        view.cursor_pos = mid;
        view.delete_word_before_cursor();
        assert!(view.input.is_empty());
        assert!(view.pasted_parts.is_empty());
        assert_eq!(view.cursor_pos, 0);
    }

    #[test]
    fn ctrl_backspace_keeps_word_before_a_pasted_placeholder_intact() {
        let mut view = PromptView::new();
        view.input = "alpha beta ".into();
        view.cursor_pos = view.input.len();
        view.handle_paste("x\ny\nz");
        assert_eq!(view.input, "alpha beta [Pasted ~3 lines]");

        // One Ctrl+Backspace deletes only the placeholder; the earlier words
        // stay untouched (each subsequent press deletes one word at a time).
        view.delete_word_before_cursor();
        assert_eq!(view.input, "alpha beta ");
        assert!(view.pasted_parts.is_empty());

        view.delete_word_before_cursor();
        assert_eq!(view.input, "alpha ");
    }

    /// Read one buffer row as a plain string (glyphs only).
    fn row_text(buf: &Buffer, y: u16, width: u16) -> String {
        (0..width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    }

    #[test]
    fn agents_pane_badge_adds_brand_name_model_and_reasoning() {
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let state = AppState::new();
        let mut view = PromptView::new();
        view.input = "abc".into();
        view.cursor_pos = view.input.len();
        // The header's own sweep, resolved like the caller does.
        let name_styles =
            crate::routes::session::agents_split::brand_name_styles("Kilo", &theme, true);

        let area = Rect::new(0, 0, 80, 10);
        let mut buf = Buffer::empty(area);
        view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "openrouter",
            "deepseek-ai/deepseek-v4",
            Some("high"),
            false,
            None,
            Some(PanePromptInfo {
                name: "Kilo",
                name_styles: &name_styles,
                model: "kilo/nvidia/nemotron-3-ultra-550b-a55b:free",
                model_label: Some("Nemotron free"),
                provider: "nvidia",
                provider_label: Some("Nvidia"),
                reasoning: Some("high"),
            }),
        );

        // One content line: the label row sits at BASE_H + 1.
        let row = row_text(&buf, BASE_H + 1, area.width);
        assert!(row.contains("Build"), "the mode label stays: {row:?}");
        assert!(
            row.contains("Kilo"),
            "brand name leads the right side: {row:?}"
        );
        assert!(row.contains("Nvidia"), "provider shows when known: {row:?}");
        assert!(
            row.contains("Nemotron free"),
            "human model label wins over the id: {row:?}"
        );
        assert!(row.contains("high"), "reasoning level: {row:?}");
        assert!(
            !row.contains("openrouter") && !row.contains("deepseek"),
            "the pane replaces the gateway triple: {row:?}"
        );
        // Per-glyph sweep, header-identical: every badge glyph wears
        // its own sweep style over the row fill (`find` is byte-based;
        // the leading `│` is 3 bytes, so recount in chars for the cell).
        let byte = row.find("Kilo").expect("brand name on the row");
        let start = row[..byte].chars().count() as u16;
        for (i, ch) in "Kilo".chars().enumerate() {
            let cell = &buf[(start + i as u16, BASE_H + 1)];
            assert_eq!(cell.symbol().to_string(), ch.to_string());
            assert_eq!(
                cell.fg,
                name_styles[i].fg.unwrap(),
                "glyph {i} wears the header sweep"
            );
        }
    }

    #[test]
    fn agents_pane_badge_before_first_report_shows_only_the_brand_name() {
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let state = AppState::new();
        let mut view = PromptView::new();
        view.input = "abc".into();
        view.cursor_pos = view.input.len();
        let name_styles =
            crate::routes::session::agents_split::brand_name_styles("Kilo", &theme, true);

        let area = Rect::new(0, 0, 80, 10);
        let mut buf = Buffer::empty(area);
        view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "openrouter",
            "deepseek-ai/deepseek-v4",
            Some("high"),
            false,
            None,
            Some(PanePromptInfo {
                name: "Kilo",
                name_styles: &name_styles,
                model: "",
                model_label: None,
                provider: "",
                provider_label: None,
                reasoning: None,
            }),
        );

        let row = row_text(&buf, BASE_H + 1, area.width);
        assert!(row.contains("Build"), "the mode label stays: {row:?}");
        assert!(
            row.contains("Kilo"),
            "brand name still marks the target: {row:?}"
        );
        assert!(
            !row.contains("openrouter") && !row.contains("deepseek") && !row.contains("high"),
            "nothing served yet, nothing shown: {row:?}"
        );
    }

    /// With a pane's slash menu open the footer points back to the main
    /// agent's menu; without it the footer keeps its normal hint.
    #[test]
    fn agent_slash_menu_footer_points_back_to_the_main_agent() {
        use crate::theme::ThemeRegistry;

        let theme = ThemeRegistry::new().default_theme().clone();
        let state = AppState::new();
        let mut view = PromptView::new();
        view.input = "/".into();
        view.cursor_pos = 1;

        let area = Rect::new(0, 0, 80, 10);
        let footer_y = BASE_H + 1 + AGENT_H + CAP_H;

        let mut buf = Buffer::empty(area);
        view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "openrouter",
            "deepseek-ai/deepseek-v4",
            Some("high"),
            false,
            None,
            None,
        );
        let plain = row_text(&buf, footer_y, area.width);
        assert!(
            !plain.contains("alt+0"),
            "no pane menu hint without a focused pane's menu: {plain:?}"
        );

        let mut buf = Buffer::empty(area);
        view.render(
            &mut buf,
            area,
            &state,
            state.mode,
            &theme,
            &AgentColors::from_theme(&theme),
            &[],
            SystemTime::now(),
            "openrouter",
            "deepseek-ai/deepseek-v4",
            Some("high"),
            true,
            None,
            None,
        );
        let hint = row_text(&buf, footer_y, area.width);
        assert!(
            hint.contains("alt+0 main agent"),
            "the pane menu advertises the way back: {hint:?}"
        );
    }
}
