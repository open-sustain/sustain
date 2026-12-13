// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

#![forbid(unsafe_code)]

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
    sync::{Mutex, MutexGuard},
    time::SystemTime,
};

use rusqlite::{
    Connection, OpenFlags, OptionalExtension, params, params_from_iter, types::Value as SqlValue,
};
pub use sustain_domain::{
    AcousticFeatures, AnalyzerVersions, DuplicateConsolidationPlan, ListeningEvent,
    ListeningEventKind, ListeningHistoryScope, MetadataChange, PlayStatistics, Playlist,
    PlaylistFolder, PlaylistFolderId, PlaylistId, PlaylistItem, Rating, SmartPlaylist,
    SmartPlaylistId, SyncDevice, SyncDeviceId, SyncManifestEntry, SyncedLyrics, Track,
    TrackAnalysis, TrackAudioProperties, TrackColumnEntry, TrackColumnLayout,
    TrackColumnLayoutScope, TrackColumnSort, TrackId, TrackLocation, TrackPlaybackOptions,
    TrackRelativePath, WaveformSegments,
};
use sustain_domain::{BeatGrid, CatalogueRecord, DeviceRelativePath, SmartPlaylistRuleSet};
pub use sustain_domain::{SourceFileStat, SourceFingerprint};

mod migrations;
mod schema;
mod sqlite;
mod sqlite_rows;
mod tag_mirror;
mod waveform_cache;

pub use tag_mirror::{
    PendingTagMirror, StoredTagMirrorArtwork, TAG_MIRROR_FIELDS, TagMirrorArtwork,
};
pub use waveform_cache::WaveformCacheStatus;

use schema::{
    DELETE_SMART_SHUFFLE_INDEX_SQL, DELETE_TRACK_ACOUSTICS_SQL, DELETE_TRACK_BEAT_GRID_SQL,
    DELETE_TRACK_SYNCED_LYRICS_SQL, FORGET_TRACK_BPM_ATTEMPT_SQL, FORGET_TRACK_KEY_ATTEMPT_SQL,
    RECONCILE_SCANNED_TRACK_SQL, RECORD_MEASURED_TRACK_KEY_SQL,
    REPLACE_TRACK_BPM_UNLESS_SET_BY_USER_SQL, SAVE_TRACK_SQL, SELECT_ALL_TRACK_ACOUSTICS_SQL,
    SELECT_ALL_TRACKS_SQL, SELECT_SMART_SHUFFLE_INDEX_SQL, SELECT_TRACK_BEAT_GRID_SQL,
    SELECT_TRACK_BY_ID_SQL, SELECT_TRACK_SYNCED_LYRICS_SQL, SELECT_TRACK_WAVEFORM_PREVIEW_SQL,
    SELECT_TRACK_WAVEFORM_SQL, SELECT_TRACKS_NEEDING_ANALYSIS_SQL,
    SELECT_TRACKS_NEEDING_ONLINE_SQL, SELECT_WAVEFORM_VERSIONS_SQL, UPSERT_SMART_SHUFFLE_INDEX_SQL,
    UPSERT_TRACK_ACOUSTICS_SQL, UPSERT_TRACK_ANALYSIS_SQL, UPSERT_TRACK_BEAT_GRID_SQL,
    UPSERT_TRACK_ONLINE_STATUS_SQL, UPSERT_TRACK_SYNCED_LYRICS_SQL, UPSERT_TRACK_WAVEFORM_SQL,
};
use sqlite_rows::{
    blob_to_waveform_segments, build_limit, duration_to_seconds, key_origin_to_db,
    limit_selection_name, load_smart_playlist_rules, match_kind_from_name, match_kind_name,
    optional_i64, optional_playlist_folder_id_from_row, optional_string, playlist_entries,
    playlist_folder_from_row, playlist_id_from_db, relative_path_bytes, rule_to_columns,
    smart_playlist_id_from_db, system_time_to_unix, track_from_row, u32_from_row,
    waveform_segments_to_blob,
};

pub type StoreResult<T> = Result<T, StoreError>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum StoreError {
    Database(String),
    DatabaseAhead {
        current: u32,
        supported: u32,
    },
    UnversionedDatabaseNotEmpty,
    MigrationFailed {
        version: u32,
        description: &'static str,
        detail: String,
    },
    InvalidStoredId(i64),
    InvalidStoredPath(String),
    InvalidStoredEnum(String),
    InvalidStoredArtwork,
    InvalidArtworkPayload,
    StoreUnavailable,
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Database(detail) => write!(f, "database error: {detail}"),
            Self::DatabaseAhead { current, supported } => write!(
                f,
                "the library database is at schema version {current}, newer than this \
                 build's {supported}"
            ),
            Self::UnversionedDatabaseNotEmpty => {
                f.write_str("the library database holds tables but no schema version")
            }
            Self::MigrationFailed {
                version,
                description,
                detail,
            } => write!(f, "migration {version} ({description}) failed: {detail}"),
            Self::InvalidStoredId(id) => write!(f, "invalid stored id {id}"),
            Self::InvalidStoredPath(path) => write!(f, "invalid stored path {path:?}"),
            Self::InvalidStoredEnum(value) => write!(f, "invalid stored value {value:?}"),
            Self::InvalidStoredArtwork => f.write_str("invalid stored artwork"),
            Self::InvalidArtworkPayload => f.write_str("invalid artwork payload"),
            Self::StoreUnavailable => f.write_str("the library store is unavailable"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Database(error.to_string())
    }
}

/// Which DSP passes a write or query applies to.
///
/// On the write path (`record_analysis`, `record_analysis_attempt_failure`)
/// only the requested capabilities get their `*_attempted_at_unix`
/// timestamps stamped; the others preserve whatever value was already
/// stored. On the read path (`tracks_needing_analysis`) a requested
/// capability is due for a track when it is either un-attempted (NULL)
/// or stamped by an older version of its analyzer (see
/// [`AnalyzerVersions`]); the query reports each track's due set as an
/// [`AnalysisDue`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AnalysisCapabilities {
    pub bpm: bool,
    pub key: bool,
    /// The single heavy full-decode pass. One decode produces both the
    /// waveform overview and the perceptual acoustic features (loudness,
    /// onset density, timbre) Smart Shuffle consumes; the waveform and the
    /// acoustics are byproducts of the same work, so they share one
    /// attempt timestamp and one opt-in toggle.
    pub audio: bool,
}

impl AnalysisCapabilities {
    /// No capabilities requested. Useful as a sentinel; passing this
    /// to a write call is a no-op.
    pub const fn none() -> Self {
        Self {
            bpm: false,
            key: false,
            audio: false,
        }
    }

    /// All capabilities requested.
    pub const fn all() -> Self {
        Self {
            bpm: true,
            key: true,
            audio: true,
        }
    }

    pub const fn is_empty(self) -> bool {
        !(self.bpm || self.key || self.audio)
    }

    /// Every capability requested by either set.
    pub const fn union(self, other: Self) -> Self {
        Self {
            bpm: self.bpm || other.bpm,
            key: self.key || other.key,
            audio: self.audio || other.audio,
        }
    }
}

/// A track and the requested analysis capabilities it still needs:
/// never empty, and never more than what the query asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AnalysisDue {
    pub track_id: TrackId,
    pub capabilities: AnalysisCapabilities,
}

/// Which network-bound retrievals a write or query applies to.
///
/// Symmetric counterpart of [`AnalysisCapabilities`] for online work
/// (artwork, tag enrichment, lyrics). Tag-fetch is included in the
/// flag set but is not yet wired through the runtime — the
/// scheduler ignores it today and the field exists so the storage
/// layer's row shape does not have to change when tag-fetch lands.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct OnlineCapabilities {
    pub artwork: bool,
    pub tags: bool,
    pub lyrics: bool,
}

impl OnlineCapabilities {
    pub const fn none() -> Self {
        Self {
            artwork: false,
            tags: false,
            lyrics: false,
        }
    }

    pub const fn all() -> Self {
        Self {
            artwork: true,
            tags: true,
            lyrics: true,
        }
    }

    pub const fn is_empty(self) -> bool {
        !(self.artwork || self.tags || self.lyrics)
    }

    /// Every capability requested by either set.
    pub const fn union(self, other: Self) -> Self {
        Self {
            artwork: self.artwork || other.artwork,
            tags: self.tags || other.tags,
            lyrics: self.lyrics || other.lyrics,
        }
    }

    /// The capabilities of this set that `other` does not name.
    pub const fn without(self, other: Self) -> Self {
        Self {
            artwork: self.artwork && !other.artwork,
            tags: self.tags && !other.tags,
            lyrics: self.lyrics && !other.lyrics,
        }
    }
}

/// Per-attempt facts stamped onto `track_online_status` for each
/// capability the attempt covered. `provider_version` is the watermark the
/// scheduler compares a capability's last attempt against to invalidate it
/// after a provider switch or significant client change; `now_unix` is the
/// wall clock at the moment the attempt completed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OnlineContext {
    pub provider_version: u32,
    pub now_unix: i64,
}

/// Opaque version of a track's stored waveform: equal versions mean the
/// same waveform. See [`LibraryStore::waveform_versions`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WaveformVersion(i64);

impl WaveformVersion {
    pub(crate) fn from_audio_attempt_token(token: i64) -> Self {
        Self(token)
    }
}

/// Both waveform tiers as returned by [`LibraryStore::load_waveform`].
/// Cheap to clone (`Vec<u8>` of segment bytes, decoded once into
/// `WaveformSegment` on read). Renderers typically request this lazily
/// — only for the active track — so the BLOB pages are touched on
/// demand rather than during library load.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredWaveform {
    pub preview: WaveformSegments,
    pub detail: WaveformSegments,
}

/// Per-attempt facts the storage layer stamps onto `track_analysis` for
/// each capability the attempt covered: the version of the analyzer that
/// measured it, the watermark the scheduler compares a capability's last
/// attempt against to invalidate it after a DSP change, and `now_unix`,
/// the wall clock at the moment the attempt completed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AnalysisContext {
    pub versions: AnalyzerVersions,
    pub now_unix: i64,
}

/// Synced lyrics as returned by [`LibraryStore::load_synced_lyrics`].
/// `source` is the short provider identifier under which the lines were
/// originally written (e.g. `"lrclib"`); a future diagnostic UI can
/// surface it without reaching back into logs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredSyncedLyrics {
    pub lyrics: SyncedLyrics,
    pub source: String,
}

/// Persisted Smart Shuffle index — the background rebuild writes one
/// of these into the `smart_shuffle_index` table, and the runtime
/// reads it back at startup. There is no trained model; the blob holds
/// the prepared, library-dependent state (genre IDF and, later,
/// normalization statistics) defined by `sustain_smart_shuffle`.
/// `schema_version` is broken out of the blob so the runtime can
/// discard a stale-shaped blob without paying to deserialise it first.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredSmartShuffleIndex {
    pub index_blob: Vec<u8>,
    pub schema_version: u32,
}

pub trait LibraryStore: Send + Sync {
    /// Insert a brand-new authoritative library row. Fails on any conflict:
    /// existing rows are mutated only through the ownership-specific methods
    /// below, so a stale `Track` snapshot cannot overwrite unrelated columns.
    fn save_track(&self, track: Track) -> StoreResult<()>;
    /// Atomically insert a batch of brand-new authoritative library rows.
    fn save_tracks(&self, tracks: &[Track]) -> StoreResult<()> {
        for track in tracks {
            self.save_track(track.clone())?;
        }
        Ok(())
    }
    /// Insert `track`, a new encoding of the library track `original`, as a
    /// brand-new row that takes `original`'s place in every playlist
    /// listing it and carries its synced lyrics, its playback options and
    /// the record of what was already looked up online for it, so the
    /// same recording is not looked up again — all or nothing.
    fn save_converted_track(&self, track: Track, original: TrackId) -> StoreResult<()>;
    /// Insert newly scanned rows and refresh only scanner-owned observations
    /// on rows that already exist.
    fn reconcile_scanned_tracks(&self, tracks: &[Track]) -> StoreResult<()>;
    /// Update only path and availability, preserving every unrelated field.
    fn update_track_location(&self, track_id: TrackId, location: &TrackLocation)
    -> StoreResult<()>;
    /// Update only availability while the row still points at the path that
    /// was probed. Returns `false` when the row disappeared or was relocated,
    /// so a stale filesystem observation cannot overwrite a newer location.
    fn update_track_availability_if_path_matches(
        &self,
        track_id: TrackId,
        location: &TrackLocation,
    ) -> StoreResult<bool>;
    /// Atomically update path and availability for a set of tracks.
    fn update_track_locations(&self, updates: &[(TrackId, TrackLocation)]) -> StoreResult<()> {
        for (track_id, location) in updates {
            self.update_track_location(*track_id, location)?;
        }
        Ok(())
    }
    /// The library root the tracks' stored availability reflects: the one a
    /// check last resolved every track against. `None` when no check has,
    /// when one has changed availability since without resolving every
    /// track, or when the root changed after it.
    fn checked_library_root(&self) -> StoreResult<Option<std::path::PathBuf>>;
    /// Record that the stored availability reflects no library root, as
    /// the root is about to change: until a check of the new one commits,
    /// even a root an earlier check named is not taken as checked.
    fn forget_checked_library_root(&self) -> StoreResult<()>;
    /// Atomically record what checking tracks against a library root
    /// found. Each update sets a track's availability only while the track
    /// still has the path that was checked, so a move committed meanwhile
    /// is kept; the result tells, update by update, whether it applied.
    /// `checked_root`, given when the check resolved every track, is
    /// recorded as the root the stored availability reflects; without it,
    /// none is.
    fn record_track_availability_check(
        &self,
        updates: &[(TrackId, TrackLocation)],
        checked_root: Option<&Path>,
    ) -> StoreResult<Vec<bool>>;
    /// Atomically attach an existing row to a replacement source file,
    /// invalidate disposable source observations, and retain metadata +
    /// rating courtesy-mirror intents for the replacement file.
    fn relocate_track_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        location: &TrackLocation,
        file_size_bytes: u64,
    ) -> StoreResult<()>;
    /// Rebind a row to deliberately replaced audio bytes. User-owned
    /// metadata and listening history stay authoritative; file-derived stream
    /// observations and disposable analysis products follow the new file.
    fn replace_track_audio(
        &self,
        track_id: TrackId,
        location: &TrackLocation,
        audio_properties: TrackAudioProperties,
        file_size_bytes: u64,
        has_embedded_artwork: bool,
    ) -> StoreResult<()>;
    fn set_tracks_checked(&self, ids: &[TrackId], checked: bool) -> StoreResult<()>;
    /// Update only the user's rating.
    fn update_track_rating(&self, track_id: TrackId, rating: Rating) -> StoreResult<()>;
    /// Atomically update the authoritative rating and retain a courtesy file-tag
    /// mirror intent until the outbox worker confirms publication.
    fn update_track_rating_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        rating: Rating,
    ) -> StoreResult<()>;
    /// Update only listening statistics.
    fn update_track_statistics(
        &self,
        track_id: TrackId,
        statistics: &PlayStatistics,
    ) -> StoreResult<()>;
    /// Take `date_added` as when each of `track_ids` was added to the
    /// library, for all of them or none.
    fn set_date_added(&self, track_ids: &[TrackId], date_added: SystemTime) -> StoreResult<()>;
    /// Count a play or skip of `track_id` with its new `statistics`, and
    /// log `event`, `track_id`'s, in the listening history: both or
    /// neither, so a retried play is logged once.
    fn record_listening(
        &self,
        track_id: TrackId,
        statistics: &PlayStatistics,
        event: &ListeningEvent,
    ) -> StoreResult<()>;
    /// The listening history's entries in `scope`, in the order they were
    /// logged.
    fn listening_history(&self, scope: ListeningHistoryScope) -> StoreResult<Vec<ListeningEvent>>;
    /// When each play in the whole history happened, cleared or not.
    fn play_times(&self) -> StoreResult<Vec<SystemTime>>;
    /// Hide every entry from the shown history; the retrospectives still
    /// count them.
    fn clear_listening_history(&self) -> StoreResult<()>;
    /// Delete the whole listening history.
    fn purge_listening_history(&self) -> StoreResult<()>;
    /// How each track plays, for the tracks whose options are not the
    /// defaults.
    fn track_playback_options(&self) -> StoreResult<HashMap<TrackId, TrackPlaybackOptions>>;
    /// Give each track its playback options, all of them or none.
    fn save_track_playback_options(
        &self,
        options: &[(TrackId, TrackPlaybackOptions)],
    ) -> StoreResult<()>;
    /// Apply only explicitly edited metadata fields. A change that
    /// clears the BPM also forgets the track's BPM analysis attempt, so
    /// a measured tempo can take the user's place, and a change to the
    /// lyrics drops the track's synced lyrics; every
    /// `apply_track_metadata_change*` method shares these rules.
    fn apply_track_metadata_change(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
    ) -> StoreResult<()>;
    /// Atomically apply explicitly edited metadata and retain a courtesy
    /// file-tag mirror intent.
    fn apply_track_metadata_change_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
    ) -> StoreResult<()>;
    /// Atomically apply an explicit metadata edit and its managed-library
    /// relocation, retaining the courtesy tag-mirror intent in the same
    /// transaction. The filesystem move succeeds before this commits.
    fn apply_track_metadata_change_and_location_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
        location: &TrackLocation,
    ) -> StoreResult<()>;
    /// Fill metadata fields only while their stored value is still absent.
    /// Used by slow online enrichment so a concurrent user edit always wins.
    fn fill_missing_track_metadata(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
    ) -> StoreResult<()>;
    /// Fill online-enriched values only while absent and enqueue a mirror
    /// intent in the same transaction when any authoritative value changed.
    fn fill_missing_track_metadata_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
    ) -> StoreResult<bool>;
    /// Commit a user-confirmed duplicate merge as one SQLite-owned unit.
    ///
    /// Filesystem publication is staged and verified by the runtime before
    /// this call. The store adopts the resulting survivor, rewrites affected
    /// playlists, drops obsolete derived state, and removes duplicate rows
    /// atomically.
    fn commit_duplicate_consolidation(&self, plan: &DuplicateConsolidationPlan) -> StoreResult<()>;
    fn delete_track(&self, track_id: TrackId) -> StoreResult<()>;
    /// Atomically delete a batch of library rows.
    fn delete_tracks(&self, track_ids: &[TrackId]) -> StoreResult<()>;
    fn track(&self, track_id: TrackId) -> StoreResult<Option<Track>>;
    /// The track whose file is at `relative_path`, if any.
    fn track_id_at(&self, relative_path: &TrackRelativePath) -> StoreResult<Option<TrackId>>;
    fn tracks(&self) -> StoreResult<Vec<Track>>;
    /// Force previously committed rows through the persistent-store
    /// durability boundary. Managed-library relocation keeps its external
    /// recovery journal until this succeeds.
    fn flush_durable(&self) -> StoreResult<()>;

    /// Retain the user's embedded-artwork decision for the outbox: `Some`
    /// sets the cover to these validated bytes, `None` clears it. The bytes
    /// are durably published and referenced in one step that payload
    /// collection cannot interleave with. Setting a cover also records the
    /// track as carrying embedded artwork, so missing-artwork retrieval
    /// leaves it alone from that moment on.
    fn enqueue_tag_mirror_artwork(
        &self,
        track_id: TrackId,
        artwork: Option<&[u8]>,
    ) -> StoreResult<()>;
    /// Like [`Self::enqueue_tag_mirror_artwork`] setting `bytes`, for
    /// artwork found by online retrieval: retained only while the track
    /// still has none — no embedded artwork and no pending artwork decision
    /// — so a late reply never replaces a cover the user chose meanwhile.
    /// Returns whether it was retained.
    fn enqueue_retrieved_tag_mirror_artwork(
        &self,
        track_id: TrackId,
        bytes: &[u8],
    ) -> StoreResult<bool>;
    /// Return retry-eligible work ordered by its next attempt time.
    fn tag_mirrors_due(&self, now_unix: i64, limit: usize) -> StoreResult<Vec<PendingTagMirror>>;
    /// Earliest deferred retry, used by the actor to sleep without polling.
    fn next_tag_mirror_attempt_at(&self) -> StoreResult<Option<i64>>;
    /// Remove a successfully mirrored generation. A newer coalesced edit wins
    /// the compare-and-delete race and remains pending.
    fn complete_tag_mirror(&self, track_id: TrackId, generation: u64) -> StoreResult<bool>;
    /// Record a failed generation with its bounded-backoff retry timestamp.
    /// A newer coalesced edit resets retry state and wins this compare-and-set.
    fn record_tag_mirror_failure(
        &self,
        track_id: TrackId,
        generation: u64,
        next_attempt_at_unix: i64,
        error: &str,
    ) -> StoreResult<bool>;
    /// Load and verify a content-addressed artwork payload before tag writing.
    fn read_tag_mirror_artwork(&self, artwork: &StoredTagMirrorArtwork) -> StoreResult<Vec<u8>>;
    /// Best-effort cleanup of payloads no longer referenced by an outbox row.
    fn garbage_collect_tag_mirror_artwork(&self) -> StoreResult<()>;

    /// Every distinct, non-blank genre tag currently stored on tracks in
    /// the library, with the number of tracks that carry it. Order is
    /// not specified, and tags that differ in case or outer whitespace
    /// are separate entries: the caller folds them for whatever
    /// comparison it needs. Used by the online tag-enrichment path to
    /// bias its genre choice toward genres the user already curates,
    /// under the spelling the library uses most, avoiding genre sprawl
    /// (e.g. picking "House" over "Electronica" when the library already
    /// has House tracks). Default implementation scans `tracks()` for
    /// crates that don't have a cheaper projection.
    fn genre_track_counts(&self) -> StoreResult<Vec<(String, u64)>> {
        let mut counts: BTreeMap<String, u64> = BTreeMap::new();
        for track in self.tracks()? {
            if let Some(genre) = track.metadata.genre
                && !genre.trim().is_empty()
            {
                *counts.entry(genre).or_insert(0) += 1;
            }
        }
        Ok(counts.into_iter().collect())
    }
    fn save_playlist(&self, playlist: Playlist) -> StoreResult<()>;
    fn playlist(&self, playlist_id: PlaylistId) -> StoreResult<Option<Playlist>>;
    fn playlists(&self) -> StoreResult<Vec<Playlist>>;
    fn delete_playlist(&self, playlist_id: PlaylistId) -> StoreResult<()>;
    fn save_playlist_folder(&self, folder: PlaylistFolder) -> StoreResult<()>;
    fn playlist_folder(&self, folder_id: PlaylistFolderId) -> StoreResult<Option<PlaylistFolder>>;
    fn playlist_folders(&self) -> StoreResult<Vec<PlaylistFolder>>;
    fn delete_playlist_folder(&self, folder_id: PlaylistFolderId) -> StoreResult<()>;
    fn save_smart_playlist(&self, smart_playlist: SmartPlaylist) -> StoreResult<()>;
    fn smart_playlist(
        &self,
        smart_playlist_id: SmartPlaylistId,
    ) -> StoreResult<Option<SmartPlaylist>>;
    fn smart_playlists(&self) -> StoreResult<Vec<SmartPlaylist>>;
    fn delete_smart_playlist(&self, smart_playlist_id: SmartPlaylistId) -> StoreResult<()>;
    /// The picture the user chose for a playlist, smart playlist or folder,
    /// as encoded image bytes.
    fn playlist_item_picture(&self, item: PlaylistItem) -> StoreResult<Option<Vec<u8>>>;
    /// Keep `picture` as the item's chosen picture, or drop it when `None`.
    /// The picture goes with the item when the item is deleted.
    fn set_playlist_item_picture(
        &self,
        item: PlaylistItem,
        picture: Option<&[u8]>,
    ) -> StoreResult<()>;
    fn load_track_column_layout(
        &self,
        scope: TrackColumnLayoutScope,
    ) -> StoreResult<Option<TrackColumnLayout>>;
    fn save_track_column_layout(
        &self,
        scope: TrackColumnLayoutScope,
        layout: &TrackColumnLayout,
    ) -> StoreResult<()>;
    fn delete_track_column_layout(&self, scope: TrackColumnLayoutScope) -> StoreResult<()>;

    /// Persist a successful analysis pass. Stamps each requested
    /// capability's `*_attempted_at_unix` timestamp regardless of
    /// whether the corresponding field in `analysis` is `Some`
    /// (a successful run that produced no result is still an
    /// attempt, and we want the scheduler to stop retrying it).
    ///
    /// Writes the waveform BLOBs only when the waveform capability
    /// was requested and `analysis.waveform_detail` is non-empty.
    /// Replaces `tracks.bpm_hundredths` with the measured tempo unless the
    /// user typed it: a measurement supersedes a tag-imported or earlier
    /// measured tempo, never the user's own. The measured key fills a
    /// track without one and replaces an earlier measurement; a key
    /// imported or typed is kept. The beat grid,
    /// an analysis product rather than a library value, is replaced
    /// whenever the BPM capability ran — removed when the pass found
    /// none. A track that has left the library meanwhile has nothing to
    /// record, so the pass is dropped rather than refused.
    fn record_analysis(
        &self,
        track_id: TrackId,
        analysis: &TrackAnalysis,
        capabilities: AnalysisCapabilities,
        context: AnalysisContext,
    ) -> StoreResult<()>;

    /// Record a failed analysis attempt. Stamps the requested
    /// capabilities' `*_attempted_at_unix` so the scheduler does not
    /// keep retrying every cycle; does not touch
    /// `tracks.bpm_hundredths`/`musical_key` or the waveform table.
    /// Dropped for a track that has left the library meanwhile.
    fn record_analysis_attempt_failure(
        &self,
        track_id: TrackId,
        capabilities: AnalysisCapabilities,
        context: AnalysisContext,
    ) -> StoreResult<()>;

    /// Return up to `limit` tracks, in id order, that need at least one
    /// of the requested capabilities run, each with the requested
    /// capabilities it needs. Excludes tracks marked missing. Returns an
    /// empty list when `capabilities.is_empty()`.
    fn tracks_needing_analysis(
        &self,
        capabilities: AnalysisCapabilities,
        versions: AnalyzerVersions,
        limit: usize,
    ) -> StoreResult<Vec<AnalysisDue>>;

    /// Filter `track_ids` down to the tracks that still need at least
    /// one of the requested capabilities run, preserving input order,
    /// each with the requested capabilities it needs. Same predicate as
    /// [`Self::tracks_needing_analysis`] (also excludes tracks marked
    /// missing). Used by the per-set explicit run path so re-analyzing a
    /// playlist whose tracks are already cached is a no-op.
    fn filter_tracks_needing_analysis(
        &self,
        track_ids: &[TrackId],
        capabilities: AnalysisCapabilities,
        versions: AnalyzerVersions,
    ) -> StoreResult<Vec<AnalysisDue>>;

    /// Load the stored waveform for a track, if any. Returns `None`
    /// when the track has not been waveform-analyzed yet (or analysis
    /// failed).
    fn load_waveform(&self, track_id: TrackId) -> StoreResult<Option<StoredWaveform>>;

    /// Load only the preview tier of the track's stored waveform: the
    /// same waveform [`Self::load_waveform`] returns, without reading the
    /// much larger detail tier.
    fn load_waveform_preview(&self, track_id: TrackId) -> StoreResult<Option<WaveformSegments>>;

    /// The version of every stored waveform [`Self::load_waveform`] would
    /// return, keyed by track, without loading any. A track's version
    /// changes whenever its audio is analysed again, so anything derived
    /// from a waveform stays valid exactly while its version does.
    fn waveform_versions(&self) -> StoreResult<HashMap<TrackId, WaveformVersion>>;

    /// Load the beat grid tempo analysis found for a track, if any.
    /// `None` when the track has not been tempo-analyzed yet or has no
    /// steady beat (a long track, a clip too short to hold one).
    fn load_beat_grid(&self, track_id: TrackId) -> StoreResult<Option<BeatGrid>>;

    /// Load the beat grids of `track_ids` in one sweep, keyed by track;
    /// tracks without a grid are absent. For counts over a whole device
    /// selection, where a query per track would stall the caller.
    fn load_beat_grids(&self, track_ids: &[TrackId]) -> StoreResult<HashMap<TrackId, BeatGrid>>;

    /// Load every track's acoustic features measured by the audio
    /// analyzer `versions.audio`, in one sweep, for the Smart Shuffle
    /// index rebuild and duplicate detection. Tracks without such a row
    /// are simply absent from the result — the scorer masks them. A row
    /// from an earlier analyzer is left out rather than compared with
    /// current ones: analyzers measure on different scales, and the row
    /// is replaced once the track is re-analyzed.
    fn load_all_acoustics(
        &self,
        versions: AnalyzerVersions,
    ) -> StoreResult<Vec<(TrackId, AcousticFeatures)>>;

    /// Persist time-coded lyrics for a track. Overwrites any previous
    /// entry — synced lyrics are a single-shot store-or-replace, not
    /// a merge. Passing an empty [`SyncedLyrics`] is a no-op and
    /// leaves any existing row untouched (call [`Self::clear_synced_lyrics`]
    /// to delete instead). Dropped for a track that has left the library
    /// meanwhile.
    fn record_synced_lyrics(
        &self,
        track_id: TrackId,
        lyrics: &SyncedLyrics,
        source: &str,
    ) -> StoreResult<()>;

    /// Load synced lyrics for a track, if any.
    fn load_synced_lyrics(&self, track_id: TrackId) -> StoreResult<Option<StoredSyncedLyrics>>;

    /// Drop any stored synced lyrics for the track. Used by the
    /// "remove lyrics" path (a future UI affordance) and by the
    /// online scheduler when a re-fetch returns nothing.
    fn clear_synced_lyrics(&self, track_id: TrackId) -> StoreResult<()>;

    /// Stamp an online retrieval attempt against the track. Each
    /// requested capability's `*_attempted_at_unix` is set to the
    /// supplied wall clock; capabilities that were not requested
    /// preserve their previous value. This is the only write the
    /// online scheduler makes regardless of whether the underlying
    /// provider returned data — "attempted but found nothing" must
    /// be recorded so the scheduler does not retry every cycle. Dropped
    /// for a track that has left the library meanwhile.
    fn record_online_attempt(
        &self,
        track_id: TrackId,
        capabilities: OnlineCapabilities,
        context: OnlineContext,
    ) -> StoreResult<()>;

    /// Return up to `limit` track IDs that need at least one of the
    /// requested online capabilities attempted. Excludes tracks
    /// marked missing. Returns an empty list when
    /// `capabilities.is_empty()`.
    fn tracks_needing_online(
        &self,
        capabilities: OnlineCapabilities,
        provider_version: u32,
        limit: usize,
    ) -> StoreResult<Vec<TrackId>>;

    /// Filter `track_ids` down to the subset that still needs at
    /// least one of the requested online capabilities attempted,
    /// preserving input order. Same predicate as
    /// [`Self::tracks_needing_online`] (the artwork branch still
    /// excludes tracks with embedded artwork).
    fn filter_tracks_needing_online(
        &self,
        track_ids: &[TrackId],
        capabilities: OnlineCapabilities,
        provider_version: u32,
    ) -> StoreResult<Vec<TrackId>>;

    /// Write (or overwrite) the singleton Smart Shuffle index. The
    /// blob format is opaque to the store; `sustain_smart_shuffle`
    /// decides its shape, and `schema_version` lets a future
    /// incompatible change cause the runtime to discard the stored row
    /// at load time without deserialising it.
    fn save_smart_shuffle_index(&self, index: &StoredSmartShuffleIndex) -> StoreResult<()>;

    /// Load the Smart Shuffle index, if one has been written. Returns
    /// `None` when the table is empty (the index has never been built
    /// yet).
    fn load_smart_shuffle_index(&self) -> StoreResult<Option<StoredSmartShuffleIndex>>;

    /// Drop any stored Smart Shuffle index. Used by the runtime when a
    /// load discovers a schema mismatch, so the next rebuild starts
    /// from a clean slate.
    fn clear_smart_shuffle_index(&self) -> StoreResult<()>;

    // --- Device sync (#23 / #24) ---

    /// Load the disposable SHA-256 cache entry for a source track.
    fn source_fingerprint(&self, track_id: TrackId) -> StoreResult<Option<SourceFingerprint>>;

    /// Replace the disposable SHA-256 cache entry for a source track. A
    /// track that has left the library meanwhile has nothing to cache, so
    /// the entry is dropped rather than refused.
    fn save_source_fingerprint(
        &self,
        track_id: TrackId,
        fingerprint: &SourceFingerprint,
    ) -> StoreResult<()>;

    /// Drop a disposable source SHA-256 after Sustain replaces file bytes.
    fn invalidate_source_fingerprint(&self, track_id: TrackId) -> StoreResult<()>;

    /// Insert or update a device's saved configuration, keyed by its
    /// Sustain device id.
    fn save_sync_device(&self, device: &SyncDevice) -> StoreResult<()>;

    /// Load a device's saved configuration, if Sustain knows it.
    fn sync_device(&self, id: &SyncDeviceId) -> StoreResult<Option<SyncDevice>>;

    /// All devices Sustain has configuration for.
    fn sync_devices(&self) -> StoreResult<Vec<SyncDevice>>;

    /// Forget a device: drop its config, selection, and manifest.
    fn delete_sync_device(&self, id: &SyncDeviceId) -> StoreResult<()>;

    /// Replace a device's ticked-playlist selection (in display order).
    fn save_device_selection(
        &self,
        id: &SyncDeviceId,
        selection: &[PlaylistItem],
    ) -> StoreResult<()>;

    /// Load a device's ticked-playlist selection.
    fn device_selection(&self, id: &SyncDeviceId) -> StoreResult<Vec<PlaylistItem>>;

    /// Replace a device's ticked-artist selection (in display order).
    fn save_device_artist_selection(
        &self,
        id: &SyncDeviceId,
        artists: &[String],
    ) -> StoreResult<()>;

    /// Load a device's ticked-artist selection.
    fn device_artist_selection(&self, id: &SyncDeviceId) -> StoreResult<Vec<String>>;

    /// Replace a device's on-device manifest (what was last written).
    fn save_device_manifest(
        &self,
        id: &SyncDeviceId,
        entries: &[SyncManifestEntry],
    ) -> StoreResult<()>;

    /// Record that a device holds `entry`'s file, in place of whatever
    /// its manifest knew at that path.
    fn record_device_manifest_entry(
        &self,
        id: &SyncDeviceId,
        entry: &SyncManifestEntry,
    ) -> StoreResult<()>;

    /// Drop what a device's manifest knows at `path`.
    fn forget_device_manifest_entry(
        &self,
        id: &SyncDeviceId,
        path: &DeviceRelativePath,
    ) -> StoreResult<()>;

    /// Load a device's on-device manifest.
    fn device_manifest(&self, id: &SyncDeviceId) -> StoreResult<Vec<SyncManifestEntry>>;

    /// Replace the record of the playlist files the last sync left on a
    /// device (the M3U layout's `.m3u8` files), paths relative to the
    /// device's sync base like the manifest's.
    fn save_device_playlist_files(
        &self,
        id: &SyncDeviceId,
        paths: &[DeviceRelativePath],
    ) -> StoreResult<()>;

    /// Load the record of the playlist files Sustain wrote to a device.
    fn device_playlist_files(&self, id: &SyncDeviceId) -> StoreResult<Vec<DeviceRelativePath>>;

    /// Replace the record of the Pioneer export the last sync left on a
    /// device: the digest of its track database and its artwork files.
    fn save_device_catalogue(&self, id: &SyncDeviceId, record: &CatalogueRecord)
    -> StoreResult<()>;

    /// Load the record of the Pioneer export Sustain wrote to a device —
    /// empty when it wrote none.
    fn device_catalogue(&self, id: &SyncDeviceId) -> StoreResult<CatalogueRecord>;
}

#[derive(Debug)]
pub struct SqliteLibraryStore {
    connection: Mutex<Connection>,
    /// A second, read-only connection to a library on disk, for reading one
    /// track back. The window does that for every track a background task
    /// changes, and on `connection` it would wait out whatever that task
    /// is in the middle of: a sweep over the library, a checkpoint. An
    /// in-memory library has one connection.
    track_lookup: Option<Mutex<Connection>>,
    tag_mirror_blobs: tag_mirror::TagMirrorBlobStore,
    /// Held from publishing an artwork payload until SQLite references it,
    /// and by collection from its reference snapshot until its last unlink:
    /// otherwise collection could delete a payload between the two.
    tag_mirror_artwork_publication: Mutex<()>,
    waveform_cache: WaveformCacheStatus,
}

impl SqliteLibraryStore {
    /// Open the library database at `path`, with its waveform cache in
    /// `cache_dir`, the directory Sustain caches derived data in. A cache
    /// that cannot be opened does not keep the library from opening; see
    /// [`WaveformCacheStatus`].
    pub fn open(path: impl AsRef<Path>, cache_dir: impl AsRef<Path>) -> StoreResult<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| StoreError::Database(error.to_string()))?;
        }
        let connection = Connection::open(path).map_err(StoreError::from)?;
        let mut store = Self::from_connection(
            connection,
            tag_mirror::TagMirrorBlobStore::new(tag_mirror_blob_root(path)),
            Some(&cache_dir.as_ref().join(waveform_cache::FILE_NAME)),
        )?;
        // Opened once the database is migrated and in WAL mode, where a
        // reader waits for no writer.
        let track_lookup = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(StoreError::from)?;
        store.track_lookup = Some(Mutex::new(track_lookup));
        // Taking over the payloads an earlier build left does not keep the
        // library closed: what is left of them stays, to be taken on the
        // next open, and a write still waiting for one fails to read it
        // and is retried, as any.
        let _ = store.adopt_legacy_tag_mirror_artwork(&legacy_tag_mirror_blob_root(path));
        Ok(store)
    }

    /// An in-memory library, with an in-memory waveform cache.
    pub fn open_in_memory() -> StoreResult<Self> {
        let connection = Connection::open_in_memory().map_err(StoreError::from)?;
        Self::from_connection(
            connection,
            tag_mirror::TagMirrorBlobStore::new_ephemeral(),
            None,
        )
    }

    /// `waveform_cache_path` is the cache file to attach; `None` attaches
    /// an in-memory cache.
    fn from_connection(
        connection: Connection,
        tag_mirror_blobs: tag_mirror::TagMirrorBlobStore,
        waveform_cache_path: Option<&Path>,
    ) -> StoreResult<Self> {
        // SQLite silently ignores WAL on `:memory:` databases, so tests
        // keep working without a special case here.
        connection
            .execute_batch(
                r#"
                PRAGMA journal_mode = WAL;
                PRAGMA synchronous = NORMAL;
                "#,
            )
            .map_err(StoreError::from)?;
        migrations::apply_pending(&connection)?;
        // After the migrations: the cache's trigger watches `tracks`.
        let waveform_cache = match waveform_cache_path {
            Some(path) => waveform_cache::attach_file(&connection, path),
            None => waveform_cache::attach_in_memory(&connection),
        }
        .map_err(StoreError::from)?;
        Ok(Self {
            connection: Mutex::new(connection),
            track_lookup: None,
            tag_mirror_blobs,
            tag_mirror_artwork_publication: Mutex::new(()),
            waveform_cache,
        })
    }

    /// Whether analysis waveforms persist across sessions.
    pub fn waveform_cache_status(&self) -> &WaveformCacheStatus {
        &self.waveform_cache
    }

    fn connection_guard(&self) -> StoreResult<MutexGuard<'_, Connection>> {
        self.connection
            .lock()
            .map_err(|_| StoreError::StoreUnavailable)
    }

    /// The connection a single track is read back on.
    fn track_lookup_guard(&self) -> StoreResult<MutexGuard<'_, Connection>> {
        self.track_lookup
            .as_ref()
            .unwrap_or(&self.connection)
            .lock()
            .map_err(|_| StoreError::StoreUnavailable)
    }

    /// Taken before [`Self::connection_guard`], never after it.
    fn tag_mirror_artwork_publication_guard(&self) -> StoreResult<MutexGuard<'_, ()>> {
        self.tag_mirror_artwork_publication
            .lock()
            .map_err(|_| StoreError::StoreUnavailable)
    }
}

/// Where the tag-mirror outbox keeps the artwork payloads of the database at
/// `database_path`: in a folder of its own beside it, named after it as
/// SQLite names its journal (`library.sqlite-tag-outbox`), so databases
/// side by side never collect each other's payloads.
pub fn tag_mirror_blob_root(database_path: &Path) -> std::path::PathBuf {
    let mut name = database_path.as_os_str().to_os_string();
    name.push("-tag-outbox");
    std::path::PathBuf::from(name)
}

/// The folder every database in one directory kept its outbox payloads in
/// before each had its own. A bare file name's parent is the empty path,
/// which stands for the working directory.
fn legacy_tag_mirror_blob_root(database_path: &Path) -> std::path::PathBuf {
    database_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
        .join("tag-outbox")
        .join("blobs")
}

/// Resolve the on-disk SQLite library database path Sustain reads from when
/// no explicit override is supplied: `<data_dir>/sustain/library.sqlite`,
/// resolved by the same XDG rule as the settings file and the cache. An
/// empty or relative `XDG_DATA_HOME` is ignored, as the base-directory
/// specification requires, so that variable cannot make the library depend
/// on the working directory. Returns `None` when no home directory can be
/// found, in which case the caller is expected to surface the failure.
///
/// Exposed publicly so callers that need the resolved path *before* opening
/// the store (e.g. the application-startup single-instance lock, which
/// flocks a sidecar in the same directory) can reuse the same resolution
/// rule rather than re-deriving it.
pub fn default_database_path() -> Option<std::path::PathBuf> {
    Some(
        directories::BaseDirs::new()?
            .data_dir()
            .join("sustain")
            .join("library.sqlite"),
    )
}

#[cfg(test)]
#[path = "lib_tests.rs"]
mod tests;
