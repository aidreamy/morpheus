use gpui::{Context, Entity, div, prelude::*, px};
use morpheus_tools::question::types::{AnswerItem, QuestionItem};

use super::Chat;
use crate::{component::prompt::Prompt, theme::Theme, ui::button};

pub(super) struct Form {
    pub(super) id: u64,
    questions: Vec<QuestionItem>,
    fields: Vec<Entity<Prompt>>,
    selected: Vec<Vec<usize>>,
    feedback: bool,
}

impl Form {
    pub(super) fn new(id: u64, questions: Vec<QuestionItem>, cx: &mut Context<Chat>) -> Self {
        let fields: Vec<Entity<Prompt>> = questions
            .iter()
            .map(|question| {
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
                    let mut field = Prompt::field(placeholder, String::new(), false, cx);
                    field.set_tab_focus(true);
                    field
                })
            })
            .collect();
        for field in &fields {
            cx.observe(field, |_, _, cx| cx.notify()).detach();
        }
        let selected = vec![Vec::new(); questions.len()];
        Self {
            id,
            questions,
            fields,
            selected,
            feedback: false,
        }
    }

    fn answers(&self, cx: &gpui::App) -> Option<Vec<AnswerItem>> {
        self.questions
            .iter()
            .enumerate()
            .map(|(i, q)| build_answer(q, &self.selected[i], self.fields[i].read(cx).value()))
            .collect()
    }
}

fn build_answer(q: &QuestionItem, choices: &[usize], custom: &str) -> Option<AnswerItem> {
    let custom = custom.trim();
    let options = q.options.as_deref().unwrap_or_default();
    let mut selected: Vec<String> = choices
        .iter()
        .filter_map(|&n| options.get(n).map(|option| option.label.clone()))
        .collect();
    let answer = if options.is_empty() {
        (!custom.is_empty()).then(|| custom.to_owned())
    } else {
        if !custom.is_empty() {
            if !q.multi_select {
                selected.clear();
            }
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
        if !form.questions[question].multi_select {
            form.fields[question].update(cx, Prompt::clear_field);
        }
        form.feedback = false;
        cx.notify();
    }

    fn answer_questions(&mut self, id: u64, cancel: bool, cx: &mut Context<Self>) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let Some(form) = turn.question.as_mut().filter(|form| form.id == id) else {
            return;
        };
        let result = if cancel {
            Err("User cancelled the questions.".into())
        } else if let Some(answers) = form.answers(cx) {
            Ok(answers)
        } else {
            form.feedback = true;
            cx.notify();
            return;
        };
        turn.question = None;
        let _ = turn.answer.send(result);
        cx.notify();
    }
}

pub(super) fn render(theme: &Theme, form: &Form, cx: &mut Context<Chat>) -> impl IntoElement {
    let id = form.id;
    div()
        .id("question-form")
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
        .children(form.questions.iter().enumerate().map(|(i, question)| {
            let options = question.options.as_deref().unwrap_or_default();
            let custom = form.fields[i].read(cx).value().trim().is_empty();
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .children(
                    question
                        .header
                        .as_ref()
                        .map(|header| div().text_color(theme.muted).child(header.clone())),
                )
                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(format!(
                    "{}{}",
                    question.question,
                    if question.required { "" } else { " (optional)" }
                )))
                .children(
                    question
                        .purpose
                        .as_ref()
                        .map(|purpose| div().text_color(theme.muted).child(purpose.clone())),
                )
                .children(options.iter().enumerate().map(|(n, option)| {
                    let selected =
                        form.selected[i].contains(&n) && (custom || question.multi_select);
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
                .child(form.fields[i].clone())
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
            build_answer(&single, &[0], "custom")
                .unwrap()
                .selected
                .unwrap(),
            ["custom"]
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
            Some("yes")
        );
        let mut optional = text;
        optional.required = false;
        assert!(build_answer(&optional, &[], "").is_some());
    }
}
