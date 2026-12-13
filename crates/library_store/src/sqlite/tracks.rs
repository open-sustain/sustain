// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! SQLite `LibraryStore` operations for the tracks table.

use super::*;
use sustain_domain::{MusicalKey, TrackMetadata};

pub(super) fn save_track(connection: &Connection, track: &Track) -> StoreResult<()> {
    execute_full_track(connection, SAVE_TRACK_SQL.as_str(), track)
}

pub(super) fn save_converted_track(
    connection: &mut Connection,
    track: &Track,
    original: TrackId,
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    save_track(&transaction, track)?;
    transaction
        .execute(
            "UPDATE playlist_entries SET track_id = ?1 WHERE track_id = ?2",
            params![track.id.get(), original.get()],
        )
        .map_err(StoreError::from)?;
    transaction
        .execute(
            r#"
            INSERT INTO track_synced_lyrics (track_id, lines_json, source)
            SELECT ?1, lines_json, source FROM track_synced_lyrics WHERE track_id = ?2
            "#,
            params![track.id.get(), original.get()],
        )
        .map_err(StoreError::from)?;
    transaction
        .execute(
            r#"
            INSERT INTO track_playback_options
                (track_id, volume_adjustment_percent, start_ms, stop_ms, skip_when_shuffling)
            SELECT ?1, volume_adjustment_percent, start_ms, stop_ms, skip_when_shuffling
            FROM track_playback_options WHERE track_id = ?2
            "#,
            params![track.id.get(), original.get()],
        )
        .map_err(StoreError::from)?;
    // What was looked up online for the original was looked up for this
    // track: the same recording, in another format.
    transaction
        .execute(
            r#"
            INSERT INTO track_online_status (
                track_id,
                artwork_attempted_at_unix, tags_attempted_at_unix, lyrics_attempted_at_unix,
                artwork_provider_version, tags_provider_version, lyrics_provider_version
            )
            SELECT ?1,
                artwork_attempted_at_unix, tags_attempted_at_unix, lyrics_attempted_at_unix,
                artwork_provider_version, tags_provider_version, lyrics_provider_version
            FROM track_online_status WHERE track_id = ?2
            "#,
            params![track.id.get(), original.get()],
        )
        .map_err(StoreError::from)?;
    transaction.commit().map_err(StoreError::from)
}

fn execute_full_track(connection: &Connection, sql: &str, track: &Track) -> StoreResult<()> {
    let metadata = &track.metadata;
    let statistics = &track.statistics;
    let relative_path = relative_path_bytes(&track.location.relative_path);
    // Cached: an import or a rescan runs this once per track.
    connection
        .prepare_cached(sql)
        .and_then(|mut statement| {
            statement.execute(params![
                track.id.get(),
                relative_path,
                metadata_text_param(&metadata.title),
                metadata_text_param(&metadata.artist),
                metadata_text_param(&metadata.album),
                metadata_text_param(&metadata.album_artist),
                metadata_text_param(&metadata.composer),
                metadata_text_param(&metadata.genre),
                metadata.track_number.map(i64::from),
                metadata.disc_number.map(i64::from),
                metadata.year.map(i64::from),
                metadata.duration.map(duration_to_seconds),
                metadata.bitrate_kbps.map(i64::from),
                i64::from(track.rating.stars()),
                statistics.play_count as i64,
                statistics.skip_count as i64,
                statistics.last_played_at.and_then(system_time_to_unix),
                statistics.last_skipped_at.and_then(system_time_to_unix),
                statistics.date_added_at.and_then(system_time_to_unix),
                track.location.is_missing(),
                metadata_text_param(&metadata.grouping),
                metadata.track_total.map(i64::from),
                metadata.disc_total.map(i64::from),
                metadata.compilation,
                metadata.bpm.map(|bpm| i64::from(bpm.hundredths())),
                metadata.key.map(MusicalKey::short_code),
                metadata_text_param(&metadata.comments),
                metadata.sample_rate_hz.map(i64::from),
                metadata.channels.map(i64::from),
                metadata_text_param(&metadata.lyrics),
                track.file_size_bytes.map(|size| size as i64),
                track.has_embedded_artwork.map(i64::from),
                metadata_text_param(&metadata.title_sort),
                metadata_text_param(&metadata.artist_sort),
                metadata_text_param(&metadata.album_sort),
                metadata_text_param(&metadata.album_artist_sort),
                metadata_text_param(&metadata.composer_sort),
                track.file_modified_at.and_then(system_time_to_unix),
                metadata.bit_depth.map(i64::from),
                metadata.bpm_set_by_user,
                key_origin_to_db(metadata.key_origin),
                track.checked,
            ])
        })
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn save_tracks(connection: &mut Connection, tracks: &[Track]) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    for track in tracks {
        save_track(&transaction, track)?;
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn reconcile_scanned_tracks(
    connection: &mut Connection,
    tracks: &[Track],
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    for track in tracks {
        execute_full_track(&transaction, RECONCILE_SCANNED_TRACK_SQL.as_str(), track)?;
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn update_track_location(
    connection: &Connection,
    track_id: TrackId,
    location: &TrackLocation,
) -> StoreResult<()> {
    // Cached: a batch relocation runs this once per track.
    connection
        .prepare_cached("UPDATE tracks SET relative_path = ?1, is_missing = ?2 WHERE id = ?3")
        .and_then(|mut statement| {
            statement.execute(params![
                relative_path_bytes(&location.relative_path),
                location.is_missing(),
                track_id.get(),
            ])
        })
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn update_track_availability_if_path_matches(
    connection: &Connection,
    track_id: TrackId,
    location: &TrackLocation,
) -> StoreResult<bool> {
    connection
        .prepare_cached("UPDATE tracks SET is_missing = ?1 WHERE id = ?2 AND relative_path = ?3")
        .and_then(|mut statement| {
            statement.execute(params![
                location.is_missing(),
                track_id.get(),
                relative_path_bytes(&location.relative_path),
            ])
        })
        .map(|changed| changed > 0)
        .map_err(StoreError::from)
}

pub(super) fn update_track_locations(
    connection: &mut Connection,
    updates: &[(TrackId, TrackLocation)],
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    for (track_id, location) in updates {
        update_track_location(&transaction, *track_id, location)?;
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn checked_library_root(
    connection: &Connection,
) -> StoreResult<Option<std::path::PathBuf>> {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    connection
        .query_row(
            "SELECT library_root FROM checked_library_root WHERE id = 1",
            [],
            |row| row.get::<_, Vec<u8>>(0),
        )
        .optional()
        .map(|root| root.map(|bytes| OsString::from_vec(bytes).into()))
        .map_err(StoreError::from)
}

pub(super) fn forget_checked_library_root(connection: &Connection) -> StoreResult<()> {
    connection
        .execute("DELETE FROM checked_library_root", [])
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn record_track_availability_check(
    connection: &mut Connection,
    updates: &[(TrackId, TrackLocation)],
    checked_root: Option<&Path>,
) -> StoreResult<Vec<bool>> {
    use std::os::unix::ffi::OsStrExt;

    let transaction = connection.transaction().map_err(StoreError::from)?;
    let applied = updates
        .iter()
        .map(|(track_id, location)| {
            update_track_availability_if_path_matches(&transaction, *track_id, location)
        })
        .collect::<StoreResult<Vec<_>>>()?;
    match checked_root {
        Some(checked_root) => transaction.execute(
            "INSERT INTO checked_library_root (id, library_root) VALUES (1, ?1) \
             ON CONFLICT (id) DO UPDATE SET library_root = excluded.library_root",
            params![checked_root.as_os_str().as_bytes()],
        ),
        None => transaction.execute("DELETE FROM checked_library_root", []),
    }
    .map_err(StoreError::from)?;
    transaction.commit().map_err(StoreError::from)?;
    Ok(applied)
}

pub(super) fn relocate_track(
    connection: &Connection,
    track_id: TrackId,
    location: &TrackLocation,
    file_size_bytes: u64,
) -> StoreResult<()> {
    connection
        .execute(
            r#"
            UPDATE tracks SET
                relative_path = ?1,
                is_missing = ?2,
                file_size_bytes = ?3,
                has_embedded_artwork = NULL,
                file_modified_at_unix = NULL
            WHERE id = ?4
            "#,
            params![
                relative_path_bytes(&location.relative_path),
                location.is_missing(),
                i64::try_from(file_size_bytes)
                    .map_err(|_| StoreError::Database("file size exceeds SQLite INTEGER".into()))?,
                track_id.get(),
            ],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn replace_audio(
    connection: &mut Connection,
    track_id: TrackId,
    location: &TrackLocation,
    audio_properties: TrackAudioProperties,
    file_size_bytes: u64,
    has_embedded_artwork: bool,
) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    let changed = transaction
        .execute(
            r#"
            UPDATE tracks SET
                relative_path = ?1,
                is_missing = ?2,
                duration_seconds = ?3,
                bitrate_kbps = ?4,
                sample_rate_hz = ?5,
                channels = ?6,
                file_size_bytes = ?7,
                has_embedded_artwork = ?8,
                bit_depth = ?9,
                file_modified_at_unix = NULL
            WHERE id = ?10
            "#,
            params![
                relative_path_bytes(&location.relative_path),
                location.is_missing(),
                audio_properties.duration.map(duration_to_seconds),
                audio_properties.bitrate_kbps.map(i64::from),
                audio_properties.sample_rate_hz.map(i64::from),
                audio_properties.channels.map(i64::from),
                i64::try_from(file_size_bytes)
                    .map_err(|_| StoreError::Database("file size exceeds SQLite INTEGER".into()))?,
                has_embedded_artwork,
                audio_properties.bit_depth.map(i64::from),
                track_id.get(),
            ],
        )
        .map_err(StoreError::from)?;
    if changed == 0 {
        return Err(StoreError::Database(format!(
            "track {} does not exist",
            track_id.get()
        )));
    }
    for sql in [
        "DELETE FROM track_analysis WHERE track_id = ?1",
        "DELETE FROM track_acoustics WHERE track_id = ?1",
        "DELETE FROM track_beat_grid WHERE track_id = ?1",
        "DELETE FROM source_fingerprint_cache WHERE track_id = ?1",
    ] {
        transaction
            .execute(sql, params![track_id.get()])
            .map_err(StoreError::from)?;
    }
    transaction
        .execute("DELETE FROM smart_shuffle_index", [])
        .map_err(StoreError::from)?;
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn update_track_rating(
    connection: &Connection,
    track_id: TrackId,
    rating: Rating,
) -> StoreResult<()> {
    connection
        .execute(
            "UPDATE tracks SET rating = ?1 WHERE id = ?2",
            params![i64::from(rating.stars()), track_id.get()],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn update_track_statistics(
    connection: &Connection,
    track_id: TrackId,
    statistics: &PlayStatistics,
) -> StoreResult<()> {
    connection
        .execute(
            r#"
            UPDATE tracks SET
                play_count = ?1,
                skip_count = ?2,
                last_played_at_unix = ?3,
                last_skipped_at_unix = ?4,
                date_added_at_unix = ?5
            WHERE id = ?6
            "#,
            params![
                statistics.play_count as i64,
                statistics.skip_count as i64,
                statistics.last_played_at.and_then(system_time_to_unix),
                statistics.last_skipped_at.and_then(system_time_to_unix),
                statistics.date_added_at.and_then(system_time_to_unix),
                track_id.get(),
            ],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

/// Take `date_added` as when each of `track_ids` was added, for all of
/// them or none: a track the library does not hold fails them all.
pub(super) fn set_date_added(
    connection: &mut Connection,
    track_ids: &[TrackId],
    date_added: SystemTime,
) -> StoreResult<()> {
    let date_added = system_time_to_unix(date_added)
        .ok_or_else(|| StoreError::Database("a date added precedes 1970".to_owned()))?;
    let transaction = connection.transaction().map_err(StoreError::from)?;
    {
        let mut update = transaction
            .prepare_cached("UPDATE tracks SET date_added_at_unix = ?1 WHERE id = ?2")
            .map_err(StoreError::from)?;
        for track_id in track_ids {
            let updated = update
                .execute(params![date_added, track_id.get()])
                .map_err(StoreError::from)?;
            if updated == 0 {
                return Err(StoreError::Database(format!(
                    "track {} is not in the library",
                    track_id.get()
                )));
            }
        }
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn apply_track_metadata_change(
    connection: &Connection,
    track_id: TrackId,
    change: &MetadataChange,
) -> StoreResult<()> {
    let Some(mut track) = track(connection, track_id)? else {
        return Ok(());
    };
    let lyrics_before = track.metadata.lyrics.clone();
    track.metadata.apply_change(change);
    update_track_metadata(connection, track_id, &track.metadata)?;
    // Synced lines time the old text: Now Playing, which prefers them,
    // would show it over the user's edit.
    if track.metadata.lyrics != lyrics_before {
        connection
            .execute(DELETE_TRACK_SYNCED_LYRICS_SQL, params![track_id.get()])
            .map_err(StoreError::from)?;
    }
    if change.releases_bpm_to_analysis() {
        connection
            .execute(FORGET_TRACK_BPM_ATTEMPT_SQL, params![track_id.get()])
            .map_err(StoreError::from)?;
    }
    if change.releases_key_to_analysis() {
        connection
            .execute(FORGET_TRACK_KEY_ATTEMPT_SQL, params![track_id.get()])
            .map_err(StoreError::from)?;
    }
    Ok(())
}

pub(super) fn fill_missing_track_metadata(
    connection: &Connection,
    track_id: TrackId,
    change: &MetadataChange,
) -> StoreResult<()> {
    let Some(mut track) = track(connection, track_id)? else {
        return Ok(());
    };
    track.metadata.fill_missing_from_change(change);
    update_track_metadata(connection, track_id, &track.metadata)
}

pub(super) fn update_track_metadata(
    connection: &Connection,
    track_id: TrackId,
    metadata: &TrackMetadata,
) -> StoreResult<()> {
    connection
        .execute(
            r#"
            UPDATE tracks SET
                title = ?2,
                artist = ?3,
                album = ?4,
                album_artist = ?5,
                composer = ?6,
                grouping = ?7,
                genre = ?8,
                track_number = ?9,
                track_total = ?10,
                disc_number = ?11,
                disc_total = ?12,
                year = ?13,
                compilation = ?14,
                bpm_hundredths = ?15,
                musical_key = ?16,
                comments = ?17,
                lyrics = ?18,
                title_sort = ?19,
                artist_sort = ?20,
                album_sort = ?21,
                album_artist_sort = ?22,
                composer_sort = ?23,
                bpm_set_by_user = ?24,
                key_origin = ?25
            WHERE id = ?1
            "#,
            params![
                track_id.get(),
                metadata_text_param(&metadata.title),
                metadata_text_param(&metadata.artist),
                metadata_text_param(&metadata.album),
                metadata_text_param(&metadata.album_artist),
                metadata_text_param(&metadata.composer),
                metadata_text_param(&metadata.grouping),
                metadata_text_param(&metadata.genre),
                metadata.track_number.map(i64::from),
                metadata.track_total.map(i64::from),
                metadata.disc_number.map(i64::from),
                metadata.disc_total.map(i64::from),
                metadata.year.map(i64::from),
                metadata.compilation,
                metadata.bpm.map(|bpm| i64::from(bpm.hundredths())),
                metadata.key.map(MusicalKey::short_code),
                metadata_text_param(&metadata.comments),
                metadata_text_param(&metadata.lyrics),
                metadata_text_param(&metadata.title_sort),
                metadata_text_param(&metadata.artist_sort),
                metadata_text_param(&metadata.album_sort),
                metadata_text_param(&metadata.album_artist_sort),
                metadata_text_param(&metadata.composer_sort),
                metadata.bpm_set_by_user,
                key_origin_to_db(metadata.key_origin),
            ],
        )
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn delete_track(connection: &Connection, track_id: TrackId) -> StoreResult<()> {
    // Cached: a removal or a duplicate consolidation runs this once per
    // track.
    connection
        .prepare_cached("DELETE FROM tracks WHERE id = ?1")
        .and_then(|mut statement| statement.execute(params![track_id.get()]))
        .map(|_| ())
        .map_err(StoreError::from)
}

pub(super) fn delete_tracks(connection: &mut Connection, track_ids: &[TrackId]) -> StoreResult<()> {
    let transaction = connection.transaction().map_err(StoreError::from)?;
    for track_id in track_ids {
        delete_track(&transaction, *track_id)?;
    }
    transaction.commit().map_err(StoreError::from)
}

pub(super) fn track(connection: &Connection, track_id: TrackId) -> StoreResult<Option<Track>> {
    let mut statement = connection
        .prepare(SELECT_TRACK_BY_ID_SQL.as_str())
        .map_err(StoreError::from)?;
    let mut rows = statement
        .query(params![track_id.get()])
        .map_err(StoreError::from)?;

    rows.next()
        .map_err(StoreError::from)?
        .map(track_from_row)
        .transpose()
}

pub(super) fn track_id_at(
    connection: &Connection,
    relative_path: &TrackRelativePath,
) -> StoreResult<Option<TrackId>> {
    let raw = connection
        .query_row(
            "SELECT id FROM tracks WHERE relative_path = ?1",
            params![relative_path_bytes(relative_path)],
            |row| row.get::<_, i64>(0),
        )
        .optional()
        .map_err(StoreError::from)?;
    raw.map(|raw| TrackId::new(raw).ok_or(StoreError::InvalidStoredId(raw)))
        .transpose()
}

/// Whether `track_id` is in the library. A background result that
/// arrives for a track removed meanwhile has nothing to attach to.
pub(super) fn is_in_library(connection: &Connection, track_id: TrackId) -> StoreResult<bool> {
    connection
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM tracks WHERE id = ?1)",
            params![track_id.get()],
            |row| row.get(0),
        )
        .map_err(StoreError::from)
}

pub(super) fn tracks(connection: &Connection) -> StoreResult<Vec<Track>> {
    let mut statement = connection
        .prepare(SELECT_ALL_TRACKS_SQL.as_str())
        .map_err(StoreError::from)?;
    let mut rows = statement.query([]).map_err(StoreError::from)?;
    let mut tracks = Vec::new();

    while let Some(row) = rows.next().map_err(StoreError::from)? {
        tracks.push(track_from_row(row)?);
    }
    // The row count is unknown up front, so the vector grew by doubling;
    // callers keep the whole library for the session, which would hold
    // up to twice the tracks' size (#306).
    tracks.shrink_to_fit();

    Ok(tracks)
}

pub(super) fn genre_track_counts(connection: &Connection) -> StoreResult<Vec<(String, u64)>> {
    let mut statement = connection
        .prepare(
            "SELECT genre, COUNT(*) FROM tracks \
                 WHERE genre IS NOT NULL AND TRIM(genre) <> '' \
                 GROUP BY genre",
        )
        .map_err(StoreError::from)?;
    let mut rows = statement.query([]).map_err(StoreError::from)?;
    let mut counts = Vec::new();
    while let Some(row) = rows.next().map_err(StoreError::from)? {
        let genre: String = row.get(0).map_err(StoreError::from)?;
        // SQL TRIM strips spaces only; the contract is non-blank.
        if !genre.trim().is_empty() {
            let count: i64 = row.get(1).map_err(StoreError::from)?;
            let count = u64::try_from(count)
                .map_err(|_| StoreError::Database("genre track count is negative".to_owned()))?;
            counts.push((genre, count));
        }
    }
    Ok(counts)
}
