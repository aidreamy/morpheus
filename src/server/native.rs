//! Wire types for native provider history on the owning station.

use serde::{Deserialize, Serialize};

use crate::session::native_history;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeSource {
    Opencode,
    Kilo,
}

impl NativeSource {
    pub(super) fn source(self) -> native_history::Source {
        match self {
            Self::Opencode => native_history::Source::OpenCode,
            Self::Kilo => native_history::Source::Kilo,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeEntry {
    pub id: String,
    pub title: String,
    pub workspace: String,
    pub created_at: u64,
    pub updated_at: u64,
}

impl From<native_history::Entry> for NativeEntry {
    fn from(entry: native_history::Entry) -> Self {
        Self {
            id: entry.id,
            title: entry.title,
            workspace: entry.workspace.to_string_lossy().into_owned(),
            created_at: entry.created_at,
            updated_at: entry.updated_at,
        }
    }
}

impl NativeEntry {
    pub(super) fn into_entry(self) -> native_history::Entry {
        native_history::Entry {
            id: self.id,
            title: self.title,
            workspace: std::path::PathBuf::from(self.workspace),
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeCatalog {
    pub entries: Vec<NativeEntry>,
    pub diagnostics: Option<String>,
}
