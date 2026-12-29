use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::session::{
    native_history::is_native_session,
    store::{EditorRenameOutcome, SessionOpenError, SessionStore, safe_history_id},
};
use crate::util::rpc_error::RpcError;

use super::history::{Catalog, SESSION_NOT_FOUND, SESSION_UNREADABLE, TRANSCRIPT_CHANGED};
use super::turn::TurnTarget;

pub(super) const DELETE_BATCH_SIZE: usize = 64;
pub(super) const MAX_SESSION_ID_BYTES: usize = 241;

#[derive(Serialize, Deserialize)]
pub struct DeleteBatch {
    pub deleted: usize,
    pub kept: usize,
    pub indeterminate: usize,
    pub linked: Vec<String>,
}

/// Delete IDs from one catalog selection. Linked children can be retried
/// after a selected parent has been deleted, including across batches.
pub(super) fn delete_batch(
    store: &SessionStore,
    catalog: &Catalog,
    ids: Vec<String>,
) -> DeleteBatch {
    let mut claimed = Vec::new();
    let mut kept = 0;
    let mut indeterminate = 0;
    for id in ids {
        if !catalog.contains(&id) {
            // The catalog cannot distinguish an absent history from one that
            // was already removed or is hidden by an incomplete scan.
            indeterminate += 1;
        } else if store.claim_session(&id).is_ok() {
            claimed.push(id);
        } else {
            kept += 1;
        }
    }
    let result = store.delete_catalog_sessions(claimed.clone());
    for id in &claimed {
        store.release_session_lock(id);
    }
    DeleteBatch {
        deleted: result.deleted,
        kept: kept + result.kept,
        indeterminate: indeterminate + result.indeterminate,
        linked: result.linked,
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct SessionDraft {
    pub session_id: String,
    pub created_at: u64,
}

const MAX_OPEN_SESSIONS: usize = 32;
const MAX_TITLE_BYTES: usize = 4096;
const SESSION_BUSY: i32 = -32010;
const EDIT_NOT_OPEN: i32 = -32011;
const EDIT_NOT_COMMITTED: i32 = -32012;
const EDIT_LIMIT: i32 = -32013;

/// Holds claims for one connection. Closed catalog mutations use a
/// different claim map and therefore contend with these editable opens.
pub(super) struct Editor {
    store: SessionStore,
    open: HashMap<String, OpenRevision>,
}

#[derive(Clone, Copy)]
enum OpenRevision {
    Draft(u64),
    Known(u64),
    /// A rename committed but its new revision could not be read.
    Stale,
}

impl Editor {
    pub(super) fn new(store: &SessionStore) -> Self {
        Self {
            store: store.edit_scope(),
            open: HashMap::new(),
        }
    }

    pub(super) fn create(&mut self) -> Result<SessionDraft, RpcError> {
        self.check_capacity()?;
        let (session_id, created_at) = self
            .store
            .claim_fresh_session_id()
            .ok_or_else(|| RpcError::new(EDIT_NOT_COMMITTED, "Could not claim a new session ID"))?;
        self.open
            .insert(session_id.clone(), OpenRevision::Draft(created_at));
        Ok(SessionDraft {
            session_id,
            created_at,
        })
    }

    fn check_capacity(&self) -> Result<(), RpcError> {
        if self.open.len() >= MAX_OPEN_SESSIONS {
            return Err(RpcError::new(EDIT_LIMIT, "Too many open sessions"));
        }
        Ok(())
    }

    pub(super) fn open(&mut self, id: String, catalog: &Catalog) -> Result<(), RpcError> {
        if self.open.contains_key(&id) {
            return Ok(());
        }
        self.check_capacity()?;
        if !catalog.contains(&id) {
            return Err(if catalog.incomplete() {
                RpcError::new(
                    SESSION_UNREADABLE,
                    "Could not verify session in an incomplete catalog",
                )
            } else {
                unavailable()
            });
        }
        self.store.claim_session(&id).map_err(|error| match error {
            SessionOpenError::InUse => RpcError::new(SESSION_BUSY, "Session is in use"),
            SessionOpenError::Unavailable => unavailable(),
            SessionOpenError::ClaimFailed => {
                RpcError::new(EDIT_NOT_COMMITTED, "Could not claim session")
            }
        })?;
        let revision = match self.store.read_branch(&id) {
            Ok(Some((branch, revision))) if !is_native_session(&branch.session) => revision,
            Ok(_) => {
                self.store.release_session_lock(&id);
                return Err(unavailable());
            }
            Err(error) => {
                log::warn!("app server could not resolve session history: {error}");
                self.store.release_session_lock(&id);
                return Err(RpcError::new(
                    SESSION_UNREADABLE,
                    "Could not read session history",
                ));
            }
        };
        self.open.insert(id, OpenRevision::Known(revision));
        Ok(())
    }

    pub(super) fn revision(&self, id: &str) -> Result<Option<u64>, RpcError> {
        validate_id(id)?;
        match self
            .open
            .get(id)
            .copied()
            .ok_or_else(|| RpcError::new(EDIT_NOT_OPEN, "Open the editable session first"))?
        {
            OpenRevision::Draft(_) => Ok(None),
            OpenRevision::Known(revision) => Ok(Some(revision)),
            OpenRevision::Stale => Err(RpcError::new(
                TRANSCRIPT_CHANGED,
                "Editable history changed; close and reopen it",
            )),
        }
    }

    pub(super) fn rename(&mut self, id: &str, title: String) -> Result<(), RpcError> {
        validate_id(id)?;
        let revision = match self.open.get(id).copied() {
            None => {
                return Err(RpcError::new(
                    EDIT_NOT_OPEN,
                    "Open the editable session first",
                ));
            }
            Some(OpenRevision::Draft(_)) => {
                return Err(RpcError::new(
                    EDIT_NOT_COMMITTED,
                    "Draft has no durable history yet",
                ));
            }
            Some(OpenRevision::Stale) => {
                return Err(RpcError::new(
                    EDIT_NOT_COMMITTED,
                    "Could not commit session title; reopen the session if its history changed",
                ));
            }
            Some(OpenRevision::Known(revision)) => revision,
        };
        if title.trim().is_empty()
            || title.len() > MAX_TITLE_BYTES
            || title.chars().any(char::is_control)
        {
            return Err(RpcError::new(
                RpcError::INVALID_PARAMS,
                "Invalid session title",
            ));
        }
        match self.store.rename_editable_session(id, revision, title) {
            EditorRenameOutcome::Renamed(new_revision) => {
                self.open
                    .insert(id.to_owned(), OpenRevision::Known(new_revision));
                Ok(())
            }
            EditorRenameOutcome::Committed => {
                // The rename succeeded; force the caller to reopen before
                // using the stale revision for another operation.
                self.open.insert(id.to_owned(), OpenRevision::Stale);
                Ok(())
            }
            EditorRenameOutcome::Unreadable => Err(RpcError::new(
                SESSION_UNREADABLE,
                "Could not read session history",
            )),
            EditorRenameOutcome::Changed => Err(RpcError::new(
                EDIT_NOT_COMMITTED,
                "Could not commit session title; reopen the session if its history changed",
            )),
            EditorRenameOutcome::Failed => Err(RpcError::new(
                EDIT_NOT_COMMITTED,
                "Could not commit session title",
            )),
        }
    }

    /// Resolve an editable session as a turn target. A known revision must
    /// still match the durable history, so a turn never starts over a history
    /// another writer changed.
    pub(super) fn turn_target(&self, id: &str) -> Result<TurnTarget, RpcError> {
        validate_id(id)?;
        let open = *self
            .open
            .get(id)
            .ok_or_else(|| RpcError::new(EDIT_NOT_OPEN, "Open the editable session first"))?;
        match open {
            OpenRevision::Draft(created_at) => Ok(TurnTarget {
                store: self.store.clone(),
                created_at: Some(created_at),
            }),
            OpenRevision::Stale => Err(RpcError::new(
                TRANSCRIPT_CHANGED,
                "Editable history changed; close and reopen it",
            )),
            OpenRevision::Known(revision) => match self.store.read_branch(id) {
                Ok(Some((branch, current))) if !is_native_session(&branch.session) => {
                    if current == revision {
                        Ok(TurnTarget {
                            store: self.store.clone(),
                            created_at: None,
                        })
                    } else {
                        Err(RpcError::new(
                            TRANSCRIPT_CHANGED,
                            "Editable history changed; close and reopen it",
                        ))
                    }
                }
                Ok(_) => Err(unavailable()),
                Err(error) => {
                    log::warn!("app server could not resolve session history: {error}");
                    Err(RpcError::new(
                        SESSION_UNREADABLE,
                        "Could not read session history",
                    ))
                }
            },
        }
    }

    /// Refresh the open revision after a server-owned turn persisted history.
    pub(super) fn after_turn(&mut self, id: &str) {
        if !self.open.contains_key(id) {
            return;
        }
        match self.store.read_branch(id) {
            Ok(Some((branch, revision))) if !is_native_session(&branch.session) => {
                self.open.insert(id.to_owned(), OpenRevision::Known(revision));
            }
            Ok(_) => {
                self.open.remove(id);
                self.store.release_session_lock(id);
            }
            Err(error) => {
                log::warn!("app server could not refresh session revision: {error}");
                self.open.insert(id.to_owned(), OpenRevision::Stale);
            }
        }
    }

    pub(super) fn close(&mut self, id: &str) -> Result<(), RpcError> {
        validate_id(id)?;
        if self.open.remove(id).is_some() {
            self.store.release_session_lock(id);
        }
        Ok(())
    }
}

pub(super) fn validate_id(id: &str) -> Result<(), RpcError> {
    if safe_history_id(id) && id.len() <= MAX_SESSION_ID_BYTES {
        Ok(())
    } else {
        Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            "Invalid session ID",
        ))
    }
}

fn unavailable() -> RpcError {
    RpcError::new(
        SESSION_NOT_FOUND,
        "Session is unavailable in this workspace",
    )
}
