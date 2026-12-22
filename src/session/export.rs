use std::path::{Path, PathBuf};

use crate::harness::{ContextManager, ContextManagerState};
use crate::types::{Message, MessageRole, Part};

/// Export the agent-visible history to a new Markdown file in the project.
pub fn write_transcript(
    state: &ContextManagerState,
    title: &str,
    cwd: &Path,
) -> std::io::Result<PathBuf> {
    let mut manager = ContextManager::new(state.max_tokens);
    manager.restore_state(state);
    let transcript = manager.export_markdown();
    if transcript.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the agent-visible transcript is empty",
        ));
    }
    write_export(&transcript, title, cwd)
}

/// Export the session's display messages to a new Markdown file in the
/// project. External harnesses (ACP or a native server) keep their history in
/// [`crate::types::Session::messages`] instead of Morpheus context records;
/// this is the transcript for those sessions.
pub fn write_display_transcript(
    messages: &[Message],
    title: &str,
    cwd: &Path,
) -> std::io::Result<PathBuf> {
    let transcript = display_markdown(messages);
    if transcript.trim().is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the session transcript is empty",
        ));
    }
    write_export(&transcript, title, cwd)
}

fn write_export(transcript: &str, title: &str, cwd: &Path) -> std::io::Result<PathBuf> {
    let uuid = crate::telemetry::events::uuid_v4()
        .ok_or_else(|| std::io::Error::other("OS entropy unavailable for the export file name"))?;
    let path = cwd.join(format!("{}-{uuid}.md", slugify(title)));
    std::fs::write(&path, transcript)?;
    Ok(path)
}

fn display_markdown(messages: &[Message]) -> String {
    let mut out = String::new();
    for message in messages {
        let heading = match message.role {
            MessageRole::User => "## User",
            MessageRole::Assistant => "## Assistant",
        };
        let text: Vec<&str> = message
            .parts
            .iter()
            .filter_map(|part| match part {
                Part::Text(text) if !text.text.trim().is_empty() => Some(text.text.as_str()),
                _ => None,
            })
            .collect();
        if !text.is_empty() {
            push_section(&mut out, heading, &text.join("\n\n"));
        }
        for part in &message.parts {
            match part {
                Part::Tool(tool) => {
                    let name = tool.tool.trim();
                    let name = if name.is_empty() { "tool" } else { name };
                    let mut arguments = String::new();
                    push_fenced(
                        &mut arguments,
                        "json",
                        &serde_json::to_string_pretty(&tool.input)
                            .unwrap_or_else(|_| tool.input.to_string()),
                    );
                    push_section(&mut out, &format!("### Tool call: `{name}`"), &arguments);
                    if let Some(output) = &tool.output {
                        let mut body = String::new();
                        push_fenced(&mut body, "text", output);
                        push_section(&mut out, "### Tool result", &body);
                    }
                }
                Part::File(file) => {
                    push_section(
                        &mut out,
                        "### Attachment",
                        &format!("`{}` ({})", file.filename, file.mime),
                    );
                }
                Part::Compaction(compaction) if !compaction.text.trim().is_empty() => {
                    push_section(&mut out, "## Compaction checkpoint", &compaction.text);
                }
                Part::Text(_)
                | Part::Compaction(_)
                | Part::Reasoning(_)
                | Part::Install(_) => {}
            }
        }
    }
    out
}

fn push_section(out: &mut String, heading: &str, body: &str) {
    out.push_str(heading);
    out.push_str("\n\n");
    out.push_str(body.trim_end_matches('\n'));
    out.push_str("\n\n");
}

fn push_fenced(out: &mut String, lang: &str, body: &str) {
    let longest = body
        .split('\n')
        .map(|line| line.chars().take_while(|c| *c == '`').count())
        .max()
        .unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    out.push_str(&fence);
    out.push_str(lang);
    out.push('\n');
    out.push_str(body.trim_matches('\n'));
    out.push('\n');
    out.push_str(&fence);
    out.push('\n');
}

/// Slugify a session title into a file-name-safe base: lowercase ASCII
/// alphanumerics, runs of anything else collapsed into single dashes. Empty
/// titles fall back to a neutral base so the file is still nameable.
pub fn slugify(title: &str) -> String {
    let mut slug = String::with_capacity(title.len());
    let mut dashed = true; // trim leading dashes
    for ch in title.chars() {
        let lower: Option<char> = match ch {
            c if c.is_ascii_alphanumeric() => Some(c.to_ascii_lowercase()),
            _ => None,
        };
        match lower {
            Some(c) => {
                slug.push(c);
                dashed = false;
            }
            None if !dashed => {
                slug.push('-');
                dashed = true;
            }
            None => {}
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    const MAX_SLUG: usize = 60;
    while slug.len() > MAX_SLUG {
        slug.pop();
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "session".to_string()
    } else {
        slug
    }
}
