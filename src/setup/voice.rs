//! Voice picker entries shared by graphical and terminal settings.

use std::path::PathBuf;

/// One selectable voice in the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceChoice {
    /// Speaker id persisted in `setup.json` → `voice.speaker`.
    pub speaker: i32,
    /// Published voice name (`pf_dora`).
    pub name: String,
    /// espeak-ng language code (`pt-br`) written to `voice.language`.
    pub language: String,
    /// Human-readable language (`Portuguese (Brazil)`), shown in the header.
    pub language_label: String,
    /// `female` or `male`.
    pub gender: String,
    /// Bundle label (`Kokoro v1.0`), shown in the header and searchable.
    pub model: String,
    /// The bundle directory this row belongs to when it is NOT the configured
    /// one; confirming the row switches `voice.model_dir` to it so a
    /// Portuguese voice of the v1.0 bundle can be picked from a list that was
    /// built around the v1.1 default.
    pub model_dir: Option<PathBuf>,
    /// Whether the voice needs an external frontend (every language except
    /// the bundles' English and Chinese lexicons).
    pub needs_phonemize: bool,
}

impl VoiceChoice {
    pub fn apply(&self, config: &mut super::VoiceConfig) {
        config.speaker = self.speaker;
        // English and Chinese already have a lexicon inside the bundle.
        config.language = if self.needs_phonemize {
            self.language.clone()
        } else {
            String::new()
        };
        if let Some(dir) = &self.model_dir {
            config.model_dir = dir.to_string_lossy().into_owned();
        }
    }
}

/// The catalog entries for the configured bundle (empty = the `speak`
/// default) PLUS every other complete Kokoro bundle installed beside it or in
/// another known model root (including the pre-rename `cosh` locations).
///
/// Listing the neighbours is what keeps the picker balanced across languages:
/// the recommended v1.1 bundle only has Chinese and English voices, so
/// Portuguese, Spanish, French, Hindi, Italian and Japanese live exclusively
/// in the v1.0 bundle. A row from another bundle carries that bundle's
/// directory, and confirming it switches `voice.model_dir` - the user never
/// has to edit `setup.json` to reach those voices. Bundles reached through two
/// directories (the configured path and the discovered one) are listed once,
/// and the configured path wins. A configured bundle that no longer exists is
/// dropped when another complete bundle is installed, because the engine would
/// fall back to that other bundle anyway.
///
/// Kept free-standing so the Settings value renderer and tests build the exact
/// same rows the dialog does.
#[cfg(feature = "speak")]
pub fn voice_choices(model_dir: &str) -> Vec<VoiceChoice> {
    let configured = model_dir_path(model_dir);
    let mut installed = configured
        .parent()
        .map(crate::speak::installed_bundles)
        .unwrap_or_default();
    for found in crate::speak::all_installed_bundles() {
        if !installed.contains(&found) {
            installed.push(found);
        }
    }
    // A configured bundle that is not on disk (deleted after setup) only
    // yields dead rows whose ids may not exist in the bundle the engine will
    // actually load; list the real bundles instead. With nothing installed the
    // configured rows stay, so the picker still shows what to download.
    let mut dirs = Vec::new();
    if configured.is_dir() || installed.is_empty() {
        dirs.push(configured.clone());
    }
    for found in installed {
        let duplicate = dirs.iter().any(|dir| bundle_of(dir) == bundle_of(&found));
        if !duplicate {
            dirs.push(found);
        }
    }
    let mut choices = Vec::new();
    for dir in dirs {
        let is_configured = dir == configured;
        for voice in crate::speak::voice_entries(&dir) {
            choices.push(VoiceChoice {
                speaker: voice.speaker,
                name: voice.name.to_string(),
                language: voice.language.to_string(),
                language_label: voice.language_label.to_string(),
                gender: voice.gender.to_string(),
                model: voice.bundle_label.to_string(),
                model_dir: (!is_configured).then(|| dir.clone()),
                needs_phonemize: voice.needs_phonemize(),
            });
        }
    }
    choices
}

/// The published bundle id a directory resolves to (`kokoro-multi-lang-v1_0`),
/// used to de-duplicate the configured and discovered paths of one bundle.
#[cfg(feature = "speak")]
fn bundle_of(dir: &std::path::Path) -> Option<&'static str> {
    crate::speak::voice_entries(dir)
        .first()
        .map(|voice| voice.bundle)
}

/// The bundle directory the picker reads: the configured one, or the
/// `speak` default when setup leaves it blank.
#[cfg(feature = "speak")]
pub fn model_dir_path(model_dir: &str) -> PathBuf {
    if model_dir.trim().is_empty() {
        crate::speak::default_model_dir()
    } else {
        PathBuf::from(model_dir.trim())
    }
}
