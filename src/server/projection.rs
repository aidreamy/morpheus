//! Apply public Station events to the display transcript.

use crate::{
    session::reply::ReplyAttempt,
    types::{Message, MessageRole, Part, Session, ToolPart, ToolStatus, now_ms},
};

use super::protocol::Update;

pub fn apply(session: &mut Session, reply: &mut ReplyAttempt, turn: &str, update: &Update) -> bool {
    match update {
        Update::Begin => reply.begin(session),
        Update::Retry => reply.retry(),
        Update::Text(text) => {
            reply.append(text, session);
        }
        Update::Reasoning(text) => {
            reply.reasoning(text, session);
        }
        Update::ToolCall {
            tool,
            input,
            call_ref,
        } => {
            reply.tool_call(session);
            let id = call_ref
                .clone()
                .unwrap_or_else(|| format!("tool-{}", session.messages.len()));
            session.messages.push(Message {
                id: format!("msg-{turn}-{id}"),
                role: MessageRole::Assistant,
                created_at: now_ms(),
                agent: None,
                model: None,
                parts: vec![Part::Tool(ToolPart {
                    tool: tool.clone(),
                    input: input.clone(),
                    output: None,
                    status: ToolStatus::Running,
                    tool_call_id: Some(id),
                    is_start: true,
                    is_streaming: false,
                    cached_line_count: None,
                    lsp_notes: None,
                })],
            });
        }
        Update::ToolResult { call_ref, result } => {
            if let Some(tool) = tool_part(session, call_ref.as_deref()) {
                match result {
                    Ok(output) => {
                        tool.output = Some(output.clone());
                        tool.status = ToolStatus::Completed;
                    }
                    Err(error) => tool.status = ToolStatus::Failed(error.clone()),
                }
                tool.is_start = false;
                tool.is_streaming = false;
            }
        }
        Update::ToolOutput {
            output,
            call_ref,
            finished,
            ..
        } => {
            if let Some(tool) = tool_part(session, call_ref.as_deref()) {
                tool.output.get_or_insert_with(String::new).push_str(output);
                tool.is_streaming = !finished;
                tool.is_start = false;
            }
        }
        _ => return false,
    }
    true
}

fn tool_part<'a>(session: &'a mut Session, call: Option<&str>) -> Option<&'a mut ToolPart> {
    session
        .messages
        .iter_mut()
        .rev()
        .flat_map(|message| message.parts.iter_mut().rev())
        .find_map(|part| {
            if let Part::Tool(tool) = part
                && tool.status == ToolStatus::Running
                && call.is_none_or(|call| tool.tool_call_id.as_deref() == Some(call))
            {
                Some(tool)
            } else {
                None
            }
        })
}
