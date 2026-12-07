// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The listening history table: a row per play or skip.

use std::time::{Duration, SystemTime};

use sustain_domain::{ListeningEvent, ListeningEventKind, ListeningHistoryScope};

use super::*;
use crate::sqlite_rows::{track_id_from_db, unix_to_system_time};

const PLAY: i64 = 0;
const SKIP: i64 = 1;

/// Count a play or skip of `track_id` with its new `statistics`, and log
/// `event` for it, in one transaction: a retried play is logged once.
pub(super) fn record_listening(
    connection: &mut Connection,
    track_id: TrackId,
    statistics: &PlayStatistics,
    event: &ListeningEvent,
) -> StoreResult<()> {
    debug_assert_eq!(event.track_id, Some(track_id));
    let transaction = connection.transaction().map_err(StoreError::from)?;
    tracks::update_track_statistics(&transaction, track_id, statistics)?;
    transaction
        .prepare_cached(
            "INSERT INTO listening_history
                 (track_id, kind, at_unix, title, artist, album_artist, album, duration_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )
        .and_then(|mut statement| {
            statement.execute(params![
                track_id.get(),
                match event.kind {
                    ListeningEventKind::Play => PLAY,
                    ListeningEventKind::Skip => SKIP,
                },
                // A clock set before 1970 logs at 1970.
                system_time_to_unix(event.at).unwrap_or_default(),
                event.title,
                event.artist,
                event.album_artist,
                event.album,
                event
                    .duration
                    .map(|duration| i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)),
            ])
        })
        .map_err(StoreError::from)?;
    transaction.commit().map_err(StoreError::from)
}

/// When each play in the whole history happened, cleared or not.
pub(super) fn play_times(connection: &Connection) -> StoreResult<Vec<SystemTime>> {
    let mut statement = connection
        .prepare("SELECT at_unix FROM listening_history WHERE kind = ?1")
        .map_err(StoreError::from)?;
    statement
        .query_map(params![PLAY], |row| row.get(0).map(unix_to_system_time))
        .and_then(Iterator::collect)
        .map_err(StoreError::from)
}

/// The history's entries in `scope`, in the order they were logged.
pub(super) fn listening_history(
    connection: &Connection,
    scope: ListeningHistoryScope,
) -> StoreResult<Vec<ListeningEvent>> {
    let mut statement = connection
        .prepare(
            "SELECT track_id, kind, at_unix, title, artist, album_artist, album, duration_ms
             FROM listening_history
             WHERE cleared = 0 OR ?1
             ORDER BY id",
        )
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![scope == ListeningHistoryScope::All])
        .map_err(StoreError::from)?;
    let mut events = Vec::new();
    while let Some(row) = rows.next().map_err(StoreError::from)? {
        let kind = match row.get::<_, i64>(1).map_err(StoreError::from)? {
            PLAY => ListeningEventKind::Play,
            SKIP => ListeningEventKind::Skip,
            other => return Err(StoreError::InvalidStoredEnum(other.to_string())),
        };
        events.push(ListeningEvent {
            track_id: row
                .get::<_, Option<i64>>(0)
                .map_err(StoreError::from)?
                .map(track_id_from_db)
                .transpose()?,
            kind,
            at: unix_to_system_time(row.get(2).map_err(StoreError::from)?),
            title: row.get(3).map_err(StoreError::from)?,
            artist: row.get(4).map_err(StoreError::from)?,
            album_artist: row.get(5).map_err(StoreError::from)?,
            album: row.get(6).map_err(StoreError::from)?,
            duration: row
                .get::<_, Option<i64>>(7)
                .map_err(StoreError::from)?
                .map(|millis| Duration::from_millis(u64::try_from(millis).unwrap_or(0))),
        });
    }
    Ok(events)
}

/// Hide every entry from the shown history; the retrospectives still
/// count them.
pub(super) fn clear_listening_history(connection: &Connection) -> StoreResult<()> {
    connection
        .execute(
            "UPDATE listening_history SET cleared = 1 WHERE cleared = 0",
            [],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

/// Delete every entry.
pub(super) fn purge_listening_history(connection: &Connection) -> StoreResult<()> {
    connection
        .execute("DELETE FROM listening_history", [])
        .map(|_| ())
        .map_err(StoreError::from)
}

/// Hand the entries of `removed` to `survivor`, the track a duplicate
/// consolidation keeps in its place.
pub(super) fn reassign_listening_history(
    connection: &Connection,
    removed: TrackId,
    survivor: TrackId,
) -> StoreResult<()> {
    connection
        .prepare_cached("UPDATE listening_history SET track_id = ?1 WHERE track_id = ?2")
        .and_then(|mut statement| statement.execute(params![survivor.get(), removed.get()]))
        .map(|_| ())
        .map_err(StoreError::from)
}
