use gpui::{Action, App, EntityId, KeyBinding, actions};
use morpheus::{ModelEntry, commands::Command, coordinator::turn::ConfigTarget};

use crate::{left_panel, routes::session::PanelView};

actions!(
    desktop,
    [
        NextTab,
        PreviousTab,
        ToggleSidebar,
        ToggleRightPanel,
        ToggleCommands,
        ToggleShortcuts,
        ToggleApplicationMenu,
        ToggleThinking,
        ShowSubagentList,
        TogglePaneZoom,
        HideAgentPane,
        RestoreAgentPane,
        StopAgentPane,
        RevealAttention,
        Cancel,
        CycleReasoning,
        ToggleVoiceInput
    ]
);

#[cfg(feature = "speak")]
actions!(desktop, [SpeakLatest]);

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
pub(crate) struct RunCommand(pub(crate) Command, pub(crate) String, pub(crate) EntityId);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct OpenAgentConfig(pub(crate) ConfigTarget, pub(crate) EntityId);

#[derive(Clone, PartialEq, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct MessageHistory(pub(crate) gpui::EntityId, pub(crate) String);

/// A message action fired inside an external agent pane, where the row is a
/// position in the pane's own timeline instead of a session message id.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct PaneMessageHistory(pub(crate) gpui::EntityId, pub(crate) usize);

#[derive(Clone, Action)]
#[action(namespace = desktop, no_json)]
pub(crate) struct ChooseModel(pub(crate) ModelEntry, pub(crate) EntityId);

impl PartialEq for ChooseModel {
    fn eq(&self, other: &Self) -> bool {
        self.0.provider == other.0.provider && self.0.model == other.0.model && self.1 == other.1
    }
}

pub(crate) struct ShortcutGroup {
    pub(crate) title: &'static str,
    pub(crate) entries: &'static [(&'static str, &'static str)],
}

pub(crate) const SHORTCUTS: &[ShortcutGroup] = &[
    ShortcutGroup {
        title: "General",
        entries: &[
            ("Ctrl+K", "Toggle keyboard shortcuts"),
            ("Ctrl+Shift+P", "Toggle slash commands"),
            ("F10", "Toggle the application menu"),
            ("Ctrl+Tab", "Go to the next tab"),
            ("Ctrl+Shift+Tab", "Go to the previous tab"),
        ],
    },
    ShortcutGroup {
        title: "Chat and agents",
        entries: &[
            ("Esc / Ctrl+X", "Interrupt the focused agent"),
            ("Alt+0", "Focus the main agent"),
            ("Alt+1–9", "Focus an agent by its roster number"),
            ("Ctrl+O", "Expand or restore the agent in the sidebar"),
            ("Ctrl+D", "Hide the focused agent pane"),
            ("Ctrl+Z outside the prompt", "Restore the last hidden agent pane"),
            ("Ctrl+Shift+A", "Jump to a pending question or approval"),
            ("Ctrl+T", "Expand or collapse reasoning blocks"),
            ("Ctrl+R", "Cycle the model's reasoning effort"),
            #[cfg(feature = "listen")]
            ("Alt+V", "Toggle live voice input"),
            ("Tab", "Cycle the composer mode"),
            ("Enter", "Send or queue the prompt"),
            #[cfg(feature = "speak")]
            ("Ctrl+Shift+Y", "Speak the latest answer"),
            ("Shift+Enter / Ctrl+J", "Insert a new line"),
            ("Ctrl+Z", "Undo the prompt edit"),
            ("Ctrl+Y / Ctrl+Shift+Z", "Redo the prompt edit"),
            ("↑ / ↓ at the edge, Ctrl+↑/↓", "Browse sent messages"),
            (
                "Click the conversation, then ↑ / ↓, PageUp / PageDown, Home / End",
                "Scroll the conversation",
            ),
            ("Ctrl+W", "Delete the word before the caret"),
            ("Ctrl+Backspace", "Delete the word before the caret"),
            ("Ctrl+← / Ctrl+→", "Move the caret by word"),
            ("Ctrl+C", "Copy the selection or clear the prompt"),
            (
                "Ctrl+V",
                "Paste text, or attach a copied image or image path",
            ),
        ],
    },
    ShortcutGroup {
        title: "Left panel",
        entries: &[
            ("Ctrl+B", "Toggle the left panel"),
            ("Ctrl+U", "Open the usage dashboard"),
            ("Ctrl+S", "Open session history"),
            ("Ctrl+F", "Open the file explorer"),
        ],
    },
    ShortcutGroup {
        title: "Issues",
        entries: &[("Ctrl+H", "Show help for the focused metric card")],
    },
    ShortcutGroup {
        title: "Right panel",
        entries: &[
            ("Ctrl+P", "Toggle the right panel"),
            ("F1", "Show subagents"),
            ("F2", "Show Bash"),
            ("F3", "Show TODOs"),
            ("F4", "Return to the overview"),
            ("← / →", "Step history in the focused section"),
            ("Shift+B / Shift+N", "Cycle the subagent queue"),
            ("Ctrl+Alt+L", "Return to the focused subagent list"),
        ],
    },
];

pub(crate) fn bind(cx: &mut App) {
    #[cfg(feature = "speak")]
    cx.bind_keys([KeyBinding::new(
        "ctrl-shift-y",
        SpeakLatest,
        Some("Session"),
    )]);
    cx.bind_keys([KeyBinding::new("alt-v", ToggleVoiceInput, Some("Session"))]);
    cx.bind_keys([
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
        KeyBinding::new("ctrl-d", HideAgentPane, Some("Session")),
        KeyBinding::new("ctrl-z", RestoreAgentPane, Some("Session")),
        KeyBinding::new("ctrl-t", ToggleThinking, Some("Session")),
        KeyBinding::new("ctrl-r", CycleReasoning, Some("Session")),
        KeyBinding::new("ctrl-x", StopAgentPane, Some("Session")),
        KeyBinding::new("ctrl-k", ToggleShortcuts, Some("Desktop")),
        KeyBinding::new("ctrl-k", ToggleShortcuts, Some("ShortcutsDialog")),
        KeyBinding::new("ctrl-shift-p", ToggleCommands, Some("Desktop")),
        KeyBinding::new("f10", ToggleApplicationMenu, Some("Desktop")),
        KeyBinding::new("f10", ToggleApplicationMenu, Some("ApplicationMenu")),
        KeyBinding::new("escape", Cancel, Some("Desktop")),
        KeyBinding::new("escape", Cancel, Some("ApplicationMenu")),
        KeyBinding::new("escape", Cancel, Some("CommandDialog")),
    ]);
    cx.bind_keys(
        [
            "alt-0", "alt-1", "alt-2", "alt-3", "alt-4", "alt-5", "alt-6", "alt-7", "alt-8",
            "alt-9",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, key)| KeyBinding::new(key, FocusAgentPane(index), Some("Desktop"))),
    );
}
