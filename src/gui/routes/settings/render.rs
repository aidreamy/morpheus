use gpui::{
    AnyElement, Context, Div, ElementId, FontWeight, Modifiers, Stateful, Window, deferred, div,
    prelude::*, px,
};

use super::{
    CATEGORIES, Collection, Dialog, DialogBody, Editor, Effects, Settings,
    catalog::{Control, Setting},
};
use crate::{
    keymap::Cancel,
    routes::{ROUTE_INSET, route_title},
    theme::{self, Theme},
    ui::{button, header_divider},
};

impl Render for Settings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let narrow = window.viewport_size().width < px(700.);
        let query = self.search.read(cx).value().trim().to_lowercase();
        let searching = !query.is_empty();
        let categories: Vec<_> = CATEGORIES
            .iter()
            .copied()
            .filter_map(|category| {
                let matches = category
                    .settings()
                    .iter()
                    .filter(|setting| setting.matches(category, &query))
                    .collect::<Vec<_>>();
                ((!searching && self.category == category) || (searching && !matches.is_empty()))
                    .then_some((category, matches))
            })
            .collect();
        if categories.iter().any(|(_, settings)| {
            settings
                .iter()
                .any(|setting| matches!(setting.control, Control::Edit(Editor::GitHubAccount)))
        }) {
            self.check_github_account(cx);
        }
        let tabbable = self.dialog.is_none();

        let nav = div()
            .id("settings-categories")
            .relative()
            .flex()
            .flex_shrink_0()
            .gap(px(4.))
            .p(px(12.))
            .pt(ROUTE_INSET)
            .bg(theme.canvas)
            .child(route_title("Settings"))
            .when(narrow, |nav| {
                nav.flex_wrap().border_b_1().border_color(theme.border)
            })
            .when(!narrow, |nav| {
                nav.flex_col()
                    .w(px(196.))
                    .pt(px(22.))
                    .border_r_1()
                    .border_color(theme.border)
                    .overflow_y_scroll()
            })
            .children(CATEGORIES.iter().copied().map(|category| {
                let active = !searching && self.category == category;
                div()
                    .id(category.title())
                    .when(tabbable, |tab| tab.tab_index(0))
                    .focus(move |style| style.bg(theme.focus))
                    .cursor_pointer()
                    .rounded(px(6.))
                    .px(px(10.))
                    .py(px(if narrow { 5. } else { 8. }))
                    .text_size(px(13.))
                    .text_color(if active { theme.text } else { theme.muted })
                    .hover(move |style| style.bg(theme.hover).text_color(theme.text))
                    .when(active, |tab| {
                        tab.bg(theme.selected).font_weight(FontWeight::MEDIUM)
                    })
                    .child(category.title())
                    .on_click(cx.listener(move |this, _, _, cx| this.set_category(category, cx)))
            }));

        let navigation = div()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(narrow, |page| page.flex_col())
            .child(nav)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(if narrow { 18. } else { 32. }))
                            .py(px(if narrow { 12. } else { 18. }))
                            .relative()
                            .child(header_divider(&theme))
                            .child(
                                div().flex().items_center().gap(px(8.)).w_full().max_w(px(760.)).mx(gpui::auto())
                                    .child(div().flex().flex_col().flex_1().min_w_0().overflow_hidden().child(self.search.clone()))
                                    .when(searching, |bar| bar.child(
                                        action(&theme, "clear-settings-search", "Clear", tabbable).on_click(
                                            cx.listener(|this, _, window, cx| {
                                                this.search.update(cx, |field, cx| field.clear_field(cx));
                                                this.focus(window, cx);
                                            }),
                                        ),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .id("settings-scroll")
                            .flex_1()
                            .min_h_0()
                            .min_w_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .child(
                                div().w_full().px(px(if narrow { 18. } else { 32. })).py(px(24.)).child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .gap(px(28.))
                                        .w_full()
                                        .max_w(px(760.))
                                        .mx(gpui::auto())
                                        .children(self.feedback.clone().map(|message| error(&theme, message)))
                                        .when(categories.is_empty(), |body| {
                                            body.child(
                                                div().flex().flex_col().gap(px(6.))
                                                    .child(heading("No matching settings"))
                                                    .child(detail(&theme, "Try another setting name or select a category.")),
                                            )
                                        })
                                        .children(categories.into_iter().map(|(category, settings)| {
                                            div()
                                                .flex()
                                                .flex_col()
                                                .gap(px(14.))
                                                .child(
                                                    div().flex().flex_col().gap(px(4.))
                                                        .child(heading(category.title()))
                                                        .child(detail(&theme, category.description())),
                                                )
                                                .children(settings.into_iter().map(|setting| {
                                                    self.setting(&theme, setting, tabbable, cx)
                                                }))
                                        })),
                                ),
                            ),
                    ),
            );

        div()
            .id("settings-page")
            .relative()
            .flex()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .bg(theme.canvas)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let key = &event.keystroke;
                if this.dialog.is_none()
                    && key.key == "f"
                    && key.modifiers == Modifiers::secondary_key(cx)
                {
                    this.focus(window, cx);
                    cx.stop_propagation();
                } else if key.modifiers == Modifiers::none()
                    && matches!(key.key.as_str(), "up" | "down")
                    && this.navigate_picker(key.key == "down", window, cx)
                {
                    cx.stop_propagation();
                } else if key.key == "tab"
                    && (key.modifiers == Modifiers::none()
                        || key.modifiers
                            == Modifiers {
                                shift: true,
                                ..Modifiers::none()
                            })
                {
                    if key.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    this.reveal_focused_field(window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                if this.dialog.is_some() {
                    this.close_editor(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .child(navigation)
            .children(
                self.dialog
                    .as_ref()
                    .map(|dialog| deferred(self.render_dialog(dialog, &theme, window, cx))),
            )
    }
}

impl Settings {
    fn setting(
        &self,
        theme: &Theme,
        setting: &Setting,
        tabbable: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = *theme;
        let mut collection = None;
        let control = match setting.control {
            Control::Toggle { value, set } => {
                let enabled = value(&self.setup);
                toggle(&theme, "toggle", enabled, tabbable)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.save(
                            |setup| {
                                #[cfg(feature = "listen")]
                                let before_noise = setup.stt.noise_filter;
                                set(setup, !enabled);
                                Ok(Effects {
                                    #[cfg(feature = "listen")]
                                    restart_stt: before_noise != setup.stt.noise_filter,
                                    ..Effects::default()
                                })
                            },
                            cx,
                        );
                    }))
                    .into_any_element()
            }
            Control::Edit(editor) => action(
                &theme,
                "edit",
                editor.action_label(&self.setup, self.github_account_configured),
                tabbable,
            )
            .on_click(cx.listener(move |this, _, window, cx| this.open(editor, window, cx)))
            .into_any_element(),
            Control::List(list) => {
                collection = Some(list);
                self.add_button(&theme, list, tabbable, cx)
                    .into_any_element()
            }
            Control::GitHubApproval => {
                use morpheus::setup::GitHubApprovalMode;
                let mode = self.setup.github.approval_mode;
                let always_ask = mode == GitHubApprovalMode::AlwaysAsk;
                if !always_ask {
                    collection = Some(Collection::GitHubAllowlist);
                }
                toggle(&theme, "github-approval", always_ask, tabbable)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.save(
                            |setup| {
                                if setup.github.approval_mode != mode {
                                    return Err("The approval policy changed. Try again.".into());
                                }
                                setup.github.approval_mode = if always_ask {
                                    GitHubApprovalMode::AskUnlessAllowlisted
                                } else {
                                    GitHubApprovalMode::AlwaysAsk
                                };
                                Ok(Effects::default())
                            },
                            cx,
                        );
                    }))
                    .into_any_element()
            }
            Control::Hooks {
                collection: hooks,
                set,
            } => {
                let Collection::Hooks(event) = hooks else {
                    unreachable!()
                };
                let enabled = self.setup.hooks.is_event_enabled(event);
                if enabled {
                    collection = Some(hooks);
                }
                toggle(&theme, "toggle", enabled, tabbable)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.save(
                            |setup| {
                                set(setup, !enabled);
                                Ok(Effects::default())
                            },
                            cx,
                        );
                    }))
                    .into_any_element()
            }
        };

        let value = match setting.control {
            Control::Edit(editor) => Some(editor.value(&self.setup)),
            _ => None,
        };

        div()
            .id(setting.title)
            .w_full()
            .min_w_0()
            .rounded(px(10.))
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(12.))
                    .p(px(14.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .flex_1()
                            .min_w_0()
                            .child(label(setting.title))
                            .child(detail(&theme, setting.description))
                            .children(value.map(|value| {
                                div().truncate().text_size(px(13.)).pt(px(4.)).child(value)
                            })),
                    )
                    .child(control),
            )
            .children(
                collection.map(|list| {
                    self.render_collection(&theme, setting.control, list, tabbable, cx)
                }),
            )
    }

    fn add_button(
        &self,
        theme: &Theme,
        list: Collection,
        tabbable: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        action(theme, "add", format!("+ Add {}", list.noun()), tabbable).on_click(cx.listener(
            move |this, _, window, cx| {
                this.open(Editor::Record(list, None), window, cx);
            },
        ))
    }

    fn render_collection(
        &self,
        theme: &Theme,
        control: Control,
        list: Collection,
        tabbable: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = *theme;
        let entries = list.entries(&self.setup);
        let count = entries.len();
        let add_below = matches!(control, Control::Hooks { .. } | Control::GitHubApproval);
        let empty_text = (count == 0).then(|| list.empty_text()).flatten();
        div()
            .children(
                empty_text.map(|text| div().px(px(14.)).pb(px(14.)).child(detail(&theme, text))),
            )
            .children(entries.into_iter().enumerate().map(|(index, entry)| {
                div()
                    .id(index)
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(110.))
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(label(entry.title).truncate())
                            .when(!entry.description.is_empty(), |row| {
                                row.child(detail(&theme, entry.description).truncate())
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(4.))
                            .children(entry.enabled.map(|enabled| {
                                toggle(&theme, "enabled", enabled, tabbable).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.set_enabled(list, index, !enabled, cx)
                                    },
                                ))
                            }))
                            .when(list == Collection::Models && index > 0, |row| {
                                row.child(action(&theme, "up", "↑", tabbable).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.move_model(index, index - 1, cx)
                                    }),
                                ))
                            })
                            .when(list == Collection::Models && index + 1 < count, |row| {
                                row.child(action(&theme, "down", "↓", tabbable).on_click(
                                    cx.listener(move |this, _, _, cx| {
                                        this.move_model(index, index + 1, cx)
                                    }),
                                ))
                            })
                            .when(list.can_edit(), |row| {
                                row.child(action(&theme, "edit", "Edit", tabbable).on_click(
                                    cx.listener(move |this, _, window, cx| {
                                        this.open(Editor::Record(list, Some(index)), window, cx)
                                    }),
                                ))
                            })
                            .child(action(&theme, "remove", "Remove", tabbable).on_click(
                                cx.listener(move |this, _, window, cx| {
                                    this.open(Editor::Remove(list, index), window, cx)
                                }),
                            )),
                    )
            }))
            .when(add_below, |body| {
                body.child(
                    div()
                        .px(px(14.))
                        .pb(px(12.))
                        .flex()
                        .child(self.add_button(&theme, list, tabbable, cx)),
                )
            })
    }

    fn render_dialog(
        &self,
        dialog: &Dialog,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = *theme;
        let compact = window.viewport_size().height < px(500.);
        let picker = matches!(dialog.body, DialogBody::Picker(_));
        let account = matches!(dialog.body, DialogBody::GitHubAccount(_));
        let confirm = matches!(dialog.body, DialogBody::Confirm(_));
        let body: AnyElement = match &dialog.body {
            DialogBody::Fields(fields) => div()
                .id("settings-fields")
                .flex()
                .flex_col()
                .gap(px(if compact { 8. } else { 12. }))
                .px(px(20.))
                .py(px(4.))
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&dialog.scroll)
                .children(fields.iter().map(|(caption, field)| {
                    div()
                        .flex()
                        .flex_col()
                        .flex_shrink_0()
                        .gap(px(5.))
                        .when(compact, |row| row.flex_row().items_center().gap(px(12.)))
                        .child(
                            label(*caption)
                                .when(compact, |label| label.w(px(115.)).flex_shrink_0()),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .min_w_0()
                                .when(compact, |input| input.flex_1())
                                .child(field.clone()),
                        )
                }))
                .into_any_element(),
            DialogBody::GitHubAccount(account) => account
                .render(&theme, &dialog.scroll, cx)
                .into_any_element(),
            DialogBody::Confirm(message) => detail(&theme, message.clone())
                .px(px(20.))
                .into_any_element(),
            DialogBody::Picker(picker) => {
                let query = picker.filter.read(cx).value().trim().to_lowercase();
                let matches: Vec<_> = picker.matches(&query).collect();
                div()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .gap(px(8.))
                    .px(px(20.))
                    .child(picker.filter.clone())
                    .when(matches.is_empty(), |panel| {
                        panel.child(
                            detail(
                                &theme,
                                if picker.loading {
                                    "Loading models…"
                                } else if picker.choices.is_empty() {
                                    "No models available. Configure a provider and try again."
                                } else {
                                    "No matching choices."
                                },
                            )
                            .py(px(12.)),
                        )
                    })
                    .when(!matches.is_empty(), |panel| {
                        panel.child(
                            div()
                                .id("settings-choices")
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .min_h_0()
                                .max_h(px(340.))
                                .overflow_y_scroll()
                                .track_scroll(&dialog.scroll)
                                .children(matches.into_iter().enumerate().map(
                                    |(index, choice)| {
                                        let current =
                                            dialog.editor.is_current(choice, &dialog.initial);
                                        let selected = picker.selected == Some(index);
                                        let choice = choice.clone();
                                        div()
                                            .id(index)
                                            .flex_shrink_0()
                                            .flex()
                                            .items_center()
                                            .gap(px(12.))
                                            .when(selected, |row| row.bg(theme.selected))
                                            .rounded(px(6.))
                                            .px(px(10.))
                                            .py(px(6.))
                                            .hover(move |style| style.bg(theme.hover))
                                            .cursor_pointer()
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .child(
                                                        label(choice.label().to_owned()).truncate(),
                                                    )
                                                    .child(
                                                        detail(&theme, choice.detail()).truncate(),
                                                    ),
                                            )
                                            .when(current, |row| {
                                                row.child(detail(&theme, "Current"))
                                            })
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.submit(Some(choice.clone()), window, cx);
                                            }))
                                    },
                                )),
                        )
                    })
                    .into_any_element()
            }
        };

        div()
            .id("settings-overlay")
            .track_focus(&dialog.focus)
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .px(px(14.))
            .bg(theme.scrim)
            .child(
                div()
                    .id("settings-editor")
                    .flex()
                    .flex_col()
                    .gap(px(11.))
                    .w_full()
                    .max_w(px(500.))
                    .max_h(window.viewport_size().height - px(116.))
                    .rounded(px(12.))
                    .border_1()
                    .border_color(theme.menu_border)
                    .bg(theme.menu)
                    .shadow_md()
                    .block_mouse_except_scroll()
                    .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                        this.close_editor(window, cx);
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(20.))
                            .pt(px(16.))
                            .child(label(dialog.editor.title()).text_size(px(17.))),
                    )
                    .child(body)
                    .children(
                        dialog
                            .error
                            .clone()
                            .map(|message| div().px(px(20.)).child(error(&theme, message))),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .px(px(20.))
                            .pb(px(14.))
                            .flex_shrink_0()
                            .child(
                                action(
                                    &theme,
                                    "cancel",
                                    if picker || account { "Close" } else { "Cancel" },
                                    true,
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.close_editor(window, cx)
                                    }),
                                ),
                            )
                            .when(!picker && !account, |footer| {
                                footer.child(
                                    primary_action(&theme, if confirm { "Remove" } else { "Save" })
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.submit(None, window, cx)
                                        })),
                                )
                            }),
                    ),
            )
    }
}

fn heading(text: &'static str) -> Div {
    div()
        .text_size(px(23.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

fn label(text: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .child(text.into())
}

pub(super) fn detail(theme: &Theme, text: impl Into<gpui::SharedString>) -> Div {
    div()
        .text_color(theme.muted)
        .text_size(px(13.))
        .line_height(px(18.))
        .child(text.into())
}

fn error(theme: &Theme, text: String) -> Div {
    div()
        .rounded(px(6.))
        .border_1()
        .border_color(theme.menu_border)
        .bg(theme.error_surface)
        .px(px(10.))
        .py(px(8.))
        .text_color(theme.error)
        .text_size(px(13.))
        .child(text)
}

fn action(
    theme: &Theme,
    id: impl Into<ElementId>,
    text: impl Into<gpui::SharedString>,
    tabbable: bool,
) -> Stateful<Div> {
    let theme = *theme;
    button(&theme, id, text)
        .border_1()
        .border_color(theme.menu_border)
        .when(tabbable, |button| button.tab_index(0))
        .focus(move |style| style.border_color(theme.muted))
}

fn primary_action(theme: &Theme, text: &'static str) -> Stateful<Div> {
    let theme = *theme;
    div()
        .id("save")
        .tab_index(0)
        .flex_shrink_0()
        .px(px(12.))
        .py(px(7.))
        .rounded(px(6.))
        .text_size(px(13.))
        .text_color(theme.canvas)
        .bg(theme.text)
        .cursor_pointer()
        .hover(move |style| style.bg(theme.text.opacity(0.86)))
        .focus(move |style| style.bg(theme.muted))
        .child(text)
}

fn toggle(theme: &Theme, id: &'static str, enabled: bool, tabbable: bool) -> Stateful<Div> {
    let theme = *theme;
    div()
        .id(id)
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(8.))
        .px(px(2.))
        .py(px(2.))
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(if enabled { theme.text } else { theme.muted })
        .hover(move |style| style.bg(theme.hover))
        .when(tabbable, |toggle| toggle.tab_index(0))
        .focus(move |style| style.bg(theme.focus))
        .child(
            div()
                .text_align(gpui::TextAlign::Right)
                .w(px(20.))
                .child(if enabled { "On" } else { "Off" }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .w(px(34.))
                .h(px(19.))
                .rounded_full()
                .border_1()
                .border_color(theme.menu_border)
                .px(px(2.))
                .bg(if enabled { theme.text } else { theme.action })
                .when(enabled, |track| track.justify_end())
                .child(div().size(px(13.)).rounded_full().bg(if enabled {
                    theme.canvas
                } else {
                    theme.muted
                })),
        )
}
