// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Atomic SQLite half of user-confirmed duplicate consolidation.

use super::*;

pub(super) fn commit(
    connection: &mut Connection,
    plan: &DuplicateConsolidationPlan,
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    update_survivor(&transaction, &plan.survivor)?;
    for playlist in &plan.rewritten_playlists {
        playlists::replace_playlist_entries(&transaction, playlist)?;
    }
    source_fingerprints::invalidate_source_fingerprint(&transaction, plan.survivor.id)?;
    transaction
        .execute(
            "DELETE FROM tag_mirror_outbox WHERE track_id = ?1",
            params![plan.survivor.id.get()],
        )
        .map_err(StoreError::from)?;
    for removed_track_id in &plan.removed_track_ids {
        listening_history::reassign_listening_history(
            &transaction,
            *removed_track_id,
            plan.survivor.id,
        )?;
        tracks::delete_track(&transaction, *removed_track_id)?;
    }
    transaction.commit().map_err(StoreError::from)
}

/// The survivor takes the merged metadata through the same statement as any
/// metadata edit, so every metadata column is written; its own statement
/// carries only what a merge adds on top: rating, statistics and the file.
fn update_survivor(connection: &Connection, track: &Track) -> StoreResult<()> {
    let statistics = &track.statistics;
    let changed = connection
        .execute(
            r#"
            UPDATE tracks SET
                rating = ?1,
                play_count = ?2,
                skip_count = ?3,
                last_played_at_unix = ?4,
                last_skipped_at_unix = ?5,
                date_added_at_unix = ?6,
                is_missing = 0,
                file_size_bytes = ?7,
                has_embedded_artwork = ?8,
                file_modified_at_unix = NULL
            WHERE id = ?9
            "#,
            params![
                i64::from(track.rating.stars()),
                sqlite_integer(statistics.play_count, "play count")?,
                sqlite_integer(statistics.skip_count, "skip count")?,
                statistics.last_played_at.and_then(system_time_to_unix),
                statistics.last_skipped_at.and_then(system_time_to_unix),
                statistics.date_added_at.and_then(system_time_to_unix),
                track
                    .file_size_bytes
                    .map(|size| sqlite_integer(size, "file size"))
                    .transpose()?,
                track.has_embedded_artwork,
                track.id.get(),
            ],
        )
        .map_err(StoreError::from)?;
    if changed != 1 {
        return Err(StoreError::Database(
            "duplicate consolidation survivor does not exist".to_owned(),
        ));
    }
    tracks::update_track_metadata(connection, track.id, &track.metadata)
}

fn sqlite_integer(value: u64, field: &str) -> StoreResult<i64> {
    i64::try_from(value)
        .map_err(|_| StoreError::Database(format!("{field} exceeds SQLite INTEGER")))
}
