//! Fork a provider session only when the server advertises a compatible
//! endpoint and the copied history can be verified.

use serde::Deserialize;
use serde_json::Value;

use super::api::MessageInfo;
use super::http::Http;

// Forking rewrites message and part IDs. Retain the wire representation of
// parts so we can verify tools, files, and part types the turn renderer ignores.
#[derive(Deserialize)]
struct ForkMessage {
    info: MessageInfo,
    parts: Vec<Value>,
}

async fn advertised_fork(http: &Http) -> Option<&'static str> {
    let document = http.get::<Value>("/doc").await.ok()?;
    let paths = document.get("paths")?.as_object()?;
    let (_, operation) = paths.iter().find(|(path, _)| {
        path.strip_prefix("/session/{")
            .and_then(|tail| tail.strip_suffix("}/fork"))
            .is_some_and(|parameter| !parameter.is_empty() && !parameter.contains('/'))
    })?;
    let schema = operation.pointer("/post/requestBody/content/application~1json/schema")?;
    let schema = if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        document.pointer(reference.strip_prefix('#')?)?
    } else {
        schema
    };
    let properties = schema.get("properties")?;
    ["messageID", "before"]
        .into_iter()
        .find(|key| properties.get(*key).is_some())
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
) -> Option<&'a [ForkMessage]> {
    let mut users = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.info.role == "user");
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

fn same_history(source: &[ForkMessage], child: &[ForkMessage]) -> bool {
    source.len() == child.len()
        && source.iter().zip(child).all(|(source, child)| {
            source.info.role == child.info.role && source.parts == child.parts
        })
}

fn is_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

/// Return the new session only after reading back the provider's retained
/// prefix. The caller can start fresh with its summary if any step fails.
pub(super) async fn fork_session(
    http: &Http,
    parent: &str,
    kept_prompts: &[String],
) -> Result<String, String> {
    if !is_session_id(parent) {
        return Err("the source provider session id is invalid".into());
    }
    let field = advertised_fork(http)
        .await
        .ok_or_else(|| "the server does not advertise a compatible fork endpoint".to_string())?;
    let messages = history(http, parent).await?;
    let kept = retained_prefix(&messages, kept_prompts)
        .ok_or_else(|| "the kept prompts do not match the provider transcript".to_string())?;
    let body = match messages.get(kept.len()) {
        Some(next) if next.info.id.is_empty() => {
            return Err("the provider transcript has no message id for the fork point".into());
        }
        Some(next) => serde_json::json!({ field: next.info.id }),
        None => serde_json::json!({}),
    };
    let response = http
        .post::<_, Value>(&format!("/session/{parent}/fork"), &body)
        .await?;
    let new_id = response
        .get("id")
        .or_else(|| response.get("sessionID"))
        .or_else(|| response.pointer("/data/id"))
        .and_then(Value::as_str)
        .filter(|id| *id != parent && is_session_id(id))
        .ok_or_else(|| "the server fork reply did not identify a new session".to_string())?;
    let child = history(http, new_id).await?;
    if !same_history(kept, &child) {
        // An unverified ID may belong to an existing provider session.
        return Err("the provider fork's retained history could not be verified".into());
    }
    Ok(new_id.to_owned())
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
    async fn requires_advertisement_and_verifies_the_cut() {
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
            let advertised = copied.is_some();
            let requests = if let Some(copied) = copied {
                vec![
                    (
                        "GET /doc",
                        json!({
                            "paths": {"/session/{sessionID}/fork": {
                                "post": {"requestBody": {"content": {"application/json": {
                                    "schema": {"properties": {"messageID": {"type": "string"}}}
                                }}}}
                            }}
                        }),
                    ),
                    ("GET /session/ses_parent/message", json!([first, reply])),
                    ("POST /session/ses_parent/fork", json!({"id": "ses_child"})),
                    ("GET /session/ses_child/message", copied),
                ]
            } else {
                vec![("GET /doc", json!({"paths": {}}))]
            };
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                .await
                .unwrap();
            let http = Http::new(
                format!("http://{}", listener.local_addr().unwrap()),
                None,
                None,
            );
            let server = tokio::spawn(async move {
                for (line, response) in requests {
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
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            });
            let result = fork_session(&http, "ses_parent", &["first".into()]).await;
            if accepted {
                assert_eq!(result.unwrap(), "ses_child");
            } else {
                let error = if advertised {
                    "the provider fork's retained history could not be verified"
                } else {
                    "the server does not advertise a compatible fork endpoint"
                };
                assert_eq!(result.unwrap_err(), error);
            }
            server.await.unwrap();
        }
    }

    #[test]
    fn a_matching_last_prompt_cannot_hide_a_different_prefix() {
        let messages: Vec<ForkMessage> = serde_json::from_value(json!([
            message("user", "msg_1", "different"),
            message("assistant", "msg_2", "reply"),
            message("user", "msg_3", "second")
        ]))
        .unwrap();
        assert!(retained_prefix(&messages, &["first".into(), "second".into()]).is_none());
        assert_eq!(
            retained_prefix(&messages, &["different".into(), "second".into()])
                .unwrap()
                .len(),
            3
        );
    }
}
