use gpui::{App, FocusHandle, Pixels, ScrollHandle, px};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum View {
    #[default]
    Overview,
    Subagents,
    Bash,
    Todo,
}

impl View {
    pub(super) const ALL: [Self; 4] = [Self::Overview, Self::Subagents, Self::Bash, Self::Todo];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Subagents => "Subagents",
            Self::Bash => "Bash",
            Self::Todo => "TODO",
        }
    }

    pub(super) fn shortcut(self) -> &'static str {
        match self {
            Self::Overview => "F4",
            Self::Subagents => "F1",
            Self::Bash => "F2",
            Self::Todo => "F3",
        }
    }
}

pub(in crate::routes::session) struct RightPanelState {
    pub(in crate::routes::session) visibility: Option<bool>,
    pub(in crate::routes::session) width: Pixels,
    pub(in crate::routes::session) view: View,
    pub(in crate::routes::session) focus: FocusHandle,
    pub(in crate::routes::session) bash_focus: FocusHandle,
    pub(in crate::routes::session) subagent_focus: FocusHandle,
    pub(in crate::routes::session) agent_focus: FocusHandle,
    pub(super) scroll: [ScrollHandle; 4],
    pub(in crate::routes::session) bash_history: bool,
    pub(super) bash_selection: Option<String>,
    pub(in crate::routes::session) subagent_selection: Option<usize>,
}

impl RightPanelState {
    pub(in crate::routes::session) fn new(cx: &App) -> Self {
        Self {
            visibility: None,
            width: px(320.),
            view: View::Overview,
            focus: cx.focus_handle(),
            bash_focus: cx.focus_handle(),
            subagent_focus: cx.focus_handle(),
            agent_focus: cx.focus_handle(),
            scroll: std::array::from_fn(|_| ScrollHandle::new()),
            bash_history: false,
            bash_selection: None,
            subagent_selection: None,
        }
    }
}
