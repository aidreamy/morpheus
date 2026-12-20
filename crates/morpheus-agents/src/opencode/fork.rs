//! Fork a provider session at the selected message using the native API.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use super::Backend;
use super::api::{MessageInfo, Session, is_session_id};
use super::http::Http;

// Forking rewrites message and part IDs. Retain the wire representation of
// parts so we can verify tools, files, and part types the turn renderer ignores.
#[derive(Deserialize)]
struct ForkMessage {
    info: MessageInfo,
    parts: Vec<Value>,
}

fn prompt_matches(message: &ForkMessage, expected: &str) -> bool {
    message
        .parts
        .iter()
        .filter(|part| {
            part["type"] == "text" && part["synthetic"] != true && part["ignored"] != true
        })
        .filter_map(|part| part["text"].as_str())
        .eq(std::iter::once(expected))
}

fn retained_prefix<'a>(
    messages: &'a [ForkMessage],
    prompts: &[String],
    backend: Backend,
) -> Option<&'a [ForkMessage]> {
    let mut users = messages.iter().enumerate().filter(|(_, message)| {
        message.info.role == "user"
            && (backend != Backend::OpenCode
                || !message
                    .parts
                    .iter()
                    .any(|part| part["type"] == "compaction"))
    });
    let mut end = 0;
    for prompt in prompts {
        let (index, message) = users.next()?;
        if message.parts.iter().any(|part| part["type"] == "file")
            || !prompt_matches(message, prompt)
        {
            return None;
        }
        end = index + 1;
    }
    (end != 0).then(|| &messages[..end])
}

async fn history(http: &Http, session: &str) -> Result<Vec<ForkMessage>, String> {
    let mut messages = http
        .get::<Vec<ForkMessage>>(&format!("/session/{session}/message"))
        .await?;
    if messages
        .iter()
        .any(|message| !message.info.session_id.is_empty() && message.info.session_id != session)
    {
        return Err("the provider returned messages from a different session".into());
    }
    for part in messages.iter_mut().flat_map(|message| &mut message.parts) {
        let fields = part
            .as_object_mut()
            .ok_or_else(|| "the provider transcript has an invalid message part".to_string())?;
        for key in ["id", "messageID", "sessionID"] {
            fields.remove(key);
        }
    }
    Ok(messages)
}

fn same_history(source: &[ForkMessage], child: &[ForkMessage], backend: Backend) -> bool {
    if source.len() != child.len() {
        return false;
    }
    let ids: HashMap<_, _> = source
        .iter()
        .zip(child)
        .map(|(source, child)| (source.info.id.as_str(), child.info.id.as_str()))
        .collect();
    source.iter().zip(child).all(|(source, child)| {
        source.info.role == child.info.role
            && source.parts.len() == child.parts.len()
            && source
                .parts
                .iter()
                .zip(&child.parts)
                .all(|(source, child)| {
                    if backend == Backend::OpenCode
                        && source["type"] == "compaction"
                        && let Some(tail) = source["tail_start_id"].as_str()
                    {
                        // OpenCode rewrites this message reference when it copies
                        // a summary. Compare the expected reference in the fork.
                        let Some(id) = ids.get(tail) else {
                            return false;
                        };
                        let mut expected = source.clone();
                        expected["tail_start_id"] = Value::String((*id).to_owned());
                        return &expected == child;
                    }
                    source == child
                })
    })
}

/// Return the new session only after reading back the provider's retained
/// prefix. Errors are reported to the caller.
pub(super) async fn fork_session(
    http: &Http,
    backend: Backend,
    parent: &str,
    kept_prompts: &[String],
) -> Result<String, String> {
    if !is_session_id(parent) {
        return Err("the source provider session id is invalid".into());
    }
    let messages = history(http, parent).await?;
    let kept = retained_prefix(&messages, kept_prompts, backend)
        .ok_or_else(|| "the kept prompts do not match the provider transcript".to_string())?;
    let body = match messages.get(kept.len()) {
        Some(next) if next.info.id.is_empty() => {
            return Err("the provider transcript has no message id for the fork point".into());
        }
        Some(next) => serde_json::json!({ "messageID": next.info.id }),
        None => serde_json::json!({}),
    };
    let fork: Session = http.post(&format!("/session/{parent}/fork"), &body).await?;
    let new_id = fork.id;
    if new_id == parent || !is_session_id(&new_id) {
        return Err("the server fork reply did not identify a new session".into());
    }
    let child = history(http, &new_id).await?;
    if !same_history(kept, &child, backend) {
        // An unverified ID may belong to an existing provider session.
        return Err("the provider fork's retained history could not be verified".into());
    }
    Ok(new_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    fn message(role: &str, id: &str, text: &str) -> Value {
        json!({
            "info": {"role": role, "id": id},
            "parts": [{"type": "text", "id": id, "messageID": id, "text": text}]
        })
    }

    #[tokio::test]
    async fn calls_the_native_endpoint_and_verifies_the_cut() {
        let cases = [
            (None, false),
            (Some(json!([message("user", "msg_3", "first")])), true),
            (
                Some(json!([
                    message("user", "msg_3", "first"),
                    message("assistant", "msg_4", "reply")
                ])),
                false,
            ),
            (Some(json!([message("user", "msg_3", "wrong")])), false),
        ];
        for (copied, accepted) in cases {
            let first = message("user", "msg_1", "first");
            let reply = message("assistant", "msg_2", "reply");
            let mut requests = vec![(
                "GET /session/ses_parent/message",
                "200 OK",
                json!([first, reply]),
            )];
            if let Some(copied) = copied {
                requests.extend([
                    (
                        "POST /session/ses_parent/fork",
                        "200 OK",
                        json!({"id": "ses_child"}),
                    ),
                    ("GET /session/ses_child/message", "200 OK", copied),
                ]);
            } else {
                requests.push((
                    "POST /session/ses_parent/fork",
                    "500 Internal Server Error",
                    json!({"message": "fork failed"}),
                ));
            }
            let server_failed = requests.len() == 2;
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let http = Http::new(
                format!("http://{}", listener.local_addr().unwrap()),
                None,
                None,
            );
            let server = tokio::spawn(async move {
                for (line, status, response) in requests {
                    let (mut stream, _) = listener.accept().await.unwrap();
                    let mut request = tokio::io::BufReader::new(&mut stream);
                    use tokio::io::AsyncBufReadExt as _;
                    let mut header = String::new();
                    request.read_line(&mut header).await.unwrap();
                    assert_eq!(header.trim_end(), format!("{line} HTTP/1.1"));
                    let mut size = 0;
                    loop {
                        header.clear();
                        request.read_line(&mut header).await.unwrap();
                        if header == "\r\n" {
                            break;
                        }
                        if let Some(length) = header.strip_prefix("content-length:") {
                            size = length.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; size];
                    request.read_exact(&mut body).await.unwrap();
                    if line.starts_with("POST") {
                        assert_eq!(
                            serde_json::from_slice::<Value>(&body).unwrap(),
                            json!({"messageID": "msg_2"})
                        );
                    }
                    let body = response.to_string();
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            });
            let result =
                fork_session(&http, Backend::OpenCode, "ses_parent", &["first".into()]).await;
            if accepted {
                assert_eq!(result.unwrap(), "ses_child");
            } else {
                let error = result.unwrap_err();
                if server_failed {
                    assert!(error.contains("500"), "{error}");
                } else {
                    assert_eq!(
                        error,
                        "the provider fork's retained history could not be verified"
                    );
                }
            }
            server.await.unwrap();
        }
    }

    #[test]
    fn native_fork_aligns_user_prompts_after_manual_compaction() {
        let messages: Vec<ForkMessage> = serde_json::from_value(json!([
            message("user", "msg_1", "first"),
            message("assistant", "msg_2", "reply"),
            {"info":{"role":"user","id":"msg_3"},"parts":[{"type":"compaction","auto":false,"tail_start_id":"msg_1"}]},
            message("assistant", "msg_4", "summary"),
            message("user", "msg_5", "second"),
            message("assistant", "msg_6", "reply")
        ]))
        .unwrap();
        let kept = retained_prefix(
            &messages,
            &["first".into(), "second".into()],
            Backend::OpenCode,
        )
        .unwrap();
        assert_eq!(kept.last().unwrap().info.id, "msg_5");
        let copied = json!([
            {"info":{"role":"user","id":"msg_11"},"parts":kept[0].parts},
            {"info":{"role":"assistant","id":"msg_12"},"parts":kept[1].parts},
            {"info":{"role":"user","id":"msg_13"},"parts":[{"type":"compaction","auto":false,"tail_start_id":"msg_11"}]},
            {"info":{"role":"assistant","id":"msg_14"},"parts":kept[3].parts},
            {"info":{"role":"user","id":"msg_15"},"parts":kept[4].parts},
        ]);
        let mut child: Vec<ForkMessage> = serde_json::from_value(copied).unwrap();
        assert!(same_history(kept, &child, Backend::OpenCode));
        child[2].parts[0]["tail_start_id"] = json!("msg_12");
        assert!(!same_history(kept, &child, Backend::OpenCode));
    }

    #[test]
    fn a_matching_last_prompt_cannot_hide_a_different_prefix() {
        let messages: Vec<ForkMessage> = serde_json::from_value(json!([
            message("user", "msg_1", "different"),
            message("assistant", "msg_2", "reply"),
            message("user", "msg_3", "second")
        ]))
        .unwrap();
        assert!(
            retained_prefix(
                &messages,
                &["first".into(), "second".into()],
                Backend::OpenCode
            )
            .is_none()
        );
        assert_eq!(
            retained_prefix(
                &messages,
                &["different".into(), "second".into()],
                Backend::OpenCode
            )
            .unwrap()
            .len(),
            3
        );
    }
}
