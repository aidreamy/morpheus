pub(crate) mod dashboard;
pub(crate) mod explorer_menu;
pub(crate) mod file_explorer;
pub(crate) mod sessions;

use gpui::{
    AnyView, App, Div, ElementId, FocusHandle, FontWeight, Modifiers, Pixels, SharedString,
    Stateful, Task, Window, div, prelude::*, px,
};

use crate::{
    app::Desktop,
    keymap::Cancel,
    theme::Theme,
    ui::{self, panel},
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Mode {
    #[default]
    History,
    Explorer,
    Dashboard,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::History => "History",
            Self::Explorer => "Files",
            Self::Dashboard => "Usage",
        }
    }

    fn title(self) -> &'static str {
        match self {
            Self::History => "Session history",
            Self::Explorer => "Project explorer",
            Self::Dashboard => "Usage dashboard",
        }
    }
}

pub(crate) struct LeftPanel {
    mode_focus: [FocusHandle; 3],
    pub(crate) mode: Mode,
    pub(crate) visible: bool,
    pub(crate) width: Pixels,
    pub(crate) history: sessions::History,
    pub(crate) explorer: file_explorer::Explorer,
    pub(crate) dashboard: dashboard::Dashboard,
    pub(crate) refresh: Option<Task<()>>,
}

impl LeftPanel {
    pub(crate) fn new(cx: &App) -> Self {
        Self {
            mode_focus: std::array::from_fn(|_| cx.focus_handle().tab_stop(true)),
            mode: Mode::default(),
            visible: false,
            width: px(264.),
            history: sessions::History::default(),
            explorer: file_explorer::Explorer::default(),
            dashboard: dashboard::Dashboard::default(),
            refresh: None,
        }
    }

    pub(crate) fn focus_mode(&self, window: &mut Window, cx: &mut gpui::App) {
        self.mode_focus[self.mode as usize].focus(window, cx);
    }

    pub(crate) fn render(
        &self,
        theme: Theme,
        width: Pixels,
        chat_id: &str,
        cwd: &str,
        opened: Vec<String>,
        cx: &mut Context<Desktop>,
    ) -> Div {
        let history_source = (self.mode == Mode::History)
            .then_some(self.history.source)
            .flatten();
        let is_history = self.mode == Mode::History;
        let body = match self.mode {
            Mode::History => self.history.render(theme, chat_id, opened, cx),
            Mode::Explorer => self.explorer.render(theme, width, cwd, cx),
            Mode::Dashboard => self.dashboard.render(theme, chat_id, cx),
        };
        div()
            .relative()
            .w(width)
            .flex()
            .flex_col()
            .flex_shrink_0()
            .min_h_0()
            .pr(px(5.))
            .bg(theme.panel)
            .on_key_down(
                cx.listener(move |desktop, event: &gpui::KeyDownEvent, window, cx| {
                    if is_history
                        && event.keystroke.key == "tab"
                        && event.keystroke.modifiers == Modifiers::none()
                        && desktop.cycle_history_source(cx)
                    {
                        cx.stop_propagation();
                    } else {
                        crate::routes::handle_tab(event, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(|desktop, _: &Cancel, window, cx| {
                desktop.focus_chat(window, cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .gap(px(2.))
                    .mx(px(8.))
                    .mt(px(10.))
                    .p(px(3.))
                    .rounded(px(8.))
                    .bg(theme.menu)
                    .children(
                        [Mode::History, Mode::Explorer, Mode::Dashboard].map(|mode| {
                            segment(
                                theme,
                                ("left-mode", mode as usize),
                                mode.label(),
                                self.mode == mode,
                            )
                            .track_focus(&self.mode_focus[mode as usize])
                            .on_click(cx.listener(
                                move |desktop, _, window, cx| {
                                    desktop.show_sidebar(mode, window, cx);
                                },
                            ))
                        }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .gap(px(3.))
                    .px(px(10.))
                    .pt(px(10.))
                    .pb(px(5.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(13.))
                            .child(if let Some(source) = history_source {
                                let agent = source.agent();
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(crate::component::agent_logo::display(
                                        &theme,
                                        agent,
                                        px(15.),
                                    ))
                                    .child(morpheus_agents::palette::display_name(agent))
                            } else {
                                div().child(self.mode.title())
                            }),
                    )
                    .child(
                        control(theme, "refresh-left-panel", "↻")
                            .tooltip(move |_, cx| tooltip(theme, "Refresh", cx))
                            .on_click(cx.listener(|desktop, _, _, cx| {
                                desktop.refresh_sidebar(true, cx);
                            })),
                    ),
            )
            .child(body)
            .child(panel::divider(
                &theme,
                panel::Side::Left,
                cx.listener(|desktop, width, _, cx| desktop.resize_sidebar(*width, cx)),
            ))
    }
}

fn segment(
    theme: Theme,
    id: impl Into<ElementId>,
    label: &'static str,
    active: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .flex_1()
        .min_w_0()
        .py(px(5.))
        .rounded(px(5.))
        .text_center()
        .text_size(px(11.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if active { theme.text } else { theme.muted })
        .when(active, |button| button.bg(theme.selected))
        .when(!active, |button| {
            button.hover(move |style| style.bg(theme.hover))
        })
        .focus(move |style| style.border_color(theme.muted))
        .border_1()
        .border_color(gpui::transparent_black())
        .child(div().truncate().child(label))
}

fn control(theme: Theme, id: &'static str, text: &'static str) -> Stateful<Div> {
    ui::button(&theme, id, text)
        .px(px(6.))
        .py(px(3.))
        .bg(theme.panel)
        .text_size(px(11.))
        .text_color(theme.muted)
}

fn empty(theme: Theme, message: impl Into<SharedString>) -> Div {
    div()
        .px(px(12.))
        .py(px(8.))
        .text_size(px(12.))
        .text_color(theme.muted)
        .child(message.into())
}

pub(crate) fn tooltip(theme: Theme, message: impl Into<SharedString>, cx: &mut App) -> AnyView {
    let message = message.into();
    cx.new(|_| Tooltip { theme, message }).into()
}

struct Tooltip {
    theme: Theme,
    message: SharedString,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .max_w(px(360.))
            .rounded(px(5.))
            .bg(self.theme.menu)
            .border_1()
            .border_color(self.theme.menu_border)
            .text_color(self.theme.text)
            .text_size(px(11.))
            .child(self.message.clone())
    }
}
