//! The left panel: the docked column that coexists with the active route
//! (home or session) and subtracts its width from the main area.
//!
//! Contents - the sessions history list, the usage dashboard and the file
//! explorer - share the panel's width gate and mode enum, which live here:
//! the panel owns its identity; the App only consumes it.

pub mod dashboard;
pub use morpheus::project::explorer_status;
pub mod explorer_menu;
pub mod file_explorer;
pub mod layout;
pub mod sessions;

use ratatui::{buffer::Buffer, layout::Rect, style::Style};

use crate::routes::session::agents_split::draw_agent_name;
use crate::theme::{Theme, rgba_color};
use crate::util::draw::draw_text_line;

fn header_content_y(area: Rect, has_logo: bool) -> u16 {
    header_separator_y(area, has_logo).saturating_add(1)
}

fn header_separator_y(area: Rect, has_logo: bool) -> u16 {
    area.y.saturating_add(if has_logo { 2 } else { 1 })
}

fn draw_header(buf: &mut Buffer, area: Rect, title: &str, logo: Option<&str>, theme: &Theme) {
    if area.is_empty() {
        return;
    }

    let x = area.x.saturating_add(2);
    let width = area.right().saturating_sub(x);
    draw_text_line(
        buf,
        title,
        x,
        area.y,
        width,
        Style::default().fg(rgba_color(theme.text_muted)),
    );

    let logo_y = area.y.saturating_add(1);
    if let Some(logo) = logo
        && logo_y < area.bottom()
    {
        draw_agent_name(buf, logo, x, logo_y, width, theme, true);
    }

    let separator_y = header_separator_y(area, logo.is_some());
    if separator_y < area.bottom()
        && area.width > 1
        && let Some(cell) = buf.cell_mut((area.x + 1, separator_y))
    {
        cell.set_char('─');
        cell.set_style(Style::default().fg(rgba_color(theme.border)));
    }
}

/// Width of the left panel column. The usage dashboard and the file explorer
/// share the sessions list's width, so geometry is consistent regardless of
/// view. Shared by render and mouse dispatch for exact click hit-testing.
pub const LEFT_PANEL_WIDTH: u16 = 22;

/// Minimum terminal width to show the left panel. Below this width, the panel
/// is auto-hidden to prevent layout conflicts with home/session content.
pub const MIN_WIDTH_FOR_LEFT_PANEL: u16 = 80;

/// What the left panel currently shows. Ctrl+U jumps straight to the usage
/// dashboard; Ctrl+B jumps straight back to the session history - the two
/// keys are NOT a toggle, so a user only ever needs to know the one that
/// shows what they want.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// The session history list (Ctrl+B).
    #[default]
    History,
    /// The usage dashboard (Ctrl+U).
    Dashboard,
    /// The file explorer tree (Ctrl+F).
    Explorer,
}
