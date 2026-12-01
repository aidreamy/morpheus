use std::{path::PathBuf, sync::Arc};

use morpheus::git::worktree::PaneWorktree;

use gpui::{AppContext as _, Context, EntityId};
use morpheus::{
    assembly::config::AgentConfig,
    harness::ContextManagerState,
    session::store::{SessionStore, is_valid_session},
    setup::Setup,
    types::{Part, Session, ToolStatus, now_ms},
};

use super::Chat;

#[derive(Debug, Clone, PartialEq, Eq)]
struct PaneRestore {
    agent: String,
    session_id: Option<String>,
    cwd: Option<PathBuf>,
    worktree: Option<PaneWorktree>,
}

pub(super) fn empty_session(entity_id: EntityId) -> Session {
    let created_at = now_ms();
    Session {
        id: format!("gui-{created_at}-{entity_id}"),
        title: String::new(),
        messages: Vec::new(),
        created_at,
        title_generated: false,
        provider: None,
        model: None,
        reasoning: None,
        agents_panes: None,
        agents_mode_open: false,
        agents_hidden: Vec::new(),
        input_history: Vec::new(),
        ctx_ids: Default::default(),
        main_agent_worktree: None,
    }
}

fn panes_to_restore(session: &Session) -> Vec<PaneRestore> {
    if !session.agents_mode_open {
        return Vec::new();
    }

    session
        .agents_panes
        .as_deref()
        .unwrap_or_default()
        .iter()
        .take(super::agents_split::MAX_PANES)
        .map(|pane| PaneRestore {
            agent: pane.agent().to_owned(),
            session_id: pane.session_id().map(str::to_owned),
            cwd: pane.worktree().map(|worktree| worktree.path.clone()),
            worktree: pane.worktree().cloned(),
        })
        .collect()
}

fn prepare_resumed_session(session: &mut Session) {
    session.ensure_tool_call_ids();
    for part in session
        .messages
        .iter_mut()
        .flat_map(|message| &mut message.parts)
    {
        if let Part::Tool(tool) = part
            && tool.status == ToolStatus::Running
        {
            tool.status = ToolStatus::Failed("Interrupted".into());
        }
    }
}

fn morpheus_session_to_restore(
    store: &SessionStore,
    session_id: &str,
) -> Option<(Session, Option<ContextManagerState>)> {
    let (mut session, context) = store.load_session_with_context(session_id)?;
    prepare_resumed_session(&mut session);
    Some((session, context))
}

#[cfg(test)]
mod tests {
    use super::*;
    use morpheus::types::{AgentPaneRef, HiddenPane};

    #[test]
    fn pane_restoration_preserves_bound_ids_and_respects_gui_limits() {
        let mut session = Session {
            id: "resume".into(),
            title: String::new(),
            messages: Vec::new(),
            created_at: 0,
            title_generated: false,
            provider: None,
            model: None,
            reasoning: None,
            agents_panes: None,
            agents_mode_open: false,
            agents_hidden: Vec::new(),
            input_history: Vec::new(),
            ctx_ids: Default::default(),
            main_agent_worktree: None,
        };
        let panes = (0..super::super::agents_split::MAX_PANES + 1)
            .map(|index| AgentPaneRef::Bound {
                agent: if index == 0 {
                    super::super::agents_split::MORPHEUS.into()
                } else {
                    format!("agent-{index}")
                },
                session_id: format!("session-{index}"),
                worktree: None,
            })
            .collect::<Vec<_>>();
        session.agents_panes = Some(panes.clone());
        session.agents_hidden = vec![HiddenPane {
            pane: AgentPaneRef::Name("hidden-agent".into()),
            index: 0,
            pane_id: 7,
        }];
        assert!(panes_to_restore(&session).is_empty());
        assert_eq!(session.agents_panes.as_ref(), Some(&panes));

        session.agents_mode_open = true;
        let restored = panes_to_restore(&session);
        assert_eq!(restored.len(), super::super::agents_split::MAX_PANES);
        assert_eq!(restored[0].agent, super::super::agents_split::MORPHEUS);
        assert_eq!(restored[0].session_id.as_deref(), Some("session-0"));
        assert!(!restored.iter().any(|pane| pane.agent == "hidden-agent"));
    }

    #[test]
    fn pane_restoration_preserves_morpheus_worktree_pin() {
        use morpheus::git::worktree::AssignedBy;

        let worktree = PaneWorktree {
            path: PathBuf::from("/tmp/worktree-morpheus"),
            branch: "wt-branch".into(),
            name: "wt".into(),
            assigned_by: AssignedBy::User,
        };
        let session = Session {
            id: "resume".into(),
            title: String::new(),
            messages: Vec::new(),
            created_at: 0,
            title_generated: false,
            provider: None,
            model: None,
            reasoning: None,
            agents_panes: Some(vec![AgentPaneRef::Bound {
                agent: super::super::agents_split::MORPHEUS.into(),
                session_id: "child-session".into(),
                worktree: Some(worktree.clone()),
            }]),
            agents_mode_open: true,
            agents_hidden: Vec::new(),
            input_history: Vec::new(),
            ctx_ids: Default::default(),
            main_agent_worktree: None,
        };

        let restored = panes_to_restore(&session);
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].agent, super::super::agents_split::MORPHEUS);
        assert_eq!(restored[0].cwd.as_deref(), Some(worktree.path.as_path()));
        assert_eq!(restored[0].worktree.as_ref(), Some(&worktree));
    }

    #[test]
    fn morpheus_pane_reloads_its_persisted_child_session() {
        let directory = tempfile::tempdir().unwrap();
        let store = SessionStore::with_dir(directory.path().join("sessions"), "test".into());
        let session = Session {
            id: "morpheus-child".into(),
            title: "Nested chat".into(),
            messages: Vec::new(),
            created_at: 0,
            title_generated: false,
            provider: None,
            model: None,
            reasoning: None,
            agents_panes: None,
            agents_mode_open: false,
            agents_hidden: Vec::new(),
            input_history: Vec::new(),
            ctx_ids: Default::default(),
            main_agent_worktree: None,
        };
        store.save_session(&session);

        let (restored, context) = morpheus_session_to_restore(&store, "morpheus-child").unwrap();
        assert_eq!(restored.id, "morpheus-child");
        assert_eq!(restored.title, "Nested chat");
        assert!(context.is_none());
        assert!(morpheus_session_to_restore(&store, "missing-child").is_none());
    }
}

impl Chat {
    pub(crate) fn resume(
        config: Arc<AgentConfig>,
        store: SessionStore,
        mut session: Session,
        context: Option<ContextManagerState>,
        cx: &mut Context<Self>,
    ) -> Self {
        prepare_resumed_session(&mut session);
        let mut chat = Self::new(config.clone(), cx);
        chat.session = session;
        chat.session_store = Some(store.clone());
        chat.context = context;
        if let Some(worktree) = &chat.session.main_agent_worktree {
            chat.config = Arc::new(AgentConfig::from_setup(
                &Setup::load(),
                &worktree.path.to_string_lossy(),
            ));
        }
        if let Some(model) = chat.session.model.as_ref() {
            let config = Arc::make_mut(&mut chat.config);
            config.model = Some(model.clone());
            if let Some(provider) = &chat.session.provider {
                config.provider.clone_from(provider);
                config.base_url = config.local_base_urls.get(provider).cloned();
            }
            config.reasoning.clone_from(&chat.session.reasoning);
        }
        // The desktop restores active visible panes only. Hidden refs remain in
        // session metadata (there is no desktop unhide UI), and pane changes are
        // not written back by the GUI yet. Closed splits stay parked untouched.
        if chat.session.agents_mode_open {
            for pane_ref in panes_to_restore(&chat.session) {
                let agent = pane_ref.agent;
                let cwd = pane_ref.cwd.unwrap_or_else(|| PathBuf::from(chat.cwd()));
                let worktree = pane_ref.worktree;
                let pane = if agent.eq_ignore_ascii_case(super::agents_split::MORPHEUS) {
                    let pane_session_id = pane_ref.session_id;
                    super::agents_split::AgentPane::Morpheus(cx.new(|cx| {
                        let mut pane = Chat::new_agent_pane(chat.config.clone(), cx);
                        if let Some(worktree) = worktree.as_ref() {
                            Arc::make_mut(&mut pane.config).cwd =
                                worktree.path.to_string_lossy().to_string();
                            pane.session.main_agent_worktree = Some(worktree.clone());
                        }
                        if let Some(session_id) = pane_session_id {
                            if let Some((mut session, context)) =
                                morpheus_session_to_restore(&store, &session_id)
                            {
                                if let Some(worktree) = worktree.as_ref() {
                                    session.main_agent_worktree = Some(worktree.clone());
                                }
                                pane.session = session;
                                pane.session_store = Some(store.clone());
                                pane.context = context;
                            } else {
                                pane.notice = Some(
                                    "The Morpheus pane session could not be restored; it will start fresh."
                                        .into(),
                                );
                            }
                        }
                        pane
                    }))
                } else {
                    let external =
                        cx.new(|cx| super::agents_split::ExternalPane::new(agent, cwd, cx));
                    external.update(cx, |pane, _| {
                        pane.restore_session_id(pane_ref.session_id.as_deref());
                    });
                    super::agents_split::AgentPane::External(external)
                };
                chat.agents.panes.push(pane);
            }
            chat.agents.selected = chat.agents.panes.first().map(|pane| pane.id());
        }
        chat.transcript_scroll.scroll_to_bottom();
        chat
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session.id
    }

    pub(super) fn claim_session(&mut self, cx: &mut Context<Self>) -> bool {
        if self.session_store.is_some() {
            return true;
        }
        // Keep the lease in a store owned by this chat. Queued saves also
        // clone the store, so closing a tab keeps its lock until they land.
        let store = SessionStore::new();
        let Some((id, created_at)) = store.claim_fresh_session_id() else {
            self.notice(
                "Could not create the session. Try sending the message again.",
                cx,
            );
            return false;
        };
        self.session.id = id;
        self.session.created_at = created_at;
        self.session_store = Some(store);
        true
    }

    pub(super) fn persist(&mut self, context: Option<ContextManagerState>) {
        let Some(store) = &self.session_store else {
            return;
        };
        if !is_valid_session(&self.session) {
            return;
        }
        self.session.provider = Some(self.config.provider.clone());
        self.session.model.clone_from(&self.config.model);
        self.session.reasoning.clone_from(&self.config.reasoning);
        if let Some(context) = context {
            store.save_session_async_with_context(&mut self.session, context);
        } else {
            store.save_session_async(&self.session);
        }
    }
}
