use std::sync::Arc;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use gpui::{Context, EntityId};
use morpheus::{
    assembly::{agent_runtime, config::AgentConfig, generate_session_title},
    harness::{
        ContextManagerState, HarnessEvent, Mode, context::ContextItem,
        events::ToastVariant as HarnessToastVariant,
    },
    session::store::{SessionStore, is_valid_session},
    setup::Setup,
    types::{AgentPaneRef, Message, Part, Session, ToolStatus, now_ms},
};

use super::Chat;
use crate::component::toast::{Toast, ToastVariant};

pub(super) fn empty_session(entity_id: EntityId) -> Session {
    let created_at = now_ms();
    new_session(format!("gui-{created_at}-{entity_id}"), created_at, String::new())
}

/// A fork of an agent pane: the pane's timeline prefix as messages, in a
/// fresh session that the main view can open.
pub(crate) fn forked_session(
    id: String,
    created_at: u64,
    title: String,
    messages: Vec<Message>,
) -> Session {
    let mut session = new_session(id, created_at, title);
    session.messages = messages;
    session
}

fn new_session(id: String, created_at: u64, title: String) -> Session {
    Session {
        id,
        title,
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
        execution: Default::default(),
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
        chat.restore_session(store, session, context, cx);
        chat.restore_panes(cx);
        chat
    }

    fn restore_session(
        &mut self,
        store: SessionStore,
        mut session: Session,
        context: Option<ContextManagerState>,
        cx: &mut Context<Self>,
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
        self.issue_origin = self.session.execution.issue_origin;
        self.external_primary = None;
        let external = self.session.execution.primary_harness
            != morpheus::session::execution::PrimaryHarness::Morpheus;
        let fallback = self.prompt.read(cx).main_mode();
        let mode = self.session.execution.restore_primary_mode(fallback);
        let manager_available = self.session.execution.allows_primary_manager();
        self.prompt.update(cx, |prompt, _| {
            prompt.set_primary_harness(external, Some(mode));
            prompt.set_primary_manager_available(manager_available);
        });
        self.reset_transcript();
        self.session_store = Some(Self::watch_store(store, cx));
        self.pending_pane_session = None;
        self.context = context.map(Arc::new);
        #[cfg(feature = "speak")]
        self.restore_audio();
        if let Some(workspace) = self.session.execution.native_workspace() {
            self.workspace_cwd = workspace.to_path_buf();
            self.config = Arc::new(AgentConfig::from_setup(
                &Setup::load(),
                &workspace.to_string_lossy(),
            ));
        }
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
        self.refresh_native_commands(cx);
    }

    pub(super) fn restore_pane(&mut self, reference: &AgentPaneRef, cx: &mut Context<Self>) {
        if let Some(id) = reference.instance_id() {
            self.pane_instance_id = Some(id.to_owned());
        }
        if let Some(id) = reference.session_id()
            && self.open_bound_pane(id, cx).is_err()
        {
            self.pending_pane_session = Some(id.to_owned());
        }
        self.issue_origin = reference.issue_origin();
        self.session.execution.issue_origin = self.issue_origin;
        self.session.main_agent_worktree = reference.worktree().cloned();
        let _ = self.set_cwd_override(reference.cwd().map(std::path::PathBuf::from), cx);
    }

    fn open_bound_pane(&mut self, id: &str, cx: &mut Context<Self>) -> Result<(), &'static str> {
        let store = SessionStore::new();
        if !store.try_lock_session(id) {
            return Err("The pane's session is open elsewhere.");
        }
        let (session, context) = store
            .load_session_with_context(id)
            .ok_or("Could not restore the pane's session.")?;
        self.restore_session(store, session, context, cx);
        Ok(())
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session.id
    }

    pub(super) fn claim_session(&mut self, cx: &mut Context<Self>) -> bool {
        if self.session_store.is_some() {
            return true;
        }
        if let Some(id) = self.pending_pane_session.clone() {
            let worktree = self.session.main_agent_worktree.clone();
            return match self.open_bound_pane(&id, cx) {
                Ok(()) => {
                    self.session.main_agent_worktree = worktree;
                    self.refresh_pane_cwd();
                    true
                }
                Err(message) => {
                    self.toast(Toast::new(message, ToastVariant::Warning), cx);
                    false
                }
            };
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
        self.session_store = Some(Self::watch_store(store, cx));
        true
    }

    fn watch_store(store: SessionStore, cx: &mut Context<Self>) -> SessionStore {
        let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
        cx.spawn(async move |chat, cx| {
            while let Some(event) = events.recv().await {
                if let HarnessEvent::Toast { message, variant } = event {
                    let variant = match variant {
                        HarnessToastVariant::Info => ToastVariant::Info,
                        HarnessToastVariant::Success => ToastVariant::Success,
                        HarnessToastVariant::Warning => ToastVariant::Warning,
                        HarnessToastVariant::Error => ToastVariant::Error,
                    };
                    if chat
                        .update(cx, |chat, cx| chat.toast(Toast::new(message, variant), cx))
                        .is_err()
                    {
                        break;
                    }
                }
            }
        })
        .detach();
        store.with_notify(sender)
    }

    pub(super) fn generate_title(
        &mut self,
        context: &ContextManagerState,
        config: Arc<AgentConfig>,
        mode: Mode,
        cx: &mut Context<Self>,
    ) {
        if self.session.title_generated
            || self.title_task.is_some()
            || !is_valid_session(&self.session)
        {
            return;
        }
        let Some(prompt) = context.items.iter().find_map(|item| match item {
            ContextItem::User {
                original,
                synthetic: false,
                ..
            } if !original.trim().is_empty() && original != "[image]" => Some(original.clone()),
            _ => None,
        }) else {
            return;
        };
        let assembly = config.assembly(mode, None, Some(self.session.id.clone()));
        let worker =
            agent_runtime().spawn(async move { generate_session_title(&assembly, &prompt).await });
        self.title_task = Some(cx.spawn(async move |chat, cx| {
            let title = worker.await.ok().flatten();
            let _ = chat.update(cx, |chat, cx| {
                chat.title_task = None;
                if let Some(title) = title {
                    chat.rename(title, cx);
                }
            });
        }));
    }

    pub(super) fn persist(&mut self, context: Option<ContextManagerState>) {
        let context = context.map(|state| {
            #[cfg(feature = "speak")]
            let state = self.speech.with_audio_links(state);
            let state = Arc::new(state);
            self.context = Some(state.clone());
            state
        });
        let Some(store) = &self.session_store else {
            return;
        };
        if !is_valid_session(&self.session)
            && self.session.agents_panes.is_none()
            && self.session.execution == Default::default()
        {
            return;
        }
        self.session.provider = Some(self.config.provider.clone());
        self.session.model.clone_from(&self.config.model);
        self.session.reasoning.clone_from(&self.config.reasoning);
        if let Some(context) = context {
            store.save_session_async_with_shared_context(&mut self.session, context);
        } else {
            store.save_session_async(&self.session);
        }
    }
}

impl Chat {
    pub(crate) fn has_checkpoint(&self, message: &str) -> bool {
        self.session_store.is_some()
            && !self.is_busy()
            && self.message_index(message).is_some_and(|index| {
                self.session.messages[index].role == morpheus::types::MessageRole::User
            })
    }

    pub(crate) fn undo_versions(&self) -> Vec<(String, String)> {
        self.session_store
            .as_ref()
            .map_or_else(Vec::new, |store| store.undo_versions(&self.session.id))
    }

    pub(crate) fn sent_message_text(&self, message: &str) -> Option<String> {
        let entry = &self.session.messages[self.message_index(message)?];
        (entry.role == morpheus::types::MessageRole::User).then(|| {
            entry
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text(part) if !part.synthetic => Some(part.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
    }

    /// The text of any message, used by the Copy message action.
    pub(crate) fn message_text(&self, message: &str) -> Option<String> {
        let entry = &self.session.messages[self.message_index(message)?];
        Some(
            entry
                .parts
                .iter()
                .filter_map(|part| match part {
                    Part::Text(part) if !part.synthetic => Some(part.text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    /// Whether the message can fetch a native provider diff.
    pub(crate) fn can_show_native_diff(&self, message: &str) -> bool {
        morpheus::session::native_history::Source::from_harness(
            &self.session.execution.primary_harness,
        )
        .is_some()
            && !self.is_busy()
            && self.message_index(message).is_some()
    }

    /// Clone the session when the message belongs to a native chat.
    pub(crate) fn native_diff_session(&self, message: &str) -> Option<Session> {
        self.can_show_native_diff(message)
            .then(|| self.session.clone())
    }

    /// Replace the transcript with the provider history after a snapshot restore.
    pub(crate) fn apply_native_restore(
        &mut self,
        target: &morpheus::session::native_history::RestoreTarget,
        messages: Vec<Message>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.native_restore_pending = false;
        if self.is_busy() || !target.matches(&self.session) {
            return false;
        }
        self.session.messages = messages;
        self.reset_transcript();
        if let Some(store) = &self.session_store {
            store.save_session_async(&self.session);
        }
        cx.notify();
        true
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
        let index = self
            .message_index(message)
            .ok_or("The message is unavailable.")?;
        let entry = &self.session.messages[index];
        let draft = self.sent_message_text(message).unwrap_or_default();
        let images = entry
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::File(file) if file.mime == "image/png" => {
                    STANDARD.decode(file.image_data.as_deref()?).ok()
                }
                _ => None,
            })
            .collect();
        let store = self.session_store.as_ref().ok_or("No open session.")?;
        store.save_session(&self.session);
        if !store.revert_session(&self.session.id, message) {
            return Err("Could not record the revert.");
        }
        self.reload_projection(cx)?;
        self.prepare_external_rewind();
        self.focus_agent_slot(0, window, cx);
        if self.prompt.read(cx).value().is_empty() && !self.prompt.read(cx).has_images() {
            self.prompt.update(cx, |prompt, cx| {
                prompt.restore_submission(draft, images, cx)
            });
        }
        Ok(())
    }

    /// After a revert/rollback/fork changed the local transcript, abandon the
    /// external primary session and schedule a fresh provider context primed
    /// with the kept/restored prefix. No-op for the Morpheus harness.
    pub(super) fn prepare_external_rewind(&mut self) {
        let workspace = std::path::PathBuf::from(&self.config.cwd);
        let summary = morpheus::session::rewind::conversation_summary(&self.session.messages);
        if !morpheus::session::rewind::prepare_external_rewind(
            &mut self.session,
            &workspace,
            summary,
        ) {
            return;
        }
        self.external_primary = None;
        if let Some(store) = &self.session_store {
            store.save_session(&self.session);
        }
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
        self.reload_projection(cx)?;
        self.prepare_external_rewind();
        Ok(())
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
        self.title_task = None;
        self.session = session;
        self.context = context.map(Arc::new);
        cx.emit(super::TitleChanged);
        self.reset_transcript();
        self.subagents = super::right_panel::Subagents::default();
        #[cfg(feature = "speak")]
        self.restore_audio();
        if let Some(store) = &self.session_store {
            store.save_session_async(&self.session);
        }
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
        let workspace = std::path::PathBuf::from(&self.config.cwd);
        let branch_store = SessionStore::new();
        let (id, created_at) =
            match morpheus::session::native_history::Source::for_session_id(&self.session.id) {
                Some(source) => {
                    morpheus::session::native_history::claim_draft_id(&branch_store, source)
                }
                None => branch_store.claim_fresh_session_id(),
            }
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
        if !store.fork_session_with_workspace(&self.session.id, message, &branch, Some(workspace)) {
            return Err("Could not fork this message.");
        }
        let (session, context) = branch_store
            .load_session_with_context(&branch.id)
            .ok_or("Could not load the forked session.")?;
        Ok((branch_store, session, context))
    }
}
