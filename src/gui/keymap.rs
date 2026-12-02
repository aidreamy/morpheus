use gpui::{Action, App, KeyBinding, actions};
use morpheus::{ModelEntry, commands::Command};

use crate::{left_panel, routes::session::PanelView};

actions!(
    desktop,
    [
        NewTab,
        CloseTab,
        NextTab,
        PreviousTab,
        ToggleSidebar,
        ToggleRightPanel,
        ToggleCommands,
        ToggleApplicationMenu,
        ShowSubagentList,
        TogglePaneZoom,
        StopAgentPane,
        RevealAttention,
        Cancel
    ]
);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct ShowSidebar(pub(crate) left_panel::Mode);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct ShowPanel(pub(crate) PanelView);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct StepPanel(pub(crate) bool);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct CycleSubagentQueue(pub(crate) bool);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct FocusAgentPane(pub(crate) usize);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct RunCommand(pub(crate) Command, pub(crate) String);

#[derive(Clone, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct ChooseModel(pub(crate) ModelEntry);

impl PartialEq for ChooseModel {
    fn eq(&self, other: &Self) -> bool {
        self.0.provider == other.0.provider && self.0.model == other.0.model
    }
}

pub(crate) fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("secondary-t", NewTab, Some("Desktop")),
        KeyBinding::new("secondary-w", CloseTab, Some("Desktop")),
        KeyBinding::new("ctrl-tab", NextTab, Some("Desktop")),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, Some("Desktop")),
        KeyBinding::new("ctrl-b", ToggleSidebar, Some("Desktop")),
        KeyBinding::new("ctrl-shift-a", RevealAttention, Some("Desktop")),
        KeyBinding::new(
            "ctrl-s",
            ShowSidebar(left_panel::Mode::History),
            Some("Desktop"),
        ),
        KeyBinding::new(
            "ctrl-f",
            ShowSidebar(left_panel::Mode::Explorer),
            Some("Desktop"),
        ),
        KeyBinding::new(
            "ctrl-u",
            ShowSidebar(left_panel::Mode::Dashboard),
            Some("Desktop"),
        ),
        KeyBinding::new("ctrl-p", ToggleRightPanel, Some("Desktop")),
        KeyBinding::new("f1", ShowPanel(PanelView::Subagents), Some("Desktop")),
        KeyBinding::new("f2", ShowPanel(PanelView::Bash), Some("Desktop")),
        KeyBinding::new("f3", ShowPanel(PanelView::Todo), Some("Desktop")),
        KeyBinding::new("f4", ShowPanel(PanelView::Overview), Some("Desktop")),
        KeyBinding::new("left", StepPanel(false), Some("PanelHistory")),
        KeyBinding::new("right", StepPanel(true), Some("PanelHistory")),
        KeyBinding::new("shift-b", CycleSubagentQueue(false), Some("PanelHistory")),
        KeyBinding::new("shift-n", CycleSubagentQueue(true), Some("PanelHistory")),
        KeyBinding::new("ctrl-alt-l", ShowSubagentList, Some("Session")),
        KeyBinding::new("ctrl-o", TogglePaneZoom, Some("AgentPane")),
        KeyBinding::new("ctrl-x", StopAgentPane, Some("AgentPane")),
        KeyBinding::new("ctrl-k", ToggleCommands, Some("Desktop")),
        KeyBinding::new("f10", ToggleApplicationMenu, Some("Desktop")),
        KeyBinding::new("f10", ToggleApplicationMenu, Some("ApplicationMenu")),
        KeyBinding::new("escape", Cancel, Some("Desktop")),
        KeyBinding::new("escape", Cancel, Some("ApplicationMenu")),
        KeyBinding::new("escape", Cancel, Some("CommandDialog")),
    ]);
    cx.bind_keys((0..=9).map(|index| {
        KeyBinding::new(
            &format!("alt-{index}"),
            FocusAgentPane(index),
            Some("Desktop"),
        )
    }));
}
