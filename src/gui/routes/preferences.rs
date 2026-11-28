use std::collections::HashSet;

use gpui::{Context, EventEmitter, FocusHandle, Window, prelude::*};
use morpheus::{
    setup::Setup,
    tools_config::{internal_tools, load_disabled_tools, save_disabled_tools},
};

use super::{Saved, button, content, message, row, section};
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

    pub(crate) fn focus(&self, window: &mut Window) {
        self.focus.focus(window);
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

    fn toggle_tool(&mut self, name: &str, cx: &mut Context<Self>) {
        let Self {
            setup,
            cwd,
            disabled,
            ..
        } = self;
        let mut next = Box::new(Setup::load());
        let global = next.tools.is_global();
        let mut names = load_disabled_tools(&next, cwd, global);
        if setup.tools.is_global() != global {
            *setup = next;
            *disabled = names;
            self.feedback = Some("The tool scope changed. Choose the tool again.".into());
            cx.notify();
            return;
        }
        if !names.remove(name) {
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
            .child(
                row(&theme, "Tool scope").child(
                    button(
                        &theme,
                        "tool-scope",
                        if setup.tools.is_global() {
                            "Global"
                        } else {
                            "Project"
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.change_scope(cx))),
                ),
            )
            .children(internal_tools().iter().filter_map(|&(name, details)| {
                if super::session::UNAVAILABLE_TOOLS.contains(&name) {
                    return None;
                }
                Some(
                    row(&theme, format!("{name} · {details}")).child(
                        button(
                            &theme,
                            name,
                            if disabled.contains(name) { "Off" } else { "On" },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_tool(name, cx))),
                    ),
                )
            }));

        content().track_focus(&self.focus).child(body)
    }
}
