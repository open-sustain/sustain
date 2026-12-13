// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Ordered SQLite schema migrations.
//!
//! Migration 1 is the complete alpha baseline. Unversioned databases that
//! already contain application tables are rejected: pre-versioning
//! development databases must be deleted and rebuilt by scanning the library.

use rusqlite::Connection;
use sustain_domain::{MusicalKey, TrackMetadata};

use crate::{
    StoreError, StoreResult,
    schema::{
        ADD_LISTENING_HISTORY_SQL, ADD_PLAYLIST_ITEM_PICTURES_SQL, ADD_SYNC_DEVICE_ARTISTS_SQL,
        ADD_SYNC_DEVICE_ENTIRE_LIBRARY_SQL, ADD_SYNC_MANIFEST_ANLZ_SQL,
        ADD_SYNC_PIONEER_EXPORT_SQL, ADD_SYNC_PLAYLIST_FILES_SQL, ADD_TRACK_BEAT_GRID_SQL,
        ADD_TRACK_BIT_DEPTH_SQL, ADD_TRACK_BPM_SET_BY_USER_SQL, ADD_TRACK_COLUMN_SORT_SQL,
        ADD_TRACK_KEY_ORIGIN_SQL, ADD_TRACK_PLAYBACK_OPTIONS_SQL,
        BACKFILL_GENERATED_SORT_FIELDS_SQL, INDEX_PLAYLIST_ENTRIES_BY_TRACK_SQL,
        MOVE_WAVEFORMS_TO_CACHE_SQL, NORMALIZE_EMPTY_TRACK_METADATA_SQL,
        RECORD_CHECKED_LIBRARY_ROOT_SQL, RECORD_TAG_MIRROR_FIELDS_SQL,
        RENAME_SYNC_CATALOGUE_RECORD_SQL, REREAD_FLAC_WITHOUT_LENGTH_SQL,
        RETRY_EMPTY_CONTAINER_ANALYSIS_ATTEMPTS_SQL, RETRY_EMPTY_FLAC_ANALYSIS_ATTEMPTS_SQL,
        RETRY_EMPTY_OGG_ANALYSIS_ATTEMPTS_SQL, RETRY_HIGH_RATE_MP4_ANALYSIS_ATTEMPTS_SQL,
        SCHEMA_SQL, STORE_BPM_IN_HUNDREDTHS_SQL, STORE_SMART_PLAYLIST_RULE_DATES_AS_DAYS_SQL,
        VERSION_ANALYSIS_PER_CAPABILITY_SQL, VERSION_ONLINE_ATTEMPTS_PER_CAPABILITY_SQL,
    },
};

pub(crate) const CURRENT_SCHEMA_VERSION: u32 = 34;

#[derive(Clone, Copy)]
struct Migration {
    version: u32,
    description: &'static str,
    step: MigrationStep,
}

/// What a migration does, run inside the migration's transaction.
#[derive(Clone, Copy)]
enum MigrationStep {
    /// A batch of SQL statements. The default: schema changes and value
    /// rewrites that SQL can express.
    Sql(&'static str),
    /// A data rewrite that has to apply a domain rule SQL cannot express,
    /// such as parsing free-form text. The rule must only ever produce
    /// values every later build reads as valid.
    Rust(fn(&Connection) -> rusqlite::Result<()>),
}

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        description: "initial alpha schema",
        step: MigrationStep::Sql(SCHEMA_SQL),
    },
    Migration {
        version: 2,
        description: "persist track table sort order per scope",
        step: MigrationStep::Sql(ADD_TRACK_COLUMN_SORT_SQL),
    },
    Migration {
        version: 3,
        description: "backfill generated sort fields",
        step: MigrationStep::Sql(BACKFILL_GENERATED_SORT_FIELDS_SQL),
    },
    Migration {
        version: 4,
        description: "persist per-device artist sync selections",
        step: MigrationStep::Sql(ADD_SYNC_DEVICE_ARTISTS_SQL),
    },
    Migration {
        version: 5,
        description: "normalize empty track metadata strings",
        step: MigrationStep::Sql(NORMALIZE_EMPTY_TRACK_METADATA_SQL),
    },
    Migration {
        version: 6,
        description: "record the Pioneer analysis pair each sync manifest entry owns",
        step: MigrationStep::Sql(ADD_SYNC_MANIFEST_ANLZ_SQL),
    },
    Migration {
        version: 7,
        description: "normalize stored musical keys and drop text that is not a key",
        step: MigrationStep::Rust(normalize_musical_keys),
    },
    Migration {
        version: 8,
        description: "store tempos to the hundredth of a beat",
        step: MigrationStep::Sql(STORE_BPM_IN_HUNDREDTHS_SQL),
    },
    Migration {
        version: 9,
        description: "store each track's beat grid",
        step: MigrationStep::Sql(ADD_TRACK_BEAT_GRID_SQL),
    },
    Migration {
        version: 10,
        description: "store each track's bit depth and rescan every file once to learn it",
        step: MigrationStep::Sql(ADD_TRACK_BIT_DEPTH_SQL),
    },
    Migration {
        version: 11,
        description: "remember which BPMs the user typed, and measure every other one again",
        step: MigrationStep::Sql(ADD_TRACK_BPM_SET_BY_USER_SQL),
    },
    Migration {
        version: 12,
        description: "move waveforms out of the library into the waveform cache",
        step: MigrationStep::Sql(MOVE_WAVEFORMS_TO_CACHE_SQL),
    },
    Migration {
        version: 13,
        description: "version analysis attempts per capability",
        step: MigrationStep::Sql(VERSION_ANALYSIS_PER_CAPABILITY_SQL),
    },
    Migration {
        version: 14,
        description: "index playlist entries by track",
        step: MigrationStep::Sql(INDEX_PLAYLIST_ENTRIES_BY_TRACK_SQL),
    },
    Migration {
        version: 15,
        description: "remember where each key came from",
        step: MigrationStep::Sql(ADD_TRACK_KEY_ORIGIN_SQL),
    },
    Migration {
        version: 16,
        description: "version online attempts per capability",
        step: MigrationStep::Sql(VERSION_ONLINE_ATTEMPTS_PER_CAPABILITY_SQL),
    },
    Migration {
        version: 17,
        description: "attempt again every FLAC analysis that left nothing behind",
        step: MigrationStep::Sql(RETRY_EMPTY_FLAC_ANALYSIS_ATTEMPTS_SQL),
    },
    Migration {
        version: 18,
        description: "attempt again every analysis of an MP4 file above 65,535 Hz",
        step: MigrationStep::Sql(RETRY_HIGH_RATE_MP4_ANALYSIS_ATTEMPTS_SQL),
    },
    Migration {
        version: 19,
        description: "record the playlist files a sync wrote to a device",
        step: MigrationStep::Sql(ADD_SYNC_PLAYLIST_FILES_SQL),
    },
    Migration {
        version: 20,
        description: "repair a library built by the withdrawn draft of migration 15",
        step: MigrationStep::Rust(repair_withdrawn_key_origin_draft),
    },
    Migration {
        version: 21,
        description: "generate the article sort keys migration 3 missed, by the import rule",
        step: MigrationStep::Rust(fill_missing_generated_sort_fields),
    },
    Migration {
        version: 22,
        description: "store smart playlist date rules as calendar days",
        step: MigrationStep::Sql(STORE_SMART_PLAYLIST_RULE_DATES_AS_DAYS_SQL),
    },
    Migration {
        version: 23,
        description: "record the Pioneer export a sync left on a device",
        step: MigrationStep::Sql(ADD_SYNC_PIONEER_EXPORT_SQL),
    },
    Migration {
        version: 24,
        description: "record which fields a pending tag mirror writes",
        step: MigrationStep::Sql(RECORD_TAG_MIRROR_FIELDS_SQL),
    },
    Migration {
        version: 25,
        description: "record the library root track availability was checked against",
        step: MigrationStep::Sql(RECORD_CHECKED_LIBRARY_ROOT_SQL),
    },
    Migration {
        version: 26,
        description: "attempt again every WAV, AIFF, MP4 and Ogg Vorbis analysis that left nothing behind",
        step: MigrationStep::Sql(RETRY_EMPTY_CONTAINER_ANALYSIS_ATTEMPTS_SQL),
    },
    Migration {
        version: 27,
        description: "name the device catalogue record for every layout that keeps one",
        step: MigrationStep::Sql(RENAME_SYNC_CATALOGUE_RECORD_SQL),
    },
    Migration {
        version: 28,
        description: "remember whether a device takes the entire library",
        step: MigrationStep::Sql(ADD_SYNC_DEVICE_ENTIRE_LIBRARY_SQL),
    },
    Migration {
        version: 29,
        description: "keep the picture a user chose for a playlist, smart playlist or folder",
        step: MigrationStep::Sql(ADD_PLAYLIST_ITEM_PICTURES_SQL),
    },
    Migration {
        version: 30,
        description: "log every play and skip in a listening history",
        step: MigrationStep::Sql(ADD_LISTENING_HISTORY_SQL),
    },
    Migration {
        version: 31,
        description: "keep how each track plays: volume adjustment, start and stop, skipped by shuffle",
        step: MigrationStep::Sql(ADD_TRACK_PLAYBACK_OPTIONS_SQL),
    },
    Migration {
        version: 32,
        description: "read again every FLAC file read as lasting nothing",
        step: MigrationStep::Sql(REREAD_FLAC_WITHOUT_LENGTH_SQL),
    },
    Migration {
        version: 33,
        description: "include tracks in automatic playback by default",
        step: MigrationStep::Sql(
            "ALTER TABLE tracks ADD COLUMN checked INTEGER NOT NULL DEFAULT 1 CHECK (checked IN (0, 1))",
        ),
    },
    Migration {
        version: 34,
        description: "attempt again every Ogg analysis that left nothing behind, now that Opus decodes",
        step: MigrationStep::Sql(RETRY_EMPTY_OGG_ANALYSIS_ATTEMPTS_SQL),
    },
];

const _: () = {
    assert!(MIGRATIONS.len() == CURRENT_SCHEMA_VERSION as usize);
    let mut index = 0;
    while index < MIGRATIONS.len() {
        assert!(MIGRATIONS[index].version == index as u32 + 1);
        index += 1;
    }
};

/// Bring the database to the current schema. A database without one (a
/// new file, or an empty one created beforehand) is created as a library
/// whole, starter smart playlists included, in one transaction: an open
/// interrupted at any point leaves it without a schema, to be created
/// again next time, never a library that missed its starter set (#360).
pub(crate) fn apply_pending(connection: &Connection) -> StoreResult<()> {
    migrate(
        connection,
        MIGRATIONS,
        crate::sqlite::write_starter_smart_playlists,
    )
}

/// The schema of `migrations` alone, for tests that build the database an
/// earlier registry made: their registries can end before the tables a new
/// library's starter content needs.
#[cfg(test)]
fn apply_pending_from_registry(
    connection: &Connection,
    migrations: &[Migration],
) -> StoreResult<()> {
    migrate(connection, migrations, |_| Ok(()))
}

/// Apply every migration of `migrations` the database has not; a database
/// without a schema gets all of them and `new_library_content` in one
/// transaction, and any other gets each in its own.
fn migrate(
    connection: &Connection,
    migrations: &[Migration],
    new_library_content: impl FnOnce(&Connection) -> StoreResult<()>,
) -> StoreResult<()> {
    connection
        .execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(StoreError::from)?;
    let current = user_version(connection)?;
    let supported = migrations.last().map_or(0, |migration| migration.version);
    if current > supported {
        return Err(StoreError::DatabaseAhead { current, supported });
    }
    if current == 0 && has_application_tables(connection)? {
        return Err(StoreError::UnversionedDatabaseNotEmpty);
    }

    let mut pending = migrations
        .iter()
        .filter(|migration| migration.version > current);
    if current == 0 {
        return in_transaction(connection, || {
            pending.try_for_each(|migration| run_migration(connection, migration))?;
            new_library_content(connection)
        });
    }
    pending.try_for_each(|migration| {
        in_transaction(connection, || run_migration(connection, migration))
    })
}

fn run_migration(connection: &Connection, migration: &Migration) -> StoreResult<()> {
    match migration.step {
        MigrationStep::Sql(sql) => connection.execute_batch(sql),
        MigrationStep::Rust(rewrite) => rewrite(connection),
    }
    .and_then(|()| connection.pragma_update(None, "user_version", migration.version))
    .map_err(|error| StoreError::MigrationFailed {
        version: migration.version,
        description: migration.description,
        detail: error.to_string(),
    })
}

/// Run `work` in an immediate transaction, committed only if it succeeds.
fn in_transaction(
    connection: &Connection,
    work: impl FnOnce() -> StoreResult<()>,
) -> StoreResult<()> {
    connection
        .execute_batch("BEGIN IMMEDIATE;")
        .map_err(StoreError::from)?;
    let outcome = work().and_then(|()| {
        connection
            .execute_batch("COMMIT;")
            .map_err(StoreError::from)
    });
    if outcome.is_err() {
        let _ = connection.execute_batch("ROLLBACK;");
    }
    outcome
}

/// Migration 7. Keys used to be stored as whatever text the file's key tag
/// held: the same key in a dozen spellings (`Am`, `Amin`, `8A`, `A min`)
/// and, now and then, text that is no key at all (a URL a ripper left
/// behind). Every value is re-read with [`MusicalKey::parse`], the rule
/// import now applies, and stored as its canonical short code. Text that
/// is not a key is cleared together with the track's key-analysis
/// attempt, so analysis fills the key in (it never overwrites a stored
/// key, so an earlier attempt left the junk in place). Canonical
/// short codes parse to themselves, so the rewrite is idempotent and its
/// output is valid for every later build.
fn normalize_musical_keys(connection: &Connection) -> rusqlite::Result<()> {
    let mut select =
        connection.prepare("SELECT id, musical_key FROM tracks WHERE musical_key IS NOT NULL")?;
    let stored = select
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut update = connection.prepare("UPDATE tracks SET musical_key = ?1 WHERE id = ?2")?;
    let mut forget_attempt = connection
        .prepare("UPDATE track_analysis SET key_attempted_at_unix = NULL WHERE track_id = ?1")?;
    for (id, text) in stored {
        let canonical = MusicalKey::parse(&text).map(MusicalKey::short_code);
        if canonical != Some(text.as_str()) {
            update.execute(rusqlite::params![canonical, id])?;
        }
        if canonical.is_none() {
            forget_attempt.execute([id])?;
        }
    }
    Ok(())
}

/// Migration 20. For a short while before any release, `main` defined
/// migration 15 as a `tracks.key_set_by_user` flag; it was then rewritten
/// as `tracks.key_origin`. A library opened by a build from that window
/// recorded version 15 without `key_origin`, so every later build fails to
/// read its tracks. This step gives such a library the column the current
/// migration 15 adds, carries each typed key over as
/// [`KeyOrigin::Typed`](sustain_domain::KeyOrigin) (every other key stays
/// imported, as the current migration 15 leaves it), and drops the
/// withdrawn flag, leaving the schema a fresh library has. On every other
/// library `key_origin` already exists and the step changes nothing.
fn repair_withdrawn_key_origin_draft(connection: &Connection) -> rusqlite::Result<()> {
    let has_key_origin = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM pragma_table_info('tracks') WHERE name = 'key_origin')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if has_key_origin {
        return Ok(());
    }
    connection.execute_batch(ADD_TRACK_KEY_ORIGIN_SQL)?;
    connection.execute_batch(
        "UPDATE tracks SET key_origin = 1 WHERE key_set_by_user = 1;
         ALTER TABLE tracks DROP COLUMN key_set_by_user;",
    )
}

/// Migration 21. Migration 3 generated leading-article sort keys in SQL,
/// which recognises an article only before an ASCII space; import applies
/// the domain rule, which takes any whitespace. "The\u{a0}Beatles" upgraded
/// through migration 3 kept no sort key and filed under T, while a fresh
/// import files it under B. Every sort key still missing is filled by
/// [`TrackMetadata::fill_missing_generated_sort_fields`], the rule import
/// applies; a key already present, typed or generated, stays as it is.
/// Filled keys are generated sort keys, which every later build reads, and
/// a second pass finds nothing missing, so the step is idempotent.
fn fill_missing_generated_sort_fields(connection: &Connection) -> rusqlite::Result<()> {
    let mut select = connection.prepare(
        "SELECT id, title, title_sort, artist, artist_sort, album, album_sort, \
                album_artist, album_artist_sort, composer, composer_sort \
         FROM tracks",
    )?;
    let stored = select
        .query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                TrackMetadata {
                    title: row.get(1)?,
                    title_sort: row.get(2)?,
                    artist: row.get(3)?,
                    artist_sort: row.get(4)?,
                    album: row.get(5)?,
                    album_sort: row.get(6)?,
                    album_artist: row.get(7)?,
                    album_artist_sort: row.get(8)?,
                    composer: row.get(9)?,
                    composer_sort: row.get(10)?,
                    ..TrackMetadata::default()
                },
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut update = connection.prepare(
        "UPDATE tracks SET title_sort = ?1, artist_sort = ?2, album_sort = ?3, \
                album_artist_sort = ?4, composer_sort = ?5 \
         WHERE id = ?6",
    )?;
    for (id, stored) in stored {
        let mut filled = stored.clone();
        filled.fill_missing_generated_sort_fields();
        if filled != stored {
            update.execute(rusqlite::params![
                filled.title_sort,
                filled.artist_sort,
                filled.album_sort,
                filled.album_artist_sort,
                filled.composer_sort,
                id,
            ])?;
        }
    }
    Ok(())
}

fn user_version(connection: &Connection) -> StoreResult<u32> {
    connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(StoreError::from)
}

fn has_application_tables(connection: &Connection) -> StoreResult<bool> {
    connection
        .query_row(
            "SELECT EXISTS( \
                SELECT 1 FROM sqlite_schema \
                WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
            )",
            [],
            |row| row.get(0),
        )
        .map_err(StoreError::from)
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;
    use sustain_domain::{
        CalendarDate, SmartPlaylistDateField, SmartPlaylistId, SmartPlaylistRule,
    };

    use super::*;

    const EXPECTED_TABLES: &[&str] = &[
        "checked_library_root",
        "listening_history",
        "playlist_entries",
        "playlist_folders",
        "playlist_item_pictures",
        "playlists",
        "smart_playlist_rules",
        "smart_playlists",
        "smart_shuffle_index",
        "source_fingerprint_cache",
        "sync_catalogue_artwork",
        "sync_catalogue_databases",
        "sync_device_artists",
        "sync_device_playlists",
        "sync_devices",
        "sync_manifest",
        "sync_playlist_files",
        "tag_mirror_outbox",
        "track_acoustics",
        "track_analysis",
        "track_beat_grid",
        "track_column_layout_default",
        "track_column_layout_playlist_override",
        "track_column_layout_smart_playlist_override",
        "track_column_sort_default",
        "track_column_sort_playlist_override",
        "track_column_sort_smart_playlist_override",
        "track_online_status",
        "track_playback_options",
        "track_synced_lyrics",
        "tracks",
    ];

    #[test]
    fn a_library_whose_creation_fails_is_left_without_a_schema() {
        let connection = Connection::open_in_memory().expect("open database");

        let failed = migrate(&connection, MIGRATIONS, |_| {
            Err(StoreError::StoreUnavailable)
        });

        assert!(matches!(failed, Err(StoreError::StoreUnavailable)));
        assert_eq!(user_version(&connection).expect("version"), 0);
        assert!(!has_application_tables(&connection).expect("tables"));
        // The next open creates it whole, starter set included.
        apply_pending(&connection).expect("create the library");
        let starter: i64 = connection
            .query_row("SELECT COUNT(*) FROM smart_playlists", [], |row| row.get(0))
            .expect("count smart playlists");
        assert_eq!(starter, 7);
    }

    #[test]
    fn fresh_database_applies_every_migration() {
        let connection = Connection::open_in_memory().expect("connection");

        apply_pending(&connection).expect("migrate");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(tables(&connection), EXPECTED_TABLES);
    }

    #[test]
    fn migration_runner_is_idempotent() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending(&connection).expect("first migrate");

        apply_pending(&connection).expect("second migrate");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(tables(&connection), EXPECTED_TABLES);
    }

    #[test]
    fn upgrade_from_v1_adds_sort_tables_and_preserves_data() {
        let connection = Connection::open_in_memory().expect("connection");
        // Stand up an existing alpha library pinned at schema version 1.
        connection
            .execute_batch(SCHEMA_SQL)
            .expect("baseline schema");
        connection
            .pragma_update(None, "user_version", 1)
            .expect("set version");
        connection
            .execute(
                "INSERT INTO track_column_layout_default (column_id, position, visible, width_px) \
                 VALUES ('date_added', 0, 1, 120)",
                [],
            )
            .expect("seed layout");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(tables(&connection), EXPECTED_TABLES);
        // The pre-existing layout row survives the migration untouched.
        let column_id: String = connection
            .query_row(
                "SELECT column_id FROM track_column_layout_default",
                [],
                |row| row.get(0),
            )
            .expect("layout preserved");
        assert_eq!(column_id, "date_added");
    }

    #[test]
    fn upgrade_from_v2_backfills_generated_sort_fields() {
        let connection = Connection::open_in_memory().expect("connection");
        connection
            .execute_batch(SCHEMA_SQL)
            .expect("baseline schema");
        connection
            .execute_batch(ADD_TRACK_COLUMN_SORT_SQL)
            .expect("schema version 2 migration");
        connection
            .execute_batch(
                r#"
                INSERT INTO tracks (
                    id, relative_path, title, artist, album, album_artist,
                    composer, title_sort, artist_sort, album_sort,
                    album_artist_sort, composer_sort
                )
                VALUES
                    (
                        1, x'61', 'The Song', 'The Artist', 'A Record',
                        'An Album Artist', 'The Composer', NULL, '   ',
                        NULL, NULL, NULL
                    ),
                    (
                        2, x'62', 'The Explicit Song', 'The Explicit Artist',
                        NULL, NULL, NULL, 'Song, Explicit The',
                        'Artist, Explicit The', NULL, NULL, NULL
                    );
                "#,
            )
            .expect("seed version 2 tracks");
        connection
            .pragma_update(None, "user_version", 2)
            .expect("set version");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        let generated: [Option<String>; 5] = connection
            .query_row(
                "SELECT title_sort, artist_sort, album_sort, album_artist_sort, composer_sort \
                 FROM tracks WHERE id = 1",
                [],
                |row| {
                    Ok([
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ])
                },
            )
            .expect("generated row");
        assert_eq!(
            generated,
            [
                Some("Song (The)".to_owned()),
                Some("Artist (The)".to_owned()),
                Some("Record (A)".to_owned()),
                Some("Album Artist (An)".to_owned()),
                Some("Composer (The)".to_owned()),
            ]
        );

        let explicit: (Option<String>, Option<String>) = connection
            .query_row(
                "SELECT title_sort, artist_sort FROM tracks WHERE id = 2",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("explicit row");
        assert_eq!(
            explicit,
            (
                Some("Song, Explicit The".to_owned()),
                Some("Artist, Explicit The".to_owned()),
            )
        );
    }

    #[test]
    fn upgrade_from_v3_adds_artist_selection_table_and_preserves_devices() {
        let connection = Connection::open_in_memory().expect("connection");
        connection
            .execute_batch(SCHEMA_SQL)
            .expect("baseline schema");
        connection
            .execute_batch(ADD_TRACK_COLUMN_SORT_SQL)
            .expect("schema version 2 migration");
        connection
            .execute_batch(BACKFILL_GENERATED_SORT_FIELDS_SQL)
            .expect("schema version 3 migration");
        connection
            .execute_batch("DROP TABLE sync_device_artists;")
            .expect("simulate pre-v4 schema");
        connection
            .execute(
                "INSERT INTO sync_devices \
                 (id, label, kind, layout, sub_path, files_per_folder_cap, volume_id) \
                 VALUES ('dev', 'USB', 0, 0, '', 0, NULL)",
                [],
            )
            .expect("seed device");
        connection
            .execute(
                "INSERT INTO sync_device_playlists \
                 (device_id, item_kind, item_id, position) VALUES ('dev', 0, 7, 0)",
                [],
            )
            .expect("seed playlist selection");
        connection
            .pragma_update(None, "user_version", 3)
            .expect("set version");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(tables(&connection), EXPECTED_TABLES);
        let selection: (String, i64) = connection
            .query_row(
                "SELECT device_id, item_id FROM sync_device_playlists",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("playlist selection preserved");
        assert_eq!(selection, ("dev".to_owned(), 7));
        let artist_count: i64 = connection
            .query_row("SELECT COUNT(*) FROM sync_device_artists", [], |row| {
                row.get(0)
            })
            .expect("artist table present");
        assert_eq!(artist_count, 0);
    }

    #[test]
    fn upgrade_from_v4_normalizes_empty_track_metadata_strings() {
        let connection = Connection::open_in_memory().expect("connection");
        connection
            .execute_batch(SCHEMA_SQL)
            .expect("baseline schema");
        connection
            .execute_batch(ADD_TRACK_COLUMN_SORT_SQL)
            .expect("schema version 2 migration");
        connection
            .execute_batch(BACKFILL_GENERATED_SORT_FIELDS_SQL)
            .expect("schema version 3 migration");
        connection
            .execute_batch(ADD_SYNC_DEVICE_ARTISTS_SQL)
            .expect("schema version 4 migration");
        connection
            .execute_batch(
                r#"
                INSERT INTO tracks (
                    id, relative_path, title, artist, album, album_artist,
                    composer, genre, grouping, musical_key, comments, lyrics,
                    title_sort, artist_sort, album_sort, album_artist_sort,
                    composer_sort
                )
                VALUES
                    (
                        1, x'61', '', ' ', char(9), char(10), char(11),
                        char(12), char(13), char(9) || char(10),
                        char(13) || char(32), char(32) || char(9),
                        '', ' ', char(10), char(13), char(9)
                    ),
                    (
                        2, x'62', '  Real title  ', NULL, 'Album',
                        'The Artist', 'Composer', 'Genre', 'Grouping',
                        '8A', '  Real comment  ', 'line one' || char(10),
                        ' Title Sort ', 'Artist Sort', 'Album Sort',
                        'Album Artist Sort', 'Composer Sort'
                    );
                "#,
            )
            .expect("seed version 4 tracks");
        connection
            .pragma_update(None, "user_version", 4)
            .expect("set version");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        let normalized: [Option<String>; 15] = connection
            .query_row(
                "SELECT title, artist, album, album_artist, composer, genre, \
                        grouping, musical_key, comments, lyrics, title_sort, \
                        artist_sort, album_sort, album_artist_sort, composer_sort \
                 FROM tracks WHERE id = 1",
                [],
                |row| {
                    Ok([
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                        row.get(12)?,
                        row.get(13)?,
                        row.get(14)?,
                    ])
                },
            )
            .expect("normalized row");
        let absent: [Option<String>; 15] = std::array::from_fn(|_| None);
        assert_eq!(normalized, absent);

        let preserved: [Option<String>; 15] = connection
            .query_row(
                "SELECT title, artist, album, album_artist, composer, genre, \
                        grouping, musical_key, comments, lyrics, title_sort, \
                        artist_sort, album_sort, album_artist_sort, composer_sort \
                 FROM tracks WHERE id = 2",
                [],
                |row| {
                    Ok([
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                        row.get(8)?,
                        row.get(9)?,
                        row.get(10)?,
                        row.get(11)?,
                        row.get(12)?,
                        row.get(13)?,
                        row.get(14)?,
                    ])
                },
            )
            .expect("preserved row");
        assert_eq!(
            preserved,
            [
                Some("  Real title  ".to_owned()),
                None,
                Some("Album".to_owned()),
                Some("The Artist".to_owned()),
                Some("Composer".to_owned()),
                Some("Genre".to_owned()),
                Some("Grouping".to_owned()),
                // Kept by migration 5, then normalized by migration 7.
                Some("Am".to_owned()),
                Some("  Real comment  ".to_owned()),
                Some("line one\n".to_owned()),
                Some(" Title Sort ".to_owned()),
                Some("Artist Sort".to_owned()),
                Some("Album Sort".to_owned()),
                Some("Album Artist Sort".to_owned()),
                Some("Composer Sort".to_owned()),
            ]
        );
    }

    #[test]
    fn upgrade_from_v5_adds_manifest_anlz_record_and_preserves_entries() {
        let connection = Connection::open_in_memory().expect("connection");
        for sql in [
            SCHEMA_SQL,
            ADD_TRACK_COLUMN_SORT_SQL,
            BACKFILL_GENERATED_SORT_FIELDS_SQL,
            ADD_SYNC_DEVICE_ARTISTS_SQL,
            NORMALIZE_EMPTY_TRACK_METADATA_SQL,
        ] {
            connection
                .execute_batch(sql)
                .expect("schema up to version 5");
        }
        connection
            .execute_batch(
                "INSERT INTO sync_devices \
                 (id, label, kind, layout, sub_path, files_per_folder_cap, volume_id) \
                 VALUES ('dev', 'USB', 0, 2, '', 0, NULL); \
                 INSERT INTO sync_manifest (device_id, track_id, on_device_path, fingerprint) \
                 VALUES ('dev', 7, 'Contents/A/B/1.mp3', 'fp');",
            )
            .expect("seed version 5 manifest");
        connection
            .pragma_update(None, "user_version", 5)
            .expect("set version");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(tables(&connection), EXPECTED_TABLES);
        let entry: (i64, String, String, Option<String>, Option<String>) = connection
            .query_row(
                "SELECT track_id, on_device_path, fingerprint, anlz_path, anlz_digest \
                 FROM sync_manifest",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .expect("manifest entry preserved");
        assert_eq!(
            entry,
            (
                7,
                "Contents/A/B/1.mp3".to_owned(),
                "fp".to_owned(),
                None,
                None
            )
        );
        // A path without its digest (or the reverse) is rejected.
        for (path, digest) in [(Some("PIONEER/x.DAT"), None), (None, Some("ab"))] {
            let result = connection.execute(
                "INSERT INTO sync_manifest \
                 (device_id, track_id, on_device_path, fingerprint, anlz_path, anlz_digest) \
                 VALUES ('dev', 8, 'Contents/A/B/2.mp3', 'fp', ?1, ?2)",
                rusqlite::params![path, digest],
            );
            assert!(result.is_err(), "{path:?} / {digest:?}");
        }
    }

    #[test]
    fn upgrade_from_v6_normalizes_musical_keys_and_clears_text_that_is_not_a_key() {
        let connection = Connection::open_in_memory().expect("connection");
        for sql in [
            SCHEMA_SQL,
            ADD_TRACK_COLUMN_SORT_SQL,
            BACKFILL_GENERATED_SORT_FIELDS_SQL,
            ADD_SYNC_DEVICE_ARTISTS_SQL,
            NORMALIZE_EMPTY_TRACK_METADATA_SQL,
            ADD_SYNC_MANIFEST_ANLZ_SQL,
        ] {
            connection
                .execute_batch(sql)
                .expect("schema up to version 6");
        }
        // Spellings found in a real library, one per row.
        let stored = [
            ("Am", Some("Am")),
            ("Amin", Some("Am")),
            ("A#min", Some("Bbm")),
            ("G#m", Some("Abm")),
            ("D#", Some("Eb")),
            ("G m", Some("Gm")),
            ("Emaj", Some("E")),
            ("8A", Some("Am")),
            ("3B", Some("Db")),
            ("F#m", Some("F#m")),
            ("www.RnB4U.in", None),
        ];
        for (index, (text, _)) in stored.iter().enumerate() {
            connection
                .execute(
                    "INSERT INTO tracks (id, relative_path, title, musical_key) \
                     VALUES (?1, ?2, 'Title', ?3)",
                    rusqlite::params![index as i64 + 1, vec![b'a' + index as u8], text],
                )
                .expect("seed track");
        }
        connection
            .execute(
                "INSERT INTO tracks (id, relative_path, musical_key) VALUES (100, x'7a', NULL)",
                [],
            )
            .expect("seed keyless track");
        // Key analysis already ran on the junk track and on a keyed one.
        let junk_id = stored.len() as i64;
        for track_id in [1, junk_id] {
            connection
                .execute(
                    "INSERT INTO track_analysis \
                     (track_id, bpm_attempted_at_unix, key_attempted_at_unix, analyzer_version) \
                     VALUES (?1, 10, 20, 1)",
                    [track_id],
                )
                .expect("seed analysis attempt");
        }
        connection
            .pragma_update(None, "user_version", 6)
            .expect("set version");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        let attempts = |track_id: i64| -> (Option<i64>, Option<i64>) {
            connection
                .query_row(
                    "SELECT bpm_attempted_at_unix, key_attempted_at_unix \
                     FROM track_analysis WHERE track_id = ?1",
                    [track_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("analysis row")
        };
        assert_eq!(attempts(1), (Some(10), Some(20)));
        assert_eq!(attempts(junk_id), (Some(10), None));
        for (index, (text, expected)) in stored.iter().enumerate() {
            let (key, title): (Option<String>, String) = connection
                .query_row(
                    "SELECT musical_key, title FROM tracks WHERE id = ?1",
                    [index as i64 + 1],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .expect("track preserved");
            assert_eq!(key.as_deref(), *expected, "{text:?}");
            assert_eq!(title, "Title");
        }
        let keyless: Option<String> = connection
            .query_row("SELECT musical_key FROM tracks WHERE id = 100", [], |row| {
                row.get(0)
            })
            .expect("keyless track preserved");
        assert_eq!(keyless, None);
    }

    #[test]
    fn upgrade_from_v7_stores_tempos_in_hundredths_and_clears_values_that_are_not_a_tempo() {
        let connection = Connection::open_in_memory().expect("connection");
        for sql in [
            SCHEMA_SQL,
            ADD_TRACK_COLUMN_SORT_SQL,
            BACKFILL_GENERATED_SORT_FIELDS_SQL,
            ADD_SYNC_DEVICE_ARTISTS_SQL,
            NORMALIZE_EMPTY_TRACK_METADATA_SQL,
            ADD_SYNC_MANIFEST_ANLZ_SQL,
        ] {
            connection
                .execute_batch(sql)
                .expect("schema up to version 6");
        }
        normalize_musical_keys(&connection).expect("schema version 7 migration");
        // Values found in a real library: whole tempos, zeros, and tempos a
        // tagger stored multiplied by 100.
        let stored: [(Option<i64>, Option<i64>); 6] = [
            (Some(128), Some(12_800)),
            (Some(1), Some(100)),
            (Some(655), Some(65_500)),
            (Some(0), None),
            (Some(12_488), None),
            (None, None),
        ];
        for (index, (bpm, _)) in stored.iter().enumerate() {
            let track_id = index as i64 + 1;
            connection
                .execute(
                    "INSERT INTO tracks (id, relative_path, title, bpm, musical_key) \
                     VALUES (?1, ?2, 'Title', ?3, 'Am')",
                    rusqlite::params![track_id, vec![b'a' + index as u8], bpm],
                )
                .expect("seed track");
            // Tempo analysis already ran on every track.
            connection
                .execute(
                    "INSERT INTO track_analysis \
                     (track_id, bpm_attempted_at_unix, key_attempted_at_unix, analyzer_version) \
                     VALUES (?1, 10, 20, 1)",
                    [track_id],
                )
                .expect("seed analysis attempt");
        }
        connection
            .pragma_update(None, "user_version", 7)
            .expect("set version");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        for (index, (bpm, expected)) in stored.iter().enumerate() {
            let (hundredths, title, key, bpm_attempt, key_attempt): (
                Option<i64>,
                String,
                String,
                Option<i64>,
                Option<i64>,
            ) = connection
                .query_row(
                    "SELECT t.bpm_hundredths, t.title, t.musical_key, \
                            a.bpm_attempted_at_unix, a.key_attempted_at_unix \
                     FROM tracks t JOIN track_analysis a ON a.track_id = t.id \
                     WHERE t.id = ?1",
                    [index as i64 + 1],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                        ))
                    },
                )
                .expect("track preserved");
            assert_eq!(hundredths, *expected, "{bpm:?}");
            assert_eq!((title.as_str(), key.as_str()), ("Title", "Am"));
            // A cleared tempo is analyzed again, and so (version 11) is
            // every held one; only a track that never had a BPM keeps its
            // attempt.
            let expected_bpm_attempt = if bpm.is_none() { Some(10) } else { None };
            assert_eq!(bpm_attempt, expected_bpm_attempt, "{bpm:?}");
            assert_eq!(key_attempt, Some(20));
        }
        let columns: Vec<String> = connection
            .prepare("SELECT name FROM pragma_table_info('tracks')")
            .expect("table info")
            .query_map([], |row| row.get(0))
            .expect("columns")
            .collect::<Result<_, _>>()
            .expect("column names");
        assert!(!columns.iter().any(|column| column == "bpm"));
    }

    #[test]
    fn upgrade_from_v8_adds_an_empty_beat_grid_table_and_preserves_tracks() {
        let connection = Connection::open_in_memory().expect("connection");
        for sql in [
            SCHEMA_SQL,
            ADD_TRACK_COLUMN_SORT_SQL,
            BACKFILL_GENERATED_SORT_FIELDS_SQL,
            ADD_SYNC_DEVICE_ARTISTS_SQL,
            NORMALIZE_EMPTY_TRACK_METADATA_SQL,
            ADD_SYNC_MANIFEST_ANLZ_SQL,
        ] {
            connection
                .execute_batch(sql)
                .expect("schema up to version 6");
        }
        normalize_musical_keys(&connection).expect("schema version 7 migration");
        connection
            .execute_batch(STORE_BPM_IN_HUNDREDTHS_SQL)
            .expect("schema version 8 migration");
        connection
            .execute(
                "INSERT INTO tracks (id, relative_path, title, bpm_hundredths) \
                 VALUES (1, x'61', 'Title', 12886)",
                [],
            )
            .expect("seed track");
        connection
            .execute(
                "INSERT INTO track_analysis \
                 (track_id, bpm_attempted_at_unix, analyzer_version) VALUES (1, 10, 12)",
                [],
            )
            .expect("seed analysis attempt");
        connection
            .pragma_update(None, "user_version", 8)
            .expect("set version");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        let (title, bpm, attempt): (String, i64, Option<i64>) = connection
            .query_row(
                "SELECT t.title, t.bpm_hundredths, a.bpm_attempted_at_unix \
                 FROM tracks t JOIN track_analysis a ON a.track_id = t.id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("track preserved");
        // Version 11 forgets the attempt so the held BPM is measured again.
        assert_eq!((title.as_str(), bpm, attempt), ("Title", 12_886, None));
        let grids: i64 = connection
            .query_row("SELECT COUNT(*) FROM track_beat_grid", [], |row| row.get(0))
            .expect("beat grid table");
        assert_eq!(grids, 0);
        // The table only holds what describes a grid.
        for (tempo, first_beat, number) in [(0, 0, 1), (12_800, -1, 1), (12_800, 0, 5)] {
            assert!(
                connection
                    .execute(
                        "INSERT INTO track_beat_grid VALUES (1, ?1, ?2, ?3)",
                        [tempo, first_beat, number],
                    )
                    .is_err(),
                "{tempo} {first_beat} {number}"
            );
        }
    }

    #[test]
    fn upgrade_from_v9_adds_bit_depth_and_forgets_scan_fingerprints() {
        let connection = Connection::open_in_memory().expect("connection");
        for sql in [
            SCHEMA_SQL,
            ADD_TRACK_COLUMN_SORT_SQL,
            BACKFILL_GENERATED_SORT_FIELDS_SQL,
            ADD_SYNC_DEVICE_ARTISTS_SQL,
            NORMALIZE_EMPTY_TRACK_METADATA_SQL,
            ADD_SYNC_MANIFEST_ANLZ_SQL,
        ] {
            connection
                .execute_batch(sql)
                .expect("schema up to version 6");
        }
        normalize_musical_keys(&connection).expect("schema version 7 migration");
        connection
            .execute_batch(STORE_BPM_IN_HUNDREDTHS_SQL)
            .expect("schema version 8 migration");
        connection
            .execute_batch(ADD_TRACK_BEAT_GRID_SQL)
            .expect("schema version 9 migration");
        connection
            .execute(
                "INSERT INTO tracks \
                 (id, relative_path, title, sample_rate_hz, file_size_bytes, file_modified_at_unix) \
                 VALUES (1, x'61', 'Title', 96000, 1234, 1700000000)",
                [],
            )
            .expect("seed track");
        connection
            .pragma_update(None, "user_version", 9)
            .expect("set version");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        let row: (String, i64, i64, Option<i64>, Option<i64>) = connection
            .query_row(
                "SELECT title, sample_rate_hz, file_size_bytes, file_modified_at_unix, bit_depth \
                 FROM tracks WHERE id = 1",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .expect("track preserved");
        // The fingerprint is forgotten so the next scan reads the file
        // and learns its bit depth; everything else is kept.
        assert_eq!(row, ("Title".to_owned(), 96_000, 1234, None, None));
        for invalid in [0, 256] {
            assert!(
                connection
                    .execute("UPDATE tracks SET bit_depth = ?1 WHERE id = 1", [invalid])
                    .is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn upgrade_from_v10_marks_no_bpm_as_typed_and_measures_held_bpms_again() {
        let connection = Connection::open_in_memory().expect("connection");
        for sql in [
            SCHEMA_SQL,
            ADD_TRACK_COLUMN_SORT_SQL,
            BACKFILL_GENERATED_SORT_FIELDS_SQL,
            ADD_SYNC_DEVICE_ARTISTS_SQL,
            NORMALIZE_EMPTY_TRACK_METADATA_SQL,
            ADD_SYNC_MANIFEST_ANLZ_SQL,
        ] {
            connection
                .execute_batch(sql)
                .expect("schema up to version 6");
        }
        normalize_musical_keys(&connection).expect("schema version 7 migration");
        for sql in [
            STORE_BPM_IN_HUNDREDTHS_SQL,
            ADD_TRACK_BEAT_GRID_SQL,
            ADD_TRACK_BIT_DEPTH_SQL,
        ] {
            connection
                .execute_batch(sql)
                .expect("schema versions 8 to 10");
        }
        // Track 1 holds a BPM; track 2 was measured and found none.
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, title, bpm_hundredths) \
                     VALUES (1, x'61', 'Held', 6300), (2, x'62', 'Empty', NULL);
                 INSERT INTO track_analysis \
                     (track_id, bpm_attempted_at_unix, key_attempted_at_unix, analyzer_version) \
                     VALUES (1, 1700000000, 1700000000, 13), (2, 1700000000, 1700000000, 13);",
            )
            .expect("seed tracks");
        connection
            .pragma_update(None, "user_version", 10)
            .expect("set version");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        // Title, BPM, typed by the user, BPM attempt, key attempt.
        type Row = (String, Option<i64>, bool, Option<i64>, Option<i64>);
        let rows: Vec<Row> = connection
            .prepare(
                "SELECT t.title, t.bpm_hundredths, t.bpm_set_by_user, \
                     a.bpm_attempted_at_unix, a.key_attempted_at_unix \
                 FROM tracks t JOIN track_analysis a ON a.track_id = t.id ORDER BY t.id",
            )
            .expect("prepare")
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        // Values are kept; only the held BPM's attempt is forgotten, so
        // its tempo is measured again and the measurement replaces it.
        assert_eq!(
            rows,
            [
                (
                    "Held".to_owned(),
                    Some(6300),
                    false,
                    None,
                    Some(1_700_000_000)
                ),
                (
                    "Empty".to_owned(),
                    None,
                    false,
                    Some(1_700_000_000),
                    Some(1_700_000_000)
                ),
            ]
        );
        assert!(
            connection
                .execute("UPDATE tracks SET bpm_set_by_user = 2 WHERE id = 1", [])
                .is_err()
        );
    }

    #[test]
    fn upgrade_from_v11_drops_stored_waveforms_and_keeps_analysis_bookkeeping() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..11]).expect("schema version 11");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, title) VALUES (1, x'61', 'Analysed');
                 INSERT INTO track_analysis \
                     (track_id, audio_attempted_at_unix, analyzer_version) \
                     VALUES (1, 1700000000, 15);
                 INSERT INTO track_waveform VALUES (1, 25.0, x'01020304', 6.6, x'01020304');",
            )
            .expect("seed an analysed track");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        let waveform_tables: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'track_waveform'",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(waveform_tables, 0);
        // The attempt is kept; it holds no token yet, so no cached
        // waveform can count for it until its audio is analysed again.
        let (title, attempted, token): (String, Option<i64>, Option<i64>) = connection
            .query_row(
                "SELECT t.title, a.audio_attempted_at_unix, a.audio_attempt_token \
                 FROM tracks t JOIN track_analysis a ON a.track_id = t.id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("analysed track");
        assert_eq!(
            (title.as_str(), attempted, token),
            ("Analysed", Some(1_700_000_000), None)
        );
    }

    #[test]
    fn upgrade_from_v12_versions_each_attempted_capability() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..12]).expect("schema version 12");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path) VALUES (1, x'61');
                 INSERT INTO track_analysis \
                     (track_id, bpm_attempted_at_unix, audio_attempted_at_unix, analyzer_version) \
                     VALUES (1, 1700000000, 1700000000, 15);",
            )
            .expect("seed an analysed track");

        apply_pending(&connection).expect("upgrade");

        let versions: (Option<i64>, Option<i64>, Option<i64>) = connection
            .query_row(
                "SELECT bpm_analyzer_version, key_analyzer_version, audio_analyzer_version \
                 FROM track_analysis",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("versions");
        // Key was never attempted, so it has no version.
        assert_eq!(versions, (Some(15), None, Some(15)));
        assert!(
            connection
                .prepare("SELECT analyzer_version FROM track_analysis")
                .is_err()
        );
    }

    #[test]
    fn upgrade_from_v13_finds_a_tracks_playlist_entries_by_index() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..13]).expect("schema version 13");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path) VALUES (1, x'61'), (2, x'62');
                 INSERT INTO playlists (id, name) VALUES (1, 'Mix');
                 INSERT INTO playlist_entries (playlist_id, track_id, position) \
                     VALUES (1, 1, 0), (1, 2, 1);",
            )
            .expect("seed a playlist");

        apply_pending(&connection).expect("upgrade");

        let plan: String = connection
            .query_row(
                "EXPLAIN QUERY PLAN SELECT 1 FROM playlist_entries WHERE track_id = 1",
                [],
                |row| row.get(3),
            )
            .expect("query plan");
        assert!(plan.contains("playlist_entries_by_track"), "{plan}");
        connection
            .execute("DELETE FROM tracks WHERE id = 1", [])
            .expect("remove a track");
        let left: Vec<i64> = connection
            .prepare("SELECT track_id FROM playlist_entries ORDER BY position")
            .expect("prepare")
            .query_map([], |row| row.get(0))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("entries");
        assert_eq!(left, vec![2]);
    }

    #[test]
    fn upgrade_from_v14_keeps_every_held_key_as_imported() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..14]).expect("schema version 14");
        // Track 1 holds a key; track 2 was measured and found none.
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, title, musical_key) \
                     VALUES (1, x'61', 'Held', 'Am'), (2, x'62', 'Empty', NULL);
                 INSERT INTO track_analysis \
                     (track_id, bpm_attempted_at_unix, key_attempted_at_unix, \
                      bpm_analyzer_version, key_analyzer_version) \
                     VALUES (1, 1700000000, 1700000000, 15, 15), \
                            (2, 1700000000, 1700000000, 15, 15);",
            )
            .expect("seed tracks");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        // Title, key, key origin, BPM attempt, key attempt.
        type Row = (String, Option<String>, i64, Option<i64>, Option<i64>);
        let rows: Vec<Row> = connection
            .prepare(
                "SELECT t.title, t.musical_key, t.key_origin, \
                     a.bpm_attempted_at_unix, a.key_attempted_at_unix \
                 FROM tracks t JOIN track_analysis a ON a.track_id = t.id ORDER BY t.id",
            )
            .expect("prepare")
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows");
        // Values and attempts are kept, and the held key is imported:
        // analysis will not replace it.
        assert_eq!(
            rows,
            [
                (
                    "Held".to_owned(),
                    Some("Am".to_owned()),
                    0,
                    Some(1_700_000_000),
                    Some(1_700_000_000)
                ),
                (
                    "Empty".to_owned(),
                    None,
                    0,
                    Some(1_700_000_000),
                    Some(1_700_000_000)
                ),
            ]
        );
        assert!(
            connection
                .execute("UPDATE tracks SET key_origin = 3 WHERE id = 1", [])
                .is_err()
        );
    }

    #[test]
    fn upgrade_from_v15_versions_each_attempted_online_capability() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..15]).expect("schema version 15");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path) VALUES (1, x'61');
                 INSERT INTO track_online_status \
                     (track_id, tags_attempted_at_unix, lyrics_attempted_at_unix, \
                      provider_version) \
                     VALUES (1, 1700000000, 1700000001, 2);",
            )
            .expect("seed an attempted track");

        apply_pending(&connection).expect("upgrade");

        // Artwork attempt, artwork / tags / lyrics versions, tags and
        // lyrics attempts.
        type Row = (
            Option<i64>,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            Option<i64>,
        );
        let row: Row = connection
            .query_row(
                "SELECT artwork_attempted_at_unix, artwork_provider_version, \
                     tags_provider_version, lyrics_provider_version, \
                     tags_attempted_at_unix, lyrics_attempted_at_unix \
                 FROM track_online_status",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .expect("status");
        // Artwork was never attempted, so it has no version; the attempts
        // themselves are kept.
        assert_eq!(
            row,
            (
                None,
                None,
                Some(2),
                Some(2),
                Some(1_700_000_000),
                Some(1_700_000_001)
            )
        );
        assert!(
            connection
                .prepare("SELECT provider_version FROM track_online_status")
                .is_err()
        );
    }

    #[test]
    fn upgrade_from_v16_attempts_again_every_flac_analysis_that_left_nothing_behind() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..16]).expect("schema version 16");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, bpm_hundredths, musical_key) VALUES
                     (1, CAST('a.flac' AS BLOB), NULL, NULL),
                     (2, CAST('b.flac' AS BLOB), 12800, 'Am'),
                     (3, CAST('c.FLAC' AS BLOB), NULL, 'Am'),
                     (4, CAST('d.flac' AS BLOB), NULL, NULL),
                     (5, CAST('e.mp3' AS BLOB), NULL, NULL);
                 INSERT INTO track_analysis
                     (track_id, bpm_attempted_at_unix, bpm_analyzer_version,
                      key_attempted_at_unix, key_analyzer_version,
                      audio_attempted_at_unix, audio_analyzer_version) VALUES
                     (1, 1700000000, 16, 1700000000, 17, 1700000000, 15),
                     (2, 1700000000, 16, 1700000000, 17, 1700000000, 15),
                     (3, 1700000000, 16, 1700000000, 17, NULL, NULL),
                     (4, NULL, NULL, NULL, NULL, NULL, NULL),
                     (5, 1700000000, 16, 1700000000, 17, 1700000000, 15);
                 INSERT INTO track_acoustics VALUES (2, -9.0, -7.0, 5.0, 3.0, 0.3, 0.4, 0.3, 0.2, 0.5);",
            )
            .expect("seed analysed tracks");

        apply_pending(&connection).expect("upgrade");

        type Attempt = (Option<i64>, Option<i64>);
        let attempts = |track: i64| -> [Attempt; 3] {
            connection
                .query_row(
                    "SELECT bpm_attempted_at_unix, bpm_analyzer_version,                          key_attempted_at_unix, key_analyzer_version,                          audio_attempted_at_unix, audio_analyzer_version                      FROM track_analysis WHERE track_id = ?1",
                    [track],
                    |row| {
                        Ok([
                            (row.get(0)?, row.get(1)?),
                            (row.get(2)?, row.get(3)?),
                            (row.get(4)?, row.get(5)?),
                        ])
                    },
                )
                .expect("attempts")
        };
        let (bpm, key, audio) = (
            (Some(1_700_000_000), Some(16)),
            (Some(1_700_000_000), Some(17)),
            (Some(1_700_000_000), Some(15)),
        );
        let none = (None, None);
        // Every attempt came back empty: all three are made again.
        assert_eq!(attempts(1), [none, none, none]);
        // Every attempt measured something: all three stand.
        assert_eq!(attempts(2), [bpm, key, audio]);
        // Only the tempo came back empty; the audio pass was never made.
        assert_eq!(attempts(3), [none, key, none]);
        assert_eq!(attempts(4), [none, none, none]);
        // Not a FLAC file: its empty attempts stand.
        assert_eq!(attempts(5), [bpm, key, audio]);
        let kept: Vec<(i64, Option<i64>, Option<String>)> = connection
            .prepare("SELECT id, bpm_hundredths, musical_key FROM tracks ORDER BY id")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("tracks");
        assert_eq!(
            kept,
            [
                (1, None, None),
                (2, Some(12_800), Some("Am".to_string())),
                (3, None, Some("Am".to_string())),
                (4, None, None),
                (5, None, None),
            ]
        );
    }

    #[test]
    fn upgrade_from_v17_attempts_again_every_analysis_of_a_high_rate_mp4_file() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..17]).expect("schema version 17");
        connection
            .execute_batch(
                "INSERT INTO tracks
                     (id, relative_path, sample_rate_hz, bpm_hundredths, musical_key) VALUES
                     (1, CAST('a.m4a' AS BLOB), 96000, 6400, 'Am'),
                     (2, CAST('b.M4A' AS BLOB), 88200, NULL, NULL),
                     (3, CAST('c.m4a' AS BLOB), 48000, 12800, 'Am'),
                     (4, CAST('d.flac' AS BLOB), 96000, 12800, 'Am'),
                     (5, CAST('e.m4a' AS BLOB), NULL, 12800, 'Am');
                 INSERT INTO track_analysis
                     (track_id, bpm_attempted_at_unix, bpm_analyzer_version,
                      key_attempted_at_unix, key_analyzer_version,
                      audio_attempted_at_unix, audio_analyzer_version)
                 SELECT id, 1700000000, 17, 1700000000, 17, 1700000000, 15 FROM tracks;
                 INSERT INTO track_acoustics
                 SELECT id, -9.0, -7.0, 5.0, 3.0, 0.3, 0.4, 0.3, 0.2, 0.5 FROM tracks;
                 INSERT INTO track_beat_grid SELECT id, 12800, 0, 1 FROM tracks;",
            )
            .expect("seed analysed tracks");

        apply_pending(&connection).expect("upgrade");

        let attempted: Vec<(i64, bool, bool, bool)> = connection
            .prepare(
                "SELECT track_id,
                        bpm_attempted_at_unix IS NOT NULL AND bpm_analyzer_version IS NOT NULL,
                        key_attempted_at_unix IS NOT NULL AND key_analyzer_version IS NOT NULL,
                        audio_attempted_at_unix IS NOT NULL AND audio_analyzer_version IS NOT NULL
                 FROM track_analysis ORDER BY track_id",
            )
            .expect("prepare")
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("attempts");
        assert_eq!(
            attempted,
            [
                // Above what a sample entry holds: every attempt is made again.
                (1, false, false, false),
                (2, false, false, false),
                // A rate the sample entry holds, another container, and a
                // file whose rate was never read: their attempts stand.
                (3, true, true, true),
                (4, true, true, true),
                (5, true, true, true),
            ]
        );
        // What was measured stays until the new attempt replaces it.
        let kept: (Option<i64>, Option<String>) = connection
            .query_row(
                "SELECT bpm_hundredths, musical_key FROM tracks WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("track");
        assert_eq!(kept, (Some(6_400), Some("Am".to_string())));
    }

    #[test]
    fn upgrade_from_v26_keeps_every_catalogue_record_row_under_the_new_names() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..26]).expect("schema version 26");
        connection
            .execute_batch(
                "INSERT INTO sync_devices
                     (id, label, kind, layout, sub_path, files_per_folder_cap, volume_id)
                 VALUES ('d', 'Drive', 0, 2, '', 0, NULL);
                 INSERT INTO sync_pioneer_databases VALUES
                     ('d', 4096, 'aa'), ('d', 8192, 'bb');
                 INSERT INTO sync_pioneer_artwork VALUES
                     ('d', 'PIONEER/Artwork/00001/a1.jpg');",
            )
            .expect("seed a Pioneer export's record");

        apply_pending(&connection).expect("upgrade");

        let databases: Vec<(String, i64, String)> = connection
            .prepare("SELECT * FROM sync_catalogue_databases ORDER BY size_bytes")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("databases");
        assert_eq!(
            databases,
            [
                ("d".to_owned(), 4096, "aa".to_owned()),
                ("d".to_owned(), 8192, "bb".to_owned()),
            ]
        );
        let artwork: Vec<(String, String)> = connection
            .prepare("SELECT * FROM sync_catalogue_artwork")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("artwork");
        assert_eq!(
            artwork,
            [("d".to_owned(), "PIONEER/Artwork/00001/a1.jpg".to_owned())]
        );
        // The rows still go with their device.
        connection
            .execute("DELETE FROM sync_devices WHERE id = 'd'", [])
            .expect("forget the device");
        let left: i64 = connection
            .query_row(
                "SELECT (SELECT count(*) FROM sync_catalogue_databases)
                      + (SELECT count(*) FROM sync_catalogue_artwork)",
                [],
                |row| row.get(0),
            )
            .expect("count");
        assert_eq!(left, 0);
    }

    #[test]
    fn upgrade_from_v32_checks_existing_tracks_without_changing_their_rating() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..32]).expect("version 32");
        connection
            .execute_batch(
                "INSERT INTO tracks (id,relative_path,rating) VALUES (1,CAST('a.flac' AS BLOB),4)",
            )
            .expect("seed");
        apply_pending(&connection).expect("upgrade");
        let row: (bool, i64) = connection
            .query_row("SELECT checked,rating FROM tracks WHERE id=1", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .expect("existing track");
        assert_eq!(row, (true, 4));
    }

    #[test]
    fn upgrade_from_v31_reads_again_every_flac_file_read_as_lasting_nothing() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..31]).expect("schema version 31");
        connection
            .execute_batch(
                "INSERT INTO tracks
                     (id, relative_path, title, duration_seconds, file_modified_at_unix) VALUES
                     (1, CAST('a.flac' AS BLOB), 'A', 0, 1700000000),
                     (2, CAST('b.FLAC' AS BLOB), 'B', NULL, 1700000000),
                     (3, CAST('c.flac' AS BLOB), 'C', 366, 1700000000),
                     (4, CAST('d.mp3' AS BLOB), 'D', 0, 1700000000);",
            )
            .expect("seed tracks");

        apply_pending(&connection).expect("upgrade");

        let fingerprinted: Vec<(i64, String, bool)> = connection
            .prepare("SELECT id, title, file_modified_at_unix IS NOT NULL FROM tracks ORDER BY id")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("tracks");
        assert_eq!(
            fingerprinted,
            [
                // A FLAC file without a length: read again at the next scan.
                (1, "A".to_owned(), false),
                (2, "B".to_owned(), false),
                // A FLAC file with one, and another format: left alone.
                (3, "C".to_owned(), true),
                (4, "D".to_owned(), true),
            ]
        );
        assert_eq!(schema_text(&connection), fresh_schema_text());
    }

    #[test]
    fn upgrade_from_v30_keeps_every_track_and_gives_none_playback_options() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..30]).expect("schema version 30");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, title, play_count)
                 VALUES (1, CAST('a.flac' AS BLOB), 'A', 7);",
            )
            .expect("seed a track");

        apply_pending(&connection).expect("upgrade");

        let track: (String, i64) = connection
            .query_row(
                "SELECT title, play_count FROM tracks WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("track");
        assert_eq!(track, ("A".to_owned(), 7));
        let options = |connection: &Connection| -> i64 {
            connection
                .query_row("SELECT count(*) FROM track_playback_options", [], |row| {
                    row.get(0)
                })
                .expect("options")
        };
        assert_eq!(options(&connection), 0);
        connection
            .execute_batch(
                "INSERT INTO track_playback_options (track_id, start_ms, stop_ms)
                 VALUES (1, 1000, 2000);",
            )
            .expect("a stop after its start");
        connection
            .execute_batch("UPDATE track_playback_options SET stop_ms = 1000 WHERE track_id = 1;")
            .expect_err("a stop at its start is refused");
        connection
            .execute_batch("DELETE FROM tracks WHERE id = 1;")
            .expect("remove the track");
        assert_eq!(
            options(&connection),
            0,
            "the options leave with their track"
        );
        assert_eq!(schema_text(&connection), fresh_schema_text());
    }

    #[test]
    fn upgrade_from_v29_keeps_every_count_and_starts_an_empty_history_that_tracks_leave() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..29]).expect("schema version 29");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, title, play_count, skip_count)
                 VALUES (1, CAST('a.flac' AS BLOB), 'A', 7, 2);",
            )
            .expect("seed a played track");

        apply_pending(&connection).expect("upgrade");

        let counts: (i64, i64) = connection
            .query_row(
                "SELECT play_count, skip_count FROM tracks WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .expect("counts");
        assert_eq!(counts, (7, 2));
        let entries: i64 = connection
            .query_row("SELECT count(*) FROM listening_history", [], |row| {
                row.get(0)
            })
            .expect("entries");
        assert_eq!(entries, 0, "past plays are not made up");
        connection
            .execute_batch(
                "INSERT INTO listening_history (track_id, kind, at_unix, title)
                 VALUES (1, 0, 1800000000, 'A');
                 DELETE FROM tracks WHERE id = 1;",
            )
            .expect("log a play, then remove its track");
        let entry: (Option<i64>, String) = connection
            .query_row("SELECT track_id, title FROM listening_history", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .expect("the entry stays");
        assert_eq!(entry, (None, "A".to_owned()));
        assert_eq!(schema_text(&connection), fresh_schema_text());
    }

    #[test]
    fn upgrade_from_v28_keeps_every_list_and_gives_none_a_picture() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..28]).expect("schema version 28");
        connection
            .execute_batch(
                "INSERT INTO playlist_folders (id, name, position) VALUES (1, 'Moods', 0);
                 INSERT INTO playlists (id, name, parent_folder_id, position)
                 VALUES (2, 'Calm', 1, 0);",
            )
            .expect("seed a folder and a playlist");

        apply_pending(&connection).expect("upgrade");

        let lists: i64 = connection
            .query_row(
                "SELECT (SELECT count(*) FROM playlist_folders)
                      + (SELECT count(*) FROM playlists)",
                [],
                |row| row.get(0),
            )
            .expect("lists");
        assert_eq!(lists, 2);
        let pictures: i64 = connection
            .query_row("SELECT count(*) FROM playlist_item_pictures", [], |row| {
                row.get(0)
            })
            .expect("pictures");
        assert_eq!(pictures, 0);
        assert_eq!(schema_text(&connection), fresh_schema_text());
    }

    #[test]
    fn upgrade_from_v27_keeps_each_device_on_its_ticked_selection() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..27]).expect("schema version 27");
        connection
            .execute_batch(
                "INSERT INTO sync_devices
                     (id, label, kind, layout, sub_path, files_per_folder_cap, volume_id)
                 VALUES ('d', 'Drive', 2, 3, 'Music', 0, 'vol');
                 INSERT INTO sync_device_artists VALUES ('d', 'Daft Punk', 0);",
            )
            .expect("seed a device");

        apply_pending(&connection).expect("upgrade");

        let device: (String, i64, i64, String, Option<String>, bool) = connection
            .query_row(
                "SELECT label, kind, layout, sub_path, volume_id, sync_entire_library
                 FROM sync_devices WHERE id = 'd'",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                    ))
                },
            )
            .expect("device");
        assert_eq!(
            device,
            (
                "Drive".to_owned(),
                2,
                3,
                "Music".to_owned(),
                Some("vol".to_owned()),
                false
            )
        );
        let artists: i64 = connection
            .query_row("SELECT count(*) FROM sync_device_artists", [], |row| {
                row.get(0)
            })
            .expect("artists");
        assert_eq!(artists, 1);
        assert_eq!(schema_text(&connection), fresh_schema_text());
    }

    #[test]
    fn upgrade_from_v25_attempts_again_every_empty_analysis_of_a_container_that_records_its_length()
    {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..25]).expect("schema version 25");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, bpm_hundredths, musical_key) VALUES
                     (1, CAST('a.wav' AS BLOB), NULL, NULL),
                     (2, CAST('b.AIFF' AS BLOB), 12800, 'Am'),
                     (3, CAST('c.m4a' AS BLOB), NULL, 'Am'),
                     (4, CAST('d.ogg' AS BLOB), NULL, NULL),
                     (5, CAST('e.mp3' AS BLOB), NULL, NULL),
                     (6, CAST('f.opus' AS BLOB), NULL, NULL),
                     (7, CAST('g.wav.flac' AS BLOB), NULL, NULL),
                     (8, CAST('h.wav' AS BLOB), 12800, 'Am');
                 INSERT INTO track_analysis
                     (track_id, bpm_attempted_at_unix, bpm_analyzer_version,
                      key_attempted_at_unix, key_analyzer_version,
                      audio_attempted_at_unix, audio_analyzer_version)
                 SELECT id, 1700000000, 16, 1700000000, 17, 1700000000, 15 FROM tracks;
                 INSERT INTO track_acoustics VALUES
                     (2, -9.0, -7.0, 5.0, 3.0, 0.3, 0.4, 0.3, 0.2, 0.5),
                     (8, -9.0, -7.0, 5.0, 3.0, 0.3, 0.4, 0.3, 0.2, 0.5);
                 INSERT INTO track_beat_grid VALUES (2, 12800, 0, 1);",
            )
            .expect("seed analysed tracks");

        apply_pending_from_registry(&connection, &MIGRATIONS[..26]).expect("upgrade to 26");

        let attempted: Vec<(i64, bool, bool, bool)> = connection
            .prepare(
                "SELECT track_id,
                        bpm_attempted_at_unix IS NOT NULL AND bpm_analyzer_version IS NOT NULL,
                        key_attempted_at_unix IS NOT NULL AND key_analyzer_version IS NOT NULL,
                        audio_attempted_at_unix IS NOT NULL AND audio_analyzer_version IS NOT NULL
                 FROM track_analysis ORDER BY track_id",
            )
            .expect("prepare")
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("attempts");
        assert_eq!(
            attempted,
            [
                // Every attempt came back empty: all three are made again.
                (1, false, false, false),
                // Every attempt measured something: all three stand.
                (2, true, true, true),
                // Only the key was measured.
                (3, false, true, false),
                (4, false, false, false),
                // Not a container the decoder cut short: empty attempts stand.
                (5, true, true, true),
                (6, true, true, true),
                (7, true, true, true),
                // A BPM from the file's tags, but no beat grid: the tempo
                // attempt left nothing behind.
                (8, false, true, true),
            ]
        );
        let bpm: Option<i64> = connection
            .query_row(
                "SELECT bpm_hundredths FROM tracks WHERE id = 8",
                [],
                |row| row.get(0),
            )
            .expect("track");
        assert_eq!(bpm, Some(12_800), "the BPM the track holds stays");
        let leftover: i64 = connection
            .query_row(
                "SELECT count(*) FROM temp.sqlite_master WHERE name = 'retried_container_tracks'",
                [],
                |row| row.get(0),
            )
            .expect("temp schema");
        assert_eq!(leftover, 0, "the migration leaves no table behind");
    }

    #[test]
    fn upgrade_from_v33_attempts_again_every_empty_analysis_of_an_ogg_track() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..33]).expect("schema version 33");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, bpm_hundredths, musical_key) VALUES
                     (1, CAST('a.opus' AS BLOB), NULL, NULL),
                     (2, CAST('b.OPUS' AS BLOB), 12800, 'Am'),
                     (3, CAST('c.ogg' AS BLOB), NULL, 'Am'),
                     (4, CAST('d.oga' AS BLOB), NULL, NULL),
                     (5, CAST('e.mp3' AS BLOB), NULL, NULL),
                     (6, CAST('f.opus.flac' AS BLOB), NULL, NULL),
                     (7, CAST('g.opus' AS BLOB), 12800, NULL);
                 INSERT INTO track_analysis
                     (track_id, bpm_attempted_at_unix, bpm_analyzer_version,
                      key_attempted_at_unix, key_analyzer_version,
                      audio_attempted_at_unix, audio_analyzer_version)
                 SELECT id, 1700000000, 17, 1700000000, 17, 1700000000, 16 FROM tracks;
                 INSERT INTO track_acoustics VALUES
                     (2, -9.0, -7.0, 5.0, 3.0, 0.3, 0.4, 0.3, 0.2, 0.5);
                 INSERT INTO track_beat_grid VALUES (2, 12800, 0, 1);",
            )
            .expect("seed analysed tracks");

        apply_pending(&connection).expect("upgrade");

        let attempted: Vec<(i64, bool, bool, bool)> = connection
            .prepare(
                "SELECT track_id,
                        bpm_attempted_at_unix IS NOT NULL AND bpm_analyzer_version IS NOT NULL,
                        key_attempted_at_unix IS NOT NULL AND key_analyzer_version IS NOT NULL,
                        audio_attempted_at_unix IS NOT NULL AND audio_analyzer_version IS NOT NULL
                 FROM track_analysis ORDER BY track_id",
            )
            .expect("prepare")
            .query_map([], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
            })
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("attempts");
        assert_eq!(
            attempted,
            [
                // Every attempt came back empty: all three are made again.
                (1, false, false, false),
                // Every attempt measured something: all three stand.
                (2, true, true, true),
                // Only the key was measured.
                (3, false, true, false),
                (4, false, false, false),
                // Not an Ogg track: empty attempts stand.
                (5, true, true, true),
                (6, true, true, true),
                // A BPM from the file's tags, but no beat grid: the tempo
                // attempt left nothing behind.
                (7, false, false, false),
            ]
        );
        let bpm: Option<i64> = connection
            .query_row(
                "SELECT bpm_hundredths FROM tracks WHERE id = 7",
                [],
                |row| row.get(0),
            )
            .expect("track");
        assert_eq!(bpm, Some(12_800), "the BPM the track holds stays");
        let leftover: i64 = connection
            .query_row(
                "SELECT count(*) FROM temp.sqlite_master WHERE name = 'retried_ogg_tracks'",
                [],
                |row| row.get(0),
            )
            .expect("temp schema");
        assert_eq!(leftover, 0, "the migration leaves no table behind");
    }

    /// Migration 15 as `main` briefly defined it before it became
    /// `key_origin` (37e2331), verbatim.
    const WITHDRAWN_MIGRATION_15_SQL: &str = r#"
ALTER TABLE tracks ADD COLUMN key_set_by_user INTEGER NOT NULL DEFAULT 0
    CHECK (key_set_by_user IN (0, 1));
UPDATE track_analysis SET key_attempted_at_unix = NULL
WHERE track_id IN (SELECT id FROM tracks WHERE musical_key IS NOT NULL);
"#;

    /// Every schema object's SQL text, by name.
    fn schema_text(connection: &Connection) -> Vec<(String, Option<String>)> {
        connection
            .prepare("SELECT name, sql FROM sqlite_schema ORDER BY name")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("schema")
    }

    fn fresh_schema_text() -> Vec<(String, Option<String>)> {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending(&connection).expect("fresh schema");
        schema_text(&connection)
    }

    fn keys_and_origins(connection: &Connection) -> Vec<(Option<String>, i64)> {
        connection
            .prepare("SELECT musical_key, key_origin FROM tracks ORDER BY id")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("rows")
    }

    #[test]
    fn upgrade_from_the_withdrawn_migration_15_draft_restores_the_key_origin_schema() {
        let mut draft_registry = MIGRATIONS[..19].to_vec();
        draft_registry[14] = Migration {
            version: 15,
            description: "remember which keys the user typed",
            step: MigrationStep::Sql(WITHDRAWN_MIGRATION_15_SQL),
        };
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &draft_registry)
            .expect("schema version 19 through the withdrawn draft");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, musical_key, key_set_by_user, play_count) \
                     VALUES (1, x'61', 'Am', 1, 42), (2, x'62', 'C', 0, 0), (3, x'63', NULL, 0, 0);
                 INSERT INTO playlists (id, name) VALUES (1, 'Mix');
                 INSERT INTO playlist_entries (playlist_id, track_id, position) VALUES (1, 1, 0);",
            )
            .expect("seed draft tracks");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        // The typed key stays the user's; every other key is imported, as
        // the current migration 15 leaves it.
        assert_eq!(
            keys_and_origins(&connection),
            [
                (Some("Am".to_owned()), 1),
                (Some("C".to_owned()), 0),
                (None, 0)
            ]
        );
        // The rest of each row and the rows that reference it survive.
        assert_eq!(
            connection
                .query_row("SELECT play_count FROM tracks WHERE id = 1", [], |row| {
                    row.get::<_, i64>(0)
                })
                .expect("play count"),
            42
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT track_id FROM playlist_entries WHERE playlist_id = 1",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .expect("playlist entry"),
            1
        );
        assert_eq!(schema_text(&connection), fresh_schema_text());
        assert_eq!(
            connection.execute("UPDATE tracks SET key_origin = 2 WHERE id = 2", []),
            Ok(1),
            "a measured key can be stored"
        );
        assert!(
            connection
                .execute("UPDATE tracks SET key_origin = 3 WHERE id = 1", [])
                .is_err()
        );
    }

    #[test]
    fn upgrade_from_v24_records_no_library_root_and_keeps_track_availability() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..24]).expect("schema version 24");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, is_missing) \
                 VALUES (1, x'61', 0), (2, x'62', 1);",
            )
            .expect("seed version 24 tracks");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(tables(&connection), EXPECTED_TABLES);
        let recorded: i64 = connection
            .query_row("SELECT count(*) FROM checked_library_root", [], |row| {
                row.get(0)
            })
            .expect("count recorded roots");
        assert_eq!(recorded, 0);
        let missing: Vec<(i64, bool)> = connection
            .prepare("SELECT id, is_missing FROM tracks ORDER BY id")
            .expect("prepare")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query")
            .collect::<Result<_, _>>()
            .expect("tracks");
        assert_eq!(missing, [(1, false), (2, true)]);
        // One root at most.
        assert!(
            connection
                .execute_batch(
                    "INSERT INTO checked_library_root (id, library_root) VALUES (2, x'2f');"
                )
                .is_err()
        );
    }

    #[test]
    fn upgrade_from_v23_keeps_each_pending_mirror_as_the_fields_it_meant() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..23]).expect("schema version 23");
        let digest = "a".repeat(64);
        connection
            .execute_batch(&format!(
                "INSERT INTO tracks (id, relative_path) VALUES
                     (1, x'61'), (2, x'62'), (3, x'63'), (4, x'64');
                 INSERT INTO tag_mirror_outbox
                     (track_id, mirror_metadata, mirror_rating, artwork_action,
                      artwork_digest, artwork_size_bytes, generation,
                      attempt_count, next_attempt_at_unix, last_error)
                 VALUES
                     (1, 1, 0, 0, NULL, NULL, 3, 2, 50, 'busy'),
                     (2, 0, 1, 0, NULL, NULL, 1, 0, 0, NULL),
                     (3, 1, 1, 1, NULL, NULL, 7, 0, 0, NULL),
                     (4, 0, 0, 2, '{digest}', 10, 1, 0, 0, NULL);"
            ))
            .expect("seed version 23 mirrors");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        let mut statement = connection
            .prepare(
                "SELECT track_id, fields, artwork_action, artwork_digest, artwork_size_bytes, \
                        generation, attempt_count, next_attempt_at_unix, last_error \
                 FROM tag_mirror_outbox ORDER BY track_id",
            )
            .expect("prepare");
        type Row = (
            i64,
            i64,
            i64,
            Option<String>,
            Option<i64>,
            i64,
            i64,
            i64,
            Option<String>,
        );
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                ))
            })
            .expect("query")
            .collect::<Result<Vec<Row>, _>>()
            .expect("rows");
        let metadata = crate::tag_mirror::fields_from_stored(rows[0].1);
        let rating = crate::tag_mirror::fields_from_stored(rows[1].1);
        let both = crate::tag_mirror::fields_from_stored(rows[2].1);
        assert_eq!(metadata, Some(sustain_domain::TrackFields::TAG_METADATA));
        assert_eq!(rating, Some(sustain_domain::TrackFields::RATING));
        assert_eq!(both, Some(crate::TAG_MIRROR_FIELDS));
        assert_eq!(
            rows,
            [
                (
                    1,
                    rows[0].1,
                    0,
                    None,
                    None,
                    3,
                    2,
                    50,
                    Some("busy".to_owned())
                ),
                (2, rows[1].1, 0, None, None, 1, 0, 0, None),
                (3, rows[2].1, 1, None, None, 7, 0, 0, None),
                (4, 0, 2, Some(digest), Some(10), 1, 0, 0, None),
            ]
        );
        assert_eq!(schema_text(&connection), fresh_schema_text());
        connection
            .execute(
                "INSERT INTO tracks (id, relative_path) VALUES (5, x'65')",
                [],
            )
            .expect("a track with no mirror");
        let insert = |fields: i64| {
            connection.execute(
                "INSERT INTO tag_mirror_outbox (track_id, fields, generation) VALUES (5, ?1, 1)",
                [fields],
            )
        };
        assert!(insert(0).is_err(), "a mirror writes something");
        assert!(
            insert(1 << 23).is_err(),
            "no field is stored past the rating"
        );
        assert_eq!(insert(1 << 22), Ok(1));
    }

    #[test]
    fn upgrade_from_v21_reads_each_date_rule_as_the_day_it_named() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..21]).expect("schema version 21");
        connection
            .execute_batch(
                "INSERT INTO smart_playlists (id, name, match_kind) VALUES (1, 'Dated', 'All');
                 INSERT INTO smart_playlist_rules
                     (smart_playlist_id, position, kind, field, date_unix, days_value)
                 VALUES
                     -- The editor's UTC midnight for 2024-01-01.
                     (1, 0, 'DateBefore', 'DateAdded', 1704067200, NULL),
                     -- A command's noon on 2024-01-01.
                     (1, 1, 'DateAfter', 'LastPlayed', 1704110400, NULL),
                     -- Before 1970.
                     (1, 2, 'DateBefore', 'DateAdded', -86400, NULL),
                     -- Beyond the calendar on either side.
                     (1, 3, 'DateBefore', 'DateAdded', 300000000000, NULL),
                     (1, 4, 'DateAfter', 'DateAdded', -70000000000, NULL),
                     -- Not a calendar rule.
                     (1, 5, 'DateInLast', 'LastPlayed', NULL, 7),
                     -- A day before 1970, which version 21 stored as NULL.
                     (1, 6, 'DateAfter', 'LastPlayed', NULL, NULL);",
            )
            .expect("seed version 21 rules");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        let date = |text: &str| CalendarDate::parse_iso(text).expect("a valid date");
        assert_eq!(
            crate::load_smart_playlist_rules(&connection, SmartPlaylistId::new(1).expect("an id"))
                .expect("load"),
            vec![
                SmartPlaylistRule::DateBefore {
                    field: SmartPlaylistDateField::DateAdded,
                    date: date("2024-01-01"),
                },
                SmartPlaylistRule::DateAfter {
                    field: SmartPlaylistDateField::LastPlayed,
                    date: date("2024-01-01"),
                },
                SmartPlaylistRule::DateBefore {
                    field: SmartPlaylistDateField::DateAdded,
                    date: date("1969-12-31"),
                },
                SmartPlaylistRule::DateBefore {
                    field: SmartPlaylistDateField::DateAdded,
                    date: date("9999-12-31"),
                },
                SmartPlaylistRule::DateAfter {
                    field: SmartPlaylistDateField::DateAdded,
                    date: date("0001-01-01"),
                },
                SmartPlaylistRule::DateInLast {
                    field: SmartPlaylistDateField::LastPlayed,
                    days: std::num::NonZeroU32::new(7).expect("positive days"),
                },
                SmartPlaylistRule::DateAfter {
                    field: SmartPlaylistDateField::LastPlayed,
                    date: date("0001-01-01"),
                },
            ]
        );
        assert_eq!(schema_text(&connection), fresh_schema_text());
    }

    #[test]
    fn upgrade_from_v20_files_an_article_before_any_whitespace_as_import_does() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..20]).expect("schema version 20");
        connection
            .execute(
                "INSERT INTO tracks (id, relative_path, title, artist, artist_sort, album, album_sort) \
                 VALUES (1, x'61', ?1, ?2, NULL, 'The Album', 'Album (The)'), \
                        (2, x'62', 'Plain', ?3, 'Beatles, The', NULL, NULL)",
                rusqlite::params![
                    "A\u{2003}Song",
                    "The\u{a0}Beatles",
                    "The\u{a0}Beatles"
                ],
            )
            .expect("seed version 20 tracks");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        let sort_keys = |id: i64| -> [Option<String>; 3] {
            connection
                .query_row(
                    "SELECT title_sort, artist_sort, album_sort FROM tracks WHERE id = ?1",
                    [id],
                    |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]),
                )
                .expect("sort keys")
        };
        let mut fresh = TrackMetadata {
            title: Some("A\u{2003}Song".to_owned()),
            artist: Some("The\u{a0}Beatles".to_owned()),
            ..TrackMetadata::default()
        };
        fresh.fill_missing_generated_sort_fields();
        assert_eq!(
            sort_keys(1),
            [
                fresh.title_sort.clone(),
                fresh.artist_sort.clone(),
                Some("Album (The)".to_owned())
            ],
            "the upgrade files the track where a fresh import does"
        );
        assert_eq!(fresh.artist_sort.as_deref(), Some("Beatles (The)"));
        assert_eq!(
            sort_keys(2),
            [None, Some("Beatles, The".to_owned()), None],
            "a sort key already present stays"
        );
        assert_eq!(schema_text(&connection), fresh_schema_text());
    }

    #[test]
    fn upgrade_from_v19_leaves_every_key_origin_alone() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..19]).expect("schema version 19");
        connection
            .execute_batch(
                "INSERT INTO tracks (id, relative_path, musical_key, key_origin) \
                     VALUES (1, x'61', 'Am', 1), (2, x'62', 'C', 2), (3, x'63', 'G', 0);",
            )
            .expect("seed version 19 tracks");
        let changes_before = connection.total_changes();

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            connection.total_changes(),
            changes_before,
            "the repair writes nothing to a library that does not need it"
        );

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(
            keys_and_origins(&connection),
            [
                (Some("Am".to_owned()), 1),
                (Some("C".to_owned()), 2),
                (Some("G".to_owned()), 0)
            ]
        );
        assert_eq!(schema_text(&connection), fresh_schema_text());
    }

    #[test]
    fn upgrade_from_v18_adds_an_empty_playlist_file_record_and_preserves_the_manifest() {
        let connection = Connection::open_in_memory().expect("connection");
        apply_pending_from_registry(&connection, &MIGRATIONS[..18]).expect("schema version 18");
        connection
            .execute_batch(
                "INSERT INTO sync_devices \
                 (id, label, kind, layout, sub_path, files_per_folder_cap, volume_id) \
                 VALUES ('dev', 'USB', 0, 0, '', 0, NULL); \
                 INSERT INTO sync_manifest (device_id, track_id, on_device_path, fingerprint) \
                 VALUES ('dev', 7, 'Music/A/B/1.mp3', 'fp');",
            )
            .expect("seed version 18 device");

        apply_pending(&connection).expect("upgrade");

        assert_eq!(
            user_version(&connection).expect("version"),
            CURRENT_SCHEMA_VERSION
        );
        assert_eq!(tables(&connection), EXPECTED_TABLES);
        let count = |table: &str| -> i64 {
            connection
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .expect("count")
        };
        assert_eq!(count("sync_manifest"), 1);
        assert_eq!(count("sync_playlist_files"), 0);
        // A device's record goes with the device.
        connection
            .execute_batch(
                "PRAGMA foreign_keys = ON; \
                 INSERT INTO sync_playlist_files (device_id, on_device_path) \
                 VALUES ('dev', 'Mix.m3u8'); \
                 DELETE FROM sync_devices WHERE id = 'dev';",
            )
            .expect("record, then forget the device");
        assert_eq!(count("sync_playlist_files"), 0);
    }

    #[test]
    fn failed_rust_migration_rolls_back_its_writes_and_version() {
        fn write_then_fail(connection: &Connection) -> rusqlite::Result<()> {
            connection.execute("INSERT INTO sentinel (id) VALUES (1)", [])?;
            Err(rusqlite::Error::InvalidQuery)
        }
        let connection = Connection::open_in_memory().expect("connection");
        let migrations = [
            Migration {
                version: 1,
                description: "sentinel",
                step: MigrationStep::Sql("CREATE TABLE sentinel (id INTEGER PRIMARY KEY);"),
            },
            Migration {
                version: 2,
                description: "broken rewrite",
                step: MigrationStep::Rust(write_then_fail),
            },
        ];

        // An existing library: a new one is created in one transaction.
        apply_pending_from_registry(&connection, &migrations[..1]).expect("schema version 1");
        assert!(matches!(
            apply_pending_from_registry(&connection, &migrations),
            Err(StoreError::MigrationFailed { version: 2, .. })
        ));
        assert_eq!(user_version(&connection).expect("version"), 1);
        let rows: i64 = connection
            .query_row("SELECT COUNT(*) FROM sentinel", [], |row| row.get(0))
            .expect("count");
        assert_eq!(rows, 0);
    }

    #[test]
    fn database_from_a_newer_build_is_rejected() {
        let connection = Connection::open_in_memory().expect("connection");
        connection
            .pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION + 1)
            .expect("set version");

        assert_eq!(
            apply_pending(&connection),
            Err(StoreError::DatabaseAhead {
                current: CURRENT_SCHEMA_VERSION + 1,
                supported: CURRENT_SCHEMA_VERSION,
            })
        );
    }

    #[test]
    fn unversioned_database_with_application_tables_is_rejected() {
        let connection = Connection::open_in_memory().expect("connection");
        connection
            .execute_batch("CREATE TABLE old_development_schema (id INTEGER PRIMARY KEY);")
            .expect("create table");

        assert_eq!(
            apply_pending(&connection),
            Err(StoreError::UnversionedDatabaseNotEmpty)
        );
        assert_eq!(user_version(&connection).expect("version"), 0);
    }

    #[test]
    fn failed_migration_rolls_back_schema_and_version() {
        let connection = Connection::open_in_memory().expect("connection");
        let migrations = [
            Migration {
                version: 1,
                description: "sentinel",
                step: MigrationStep::Sql("CREATE TABLE sentinel (id INTEGER PRIMARY KEY);"),
            },
            Migration {
                version: 2,
                description: "broken",
                step: MigrationStep::Sql(
                    "CREATE TABLE should_roll_back (id INTEGER PRIMARY KEY); broken sql;",
                ),
            },
        ];

        // An existing library: a new one is created in one transaction.
        apply_pending_from_registry(&connection, &migrations[..1]).expect("schema version 1");
        assert!(matches!(
            apply_pending_from_registry(&connection, &migrations),
            Err(StoreError::MigrationFailed { version: 2, .. })
        ));
        assert_eq!(user_version(&connection).expect("version"), 1);
        assert_eq!(tables(&connection), ["sentinel"]);
    }

    #[test]
    fn only_pending_migrations_are_applied() {
        let connection = Connection::open_in_memory().expect("connection");
        connection
            .execute_batch("CREATE TABLE existing (id INTEGER PRIMARY KEY);")
            .expect("create existing");
        connection
            .pragma_update(None, "user_version", 1)
            .expect("set version");
        let migrations = [
            Migration {
                version: 1,
                description: "must not run",
                step: MigrationStep::Sql("CREATE TABLE must_not_exist (id INTEGER PRIMARY KEY);"),
            },
            Migration {
                version: 2,
                description: "pending",
                step: MigrationStep::Sql("CREATE TABLE pending (id INTEGER PRIMARY KEY);"),
            },
        ];

        apply_pending_from_registry(&connection, &migrations).expect("migrate");

        assert_eq!(user_version(&connection).expect("version"), 2);
        assert_eq!(tables(&connection), ["existing", "pending"]);
    }

    fn tables(connection: &Connection) -> Vec<String> {
        let mut statement = connection
            .prepare(
                "SELECT name FROM sqlite_schema \
                 WHERE type = 'table' AND name NOT LIKE 'sqlite_%' \
                 ORDER BY name",
            )
            .expect("prepare");
        statement
            .query_map([], |row| row.get(0))
            .expect("query")
            .collect::<Result<Vec<_>, _>>()
            .expect("tables")
    }

    /// Fingerprint of every shipped migration, in version order. A library
    /// already at version N ran migration N as it was then; editing it now
    /// changes nothing for that library, yet the upgrade tests above build
    /// their old databases from this registry and would not notice (#369).
    /// A Rust step's body cannot be hashed, so only its kind and
    /// description are pinned.
    ///
    /// A failure here means a shipped migration was edited: revert it and
    /// append a new migration instead. A new migration appends its own
    /// fingerprint, which the failure message prints.
    const SHIPPED_MIGRATION_FINGERPRINTS: &[u64] = &[
        0xd6c4bca5aabd39c5,
        0x28fe40d4318127e9,
        0x47cbeb63dc48519a,
        0x35563206c534e5c1,
        0x29c938b0a1e14eeb,
        0xb2083c557d6d8519,
        0x9484fd9912b28227,
        0x8d2cd3f764c03ac3,
        0xc3378689ba044cde,
        0xc744386b281c4ad9,
        0xf391c5413e43bb8b,
        0xec098c0575b31c88,
        0xef424fe83c2fa411,
        0xf81532533c51bcc3,
        0xf44fd12200e0f9f0,
        0x5d37d31f9f570a2f,
        0x54d8c38debc1e4de,
        0xbcc5bbd12c21210e,
        0xaf1b347dba3917d0,
        0xe2f655beaf46deab,
        0xa9dd386bf50ed31f,
        0xbe9316c60a0bb317,
        0xc5b35b4f896808a8,
        0xbe70024d8ca730f3,
        0x58747e3863d8be1c,
        0x370d1352548850b5,
        0xb12528bf671282f3,
        0xe86e07c8cd47db43,
        0x48c60bb2ccee6402,
        0xd32fb0d60f843e19,
        0xbe414ae93a1b9808,
        0x17a3cbaf105318f7,
        0xf71d266fd4ea3687,
        0x319610e658feb185,
    ];

    fn migration_fingerprint(migration: &Migration) -> u64 {
        use sha2::{Digest, Sha256};

        let mut hasher = Sha256::new();
        hasher.update(migration.version.to_le_bytes());
        hasher.update(migration.description.as_bytes());
        match migration.step {
            MigrationStep::Sql(sql) => {
                hasher.update(b"sql");
                hasher.update(sql.as_bytes());
            }
            MigrationStep::Rust(_) => hasher.update(b"rust"),
        }
        let digest = hasher.finalize();
        u64::from_le_bytes(digest[..8].try_into().expect("eight bytes"))
    }

    #[test]
    fn shipped_migrations_are_never_edited() {
        let actual: Vec<u64> = MIGRATIONS.iter().map(migration_fingerprint).collect();
        let listing = actual
            .iter()
            .map(|fingerprint| format!("0x{fingerprint:016x},"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            &actual[..SHIPPED_MIGRATION_FINGERPRINTS.len().min(actual.len())],
            SHIPPED_MIGRATION_FINGERPRINTS,
            "a shipped migration was edited; revert it and append a new migration instead",
        );
        assert_eq!(
            actual.len(),
            SHIPPED_MIGRATION_FINGERPRINTS.len(),
            "pin every migration's fingerprint; the registry's are:\n{listing}",
        );
    }
}
