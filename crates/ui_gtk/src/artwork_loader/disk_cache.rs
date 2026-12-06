// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    collections::HashMap,
    fs,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use rusqlite::{Connection, OptionalExtension, params};
use sustain_app_runtime::MetadataService;
use sustain_artwork::{ArtworkDimensions, MAX_ENCODED_ARTWORK_BYTES, validate_dimensions};

use crate::artwork_color::{ArtworkPalette, ArtworkPaletteComponents};

use super::decode::{
    ArtworkLoad, ArtworkVariant, DecodedArtwork, decode_artwork_record,
    palette_components_from_cache_row, texture_from_png,
};

// 4: a decode failure is no longer stored as a cover's absence; the
// version drops the rows earlier versions may have stored for one.
// 5: the cover accent is picked by hue family; the version re-extracts
// the palettes earlier versions stored.
const CACHE_SCHEMA_VERSION: i64 = 5;
const CACHE_SOURCE_KIND_EMBEDDED_TRACK: &str = "embedded-track";
const CACHE_MAX_BYTES: i64 = 5_i64 * 1024 * 1024 * 1024;

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub(crate) enum ArtworkSource {
    EmbeddedTrack {
        /// Stable key for this embedded artwork source. Prefer the library
        /// relative track path so future disk-cache rows survive library-root
        /// moves; use the absolute path only when the model hands us one.
        cache_path: PathBuf,
        /// Absolute path to read on this machine.
        file_path: PathBuf,
    },
}

impl ArtworkSource {
    pub(crate) fn embedded_track(cache_path: PathBuf, file_path: PathBuf) -> Self {
        Self::EmbeddedTrack {
            cache_path,
            file_path,
        }
    }

    /// The cover embedded in library track `track_id`'s file. `None` when
    /// the track is gone or its file has no place on this machine.
    pub(crate) fn of_library_track(
        runtime: &sustain_app_runtime::ApplicationRuntime,
        track_id: sustain_app_runtime::TrackId,
    ) -> Option<Self> {
        let track = runtime.library_track(track_id)?;
        let file_path = runtime.absolute_track_path(track)?;
        Some(Self::embedded_track(
            track.location.path().to_path_buf(),
            file_path,
        ))
    }

    pub(super) fn cache_key(&self) -> (&'static str, Vec<u8>) {
        match self {
            ArtworkSource::EmbeddedTrack { cache_path, .. } => (
                CACHE_SOURCE_KIND_EMBEDDED_TRACK,
                cache_path.as_os_str().as_bytes().to_vec(),
            ),
        }
    }

    pub(super) fn file_fingerprint(&self) -> Option<ArtworkFileFingerprint> {
        let file_path = match self {
            ArtworkSource::EmbeddedTrack { file_path, .. } => file_path,
        };
        let metadata = fs::metadata(file_path).ok()?;
        let file_size = i64::try_from(metadata.len()).ok()?;
        let mtime_ns = metadata
            .mtime()
            .saturating_mul(1_000_000_000)
            .saturating_add(metadata.mtime_nsec());
        Some(ArtworkFileFingerprint {
            file_size,
            mtime_ns,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct ArtworkFileFingerprint {
    pub(super) file_size: i64,
    pub(super) mtime_ns: i64,
}

pub(super) struct ArtworkRepository {
    metadata_service: Arc<dyn MetadataService>,
    cache_dir: PathBuf,
    /// Opened on first use, which is a worker's load in practice: opening
    /// creates the database and its schema, and can wait on another
    /// connection's lock, none of which startup or the GTK thread should
    /// pay for. `None` once opening failed: the resident cache alone.
    disk_cache: OnceLock<Option<ArtworkDiskCache>>,
    source_generations: Mutex<HashMap<ArtworkSource, u64>>,
}

impl ArtworkRepository {
    pub(super) fn new(metadata_service: Arc<dyn MetadataService>, cache_dir: PathBuf) -> Self {
        Self {
            metadata_service,
            cache_dir,
            disk_cache: OnceLock::new(),
            source_generations: Mutex::new(HashMap::new()),
        }
    }

    fn disk_cache(&self) -> Option<&ArtworkDiskCache> {
        self.disk_cache
            .get_or_init(|| ArtworkDiskCache::open(&self.cache_dir))
            .as_ref()
    }

    pub(super) fn source_generation(&self, source: &ArtworkSource) -> u64 {
        self.source_generations
            .lock()
            .ok()
            .and_then(|generations| generations.get(source).copied())
            .unwrap_or_default()
    }

    /// Advance `source`'s generation, then drop its disk row. A worker
    /// stores a decode only while its generation is still current, checked
    /// under the disk cache's own lock (see [`ArtworkDiskCache::store`]): a
    /// store that checked before the advance lands before the delete, and
    /// one that checks after it stores nothing. The generation lock itself
    /// is never held across disk work, so the main thread reading a
    /// generation never waits on a worker's write.
    pub(super) fn invalidate(&self, source: &ArtworkSource) {
        {
            let Ok(mut generations) = self.source_generations.lock() else {
                return;
            };
            let generation = generations.entry(source.clone()).or_default();
            *generation = generation.saturating_add(1);
        }
        if let Some(disk_cache) = self.disk_cache() {
            disk_cache.delete(source);
        }
    }

    pub(super) fn load(
        &self,
        source: &ArtworkSource,
        generation: u64,
        variant: ArtworkVariant,
    ) -> ArtworkLoad {
        let fingerprint = source.file_fingerprint();
        if let (Some(cache), Some(fingerprint)) = (self.disk_cache(), fingerprint)
            && let Some(decoded) = cache.load(source, fingerprint, variant)
        {
            return ArtworkLoad::Settled(decoded);
        }

        match source {
            ArtworkSource::EmbeddedTrack { file_path, .. } => {
                // Only a successful read may be cached, absence included: a
                // failed one (permissions, a file mid-replacement) would
                // otherwise pin "no artwork" to an unchanged fingerprint.
                let Ok(bytes) = self.metadata_service.read_artwork(file_path) else {
                    return ArtworkLoad::Failed;
                };
                // Nor may a failed decode, which is not absence either.
                let Some(decoded) = decode_artwork_record(bytes, variant) else {
                    return ArtworkLoad::Failed;
                };
                if let (Some(cache), Some(fingerprint)) = (self.disk_cache(), fingerprint) {
                    cache.store(source, fingerprint, &decoded.cache_entry, || {
                        self.source_generation(source) == generation
                    });
                }
                ArtworkLoad::Settled(decoded.artwork)
            }
        }
    }
}

#[derive(Default)]
pub(super) struct CachedArtwork {
    pub(super) dimensions: Option<ArtworkDimensions>,
    pub(super) encoded_bytes_len: Option<usize>,
    pub(super) tile_png: Option<Vec<u8>>,
    pub(super) detail_png: Option<Vec<u8>>,
    pub(super) palette: Option<ArtworkPaletteComponents>,
}

pub(super) struct CachedArtworkRow {
    original_width: Option<i64>,
    original_height: Option<i64>,
    pub(super) encoded_bytes_len: Option<i64>,
    requested_png: Option<Vec<u8>>,
    other_variant_present: bool,
    pub(super) palette: Option<ArtworkPaletteComponents>,
}

impl CachedArtworkRow {
    /// Reconstruct the in-memory artwork for one requested size.
    ///
    /// Only the requested variant's PNG is decoded into a `gdk::Texture`;
    /// the other size's payload stays on disk untouched. This is what keeps
    /// a tile load from materialising the much larger detail texture, so the
    /// disk path preserves the same memory discipline as a fresh decode.
    pub(super) fn decode(self, variant: ArtworkVariant) -> Option<DecodedArtwork> {
        let dimensions = match (self.original_width, self.original_height) {
            (Some(width), Some(height)) => Some(
                validate_dimensions(u64::try_from(width).ok()?, u64::try_from(height).ok()?)
                    .ok()?,
            ),
            (None, None) => None,
            _ => return None,
        };
        let encoded_bytes_len = self
            .encoded_bytes_len
            .map(usize::try_from)
            .transpose()
            .ok()?;
        if self.requested_png.is_none()
            && !self.other_variant_present
            && self.palette.is_none()
            && dimensions.is_none()
        {
            return Some(DecodedArtwork::default());
        }
        let requested_png = self.requested_png?;

        let (tile_texture, detail_texture) = match variant {
            ArtworkVariant::Tile => (Some(texture_from_png(&requested_png)?), None),
            ArtworkVariant::Detail => (None, Some(texture_from_png(&requested_png)?)),
        };
        Some(DecodedArtwork {
            tile_texture,
            detail_texture,
            palette: self.palette.map(ArtworkPalette::from_components),
            dimensions,
            encoded_bytes_len,
        })
    }
}

pub(super) struct ArtworkDiskCache {
    connection: Mutex<Connection>,
    max_bytes: i64,
}

impl ArtworkDiskCache {
    pub(super) fn open(cache_dir: &Path) -> Option<Self> {
        Self::open_with_max_bytes(cache_dir, CACHE_MAX_BYTES)
    }

    fn open_with_max_bytes(cache_dir: &Path, max_bytes: i64) -> Option<Self> {
        fs::create_dir_all(cache_dir).ok()?;
        let connection = Connection::open(cache_dir.join("artwork-cache.sqlite")).ok()?;
        Self::initialize(&connection).ok()?;
        Some(Self {
            connection: Mutex::new(connection),
            max_bytes,
        })
    }

    fn initialize(connection: &Connection) -> rusqlite::Result<()> {
        connection.execute_batch(
            r#"
                PRAGMA journal_mode = WAL;
                PRAGMA synchronous = NORMAL;
                "#,
        )?;

        let user_version: i64 =
            connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if user_version != CACHE_SCHEMA_VERSION {
            // This is a derived cache, not durable user data. Recreate on
            // schema changes instead of carrying cache migrations.
            connection.execute_batch("DROP TABLE IF EXISTS artwork_cache;")?;
        }

        connection.execute_batch(
            r#"
                CREATE TABLE IF NOT EXISTS artwork_cache (
                    source_kind      TEXT    NOT NULL,
                    source_key       BLOB    NOT NULL,
                    file_size        INTEGER NOT NULL,
                    mtime_ns         INTEGER NOT NULL,
                    format_version   INTEGER NOT NULL,
                    original_width   INTEGER,
                    original_height  INTEGER,
                    encoded_bytes    INTEGER,
                    tile_png         BLOB,
                    detail_png       BLOB,
                    background_red   INTEGER,
                    background_green INTEGER,
                    background_blue  INTEGER,
                    foreground_red   INTEGER,
                    foreground_green INTEGER,
                    foreground_blue  INTEGER,
                    secondary_red    INTEGER,
                    secondary_green  INTEGER,
                    secondary_blue   INTEGER,
                    accent_red       INTEGER,
                    accent_green     INTEGER,
                    accent_blue      INTEGER,
                    updated_at_unix  INTEGER NOT NULL,
                    PRIMARY KEY (source_kind, source_key)
                ) WITHOUT ROWID;
                "#,
        )?;
        if user_version != CACHE_SCHEMA_VERSION {
            connection.pragma_update(None, "user_version", CACHE_SCHEMA_VERSION)?;
        }
        Ok(())
    }

    pub(super) fn load(
        &self,
        source: &ArtworkSource,
        fingerprint: ArtworkFileFingerprint,
        variant: ArtworkVariant,
    ) -> Option<DecodedArtwork> {
        let (source_kind, source_key) = source.cache_key();
        let query = match variant {
            ArtworkVariant::Tile => {
                r#"
                    SELECT original_width,
                           original_height,
                           encoded_bytes,
                           tile_png,
                           detail_png IS NOT NULL,
                           background_red,
                           background_green,
                           background_blue,
                           foreground_red,
                           foreground_green,
                           foreground_blue,
                           secondary_red,
                           secondary_green,
                           secondary_blue,
                           accent_red,
                           accent_green,
                           accent_blue
                      FROM artwork_cache
                     WHERE source_kind = ?1
                       AND source_key = ?2
                       AND file_size = ?3
                       AND mtime_ns = ?4
                       AND format_version = ?5
                       AND (tile_png IS NULL OR length(tile_png) <= ?6)
                    "#
            }
            ArtworkVariant::Detail => {
                r#"
                    SELECT original_width,
                           original_height,
                           encoded_bytes,
                           detail_png,
                           tile_png IS NOT NULL,
                           background_red,
                           background_green,
                           background_blue,
                           foreground_red,
                           foreground_green,
                           foreground_blue,
                           secondary_red,
                           secondary_green,
                           secondary_blue,
                           accent_red,
                           accent_green,
                           accent_blue
                      FROM artwork_cache
                     WHERE source_kind = ?1
                       AND source_key = ?2
                       AND file_size = ?3
                       AND mtime_ns = ?4
                       AND format_version = ?5
                       AND (detail_png IS NULL OR length(detail_png) <= ?6)
                    "#
            }
        };
        let cached = {
            let connection = self.connection.lock().ok()?;
            let cached = connection
                .query_row(
                    query,
                    params![
                        source_kind,
                        source_key.as_slice(),
                        fingerprint.file_size,
                        fingerprint.mtime_ns,
                        CACHE_SCHEMA_VERSION,
                        MAX_ENCODED_ARTWORK_BYTES as i64,
                    ],
                    |row| {
                        Ok(CachedArtworkRow {
                            original_width: row.get(0)?,
                            original_height: row.get(1)?,
                            encoded_bytes_len: row.get(2)?,
                            requested_png: row.get(3)?,
                            other_variant_present: row.get(4)?,
                            palette: palette_components_from_cache_row(row)?,
                        })
                    },
                )
                .optional()
                .ok()
                .flatten()?;
            let _ = connection.execute(
                r#"
                UPDATE artwork_cache
                   SET updated_at_unix = unixepoch()
                 WHERE source_kind = ?1
                   AND source_key = ?2
                   AND file_size = ?3
                   AND mtime_ns = ?4
                   AND format_version = ?5
                "#,
                params![
                    source_kind,
                    source_key.as_slice(),
                    fingerprint.file_size,
                    fingerprint.mtime_ns,
                    CACHE_SCHEMA_VERSION,
                ],
            );
            cached
        };
        cached.decode(variant)
    }

    fn delete(&self, source: &ArtworkSource) {
        let (source_kind, source_key) = source.cache_key();
        let Ok(connection) = self.connection.lock() else {
            return;
        };
        let _ = connection.execute(
            r#"
            DELETE FROM artwork_cache
             WHERE source_kind = ?1
               AND source_key = ?2
            "#,
            params![source_kind, source_key],
        );
    }

    /// Store `cached` for `source` if `still_current` holds, asked while
    /// the cache is locked: nothing else reaches the cache between that
    /// answer and the write.
    fn store(
        &self,
        source: &ArtworkSource,
        fingerprint: ArtworkFileFingerprint,
        cached: &CachedArtwork,
        still_current: impl FnOnce() -> bool,
    ) {
        let (source_kind, source_key) = source.cache_key();
        let connection = match self.connection.lock() {
            Ok(connection) => connection,
            Err(_) => return,
        };
        if !still_current() {
            return;
        }
        let palette = cached.palette;
        let background = palette.map(|palette| palette.background);
        let foreground = palette.map(|palette| palette.foreground);
        let secondary = palette.map(|palette| palette.secondary);
        let accent = palette.map(|palette| palette.accent);
        if connection
            .execute(
                r#"
            INSERT INTO artwork_cache (
                source_kind,
                source_key,
                file_size,
                mtime_ns,
                format_version,
                original_width,
                original_height,
                encoded_bytes,
                tile_png,
                detail_png,
                background_red,
                background_green,
                background_blue,
                foreground_red,
                foreground_green,
                foreground_blue,
                secondary_red,
                secondary_green,
                secondary_blue,
                accent_red,
                accent_green,
                accent_blue,
                updated_at_unix
            )
            VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                ?17, ?18, ?19, ?20, ?21, ?22,
                unixepoch()
            )
            ON CONFLICT(source_kind, source_key) DO UPDATE SET
                file_size = excluded.file_size,
                mtime_ns = excluded.mtime_ns,
                format_version = excluded.format_version,
                original_width =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.original_width, artwork_cache.original_width)
                        ELSE excluded.original_width
                    END,
                original_height =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.original_height, artwork_cache.original_height)
                        ELSE excluded.original_height
                    END,
                encoded_bytes =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.encoded_bytes, artwork_cache.encoded_bytes)
                        ELSE excluded.encoded_bytes
                    END,
                tile_png =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.tile_png, artwork_cache.tile_png)
                        ELSE excluded.tile_png
                    END,
                detail_png =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.detail_png, artwork_cache.detail_png)
                        ELSE excluded.detail_png
                    END,
                background_red =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.background_red, artwork_cache.background_red)
                        ELSE excluded.background_red
                    END,
                background_green =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.background_green, artwork_cache.background_green)
                        ELSE excluded.background_green
                    END,
                background_blue =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.background_blue, artwork_cache.background_blue)
                        ELSE excluded.background_blue
                    END,
                foreground_red =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.foreground_red, artwork_cache.foreground_red)
                        ELSE excluded.foreground_red
                    END,
                foreground_green =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.foreground_green, artwork_cache.foreground_green)
                        ELSE excluded.foreground_green
                    END,
                foreground_blue =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.foreground_blue, artwork_cache.foreground_blue)
                        ELSE excluded.foreground_blue
                    END,
                secondary_red =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.secondary_red, artwork_cache.secondary_red)
                        ELSE excluded.secondary_red
                    END,
                secondary_green =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.secondary_green, artwork_cache.secondary_green)
                        ELSE excluded.secondary_green
                    END,
                secondary_blue =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.secondary_blue, artwork_cache.secondary_blue)
                        ELSE excluded.secondary_blue
                    END,
                accent_red =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.accent_red, artwork_cache.accent_red)
                        ELSE excluded.accent_red
                    END,
                accent_green =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.accent_green, artwork_cache.accent_green)
                        ELSE excluded.accent_green
                    END,
                accent_blue =
                    CASE
                        WHEN artwork_cache.file_size = excluded.file_size
                         AND artwork_cache.mtime_ns = excluded.mtime_ns
                         AND artwork_cache.format_version = excluded.format_version
                        THEN COALESCE(excluded.accent_blue, artwork_cache.accent_blue)
                        ELSE excluded.accent_blue
                    END,
                updated_at_unix = excluded.updated_at_unix
            "#,
                params![
                    source_kind,
                    source_key,
                    fingerprint.file_size,
                    fingerprint.mtime_ns,
                    CACHE_SCHEMA_VERSION,
                    cached
                        .dimensions
                        .map(|dimensions| i64::from(dimensions.width)),
                    cached
                        .dimensions
                        .map(|dimensions| i64::from(dimensions.height)),
                    cached
                        .encoded_bytes_len
                        .and_then(|bytes| i64::try_from(bytes).ok()),
                    cached.tile_png.as_deref(),
                    cached.detail_png.as_deref(),
                    background.map(|color| i64::from(color.red)),
                    background.map(|color| i64::from(color.green)),
                    background.map(|color| i64::from(color.blue)),
                    foreground.map(|color| i64::from(color.red)),
                    foreground.map(|color| i64::from(color.green)),
                    foreground.map(|color| i64::from(color.blue)),
                    secondary.map(|color| i64::from(color.red)),
                    secondary.map(|color| i64::from(color.green)),
                    secondary.map(|color| i64::from(color.blue)),
                    accent.map(|color| i64::from(color.red)),
                    accent.map(|color| i64::from(color.green)),
                    accent.map(|color| i64::from(color.blue)),
                ],
            )
            .is_ok()
        {
            let _ = self.evict_over_budget(&connection);
        }
    }

    fn evict_over_budget(&self, connection: &Connection) -> rusqlite::Result<()> {
        if self.max_bytes <= 0 {
            connection.execute("DELETE FROM artwork_cache", [])?;
            return Ok(());
        }

        let mut total_bytes = cache_payload_bytes(connection)?;
        if total_bytes <= self.max_bytes {
            return Ok(());
        }

        for key in oldest_detail_payloads(connection)? {
            if total_bytes <= self.max_bytes {
                break;
            }
            connection.execute(
                r#"
                UPDATE artwork_cache
                   SET detail_png = NULL
                 WHERE source_kind = ?1
                   AND source_key = ?2
                "#,
                params![key.source_kind.as_str(), key.source_key.as_slice()],
            )?;
            total_bytes = total_bytes.saturating_sub(key.payload_bytes);
        }

        if total_bytes <= self.max_bytes {
            return Ok(());
        }

        for key in oldest_rows(connection)? {
            if total_bytes <= self.max_bytes {
                break;
            }
            connection.execute(
                r#"
                DELETE FROM artwork_cache
                 WHERE source_kind = ?1
                   AND source_key = ?2
                "#,
                params![key.source_kind.as_str(), key.source_key.as_slice()],
            )?;
            total_bytes = total_bytes.saturating_sub(key.payload_bytes);
        }
        Ok(())
    }
}

struct CachePayloadKey {
    source_kind: String,
    source_key: Vec<u8>,
    payload_bytes: i64,
}

fn cache_payload_bytes(connection: &Connection) -> rusqlite::Result<i64> {
    connection.query_row(
        r#"
        SELECT COALESCE(SUM(
                   COALESCE(length(tile_png), 0)
                 + COALESCE(length(detail_png), 0)
               ), 0)
          FROM artwork_cache
        "#,
        [],
        |row| row.get(0),
    )
}

fn oldest_detail_payloads(connection: &Connection) -> rusqlite::Result<Vec<CachePayloadKey>> {
    let mut statement = connection.prepare(
        r#"
        SELECT source_kind,
               source_key,
               length(detail_png)
          FROM artwork_cache
         WHERE detail_png IS NOT NULL
         ORDER BY updated_at_unix ASC, source_kind ASC, source_key ASC
        "#,
    )?;
    let rows = statement.query_map([], |row| {
        Ok(CachePayloadKey {
            source_kind: row.get(0)?,
            source_key: row.get(1)?,
            payload_bytes: row.get(2)?,
        })
    })?;
    rows.collect()
}

fn oldest_rows(connection: &Connection) -> rusqlite::Result<Vec<CachePayloadKey>> {
    let mut statement = connection.prepare(
        r#"
        SELECT source_kind,
               source_key,
               COALESCE(length(tile_png), 0) + COALESCE(length(detail_png), 0)
          FROM artwork_cache
         ORDER BY updated_at_unix ASC, source_kind ASC, source_key ASC
        "#,
    )?;
    let rows = statement.query_map([], |row| {
        Ok(CachePayloadKey {
            source_kind: row.get(0)?,
            source_key: row.get(1)?,
            payload_bytes: row.get(2)?,
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use rusqlite::params;
    use sustain_artwork::{ArtworkDimensions, MAX_ENCODED_ARTWORK_BYTES};

    use crate::artwork_color::{ArtworkPaletteComponents, RgbColorComponents};

    use super::{
        ArtworkDiskCache, ArtworkFileFingerprint, ArtworkRepository, ArtworkSource, ArtworkVariant,
        CachedArtwork,
    };

    static NEXT_TEST_DIR: AtomicUsize = AtomicUsize::new(0);

    const VALID_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5,
        0x1c, 0x0c, 0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0x64,
        0xf8, 0x0f, 0x00, 0x01, 0x05, 0x01, 0x01, 0x27, 0x18, 0xe3, 0x66, 0x00, 0x00, 0x00, 0x00,
        0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];

    /// Every artwork read fails, as for a file the user cannot read yet.
    struct UnreadableArtwork;

    impl sustain_app_runtime::MetadataService for UnreadableArtwork {
        fn read_initial_tags(
            &self,
            _path: &std::path::Path,
        ) -> sustain_app_runtime::MetadataResult<sustain_app_runtime::InitialTags> {
            Err(sustain_app_runtime::MetadataError::ReadFailed)
        }

        fn write_metadata(
            &self,
            _path: &std::path::Path,
            _change: sustain_app_runtime::MetadataChange,
        ) -> sustain_app_runtime::MetadataResult<()> {
            Err(sustain_app_runtime::MetadataError::WriteFailed)
        }

        fn write_rating(
            &self,
            _path: &std::path::Path,
            _rating: sustain_app_runtime::Rating,
        ) -> sustain_app_runtime::MetadataResult<()> {
            Err(sustain_app_runtime::MetadataError::WriteFailed)
        }

        fn read_artwork(
            &self,
            _path: &std::path::Path,
        ) -> sustain_app_runtime::MetadataResult<Option<Vec<u8>>> {
            Err(sustain_app_runtime::MetadataError::ReadFailed)
        }

        fn write_artwork(
            &self,
            _path: &std::path::Path,
            _artwork: Option<Vec<u8>>,
        ) -> sustain_app_runtime::MetadataResult<()> {
            Err(sustain_app_runtime::MetadataError::WriteFailed)
        }
    }

    #[test]
    fn the_disk_cache_is_opened_by_its_first_use_not_by_the_repository() {
        let index = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = TestCacheDir(std::env::temp_dir().join(format!(
            "sustain-ui-artwork-cache-test-{}-{index}",
            std::process::id()
        )));
        let _ = fs::remove_dir_all(&dir.0);
        let repository =
            ArtworkRepository::new(std::sync::Arc::new(UnreadableArtwork), dir.0.clone());
        assert!(!dir.0.exists(), "building the repository touches no file");

        let source = ArtworkSource::embedded_track(PathBuf::from("song.flac"), dir.0.join("x"));
        repository.invalidate(&source);

        assert!(dir.0.join("artwork-cache.sqlite").exists());
    }

    #[test]
    fn a_failed_artwork_read_is_not_cached_as_absent_artwork() {
        let (dir, _cache) = test_cache();
        let audio_path = dir.0.join("song.flac");
        fs::write(&audio_path, b"audio").expect("write audio file");
        let source = ArtworkSource::embedded_track(PathBuf::from("song.flac"), audio_path);
        let fingerprint = source.file_fingerprint().expect("audio file fingerprint");
        let repository =
            ArtworkRepository::new(std::sync::Arc::new(UnreadableArtwork), dir.0.clone());

        let decoded = repository.load(&source, 0, ArtworkVariant::Tile);

        assert!(matches!(decoded, super::ArtworkLoad::Failed));
        let disk_cache = repository.disk_cache().expect("disk cache opens");
        assert!(
            disk_cache
                .load(&source, fingerprint, ArtworkVariant::Tile)
                .is_none(),
            "a failed read must stay retryable"
        );
    }

    #[test]
    fn a_decode_superseded_before_its_store_is_not_cached() {
        let (_dir, cache) = test_cache();
        let source = test_source();
        let fingerprint = test_fingerprint();

        cache.store(
            &source,
            fingerprint,
            &CachedArtwork {
                tile_png: Some(VALID_PNG.to_vec()),
                ..cached_metadata()
            },
            || false,
        );

        assert!(
            cache
                .load(&source, fingerprint, ArtworkVariant::Tile)
                .is_none()
        );
    }

    #[test]
    fn cache_merges_tile_and_detail_variants_for_same_fingerprint() {
        let (_dir, cache) = test_cache();
        let source = test_source();
        let fingerprint = test_fingerprint();

        cache.store(
            &source,
            fingerprint,
            &CachedArtwork {
                tile_png: Some(VALID_PNG.to_vec()),
                ..cached_metadata()
            },
            || true,
        );
        assert!(
            cache
                .load(&source, fingerprint, ArtworkVariant::Detail)
                .is_none(),
            "a tile-only cache row must not satisfy a detail request"
        );

        cache.store(
            &source,
            fingerprint,
            &CachedArtwork {
                detail_png: Some(VALID_PNG.to_vec()),
                ..cached_metadata()
            },
            || true,
        );

        let tile = cache
            .load(&source, fingerprint, ArtworkVariant::Tile)
            .expect("tile cache hit survives detail merge");
        assert!(tile.tile_texture.is_some());
        assert!(tile.detail_texture.is_none());

        let detail = cache
            .load(&source, fingerprint, ArtworkVariant::Detail)
            .expect("detail cache hit after merge");
        assert!(detail.tile_texture.is_none());
        assert!(detail.detail_texture.is_some());
    }

    #[test]
    fn tile_load_ignores_invalid_detail_blob() {
        let (_dir, cache) = test_cache();
        let source = test_source();
        let fingerprint = test_fingerprint();

        cache.store(
            &source,
            fingerprint,
            &CachedArtwork {
                tile_png: Some(VALID_PNG.to_vec()),
                detail_png: Some(vec![0; MAX_ENCODED_ARTWORK_BYTES + 1]),
                ..cached_metadata()
            },
            || true,
        );

        assert!(
            cache
                .load(&source, fingerprint, ArtworkVariant::Tile)
                .is_some(),
            "tile loads should not read or validate the unused detail PNG"
        );
        assert!(
            cache
                .load(&source, fingerprint, ArtworkVariant::Detail)
                .is_none(),
            "detail loads still validate the requested detail PNG"
        );
    }

    #[test]
    fn cache_hit_refreshes_row_recency() {
        let (_dir, cache) = test_cache();
        let source = test_source();
        let fingerprint = test_fingerprint();
        cache.store(
            &source,
            fingerprint,
            &CachedArtwork {
                tile_png: Some(VALID_PNG.to_vec()),
                ..cached_metadata()
            },
            || true,
        );
        set_updated_at(&cache, &source, 1);

        assert!(
            cache
                .load(&source, fingerprint, ArtworkVariant::Tile)
                .is_some(),
            "valid tile row should load from cache"
        );

        assert!(
            updated_at(&cache, &source) > 1,
            "cache hits should refresh recency for eviction ordering"
        );
    }

    #[test]
    fn cache_eviction_trims_detail_payloads_before_tile_rows() {
        let max_bytes = i64::try_from(VALID_PNG.len() * 3).expect("small payload size");
        let (_dir, cache) = test_cache_with_limit(max_bytes);
        let fingerprint = test_fingerprint();

        for index in 1..=3 {
            cache.store(
                &test_source_at(index),
                fingerprint,
                &CachedArtwork {
                    tile_png: Some(VALID_PNG.to_vec()),
                    detail_png: Some(VALID_PNG.to_vec()),
                    ..cached_metadata()
                },
                || true,
            );
        }

        assert_eq!(row_count(&cache), 3);
        assert_eq!(payload_count(&cache, "tile_png"), 3);
        assert_eq!(payload_count(&cache, "detail_png"), 0);
        assert_eq!(payload_bytes(&cache), max_bytes);
    }

    struct TestCacheDir(PathBuf);

    impl Drop for TestCacheDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn test_cache() -> (TestCacheDir, ArtworkDiskCache) {
        let index = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sustain-ui-artwork-cache-test-{}-{index}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let cache = ArtworkDiskCache::open(&dir).expect("open artwork disk cache");
        (TestCacheDir(dir), cache)
    }

    fn test_cache_with_limit(max_bytes: i64) -> (TestCacheDir, ArtworkDiskCache) {
        let index = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "sustain-ui-artwork-cache-test-{}-{index}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let cache = ArtworkDiskCache::open_with_max_bytes(&dir, max_bytes)
            .expect("open artwork disk cache");
        (TestCacheDir(dir), cache)
    }

    fn test_source() -> ArtworkSource {
        test_source_at(1)
    }

    fn test_source_at(index: u32) -> ArtworkSource {
        ArtworkSource::embedded_track(
            PathBuf::from(format!("Artist/Album/{index:02}.flac")),
            PathBuf::from(format!("/tmp/{index:02}.flac")),
        )
    }

    fn test_fingerprint() -> ArtworkFileFingerprint {
        ArtworkFileFingerprint {
            file_size: 1234,
            mtime_ns: 5678,
        }
    }

    fn cached_metadata() -> CachedArtwork {
        CachedArtwork {
            dimensions: Some(ArtworkDimensions {
                width: 1,
                height: 1,
                pixels: 1,
            }),
            encoded_bytes_len: Some(VALID_PNG.len()),
            palette: Some(ArtworkPaletteComponents {
                background: rgb(1, 2, 3),
                foreground: rgb(250, 251, 252),
                secondary: rgb(80, 90, 100),
                accent: rgb(200, 40, 40),
            }),
            ..CachedArtwork::default()
        }
    }

    const fn rgb(red: u8, green: u8, blue: u8) -> RgbColorComponents {
        RgbColorComponents { red, green, blue }
    }

    fn set_updated_at(cache: &ArtworkDiskCache, source: &ArtworkSource, updated_at: i64) {
        let (source_kind, source_key) = source.cache_key();
        let connection = cache.connection.lock().expect("cache connection");
        connection
            .execute(
                r#"
                UPDATE artwork_cache
                   SET updated_at_unix = ?3
                 WHERE source_kind = ?1
                   AND source_key = ?2
                "#,
                params![source_kind, source_key, updated_at],
            )
            .expect("set updated_at");
    }

    fn updated_at(cache: &ArtworkDiskCache, source: &ArtworkSource) -> i64 {
        let (source_kind, source_key) = source.cache_key();
        let connection = cache.connection.lock().expect("cache connection");
        connection
            .query_row(
                r#"
                SELECT updated_at_unix
                  FROM artwork_cache
                 WHERE source_kind = ?1
                   AND source_key = ?2
                "#,
                params![source_kind, source_key],
                |row| row.get(0),
            )
            .expect("load updated_at")
    }

    fn row_count(cache: &ArtworkDiskCache) -> i64 {
        let connection = cache.connection.lock().expect("cache connection");
        connection
            .query_row("SELECT COUNT(*) FROM artwork_cache", [], |row| row.get(0))
            .expect("count rows")
    }

    fn payload_count(cache: &ArtworkDiskCache, column: &str) -> i64 {
        let connection = cache.connection.lock().expect("cache connection");
        connection
            .query_row(
                &format!("SELECT COUNT(*) FROM artwork_cache WHERE {column} IS NOT NULL"),
                [],
                |row| row.get(0),
            )
            .expect("count payloads")
    }

    fn payload_bytes(cache: &ArtworkDiskCache) -> i64 {
        let connection = cache.connection.lock().expect("cache connection");
        super::cache_payload_bytes(&connection).expect("count payload bytes")
    }
}
