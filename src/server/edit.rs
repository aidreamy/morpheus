use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use crate::session::{
    native_history::is_native_session,
    store::{EditorRenameOutcome, SessionOpenError, SessionStore, safe_history_id},
};
use crate::util::rpc_error::RpcError;

use super::history::{Catalog, SESSION_NOT_FOUND, SESSION_UNREADABLE};

pub(super) const DELETE_BATCH_SIZE: usize = 64;
pub(super) const MAX_SESSION_ID_BYTES: usize = 241;

#[derive(Serialize, Deserialize)]
pub(super) struct DeleteBatch {
    pub(super) deleted: usize,
    pub(super) kept: usize,
    pub(super) linked: Vec<String>,
}

/// Delete IDs from one catalog selection. Linked children can be retried
/// after a selected parent has been deleted, including across batches.
pub(super) fn delete_batch(
    store: &SessionStore,
    catalog: &Catalog,
    ids: Vec<String>,
) -> DeleteBatch {
    let requested = ids.len();
    let claimed: Vec<_> = ids
        .into_iter()
        .filter(|id| catalog.contains(id) && store.claim_session(id).is_ok())
        .collect();
    let result = store.delete_catalog_sessions(claimed.clone());
    for id in &claimed {
        store.release_session_lock(id);
    }
    DeleteBatch {
        deleted: result.deleted,
        kept: requested - claimed.len() + result.kept,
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
    // None is a draft. A persisted history carries its observed revision.
    open: HashMap<String, Option<u64>>,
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
        self.open.insert(session_id.clone(), None);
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
        self.open.insert(id, Some(revision));
        Ok(())
    }

    pub(super) fn revision(&self, id: &str) -> Result<Option<u64>, RpcError> {
        validate_id(id)?;
        self.open
            .get(id)
            .copied()
            .ok_or_else(|| RpcError::new(EDIT_NOT_OPEN, "Open the editable session first"))
    }

    pub(super) fn rename(&mut self, id: &str, title: String) -> Result<(), RpcError> {
        let revision = self
            .revision(id)?
            .ok_or_else(|| RpcError::new(EDIT_NOT_COMMITTED, "Draft has no durable history yet"))?;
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
                self.open.insert(id.to_owned(), Some(new_revision));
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
