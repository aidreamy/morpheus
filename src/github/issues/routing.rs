use serde::{Deserialize, Serialize};

use crate::{
    harness::Mode,
    session::{
        execution::{AgentTransport, PrimaryHarness},
        external::harness_catalog,
    },
};

pub const AUTO_HARNESS_LABEL: &str = "Auto (Router → Fallback Issues)";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routing {
    pub destination: Destination,
    /// Empty selects Morpheus. The direct external background destination requires an external harness.
    pub harness: Option<PrimaryHarness>,
    /// Use the first available harness from `fallback_harness` instead of `harness`.
    pub harness_auto: bool,
    /// Ordered harness chain configured in Router → Fallback Issues.
    pub fallback_harness: Vec<PrimaryHarness>,
    pub mode: NewWorkMode,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    #[default]
    BackgroundSession,
    #[serde(alias = "current_session")]
    VisibleSession,
    #[serde(alias = "available_pane")]
    NewPane,
    BackgroundAgent,
}

impl Destination {
    pub fn label(self) -> &'static str {
        match self {
            Self::BackgroundSession => "New background session",
            Self::VisibleSession => "New visible session",
            Self::NewPane => "New agent pane in this chat",
            Self::BackgroundAgent => "External agent in background",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::BackgroundSession => {
                "Start a separate session in the background and write its output to a log file."
            }
            Self::VisibleSession => {
                "Open a new session and switch to it in this window. Available in the desktop app."
            }
            Self::NewPane => "Open a fresh agent pane for each report with the selected harness.",
            Self::BackgroundAgent => {
                "Run an external ACP agent or native server directly in the background and write its output to a log file."
            }
        }
    }

    pub fn requires_external_harness(self) -> bool {
        self == Self::BackgroundAgent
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
    pub(crate) fn merge_changes(&self, baseline: &Self, disk: &mut Self) {
        if self.destination != baseline.destination {
            disk.destination = self.destination;
        }
        if (self.harness_auto, &self.harness) != (baseline.harness_auto, &baseline.harness) {
            disk.harness_auto = self.harness_auto;
            disk.harness.clone_from(&self.harness);
        }
        if self.fallback_harness != baseline.fallback_harness {
            disk.fallback_harness.clone_from(&self.fallback_harness);
        }
        if self.mode != baseline.mode {
            disk.mode = self.mode;
        }
    }

    fn configured_harness(&self) -> PrimaryHarness {
        self.harness.clone().unwrap_or_default()
    }

    fn resolved_harness(&self) -> Result<PrimaryHarness, &'static str> {
        let harness = if self.harness_auto {
            self.fallback_harness
                .iter()
                .find(|harness| {
                    (!self.destination.requires_external_harness()
                        || **harness != PrimaryHarness::Morpheus)
                        && (self.destination != Destination::NewPane || pane_agent(harness).is_ok())
                        && harness_installed(harness)
                })
                .cloned()
                .ok_or("Choose a compatible harness in Router → Fallback Issues, or pick a specific harness in Settings → Integrations.")?
        } else {
            self.configured_harness()
        };
        if self.destination.requires_external_harness() && harness == PrimaryHarness::Morpheus {
            return Err(
                "External agent in background requires an external harness. For Morpheus, choose New background session or New agent pane.",
            );
        }
        if self.destination == Destination::NewPane {
            pane_agent(&harness)?;
        }
        Ok(harness)
    }

    fn supports_ask(&self, harness: &PrimaryHarness) -> bool {
        match self.destination {
            Destination::NewPane => true,
            Destination::BackgroundAgent => false,
            Destination::BackgroundSession | Destination::VisibleSession => {
                *harness == PrimaryHarness::Morpheus
            }
        }
    }

    pub fn resolve_turn(&self) -> Result<(PrimaryHarness, Mode), &'static str> {
        let harness = self.resolved_harness()?;
        let mode = match self.mode {
            NewWorkMode::Ask if !self.supports_ask(&harness) => {
                return Err(if self.destination.requires_external_harness() {
                    "External agent in background supports Build or Yolo. Choose New agent pane to use Ask."
                } else {
                    "External primary sessions use Build or Yolo. Change Issues mode or choose Morpheus in Settings → Integrations."
                });
            }
            NewWorkMode::Ask => Mode::Ask,
            NewWorkMode::Build => Mode::Build,
            NewWorkMode::Yolo => Mode::Yolo,
        };
        Ok((harness, mode))
    }

    pub fn harness_value(&self) -> String {
        if self.harness_auto {
            return AUTO_HARNESS_LABEL.into();
        }
        let harness = self.configured_harness();
        if self.destination.requires_external_harness() && harness == PrimaryHarness::Morpheus {
            return "Morpheus (choose an external harness)".into();
        }
        harness_label(&harness)
    }

    pub fn summary(&self) -> String {
        self.describe(&self.harness_value())
    }

    pub fn resolved_summary(&self, harness: &PrimaryHarness) -> String {
        self.describe(&harness_label(harness))
    }

    fn describe(&self, harness: &str) -> String {
        format!(
            "{} · {harness} · {}",
            self.destination.label(),
            self.mode.label()
        )
    }
}

pub fn harness_installed(harness: &PrimaryHarness) -> bool {
    match harness {
        PrimaryHarness::Morpheus => true,
        PrimaryHarness::External { agent, transport } => {
            morpheus_agents::acp::installed_agents_snapshot().contains(&agent.as_str())
                && match transport {
                    AgentTransport::Acp => true,
                    AgentTransport::Native => morpheus_agents::opencode::is_native(agent),
                }
        }
    }
}

/// Router candidates for the Issues fallback chain, with installed state.
pub fn issue_fallback_candidates() -> Vec<(PrimaryHarness, bool)> {
    let installed = morpheus_agents::acp::installed_agents_snapshot();
    let mut present = Vec::new();
    let mut missing = Vec::new();
    for agent in morpheus_agents::acp::all_agent_names() {
        let harness = pane_harness(agent);
        let detected = installed.contains(&agent);
        (if detected { &mut present } else { &mut missing }).push((harness, detected));
    }
    let mut candidates = vec![(PrimaryHarness::Morpheus, true)];
    candidates.extend(present);
    candidates.extend(missing);
    candidates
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    Destination(Destination),
    AutoHarness,
    Harness(Option<PrimaryHarness>),
    Mode(NewWorkMode),
}

impl Setting {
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
            Self::Harness if routing.harness_auto => Choice::AutoHarness,
            Self::Harness => Choice::Harness(
                routing
                    .harness
                    .clone()
                    .filter(|harness| *harness != PrimaryHarness::Morpheus),
            ),
            Self::Mode => Choice::Mode(routing.mode),
        }
    }

    pub fn choices(self, routing: &Routing) -> Vec<Choice> {
        match self {
            Self::Destination => [
                Destination::BackgroundSession,
                Destination::VisibleSession,
                Destination::NewPane,
                Destination::BackgroundAgent,
            ]
            .into_iter()
            .map(Choice::Destination)
            .collect(),
            Self::Harness => std::iter::once(Choice::AutoHarness)
                .chain(
                    harness_catalog()
                        .into_iter()
                        .filter(|(harness, _)| {
                            routing.destination != Destination::NewPane
                                || pane_agent(harness).is_ok()
                        })
                        .map(|(harness, _)| {
                            Choice::Harness(
                                (harness != PrimaryHarness::Morpheus).then_some(harness),
                            )
                        }),
                )
                .collect(),
            Self::Mode => {
                let ask_available = routing
                    .resolved_harness()
                    .is_ok_and(|harness| routing.supports_ask(&harness));
                [NewWorkMode::Ask, NewWorkMode::Build, NewWorkMode::Yolo]
                    .into_iter()
                    .filter(|mode| *mode != NewWorkMode::Ask || ask_available)
                    .map(Choice::Mode)
                    .collect()
            }
        }
    }
}

impl Choice {
    pub fn label(&self) -> String {
        match self {
            Self::Destination(destination) => destination.label().into(),
            Self::AutoHarness => AUTO_HARNESS_LABEL.into(),
            Self::Harness(Some(harness)) => harness_label(harness),
            Self::Harness(None) => "Morpheus (default)".into(),
            Self::Mode(mode) => mode.label().into(),
        }
    }

    pub fn description(&self) -> &'static str {
        match self {
            Self::Destination(destination) => destination.description(),
            Self::AutoHarness => "Use the first available harness from Router → Fallback Issues.",
            Self::Harness(None) => {
                "Use the built-in harness for a new session or agent pane. External agent in background requires an external harness."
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
            Self::AutoHarness => routing.harness_auto = true,
            Self::Harness(harness) => {
                routing.harness_auto = false;
                routing.harness = harness.filter(|harness| *harness != PrimaryHarness::Morpheus);
            }
            Self::Mode(mode) => routing.mode = mode,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destination_labels_identify_new_work_only() {
        let choices = Setting::Destination.choices(&Routing::default());
        assert_eq!(
            choices.iter().map(Choice::label).collect::<Vec<_>>(),
            [
                "New background session",
                "New visible session",
                "New agent pane in this chat",
                "External agent in background",
            ]
        );
    }

    #[test]
    fn visible_session_uses_new_work_mode_and_harness() {
        let mut routing = Routing::default();
        Choice::Destination(Destination::VisibleSession).apply(&mut routing);
        Choice::Mode(NewWorkMode::Yolo).apply(&mut routing);
        assert_eq!(routing.resolve_turn().map(|(_, mode)| mode), Ok(Mode::Yolo));
        assert!(routing.summary().contains("New visible session"));
        assert!(routing.summary().contains("Yolo"));
    }

    #[test]
    fn morpheus_is_the_default_harness_and_is_listed_for_every_destination() {
        let default = Choice::Harness(None);
        for destination in Setting::Destination.choices(&Routing::default()) {
            let mut routing = Routing::default();
            destination.apply(&mut routing);
            assert_eq!(Setting::Harness.current(&routing), default);
            let choices = Setting::Harness.choices(&routing);
            assert_eq!(choices[0], Choice::AutoHarness);
            assert_eq!(choices[1], default);

            // Older setups can represent the same built-in harness explicitly.
            routing.harness = Some(PrimaryHarness::Morpheus);
            assert_eq!(Setting::Harness.current(&routing), default);
            routing.harness_auto = true;
            default.clone().apply(&mut routing);
            assert_eq!(routing.harness, None);
            assert!(!routing.harness_auto);
        }
    }

    #[test]
    fn new_pane_supports_the_default_and_external_harnesses() {
        let mut routing = Routing {
            destination: Destination::NewPane,
            ..Routing::default()
        };
        assert_eq!(
            routing.resolve_turn(),
            Ok((PrimaryHarness::Morpheus, Mode::Build))
        );

        let codex = PrimaryHarness::External {
            agent: "codex".into(),
            transport: AgentTransport::Acp,
        };
        Choice::Harness(Some(codex.clone())).apply(&mut routing);
        assert_eq!(routing.resolve_turn(), Ok((codex, Mode::Build)));
    }

    #[test]
    fn background_agent_requires_an_external_agent() {
        let mut routing = Routing::default();
        Choice::Destination(Destination::BackgroundAgent).apply(&mut routing);
        assert!(routing.resolved_harness().is_err());
        assert_eq!(
            routing.harness_value(),
            "Morpheus (choose an external harness)"
        );

        let codex = PrimaryHarness::External {
            agent: "codex".into(),
            transport: AgentTransport::Acp,
        };
        Choice::Harness(Some(codex.clone())).apply(&mut routing);
        assert_eq!(routing.resolve_turn(), Ok((codex, Mode::Build)));
        assert!(
            !Setting::Mode
                .choices(&routing)
                .contains(&Choice::Mode(NewWorkMode::Ask))
        );
        routing.mode = NewWorkMode::Ask;
        assert!(routing.resolve_turn().is_err());
    }

    #[test]
    fn harness_auto_uses_the_router_fallback_chain() {
        let mut routing = Routing {
            fallback_harness: vec![
                PrimaryHarness::Morpheus,
                PrimaryHarness::External {
                    agent: "not-installed-test-agent".into(),
                    transport: AgentTransport::Acp,
                },
            ],
            ..Routing::default()
        };
        Choice::Destination(Destination::BackgroundSession).apply(&mut routing);
        Choice::AutoHarness.apply(&mut routing);
        assert_eq!(routing.harness_value(), AUTO_HARNESS_LABEL);
        let (harness, _) = routing.resolve_turn().unwrap();
        assert_eq!(harness, PrimaryHarness::Morpheus);
        assert!(routing.resolved_summary(&harness).contains("Morpheus"));

        Choice::Destination(Destination::NewPane).apply(&mut routing);
        assert_eq!(routing.resolved_harness(), Ok(PrimaryHarness::Morpheus));
        Choice::Destination(Destination::BackgroundAgent).apply(&mut routing);
        assert!(routing.resolved_harness().is_err());
        assert!(
            Setting::Harness
                .choices(&routing)
                .contains(&Choice::AutoHarness)
        );
        assert_eq!(Setting::Harness.current(&routing), Choice::AutoHarness);

        Choice::Harness(None).apply(&mut routing);
        assert!(!routing.harness_auto);
    }

    #[test]
    fn issue_routing_loads_older_destinations_and_preserves_new_work_mode() {
        let old: crate::setup::GitHubSettings = serde_json::from_str(
            r#"{"repository":"owner/repo","approval_mode":"always_ask","delegation":{"destination":"current_session"}}"#,
        )
        .unwrap();
        assert_eq!(old.delegation.destination, Destination::VisibleSession);

        let old: crate::setup::GitHubSettings = serde_json::from_str(
            r#"{"repository":"owner/repo","approval_mode":"always_ask","delegation":{"destination":"available_pane"}}"#,
        )
        .unwrap();
        assert_eq!(old.delegation.destination, Destination::NewPane);

        let old: crate::setup::GitHubSettings =
            serde_json::from_str(r#"{"repository":"owner/repo","approval_mode":"always_ask"}"#)
                .unwrap();
        assert_eq!(old.delegation.destination, Destination::BackgroundSession);

        let mut routing = old.delegation;
        Choice::Destination(Destination::BackgroundSession).apply(&mut routing);
        Choice::Mode(NewWorkMode::Yolo).apply(&mut routing);
        let harness = PrimaryHarness::External {
            agent: "codex".into(),
            transport: AgentTransport::Acp,
        };
        Choice::Harness(Some(harness.clone())).apply(&mut routing);

        assert_eq!(routing.resolve_turn().map(|(_, mode)| mode), Ok(Mode::Yolo));
        assert_eq!(
            routing,
            serde_json::from_str::<Routing>(&serde_json::to_string(&routing).unwrap()).unwrap()
        );
        assert!(routing.summary().contains(&harness_label(&harness)));
        assert!(routing.summary().contains("Yolo"));
        assert!(
            Setting::Harness
                .choices(&routing)
                .contains(&Choice::Harness(None))
        );
    }
}
