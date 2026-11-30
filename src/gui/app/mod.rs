mod commands;
mod menu;
mod render;
mod sidebar;
mod worktrees;

use std::{sync::Arc, time::Duration};

use gpui::{App, AppContext as _, Context, Entity, EntityId, ScrollHandle, Task, Window};
use morpheus::{
    assembly::config::AgentConfig, git::branch::BranchTracker, session::store::SessionStore,
    setup::Setup,
};

use crate::{left_panel::LeftPanel, routes::session::Chat};

pub(crate) use commands::offers_command;

pub(crate) struct Desktop {
    config: Arc<AgentConfig>,
    chats: Vec<Entity<Chat>>,
    active: usize,
    tab_scroll: ScrollHandle,
    menu: menu::ApplicationMenu,
    branch_tracker: BranchTracker,
    branch: Option<String>,
    _branch_refresh: Task<()>,
    sidebar: LeftPanel,
    session_store: SessionStore,
    route: Option<commands::Route>,
    dialog: Option<commands::ActiveDialog>,
}

impl Desktop {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
        let setup = Setup::load();
        setup.native_transport.apply();
        let config = Arc::new(AgentConfig::initialize(&setup, &cwd.to_string_lossy()));
        let chat = cx.new(|cx| Chat::new(config.clone(), cx));
        chat.read(cx).focus_prompt(window, cx);
        let branch_refresh = cx.spawn(async |desktop, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if desktop
                    .update(cx, |desktop, cx| {
                        desktop.refresh_sidebar(false, cx);
                        if desktop.refresh_branch(cx) {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            config,
            chats: vec![chat],
            active: 0,
            tab_scroll: ScrollHandle::new(),
            menu: menu::ApplicationMenu::new(cx),
            branch_tracker: BranchTracker::default(),
            branch: None,
            _branch_refresh: branch_refresh,
            sidebar: LeftPanel::new(cx),
            session_store: SessionStore::new(),
            route: None,
            dialog: None,
        }
    }

    fn refresh_branch(&mut self, cx: &App) -> bool {
        let cwd = self.chats[self.active].read(cx).cwd();
        let branch = self.branch_tracker.current(cwd);
        if branch == self.branch {
            return false;
        }
        self.branch = branch;
        true
    }

    fn open_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chats
            .push(cx.new(|cx| Chat::new(self.config.clone(), cx)));
        self.activate(self.chats.len() - 1, window, cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.active = index;
        self.route = None;
        self.dialog = None;
        self.tab_scroll.scroll_to_item(index);
        self.chats[index].read(cx).focus_prompt(window, cx);
        self.refresh_sidebar(true, cx);
        cx.notify();
    }

    fn chat_index(&self, id: EntityId) -> Option<usize> {
        self.chats.iter().position(|chat| chat.entity_id() == id)
    }

    fn close_chat(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.chats.remove(index);
        if self.chats.is_empty() {
            self.open_chat(window, cx);
        } else if index == self.active {
            self.activate(index.min(self.chats.len() - 1), window, cx);
        } else {
            if index < self.active {
                self.active -= 1;
            }
            cx.notify();
        }
    }
}
