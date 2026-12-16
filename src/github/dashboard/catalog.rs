use std::{collections::HashSet, sync::Arc};

use regex::{RegexSet, RegexSetBuilder};
use serde::Deserialize;
use xxhash_rust::xxh3::xxh3_128;

pub(in crate::github) const CATALOG_FILE: &str = ".morpheus-issues.json";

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
    guidance: String,
    #[serde(default)]
    review: String,
    #[serde(default)]
    impact: String,
}

impl PracticeCatalog {
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        let CatalogFile { practices } =
            serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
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
                .then_some("Add .morpheus-issues.json to configure recurring practices.")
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
        if self.title.trim().is_empty() || self.guidance.trim().is_empty() {
            return Err(invalid("title and guidance are required."));
        }
        if [&self.title, &self.guidance, &self.review, &self.impact]
            .into_iter()
            .any(|text| text.chars().any(char::is_control))
        {
            return Err(invalid(
                "title, guidance, review and impact must be single-line text without control characters.",
            ));
        }
        let mut phrases: Vec<_> = self.phrases.iter().map(|phrase| phrase.trim()).collect();
        if phrases.is_empty()
            || phrases
                .iter()
                .any(|phrase| phrase.is_empty() || phrase.chars().any(char::is_control))
        {
            return Err(invalid(
                "phrases must contain at least one nonempty single-line phrase, with no empty entries or control characters.",
            ));
        }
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
    let bytes = serde_json::to_vec(value).expect("practice identity is serializable");
    format!("{0:032x}", xxh3_128(&bytes))
}

#[cfg(any(debug_assertions, test))]
pub(in crate::github) fn fixture_catalog() -> PracticeCatalog {
    use std::sync::LazyLock;

    static FIXTURE: LazyLock<PracticeCatalog> = LazyLock::new(|| {
        PracticeCatalog::from_json(include_bytes!("fixtures/practices.json"))
            .expect("valid practice fixture")
    });
    FIXTURE.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_are_case_insensitive_and_regex_punctuation_is_literal() {
        let catalog = PracticeCatalog::from_json(br#"{
            "practices": [{"id":"literal", "title":"Literal", "phrases":["fallback (v2)"], "guidance":"Show the cause."}]
        }"#).unwrap();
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
        assert!(PracticeCatalog::default().practices.is_empty());
    }

    #[test]
    fn rejects_duplicates_and_empty_phrases() {
        let definition =
            r#"{"id":"same", "title":"Repeated", "phrases":["report"], "guidance":"Document it."}"#;
        let duplicate = format!(r#"{{"practices":[{definition},{definition}]}}"#);
        assert!(
            PracticeCatalog::from_json(duplicate.as_bytes())
                .unwrap_err()
                .contains("Duplicate practice ID")
        );
        let empty = format!(
            r#"{{"practices":[{}]}}"#,
            definition.replace(r#"["report"]"#, r#"[" "]"#)
        );
        assert!(
            PracticeCatalog::from_json(empty.as_bytes())
                .unwrap_err()
                .contains("phrases")
        );
    }
}
