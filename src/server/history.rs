use std::collections::{BTreeMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::session::store::{SessionStore, SessionSummary};
use crate::session::{native_history::is_native_session, snapshots};
use crate::types::Message;
use crate::util::rpc_error::RpcError;

pub(super) const PAGE_BYTES: usize = 4 * 1024 * 1024;
const PAGE_ITEMS: usize = 64;
const DISPLAY_TITLE_BYTES: usize = 4096;

pub(super) const SESSION_NOT_FOUND: i32 = -32004;
pub(super) const SESSION_UNREADABLE: i32 = -32005;
const CATALOG_UNAVAILABLE: i32 = -32006;
pub(super) const TRANSCRIPT_CHANGED: i32 = -32007;
pub(super) const ITEM_TOO_LARGE: i32 = -32008;

#[derive(Debug, Serialize, Deserialize)]
pub struct CatalogPage {
    pub rows: Vec<SessionSummary>,
    pub next: Option<String>,
    /// Number of files with unreadable, oversized, or conflicting history.
    /// Unambiguous rows are still returned.
    pub unreadable_files: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranscriptCursor {
    session_id: String,
    revision: u64,
    offset: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TranscriptPage {
    pub messages: Vec<Message>,
    pub next: Option<TranscriptCursor>,
}

/// A complete visit of the local catalog. The revision can be used for
/// subsequent conditional refreshes of this workspace.
#[derive(Debug)]
pub struct CatalogSnapshot {
    pub revision: u64,
    pub rows: Vec<SessionSummary>,
    pub unreadable_files: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct CatalogUpdate {
    pub revision: u64,
    pub first: CatalogPage,
}

/// Cap a title at the display limit, on a character boundary.
pub(super) fn bound_display_title(title: &mut String) {
    if title.len() <= DISPLAY_TITLE_BYTES {
        return;
    }
    let suffix = '…';
    let end = title.floor_char_boundary(DISPLAY_TITLE_BYTES - suffix.len_utf8());
    title.truncate(end);
    title.push(suffix);
}

pub(super) fn bound_summary(summary: &mut SessionSummary) -> Result<(), RpcError> {
    bound_display_title(&mut summary.title);
    bounded_prefix(std::slice::from_ref(summary))?;
    Ok(())
}

struct IndexedFile {
    revision: u64,
    rows: Vec<SessionSummary>,
    branch_ids: Vec<String>,
    incomplete: bool,
}

impl IndexedFile {
    fn load(path: &Path) -> io::Result<Self> {
        let (mut rows, branch_ids, revision, complete) = SessionStore::read_catalog_file(path)?;
        let original_count = rows.len();
        rows.retain_mut(|row| {
            bound_display_title(&mut row.title);
            bounded_prefix(std::slice::from_ref(row)).is_ok()
        });
        let incomplete = original_count != rows.len() || !complete;
        if incomplete {
            log::warn!("incomplete catalog metadata from {}", path.display());
        }
        Ok(Self {
            revision,
            rows,
            branch_ids,
            incomplete,
        })
    }
}

/// Each poll checks directory metadata. A file is replayed only when its
/// observed revision changes or the previous attempt failed.
#[derive(Default)]
pub(super) struct CatalogIndex {
    files: BTreeMap<PathBuf, IndexedFile>,
    snapshot: Option<Arc<Catalog>>,
}

impl CatalogIndex {
    pub(super) fn refresh(&mut self, store: &SessionStore) -> Result<Arc<Catalog>, RpcError> {
        self.scan(store).map_err(|error| {
            log::warn!("app server could not read the session catalog: {error}");
            RpcError::new(CATALOG_UNAVAILABLE, "Session catalog is unavailable")
        })
    }

    fn scan(&mut self, store: &SessionStore) -> io::Result<Arc<Catalog>> {
        let mut paths = Vec::new();
        for entry in std::fs::read_dir(store.sessions_dir())? {
            let path = entry?.path();
            if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                paths.push(path);
            }
        }
        paths.sort_unstable();

        let mut files = BTreeMap::new();
        let mut hash = DefaultHasher::new();
        let mut unreadable_files = 0;
        for path in paths {
            let file = snapshots::file_revision(&path).and_then(|revision| {
                if let Some(old) = self
                    .files
                    .remove(&path)
                    .filter(|old| old.revision == revision)
                {
                    Ok(old)
                } else {
                    match IndexedFile::load(&path) {
                        Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                            log::warn!(
                                "failed to load session history {}: {error}",
                                path.display()
                            );
                            Ok(IndexedFile {
                                revision,
                                rows: Vec::new(),
                                branch_ids: Vec::new(),
                                incomplete: true,
                            })
                        }
                        result => result,
                    }
                }
            });
            match file {
                Ok(file) => {
                    (&path, Some(file.revision), file.incomplete).hash(&mut hash);
                    unreadable_files += usize::from(file.incomplete);
                    files.insert(path, file);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    (&path, None::<u64>, true).hash(&mut hash);
                    unreadable_files += 1;
                    log::warn!("failed to load session history {}: {error}", path.display());
                }
            }
        }
        self.files = files;
        let revision = hash.finish();
        if let Some(snapshot) = &self.snapshot
            && snapshot.revision == revision
        {
            return Ok(Arc::clone(snapshot));
        }
        // The cursor and editable selection both use a single logical id.
        // Count conflicts even when one history represents a deleted branch.
        let mut seen = HashSet::new();
        let conflicts: HashSet<&str> = self
            .files
            .values()
            .flat_map(|file| file.branch_ids.iter().map(String::as_str))
            .filter(|id| !seen.insert(*id))
            .collect();
        let mut rows = Vec::new();
        for (path, file) in &self.files {
            if file
                .branch_ids
                .iter()
                .any(|id| conflicts.contains(id.as_str()))
            {
                unreadable_files += usize::from(!file.incomplete);
                log::warn!("omitted conflicting session ids from {}", path.display());
            }
            rows.extend(
                file.rows
                    .iter()
                    .filter(|row| !conflicts.contains(row.session_id.as_str()))
                    .cloned(),
            );
        }
        rows.sort_by(|a, b| b.session_id.cmp(&a.session_id));
        let snapshot = Arc::new(Catalog {
            rows,
            revision,
            unreadable_files,
        });
        self.snapshot = Some(Arc::clone(&snapshot));
        Ok(snapshot)
    }
}

pub(super) struct Catalog {
    rows: Vec<SessionSummary>,
    pub(super) revision: u64,
    unreadable_files: usize,
}

impl Catalog {
    pub(super) fn incomplete(&self) -> bool {
        self.unreadable_files != 0
    }

    pub(super) fn contains(&self, id: &str) -> bool {
        self.rows
            .binary_search_by(|row| id.cmp(row.session_id.as_str()))
            .is_ok()
    }

    pub(super) fn page(&self, before: Option<&str>) -> Result<CatalogPage, RpcError> {
        let first = before.map_or(0, |id| {
            self.rows
                .partition_point(|row| row.session_id.as_str() >= id)
        });
        let remaining = &self.rows[first..];
        let count = bounded_prefix(remaining)?;
        let next = (count < remaining.len()).then(|| remaining[count - 1].session_id.clone());
        Ok(CatalogPage {
            rows: remaining[..count].to_vec(),
            next,
            unreadable_files: self.unreadable_files,
        })
    }
}

pub(super) fn transcript(
    store: &SessionStore,
    session_id: &str,
    cursor: Option<TranscriptCursor>,
    edit_revision: Option<u64>,
) -> Result<TranscriptPage, RpcError> {
    if cursor
        .as_ref()
        .is_some_and(|cursor| cursor.session_id != session_id)
    {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "Transcript cursor belongs to another session",
        ));
    }
    let (branch, revision) = store
        .read_branch(session_id)
        .map_err(|error| {
            log::warn!("app server could not resolve session history: {error}");
            RpcError::new(SESSION_UNREADABLE, "Could not read session history")
        })?
        .filter(|(branch, _)| !is_native_session(&branch.session))
        .ok_or_else(|| {
            RpcError::new(
                SESSION_NOT_FOUND,
                "Session is unavailable in this workspace",
            )
        })?;

    if edit_revision.is_some_and(|expected| expected != revision) {
        return Err(RpcError::new(
            TRANSCRIPT_CHANGED,
            "Editable history changed; close and reopen it",
        ));
    }

    let offset = if let Some(cursor) = cursor {
        if cursor.revision != revision {
            return Err(RpcError::new(
                TRANSCRIPT_CHANGED,
                "Transcript changed; reopen it to continue",
            ));
        }
        cursor.offset
    } else {
        0
    };
    let remaining = branch
        .session
        .messages
        .get(offset..)
        .ok_or_else(|| RpcError::new(RpcError::INVALID_PARAMS, "Invalid transcript cursor"))?;
    let count = bounded_prefix(remaining)?;
    let next = (count < remaining.len()).then(|| TranscriptCursor {
        session_id: session_id.to_owned(),
        revision,
        offset: offset + count,
    });

    Ok(TranscriptPage {
        messages: remaining[..count].to_vec(),
        next,
    })
}

/// Count serialized bytes without retaining another copy of a large
/// attachment. The budget includes each item's array separator.
fn bounded_prefix<T: Serialize>(items: &[T]) -> Result<usize, RpcError> {
    let mut budget = PageBudget(PAGE_BYTES);
    let mut count = 0;
    for item in items.iter().take(PAGE_ITEMS) {
        if budget.write_all(b",").is_err() {
            break;
        }
        match serde_json::to_writer(&mut budget, item) {
            Ok(()) => count += 1,
            Err(error) if error.is_io() => break,
            Err(error) => {
                log::error!("failed to serialize a history page item: {error}");
                return Err(RpcError::new(
                    RpcError::INTERNAL,
                    "Could not serialize history",
                ));
            }
        }
    }
    if count == 0 && !items.is_empty() {
        return Err(RpcError::new(
            ITEM_TOO_LARGE,
            "A history item exceeds the response size limit",
        ));
    }
    Ok(count)
}

struct PageBudget(usize);

impl Write for PageBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::WriteZero)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
