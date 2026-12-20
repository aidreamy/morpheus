//! Pending questions belong to one native server turn and are never persisted.

use std::collections::{HashSet, VecDeque};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::time::Instant;

use crate::events::{NativeQuestion, NativeQuestionAnswer, SubagentEvent};

use super::api::is_session_id;
use super::http::Http;

const MAX_PENDING: usize = 16;
const MAX_QUESTIONS: usize = 16;
const MAX_OPTIONS: usize = 32;
const MAX_TEXT_BYTES: usize = 8 * 1024;
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug)]
pub struct Notice {
    id: String,
    questions: Option<Vec<NativeQuestion>>,
}

impl Notice {
    /// Keep the identity of malformed requests so they can still be rejected.
    pub(super) fn from_frame(properties: &Value) -> Option<Self> {
        let id = properties
            .get("id")
            .or_else(|| properties.get("requestID"))?
            .as_str()?;
        if id.len() > 128 || !is_session_id(id) {
            return None;
        }
        let questions = properties
            .get("questions")
            .and_then(|questions| {
                serde_json::from_value::<Vec<NativeQuestion>>(questions.clone()).ok()
            })
            .filter(|questions| is_valid_question_list(questions));
        Some(Self {
            id: id.into(),
            questions,
        })
    }
}

fn is_valid_question_list(questions: &[NativeQuestion]) -> bool {
    let mut total_bytes = 0;
    !questions.is_empty()
        && questions.len() <= MAX_QUESTIONS
        && questions.iter().all(|question| {
            total_bytes += question.question.len() + question.header.len();
            !question.question.trim().is_empty()
                && question.question.len() <= MAX_TEXT_BYTES
                && question.header.len() <= MAX_TEXT_BYTES
                && question.options.len() <= MAX_OPTIONS
                && (question.custom || !question.options.is_empty())
                && question.options.iter().all(|option| {
                    total_bytes += option.label.len() + option.description.len();
                    !option.label.trim().is_empty()
                        && option.label.len() <= MAX_TEXT_BYTES
                        && option.description.len() <= MAX_TEXT_BYTES
                })
                && total_bytes <= MAX_REQUEST_BYTES
        })
}

type Answers = Vec<Vec<String>>;

struct Pending {
    id: String,
    questions: Vec<NativeQuestion>,
}

struct Active {
    pending: Pending,
    answer: mpsc::UnboundedReceiver<Option<Answers>>,
    deadline: Instant,
}

pub(super) struct Queue {
    supported: bool,
    interactive: bool,
    active: Option<Active>,
    pending: VecDeque<Pending>,
}

impl Queue {
    pub(super) fn new(supported: bool, interactive: bool) -> Self {
        Self {
            supported,
            interactive,
            active: None,
            pending: VecDeque::new(),
        }
    }

    pub(super) fn invalid_request(&self) -> Result<(), String> {
        if self.supported {
            return Err("opencode: the server sent a question without a valid request id".into());
        }
        Ok(())
    }

    pub(super) async fn enqueue(&mut self, http: &Http, notice: Notice) -> Result<(), String> {
        if !self.supported
            || self
                .active
                .as_ref()
                .is_some_and(|active| active.pending.id == notice.id)
            || self.pending.iter().any(|pending| pending.id == notice.id)
        {
            return Ok(());
        }
        if let Some(questions) = notice.questions
            && self.interactive
            && self.pending.len() < MAX_PENDING
        {
            self.pending.push_back(Pending {
                id: notice.id,
                questions,
            });
            return Ok(());
        }
        reject(http, &notice.id).await
    }

    pub(super) async fn show_next(
        &mut self,
        http: &Http,
        events: &UnboundedSender<SubagentEvent>,
    ) -> Result<(), String> {
        while self.active.is_none() {
            let Some(pending) = self.pending.pop_front() else {
                break;
            };
            let (send, answer) = mpsc::unbounded_channel();
            if events
                .send(SubagentEvent::NativeQuestion {
                    questions: pending.questions.clone(),
                    answer: NativeQuestionAnswer(send),
                })
                .is_ok()
            {
                self.active = Some(Active {
                    pending,
                    answer,
                    deadline: Instant::now() + ANSWER_TIMEOUT,
                });
            } else {
                reject(http, &pending.id).await?;
            }
        }
        Ok(())
    }

    /// Keep reading SSE while a dialog is open, so a provider-side dismissal
    /// can clear the pending request and questions can be handled in order.
    pub(super) async fn answer(&mut self) -> Option<Answers> {
        let Some(active) = &mut self.active else {
            return std::future::pending().await;
        };
        tokio::time::timeout_at(active.deadline, active.answer.recv())
            .await
            .ok()
            .flatten()
            .flatten()
    }

    pub(super) async fn respond(
        &mut self,
        http: &Http,
        answers: Option<Answers>,
    ) -> Result<(), String> {
        let Some(active) = self.active.as_ref() else {
            return Ok(());
        };
        let id = &active.pending.id;
        if let Some(answers) =
            answers.filter(|answers| valid_answers(&active.pending.questions, answers))
        {
            http.post_question_ack(
                &format!("/question/{id}/reply"),
                Some(&serde_json::json!({ "answers": answers })),
            )
            .await
            .map_err(|error| format!("opencode: could not answer question: {error}"))?;
        } else {
            reject(http, id).await?;
        }
        self.active = None;
        Ok(())
    }

    pub(super) fn resolved(&mut self, id: &str) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.pending.id == id)
        {
            self.active = None;
        }
        self.pending.retain(|pending| pending.id != id);
    }

    pub(super) async fn reject_all(&mut self, http: &Http) {
        let unanswered = self
            .active
            .take()
            .into_iter()
            .map(|active| active.pending)
            .chain(self.pending.drain(..));
        let mut replies = tokio::task::JoinSet::new();
        for pending in unanswered {
            let http = http.clone();
            replies.spawn(async move {
                if let Err(error) = reject(&http, &pending.id).await {
                    log::debug!("{error}");
                }
            });
        }
        while replies.join_next().await.is_some() {}
    }
}

fn valid_answers(questions: &[NativeQuestion], answers: &[Vec<String>]) -> bool {
    questions.len() == answers.len()
        && questions.iter().zip(answers).all(|(question, answers)| {
            let max_answers = if question.multiple {
                question.options.len() + usize::from(question.custom)
            } else {
                1
            };
            let mut custom_remaining = question.custom;
            let mut seen = HashSet::with_capacity(answers.len().min(max_answers));
            answers.len() <= max_answers
                && answers.iter().all(|answer| {
                    !answer.trim().is_empty()
                        && answer.len() <= MAX_TEXT_BYTES
                        && seen.insert(answer)
                        && (question
                            .options
                            .iter()
                            .any(|option| &option.label == answer)
                            || std::mem::take(&mut custom_remaining))
                })
        })
}

async fn reject(http: &Http, id: &str) -> Result<(), String> {
    http.post_question_ack(&format!("/question/{id}/reject"), None)
        .await
        .map_err(|error| format!("opencode: could not reject question: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::NativeQuestionOption;

    #[test]
    fn accepts_all_options_and_one_custom_answer_but_rejects_duplicates() {
        let options: Vec<_> = (0..MAX_OPTIONS).map(|i| format!("option {i}")).collect();
        let question = NativeQuestion {
            question: "Choose options".into(),
            header: "Options".into(),
            options: options
                .iter()
                .map(|label| NativeQuestionOption {
                    label: label.clone(),
                    description: String::new(),
                })
                .collect(),
            multiple: true,
            custom: true,
        };
        let mut selected = options;
        selected.push("custom".into());
        assert!(valid_answers(std::slice::from_ref(&question), &[selected]));
        assert!(!valid_answers(
            std::slice::from_ref(&question),
            &[vec!["option 0".into(), "option 0".into()]],
        ));
        assert!(!valid_answers(
            &[question],
            &[vec!["custom 1".into(), "custom 2".into()]],
        ));
    }
}
