//! Data model of the station picker (`/stations`).
//!
//! Rows come from the configured station profiles. The picker uses the same
//! shared list-dialog component as `/models`; this module only owns the
//! filtered rows and their paint shape.

use crate::component::list_dialog::ListRow;
use morpheus::setup::stations::StationRow;

/// Case-insensitive match against everything the row shows: id, label and
/// detail.
#[must_use]
pub fn matches(row: &StationRow, filter: &str) -> bool {
    let needle = filter.to_lowercase();
    if needle.is_empty() {
        return true;
    }
    [row.id.as_str(), row.label.as_str(), row.detail.as_str()]
        .iter()
        .any(|value| value.to_lowercase().contains(&needle))
}

/// The stations matching `filter`, in configured order.
#[must_use]
pub fn filtered<'a>(rows: &'a [StationRow], filter: &str) -> Vec<&'a StationRow> {
    rows.iter().filter(|row| matches(row, filter)).collect()
}

/// Paint rows for the filtered stations, marking the picked station ID.
#[must_use]
pub fn rows(rows: &[&StationRow], current: &str) -> Vec<ListRow> {
    rows.iter()
        .map(|row| ListRow::item(row.label.clone(), row.detail.clone(), row.id == current))
        .collect()
}
