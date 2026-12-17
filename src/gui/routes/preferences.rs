use std::collections::HashSet;

use gpui::{Context, EventEmitter, FocusHandle, Window, prelude::*};
use morpheus::{
    setup::Setup,
    tools_config::{
        internal_tools, load_disabled_tools, save_disabled_tools, try_load_disabled_tools,
    },
};

use super::{Saved, activate, button, content, handle_tab, message, row, section, titled_section};
use crate::theme;

pub(crate) struct Preferences {
    focus: FocusHandle,
    setup: Box<Setup>,
    cwd: String,
    disabled: HashSet<String>,
    feedback: Option<String>,
}

impl EventEmitter<Saved> for Preferences {}

impl Preferences {
    pub(crate) fn new(cwd: String, cx: &mut Context<Self>) -> Self {
        let setup = Box::new(Setup::load());
        let disabled = load_disabled_tools(&setup, &cwd, setup.tools.is_global());
        Self {
            focus: cx.focus_handle(),
            setup,
            cwd,
            disabled,
            feedback: None,
        }
    }

    pub(crate) fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.focus.clone()
    }

    fn change_scope(&mut self, cx: &mut Context<Self>) {
        let Self {
            setup,
            cwd,
            disabled,
            ..
        } = self;
        let mut next = Box::new(Setup::load());
        let scope = if setup.tools.is_global() {
            "project"
        } else {
            "global"
        };
        next.tools.scope = scope.into();
        if next.save() {
            *disabled = load_disabled_tools(&next, cwd, next.tools.is_global());
            *setup = next;
            self.feedback = Some("Tool scope saved.".into());
            cx.emit(Saved::default());
        } else {
            self.feedback = Some("Could not save tool scope.".into());
        }
        cx.notify();
    }

    /// Apply the row's INTENDED state (enabled/disabled), not a blind toggle:
    /// the button label the user clicked is the source of truth, while the
    /// disabled set is re-read so unrelated changes are preserved.
    fn toggle_tool(&mut self, name: &str, enabled: bool, cx: &mut Context<Self>) {
        let Self {
            setup,
            cwd,
            disabled,
            ..
        } = self;
        let mut next = Box::new(Setup::load());
        let global = next.tools.is_global();
        let mut names = match try_load_disabled_tools(&next, cwd, global) {
            Ok(names) => names,
            Err(error) => {
                // Never write over a file we could not read.
                self.feedback = Some(format!("Could not read tools: {error}"));
                cx.notify();
                return;
            }
        };
        if setup.tools.is_global() != global {
            *setup = next;
            *disabled = names;
            self.feedback = Some("The tool scope changed. Choose the tool again.".into());
            cx.notify();
            return;
        }
        if enabled {
            names.remove(name);
        } else {
            names.insert(name.into());
        }
        match save_disabled_tools(&mut next, &names, cwd, global) {
            Ok(()) => {
                *disabled = names;
                *setup = next;
                self.feedback = None;
                cx.emit(Saved::default());
            }
            Err(error) => self.feedback = Some(format!("Could not save tools: {error}")),
        }
        cx.notify();
    }
}

impl Render for Preferences {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = *theme::current(cx);
        let body = section().children(self.feedback.clone().map(|text| message(&theme, text)));
        let Self {
            setup, disabled, ..
        } = self;
        let body = body
            .child(row(&theme, "Tool scope").child(activate(
                cx,
                button(
                    &theme,
                    "tool-scope",
                    if setup.tools.is_global() {
                        "Global"
                    } else {
                        "Project"
                    },
                ),
                |this, cx| this.change_scope(cx),
            )))
            .children(internal_tools().iter().filter_map(|&(name, details)| {
                if super::session::UNAVAILABLE_TOOLS.contains(&name) {
                    return None;
                }
                let enabled = disabled.contains(name);
                Some(row(&theme, format!("{name} · {details}")).child(activate(
                    cx,
                    button(&theme, name, if enabled { "Off" } else { "On" }),
                    move |this, cx| this.toggle_tool(name, enabled, cx),
                )))
            }));

        content()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, window, cx| {
                handle_tab(event, window, cx);
            }))
            .child(titled_section("Tools", body))
    }
}
