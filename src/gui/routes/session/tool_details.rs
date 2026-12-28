use std::borrow::Cow;

use gpui::SharedString;
use morpheus_sdk::hashline::format::{HL_FILE_PREFIX, HL_LINE_BODY_SEP};
use morpheus_tools::question::types::QuestionOutput;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Bash,
    Read,
    Write,
    Edit,
    Glob,
    Grep,
    WebFetch,
    WebSearch,
    SkillRead,
    Question,
    Subagent,
    Generic,
}

impl Kind {
    pub(super) fn of(tool: &str) -> Self {
        let name = tool.trim().to_ascii_lowercase();
        match name.as_str() {
            "bash_run" | "bash" | "shell" | "run_shell_command" | "execute_bash"
            | "execute_shell_command" | "execute_command" | "run_command" | "terminal" | "exec"
            | "command" => Self::Bash,
            "fs_read" | "read" | "read_file" | "readfile" | "view_file" | "open_file" | "view" => {
                Self::Read
            }
            "fs_write" | "write" | "write_file" | "writefile" | "create_file" => Self::Write,
            "fs_edit" | "fs_edit_lines" | "fs_ast_edit" | "edit" | "apply_patch" | "patch"
            | "edit_file" | "replace" | "str_replace" | "str_replace_editor" | "multi_edit"
            | "replace_in_file" => Self::Edit,
            "find_glob" | "glob" | "find_files" | "list_files" => Self::Glob,
            "find_grep" | "grep" | "search_files" | "search_file_content" | "ripgrep" => Self::Grep,
            "web_fetch" | "webfetch" | "fetch_url" | "fetch" | "open_url" => Self::WebFetch,
            "web_search" | "websearch" | "search_web" | "google_web_search" => Self::WebSearch,
            "skills_read" | "skill" | "skill_read" | "read_skill" => Self::SkillRead,
            "ask_questions" | "question" | "ask_user" | "ask_question" | "ask" => Self::Question,
            "subagent_call" | "task" | "spawn_agent" | "delegate" | "subagent" => Self::Subagent,
            _ => Self::Generic,
        }
    }

    pub(super) fn label(self, tool: &str) -> &str {
        match self {
            Self::Bash => "Bash",
            Self::Read => "Read file",
            Self::Write => "Write file",
            Self::Edit => "Edit file",
            Self::Glob => "Find files",
            Self::Grep => "Search files",
            Self::WebFetch => "Fetch web page",
            Self::WebSearch => "Search the web",
            Self::SkillRead => "Read skill",
            Self::Question => "Questions",
            Self::Subagent => "Delegate task",
            Self::Generic => tool,
        }
    }

    pub(super) fn subject(self, input: &Value) -> Option<String> {
        let parsed = parsed_input(input)?;
        let input = parsed.as_ref();
        let subject = match self {
            Self::Bash => command(input)?,
            Self::Read | Self::Write | Self::Edit => first_field(
                input,
                &["filePath", "file_path", "path", "file", "filename", "target_file"],
            )
            .or_else(|| field(input.get("targets")?.get(0)?, "path"))?
            .to_owned(),
            Self::Glob | Self::Grep => {
                let pattern = first_field(input, &["pattern", "query", "q"])?;
                let scope = first_field(input, &["path", "file_path", "directory", "dir"])
                    .map(str::to_owned)
                    .or_else(|| {
                        let paths = input.get("paths")?.as_array()?;
                        Some(
                            paths
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", "),
                        )
                    });
                return Some(match scope {
                    Some(scope) if !scope.is_empty() => format!("{pattern} in {scope}"),
                    _ => pattern.to_owned(),
                });
            }
            Self::WebFetch => first_field(input, &["url", "uri"])?.to_owned(),
            Self::WebSearch => first_field(input, &["query", "q", "search_query"])?.to_owned(),
            Self::SkillRead => first_field(input, &["name", "skill", "skill_name"])?.to_owned(),
            Self::Subagent => {
                let agent = first_field(
                    input,
                    &["agent", "subagent_type", "agent_type", "agent_name"],
                );
                let description = field(input, "description");
                return match (agent, description) {
                    (Some(agent), Some(description)) => Some(format!("{agent} · {description}")),
                    (agent, description) => agent.or(description).map(str::to_owned),
                };
            }
            Self::Question => {
                if let Some(questions) = input.get("questions").and_then(Value::as_array) {
                    let text = questions
                        .iter()
                        .filter_map(|question| field(question, "question"))
                        .collect::<Vec<_>>()
                        .join("\n");
                    return (!text.is_empty()).then_some(text);
                }
                first_field(input, &["question", "prompt", "text"]).map(str::to_owned)?
            }
            Self::Generic => return None,
        };
        Some(subject.to_owned())
    }

    pub(super) fn is_search(self) -> bool {
        matches!(self, Self::Glob | Self::Grep)
    }

    pub(super) fn output(self, raw: SharedString) -> Output {
        if raw.trim().is_empty() {
            return Output::default();
        }
        if is_diff(&raw) {
            return Output::with_body(Body::Diff(raw));
        }

        let mut json = serde_json::Deserializer::from_str(&raw).into_iter::<Value>();
        let Some(Ok(value)) = json.next() else {
            let body = if matches!(self, Self::Read | Self::Write | Self::Edit) || self.is_search()
            {
                Body::Literal(raw)
            } else {
                Body::Markdown(raw)
            };
            return Output::with_body(body);
        };
        // Post-tool hooks may append display text after the serialized result.
        // Require the rest of a mixed payload to begin on a separate paragraph.
        let remainder = &raw[json.byte_offset()..];
        if !remainder.trim().is_empty() && !remainder.starts_with("\n\n") {
            return Output::with_body(Body::Markdown(raw));
        }

        let mut output = match self {
            Self::Read => read(&value),
            Self::Write => write(&value),
            Self::Edit => edit(&value),
            Self::Glob | Self::Grep => search(self, &value),
            Self::Question => questions(&value),
            Self::SkillRead => value
                .get("Read")
                .and_then(|result| result.get("skill"))
                .and_then(|skill| field(skill, "body"))
                .map(|text| Output::with_body(Body::Markdown(SharedString::new(text)))),
            _ if value
                .as_object()
                .is_some_and(|object| object.len() == 1 && object.contains_key("diff")) =>
            {
                edit(&value)
            }
            _ => None,
        }
        .unwrap_or_else(|| match generic_body(&value) {
            Some(body) => Output::with_body(body),
            None => Output::default(),
        });
        if !remainder.trim().is_empty() {
            output.extra = Some(match output.extra {
                Some(note) => format!("{note}\n\n{}", remainder.trim()).into(),
                None => SharedString::new(remainder.trim()),
            });
        }
        output
    }
}

#[derive(Clone)]
pub(super) enum Body {
    Literal(SharedString),
    Markdown(SharedString),
    Diff(SharedString),
}

impl Body {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Literal(text) | Self::Markdown(text) | Self::Diff(text) => text,
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Output {
    pub(super) body: Option<Body>,
    pub(super) summary: Option<SharedString>,
    pub(super) warning: Option<SharedString>,
    pub(super) extra: Option<SharedString>,
}

impl Output {
    fn with_body(body: Body) -> Self {
        Self {
            body: Some(body),
            ..Self::default()
        }
    }

    pub(super) fn byte_len(&self) -> usize {
        let body = self.body.as_ref().map_or(0, |body| body.text().len());
        [&self.summary, &self.warning, &self.extra]
            .into_iter()
            .flatten()
            .fold(body, |bytes, text| bytes.saturating_add(text.len()))
    }
}

pub(super) fn write_content(input: &Value) -> Option<&str> {
    input
        .get("content")
        .and_then(Value::as_str)
        .or_else(|| input.get("targets")?.get(0)?.get("text")?.as_str())
}

/// Return the input as an object or array, parsing a JSON string payload
/// when an external harness sends its tool arguments already serialized.
fn parsed_input(input: &Value) -> Option<Cow<'_, Value>> {
    match input {
        Value::Object(_) | Value::Array(_) => Some(Cow::Borrowed(input)),
        Value::String(text) => {
            let trimmed = text.trim();
            if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
                return None;
            }
            serde_json::from_str::<Value>(trimmed).ok().map(Cow::Owned)
        }
        _ => None,
    }
}

/// The shell command of a bash-shaped tool call, including the `cmd` key
/// used by external harnesses and stringified argument payloads.
pub(super) fn command(input: &Value) -> Option<String> {
    let Some(parsed) = parsed_input(input) else {
        return match input {
            Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_owned()),
            _ => None,
        };
    };
    let input = parsed.as_ref();
    for key in ["command", "cmd", "script", "code"] {
        if let Some(value) = input.get(key) {
            let text = match value {
                Value::String(text) => text.trim().to_owned(),
                Value::Array(items) => items
                    .iter()
                    .filter_map(scalar_text)
                    .collect::<Vec<_>>()
                    .join(" "),
                other => scalar_text(other).unwrap_or_default(),
            };
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// Human-readable key/value rows for a tool call input, without JSON syntax.
pub(super) fn input_fields(input: &Value) -> Vec<(String, String)> {
    let mut fields = Vec::new();
    match parsed_input(input) {
        Some(parsed) => flatten_fields("", parsed.as_ref(), &mut fields),
        None => {
            if let Some(text) = scalar_text(input).filter(|text| !text.trim().is_empty()) {
                fields.push((String::new(), text));
            }
        }
    }
    fields
}

/// Flatten a JSON value into readable `key: value` lines without JSON syntax.
pub(super) fn humanize_value(value: &Value) -> String {
    input_fields(value)
        .into_iter()
        .map(|(key, value)| {
            if key.is_empty() {
                value
            } else {
                format!("{key}: {value}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Flatten a serialized JSON value into readable `key: value` lines; returns
/// `None` when the text is not valid JSON or has no fields to show.
pub(super) fn humanize_json(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text.trim()).ok()?;
    let text = humanize_value(&value);
    (!text.is_empty()).then_some(text)
}

fn flatten_fields(prefix: &str, value: &Value, fields: &mut Vec<(String, String)>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_fields(&path, value, fields);
            }
        }
        Value::Array(items) if items.iter().all(|item| !item.is_object() && !item.is_array()) => {
            let text = items
                .iter()
                .filter_map(scalar_text)
                .filter(|text| !text.trim().is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            if !text.is_empty() {
                fields.push((prefix.to_owned(), text));
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                flatten_fields(&format!("{prefix}[{}]", index + 1), item, fields);
            }
        }
        Value::Null => {}
        Value::String(text) => {
            if !text.trim().is_empty() {
                fields.push((prefix.to_owned(), text.clone()));
            }
        }
        other => {
            if let Some(text) = scalar_text(other) {
                fields.push((prefix.to_owned(), text));
            }
        }
    }
}

/// Readable body for an unclassified tool result. Plain strings stay as
/// markdown; objects, arrays, and JSON encoded strings lose the JSON syntax.
fn generic_body(value: &Value) -> Option<Body> {
    match value {
        Value::String(text) => {
            if let Some(parsed) = parsed_input(value) {
                let humanized = humanize_value(parsed.as_ref());
                return (!humanized.is_empty()).then(|| Body::Literal(humanized.into()));
            }
            Some(Body::Markdown(text.clone().into()))
        }
        value => {
            let humanized = humanize_value(value);
            (!humanized.is_empty()).then(|| Body::Literal(humanized.into()))
        }
    }
}

fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Null => None,
        other => serde_json::to_string(other).ok(),
    }
}

fn field<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value
        .get(name)?
        .as_str()
        .filter(|text| !text.trim().is_empty())
}

fn first_field<'a>(value: &'a Value, names: &[&str]) -> Option<&'a str> {
    names.iter().find_map(|name| field(value, name))
}

fn records(value: &Value) -> &[Value] {
    value
        .as_array()
        .map_or_else(|| std::slice::from_ref(value), Vec::as_slice)
}

fn notices(records: &[Value]) -> Option<SharedString> {
    let text = records
        .iter()
        .flat_map(|record| match record.get("warnings") {
            Some(Value::Array(warnings)) => warnings.as_slice(),
            Some(warning) => std::slice::from_ref(warning),
            None => &[],
        })
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    (!text.trim().is_empty()).then(|| text.into())
}

fn read(value: &Value) -> Option<Output> {
    let records = records(value);
    let mut files = Vec::new();
    for record in records {
        let content = record.get("content")?.as_str()?;
        let code = if content.starts_with(HL_FILE_PREFIX) {
            content
                .lines()
                .skip(1)
                .filter_map(|line| {
                    let body = line
                        .split_once(HL_LINE_BODY_SEP)
                        .and_then(|(number, body)| {
                            (!number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
                                .then_some(body)
                        });
                    body.or_else(|| {
                        (line.trim() == "…"
                            || (line.starts_with("[…") && line.ends_with(" elided]")))
                        .then_some("…")
                    })
                })
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            content.to_owned()
        };
        if records.len() > 1
            && let Some(path) = field(record, "path")
        {
            files.push(format!("{path}\n{code}"));
        } else {
            files.push(code);
        }
    }
    let code = files.join("\n\n");
    Some(Output {
        body: (!code.is_empty()).then(|| Body::Literal(code.into())),
        warning: notices(records),
        ..Output::default()
    })
}

fn write(value: &Value) -> Option<Output> {
    let records = records(value);
    if records.is_empty() || !records.iter().all(|record| field(record, "path").is_some()) {
        return None;
    }
    Some(Output {
        warning: notices(records),
        ..Output::default()
    })
}

fn is_diff(text: &str) -> bool {
    text.starts_with("diff --git ")
        || text.starts_with("@@ ")
        || (text.starts_with("--- ")
            && text
                .lines()
                .nth(1)
                .is_some_and(|line| line.starts_with("+++ ")))
}

fn edit(value: &Value) -> Option<Output> {
    let records = records(value);
    let diff = records
        .iter()
        .filter_map(|record| field(record, "diff"))
        .filter(|diff| is_diff(diff))
        .collect::<Vec<_>>()
        .join("\n");
    let warning = notices(records);
    let dry_run = records
        .iter()
        .any(|record| record["dry_run"].as_bool() == Some(true));
    if diff.is_empty() && warning.is_none() && !dry_run {
        return None;
    }
    Some(Output {
        body: (!diff.is_empty()).then(|| Body::Diff(diff.into())),
        summary: dry_run.then(|| "Preview only".into()),
        warning,
        ..Output::default()
    })
}

fn search(kind: Kind, value: &Value) -> Option<Output> {
    let matches = value.get("matches")?.as_array()?;
    let lines = if kind == Kind::Glob {
        field(value, "formatted")
            .map(str::to_owned)
            .unwrap_or_else(|| {
                matches
                    .iter()
                    .filter_map(|entry| field(entry, "path"))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
    } else {
        matches
            .iter()
            .filter_map(|entry| {
                let path = field(entry, "path")?;
                let number = entry.get("line_number")?.as_u64()?;
                let line = entry.get("line")?.as_str()?;
                Some(format!("{path}:{number}: {line}"))
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    if !matches.is_empty() && lines.is_empty() {
        return None;
    }
    let truncated = [
        "limit_reached",
        "file_limit_reached",
        "per_file_limit_reached",
    ]
    .iter()
    .any(|key| value[*key].as_bool() == Some(true));
    let timed_out = value["timed_out"].as_bool() == Some(true);
    let summary = match matches.len() {
        1 => "1 match".to_owned(),
        count => format!("{count} matches"),
    };
    let warning = match (timed_out, truncated) {
        (true, _) => Some("Search timed out. Results are partial."),
        (_, true) => Some("Result limit reached."),
        _ => None,
    };
    Some(Output {
        body: (!lines.is_empty()).then(|| Body::Literal(lines.into())),
        summary: Some(summary.into()),
        warning: warning.map(SharedString::from),
        extra: field(value, "note").map(SharedString::new),
    })
}

fn questions(value: &Value) -> Option<Output> {
    let output = QuestionOutput::deserialize(value).ok()?;
    let text = output
        .questions
        .iter()
        .enumerate()
        .map(|(index, question)| {
            let answer = output
                .answers
                .iter()
                .find(|answer| answer.id == question.id)
                .or_else(|| output.answers.get(index))
                .and_then(|answer| {
                    answer
                        .answer
                        .clone()
                        .or_else(|| answer.selected.as_ref().map(|items| items.join(", ")))
                })
                .unwrap_or_else(|| "No answer".to_owned());
            format!("{}\n{answer}", question.question)
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    (!text.is_empty()).then(|| Output::with_body(Body::Literal(text.into())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn file_read_retains_indentation_and_marks_disjoint_ranges() {
        let content = "¶src/lib.rs#C0DE\n1| # source text\n2|     let x = 1;\n[…37 lines between ranges elided]\n40| }";
        let output = Kind::Read.output(
            json!([{"path": "src/lib.rs", "content": content}])
                .to_string()
                .into(),
        );
        assert!(matches!(output.body, Some(Body::Literal(text))
            if text.as_str() == "# source text\n    let x = 1;\n…\n}"));
        assert_eq!(
            Kind::Read
                .subject(&json!({"targets": [{"path": "src/lib.rs"}]}))
                .as_deref(),
            Some("src/lib.rs")
        );
    }

    #[test]
    fn edit_displays_a_diff_and_marks_dry_runs() {
        let diff = "--- a/file\n+++ b/file\n@@ -1 +1 @@\n-before\n+after";
        let output = Kind::Edit.output(
            json!([{"path": "file", "dry_run": true, "diff": diff}])
                .to_string()
                .into(),
        );
        assert!(matches!(output.body, Some(Body::Diff(text)) if text.as_str() == diff));
        assert_eq!(
            output.summary.as_ref().map(SharedString::as_str),
            Some("Preview only")
        );
        let external =
            Kind::Generic.output(format!("{}\n\n**Edited**", json!({"diff": diff})).into());
        assert!(matches!(external.body, Some(Body::Diff(text)) if text.as_str() == diff));
        assert_eq!(
            external.extra.as_ref().map(SharedString::as_str),
            Some("**Edited**")
        );
    }

    #[test]
    fn search_preserves_structured_paths_and_notes_after_hooks() {
        let result = json!({
            "matches": [{"path": "src/main.rs"}],
            "formatted": "src/\n    main.rs",
            "limit_reached": true,
            "note": "Use a narrower path."
        });
        let output = Kind::Glob.output(format!("{result}\n\n**Hook:** Additional context").into());
        assert!(matches!(output.body, Some(Body::Literal(text))
            if text.as_str() == "src/\n    main.rs"));
        assert_eq!(
            output.summary.as_ref().map(SharedString::as_str),
            Some("1 match")
        );
        assert!(output.warning.is_some());
        assert_eq!(
            output.extra.as_ref().map(SharedString::as_str),
            Some("Use a narrower path.\n\n**Hook:** Additional context")
        );
    }

    #[test]
    fn markdown_and_structured_results_use_different_body_renderers() {
        let markdown = Kind::WebFetch.output("# Title\n\n**Important**".into());
        assert!(matches!(markdown.body, Some(Body::Markdown(_))));
        let skill = Kind::SkillRead.output(r##"{"Read":{"skill":{"body":"# Workflow"}}}"##.into());
        assert!(matches!(skill.body, Some(Body::Markdown(text)) if text.as_str() == "# Workflow"));
        let structured = Kind::Generic.output(r#"{"ok":true}"#.into());
        assert!(matches!(structured.body, Some(Body::Literal(text))
            if text.as_str() == "ok: true"));
    }

    #[test]
    fn generic_output_is_humanized_without_json_syntax() {
        let output = Kind::Generic.output(
            json!([
                {"name": "nm-applet", "pid": 5703, "foreground": false},
                {"name": "ibus-extension-gtk3", "pid": 5723, "foreground": false}
            ])
            .to_string()
            .into(),
        );
        let Some(Body::Literal(text)) = output.body else {
            panic!("generic output should be literal text");
        };
        let mut lines: Vec<_> = text.lines().collect();
        lines.sort();
        assert_eq!(
            lines,
            vec![
                "[1].foreground: false",
                "[1].name: nm-applet",
                "[1].pid: 5703",
                "[2].foreground: false",
                "[2].name: ibus-extension-gtk3",
                "[2].pid: 5723",
            ]
        );
        assert!(!text.contains('{') && !text.contains('}'));
    }

    #[test]
    fn json_encoded_in_a_plain_string_output_is_also_humanized() {
        let raw = json!(r#"{"apps":[{"name":"nm-applet","pid":5703}]}"#).to_string();
        let output = Kind::Generic.output(raw.into());
        let Some(Body::Literal(text)) = output.body else {
            panic!("JSON encoded output should be literal text");
        };
        let mut lines: Vec<_> = text.lines().collect();
        lines.sort();
        assert_eq!(lines, vec!["apps[1].name: nm-applet", "apps[1].pid: 5703"]);
        assert!(!text.contains('{') && !text.contains('}'));
    }

    #[test]
    fn external_tool_names_map_to_their_renderer() {
        assert_eq!(Kind::of("Bash"), Kind::Bash);
        assert_eq!(Kind::of("run_shell_command"), Kind::Bash);
        assert_eq!(Kind::of("Read"), Kind::Read);
        assert_eq!(Kind::of("write_file"), Kind::Write);
        assert_eq!(Kind::of("Apply_Patch"), Kind::Edit);
        assert_eq!(Kind::of("glob"), Kind::Glob);
        assert_eq!(Kind::of("grep"), Kind::Grep);
        assert_eq!(Kind::of("web_fetch"), Kind::WebFetch);
        assert_eq!(Kind::of("WebSearch"), Kind::WebSearch);
        assert_eq!(Kind::of("ask_user"), Kind::Question);
        assert_eq!(Kind::of("task"), Kind::Subagent);
        assert_eq!(Kind::of("custom_tool"), Kind::Generic);
    }

    #[test]
    fn external_bash_extracts_commands_from_aliases_and_json_strings() {
        assert_eq!(
            command(&json!({"cmd": "cargo test"})).as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            command(&Value::String(r#"{"command":"ls -la"}"#.into())).as_deref(),
            Some("ls -la")
        );
        assert_eq!(
            command(&Value::String("ls -la".into())).as_deref(),
            Some("ls -la")
        );
        assert_eq!(
            Kind::Bash
                .subject(&json!({"command": "cargo test"}))
                .as_deref(),
            Some("cargo test")
        );
    }

    #[test]
    fn generic_input_is_flattened_without_json_syntax() {
        let mut fields = input_fields(&json!({
            "path": "src/lib.rs",
            "options": {"recursive": true, "depth": 2},
            "paths": ["a", "b"]
        }));
        fields.sort();
        assert_eq!(
            fields,
            vec![
                ("options.depth".into(), "2".into()),
                ("options.recursive".into(), "true".into()),
                ("path".into(), "src/lib.rs".into()),
                ("paths".into(), "a, b".into()),
            ]
        );
        let rendered = humanize_json(r#"{"command":"ls","env":{"A":"1"}}"#).unwrap();
        let mut lines: Vec<_> = rendered.lines().collect();
        lines.sort();
        assert_eq!(lines, vec!["command: ls", "env.A: 1"]);
        assert!(!rendered.contains('{') && !rendered.contains('"'));
    }
}
