use std::{collections::HashSet, sync::Arc};

use regex::{RegexSet, RegexSetBuilder};
use serde::Deserialize;
use xxhash_rust::xxh3::xxh3_128;

pub(in crate::github) const CATALOG_FILE: &str = "practice-catalog.toml";

#[derive(Clone, Debug, Default)]
pub struct PracticeCatalog {
    pub(super) practices: Vec<Arc<Practice>>,
    revision: Option<String>,
    notice: Option<String>,
}

#[derive(Debug)]
pub struct Practice {
    pub rule_id: String,
    pub title: String,
    pub impact: String,
    pub guidance: String,
    pub review: String,
    pub(super) measurement_key: String,
    pub(super) phrases: RegexSet,
}

impl Practice {
    pub(in crate::github) fn has_rule(&self) -> bool {
        !self.guidance.is_empty() || !self.review.is_empty()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CatalogFile {
    practices: Vec<Definition>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Definition {
    id: String,
    title: String,
    phrases: Vec<String>,
    #[serde(default)]
    guidance: String,
    #[serde(default)]
    review: String,
    #[serde(default)]
    impact: String,
}

impl PracticeCatalog {
    // People maintain this catalog by hand. TOML supports comments alongside
    // each practice and gives each entry its own `[[practices]]` block.
    pub fn from_toml(source: &str) -> Result<Self, String> {
        let CatalogFile { practices } =
            toml::from_str(source).map_err(|error| error.to_string())?;
        let mut ids = HashSet::new();
        let mut compiled = Vec::with_capacity(practices.len());
        for definition in practices {
            if !ids.insert(definition.id.clone()) {
                return Err(format!("Duplicate practice ID {:?}.", definition.id));
            }
            compiled.push(Arc::new(definition.compile()?));
        }
        compiled.sort_by(|a, b| a.rule_id.cmp(&b.rule_id));
        let revision = (!compiled.is_empty()).then(|| {
            let labels: Vec<_> = compiled
                .iter()
                .map(|rule| {
                    (
                        &rule.measurement_key,
                        &rule.title,
                        &rule.guidance,
                        &rule.review,
                        &rule.impact,
                    )
                })
                .collect();
            digest(&labels)
        });
        Ok(Self {
            notice: compiled
                .is_empty()
                .then(|| "The practice catalog is empty.".into()),
            practices: compiled,
            revision,
        })
    }

    pub(in crate::github) fn unavailable(message: String) -> Self {
        Self {
            notice: Some(message),
            ..Self::default()
        }
    }

    pub fn notice(&self) -> Option<&str> {
        self.notice.as_deref().or_else(|| {
            self.practices
                .is_empty()
                .then_some("Add .morpheus/practice-catalog.toml to configure recurring practices.")
        })
    }

    pub(in crate::github) fn awaiting_measurement(mut self) -> Self {
        if self.revision.is_some() {
            self.notice = Some("Refresh to see findings for this practice catalog.".into());
        }
        self
    }

    pub(in crate::github) fn revision(&self) -> Option<&str> {
        self.revision.as_deref()
    }

    pub(super) fn title_for(&self, key: &str) -> Option<&str> {
        self.practices
            .iter()
            .find(|rule| rule.measurement_key == key)
            .map(|rule| rule.title.as_str())
    }
}

impl Definition {
    fn compile(self) -> Result<Practice, String> {
        let invalid = |message: &str| format!("Practice {:?}: {message}", self.id);
        if self.id.is_empty()
            || !self.id.bytes().all(|ch| {
                ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, b'-' | b'_')
            })
        {
            return Err(invalid(
                "use lowercase ASCII letters, digits, hyphens or underscores for the ID.",
            ));
        }
        if self.title.trim().is_empty() {
            return Err(invalid("title is required."));
        }
        if [&self.title, &self.guidance, &self.review, &self.impact]
            .into_iter()
            .any(|text| text.chars().any(char::is_control))
        {
            return Err(invalid(
                "title, guidance, review and impact must be single-line text without control characters.",
            ));
        }
        if self.phrases.is_empty()
            || self
                .phrases
                .iter()
                .any(|phrase| phrase.trim().is_empty() || phrase.chars().any(char::is_control))
        {
            return Err(invalid(
                "phrases must contain at least one nonempty single-line phrase, with no empty entries or control characters.",
            ));
        }
        let mut phrases: Vec<_> = self.phrases.iter().map(|phrase| phrase.trim()).collect();
        phrases.sort_unstable();
        phrases.dedup();
        let measurement_key = digest(&(&self.id, &phrases));
        let phrases = RegexSetBuilder::new(phrases.into_iter().map(regex::escape))
            .case_insensitive(true)
            .build()
            .map_err(|error| invalid(&format!("could not compile phrases: {error}")))?;
        Ok(Practice {
            rule_id: self.id,
            title: self.title.trim().into(),
            impact: self.impact.trim().into(),
            guidance: self.guidance.trim().into(),
            review: self.review.trim().into(),
            measurement_key,
            phrases,
        })
    }
}

fn digest(value: &impl serde::Serialize) -> String {
    // Keep history keys tied to validated values and their established
    // encoding. Comments and layout in the catalog have no effect on them.
    let bytes = serde_json::to_vec(value).expect("practice identity is serializable");
    format!("{0:032x}", xxh3_128(&bytes))
}

#[cfg(any(debug_assertions, test))]
pub(in crate::github) fn fixture_catalog() -> PracticeCatalog {
    use std::sync::LazyLock;

    static FIXTURE: LazyLock<PracticeCatalog> = LazyLock::new(|| {
        PracticeCatalog::from_toml(include_str!("fixtures/practices.toml"))
            .expect("valid practice fixture")
    });
    FIXTURE.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRACTICE: &str = r#"
# Record the wording used in reviews.
[[practices]]
id = "literal"
title = "Literal"
phrases = ['fallback (v2)']
guidance = "Show the cause."
"#;

    #[test]
    fn phrases_are_case_insensitive_and_regex_punctuation_is_literal() {
        let catalog = PracticeCatalog::from_toml(PRACTICE).unwrap();
        let practice = &catalog.practices[0];
        assert!(
            practice
                .phrases
                .is_match("The FALLBACK (V2) loses the cause.")
        );
        assert!(
            !practice
                .phrases
                .is_match("The fallback v2 loses the cause.")
        );
        assert!(!practice.phrases.is_match(&practice.guidance));
        assert!(practice.review.is_empty());
        assert!(practice.impact.is_empty());
    }

    #[test]
    fn rejects_invalid_toml_and_schema() {
        for (source, expected) in [
            ("[[practices]".into(), "parse error"),
            (format!("unexpected = true\n{PRACTICE}"), "unknown field"),
            (format!("{PRACTICE}unexpected = true\n"), "unknown field"),
            (format!("{PRACTICE}id = \"another\"\n"), "duplicate key"),
            (PRACTICE.replace("title = \"Literal\"", ""), "title"),
            (
                PRACTICE.replace("['fallback (v2)']", "'fallback (v2)'"),
                "sequence",
            ),
        ] {
            let error = PracticeCatalog::from_toml(&source).unwrap_err();
            assert!(error.contains(expected), "expected {expected:?} in {error}");
        }
    }

    #[test]
    fn validates_practice_ids_and_single_line_values() {
        for (source, expected) in [
            (format!("{PRACTICE}{PRACTICE}"), "Duplicate practice ID"),
            (
                PRACTICE.replace("id = \"literal\"", "id = \"Invalid ID\""),
                "ASCII",
            ),
            (
                PRACTICE.replace("title = \"Literal\"", "title = \" \""),
                "title",
            ),
            (PRACTICE.replace("['fallback (v2)']", "[]"), "phrases"),
            (PRACTICE.replace("['fallback (v2)']", "['  ']"), "phrases"),
            (
                PRACTICE.replace("['fallback (v2)']", r#"["fallback\n"]"#),
                "phrases",
            ),
            (
                PRACTICE.replace("Show the cause.", r"Show the cause.\nThen retry."),
                "single-line",
            ),
        ] {
            let error = PracticeCatalog::from_toml(&source).unwrap_err();
            assert!(error.contains(expected), "expected {expected:?} in {error}");
        }
    }

    #[test]
    fn comments_and_phrase_formatting_keep_the_same_history_keys() {
        let original = PracticeCatalog::from_toml(PRACTICE).unwrap();
        let edited = PRACTICE.replace(
            "phrases = ['fallback (v2)']",
            "phrases = [\n  '  fallback (v2)  ', # Existing phrase\n  'fallback (v2)',\n]",
        );
        let edited = PracticeCatalog::from_toml(&edited).unwrap();
        assert_eq!(original.revision(), edited.revision());
        assert_eq!(
            original.practices[0].measurement_key,
            edited.practices[0].measurement_key
        );
    }

    #[test]
    fn rule_preview_uses_guidance_and_review_from_toml() {
        use crate::github::issues::RulePreview;

        let source = format!("{PRACTICE}review = 'Check the failure path.'\n");
        let catalog = PracticeCatalog::from_toml(&source).unwrap();
        let root = tempfile::tempdir().unwrap();
        let preview = RulePreview::read(root.path(), &catalog.practices[0])
            .unwrap()
            .unwrap();
        assert!(
            preview
                .addition
                .contains("- When implementing: Show the cause.")
        );
        assert!(
            preview
                .addition
                .contains("- Before finishing: Check the failure path.")
        );
        assert!(!preview.path.exists());
    }

    #[test]
    fn rule_preview_can_include_only_a_review_check() {
        use crate::github::issues::RulePreview;

        let detection = PRACTICE.replace("guidance = \"Show the cause.\"\n", "");
        let root = tempfile::tempdir().unwrap();
        let catalog = PracticeCatalog::from_toml(&detection).unwrap();
        assert!(
            RulePreview::read(root.path(), &catalog.practices[0])
                .unwrap()
                .is_none()
        );

        let catalog =
            PracticeCatalog::from_toml(&format!("{detection}review = 'Check the failure path.'\n"))
                .unwrap();
        let preview = RulePreview::read(root.path(), &catalog.practices[0])
            .unwrap()
            .unwrap();
        assert!(
            preview
                .addition
                .contains("- Before finishing: Check the failure path.")
        );
        assert!(!preview.addition.contains("When implementing"));
    }
}
