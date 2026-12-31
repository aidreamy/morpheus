use std::collections::BTreeMap;
use std::time::SystemTime;

use ratatui::buffer::{Buffer, CellDiffOption};
use ratatui::layout::{Position, Rect};
use ratatui::style::{Color, Modifier, Style};

use morpheus::ModelEntry;
use morpheus_tui::core::lib::rgba::RGBA;
use morpheus_tui::core::lib::unicode_util::{
    graphemes_with_width, str_display_width, word_wrap_spans,
};
use morpheus_tui::core::renderable::Renderable;
use morpheus_tui::core::renderables::r#box::BoxRenderable;
use morpheus_tui::core::types::{MouseButton, MouseEvent, MouseEventType};

use crate::component::cursor::{Cursor, paint_cursor_cell};
use crate::component::list_dialog::{self, FilterState, ListRow, MouseHit};
use crate::component::spinner::SpinnerState;
use crate::theme::{Theme, rgba_color};
use crate::ui::station_list;
use crate::ui::voice_list;
use crate::util::draw::draw_text_line_compact;
use crate::util::field_selection::DragSelection;

/// Hint drawn next to the spinner while the ModelList waits on the
/// background API fetch started by `open_model_dialog`.
const MODEL_LIST_LOADING_HINT: &str = "Loading models";

/// Paint the dialog surface: fill the rect with spaces on `bg`, strip every
/// modifier (a dialog is a clean slate - no lingering bold/underline from
/// whatever was underneath) and opt every cell out of the diff pipeline so
/// the frame is redrawn as a unit.
fn clear_dialog_surface(buf: &mut Buffer, area: Rect, bg: Color) {
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char(' ');
                cell.set_style(Style::default().bg(bg).remove_modifier(Modifier::all()));
                // `set_style` only merges colors, so the previous frame's
                // foreground survives a clear. Reset it explicitly: the
                // shortcuts selection inverts fg/bg and would otherwise turn
                // the stale foreground into a visible background block.
                cell.set_fg(Color::Reset);
                cell.set_diff_option(CellDiffOption::None);
            }
        }
    }
}

/// Rounded dialog frame: `─` top/bottom edges, `│` side edges and `╭ ╮ ╰ ╯`
/// corners in `border_color`. Everything one cell inside `area`.
fn draw_rounded_border(buf: &mut Buffer, area: Rect, border_color: Color) {
    let max_x = area.x + area.width - 1;
    let max_y = area.y + area.height - 1;

    for x in (area.x + 1)..max_x {
        for y in [area.y, max_y] {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char('\u{2500}');
                cell.set_style(Style::default().fg(border_color));
            }
        }
    }

    for y in (area.y + 1)..max_y {
        for x in [area.x, max_x] {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_char('\u{2502}');
                cell.set_style(Style::default().fg(border_color));
            }
        }
    }

    let corners = [
        (area.x, area.y, '\u{256D}'),
        (max_x, area.y, '\u{256E}'),
        (area.x, max_y, '\u{2570}'),
        (max_x, max_y, '\u{256F}'),
    ];
    for (cx, cy, ch) in corners {
        if let Some(cell) = buf.cell_mut((cx, cy)) {
            cell.set_char(ch);
            cell.set_style(Style::default().fg(border_color));
        }
    }
}

/// Whether a model entry matches the `/models` search filter: the filter
/// matches either the model name or its provider, so searching e.g.
/// `openrouter` isolates the whole OpenRouter group instead of only models
/// literally containing "openrouter" in their name.
pub(crate) use morpheus::models::matches_filter as model_entry_matches_filter;

/// Only `options` rows matching the shared list-dialog filter (case-
/// insensitive `contains` over name and value id - the model picker's
/// convention). The AgentConfigList render arm uses this; the mouse arm
/// and the keyboard handler re-derive the SAME rows through it, so the
/// painted list, the hit-test and the Enter target can never drift.
pub(crate) fn filter_matches(options: &[(String, String)], filter: &str) -> Vec<(String, String)> {
    options
        .iter()
        .filter(|(value, name)| {
            // The component's shared convention, applied per field: a value
            // matches when either its id or its display name contains the
            // filter.
            list_dialog::matches_filter(filter, value) || list_dialog::matches_filter(filter, name)
        })
        .cloned()
        .collect()
}

/// Rows for the Shortcuts dialog. A `Header` is a scope title rendered full
/// width; a `Key` is a (`key_combo`, description) pair. Global shortcuts
/// (usable anywhere) appear first without a scope title.
enum ShortcutLine {
    Gap,
    Header(&'static str),
    Key(&'static str, &'static str),
}

/// Only non-obvious compound shortcuts - basic nav/enter/esc are excluded
const SHORTCUTS: &[ShortcutLine] = &[
    ShortcutLine::Key("Ctrl+K", "Show/hide keyboard shortcuts"),
    ShortcutLine::Key("Ctrl+B", "Toggle left panel"),
    ShortcutLine::Key("Ctrl+P", "Toggle right panel"),
    ShortcutLine::Key(
        "Ctrl+C",
        "Copy selection / clear prompt (focused) / Quit morpheus?",
    ),
    ShortcutLine::Key("Ctrl+T", "Toggle thinking (show/hide reasoning)"),
    ShortcutLine::Key(
        "Ctrl+D",
        "Toggle tool details (main chat) / hide focused pane (/agents)",
    ),
    ShortcutLine::Key("Ctrl+E", "Toggle diagnostics (show/hide LSP findings)"),
    ShortcutLine::Key("Ctrl+G", "Toggle generic tool output"),
    ShortcutLine::Key("Ctrl+R", "Cycle reasoning effort (low/medium/high)"),
    ShortcutLine::Gap,
    ShortcutLine::Header("Session"),
    ShortcutLine::Key("Tab / Ctrl+I", "Cycle mode (Build/Ask/Yolo/Command)"),
    ShortcutLine::Key("Ctrl+\u{2191}/\u{2193}", "Prompt history"),
    ShortcutLine::Key("Ctrl+Z", "Undo prompt edit / revert correction"),
    ShortcutLine::Key("Ctrl+Y", "Redo prompt edit / reapply correction"),
    ShortcutLine::Key("Ctrl+J", "Insert newline in prompt (Enter sends)"),
    ShortcutLine::Key("Ctrl+W", "Delete word before cursor"),
    ShortcutLine::Gap,
    ShortcutLine::Header("Issues"),
    ShortcutLine::Key("Ctrl+H", "Show help for the focused metric card"),
    ShortcutLine::Gap,
    ShortcutLine::Header("Agent panes (/agents)"),
    ShortcutLine::Key("Ctrl+X", "Interrupt focused agent pane"),
    ShortcutLine::Key("Ctrl+O", "Zoom focused pane (Esc or repeat restores)"),
    ShortcutLine::Key("Alt+0..9", "Focus pane 1..9 / 0 = MAIN agent"),
    ShortcutLine::Gap,
    ShortcutLine::Header("Left panel"),
    ShortcutLine::Key("Ctrl+U", "Usage dashboard"),
    ShortcutLine::Key("Ctrl+S", "Session history"),
    ShortcutLine::Key("Ctrl+F", "File explorer"),
    ShortcutLine::Key("Tab", "Cycle dashboard period (Shift+Tab back)"),
    ShortcutLine::Gap,
    ShortcutLine::Header("Right panel"),
    ShortcutLine::Key("\u{2190}/\u{2192}", "Step panel history (focused slot)"),
    ShortcutLine::Key("Shift+B / Shift+N", "Cycle agent queue (panel focused)"),
    ShortcutLine::Key("Ctrl+Alt+L", "Toggle subagent list (cursor on section)"),
    ShortcutLine::Key("F1", "Maximize Subagent section"),
    ShortcutLine::Key("F2", "Maximize Bash section"),
    ShortcutLine::Key("F3", "Maximize TODO section"),
    ShortcutLine::Key("F4", "Restore mixed view"),
];

/// Geometry of the shortcuts overlay, derived from its own rows: the widest
/// key + description pair drives the width, so adding a shortcut never
/// requires retuning hardcoded sizes. Two padding columns sit on each side
/// of the content, and the key column fits the longest binding plus one gap
/// column before the descriptions.
struct ShortcutsLayout {
    dialog_x: u16,
    dialog_y: u16,
    dialog_w: u16,
    dialog_h: u16,
    max_visible: usize,
    key_col: u16,
}

fn shortcuts_layout(area: Rect) -> ShortcutsLayout {
    let key_col = SHORTCUTS
        .iter()
        .filter_map(|e| match e {
            ShortcutLine::Key(k, _) => Some(k.chars().count()),
            _ => None,
        })
        .max()
        .unwrap_or(0) as u16;

    let content_w = SHORTCUTS
        .iter()
        .map(|e| match e {
            ShortcutLine::Gap => 0,
            ShortcutLine::Header(t) => t.chars().count() as u16,
            ShortcutLine::Key(_, d) => key_col + 1 + d.chars().count() as u16,
        })
        .max()
        .unwrap_or(0);

    // 2 padding columns each side; keep the title band unclipped.
    let dialog_w = (content_w + 4)
        .max(24)
        .min(area.width.saturating_sub(6))
        .max(10);

    let max_visible = shortcuts_max_visible(area);
    let list_h = max_visible as u16;
    // Title row + gap row + list rows + padding top/bottom (no border).
    let dialog_h = 1 + 1 + list_h + 2;
    let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;
    let dialog_y = area.y + area.height.saturating_sub(dialog_h) / 2;
    ShortcutsLayout {
        dialog_x,
        dialog_y,
        dialog_w,
        dialog_h,
        max_visible,
        key_col,
    }
}

/// Visible list rows of the Shortcuts overlay for the given frame size -
/// the single definition used by both the layout and the scroll bounds.
fn shortcuts_max_visible(area: Rect) -> usize {
    (area.height.saturating_sub(4) as usize)
        .min(SHORTCUTS.len())
        .max(1)
        .clamp(1, 20)
}

/// Upper scroll bound for the Shortcuts overlay: how many list rows exist
/// beyond what fits on screen. Key handlers must clamp against this - the
/// render clamps only its own local view (it receives the dialog by shared
/// reference and cannot write the value back), so an unbounded scroll keeps
/// climbing past it and the subsequent scroll-up sits "dead" on screen
/// until the raw value crawls back under this ceiling.
pub fn shortcuts_max_scroll(area: Rect) -> usize {
    SHORTCUTS.len().saturating_sub(shortcuts_max_visible(area))
}

/// The copy document of the Shortcuts overlay: every row as the renderer
/// draws it, clipped to `width` chars. The key column is padded to
/// `key_col` and followed by one gap column, so a document column maps to
/// the same screen column (`dialog_x + 2 + column`) on headers and key rows
/// alike. Gaps stay empty rows to preserve line boundaries.
fn shortcuts_copy_rows(key_col: u16, width: u16) -> Vec<String> {
    let width = width as usize;
    SHORTCUTS
        .iter()
        .map(|line| match line {
            ShortcutLine::Gap => String::new(),
            ShortcutLine::Header(title) => title.chars().take(width).collect(),
            ShortcutLine::Key(key, desc) => {
                let mut row = String::new();
                let key_len = key.chars().count();
                row.extend(key.chars().take(key_col as usize));
                row.extend(std::iter::repeat_n(
                    ' ',
                    (key_col as usize).saturating_sub(key_len),
                ));
                row.push(' ');
                row.extend(desc.chars());
                row.chars().take(width).collect()
            }
        })
        .collect()
}

/// Resolve the copy-document char offset for a pointer cell. `clamp_y`
/// clamps rows outside the visible list to its first/last row - the drag
/// auto-scroll retargets the focus to whatever row is revealed at the edge.
fn shortcuts_doc_offset_at(
    layout: &ShortcutsLayout,
    rows: &[String],
    scroll: usize,
    x: u16,
    y: u16,
    width: u16,
    clamp_y: bool,
) -> Option<usize> {
    let list_top = layout.dialog_y + 3;
    let visible = layout.max_visible.min(rows.len().saturating_sub(scroll));
    if visible == 0 {
        return None;
    }
    let row_index = if y < list_top {
        if !clamp_y {
            return None;
        }
        scroll
    } else if y >= list_top.saturating_add(visible as u16) {
        if !clamp_y {
            return None;
        }
        scroll + visible - 1
    } else {
        scroll + (y - list_top) as usize
    };
    let row = rows.get(row_index)?;
    let len = row.chars().count();
    let content_x = layout.dialog_x + 2;
    let col = (x as i32 - i32::from(content_x))
        .clamp(0, i32::from(width))
        .min(len as i32) as usize;
    let before: usize = rows
        .iter()
        .take(row_index)
        .map(|r| r.chars().count())
        .sum();
    Some(before + col)
}

/// Drag auto-scroll direction for a pointer row: above the visible list
/// scrolls up, below it scrolls down, inside it stays still.
pub fn shortcuts_auto_scroll_direction(area: Rect, y: u16) -> i32 {
    let layout = shortcuts_layout(area);
    let list_top = layout.dialog_y + 3;
    let list_bottom = list_top.saturating_add(layout.max_visible as u16);
    if y < list_top {
        -1
    } else if y >= list_bottom {
        1
    } else {
        0
    }
}

const KEY_CHOICE_GAP: u16 = 4;

fn provider_key_choice_layout(area: Rect, provider: &str) -> (Rect, String, [&'static str; 2]) {
    let (message, actions) = if provider == crate::routes::issues::GITHUB_DEVICE_SIGN_IN {
        (
            "A GitHub account is saved".into(),
            ["Disconnect", "Sign in again"],
        )
    } else {
        (
            format!("An API key is already saved for {provider}"),
            ["Forget key", "Overwrite key"],
        )
    };
    let width = (key_choice_width(actions) + 8)
        .max(message.len() as u16 + 6)
        .max(34)
        .min(area.width.saturating_sub(4))
        .max(16);
    let height = 7;
    let rect = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    );
    (rect, message, actions)
}

fn key_choice_width(actions: [&str; 2]) -> u16 {
    actions[0].len() as u16 + KEY_CHOICE_GAP + actions[1].len() as u16
}

/// Message and option row of the [`DialogType::ProviderKeyChoice`] box,
/// drawn inside the border the caller already painted (message at +2,
/// "Forget key" / "Overwrite key" side by side at +4 - the selected option
/// gets the primary color and bold, the other stays muted).
#[allow(clippy::too_many_arguments)]
fn draw_provider_key_choice_content(
    buf: &mut Buffer,
    theme: &Theme,
    selected: usize,
    message: &str,
    dialog_x: u16,
    dialog_y: u16,
    dialog_w: u16,
    opts_total: u16,
    opt_forget: &str,
    opt_overwrite: &str,
    gap: u16,
) {
    let msg_x = dialog_x + (dialog_w.saturating_sub(message.len() as u16)) / 2;
    draw_text_line_compact(
        buf,
        message,
        msg_x,
        dialog_y + 2,
        dialog_w.saturating_sub(2),
        Style::default().fg(rgba_color(theme.text)),
    );

    let opts_x = dialog_x + dialog_w.saturating_sub(opts_total) / 2;
    let opts_y = dialog_y + 4;

    let forget_style = if selected == 0 {
        Style::default()
            .fg(rgba_color(theme.primary))
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(rgba_color(theme.text_muted))
    };
    draw_text_line_compact(
        buf,
        opt_forget,
        opts_x,
        opts_y,
        opt_forget.len() as u16,
        forget_style,
    );

    let overwrite_style = if selected == 1 {
        Style::default()
            .fg(rgba_color(theme.primary))
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(rgba_color(theme.text_muted))
    };
    draw_text_line_compact(
        buf,
        opt_overwrite,
        opts_x + opt_forget.len() as u16 + gap,
        opts_y,
        opt_overwrite.len() as u16,
        overwrite_style,
    );
}

/// Borderless text prompt panel: bold title with an "esc" hint on the first
/// content row, the input line with the blinking cursor, and an "enter
/// submit" hint at the bottom - one blank padding row above and below.
fn render_rename_session_dialog(
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
    now: SystemTime,
    cursor: &Cursor,
    input: &str,
    cursor_pos: usize,
) {
    let dialog_w = 50u16.min(area.width.saturating_sub(8)).max(30);
    let dialog_h = 8; // 1 padding + header + gap + input + gap + hint + 1 padding
    let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;
    let dialog_y = area.y + area.height.saturating_sub(dialog_h) / 2;

    // Solid background panel - the same color as the history sidebar, a bare
    // floating surface with no border characters.
    let bg_color = rgba_color(theme.background_panel);
    clear_dialog_surface(
        buf,
        Rect::new(dialog_x, dialog_y, dialog_w, dialog_h),
        bg_color,
    );

    let content_x = dialog_x + 2;
    let content_w = dialog_w.saturating_sub(4);

    // Header row (below the top padding): bold title left, muted "esc" right.
    let header_y = dialog_y + 1;
    draw_text_line_compact(
        buf,
        "Rename Session",
        content_x,
        header_y,
        content_w,
        Style::default()
            .fg(rgba_color(theme.text))
            .add_modifier(Modifier::BOLD),
    );
    let esc_hint = "esc";
    draw_text_line_compact(
        buf,
        esc_hint,
        dialog_x + dialog_w - 2 - esc_hint.len() as u16,
        header_y,
        esc_hint.len() as u16,
        Style::default().fg(rgba_color(theme.text_muted)),
    );

    // Input row with the blinking block cursor, one blank row below the
    // header.
    let input_y = dialog_y + 3;
    let cursor_state = cursor.current_state(now);
    let display_chars: Vec<char> = input.chars().collect();
    for (i, ch) in display_chars.iter().enumerate() {
        let cx = content_x + i as u16;
        if cx >= content_x + content_w {
            break;
        }
        if let Some(cell) = buf.cell_mut((cx, input_y)) {
            cell.set_char(*ch);
            cell.set_style(Style::default().fg(rgba_color(theme.text)).bg(bg_color));
        }
    }
    let cursor_x = content_x + cursor_pos.min(input.len()) as u16;
    if cursor_x < content_x + content_w
        && let Some(cell) = buf.cell_mut((cursor_x, input_y))
    {
        // Transparent style: the glyph under the caret stays visible.
        paint_cursor_cell(
            cell,
            cursor_state,
            bg_color,
            rgba_color(theme.text),
            rgba_color(theme.text_muted),
        );
    }

    // Bottom hint row ("enter" highlighted + muted "submit"), one blank
    // padding row above the panel's bottom edge.
    let submit_y = dialog_y + dialog_h - 2;
    let enter_hint = "enter";
    draw_text_line_compact(
        buf,
        enter_hint,
        content_x,
        submit_y,
        content_w,
        Style::default().fg(rgba_color(theme.text)),
    );
    draw_text_line_compact(
        buf,
        " submit",
        content_x + enter_hint.len() as u16,
        submit_y,
        content_w.saturating_sub(enter_hint.len() as u16),
        Style::default().fg(rgba_color(theme.text_muted)),
    );
}

/// Width for the shared Confirm dialog: the classic hardcoded 30 is the
/// minimum, but the box grows to fit `message` (borders plus one cell of
/// padding on each side), capped to the available area width. A multi-line
/// message (`\n`) sizes the box to its LONGEST line, so a wrapped confirm
/// stays narrow instead of stretching to the combined length.
fn confirm_dialog_w(message: &str, area_width: u16) -> u16 {
    let longest = message
        .lines()
        .map(|line| line.chars().count() as u16)
        .max()
        .unwrap_or(0);
    let needed = longest + 4;
    30u16.max(needed).min(area_width.saturating_sub(4)).max(16)
}

/// Height of a Confirm box: the classic 7 rows for one/two message lines,
/// growing with the message when a caller supplies a longer explanation
/// (telemetry consent), so no line is dropped. Options sit on the row three
/// from the bottom border - the same position the 7-row box always used.
fn confirm_dialog_h(message: &str) -> u16 {
    let lines = message.lines().count().max(1) as u16;
    lines.saturating_add(5).max(7)
}

/// Row of the Yes/No options inside a Confirm box of height `dialog_h`.
fn confirm_options_y(dialog_y: u16, dialog_h: u16) -> u16 {
    dialog_y + dialog_h.saturating_sub(3)
}

/// Content-derived width for the agent config box (the `confirm_dialog_w`
/// convention): the longest value name - or the title - plus room for the
/// ● indicator and padding, floored at the compact-picker minimum and
/// clamped to the terminal. The mouse arm computes the SAME width, so the
/// hit-test always walks the frame the renderer painted.
pub(crate) fn agent_config_dialog_w(
    title: &str,
    subtitle: Option<&str>,
    options: &[(String, String)],
    area_width: u16,
) -> u16 {
    let longest = options
        .iter()
        .map(|(_, name)| name.chars().count() as u16)
        .map(|width| width.saturating_add(6))
        .chain(std::iter::once(
            (title.chars().count() as u16).saturating_add(12),
        ))
        .chain(subtitle.map(|text| (text.chars().count() as u16).saturating_add(8)))
        .max()
        .unwrap_or(0);
    28u16.max(longest).min(area_width.saturating_sub(4)).max(16)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum QueueAction {
    Edit,
    Remove,
    Copy,
}

pub(crate) fn queue_action_options() -> &'static [(QueueAction, &'static str, &'static str)] {
    use QueueAction::{Copy, Edit, Remove};
    &[
        (Edit, "Edit", "Load the message into the prompt"),
        (Remove, "Delete", "Remove it from the queue"),
        (Copy, "Copy", "Copy message text to clipboard"),
    ]
}

/// Phases of the [`DialogType::DeviceLogin`] sign-in, mirroring the
/// gateway offer box's Connecting → Authorizing progression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceLoginPhase {
    /// The background transaction is starting: no code yet - a spinner hint
    /// stands in for the input row.
    Connecting,
    /// The verification URL + user code arrived: the box shows them
    /// (drag-copyable) while the background poll runs.
    Authorizing { url: String, user_code: String },
}

/// The target of the Settings add-entry dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allowlist {
    GitHub,
    WhatsAppContacts,
    WhatsAppGroups,
}

impl Allowlist {
    /// Dialog title naming the list being edited.
    pub fn title(self) -> &'static str {
        match self {
            Self::GitHub => "Add GitHub identities",
            Self::WhatsAppContacts => "WhatsApp allowed contacts",
            Self::WhatsAppGroups => "WhatsApp allowed groups",
        }
    }

    /// An example of the identities accepted by this list.
    pub fn hint(self) -> &'static str {
        match self {
            Self::GitHub => "user:42, bot:99, app:101",
            Self::WhatsAppContacts => "e.g. +55 11 91234-5678, comma-separated",
            Self::WhatsAppGroups => "e.g. 120363012345678901@g.us, comma-separated",
        }
    }
}

/// What a [`DialogType::StationList`] confirm applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StationTarget {
    /// The current session/draft only (`/stations`).
    Session,
    /// The global default for new sessions (Settings → Servers).
    Default,
}

#[derive(Clone)]
pub enum DialogType {
    Alert {
        message: String,
    },
    /// Native provider diff for one message, shown in a scrollable box.
    DiffView {
        text: String,
        scroll: usize,
    },
    Confirm {
        message: String,
    },
    ThemeList {
        themes: Vec<String>,
        /// Palette fingerprint per theme, parallel to `themes`: the color
        /// chips rendered after each name as a preview of the theme.
        swatches: Vec<Vec<RGBA>>,
        current: String,
        filter: String,
    },
    ModelList {
        models: Vec<ModelEntry>,
        current: String,
        filter: String,
        /// True while a background API fetch is repopulating `models` - the
        /// list area renders a spinner instead of the (still empty) list.
        loading: bool,
    },
    /// Sub-dialog shown after picking a model that supports configurable
    /// reasoning: choose `default` / `low` / `medium` / `high`. Pushed on
    /// top of the ModelList; `model`/`provider` carry the picked model.
    ReasoningList {
        model: String,
        provider: String,
        levels: Vec<String>,
        current: String,
    },
    /// Compact two-option picker for the tool-call delivery mode: `native`
    /// (structured parts, default) or `inline` (JSON parsed from text). The
    /// two paths are mutually exclusive at the request level.
    ToolCallList {
        current: String,
    },
    /// `/spinner` picker: which agent-loop spinner animation plays above
    /// the prompt. Same compact shape as the ToolCallList, one row per
    /// `SpinnerStyle`; `current` is the persisted style id.
    SpinnerList {
        current: String,
    },
    /// Standardized config picker for a focused `/agents` pane's mapped
    /// command group (model / provider / mode): the pane's OWN
    /// ACP config options rendered morpheus-style. `options` are
    /// `(value_id, display_name)` rows of the matched session config
    /// option, `current` the active value id (the row indicator); the app
    /// layer applies the picked value through `session/set_config_option`.
    /// Filtering/selection/cursor live in the shared list-dialog
    /// component's [`FilterState`] - the same search box every morpheus list
    /// picker carries, OMITTED when `search` is false (the reasoning
    /// sub-box: a level list is never long enough to filter, and it must
    /// render the exact shape of the morpheus reasoning picker).
    AgentConfigList {
        title: String,
        subtitle: Option<String>,
        options: Vec<(String, String)>,
        current: String,
        search: bool,
        filter: FilterState,
    },
    /// Searchable voice picker (Settings → TTS): one row per speaker of the
    /// configured Kokoro bundle and of every other complete bundle installed
    /// beside it, grouped by language and model. Uses the SAME shared list
    /// component as `/models` - search by voice name, id, language or model,
    /// Enter applies speaker + language (and the bundle when the row belongs
    /// to another one) together.
    VoiceList {
        voices: Vec<crate::ui::voice_list::VoiceChoice>,
        /// The configured speaker id (the ● indicator).
        current: i32,
        filter: FilterState,
    },
    /// Station picker (`/stations` or Settings → Default station): the
    /// local station and every configured remote profile through the same
    /// shared list component as `/models`. `current` is the session's
    /// station for `/stations` and the configured default in Settings.
    StationList {
        rows: Vec<morpheus::setup::stations::StationRow>,
        current: String,
        target: StationTarget,
        filter: FilterState,
    },
    /// Compact three-option picker for the checkup resident model
    /// (Settings → Decision model): `english` / `multilingual` /
    /// `typed-decisions`. Custom checkpoints stay setup.json-only and are
    /// never selectable here - `current` then matches no option and no
    /// row carries the indicator.
    CheckupModelList {
        current: String,
    },
    /// Checkup min-confidence entry (Settings → Checkup min confidence).
    /// The user types a 0–1 float; empty or "default" restores 0.6.
    /// Values are clamped to [0, 1] on save (same clamp the harness
    /// applies when consuming the floor).
    CheckupMinConfidenceInput {
        input: String,
        cursor_pos: usize,
    },
    ApiKeyInput {
        provider: String,
        env_var: String,
        input: String,
        cursor_pos: usize,
        /// Whether this provider has an OAuth device flow (Charm, GitHub
        /// Copilot): the box then renders a Login button in its bottom-right
        /// corner and Tab starts the sign-in. Decided by the app layer at
        /// construction; the UI layer stays vendor-neutral.
        device_login: bool,
    },
    /// Base URL entry for a LOCAL provider (no API key). Unmasked input saved
    /// to setup.json instead of the keyring.
    LocalUrlInput {
        provider: String,
        input: String,
        cursor_pos: usize,
    },
    /// Shown instead of the plain API-key input when the OS keyring already
    /// holds a key for a cloud provider: pick between forgetting the saved
    /// key (confirm-gated, like session delete) and overwriting it. `selected`
    /// 0 = "Forget key", 1 = "Overwrite key" (the safe default).
    ProviderKeyChoice {
        provider: String,
        env_var: String,
    },
    /// Live OAuth device sign-in started from the ADD Provider box's Login
    /// button: the API-key dialog itself turns into the sign-in display -
    /// the same "box becomes the device code" mechanic the free-gateway
    /// offer uses. `Connecting` shows a spinner hint; `Authorizing` shows
    /// the verification URL + user code (both drag-copyable) while the
    /// background poll runs. The provider id is kept so a stale event
    /// (the user Esc'd and moved on) can be told apart from the live one.
    DeviceLogin {
        provider: String,
        /// Display name for the title ("GitHub Copilot", "Charm") - computed
        /// by the caller (app layer owns the provider-name mapping; the UI
        /// layer stays vendor-neutral).
        label: String,
        phase: DeviceLoginPhase,
    },
    /// Cache duration entry for one prompt-cache setting (Settings screen).
    /// The user types a duration ("30m", "1h", "1h30m") or "default";
    /// `setting` selects which persisted field the input applies to (a
    /// Settings-item id: "anthropic_cache_ttl" / "openai_cache_retention").
    CacheTtlInput {
        setting: &'static str,
        input: String,
        cursor_pos: usize,
    },
    /// Terminal editor command entry for the file explorer (Settings →
    /// Editor). The user types an editor command ("nvim", "vim -u NONE")
    /// or leaves it blank to fall back to the auto-detected editor
    /// (first of nvim, vim, nano on $PATH).
    EditorInput {
        input: String,
        cursor_pos: usize,
    },
    GitHubRepositoryInput {
        input: String,
        cursor_pos: usize,
    },
    /// Skill-directories entry (Settings → Skill directories). The user
    /// types colon-separated source directories for the `skills_*` tools
    /// (~ expands to $HOME) or leaves it blank to fall back to `~/.skills`.
    SkillsInput {
        input: String,
        cursor_pos: usize,
    },
    SpeechInput {
        setting: morpheus::setup::speech::SpeechSetting,
        input: String,
        cursor_pos: usize,
    },
    /// Add entries to an existing allowlist.
    AllowlistInput {
        list: Allowlist,
        input: String,
        cursor_pos: usize,
    },
    /// MCP registration form: name, endpoint, timeout and API key on a
    /// single panel with the hook form's mechanics (Up/Down switch fields,
    /// Enter saves, Esc cancels, click focuses). Every field stays visible
    /// and editable until the save - no step-by-step wizard. The API key
    /// is the LAST field: blank = public server, `$VAR` = read that
    /// environment variable, anything else = a typed key stored in the OS
    /// keyring (never persisted to setup.json).
    McpForm {
        name: String,
        endpoint: String,
        timeout: String,
        api_key: String,
        /// Active field: 0 name · 1 endpoint · 2 timeout · 3 api key.
        field: usize,
        cursor_pos: usize,
        /// Mouse drag selection on the active field; `None` when nothing
        /// is selected. Anchor/end come from [`form_panel_hit_field`] so
        /// they sit on char boundaries. The field-agnostic kernel is
        /// [`DragSelection`].
        selection: Option<DragSelection<usize>>,
    },
    /// ACP harness registration form (Settings → Integrations → ACP
    /// agents): the same panel mechanics as [`DialogType::McpForm`] with
    /// two fields - the public agent name and its `command args…` launch
    /// line. `editing` targets an existing `setup.acp_agents` entry (the
    /// form opens prefilled); `None` creates one.
    AcpForm {
        /// Index of the entry being edited, or `None` when creating one.
        editing: Option<usize>,
        name: String,
        command: String,
        /// Active field: 0 name · 1 command.
        field: usize,
        cursor_pos: usize,
        /// Mouse drag selection on the active field; `None` when nothing
        /// is selected. Anchor/end come from [`form_panel_hit_field`] so
        /// they sit on char boundaries. The field-agnostic kernel is
        /// [`DragSelection`].
        selection: Option<DragSelection<usize>>,
    },
    /// Custom LLM provider registration form (Settings → Integrations →
    /// Custom providers): the same panel mechanics as [`DialogType::AcpForm`]
    /// with four fields - the public provider name, the endpoint's base
    /// URL, the API family (free text, validated on save; only
    /// `openai-compatible` is accepted today), an optional model name, and
    /// the provider's API key (masked, stored in the OS keyring - never in
    /// setup.json). `editing` targets an existing `setup.custom_providers`
    /// entry (the form opens prefilled); `None` creates one. A blank API key
    /// while editing keeps whatever credential is already stored.
    ProviderForm {
        /// Index of the entry being edited, or `None` when creating one.
        editing: Option<usize>,
        name: String,
        base_url: String,
        /// Family as the user typed it (`openai-compatible` today).
        family: String,
        /// Optional model name to leave selected for use.
        model: String,
        /// The raw typed key (never persisted anywhere but the keyring);
        /// masked in [`Debug`] like every other credential preview.
        api_key: String,
        /// Active field: 0 name · 1 base URL · 2 family · 3 model · 4 API key.
        field: usize,
        cursor_pos: usize,
        /// Mouse drag selection on the active field; same kernel as the
        /// other registration forms ([`DragSelection`]).
        selection: Option<DragSelection<usize>>,
    },
    /// Remote station registration form (Settings → Servers): label, ID,
    /// WSS endpoint, pinned server identity, optional CA bundle and the
    /// bearer token (masked, stored in the OS keyring - never in setup.json).
    StationForm {
        /// Index of the entry being edited, or `None` when creating one.
        editing: Option<usize>,
        label: String,
        id: String,
        endpoint: String,
        installation_id: String,
        workspace_id: String,
        ca_certificate: String,
        token: String,
        /// Active field: 0 label · 1 id · 2 endpoint · 3 installation ·
        /// 4 workspace · 5 CA certificate · 6 token.
        field: usize,
        cursor_pos: usize,
        selection: Option<DragSelection<usize>>,
    },
    /// Rename the current session: a text prompt prefilled with the current
    /// title, Enter applies, Esc cancels.
    RenameSession {
        input: String,
        cursor_pos: usize,
    },
    /// Create/edit one hook inside a single registration box (same visual
    /// language as the API-key / server-URL inputs). Four labeled fields
    /// share the text-input mechanics: Up/Down switch fields, Enter saves,
    /// Esc cancels.
    HookInput {
        /// Lifecycle event the hook belongs to (`PreToolUse`/`PostToolUse`).
        event: &'static str,
        /// Index of the hook being edited, or `None` when creating one.
        editing_index: Option<usize>,
        name: String,
        matcher: String,
        command: String,
        timeout: String,
        /// Active field: 0 name · 1 matcher · 2 command · 3 timeout.
        field: usize,
        cursor_pos: usize,
        /// Mouse drag selection on the active field; `None` when nothing
        /// is selected. Anchor/end come from [`form_panel_hit_field`] so
        /// they sit on char boundaries. The field-agnostic kernel is
        /// [`DragSelection`].
        selection: Option<DragSelection<usize>>,
    },
    /// Per-message action picker shown when clicking a message in the
    /// transcript (port of opencode's "Message Actions" dialog): Copy always
    /// available; Revert/Fork for ANY user message (append-only context makes
    /// the mapping valid for the whole timeline). `message_id` identifies the
    /// clicked message.
    MessageActions {
        message_id: String,
        /// Truncated text of the clicked message shown as context.
        preview: String,
        /// Whether the clicked message is a user message (assistant messages
        /// keep Copy-only unless a native diff is available).
        is_user_message: bool,
        /// Whether the message belongs to a native provider session whose diff
        /// can be fetched.
        has_diff: bool,
        /// The `/agents` PANE dispatch context: `(pane, timeline_index,
        /// user_ordinal)` when the dialog was opened from a pane input
        /// click. `None` = the chat's own path (message_id keys the
        /// action); `Some` = `run_pane_message_action` keys the action
        /// positionally (pane timeline entry ↔ pane session's k-th user
        /// message - pane entries carry no store ids).
        pane_action: Option<(usize, usize, Option<usize>)>,
    },

    /// `/undo`: versioned `/tmp` snapshots taken before each revert. A bare
    /// borderless list - Enter or click rolls the session files back to the
    /// picked version. Each row is labeled with the start of the prompt that
    /// was reverted (plus the version number) so the user can tell the
    /// branches apart without trial and error.
    UndoList {
        session_id: String,
        /// `(undo_label, prompt_preview)` per revert, oldest first.
        versions: Vec<(String, String)>,
        /// `Some(pane)` when the list holds an `/agents` ACP pane's
        /// CHECKPOINTS instead of a morpheus session's revert references: the
        /// pane has no store session to roll back (its `session_id` is the
        /// agent's), so a pick rewinds the pane's own transcript instead.
        /// `None` = the native, store-backed list.
        pane: Option<usize>,
    },

    /// Action picker for a PENDING queued message (the rows above the
    /// prompt): Edit, Delete, Copy. `queue` + `index` identify the clicked
    /// message inside its `VecDeque`.
    QueueActions {
        queue: crate::routes::session::queue_choice::QueueTarget,
        index: usize,
        /// Truncated text of the clicked message shown as context.
        preview: String,
    },
    Shortcuts {
        scroll: usize,
        /// Mouse drag selection over the shortcut copy document (CHAR
        /// offsets, same kernel as the other dialogs).
        selection: Option<DragSelection<()>>,
        /// Content width frozen at anchor time so hit-test, highlight and
        /// copy keep the same document across a mid-drag resize.
        sel_width: u16,
    },
}

// Manual Debug: `ApiKeyInput.input` and `McpForm.api_key` hold whatever the
// user is typing - possibly a live API key. A stray `{:?}` (log line, panic
// message, test failure dump) must never print it, so secret-bearing fields
// format as one redacted glyph.
impl std::fmt::Debug for DialogType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        fn secret(s: &str) -> &str {
            if s.is_empty() { "" } else { "…" }
        }
        match self {
            Self::Alert { message } => f.debug_struct("Alert").field("message", message).finish(),
            Self::Confirm { message } => {
                f.debug_struct("Confirm").field("message", message).finish()
            }
            Self::ThemeList {
                themes,
                swatches,
                current,
                filter,
            } => f
                .debug_struct("ThemeList")
                .field("themes", themes)
                .field("swatches", swatches)
                .field("current", current)
                .field("filter", filter)
                .finish(),
            Self::ModelList {
                models,
                current,
                filter,
                loading,
            } => f
                .debug_struct("ModelList")
                .field("models", models)
                .field("current", current)
                .field("filter", filter)
                .field("loading", loading)
                .finish(),
            Self::ReasoningList {
                model,
                provider,
                levels,
                current,
            } => f
                .debug_struct("ReasoningList")
                .field("model", model)
                .field("provider", provider)
                .field("levels", levels)
                .field("current", current)
                .finish(),
            Self::ToolCallList { current } => f
                .debug_struct("ToolCallList")
                .field("current", current)
                .finish(),
            Self::SpinnerList { current } => f
                .debug_struct("SpinnerList")
                .field("current", current)
                .finish(),
            Self::AgentConfigList {
                title,
                options,
                current,
                search,
                filter,
                ..
            } => f
                .debug_struct("AgentConfigList")
                .field("title", title)
                .field("options", options)
                .field("current", current)
                .field("search", search)
                .field("filter", &filter.filter)
                .finish(),
            Self::VoiceList {
                voices,
                current,
                filter,
            } => f
                .debug_struct("VoiceList")
                .field("voices", voices)
                .field("current", current)
                .field("filter", &filter.filter)
                .finish(),
            Self::StationList {
                rows,
                current,
                target,
                filter,
            } => f
                .debug_struct("StationList")
                .field("rows", rows)
                .field("current", current)
                .field("target", target)
                .field("filter", &filter.filter)
                .finish(),
            Self::CheckupModelList { current } => f
                .debug_struct("CheckupModelList")
                .field("current", current)
                .finish(),
            Self::CheckupMinConfidenceInput { input, cursor_pos } => f
                .debug_struct("CheckupMinConfidenceInput")
                .field("input", input)
                .field("cursor_pos", cursor_pos)
                .finish(),
            Self::ApiKeyInput {
                provider,
                env_var,
                input,
                cursor_pos,
                device_login,
            } => f
                .debug_struct("ApiKeyInput")
                .field("provider", provider)
                .field("env_var", env_var)
                .field("input", &secret(input))
                .field("cursor_pos", cursor_pos)
                .field("device_login", device_login)
                .finish(),
            Self::LocalUrlInput {
                provider,
                input,
                cursor_pos,
            } => f
                .debug_struct("LocalUrlInput")
                .field("provider", provider)
                .field("input", input)
                .field("cursor_pos", cursor_pos)
                .finish(),
            Self::ProviderKeyChoice { provider, env_var } => f
                .debug_struct("ProviderKeyChoice")
                .field("provider", provider)
                .field("env_var", env_var)
                .finish(),
            Self::DeviceLogin {
                provider, phase, ..
            } => f
                .debug_struct("DeviceLogin")
                .field("provider", provider)
                .field("phase", phase)
                .finish(),
            Self::CacheTtlInput {
                setting,
                input,
                cursor_pos,
            } => f
                .debug_struct("CacheTtlInput")
                .field("setting", setting)
                .field("input", input)
                .field("cursor_pos", cursor_pos)
                .finish(),
            Self::GitHubRepositoryInput { cursor_pos, .. } => f
                .debug_struct("GitHubRepositoryInput")
                .field("cursor_pos", cursor_pos)
                .finish(),
            Self::EditorInput { input, cursor_pos } => f
                .debug_struct("EditorInput")
                .field("input", input)
                .field("cursor_pos", cursor_pos)
                .finish(),
            Self::SkillsInput { input, cursor_pos } => f
                .debug_struct("SkillsInput")
                .field("input", input)
                .field("cursor_pos", cursor_pos)
                .finish(),
            Self::SpeechInput {
                setting,
                cursor_pos,
                ..
            } => f
                .debug_struct("SpeechInput")
                .field("setting", setting)
                .field("cursor_pos", cursor_pos)
                .finish(),
            Self::AllowlistInput {
                list,
                input,
                cursor_pos,
            } => f
                .debug_struct("AllowlistInput")
                .field("list", list)
                .field("input", input)
                .field("cursor_pos", cursor_pos)
                .finish(),
            Self::McpForm {
                name,
                endpoint,
                timeout,
                api_key,
                field,
                cursor_pos,
                selection,
            } => f
                .debug_struct("McpForm")
                .field("name", name)
                .field("endpoint", endpoint)
                .field("timeout", timeout)
                .field("api_key", &secret(api_key))
                .field("field", field)
                .field("cursor_pos", cursor_pos)
                .field("selection", selection)
                .finish(),
            Self::AcpForm {
                editing,
                name,
                command,
                field,
                cursor_pos,
                selection,
            } => f
                .debug_struct("AcpForm")
                .field("editing", editing)
                .field("name", name)
                .field("command", command)
                .field("field", field)
                .field("cursor_pos", cursor_pos)
                .field("selection", selection)
                .finish(),
            Self::ProviderForm {
                editing,
                name,
                base_url,
                family,
                model,
                api_key,
                field,
                cursor_pos,
                selection,
            } => f
                .debug_struct("ProviderForm")
                .field("editing", editing)
                .field("name", name)
                .field("base_url", base_url)
                .field("family", family)
                .field("model", model)
                .field("api_key", &secret(api_key))
                .field("field", field)
                .field("cursor_pos", cursor_pos)
                .field("selection", selection)
                .finish(),
            Self::StationForm {
                editing,
                label,
                id,
                endpoint,
                installation_id,
                workspace_id,
                ca_certificate,
                token,
                field,
                cursor_pos,
                selection,
            } => f
                .debug_struct("StationForm")
                .field("editing", editing)
                .field("label", label)
                .field("id", id)
                .field("endpoint", endpoint)
                .field("installation_id", installation_id)
                .field("workspace_id", workspace_id)
                .field("ca_certificate", ca_certificate)
                .field("token", &secret(token))
                .field("field", field)
                .field("cursor_pos", cursor_pos)
                .field("selection", selection)
                .finish(),
            Self::RenameSession { input, cursor_pos } => f
                .debug_struct("RenameSession")
                .field("input", input)
                .field("cursor_pos", cursor_pos)
                .finish(),
            Self::HookInput {
                event,
                editing_index,
                name,
                matcher,
                command,
                timeout,
                field,
                cursor_pos,
                selection,
            } => f
                .debug_struct("HookInput")
                .field("event", event)
                .field("editing_index", editing_index)
                .field("name", name)
                .field("matcher", matcher)
                .field("command", command)
                .field("timeout", timeout)
                .field("field", field)
                .field("cursor_pos", cursor_pos)
                .field("selection", selection)
                .finish(),
            Self::DiffView { text, scroll } => f
                .debug_struct("DiffView")
                .field("text_len", &text.len())
                .field("scroll", scroll)
                .finish(),
            Self::MessageActions {
                message_id,
                preview,
                is_user_message,
                has_diff,
                pane_action,
            } => f
                .debug_struct("MessageActions")
                .field("message_id", message_id)
                .field("preview", preview)
                .field("is_user_message", is_user_message)
                .field("has_diff", has_diff)
                .field("pane_action", pane_action)
                .finish(),
            Self::UndoList {
                session_id,
                versions,
                pane,
            } => f
                .debug_struct("UndoList")
                .field("session_id", session_id)
                .field("pane", pane)
                // The previews are user-typed prompt text - same redaction
                // policy as every other user-content field.
                .field(
                    "versions",
                    &versions
                        .iter()
                        .map(|(label, _)| (label.as_str(), secret(label)))
                        .collect::<Vec<_>>(),
                )
                .finish(),
            Self::QueueActions {
                queue,
                index,
                preview,
                ..
            } => f
                .debug_struct("QueueActions")
                .field("queue", queue)
                .field("index", index)
                .field("preview", preview)
                .finish(),
            Self::Shortcuts {
                scroll,
                selection,
                ..
            } => f
                .debug_struct("Shortcuts")
                .field("scroll", scroll)
                .field("selection", selection)
                .finish(),
        }
    }
}

/// What a [`DialogType::Confirm`] box resolves when the user says "Yes".
///
/// The box itself is shared (quit, session/RAG delete, telemetry consent); the
/// caller needs this marker to route the answer without guessing from the
/// message text. Every other Confirm construction keeps the default
/// [`ConfirmAction::Generic`] behavior.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ConfirmAction {
    /// The classic destructive-action confirm (quit/delete/forget).
    #[default]
    Generic,
    /// First-run telemetry consent: persist the answer to `setup.json` and
    /// apply it to the live facade instead of quitting or deleting anything.
    TelemetryConsent,
    /// Restore a native provider snapshot; the message id is the local target.
    NativeSnapshotRestore { message_id: String },
}

#[derive(Debug, Clone)]
pub struct DialogInstance {
    pub dialog_type: DialogType,
    pub selected: usize,
    pub cursor: Cursor,
    /// Animation state for the ModelList loading spinner (advanced by the
    /// app render tick while a ModelList with `loading: true` is on top).
    pub spinner: SpinnerState,
    /// Whether the pointer sits on the API-key dialog's Login button (the
    /// caller resolves it against the PREVIOUS frame's stored hitbox - the
    /// same one-frame-muted→text swap the footer's update button uses).
    /// Render reads it; the mouse handler stores it.
    pub login_hover: bool,
    /// How a Confirm answer must be resolved (see [`ConfirmAction`]). Only
    /// meaningful when `dialog_type` is a Confirm; defaults to the generic
    /// destructive-action path.
    pub confirm_action: ConfirmAction,
}

pub struct DialogState {
    pub stack: Vec<DialogInstance>,
}

/// Result of a mouse event handled by the dialog system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogAction {
    /// Click was not on the dialog.
    None,
    /// Click was consumed (selection changed, etc.).
    Consumed,
    /// User confirmed a selection (clicked an item or Yes/No).
    Confirmed,
    /// User dismissed the dialog (clicked "esc" or outside).
    Dismissed,
    /// User clicked the API-key dialog's Login button: start the device
    /// OAuth flow. A dedicated variant (not `Confirmed`) so the generic
    /// save-and-pop Enter/click handling can never fire for it.
    Login,
    /// User clicked the device sign-in box's code row: copy the user code
    /// to the clipboard (the dialog stack has no drag-selection machinery,
    /// so click-to-copy is the affordance here).
    CopyCode,
}

impl DialogState {
    pub const fn new() -> Self {
        Self { stack: Vec::new() }
    }

    pub fn show(&mut self, dialog_type: DialogType) {
        self.stack.push(DialogInstance {
            dialog_type,
            selected: 0,
            cursor: Cursor::new(),
            spinner: SpinnerState::new(),
            login_hover: false,
            confirm_action: ConfirmAction::Generic,
        });
    }

    /// Show a Confirm box whose "Yes" answer is routed through [`action`]
    /// instead of the generic destructive-action path.
    pub fn show_confirm(&mut self, message: impl Into<String>, action: ConfirmAction) {
        self.show(DialogType::Confirm {
            message: message.into(),
        });
        if let Some(instance) = self.stack.last_mut() {
            instance.confirm_action = action;
        }
    }

    pub fn replace(&mut self, dialog_type: DialogType) {
        self.clear();
        self.show(dialog_type);
    }

    pub fn pop(&mut self) {
        self.stack.pop();
    }

    pub fn clear(&mut self) {
        self.stack.clear();
    }

    pub const fn visible(&self) -> bool {
        !self.stack.is_empty()
    }

    pub fn current(&self) -> Option<&DialogInstance> {
        self.stack.last()
    }

    pub fn current_mut(&mut self) -> Option<&mut DialogInstance> {
        self.stack.last_mut()
    }

    // ── Shortcuts copy selection ────────────────────────────────────────────

    /// Anchor a copy selection when the press lands on a visible shortcut
    /// row. Returns `true` when an anchor was created (the App consumes the
    /// press); a press elsewhere clears any stale selection and falls
    /// through to the dialog's ordinary click handling.
    pub fn shortcuts_begin_selection(&mut self, x: u16, y: u16, area: Rect) -> bool {
        let layout = shortcuts_layout(area);
        let width = layout.dialog_w.saturating_sub(4);
        let rows = shortcuts_copy_rows(layout.key_col, width);
        let Some(instance) = self.stack.last_mut() else {
            return false;
        };
        let DialogType::Shortcuts {
            scroll,
            selection,
            sel_width,
        } = &mut instance.dialog_type
        else {
            return false;
        };
        let max_scroll = SHORTCUTS.len().saturating_sub(layout.max_visible);
        *scroll = (*scroll).min(max_scroll);
        *selection = None;
        if x < layout.dialog_x || x >= layout.dialog_x.saturating_add(layout.dialog_w) {
            return false;
        }
        let Some(offset) = shortcuts_doc_offset_at(&layout, &rows, *scroll, x, y, width, false)
        else {
            return false;
        };
        *selection = Some(DragSelection::anchor((), offset));
        *sel_width = width;
        true
    }

    /// Extend the anchored shortcuts selection to the pointer cell. Rows
    /// outside the visible list clamp to its first/last row, so an edge drag
    /// can keep extending while auto-scroll reveals new rows.
    pub fn shortcuts_extend_selection(&mut self, x: u16, y: u16, area: Rect) -> bool {
        let Some(instance) = self.stack.last_mut() else {
            return false;
        };
        let DialogType::Shortcuts {
            scroll,
            selection: Some(selection),
            sel_width,
            ..
        } = &mut instance.dialog_type
        else {
            return false;
        };
        let layout = shortcuts_layout(area);
        let max_scroll = SHORTCUTS.len().saturating_sub(layout.max_visible);
        *scroll = (*scroll).min(max_scroll);
        let width = *sel_width;
        let rows = shortcuts_copy_rows(layout.key_col, width);
        if let Some(offset) =
            shortcuts_doc_offset_at(&layout, &rows, *scroll, x, y, width, true)
        {
            selection.extend(offset);
            true
        } else {
            false
        }
    }

    /// Whether a press anchored a shortcuts selection (active or empty).
    pub fn shortcuts_has_selection_anchor(&self) -> bool {
        self.current().is_some_and(|instance| {
            matches!(
                &instance.dialog_type,
                DialogType::Shortcuts {
                    selection: Some(_),
                    ..
                }
            )
        })
    }

    /// Whether the shortcuts selection covers a non-empty range.
    pub fn shortcuts_has_selection(&self) -> bool {
        self.current().is_some_and(|instance| {
            matches!(
                &instance.dialog_type,
                DialogType::Shortcuts {
                    selection: Some(selection),
                    ..
                } if selection.is_active()
            )
        })
    }

    pub fn shortcuts_clear_selection(&mut self) {
        if let Some(instance) = self.stack.last_mut()
            && let DialogType::Shortcuts {
                selection,
                sel_width,
                ..
            } = &mut instance.dialog_type
        {
            *selection = None;
            *sel_width = 0;
        }
    }

    /// Selected shortcuts text, sliced from the copy document and joined
    /// with newlines between contributing rows. Empty when nothing is
    /// selected.
    pub fn shortcuts_selected_text(&self) -> String {
        let Some(instance) = self.current() else {
            return String::new();
        };
        let DialogType::Shortcuts {
            selection: Some(selection),
            sel_width,
            ..
        } = &instance.dialog_type
        else {
            return String::new();
        };
        let key_col = shortcuts_layout(Rect::default()).key_col;
        let rows = shortcuts_copy_rows(key_col, *sel_width);
        let total: usize = rows.iter().map(|r| r.chars().count()).sum();
        let Some((s, e)) = selection.range_for((), total) else {
            return String::new();
        };
        let mut out = String::new();
        let mut consumed = 0usize;
        for row in &rows {
            let len = row.chars().count();
            let row_end = consumed + len;
            if len > 0 && row_end > s && consumed < e {
                let a = s.saturating_sub(consumed).min(len);
                let b = e.saturating_sub(consumed).min(len);
                if b > a {
                    if !out.is_empty() {
                        out.push('\n');
                    }
                    out.push_str(&row.chars().skip(a).take(b - a).collect::<String>());
                }
            }
            consumed = row_end;
        }
        out
    }

    /// Advance drag auto-scroll for the shortcuts list: scrolls by the timer
    /// accumulator and retargets the selection focus to the row now under
    /// the pointer. Returns whether anything changed.
    pub fn shortcuts_auto_scroll_step(
        &mut self,
        area: Rect,
        mouse_x: u16,
        mouse_y: u16,
        dir: i32,
        delta_time: f64,
        accumulator: &mut f64,
    ) -> bool {
        const ROWS_PER_SECOND: f64 = 10.0;
        let Some(instance) = self.stack.last_mut() else {
            return false;
        };
        let DialogType::Shortcuts {
            scroll,
            selection: Some(selection),
            sel_width,
            ..
        } = &mut instance.dialog_type
        else {
            return false;
        };
        if dir == 0 {
            return false;
        }
        let layout = shortcuts_layout(area);
        let max_scroll = SHORTCUTS.len().saturating_sub(layout.max_visible);
        *scroll = (*scroll).min(max_scroll);
        *accumulator += ROWS_PER_SECOND * delta_time.max(0.0);
        let steps = accumulator.trunc() as usize;
        if steps == 0 {
            return false;
        }
        *accumulator -= steps as f64;
        let next = if dir < 0 {
            (*scroll).saturating_sub(steps)
        } else {
            (*scroll).saturating_add(steps).min(max_scroll)
        };
        if next == *scroll {
            *accumulator = 0.0;
            return false;
        }
        *scroll = next;
        let width = *sel_width;
        let rows = shortcuts_copy_rows(layout.key_col, width);
        if let Some(offset) =
            shortcuts_doc_offset_at(&layout, &rows, *scroll, mouse_x, mouse_y, width, true)
        {
            selection.extend(offset);
        }
        true
    }

    #[allow(clippy::too_many_lines, clippy::similar_names)]
    /// Handle a mouse click on the current dialog.
    /// The dialog state is modified (selection changed), but the dialog is NOT popped.
    /// Returns what action the caller should take.
    pub fn handle_mouse(&mut self, mouse: &MouseEvent, area: Rect, _theme: &Theme) -> DialogAction {
        let Some(instance) = self.stack.last_mut() else {
            return DialogAction::None;
        };

        let x = mouse.x;
        let y_click = mouse.y;
        // Panel width demand, computed before the mutable match borrow.
        let panel_demand = dialog_panel_demand(Some(&instance.dialog_type));

        match &mut instance.dialog_type {
            DialogType::Alert { message: _ } => {
                // Click anywhere on alert → dismiss
                DialogAction::Dismissed
            }
            DialogType::DiffView { .. } => DialogAction::Dismissed,
            DialogType::Confirm { message } => {
                let dialog_w = confirm_dialog_w(message, area.width);
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;
                let dialog_h = confirm_dialog_h(message);
                let dialog_y = area.y + area.height.saturating_sub(dialog_h) / 2;

                let opt_yes = "Yes";
                let opt_no = "No";
                let gap: u16 = 4;
                let total_w = opt_yes.len() as u16 + gap + opt_no.len() as u16;
                let opts_x = dialog_x + dialog_w.saturating_sub(total_w) / 2;
                let opts_y = confirm_options_y(dialog_y, dialog_h);

                // Check within dialog bounds
                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }

                // Check Yes
                if y_click == opts_y {
                    if x >= opts_x && x < opts_x + opt_yes.len() as u16 {
                        instance.selected = 0;
                        return DialogAction::Confirmed;
                    }
                    // Check No
                    let no_x = opts_x + opt_yes.len() as u16 + gap;
                    if x >= no_x && x < no_x + opt_no.len() as u16 {
                        instance.selected = 1;
                        return DialogAction::Confirmed;
                    }
                }

                DialogAction::Consumed
            }

            DialogType::ProviderKeyChoice { provider, .. } => {
                let (rect, _, actions) = provider_key_choice_layout(area, provider);
                if !rect.contains(Position::new(x, y_click)) {
                    return DialogAction::Dismissed;
                }
                if y_click == rect.y + 4 {
                    let start = rect.x + rect.width.saturating_sub(key_choice_width(actions)) / 2;
                    let split = start + actions[0].len() as u16;
                    let second = split + KEY_CHOICE_GAP;
                    if (start..split).contains(&x) {
                        instance.selected = 0;
                        return DialogAction::Confirmed;
                    }
                    if (second..second + actions[1].len() as u16).contains(&x) {
                        instance.selected = 1;
                        return DialogAction::Confirmed;
                    }
                }
                DialogAction::Consumed
            }

            DialogType::ThemeList {
                themes,
                swatches: _,
                current: _,
                filter,
            } => {
                // Recompute the filtered list (same as render)
                let filtered: Vec<&str> = if filter.is_empty() {
                    themes.iter().map(String::as_str).collect()
                } else {
                    let lower = filter.to_lowercase();
                    themes
                        .iter()
                        .filter(|t| t.to_lowercase().contains(&lower))
                        .map(String::as_str)
                        .collect()
                };

                let selection = if instance.selected >= filtered.len() {
                    filtered.len().saturating_sub(1)
                } else {
                    instance.selected
                };

                // The shared list-dialog component owns the geometry and the
                // hit-test (theme box: preferred 40, floor 24, 10-row cap) -
                // the scroll window and the row mapping can never drift from
                // the painted frame.
                let layout = list_dialog::compute_layout(
                    selection,
                    filtered.len(),
                    10,
                    40,
                    24,
                    area,
                    false,
                    true,
                );
                match list_dialog::hit_test(&layout, x, y_click) {
                    MouseHit::Outside | MouseHit::Dismiss => return DialogAction::Dismissed,
                    MouseHit::Inside => return DialogAction::Consumed,
                    MouseHit::Row(item_idx) => {
                        if item_idx < filtered.len() {
                            instance.selected = item_idx;
                            return DialogAction::Confirmed;
                        }
                    }
                }

                DialogAction::Consumed
            }
            DialogType::ReasoningList { levels, .. } => {
                // Compact list dialog (no filter): same geometry rules as the
                // theme list but sized to the (tiny) level count.
                let max_w = 40u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = levels.len().clamp(1, 10);
                let dialog_h = (max_visible + 4) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);

                // Check outside dialog
                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }

                // Check "esc" label (top-right)
                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                if y_click == dialog_y && x >= esc_x && x < esc_x + esc_label.len() as u16 {
                    return DialogAction::Dismissed;
                }

                // Click on a level row confirms it.
                let list_top = dialog_y + 3;
                if y_click >= list_top {
                    let row = (y_click - list_top) as usize;
                    if row < max_visible && row < levels.len() {
                        instance.selected = row;
                        return DialogAction::Confirmed;
                    }
                }

                DialogAction::Consumed
            }
            DialogType::MessageActions {
                is_user_message,
                has_diff,
                ..
            } => {
                // Same compact geometry as the ReasoningList (3 items for a
                // user message, 1 item for assistant messages, plus one for
                // the native diff when available).
                let max_w = 64u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = (if *is_user_message { 3usize } else { 1usize })
                    + 2 * usize::from(*has_diff);
                let dialog_h = (max_visible + 5) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);

                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                if y_click == dialog_y + 1 && x >= esc_x && x < esc_x + esc_label.len() as u16 {
                    return DialogAction::Dismissed;
                }

                let list_top = dialog_y + 4;
                if y_click >= list_top {
                    let row = (y_click - list_top) as usize;
                    if row < max_visible {
                        instance.selected = row;
                        return DialogAction::Confirmed;
                    }
                }

                DialogAction::Consumed
            }
            DialogType::UndoList { versions, .. } => {
                // Same compact geometry as the MessageActions dialog; the
                // list holds one row per /tmp version.
                let max_w = 64u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(20).min(area.width.saturating_sub(2));
                let items = versions.len().max(1);
                let dialog_h = (items + 5) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                if y_click == dialog_y + 1 && x >= esc_x && x < esc_x + esc_label.len() as u16 {
                    return DialogAction::Dismissed;
                }

                let list_top = dialog_y + 4;
                if y_click >= list_top {
                    let row = (y_click - list_top) as usize;
                    if row < items {
                        instance.selected = row;
                        return DialogAction::Confirmed;
                    }
                }

                DialogAction::Consumed
            }
            DialogType::QueueActions { .. } => {
                // Identical compact geometry to the render arm (3 items plus
                // 1 line of top padding).
                let max_w = 64u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = queue_action_options().len();
                let dialog_h = (max_visible + 5) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);

                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                if y_click == dialog_y + 1 && x >= esc_x && x < esc_x + esc_label.len() as u16 {
                    return DialogAction::Dismissed;
                }

                let list_top = dialog_y + 4;
                if y_click >= list_top {
                    let row = (y_click - list_top) as usize;
                    if row < max_visible {
                        instance.selected = row;
                        return DialogAction::Confirmed;
                    }
                }

                DialogAction::Consumed
            }
            DialogType::CheckupModelList { current: _ } => {
                // Same compact geometry as ToolCallList but sized to three
                // options: click on a row confirms that kind.
                let max_w = 60u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = 3usize;
                let dialog_h = (max_visible + 4) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);

                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                if y_click == dialog_y && x >= esc_x && x < esc_x + esc_label.len() as u16 {
                    return DialogAction::Dismissed;
                }

                let list_top = dialog_y + 3;
                if y_click >= list_top {
                    let row = (y_click - list_top) as usize;
                    if row < max_visible {
                        instance.selected = row;
                        return DialogAction::Confirmed;
                    }
                }

                DialogAction::Consumed
            }
            DialogType::ToolCallList { current: _ } => {
                // Two-option list with long descriptions: wide enough for
                // "inline  -  JSON written in the text, parsed locally".
                let max_w = 60u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = 2usize;
                let dialog_h = (max_visible + 4) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);

                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                if y_click == dialog_y && x >= esc_x && x < esc_x + esc_label.len() as u16 {
                    return DialogAction::Dismissed;
                }

                // Click on a row confirms that option.
                let list_top = dialog_y + 3;
                if y_click >= list_top {
                    let row = (y_click - list_top) as usize;
                    if row < 2 {
                        instance.selected = row;
                        return DialogAction::Confirmed;
                    }
                }

                DialogAction::Consumed
            }
            DialogType::SpinnerList { current: _ } => {
                // Style list with descriptions: same wide geometry as the
                // ToolCallList, but sized to the style count (4).
                let max_w = 60u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = morpheus::setup::SpinnerStyle::ALL.len();
                let dialog_h = (max_visible + 4) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);

                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                if y_click == dialog_y && x >= esc_x && x < esc_x + esc_label.len() as u16 {
                    return DialogAction::Dismissed;
                }

                // Click on a row confirms that style.
                let list_top = dialog_y + 3;
                if y_click >= list_top {
                    let row = (y_click - list_top) as usize;
                    if row < max_visible {
                        instance.selected = row;
                        return DialogAction::Confirmed;
                    }
                }

                DialogAction::Consumed
            }
            DialogType::AgentConfigList {
                title,
                subtitle,
                options,
                search,
                filter,
                ..
            } => {
                // The shared list-dialog component owns the geometry: the
                // box clamps to the terminal, the scroll window follows the
                // selection, and the hit-test walks the SAME window the
                // renderer painted - over the SAME filtered rows (a click
                // must hit the list the search shows, not an invisible
                // unfiltered twin) at the SAME content-derived width.
                // Outside the box → dismiss; on the header's "esc" →
                // dismiss; on a row → select it (release then confirms -
                // one click applies, like the model list).
                let rows = filter_matches(options, &filter.filter);
                let max_w = agent_config_dialog_w(title, subtitle.as_deref(), options, area.width);
                let layout = filter.layout(
                    filter.clamped(rows.len()),
                    rows.len(),
                    10,
                    max_w,
                    max_w,
                    area,
                    subtitle.is_some(),
                    *search,
                );
                match filter.mouse_hit(&layout, x, y_click) {
                    MouseHit::Outside | MouseHit::Dismiss => DialogAction::Dismissed,
                    MouseHit::Inside => DialogAction::Consumed,
                    MouseHit::Row(index) => {
                        if index < rows.len() {
                            // `filter.selected` is the box's single source
                            // of truth (the render arm and the confirm path
                            // read it) - hover just moves it; release then
                            // confirms the row the highlight sits on.
                            filter.selected = index;
                            match mouse.event_type {
                                // Match the model list: hover moves only
                                // the visual selection, release confirms.
                                MouseEventType::Move
                                | MouseEventType::Drag
                                | MouseEventType::Down => DialogAction::Consumed,
                                MouseEventType::Up if mouse.button == MouseButton::Left => {
                                    DialogAction::Confirmed
                                }
                                _ => DialogAction::Consumed,
                            }
                        } else {
                            DialogAction::Consumed
                        }
                    }
                }
            }
            DialogType::StationList { rows, filter, .. } => {
                let matching = station_list::filtered(rows, &filter.filter);
                let selection = filter.clamped(matching.len());
                let layout = filter.layout(
                    selection,
                    matching.len(),
                    usize::MAX,
                    50,
                    30,
                    area,
                    false,
                    true,
                );
                match filter.mouse_hit(&layout, x, y_click) {
                    MouseHit::Outside | MouseHit::Dismiss => DialogAction::Dismissed,
                    MouseHit::Inside => DialogAction::Consumed,
                    MouseHit::Row(index) => {
                        if index < matching.len() {
                            filter.selected = index;
                            match mouse.event_type {
                                MouseEventType::Move
                                | MouseEventType::Drag
                                | MouseEventType::Down => DialogAction::Consumed,
                                MouseEventType::Up if mouse.button == MouseButton::Left => {
                                    DialogAction::Confirmed
                                }
                                _ => DialogAction::Consumed,
                            }
                        } else {
                            DialogAction::Consumed
                        }
                    }
                }
            }
            DialogType::VoiceList {
                voices,
                current,
                filter,
            } => {
                // Same shared component/geometry as the render arm: over the
                // SAME filtered rows, so a click always lands on the voice
                // the search painted. A header click is a no-op.
                let matching = voice_list::filtered(voices, &filter.filter);
                let rows = voice_list::rows(&matching, *current);
                let selection = filter.clamped(matching.len());
                let visual = voice_list::visual_index(&rows, selection);
                let layout =
                    filter.layout(visual, rows.len(), usize::MAX, 50, 30, area, false, true);
                match filter.mouse_hit(&layout, x, y_click) {
                    MouseHit::Outside | MouseHit::Dismiss => DialogAction::Dismissed,
                    MouseHit::Inside => DialogAction::Consumed,
                    MouseHit::Row(index) => {
                        if let Some(selection) = voice_list::index_at_visual(&rows, index) {
                            filter.selected = selection;
                            match mouse.event_type {
                                // Hover just moves the visual selection;
                                // release confirms - the model list's rule.
                                MouseEventType::Move
                                | MouseEventType::Drag
                                | MouseEventType::Down => DialogAction::Consumed,
                                MouseEventType::Up if mouse.button == MouseButton::Left => {
                                    DialogAction::Confirmed
                                }
                                _ => DialogAction::Consumed,
                            }
                        } else {
                            DialogAction::Consumed
                        }
                    }
                }
            }
            DialogType::ApiKeyInput {
                input,
                device_login,
                ..
            } => {
                // Same box geometry as render (`render_text_input_dialog`):
                // the Login button lives on the box's bottom row, right-aligned.
                let box_rect = text_input_dialog_box(area, input, true);

                if x < box_rect.x
                    || x >= box_rect.x + box_rect.width
                    || y_click < box_rect.y
                    || y_click >= box_rect.y + box_rect.height
                {
                    return DialogAction::Dismissed;
                }
                if *device_login
                    && api_key_login_button_area(area, input)
                        .is_some_and(|r| x >= r.x && x < r.right() && y_click == r.y)
                {
                    return DialogAction::Login;
                }
                DialogAction::Consumed
            }
            DialogType::DeviceLogin { phase, .. } => {
                // Same box geometry as render (the DeviceLogin arm below):
                // outside the box → dismiss; on the code row → copy it (the
                // dialog stack has no drag-selection machinery, so
                // click-to-copy is the affordance); elsewhere → inert.
                let box_rect = input_dialog_box(area, 1);
                if x < box_rect.x
                    || x >= box_rect.x + box_rect.width
                    || y_click < box_rect.y
                    || y_click >= box_rect.y + box_rect.height
                {
                    return DialogAction::Dismissed;
                }
                if matches!(phase, DeviceLoginPhase::Authorizing { .. })
                    && y_click == box_rect.y + 4
                {
                    return DialogAction::CopyCode;
                }
                DialogAction::Consumed
            }
            DialogType::LocalUrlInput { input, .. }
            | DialogType::CacheTtlInput { input, .. }
            | DialogType::EditorInput { input, .. }
            | DialogType::GitHubRepositoryInput { input, .. }
            | DialogType::SkillsInput { input, .. }
            | DialogType::SpeechInput { input, .. }
            | DialogType::AllowlistInput { input, .. }
            | DialogType::CheckupMinConfidenceInput { input, .. } => {
                // Click outside the dialog box → dismiss. The box grows with
                // its wrapped input, so its rect comes from the same helper
                // the render uses.
                let box_rect = text_input_dialog_box(area, input, false);

                if x < box_rect.x
                    || x >= box_rect.x + box_rect.width
                    || y_click < box_rect.y
                    || y_click >= box_rect.y + box_rect.height
                {
                    return DialogAction::Dismissed;
                }
                DialogAction::Consumed
            }
            DialogType::HookInput {
                name,
                matcher,
                command,
                timeout,
                field,
                cursor_pos,
                selection,
                ..
            } => {
                let values = [
                    name.as_str(),
                    matcher.as_str(),
                    command.as_str(),
                    timeout.as_str(),
                ];
                focus_form_field(
                    area,
                    x,
                    y_click,
                    panel_demand,
                    &values,
                    field,
                    cursor_pos,
                    selection,
                )
            }
            DialogType::McpForm {
                name,
                endpoint,
                timeout,
                api_key,
                field,
                cursor_pos,
                selection,
            } => {
                let values = [
                    name.as_str(),
                    endpoint.as_str(),
                    timeout.as_str(),
                    api_key.as_str(),
                ];
                focus_form_field(
                    area,
                    x,
                    y_click,
                    panel_demand,
                    &values,
                    field,
                    cursor_pos,
                    selection,
                )
            }
            DialogType::AcpForm {
                name,
                command,
                field,
                cursor_pos,
                selection,
                ..
            } => {
                let values = [name.as_str(), command.as_str()];
                focus_form_field(
                    area,
                    x,
                    y_click,
                    panel_demand,
                    &values,
                    field,
                    cursor_pos,
                    selection,
                )
            }
            DialogType::ProviderForm {
                name,
                base_url,
                family,
                model,
                api_key,
                field,
                cursor_pos,
                selection,
                ..
            } => {
                let values = [
                    name.as_str(),
                    base_url.as_str(),
                    family.as_str(),
                    model.as_str(),
                    api_key.as_str(),
                ];
                focus_form_field(
                    area,
                    x,
                    y_click,
                    panel_demand,
                    &values,
                    field,
                    cursor_pos,
                    selection,
                )
            }
            DialogType::StationForm {
                label,
                id,
                endpoint,
                installation_id,
                workspace_id,
                ca_certificate,
                token,
                field,
                cursor_pos,
                selection,
                ..
            } => {
                let values = [
                    label.as_str(),
                    id.as_str(),
                    endpoint.as_str(),
                    installation_id.as_str(),
                    workspace_id.as_str(),
                    ca_certificate.as_str(),
                    token.as_str(),
                ];
                focus_form_field(
                    area,
                    x,
                    y_click,
                    panel_demand,
                    &values,
                    field,
                    cursor_pos,
                    selection,
                )
            }
            DialogType::RenameSession { .. } => {
                // Click outside the borderless prompt panel → dismiss
                // (matches render_rename_session_dialog geometry).
                let dialog_w = 50u16.min(area.width.saturating_sub(8)).max(30);
                let dialog_h = 8;
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;
                let dialog_y = area.y + area.height.saturating_sub(dialog_h) / 2;

                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }
                DialogAction::Consumed
            }
            DialogType::Shortcuts { scroll, .. } => {
                let layout = shortcuts_layout(area);
                let ShortcutsLayout {
                    dialog_x,
                    dialog_y,
                    dialog_w,
                    dialog_h,
                    max_visible,
                    ..
                } = layout;

                // Mouse wheel scroll
                if matches!(
                    mouse.event_type,
                    MouseEventType::ScrollUp | MouseEventType::ScrollDown
                ) {
                    // Check if mouse is inside dialog
                    if x >= dialog_x
                        && x < dialog_x + dialog_w
                        && y_click >= dialog_y
                        && y_click < dialog_y + dialog_h
                    {
                        let max_scroll = SHORTCUTS.len().saturating_sub(max_visible);
                        if matches!(mouse.event_type, MouseEventType::ScrollUp) {
                            *scroll = scroll.saturating_sub(1);
                        } else {
                            *scroll = (*scroll + 1).min(max_scroll);
                        }
                        return DialogAction::Consumed;
                    }
                    return DialogAction::None;
                }

                // Click outside → dismiss
                if x < dialog_x
                    || x >= dialog_x + dialog_w
                    || y_click < dialog_y
                    || y_click >= dialog_y + dialog_h
                {
                    return DialogAction::Dismissed;
                }

                // Scroll on click inside list area (rows start after the
                // title row and its gap row, matching the render)
                let list_top = dialog_y + 3;
                if y_click >= list_top {
                    let row = (y_click - list_top) as usize;
                    if row < max_visible {
                        // Toggle: click on upper half = scroll up, lower half = scroll down
                        if row <= max_visible / 2 {
                            *scroll = scroll.saturating_sub(1);
                        } else {
                            let max_scroll = SHORTCUTS.len().saturating_sub(max_visible);
                            *scroll = (*scroll + 1).min(max_scroll);
                        }
                    }
                }

                DialogAction::Consumed
            }
            DialogType::ModelList {
                models,
                current: _,
                filter,
                loading: _,
            } => {
                // Group models by provider (same as render)
                let mut grouped: BTreeMap<String, Vec<&ModelEntry>> = BTreeMap::new();
                for entry in models {
                    if model_entry_matches_filter(entry, filter) {
                        grouped
                            .entry(entry.provider.clone())
                            .or_default()
                            .push(entry);
                    }
                }
                let flat_entries: Vec<&ModelEntry> = grouped.values().flatten().copied().collect();
                let selection = if instance.selected >= flat_entries.len() {
                    flat_entries.len().saturating_sub(1)
                } else {
                    instance.selected
                };

                // The same visual rows the renderer paints (headers +
                // models), through the shared list-dialog component: ONE
                // geometry and ONE hit-test - the scroll window and the
                // row mapping can never drift from the painted frame.
                let rows: Vec<ListRow> = grouped
                    .keys()
                    .zip(grouped.values())
                    .flat_map(|(provider, entries)| {
                        let mut items = vec![ListRow::scope(provider.clone())];
                        for entry in entries {
                            items.push(ListRow::item(entry.model.clone(), "", false));
                        }
                        items
                    })
                    .collect();
                let mut model_count = 0;
                let visual_selection = rows
                    .iter()
                    .position(|row| {
                        if row.header {
                            false
                        } else {
                            let is_selected = model_count == selection;
                            model_count += 1;
                            is_selected
                        }
                    })
                    .unwrap_or(0);
                let layout = list_dialog::compute_layout(
                    visual_selection,
                    rows.len(),
                    usize::MAX,
                    50,
                    30,
                    area,
                    false,
                    true,
                );

                match list_dialog::hit_test(&layout, x, y_click) {
                    MouseHit::Outside | MouseHit::Dismiss => return DialogAction::Dismissed,
                    MouseHit::Inside => return DialogAction::Consumed,
                    MouseHit::Row(vis_idx) => {
                        // Headers occupy rows but are not selectable: map
                        // the visual index back onto the model index the
                        // dialog stores (the renderer's inverse lookup).
                        let model_index = rows[..vis_idx.min(rows.len())]
                            .iter()
                            .filter(|row| !row.header)
                            .count();
                        if vis_idx < rows.len() && !rows[vis_idx].header {
                            instance.selected = model_index;
                            return match mouse.event_type {
                                // Match the slash menu: hover moves only the
                                // visual selection, while release confirms it.
                                MouseEventType::Move
                                | MouseEventType::Drag
                                | MouseEventType::Down => DialogAction::Consumed,
                                MouseEventType::Up if mouse.button == MouseButton::Left => {
                                    DialogAction::Confirmed
                                }
                                _ => DialogAction::Consumed,
                            };
                        }
                    }
                }

                DialogAction::Consumed
            }
        }
    }

    #[allow(clippy::too_many_lines, clippy::similar_names)]
    pub fn render(&self, buf: &mut Buffer, area: Rect, theme: &Theme, now: SystemTime) {
        let Some(instance) = self.stack.last() else {
            return;
        };

        let dialog_w = 50.min(area.width.saturating_sub(4));
        let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

        match &instance.dialog_type {
            DialogType::Alert { message } => {
                let dialog_h = 5;
                let dialog_y = area.y + area.height.saturating_sub(dialog_h) / 2;
                let dialog_area = Rect::new(dialog_x, dialog_y, dialog_w, dialog_h);

                let mut bg = BoxRenderable::new();
                bg.set_background_color(Some(theme.background_element.into()));
                bg.set_border_color(Some(theme.border_active.into()));
                bg.render_self(buf, dialog_area);

                draw_text_line_compact(
                    buf,
                    message,
                    dialog_x + 2,
                    dialog_y + 1,
                    dialog_w.saturating_sub(4),
                    Style::default().fg(rgba_color(theme.text)),
                );

                let ok_text = "[ OK ]";
                let ok_x = dialog_x + dialog_w.saturating_sub(ok_text.len() as u16) / 2;
                let ok_style = Style::default().fg(rgba_color(theme.primary));
                draw_text_line_compact(
                    buf,
                    ok_text,
                    ok_x,
                    dialog_y + 3,
                    dialog_w.saturating_sub(2),
                    ok_style,
                );
            }
            DialogType::DiffView { text, scroll } => {
                let lines: Vec<&str> = text.lines().collect();
                let max_w = 100u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;
                let visible = (area.height.saturating_sub(6) as usize).clamp(5, 30);
                let dialog_h = (visible + 4) as u16;
                let dialog_y = area.y + area.height.saturating_sub(dialog_h) / 2;
                let dialog_area = Rect::new(dialog_x, dialog_y, dialog_w, dialog_h);

                let mut bg = BoxRenderable::new();
                bg.set_background_color(Some(theme.background_element.into()));
                bg.set_border_color(Some(theme.border_active.into()));
                bg.render_self(buf, dialog_area);

                draw_text_line_compact(
                    buf,
                    "Message diff",
                    dialog_x + 2,
                    dialog_y + 1,
                    dialog_w.saturating_sub(4),
                    Style::default()
                        .fg(rgba_color(theme.text))
                        .add_modifier(Modifier::BOLD),
                );
                let start = (*scroll).min(lines.len().saturating_sub(visible));
                for (row, line) in lines.iter().skip(start).take(visible).enumerate() {
                    draw_text_line_compact(
                        buf,
                        line,
                        dialog_x + 2,
                        dialog_y + 3 + row as u16,
                        dialog_w.saturating_sub(4),
                        Style::default().fg(rgba_color(theme.text)),
                    );
                }
            }
            DialogType::Confirm { message } => {
                // Box dimensions: border OUTER edge. Minimum is the classic
                // hardcoded 30; grows to fit the message so long confirms
                // (e.g. telemetry consent) are not truncated.
                let dialog_w = confirm_dialog_w(message, area.width);
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;
                let dialog_h = confirm_dialog_h(message);
                let dialog_y = area.y + area.height.saturating_sub(dialog_h) / 2;

                // Fill interior with theme background
                let bg_color = rgba_color(theme.background);
                clear_dialog_surface(
                    buf,
                    Rect::new(dialog_x, dialog_y, dialog_w, dialog_h),
                    bg_color,
                );

                draw_rounded_border(
                    buf,
                    Rect::new(dialog_x, dialog_y, dialog_w, dialog_h),
                    rgba_color(theme.border_active),
                );

                // Content is INSIDE the border (1 row padding top/bottom)
                // Center each message line at rows dialog_y + 2.. - a `\n`
                // in the message wraps it onto the next row, keeping the box
                // narrow (confirm_dialog_w sizes to the longest line).
                let lines: Vec<&str> = message.lines().collect();
                for (i, line) in lines.iter().enumerate() {
                    let line_w = line.chars().count() as u16;
                    let msg_x = dialog_x + (dialog_w.saturating_sub(line_w)) / 2;
                    draw_text_line_compact(
                        buf,
                        line,
                        msg_x,
                        dialog_y + 2 + i as u16,
                        dialog_w.saturating_sub(2),
                        Style::default().fg(rgba_color(theme.text)),
                    );
                }

                // Yes / No side by side, centered on the options row.
                let opt_yes = "Yes";
                let opt_no = "No";
                let gap: u16 = 4;
                let total_w = opt_yes.len() as u16 + gap + opt_no.len() as u16;
                let opts_x = dialog_x + dialog_w.saturating_sub(total_w) / 2;
                let opts_y = confirm_options_y(dialog_y, dialog_h);

                let yes_style = if instance.selected == 0 {
                    Style::default()
                        .fg(rgba_color(theme.primary))
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(rgba_color(theme.text_muted))
                };
                draw_text_line_compact(
                    buf,
                    opt_yes,
                    opts_x,
                    opts_y,
                    opt_yes.len() as u16,
                    yes_style,
                );

                let no_style = if instance.selected == 1 {
                    Style::default()
                        .fg(rgba_color(theme.primary))
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(rgba_color(theme.text_muted))
                };
                draw_text_line_compact(
                    buf,
                    opt_no,
                    opts_x + opt_yes.len() as u16 + gap,
                    opts_y,
                    opt_no.len() as u16,
                    no_style,
                );
            }

            DialogType::ProviderKeyChoice { provider, .. } => {
                let (rect, message, actions) = provider_key_choice_layout(area, provider);
                clear_dialog_surface(buf, rect, rgba_color(theme.background));
                draw_rounded_border(buf, rect, rgba_color(theme.border_active));
                draw_provider_key_choice_content(
                    buf,
                    theme,
                    instance.selected,
                    &message,
                    rect.x,
                    rect.y,
                    rect.width,
                    key_choice_width(actions),
                    actions[0],
                    actions[1],
                    KEY_CHOICE_GAP,
                );
            }

            DialogType::ThemeList {
                themes,
                swatches,
                current,
                filter,
            } => {
                // Swatches must stay parallel to themes - the zip below
                // silently drops trailing rows if the invariant ever breaks.
                debug_assert_eq!(
                    themes.len(),
                    swatches.len(),
                    "ThemeList swatches must stay parallel to themes"
                );
                // Compute filtered list (like fuzzysort in original). Names
                // stay zipped with their swatches so filtering never
                // desynchronizes the chips from their theme.
                let filtered: Vec<(&str, &[RGBA])> = if filter.is_empty() {
                    themes
                        .iter()
                        .map(String::as_str)
                        .zip(swatches.iter().map(Vec::as_slice))
                        .collect()
                } else {
                    let lower = filter.to_lowercase();
                    themes
                        .iter()
                        .map(String::as_str)
                        .zip(swatches.iter().map(Vec::as_slice))
                        .filter(|(t, _)| t.to_lowercase().contains(&lower))
                        .collect()
                };

                let selection = if instance.selected >= filtered.len() {
                    filtered.len().saturating_sub(1)
                } else {
                    instance.selected
                };

                // Visual rows for the shared list-dialog component: the
                // theme name plus its right-anchored swatch strip (the
                // component truncates the label to keep the chips in a
                // clean column, exactly as this arm always painted them).
                let rows: Vec<ListRow> = filtered
                    .iter()
                    .map(|(name, row_swatches)| {
                        ListRow::swatch_item(
                            (*name).to_string(),
                            *name == current.as_str(),
                            (*row_swatches).to_vec(),
                        )
                    })
                    .collect();

                // The shared list-dialog component owns the box: terminal-
                // clamped geometry, the Search line with the blinking
                // cursor, the scroll window that follows the selection
                // (theme box: preferred 40, floor 24, 10-row cap).
                let layout = list_dialog::compute_layout(
                    selection,
                    rows.len(),
                    10,
                    40,
                    24,
                    area,
                    false,
                    true,
                );
                list_dialog::render_chrome_raw(
                    buf,
                    &layout,
                    theme,
                    now,
                    filter,
                    &instance.cursor,
                    "Themes",
                    None,
                );

                let list_x = layout.x + 1;
                let list_w = layout.width.saturating_sub(2);
                let list_top = layout.list_top();

                if rows.is_empty() {
                    draw_text_line_compact(
                        buf,
                        "No matching themes",
                        list_x,
                        list_top,
                        list_w,
                        Style::default().fg(rgba_color(theme.text_muted)),
                    );
                } else {
                    list_dialog::render_rows(buf, &layout, theme, &rows, selection);
                }
                // Lines after list: paddingBottom=1 (already filled with background)
                // NO footer, NO separator - matching original DialogSelect
            }
            DialogType::Shortcuts {
                scroll,
                selection,
                sel_width,
            } => {
                // Shortcuts overlay - scrollable list of keyboard shortcuts (no border)
                let layout = shortcuts_layout(area);
                let ShortcutsLayout {
                    dialog_x,
                    dialog_y,
                    dialog_w,
                    dialog_h,
                    max_visible,
                    key_col,
                } = layout;
                let inner_w = dialog_w.saturating_sub(4);
                let doc_w = if selection.is_some() {
                    *sel_width
                } else {
                    inner_w
                };
                let doc_rows = shortcuts_copy_rows(key_col, doc_w);
                let mut row_offsets = Vec::with_capacity(doc_rows.len());
                let mut doc_total = 0usize;
                for row in &doc_rows {
                    row_offsets.push(doc_total);
                    doc_total += row.chars().count();
                }
                let sel_span = selection
                    .as_ref()
                    .and_then(|sel| sel.range_for((), doc_total));

                // Fill background with the same panel color as the left
                // sidebar, so the dialog matches the app's left panel.
                let bg_color = rgba_color(theme.background_panel);
                clear_dialog_surface(
                    buf,
                    Rect::new(dialog_x, dialog_y, dialog_w, dialog_h),
                    bg_color,
                );

                // Title line - main title of the box, wearing the theme's
                // primary as a background so it gets its own color band.
                let title_text = " Keyboard Shortcuts ";
                let title_fg = hook_marker_fg(theme);
                let title_bg = rgba_color(theme.primary);
                draw_text_line_compact(
                    buf,
                    title_text,
                    dialog_x + 2,
                    dialog_y + 1,
                    dialog_w.saturating_sub(4),
                    Style::default()
                        .fg(title_fg)
                        .bg(title_bg)
                        .add_modifier(Modifier::BOLD),
                );

                // Ensure scroll is within bounds
                let entries = SHORTCUTS.len();
                let max_scroll = entries.saturating_sub(max_visible);
                let scroll = (*scroll).min(max_scroll);

                let text_color = rgba_color(theme.text);
                let accent = rgba_color(theme.primary);

                // Draw each visible shortcut row (scope headers + key bindings)
                for (i, entry) in SHORTCUTS.iter().enumerate().skip(scroll).take(max_visible) {
                    let ry = dialog_y + 3 + (i - scroll) as u16;

                    match entry {
                        ShortcutLine::Gap => {
                            // Blank spacer row between sections
                        }
                        ShortcutLine::Header(title) => {
                            // Scope title, full width, same color as the dialog title
                            let head_x = dialog_x + 2;
                            let head_w = dialog_w.saturating_sub(4);
                            draw_text_line_compact(
                                buf,
                                title,
                                head_x,
                                ry,
                                head_w,
                                Style::default().fg(text_color).add_modifier(Modifier::BOLD),
                            );
                        }
                        ShortcutLine::Key(key_str, desc) => {
                            // Key column (left-aligned, accent color, sized to
                            // the longest binding)
                            let key_x = dialog_x + 2;
                            let key_w = key_col;
                            draw_text_line_compact(
                                buf,
                                key_str,
                                key_x,
                                ry,
                                key_w,
                                Style::default().fg(accent),
                            );

                            // Description column
                            let desc_x = key_x + key_w + 1;
                            let desc_w =
                                dialog_w.saturating_sub(2).saturating_sub(desc_x - dialog_x);
                            draw_text_line_compact(
                                buf,
                                desc,
                                desc_x,
                                ry,
                                desc_w,
                                Style::default().fg(text_color),
                            );
                        }
                    }
                    if let Some((s, e)) = sel_span
                        && let Some(row) = doc_rows.get(i)
                    {
                        let len = row.chars().count();
                        let start = row_offsets[i];
                        let end = start + len;
                        if len > 0 && end > s && start < e {
                            let a = s.max(start) - start;
                            let b = e.min(end) - start;
                            for c in a..b {
                                if c as u16 >= inner_w {
                                    break;
                                }
                                let cx = dialog_x + 2 + c as u16;
                                if let Some(cell) = buf.cell_mut((cx, ry)) {
                                    // Resolve transparent colors to the dialog's
                                    // own ink/panel before swapping, so spaces
                                    // keep an explicit selection background.
                                    let fg = if cell.fg == Color::Reset {
                                        text_color
                                    } else {
                                        cell.fg
                                    };
                                    let bg = if cell.bg == Color::Reset {
                                        bg_color
                                    } else {
                                        cell.bg
                                    };
                                    cell.set_fg(bg);
                                    cell.set_bg(fg);
                                }
                            }
                        }
                    }
                }
            }
            DialogType::ApiKeyInput {
                provider,
                env_var,
                input,
                cursor_pos,
                device_login,
            } => {
                let github = env_var == crate::routes::issues::GITHUB_TOKEN_KEY;
                let (title, hint) = if github {
                    (
                        "GitHub access token".into(),
                        "Empty clears the saved token".into(),
                    )
                } else {
                    (format!("API Key for {provider}"), format!("({env_var})"))
                };
                render_text_input_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    &title,
                    &hint,
                    true,
                    input,
                    *cursor_pos,
                );
                // The Login button (device-OAuth providers only): rendered
                // inside the box's bottom row, right-aligned - the same
                // hover-swap styling the footer's update button uses.
                if *device_login {
                    if let Some(button) = api_key_login_button_area(area, input) {
                        draw_api_key_login_button(buf, button, theme, instance.login_hover);
                    }
                } else if github {
                    let rect = text_input_dialog_box(area, input, true);
                    draw_text_line_compact(
                        buf,
                        "Browser login unavailable in this build",
                        rect.x + 2,
                        rect.bottom().saturating_sub(2),
                        rect.width.saturating_sub(4),
                        Style::default().fg(rgba_color(theme.text)),
                    );
                }
            }
            DialogType::DeviceLogin { label, phase, .. } => {
                // Same box language as the API-key input (the dialog it
                // replaced): the box IS the sign-in display - code + URL
                // where the input row used to be, the gateway offer box's
                // "box becomes the device code" mechanic.
                let box_rect = input_dialog_box(area, 1);
                draw_input_dialog_frame(buf, box_rect, theme, &format!("Sign in to {label}"));

                let content_x = box_rect.x + 2;
                let content_w = box_rect.width.saturating_sub(4);

                draw_text_line_compact(
                    buf,
                    "(device code - paste it at the URL)",
                    content_x,
                    box_rect.y + 2,
                    content_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                match phase {
                    DeviceLoginPhase::Connecting => {
                        draw_text_line_compact(
                            buf,
                            DEVICE_LOGIN_CONNECTING_HINT,
                            content_x,
                            box_rect.y + 4,
                            content_w,
                            Style::default().fg(rgba_color(theme.text_muted)),
                        );
                    }
                    DeviceLoginPhase::Authorizing { url, user_code } => {
                        // The code is the thing to confirm at the URL: bold
                        // primary, the URL muted below. Click-to-copy on the
                        // code row (see the mouse arm).
                        draw_text_line_compact(
                            buf,
                            user_code,
                            content_x,
                            box_rect.y + 4,
                            content_w,
                            Style::default()
                                .fg(rgba_color(theme.primary))
                                .add_modifier(Modifier::BOLD),
                        );
                        draw_text_line_compact(
                            buf,
                            url,
                            content_x,
                            box_rect.y + 5,
                            content_w,
                            Style::default().fg(rgba_color(theme.text_muted)),
                        );
                    }
                }
            }
            DialogType::LocalUrlInput {
                provider,
                input,
                cursor_pos,
            } => {
                render_text_input_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    &format!("Server URL for {provider}"),
                    "e.g. http://127.0.0.1:8080",
                    false,
                    input,
                    *cursor_pos,
                );
            }
            DialogType::CacheTtlInput {
                input, cursor_pos, ..
            } => {
                render_text_input_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    "Prompt cache duration",
                    "e.g. 30m, 1h, 1h30m - empty or \"default\" resets",
                    false,
                    input,
                    *cursor_pos,
                );
            }
            DialogType::GitHubRepositoryInput { input, cursor_pos } => {
                render_text_input_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    "GitHub repository",
                    "owner/repository · empty uses project origin",
                    false,
                    input,
                    *cursor_pos,
                );
            }
            DialogType::EditorInput { input, cursor_pos } => {
                render_text_input_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    "Editor command",
                    "e.g. nvim, vim -u NONE (args split on spaces) - empty: auto-detect",
                    false,
                    input,
                    *cursor_pos,
                );
            }
            DialogType::SkillsInput { input, cursor_pos } => {
                render_text_input_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    "Skill directories",
                    "colon-separated paths (~ = $HOME) - empty: ~/.skills",
                    false,
                    input,
                    *cursor_pos,
                );
            }
            DialogType::SpeechInput {
                setting,
                input,
                cursor_pos,
            } => {
                render_text_input_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    setting.label(),
                    setting.hint(),
                    false,
                    input,
                    *cursor_pos,
                );
            }
            DialogType::AllowlistInput {
                list,
                input,
                cursor_pos,
            } => {
                render_text_input_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    list.title(),
                    list.hint(),
                    false,
                    input,
                    *cursor_pos,
                );
            }
            DialogType::CheckupMinConfidenceInput { input, cursor_pos } => {
                render_text_input_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    "Checkup min confidence",
                    "0–1 (e.g. 0.6) - empty or \"default\" resets to 0.6",
                    false,
                    input,
                    *cursor_pos,
                );
            }
            DialogType::RenameSession { input, cursor_pos } => {
                render_rename_session_dialog(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    input,
                    *cursor_pos,
                );
            }
            DialogType::HookInput {
                event,
                name,
                matcher,
                command,
                timeout,
                field,
                cursor_pos,
                editing_index,
                selection,
            } => {
                let title = if editing_index.is_some() {
                    "Edit Hook"
                } else {
                    "Add Hook"
                };
                let subtitle = if *event == "PostToolUse" {
                    "PostToolUse · runs after each tool call"
                } else {
                    "PreToolUse · runs before each tool call"
                };
                let values = [
                    name.as_str(),
                    matcher.as_str(),
                    command.as_str(),
                    timeout.as_str(),
                ];
                render_form_panel(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    title,
                    subtitle,
                    hook_field_label,
                    hook_field_hint,
                    hook_field_placeholder,
                    hook_field_mask,
                    &values,
                    *field,
                    *cursor_pos,
                    *selection,
                );
            }
            DialogType::McpForm {
                name,
                endpoint,
                timeout,
                api_key,
                field,
                cursor_pos,
                selection,
            } => {
                let values = [
                    name.as_str(),
                    endpoint.as_str(),
                    timeout.as_str(),
                    api_key.as_str(),
                ];
                render_form_panel(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    "Add MCP server",
                    "stdio or Streamable HTTP · Enter saves",
                    mcp_field_label,
                    mcp_field_hint,
                    mcp_field_placeholder,
                    mcp_field_mask,
                    &values,
                    *field,
                    *cursor_pos,
                    *selection,
                );
            }
            DialogType::AcpForm {
                editing,
                name,
                command,
                field,
                cursor_pos,
                selection,
            } => {
                let title = if editing.is_some() {
                    "Edit ACP agent"
                } else {
                    "Add ACP agent"
                };
                let values = [name.as_str(), command.as_str()];
                render_form_panel(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    title,
                    "Agent Client Protocol · Enter saves",
                    acp_field_label,
                    acp_field_hint,
                    acp_field_placeholder,
                    acp_field_mask,
                    &values,
                    *field,
                    *cursor_pos,
                    *selection,
                );
            }
            DialogType::ProviderForm {
                editing,
                name,
                base_url,
                family,
                model,
                api_key,
                field,
                cursor_pos,
                selection,
            } => {
                let title = if editing.is_some() {
                    "Edit provider"
                } else {
                    "Add provider"
                };
                let values = [
                    name.as_str(),
                    base_url.as_str(),
                    family.as_str(),
                    model.as_str(),
                    api_key.as_str(),
                ];
                render_form_panel(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    title,
                    "Custom LLM endpoint · Enter saves",
                    provider_field_label,
                    provider_field_hint,
                    provider_field_placeholder,
                    provider_field_mask,
                    &values,
                    *field,
                    *cursor_pos,
                    *selection,
                );
            }
            DialogType::StationForm {
                editing,
                label,
                id,
                endpoint,
                installation_id,
                workspace_id,
                ca_certificate,
                token,
                field,
                cursor_pos,
                selection,
            } => {
                let title = if editing.is_some() {
                    "Edit station"
                } else {
                    "Add station"
                };
                let values = [
                    label.as_str(),
                    id.as_str(),
                    endpoint.as_str(),
                    installation_id.as_str(),
                    workspace_id.as_str(),
                    ca_certificate.as_str(),
                    token.as_str(),
                ];
                render_form_panel(
                    buf,
                    area,
                    theme,
                    now,
                    &instance.cursor,
                    title,
                    "Remote WSS station · Enter saves",
                    station_field_label,
                    station_field_hint,
                    station_field_placeholder,
                    station_field_mask,
                    &values,
                    *field,
                    *cursor_pos,
                    *selection,
                );
            }
            DialogType::ModelList {
                models,
                current,
                filter,
                loading,
            } => {
                // Group models by provider and filter

                let mut grouped: BTreeMap<String, Vec<&ModelEntry>> = BTreeMap::new();
                for entry in models {
                    if model_entry_matches_filter(entry, filter) {
                        grouped
                            .entry(entry.provider.clone())
                            .or_default()
                            .push(entry);
                    }
                }

                // Flatten grouped models into a single list for selection
                let flat_entries: Vec<&ModelEntry> = grouped.values().flatten().copied().collect();

                let selection = if instance.selected >= flat_entries.len() {
                    flat_entries.len().saturating_sub(1)
                } else {
                    instance.selected
                };

                // Visual rows for the shared list-dialog component: provider
                // headers (never selectable) + models (★ auto keeps its
                // accent treatment). Selection is a MODEL index, so map it
                // to its visual position first - the lookup stays identical
                // to handle_mouse() so hover, scrolling and the painted
                // highlight agree.
                let rows: Vec<ListRow> = grouped
                    .iter()
                    .flat_map(|(provider, entries)| {
                        let mut items = vec![ListRow::scope(provider.clone())];
                        for entry in entries {
                            let is_current = entry.model == current.as_str();
                            if entry.model == "auto" {
                                items.push(ListRow::accent_item(
                                    "★ auto  (fallback chain)",
                                    is_current,
                                ));
                            } else {
                                items.push(ListRow::item(entry.model.clone(), "", is_current));
                            }
                        }
                        items
                    })
                    .collect();
                let mut model_count = 0;
                let visual_selection = rows
                    .iter()
                    .position(|row| {
                        if row.header {
                            false
                        } else {
                            let is_selected = model_count == selection;
                            model_count += 1;
                            is_selected
                        }
                    })
                    .unwrap_or(0);

                // The shared list-dialog component owns the box: terminal-
                // clamped geometry, the Search line with the blinking
                // cursor, the scroll window that follows the selection. The
                // model list is UNCAPTED - its window grows with the
                // terminal (the compact pickers cap at 10, this does not).
                let layout = list_dialog::compute_layout(
                    visual_selection,
                    rows.len(),
                    usize::MAX,
                    50,
                    30,
                    area,
                    false,
                    true,
                );
                list_dialog::render_chrome_raw(
                    buf,
                    &layout,
                    theme,
                    now,
                    filter,
                    &instance.cursor,
                    "Models",
                    None,
                );

                let list_x = layout.x + 1;
                let list_w = layout.width.saturating_sub(2);
                let list_top = layout.list_top();

                if *loading {
                    // Models are still being fetched through the API: show the
                    // shared spinner instead of the (seeded or empty) list so
                    // the wait is visible. The frame is advanced by the app
                    // render tick (see app/render.rs), since this render takes
                    // `&self`. Loading is cleared when ModelsLoaded updates the
                    // list - or stays cleared with the plain empty-list render
                    // if the fetch found nothing.
                    if let Some(cell) = buf.cell_mut((list_x, list_top)) {
                        cell.set_char(instance.spinner.current_char());
                        cell.set_style(Style::default().fg(rgba_color(theme.primary)));
                    }
                    draw_text_line_compact(
                        buf,
                        MODEL_LIST_LOADING_HINT,
                        list_x + 2,
                        list_top,
                        list_w.saturating_sub(2),
                        Style::default().fg(rgba_color(theme.text_muted)),
                    );
                } else if rows.is_empty() {
                    draw_text_line_compact(
                        buf,
                        "No matching models",
                        list_x,
                        list_top,
                        list_w,
                        Style::default().fg(rgba_color(theme.text_muted)),
                    );
                } else {
                    list_dialog::render_rows(buf, &layout, theme, &rows, visual_selection);
                }
                // Lines after list: paddingBottom=1 (already filled with background)
                // NO footer, NO separator - matching original DialogSelect
            }
            DialogType::ReasoningList {
                model,
                provider: _,
                levels,
                current,
            } => {
                let selection = if instance.selected >= levels.len() {
                    levels.len().saturating_sub(1)
                } else {
                    instance.selected
                };

                // Compact dialog, sized to the small level list.
                let max_w = 40u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = levels.len().clamp(1, 10);
                let dialog_h = (max_visible + 4) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);
                let dialog_area = Rect::new(dialog_x, dialog_y, dialog_w, dialog_h);

                // Fill background (same borderless style as the other lists).
                let bg_color = rgba_color(theme.background_element);
                clear_dialog_surface(buf, dialog_area, bg_color);

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);

                // Line 0: Title + "esc" label.
                let title_style = Style::default()
                    .fg(rgba_color(theme.text))
                    .add_modifier(Modifier::BOLD);
                draw_text_line_compact(buf, "Reasoning", header_x, dialog_y, header_w, title_style);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                draw_text_line_compact(
                    buf,
                    esc_label,
                    esc_x,
                    dialog_y,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Line 1: the picked model (muted, may be long - truncate).
                let model_style = Style::default().fg(rgba_color(theme.text_muted));
                draw_text_line_compact(buf, model, header_x, dialog_y + 1, header_w, model_style);

                // Line 2: gap.

                // Lines 3+: levels.
                let list_top = dialog_y + 3;
                let list_pad = 1;
                let list_x = dialog_x + list_pad;
                let list_w = dialog_w.saturating_sub(list_pad * 2);
                let bg_element = rgba_color(theme.background_element);

                for (idx, level) in levels.iter().enumerate() {
                    if idx >= max_visible {
                        break;
                    }
                    let y = list_top + idx as u16;
                    let is_selected = idx == selection;
                    let is_current = level == current;
                    let sel_bg = rgba_color(theme.primary);

                    // Full row background.
                    for cx in list_x..list_x + list_w {
                        if let Some(cell) = buf.cell_mut((cx, y)) {
                            cell.set_char(' ');
                            cell.set_style(Style::default().bg(if is_selected {
                                sel_bg
                            } else {
                                bg_element
                            }));
                        }
                    }

                    // Current-level indicator ●; selected indicator (space).
                    let (indicator_fg, indicator_ch) = if is_current {
                        if is_selected {
                            let (pr, pg, pb, _) = theme.primary.to_ints();
                            let lum = (0.299 * f32::from(pr)
                                + 0.587 * f32::from(pg)
                                + 0.114 * f32::from(pb))
                                / 255.0;
                            (
                                if lum > 0.5 {
                                    Color::Rgb(0, 0, 0)
                                } else {
                                    Color::Rgb(255, 255, 255)
                                },
                                "\u{25cf}",
                            )
                        } else {
                            (rgba_color(theme.accent), "\u{25cf}")
                        }
                    } else {
                        (Color::Reset, " ")
                    };
                    if let Some(cell) = buf.cell_mut((list_x, y)) {
                        cell.set_char(indicator_ch.chars().next().unwrap_or(' '));
                        cell.set_style(Style::default().fg(indicator_fg).bg(if is_selected {
                            sel_bg
                        } else {
                            bg_element
                        }));
                    }
                    if let Some(cell) = buf.cell_mut((list_x + 1, y)) {
                        cell.set_char(' ');
                        cell.set_style(Style::default().bg(if is_selected {
                            sel_bg
                        } else {
                            bg_element
                        }));
                    }

                    let label = if level == "default" {
                        "default  (model default)".to_string()
                    } else {
                        level.clone()
                    };
                    let (name_fg, name_bg) = if is_selected {
                        let (pr, pg, pb, _) = theme.primary.to_ints();
                        let lum =
                            (0.299 * f32::from(pr) + 0.587 * f32::from(pg) + 0.114 * f32::from(pb))
                                / 255.0;
                        (
                            if lum > 0.5 {
                                Color::Rgb(0, 0, 0)
                            } else {
                                Color::Rgb(255, 255, 255)
                            },
                            sel_bg,
                        )
                    } else {
                        (rgba_color(theme.text), bg_element)
                    };
                    draw_text_line_compact(
                        buf,
                        &label,
                        list_x + 2,
                        y,
                        list_w.saturating_sub(2),
                        Style::default().fg(name_fg).bg(name_bg),
                    );
                }
            }
            DialogType::UndoList { versions, .. } => {
                // Borderless floating box in the left-panel color - bare
                // version list, exactly like the MessageActions surface.
                let max_w = 64u16.min(area.width.saturating_sub(4));
                let items = versions.len().max(1);
                let dialog_h = (items + 5) as u16;
                let dialog_w = max_w.max(20).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);
                let dialog_area = Rect::new(dialog_x, dialog_y, dialog_w, dialog_h);

                let bg_color = rgba_color(theme.background_panel);
                clear_dialog_surface(buf, dialog_area, bg_color);

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);

                let title_style = Style::default()
                    .fg(rgba_color(theme.text))
                    .add_modifier(Modifier::BOLD);
                draw_text_line_compact(buf, "Undo", header_x, dialog_y + 1, header_w, title_style);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                draw_text_line_compact(
                    buf,
                    esc_label,
                    esc_x,
                    dialog_y + 1,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Line 2: subtle hint (muted).
                draw_text_line_compact(
                    buf,
                    "restore a snapshot",
                    header_x,
                    dialog_y + 2,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Lines 4+: one row per revert - the start of the reverted
                // prompt as the return indicator, with the version number
                // right-aligned so ordering stays visible.
                let list_top = dialog_y + 4;
                let list_pad = 1;
                let list_x = dialog_x + list_pad;
                let list_w = dialog_w.saturating_sub(list_pad * 2);
                let selection = instance.selected.min(versions.len().saturating_sub(1));

                for (idx, (version, prompt_preview)) in versions.iter().enumerate() {
                    let y = list_top + idx as u16;
                    let is_selected = idx == selection;

                    for cx in list_x..list_x + list_w {
                        if let Some(cell) = buf.cell_mut((cx, y)) {
                            cell.set_char(' ');
                            cell.set_style(Style::default().bg(bg_color));
                        }
                    }

                    let name_style = if is_selected {
                        Style::default()
                            .fg(rgba_color(theme.primary))
                            .add_modifier(Modifier::BOLD)
                            .bg(bg_color)
                    } else {
                        Style::default().fg(rgba_color(theme.text)).bg(bg_color)
                    };

                    let indicator = if is_selected { "🞴 " } else { "   " };
                    draw_text_line_compact(buf, indicator, list_x, y, 3, name_style);
                    let text_x = list_x + 3;
                    let text_w = list_w.saturating_sub(3);
                    let label = prompt_preview.trim();
                    if label.is_empty() {
                        // Reverts recorded before the preview existed (or
                        // non-user targets) fall back to the bare version.
                        draw_text_line_compact(buf, version, text_x, y, text_w, name_style);
                    } else {
                        draw_text_line_compact(buf, label, text_x, y, text_w, name_style);
                        // Right-aligned version label keeps the ordering
                        // glanceable without competing with the preview.
                        let version_w = version.chars().count() as u16;
                        let version_x = text_x + text_w.saturating_sub(version_w);
                        if version_x >= text_x.saturating_add(label.chars().count() as u16) {
                            draw_text_line_compact(
                                buf,
                                version,
                                version_x,
                                y,
                                version_w,
                                Style::default()
                                    .fg(rgba_color(theme.text_muted))
                                    .bg(bg_color),
                            );
                        }
                    }
                }
            }
            DialogType::MessageActions {
                message_id: _,
                preview,
                is_user_message,
                has_diff,
                pane_action: _,
            } => {
                let items = (if *is_user_message { 3usize } else { 1usize })
                    + 2 * usize::from(*has_diff);
                let selection = instance.selected.min(items.saturating_sub(1));
                let max_w = 64u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let dialog_h = (items + 5) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);
                let dialog_area = Rect::new(dialog_x, dialog_y, dialog_w, dialog_h);

                // Solid fill in the same color as the history sidebar panel -
                // a bare floating surface with no border characters, like the
                // rename dialog.
                let bg_color = rgba_color(theme.background_panel);
                clear_dialog_surface(buf, dialog_area, bg_color);

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);

                // Line 0: padding top.

                // Line 1: bold title + "esc" hint (right-aligned, muted).
                let title_style = Style::default()
                    .fg(rgba_color(theme.text))
                    .add_modifier(Modifier::BOLD);
                draw_text_line_compact(
                    buf,
                    "Message Actions",
                    header_x,
                    dialog_y + 1,
                    header_w,
                    title_style,
                );
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                draw_text_line_compact(
                    buf,
                    esc_label,
                    esc_x,
                    dialog_y + 1,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Line 2: clicked message preview (muted, truncated).
                draw_text_line_compact(
                    buf,
                    preview,
                    header_x,
                    dialog_y + 2,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Line 3: gap.

                // Lines 4+: the actions. The selected row is marked
                // with the project's 🞴 indicator and primary color instead
                // of a background swap. Any user message can be reverted/
                // forked (append-only context: the mapping covers the whole
                // timeline).
                let list_top = dialog_y + 4;
                let list_pad = 1;
                let list_x = dialog_x + list_pad;
                let list_w = dialog_w.saturating_sub(list_pad * 2);
                let mut options = if *is_user_message {
                    vec![
                        ("Revert", "Restore prompt, drop later messages"),
                        ("Copy", "Copy message text to clipboard"),
                        ("Fork", "Branch a new session from here"),
                    ]
                } else {
                    vec![("Copy", "Copy message text to clipboard")]
                };
                if *has_diff {
                    options.push(("View diff", "Show the provider file changes"));
                    options.push((
                        "Restore snapshot",
                        "Restore files to before this message (asks first)",
                    ));
                }

                for (idx, (name, desc)) in options.iter().enumerate() {
                    let y = list_top + idx as u16;
                    let is_selected = idx == selection;

                    for cx in list_x..list_x + list_w {
                        if let Some(cell) = buf.cell_mut((cx, y)) {
                            cell.set_char(' ');
                            cell.set_style(Style::default().bg(bg_color));
                        }
                    }

                    let name_style = if is_selected {
                        Style::default()
                            .fg(rgba_color(theme.primary))
                            .add_modifier(Modifier::BOLD)
                            .bg(bg_color)
                    } else {
                        Style::default().fg(rgba_color(theme.text)).bg(bg_color)
                    };

                    let indicator = if is_selected { "🞴 " } else { "   " };
                    let indicator_x = list_x;
                    draw_text_line_compact(buf, indicator, indicator_x, y, 3, name_style);

                    let name_x = list_x + 3;
                    draw_text_line_compact(buf, name, name_x, y, list_w - 3, name_style);

                    let desc_x = list_x + 15;
                    if desc_x < list_x + list_w {
                        draw_text_line_compact(
                            buf,
                            desc,
                            desc_x,
                            y,
                            list_x + list_w - desc_x,
                            Style::default()
                                .fg(rgba_color(theme.text_muted))
                                .bg(bg_color),
                        );
                    }
                }
            }
            DialogType::QueueActions { preview, .. } => {
                let options = queue_action_options();
                let selection = instance.selected.min(options.len() - 1);
                let max_w = 64u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let items = options.len();
                // +1 line of content padding at the top, matching the blank
                // line already left below the last option.
                let dialog_h = (items + 5) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);
                let dialog_area = Rect::new(dialog_x, dialog_y, dialog_w, dialog_h);

                // Same surface as the left sidebar panel so the box reads as
                // part of the panel family.
                let bg_color = rgba_color(theme.background_panel);
                clear_dialog_surface(buf, dialog_area, bg_color);

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);

                // Line 0: bold title + "esc" hint (right-aligned, muted).
                let title_style = Style::default()
                    .fg(rgba_color(theme.text))
                    .add_modifier(Modifier::BOLD);
                draw_text_line_compact(
                    buf,
                    "Queue Actions",
                    header_x,
                    dialog_y + 1,
                    header_w,
                    title_style,
                );
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                draw_text_line_compact(
                    buf,
                    esc_label,
                    esc_x,
                    dialog_y + 1,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Line 2: clicked message preview (muted, truncated).
                draw_text_line_compact(
                    buf,
                    preview,
                    header_x,
                    dialog_y + 2,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Line 3: gap.

                // Lines 4+: the three actions. The selected row is marked
                // with the project's 🞴 indicator instead of a color swap.
                let list_top = dialog_y + 4;
                let list_pad = 1;
                let list_x = dialog_x + list_pad;
                let list_w = dialog_w.saturating_sub(list_pad * 2);
                for (idx, (_, name, desc)) in options.iter().enumerate() {
                    let y = list_top + idx as u16;
                    let is_selected = idx == selection;

                    for cx in list_x..list_x + list_w {
                        if let Some(cell) = buf.cell_mut((cx, y)) {
                            cell.set_char(' ');
                            cell.set_style(Style::default().bg(bg_color));
                        }
                    }

                    let name_style = if is_selected {
                        Style::default()
                            .fg(rgba_color(theme.primary))
                            .add_modifier(Modifier::BOLD)
                            .bg(bg_color)
                    } else {
                        Style::default().fg(rgba_color(theme.text)).bg(bg_color)
                    };

                    // Indicator takes 2 cols, like the sidebar rows.
                    let ind = if is_selected { "🞴 " } else { "   " };
                    draw_text_line_compact(buf, ind, list_x, y, 3, name_style);

                    let name_x = list_x + 3;
                    draw_text_line_compact(buf, name, name_x, y, list_w - 3, name_style);

                    let desc_x = list_x + 15;
                    if desc_x < list_x + list_w {
                        draw_text_line_compact(
                            buf,
                            desc,
                            desc_x,
                            y,
                            list_x + list_w - desc_x,
                            Style::default()
                                .fg(rgba_color(theme.text_muted))
                                .bg(bg_color),
                        );
                    }
                }
            }
            DialogType::CheckupModelList { current } => {
                // Three-option list, same compact geometry as ToolCallList:
                // wide enough for "multilingual  -  Multilingual checkpoint".
                let max_w = 60u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = 3usize;
                let dialog_h = (max_visible + 4) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);
                let dialog_area = Rect::new(dialog_x, dialog_y, dialog_w, dialog_h);

                clear_dialog_surface(buf, dialog_area, rgba_color(theme.background_element));

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);

                let title_style = Style::default()
                    .fg(rgba_color(theme.text))
                    .add_modifier(Modifier::BOLD);
                draw_text_line_compact(
                    buf,
                    "Decision model",
                    header_x,
                    dialog_y,
                    header_w,
                    title_style,
                );
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                draw_text_line_compact(
                    buf,
                    esc_label,
                    esc_x,
                    dialog_y,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Line 1: explanation (muted).
                draw_text_line_compact(
                    buf,
                    "Used for the termination checkup",
                    header_x,
                    dialog_y + 1,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                let list_top = dialog_y + 3;
                let list_pad = 1;
                let list_x = dialog_x + list_pad;
                let list_w = dialog_w.saturating_sub(list_pad * 2);
                let bg_element = rgba_color(theme.background_element);
                let options = [
                    ("english", "English-only checkpoint"),
                    ("multilingual", "Multilingual checkpoint"),
                    ("typed-decisions", "Typed-decisions checkpoint"),
                ];

                for (idx, (name, desc)) in options.iter().enumerate() {
                    let y = list_top + idx as u16;
                    let is_selected = idx == instance.selected;
                    let is_current = *name == current;
                    let sel_bg = rgba_color(theme.primary);

                    for cx in list_x..list_x + list_w {
                        if let Some(cell) = buf.cell_mut((cx, y)) {
                            cell.set_char(' ');
                            cell.set_style(Style::default().bg(if is_selected {
                                sel_bg
                            } else {
                                bg_element
                            }));
                        }
                    }

                    let (indicator_fg, indicator_ch) = if is_current {
                        if is_selected {
                            let (pr, pg, pb, _) = theme.primary.to_ints();
                            let lum = (0.299 * f32::from(pr)
                                + 0.587 * f32::from(pg)
                                + 0.114 * f32::from(pb))
                                / 255.0;
                            (
                                if lum > 0.5 {
                                    Color::Rgb(0, 0, 0)
                                } else {
                                    Color::Rgb(255, 255, 255)
                                },
                                "\u{25cf}",
                            )
                        } else {
                            (rgba_color(theme.accent), "\u{25cf}")
                        }
                    } else {
                        (Color::Reset, " ")
                    };
                    if let Some(cell) = buf.cell_mut((list_x, y)) {
                        cell.set_char(indicator_ch.chars().next().unwrap_or(' '));
                        cell.set_style(Style::default().fg(indicator_fg).bg(if is_selected {
                            sel_bg
                        } else {
                            bg_element
                        }));
                    }
                    if let Some(cell) = buf.cell_mut((list_x + 1, y)) {
                        cell.set_char(' ');
                        cell.set_style(Style::default().bg(if is_selected {
                            sel_bg
                        } else {
                            bg_element
                        }));
                    }

                    let (name_fg, name_bg) = if is_selected {
                        let (pr, pg, pb, _) = theme.primary.to_ints();
                        let lum =
                            (0.299 * f32::from(pr) + 0.587 * f32::from(pg) + 0.114 * f32::from(pb))
                                / 255.0;
                        (
                            if lum > 0.5 {
                                Color::Rgb(0, 0, 0)
                            } else {
                                Color::Rgb(255, 255, 255)
                            },
                            sel_bg,
                        )
                    } else {
                        (rgba_color(theme.text), bg_element)
                    };
                    let label = format!("{name}  -  {desc}");
                    draw_text_line_compact(
                        buf,
                        &label,
                        list_x + 2,
                        y,
                        list_w.saturating_sub(2),
                        Style::default().fg(name_fg).bg(name_bg),
                    );
                }
            }
            DialogType::ToolCallList { current } => {
                let selection = if instance.selected >= 2 {
                    1
                } else {
                    instance.selected
                };

                // Same wide geometry as the mouse handler so clicks and the
                // painted rows line up.
                let max_w = 60u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = 2usize;
                let dialog_h = (max_visible + 4) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);
                let dialog_area = Rect::new(dialog_x, dialog_y, dialog_w, dialog_h);

                clear_dialog_surface(buf, dialog_area, rgba_color(theme.background_element));

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);

                let title_style = Style::default()
                    .fg(rgba_color(theme.text))
                    .add_modifier(Modifier::BOLD);
                draw_text_line_compact(
                    buf,
                    "Tool calls",
                    header_x,
                    dialog_y,
                    header_w,
                    title_style,
                );
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                draw_text_line_compact(
                    buf,
                    esc_label,
                    esc_x,
                    dialog_y,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Line 1: explanation (muted).
                draw_text_line_compact(
                    buf,
                    "How the model calls tools",
                    header_x,
                    dialog_y + 1,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                let list_top = dialog_y + 3;
                let list_pad = 1;
                let list_x = dialog_x + list_pad;
                let list_w = dialog_w.saturating_sub(list_pad * 2);
                let bg_element = rgba_color(theme.background_element);
                let options = [
                    ("native", "Structured function calls (default)"),
                    ("inline", "JSON written in the text, parsed locally"),
                ];

                for (idx, (name, desc)) in options.iter().enumerate() {
                    let y = list_top + idx as u16;
                    let is_selected = idx == selection;
                    let is_current = *name == current;
                    let sel_bg = rgba_color(theme.primary);

                    for cx in list_x..list_x + list_w {
                        if let Some(cell) = buf.cell_mut((cx, y)) {
                            cell.set_char(' ');
                            cell.set_style(Style::default().bg(if is_selected {
                                sel_bg
                            } else {
                                bg_element
                            }));
                        }
                    }

                    let (indicator_fg, indicator_ch) = if is_current {
                        if is_selected {
                            let (pr, pg, pb, _) = theme.primary.to_ints();
                            let lum = (0.299 * f32::from(pr)
                                + 0.587 * f32::from(pg)
                                + 0.114 * f32::from(pb))
                                / 255.0;
                            (
                                if lum > 0.5 {
                                    Color::Rgb(0, 0, 0)
                                } else {
                                    Color::Rgb(255, 255, 255)
                                },
                                "\u{25cf}",
                            )
                        } else {
                            (rgba_color(theme.accent), "\u{25cf}")
                        }
                    } else {
                        (Color::Reset, " ")
                    };
                    if let Some(cell) = buf.cell_mut((list_x, y)) {
                        cell.set_char(indicator_ch.chars().next().unwrap_or(' '));
                        cell.set_style(Style::default().fg(indicator_fg).bg(if is_selected {
                            sel_bg
                        } else {
                            bg_element
                        }));
                    }
                    if let Some(cell) = buf.cell_mut((list_x + 1, y)) {
                        cell.set_char(' ');
                        cell.set_style(Style::default().bg(if is_selected {
                            sel_bg
                        } else {
                            bg_element
                        }));
                    }

                    let (name_fg, name_bg) = if is_selected {
                        let (pr, pg, pb, _) = theme.primary.to_ints();
                        let lum =
                            (0.299 * f32::from(pr) + 0.587 * f32::from(pg) + 0.114 * f32::from(pb))
                                / 255.0;
                        (
                            if lum > 0.5 {
                                Color::Rgb(0, 0, 0)
                            } else {
                                Color::Rgb(255, 255, 255)
                            },
                            sel_bg,
                        )
                    } else {
                        (rgba_color(theme.text), bg_element)
                    };
                    let label = format!("{name}  -  {desc}");
                    draw_text_line_compact(
                        buf,
                        &label,
                        list_x + 2,
                        y,
                        list_w.saturating_sub(2),
                        Style::default().fg(name_fg).bg(name_bg),
                    );
                }
            }
            DialogType::SpinnerList { current } => {
                let style_count = morpheus::setup::SpinnerStyle::ALL.len();
                let selection = instance.selected.min(style_count.saturating_sub(1));

                // Same wide geometry as the mouse handler so clicks and the
                // painted rows line up.
                let max_w = 60u16.min(area.width.saturating_sub(4));
                let dialog_w = max_w.max(28).min(area.width.saturating_sub(2));
                let dialog_x = area.x + area.width.saturating_sub(dialog_w) / 2;

                let max_visible = style_count;
                let dialog_h = (max_visible + 4) as u16;
                let dialog_y = area
                    .y
                    .saturating_add((area.height.saturating_sub(dialog_h)) / 2);
                let dialog_area = Rect::new(dialog_x, dialog_y, dialog_w, dialog_h);

                clear_dialog_surface(buf, dialog_area, rgba_color(theme.background_element));

                let header_pad = 4;
                let header_x = dialog_x + header_pad;
                let header_w = dialog_w.saturating_sub(header_pad * 2);

                let title_style = Style::default()
                    .fg(rgba_color(theme.text))
                    .add_modifier(Modifier::BOLD);
                draw_text_line_compact(buf, "Spinner", header_x, dialog_y, header_w, title_style);
                let esc_label = "esc";
                let esc_x = header_x + header_w.saturating_sub(esc_label.len() as u16);
                draw_text_line_compact(
                    buf,
                    esc_label,
                    esc_x,
                    dialog_y,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                // Line 1: explanation (muted).
                draw_text_line_compact(
                    buf,
                    "Agent activity animation",
                    header_x,
                    dialog_y + 1,
                    header_w,
                    Style::default().fg(rgba_color(theme.text_muted)),
                );

                let list_top = dialog_y + 3;
                let list_pad = 1;
                let list_x = dialog_x + list_pad;
                let list_w = dialog_w.saturating_sub(list_pad * 2);
                let bg_element = rgba_color(theme.background_element);

                for (idx, style) in morpheus::setup::SpinnerStyle::ALL.iter().enumerate() {
                    if idx >= max_visible {
                        break;
                    }
                    let y = list_top + idx as u16;
                    let is_selected = idx == selection;
                    let is_current = style.id() == current;
                    let sel_bg = rgba_color(theme.primary);

                    for cx in list_x..list_x + list_w {
                        if let Some(cell) = buf.cell_mut((cx, y)) {
                            cell.set_char(' ');
                            cell.set_style(Style::default().bg(if is_selected {
                                sel_bg
                            } else {
                                bg_element
                            }));
                        }
                    }

                    // Current-style indicator ●; selected indicator (space) -
                    // the same dot language every morpheus list picker speaks.
                    let (indicator_fg, indicator_ch) = if is_current {
                        if is_selected {
                            let (pr, pg, pb, _) = theme.primary.to_ints();
                            let lum = (0.299 * f32::from(pr)
                                + 0.587 * f32::from(pg)
                                + 0.114 * f32::from(pb))
                                / 255.0;
                            (
                                if lum > 0.5 {
                                    Color::Rgb(0, 0, 0)
                                } else {
                                    Color::Rgb(255, 255, 255)
                                },
                                "\u{25cf}",
                            )
                        } else {
                            (rgba_color(theme.accent), "\u{25cf}")
                        }
                    } else {
                        (Color::Reset, " ")
                    };
                    if let Some(cell) = buf.cell_mut((list_x, y)) {
                        cell.set_char(indicator_ch.chars().next().unwrap_or(' '));
                        cell.set_style(Style::default().fg(indicator_fg).bg(if is_selected {
                            sel_bg
                        } else {
                            bg_element
                        }));
                    }
                    if let Some(cell) = buf.cell_mut((list_x + 1, y)) {
                        cell.set_char(' ');
                        cell.set_style(Style::default().bg(if is_selected {
                            sel_bg
                        } else {
                            bg_element
                        }));
                    }

                    let (name_fg, name_bg) = if is_selected {
                        let (pr, pg, pb, _) = theme.primary.to_ints();
                        let lum =
                            (0.299 * f32::from(pr) + 0.587 * f32::from(pg) + 0.114 * f32::from(pb))
                                / 255.0;
                        (
                            if lum > 0.5 {
                                Color::Rgb(0, 0, 0)
                            } else {
                                Color::Rgb(255, 255, 255)
                            },
                            sel_bg,
                        )
                    } else {
                        (rgba_color(theme.text), bg_element)
                    };
                    // Column-aligned rows (same convention as the Shortcuts
                    // dialog): label column sized to the widest style name,
                    // description in its own column one space over.
                    let label_col = morpheus::setup::SpinnerStyle::ALL
                        .iter()
                        .map(|s| s.label().chars().count())
                        .max()
                        .unwrap_or(0) as u16;
                    let label_x = list_x + 2;
                    draw_text_line_compact(
                        buf,
                        style.label(),
                        label_x,
                        y,
                        label_col,
                        Style::default().fg(name_fg).bg(name_bg),
                    );
                    let desc_x = label_x + label_col + 1;
                    draw_text_line_compact(
                        buf,
                        style.description(),
                        desc_x,
                        y,
                        dialog_w.saturating_sub(2).saturating_sub(desc_x - dialog_x),
                        Style::default().fg(name_fg).bg(name_bg),
                    );
                }
            }
            DialogType::AgentConfigList {
                title,
                subtitle,
                options,
                current,
                search,
                filter,
            } => {
                // The shared list-dialog component owns the box: terminal-
                // clamped geometry, the Search line with the blinking
                // cursor (omitted on a searchless box - the reasoning
                // sub-box), and a scroll window that follows the selection
                // (the config lists can outgrow ten rows - opencode's
                // `model` alone publishes 115 values - so the selection may
                // never fall off-screen again). One row per ACP value, ●
                // on the active value.
                let rows = filter_matches(options, &filter.filter);
                let selection = filter.clamped(rows.len());
                let max_w = agent_config_dialog_w(title, subtitle.as_deref(), options, area.width);
                let layout = filter.layout(
                    selection,
                    rows.len(),
                    10,
                    max_w,
                    max_w,
                    area,
                    subtitle.is_some(),
                    *search,
                );
                list_dialog::render_chrome(
                    buf,
                    &layout,
                    theme,
                    now,
                    filter,
                    title,
                    subtitle.as_deref(),
                );
                if rows.is_empty() {
                    // Same inset as the model/theme boxes: one padding cell
                    // in from the box edge, not the header's four.
                    let list_x = layout.x + 1;
                    let list_w = layout.width.saturating_sub(2);
                    draw_text_line_compact(
                        buf,
                        "No matching values",
                        list_x,
                        layout.list_top(),
                        list_w,
                        Style::default().fg(rgba_color(theme.text_muted)),
                    );
                } else {
                    let rows = rows
                        .into_iter()
                        .map(|(value, name)| ListRow::item(name, "", value == current.as_str()))
                        .collect::<Vec<_>>();
                    list_dialog::render_rows(buf, &layout, theme, &rows, selection);
                }
            }
            DialogType::StationList {
                rows,
                current,
                filter,
                ..
            } => {
                let matching = station_list::filtered(rows, &filter.filter);
                let rows = station_list::rows(&matching, current);
                let selection = filter.clamped(matching.len());
                let layout =
                    filter.layout(selection, rows.len(), usize::MAX, 50, 30, area, false, true);
                list_dialog::render_chrome_raw(
                    buf,
                    &layout,
                    theme,
                    now,
                    &filter.filter,
                    &filter.cursor,
                    "Stations",
                    None,
                );
                if matching.is_empty() {
                    let list_x = layout.x + 1;
                    let list_w = layout.width.saturating_sub(2);
                    draw_text_line_compact(
                        buf,
                        "No matching stations",
                        list_x,
                        layout.list_top(),
                        list_w,
                        Style::default().fg(rgba_color(theme.text_muted)),
                    );
                } else {
                    list_dialog::render_rows(buf, &layout, theme, &rows, selection);
                }
            }
            DialogType::VoiceList {
                voices,
                current,
                filter,
            } => {
                // The shared list-dialog component owns the box, exactly like
                // `/models`: Search line, cursor-follow scroll and the SAME
                // geometry the keyboard/mouse hit-test uses. Rows are grouped
                // by language · model, with the voice name and its id/gender
                // on each selectable row.
                let matching = voice_list::filtered(voices, &filter.filter);
                let rows = voice_list::rows(&matching, *current);
                let selection = filter.clamped(matching.len());
                let visual = voice_list::visual_index(&rows, selection);
                let layout =
                    filter.layout(visual, rows.len(), usize::MAX, 50, 30, area, false, true);
                list_dialog::render_chrome_raw(
                    buf,
                    &layout,
                    theme,
                    now,
                    &filter.filter,
                    &filter.cursor,
                    "Voice",
                    None,
                );
                if matching.is_empty() {
                    let list_x = layout.x + 1;
                    let list_w = layout.width.saturating_sub(2);
                    draw_text_line_compact(
                        buf,
                        "No matching voices",
                        list_x,
                        layout.list_top(),
                        list_w,
                        Style::default().fg(rgba_color(theme.text_muted)),
                    );
                } else {
                    list_dialog::render_rows(buf, &layout, theme, &rows, visual);
                }
            }
        }
    }
}

/// Shared geometry of the single-line text-input dialog box (API key,
/// local URL, device sign-in): ONE source for render, the mouse hit-test
/// and the Login-button placement so the three can never drift. Mirrors
/// the sizing `render_text_input_dialog` has always used.
/// Width of the single-input box: 50 columns, clamped to the available area
/// and never below the 30 its title and hint rows need.
fn input_dialog_width(area: Rect) -> u16 {
    50u16.min(area.width.saturating_sub(8)).max(30)
}

/// Input rows the box may show: it grows with the input, but only until it
/// nearly fills the viewport. Past that the input scrolls instead, so the box
/// can never grow past the visible screen. The 8 left over are the box's own
/// chrome (two borders, title, subtitle, the blank rows above and below) plus
/// a cell of breathing room at each edge.
fn input_dialog_max_rows(area: Rect) -> u16 {
    area.height.saturating_sub(8).max(1)
}

/// First visible input row: the window ends on the caret's row, so once the
/// box stops growing the newest text stays in view and the older rows scroll
/// off the top.
fn text_input_first_row(caret_row: usize, rows: usize, max_rows: u16) -> usize {
    let visible = rows.min(max_rows.max(1) as usize).max(1);
    caret_row.saturating_sub(visible - 1)
}

/// The single-input box with `rows` input rows: top border, title, subtitle,
/// blank, the input rows, blank and the bottom border. More rows than the
/// viewport allows are scrolled, not drawn, so the box height is capped at
/// [`input_dialog_max_rows`].
fn input_dialog_box(area: Rect, rows: u16) -> Rect {
    let width = input_dialog_width(area);
    let height = 6 + rows.min(input_dialog_max_rows(area));
    Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    )
}

fn draw_input_dialog_frame(buf: &mut Buffer, area: Rect, theme: &Theme, title: &str) {
    clear_dialog_surface(buf, area, rgba_color(theme.background_panel));
    draw_rounded_border(buf, area, rgba_color(theme.border_active));
    draw_text_line_compact(
        buf,
        title,
        area.x + 2,
        area.y + 1,
        area.width.saturating_sub(4),
        Style::default()
            .fg(rgba_color(theme.text))
            .add_modifier(Modifier::BOLD),
    );
}

/// What the input rows show: masked entries become one `*` per character,
/// everything else is drawn verbatim.
fn text_input_display(input: &str, masked: bool) -> String {
    if masked {
        input.chars().map(|_| '*').collect()
    } else {
        input.to_string()
    }
}

/// Row and column of the caret inside the wrapped input: the last row whose
/// source offset is at or before `caret`, and the display width of that row's
/// prefix. Clamped to the row, since the wrapper drops whitespace at a fold
/// when the row is already full, and that position then belongs to the row's
/// end.
fn wrapped_caret(rows: &[(String, usize)], display: &str, caret: usize) -> (usize, u16) {
    let mut caret_row = 0usize;
    let mut caret_col = 0u16;
    for (row, (line, start)) in rows.iter().enumerate() {
        if *start > caret {
            break;
        }
        caret_row = row;
        let prefix = &display[*start..caret.min(display.len())];
        caret_col = (str_display_width(prefix) as u16).min(str_display_width(line) as u16);
    }
    (caret_row, caret_col)
}

/// The single-input box sized to its input. The height follows the wrapped
/// rows, so render, the click-outside test and the Login button all read the
/// same rect: a long value grows the box downward instead of running past the
/// border. Wrapping goes through the project's shared [`word_wrap_spans`]:
/// whole tokens stay on a row, and only a token wider than a row is split.
fn text_input_dialog_box(area: Rect, input: &str, masked: bool) -> Rect {
    let content_w = input_dialog_width(area).saturating_sub(4);
    let rows = word_wrap_spans(&text_input_display(input, masked), content_w).len() as u16;
    input_dialog_box(area, rows)
}

/// The API-key dialog's Login button: the box's bottom interior row,
/// right-aligned against the border. `None` when the box is too narrow to
/// host the button without crowding the input row.
pub fn api_key_login_button_area(area: Rect, input: &str) -> Option<Rect> {
    let box_rect = text_input_dialog_box(area, input, true);
    const LABEL: &str = "Login";
    // One cell of padding on each side of the label.
    let button_w = LABEL.len() as u16 + 2;
    // The input row keeps its width: the button may not claim more than
    // roughly half the interior.
    if box_rect.width.saturating_sub(4) < button_w * 2 + 4 {
        return None;
    }
    let button_x = box_rect.x + box_rect.width.saturating_sub(button_w + 2);
    // Bottom interior row, whatever the (input-driven) box height is.
    Some(Rect::new(
        button_x,
        box_rect.y + box_rect.height.saturating_sub(2),
        button_w,
        1,
    ))
}

/// Draw the API-key dialog's Login button: the label in the muted color at
/// rest (the theme's disabled/inactive shade - the same one the LSP
/// "disabled" tag and the Settings off-labels use) and the plain text
/// color while hovered; bold in both states so it reads as a button, not
/// a label. A dialog button has no separate rest-state token to swap FROM
/// (unlike the footer's update button), so the hover state is computed
/// fresh each frame by the caller and handed in through `hovered`.
fn draw_api_key_login_button(buf: &mut Buffer, button: Rect, theme: &Theme, hovered: bool) {
    let fg = if hovered {
        theme.text
    } else {
        theme.text_muted
    };
    draw_text_line_compact(
        buf,
        "Login",
        button.x + 1,
        button.y,
        button.width.saturating_sub(2),
        Style::default()
            .fg(rgba_color(fg))
            .add_modifier(Modifier::BOLD),
    );
}

/// Hint shown in the DeviceLogin box while the background transaction is
/// starting (no device code yet). Static on purpose: the Connecting phase
/// typically lasts well under a second, and the frame cadence here must
/// not depend on a spinner wake.
const DEVICE_LOGIN_CONNECTING_HINT: &str = "Starting sign-in…";

/// Shared box for the single-line text input dialogs (API key for cloud
/// providers, server URL for local providers). `masked` draws the input as
/// `*` (sensitive); `subtitle` shows the env var or an URL example.
#[allow(clippy::too_many_arguments)]
fn render_text_input_dialog(
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
    now: SystemTime,
    cursor: &Cursor,
    title: &str,
    subtitle: &str,
    masked: bool,
    input: &str,
    cursor_pos: usize,
) {
    // Wrap once, from the box's own content width, then size the box from
    // the rows that came out: the painted text and the height can never
    // disagree.
    let content_w = input_dialog_width(area).saturating_sub(4);
    let display = text_input_display(input, masked);
    let wrapped = word_wrap_spans(&display, content_w);
    let box_rect = input_dialog_box(area, wrapped.len() as u16);
    let dialog_y = box_rect.y;
    let content_x = box_rect.x + 2;
    draw_input_dialog_frame(buf, box_rect, theme, title);

    // Subtitle (env var or URL example)
    draw_text_line_compact(
        buf,
        subtitle,
        content_x,
        dialog_y + 2,
        content_w,
        Style::default().fg(rgba_color(theme.text_muted)),
    );

    // Caret geometry: the wrapped row holding `cursor_pos` and the display
    // column inside it. Each row starts at its first kept grapheme, so the
    // caret belongs to the last row starting at or before it. A masked char
    // is one column whatever the source char's byte length, so the caret
    // travels through the character count.
    let caret_at = input.floor_char_boundary(cursor_pos.min(input.len()));
    let caret = if masked {
        input[..caret_at].chars().count()
    } else {
        caret_at
    };
    let (caret_row, caret_col) = wrapped_caret(&wrapped, &display, caret);
    let input_x = content_x;
    let input_y = dialog_y + 4;
    let bg_element = rgba_color(theme.background_panel);
    let max_rows = input_dialog_max_rows(area);
    let first_row = text_input_first_row(caret_row, wrapped.len(), max_rows);
    let visible_rows = wrapped.len().min(usize::from(max_rows));

    for (row, (line, _)) in wrapped
        .iter()
        .enumerate()
        .skip(first_row)
        .take(visible_rows)
    {
        let row_y = input_y + (row - first_row) as u16;
        // Repaint the whole row first: a short last row must not keep glyphs
        // from the previous frame.
        for cx in input_x..input_x + content_w {
            if let Some(cell) = buf.cell_mut((cx, row_y)) {
                cell.set_char(' ');
                cell.set_style(Style::default().bg(bg_element));
            }
        }
        // Grapheme-wise, so a wide (CJK / emoji) glyph lands on its two
        // columns and the next one does not overwrite its second half.
        let mut cx = input_x;
        for (grapheme, w) in graphemes_with_width(line) {
            if cx + w > input_x + content_w {
                break;
            }
            if let Some(cell) = buf.cell_mut((cx, row_y)) {
                if grapheme.len() == 1 {
                    cell.set_char(grapheme.chars().next().unwrap_or(' '));
                } else {
                    cell.set_symbol(grapheme);
                }
                cell.set_style(Style::default().fg(rgba_color(theme.text)).bg(bg_element));
            }
            for dx in 1..w {
                if let Some(cell) = buf.cell_mut((cx + dx, row_y)) {
                    cell.set_diff_option(CellDiffOption::Skip);
                }
            }
            cx += w;
        }
    }

    // Draw cursor at cursor_pos
    let cursor_x = input_x + caret_col;
    let cursor_y = input_y + (caret_row - first_row) as u16;
    if cursor_x < input_x + content_w
        && let Some(cell) = buf.cell_mut((cursor_x, cursor_y))
    {
        // Transparent style: the glyph under the caret stays visible.
        paint_cursor_cell(
            cell,
            cursor.current_state(now),
            bg_element,
            rgba_color(theme.text),
            rgba_color(theme.text_muted),
        );
    }
}
// ── Multi-field registration panel (hooks, MCP servers) ─────────────────
// One shared panel: marker-highlighted labels, wrapped values, click to
// focus. Forms differ only in title, subtitle and per-field label/hint
// text, passed in by the caller - no per-form geometry or render code.

fn mcp_field_label(field: usize) -> &'static str {
    match field {
        0 => "Name",
        1 => "Endpoint",
        2 => "Timeout",
        _ => "API Key",
    }
}

/// Per-field secrecy for the MCP form: the last field (API key) is masked.
fn mcp_field_mask(field: usize) -> bool {
    field >= 3
}

/// Per-field secrecy for the hook form: nothing is secret, show all values.
fn hook_field_mask(_field: usize) -> bool {
    false
}

/// Per-field secrecy for the ACP form: nothing is secret (name + launch
/// command), show all values.
fn acp_field_mask(_field: usize) -> bool {
    false
}

/// Per-field secrecy for the provider form: the last field (API key) is
/// masked, same as the MCP form's key.
fn provider_field_mask(field: usize) -> bool {
    field >= 4
}

/// Per-field secrecy for the station form: only the bearer token is masked.
fn station_field_mask(field: usize) -> bool {
    field == 6
}

fn station_field_label(field: usize) -> &'static str {
    match field {
        0 => "Label",
        1 => "ID",
        2 => "Endpoint",
        3 => "Installation",
        4 => "Workspace",
        5 => "CA cert",
        _ => "Token",
    }
}

fn station_field_hint(field: usize) -> &'static str {
    match field {
        0 => "name shown in the station picker",
        1 => "lowercase letters, digits, - or _",
        2 => "e.g. wss://station.example/rpc",
        3 => "32 hex characters from server startup",
        4 => "32 hex characters from server startup",
        5 => "optional PEM file · blank uses system roots",
        _ => "required for a new station · blank keeps the saved token",
    }
}

fn station_field_placeholder(field: usize) -> &'static str {
    match field {
        0 => "e.g. Team workspace",
        1 => "e.g. team",
        2 => "wss://team.example/rpc",
        3 => "server installation ID",
        4 => "server workspace ID",
        5 => "/path/to/ca.pem",
        _ => "Optional · paste the station bearer token",
    }
}

fn provider_field_label(field: usize) -> &'static str {
    match field {
        0 => "Name",
        1 => "Base URL",
        2 => "Family",
        3 => "Model",
        _ => "API Key",
    }
}

fn provider_field_hint(field: usize) -> &'static str {
    match field {
        0 => "single word · the id the model picker and routing use",
        1 => "e.g. https://api.company.com/v1",
        2 => "openai-compatible (only family supported today)",
        3 => "optional · model name to leave selected for use",
        _ => "optional · stored in the OS keyring · blank keeps the saved key",
    }
}

/// Ghost text drawn while a field is empty. Short on purpose: it must fit
/// the panel's single empty row without affecting geometry.
fn provider_field_placeholder(field: usize) -> &'static str {
    match field {
        0 => "e.g. company-proxy",
        1 => "e.g. https://litellm.corp:4000/v1",
        2 => "openai-compatible",
        3 => "e.g. gpt-4o",
        _ => "Optional · paste the provider API key",
    }
}

fn acp_field_label(field: usize) -> &'static str {
    match field {
        0 => "Name",
        _ => "Command",
    }
}

fn acp_field_hint(field: usize) -> &'static str {
    match field {
        0 => "single word · the model sees it in subagent_call",
        _ => "command args... · the binary must speak ACP over stdio",
    }
}

/// Ghost text drawn while a field is empty. Short on purpose: it must fit
/// the panel's single empty row without affecting geometry.
fn acp_field_placeholder(field: usize) -> &'static str {
    match field {
        0 => "e.g. copilot-cli",
        _ => "e.g. my-agent --acp",
    }
}

fn mcp_field_hint(field: usize) -> &'static str {
    match field {
        0 => "local label shown in the footer · e.g. docs",
        1 => "command args... · or https://host/mcp",
        2 => "HTTP only · seconds per tool call · empty = 30",
        _ => "HTTP only · blank = public · $VAR = env · key = keyring",
    }
}

/// Ghost text drawn while a field is empty. Short on purpose: it must fit
/// the panel's single empty row without affecting geometry.
fn mcp_field_placeholder(field: usize) -> &'static str {
    match field {
        0 => "e.g. docs",
        1 => "e.g. server-cmd --args or https://host/mcp",
        2 => "Optional, default 30s",
        _ => "Optional · $MY_API_KEY or paste the key",
    }
}

/// The hook form has no placeholders yet - empty fields render blank.
fn hook_field_placeholder(_field: usize) -> &'static str {
    ""
}

fn hook_field_label(field: usize) -> &'static str {
    match field {
        0 => "Name",
        1 => "Matcher",
        2 => "Command",
        _ => "Timeout",
    }
}

fn hook_field_hint(field: usize) -> &'static str {
    match field {
        0 => "shown in this list · optional",
        1 => "regex on tool name · empty = all tools",
        2 => "shell command run for each matched tool call",
        _ => "seconds before it is killed · empty = 30",
    }
}

/// Panel width: 56-column floor, grown to fit the panel's static
/// single-line rows when they need more (the demand comes from
/// [`dialog_panel_demand`]); clamped to the terminal. Field values are
/// excluded on purpose - they wrap onto extra rows instead of widening
/// the panel, keeping the cursor grid stable while typing.
pub(crate) fn form_panel_width(area: Rect, demand: usize) -> u16 {
    let wanted = demand.saturating_add(4).max(56) as u16; // +2-cell margin per side
    wanted.min(area.width.saturating_sub(8)).max(30)
}

/// Widest single row a panel draws, from its one-line parts. The per-field
/// label row is marker + 1 gap + hint (the render's layout). Shared by
/// [`dialog_panel_demand`] (dialog-keyed) and `render_form_panel` (which
/// holds the same parts as parameters).
fn panel_static_demand(
    title: &str,
    subtitle: &str,
    label: fn(usize) -> &'static str,
    hint: fn(usize) -> &'static str,
    placeholder: fn(usize) -> &'static str,
    field_count: usize,
) -> usize {
    let label_rows = (0..field_count).map(|field| {
        format!(" {} ", label(field)).chars().count() + 1 + hint(field).chars().count()
    });
    let placeholders = (0..field_count).map(|field| placeholder(field).chars().count());
    let esc_row = title.chars().count() + 1 + 3; // title + gap + "esc"
    [esc_row, subtitle.chars().count()]
        .into_iter()
        .chain(label_rows)
        .chain(placeholders)
        .max()
        .unwrap_or(0)
}

/// Width (columns) the panel's static single-line rows demand: the widest
/// among the title+esc header, the subtitle, each label+hint row and each
/// placeholder. `None` (no panel open) yields 0 → the base width. Field
/// values never participate - they wrap instead of widening the panel.
pub(crate) fn dialog_panel_demand(dialog: Option<&DialogType>) -> usize {
    let Some(dialog) = dialog else {
        return 0;
    };
    match dialog {
        DialogType::HookInput { event, .. } => {
            let subtitle = if *event == "PostToolUse" {
                "PostToolUse · runs after each tool call"
            } else {
                "PreToolUse · runs before each tool call"
            };
            panel_static_demand(
                "Add Hook",
                subtitle,
                hook_field_label,
                hook_field_hint,
                hook_field_placeholder,
                4,
            )
        }
        DialogType::McpForm { .. } => panel_static_demand(
            "Add MCP server",
            "stdio or Streamable HTTP · Enter saves",
            mcp_field_label,
            mcp_field_hint,
            mcp_field_placeholder,
            4,
        ),
        DialogType::AcpForm { .. } => panel_static_demand(
            "Add ACP agent",
            "Agent Client Protocol · Enter saves",
            acp_field_label,
            acp_field_hint,
            acp_field_placeholder,
            2,
        ),
        DialogType::ProviderForm { .. } => panel_static_demand(
            "Add provider",
            "Custom LLM endpoint · Enter saves",
            provider_field_label,
            provider_field_hint,
            provider_field_placeholder,
            5,
        ),
        DialogType::StationForm { .. } => panel_static_demand(
            "Add station",
            "Remote WSS station · Enter saves",
            station_field_label,
            station_field_hint,
            station_field_placeholder,
            7,
        ),
        _ => 0,
    }
}

pub(crate) const fn form_panel_content_w(panel_w: u16) -> u16 {
    panel_w.saturating_sub(4)
}

/// Rows a value occupies when hard-wrapped at `cols` chars. Char-based on
/// purpose: identical to `word_ops::move_visual_line`, so cursor math and
/// rendering can never disagree.
fn form_field_row_count(value: &str, cols: usize) -> usize {
    value.chars().count().div_ceil(cols.max(1)).max(1)
}

/// Per-field vertical geometry, offsets relative to the panel top.
pub(crate) struct FormFieldGeometry {
    /// Row of the highlighted label.
    pub(crate) label_y: u16,
    /// First row of the (possibly wrapped) value.
    pub(crate) value_y: u16,
    /// How many rows the wrapped value occupies.
    pub(crate) rows: usize,
}

pub(crate) fn form_field_geometries(
    dialog_y: u16,
    fields: &[&str],
    cols: usize,
) -> Vec<FormFieldGeometry> {
    let mut out = Vec::with_capacity(fields.len());
    let mut y = dialog_y + 4; // top pad · title · subtitle · gap
    for value in fields {
        let rows = form_field_row_count(value, cols);
        // label · margin · value… · margin (before the next label)
        out.push(FormFieldGeometry {
            label_y: y,
            value_y: y + 2,
            rows,
        });
        y += 3 + rows as u16;
    }
    out
}

/// Shared geometry for a registration panel:
/// `(x, y, w, h, content_x, content_w)`. Mirrors [`render_form_panel`].
pub(crate) fn form_panel_metrics(
    area: Rect,
    demand: usize,
    fields: &[&str],
) -> (u16, u16, u16, u16, u16, usize) {
    let w = form_panel_width(area, demand);
    let cols = form_panel_content_w(w) as usize;
    let field_rows: u16 = fields
        .iter()
        .map(|v| 3 + form_field_row_count(v, cols) as u16) // label + margins + values
        .sum();
    // top pad · title · subtitle · gap · fields · bottom pad (footer removed)
    let h = 5 + field_rows;
    let x = area.x + area.width.saturating_sub(w) / 2;
    let y = area.y + area.height.saturating_sub(h) / 2;
    (x, y, w, h, x + 2, cols)
}

/// Shared visible layout for a registration panel. The panel is clamped to
/// the terminal and its body scrolls just enough to keep `active_field`
/// visible. Rendering, hit-testing and mouse geometry all consume this same
/// layout so the painted row and the clicked row cannot drift apart.
pub(crate) struct FormPanelViewport {
    pub(crate) x: u16,
    pub(crate) y: u16,
    pub(crate) w: u16,
    pub(crate) h: u16,
    pub(crate) content_x: u16,
    pub(crate) cols: usize,
    pub(crate) body_y: u16,
    pub(crate) body_rows: usize,
    pub(crate) scroll: usize,
    pub(crate) geoms: Vec<FormFieldGeometry>,
}

pub(crate) fn form_panel_viewport(
    area: Rect,
    demand: usize,
    fields: &[&str],
    active_field: usize,
) -> FormPanelViewport {
    let (x, _, w, full_h, content_x, cols) = form_panel_metrics(area, demand, fields);
    let h = full_h.min(area.height);
    let y = area.y + area.height.saturating_sub(h) / 2;
    let mut geoms = form_field_geometries(0, fields, cols);
    for geom in &mut geoms {
        geom.label_y = geom.label_y.saturating_sub(4);
        geom.value_y = geom.value_y.saturating_sub(4);
    }
    let body_rows = geoms
        .last()
        .map_or(0, |geom| geom.label_y as usize + 3 + geom.rows);
    let visible_rows = h.saturating_sub(5) as usize;
    let max_scroll = body_rows.saturating_sub(visible_rows);
    let scroll = if visible_rows == 0 || body_rows <= visible_rows {
        0
    } else if let Some(active) = geoms.get(active_field) {
        let top = active.label_y as usize;
        let field_rows = 2 + active.rows;
        if field_rows <= visible_rows {
            (top + field_rows)
                .saturating_sub(visible_rows)
                .min(max_scroll)
        } else if active.rows <= visible_rows {
            let value_end = active.value_y as usize + active.rows;
            value_end.saturating_sub(visible_rows).min(max_scroll)
        } else {
            (active.value_y as usize).min(max_scroll)
        }
    } else {
        0
    };
    FormPanelViewport {
        x,
        y,
        w,
        h,
        content_x,
        cols,
        body_y: y + 4,
        body_rows,
        scroll,
        geoms,
    }
}

/// WCAG relative luminance - decides which text family stays readable.
fn relative_luminance(c: RGBA) -> f32 {
    let channel = |v: u8| {
        let s = f32::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    let (r, g, b, _) = c.to_ints();
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// Marker text color adapted to the THEME, not just the highlight: dark
/// themes (morpheus) get near-white, light themes (sakura) near-black, so the
/// label keeps contrast both against the primary swatch and the panel.
fn hook_marker_fg(theme: &Theme) -> Color {
    if relative_luminance(theme.background) < 0.5 {
        Color::Rgb(245, 245, 245)
    } else {
        Color::Rgb(30, 30, 30)
    }
}

/// Map a click position to `(field, char index)` - labels focus the field,
/// value rows also position the cursor. `None` when the click lands on
/// padding inside the panel; the caller decides outside-panel dismissal.
/// Shared with the app's drag-selection handling, which reuses the same
/// char grid the renderer paints.
pub(crate) fn form_panel_hit_field(
    area: Rect,
    demand: usize,
    fields: &[&str],
    x: u16,
    y: u16,
) -> Option<(usize, Option<usize>)> {
    form_panel_hit_field_at(area, demand, fields, 0, x, y)
}

pub(crate) fn form_panel_hit_field_at(
    area: Rect,
    demand: usize,
    fields: &[&str],
    active_field: usize,
    x: u16,
    y: u16,
) -> Option<(usize, Option<usize>)> {
    let layout = form_panel_viewport(area, demand, fields, active_field);
    let body_end = layout.body_y + layout.h.saturating_sub(5);
    let inside_panel =
        x >= layout.x && x < layout.x + layout.w && y >= layout.y && y < layout.y + layout.h;
    if !inside_panel || y < layout.body_y || y >= body_end {
        return None;
    }
    let rel = (y - layout.body_y) as usize + layout.scroll;
    if rel >= layout.body_rows {
        return None;
    }
    for (field, g) in layout.geoms.iter().enumerate() {
        let label_y = g.label_y as usize;
        let value_y = g.value_y as usize;
        if rel == label_y {
            return Some((field, None));
        }
        if rel >= value_y && rel < value_y + g.rows {
            let line = rel - value_y;
            let col = x.saturating_sub(layout.content_x) as usize;
            let char_idx = (line * layout.cols + col).min(fields[field].chars().count());
            return Some((field, Some(char_idx)));
        }
    }
    None
}

/// Byte offset of the `char_idx`-th character, clamped to the end.
/// Shared with the app's drag-selection handling (anchor/extend reuse the
/// click grid, so highlight, cursor and selection never disagree).
pub(crate) fn byte_at_char(value: &str, char_idx: usize) -> usize {
    value
        .char_indices()
        .nth(char_idx)
        .map_or(value.len(), |(i, _)| i)
}

/// Click handling shared by the registration panels (hooks, MCP servers):
/// outside the panel dismisses, inside focuses the clicked field (labels)
/// and moves the insertion point (value rows); a click is a new caret, so
/// any drag selection dies here. Padding just consumes.
#[allow(clippy::too_many_arguments)]
fn focus_form_field(
    area: Rect,
    x: u16,
    y_click: u16,
    demand: usize,
    values: &[&str],
    field: &mut usize,
    cursor_pos: &mut usize,
    selection: &mut Option<DragSelection<usize>>,
) -> DialogAction {
    let layout = form_panel_viewport(area, demand, values, *field);
    let inside = x >= layout.x
        && x < layout.x + layout.w
        && y_click >= layout.y
        && y_click < layout.y + layout.h;
    if !inside {
        // Click outside the registration panel → dismiss (same
        // rule as the other text-input dialogs).
        return DialogAction::Dismissed;
    }
    if let Some((clicked_field, char_idx)) =
        form_panel_hit_field_at(area, demand, values, *field, x, y_click)
    {
        *field = clicked_field;
        *cursor_pos = match char_idx {
            Some(ci) => byte_at_char(values[clicked_field], ci),
            None => values[clicked_field].len(),
        };
        *selection = None;
    }
    DialogAction::Consumed
}

/// Registration panel shared by the hook and MCP-server forms - borderless,
/// filled with the sidebar's `background_panel` like the rename prompt.
/// Every field label wears a primary-color marker highlight (text tone
/// adapts to the theme), values keep breathing margins around them, wrap
/// onto extra rows instead of running off-panel, and clicking a label or
/// value focuses that field.
#[allow(clippy::too_many_arguments)]
fn render_form_panel(
    buf: &mut Buffer,
    area: Rect,
    theme: &Theme,
    now: SystemTime,
    cursor: &Cursor,
    title: &str,
    subtitle: &str,
    label: fn(usize) -> &'static str,
    hint: fn(usize) -> &'static str,
    placeholder: fn(usize) -> &'static str,
    // Per-field secrecy: masked fields render one `•` per character
    // instead of the value, so a typed API key never reaches the screen
    // (and thus never reaches terminal scrollback or tmux captures).
    // Geometry, cursor and hit-testing keep using the REAL value - the
    // masked string has the same character count, so nothing shifts.
    mask: fn(usize) -> bool,
    fields: &[&str],
    active_field: usize,
    cursor_pos: usize,
    selection: Option<DragSelection<usize>>,
) {
    let demand = panel_static_demand(title, subtitle, label, hint, placeholder, fields.len());
    let layout = form_panel_viewport(area, demand, fields, active_field);
    let FormPanelViewport {
        x: dialog_x,
        y: dialog_y,
        w: dialog_w,
        h: dialog_h,
        content_x,
        cols,
        body_y,
        scroll,
        geoms,
        ..
    } = layout;
    let content_w = cols as u16;
    let body_end = body_y + dialog_h.saturating_sub(5);

    // Solid background panel - same color as the history sidebar, a bare
    // floating surface with no border characters (rename-prompt style).
    let bg_color = rgba_color(theme.background_panel);
    clear_dialog_surface(
        buf,
        Rect::new(dialog_x, dialog_y, dialog_w, dialog_h),
        bg_color,
    );

    // Header row: bold title left, muted "esc" right (rename-prompt style).
    let header_y = dialog_y + 1;
    draw_text_line_compact(
        buf,
        title,
        content_x,
        header_y,
        content_w,
        Style::default()
            .fg(rgba_color(theme.text))
            .add_modifier(Modifier::BOLD),
    );
    let esc_hint = "esc";
    draw_text_line_compact(
        buf,
        esc_hint,
        dialog_x + dialog_w - 2 - esc_hint.len() as u16,
        header_y,
        esc_hint.len() as u16,
        Style::default().fg(rgba_color(theme.text_muted)),
    );

    // Subtitle row (muted).
    draw_text_line_compact(
        buf,
        subtitle,
        content_x,
        dialog_y + 2,
        content_w,
        Style::default().fg(rgba_color(theme.text_muted)),
    );

    // Field blocks: marker-highlighted label, margin, wrapped value, margin.
    let cursor_state = cursor.current_state(now);
    let marker_fg = hook_marker_fg(theme);
    for (field, value) in fields.iter().enumerate() {
        let g = &geoms[field];
        let focused = field == active_field;
        let field_label = label(field);
        let label_row = g.label_y as usize;
        let label_y = body_y.saturating_add((label_row.saturating_sub(scroll)) as u16);
        let label_visible = label_row >= scroll
            && label_row < scroll.saturating_add(body_end.saturating_sub(body_y) as usize);

        // Marker-highlighted label: " Name " drawn on the theme's primary -
        // focused fields go bold so the active one stands out.
        let marked = format!(" {field_label} ");
        let mut mark_style = Style::default().fg(marker_fg).bg(rgba_color(theme.primary));
        if focused {
            mark_style = mark_style.add_modifier(Modifier::BOLD);
        }
        if label_visible {
            for (i, ch) in marked.chars().enumerate() {
                let cx = content_x + i as u16;
                if cx >= content_x + content_w {
                    break;
                }
                if let Some(cell) = buf.cell_mut((cx, label_y)) {
                    cell.set_char(ch);
                    cell.set_style(mark_style);
                }
            }
            let hint_x = content_x + marked.chars().count() as u16 + 1;
            draw_text_line_compact(
                buf,
                hint(field),
                hint_x,
                label_y,
                content_w.saturating_sub(marked.chars().count() as u16 + 1),
                Style::default().fg(rgba_color(theme.text_muted)),
            );
        }

        // Wrapped value rows with the blinking block cursor on the line that
        // holds the insertion point. Empty fields show their placeholder in
        // the muted tone instead; geometry and hit-testing keep using the
        // real (empty) value, so the panel never shifts while typing.
        let cursor_at = cursor_pos.min(value.len());
        let cursor_at = value.floor_char_boundary(cursor_at);
        let char_before = value[..cursor_at].chars().count();
        // Secret fields render one `•` per character instead of the value,
        // so a typed API key never reaches the screen (and never lands in
        // terminal scrollback or tmux captures). The masked string has the
        // same character count as the real value, so geometry, cursor and
        // hit-testing are unaffected.
        let masked = !value.is_empty() && mask(field);
        let shown: String = if value.is_empty() {
            placeholder(field).to_string()
        } else if masked {
            "•".repeat(value.chars().count())
        } else {
            value.to_string()
        };
        let shown = &shown;
        let shown_fg = if value.is_empty() {
            rgba_color(theme.text_muted)
        } else {
            rgba_color(theme.text)
        };
        let total_chars = shown.chars().count();
        for r in 0..g.rows {
            let start_char = r * cols;
            let end_char = ((r + 1) * cols).min(total_chars);
            let rel_row = g.value_y as usize + r;
            let row_y = body_y.saturating_add(rel_row.saturating_sub(scroll) as u16);
            if rel_row < scroll || row_y >= body_end {
                continue;
            }
            let line: String = shown
                .chars()
                .skip(start_char)
                .take(end_char - start_char)
                .collect();
            for (i, ch) in line.chars().enumerate() {
                let cx = content_x + i as u16;
                if cx >= content_x + content_w {
                    break;
                }
                if let Some(cell) = buf.cell_mut((cx, row_y)) {
                    cell.set_char(ch);
                    cell.set_style(Style::default().fg(shown_fg).bg(bg_color));
                }
            }
            if focused && char_before >= start_char && char_before <= end_char {
                let col = char_before - start_char;
                let cx = content_x + col.min(cols.saturating_sub(1)) as u16;
                if cx < content_x + content_w
                    && let Some(cell) = buf.cell_mut((cx, row_y))
                {
                    // Transparent style: the glyph under the caret stays
                    // visible (same look as the chat prompt cursor).
                    paint_cursor_cell(
                        cell,
                        cursor_state,
                        bg_color,
                        rgba_color(theme.text),
                        rgba_color(theme.text_muted),
                    );
                }
            }
        }
        // Drag selection over this field's value: paint the covered cells
        // with the text/background colors swapped (dark text on a light
        // bar - the same look as the chat prompt's selection). The grid
        // is the one `form_panel_hit_field` maps clicks onto (plain
        // char slicing, `cols` per row), so highlight and hit-testing
        // cannot drift.
        if let Some(sel) = &selection
            && let Some((s, e)) = sel.range_for(field, value.len())
        {
            let start_char = value[..s].chars().count();
            let end_char = value[..e].chars().count();
            for ci in start_char..end_char {
                let (r, c) = (ci / cols, ci % cols);
                if r >= g.rows {
                    break;
                }
                let rel_row = g.value_y as usize + r;
                let row_y = body_y.saturating_add(rel_row.saturating_sub(scroll) as u16);
                if rel_row < scroll || row_y >= body_end {
                    continue;
                }
                if let Some(cell) = buf.cell_mut((content_x + c as u16, row_y)) {
                    cell.set_fg(bg_color);
                    cell.set_bg(shown_fg);
                }
            }
        }
    }
}

#[cfg(test)]
mod confirm_width_tests {
    use super::{confirm_dialog_h, confirm_dialog_w, confirm_options_y};

    #[test]
    fn confirm_width_stays_at_classic_minimum_for_short_messages() {
        assert_eq!(confirm_dialog_w("Delete session?", 120), 30);
    }

    #[test]
    fn confirm_height_keeps_the_classic_box_for_short_messages() {
        assert_eq!(confirm_dialog_h("Delete session?"), 7);
        assert_eq!(confirm_dialog_h("Line one\nLine two"), 7);
        assert_eq!(confirm_options_y(8, 7), 12);
    }

    #[test]
    fn confirm_height_grows_with_a_multi_line_explanation() {
        let message = "One\nTwo\nThree\nFour";
        let height = confirm_dialog_h(message);
        assert_eq!(height, 9);
        // The options row sits below every message line (no overlap).
        let options_y = confirm_options_y(0, height);
        assert_eq!(options_y, 6);
        assert!(options_y >= 2 + 3);
    }

    #[test]
    fn confirm_width_grows_to_fit_long_message_with_padding() {
        let msg = "Forget the API key for anthropic provider?";
        assert_eq!(confirm_dialog_w(msg, 120), msg.len() as u16 + 4);
    }

    #[test]
    fn confirm_width_is_capped_to_available_area() {
        let msg = "Forget the API key for a very long provider name?";
        assert_eq!(confirm_dialog_w(msg, 40), 36);
    }
}

#[cfg(test)]
mod hook_panel_tests {
    use super::*;
    use crate::theme::ThemeRegistry;
    use morpheus_tui::core::types::{MouseButton, MouseEventType, MouseModifiers};
    #[test]
    fn marker_fg_adapts_to_theme_background() {
        let registry = ThemeRegistry::new();
        let morpheus = registry
            .themes
            .iter()
            .find(|t| t.name == "morpheus")
            .expect("morpheus theme")
            .theme
            .clone();
        let sakura = registry
            .themes
            .iter()
            .find(|t| t.name == "sakura")
            .expect("sakura theme")
            .theme
            .clone();

        // Dark background → light marker text; light background → dark.
        assert!(
            relative_luminance(morpheus.background) < 0.5,
            "morpheus is a dark theme"
        );
        assert!(matches!(
            hook_marker_fg(&morpheus),
            Color::Rgb(245, 245, 245)
        ));
        assert!(
            relative_luminance(sakura.background) >= 0.5,
            "sakura is a light theme"
        );
        assert!(matches!(hook_marker_fg(&sakura), Color::Rgb(30, 30, 30)));
    }

    #[test]
    fn hit_field_maps_labels_and_value_rows() {
        let area = Rect::new(0, 0, 80, 30);
        let values = ["block rm", "", "exit 2", ""];
        let demand = dialog_panel_demand(None);
        let (dialog_x, dialog_y, _, _, content_x, cols) = form_panel_metrics(area, demand, &values);
        let geoms = form_field_geometries(dialog_y, &values, cols);

        // Label row focuses the field without moving the cursor.
        assert_eq!(
            form_panel_hit_field(area, demand, &values, content_x + 2, geoms[0].label_y,),
            Some((0, None))
        );
        // Value row positions the cursor at the clicked character.
        let col_of_x = 3usize; // third char of "exit 2"
        assert_eq!(
            form_panel_hit_field(
                area,
                demand,
                &values,
                content_x + col_of_x as u16,
                geoms[2].value_y,
            ),
            Some((2, Some(col_of_x)))
        );
        // Padding inside the panel is not a field.
        assert_eq!(
            form_panel_hit_field(area, demand, &values, dialog_x + 1, dialog_y + 1),
            None
        );
    }

    #[test]
    fn issue_destination_picker_separates_title_and_close_and_clicks_the_painted_row() {
        use morpheus::github::issues::routing::{Routing, Setting};

        let options: Vec<_> = Setting::Destination
            .choices(&Routing::default())
            .iter()
            .enumerate()
            .map(|(index, choice)| (index.to_string(), choice.label()))
            .collect();
        let title = Setting::Destination.title();
        let subtitle = "Reports create a new session or pane.";
        let area = Rect::new(0, 0, 40, 14);
        let width = agent_config_dialog_w(title, Some(subtitle), &options, area.width);
        let filter = FilterState::new();
        let layout = filter.layout(0, options.len(), 10, width, width, area, true, false);
        let mut state = DialogState::new();
        state.show(DialogType::AgentConfigList {
            title: title.into(),
            subtitle: Some(subtitle.into()),
            current: "0".into(),
            options,
            search: false,
            filter,
        });
        let theme = ThemeRegistry::new().default_theme().clone();
        let mut buffer = Buffer::empty(area);
        state.render(&mut buffer, area, &theme, SystemTime::now());
        let row = |y| {
            (0..area.width)
                .map(|x| buffer.cell((x, y)).unwrap().symbol())
                .collect::<String>()
        };
        let header = row(layout.y);
        assert!(header.contains(title));
        assert!(header.contains(" esc"));
        assert!(row(layout.row_y(0)).contains("New background session"));
        assert!(row(layout.row_y(1)).contains("New visible session"));
        assert!(row(layout.row_y(2)).contains("New agent pane in this chat"));
        assert!(row(layout.row_y(3)).contains("External agent in background"));

        let mouse = MouseEvent::new(
            MouseEventType::Up,
            MouseButton::Left,
            layout.x + 3,
            layout.row_y(2),
            MouseModifiers::none(),
        );
        assert_eq!(
            state.handle_mouse(&mouse, area, &theme),
            DialogAction::Confirmed
        );
        assert!(matches!(
            state.current().map(|instance| &instance.dialog_type),
            Some(DialogType::AgentConfigList { filter, .. }) if filter.selected == 2
        ));
    }

    #[test]
    fn dialog_click_focuses_field_and_moves_cursor() {
        let mut state = DialogState::new();
        state.show(DialogType::HookInput {
            event: crate::routes::settings::PRE_TOOL_USE_EVENT,
            editing_index: None,
            name: String::new(),
            matcher: String::new(),
            command: "exit 2".into(),
            timeout: String::new(),
            field: 0,
            cursor_pos: 0,
            selection: None,
        });
        let area = Rect::new(0, 0, 80, 30);
        let values = ["", "", "exit 2", ""];
        let demand = state
            .stack
            .last()
            .map_or(0, |d| dialog_panel_demand(Some(&d.dialog_type)));
        let (_dialog_x, dialog_y, _, _, content_x, cols) =
            form_panel_metrics(area, demand, &values);

        // Click the Command value row at the 'i' column.
        let cmd_geom_row = form_field_geometries(dialog_y, &values, cols)[2].value_y;
        let click = MouseEvent::new(
            MouseEventType::Down,
            MouseButton::Left,
            content_x + 2,
            cmd_geom_row,
            MouseModifiers::none(),
        );
        let theme = ThemeRegistry::new().default_theme().clone();
        assert_eq!(
            state.handle_mouse(&click, area, &theme),
            DialogAction::Consumed
        );
        assert!(
            matches!(
                state.current().map(|d| &d.dialog_type),
                Some(DialogType::HookInput { field, cursor_pos, .. })
                    if *field == 2 && *cursor_pos == 2
            ),
            "click must focus Command and park the cursor on 'i'"
        );

        // Outside the panel dismisses.
        let outside = MouseEvent::new(
            MouseEventType::Down,
            MouseButton::Left,
            1,
            1,
            MouseModifiers::none(),
        );
        assert_eq!(
            state.handle_mouse(&outside, area, &theme),
            DialogAction::Dismissed
        );
    }

    #[test]
    fn short_viewport_scrolls_to_the_active_field_and_keeps_hit_testing_aligned() {
        let area = Rect::new(0, 0, 60, 7);
        let values = ["first", "second", "third", "fourth"];
        let demand = dialog_panel_demand(None);
        let layout = form_panel_viewport(area, demand, &values, 3);
        assert!(layout.h <= area.height);
        assert!(layout.scroll > 0, "the last field must scroll into view");
        let field = &layout.geoms[3];
        let value_row = field.value_y as usize;
        assert!(value_row >= layout.scroll);
        let value_y = layout.body_y + (value_row - layout.scroll) as u16;
        assert!(value_y < layout.body_y + layout.h.saturating_sub(5));
        assert_eq!(
            form_panel_hit_field_at(area, demand, &values, 3, layout.content_x + 1, value_y),
            Some((3, Some(1)))
        );
        let body_end = layout.body_y + layout.h.saturating_sub(5);
        assert!(body_end >= layout.body_y && body_end < layout.y + layout.h);
        assert_eq!(
            form_panel_hit_field_at(area, demand, &values, 3, layout.content_x + 1, body_end),
            None,
            "the bottom padding row is outside the rendered body"
        );
    }

    #[test]
    fn short_viewport_renders_utf8_without_splitting_the_caret() {
        use std::time::SystemTime;
        let theme = ThemeRegistry::new().default_theme().clone();
        let area = Rect::new(0, 0, 60, 7);
        let cursor = Cursor::new();
        let now = SystemTime::now();
        let values = ["", "", "", "olá 🌍"];
        let mut buf = Buffer::empty(area);
        render_form_panel(
            &mut buf,
            area,
            &theme,
            now,
            &cursor,
            "Add Hook",
            "PreToolUse · runs before each tool call",
            hook_field_label,
            hook_field_hint,
            hook_field_placeholder,
            hook_field_mask,
            &values,
            3,
            "olá ".len() + 1,
            None,
        );
        let text: String = (area.y..area.bottom())
            .flat_map(|y| (area.x..area.right()).map(move |x| (x, y)))
            .map(|(x, y)| buf.cell((x, y)).unwrap().symbol().to_string())
            .collect();
        assert!(text.contains('🌍'), "{text:?}");
    }

    #[test]
    fn margins_and_wrap_grow_the_panel() {
        let area = Rect::new(0, 0, 80, 60);
        let single = ["", "", "", ""];
        let demand = dialog_panel_demand(None);
        let (_, _, _, h_single, _, cols) = form_panel_metrics(area, demand, &single);

        // Every field carries label + top/bottom margins.
        assert_eq!(h_single as usize, 5 + 4 * (3 + 1));

        // A value one char past `cols` adds exactly one wrapped row (+margin).
        let long = format!("a{}", "b".repeat(cols));
        let wrapped = ["", "", long.as_str(), ""];
        let (_, _, _, h_wrapped, _, _) = form_panel_metrics(area, demand, &wrapped);
        assert_eq!(h_wrapped, h_single + 1);
    }

    #[test]
    fn empty_fields_show_placeholders_until_typed() {
        use std::time::SystemTime;
        let theme = ThemeRegistry::new().default_theme().clone();
        let area = Rect::new(0, 0, 80, 30);
        let cursor = Cursor::new();
        let now = SystemTime::now();
        // Hints repeat placeholder-like words ("e.g. docs"), so assertions
        // read the VALUE row of each field instead of the whole buffer.
        let value_row_text = |buf: &Buffer, content_x: u16, y: u16| -> String {
            (content_x..area.right())
                .map(|x| {
                    buf.cell((x, y))
                        .map(|c| c.symbol().to_string())
                        .unwrap_or_default()
                })
                .collect::<String>()
                .trim_end()
                .to_string()
        };
        let render = |buf: &mut Buffer, values: &[&str], field: usize, cursor_pos: usize| {
            render_form_panel(
                buf,
                area,
                &theme,
                now,
                &cursor,
                "Add MCP server",
                "stdio or Streamable HTTP · Enter saves",
                mcp_field_label,
                mcp_field_hint,
                mcp_field_placeholder,
                mcp_field_mask,
                values,
                field,
                cursor_pos,
                None,
            );
        };

        // Each render focuses a different field: the focused one carries
        // the cursor block over its first cell, so only unfocused rows are
        // asserted character-exact.
        // All four MCP fields: the render's width demand comes from the
        // fields it receives, so the grid above (McpForm demand, which
        // includes the API-key hint's pull) only matches with the full set.
        let empty = ["", "", "", ""];
        // The grid is derived from the MCP form's demand, not the base
        // width - its API-key hint widens the panel past 56 columns.
        let demand = dialog_panel_demand(Some(&DialogType::McpForm {
            name: String::new(),
            endpoint: String::new(),
            timeout: String::new(),
            api_key: String::new(),
            field: 0,
            cursor_pos: 0,
            selection: None,
        }));
        let (_, dialog_y, _, _, content_x, cols) = form_panel_metrics(area, demand, &empty);
        let geoms = form_field_geometries(dialog_y, &empty, cols);

        let mut buf = Buffer::empty(area);
        render(&mut buf, &empty, 1, 0);
        assert_eq!(
            value_row_text(&buf, content_x, geoms[0].value_y),
            "e.g. docs",
            "unfocused empty name shows its placeholder"
        );

        let mut buf = Buffer::empty(area);
        render(&mut buf, &empty, 0, 0);
        assert_eq!(
            value_row_text(&buf, content_x, geoms[2].value_y),
            "Optional, default 30s",
            "unfocused empty timeout shows its placeholder"
        );

        // Typed values replace the ghost text entirely (focus the middle
        // field so the asserted rows carry no cursor block).
        let filled = ["docs", "my-server", "45", ""];
        let (_, dialog_y, _, _, content_x, cols) = form_panel_metrics(area, demand, &filled);
        let geoms = form_field_geometries(dialog_y, &filled, cols);
        let mut buf = Buffer::empty(area);
        render(&mut buf, &filled, 1, 0);
        assert_eq!(value_row_text(&buf, content_x, geoms[0].value_y), "docs");
        assert_eq!(value_row_text(&buf, content_x, geoms[2].value_y), "45");
    }

    fn entry(provider: &str, model: &str) -> ModelEntry {
        ModelEntry {
            provider: provider.to_string(),
            model: model.to_string(),
        }
    }

    #[test]
    fn model_filter_empty_matches_everything() {
        assert!(model_entry_matches_filter(
            &entry("openrouter", "deepseek-v4-pro"),
            ""
        ));
    }

    #[test]
    fn model_filter_matches_model_name_case_insensitive() {
        assert!(model_entry_matches_filter(
            &entry("openrouter", "deepseek-v4-pro"),
            "DEEPSEEK"
        ));
        assert!(!model_entry_matches_filter(
            &entry("openrouter", "deepseek-v4-pro"),
            "gpt"
        ));
    }

    #[test]
    fn model_filter_matches_provider_isolating_its_group() {
        // Searching by provider keeps every model of that provider, not just
        // models whose name contains the provider string.
        assert!(model_entry_matches_filter(
            &entry("openrouter", "deepseek-v4-pro"),
            "openrouter"
        ));
        assert!(model_entry_matches_filter(
            &entry("OpenRouter", "gpt-5"),
            "openrouter"
        ));
        assert!(!model_entry_matches_filter(
            &entry("nvidia", "deepseek-v4-pro"),
            "openrouter"
        ));
    }
}

#[cfg(test)]
mod model_list_mouse_tests {
    use super::{DialogAction, DialogState, DialogType};
    use crate::theme::ThemeRegistry;
    use morpheus::ModelEntry;
    use morpheus_tui::core::types::{MouseButton, MouseEvent, MouseEventType, MouseModifiers};
    use ratatui::layout::Rect;

    fn entry(provider: &str, model: &str) -> ModelEntry {
        ModelEntry {
            provider: provider.to_string(),
            model: model.to_string(),
        }
    }

    fn mouse(event_type: MouseEventType, x: u16, y: u16) -> MouseEvent {
        MouseEvent::new(event_type, MouseButton::Left, x, y, MouseModifiers::none())
    }

    #[test]
    fn model_hover_moves_selection_without_confirming() {
        let mut state = DialogState::new();
        state.show(DialogType::ModelList {
            models: vec![
                entry("", "auto"),
                entry("provider", "model-a"),
                entry("provider", "model-b"),
            ],
            current: "auto".into(),
            filter: String::new(),
            loading: false,
        });

        let area = Rect::new(0, 0, 80, 24);
        let theme = ThemeRegistry::new().default_theme().clone();

        // At 80x24 the list starts at y=10: provider header, auto, provider
        // header, model-a, model-b. Hovering model-a must move the highlight
        // but must not execute the selection.
        let action = state.handle_mouse(&mouse(MouseEventType::Move, 20, 13), area, &theme);
        assert_eq!(action, DialogAction::Consumed);
        assert_eq!(state.current().unwrap().selected, 1);
        assert!(state.visible());

        let click = state.handle_mouse(&mouse(MouseEventType::Up, 20, 13), area, &theme);
        assert_eq!(click, DialogAction::Confirmed);
        assert_eq!(state.current().unwrap().selected, 1);
    }
}

#[cfg(test)]
mod shortcuts_tests {
    use super::{SHORTCUTS, ShortcutLine};

    /// The Key rows of one section: everything that follows its `Header`
    /// until the next `Header`, gaps skipped.
    fn section_keys(name: &str) -> Vec<(&'static str, &'static str)> {
        let start = SHORTCUTS
            .iter()
            .position(|l| matches!(l, ShortcutLine::Header(t) if *t == name))
            .unwrap_or_else(|| panic!("{name} section must exist"));
        SHORTCUTS[start + 1..]
            .iter()
            .take_while(|l| !matches!(l, ShortcutLine::Header(_)))
            .filter_map(|l| match l {
                ShortcutLine::Key(k, d) => Some((*k, *d)),
                _ => None,
            })
            .collect()
    }

    /// The right-panel section must end with the function-key owner
    /// switches the corner hints advertise: F1 Subagent, F2 Bash, F3
    /// TODO, F4 mixed - in that order, so the help teaches the same
    /// mapping the hint labels show.
    /// A selection must never expose colors from the screen behind the
    /// dialog: clearing resets the foreground, and the highlight resolves
    /// transparent cells to the dialog's own ink and panel.
    #[test]
    fn selection_does_not_leak_background_colors_through_cleared_cells() {
        use super::{DialogState, DialogType, shortcuts_copy_rows, shortcuts_layout};
        use crate::theme::{ThemeRegistry, rgba_color};
        use ratatui::buffer::Buffer;
        use ratatui::layout::Rect;
        use ratatui::style::Color;
        use std::time::SystemTime;

        let registry = ThemeRegistry::new();
        let theme = registry.default_theme().clone();
        let area = Rect::new(0, 0, 100, 30);
        let warning = rgba_color(theme.warning);
        let panel = rgba_color(theme.background_panel);
        let text = rgba_color(theme.text);
        let mut buf = Buffer::empty(area);
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                if let Some(cell) = buf.cell_mut((x, y)) {
                    cell.set_char('x');
                    cell.set_fg(warning);
                    cell.set_bg(Color::Rgb(0x33, 0x33, 0x33));
                }
            }
        }
        let mut state = DialogState::new();
        state.show(DialogType::Shortcuts {
            scroll: 0,
            selection: None,
            sel_width: 0,
        });
        let layout = shortcuts_layout(area);
        let row_y = layout.dialog_y + 3;
        let row_x = layout.dialog_x + 2;
        let inner_w = layout.dialog_w - 4;
        let row_len = shortcuts_copy_rows(layout.key_col, inner_w)[0]
            .chars()
            .count() as u16;
        assert!(state.shortcuts_begin_selection(row_x, row_y, area));
        assert!(state.shortcuts_extend_selection(row_x + row_len - 1, row_y, area));
        state.render(&mut buf, area, &theme, SystemTime::now());

        for y in layout.dialog_y..layout.dialog_y + layout.dialog_h {
            for x in layout.dialog_x..layout.dialog_x + layout.dialog_w {
                let cell = &buf[(x, y)];
                assert_ne!(cell.fg, warning, "stale fg leaked at ({x},{y})");
                assert_ne!(cell.bg, warning, "stale fg leaked into bg at ({x},{y})");
            }
        }
        let gap = &buf[(row_x + 6, row_y)];
        assert_eq!(gap.bg, text, "selected gap keeps the highlight background");
        assert_eq!(gap.fg, panel, "selected gap keeps the dialog ink");
        assert!(gap.bg != Color::Reset && gap.fg != Color::Reset);
    }

    #[test]
    fn right_panel_section_documents_the_function_key_owner_switches() {
        let rows = section_keys("Right panel");
        assert!(
            rows.len() >= 4,
            "the Right panel section must carry the F1-F4 owner switches"
        );
        let tail = &rows[rows.len() - 4..];
        assert_eq!(
            tail,
            &[
                ("F1", "Maximize Subagent section"),
                ("F2", "Maximize Bash section"),
                ("F3", "Maximize TODO section"),
                ("F4", "Restore mixed view"),
            ][..]
        );
    }

    /// The `/agents` pane section must teach the zoom toggle (Ctrl+O) and
    /// the pane-focus hotkeys: `Alt+0..9` is the ONLY chorded form - every
    /// terminal encodes ESC+digit, while the legacy C0 encoding turns
    /// Ctrl+digits into other keys (Ctrl+Space, Ctrl+A/B/C, Backspace,
    /// Tab) before crossterm ever sees a digit.
    #[test]
    fn agents_panes_section_documents_zoom_and_pane_focus() {
        let rows = section_keys("Agent panes (/agents)");
        assert!(
            rows.iter().any(|(k, _)| *k == "Ctrl+O"),
            "the Ctrl+O pane zoom toggle must be documented"
        );
        assert!(
            rows.iter().any(|(k, _)| *k == "Alt+0..9"),
            "the Alt+digit pane-focus hotkeys must be documented"
        );
        assert!(
            rows.iter().all(|(k, _)| !k.starts_with("Ctrl+0")),
            "the removed Ctrl+digit shape must NOT be documented"
        );
    }
}

#[cfg(test)]
mod theme_list_swatch_tests {
    use super::*;
    use crate::theme::ThemeRegistry;
    use crate::ui::theme_swatches::{swatches_width, theme_swatches};
    use morpheus_tui::core::types::{MouseButton, MouseEventType, MouseModifiers};

    fn mouse(event_type: MouseEventType, x: u16, y: u16) -> MouseEvent {
        MouseEvent::new(event_type, MouseButton::Left, x, y, MouseModifiers::none())
    }

    /// Foreground of a cell as a plain [`Color`] (ratatui wraps it in
    /// `Option`; every cell we assert on was explicitly painted).
    fn fg(buf: &Buffer, x: u16, y: u16) -> Color {
        buf[(x, y)].style().fg.expect("painted fg")
    }

    /// A two-theme dialog so the geometry is deterministic: 2 rows visible
    /// → dialog_h = 6, dialog_y = (24-6)/2 = 9, list_top = 12.
    fn theme_list(registry: &ThemeRegistry, names: &[&str]) -> DialogType {
        let themes: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
        let swatches = themes
            .iter()
            .map(|name| theme_swatches(registry.get(name).expect("theme")))
            .collect();
        DialogType::ThemeList {
            themes,
            swatches,
            current: "morpheus".into(),
            filter: String::new(),
        }
    }

    #[test]
    fn chips_render_after_each_theme_name() {
        let registry = ThemeRegistry::new();
        let theme = registry.default_theme().clone();
        let area = Rect::new(0, 0, 80, 24);
        let mut state = DialogState::new();
        state.show(theme_list(&registry, &["morpheus", "sakura"]));

        let mut buf = Buffer::empty(area);
        state.render(&mut buf, area, &theme, std::time::SystemTime::now());

        // dialog_w = 40 → dialog_x = 20; list_x = dialog_x + 1 padding,
        // list_w = dialog_w - 2 = 38. Chips right-anchor at the row's edge:
        // they start at list_x + list_w - chips_w on EVERY row.
        let list_x = 21u16;
        let list_w = 38u16;
        let morpheus_swatches = theme_swatches(registry.get("morpheus").expect("morpheus"));
        let chips_w = swatches_width(morpheus_swatches.len());
        // Each chip paints SWATCH_WIDTH cells, so its fg appears once per cell.
        let expected: Vec<Color> = morpheus_swatches
            .iter()
            .flat_map(|c| std::iter::repeat_n(rgba_color(*c), 2))
            .collect();
        let start = list_x + list_w - chips_w;
        let got: Vec<Color> = (start..start + chips_w).map(|x| fg(&buf, x, 12)).collect();
        assert_eq!(got, expected);
        // Chips paint as solid blocks, not spaces.
        assert_eq!(buf[(start, 12)].symbol(), "\u{2588}");

        // sakura row: chips right-anchor at the SAME edge despite its longer
        // name - that alignment is the whole point of this layout. Each chip
        // paints SWATCH_WIDTH cells, so its fg appears once per cell.
        let sakura = registry.get("sakura").expect("sakura");
        let sakura_swatches = theme_swatches(sakura);
        let sakura_chips_w = swatches_width(sakura_swatches.len());
        let expected_sakura: Vec<Color> = sakura_swatches
            .iter()
            .flat_map(|c| std::iter::repeat_n(rgba_color(*c), 2))
            .collect();
        let sakura_start = list_x + list_w - sakura_chips_w;
        let got_sakura: Vec<Color> = (sakura_start..sakura_start + sakura_chips_w)
            .map(|x| fg(&buf, x, 13))
            .collect();
        assert_eq!(got_sakura, expected_sakura);
        // Both strips share the same right edge (list_x + list_w - 1).
        assert_eq!(start + chips_w, sakura_start + sakura_chips_w);
    }

    #[test]
    fn filtering_keeps_chips_paired_with_their_theme() {
        let registry = ThemeRegistry::new();
        let theme = registry.default_theme().clone();
        let area = Rect::new(0, 0, 80, 24);
        let mut state = DialogState::new();
        let mut dialog = theme_list(&registry, &["morpheus", "sakura"]);
        if let DialogType::ThemeList { filter, .. } = &mut dialog {
            filter.push('s');
            filter.push('a'); // matches "sakura" only
        }
        state.show(dialog);

        let mut buf = Buffer::empty(area);
        state.render(&mut buf, area, &theme, std::time::SystemTime::now());

        // Only sakura survives the filter, so row 0 must carry sakura's
        // chips - not the chips of the theme that used to be above it.
        let sakura = registry.get("sakura").expect("sakura");
        let first = rgba_color(theme_swatches(sakura)[0]);
        let start = 21 + 38 - swatches_width(theme_swatches(sakura).len());
        assert_eq!(fg(&buf, start, 12), first);
        assert_eq!(fg(&buf, start + 1, 12), first);
    }

    #[test]
    fn click_over_the_chips_still_selects_the_row() {
        let registry = ThemeRegistry::new();
        let theme = registry.default_theme().clone();
        let area = Rect::new(0, 0, 80, 24);
        let mut state = DialogState::new();
        state.show(theme_list(&registry, &["morpheus", "sakura"]));

        // Click inside the chip region of row 0 (chips right-anchor: with
        // list_x=21, list_w=38, an 8-cell strip starts at x=51).
        let action = state.handle_mouse(&mouse(MouseEventType::Up, 52, 12), area, &theme);
        assert_eq!(action, DialogAction::Confirmed);
        assert_eq!(state.current().unwrap().selected, 0);

        // And inside the chip region of row 1.
        let action = state.handle_mouse(&mouse(MouseEventType::Up, 56, 13), area, &theme);
        assert_eq!(action, DialogAction::Confirmed);
        assert_eq!(state.current().unwrap().selected, 1);
    }

    /// A long comma-separated allowlist must wrap, never split an entry, and
    /// grow the box by one row per wrapped line.
    #[test]
    fn a_long_allowlist_wraps_whole_entries_and_grows_the_box() {
        let area = Rect::new(0, 0, 40, 24);
        let input = "+5511999999999, +5511888888888, +5511777777777";
        let box_rect = text_input_dialog_box(area, input, false);
        let content_w = box_rect.width.saturating_sub(4);
        let rows = word_wrap_spans(input, content_w);

        assert!(rows.len() > 1, "the list must wrap, got {rows:?}");
        assert_eq!(box_rect.height, 6 + rows.len() as u16);
        for (line, _) in &rows {
            assert!(
                str_display_width(line) <= content_w as usize,
                "{line:?} exceeds the {content_w}-column content area"
            );
        }
        // Every entry stays whole: no phone number is cut across rows.
        for number in ["+5511999999999", "+5511888888888", "+5511777777777"] {
            assert!(
                rows.iter().any(|(line, _)| line.contains(number)),
                "{number} was split across rows: {rows:?}"
            );
        }
    }

    /// Past the viewport limit the box stops growing and the input window
    /// follows the caret, so the newest rows stay visible.
    #[test]
    fn a_long_input_caps_the_box_and_scrolls_to_the_newest_rows() {
        let area = Rect::new(0, 0, 40, 20);
        let input = (0..40)
            .map(|n| format!("+55119999999{n:02}"))
            .collect::<Vec<_>>()
            .join(", ");
        let box_rect = text_input_dialog_box(area, &input, false);
        let max_rows = input_dialog_max_rows(area);
        let rows = word_wrap_spans(&input, box_rect.width - 4);

        assert!(
            rows.len() as u16 > max_rows,
            "the input must need scrolling"
        );
        assert_eq!(box_rect.height, 6 + max_rows);
        assert!(box_rect.height <= area.height);

        // The window ends on the caret's row: the last row is visible and the
        // window is exactly the rows the box can show.
        let first = text_input_first_row(rows.len() - 1, rows.len(), max_rows);
        assert_eq!(first + max_rows as usize, rows.len());

        // A caret still inside the window keeps the window at the top.
        assert_eq!(text_input_first_row(0, rows.len(), max_rows), 0);
        assert_eq!(text_input_first_row(3, rows.len(), max_rows), 0);
    }

    /// The caret travels with the text: the end of a long input lands on the
    /// last wrapped row, and a row boundary lands on its first column.
    #[test]
    fn the_caret_follows_the_wrapped_rows() {
        let display = "+5511999999999, +5511888888888, +5511777777777";
        let rows = word_wrap_spans(display, 28);
        assert_eq!(rows.len(), 3, "expected three wrapped rows: {rows:?}");

        assert_eq!(wrapped_caret(&rows, display, 0), (0, 0));
        assert_eq!(
            wrapped_caret(&rows, display, display.len()),
            (2, str_display_width(&rows[2].0) as u16)
        );
        // Row 1 starts at the first glyph of the next entry, so the caret on
        // that offset opens row 1 at column zero.
        assert_eq!(rows[1].1, rows[0].1 + rows[0].0.len());
        assert_eq!(wrapped_caret(&rows, display, rows[1].1), (1, 0));
        assert_eq!(wrapped_caret(&rows, display, rows[1].1 + 1), (1, 1));
        // A caret inside row 0 keeps that row's own column.
        assert_eq!(wrapped_caret(&rows, display, 14), (0, 14));
    }
}
