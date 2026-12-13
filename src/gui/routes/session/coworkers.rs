use std::{collections::HashMap, time::Duration};

use gpui::{App, Context, EntityId};
use morpheus::{
    agent_profiles::{AgentProfile, Confidence},
    harness::{
        ContextManagerState,
        agent_coworkers::{
            self, AgentCoworkerDescriptor, AgentCoworkerReport, AgentCoworkerTurnEnd as End,
            CoworkerRegistry,
        },
        context::ContextItem,
    },
    setup::Setup,
};
use morpheus_agents::acp::TurnOutcome;

use super::{Chat, agents_split::AgentPane};
use crate::component::toast::{Toast, ToastVariant};

#[derive(Clone)]
pub(crate) struct ConfidenceTarget {
    pub(crate) pane: EntityId,
    pub(crate) profile: AgentProfile,
}

pub(super) struct DelegatedTurn {
    registry: CoworkerRegistry,
    participant: u64,
    label: String,
}

impl DelegatedTurn {
    pub(super) fn workspace(&self) -> (CoworkerRegistry, u64, String) {
        (self.registry.clone(), self.participant, self.label.clone())
    }

    pub(super) fn peer_context(&self, input: &str) -> String {
        let preamble = self.registry.scope(|| {
            if agent_coworkers::serving_manager_request(&self.label) {
                None
            } else {
                agent_coworkers::take_preamble(self.participant)
            }
        });
        morpheus::coordinator::turn::assemble_turn_input(None, preamble, input.to_owned())
    }

    pub(super) fn complete(self, report: AgentCoworkerReport) {
        self.registry.complete(self.participant, report);
    }
}

pub(super) fn external_report(
    outcome: &Result<TurnOutcome, String>,
    stopping: bool,
) -> AgentCoworkerReport {
    if stopping {
        return report_error("The pane was interrupted.", End::Cancelled);
    }
    match outcome {
        Ok(outcome) if !outcome.failed => {
            AgentCoworkerReport::new(Ok(outcome.output.clone()), End::parse(&outcome.stop_reason))
        }
        Ok(outcome) => report_error(&outcome.output, End::Error),
        Err(error) => report_error(error, End::Error),
    }
}

pub(super) fn morpheus_report(
    context: Option<&ContextManagerState>,
    error: Option<&str>,
    stopping: bool,
) -> AgentCoworkerReport {
    if stopping {
        return report_error("The pane was interrupted.", End::Cancelled);
    }
    if let Some(error) = error {
        return report_error(error, End::Error);
    }
    if let Some(context) = context {
        for item in context.items.iter().rev() {
            match item {
                ContextItem::Closure { content, .. } if !content.trim().is_empty() => {
                    return AgentCoworkerReport::new(Ok(content.clone()), End::EndTurn);
                }
                ContextItem::Assistant { original, .. } if !original.trim().is_empty() => {
                    return AgentCoworkerReport::new(Ok(original.clone()), End::Partial);
                }
                ContextItem::User { .. } => break,
                _ => {}
            }
        }
    }
    report_error("The pane ended without a report.", End::Incomplete)
}

fn report_error(message: &str, end: End) -> AgentCoworkerReport {
    AgentCoworkerReport::new(Err(message.to_owned()), end)
}

impl Chat {
    fn coworker_profiles(&self, setup: &Setup, cx: &App) -> Vec<(EntityId, AgentProfile, bool)> {
        let mut counts = HashMap::new();
        for pane in &self.agents.panes {
            *counts.entry(pane.name(cx)).or_insert(0) += 1;
        }
        let mut seen = HashMap::new();
        self.agents
            .panes
            .iter()
            .map(|pane| {
                let agent = pane.name(cx);
                let ordinal = seen.entry(agent).or_insert(0);
                *ordinal += 1;
                let id = if counts[agent] == 1 {
                    agent.to_owned()
                } else {
                    format!("{agent}#{ordinal}")
                };
                let mode = self.pane_mode(pane, cx);
                let mut profile = AgentProfile {
                    id,
                    agent: agent.to_owned(),
                    cwd: pane.cwd(cx),
                    worktree: pane.worktree(cx).map(|tree| tree.name.clone()),
                    mode: format!("{mode:?}"),
                    busy: pane.is_busy(cx),
                    instance_id: pane.instance_id(cx).map(str::to_owned),
                    ..Default::default()
                };
                let is_morpheus = match pane {
                    AgentPane::Morpheus(chat) => {
                        let chat = chat.read(cx);
                        profile.model = chat.config.model.clone();
                        profile.provider = Some(chat.config.provider.clone());
                        profile.reasoning = chat.config.reasoning.clone();
                        profile.bound = chat.context.is_some();
                        true
                    }
                    AgentPane::External(pane) => {
                        let pane = pane.read(cx);
                        profile.model = pane.observation.model.clone();
                        profile.provider = pane.observation.provider.clone();
                        profile.reasoning = pane.observation.reasoning.clone();
                        profile.commands = pane.observation.commands.clone().unwrap_or_default();
                        profile.observed = pane.observation.tools.clone();
                        profile.session_mode = pane.mode_current.clone();
                        profile.bound = pane.is_bound();
                        false
                    }
                };
                profile.confidence = setup.agent_confidence.get(&profile);
                (pane.id(), profile, is_morpheus)
            })
            .collect()
    }

    pub(crate) fn command_pane(&self, prompt: EntityId, cx: &App) -> Option<EntityId> {
        if self.prompt.entity_id() == prompt {
            return self.prompt.read(cx).target();
        }
        self.agents
            .panes
            .iter()
            .find(|pane| pane.prompt(cx).entity_id() == prompt)
            .map(AgentPane::id)
    }

    pub(crate) fn confidence_targets(&self, cx: &App) -> Vec<ConfidenceTarget> {
        self.coworker_profiles(&Setup::load(), cx)
            .into_iter()
            .filter(|(_, _, morpheus)| !morpheus)
            .map(|(pane, profile, _)| ConfidenceTarget { pane, profile })
            .collect()
    }

    pub(crate) fn save_confidence(
        &mut self,
        selected: &ConfidenceTarget,
        level: Option<Confidence>,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        let mut setup = Setup::load();
        let Some((_, current, _)) =
            self.coworker_profiles(&setup, cx)
                .into_iter()
                .find(|(pane, profile, morpheus)| {
                    !morpheus
                        && *pane == selected.pane
                        && profile.agent == selected.profile.agent
                        && profile.instance_id == selected.profile.instance_id
                        && (profile.instance_id.is_some() || profile.id == selected.profile.id)
                        && profile.model == selected.profile.model
                        && profile.provider == selected.profile.provider
                })
        else {
            return Err("The selected agent or model changed. Open /confidence again.");
        };
        setup.agent_confidence.set(&current, level);
        if !setup.save() {
            return Err("Could not save agent confidence.");
        }
        self.sync_coworkers_with_setup(&setup, cx);
        self.toast(
            Toast::new(
                format!(
                    "{} · confidence {}",
                    current.id,
                    level.map_or("unrated", Confidence::label)
                ),
                ToastVariant::Success,
            )
            .title("Confidence")
            .duration(Duration::from_secs(3)),
            cx,
        );
        Ok(())
    }

    pub(super) fn sync_coworkers(&self, cx: &App) {
        self.sync_coworkers_with_setup(&Setup::load(), cx);
    }

    fn sync_coworkers_with_setup(&self, setup: &Setup, cx: &App) {
        self.coworkers.set_coordination_history(
            self.session_store
                .as_ref()
                .map(|store| (store, self.session.id.as_str())),
        );
        if self.session.execution.primary_mode != Some(morpheus::harness::Mode::Manager)
            && let Some(connection) = &self.external_primary
        {
            connection.revoke_manager();
        }
        let coworkers: Vec<_> = self
            .coworker_profiles(setup, cx)
            .into_iter()
            .map(|(pane, profile, is_morpheus)| AgentCoworkerDescriptor {
                id: profile.id.clone(),
                coworker_id: pane.as_u64(),
                agent: profile.agent.clone(),
                is_morpheus: is_morpheus,
                bound: profile.bound,
                worktree: profile.worktree.clone(),
                cwd: profile.cwd.clone(),
                model: profile.model.clone(),
                profile: Some(profile),
            })
            .collect();
        self.coworkers.scope(|| {
            let execution = &self.session.execution;
            if let Some(mode) = execution.primary_mode {
                let targets = |manager| {
                    coworkers
                        .iter()
                        .filter_map(|pane| {
                            let worker = pane
                                .profile
                                .as_ref()
                                .and_then(|profile| profile.instance_id.as_deref())
                                .unwrap_or_default();
                            execution
                                .may_delegate(manager, worker)
                                .then_some(pane.coworker_id)
                        })
                        .collect()
                };
                agent_coworkers::set_coworkers_with_access(
                    coworkers.clone(),
                    Some(agent_coworkers::CoordinationAccess {
                        primary_enabled: mode == morpheus::harness::Mode::Manager,
                        primary: targets(None),
                        panels: coworkers
                            .iter()
                            .filter_map(|pane| {
                                let id = pane.profile.as_ref()?.instance_id.as_deref()?;
                                execution
                                    .is_pane_manager(id)
                                    .then(|| (pane.coworker_id, targets(Some(id))))
                            })
                            .collect(),
                    }),
                );
            } else if agent_coworkers::list_coworkers() != coworkers {
                agent_coworkers::set_coworkers(coworkers);
            }
        });
    }

    pub(super) fn serve_coworkers(&mut self, cx: &mut Context<Self>) {
        use agent_coworkers::{PRIMARY_MANAGER_ID, PRIMARY_MANAGER_QUEUE};
        if !self.is_busy()
            && self.prompt.read(cx).main_mode() == morpheus::harness::Mode::Manager
            && let Some(request) = self
                .coworkers
                .scope(|| agent_coworkers::pop_next_request(PRIMARY_MANAGER_QUEUE))
        {
            self.start_submission(
                request.text,
                Vec::new(),
                morpheus::harness::Mode::Manager,
                Some(DelegatedTurn {
                    registry: self.coworkers.clone(),
                    participant: PRIMARY_MANAGER_ID,
                    label: PRIMARY_MANAGER_QUEUE.into(),
                }),
                cx,
            );
        }
        let coworkers = self.coworkers.scope(agent_coworkers::list_coworkers);
        for coworker in coworkers {
            let id = EntityId::from(coworker.coworker_id);
            let Some(pane) = self.agents.panes.iter().find(|pane| pane.id() == id) else {
                continue;
            };
            if pane.is_busy(cx) {
                continue;
            }
            let request = self.coworkers.scope(|| {
                if agent_coworkers::has_queued_request(&coworker.id) {
                    agent_coworkers::pop_next_request(&coworker.id)
                } else {
                    None
                }
            });
            if let Some(request) = request {
                let mode = self.pane_mode(pane, cx);
                pane.submit(
                    &request.text,
                    mode,
                    Vec::new(),
                    crate::component::prompt::Delivery::Turn,
                    Some(DelegatedTurn {
                        registry: self.coworkers.clone(),
                        participant: id.as_u64(),
                        label: coworker.id,
                    }),
                    cx,
                );
            }
        }
    }

    pub(super) fn watch_coworkers(
        registry: agent_coworkers::CoworkerRegistry,
        cx: &mut Context<Self>,
    ) -> gpui::Task<()> {
        cx.spawn(async move |chat, cx| {
            loop {
                registry.dispatch_ready().await;
                if chat
                    .update(cx, |chat, cx| chat.serve_coworkers(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
    }
}
