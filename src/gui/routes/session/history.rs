use std::sync::Arc;

use gpui::{Context, EntityId};
use morpheus::{
    assembly::config::AgentConfig,
    harness::ContextManagerState,
    session::store::{SessionStore, is_valid_session},
    setup::Setup,
    types::{AgentPaneRef, Part, Session, ToolStatus, now_ms},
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
        session: Session,
        context: Option<ContextManagerState>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut chat = Self::new(config, cx);
        chat.restore_session(store, session, context);
        chat.restore_panes(cx);
        chat
    }

    fn restore_session(
        &mut self,
        store: SessionStore,
        mut session: Session,
        context: Option<ContextManagerState>,
    ) {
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
        self.session = session;
        self.session_store = Some(store);
        self.context = context;
        if let Some(worktree) = &self.session.main_agent_worktree {
            self.config = Arc::new(AgentConfig::from_setup(
                &Setup::load(),
                &worktree.path.to_string_lossy(),
            ));
        }
        if let Some(model) = self.session.model.as_ref() {
            let config = Arc::make_mut(&mut self.config);
            config.model = Some(model.clone());
            if let Some(provider) = &self.session.provider {
                config.provider.clone_from(provider);
                config.base_url = config.local_base_urls.get(provider).cloned();
            }
            config.reasoning.clone_from(&self.session.reasoning);
        }
        self.transcript_scroll.scroll_to_bottom();
    }

    pub(super) fn restore_pane(&mut self, reference: &AgentPaneRef, cx: &mut Context<Self>) {
        if let Some(id) = reference.session_id() {
            let store = SessionStore::new();
            if store.try_lock_session(id) {
                if let Some((session, context)) = store.load_session_with_context(id) {
                    self.restore_session(store, session, context);
                } else {
                    self.notice = Some("Could not restore the pane's session.".into());
                }
            } else {
                self.notice = Some("The pane's session is open elsewhere.".into());
            }
        }
        self.session.main_agent_worktree = reference.worktree().cloned();
        let _ = self.set_cwd_override(reference.cwd().map(std::path::PathBuf::from), cx);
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
        if !is_valid_session(&self.session) && self.session.agents_panes.is_none() {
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

impl Chat {
    pub(crate) fn has_checkpoint(&self, message: &str) -> bool {
        self.session_store.is_some()
            && !self.is_busy()
            && self.session.messages.iter().any(|entry| {
                entry.id == message && entry.role == morpheus::types::MessageRole::User
            })
    }

    pub(crate) fn undo_versions(&self) -> Vec<(String, String)> {
        self.session_store
            .as_ref()
            .map_or_else(Vec::new, |store| store.undo_versions(&self.session.id))
    }

    pub(crate) fn revert_message(
        &mut self,
        message: &str,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if !self.has_checkpoint(message) {
            return Err("The message is unavailable while the session is working.");
        }
        let draft = self
            .session
            .messages
            .iter()
            .find(|entry| entry.id == message)
            .into_iter()
            .flat_map(|entry| &entry.parts)
            .filter_map(|part| match part {
                Part::Text(part) if !part.synthetic => Some(part.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let store = self.session_store.as_ref().ok_or("No open session.")?;
        store.save_session(&self.session);
        if !store.revert_session(&self.session.id, message) {
            return Err("Could not record the revert.");
        }
        self.reload_projection(cx)?;
        self.focus_agent_slot(0, window, cx);
        if self.prompt.read(cx).value().is_empty() {
            self.prompt
                .update(cx, |prompt, cx| prompt.set_text(draft, cx));
        }
        Ok(())
    }

    pub(crate) fn restore_version(
        &mut self,
        version: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), &'static str> {
        if self.is_busy() {
            return Err("Wait for the main agent to finish.");
        }
        let store = self.session_store.as_ref().ok_or("No open session.")?;
        if !store.rollback_session(&self.session.id, version) {
            return Err("Could not restore this version.");
        }
        self.reload_projection(cx)
    }

    fn reload_projection(&mut self, cx: &mut Context<Self>) -> Result<(), &'static str> {
        let store = self.session_store.as_ref().ok_or("No open session.")?;
        let (mut session, context) = store
            .load_session_with_context(&self.session.id)
            .ok_or("Could not reload the session history.")?;
        // History actions change the main conversation while live panes keep
        // their independent bindings and working directories.
        session.agents_panes.clone_from(&self.session.agents_panes);
        session.agents_mode_open = self.session.agents_mode_open;
        session
            .agents_hidden
            .clone_from(&self.session.agents_hidden);
        session
            .main_agent_worktree
            .clone_from(&self.session.main_agent_worktree);
        self.session = session;
        self.context = context;
        self.tool_cache = super::tool_render::Cache::new();
        self.subagents = super::right_panel::Subagents::default();
        #[cfg(feature = "speak")]
        self.speech.audio.clear();
        self.transcript_scroll.scroll_to_bottom();
        store.save_session_async(&self.session);
        cx.notify();
        Ok(())
    }

    pub(crate) fn fork_message(
        &self,
        message: &str,
    ) -> Result<(SessionStore, Session, Option<ContextManagerState>), &'static str> {
        if !self.has_checkpoint(message) {
            return Err("The message is unavailable while the session is working.");
        }
        let store = self.session_store.as_ref().ok_or("No open session.")?;
        let branch_store = SessionStore::new();
        let (id, created_at) = branch_store
            .claim_fresh_session_id()
            .ok_or("Could not allocate a session for the fork.")?;
        let mut branch = self.session.clone();
        branch.title = format!("{} (fork)", branch.title);
        branch.id = id;
        branch.created_at = created_at;
        // A fork inherits the conversation prefix. The live pane sessions
        // remain attached to the original chat.
        branch.agents_panes = None;
        branch.agents_mode_open = false;
        branch.agents_hidden.clear();
        store.save_session(&self.session);
        if !store.fork_session(&self.session.id, message, &branch) {
            return Err("Could not fork this message.");
        }
        let (session, context) = branch_store
            .load_session_with_context(&branch.id)
            .ok_or("Could not load the forked session.")?;
        Ok((branch_store, session, context))
    }
}
