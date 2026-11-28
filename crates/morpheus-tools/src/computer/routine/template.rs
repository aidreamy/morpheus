use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use xa11y::Selector;
use xa11y_core::selector::MatchOp;

use super::super::{
    ActAction, PointerAction, ReopenAction, SequenceStep, WaitState,
    recovery::scoped_selector,
    sequence::{Opener, prepare_steps},
};

pub type Parameters = BTreeMap<String, Value>;

#[derive(Debug, Clone, Copy, JsonSchema, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParameterKind {
    Text,
    Integer,
    Url,
}

#[derive(Debug, Clone, JsonSchema, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutineDefinition {
    /// Unique catalog ID using lowercase letters, digits and hyphens.
    pub id: String,
    /// Describe the reusable effect. Use general UI terminology only.
    pub purpose: String,
    /// A single selector for the top-level window, with no task-specific values.
    pub window: String,
    /// A visible UI marker inside that window required before sending any input.
    pub entry: String,
    /// Required parameter names and types. Use {{name}} in step text, values and quoted selector labels.
    pub parameters: BTreeMap<String, ParameterKind>,
    /// Start in the main window and finish there with a wait that verifies the durable result.
    pub steps: Vec<SequenceStep>,
    /// Reversible menu or panel openers, each tied to a 1-based action step.
    #[serde(default)]
    pub navigation: Vec<RoutineOpener>,
    /// Deadline for this routine, including scoped waits.
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, JsonSchema, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoutineOpener {
    pub step: usize,
    /// A reusable, static selector in the initial window.
    pub selector: String,
    pub action: ReopenAction,
}

pub(super) struct Plan {
    pub window: Selector,
    pub entry: Selector,
    pub steps: Vec<SequenceStep>,
    pub selectors: Vec<Option<Selector>>,
    pub openers: Vec<Option<Opener>>,
}

impl RoutineDefinition {
    pub(super) fn bind(&self, values: &Parameters) -> Result<Plan, String> {
        if !valid_id(&self.id) || self.purpose.trim().is_empty() || self.purpose.len() > 240 {
            return Err("provide a lowercase routine ID and a short reusable purpose".into());
        }
        if self.parameters.len() > 16 || values.len() != self.parameters.len() {
            return Err("provide exactly the declared routine parameters (up to 16)".into());
        }
        let values = self
            .parameters
            .iter()
            .map(|(name, kind)| {
                if !valid_id(name) && !valid_id(&name.replace('_', "-")) {
                    return Err(format!("invalid parameter name {name:?}"));
                }
                let value = values
                    .get(name)
                    .ok_or_else(|| format!("missing parameter {name:?}"))?;
                Ok((name.as_str(), kind.bind(name, value)?))
            })
            .collect::<Result<BTreeMap<_, _>, String>>()?;

        let window = static_selector(&self.window)?;
        if window.segments.len() != 1 {
            return Err("the routine window requires a single selector".into());
        }
        let entry = static_selector(&self.entry)?;
        let mut used = BTreeSet::new();
        let mut steps = self.steps.clone();
        for step in &mut steps {
            match step {
                SequenceStep::Act {
                    selector,
                    action,
                    value,
                    numeric_value,
                    range,
                    reopen,
                } => {
                    edit_selector(selector, &values, &mut used)?;
                    if reopen.is_some() || numeric_value.is_some() || range.is_some() {
                        return Err(
                            "routine actions use semantic navigation and parameterized values"
                                .into(),
                        );
                    }
                    if matches!(action, Some(ActAction::PerformAction)) {
                        return Err(
                            "saved routines require an explicit standard semantic action".into(),
                        );
                    }
                    edit_value(value, &values, &mut used)?;
                }
                SequenceStep::Text { selector, text } => {
                    edit_selector(selector, &values, &mut used)?;
                    *text = bind_value(text, &values, &mut used)?;
                }
                SequenceStep::Wait {
                    selector, value, ..
                } => {
                    edit_selector(selector, &values, &mut used)?;
                    edit_value(value, &values, &mut used)?;
                }
                SequenceStep::Pointer {
                    selector, action, ..
                } => {
                    if *action == Some(PointerAction::Down) {
                        return Err("saved routines use complete input gestures".into());
                    }
                    edit_selector(selector, &values, &mut used)?;
                }
                SequenceStep::Key { selector, .. } | SequenceStep::EnterDialog { selector } => {
                    edit_selector(selector, &values, &mut used)?;
                }
                SequenceStep::LeaveDialog => {}
                SequenceStep::KeyDown { .. }
                | SequenceStep::KeyUp { .. }
                | SequenceStep::PointerUp => {
                    return Err("saved routines use complete input gestures".into());
                }
            }
        }
        if used.len() != values.len() {
            return Err("every declared parameter must occur in the routine template".into());
        }
        let selectors = prepare_steps(&steps, self.timeout_ms, None)?;
        if !matches!(
            steps.last(),
            Some(SequenceStep::Wait {
                state: None | Some(WaitState::Visible | WaitState::Attached),
                ..
            })
        ) || !steps.iter().any(|step| {
            matches!(
                step,
                SequenceStep::Act { .. }
                    | SequenceStep::Text { .. }
                    | SequenceStep::Pointer { .. }
                    | SequenceStep::Key { .. }
            )
        }) {
            return Err(
                "a routine needs an action and a final wait for a visible record or exact value"
                    .into(),
            );
        }
        let mut dialog = false;
        let mut openers: Vec<_> = (0..steps.len()).map(|_| None).collect();
        for (index, step) in steps.iter().enumerate() {
            match step {
                SequenceStep::EnterDialog { .. } => dialog = true,
                SequenceStep::LeaveDialog => dialog = false,
                _ => {}
            }
            for opener in self
                .navigation
                .iter()
                .filter(|opener| opener.step == index + 1)
            {
                if dialog || !matches!(step, SequenceStep::Act { .. }) || openers[index].is_some() {
                    return Err(
                        "each reversible opener must belong to one action in the original window"
                            .into(),
                    );
                }
                openers[index] = Some(Opener::Semantic {
                    source: opener.selector.clone(),
                    selector: static_selector(&opener.selector)?,
                    action: opener.action,
                });
            }
        }
        if dialog
            || self
                .navigation
                .iter()
                .any(|opener| !(1..=steps.len()).contains(&opener.step))
        {
            return Err("return to the original window before verifying the result".into());
        }
        Ok(Plan {
            window,
            entry,
            steps,
            selectors,
            openers,
        })
    }
}

impl ParameterKind {
    fn bind(self, name: &str, value: &Value) -> Result<String, String> {
        match self {
            Self::Integer => value.as_i64().map(|number| number.to_string()),
            Self::Text => value
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 4096)
                .map(str::to_owned),
            Self::Url => value
                .as_str()
                .filter(|s| {
                    s.len() <= 4096
                        && reqwest::Url::parse(s).is_ok_and(|url| {
                            matches!(url.scheme(), "http" | "https") && url.host().is_some()
                        })
                })
                .map(str::to_owned),
        }
        .ok_or_else(|| format!("invalid value for parameter {name:?} ({self:?})"))
    }
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.as_bytes()[0].is_ascii_lowercase()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn parse_selector(source: &str) -> Result<Selector, String> {
    if source.len() > 1024 {
        return Err("routine selectors must be at most 1024 bytes".into());
    }
    let selector = scoped_selector(source)?;
    for segment in &selector.segments {
        for filter in &segment.simple.filters {
            if filter.op != MatchOp::Exact
                || !matches!(filter.attr.as_str(), "name" | "description" | "value")
                || (filter.attr == "value" && !filter.value.contains("{{"))
            {
                return Err(
                    "use exact semantic labels or parameterized values in routine selectors".into(),
                );
            }
        }
    }
    Ok(selector)
}

fn static_selector(source: &str) -> Result<Selector, String> {
    if source.contains("{{") || source.contains("}}") {
        return Err("entry and navigation selectors must use fixed UI labels".into());
    }
    parse_selector(source)
}

fn edit_selector<'a>(
    source: &mut String,
    values: &BTreeMap<&'a str, String>,
    used: &mut BTreeSet<&'a str>,
) -> Result<(), String> {
    let selector = parse_selector(source)?;
    let placeholders = selector
        .segments
        .iter()
        .flat_map(|segment| &segment.simple.filters)
        .map(|filter| filter.value.matches("{{").count())
        .sum::<usize>();
    if placeholders != source.matches("{{").count() {
        return Err("selector parameters must occur inside quoted attribute values".into());
    }
    let mut quote = None;
    let rendered = expand(source, values, used, |prefix, value| {
        for ch in prefix.chars() {
            match quote {
                Some(current) if ch == current => quote = None,
                None if ch == '\'' || ch == '"' => quote = Some(ch),
                _ => {}
            }
        }
        let delimiter = quote.ok_or("selector parameters require a quoted attribute value")?;
        if value.contains(delimiter) || value.chars().any(char::is_control) {
            return Err("a parameter contains a character that its selector cannot quote".into());
        }
        Ok(())
    })?;
    *source = rendered;
    Ok(())
}

fn bind_value<'a>(
    template: &str,
    values: &BTreeMap<&'a str, String>,
    used: &mut BTreeSet<&'a str>,
) -> Result<String, String> {
    if !template.starts_with("{{")
        || !template.ends_with("}}")
        || template.matches("{{").count() != 1
    {
        return Err("routine text and values must be a single {{parameter}}".into());
    }
    expand(template, values, used, |_, _| Ok(()))
}

fn edit_value<'a>(
    value: &mut Option<String>,
    values: &BTreeMap<&'a str, String>,
    used: &mut BTreeSet<&'a str>,
) -> Result<(), String> {
    if let Some(value) = value {
        *value = bind_value(value, values, used)?;
    }
    Ok(())
}

fn expand<'a>(
    mut source: &str,
    values: &BTreeMap<&'a str, String>,
    used: &mut BTreeSet<&'a str>,
    mut check: impl FnMut(&str, &str) -> Result<(), String>,
) -> Result<String, String> {
    let mut output = String::new();
    while let Some((prefix, rest)) = source.split_once("{{") {
        let (name, tail) = rest.split_once("}}").ok_or("unclosed routine parameter")?;
        let (name, value) = values
            .get_key_value(name)
            .ok_or_else(|| format!("unknown routine parameter {name:?}"))?;
        check(prefix, value)?;
        used.insert(*name);
        output.push_str(prefix);
        output.push_str(value);
        source = tail;
    }
    if source.contains("}}") {
        return Err("unexpected closing routine parameter".into());
    }
    output.push_str(source);
    Ok(output)
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use serde_json::json;

    pub(in crate::computer::routine) fn example() -> RoutineDefinition {
        serde_json::from_value(json!({
            "id":"example", "purpose":"Create a project", "window":"window[name='Projects']",
            "entry":"button[name='New project']", "parameters":{"name":"text"},
            "steps":[
                {"kind":"act","selector":"text_field[name='Name']","action":"set_value","value":"{{name}}"},
                {"kind":"wait","selector":"button[name='Project {{name}}']"}
            ]
        })).unwrap()
    }

    #[test]
    fn reject_literal_values_and_invalid_selector_parameters_before_input() {
        let mut definition = example();
        let name = |value: &str| [("name".into(), json!(value))].into_iter().collect();
        assert!(definition.bind(&name("A, [quoted]")).is_ok());
        assert!(definition.bind(&name("x'], button[name='Else")).is_err());
        assert!(definition.bind(&Parameters::new()).is_err());

        let SequenceStep::Act { value, .. } = &mut definition.steps[0] else {
            unreachable!()
        };
        *value = Some("private canary".into());
        assert!(definition.bind(&name("Demo")).is_err());
    }

    #[test]
    fn saved_routines_require_a_positive_outcome_and_no_session_input_holds() {
        let mut definition = example();
        let values = [("name".into(), json!("Demo"))].into_iter().collect();
        let SequenceStep::Wait { state, .. } = &mut definition.steps[1] else {
            unreachable!()
        };
        *state = Some(WaitState::Hidden);
        assert!(definition.bind(&values).is_err());

        let mut definition = example();
        definition.steps.insert(
            0,
            SequenceStep::KeyDown {
                selector: "text_field".into(),
                key: "shift".into(),
            },
        );
        assert!(definition.bind(&values).is_err());
    }
}
