//! The built-in slash commands. Each interface exposes the commands it implements.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Global,
    Agent,
    Pane,
    Primary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    Models,
    Agents,
    Router,
    Download,
    Providers,
    Settings,
    Skill,
    Issues,
    Tools,
    Themes,
    Background,
    Wallpaper,
    Bell,
    Voice,
    Spinner,
    ToolCall,
    Compact,
    Export,
    New,
    Sessions,
    Station,
    Rename,
    Undo,
    Worktree,
    Cwd,
    Confidence,
    Manager,
    Harness,
}

impl Command {
    pub const ALL: &[Self] = &[
        Self::Models,
        Self::Agents,
        Self::Router,
        Self::Download,
        Self::Providers,
        Self::Settings,
        Self::Skill,
        Self::Issues,
        Self::Tools,
        Self::Themes,
        Self::Background,
        Self::Wallpaper,
        Self::Bell,
        Self::Voice,
        Self::Spinner,
        Self::ToolCall,
        Self::Compact,
        Self::Export,
        Self::New,
        Self::Sessions,
        Self::Station,
        Self::Rename,
        Self::Undo,
        Self::Worktree,
        Self::Cwd,
        Self::Confidence,
        Self::Manager,
        Self::Harness,
    ];

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|command| command.metadata().0 == name)
    }

    pub fn supports_remote_session(self) -> bool {
        matches!(
            self,
            Self::New | Self::Sessions | Self::Settings | Self::Themes | Self::Export
        )
    }

    pub const fn metadata(self) -> (&'static str, &'static str, Scope) {
        use Scope::{Agent, Global};
        match self {
            Self::Models => ("models", "Manage models", Agent),
            Self::Agents => ("agents", "Split the chat into agent panes", Global),
            Self::Router => ("router", "Open the fallback router", Global),
            Self::Download => ("download", "Download local models", Global),
            Self::Providers => ("providers", "Add an API provider", Global),
            Self::Settings => ("settings", "Open settings", Global),
            Self::Skill => ("skill", "Use a skill (/skill:<name>)", Global),
            Self::Issues => ("issues", "Open the issues dashboard", Global),
            Self::Tools => ("tools", "Open internal tools", Agent),
            Self::Themes => ("themes", "Change theme", Global),
            Self::Background => ("background", "Toggle terminal background", Global),
            Self::Wallpaper => (
                "wallpaper",
                "Set the ASCII wallpaper (image.png [x,y], off)",
                Global,
            ),
            Self::Bell => ("bell", "Toggle completion bell", Global),
            Self::Voice => ("voice", "Toggle automatic voice generation", Global),
            Self::Spinner => ("spinner", "Set spinner animation", Global),
            Self::ToolCall => ("toolcall", "Set tool call mode", Agent),
            Self::Compact => ("compact", "Compact context now", Agent),
            Self::Export => ("export", "Export transcript to Markdown", Agent),
            Self::New => ("new", "Start a new session", Global),
            Self::Station => ("station", "Select the Station for a new session", Global),
            Self::Sessions => ("sessions", "Open the session history", Global),
            Self::Rename => ("rename", "Rename session", Global),
            Self::Undo => ("undo", "Undo last revert", Global),
            Self::Worktree => (
                "worktree",
                "Isolate this agent in a git worktree (add <branch>|<path> <branch>, list, exit)",
                Agent,
            ),
            Self::Cwd => (
                "cwd",
                "Move this agent pane to another working directory (panes only)",
                Agent,
            ),
            Self::Confidence => (
                "confidence",
                "Set confidence in an external agent for its current model",
                Global,
            ),
            Self::Manager => ("manager", "Toggle coordination for this pane", Scope::Pane),
            Self::Harness => ("harness", "Select the primary chat harness", Scope::Primary),
        }
    }
}
