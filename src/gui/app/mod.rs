mod commands;
mod render;
mod worktrees;

use std::sync::Arc;

use gpui::{AppContext as _, Context, Entity, EntityId, Pixels, ScrollHandle, Window, px};
use morpheus::{assembly::config::AgentConfig, setup::Setup};

use crate::routes::session::Chat;

pub(crate) use commands::offers_command;

pub(crate) struct Desktop {
    config: Arc<AgentConfig>,
    chats: Vec<Entity<Chat>>,
    active: usize,
    tab_scroll: ScrollHandle,
    sidebar_visible: bool,
    sidebar_width: Pixels,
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
        Self {
            config,
            chats: vec![chat],
            active: 0,
            tab_scroll: ScrollHandle::new(),
            sidebar_visible: false,
            sidebar_width: px(208.),
            route: None,
            dialog: None,
        }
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
