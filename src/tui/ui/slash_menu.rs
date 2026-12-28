use morpheus::commands::Command;
pub use morpheus::commands::Scope as CommandScope;
use morpheus_tui::core::lib::rgba::RGBA;
use morpheus_tui::core::types::{MouseButton, MouseEvent, MouseEventType};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};

use crate::component::spinner::SpinnerState;
use crate::theme::{Theme, rgba_color};
use crate::util::draw::draw_text_line_compact;

/// Maximum number of command rows the menu shows at once. More commands than
/// this scroll inside the window ([`SlashMenu::visible_window`]).
const MAX_ROWS: usize = 6;

fn draw_bg_line(buf: &mut Buffer, x: u16, y: u16, width: u16, color: Color) {
    for cx in x..(x + width) {
        if let Some(cell) = buf.cell_mut((cx, y)) {
            // Clear the cell too: the menu band overlays whatever the chat
            // rendered in those rows, so stale glyphs must not bleed through.
            cell.set_char(' ');
            cell.set_style(Style::default().bg(color));
        }
    }
}

fn selected_foreground_color(bg: RGBA, fallback: RGBA) -> Color {
    let (r, g, b, a) = bg.to_ints();
    let (r, g, b) = if a == 0 {
        let (fr, fg, fb, _) = fallback.to_ints();
        (fr, fg, fb)
    } else {
        (r, g, b)
    };

    let luminance = (0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)) / 255.0;
    if luminance > 0.5 {
        Color::Rgb(0, 0, 0)
    } else {
        Color::Rgb(255, 255, 255)
    }
}

#[derive(Clone)]
pub struct SlashCommand {
    pub name: String,
    pub desc: String,
}

/// Unknown commands belong to the focused agent's own command source.
#[must_use]
pub fn command_scope(name: &str) -> CommandScope {
    Command::from_name(name).map_or(CommandScope::Agent, |command| command.metadata().2)
}

pub fn worktree_command_entry() -> SlashCommand {
    SlashCommand::from(Command::Worktree)
}

/// The `/cwd` slash entry for a PANE's menu. The command is Agent-scoped and
/// lives in the shared inventory, but it is deliberately absent from the
/// main agent's list: only panes run in a directory of their own.
pub fn cwd_command_entry() -> SlashCommand {
    SlashCommand::from(Command::Cwd)
}

impl From<Command> for SlashCommand {
    fn from(command: Command) -> Self {
        let (name, desc, _) = command.metadata();
        Self {
            name: name.into(),
            desc: desc.into(),
        }
    }
}

impl From<morpheus::skill_command::SkillEntry> for SlashCommand {
    fn from(entry: morpheus::skill_command::SkillEntry) -> Self {
        Self {
            name: entry.command_name(),
            desc: entry.description,
        }
    }
}

/// The `/undo` slash entry for an ACP PANE's menu.
///
/// `/undo` is a Global-scoped command (the App handles it, never the pane),
/// but an ACP pane's menu is built from its OWN published commands - the
/// harness has no notion of morpheus checkpoints and never lists it. The entry is
/// therefore synthesized for every ACP pane, exactly like `/worktree`; the
/// Morpheus pane gets `/undo` from the base list and must not append a second
/// copy. Picking it with an ACP pane focused opens that pane's checkpoints.
#[must_use]
pub fn undo_command_entry() -> SlashCommand {
    SlashCommand {
        name: "undo".into(),
        desc: "Rewind this agent's conversation to a checkpoint".into(),
    }
}

pub fn confidence_command_entry() -> SlashCommand {
    SlashCommand {
        name: "confidence".into(),
        desc: "Set confidence in an external agent for its current model".into(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashMenuMouseAction {
    None,
    Consumed,
    Execute,
}

/// OpenCode-faithful slash ("/") autocomplete menu.
/// Renders inline above the prompt, not as a modal dialog.
///
/// The command SOURCE is dynamic: the default morpheus set, or the focused
/// `/agents` pane's own command list (the agent's exact spellings). While
/// an agent snapshot is being fetched the menu renders a spinner row
/// instead of commands - the probe takes seconds, so the user sees WHY the
/// list is still empty.
///
/// Which command source the slash menu is currently serving. The router
/// reads this - not the split's focus - so a picked command can never
/// disagree with the list the user saw: the menu's own source IS the
/// routing decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The morpheus harness's own set (the main agent / no pane focused).
    Morpheus,
    /// A focused agent pane's own list (already blocklist-filtered).
    Agent,
}

pub struct SlashMenu {
    pub visible: bool,
    pub query: String,
    pub selected: usize,
    pub commands: Vec<SlashCommand>,
    /// The user's skills, shown as `/skill:<name>` entries when the input is
    /// the `/skill:` form.
    pub skills: Vec<SlashCommand>,
    /// True while the menu serves the skill list instead of `commands`.
    pub skill_mode: bool,
    /// Which list `commands` currently holds (see [`Source`]).
    pub source: Source,
    /// True while an agent command snapshot is being fetched for the
    /// focused pane: the menu shows a spinner row, accepts navigation
    /// keys as a no-op, and refuses execution.
    pub loading: bool,
    /// Animation state for the loading row (advanced by the render tick
    /// while `loading` is set, same contract the ModelList spinner has).
    pub spinner: SpinnerState,
}

impl SlashMenu {
    pub fn new() -> Self {
        Self {
            visible: false,
            query: String::new(),
            selected: 0,
            commands: Self::morpheus_commands(),
            skills: Vec::new(),
            skill_mode: false,
            source: Source::Morpheus,
            loading: false,
            spinner: SpinnerState::new(),
        }
    }

    /// The main agent's own command set (the default source). A pane's menu is
    /// built on it too and appends [`confidence_command_entry`]; `/confidence`
    /// rates a pane's agent, so only the main agent's list omits it.
    pub fn morpheus_commands() -> Vec<SlashCommand> {
        Command::ALL
            .iter()
            .copied()
            // `/confidence` and `/cwd` belong to the PANES' menus: they rate
            // and move an agent pane, and the main agent is not a pane.
            .filter(|command| {
                !matches!(
                    command,
                    Command::Confidence | Command::Cwd | Command::Manager
                )
            })
            .map(SlashCommand::from)
            .collect()
    }

    /// Replace the skill list served in `/skill:` mode. Idempotent by
    /// content so repeated syncs keep the user's selection.
    pub fn set_skills(&mut self, skills: Vec<SlashCommand>) {
        let changed = self.skills.len() != skills.len()
            || self
                .skills
                .iter()
                .zip(skills.iter())
                .any(|(a, b)| a.name != b.name || a.desc != b.desc);
        if changed {
            self.skills = skills;
            if self.skill_mode {
                self.selected = 0;
            }
        }
    }

    /// The active entry list: skills in `/skill:` mode, commands otherwise.
    fn entries(&self) -> &[SlashCommand] {
        if self.skill_mode {
            &self.skills
        } else {
            &self.commands
        }
    }

    /// Swap the command source to an agent's own list (the pane's cached
    /// snapshot, blocklist-filtered by the app layer). Resets selection.
    pub fn set_agent_commands(&mut self, commands: Vec<SlashCommand>) {
        self.commands = commands;
        self.source = Source::Agent;
        self.loading = false;
        self.selected = 0;
    }

    /// Swap back to the morpheus command set (unfocused / closed split).
    pub fn set_morpheus_commands(&mut self) {
        self.commands = Self::morpheus_commands();
        self.source = Source::Morpheus;
        self.loading = false;
        self.selected = 0;
    }

    /// Flag the menu as fetching an agent's command snapshot: a spinner
    /// row renders until `set_agent_commands` / `set_morpheus_commands` swaps
    /// the source in.
    pub fn set_loading(&mut self, loading: bool) {
        self.loading = loading;
    }

    /// Whether `name` takes a free-form argument tail (`/name <args…>`).
    /// Only these keep the menu visible (and their tail routed) when the
    /// prompt holds arguments; every other command keeps the legacy
    /// no-arguments behavior - a space in the input hides the menu and
    /// the raw input submits as a plain prompt, exactly as before.
    #[must_use]
    pub fn takes_args(name: &str) -> bool {
        matches!(
            name,
            "agents" | "worktree" | "wallpaper" | "confidence" | "cwd" | "manager" | "harness"
        )
    }

    pub fn check_state(input: &str) -> (bool, String) {
        if !input.starts_with('/') {
            return (false, String::new());
        }
        let after_slash = &input[1..];
        match after_slash.find(' ') {
            // The legacy shape: a bare `/name` filters on the whole tail.
            None => (true, after_slash.to_string()),
            // `/name <args…>`: only an argument-taking command keeps the
            // menu up (filtering on its name part); anything else hides
            // it - today's behavior for a spaced input.
            Some(idx) => {
                let name = &after_slash[..idx];
                if Self::takes_args(name) {
                    (true, name.to_string())
                } else {
                    (false, String::new())
                }
            }
        }
    }

    /// The typed argument tail for `cmd_name` in the prompt's current
    /// input (`/worktree add feat` → `Some("add feat")`), when the
    /// command takes arguments and the input actually carries a tail.
    /// Read at pick time - the prompt still holds the typed text while
    /// the menu routes the selected command.
    #[must_use]
    pub fn command_arg_tail(input: &str, cmd_name: &str) -> Option<String> {
        if !Self::takes_args(cmd_name) {
            return None;
        }
        Self::typed_arg_tail(input, cmd_name).map(str::to_owned)
    }

    pub fn typed_arg_tail<'a>(input: &'a str, cmd_name: &str) -> Option<&'a str> {
        let rest = input.trim_start().strip_prefix('/')?;
        let (name, tail) = rest.split_once(char::is_whitespace)?;
        if !name.eq_ignore_ascii_case(cmd_name) {
            return None;
        }
        let tail = tail.trim();
        (!tail.is_empty()).then_some(tail)
    }

    pub fn update(&mut self, input: &str) {
        if let Some(query) = morpheus::skill_command::menu_query(input) {
            self.visible = true;
            self.skill_mode = true;
            self.query = query.to_string();
        } else {
            let (should_be_visible, query) = Self::check_state(input);
            self.visible = should_be_visible;
            self.skill_mode = false;
            self.query = query;
        }
        if self.visible {
            let exact = self.commands.iter().position(|command| {
                !self.skill_mode && command.name.eq_ignore_ascii_case(&self.query)
            });
            self.selected = exact
                .or_else(|| self.filtered_indices().first().copied())
                .unwrap_or_default();
        }
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        let entries = self.entries();
        if self.query.is_empty() {
            return (0..entries.len()).collect();
        }
        entries
            .iter()
            .enumerate()
            .filter(|(_, cmd)| {
                let name = if self.skill_mode {
                    cmd.name
                        .strip_prefix(morpheus::skill_command::PREFIX)
                        .unwrap_or(&cmd.name)
                } else {
                    &cmd.name
                };
                morpheus::skill_command::matches_name(name, &self.query)
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn select_next(&mut self) {
        if self.loading {
            return;
        }
        let idxs = self.filtered_indices();
        if idxs.is_empty() {
            return;
        }
        let pos = idxs.iter().position(|&i| i == self.selected).unwrap_or(0);
        self.selected = idxs[(pos + 1) % idxs.len()];
    }

    pub fn select_prev(&mut self) {
        if self.loading {
            return;
        }
        let idxs = self.filtered_indices();
        if idxs.is_empty() {
            return;
        }
        let pos = idxs.iter().position(|&i| i == self.selected).unwrap_or(0);
        self.selected = if pos == 0 {
            idxs[idxs.len() - 1]
        } else {
            idxs[pos - 1]
        };
    }

    pub fn get_selected_command(&self) -> Option<&SlashCommand> {
        if self.loading {
            return None;
        }
        let idxs = self.filtered_indices();
        if idxs.is_empty() {
            return None;
        }
        let pos = idxs.iter().position(|&i| i == self.selected)?;
        Some(&self.entries()[idxs[pos]])
    }

    /// The slice of filtered indices shown in the menu's MAX_ROWS window,
    /// scrolled so the selected item is always on screen. Returns
    /// `(start, len)` into the filtered list - the same computation for the
    /// renderer and for mouse hit-testing, so a click always lands on the
    /// row that is drawn.
    fn visible_window(&self, idxs: &[usize]) -> (usize, usize) {
        let len = MAX_ROWS.min(idxs.len());
        if len == 0 {
            return (0, 0);
        }
        let pos = idxs.iter().position(|&i| i == self.selected).unwrap_or(0);
        // Keep the selection inside the window (same rule as the model list
        // dialog): scroll only once it falls past the last visible row.
        let start = if pos >= len { pos - len + 1 } else { 0 };
        (start, len)
    }

    /// Handle mouse input using the same selected index as keyboard navigation.
    /// `prompt_area` is the same area passed to `render()`.
    pub fn handle_mouse(
        &mut self,
        mouse: &MouseEvent,
        prompt_area: Rect,
        _theme: &Theme,
    ) -> SlashMenuMouseAction {
        if !self.visible {
            return SlashMenuMouseAction::None;
        }
        let idxs = self.filtered_indices();
        let (start, visible_rows) = self.visible_window(&idxs);
        // An empty result still reserves one row for the "No matching items"
        // placeholder.
        let max_rows = if idxs.is_empty() { 1 } else { visible_rows };
        let menu_y_start = prompt_area.y.saturating_sub(max_rows as u16);
        let menu_width = prompt_area.width;

        let x = mouse.x;
        let y = mouse.y;

        // Check if the pointer is within the menu bounds.
        if x < prompt_area.x || x >= prompt_area.x + menu_width {
            return SlashMenuMouseAction::None;
        }
        if y < menu_y_start || y >= menu_y_start + max_rows as u16 {
            return SlashMenuMouseAction::None;
        }

        let row = (y - menu_y_start) as usize;
        if !matches!(
            mouse.event_type,
            MouseEventType::ScrollUp | MouseEventType::ScrollDown
        ) && row < visible_rows
        {
            self.selected = idxs[start + row];
        }

        match mouse.event_type {
            MouseEventType::ScrollUp => {
                self.select_prev();
                SlashMenuMouseAction::Consumed
            }
            MouseEventType::ScrollDown => {
                self.select_next();
                SlashMenuMouseAction::Consumed
            }
            MouseEventType::Move | MouseEventType::Drag | MouseEventType::Down => {
                SlashMenuMouseAction::Consumed
            }
            MouseEventType::Up if mouse.button == MouseButton::Left && !idxs.is_empty() => {
                SlashMenuMouseAction::Execute
            }
            MouseEventType::Up => SlashMenuMouseAction::Consumed,
        }
    }

    /// Render autocomplete menu inline above prompt (like `OpenCode`).
    /// `prompt_area`: where the prompt is rendered.
    /// Renders just above the prompt with scrollable items.
    /// `mode_color` is the current harness mode's color (the same one the
    /// prompt's rails and caps use): the menu's side borders and the
    /// selected-row fill follow it so the menu reads as part of the prompt.
    pub fn render(&self, buf: &mut Buffer, prompt_area: Rect, theme: &Theme, mode_color: RGBA) {
        if !self.visible {
            return;
        }

        // Loading state: one spinner row instead of commands (an agent
        // snapshot probe is in flight - the list is empty BECAUSE of that,
        // so the placeholder below would lie about it).
        if self.loading {
            let row_y = prompt_area.y.saturating_sub(1);
            let menu_width = prompt_area.width;
            let content_x = prompt_area.x + 1;
            let content_width = menu_width.saturating_sub(2);
            draw_bg_line(
                buf,
                content_x,
                row_y,
                content_width,
                rgba_color(theme.background_element),
            );
            if let Some(cell) = buf.cell_mut((prompt_area.x, row_y)) {
                cell.set_char('│');
                cell.set_style(
                    Style::default()
                        .fg(rgba_color(mode_color))
                        .bg(rgba_color(theme.background)),
                );
            }
            if menu_width > 1
                && let Some(cell) = buf.cell_mut((prompt_area.x + menu_width - 1, row_y))
            {
                cell.set_char('│');
                cell.set_style(
                    Style::default()
                        .fg(rgba_color(mode_color))
                        .bg(rgba_color(theme.background)),
                );
            }
            let spinner_char = self.spinner.current_char();
            // The spinner alone carries the message: "loading" needs no
            // words after it - the frame is self-explanatory.
            let text = spinner_char.to_string();
            draw_text_line_compact(
                buf,
                &text,
                content_x + 1,
                row_y,
                content_width.saturating_sub(2),
                Style::default().fg(rgba_color(theme.text_muted)),
            );
            return;
        }

        let idxs = self.filtered_indices();
        let (start, visible_rows) = self.visible_window(&idxs);
        let max_rows = if idxs.is_empty() { 1 } else { visible_rows };

        // Render just above the prompt input area
        let menu_y_start = prompt_area.y.saturating_sub(max_rows as u16);
        let menu_width = prompt_area.width;
        // Keep the menu's normal rows on the same fill as the prompt box.
        let row_fill = rgba_color(theme.background_element);
        let border_fg = rgba_color(mode_color);
        let entries = self.entries();
        let command_column_width = idxs
            .iter()
            .map(|&i| format!("/{}", entries[i].name).chars().count())
            .max()
            .unwrap_or(0);

        // Draw each command option or no-results placeholder
        for row in 0..max_rows {
            let row_y = menu_y_start + row as u16;
            let is_no_results = idxs.is_empty();
            let (row_bg, cmd_text, desc_text, cmd_style, desc_style) = if is_no_results {
                (
                    row_fill,
                    String::new(),
                    "No matching items".to_string(),
                    Style::default(),
                    Style::default().fg(rgba_color(theme.text_muted)),
                )
            } else {
                let i = idxs[start + row];
                let cmd = &entries[i];
                let is_selected = i == self.selected;
                let row_bg = if is_selected {
                    rgba_color(mode_color)
                } else {
                    row_fill
                };
                let cmd_text = format!("/{}", cmd.name);
                let desc_text = format!(" {}", cmd.desc);
                let selected_fg = selected_foreground_color(mode_color, theme.background);
                let cmd_style = if is_selected {
                    Style::default().fg(selected_fg)
                } else {
                    Style::default().fg(rgba_color(theme.text))
                };
                let desc_style = if is_selected {
                    Style::default().fg(selected_fg)
                } else {
                    Style::default().fg(rgba_color(theme.text_muted))
                };
                (row_bg, cmd_text, desc_text, cmd_style, desc_style)
            };

            // content area leaves 1 cell gap to the left and right borders (match OpenCode)
            let content_x = prompt_area.x + 1;
            let content_width = menu_width.saturating_sub(2);
            draw_bg_line(buf, content_x, row_y, content_width, row_bg);

            // Draw left/right border lines with base background so the menu has a visible gap
            if let Some(cell) = buf.cell_mut((prompt_area.x, row_y)) {
                cell.set_char('│');
                cell.set_style(
                    Style::default()
                        .fg(border_fg)
                        .bg(rgba_color(theme.background)),
                );
            }
            if menu_width > 1
                && let Some(cell) = buf.cell_mut((prompt_area.x + menu_width - 1, row_y))
            {
                cell.set_char('│');
                cell.set_style(
                    Style::default()
                        .fg(border_fg)
                        .bg(rgba_color(theme.background)),
                );
            }

            let text_x = content_x + 1; // internal padding like OpenCode's paddingLeft
            let text_width = content_width.saturating_sub(2);
            if idxs.is_empty() {
                draw_text_line_compact(buf, &desc_text, text_x, row_y, text_width, desc_style);
            } else {
                draw_text_line_compact(buf, &cmd_text, text_x, row_y, text_width, cmd_style);
                let desc_x = text_x + command_column_width as u16;
                draw_text_line_compact(
                    buf,
                    &desc_text,
                    desc_x,
                    row_y,
                    text_width.saturating_sub(command_column_width as u16),
                    desc_style,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeRegistry;

    /// The scope inventory is the routing contract, so it must be COMPLETE:
    /// every command the morpheus menu offers declares a scope, and the
    /// inventory declares no command the menu does not offer (a stale row
    /// would silently classify a future command by an old name).
    #[test]
    fn every_morpheus_command_declares_its_scope() {
        // `/worktree` is part of the base list: it belongs to the MAIN agent
        // (whose menu IS this list) as much as to any pane, so the pane
        // sources must not append a second copy.
        let menu_names: Vec<String> = SlashMenu::morpheus_commands()
            .into_iter()
            .map(|command| command.name)
            .collect();
        let inventory_names: Vec<&str> = Command::ALL
            .iter()
            .map(|command| command.metadata().0)
            .collect();
        // `/confidence` and `/cwd` belong to the panes' menus, not the main
        // agent's.
        for pane_only in ["confidence", "cwd", "manager"] {
            assert!(
                !menu_names.iter().any(|name| name == pane_only),
                "`/{pane_only}` must not be served by the main agent's menu"
            );
        }
        let expected: Vec<&str> = inventory_names
            .iter()
            .copied()
            .filter(|name| !matches!(*name, "confidence" | "cwd" | "manager"))
            .collect();
        for name in &menu_names {
            assert!(
                expected.contains(&name.as_str()),
                "`/{name}` is in the morpheus menu but declares no scope in the shared inventory"
            );
        }
        for name in &expected {
            assert!(
                menu_names.iter().any(|menu| menu == name),
                "the shared inventory declares `/{name}` which the morpheus menu does not offer"
            );
        }
        assert_eq!(
            menu_names.len(),
            expected.len(),
            "no duplicate scope rows: {inventory_names:?}"
        );
        // The length comparison above cannot fail on a duplicate inside
        // `Command::ALL` paired with a missing menu row; compare DISTINCT
        // metadata names against the inventory size too.
        let mut distinct = inventory_names.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(
            distinct.len(),
            Command::ALL.len(),
            "duplicate command metadata names: {inventory_names:?}"
        );
    }

    /// The classification the product rules pin down: the TUI's own controls
    /// are Global (a per-pane `/background` would mean one terminal with six
    /// backgrounds - overengineering), while anything that customizes the
    /// AGENT is Agent-scoped (each pane runs an independent agent session).
    #[test]
    fn the_scope_split_matches_the_product_rule() {
        for global in [
            "background",
            "bell",
            "voice",
            "settings",
            "skill",
            "themes",
            "spinner",
            "router",
            "stations",
            "download",
            "providers",
            "agents",
            "new",
            "sessions",
            "rename",
            "undo",
        ] {
            assert_eq!(
                command_scope(global),
                CommandScope::Global,
                "`/{global}` is app/TUI state - exactly one per process"
            );
        }
        for agent in [
            "models", "compact", "toolcall", "tools", "export", "worktree", "cwd",
        ] {
            assert_eq!(
                command_scope(agent),
                CommandScope::Agent,
                "`/{agent}` customizes the agent, and every pane is its own agent"
            );
        }
        // An agent's own published command is never a morpheus global action.
        assert_eq!(command_scope("some_harness_command"), CommandScope::Agent);
    }

    fn mouse(event_type: MouseEventType, x: u16, y: u16) -> MouseEvent {
        MouseEvent::new(
            event_type,
            MouseButton::Left,
            x,
            y,
            morpheus_tui::core::types::MouseModifiers::none(),
        )
    }

    #[test]
    fn cwd_is_a_pane_only_argument_command() {
        assert!(
            !SlashMenu::morpheus_commands()
                .iter()
                .any(|command| command.name == "cwd"),
            "the main agent never offers /cwd"
        );
        assert_eq!(cwd_command_entry().name, "cwd");
        assert!(SlashMenu::takes_args("cwd"));
        assert_eq!(command_scope("cwd"), CommandScope::Agent);
    }

    #[test]
    fn exact_agent_command_wins_over_a_partial_builtin_match() {
        let mut menu = SlashMenu::new();
        menu.set_agent_commands(vec![
            Command::Providers.into(),
            SlashCommand {
                name: "provider".into(),
                desc: "Select the agent's provider".into(),
            },
        ]);
        menu.update("/provider");
        assert_eq!(menu.get_selected_command().unwrap().name, "provider");
    }

    #[test]
    fn hover_moves_the_shared_selection() {
        let mut menu = SlashMenu::new();
        menu.update("/");
        let prompt_area = Rect::new(10, 10, 40, 4);
        let theme = ThemeRegistry::new().default_theme().clone();

        let action = menu.handle_mouse(&mouse(MouseEventType::Move, 20, 6), prompt_area, &theme);

        assert_eq!(action, SlashMenuMouseAction::Consumed);
        assert_eq!(menu.selected, 2);
    }

    #[test]
    fn wheel_navigation_uses_the_keyboard_selection_state() {
        let mut menu = SlashMenu::new();
        menu.update("/");
        let prompt_area = Rect::new(10, 10, 40, 4);
        let theme = ThemeRegistry::new().default_theme().clone();

        let down = menu.handle_mouse(
            &mouse(MouseEventType::ScrollDown, 20, 6),
            prompt_area,
            &theme,
        );
        assert_eq!(down, SlashMenuMouseAction::Consumed);
        assert_eq!(menu.selected, 1);

        let up = menu.handle_mouse(&mouse(MouseEventType::ScrollUp, 20, 6), prompt_area, &theme);
        assert_eq!(up, SlashMenuMouseAction::Consumed);
        assert_eq!(menu.selected, 0);
    }

    #[test]
    fn click_on_an_option_executes_the_hovered_selection() {
        let mut menu = SlashMenu::new();
        menu.update("/");
        let prompt_area = Rect::new(10, 10, 40, 4);
        let theme = ThemeRegistry::new().default_theme().clone();

        let action = menu.handle_mouse(&mouse(MouseEventType::Up, 20, 7), prompt_area, &theme);

        assert_eq!(action, SlashMenuMouseAction::Execute);
        assert_eq!(menu.selected, 3);
    }

    #[test]
    fn an_argument_taking_command_keeps_the_menu_visible_with_a_tail() {
        // `/worktree add feat` used to hide the menu (any space did): the
        // argument-taking command must keep it up and filter on the NAME
        // part, so typing the tail never loses the entry.
        let mut menu = SlashMenu::new();
        // The /worktree entry is synthesized for AGENT panes (the morpheus
        // set does not carry it) - feed the agent source the same entry
        // the pane's `slash_source` produces.
        menu.set_agent_commands(vec![SlashCommand {
            name: "worktree".into(),
            desc: "Isolate this pane in a git worktree".into(),
        }]);
        let input = "/worktree add feat";
        let visible = SlashMenu::check_state(input);
        assert_eq!(visible, (true, "worktree".to_string()));
        menu.update(input);
        assert!(menu.visible, "the menu stays open for argument tails");
        assert!(
            menu.filtered_indices()
                .iter()
                .any(|&i| menu.commands[i].name == "worktree")
        );

        // The tail is read at pick time, not baked into the query.
        let tail = SlashMenu::command_arg_tail(input, "worktree");
        assert_eq!(tail, Some("add feat".to_string()));
    }

    #[test]
    fn a_non_argument_command_still_hides_the_menu_on_a_spaced_input() {
        // The legacy contract for every other command: a space in the
        // input means the user submitted a plain prompt, never a pick.
        assert_eq!(
            SlashMenu::check_state("/sty add feat"),
            (false, String::new())
        );
        assert_eq!(
            SlashMenu::check_state("/comp act x"),
            (false, String::new())
        );
        // The tail reader refuses argument-less commands too.
        assert_eq!(SlashMenu::command_arg_tail("/sty add feat", "sty"), None);
    }

    #[test]
    fn skill_mode_needs_the_colon_and_filters_only_skill_names() {
        let mut menu = SlashMenu::new();
        menu.set_skills(vec![
            SlashCommand {
                name: "skill:deploy".into(),
                desc: "Deploy the app".into(),
            },
            SlashCommand {
                name: "skill:code-review".into(),
                desc: "Review changes".into(),
            },
        ]);
        menu.update("/skill:");
        assert!(menu.visible);
        assert!(menu.skill_mode);
        assert_eq!(menu.filtered_indices().len(), 2);
        menu.update("/skill:dep");
        assert_eq!(menu.filtered_indices().len(), 1);
        assert_eq!(
            menu.get_selected_command().map(|command| command.name.as_str()),
            Some("skill:deploy")
        );
        // The prefix itself must not match every skill.
        menu.update("/skill:kill");
        assert!(menu.filtered_indices().is_empty());
        // Removing the colon leaves skill mode and returns to the normal
        // command menu, where `/skill` itself is listed as a command.
        menu.update("/skill");
        assert!(menu.visible);
        assert!(!menu.skill_mode);
        let names: Vec<&str> = menu
            .filtered_indices()
            .into_iter()
            .map(|i| menu.commands[i].name.as_str())
            .collect();
        assert!(
            names.contains(&"skill"),
            "`/skill` must be offered as a normal command: {names:?}"
        );
        menu.update("/");
        assert!(!menu.skill_mode);
        assert_eq!(menu.filtered_indices().len(), menu.commands.len());
    }

    #[test]
    fn an_argument_taking_command_with_no_tail_yet_keeps_the_menu_up_without_a_tail() {
        // `/worktree` followed by a space and NOTHING: no tail - the menu
        // stays up while typing (the tail has not started yet), but the
        // tail reader returns None (a pick would refuse with usage).
        assert_eq!(
            SlashMenu::check_state("/worktree "),
            (true, "worktree".to_string())
        );
        assert_eq!(SlashMenu::command_arg_tail("/worktree ", "worktree"), None);
    }
}
