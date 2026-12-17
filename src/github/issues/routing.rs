use serde::{Deserialize, Serialize};

use crate::{
    harness::Mode,
    session::{
        execution::{AgentTransport, PrimaryHarness},
        external::harness_catalog,
    },
};

pub const MAIN_AGENT_QUEUE_HINT: &str = "If busy, the main agent receives the report as a new turn when it reaches the front of the queue.";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routing {
    pub destination: Destination,
    /// Empty uses the destination's harness, or Morpheus for newly created work.
    pub harness: Option<PrimaryHarness>,
    pub mode: NewWorkMode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    #[default]
    CurrentSession,
    BackgroundSession,
    AvailablePane,
    NewPane,
}

impl Destination {
    pub fn label(self) -> &'static str {
        match self {
            Self::CurrentSession => "Main agent in this chat",
            Self::BackgroundSession => "New background session",
            Self::AvailablePane => "Idle agent pane in this chat",
            Self::NewPane => "New agent pane in this chat",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::CurrentSession => {
                "Use this chat's main agent. If busy, queue the report as a new turn."
            }
            Self::BackgroundSession => "Start a separate session and keep the current chat open.",
            Self::AvailablePane => "Use an idle pane's current mode. Optionally filter by harness.",
            Self::NewPane => "Open a fresh pane for each report.",
        }
    }

    pub fn creates_work(self) -> bool {
        matches!(self, Self::BackgroundSession | Self::NewPane)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NewWorkMode {
    Ask,
    #[default]
    Build,
    Yolo,
}

impl NewWorkMode {
    fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask",
            Self::Build => "Build",
            Self::Yolo => "Yolo",
        }
    }
}

impl Routing {
    pub fn new_harness(&self) -> PrimaryHarness {
        self.harness.clone().unwrap_or_default()
    }

    fn can_start_in_ask(&self) -> bool {
        self.destination != Destination::BackgroundSession
            || self.new_harness() == PrimaryHarness::Morpheus
    }

    pub fn new_mode(&self) -> Result<Mode, &'static str> {
        match self.mode {
            NewWorkMode::Ask if !self.can_start_in_ask() => Err(
                "External primary sessions use Build or Yolo. Change Issues mode or choose Morpheus in Settings → Integrations.",
            ),
            NewWorkMode::Ask => Ok(Mode::Ask),
            NewWorkMode::Build => Ok(Mode::Build),
            NewWorkMode::Yolo => Ok(Mode::Yolo),
        }
    }

    pub fn summary(&self) -> String {
        let mut label = self.destination.label().to_owned();
        if self.destination.creates_work() {
            label.push_str(&format!(
                " · {} · {}",
                harness_label(&self.new_harness()),
                self.mode.label()
            ));
        } else if let (Destination::AvailablePane, Some(harness)) =
            (self.destination, &self.harness)
        {
            label.push_str(&format!(" · {}", harness_label(harness)));
        }
        label
    }

    pub fn matches_pane(&self, harness: &PrimaryHarness) -> bool {
        self.harness
            .as_ref()
            .is_none_or(|selected| selected == harness)
    }
}

pub fn pane_harness(agent: &str) -> PrimaryHarness {
    if agent.eq_ignore_ascii_case("morpheus") {
        return PrimaryHarness::Morpheus;
    }
    let transport = if morpheus_agents::opencode::is_native(agent) {
        AgentTransport::Native
    } else {
        AgentTransport::Acp
    };
    PrimaryHarness::External {
        agent: agent.to_owned(),
        transport,
    }
}

pub fn pane_agent(harness: &PrimaryHarness) -> Result<&str, &'static str> {
    match harness {
        PrimaryHarness::Morpheus => Ok("morpheus"),
        PrimaryHarness::External { agent, .. } if &pane_harness(agent) == harness => Ok(agent),
        PrimaryHarness::External { .. } => Err(
            "This transport differs from the agent pane’s configured transport. Choose the available transport in Settings → Integrations.",
        ),
    }
}

pub fn harness_label(harness: &PrimaryHarness) -> String {
    match harness {
        PrimaryHarness::Morpheus => "Morpheus".into(),
        PrimaryHarness::External { agent, transport } => {
            let name = morpheus_agents::palette::display_name(agent);
            let transport = match transport {
                AgentTransport::Acp => "ACP",
                AgentTransport::Native => "Native",
            };
            format!("{name} · {transport}")
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    Destination,
    Harness,
    Mode,
}

#[derive(Clone, PartialEq, Eq)]
pub enum Choice {
    Destination(Destination),
    Harness(Option<PrimaryHarness>),
    Mode(NewWorkMode),
}

impl Setting {
    pub fn visible(self, routing: &Routing) -> bool {
        match self {
            Self::Destination => true,
            Self::Harness => routing.destination != Destination::CurrentSession,
            Self::Mode => routing.destination.creates_work(),
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Destination => "Issues destination",
            Self::Harness => "Issues harness",
            Self::Mode => "Issues mode",
        }
    }

    pub fn current(self, routing: &Routing) -> Choice {
        match self {
            Self::Destination => Choice::Destination(routing.destination),
            Self::Harness => Choice::Harness(routing.harness.clone()),
            Self::Mode => Choice::Mode(routing.mode),
        }
    }

    pub fn choices(self, routing: &Routing) -> Vec<Choice> {
        match self {
            Self::Destination => [
                Destination::CurrentSession,
                Destination::BackgroundSession,
                Destination::AvailablePane,
                Destination::NewPane,
            ]
            .into_iter()
            .map(Choice::Destination)
            .collect(),
            Self::Harness => std::iter::once(Choice::Harness(None))
                .chain(harness_catalog().into_iter().filter_map(|(harness, _)| {
                    (pane_agent(&harness).is_ok()
                        || routing.destination == Destination::BackgroundSession)
                        .then_some(Choice::Harness(Some(harness)))
                }))
                .collect(),
            Self::Mode => [NewWorkMode::Ask, NewWorkMode::Build, NewWorkMode::Yolo]
                .into_iter()
                .filter(|mode| *mode != NewWorkMode::Ask || routing.can_start_in_ask())
                .map(Choice::Mode)
                .collect(),
        }
    }
}

impl Choice {
    pub fn label(&self) -> String {
        match self {
            Self::Destination(destination) => destination.label().into(),
            Self::Harness(Some(harness)) => harness_label(harness),
            Self::Harness(None) => "Destination default".into(),
            Self::Mode(mode) => mode.label().into(),
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Self::Destination(destination) => destination.description(),
            Self::Harness(None) => {
                "Any harness for an idle pane. Morpheus for new sessions and panes."
            }
            Self::Mode(NewWorkMode::Ask) => "Investigate and report findings.",
            Self::Mode(NewWorkMode::Build) => "Allow edits and use the usual tool approvals.",
            Self::Mode(NewWorkMode::Yolo) => "Use Yolo permissions for the new agent.",
            Self::Harness(Some(_)) => "",
        }
    }

    pub fn apply(self, routing: &mut Routing) {
        match self {
            Self::Destination(destination) => routing.destination = destination,
            Self::Harness(harness) => routing.harness = harness,
            Self::Mode(mode) => routing.mode = mode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_labels_identify_the_agent_and_chat() {
        let choices = Setting::Destination.choices(&Routing::default());
        assert_eq!(
            choices.iter().map(Choice::label).collect::<Vec<_>>(),
            [
                "Main agent in this chat",
                "New background session",
                "Idle agent pane in this chat",
                "New agent pane in this chat",
            ]
        );
    }

    #[test]
    fn issue_routing_loads_older_settings_and_preserves_new_work_mode() {
        let old: crate::setup::GitHubSettings =
            serde_json::from_str(r#"{"repository":"owner/repo","approval_mode":"always_ask"}"#)
                .unwrap();
        assert_eq!(old.delegation.destination, Destination::CurrentSession);

        let mut routing = old.delegation;
        Choice::Destination(Destination::BackgroundSession).apply(&mut routing);
        Choice::Mode(NewWorkMode::Yolo).apply(&mut routing);
        Choice::Harness(Some(PrimaryHarness::External {
            agent: "codex".into(),
            transport: AgentTransport::Acp,
        }))
        .apply(&mut routing);

        assert_eq!(routing.new_mode(), Ok(Mode::Yolo));
        assert_eq!(
            routing,
            serde_json::from_str::<Routing>(&serde_json::to_string(&routing).unwrap()).unwrap()
        );
        assert!(Setting::Harness.visible(&routing));
        assert!(Setting::Mode.visible(&routing));
        Choice::Destination(Destination::AvailablePane).apply(&mut routing);
        assert!(Setting::Harness.visible(&routing));
        assert!(!Setting::Mode.visible(&routing));
        assert!(routing.matches_pane(&routing.new_harness()));
        assert!(!routing.matches_pane(&PrimaryHarness::Morpheus));
    }
}
