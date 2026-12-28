//! One catalog traversal per call, with cursor and order checks.

use serde_json::json;

use super::ClientError;
use super::connection::CatalogRpc;
use crate::server::history::{CatalogPage, CatalogSnapshot, CatalogUpdate};

pub(crate) async fn poll_catalog(
    connection: &mut impl CatalogRpc,
    known_revision: Option<u64>,
) -> Result<Option<CatalogSnapshot>, ClientError> {
    let Some(update) = connection
        .catalog_call::<Option<CatalogUpdate>>(
            "session/poll_catalog",
            json!({ "known_revision": known_revision }),
        )
        .await?
    else {
        return Ok(None);
    };
    let CatalogUpdate { revision, first } = update;
    validate_catalog_page(&first, None)?;
    let mut snapshot = CatalogSnapshot {
        revision,
        rows: first.rows,
        unreadable_files: first.unreadable_files,
    };
    let mut cursor = first.next;
    while let Some(before) = cursor {
        let page: CatalogPage = connection
            .catalog_call(
                "session/list_page",
                json!({ "before": before, "revision": revision }),
            )
            .await?;
        validate_catalog_page(&page, Some(&before))?;
        snapshot.rows.extend(page.rows);
        snapshot.unreadable_files = snapshot.unreadable_files.max(page.unreadable_files);
        cursor = page.next;
    }
    Ok(Some(snapshot))
}

fn validate_catalog_page(page: &CatalogPage, before: Option<&str>) -> Result<(), ClientError> {
    let descending = page
        .rows
        .windows(2)
        .all(|rows| rows[0].session_id > rows[1].session_id);
    let advances = before.is_none_or(|cursor| {
        page.rows
            .first()
            .is_none_or(|row| row.session_id.as_str() < cursor)
    });
    let next_matches = page
        .next
        .as_ref()
        .is_none_or(|next| page.rows.last().is_some_and(|row| row.session_id == *next));
    if !descending || !advances || !next_matches {
        return Err(ClientError::InvalidResponse("invalid catalog pagination"));
    }
    Ok(())
}
