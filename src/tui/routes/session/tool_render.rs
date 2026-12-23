use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;

/// Every glyph blank: renders a `BoxRenderable` with no visible frame, used
/// for tool panels that only need background/padding behavior.
pub(crate) const fn blank_border_chars() -> BorderCharacters {
    BorderCharacters {
        top_left: ' ',
        top_right: ' ',
        bottom_left: ' ',
        bottom_right: ' ',
        horizontal: ' ',
        vertical: ' ',
        top_t: ' ',
        bottom_t: ' ',
        left_t: ' ',
        right_t: ' ',
        cross: ' ',
    }
}

/// Left-rail border: `│` on the left side only, everything else blank -
/// the chat/tool message gutter.
pub(crate) const fn left_border_chars() -> BorderCharacters {
    BorderCharacters {
        top_left: ' ',
        top_right: ' ',
        bottom_left: ' ',
        bottom_right: ' ',
        horizontal: ' ',
        vertical: '│',
        top_t: ' ',
        bottom_t: ' ',
        left_t: '│',
        right_t: ' ',
        cross: ' ',
    }
}

use morpheus_sdk::hashline::format::{HL_FILE_PREFIX, HL_LINE_BODY_SEP};
use morpheus_sdk::tree_sitter::highlight::{HighlightCategory, highlight};
use morpheus_tools::question::types::QuestionOutput;
use morpheus_tui::core::lib::border::{BorderCharacters, BorderSidesConfig};
use morpheus_tui::core::lib::rgba::RGBA;
use morpheus_tui::core::lib::unicode_util::{word_wrap, word_wrap_spans};
use morpheus_tui::core::renderable::Renderable;
use morpheus_tui::core::renderables::r#box::BoxRenderable;
use morpheus_tui::core::renderables::diff::{DiffRenderable, DiffViewMode};

use crate::component::spinner_highlight::HighlightSpinner;
use crate::routes::session::right_panel::types::{subagent_display_output, subagent_visible_body};
use crate::theme::{Theme, rgba_color};
use crate::types::{ToolPart, ToolStatus};
use crate::util::draw::draw_text_line;

/// Pick the foreground color for an inline tool label based on its status.
/// Failed tools are red; completed tools are muted; running tools are normal.
fn tool_label_fg(status: &ToolStatus, theme: &Theme) -> RGBA {
    match status {
        ToolStatus::Failed(_) => theme.error,
        ToolStatus::Completed => theme.text_muted,
        ToolStatus::Running => theme.text,
    }
}

/// Return the highlight colour for a tool display name.
///
/// Tools without a dedicated colour (bash, write, edit, question, todo,
/// task) return `None` so the caller can fall back to a default.
pub(crate) fn tool_color(display: &str) -> Option<Color> {
    let (r, g, b) = match display {
        "glob" => (74, 158, 255),
        "read" => (76, 175, 80),
        "grep" => (171, 71, 188),
        "webfetch" => (38, 198, 218),
        "websearch" => (26, 188, 156),
        "skill" => (233, 30, 99),
        "recall_search" => (255, 167, 38),
        "generic" => (158, 158, 158),
        _ => return None,
    };
    Some(Color::Rgb(r, g, b))
}

/// Draws the expand/collapse hint styled as a button: highlighted with the
/// theme primary color as a marker-like background so it reads as clickable.
pub fn draw_hint_button(buf: &mut Buffer, text: &str, x: u16, y: u16, max_w: u16, theme: &Theme) {
    let style = Style::default()
        .fg(rgba_color(theme.background))
        .bg(rgba_color(theme.primary));
    let width = (text.chars().count() as u16).saturating_add(2);
    let right = x.saturating_add(max_w).min(x.saturating_add(width));
    if right > x {
        for cx in x..right {
            if let Some(cell) = buf.cell_mut((cx, y)) {
                cell.set_style(style);
            }
        }
    }
    let inner_x = x.saturating_add(1);
    let inner_max_w = max_w.saturating_sub(2);
    for (i, ch) in text.chars().enumerate() {
        if ch.is_control() {
            continue;
        }
        let cx = inner_x + i as u16;
        if cx >= inner_x.saturating_add(inner_max_w) {
            break;
        }
        if let Some(cell) = buf.cell_mut((cx, y)) {
            cell.set_char(ch);
            cell.set_style(style);
        }
    }
}

/// Draw a glob file row with markdown-link styling, but only over the path
/// glyphs: the leading indentation (tree/grouped formats pad rows with spaces)
/// keeps the base style so the underline starts exactly on the first letter.
fn draw_link_row(
    buf: &mut Buffer,
    text: &str,
    x: u16,
    y: u16,
    max_w: u16,
    content_style: Style,
    link_style: Style,
) {
    let indent_chars = text.chars().take_while(|c| *c == ' ').count();
    let is_link = !text.trim_end().ends_with('/');
    let right = x + max_w;
    for (i, ch) in text.chars().enumerate() {
        if ch.is_control() {
            continue;
        }
        let cx = x + i as u16;
        if cx >= right {
            break;
        }
        let style = if is_link && i >= indent_chars {
            link_style
        } else {
            content_style
        };
        if let Some(cell) = buf.cell_mut((cx, y)) {
            cell.set_char(ch);
            cell.set_style(style);
        }
    }
}

/// Map a file path to the tree-sitter language name used by [`highlight`]
/// (and by the markdown codeblock renderer), so tool boxes share the exact
/// same highlighting coverage as chat codeblocks. `pub(crate)`: the
/// subagent surfaces (right panel + `/agents` panes) label their embedded
/// diffs with the same language so every view of one edit highlights
/// identically.
pub(crate) fn lang_name_from_path(filepath: &str) -> Option<&'static str> {
    let ext = Path::new(filepath)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    let ext = ext.to_ascii_lowercase();

    Some(match ext.as_str() {
        "rs" => "rust",
        "py" => "python",
        "js" | "jsx" | "mjs" | "cjs" | "json" | "ts" | "tsx" | "mts" | "cts" | "php" | "lua"
        | "dart" => "javascript",
        "cs" | "c" | "h" | "cpp" | "c++" | "cxx" | "hpp" | "m" | "mm" | "objc" | "objectivec" => {
            "csharp"
        }
        "go" => "go",
        "java" | "scala" | "groovy" => "java",
        "hs" | "lhs" => "haskell",
        "swift" => "swift",
        "zig" | "zon" => "zig",
        "kt" | "kts" | "kotlin" => "kotlin",
        _ => return None,
    })
}

/// Syntax style for tool code boxes, resolved through the active [`Theme`]
/// exactly like markdown codeblocks are (see `syntax_colors`): theme colors
/// win, anything unset falls back to the surrounding text color.
fn code_highlight_style(cat: Option<HighlightCategory>, default_fg: Color, theme: &Theme) -> Style {
    let fg = match cat {
        Some(HighlightCategory::Keyword) => rgba_color(theme.syntax_keyword),
        Some(HighlightCategory::String) => rgba_color(theme.syntax_string),
        Some(HighlightCategory::Comment) => rgba_color(theme.syntax_comment),
        Some(HighlightCategory::Type) => rgba_color(theme.syntax_type),
        Some(HighlightCategory::Function) => rgba_color(theme.syntax_function),
        Some(HighlightCategory::Number) => rgba_color(theme.syntax_number),
        // Codeblocks map `Builtin` onto the operator accent.
        Some(HighlightCategory::Builtin) => rgba_color(theme.syntax_operator),
        None => default_fg,
    };
    Style::default().fg(fg)
}

fn render_inline_tool(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_w: u16,
    text: &str,
    fg: RGBA,
    spinner: Option<&HighlightSpinner>,
) {
    if let Some(spinner) = spinner {
        spinner.render(buf, x, y, max_w);
    } else {
        draw_text_line(buf, text, x, y, max_w, Style::default().fg(rgba_color(fg)));
    }
}

pub struct ToolRenderState {
    pub expanded: HashMap<String, bool>,
    pub error_expanded: HashMap<String, bool>,
    /// Per-tool-call highlight spinners, keyed by tool call ID.
    pub tool_spinners: HashMap<String, HighlightSpinner>,
    /// Incremented on every expand/collapse toggle. Consumers use this to
    /// invalidate layout and render caches that depend on expansion state.
    pub version: u64,
}

impl ToolRenderState {
    pub fn new() -> Self {
        Self {
            expanded: HashMap::new(),
            error_expanded: HashMap::new(),
            tool_spinners: HashMap::new(),
            version: 0,
        }
    }

    pub fn toggle_expanded(&mut self, id: &str) {
        let entry = self.expanded.entry(id.to_string()).or_insert(false);
        *entry = !*entry;
        self.version = self.version.wrapping_add(1);
    }

    /// Effective expansion for an id that inherits `default` until explicitly
    /// toggled (e.g. reasoning blocks default to the global thinking mode).
    pub fn is_expanded_or(&self, id: &str, default: bool) -> bool {
        self.expanded.get(id).copied().unwrap_or(default)
    }

    /// Flip expansion relative to the id's *effective* state, so the first
    /// click on a block that starts expanded via `default` collapses it.
    pub fn toggle_with_default(&mut self, id: &str, default: bool) {
        let current = self.is_expanded_or(id, default);
        self.expanded.insert(id.to_string(), !current);
        self.version = self.version.wrapping_add(1);
    }

    pub fn is_expanded(&self, id: &str) -> bool {
        self.expanded.get(id).copied().unwrap_or(false)
    }

    pub fn toggle_error(&mut self, id: &str) {
        let entry = self.error_expanded.entry(id.to_string()).or_insert(false);
        *entry = !*entry;
        self.version = self.version.wrapping_add(1);
    }

    /// Helper: convert a ratatui `Color::Rgb` to `RGBA`.
    fn rgba_from_color(color: Color) -> RGBA {
        if let Color::Rgb(r, g, b) = color {
            RGBA::from_ints(r, g, b, 255)
        } else {
            RGBA::from_ints(128, 128, 128, 255)
        }
    }

    /// Manage the lifecycle of a tool spinner.
    ///
    /// Call this on every frame for each tool part to ensure the
    /// spinner is created when the tool starts running, signalled
    /// to finish when it completes, and eventually cleaned up.
    pub fn manage_tool_spinner(
        &mut self,
        tool_id: &str,
        part: &ToolPart,
        theme: &Theme,
        is_running: bool,
    ) {
        let display = tool_display(&part.tool);

        match (is_running, self.tool_spinners.get_mut(tool_id)) {
            // Tool is running but no spinner yet - create one.
            // Beam starts ON the text (pos 0.0) so it's immediately visible.
            (true, None) => {
                let text = tool_inline_text(part);
                let highlight = tool_color(display)
                    .map(Self::rgba_from_color)
                    .unwrap_or(RGBA::from_ints(128, 128, 128, 255));
                let base = theme.text;
                let mut spinner = HighlightSpinner::new(&text, highlight, base);
                spinner.set_beam_pos(0.0);
                self.tool_spinners.insert(tool_id.to_string(), spinner);
            }
            // Tool is running but spinner is idle - replace with fresh active.
            (true, Some(spinner)) if spinner.is_idle() => {
                let text = tool_inline_text(part);
                let highlight = tool_color(display)
                    .map(Self::rgba_from_color)
                    .unwrap_or(RGBA::from_ints(128, 128, 128, 255));
                let base = theme.text;
                let mut s = HighlightSpinner::new(&text, highlight, base);
                s.set_beam_pos(0.0);
                *spinner = s;
            }
            // Tool completed without ever being seen as Running - no spinner.
            // New tools get their spinner created directly in the ToolCall event
            // handler (app.rs), not here. Historical tools should never show one.
            (false, None) => {}
            // Tool is no longer running - signal the spinner to finish its
            // sweep at a visible speed. Covers both Completed and Failed.
            (false, Some(spinner)) if spinner.is_active() => {
                spinner.with_speed(0.05);
                spinner.finish();
            }
            _ => {}
        }
    }

    /// Advance all active / finishing spinners, scaled by `delta_secs`.
    pub fn advance_tool_spinners(&mut self, delta_secs: f64) {
        for spinner in self.tool_spinners.values_mut() {
            if !spinner.is_idle() {
                spinner.advance(delta_secs);
            }
        }
    }

    /// Drop spinners that have finished (phase Idle). Idle spinners are never
    /// rendered - every render path filters with `!is_idle()` - so keeping
    /// them would grow the map by one entry per tool call the session ever
    /// made. Dropping them bounds the map by the number of tools currently
    /// animating, and a re-created spinner is indistinguishable.
    pub fn sweep_idle_spinners(&mut self) {
        self.tool_spinners.retain(|_, s| !s.is_idle());
    }
}

impl Default for ToolRenderState {
    fn default() -> Self {
        Self::new()
    }
}

/// Shared context for rendering a tool part into the buffer.
///
/// Bundles the buffer region, layout limits, and render state so the
/// per-tool render functions don't need long positional argument lists.
pub struct ToolRenderCtx<'a> {
    pub buf: &'a mut Buffer,
    pub x: u16,
    pub y: u16,
    pub line_h: &'a mut u16,
    pub max_w: u16,
    pub state: &'a mut ToolRenderState,
    pub theme: &'a Theme,
}

const TOOL_DISPLAYS: &[&str] = &[
    "bash",
    "glob",
    "read",
    "grep",
    "webfetch",
    "websearch",
    "write",
    "edit",
    "task",
    "apply_patch",
    "question",
    "skill",
];

pub fn tool_display(tool: &str) -> &str {
    if TOOL_DISPLAYS.contains(&tool) {
        return tool;
    }
    match tool {
        "bash_run" => "bash",
        "fs_read" => "read",
        "fs_write" => "write",
        "fs_edit" | "fs_edit_lines" | "fs_ast_edit" => "edit",
        "find_glob" => "glob",
        "find_grep" => "grep",
        "web_fetch" => "webfetch",
        "web_search" => "websearch",
        "ask_questions" => "question",
        "skills_list" | "skills_read" | "skills_read_asset" | "skills_match_skills" => "skill",
        "plan_todo_write" => "todo",
        "recall_search" => "recall_search",
        _ => "generic",
    }
}

/// Generate the visible inline text for a tool part.
pub(crate) fn tool_inline_text(part: &ToolPart) -> String {
    match tool_display(&part.tool) {
        "bash" => {
            let cmd = input_value(&part.input, "command").unwrap_or_default();
            if cmd.is_empty() || matches!(part.status, ToolStatus::Running) {
                "Writing command".to_string()
            } else {
                cmd
            }
        }
        "write" => {
            let fp = input_filepath(&part.input).unwrap_or_default();
            format!("Write {fp}")
        }
        "edit" => {
            let fp = input_filepath(&part.input).unwrap_or_default();
            format!("Edit {fp}")
        }
        "glob" => {
            let pat = input_value(&part.input, "pattern").unwrap_or_default();
            let path = input_value(&part.input, "path");
            if let Some(p) = path {
                format!("Glob \"{pat}\" in {p}")
            } else {
                format!("Glob \"{pat}\"")
            }
        }
        "read" => {
            let fp = input_filepath(&part.input).unwrap_or_default();
            format!("Read {fp}")
        }
        "grep" => {
            let pat = input_value(&part.input, "pattern").unwrap_or_default();
            let path = input_value(&part.input, "path");
            if let Some(p) = path {
                format!("Grep \"{pat}\" in {p}")
            } else {
                format!("Grep \"{pat}\"")
            }
        }
        "webfetch" => {
            let url = input_value(&part.input, "url").unwrap_or_default();
            format!("WebFetch {url}")
        }
        "websearch" => {
            let q = input_value(&part.input, "query").unwrap_or_default();
            let provider = input_value(&part.input, "provider");
            let label = web_search_provider_label(provider.as_deref());
            format!("{label} \"{q}\"")
        }
        "task" => {
            let desc = input_value(&part.input, "description").unwrap_or_default();
            if desc.is_empty() {
                "Delegating".to_string()
            } else {
                desc
            }
        }
        "question" => "Asking questions".to_string(),
        "todo" => {
            if matches!(part.status, ToolStatus::Running)
                || part.output.as_deref().unwrap_or("").trim().is_empty()
            {
                format!("Writing {}", part.tool)
            } else {
                match part.tool.as_str() {
                    "plan_todo_write" => "TODO Write".to_string(),
                    _ => "\u{2630} TODO".to_string(),
                }
            }
        }
        "recall_search" => part.tool.clone(),
        _ => {
            if matches!(part.status, ToolStatus::Completed) {
                part.tool.clone()
            } else {
                format!("Writing {}", part.tool)
            }
        }
    }
}

pub fn web_search_provider_label(provider: Option<&str>) -> &str {
    match provider {
        Some("parallel") => "Parallel Web Search",
        Some("exa") => "Exa Web Search",
        _ => "Web Search",
    }
}

pub(crate) fn input_value(input: &serde_json::Value, key: &str) -> Option<String> {
    input.get(key).and_then(|v| match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    })
}

/// Extract a filepath from tool input, supporting opencode-style
/// ({"filePath": "..."}), morpheus flat style ({"path": "..."}, the advertised
/// fs_write/fs_edit shape) and the legacy batch form
/// ({"targets": [{"path": "...", ...}]}).
pub(crate) fn input_filepath(input: &serde_json::Value) -> Option<String> {
    if let Some(fp) = input_value(input, "filePath") {
        return Some(fp);
    }
    if let Some(p) = input_value(input, "path") {
        return Some(p);
    }
    input
        .get("targets")
        .and_then(|t| t.as_array())
        .and_then(|a| a.first())
        .and_then(|t| input_value(t, "path"))
}

/// Extract content from tool input, supporting opencode-style
/// ({"content": "..."}), morpheus flat style ({"content": "..."} at the top
/// level, the advertised fs_write shape) and the legacy batch form
/// ({"targets": [{"text": "...", ...}]}).
pub(crate) fn input_content(input: &serde_json::Value) -> Option<String> {
    if let Some(c) = input_value(input, "content") {
        return Some(c);
    }
    input
        .get("targets")
        .and_then(|t| t.as_array())
        .and_then(|a| a.first())
        .and_then(|t| input_value(t, "text"))
}

/// True when a completed write carries warnings (e.g. missing file_hash or
/// hash mismatch). In that case the write did NOT modify the file and the
/// renderer falls back to the label-only view - shared by the renderer,
/// the height estimate and `tool_is_block` so all three agree.
pub(crate) fn write_has_warnings(part: &ToolPart) -> bool {
    part.output
        .as_deref()
        .and_then(|o| serde_json::from_str::<serde_json::Value>(o).ok())
        .and_then(|v| v.as_array()?.first()?.get("warnings")?.as_str().map(|_| ()))
        .is_some()
}

/// Number of content rows the write box draws, or `None` when `render_write`
/// falls back to the inline label. Mirrors the renderer's predicate exactly:
/// completed + no warnings + non-empty `input.content` (NOT `output` - the
/// output of a successful write is a short JSON receipt, unrelated in size
/// to the previewed content).
pub(crate) fn write_box_lines(part: &ToolPart) -> Option<u16> {
    if !matches!(part.status, ToolStatus::Completed) || write_has_warnings(part) {
        return None;
    }
    let content = input_content(&part.input).unwrap_or_default();
    if content.is_empty() {
        return None;
    }
    const MAX_LINES: usize = 20;
    Some(content.lines().count().min(MAX_LINES) as u16)
}

/// How many rows the write box's code panel PAINTS at the given chat width,
/// or `None` when `render_write` falls back to the inline label (same
/// predicate as [`write_box_lines`]). The count comes from the shared
/// wrapped-row counter at the panel's actual wrap budget - see
/// [`code_panel_rows`]. Shared by the renderer and `estimate_part_height`
/// so a wrapped preview is never sized shorter than what it paints.
pub(crate) fn write_box_rows(part: &ToolPart, max_w: u16) -> Option<u16> {
    write_box_lines(part)?;
    let content = input_content(&part.input).unwrap_or_default();
    Some(code_panel_rows(&content, max_w, 20))
}

/// Columns a tool box's content row may use: the box paints its text at
/// `x + TOOL_BOX_X_PAD` with `max_w - TOOL_BOX_X_PAD` usable columns - the
/// single source both the renderers and the row estimator wrap against.
pub(crate) fn tool_box_content_w(max_w: u16) -> u16 {
    max_w.saturating_sub(TOOL_BOX_X_PAD)
}

/// Visual rows a set of source lines paints inside a tool box at
/// `content_w` columns: every line folds onto `word_wrap` chunks, so long
/// lines wrap at the box edge instead of being cut off. `cap` bounds the
/// source lines drawn (the boxes' collapse/preview limit); `None` means the
/// caller already pre-selected the display lines. This is THE row counter
/// shared by the renderers and `estimate_part_height`, so a wrapped box is
/// never sized shorter than what it paints.
pub(crate) fn tool_box_rows(
    lines: impl Iterator<Item = impl AsRef<str>>,
    cap: Option<usize>,
    content_w: u16,
) -> u16 {
    let rows: usize = lines
        .take(cap.unwrap_or(usize::MAX))
        .map(|l| word_wrap(l.as_ref(), content_w).len().max(1))
        .sum();
    rows.min(u16::MAX as usize) as u16
}

/// Line-number gutter width of a code panel: digits for the highest drawn
/// line number, at least 2 (matching `draw_highlighted_code_with_ln`).
pub(crate) fn code_ln_width(drawn_lines: usize) -> u16 {
    ((drawn_lines as f64).log10().floor() as u16 + 1).max(2)
}

/// Wrap budget of a code panel's content rows: the panel's inner width
/// (already past the box's X pad) minus the line-number gutter and its
/// trailing space. Shared by the panel renderer and the row estimator.
pub(crate) fn code_panel_content_w(inner_max_w: u16, ln_width: u16) -> u16 {
    inner_max_w.saturating_sub(ln_width + 1)
}

/// Visual rows a code panel paints for `content` at the given chat width,
/// drawing at most `max_lines` source lines: every line folds onto
/// `word_wrap` chunks inside the panel's wrap budget, so long code lines
/// wrap at the box edge instead of being cut off. Shared by the renderer
/// (`draw_highlighted_code_with_ln`) and the estimators.
pub(crate) fn code_panel_rows(content: &str, max_w: u16, max_lines: usize) -> u16 {
    let drawn = content.lines().count().min(max_lines);
    if drawn == 0 {
        return 0;
    }
    // Mirror the painter's degenerate-width bail: at `max_w` too narrow to
    // fit gutter + one glyph the panel draws nothing, so the estimator must
    // not reserve rows for it either.
    let content_w = code_panel_content_w(tool_box_content_w(max_w), code_ln_width(drawn));
    if content_w == 0 {
        return 0;
    }
    tool_box_rows(content.lines(), Some(drawn), content_w).max(1)
}

/// The unified diff `render_edit` draws for a completed edit, or `None` when
/// it falls back to the inline label. Shared by the renderer, the height
/// estimate and `tool_is_block` so all three agree.
pub(crate) fn edit_diff_content(part: &ToolPart) -> Option<String> {
    if !matches!(part.status, ToolStatus::Completed) {
        return None;
    }
    let raw_output = part.output.as_deref().unwrap_or("");
    if raw_output.is_empty() {
        return None;
    }
    if looks_like_unified_diff(raw_output) {
        Some(raw_output.to_string())
    } else {
        extract_diff_from_json(raw_output)
    }
}

/// How many rows the edit diff box's body paints at the given chat width -
/// capped at 30 exactly like `render_edit`'s body area. Shared by the
/// renderer and `estimate_part_height` so both derive the box height from
/// the SAME source. The count comes from `DiffRenderable::painted_rows`,
/// NOT from `diff.lines().count()`: the split view (chat width ≥ 100)
/// pairs consecutive `-`/`+` source lines on one row, so sizing the box by
/// raw line count left up to ~2× its height in unpainted panel rows below
/// the content - a bottom padding several times the top padding.
pub(crate) fn edit_box_rows(part: &ToolPart, max_w: u16) -> u16 {
    let Some(diff_content) = edit_diff_content(part) else {
        return 0;
    };
    let mut diff = DiffRenderable::new(Some(diff_content));
    diff.set_show_line_numbers(true);
    if max_w >= 100 {
        diff.set_view_mode(DiffViewMode::Split);
    }
    diff.painted_rows(max_w).min(30) as u16
}

/// Heuristic: does the output string look like a unified diff?
pub(crate) fn looks_like_unified_diff(output: &str) -> bool {
    output.starts_with("--- ") || output.starts_with("diff --git ")
}

/// Try to extract a unified diff string from a JSON tool output.
/// Handles morpheus-style `[{..., "diff": "..."}, ...]`.
pub(crate) fn extract_diff_from_json(output: &str) -> Option<String> {
    let mut values = serde_json::Deserializer::from_str(output).into_iter::<serde_json::Value>();
    let Some(Ok(val)) = values.next() else {
        return None;
    };
    let remainder = &output[values.byte_offset()..];
    if !remainder.trim().is_empty() && !remainder.starts_with("\n\n") {
        return None;
    }
    match val {
        serde_json::Value::Array(ref arr) => {
            let diffs: Vec<&str> = arr
                .iter()
                .filter_map(|item| item.get("diff")?.as_str())
                .filter(|d| looks_like_unified_diff(d))
                .collect();
            if diffs.is_empty() {
                None
            } else {
                Some(diffs.join("\n"))
            }
        }
        serde_json::Value::Object(ref obj) => {
            let d = obj.get("diff")?.as_str()?;
            if looks_like_unified_diff(d) {
                Some(d.to_string())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Spinner-map key for ONE tool part. Keyed by the part's unique
/// `tool_call_id` when present: `part_idx` alone is unique only WITHIN a
/// message, so two same-tool calls in different messages shared one key and
/// the older row's finished spinner re-animated when its twin call started
/// (the map entry flipped back to Active and both rows rendered the beam).
/// The positional fallback is legacy only - production parts always carry a
/// `call-N` id (live ones from the ToolCall handler, loaded ones from
/// `ensure_tool_call_ids`).
pub fn spinner_key(display: &str, tool_call_id: Option<&str>, part_idx: u16) -> String {
    match tool_call_id {
        Some(id) => format!("{display}:{id}"),
        None => format!("{display}_{part_idx}"),
    }
}

/// Whether the ToolCall event handler should PRE-create a spinner for this
/// display. Only the renderers that manage a spinner under the tool's OWN
/// display key benefit from pre-creation (the beam must be visible even if
/// the tool finishes before the next render). The remaining renderers either
/// draw no spinner at all (`write`/`edit`/`question`/`todo`) or manage a
/// `generic`-keyed one themselves in [`render_generic`] - for those a
/// pre-created entry under the tool's own display would never be consumed
/// and, with call-id keys, would leak one forever-Active spinner per call
/// for the whole app run (invisible, but scanned by
/// `advance_tool_spinners` every frame).
pub fn tool_pre_creates_spinner(display: &str) -> bool {
    matches!(
        display,
        "bash" | "glob" | "read" | "grep" | "webfetch" | "websearch" | "task"
    )
}

/// The spinner-map key a tool part's RENDERER will actually use, or `None`
/// when its renderer draws no spinner at all. Mirrors `dispatch_tool`'s
/// mapping: the seven inline renderers manage their own display's key,
/// `write`/`edit`/`question`/`todo` draw none, and everything else falls
/// through to [`render_generic`], which manages a `generic`-keyed spinner.
/// Both the ToolCall handler (pre-creation) and the cache-bypass check in
/// the session renderer must ask THIS - asking for the display directly
/// would miss generic-managed spinners, and pre-creating under a key no
/// renderer reads leaks one forever-Active entry per call.
pub fn renderer_spinner_key(
    display: &str,
    tool_call_id: Option<&str>,
    part_idx: u16,
) -> Option<String> {
    let mut key = String::new();
    renderer_spinner_key_into(&mut key, display, tool_call_id, part_idx).then_some(key)
}

/// Write the key used by a tool renderer into a reusable buffer.
///
/// This keeps the cache-bypass check allocation-free while sharing the exact
/// key mapping with [`renderer_spinner_key`].
pub fn renderer_spinner_key_into(
    key: &mut String,
    display: &str,
    tool_call_id: Option<&str>,
    part_idx: u16,
) -> bool {
    if matches!(display, "write" | "edit" | "question" | "todo") {
        return false;
    }
    let key_display = if tool_pre_creates_spinner(display) {
        display
    } else {
        "generic"
    };
    key.clear();
    key.push_str(key_display);
    match tool_call_id {
        Some(id) => {
            key.push(':');
            key.push_str(id);
        }
        None => {
            key.push('_');
            let _ = write!(key, "{part_idx}");
        }
    }
    true
}

pub fn render_shell(ctx: &mut ToolRenderCtx, part: &ToolPart, part_idx: u16) {
    let command = input_value(&part.input, "command").unwrap_or_default();
    let output = part.output.as_deref().unwrap_or("").trim().to_string();
    let id = part.tool_call_id.as_deref().unwrap_or("shell");
    let is_running = matches!(part.status, ToolStatus::Running);
    let is_completed = matches!(part.status, ToolStatus::Completed);

    let tool_id = spinner_key("bash", part.tool_call_id.as_deref(), part_idx);
    ctx.state
        .manage_tool_spinner(&tool_id, part, ctx.theme, is_running);
    let spinner = ctx
        .state
        .tool_spinners
        .get(&tool_id)
        .filter(|s| !s.is_idle());

    if output.is_empty() {
        let pending = "Writing command";
        let label = if is_completed { &command } else { pending };
        let fg = tool_label_fg(&part.status, ctx.theme);
        *ctx.line_h = 1;
        render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, label, fg, spinner);
    } else {
        let expanded = ctx.state.is_expanded(id);
        let collapsed = crate::util::scroll::collapse_tool_output(&output, 10, 800);
        let display = if expanded || !collapsed.overflow {
            &output
        } else {
            &collapsed.output
        };

        let title = format!("$ {command}");
        let content_w = tool_box_content_w(ctx.max_w);
        // Wrapped rows: long output lines fold onto extra visual rows inside
        // the box instead of being cut off at its edge (shared counter -
        // `estimate_part_height` sizes the box from the same source).
        let lines = tool_box_rows(display.lines(), None, content_w)
            .max(1)
            .saturating_add(u16::from(collapsed.overflow));
        // 1 blank row of internal padding above the title (the bottom-padding
        // row is the last row of the box), matching the Glob box.
        let area = Rect::new(
            ctx.x,
            ctx.y,
            ctx.max_w.saturating_add(3),
            lines + 2 + TOOL_BOX_PAD_V,
        );
        *ctx.line_h = area.height;

        let mut border_box = BoxRenderable::new();
        border_box.set_background_color(Some(ctx.theme.background_panel.into()));
        border_box.set_border_color(Some(ctx.theme.background.into()));
        border_box.set_border_sides(BorderSidesConfig {
            left: false,
            top: false,
            right: false,
            bottom: false,
        });
        border_box.set_custom_border_chars(blank_border_chars());
        border_box.render_self(ctx.buf, area);

        let x_off = ctx.x + TOOL_BOX_X_PAD;
        let title_style = Style::default().fg(rgba_color(ctx.theme.text_muted));
        draw_text_line(
            ctx.buf,
            &title,
            x_off,
            ctx.y + TOOL_BOX_PAD_V,
            content_w,
            title_style,
        );

        let content_style = Style::default().fg(rgba_color(ctx.theme.text));
        let mut ly = ctx.y + TOOL_BOX_PAD_V + 1;
        for line in display.lines() {
            // `word_wrap` always yields at least one chunk per line (a blank
            // line arrives as a single empty chunk), so every source line
            // reserves exactly the rows the shared counter counted.
            for chunk in word_wrap(line, content_w) {
                if ly >= area.bottom() {
                    break;
                }
                draw_text_line(ctx.buf, &chunk, x_off, ly, content_w, content_style);
                ly += 1;
            }
        }
        if collapsed.overflow {
            draw_overflow_hint(ctx, x_off, expanded, ly - (ctx.y + TOOL_BOX_PAD_V + 1));
        }
    }
}

/// Parameters for drawing a syntax-highlighted code block with line numbers.
struct CodeBlockSpec<'a> {
    content: &'a str,
    lang: Option<&'a str>,
    default_fg: Color,
    ln_fg: Color,
    max_lines: u16,
    theme: &'a Theme,
}

/// Draw a code block with line numbers (matching opencode's `<line_number>` wrapper).
fn draw_highlighted_code_with_ln(
    buf: &mut Buffer,
    x: u16,
    y: u16,
    max_w: u16,
    spec: CodeBlockSpec<'_>,
) -> u16 {
    let CodeBlockSpec {
        content,
        lang,
        default_fg,
        ln_fg,
        max_lines,
        theme,
    } = spec;
    let ln_count = content.lines().count().min(max_lines as usize);
    if ln_count == 0 {
        return 0;
    }
    let ln_width = code_ln_width(ln_count);

    // Wrap budget: the line-number gutter plus its trailing space is carved
    // out of the panel width; every wrapped chunk paints after the same
    // gutter (the estimator counts rows at the exact same budget).
    let content_w = code_panel_content_w(max_w, ln_width);
    if content_w == 0 {
        return 0;
    }

    let Some(lang) = lang else {
        let mut lines_drawn = 0u16;
        for (i, line) in content.lines().enumerate() {
            if lines_drawn >= max_lines {
                break;
            }
            let ly = y + lines_drawn;
            let ln_text = format!("{:>w$} ", i + 1, w = ln_width as usize);
            draw_text_line(buf, &ln_text, x, ly, max_w, Style::default().fg(ln_fg));
            // `word_wrap` always yields at least one chunk per line (a blank
            // line arrives as a single empty chunk): the gutter row above
            // paints that empty chunk's row.
            for chunk in word_wrap(line, content_w) {
                if lines_drawn >= max_lines {
                    break;
                }
                draw_text_line(
                    buf,
                    &chunk,
                    x + ln_width + 1,
                    y + lines_drawn,
                    max_w.saturating_sub(ln_width + 1),
                    Style::default().fg(default_fg),
                );
                lines_drawn += 1;
            }
        }
        return lines_drawn;
    };

    let spans = highlight(content, lang);
    let mut cat_map: Vec<Option<HighlightCategory>> = vec![None; content.len()];
    if let Some(ref spans) = spans {
        for span in spans {
            let end = span.end.min(content.len());
            for item in cat_map[span.start..end].iter_mut() {
                *item = Some(span.category);
            }
        }
    }

    let mut lines_drawn = 0u16;
    let mut byte_offset = 0usize;

    for (i, line) in content.lines().enumerate() {
        if lines_drawn >= max_lines {
            break;
        }

        // Word-wrapped spans: each chunk carries its byte offset within
        // `line`, added to `byte_offset` to index the FULL-content highlight
        // map - so a token folded across wrap rows keeps a single color.
        // `word_wrap_spans` always yields at least one chunk per line (a
        // blank line arrives as a single empty chunk), so every source line
        // reserves exactly the rows the shared counter counted.
        for (chunk_idx, (chunk, chunk_start)) in
            word_wrap_spans(line, content_w).into_iter().enumerate()
        {
            if lines_drawn >= max_lines {
                break;
            }
            let y_pos = y + lines_drawn;
            let mut x_pos = x;

            if chunk_idx == 0 {
                let ln_text = format!("{:>w$}", i + 1, w = ln_width as usize);
                for ch in ln_text.chars() {
                    if let Some(cell) = buf.cell_mut((x_pos, y_pos)) {
                        cell.set_char(ch);
                        cell.set_style(Style::default().fg(ln_fg));
                    }
                    x_pos += 1;
                }
            } else {
                // Continuation row: blank gutter so the folded chunks stay
                // column-aligned with the line's first row.
                for _ in 0..ln_width {
                    if let Some(cell) = buf.cell_mut((x_pos, y_pos)) {
                        cell.set_char(' ');
                        cell.set_style(Style::default().fg(ln_fg));
                    }
                    x_pos += 1;
                }
            }

            if x_pos < x + max_w {
                if let Some(cell) = buf.cell_mut((x_pos, y_pos)) {
                    cell.set_char(' ');
                    cell.set_style(Style::default().fg(ln_fg));
                }
                x_pos += 1;
            }

            for (ci, ch) in chunk.char_indices() {
                // Skip control characters (same reason as draw_text_line).
                if ch.is_control() {
                    continue;
                }
                if x_pos >= x + max_w {
                    break;
                }
                let byte_pos = byte_offset + chunk_start + ci;
                let cat = cat_map.get(byte_pos).copied().flatten();
                let style = code_highlight_style(cat, default_fg, theme);
                if let Some(cell) = buf.cell_mut((x_pos, y_pos)) {
                    cell.set_char(ch);
                    cell.set_style(style);
                }
                x_pos += 1;
            }

            while x_pos < x + max_w {
                if let Some(cell) = buf.cell_mut((x_pos, y_pos)) {
                    cell.set_style(Style::default().fg(default_fg));
                }
                x_pos += 1;
            }

            lines_drawn += 1;
        }

        byte_offset += line.len() + 1;
    }
    lines_drawn
}

/// Expand/collapse affordance below a collapsed tool box: the hint row sits
/// one row under the last content row (`rows` = number of content lines
/// drawn).
fn draw_overflow_hint(ctx: &mut ToolRenderCtx, x_off: u16, expanded: bool, rows: u16) {
    let hint_y = ctx.y + TOOL_BOX_PAD_V + 1 + rows;
    let hint = if expanded {
        "Click to collapse"
    } else {
        "Click to expand"
    };
    draw_hint_button(
        ctx.buf,
        hint,
        x_off,
        hint_y,
        ctx.max_w.saturating_sub(3),
        ctx.theme,
    );
}

/// Shared body of the Write/Read code boxes: background frame (with or
/// without the left `│` rail), muted `# <verb> <path>` title row, then the
/// syntax-highlighted, line-numbered code block.
fn draw_code_panel(
    ctx: &mut ToolRenderCtx,
    area: Rect,
    title: &str,
    filepath: &str,
    content: &str,
    max_lines: u16,
    with_left_rail: bool,
) {
    let mut border_box = BoxRenderable::new();
    border_box.set_background_color(Some(ctx.theme.background_panel.into()));
    border_box.set_border_color(Some(ctx.theme.background.into()));
    border_box.set_border_sides(BorderSidesConfig {
        left: with_left_rail,
        top: false,
        right: false,
        bottom: false,
    });
    border_box.set_custom_border_chars(if with_left_rail {
        left_border_chars()
    } else {
        blank_border_chars()
    });
    border_box.render_self(ctx.buf, area);

    let title_style = Style::default().fg(rgba_color(ctx.theme.text_muted));
    draw_text_line(
        ctx.buf,
        title,
        ctx.x + 3,
        ctx.y + TOOL_BOX_PAD_V,
        ctx.max_w.saturating_sub(3),
        title_style,
    );

    let max_w_inner = ctx.max_w.saturating_sub(3);
    let default_fg = rgba_color(ctx.theme.text);
    let ln_fg = rgba_color(ctx.theme.text_muted);
    let lang = lang_name_from_path(filepath);
    draw_highlighted_code_with_ln(
        ctx.buf,
        ctx.x + 3,
        ctx.y + 1 + TOOL_BOX_PAD_V,
        max_w_inner,
        CodeBlockSpec {
            content,
            lang,
            default_fg,
            ln_fg,
            max_lines,
            theme: ctx.theme,
        },
    );
}

pub fn render_write(ctx: &mut ToolRenderCtx, part: &ToolPart) {
    let filepath = input_filepath(&part.input).unwrap_or_default();
    let content = input_content(&part.input).unwrap_or_default();

    // The box height comes from the wrap-aware counter (same source as
    // `estimate_part_height`), not the raw line count: long preview lines
    // fold onto extra rows inside the code panel, and the box must reserve
    // every one of them.
    if let Some(display_lines) = write_box_rows(part, ctx.max_w) {
        // `write_box_rows` already caps the SOURCE lines at 20 and counts
        // their WRAPPED rows; passing that count as the painter's row cap
        // makes the panel paint exactly the rows the box reserves - the
        // painter walks source lines in order and stops after the same
        // wrapped-row total, so no row is clipped and none is left blank.
        let max_lines = display_lines;
        // 1 blank row of internal padding above the title (the bottom-padding
        // row is the last row of the box), matching the Glob box.
        let area = Rect::new(
            ctx.x,
            ctx.y,
            ctx.max_w.saturating_add(3),
            display_lines + 2 + TOOL_BOX_PAD_V,
        );
        *ctx.line_h = area.height;

        draw_code_panel(
            ctx,
            area,
            &format!("# Wrote {filepath}"),
            &filepath,
            &content,
            max_lines,
            false,
        );
    } else {
        let label = format!("Write {filepath}");
        let fg = tool_label_fg(&part.status, ctx.theme);
        *ctx.line_h = 1;
        render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &label, fg, None);
    }
}

pub fn render_edit(ctx: &mut ToolRenderCtx, part: &ToolPart) {
    let filepath = input_filepath(&part.input).unwrap_or_default();

    let diff_content = edit_diff_content(part);

    if let Some(ref diff_content) = diff_content {
        // Size from the DIFF BODY's own width (max_w - 2), the exact area
        // `DiffRenderable::render_self` receives below: painted_rows wraps
        // at that width, so the estimate and the paint stay in lockstep.
        let diff_rows = edit_box_rows(part, ctx.max_w.saturating_sub(2));
        // The split leaves pad their gutter by one leaf-colored column
        // (DiffRenderable::SPLIT_PAD), so the box gives back one column of
        // its own left padding: content sits at x+2 instead of x+3 and the
        // line numbers land on the same column they occupied before the
        // leaf padding existed (net indentation unchanged). The body widens
        // by that same column (max_w - 2 instead of -3), so the box's right
        // chrome shrinks to 2 columns too and both side margins stay
        // symmetric.
        //
        // The title row is gone entirely: the diff's own `--- a/` / `+++ b/`
        // file headers already show the path. The box keeps one top padding
        // row above the body and one bottom padding row below it:
        // diff_rows + 2.
        let area = Rect::new(ctx.x, ctx.y, ctx.max_w.saturating_add(2), diff_rows + 2);
        *ctx.line_h = area.height;

        let mut border_box = BoxRenderable::new();
        // Morpheus-only override - see `Theme::diff_panel_background`.
        border_box.set_background_color(Some(
            ctx.theme
                .diff_panel_background
                .unwrap_or(ctx.theme.background_panel)
                .into(),
        ));
        border_box.set_border_color(Some(ctx.theme.background.into()));
        border_box.set_border_sides(BorderSidesConfig {
            left: false,
            top: false,
            right: false,
            bottom: false,
        });
        border_box.set_custom_border_chars(blank_border_chars());
        border_box.render_self(ctx.buf, area);

        let diff_area = Rect::new(ctx.x + 2, ctx.y + 1, ctx.max_w.saturating_sub(2), diff_rows);
        let mut diff = DiffRenderable::new(Some(diff_content.clone()));
        diff.set_show_line_numbers(true);
        diff.set_added_bg(ctx.theme.diff_added_bg);
        diff.set_removed_bg(ctx.theme.diff_removed_bg);
        diff.set_context_bg(ctx.theme.diff_context_bg);
        diff.set_added_sign_color(ctx.theme.diff_highlight_added);
        diff.set_removed_sign_color(ctx.theme.diff_highlight_removed);
        diff.set_hunk_header_fg(ctx.theme.diff_hunk_header);
        diff.set_line_number_fg(ctx.theme.diff_line_number);
        diff.set_added_line_number_bg(ctx.theme.diff_added_line_number_bg);
        diff.set_removed_line_number_bg(ctx.theme.diff_removed_line_number_bg);
        // Syntax-highlight the code body with the same palette chat
        // codeblocks use; the language comes from the edited file path.
        diff.set_code_lang(lang_name_from_path(&filepath).map(str::to_string));
        diff.set_syntax_colors(crate::util::markdown::syntax_colors(ctx.theme));
        diff.set_code_default_fg(ctx.theme.text);
        if ctx.max_w >= 100 {
            diff.set_view_mode(DiffViewMode::Split);
        }
        diff.render_self(ctx.buf, diff_area);
    } else {
        let label = format!("Edit {filepath}");
        let fg = tool_label_fg(&part.status, ctx.theme);
        *ctx.line_h = 1;
        render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &label, fg, None);
    }
}

/// Live/result summary for the streaming search tools (glob/grep).
///
/// Returns the label suffix (live match counter while running; match count +
/// flags when completed) and whether the result carries a warning flag
/// (timed out / limit reached) that deserves the warning color.
///
/// The completed output JSON is parsed ONCE and both the suffix and the
/// warning flag are derived from that single parse.
fn search_tool_summary(part: &ToolPart) -> (Option<String>, bool) {
    let is_running = matches!(part.status, ToolStatus::Running);
    let output = part.output.as_deref().unwrap_or("");
    if is_running {
        // Use cached line count for O(1) lookup instead of O(n) lines().count()
        let count = part.cached_line_count.unwrap_or_else(|| {
            // Fallback to O(n) count if cache not available (shouldn't happen in normal flow)
            output.lines().count() as u32
        });
        return ((count > 0).then(|| format!(" - {count} matches")), false);
    }
    let Ok(json) = serde_json::from_str::<serde_json::Value>(output) else {
        return (None, false);
    };
    let timed_out = json
        .get("timed_out")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let limit_reached = json
        .get("limit_reached")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let warning = timed_out || limit_reached;
    let mut parts: Vec<String> = Vec::new();
    if let Some(count) = json
        .get("matches")
        .and_then(|m| m.as_array())
        .map(|a| a.len())
    {
        parts.push(format!("{count} matches"));
    }
    if timed_out {
        parts.push("timed out, partial".to_string());
    }
    if limit_reached {
        parts.push("limit reached".to_string());
    }
    if json
        .get("useless")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        parts.push("no matches".to_string());
    }
    if parts.is_empty() {
        return (None, warning);
    }
    (Some(format!(" - {}", parts.join(", "))), warning)
}

/// Extract the display-ready glob output text from a completed tool part.
///
/// Prefers the tool's `formatted` field (flat/grouped/tree layout produced by
/// the tool layer from the `format` argument); falls back to joining the raw
/// `matches` paths one per line. Returns `None` when there is no listable
/// output (still running, empty, or not JSON).
pub(crate) fn glob_block_text(part: &ToolPart) -> Option<String> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(part.output.as_deref()?) else {
        return None;
    };
    if let Some(formatted) = json
        .get("formatted")
        .and_then(|f| f.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(formatted.to_string());
    }
    json.get("matches")
        .and_then(|m| m.as_array())
        .and_then(|list| {
            let rows: Vec<String> = list
                .iter()
                .filter_map(|e| e.get("path").and_then(|p| p.as_str()))
                .map(String::from)
                .collect();
            (!rows.is_empty()).then(|| rows.join("\n"))
        })
}

/// Extract the file content a completed read surfaced, as clean code lines.
///
/// `fs_read` returns a JSON array of read results whose `content` is
/// hashline-formatted: a `¶path#hash` header line, numbered `N| text` body
/// lines, and trailing bracketed notices (`[…N lines elided…]`, truncation
/// hints). This strips the header and notices and removes the `N| ` prefixes
/// so the read box shows exactly the code the model read (mirrors
/// `glob_block_text`). Multiple results are joined with a blank line; `None`
/// when nothing readable remains.
pub(crate) fn read_block_text(part: &ToolPart) -> Option<String> {
    let Ok(json) = serde_json::from_str::<serde_json::Value>(part.output.as_deref()?) else {
        return None;
    };
    let results = json.as_array()?;
    let mut blocks: Vec<String> = Vec::new();
    for result in results {
        let content = result.get("content")?.as_str()?;
        let mut code: Vec<&str> = Vec::new();
        for line in content.lines() {
            if line.starts_with(HL_FILE_PREFIX) {
                continue; // hashline header `¶path#hash`
            }
            // Numbered hashline: `N| text` → keep `text`. The bare `…` elision
            // marker is kept too (it is part of what the model read). Bracketed
            // notices and any other unnumbered line are dropped.
            if let Some(body) = strip_numbered_prefix(line) {
                code.push(body);
            } else if line.trim() == "…" {
                code.push("…");
            }
        }
        if !code.is_empty() {
            blocks.push(code.join("\n"));
        }
    }
    if blocks.is_empty() {
        None
    } else {
        Some(blocks.join("\n\n"))
    }
}

/// Split a hashline `N| text` line into its body, or `None` when the line is
/// not numbered (the separator is [`HL_LINE_BODY_SEP`]).
fn strip_numbered_prefix(line: &str) -> Option<&str> {
    let (num, rest) = line.split_once(HL_LINE_BODY_SEP)?;
    if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(rest)
}

/// Status glyph prefix and warning flag for a completed search-tool result.
struct GlobStatus<'a> {
    glyph: &'a str,
    warning: bool,
}

fn glob_status(part: &ToolPart) -> Option<GlobStatus<'_>> {
    if !matches!(part.status, ToolStatus::Completed) {
        return None;
    }
    let Ok(json) = serde_json::from_str::<serde_json::Value>(part.output.as_deref()?) else {
        return None;
    };
    let warning = json
        .get("timed_out")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || json
            .get("limit_reached")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    let glyph = if warning {
        "\u{26A0}"
    } else if json
        .get("useless")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        "\u{2715}"
    } else if json
        .get("matches")
        .and_then(|m| m.as_array())
        .is_some_and(|a| !a.is_empty())
    {
        "\u{2713}"
    } else {
        ""
    };
    Some(GlobStatus { glyph, warning })
}

/// Render a glob tool. Completed globs with results draw an expandable block:
/// the labelled header plus the file list (grouped/flat per the tool's
/// `format`), collapsed to a fixed preview until toggled. Running globs keep
/// the lightweight single-line spinner label.
/// Vertical padding inside the tool boxes (Glob, bash, write): 1 blank row
/// above the title and 1 below the last content row (mirrors the Summarizing
/// box).
const TOOL_BOX_PAD_V: u16 = 1;

/// Columns a tool box reserves left of its content (frame rail + indent):
/// content paints at `x + TOOL_BOX_X_PAD` with `max_w - TOOL_BOX_X_PAD`
/// usable columns. Shared by every box renderer and the row estimator.
const TOOL_BOX_X_PAD: u16 = 3;

pub fn render_glob(ctx: &mut ToolRenderCtx, part: &ToolPart, part_idx: u16) {
    let pattern = input_value(&part.input, "pattern").unwrap_or_default();
    let path = input_value(&part.input, "path");
    let is_completed = matches!(part.status, ToolStatus::Completed);
    let is_running = matches!(part.status, ToolStatus::Running);

    let mut label = format!("Glob \"{pattern}\"");
    if let Some(p) = path {
        let _ = write!(label, " in {p}");
    }
    let status = is_completed.then(|| glob_status(part)).flatten();
    if let Some(status) = &status
        && !status.glyph.is_empty()
    {
        let _ = write!(label, " {glyph}", glyph = status.glyph);
    }

    let tool_id = spinner_key("glob", part.tool_call_id.as_deref(), part_idx);
    ctx.state
        .manage_tool_spinner(&tool_id, part, ctx.theme, is_running);
    let spinner = ctx
        .state
        .tool_spinners
        .get(&tool_id)
        .filter(|s| !s.is_idle());

    let fg = if matches!(part.status, ToolStatus::Failed(_)) {
        ctx.theme.error
    } else if is_completed {
        if status.as_ref().is_some_and(|s| s.warning) {
            ctx.theme.warning
        } else {
            ctx.theme.text_muted
        }
    } else {
        ctx.theme.text
    };

    // Only completed globs with listable output render the expandable block.
    let Some(body) = glob_block_text(part) else {
        *ctx.line_h = 1;
        render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &label, fg, spinner);
        return;
    };

    let id = part.tool_call_id.as_deref().unwrap_or("glob");
    let expanded = ctx.state.is_expanded(id);
    let collapsed = crate::util::scroll::collapse_tool_output(&body, 10, 800);
    let display = if expanded || !collapsed.overflow {
        &body
    } else {
        &collapsed.output
    };

    let content_w = tool_box_content_w(ctx.max_w);
    // Wrapped rows: long path lines fold onto extra visual rows inside the
    // box instead of being cut off at its edge (shared counter -
    // `estimate_part_height` sizes the box from the same source).
    let lines = tool_box_rows(display.lines(), None, content_w)
        .max(1)
        .saturating_add(u16::from(collapsed.overflow));
    // 1 blank row of internal padding above the title (the bottom-padding
    // row is the last row of the box), matching the Summarizing box.
    let area = Rect::new(
        ctx.x,
        ctx.y,
        ctx.max_w.saturating_add(3),
        lines + 2 + TOOL_BOX_PAD_V,
    );
    *ctx.line_h = area.height;

    let mut border_box = BoxRenderable::new();
    border_box.set_background_color(Some(ctx.theme.background_panel.into()));
    border_box.set_border_color(Some(ctx.theme.background.into()));
    border_box.set_border_sides(BorderSidesConfig {
        left: false,
        top: false,
        right: false,
        bottom: false,
    });
    border_box.set_custom_border_chars(blank_border_chars());
    border_box.render_self(ctx.buf, area);

    let x_off = ctx.x + TOOL_BOX_X_PAD;
    let title_style = Style::default().fg(rgba_color(ctx.theme.text_muted));
    draw_text_line(
        ctx.buf,
        &label,
        x_off,
        ctx.y + TOOL_BOX_PAD_V,
        content_w,
        title_style,
    );

    let content_style = Style::default().fg(rgba_color(ctx.theme.text));
    let link_style = Style::default()
        .fg(rgba_color(ctx.theme.markdown_link))
        .add_modifier(Modifier::UNDERLINED);
    let mut ly = ctx.y + TOOL_BOX_PAD_V + 1;
    for line in display.lines() {
        // `word_wrap` always yields at least one chunk per line (a blank
        // line arrives as a single empty chunk), so every source line
        // reserves exactly the rows the shared counter counted.
        for chunk in word_wrap(line, content_w) {
            if ly >= area.bottom() {
                break;
            }
            // Emulate the chat's markdown link styling for file rows: the
            // underline starts on the first path glyph (leading grouped/tree
            // indentation is exempt). Directory headers (ending in `/`) stay
            // plain. Each wrap chunk carries its own indent, so a folded
            // path keeps the styling on its continuation rows.
            draw_link_row(
                ctx.buf,
                &chunk,
                x_off,
                ly,
                content_w,
                content_style,
                link_style,
            );
            ly += 1;
        }
    }
    if collapsed.overflow {
        draw_overflow_hint(ctx, x_off, expanded, ly - (ctx.y + TOOL_BOX_PAD_V + 1));
    }
}

pub fn render_read(ctx: &mut ToolRenderCtx, part: &ToolPart, part_idx: u16) {
    let filepath = input_filepath(&part.input).unwrap_or_default();
    let is_running = matches!(part.status, ToolStatus::Running);
    let is_completed = matches!(part.status, ToolStatus::Completed);

    let tool_id = spinner_key("read", part.tool_call_id.as_deref(), part_idx);
    ctx.state
        .manage_tool_spinner(&tool_id, part, ctx.theme, is_running);
    let spinner = ctx
        .state
        .tool_spinners
        .get(&tool_id)
        .filter(|s| !s.is_idle());

    // Completed reads with parseable content draw a code box styled like the
    // Write box. Large reads collapse to a preview (like the Glob/bash box):
    // the first lines with a "…" marker and a "Click to expand" hint; clicking
    // toggles the full file the model read.
    if is_completed && let Some(code) = read_block_text(part) {
        let id = part.tool_call_id.as_deref().unwrap_or("read");
        let expanded = ctx.state.is_expanded(id);
        let collapsed = crate::util::scroll::collapse_tool_output(&code, 10, 800);
        let display = if expanded || !collapsed.overflow {
            &code
        } else {
            &collapsed.output
        };
        // Wrapped rows: long file lines fold onto extra visual rows inside
        // the code panel (same counter as `estimate_part_height`), and the
        // panel draws every chunk of the pre-selected display text.
        let content_rows = code_panel_rows(display, ctx.max_w, usize::MAX).max(1);
        let lines = content_rows + u16::from(collapsed.overflow);
        // 1 blank row of internal padding above the title (the bottom-padding
        // row is the last row of the box), matching the Write box.
        let area = Rect::new(
            ctx.x,
            ctx.y,
            ctx.max_w.saturating_add(3),
            lines + 2 + TOOL_BOX_PAD_V,
        );
        *ctx.line_h = area.height;

        draw_code_panel(
            ctx,
            area,
            &format!("# Read {filepath}"),
            &filepath,
            display,
            content_rows,
            false,
        );
        if collapsed.overflow {
            draw_overflow_hint(ctx, ctx.x + TOOL_BOX_X_PAD, expanded, content_rows);
        }
        return;
    }

    // Running/failed/no-code reads keep the lightweight single-line label.
    let label = format!("Read {filepath}");
    let fg = tool_label_fg(&part.status, ctx.theme);
    *ctx.line_h = 1;
    render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &label, fg, spinner);
}

pub fn render_grep(ctx: &mut ToolRenderCtx, part: &ToolPart, part_idx: u16) {
    let pattern = input_value(&part.input, "pattern").unwrap_or_default();
    let path = input_value(&part.input, "path");
    let is_completed = matches!(part.status, ToolStatus::Completed);
    let is_running = matches!(part.status, ToolStatus::Running);

    let mut label = format!("Grep \"{pattern}\"");
    if let Some(p) = path {
        let _ = write!(label, " in {p}");
    }
    let (summary, has_warning) = search_tool_summary(part);
    if let Some(summary) = summary {
        label.push_str(&summary);
    }

    let fg = if matches!(part.status, ToolStatus::Failed(_)) {
        ctx.theme.error
    } else if is_completed {
        if has_warning {
            ctx.theme.warning
        } else {
            ctx.theme.text_muted
        }
    } else {
        ctx.theme.text
    };
    let tool_id = spinner_key("grep", part.tool_call_id.as_deref(), part_idx);
    ctx.state
        .manage_tool_spinner(&tool_id, part, ctx.theme, is_running);
    let spinner = ctx
        .state
        .tool_spinners
        .get(&tool_id)
        .filter(|s| !s.is_idle());
    *ctx.line_h = 1;
    render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &label, fg, spinner);
}

pub fn render_webfetch(ctx: &mut ToolRenderCtx, part: &ToolPart, part_idx: u16) {
    let url = input_value(&part.input, "url").unwrap_or_default();
    let _is_completed = matches!(part.status, ToolStatus::Completed);
    let is_running = matches!(part.status, ToolStatus::Running);

    let label = format!("WebFetch {url}");
    let fg = tool_label_fg(&part.status, ctx.theme);
    let tool_id = spinner_key("webfetch", part.tool_call_id.as_deref(), part_idx);
    ctx.state
        .manage_tool_spinner(&tool_id, part, ctx.theme, is_running);
    let spinner = ctx
        .state
        .tool_spinners
        .get(&tool_id)
        .filter(|s| !s.is_idle());
    *ctx.line_h = 1;
    render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &label, fg, spinner);
}

pub fn render_websearch(ctx: &mut ToolRenderCtx, part: &ToolPart, part_idx: u16) {
    let query = input_value(&part.input, "query").unwrap_or_default();
    let provider = input_value(&part.input, "provider");
    let _is_completed = matches!(part.status, ToolStatus::Completed);
    let is_running = matches!(part.status, ToolStatus::Running);

    let provider_label = web_search_provider_label(provider.as_deref());
    let label = format!("{provider_label} \"{query}\"");
    let fg = tool_label_fg(&part.status, ctx.theme);
    let tool_id = spinner_key("websearch", part.tool_call_id.as_deref(), part_idx);
    ctx.state
        .manage_tool_spinner(&tool_id, part, ctx.theme, is_running);
    let spinner = ctx
        .state
        .tool_spinners
        .get(&tool_id)
        .filter(|s| !s.is_idle());
    *ctx.line_h = 1;
    render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &label, fg, spinner);
}

pub fn render_task(ctx: &mut ToolRenderCtx, part: &ToolPart, part_idx: u16) {
    let description = input_value(&part.input, "description").unwrap_or_default();
    let _is_completed = matches!(part.status, ToolStatus::Completed);
    let is_running = matches!(part.status, ToolStatus::Running);

    let content = if description.is_empty() {
        "Delegating".to_string()
    } else {
        description
    };

    let fg = tool_label_fg(&part.status, ctx.theme);
    let tool_id = spinner_key("task", part.tool_call_id.as_deref(), part_idx);
    ctx.state
        .manage_tool_spinner(&tool_id, part, ctx.theme, is_running);
    let spinner = ctx
        .state
        .tool_spinners
        .get(&tool_id)
        .filter(|s| !s.is_idle());
    *ctx.line_h = 1;
    render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &content, fg, spinner);
}

/// Compact summary of a completed ask_questions call. This is what the chat
/// renders in place of the old one-line "Asking questions" label, so the
/// user can re-read what was asked and answered. It returns None while the
/// tool is running/failed or when the output isn't parseable QuestionOutput JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
struct QuestionAnswer {
    question: String,
    answer: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QuestionLineKind {
    Question,
    QuestionContinuation,
    Answer,
    AnswerContinuation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct QuestionLine {
    kind: QuestionLineKind,
    text: String,
}

impl QuestionLine {
    fn display_text(&self) -> String {
        let prefix = match self.kind {
            QuestionLineKind::Question => "?  ",
            QuestionLineKind::QuestionContinuation => "│  ",
            QuestionLineKind::Answer => "└─ ",
            QuestionLineKind::AnswerContinuation => "   ",
        };
        format!("{prefix}{}", self.text)
    }
}

fn question_answers(part: &ToolPart) -> Option<Vec<QuestionAnswer>> {
    if !matches!(part.status, ToolStatus::Completed) {
        return None;
    }
    let output = part.output.as_deref()?;
    let parsed = serde_json::from_str::<QuestionOutput>(output).ok()?;

    let mut answers = Vec::with_capacity(parsed.questions.len());
    for (qi, q) in parsed.questions.iter().enumerate() {
        // Correlate the answer to its question by id; fall back to position.
        let answer = parsed
            .answers
            .iter()
            .find(|a| a.id == q.id)
            .or_else(|| parsed.answers.get(qi))
            .and_then(|a| {
                a.answer
                    .clone()
                    .or_else(|| a.selected.as_ref().map(|s| s.join(", ")))
            })
            .unwrap_or_else(|| "no answer".to_string());
        answers.push(QuestionAnswer {
            question: q.question.trim().to_string(),
            answer: answer.trim().to_string(),
        });
    }
    (!answers.is_empty()).then_some(answers)
}

fn question_lines(answers: &[QuestionAnswer], max_w: u16) -> Vec<QuestionLine> {
    let question_w = max_w.saturating_sub(3).max(1);
    let answer_w = max_w.saturating_sub(3).max(1);
    let mut lines = Vec::new();

    for pair in answers {
        for (i, text) in word_wrap(&pair.question, question_w)
            .into_iter()
            .enumerate()
        {
            lines.push(QuestionLine {
                kind: if i == 0 {
                    QuestionLineKind::Question
                } else {
                    QuestionLineKind::QuestionContinuation
                },
                text,
            });
        }
        for (i, text) in word_wrap(&pair.answer, answer_w).into_iter().enumerate() {
            lines.push(QuestionLine {
                kind: if i == 0 {
                    QuestionLineKind::Answer
                } else {
                    QuestionLineKind::AnswerContinuation
                },
                text,
            });
        }
    }
    lines
}

pub fn question_summary(part: &ToolPart) -> Option<String> {
    let answers = question_answers(part)?;
    let mut summary = String::new();
    for (i, pair) in answers.iter().enumerate() {
        if i > 0 {
            summary.push('\n');
        }
        summary.push_str("?  ");
        summary.push_str(&pair.question);
        summary.push('\n');
        summary.push_str("└─ ");
        summary.push_str(&pair.answer);
    }
    (!summary.is_empty()).then_some(summary)
}

pub(crate) fn question_display_lines(part: &ToolPart, max_w: u16) -> Option<Vec<String>> {
    let answers = question_answers(part)?;
    Some(
        question_lines(&answers, max_w)
            .iter()
            .map(QuestionLine::display_text)
            .collect(),
    )
}

pub(crate) fn question_height(part: &ToolPart, max_w: u16) -> Option<u16> {
    let answers = question_answers(part)?;
    Some(question_lines(&answers, max_w).len().max(1) as u16)
}

pub fn render_question_tool(ctx: &mut ToolRenderCtx, part: &ToolPart) {
    if let Some(answers) = question_answers(part) {
        let lines = question_lines(&answers, ctx.max_w);
        *ctx.line_h = lines.len().max(1) as u16;

        let base_style = Style::default().bg(rgba_color(ctx.theme.background));
        let question_style = base_style.fg(rgba_color(ctx.theme.text_muted));
        let marker_style = base_style
            .fg(Color::White)
            .bg(rgba_color(ctx.theme.primary))
            .add_modifier(Modifier::BOLD);
        let connector_style = base_style.fg(rgba_color(ctx.theme.secondary));
        let answer_style = base_style
            .fg(rgba_color(ctx.theme.text))
            .add_modifier(Modifier::BOLD);

        for (i, line) in lines.iter().enumerate() {
            let y = ctx.y + i as u16;
            for x in ctx.x..ctx.x.saturating_add(ctx.max_w) {
                if let Some(cell) = ctx.buf.cell_mut((x, y)) {
                    cell.set_char(' ');
                    cell.set_style(base_style);
                }
            }

            match line.kind {
                QuestionLineKind::Question => {
                    if ctx.x > 0 {
                        draw_text_line(ctx.buf, " ", ctx.x - 1, y, 1, marker_style);
                    }
                    draw_text_line(ctx.buf, "?", ctx.x, y, 1, marker_style);
                    draw_text_line(ctx.buf, " ", ctx.x.saturating_add(1), y, 1, marker_style);
                    draw_text_line(
                        ctx.buf,
                        &line.text,
                        ctx.x.saturating_add(3),
                        y,
                        ctx.max_w.saturating_sub(3),
                        question_style,
                    );
                }
                QuestionLineKind::QuestionContinuation => {
                    draw_text_line(ctx.buf, "│", ctx.x, y, 1, connector_style);
                    draw_text_line(
                        ctx.buf,
                        &line.text,
                        ctx.x.saturating_add(3),
                        y,
                        ctx.max_w.saturating_sub(3),
                        question_style,
                    );
                }
                QuestionLineKind::Answer => {
                    draw_text_line(ctx.buf, "└─", ctx.x, y, 2, connector_style);
                    draw_text_line(
                        ctx.buf,
                        &line.text,
                        ctx.x.saturating_add(3),
                        y,
                        ctx.max_w.saturating_sub(3),
                        answer_style,
                    );
                }
                QuestionLineKind::AnswerContinuation => draw_text_line(
                    ctx.buf,
                    &line.text,
                    ctx.x.saturating_add(3),
                    y,
                    ctx.max_w.saturating_sub(3),
                    answer_style,
                ),
            }
        }
        return;
    }

    let label = "Asking questions".to_string();
    let fg = tool_label_fg(&part.status, ctx.theme);
    *ctx.line_h = 1;
    render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &label, fg, None);
}

/// Parse the tool output JSON and return formatted display lines for TODO items.
/// Shared by both `render_todo` and `estimate_part_height` so the line count
/// is consistent between rendering and height estimation.
///
/// Matches OpenCode's inline TodoWrite style: flat list of items with
/// bracket status symbols and no group headers or IDs.
/// The copy/selection body for a tool part: exactly what the renderer draws
/// for its type (formatted TODO list, extracted diff, code preview), never
/// the raw JSON schema stored in `output`. Returns `None` when the tool
/// renders no body on screen.
pub fn tool_copy_text(part: &ToolPart) -> Option<String> {
    let output = part.output.as_deref().unwrap_or("").trim();
    match tool_display(&part.tool) {
        "todo" => (!output.is_empty()).then(|| format_todo_output(output).join("\n")),
        // The Q&A summary is exactly what's rendered on screen.
        "question" => question_summary(part),
        "edit" => {
            if output.is_empty() || !matches!(part.status, ToolStatus::Completed) {
                return None;
            }
            let diff = if looks_like_unified_diff(output) {
                Some(output.to_string())
            } else {
                extract_diff_from_json(output)
            };
            // Mirror render_edit's 30-line cap.
            diff.map(|d| d.lines().take(30).collect::<Vec<_>>().join("\n"))
        }
        "read" => read_block_text(part),
        "write" => {
            // The screen shows the content from the tool *input*, not the
            // output; a warnings payload means nothing was written and the
            // renderer falls back to the label-only view (same predicate as
            // the renderer via `write_box_lines`).
            write_box_lines(part)?;
            let content = input_content(&part.input).unwrap_or_default();
            (!content.is_empty()).then(|| content.lines().take(20).collect::<Vec<_>>().join("\n"))
        }
        // NOTE: keyed on the RAW tool name - tool_display("subagent_call")
        // falls through to "generic", so a display-keyed arm never matches.
        _ if part.tool == "subagent_call" => {
            // The chat never DRAWS the subagent body (render_generic keeps
            // to a one-line label), but drag-selection over the part still
            // copies this text. `part.output` is the persisted
            // SubAgentCallOutput envelope (or a plain report on the
            // internal path) whose first line is the CONSUMED severity
            // header - copying it would leak `<!-- severity: ... -->` into
            // the user's clipboard. Unwrap the envelope and strip the
            // header, mirroring exactly what the box displays
            // (subagent_display_output → subagent_visible_body).
            let report = subagent_display_output(output.to_string());
            let visible = subagent_visible_body(&report).trim().to_string();
            (!visible.is_empty()).then_some(visible)
        }
        _ => (!output.is_empty()).then(|| output.to_string()),
    }
}

pub fn format_todo_output(output: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();

    lines.push("# Todos".to_string());

    if let Ok(json) = serde_json::from_str::<serde_json::Value>(output) {
        let items = json
            .get("list")
            .and_then(|l| l.get("items"))
            .and_then(|i| i.as_array());

        if let Some(items) = items {
            for item in items {
                let desc = item
                    .get("description")
                    .and_then(|d| d.as_str())
                    .unwrap_or("");
                let status = item.get("status").and_then(|s| s.as_str()).unwrap_or("?");
                let symbol = match status {
                    "completed" => "\u{2713}",
                    "in_progress" => "\u{25CF}",
                    "cancelled" => "\u{2717}",
                    _ => " ",
                };
                lines.push(format!("[{symbol}] {desc}"));
            }
        }

        if let Some(nags) = json.get("nags").and_then(|n| n.as_array()) {
            for nag in nags {
                if let Some(msg) = nag.get("message").and_then(|m| m.as_str()) {
                    lines.push(format!("  \u{26A0} {msg}"));
                }
            }
        }

        let has_items = items.is_some_and(|i| !i.is_empty());
        if !has_items
            && json
                .get("nags")
                .and_then(|n| n.as_array())
                .is_none_or(|n| n.is_empty())
        {
            lines.push("  (empty)".to_string());
        }
    } else {
        for line in output.lines() {
            lines.push(line.to_string());
        }
    }

    lines
}

pub fn render_todo(ctx: &mut ToolRenderCtx, part: &ToolPart) {
    let tool_name: &str = &part.tool;
    let output = part.output.as_deref().unwrap_or("").trim();
    let is_running = matches!(part.status, ToolStatus::Running);

    if is_running || output.is_empty() {
        let is_failed = matches!(part.status, ToolStatus::Failed(_));
        if is_failed {
            let label = match tool_name {
                "plan_todo_write" => "TODO Write".to_string(),
                _ => tool_name.to_string(),
            };
            let style = Style::default().fg(rgba_color(ctx.theme.text_muted));
            *ctx.line_h = 1;
            draw_text_line(ctx.buf, &label, ctx.x, ctx.y, ctx.max_w, style);
        } else {
            *ctx.line_h = 1;
        }
        return;
    }

    let formatted = format_todo_output(output);
    if formatted.is_empty() {
        *ctx.line_h = 1;
        return;
    }
    let content_w = tool_box_content_w(ctx.max_w);
    // Wrapped rows: long descriptions fold onto extra visual rows inside
    // the box instead of being cut off at its edge (shared counter -
    // `estimate_part_height` sizes the box from the same source).
    let total_lines = tool_box_rows(formatted.iter(), None, content_w).max(1);
    let box_h = total_lines.saturating_add(2);
    *ctx.line_h = box_h;

    let area_w = ctx.max_w.saturating_add(3);
    let area = Rect::new(ctx.x, ctx.y, area_w, box_h);

    let bg_style = Style::default().bg(rgba_color(ctx.theme.background_panel));
    for ly in ctx.y..ctx.y + box_h {
        for lx in ctx.x..ctx.x + area_w {
            if let Some(cell) = ctx.buf.cell_mut((lx, ly)) {
                cell.set_char(' ');
                cell.set_style(bg_style);
            }
        }
    }

    let title_style = Style::default().fg(rgba_color(ctx.theme.text_muted));
    let item_style = Style::default().fg(rgba_color(ctx.theme.text));
    let content_x = ctx.x + TOOL_BOX_X_PAD;
    let content_bottom = area.bottom().saturating_sub(1);
    let mut ly = ctx.y + 1;
    for chunk in word_wrap(&formatted[0], content_w) {
        if ly >= content_bottom {
            break;
        }
        draw_text_line(ctx.buf, &chunk, content_x, ly, content_w, title_style);
        ly += 1;
    }

    for line in formatted.iter().skip(1) {
        // `word_wrap` always yields at least one chunk per line (a blank
        // line arrives as a single empty chunk), so every source line
        // reserves exactly the rows the shared counter counted.
        for chunk in word_wrap(line, content_w) {
            if ly >= content_bottom {
                break;
            }
            draw_text_line(ctx.buf, &chunk, content_x, ly, content_w, item_style);
            ly += 1;
        }
    }
}

pub fn render_generic(ctx: &mut ToolRenderCtx, part: &ToolPart, part_idx: u16) {
    let tool_name = &part.tool;
    let is_completed = matches!(part.status, ToolStatus::Completed);
    let is_running = matches!(part.status, ToolStatus::Running);

    let label = if is_completed {
        tool_name.clone()
    } else {
        format!("Writing {tool_name}")
    };
    let fg = tool_label_fg(&part.status, ctx.theme);
    let tool_id = spinner_key("generic", part.tool_call_id.as_deref(), part_idx);
    ctx.state
        .manage_tool_spinner(&tool_id, part, ctx.theme, is_running);
    let spinner = ctx
        .state
        .tool_spinners
        .get(&tool_id)
        .filter(|s| !s.is_idle());
    *ctx.line_h = 1;
    render_inline_tool(ctx.buf, ctx.x, ctx.y, ctx.max_w, &label, fg, spinner);
}

pub fn dispatch_tool(ctx: &mut ToolRenderCtx, part: &ToolPart, part_idx: u16) {
    let display = tool_display(&part.tool);
    match display {
        "bash" => render_shell(ctx, part, part_idx),
        "glob" => render_glob(ctx, part, part_idx),
        "read" => render_read(ctx, part, part_idx),
        "grep" => render_grep(ctx, part, part_idx),
        "webfetch" => render_webfetch(ctx, part, part_idx),
        "websearch" => render_websearch(ctx, part, part_idx),
        "write" => render_write(ctx, part),
        "edit" => render_edit(ctx, part),
        "task" => render_task(ctx, part, part_idx),
        "question" => render_question_tool(ctx, part),
        "todo" => render_todo(ctx, part),
        _ => render_generic(ctx, part, part_idx),
    }
}
