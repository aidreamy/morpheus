mod commands;
mod explorer_menu;
mod menu;
mod navigation;
mod render;
mod sidebar;
mod wallpaper;
mod worktrees;

pub(crate) use wallpaper::WallpaperLayer;

use std::{sync::Arc, time::Duration};

use gpui::{
    App, AppContext as _, Context, Entity, EntityId, FocusHandle, ScrollHandle, Subscription, Task,
    Window,
};
use morpheus::{
    assembly::config::AgentConfig, git::branch::BranchTracker, session::store::SessionStore,
    setup::Setup,
};

use crate::{
    component::toast::{self, Toast, ToastId},
    left_panel::LeftPanel,
    routes::session::{AttentionChanged, Chat, NativeBindingChanged, TitleChanged, ToastRequested},
};

pub(crate) use commands::offers_command;

pub(crate) struct Desktop {
    config: Arc<AgentConfig>,
    chats: Vec<Entity<Chat>>,
    chat_subscriptions: Vec<[Subscription; 4]>,
    chat_navigation: Vec<navigation::History>,
    active: usize,
    tab_scroll: ScrollHandle,
    menu: menu::ApplicationMenu,
    branch_tracker: BranchTracker,
    branch: Option<String>,
    _branch_refresh: Task<()>,
    sidebar: LeftPanel,
    session_store: SessionStore,
    route: Option<commands::Route>,
    issues: Option<Entity<crate::routes::issues::Issues>>,
    #[cfg(debug_assertions)]
    mock_issues: bool,
    dialog: Option<commands::ActiveDialog>,
    wallpapers: Vec<wallpaper::Wallpaper>,
    wallpaper_editor: Option<wallpaper::Editor>,
    explorer_menu: Option<crate::left_panel::explorer_menu::ExplorerMenu>,
    explorer_menu_focus: FocusHandle,
    toasts: toast::State,
}

impl Desktop {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
        let setup = Setup::load();
        setup.native_transport.apply();
        let wallpapers = wallpaper::restore_wallpapers(&setup.appearance);
        wallpaper::show_wallpapers(&wallpapers, cx);
        let config = Arc::new(AgentConfig::initialize(&setup, &cwd.to_string_lossy()));
        let chat = cx.new(|cx| Chat::new(config.clone(), cx));
        chat.read(cx).prompt_focus_handle(cx).focus(window, cx);
        let subscriptions = Self::watch_chat(&chat, cx);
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
            chat_subscriptions: vec![subscriptions],
            chat_navigation: vec![navigation::History::default()],
            active: 0,
            tab_scroll: ScrollHandle::new(),
            menu: menu::ApplicationMenu::new(cx),
            branch_tracker: BranchTracker::default(),
            branch: None,
            _branch_refresh: branch_refresh,
            sidebar: LeftPanel::new(cx),
            session_store: SessionStore::new(),
            route: None,
            issues: None,
            #[cfg(debug_assertions)]
            mock_issues: false,
            dialog: None,
            wallpapers,
            wallpaper_editor: None,
            explorer_menu: None,
            explorer_menu_focus: cx.focus_handle(),
            toasts: toast::State::default(),
        }
    }

    fn refresh_branch(&mut self, cx: &App) -> bool {
        let chat = self.chats[self.active].read(cx);
        let branch = if chat.station_id().is_none() {
            self.branch_tracker.current(chat.cwd())
        } else {
            None
        };
        if branch == self.branch {
            return false;
        }
        self.branch = branch;
        true
    }

    #[cfg(debug_assertions)]
    pub(crate) fn open_mock_issues(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.mock_issues = true;
        self.open_page(navigation::Page::Issues, window, cx);
    }

    fn watch_attention(chat: &Entity<Chat>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(chat, |desktop, chat, _: &AttentionChanged, cx| {
            if desktop.chat_index(chat.entity_id()).is_some() {
                cx.notify();
            }
        })
    }

    fn watch_toasts(chat: &Entity<Chat>, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe(chat, |desktop, _chat, request: &ToastRequested, cx| {
            desktop.show_toast(request.0.clone(), cx);
        })
    }

    /// Show a toast in the bottom-right corner and remove it after its own
    /// duration. A new toast never extends an older one's lifetime.
    pub(crate) fn show_toast(&mut self, toast: Toast, cx: &mut Context<Self>) {
        let duration = toast.duration;
        let id = self.toasts.push(toast);
        cx.notify();
        cx.spawn(async move |desktop, cx| {
            cx.background_executor().timer(duration).await;
            let _ = desktop.update(cx, |desktop, cx| {
                if desktop.toasts.remove(id) {
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(crate) fn dismiss_toast(&mut self, id: ToastId, cx: &mut Context<Self>) {
        if self.toasts.remove(id) {
            cx.notify();
        }
    }

    /// Send a toast to the active chat's desktop overlay. Used by app-level
    /// actions (explorer, sessions, worktrees) that have no chat of their own.
    pub(crate) fn toast_active(&self, toast: Toast, cx: &mut Context<Self>) {
        self.chats[self.active].update(cx, |chat, cx| chat.toast(toast, cx));
    }

    fn watch_chat(chat: &Entity<Chat>, cx: &mut Context<Self>) -> [Subscription; 4] {
        [
            Self::watch_attention(chat, cx),
            Self::watch_toasts(chat, cx),
            cx.subscribe(chat, |_, _, _: &TitleChanged, cx| cx.notify()),
            cx.subscribe(chat, |desktop, chat, change: &NativeBindingChanged, cx| {
                if desktop.chats[desktop.active] == chat
                    && desktop.sidebar.history.source == Some(change.0)
                    && desktop.sidebar.mode == crate::left_panel::Mode::History
                {
                    desktop.refresh_sidebar(true, cx);
                }
            }),
        ]
    }

    fn add_chat(&mut self, chat: Entity<Chat>, cx: &mut Context<Self>) {
        self.chat_subscriptions.push(Self::watch_chat(&chat, cx));
        self.chat_navigation.push(navigation::History::default());
        self.chats.push(chat);
    }

    fn open_chat_for_current_harness(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use morpheus::session::native_history::Source;
        let chat = self.chats[self.active].read(cx);
        if let Some(station) = chat.station_id().map(str::to_owned) {
            self.open_station_chat(&station, None, window, cx);
        } else if let Some(source) = Source::for_session_id(chat.session_id()) {
            let workspace = std::path::PathBuf::from(chat.cwd());
            if let Err(error) = self.open_native_draft(source, &workspace, window, cx) {
                self.toast_active(
                    Toast::new(error, toast::ToastVariant::Error).title("New session"),
                    cx,
                );
            }
        } else {
            self.open_chat(window, cx);
        }
    }

    fn open_station_chat(
        &mut self,
        station: &str,
        session: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if station == morpheus::station::LOCAL {
            self.open_chat(window, cx);
            return;
        }
        let config = self.config.clone();
        let chat = cx.new(|cx| Chat::new_station(config, station.to_owned(), session, cx));
        self.add_chat(chat, cx);
        self.activate(self.chats.len() - 1, window, cx);
    }

    fn open_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chat = cx.new(|cx| Chat::new(self.config.clone(), cx));
        self.add_chat(chat, cx);
        self.activate(self.chats.len() - 1, window, cx);
    }

    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.active != index
            && let Some(chat) = self.chats.get(self.active)
        {
            #[cfg(feature = "speak")]
            chat.update(cx, Chat::leave_speech);
            chat.update(cx, Chat::leave_voice);
        }
        self.close_wallpaper(window, cx);
        self.active = index;
        if self.chats[index].read(cx).station_id().is_some()
            && self.sidebar.mode == crate::left_panel::Mode::Explorer
        {
            self.sidebar.mode = crate::left_panel::Mode::History;
            self.sidebar.explorer.watcher = None;
            self.explorer_menu = None;
        }
        self.sidebar.history.source = morpheus::session::native_history::Source::for_session_id(
            self.chats[index].read(cx).session_id(),
        );
        self.sidebar.history.notice = None;
        self.chat_navigation[index].return_to_chat();
        self.leave_issues(cx);
        self.route = None;
        self.dialog = None;
        self.explorer_menu = None;
        self.tab_scroll.scroll_to_item(index);
        self.chats[index]
            .read(cx)
            .prompt_focus_handle(cx)
            .focus(window, cx);
        self.refresh_sidebar(true, cx);
        cx.notify();
    }

    fn chat_index(&self, id: EntityId) -> Option<usize> {
        self.chats.iter().position(|chat| chat.entity_id() == id)
    }

    fn close_chat(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.chats.remove(index);
        drop(self.chat_subscriptions.remove(index));
        self.chat_navigation.remove(index);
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
