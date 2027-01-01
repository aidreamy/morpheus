//! Session screen geometry: where the transcript, prompt, pending strip,
//! spinner and inline dialogs sit on the terminal.
//!
//! Pure: the caller resolves the layout predicates and the widgets' measured
//! heights to plain values. `render` and the mouse/keyboard helpers both read
//! the [`SessionGeometry`] computed here, so the drawn rows and the click rows
//! are one computation instead of two stacks kept in sync by hand.

use ratatui::layout::Rect;

use super::{
    App, AppMode, EMPTY_SESSION_PROMPT_MIN_WIDTH, EMPTY_SESSION_PROMPT_RATIO,
    MIN_PROMPT_RESERVE_ROWS, SessionArea,
};
use crate::component::prompt::{control_band_contains, control_band_height};
use crate::component::prompt_avatar;
use crate::left_panel::{LEFT_PANEL_WIDTH, MIN_WIDTH_FOR_LEFT_PANEL};

/// Measured heights of the session widgets. Width is the box width; the
/// prompt also takes the vertical budget the session leaves it.
pub(super) trait Sizes {
    fn prompt(&self, width: u16, budget: u16) -> u16;
    fn question(&self, width: u16) -> u16;
    fn permission(&self, width: u16) -> u16;
    fn queue_choice(&self, width: u16) -> u16;
    fn gateway(&self, width: u16) -> u16;
    /// Height of the pending-queue strip at `width`.
    fn pending(&self, width: u16) -> u16;
}

/// Everything the geometry asks of the app, already resolved to plain values.
#[derive(Debug, Clone, Copy)]
pub(super) struct SessionInputs {
    pub terminal: Rect,
    /// `AppMode::Session` is active.
    pub session_mode: bool,
    pub sidebar_open: bool,
    /// The right panel is shown right now (includes the session-mode gate).
    pub right_panel_shown: bool,
    /// Preferred right-panel width (the app's default-resolution).
    pub right_panel_width: u16,
    /// The `/agents` split owns the main area.
    pub split: bool,
    /// The current session has at least one message.
    pub has_messages: bool,
    pub question: bool,
    pub permission: bool,
    pub queue_choice: bool,
    pub gateway: bool,
    /// The gateway dialog's route is active (it only draws on its route).
    pub gateway_route: bool,
    /// Raw spinner predicates; `compute` picks the single active one.
    pub agent_spinner: bool,
    pub voice_spinner: bool,
    pub correction_spinner: bool,
    /// Last known pointer cell, for the prompt control band's hover lift.
    pub pointer: (u16, u16),
}

/// Which spinner occupies the row above the prompt: only one is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SpinnerKind {
    None,
    Agent,
    Voice,
    Correction,
}

/// The session screen's rects. One computation, read by every consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct SessionGeometry {
    pub in_session: bool,
    pub spinner_kind: SpinnerKind,
    /// The content area left after the open left panel and right panel.
    pub main: Rect,
    pub sidebar_w: u16,
    pub right_panel_w: u16,
    /// The prompt box; its height is 0 while an inline dialog hides it.
    pub prompt: Rect,
    /// Rows the prompt's control band occupies above the box.
    pub prompt_band_h: u16,
    /// The pointer sits on the prompt's control band (it lifted this frame).
    pub band_hovered: bool,
    /// The prompt, pending strip and spinner are hidden for an inline dialog.
    pub prompt_hidden: bool,
    /// The empty-session landing treatment (centered prompt, no avatar).
    pub landing: bool,
    pub avatar_space: u16,
    /// Top row of the pending-queue region, even when the strip is empty.
    pub pending_y: u16,
    pub pending: Option<Rect>,
    pub spinner: Rect,
    pub question: Rect,
    pub permission: Rect,
    pub queue_choice: Rect,
    pub gateway: Rect,
    /// The transcript viewport.
    pub session: Rect,
}

/// Width the open left panel takes at this terminal width.
pub(super) fn sidebar_width(terminal: Rect, sidebar_open: bool) -> u16 {
    if sidebar_open && terminal.width >= MIN_WIDTH_FOR_LEFT_PANEL {
        LEFT_PANEL_WIDTH
    } else {
        0
    }
}

/// The right panel's width when it is shown: clamped to leave the chat at
/// least 40 columns and to never collapse below 20.
pub(super) fn effective_right_panel_width(terminal: Rect, shown: bool, preferred: u16) -> u16 {
    if shown {
        preferred.min(terminal.width.saturating_sub(40)).max(20)
    } else {
        0
    }
}

/// The content area plus the panel widths that were subtracted.
pub(super) fn main_areas(
    terminal: Rect,
    sidebar_open: bool,
    right_panel_shown: bool,
    right_panel_width: u16,
) -> SessionArea {
    let sidebar_w = sidebar_width(terminal, sidebar_open);
    let right_panel_w = effective_right_panel_width(terminal, right_panel_shown, right_panel_width);
    SessionArea {
        main: Rect::new(
            terminal.x + sidebar_w,
            terminal.y,
            terminal
                .width
                .saturating_sub(sidebar_w.saturating_add(right_panel_w)),
            terminal.height,
        ),
        sidebar_w,
        right_panel_w,
    }
}

/// The complete session screen layout for `inputs` and widget `sizes`.
pub(super) fn compute(inputs: SessionInputs, sizes: &impl Sizes) -> SessionGeometry {
    let area = inputs.terminal;
    let areas = main_areas(
        area,
        inputs.sidebar_open,
        inputs.right_panel_shown,
        inputs.right_panel_width,
    );
    let main = areas.main;
    let footer_y = main.bottom().saturating_sub(1);
    let is_session = inputs.session_mode;
    let content_w = main.width.saturating_sub(4);

    // An inline dialog replaces the prompt and spinner (like OpenCode).
    let prompt_hidden = is_session
        && (inputs.question || inputs.permission || inputs.queue_choice || inputs.gateway);
    // The landing treatment: empty session, no dialog, no /agents split.
    let landing = is_session && !prompt_hidden && !inputs.split && !inputs.has_messages;

    let (prompt_x, prompt_w, avatar_space) = prompt_horizontal(main, landing, inputs.has_messages);
    let prompt_budget = footer_y
        .saturating_sub(area.y + 1)
        .saturating_sub(MIN_PROMPT_RESERVE_ROWS);
    let prompt_h = if is_session && !prompt_hidden {
        sizes.prompt(prompt_w, prompt_budget)
    } else {
        0
    };
    let prompt_y = prompt_vertical(area.y, footer_y, prompt_h, landing);
    let prompt = Rect::new(prompt_x, prompt_y, prompt_w, prompt_h);

    let band_hovered = is_session
        && !prompt_hidden
        && control_band_contains(prompt, inputs.pointer.0, inputs.pointer.1);
    let prompt_band_h = if is_session && !prompt_hidden {
        control_band_height(band_hovered)
    } else {
        0
    };

    let permission_h = if is_session && inputs.permission {
        sizes.permission(content_w)
    } else {
        0
    };
    let queue_choice_h = if is_session && inputs.queue_choice {
        sizes.queue_choice(content_w)
    } else {
        0
    };
    let gateway_h = if inputs.gateway_route && inputs.gateway {
        sizes.gateway(content_w)
    } else {
        0
    };
    let pending_h = if is_session && !prompt_hidden {
        sizes.pending(content_w)
    } else {
        0
    };

    // Everything that grows upward from the prompt anchors to the control
    // band's top, so no layer paints over the band.
    let prompt_top_y = prompt_y.saturating_sub(prompt_band_h);
    let spinner_kind = if inputs.agent_spinner {
        SpinnerKind::Agent
    } else if inputs.voice_spinner {
        SpinnerKind::Voice
    } else if inputs.correction_spinner {
        SpinnerKind::Correction
    } else {
        SpinnerKind::None
    };
    let spinner_h = u16::from(is_session && !prompt_hidden && spinner_kind != SpinnerKind::None);
    let pending_h = pending_h.min(prompt_top_y.saturating_sub(area.y + 1));
    let pending_y = prompt_top_y.saturating_sub(pending_h);
    let spinner_y = pending_y.saturating_sub(spinner_h);

    let max_dialog_h = pending_y.saturating_sub(area.y + 1);
    let permission_h = permission_h.min(max_dialog_h);
    let queue_choice_h = queue_choice_h.min(max_dialog_h);
    let gateway_h = gateway_h.min(max_dialog_h);

    // The question dialog hides the prompt, so it grows up from the footer.
    let question_h = if is_session && inputs.question {
        sizes
            .question(content_w)
            .min(footer_y.saturating_sub(area.y + 1))
    } else {
        0
    };
    let question = if is_session && inputs.question {
        Rect::new(
            main.x + 2,
            footer_y.saturating_sub(question_h),
            content_w,
            question_h,
        )
    } else {
        Rect::new(main.x + 2, pending_y, content_w, 0)
    };

    let permission_y = pending_y.saturating_sub(permission_h);
    let queue_choice_y = pending_y.saturating_sub(queue_choice_h);
    let gateway_y = pending_y.saturating_sub(gateway_h);
    let pending = (is_session && !prompt_hidden && pending_h > 0)
        .then(|| Rect::new(main.x + 2, pending_y, content_w, pending_h));

    // The transcript ends above whichever inline layer is visible, below the
    // pending strip and below the spinner, with one gap row.
    let session_bottom = question
        .y
        .min(permission_y)
        .min(queue_choice_y)
        .min(gateway_y)
        .min(pending_y)
        .min(spinner_y)
        .saturating_sub(1);
    let session = Rect::new(
        main.x,
        area.y + 1,
        main.width,
        session_bottom.saturating_sub(area.y + 1),
    );

    SessionGeometry {
        in_session: is_session,
        spinner_kind,
        main,
        sidebar_w: areas.sidebar_w,
        right_panel_w: areas.right_panel_w,
        prompt,
        prompt_band_h,
        band_hovered,
        prompt_hidden,
        landing,
        avatar_space,
        pending_y,
        pending,
        spinner: Rect::new(prompt_x, spinner_y, prompt_w, spinner_h),
        question,
        permission: Rect::new(main.x + 2, permission_y, content_w, permission_h),
        queue_choice: Rect::new(main.x + 2, queue_choice_y, content_w, queue_choice_h),
        gateway: Rect::new(main.x + 2, gateway_y, content_w, gateway_h),
        session,
    }
}

/// Horizontal placement of the prompt inside `main`: `(x, width, avatar)`.
/// The landing treatment centers a raised, narrower box; otherwise the prompt
/// spans the content width minus the avatar gutter when the avatar shows.
fn prompt_horizontal(main: Rect, landing: bool, has_messages: bool) -> (u16, u16, u16) {
    let full_width = main.width.saturating_sub(4);
    if landing {
        let width = EMPTY_SESSION_PROMPT_MIN_WIDTH
            .max((main.width as f64 * EMPTY_SESSION_PROMPT_RATIO) as u16)
            .min(full_width);
        return (main.x + (main.width - width) / 2, width, 0);
    }
    let avatar_space = if full_width >= 46 && main.height >= 10 && has_messages {
        prompt_avatar::WIDTH + 2
    } else {
        0
    };
    (
        main.x + 2 + avatar_space,
        full_width - avatar_space,
        avatar_space,
    )
}

/// Vertical placement of the prompt: the landing treatment centers an empty
/// session's prompt between header and footer; a populated one is bottom-
/// anchored above the footer.
fn prompt_vertical(top_y: u16, footer_y: u16, prompt_h: u16, landing: bool) -> u16 {
    let header_y = top_y + 1;
    let available = footer_y.saturating_sub(header_y);
    if landing && prompt_h > 0 && prompt_h <= available {
        header_y + (available - prompt_h) / 2
    } else {
        footer_y.saturating_sub(prompt_h)
    }
}

impl App {
    /// The session screen's layout inputs at `terminal`: every predicate the
    /// geometry needs, resolved from the app.
    pub(super) fn session_inputs(&self, terminal: Rect) -> SessionInputs {
        let session_mode = matches!(self.mode(), AppMode::Session);
        SessionInputs {
            terminal,
            session_mode,
            sidebar_open: self.sidebar.open,
            right_panel_shown: session_mode && self.right_panel_visible(terminal.width),
            right_panel_width: self.right_panel_width(),
            split: self.agents_split.is_some(),
            has_messages: self
                .state
                .current_session()
                .is_some_and(|session| !session.messages.is_empty()),
            question: self.question_dialog.visible,
            permission: self.permission_dialog.visible,
            queue_choice: self.queue_choice_dialog.visible,
            gateway: self.free_gateway_dialog.visible,
            gateway_route: self.gateway_dialog_route(),
            agent_spinner: self.agent_spinner_active(),
            voice_spinner: self.voice.is_active(),
            correction_spinner: self.prompt_correction_active,
            pointer: (self.last_mouse_x, self.last_mouse_y),
        }
    }

    /// The session screen geometry at the terminal size: the mouse and
    /// keyboard hit-testing surface.
    pub(super) fn session_geometry(&self) -> SessionGeometry {
        self.session_geometry_for(self.terminal_size())
    }

    /// The session screen geometry at an explicit terminal rect (render uses
    /// the frame's own rect).
    pub(super) fn session_geometry_for(&self, terminal: Rect) -> SessionGeometry {
        compute(self.session_inputs(terminal), &AppSizes(self))
    }
}

/// The widgets' measured heights, read through [`Sizes`].
struct AppSizes<'a>(&'a App);

impl Sizes for AppSizes<'_> {
    fn prompt(&self, width: u16, budget: u16) -> u16 {
        self.0.prompt_view.required_height(width, budget)
    }

    fn question(&self, width: u16) -> u16 {
        self.0.question_dialog.required_height(width)
    }

    fn permission(&self, width: u16) -> u16 {
        self.0.permission_dialog.required_height(width)
    }

    fn queue_choice(&self, width: u16) -> u16 {
        self.0.queue_choice_dialog.required_height(width)
    }

    fn gateway(&self, width: u16) -> u16 {
        self.0.free_gateway_dialog.required_height(width)
    }

    fn pending(&self, width: u16) -> u16 {
        self.0.state.current_pending_queues().map_or(0, |queues| {
            App::pending_queue_layout(queues, width).len() as u16
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fixed widget heights: prompt 3, pending strip 2, each dialog 4.
    struct FakeSizes;

    impl Sizes for FakeSizes {
        fn prompt(&self, _width: u16, _budget: u16) -> u16 {
            3
        }
        fn question(&self, _width: u16) -> u16 {
            4
        }
        fn permission(&self, _width: u16) -> u16 {
            4
        }
        fn queue_choice(&self, _width: u16) -> u16 {
            4
        }
        fn gateway(&self, _width: u16) -> u16 {
            4
        }
        fn pending(&self, _width: u16) -> u16 {
            2
        }
    }

    fn inputs() -> SessionInputs {
        SessionInputs {
            terminal: Rect::new(0, 0, 100, 30),
            session_mode: true,
            sidebar_open: false,
            right_panel_shown: false,
            right_panel_width: 0,
            split: false,
            has_messages: true,
            question: false,
            permission: false,
            queue_choice: false,
            gateway: false,
            gateway_route: false,
            agent_spinner: false,
            voice_spinner: false,
            correction_spinner: false,
            pointer: (0, 0),
        }
    }

    #[test]
    fn the_layers_stack_above_the_prompt_and_the_transcript_ends_above_them() {
        let mut input = inputs();
        input.agent_spinner = true;
        let g = compute(input, &FakeSizes);

        // Terminal is 30 rows: header row 0, footer row 29.
        assert_eq!(g.prompt.bottom(), 29);
        assert_eq!(g.prompt.height, 3);
        // The resting band sits between the pending strip and the prompt.
        assert_eq!(g.prompt_band_h, control_band_height(false));
        let strip = g.pending.expect("pending strip");
        assert_eq!(strip.height, 2);
        assert_eq!(strip.bottom(), g.prompt.y - g.prompt_band_h);
        // The spinner sits directly above the strip.
        assert_eq!(g.spinner.height, 1);
        assert_eq!(g.spinner.bottom(), strip.y);
        // The transcript stops one gap row above the spinner.
        assert_eq!(g.session.y, 1);
        assert_eq!(g.session.bottom() + 1, g.spinner.y);
    }

    #[test]
    fn hovering_the_control_band_lifts_it_and_pushes_the_strip_up() {
        let mut input = inputs();
        let resting = compute(input, &FakeSizes);
        let band_left = resting.prompt.x + crate::component::prompt::CONTROL_BAND_INSET;

        input.pointer = (band_left, resting.prompt.y - 1);
        let hovered = compute(input, &FakeSizes);

        assert!(hovered.band_hovered);
        assert_eq!(hovered.prompt_band_h, control_band_height(true));
        assert_eq!(hovered.prompt, resting.prompt, "the box itself never moves");
        assert_eq!(
            hovered.pending.expect("strip").y,
            resting.pending.expect("strip").y - (control_band_height(true) - resting.prompt_band_h),
        );
    }

    #[test]
    fn a_question_dialog_hides_the_prompt_and_ends_the_transcript_above_it() {
        let mut input = inputs();
        input.agent_spinner = true;
        input.question = true;
        let g = compute(input, &FakeSizes);

        assert!(g.prompt_hidden);
        assert_eq!(g.prompt.height, 0);
        assert!(g.pending.is_none());
        assert_eq!(g.spinner.height, 0);
        assert_eq!(g.question.height, 4);
        assert_eq!(g.question.bottom(), 29);
        assert_eq!(g.session.bottom() + 1, g.question.y);
    }

    #[test]
    fn the_landing_treatment_centers_an_empty_session_prompt() {
        let mut input = inputs();
        input.has_messages = false;
        let g = compute(input, &FakeSizes);

        assert!(g.landing);
        assert_eq!(g.avatar_space, 0);
        assert!(g.prompt.width < g.main.width);
        assert!(
            g.prompt.y > 1 + 3,
            "centered below the header, not bottom-anchored"
        );
    }

    #[test]
    fn one_right_panel_clamp_serves_every_consumer() {
        let terminal = Rect::new(0, 0, 60, 30);
        // 60 - 40 = 20 columns left for the chat.
        assert_eq!(effective_right_panel_width(terminal, true, 36), 20);
        assert_eq!(effective_right_panel_width(terminal, true, 12), 20);
        assert_eq!(effective_right_panel_width(terminal, false, 36), 0);
    }
}
