use morpheus_tools::question::types::{AnswerItem, QuestionItem};
use serde::{Deserialize, Serialize};

use crate::{harness::Mode, session::store::SessionSummary, types::Session};

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum Request {
    Initialize,
    List,
    Read {
        session: String,
    },
    Start(Start),
    Cancel {
        session: String,
        turn: String,
    },
    Respond {
        session: String,
        turn: String,
        request: u64,
        answer: Answer,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Start {
    pub session: String,
    pub turn: String,
    pub new: bool,
    pub text: String,
    pub mode: Option<Mode>,
    #[serde(default)]
    pub images: Vec<Image>,
    #[serde(default)]
    pub interactive: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Image {
    pub media_type: String,
    pub data: String,
}

impl From<aiface::connector::ImageBlock> for Image {
    fn from(image: aiface::connector::ImageBlock) -> Self {
        Self {
            media_type: image.media_type,
            data: image.data,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "answer", content = "value", rename_all = "snake_case")]
pub enum Answer {
    Permit,
    PermitOnce,
    Deny,
    Questions(Vec<AnswerItem>),
    Dismiss,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "result", content = "data", rename_all = "snake_case")]
pub enum Response {
    Initialized { station: String, version: u32 },
    Sessions(Vec<SessionSummary>),
    Session(Box<Snapshot>),
    Started { turn: String },
    Accepted,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    pub session: Session,
    pub turn: Option<TurnState>,
    pub cursor: u64,
    pub pending: Option<Update>,
    pub streaming_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnState {
    pub id: String,
    pub status: Status,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "message", rename_all = "snake_case")]
pub enum Status {
    Running,
    Completed,
    Cancelled,
    Interrupted,
    Failed(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub sequence: u64,
    pub update: Update,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
pub enum Update {
    Begin,
    Retry,
    Text(String),
    Reasoning(String),
    ToolCall {
        tool: String,
        input: serde_json::Value,
        call_ref: Option<String>,
    },
    ToolResult {
        call_ref: Option<String>,
        result: Result<String, String>,
    },
    ToolOutput {
        tool: String,
        output: String,
        call_ref: Option<String>,
        finished: bool,
    },
    Permission {
        request: u64,
        tool: String,
        description: String,
        args: String,
    },
    Question {
        request: u64,
        #[serde(deserialize_with = "decode_questions")]
        questions: Vec<QuestionItem>,
    },
    InteractionClosed {
        request: u64,
    },
    Finished(Status),
    Resync,
}

/// The model-facing decoder deliberately discards the fields used to
/// correlate answers. Preserve those fields at the Station boundary.
fn decode_questions<'de, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Vec<QuestionItem>, D::Error> {
    use morpheus_tools::question::types::QuestionType;

    #[derive(Deserialize)]
    struct WireQuestion {
        #[serde(flatten)]
        content: QuestionItem,
        id: String,
        recommended: Option<String>,
    }

    Vec::<WireQuestion>::deserialize(decoder).map(|questions| {
        questions
            .into_iter()
            .map(|wire| {
                let mut question = wire.content;
                question.id = wire.id;
                question.recommended = wire.recommended;
                question.question_type = match question.options.as_ref() {
                    Some(options) if !options.is_empty() && question.multi_select => {
                        QuestionType::MultiChoice
                    }
                    Some(options) if !options.is_empty() => QuestionType::SingleChoice,
                    _ => QuestionType::Text,
                };
                question
            })
            .collect()
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Failure {
    pub code: ErrorCode,
    pub message: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Failure {}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Invalid,
    Unauthorized,
    NotFound,
    Conflict,
    Unavailable,
}

pub const VERSION: u32 = 1;
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

pub fn new_id() -> Result<String, String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|error| format!("Could not allocate an ID: {error}"))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn station_questions_preserve_answer_correlation() {
        use morpheus_tools::question::types::QuestionType;
        let mut question = QuestionItem::single_choice("Which?", &["One", "Two"]);
        question.id = "q-2".into();
        question.recommended = Some("One".into());
        let payload = serde_json::to_vec(&Update::Question {
            request: 4,
            questions: vec![question],
        })
        .unwrap();
        let Update::Question { request, questions } = serde_json::from_slice(&payload).unwrap()
        else {
            panic!("Expected a question event");
        };
        assert_eq!(request, 4);
        assert_eq!(questions[0].id, "q-2");
        assert_eq!(questions[0].question_type, QuestionType::SingleChoice);
        assert_eq!(questions[0].recommended.as_deref(), Some("One"));
    }
}
