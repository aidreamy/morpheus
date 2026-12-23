use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui::{Context, Entity, FocusHandle, Window, div, prelude::*, px};
use morpheus_tools::question::types::{AnswerItem, QuestionItem};

use super::{AttentionChanged, Chat};
use crate::{component::prompt::Prompt, theme::Theme, ui::button, util::selectable::Text};

pub(super) struct Form {
    pub(super) id: u64,
    questions: Vec<QuestionItem>,
    fields: Vec<Option<Entity<Prompt>>>,
    pub(super) focus: FocusHandle,
    first_choice_focus: Option<(usize, FocusHandle)>,
    pub(super) native: bool,
    selected: Vec<Vec<usize>>,
    feedback: bool,
    focus_pending: Cell<bool>,
}

impl Form {
    pub(super) fn new(id: u64, questions: Vec<QuestionItem>, cx: &mut Context<Chat>) -> Self {
        Self::with_custom_options(id, questions, None, cx)
    }

    pub(super) fn native(
        id: u64,
        questions: Vec<QuestionItem>,
        allow_custom: &[bool],
        cx: &mut Context<Chat>,
    ) -> Self {
        Self::with_custom_options(id, questions, Some(allow_custom), cx)
    }

    fn with_custom_options(
        id: u64,
        questions: Vec<QuestionItem>,
        allow_custom: Option<&[bool]>,
        cx: &mut Context<Chat>,
    ) -> Self {
        let fields: Vec<_> = questions
            .iter()
            .enumerate()
            .map(|(index, question)| {
                allow_custom
                    .is_none_or(|allowed| allowed.get(index) == Some(&true))
                    .then(|| {
                        cx.new(|cx| {
                            let placeholder = if question
                                .options
                                .as_ref()
                                .is_some_and(|options| !options.is_empty())
                            {
                                "Other response (optional)"
                            } else {
                                "Your answer"
                            };
                            let mut field = Prompt::multiline_field(placeholder, cx);
                            field.set_tab_focus(true);
                            field
                        })
                    })
            })
            .collect();
        for (index, field) in fields.iter().enumerate() {
            let Some(field) = field else { continue };
            let previous = Rc::new(RefCell::new(String::new()));
            cx.observe(field, move |chat, field, cx| {
                let value = field.read(cx).value().to_owned();
                let mut previous = previous.borrow_mut();
                if *previous != value {
                    *previous = value;
                    if let Some(form) = chat.turn.as_mut().and_then(|turn| turn.question.as_mut())
                        && form.id == id
                        && !form.questions[index].multi_select
                        && let Some(options) = form.questions[index].options.as_ref()
                        && !options.is_empty()
                    {
                        form.selected[index] = vec![options.len()];
                    }
                }
                cx.notify();
            })
            .detach();
        }
        let first_choice_focus = questions
            .iter()
            .position(|question| {
                question
                    .options
                    .as_ref()
                    .is_some_and(|options| !options.is_empty())
            })
            .map(|index| (index, cx.focus_handle().tab_stop(true)));
        let selected = vec![Vec::new(); questions.len()];
        Self {
            id,
            questions,
            fields,
            focus: cx.focus_handle(),
            first_choice_focus,
            native: allow_custom.is_some(),
            selected,
            feedback: false,
            focus_pending: Cell::new(true),
        }
    }

    pub(super) fn first_focus(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        self.focus_pending.set(false);
        self.fields
            .first()
            .and_then(Option::as_ref)
            .map(|field| field.read(cx).focus_handle(cx))
            .or_else(|| {
                self.first_choice_focus
                    .as_ref()
                    .map(|(_, focus)| focus.clone())
            })
            .or_else(|| {
                self.fields
                    .iter()
                    .flatten()
                    .next()
                    .map(|field| field.read(cx).focus_handle(cx))
            })
    }

    pub(super) fn has_focus(&self, window: &gpui::Window, cx: &gpui::App) -> bool {
        self.focus.contains_focused(window, cx)
    }

    pub(super) fn native_rejection(&self) -> Option<String> {
        self.native
            .then(|| self.questions.first())
            .flatten()
            .map(|question| morpheus::session::external::native_question_rejection(&question.id))
    }

    pub(super) fn focus_first(&self, window: &mut Window, cx: &mut gpui::App) {
        if let Some(focus) = self.first_focus(cx) {
            focus.focus(window, cx);
        }
    }

    fn answers(&self, cx: &gpui::App) -> Option<Vec<AnswerItem>> {
        self.questions
            .iter()
            .enumerate()
            .map(|(i, q)| {
                let custom = self.fields[i].as_ref().map(|field| field.read(cx).value());
                build_answer(q, &self.selected[i], custom.unwrap_or_default())
            })
            .collect()
    }
}

fn build_answer(q: &QuestionItem, choices: &[usize], custom: &str) -> Option<AnswerItem> {
    let options = q.options.as_deref().unwrap_or_default();
    let has_custom = !custom.trim().is_empty();
    let mut selected: Vec<String> = choices
        .iter()
        .filter_map(|&n| options.get(n).map(|option| option.label.clone()))
        .collect();
    let answer = if options.is_empty() {
        has_custom.then(|| custom.to_owned())
    } else {
        if has_custom && (q.multi_select || choices.contains(&options.len())) {
            selected.push(custom.to_owned());
        }
        None
    };
    if q.required && answer.is_none() && selected.is_empty() {
        return None;
    }
    Some(AnswerItem {
        id: q.id.clone(),
        answer,
        selected: (!selected.is_empty()).then_some(selected),
    })
}

impl Chat {
    fn choose_question_option(
        &mut self,
        id: u64,
        question: usize,
        option: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self
            .turn
            .as_mut()
            .and_then(|turn| turn.question.as_mut())
            .filter(|form| form.id == id)
        else {
            return;
        };
        let choices = &mut form.selected[question];
        if form.questions[question].multi_select {
            if let Some(index) = choices.iter().position(|value| *value == option) {
                choices.remove(index);
            } else {
                choices.push(option);
            }
        } else {
            choices.clear();
            choices.push(option);
        }
        form.feedback = false;
        cx.notify();
    }

    fn answer_questions(&mut self, id: u64, cancel: bool, cx: &mut Context<Self>) {
        let remote = self.station_id().is_some();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Some(form) = turn.question.as_mut().filter(|form| form.id == id) else {
            return;
        };
        let result = if cancel {
            Err(form
                .native_rejection()
                .unwrap_or_else(|| "User cancelled the questions.".into()))
        } else if let Some(answers) = form.answers(cx) {
            Ok(answers)
        } else {
            form.feedback = true;
            cx.notify();
            return;
        };
        if remote {
            self.station_questions(result, cx);
            return;
        }
        let stop_local_turn = cancel && !form.native;
        let answer = turn.answer.clone();
        turn.question = None;
        cx.emit(AttentionChanged);
        if stop_local_turn {
            self.stop(cx);
        }
        let _ = answer.send(result);
        cx.notify();
    }
}

pub(super) fn render(
    theme: &Theme,
    form: &mut Form,
    window: &mut Window,
    focus_prompt: bool,
    cx: &mut Context<Chat>,
) -> gpui::Stateful<gpui::Div> {
    if form.focus_pending.get() && focus_prompt {
        form.focus_first(window, cx);
    }
    let id = form.id;
    div()
        .id("question-form")
        .track_focus(&form.focus)
        .w_full()
        .min_h_0()
        .max_h(px(360.))
        .overflow_y_scroll()
        .mb(px(8.))
        .p(px(12.))
        .rounded(px(12.))
        .border_1()
        .border_color(theme.menu_border)
        .bg(theme.menu)
        .flex()
        .flex_col()
        .gap(px(12.))
        .on_mouse_down(
            gpui::MouseButton::Left,
            cx.listener(move |chat, _, _, _| {
                if let Some(form) = chat
                    .turn
                    .as_ref()
                    .and_then(|turn| turn.question.as_ref())
                    .filter(|form| form.id == id)
                {
                    form.focus_pending.set(false);
                }
            }),
        )
        .on_key_down(|event, window, cx| crate::routes::handle_tab(event, window, cx))
        .children(form.questions.iter().enumerate().map(|(i, question)| {
            let options = question.options.as_deref().unwrap_or_default();
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .children(question.header.as_ref().map(|header| {
                    div().text_color(theme.muted).child(Text::new(
                        theme,
                        ("question-header", i),
                        header.clone(),
                    ))
                }))
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(Text::new(
                            theme,
                            ("question-title", i),
                            format!(
                                "{}{}",
                                question.question,
                                if question.required { "" } else { " (optional)" }
                            ),
                        )),
                )
                .children(question.purpose.as_ref().map(|purpose| {
                    div().text_color(theme.muted).child(Text::new(
                        theme,
                        ("question-purpose", i),
                        purpose.clone(),
                    ))
                }))
                .children(options.iter().enumerate().map(|(n, option)| {
                    let selected = form.selected[i].contains(&n);
                    button(
                        theme,
                        ("question-choice", i * 1000 + n),
                        format!(
                            "{} {}{}",
                            if selected { "●" } else { "○" },
                            option.label,
                            if question.recommended.as_deref() == Some(&option.label) {
                                " (Recommended)"
                            } else {
                                ""
                            }
                        ),
                    )
                    .when_some(
                        form.first_choice_focus
                            .as_ref()
                            .filter(|(question, _)| *question == i && n == 0)
                            .map(|(_, focus)| focus.clone()),
                        |row, focus| row.track_focus(&focus),
                    )
                    .when(selected, |row| row.bg(theme.selected))
                    .on_click(
                        cx.listener(move |chat, _, _, cx| {
                            chat.choose_question_option(id, i, n, cx)
                        }),
                    )
                    .children(
                        option
                            .description
                            .as_ref()
                            .map(|text| div().text_color(theme.muted).child(text.clone())),
                    )
                }))
                .children(
                    (form.fields[i].is_some() && !options.is_empty() && !question.multi_select)
                        .then(|| {
                            let custom = form.selected[i].contains(&options.len());
                            let other = options.len();
                            button(
                                theme,
                                ("question-custom", i),
                                format!("{} Other", if custom { "●" } else { "○" }),
                            )
                            .when(custom, |row| row.bg(theme.selected))
                            .on_click(cx.listener(
                                move |chat, _, window, cx| {
                                    chat.choose_question_option(id, i, other, cx);
                                    if let Some(form) = chat
                                        .turn
                                        .as_ref()
                                        .and_then(|turn| turn.question.as_ref())
                                        .filter(|form| form.id == id)
                                    {
                                        if let Some(field) = &form.fields[i] {
                                            field.read(cx).focus_handle(cx).focus(window, cx);
                                        }
                                    }
                                },
                            ))
                        }),
                )
                .children(form.fields[i].clone())
        }))
        .children(form.feedback.then(|| {
            div()
                .text_color(theme.error)
                .child("Answer all required questions.")
        }))
        .child(
            div()
                .flex()
                .justify_end()
                .gap(px(8.))
                .child(
                    button(theme, "cancel-questions", "Cancel").on_click(cx.listener(
                        move |chat, _, window, cx| {
                            chat.answer_questions(id, true, cx);
                            chat.focus_prompt(window, cx);
                        },
                    )),
                )
                .child(
                    button(theme, "answer-questions", "Submit").on_click(cx.listener(
                        move |chat, _, window, cx| {
                            chat.answer_questions(id, false, cx);
                            if chat
                                .turn
                                .as_ref()
                                .is_none_or(|turn| turn.question.is_none())
                            {
                                chat.focus_prompt(window, cx);
                            }
                        },
                    )),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_and_encodes_choice_and_custom_answers() {
        let single = QuestionItem::single_choice("Choose?", &["A", "B"]);
        assert!(build_answer(&single, &[], "").is_none());
        assert_eq!(
            build_answer(&single, &[2], "custom")
                .unwrap()
                .selected
                .unwrap(),
            ["custom"]
        );
        assert_eq!(
            build_answer(&single, &[0], "saved draft")
                .unwrap()
                .selected
                .unwrap(),
            ["A"]
        );
        assert!(build_answer(&single, &[2], "  ").is_none());
        assert_eq!(
            build_answer(&single, &[2], " line 1\nline 2 ")
                .unwrap()
                .selected
                .unwrap(),
            [" line 1\nline 2 "]
        );
        let multi = QuestionItem::multi_choice("Choose?", &["A", "B"]);
        assert_eq!(
            build_answer(&multi, &[0, 1], "custom")
                .unwrap()
                .selected
                .unwrap(),
            ["A", "B", "custom"]
        );
        let text = QuestionItem::text("Why?");
        assert_eq!(
            build_answer(&text, &[], " yes ").unwrap().answer.as_deref(),
            Some(" yes ")
        );
        let mut optional = text;
        optional.required = false;
        assert!(build_answer(&optional, &[], "").is_some());
    }
}
