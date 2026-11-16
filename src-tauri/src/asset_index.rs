//! Which assets still exist, for the UI's stale-reference checks.
//!
//! Chat history keeps its ready cards forever — that is the point of the
//! history — but the assets those cards point at can be deleted long after
//! the card was written. The restore path asks this module which ids are gone
//! so a card can drop its actions (Approve, Make a 3D asset from this, Send to
//! Unity) instead of leaving the user with a button that can only fail.

use rusqlite::OptionalExtension;
use serde::Serialize;

/// Cap on ids per call. The caller sends the ids of restored cards, which is
/// bounded by the history length anyway; the cap only stops a runaway payload
/// from turning into an unbounded query loop.
pub const MAX_IDS_PER_CHECK: usize = 500;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetExistence {
    /// Ids still present in the project's `assets` table.
    pub existing: Vec<String>,
    /// Ids that are gone — deleted since the card was written, or never part
    /// of this project.
    pub missing: Vec<String>,
}

/// Split `asset_ids` into the ones the project still has and the ones it lost.
/// Blank ids are ignored and duplicates are answered once, in first-seen
/// order, so the caller can map ids straight onto its cards.
pub fn split_existing(
    db: &rusqlite::Connection,
    asset_ids: &[String],
) -> Result<AssetExistence, rusqlite::Error> {
    let mut existence = AssetExistence::default();
    let mut seen = std::collections::HashSet::new();
    let mut stmt = db.prepare_cached("SELECT 1 FROM assets WHERE asset_id = ?1")?;
    for asset_id in asset_ids.iter().take(MAX_IDS_PER_CHECK) {
        let trimmed = asset_id.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_string()) {
            continue;
        }
        let found = stmt.query_row([trimmed], |_| Ok(())).optional()?.is_some();
        if found {
            existence.existing.push(trimmed.to_string());
        } else {
            existence.missing.push(trimmed.to_string());
        }
    }
    Ok(existence)
}

/// Which of these asset ids the open project still has. Missing ids are
/// reported, never silently dropped: the UI needs the distinction to explain
/// what happened to a restored card.
#[tauri::command]
pub(crate) fn assets_existing(
    asset_ids: Vec<String>,
    state: tauri::State<'_, crate::AppState>,
) -> Result<AssetExistence, String> {
    let guard = state.current_project.lock().unwrap();
    let project = guard.as_ref().ok_or("no project open")?;
    let db = project.db.lock().map_err(|e| e.to_string())?;
    split_existing(&db, &asset_ids).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db_with(ids: &[&str]) -> rusqlite::Connection {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE assets (asset_id TEXT PRIMARY KEY);")
            .unwrap();
        for id in ids {
            db.execute("INSERT INTO assets (asset_id) VALUES (?1)", [id])
                .unwrap();
        }
        db
    }

    #[test]
    fn splits_ids_into_the_ones_the_project_still_has_and_the_ones_it_lost() {
        let db = db_with(&["01a16862-aaaa", "01a16862-bbbb"]);
        let existence = split_existing(
            &db,
            &[
                "01a16862-aaaa".to_string(),
                "01a1687e-deleted".to_string(),
                "01a16862-bbbb".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(
            existence.existing,
            vec!["01a16862-aaaa".to_string(), "01a16862-bbbb".to_string()]
        );
        assert_eq!(existence.missing, vec!["01a1687e-deleted".to_string()]);
    }

    #[test]
    fn a_card_written_before_any_asset_rows_exist_is_reported_missing() {
        // The restore path runs before the project finishes loading its assets
        // in some flows; a table with no rows must answer "missing", not error.
        let db = db_with(&[]);
        let existence = split_existing(&db, &["anything".to_string()]).unwrap();
        assert!(existence.existing.is_empty());
        assert_eq!(existence.missing, vec!["anything".to_string()]);
    }

    #[test]
    fn duplicate_and_blank_ids_are_answered_once() {
        let db = db_with(&["kept"]);
        let existence = split_existing(
            &db,
            &[
                "kept".to_string(),
                "  ".to_string(),
                "kept".to_string(),
                "gone".to_string(),
                "gone".to_string(),
            ],
        )
        .unwrap();
        assert_eq!(existence.existing, vec!["kept".to_string()]);
        assert_eq!(existence.missing, vec!["gone".to_string()]);
    }

    #[test]
    fn an_empty_request_answers_empty() {
        let db = db_with(&["kept"]);
        assert_eq!(split_existing(&db, &[]).unwrap(), AssetExistence::default());
    }

    #[test]
    fn ids_are_trimmed_before_lookup() {
        let db = db_with(&["01a16862-aaaa"]);
        let existence = split_existing(&db, &["  01a16862-aaaa  ".to_string()]).unwrap();
        assert_eq!(existence.existing, vec!["01a16862-aaaa".to_string()]);
        assert!(existence.missing.is_empty());
    }
}
