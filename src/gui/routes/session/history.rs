use std::sync::Arc;

use gpui::{Context, EntityId};
use morpheus::{
    assembly::config::AgentConfig,
    harness::ContextManagerState,
    session::store::{SessionStore, is_valid_session},
    setup::Setup,
    types::{Part, Session, ToolStatus, now_ms},
};

use super::Chat;
use crate::component::toast::{Toast, ToastVariant};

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

impl Chat {
    pub(crate) fn resume(
        config: Arc<AgentConfig>,
        store: SessionStore,
        mut session: Session,
        context: Option<ContextManagerState>,
        cx: &mut Context<Self>,
    ) -> Self {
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
        let mut chat = Self::new(config.clone(), cx);
        chat.session = session;
        chat.session_store = Some(store);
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
            self.toast(
                Toast::new(
                    "Could not create the session. Try sending the message again.",
                    ToastVariant::Error,
                ),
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
