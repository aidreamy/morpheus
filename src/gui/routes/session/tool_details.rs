use gpui::SharedString;
use morpheus_sdk::hashline::format::{HL_FILE_PREFIX, HL_LINE_BODY_SEP};
use morpheus_tools::question::types::QuestionOutput;
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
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
        match tool {
            "fs_read" | "read" => Self::Read,
            "fs_write" | "write" => Self::Write,
            "fs_edit" | "fs_edit_lines" | "fs_ast_edit" | "edit" | "apply_patch" => Self::Edit,
            "find_glob" | "glob" => Self::Glob,
            "find_grep" | "grep" => Self::Grep,
            "web_fetch" | "webfetch" => Self::WebFetch,
            "web_search" | "websearch" => Self::WebSearch,
            "skills_read" => Self::SkillRead,
            "ask_questions" | "question" => Self::Question,
            "subagent_call" | "task" => Self::Subagent,
            _ => Self::Generic,
        }
    }

    pub(super) fn label(self, tool: &str) -> &str {
        match self {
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
        let subject = match self {
            Self::Read | Self::Write | Self::Edit => field(input, "filePath")
                .or_else(|| field(input, "path"))
                .or_else(|| field(input.get("targets")?.get(0)?, "path"))?,
            Self::Glob | Self::Grep => {
                let pattern = field(input, "pattern")?;
                let scope = field(input, "path").map(str::to_owned).or_else(|| {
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
            Self::WebFetch => field(input, "url")?,
            Self::WebSearch => field(input, "query")?,
            Self::SkillRead => field(input, "name")?,
            Self::Subagent => {
                let agent = field(input, "agent").or_else(|| field(input, "subagent_type"));
                let description = field(input, "description");
                return match (agent, description) {
                    (Some(agent), Some(description)) => Some(format!("{agent} · {description}")),
                    (agent, description) => agent.or(description).map(str::to_owned),
                };
            }
            Self::Question => {
                let questions = input.get("questions")?.as_array()?;
                let text = questions
                    .iter()
                    .filter_map(|question| field(question, "question"))
                    .collect::<Vec<_>>()
                    .join("\n");
                return (!text.is_empty()).then_some(text);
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
        .unwrap_or_else(|| {
            let body = match value {
                Value::String(text) => Body::Markdown(text.into()),
                value => Body::Literal(
                    serde_json::to_string_pretty(&value)
                        .map_or_else(|_| raw.clone(), SharedString::from),
                ),
            };
            Output::with_body(body)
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
        let body = match &self.body {
            Some(Body::Literal(text) | Body::Markdown(text) | Body::Diff(text)) => text.len(),
            None => 0,
        };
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

fn field<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value
        .get(name)?
        .as_str()
        .filter(|text| !text.trim().is_empty())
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
            if text.as_str() == "{\n  \"ok\": true\n}"));
    }
}
