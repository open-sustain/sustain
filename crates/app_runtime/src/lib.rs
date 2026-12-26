// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

// The workspace already denies `unsafe_code`; the only audited
// exception is `crate::priority` (Linux scheduling syscalls), which
// confines a `#![allow(unsafe_code)]` to a small module exposing a safe API.

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::SystemTime,
};

pub use sustain_cd_import::{
    DISC_ID_LIBRARY_NOTICE, DiscIdentity, RawTocTrack, TocSnapshot, TocTrack,
};
pub use sustain_domain::{
    AnalysisSettings, Appearance, ApplicationCommand, BackgroundJobsSettings,
    BackgroundResourceUsage, Bpm, BpmRange, Calendar, CalendarDate, CdReadMode, Clock,
    CollationKey, DEFAULT_PLAYBACK_VOLUME_PERCENT, DecadeCount, DeviceKind, DeviceLayout,
    DeviceRelativePath, DuplicateArtworkQuality, DuplicateConsolidationRequest, DuplicateGroup,
    DuplicateMatchMode, DuplicateMergeChoices, DuplicateMetadataField,
    DuplicateMetadataFieldSelection, DuplicateMetadataSelection, EncodingProfile, EncodingSettings,
    FieldChange, FilesPerFolderCap, GenreBreakdown, GenreDistribution, GenrePlayCount, GenreRating,
    GenreShare, LazyPickContext, LibraryManagementMode, LibrarySettings, LibraryStatistics,
    ListSize, ListeningEvent, ListeningEventKind, ListeningHistoryScope, MetadataChange,
    MonotonicClock, MusicalKey, OtherGenres, PlayStatistics, PlayableId, PlaybackCommand,
    PlaybackLocation, PlaybackOptions, PlaybackQueue, PlaybackQueueEntry, PlaybackQueueEntryKind,
    PlaybackQueueRequest, PlaybackQueueSource, PlaybackRange, PlaybackSession, PlaybackSettings,
    PlaybackSource, PlaybackState, Playlist, PlaylistEntry, PlaylistFolder, PlaylistFolderId,
    PlaylistId, PlaylistItem, PlaylistTree, PlaylistTreeNode, QualityBucket, QualityDistribution,
    QualityRange, RETROSPECTIVE_RANKED, RankedAlbum, RankedName, RankedSong, Rating, RepeatMode,
    ShuffleMode, SmartPlaylist, SmartPlaylistBoolField, SmartPlaylistBoolRule,
    SmartPlaylistDateField, SmartPlaylistId, SmartPlaylistLimit, SmartPlaylistLimitSelection,
    SmartPlaylistMatchKind, SmartPlaylistMatcher, SmartPlaylistNumberField,
    SmartPlaylistNumberOperator, SmartPlaylistRule, SmartPlaylistRuleSet, SmartPlaylistTextField,
    SmartPlaylistTextOperator, SmartShuffleEntropy, Spellings, SyncDevice, SyncDeviceId,
    SyncedLyrics, SystemMonotonicClock, Track, TrackAudioProperties, TrackAvailability,
    TrackColumnEntry, TrackColumnLayout, TrackColumnLayoutScope, TrackColumnSort, TrackContentHash,
    TrackFields, TrackId, TrackLocation, TrackMetadata, TrackPlaybackOptions,
    TrackPlaybackOptionsChange, TrackRelativePath, UiSettings, UiSidebarSelection, UiWindowSize,
    UserSettings, VerifiedDuplicateMerge, ViewAs, VolumeAdjustment, VolumePercent, WaveformSegment,
    WaveformSegments, YearCount, YearRetrospective, compare_optional_text,
    compute_library_statistics, default_duplicate_merge_choices, default_sort_name,
    duplicate_audio_quality, effective_sort_key, highest_quality_duplicate_artwork,
    listening_years, matching_tracks, plan_duplicate_consolidation, sort_name_override,
    sort_name_reset,
};
use sustain_i18n::{gettext, ngettext, plural_count, tr_format};
use sustain_library_store::{AnalysisCapabilities, LibraryStore, OnlineCapabilities, StoreError};
pub use sustain_metadata::{
    AudioFormat, InitialTags, MalformedTagError, MetadataError, MetadataResult, MetadataService,
    ScanFailure, TagWrite,
};
pub use sustain_metadata_remote::{
    AudioFingerprint, DiscRelease, DiscTrack, FetchedArtwork, RemoteError, RemoteMetadataService,
    RemoteResult, TrackMatch, TrackMatchSource, TrackQuery,
};
use sustain_playback::PlaybackService;
pub use sustain_playback::{PlaybackBackendError, PlaybackEvent, PlaybackEventCallback};
pub use sustain_search::{SearchIndex, album_matches_search_text, normalize_query};
use sustain_settings::SettingsStore;

pub mod analysis_scheduler;
pub mod priority;

pub use analysis_scheduler::SchedulerProgress as AnalysisProgress;
pub use local_clock::LocalClock;
pub use priority::{IoPriorityClass, NiceLevel, resolve_worker_count};

/// Watermark stamped into `track_online_status.provider_version` so a
/// future incompatible change to the online-retrieval pipeline (a
/// different provider, a corrected matching heuristic) can invalidate
/// previously-attempted rows without a migration. Bumped centrally,
/// not per-provider; the scheduler doesn't read it for anything other
/// than the bookkeeping write.
///
/// Version 2: tag enrichment now fetches and writes the recording's
/// primary genre and uses the recording's `first-release-date` for
/// year (instead of an arbitrary release's date). Track/disc
/// positional fields are now only filled when an existing album
/// matches one of MusicBrainz's release titles. Version 1 attempts
/// recorded "tags = attempted" against a pipeline that could not
/// produce genres at all; the bump re-opens every previously-
/// stamped track for the corrected pipeline.
pub const ONLINE_PROVIDER_VERSION: u32 = 2;

fn owned(values: Vec<&str>) -> Vec<String> {
    values.into_iter().map(str::to_owned).collect()
}

pub(crate) fn track_artist_name(track: &Track) -> Option<&str> {
    track
        .metadata
        .artist
        .as_deref()
        .map(str::trim)
        .filter(|artist| !artist.is_empty())
}

mod audio_cd_playback;
mod audio_replacement;
pub use audio_replacement::AudioReplacementSource;
mod audio_replacement_journal;
pub(crate) mod candidate_fetcher;
mod cd_import;
mod commands;
pub use commands::CommandOutcome;
mod device_plan_scheduler;
mod device_sync;
pub mod device_sync_scheduler;
mod duplicate_consolidation;
mod file_presence;
mod force_backfill;
mod freedesktop_trash;
mod library_hydration;
mod library_mutation;
mod library_root_check;
mod library_scan;
mod local_clock;
pub mod managed_library;
pub(crate) mod metadata_writer;
mod new_track_journal;
pub mod notifications;
pub mod online_scheduler;
pub use online_scheduler::SchedulerProgress as OnlineProgress;
mod library_changes;
mod library_task;
mod listening_history;
mod playback;
mod playlist_folders;
mod playlist_items;
mod playlists;
mod recording_evidence;
mod smart_playlists;
pub mod smart_shuffle_scheduler;
mod staged_tags;
#[cfg(test)]
mod test_artwork;
#[cfg(test)]
mod test_store;
#[cfg(test)]
mod test_waveforms;
mod track_conversion;
mod track_playback_options;
mod track_reconciliation;
mod youtube_audio_downloader;
mod youtube_audio_replacement;
pub use device_plan_scheduler::{
    DeviceMountIdentity, DevicePlanGeneration, DevicePlanResult, DevicePlanScheduler,
    DevicePlanSnapshot,
};
pub use device_sync::{DeviceAnalysisReadiness, DeviceSyncPlanState, MtpDiscoveryResult};
pub use device_sync_scheduler::{
    DeviceSyncEvent, DeviceSyncFailure, DeviceSyncRunId, DeviceSyncScheduler,
    DeviceSyncStartOutcome,
};
pub use duplicate_consolidation::{
    DuplicateConsolidationResult, DuplicateConsolidationSummary, DuplicateGroupsTask,
    VerifiedDuplicateBatchSummary, recover_duplicate_consolidation_journal,
};
pub use library_changes::{
    LibraryChanges, LibraryChangesObserver, TrackChange, TrackChanges, TrackUpdated,
};
pub use smart_shuffle_scheduler::{SmartShuffleRebuildResult, SmartShuffleScheduler};
pub use sustain_device_sync::{
    ConnectedDevice, DeviceCapacity, DeviceTarget, SyncBlocker, SyncPlan, SyncProgress, SyncStage,
};
pub use sustain_smart_shuffle::{
    INDEX_SCHEMA_VERSION as SMART_SHUFFLE_INDEX_SCHEMA_VERSION, PickMode, SmartShuffleError,
    SmartShuffleIndex,
};

pub use candidate_fetcher::{
    ArtworkFetchOutcome, ArtworkFetchResult, CandidateCompletion, LyricsFetchOutcome,
    TagsFetchOutcome,
};
pub use force_backfill::{ForceBackfillOutcome, ForceBackfillProgress, ForceBackfillSummary};
pub use library_hydration::LibraryHydrationSnapshot;
pub use library_scan::run_library_scan_task;
pub(crate) use managed_library::run_library_consolidation_task;
pub use managed_library::{
    ManagedLibraryFilesystemError, run_library_import_task, run_library_import_task_with_progress,
};
pub use metadata_writer::{
    AudioReplacementResult, DuplicateConsolidationWriterResult, ManagedMetadataRetargetResult,
    MetadataWriteKind, MetadataWriteOutcome, MetadataWriteResult, MetadataWriterEvent,
    MissingTrackRelocationResult, VerifiedDuplicateBatchResult,
};
pub use notifications::{
    EPHEMERAL_NOTIFICATION_DURATION, ImportFailureReport, NOTIFICATION_QUEUE_HARD_CAP,
    NOTIFICATION_TRANSITION, Notification, NotificationAction, NotificationCategory,
    NotificationCenter, NotificationId, NotificationKind, NotificationSeverity,
    analysis_background_outcome_text, analysis_background_running_text, import_failure_reason_text,
    library_consolidation_outcome_text, library_consolidation_running_text,
    library_import_outcome_text, library_import_progress_text, library_import_running_text,
    library_path_change_outcome_text, library_scan_outcome_text, library_scan_running_text,
    runtime_error_text, sync_blocker_text, verified_duplicate_outcome_text,
    verified_duplicate_progress_text, waveform_cache_unavailable_text,
};
pub use playlist_items::unique_default_name;

pub type ApplicationRuntimeResult<T> = Result<T, ApplicationRuntimeError>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ApplicationRuntimeError {
    OnlineRetrievalUnavailable,
    /// A fetched cover arrived after the track's artwork was set or
    /// cleared by other means, so it was not applied.
    FetchedArtworkSuperseded,
    ArtworkRejected,
    /// CD ripping was requested but no optical probe / encoder backend is
    /// installed (e.g. a build without the `optical` feature).
    CdBackendUnavailable,
    /// The disc in the drive no longer matches the one the CD page shows —
    /// the user swapped or ejected it.
    CdDiscChanged,
    /// A CD import could not start or could not complete a track.
    CdImportFailed,
    /// A track conversion could not start or could not complete a track.
    TrackConversionFailed,
    /// A CD import was requested with an empty track selection.
    CdImportNoTracksSelected,
    /// The disc cannot be played: its drive is ripping it.
    AudioCdDriveBusy,
    DuplicateConsolidationFailed,
    DuplicateConsolidationSourceMissing,
    LibraryPathUnavailable,
    /// A new library folder was asked for that is not a folder on disk:
    /// adopting it would mark every track missing.
    LibraryPathNotAFolder,
    /// A new library folder was asked for that could not be read, for
    /// want of permission or through a filesystem error.
    LibraryPathInaccessible,
    ManagedLibraryFilesystemUnsupported(ManagedLibraryFilesystemError),
    LibraryConsolidationFailed,
    LibraryHydrationPending,
    LibraryImportFailed,
    LibraryScanFailed,
    LibraryServicesUnavailable,
    LibraryStoreFailed,
    MetadataWriteFailed,
    InvalidPlaylistName,
    InvalidPlaylistFolderName,
    InvalidSmartPlaylistName,
    InvalidSmartPlaylistRules,
    BackgroundTaskRunning,
    PlaybackFailed,
    PlaybackServiceUnavailable,
    PlaylistEntryNotFound,
    PlaylistNotFound,
    PlaylistFolderNotFound,
    PlaylistFolderWouldCycle,
    SmartPlaylistNotFound,
    SettingsLoadFailed,
    SettingsSaveFailed,
    YoutubeAudioDownloadUnavailable,
    AudioReplacementFailed,
    YoutubeAudioReplacementNotEligible,
    TrackRelocationFailed,
    TrackReplacementAlreadyInLibrary,
    TrackReplacementOutsideLibrary,
    TrackReplacementUnsupported,
    TrackUnavailable,
    TrackTrashFailed,
}

pub use youtube_audio_downloader::YoutubeAudioDownloadResult;

pub use audio_cd_playback::{AudioCdDescription, AudioCdTrack};
pub use cd_import::{
    CdImportProgress, CdImportRequest, CdImportResult, CdImportSummary, CdImportTask,
    CdLookupEvent, CdTrackOverride, OpticalDiscoveryResult, run_cd_import_task,
};
pub use track_conversion::{
    TrackConversionProgress, TrackConversionResult, TrackConversionTask, run_track_conversion_task,
};

/// Trims a user-supplied name and rejects it when blank once trimmed. The three
/// playlist kinds (playlists, folders, smart playlists) share this rule but
/// each reports its own "invalid name" error, supplied via `on_empty`.
pub(crate) fn normalized_name(
    name: String,
    on_empty: fn() -> ApplicationRuntimeError,
) -> ApplicationRuntimeResult<String> {
    let name = name.trim().to_owned();
    if name.is_empty() {
        Err(on_empty())
    } else {
        Ok(name)
    }
}

/// What a library scan changed. The outcome notification reports the
/// deltas (added / updated / missing / failed), not a library total — the
/// live track count already lives on the status bar, so restating it here
/// would be redundant (#78-adjacent follow-up to #71).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LibraryScanSummary {
    pub added_tracks: usize,
    pub updated_tracks: usize,
    /// Present files the scanner skipped because their size + mtime
    /// fingerprint was unchanged, so their tags were not re-parsed (#71).
    /// Carried for accounting and tests; not surfaced in the notification.
    pub unchanged_tracks: usize,
    pub missing_tracks: usize,
    pub skipped_unsupported_files: usize,
    pub failed_files: usize,
    /// True when one or more paths could not be visited or probed reliably.
    /// Safe additions and updates still land, but no unvisited row is newly
    /// marked Missing.
    pub missing_reconciliation_skipped: bool,
    // True when the scan stopped because the user asked it to. The
    // numbers above reflect the partial work that completed; we do not
    // sweep the unwalked portion of the library for missing tracks.
    pub cancelled: bool,
}

/// Live truth about which (if any) mutually-exclusive background task
/// owns the runtime right now. Outcome and failure messaging is no
/// longer routed through this enum — completed and failed states are
/// reported as notifications via [`NotificationCenter`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum BackgroundTaskStatus {
    #[default]
    Idle,
    LibraryScanRunning,
    LibraryImportRunning,
    LibraryConsolidationRunning,
    DuplicateConsolidationRunning,
    CdImportRunning,
    TrackConversionRunning,
}

impl BackgroundTaskStatus {
    pub fn is_running(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub fn is_library_consolidation_running(&self) -> bool {
        matches!(self, Self::LibraryConsolidationRunning)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NowPlaying {
    /// What is loading, playing or paused, if anything.
    pub item: Option<NowPlayingItem>,
    pub state: PlaybackState,
    pub options: PlaybackOptions,
}

/// The item Now Playing shows: a library track, or a track of the disc
/// being played.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum NowPlayingItem {
    Library(Track),
    AudioCd(AudioCdTrack),
}

impl NowPlayingItem {
    pub fn playable(&self) -> PlayableId {
        match self {
            Self::Library(track) => PlayableId::Library(track.id),
            Self::AudioCd(track) => PlayableId::AudioCdTrack {
                number: track.number,
            },
        }
    }

    pub fn metadata(&self) -> &TrackMetadata {
        match self {
            Self::Library(track) => &track.metadata,
            Self::AudioCd(track) => &track.metadata,
        }
    }

    /// The library track, when the item is one.
    pub fn library_track(&self) -> Option<&Track> {
        match self {
            Self::Library(track) => Some(track),
            Self::AudioCd(_) => None,
        }
    }
}

pub struct LibraryScanTask {
    library_path: PathBuf,
    existing_tracks: Vec<Track>,
    library_store: Arc<dyn LibraryStore>,
    metadata_service: Arc<dyn MetadataService>,
    repair_malformed_tags: bool,
    cancellation_requested: Arc<AtomicBool>,
}

pub struct LibraryImportTask {
    paths: Vec<PathBuf>,
    /// The library folder as configured: a referenced file is named
    /// relative to it, so a link inside the library still names its file.
    library_folder: Option<PathBuf>,
    /// The library folder by its real path, which organized imports
    /// write into.
    library_root: Option<PathBuf>,
    management_mode: LibraryManagementMode,
    existing_tracks: Vec<Track>,
    library_store: Arc<dyn LibraryStore>,
    metadata_service: Arc<dyn MetadataService>,
    managed_library_filesystem_validator: managed_library::ManagedLibraryFilesystemValidator,
    cancellation_requested: Arc<AtomicBool>,
}

pub(crate) struct LibraryConsolidationTask {
    library_root: Option<PathBuf>,
    existing_tracks: Vec<Track>,
    library_store: Arc<dyn LibraryStore>,
    managed_library_filesystem_validator: managed_library::ManagedLibraryFilesystemValidator,
    cancellation_requested: Arc<AtomicBool>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryScanResult {
    pub tracks: Vec<Track>,
    pub summary: LibraryScanSummary,
    pub failures: Vec<ScanFailure>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryImportResult {
    pub tracks: Vec<Track>,
    pub summary: LibraryImportSummary,
    /// The files the import left out, in the order it met them. Each was
    /// skipped and the import carried on (#298).
    pub failures: Vec<ImportFailure>,
}

/// The files adding some paths to the library would consider, found as
/// the import finds them, without adding anything.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LibraryImportFiles {
    /// The supported audio files, each by the name the import reads it
    /// by. Those the library already holds are among them: adding them
    /// skips them.
    pub files: Vec<PathBuf>,
    /// The files and folders that could not be looked into.
    pub unreadable: Vec<PathBuf>,
}

/// A file, or a folder, that an import could not bring into the library.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ImportFailure {
    pub path: PathBuf,
    pub reason: ImportFailureReason,
}

/// Why an import left a file out.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImportFailureReason {
    /// The file, or the folder holding it, could not be read.
    Unreadable,
    /// The file's tags could not be read.
    UnreadableTags,
    /// The file could not be copied into the library folder.
    CopyFailed,
    /// No free file name could be planned for it in the library folder.
    NoDestination,
    /// The file lies outside the library folder, which a library that
    /// references files in place cannot point at.
    OutsideLibraryFolder,
    /// The library refused to record the file, and its copy was removed
    /// from the library folder again.
    NotRecorded,
    /// The library refused to record the file, and its copy could not be
    /// removed from the library folder.
    NotRecordedCopyKept,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LibraryImportProgress {
    pub processed_files: usize,
    pub total_files: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LibraryConsolidationResult {
    pub tracks: Vec<Track>,
    pub summary: LibraryConsolidationSummary,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LibraryImportSummary {
    pub discovered_files: usize,
    pub imported_tracks: usize,
    pub duplicate_files: usize,
    pub failed_files: usize,
    // True when the import stopped because the user asked it to. Completed
    // managed copies are retained and committed before the worker returns.
    pub cancelled: bool,
    // True when an import stopped after an error but still has partial work to
    // report, such as committed managed chunks or skipped duplicates.
    pub stopped_on_error: bool,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LibraryConsolidationSummary {
    pub planned_tracks: usize,
    pub moved_tracks: usize,
    pub already_organized_tracks: usize,
    pub missing_tracks: usize,
    pub empty_directory_cleanup_failed: bool,
    pub cancelled: bool,
}

pub struct ApplicationRuntime {
    settings: UserSettings,
    /// The configured library folder by its real path, resolved through
    /// symbolic links when the settings are adopted: the root every file
    /// path the runtime works on is derived from. The file operations
    /// refuse to follow a link on their way to a track, so a folder reached
    /// through one (`~/Music` linked to a data disk, `/home` linked to
    /// `/var/home`) has to be named by its real path. The settings keep the
    /// folder as the user chose it.
    library_root: Option<PathBuf>,
    settings_store: Option<Box<dyn SettingsStore>>,
    library_store: Option<Arc<dyn LibraryStore>>,
    metadata_service: Option<Arc<dyn MetadataService>>,
    playback_service: Option<Box<dyn PlaybackService>>,
    playback_queue: PlaybackQueue,
    /// How each track plays, for the tracks whose options are not the
    /// defaults.
    track_playback_options: HashMap<TrackId, TrackPlaybackOptions>,
    // Tracks how much of the currently playing track the listener has
    // actually heard, so we can decide whether to register a play or a
    // skip when the track changes. A paused track retains its session;
    // `None` means no track session remains.
    pub(crate) playback_session: Option<PlaybackSession>,
    /// Starts that failed one after another since the last playback
    /// command, each recovered by moving on to the next track.
    consecutive_failed_starts: u32,
    next_playback_session_id: u64,
    pending_play_registrations: VecDeque<playback::PendingPlayRegistration>,
    playback_statistics_notification_id: Option<NotificationId>,
    library_tracks: Vec<Track>,
    /// Precomputed normalized search documents, kept in lockstep with
    /// `library_tracks` so per-keystroke search never re-clones or
    /// re-lowercases metadata fields. Rebuilt on a wholesale library change
    /// and updated per-track on edits; the single write path
    /// [`Self::store_library_track`] keeps it from drifting.
    search_index: SearchIndex,
    library_hydration_state: LibraryHydrationState,
    library_hydration_worker: library_hydration::LibraryHydrationWorker,
    library_hydration_notification_id: Option<NotificationId>,
    /// The library root the store's track availability was last checked
    /// against, as the store records it. Meaningful once the library is
    /// hydrated; see [`library_root_check`].
    checked_library_root: Option<std::path::PathBuf>,
    playlists: Vec<Playlist>,
    playlist_folders: Vec<PlaylistFolder>,
    smart_playlists: Vec<SmartPlaylist>,
    track_column_layouts: RefCell<TrackColumnLayoutCache>,
    last_scan_library_path: Option<PathBuf>,
    last_scan_summary: Option<LibraryScanSummary>,
    last_scan_failures: Vec<ScanFailure>,
    last_library_import_summary: Option<LibraryImportSummary>,
    last_library_consolidation_summary: Option<LibraryConsolidationSummary>,
    /// The exclusive library task running now, if any: scan, import,
    /// organize, duplicate consolidation or CD import.
    library_task: library_task::LibraryTaskSlot,
    managed_library_filesystem_notification_id: Option<NotificationId>,
    managed_library_filesystem_validator: managed_library::ManagedLibraryFilesystemValidator,
    /// Recording verdicts the duplicate scans computed, kept across scans.
    recording_identities: Arc<std::sync::Mutex<recording_evidence::RecordingIdentityCache>>,
    metadata_writer: Option<metadata_writer::MetadataWriter>,
    metadata_writer_event_sink: Option<async_channel::Sender<MetadataWriterEvent>>,
    metadata_write_failed_track_ids: BTreeSet<TrackId>,
    metadata_write_notification_id: Option<NotificationId>,
    managed_metadata_retarget_notification_ids: BTreeMap<TrackId, NotificationId>,
    pending_managed_metadata_retargets: BTreeMap<TrackId, usize>,
    pending_missing_track_relocations: BTreeMap<TrackId, usize>,
    youtube_audio_downloader: Option<youtube_audio_downloader::YoutubeAudioDownloader>,
    youtube_audio_download_result_sink: Option<async_channel::Sender<YoutubeAudioDownloadResult>>,
    youtube_audio_replacement_notification_ids: BTreeMap<TrackId, NotificationId>,
    pending_audio_replacements: BTreeMap<TrackId, usize>,
    remote_metadata_service: Option<Arc<dyn RemoteMetadataService>>,
    candidate_fetcher: Option<candidate_fetcher::CandidateFetcher>,
    artwork_fetch_result_sink: Option<async_channel::Sender<ArtworkFetchResult>>,
    /// Each track's artwork revision this session, bumped by every set or
    /// clear; a track absent here is at the default revision.
    artwork_revisions: BTreeMap<TrackId, sustain_domain::ArtworkRevision>,
    analysis_scheduler: Option<analysis_scheduler::AnalysisScheduler>,
    analysis_progress_sink: Option<async_channel::Sender<analysis_scheduler::SchedulerProgress>>,
    analysis_notification_id: Option<NotificationId>,
    // Persistent error notification shown when the analysis scheduler
    // halts on a rejected SQLite write (#92). Separate from the
    // "analysing…" running notification so the two never overwrite each
    // other's body/severity; cleared when analysis resumes.
    analysis_persistence_error_id: Option<NotificationId>,
    /// The notice that the battery holds background analysis back
    /// (#425). It is told once while tracks wait for mains power, not
    /// kept on screen: a lasting notice shows a turning spinner, work
    /// the paused analysis is not doing, which would also keep the
    /// window drawing on battery.
    analysis_paused_on_battery_id: Option<NotificationId>,
    /// Whether the computer runs on battery, as the desktop last said.
    on_battery: bool,
    online_scheduler: Option<online_scheduler::OnlineScheduler>,
    online_progress_sink: Option<async_channel::Sender<online_scheduler::SchedulerProgress>>,
    online_notification_id: Option<NotificationId>,
    online_persistence_error_id: Option<NotificationId>,
    // Background worker for Smart Shuffle index rebuilds. Owns the
    // thread spawn + result channel; the index itself lives here in
    // the runtime so the picker can borrow it without crossing thread
    // boundaries.
    smart_shuffle_scheduler: SmartShuffleScheduler,
    // Coalescing worker for dry-run device plans. The runtime retains only
    // the newest generation's cache; obsolete results are discarded.
    device_plan_scheduler: DevicePlanScheduler,
    next_device_plan_generation: u64,
    device_plan_cache: Option<device_sync::DevicePlanCache>,
    /// The warning the last device plan that failed pushed.
    device_plan_failure_notification_id: Option<NotificationId>,
    // Background worker for device syncs (issues #23/#24). Owns the
    // thread spawn + progress/result channel; the device manifest is
    // persisted by the runtime when a sync completes.
    device_sync_scheduler: DeviceSyncScheduler,
    // Id of the persistent notification shown while a device sync runs,
    // so progress can update it in place and completion can dismiss it.
    device_sync_notification_id: Option<NotificationId>,
    /// The device being synced, from the moment its run starts until its
    /// outcome is applied.
    syncing_device: Option<SyncDeviceId>,
    // Async MTP (Android) discovery. The cheap volume-monitor scan runs on
    // the main thread; the slow per-phone storage + identity-marker probe
    // is handed to a one-shot worker thread, whose resolved devices land in
    // `mtp_devices` and merge into [`Self::connected_devices`]. The
    // generation counter discards a probe a newer refresh has superseded
    // (e.g. plug then unplug in quick succession).
    mtp_devices: Vec<ConnectedDevice>,
    mtp_discovery_generation: u64,
    mtp_discovery_sink: async_channel::Sender<device_sync::MtpDiscoveryResult>,
    mtp_discovery_source: async_channel::Receiver<device_sync::MtpDiscoveryResult>,
    // CD import (#25). The optical probe + encoder are composed by the
    // `app` root (the only place the libdiscid-backed `optical` feature is
    // enabled). Disc discovery and MusicBrainz lookup are read-only async
    // work delivered through their own channels; generation counters discard
    // a probe/lookup a later eject or insert has superseded. The rip itself
    // claims the library task slot.
    cd_probe: Option<Arc<dyn sustain_cd_import::OpticalProbe>>,
    cd_encoder: Option<Arc<dyn sustain_cd_import::CdEncoder>>,
    /// Encodes library files into new ones for track conversion; claims
    /// the library task slot while it runs.
    audio_file_encoder: Option<Arc<dyn sustain_encode::AudioFileEncoder>>,
    optical_discs: Vec<sustain_cd_import::TocSnapshot>,
    optical_discovery_generation: u64,
    optical_discovery_sink: async_channel::Sender<cd_import::OpticalDiscoveryResult>,
    optical_discovery_source: async_channel::Receiver<cd_import::OpticalDiscoveryResult>,
    cd_metadata_generation: u64,
    /// The disc being ripped, from the moment the rip claims the library
    /// task slot until its outcome is applied.
    ripping_disc: Option<DiscIdentity>,
    playing_disc: Option<audio_cd_playback::PlayingDisc>,
    cd_lookup_sink: async_channel::Sender<cd_import::CdLookupEvent>,
    cd_lookup_source: async_channel::Receiver<cd_import::CdLookupEvent>,
    /// In-memory copy of the prepared Smart Shuffle index (genre IDF
    /// and, later, normalization statistics). `None` when the index
    /// has never been built yet, or when the persisted blob's schema
    /// version did not match the current scorer.
    smart_shuffle_index: Option<SmartShuffleIndex>,
    /// Bookkeeping mirrored from the live index so the Preferences
    /// status caption (indexed tracks, analysis coverage, last
    /// rebuild) can reach it without re-reading the index each tick.
    smart_shuffle_metadata: Option<SmartShuffleIndexMetadata>,
    // Channel handed to background workers that mutate the persisted
    // copy of a track behind the runtime's back (analysis fills BPM /
    // key, online lyrics/tags writes a row). Workers push the touched
    // track; the UI shell drains the channel on the main loop and
    // calls [`Self::apply_track_updated`], which reloads the row from
    // the library store, replaces it in `library_tracks`, and records
    // what changed in `library_changes`. A failed reload is announced on
    // it again, by `track_reconciliation`.
    track_updated_sink: Option<async_channel::Sender<TrackUpdated>>,
    // The tracks [`Self::apply_track_updated`] could not read back yet,
    // announced again on `track_updated_sink` until it can.
    track_reconciliation: track_reconciliation::TrackReconciliation,
    clock: Arc<dyn Clock>,
    monotonic_clock: Arc<dyn MonotonicClock>,
    notifications: NotificationCenter,
    // Fires after every push/dismiss/expire on `notifications`. Set by
    // the UI shell once during startup; the callback is responsible for
    // deferring its re-render (the runtime is mid-borrow when this
    // fires, so calling back into the runtime synchronously would
    // panic).
    notification_observer: Option<NotificationObserver>,
    // What committed writes changed in the library since the views last
    // took the changes — see [`library_changes`].
    library_changes: library_changes::LibraryChangeOutbox,
    // Fires when `library_changes` stops being empty. The UI shell
    // installs this once and takes the changes on the main loop.
    library_changes_observer: Option<LibraryChangesObserver>,
    // Fires whenever Smart Shuffle's user-visible state changes: an
    // index rebuild starts or completes, or a freshly-loaded index is
    // adopted. The Shuffle preferences tab installs this on open and
    // clears it on close so its status caption and Rebuild-index
    // button state stay live. Same re-entrancy contract as the other
    // observers — defer any re-borrow onto the main loop.
    smart_shuffle_state_observer: Option<SmartShuffleStateObserver>,
    // Fires whenever the library task slot is taken or freed, so a view
    // that locks its controls while a scan, import, organization,
    // consolidation or CD import runs can unlock them when it ends. The
    // Library preferences tab installs it on open and clears it on
    // close. Same re-entrancy contract as the other observers.
    library_task_observer: Option<LibraryTaskObserver>,
}

/// Callback fired after every mutation of [`NotificationCenter`]. Held
/// as a trait object so feature crates can plug GTK-specific dispatch
/// without coupling `app_runtime` to GTK.
pub type NotificationObserver = Box<dyn Fn()>;

/// Callback fired whenever Smart Shuffle's user-visible state
/// changes. Same shape and re-entrancy contract as
/// [`NotificationObserver`]; the runtime is mid-borrow when this
/// fires, so observers must defer back-into-runtime reads onto the
/// main loop (e.g. `glib::idle_add_local_once`).
pub type SmartShuffleStateObserver = Box<dyn Fn()>;

/// Callback fired whenever [`ApplicationRuntime::background_task_status`]
/// changes. Same shape and re-entrancy contract as
/// [`SmartShuffleStateObserver`].
pub type LibraryTaskObserver = Box<dyn Fn()>;

#[derive(Default)]
struct TrackColumnLayoutCache {
    default: Option<TrackColumnLayoutCacheEntry>,
    playlists: BTreeMap<PlaylistId, TrackColumnLayoutCacheEntry>,
    smart_playlists: BTreeMap<SmartPlaylistId, TrackColumnLayoutCacheEntry>,
}

#[derive(Clone)]
enum TrackColumnLayoutCacheEntry {
    Present(TrackColumnLayout),
    Missing,
}

impl TrackColumnLayoutCacheEntry {
    fn from_loaded(layout: Option<TrackColumnLayout>) -> Self {
        match layout {
            Some(layout) => Self::Present(layout),
            None => Self::Missing,
        }
    }

    fn into_loaded(self) -> Option<TrackColumnLayout> {
        match self {
            Self::Present(layout) => Some(layout),
            Self::Missing => None,
        }
    }
}

impl TrackColumnLayoutCache {
    fn get(&self, scope: TrackColumnLayoutScope) -> Option<TrackColumnLayoutCacheEntry> {
        match scope {
            TrackColumnLayoutScope::Default => self.default.clone(),
            TrackColumnLayoutScope::Playlist(id) => self.playlists.get(&id).cloned(),
            TrackColumnLayoutScope::SmartPlaylist(id) => self.smart_playlists.get(&id).cloned(),
        }
    }

    fn store(&mut self, scope: TrackColumnLayoutScope, layout: Option<TrackColumnLayout>) {
        let entry = TrackColumnLayoutCacheEntry::from_loaded(layout);
        match scope {
            TrackColumnLayoutScope::Default => self.default = Some(entry),
            TrackColumnLayoutScope::Playlist(id) => {
                self.playlists.insert(id, entry);
            }
            TrackColumnLayoutScope::SmartPlaylist(id) => {
                self.smart_playlists.insert(id, entry);
            }
        }
    }

    fn forget(&mut self, scope: TrackColumnLayoutScope) {
        match scope {
            TrackColumnLayoutScope::Default => self.default = None,
            TrackColumnLayoutScope::Playlist(id) => {
                self.playlists.remove(&id);
            }
            TrackColumnLayoutScope::SmartPlaylist(id) => {
                self.smart_playlists.remove(&id);
            }
        }
    }
}

/// Lifecycle of the track-sized portion of runtime startup.
///
/// `Publishing` means SQLite state and the search index are authoritative in
/// memory, but GTK is still receiving Songs rows in bounded idle batches.
/// Structural operations stay closed until the UI acknowledges completion.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LibraryHydrationState {
    Ready,
    Pending,
    Loading,
    Publishing,
    Failed,
}

/// Cached bookkeeping for the live Smart Shuffle index, mirrored from
/// it so the Preferences status caption can read the indexed track
/// count, the DSP analysis coverage, and the last rebuild time without
/// re-walking the index on every observer tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SmartShuffleIndexMetadata {
    pub indexed_track_count: u32,
    pub analysis_coverage: f32,
    pub built_at: std::time::SystemTime,
}

impl ApplicationRuntime {
    pub fn new() -> Self {
        Self::from_loaded_settings(UserSettings::default(), None)
    }

    pub fn with_settings_store(
        settings_store: Box<dyn SettingsStore>,
    ) -> ApplicationRuntimeResult<Self> {
        let settings = settings_store
            .load_settings()
            .map_err(|_| ApplicationRuntimeError::SettingsLoadFailed)?;
        Ok(Self::from_loaded_settings(settings, Some(settings_store)))
    }

    /// The single baseline constructor. Both [`Self::new`] and
    /// [`Self::with_settings_store`] funnel through here so the ~85
    /// default field initializers exist once; they differ only in the
    /// loaded `settings` and whether a `settings_store` is attached. The
    /// initial playback queue is derived from the persisted shuffle
    /// preference — which collapses to `PlaybackQueue::default()` for the
    /// `UserSettings::default()` case, where `shuffle_mode` is `Off`.
    fn from_loaded_settings(
        settings: UserSettings,
        settings_store: Option<Box<dyn SettingsStore>>,
    ) -> Self {
        let playback_queue = PlaybackQueue::empty(PlaybackOptions {
            shuffle_mode: settings.playback.shuffle_mode,
            repeat_mode: RepeatMode::Off,
        });
        let (mtp_discovery_sink, mtp_discovery_source) = async_channel::unbounded();
        let (optical_discovery_sink, optical_discovery_source) = async_channel::unbounded();
        let (cd_lookup_sink, cd_lookup_source) = async_channel::unbounded();
        Self {
            library_root: resolve_library_root(settings.library_path()),
            settings,
            settings_store,
            library_store: None,
            metadata_service: None,
            playback_service: None,
            playback_queue,
            track_playback_options: HashMap::new(),
            playback_session: None,
            consecutive_failed_starts: 0,
            next_playback_session_id: 1,
            pending_play_registrations: VecDeque::new(),
            playback_statistics_notification_id: None,
            library_tracks: Vec::new(),
            search_index: SearchIndex::new(),
            library_hydration_state: LibraryHydrationState::Ready,
            library_hydration_worker: library_hydration::LibraryHydrationWorker::new(),
            library_hydration_notification_id: None,
            checked_library_root: None,
            playlists: Vec::new(),
            playlist_folders: Vec::new(),
            smart_playlists: Vec::new(),
            track_column_layouts: RefCell::new(TrackColumnLayoutCache::default()),
            last_scan_library_path: None,
            last_scan_summary: None,
            last_scan_failures: Vec::new(),
            last_library_import_summary: None,
            last_library_consolidation_summary: None,
            library_task: Default::default(),
            managed_library_filesystem_notification_id: None,
            managed_library_filesystem_validator: Default::default(),
            recording_identities: Default::default(),
            metadata_writer: None,
            metadata_writer_event_sink: None,
            metadata_write_failed_track_ids: BTreeSet::new(),
            metadata_write_notification_id: None,
            managed_metadata_retarget_notification_ids: BTreeMap::new(),
            pending_managed_metadata_retargets: BTreeMap::new(),
            pending_missing_track_relocations: BTreeMap::new(),
            youtube_audio_downloader: None,
            youtube_audio_download_result_sink: None,
            youtube_audio_replacement_notification_ids: BTreeMap::new(),
            pending_audio_replacements: BTreeMap::new(),
            remote_metadata_service: None,
            candidate_fetcher: None,
            artwork_fetch_result_sink: None,
            artwork_revisions: BTreeMap::new(),
            analysis_scheduler: None,
            analysis_progress_sink: None,
            analysis_notification_id: None,
            analysis_persistence_error_id: None,
            analysis_paused_on_battery_id: None,
            on_battery: false,
            online_scheduler: None,
            online_progress_sink: None,
            online_notification_id: None,
            online_persistence_error_id: None,
            smart_shuffle_scheduler: SmartShuffleScheduler::new(),
            device_plan_scheduler: DevicePlanScheduler::new(),
            next_device_plan_generation: 0,
            device_plan_cache: None,
            device_plan_failure_notification_id: None,
            device_sync_scheduler: DeviceSyncScheduler::new(),
            device_sync_notification_id: None,
            syncing_device: None,
            mtp_devices: Vec::new(),
            mtp_discovery_generation: 0,
            mtp_discovery_sink,
            mtp_discovery_source,
            cd_probe: None,
            cd_encoder: None,
            audio_file_encoder: None,
            optical_discs: Vec::new(),
            optical_discovery_generation: 0,
            optical_discovery_sink,
            optical_discovery_source,
            cd_metadata_generation: 0,
            ripping_disc: None,
            playing_disc: None,
            cd_lookup_sink,
            cd_lookup_source,
            smart_shuffle_index: None,
            smart_shuffle_metadata: None,
            track_updated_sink: None,
            track_reconciliation: track_reconciliation::TrackReconciliation::default(),
            clock: Arc::new(LocalClock),
            monotonic_clock: Arc::new(SystemMonotonicClock::new()),
            notifications: NotificationCenter::new(),
            notification_observer: None,
            library_changes: library_changes::LibraryChangeOutbox::default(),
            library_changes_observer: None,
            smart_shuffle_state_observer: None,
            library_task_observer: None,
        }
    }

    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    pub fn with_monotonic_clock(mut self, clock: Arc<dyn MonotonicClock>) -> Self {
        self.monotonic_clock = clock;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_managed_library_filesystem_validator(
        mut self,
        validator: managed_library::ManagedLibraryFilesystemValidator,
    ) -> Self {
        self.managed_library_filesystem_validator = validator;
        self
    }

    pub fn with_library_services(
        mut self,
        library_store: Arc<dyn LibraryStore>,
        metadata_service: Arc<dyn MetadataService>,
    ) -> ApplicationRuntimeResult<Self> {
        self.set_library_services(library_store, metadata_service)?;
        Ok(self)
    }

    pub fn set_library_services(
        &mut self,
        library_store: Arc<dyn LibraryStore>,
        metadata_service: Arc<dyn MetadataService>,
    ) -> ApplicationRuntimeResult<()> {
        self.track_column_layouts
            .replace(TrackColumnLayoutCache::default());
        if let Some(library_path) = self.library_root() {
            duplicate_consolidation::recover_duplicate_consolidation_journal(
                library_path,
                library_store.as_ref(),
            )?;
            managed_library::recover_library_consolidation_journal(
                library_path,
                library_store.as_ref(),
                &self.managed_library_filesystem_validator,
            )?;
            let outcome = audio_replacement_journal::recover_audio_replacement_journal(
                library_path,
                library_store.as_ref(),
            )?;
            self.report_audio_replacement_recovery(outcome);
        }
        self.library_tracks = library_scan::load_library_tracks(library_store.as_ref())?;
        self.checked_library_root = library_store
            .checked_library_root()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        let availability_at_open = library_root_check::settle_availability_at_open(
            library_store.as_ref(),
            &mut self.library_tracks,
            self.library_root.as_deref(),
            &mut self.checked_library_root,
        );
        self.report_availability_at_open(availability_at_open);
        self.rebuild_search_index();
        self.playlists = library_store
            .playlists()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        self.playlist_folders = library_store
            .playlist_folders()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        self.smart_playlists = library_store
            .smart_playlists()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        self.library_store = Some(library_store);
        self.metadata_service = Some(metadata_service);
        self.library_hydration_state = LibraryHydrationState::Ready;
        // Restore the previously-built Smart Shuffle index (if any).
        // Sits after the library store assignment because the loader
        // reads `self.library_store`; a fresh database leaves the
        // index fields at `None` and the next Smart-enable triggers a
        // background rebuild.
        self.load_smart_shuffle_index_from_store()?;
        self.reload_track_playback_options()
    }

    /// Install durable library services without decoding track-sized state.
    ///
    /// The desktop entry point uses this path so GTK can present a responsive
    /// shell before the library grows expensive. Consolidation-journal recovery
    /// deliberately remains synchronous: service consumers must never observe
    /// a half-recovered managed-library move.
    pub fn set_library_services_deferred_hydration(
        &mut self,
        library_store: Arc<dyn LibraryStore>,
        metadata_service: Arc<dyn MetadataService>,
    ) -> ApplicationRuntimeResult<()> {
        self.track_column_layouts
            .replace(TrackColumnLayoutCache::default());
        if let Some(library_path) = self.library_root() {
            duplicate_consolidation::recover_duplicate_consolidation_journal(
                library_path,
                library_store.as_ref(),
            )?;
            managed_library::recover_library_consolidation_journal(
                library_path,
                library_store.as_ref(),
                &self.managed_library_filesystem_validator,
            )?;
            let outcome = audio_replacement_journal::recover_audio_replacement_journal(
                library_path,
                library_store.as_ref(),
            )?;
            self.report_audio_replacement_recovery(outcome);
        }
        self.library_tracks.clear();
        self.adopt_track_playback_options(HashMap::new());
        self.search_index = SearchIndex::new();
        self.checked_library_root = None;
        self.playlists.clear();
        self.playlist_folders.clear();
        self.smart_playlists.clear();
        self.smart_shuffle_index = None;
        self.smart_shuffle_metadata = None;
        self.library_store = Some(library_store);
        self.metadata_service = Some(metadata_service);
        self.library_hydration_state = LibraryHydrationState::Pending;
        Ok(())
    }

    pub fn library_hydration_state(&self) -> LibraryHydrationState {
        self.library_hydration_state
    }

    pub fn library_hydration_result_receiver(
        &self,
    ) -> async_channel::Receiver<ApplicationRuntimeResult<LibraryHydrationSnapshot>> {
        self.library_hydration_worker.result_receiver()
    }

    /// Start deferred track loading. Returns `false` for synchronous runtimes
    /// and repeated calls so the first-idle hook can be idempotent.
    pub fn start_library_hydration(&mut self) -> bool {
        if self.library_hydration_state != LibraryHydrationState::Pending {
            return false;
        }
        let Some(store) = self.library_store.clone() else {
            self.library_hydration_state = LibraryHydrationState::Failed;
            return false;
        };
        self.library_hydration_state = LibraryHydrationState::Loading;
        let notification_id = self.push_persistent_notification(
            NotificationCategory::LibraryHydration,
            NotificationSeverity::Info,
            gettext("Loading library…"),
            false,
        );
        self.library_hydration_notification_id = Some(notification_id);
        self.library_hydration_worker
            .start(store, self.library_root.clone());
        true
    }

    /// Adopt the worker's coherent SQLite snapshot. GTK row publication still
    /// follows, so structural operations remain gated in `Publishing`.
    pub fn apply_library_hydration_result(
        &mut self,
        result: ApplicationRuntimeResult<LibraryHydrationSnapshot>,
    ) -> bool {
        self.library_hydration_worker.join_finished();
        match result {
            Ok(snapshot) => {
                self.library_tracks = snapshot.tracks;
                self.adopt_track_playback_options(snapshot.track_playback_options);
                self.search_index = snapshot.search_index;
                self.checked_library_root = snapshot.checked_library_root;
                self.report_availability_at_open(snapshot.availability_at_open);
                self.playlists = snapshot.playlists;
                self.playlist_folders = snapshot.playlist_folders;
                self.smart_playlists = snapshot.smart_playlists;
                self.smart_shuffle_index = snapshot.smart_shuffle_index;
                self.smart_shuffle_metadata = self.smart_shuffle_index.as_ref().map(index_metadata);
                self.refresh_playback_queue_track_ids();
                self.library_hydration_state = LibraryHydrationState::Publishing;
                true
            }
            Err(_) => {
                if let Some(id) = self.library_hydration_notification_id.take() {
                    self.dismiss_notification(id);
                }
                self.library_hydration_state = LibraryHydrationState::Failed;
                self.push_persistent_notification(
                    NotificationCategory::LibraryHydration,
                    NotificationSeverity::Error,
                    gettext("The music library could not be loaded."),
                    false,
                );
                false
            }
        }
    }

    /// Release the mutation gate after GTK has appended its final Songs batch.
    pub fn finish_library_hydration_publication(&mut self) {
        if self.library_hydration_state == LibraryHydrationState::Publishing {
            self.library_hydration_state = LibraryHydrationState::Ready;
            if let Some(id) = self.library_hydration_notification_id.take() {
                self.dismiss_notification(id);
            }
        }
    }

    pub fn shutdown_library_hydration(&mut self) {
        self.library_hydration_worker.shutdown();
    }

    pub(crate) fn ensure_library_hydrated(&self) -> ApplicationRuntimeResult<()> {
        match self.library_hydration_state {
            LibraryHydrationState::Ready => Ok(()),
            LibraryHydrationState::Pending
            | LibraryHydrationState::Loading
            | LibraryHydrationState::Publishing => {
                Err(ApplicationRuntimeError::LibraryHydrationPending)
            }
            LibraryHydrationState::Failed => Err(ApplicationRuntimeError::LibraryStoreFailed),
        }
    }

    pub fn with_playback_service(mut self, playback_service: Box<dyn PlaybackService>) -> Self {
        self.playback_service = Some(playback_service);
        self
    }

    /// Starts the async metadata writer, using the same `MetadataService`
    /// the runtime already holds. The writer owns a dedicated worker
    /// thread that drains tag writes off the GTK main loop.
    ///
    /// Pair with [`Self::set_metadata_writer_event_sink`] so failures can
    /// be reported to the user. Without a sink, the writer still
    /// processes jobs but completions are silently consumed.
    pub fn start_metadata_writer(&mut self) -> ApplicationRuntimeResult<()> {
        let metadata_service = self
            .metadata_service
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        self.metadata_writer = Some(metadata_writer::MetadataWriter::start(
            metadata_service,
            library_store,
            self.library_root.clone(),
            self.managed_library_filesystem_validator.clone(),
            self.metadata_writer_event_sink.clone(),
        ));
        Ok(())
    }

    /// Registers the sink that receives per-write completions. Senders
    /// of a closed channel are silently dropped — the worker keeps
    /// processing jobs regardless. UI layer typically holds the
    /// matching receiver and consumes from the GTK main loop.
    pub fn set_metadata_writer_event_sink(
        &mut self,
        sink: async_channel::Sender<MetadataWriterEvent>,
    ) {
        self.metadata_writer_event_sink = Some(sink.clone());
        if let Some(writer) = self.metadata_writer() {
            writer.set_result_sink(sink);
        }
    }

    /// Drains pending tag writes and joins the worker thread. Call from
    /// the app's shutdown path so an in-flight rating click is not lost
    /// when the window closes.
    pub fn shutdown_metadata_writer(&mut self) {
        if let Some(writer) = self.metadata_writer.take() {
            writer.shutdown();
        }
    }

    /// Start post-launch recovery of durable tag-mirror rows. The UI calls
    /// this from its first-idle hook so blob cleanup and restored retries do
    /// not contend with the cold-start presentation budget. Fresh mutations
    /// wake the same actor immediately.
    pub fn resume_pending_metadata_writes(&self) {
        if let Some(writer) = self.metadata_writer() {
            writer.nudge();
        }
    }

    /// Apply a durable tag-mirror completion on the main thread. Failures
    /// retain their outbox row and stay visible until a later retry succeeds;
    /// SQLite already contains the authoritative value.
    pub fn apply_metadata_write_result(&mut self, result: MetadataWriteResult) {
        match result.outcome {
            MetadataWriteOutcome::Succeeded => {
                self.dismiss_ordinary_metadata_write_warning(result.track_id);
                if result.kind == MetadataWriteKind::Artwork {
                    self.push_ephemeral_notification(
                        NotificationCategory::MetadataWrite,
                        NotificationSeverity::Info,
                        gettext("Artwork updated."),
                    );
                }
            }
            MetadataWriteOutcome::Failed => {
                self.push_metadata_write_warning(result.track_id);
            }
            MetadataWriteOutcome::DeferredMissing => {
                self.dismiss_ordinary_metadata_write_warning(result.track_id);
            }
        }
    }

    pub fn apply_metadata_writer_event(&mut self, event: MetadataWriterEvent) {
        match event {
            MetadataWriterEvent::Mirror(result) => self.apply_metadata_write_result(result),
            MetadataWriterEvent::TrackAvailabilityChanged(track_id) => {
                self.apply_track_updated(TrackUpdated {
                    track_id,
                    analysis: false,
                });
                match self.library_track(track_id) {
                    Some(track) if track.location.is_missing() => {
                        self.dismiss_ordinary_metadata_write_warning(track_id);
                    }
                    Some(_) => self.wake_background_sweeps(),
                    None => {}
                }
                self.refresh_playback_queue_track_ids();
            }
            MetadataWriterEvent::ManagedRetarget(result) => {
                self.apply_managed_metadata_retarget_result(result);
            }
            MetadataWriterEvent::MissingTrackRelocation(result) => {
                self.apply_missing_track_relocation_result(result);
            }
            MetadataWriterEvent::DuplicateConsolidation(result) => {
                self.apply_duplicate_consolidation_result(result);
            }
            MetadataWriterEvent::VerifiedDuplicateProgress { completed, total } => {
                self.apply_verified_duplicate_progress(completed, total);
            }
            MetadataWriterEvent::VerifiedDuplicateConsolidation(result) => {
                self.apply_verified_duplicate_batch_result(result);
            }
            MetadataWriterEvent::AudioReplacement(result) => {
                self.apply_audio_replacement_result(result);
            }
        }
    }

    fn apply_managed_metadata_retarget_result(&mut self, result: ManagedMetadataRetargetResult) {
        self.finish_pending_managed_metadata_retarget(result.track_id);
        self.apply_track_updated(TrackUpdated {
            track_id: result.track_id,
            analysis: false,
        });
        match result.outcome {
            // A successful retarget resolves any prior retarget failure. It
            // commits the durable outbox intent but does not prove file tags
            // have converged yet: only the later mirror-success event may
            // dismiss an ordinary tag-write retry warning.
            Ok(()) => {
                if result.releases_to_analysis {
                    self.wake_background_sweeps();
                }
                self.dismiss_managed_metadata_retarget_warning(result.track_id);
                self.dismiss_managed_library_filesystem_warning();
                if result.empty_directory_cleanup_failed {
                    self.push_managed_library_cleanup_warning();
                }
            }
            Err(error) => {
                self.report_managed_library_filesystem_error(&error);
                self.push_or_update_managed_metadata_retarget_warning(
                    result.track_id,
                    gettext(
                        "A managed-library metadata edit could not finish safely. Sustain retained its recovery state where needed. Resolve filesystem access and retry the edit.",
                    ),
                );
            }
        }
    }

    pub(crate) fn register_pending_managed_metadata_retarget(&mut self, track_id: TrackId) {
        *self
            .pending_managed_metadata_retargets
            .entry(track_id)
            .or_default() += 1;
    }

    fn finish_pending_managed_metadata_retarget(&mut self, track_id: TrackId) {
        let Some(count) = self.pending_managed_metadata_retargets.get_mut(&track_id) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            self.pending_managed_metadata_retargets.remove(&track_id);
        }
    }

    pub(crate) fn has_pending_managed_metadata_retarget(&self) -> bool {
        !self.pending_managed_metadata_retargets.is_empty()
    }

    pub(crate) fn register_pending_missing_track_relocation(&mut self, track_id: TrackId) {
        *self
            .pending_missing_track_relocations
            .entry(track_id)
            .or_default() += 1;
    }

    fn finish_pending_missing_track_relocation(&mut self, track_id: TrackId) {
        let Some(count) = self.pending_missing_track_relocations.get_mut(&track_id) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            self.pending_missing_track_relocations.remove(&track_id);
        }
    }

    pub(crate) fn has_pending_missing_track_relocation(&self) -> bool {
        !self.pending_missing_track_relocations.is_empty()
    }

    pub(crate) fn dismiss_all_metadata_write_warnings(&mut self, track_id: TrackId) {
        self.dismiss_ordinary_metadata_write_warning(track_id);
        self.dismiss_managed_metadata_retarget_warning(track_id);
    }

    fn dismiss_managed_metadata_retarget_warning(&mut self, track_id: TrackId) {
        if let Some(id) = self
            .managed_metadata_retarget_notification_ids
            .remove(&track_id)
        {
            self.dismiss_notification(id);
        }
    }

    fn dismiss_ordinary_metadata_write_warning(&mut self, track_id: TrackId) {
        self.metadata_write_failed_track_ids.remove(&track_id);
        if self.metadata_write_failed_track_ids.is_empty()
            && let Some(id) = self.metadata_write_notification_id.take()
        {
            self.dismiss_notification(id);
        }
    }

    fn push_metadata_write_warning(&mut self, track_id: TrackId) {
        self.metadata_write_failed_track_ids.insert(track_id);
        if self.metadata_write_notification_id.is_some() {
            return;
        }
        let id = self.push_persistent_notification(
            NotificationCategory::MetadataWrite,
            NotificationSeverity::Error,
            notifications::metadata_write_retry_text(),
            false,
        );
        self.metadata_write_notification_id = Some(id);
    }

    fn push_or_update_managed_metadata_retarget_warning(
        &mut self,
        track_id: TrackId,
        body: String,
    ) {
        if let Some(id) = self
            .managed_metadata_retarget_notification_ids
            .get(&track_id)
        {
            self.update_notification_body(*id, body);
        } else {
            let id = self.push_persistent_notification(
                NotificationCategory::MetadataWrite,
                NotificationSeverity::Error,
                body,
                false,
            );
            self.managed_metadata_retarget_notification_ids
                .insert(track_id, id);
        }
    }

    /// Install a networked metadata service. The service is consumed
    /// by the candidate fetcher and the online scheduler. Calling this
    /// without also calling [`Self::start_candidate_fetcher`] simply stores
    /// the handle; submissions return
    /// [`ApplicationRuntimeError::OnlineRetrievalUnavailable`] until
    /// the worker is started.
    pub fn set_remote_metadata_service(&mut self, service: Arc<dyn RemoteMetadataService>) {
        self.remote_metadata_service = Some(service);
    }

    pub fn remote_metadata_service(&self) -> Option<Arc<dyn RemoteMetadataService>> {
        self.remote_metadata_service.clone()
    }

    /// Spin up the candidate-fetcher worker against the previously
    /// installed remote metadata service. Returns
    /// [`ApplicationRuntimeError::OnlineRetrievalUnavailable`] if no
    /// service has been set — that state is legitimate (a build
    /// without a remote service still has to start).
    pub fn start_candidate_fetcher(&mut self) -> ApplicationRuntimeResult<()> {
        let service = self
            .remote_metadata_service
            .clone()
            .ok_or(ApplicationRuntimeError::OnlineRetrievalUnavailable)?;
        self.candidate_fetcher = Some(candidate_fetcher::CandidateFetcher::start(service));
        Ok(())
    }

    /// Register the sink that receives per-fetch outcomes. The UI
    /// layer typically holds the matching receiver and consumes from
    /// the GTK main loop, dispatching `SetArtwork` for successful
    /// outcomes and surfacing a status-bar message otherwise.
    pub fn set_artwork_fetch_result_sink(
        &mut self,
        sink: async_channel::Sender<ArtworkFetchResult>,
    ) {
        self.artwork_fetch_result_sink = Some(sink);
    }

    /// Drop the fetcher's sender and join its worker. Safe at app
    /// shutdown; idempotent across multiple calls.
    pub fn shutdown_candidate_fetcher(&mut self) {
        if let Some(fetcher) = self.candidate_fetcher.take() {
            fetcher.shutdown();
        }
    }

    /// Spin up the background analysis scheduler against the previously
    /// installed [`LibraryStore`]. The scheduler observes the current
    /// `AnalysisSettings` (`bpm` / `key` / `audio` tickboxes) and
    /// the library root; toggling either through the settings command
    /// path automatically propagates to the worker. Returns
    /// [`ApplicationRuntimeError::LibraryServicesUnavailable`] if no
    /// library store has been set yet.
    pub fn start_analysis_scheduler(&mut self) -> ApplicationRuntimeResult<()> {
        if self.analysis_scheduler.is_some() {
            return Ok(());
        }
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;

        // Production analyzer: compose a `sustain_analysis::Analyzer`
        // per track and call only the band methods the capability mask
        // selects, so a track scheduled with `bpm: true, key: false,
        // audio: false` never pays for chroma extraction or the
        // full-track decode. Tests substitute a stub via
        // `analysis_scheduler::AnalysisScheduler::start` directly.
        let analyzer: analysis_scheduler::AnalyzerFn =
            Arc::new(|path, capabilities, options, duration| {
                // A band that cannot open or decode the file answers
                // `Err`, which `?` hands to the supervisor, so an
                // undecodable track is recorded as a failed attempt
                // rather than an analysed track with nothing found.
                let analyzer =
                    sustain_analysis::Analyzer::new(path.to_path_buf(), options, duration);

                // The waveform and the perceptual acoustic features come
                // off one decode (the analyzer caches the samples), gated
                // by the single `audio` capability. Decode that larger
                // region FIRST so the BPM/key window below is sliced from
                // its centre rather than decoded again. Long tracks have
                // no waveform — a whole-track decode of a multi-hour file
                // is gigabytes of working set for what, at that length, is
                // a coarse smear; their acoustics come from a centered
                // sample instead, and their Pioneer export carries no
                // waveform (#291).
                let (waveform, acoustics) = if capabilities.audio {
                    (analyzer.waveform()?, analyzer.acoustics()?)
                } else {
                    (None, None)
                };
                // The tempo and beat grid read the whole track (on long
                // tracks, the centered window), reusing the audio pass's
                // decode when it ran; key reads the centered window, sliced
                // from whichever region is already decoded. With the
                // `audio ⇒ bpm ∧ key` settings invariant, an `audio` run
                // always arrives here with both requested too.
                let tempo = if capabilities.bpm {
                    analyzer.tempo()?
                } else {
                    None
                };
                let key = if capabilities.key {
                    analyzer.key()?
                } else {
                    None
                };
                let (waveform_preview, waveform_detail) = match waveform {
                    Some(tiers) => (tiers.preview, tiers.detail),
                    None => (
                        sustain_analysis::WaveformSegments::empty(),
                        sustain_analysis::WaveformSegments::empty(),
                    ),
                };
                Ok(sustain_analysis::TrackAnalysis {
                    bpm: tempo.map(|tempo| tempo.bpm),
                    key,
                    beat_grid: tempo.and_then(|tempo| tempo.beat_grid),
                    waveform_preview,
                    waveform_detail,
                    acoustics,
                })
            });
        let clock: analysis_scheduler::UnixClockFn = Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0)
        });

        // Marshal progress events from the worker thread onto whatever
        // sink the UI installed via `set_analysis_progress_sink`. If no
        // sink is installed, drop silently — the worker keeps doing
        // useful work even if the UI does not surface its progress.
        let progress_sink = self.analysis_progress_sink.clone();
        let progress: analysis_scheduler::ProgressSink = Arc::new(move |progress| {
            if let Some(sender) = &progress_sink {
                // try_send so a slow consumer cannot back-pressure the
                // worker thread. Dropping a Tick is fine — the next
                // Tick or Idle carries the same running totals.
                let _ = sender.try_send(progress);
            }
        });

        let track_updated =
            self.track_updated_sink
                .clone()
                .map(|sender| -> analysis_scheduler::TrackUpdatedSink {
                    // Analysis persists the track's waveform, beat grid
                    // and acoustics along with any BPM or key it fills,
                    // and a failed attempt voids the earlier ones.
                    Arc::new(move |track_id| {
                        let _ = sender.try_send(TrackUpdated {
                            track_id,
                            analysis: true,
                        });
                    })
                });

        let scheduler = analysis_scheduler::AnalysisScheduler::start(
            analysis_scheduler::AnalysisSchedulerConfig {
                analyzer,
                progress,
                track_updated,
                clock,
                library_store,
                initial_settings: self.settings.analysis,
                initial_resource_usage: self.settings.background_jobs.resource_usage,
                processor_count: priority::available_processors(),
                library_path: self.library_root.clone(),
                analyzer_versions: sustain_analysis::ANALYZER_VERSIONS,
                initial_held_back_by_battery: self.analysis_held_back_by_battery(),
            },
        );
        self.analysis_scheduler = Some(scheduler);
        Ok(())
    }

    /// Register the async-channel sink that receives
    /// [`AnalysisProgress`] events. The UI typically holds the
    /// matching receiver and forwards each event into
    /// [`Self::apply_analysis_progress`] from the GTK main loop.
    pub fn set_analysis_progress_sink(
        &mut self,
        sink: async_channel::Sender<analysis_scheduler::SchedulerProgress>,
    ) {
        self.analysis_progress_sink = Some(sink);
    }

    /// Drop the scheduler's sender and join its worker. Safe at app
    /// shutdown; idempotent across calls.
    pub fn shutdown_analysis_scheduler(&mut self) {
        if let Some(id) = self.analysis_notification_id.take() {
            self.dismiss_notification(id);
        }
        if let Some(id) = self.analysis_persistence_error_id.take() {
            self.dismiss_notification(id);
        }
        self.dismiss_analysis_paused_on_battery();
        if let Some(scheduler) = self.analysis_scheduler.take() {
            scheduler.shutdown();
        }
    }

    /// Apply an [`AnalysisProgress`] event to the notification center.
    /// Called from the UI loop after receiving an event from the sink
    /// installed by [`Self::set_analysis_progress_sink`] — the
    /// scheduler runs on its own thread, so the runtime cannot push
    /// notifications synchronously from inside the worker.
    pub fn apply_analysis_progress(&mut self, progress: analysis_scheduler::SchedulerProgress) {
        match progress {
            analysis_scheduler::SchedulerProgress::Tick {
                completed,
                failed,
                total,
            } => {
                // A Tick means the scheduler is making durable progress
                // again; clear any prior persistence-error banner.
                if let Some(id) = self.analysis_persistence_error_id.take() {
                    self.dismiss_notification(id);
                }
                self.dismiss_analysis_paused_on_battery();
                let body = notifications::analysis_background_running_text(
                    completed.saturating_add(failed),
                    total,
                );
                if let Some(existing) = self.analysis_notification_id {
                    self.update_notification_body(existing, body);
                } else {
                    let id = self.push_persistent_notification(
                        NotificationCategory::AnalysisBackground,
                        NotificationSeverity::Info,
                        body,
                        false,
                    );
                    self.analysis_notification_id = Some(id);
                }
            }
            analysis_scheduler::SchedulerProgress::PersistenceError { detail } => {
                // The scheduler hit a rejected SQLite write and halted.
                // Replace the stale "analysing…" banner with a persistent,
                // cancellable error carrying the diagnostic.
                if let Some(id) = self.analysis_notification_id.take() {
                    self.dismiss_notification(id);
                }
                if let Some(id) = self.analysis_persistence_error_id.take() {
                    self.dismiss_notification(id);
                }
                self.dismiss_analysis_paused_on_battery();
                let id = self.push_persistent_notification(
                    NotificationCategory::AnalysisBackground,
                    NotificationSeverity::Error,
                    notifications::analysis_background_persistence_error_text(&detail),
                    true,
                );
                self.analysis_persistence_error_id = Some(id);
            }
            analysis_scheduler::SchedulerProgress::Idle {
                completed,
                failed,
                audio_recorded,
                paused_on_battery,
            } => {
                if let Some(id) = self.analysis_notification_id.take() {
                    self.dismiss_notification(id);
                }
                if let Some(id) = self.analysis_persistence_error_id.take() {
                    self.dismiss_notification(id);
                }
                // Emit an ephemeral summary only when there is something
                // to summarise — Idle also fires on initial start-up
                // with capabilities disabled, and we do not want a
                // ghost "Analyzed 0 tracks" toast every launch.
                if completed > 0 || failed > 0 {
                    self.push_ephemeral_notification(
                        NotificationCategory::AnalysisBackground,
                        notifications::analysis_background_outcome_severity(failed),
                        notifications::analysis_background_outcome_text(completed, failed),
                    );
                }
                // Acoustics are the only analysis output the Smart
                // Shuffle index caches, and every audio attempt the run
                // recorded replaced its track's — with new ones, or, when
                // it measured none or failed, with none. That is an
                // index-changing event, whether the run was the background
                // sweep or one the user asked for: rebuild on the
                // background worker (coalesced, milliseconds). BPM/key-only
                // runs do not touch the index, so they do not trigger one.
                if audio_recorded {
                    self.request_smart_shuffle_rebuild();
                }
                if !paused_on_battery {
                    self.dismiss_analysis_paused_on_battery();
                } else if self.analysis_paused_on_battery_id.is_none() {
                    let id = self.push_ephemeral_notification(
                        NotificationCategory::AnalysisBackground,
                        NotificationSeverity::Info,
                        notifications::analysis_paused_on_battery_text(),
                    );
                    self.analysis_paused_on_battery_id = Some(id);
                }
            }
        }
    }

    /// Say whether the computer runs on battery, which holds background
    /// analysis back until it runs on mains power again (#425), unless the
    /// settings let it run on battery (#509).
    pub fn set_on_battery(&mut self, on_battery: bool) {
        if self.on_battery == on_battery {
            return;
        }
        self.on_battery = on_battery;
        self.update_analysis_battery_hold();
    }

    fn analysis_held_back_by_battery(&self) -> bool {
        self.on_battery && !self.settings.background_jobs.analyze_on_battery
    }

    /// Tell the analysis scheduler whether the battery holds background
    /// analysis back, after the power source or the setting changed.
    fn update_analysis_battery_hold(&mut self) {
        let held_back = self.analysis_held_back_by_battery();
        if !held_back {
            self.dismiss_analysis_paused_on_battery();
        }
        if let Some(scheduler) = self.analysis_scheduler() {
            scheduler.set_held_back_by_battery(held_back);
        }
    }

    fn dismiss_analysis_paused_on_battery(&mut self) {
        if let Some(id) = self.analysis_paused_on_battery_id.take() {
            self.dismiss_notification(id);
        }
    }

    pub(crate) fn analysis_scheduler(&self) -> Option<&analysis_scheduler::AnalysisScheduler> {
        self.analysis_scheduler.as_ref()
    }

    /// Tell the background sweeps that the set of tracks they owe work
    /// may have grown: tracks joined the library, a missing track became
    /// available again, or a track's analysis was discarded or handed
    /// back to it. An idle sweep re-polls the store only when a command
    /// reaches it; events that send none of their own (a settings or
    /// library-path change does) must come through here, or their tracks
    /// wait for the next launch. No-op for a scheduler that has not been
    /// started.
    pub(crate) fn wake_background_sweeps(&self) {
        if let Some(scheduler) = self.analysis_scheduler() {
            scheduler.wake();
        }
        if let Some(scheduler) = self.online_scheduler() {
            scheduler.wake();
        }
    }

    /// Spin up the background online scheduler against the previously
    /// installed library store, metadata service, and remote service.
    /// Mirrors [`Self::start_analysis_scheduler`]: the scheduler
    /// observes the current `OnlineSettings` (`artwork` / `tags` /
    /// `lyrics` tickboxes) and library root, and toggling either
    /// through the settings command path automatically propagates to
    /// the worker. Returns
    /// [`ApplicationRuntimeError::LibraryServicesUnavailable`] if a
    /// dependency is missing.
    pub fn start_online_scheduler(&mut self) -> ApplicationRuntimeResult<()> {
        if self.online_scheduler.is_some() {
            return Ok(());
        }
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        // The online scheduler writes tag changes through the single
        // [`metadata_writer::MetadataWriter`] actor so its writes
        // serialise against UI rating clicks and metadata edits. The
        // writer must be started first; if it has not been installed
        // we surface that as a missing-service error rather than
        // silently dropping every tag write.
        let tag_writer = self
            .metadata_writer
            .as_ref()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?
            .handle();
        let remote_service = self
            .remote_metadata_service
            .clone()
            .ok_or(ApplicationRuntimeError::OnlineRetrievalUnavailable)?;

        let clock: online_scheduler::UnixClockFn = Arc::new(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0)
        });

        let progress_sink = self.online_progress_sink.clone();
        let progress: online_scheduler::ProgressSink = Arc::new(move |progress| {
            if let Some(sender) = &progress_sink {
                let _ = sender.try_send(progress);
            }
        });
        let track_updated =
            self.track_updated_sink
                .clone()
                .map(|sender| -> online_scheduler::TrackUpdatedSink {
                    Arc::new(move |track_id| {
                        let _ = sender.try_send(TrackUpdated {
                            track_id,
                            analysis: false,
                        });
                    })
                });

        let scheduler =
            online_scheduler::OnlineScheduler::start(online_scheduler::OnlineSchedulerConfig {
                remote_service,
                tag_writer,
                library_store,
                progress,
                track_updated,
                clock,
                initial_settings: self.settings.online,
                library_path: self.library_root.clone(),
                provider_version: ONLINE_PROVIDER_VERSION,
            });
        self.online_scheduler = Some(scheduler);
        Ok(())
    }

    /// Register the async-channel sink that receives [`OnlineProgress`]
    /// events. The UI typically holds the matching receiver and
    /// forwards each event into [`Self::apply_online_progress`] from
    /// the GTK main loop.
    pub fn set_online_progress_sink(
        &mut self,
        sink: async_channel::Sender<online_scheduler::SchedulerProgress>,
    ) {
        self.online_progress_sink = Some(sink);
    }

    /// Drop the scheduler's sender and join its worker. Safe at app
    /// shutdown; idempotent across calls.
    pub fn shutdown_online_scheduler(&mut self) {
        if let Some(id) = self.online_notification_id.take() {
            self.dismiss_notification(id);
        }
        if let Some(id) = self.online_persistence_error_id.take() {
            self.dismiss_notification(id);
        }
        if let Some(scheduler) = self.online_scheduler.take() {
            scheduler.shutdown();
        }
    }

    /// Apply an [`OnlineProgress`] event to the notification center.
    /// Symmetric to [`Self::apply_analysis_progress`].
    pub fn apply_online_progress(&mut self, progress: online_scheduler::SchedulerProgress) {
        match progress {
            online_scheduler::SchedulerProgress::Tick {
                completed,
                failed: _,
                remaining,
            } => {
                if let Some(id) = self.online_persistence_error_id.take() {
                    self.dismiss_notification(id);
                }
                let body = notifications::online_background_running_text(completed, remaining);
                if let Some(existing) = self.online_notification_id {
                    self.update_notification_body(existing, body);
                } else {
                    let id = self.push_persistent_notification(
                        NotificationCategory::OnlineBackground,
                        NotificationSeverity::Info,
                        body,
                        false,
                    );
                    self.online_notification_id = Some(id);
                }
            }
            online_scheduler::SchedulerProgress::PersistenceError { detail } => {
                if let Some(id) = self.online_notification_id.take() {
                    self.dismiss_notification(id);
                }
                if let Some(id) = self.online_persistence_error_id.take() {
                    self.dismiss_notification(id);
                }
                let id = self.push_persistent_notification(
                    NotificationCategory::OnlineBackground,
                    NotificationSeverity::Error,
                    notifications::online_background_persistence_error_text(&detail),
                    true,
                );
                self.online_persistence_error_id = Some(id);
            }
            online_scheduler::SchedulerProgress::Idle {
                completed,
                found,
                failed,
            } => {
                if let Some(id) = self.online_notification_id.take() {
                    self.dismiss_notification(id);
                }
                if let Some(id) = self.online_persistence_error_id.take() {
                    self.dismiss_notification(id);
                }
                if completed > 0 || failed > 0 {
                    self.push_ephemeral_notification(
                        NotificationCategory::OnlineBackground,
                        NotificationSeverity::Info,
                        notifications::online_background_outcome_text(
                            found,
                            completed.saturating_sub(found),
                            failed,
                        ),
                    );
                }
            }
        }
    }

    /// Whether the online retrieval scheduler is actively processing
    /// right now (a batch is in flight). Tracks the same signal the
    /// persistent "Retrieving…" notification uses: it is set while
    /// progress ticks arrive and cleared on Idle. The Retrieve
    /// context-menu entries key their sensitivity off this — a manual
    /// retrieval is offered whenever the process is idle, regardless of
    /// the background toggle (a sweep months ago does not block a fresh
    /// manual run), and suppressed only while a run is in flight
    /// (issue #61).
    pub fn is_online_retrieval_running(&self) -> bool {
        self.online_notification_id.is_some()
    }

    pub(crate) fn online_scheduler(&self) -> Option<&online_scheduler::OnlineScheduler> {
        self.online_scheduler.as_ref()
    }

    pub(crate) fn candidate_fetcher(&self) -> Option<&candidate_fetcher::CandidateFetcher> {
        self.candidate_fetcher.as_ref()
    }

    pub(crate) fn artwork_fetch_result_sink(
        &self,
    ) -> Option<async_channel::Sender<ArtworkFetchResult>> {
        self.artwork_fetch_result_sink.clone()
    }

    pub(crate) fn metadata_writer(&self) -> Option<&metadata_writer::MetadataWriter> {
        self.metadata_writer.as_ref()
    }

    pub fn settings(&self) -> &UserSettings {
        &self.settings
    }

    /// The configured library folder by its real path, or `None` when none
    /// is configured.
    pub(crate) fn library_root(&self) -> Option<&Path> {
        self.library_root.as_deref()
    }

    pub fn metadata_service(&self) -> Option<Arc<dyn MetadataService>> {
        self.metadata_service.clone()
    }

    pub fn library_tracks(&self) -> &[Track] {
        &self.library_tracks
    }

    /// Every distinct, non-empty genre currently in the library, in sort
    /// order. Feeds the Song Info genre field's autocomplete so the user
    /// reuses an existing spelling instead of coining a near-duplicate
    /// ("Hip-Hop" vs "Hip Hop") that would split listening stats and
    /// smart-playlist membership (#160). A genre the library spells
    /// several ways ("Deep House", "Deep house") is offered once, under
    /// the spelling most tracks use. Derived from the in-memory library
    /// so it reflects edits made this session without a DB round-trip.
    pub fn distinct_genres(&self) -> Vec<String> {
        let genres = self
            .library_tracks
            .iter()
            .filter_map(|track| track.metadata.genre.as_deref())
            .map(str::trim)
            .filter(|genre| !genre.is_empty());
        owned(Spellings::of(genres).distinct())
    }

    /// Every distinct, non-empty track artist currently in the library,
    /// in sort order. Feeds the device-sync artist checklist so the
    /// selection reflects the authoritative SQLite library state. An
    /// artist the library spells several ways ("Daft Punk", "DAFT PUNK")
    /// is listed once, under the spelling most tracks use; ticking it
    /// selects the tracks of every spelling.
    pub fn distinct_artists(&self) -> Vec<String> {
        let artists = self.library_tracks.iter().filter_map(track_artist_name);
        owned(Spellings::of(artists).distinct())
    }

    /// Look up a single in-memory library track by id. `library_tracks` is
    /// maintained sorted by id, so this is an O(log n) binary search — the
    /// keyed path for per-track UI refreshes that must not rescan the whole
    /// library.
    pub fn library_track(&self, track_id: TrackId) -> Option<&Track> {
        self.library_track_index(track_id)
            .map(|index| &self.library_tracks[index])
    }

    /// Where `track_id` sits in `library_tracks`, found the way
    /// [`Self::library_track`] finds it.
    fn library_track_index(&self, track_id: TrackId) -> Option<usize> {
        self.library_tracks
            .binary_search_by_key(&track_id, |track| track.id)
            .ok()
    }

    /// Test a library track against an already-normalized query (see
    /// [`normalize_query`]) using the precomputed search index — no
    /// per-track field cloning or re-lowercasing. The caller normalizes the
    /// query once and reuses it across the whole library.
    pub fn search_matches(&self, track_id: TrackId, normalized_query: &str) -> bool {
        self.search_index.matches(track_id, normalized_query)
    }

    /// Replace one in-place library track, keep its search document in
    /// lockstep and record what changed for the views. The single write
    /// path for per-track in-memory updates, so neither the index nor the
    /// views can silently drift from `library_tracks`.
    fn store_library_track(&mut self, index: usize, track: Track) {
        let change = TrackChange::fields(TrackFields::between(&self.library_tracks[index], &track));
        self.search_index.insert(&track);
        let track_id = track.id;
        self.library_tracks[index] = track;
        self.record_track_change(track_id, change);
    }

    /// Add `tracks`, committed to the store, keeping `library_tracks`
    /// sorted by id, and record them for the views. A track the library
    /// holds already was read back from the store after it was committed —
    /// a background worker can find a track and announce a change to it
    /// before the task that added it reports — so the version held is the
    /// newer one and stays.
    fn insert_library_tracks(&mut self, tracks: Vec<Track>) {
        let mut joined = tracks
            .into_iter()
            .filter(|track| self.library_track_index(track.id).is_none())
            .collect::<Vec<_>>();
        joined.sort_by_key(|track| track.id);
        joined.dedup_by_key(|track| track.id);
        for track in &joined {
            self.search_index.insert(track);
        }
        let track_ids = joined.iter().map(|track| track.id).collect::<Vec<_>>();
        self.library_tracks.extend(joined);
        self.library_tracks.sort_by_key(|track| track.id);
        for track_id in track_ids {
            self.record_track_change(track_id, TrackChange::EVERYTHING);
        }
    }

    /// Drop `removed`, deleted from the store, from the library and from
    /// the playlists that list them, as the deletion cascades in the
    /// store: the entries that stay keep their positions. Record it for
    /// the views.
    fn remove_library_tracks(&mut self, removed: &HashSet<TrackId>) {
        self.library_tracks
            .retain(|track| !removed.contains(&track.id));
        for track_id in removed {
            self.search_index.remove(*track_id);
            self.record_track_change(*track_id, TrackChange::EVERYTHING);
        }
        let mut playlists = self.playlists.clone();
        for playlist in &mut playlists {
            playlist
                .entries
                .retain(|entry| !removed.contains(&entry.track_id));
        }
        self.adopt_playlists(playlists);
        self.forget_playback_options_of_removed_tracks();
    }

    /// Adopt `tracks`, sorted by id, as the whole library: rebuild the
    /// search index and record every track that joined, left or changed.
    /// Hydration does not come through here: the views are built from the
    /// library it loads.
    /// A reloaded snapshot can carry writes no one announced to the
    /// runtime — a background result committed before the snapshot was
    /// read reads back unchanged afterwards — so only comparing the two
    /// versions publishes them.
    fn adopt_library_tracks(&mut self, tracks: Vec<Track>) {
        let previous = std::mem::replace(&mut self.library_tracks, tracks);
        self.rebuild_search_index();
        let changes = library_changes::library_track_changes(&previous, &self.library_tracks);
        for (track_id, change) in changes {
            self.record_track_change(track_id, change);
        }
        self.forget_playback_options_of_removed_tracks();
    }

    /// Adopt `playlists` as the regular playlists, recording each whose
    /// entries differ for the views. A playlist that appears or goes
    /// counts as one whose entries were none.
    fn adopt_playlists(&mut self, playlists: Vec<Playlist>) {
        let previous = std::mem::replace(&mut self.playlists, playlists);
        let changed = library_changes::playlists_with_changed_entries(&previous, &self.playlists);
        for playlist_id in changed {
            self.record_playlist_entries_change(playlist_id);
        }
    }

    /// Rebuild the whole search index after a wholesale `library_tracks`
    /// change (scan, import, consolidation, availability reconciliation).
    fn rebuild_search_index(&mut self) {
        self.search_index.rebuild(&self.library_tracks);
    }

    pub fn playlists(&self) -> &[Playlist] {
        &self.playlists
    }

    pub fn playlist_folders(&self) -> &[PlaylistFolder] {
        &self.playlist_folders
    }

    pub fn smart_playlists(&self) -> &[SmartPlaylist] {
        &self.smart_playlists
    }

    /// The folders, playlists, and smart playlists as the user arranged
    /// them.
    pub fn playlist_tree(&self) -> PlaylistTree {
        PlaylistTree::new(
            &self.playlist_folders,
            &self.playlists,
            &self.smart_playlists,
        )
    }

    pub fn last_scan_library_path(&self) -> Option<&Path> {
        self.last_scan_library_path.as_deref()
    }

    pub fn last_scan_summary(&self) -> Option<&LibraryScanSummary> {
        self.last_scan_summary.as_ref()
    }

    pub fn last_scan_failures(&self) -> &[ScanFailure] {
        &self.last_scan_failures
    }

    pub fn last_library_import_summary(&self) -> Option<&LibraryImportSummary> {
        self.last_library_import_summary.as_ref()
    }

    pub fn last_library_consolidation_summary(&self) -> Option<&LibraryConsolidationSummary> {
        self.last_library_consolidation_summary.as_ref()
    }

    pub fn background_task_status(&self) -> BackgroundTaskStatus {
        self.library_task.status()
    }

    /// Announce the library task `kind` and hand it the slot. Refused while
    /// another task runs, before anything is announced, so a refused start
    /// leaves no notification behind. `cancellation` is the token the
    /// worker polls, `None` for a task that cannot stop part-way.
    pub(crate) fn start_library_task(
        &mut self,
        kind: library_task::LibraryTaskKind,
        category: NotificationCategory,
        body: String,
        cancellation: Option<Arc<AtomicBool>>,
    ) -> ApplicationRuntimeResult<()> {
        if self.library_task.is_occupied() {
            return Err(ApplicationRuntimeError::BackgroundTaskRunning);
        }
        let notification_id = self.push_persistent_notification(
            category,
            NotificationSeverity::Info,
            body,
            cancellation.is_some(),
        );
        self.library_task
            .occupy(kind, notification_id, cancellation)
            .inspect_err(|_| self.notifications.dismiss(notification_id))?;
        self.fire_library_task_observer();
        Ok(())
    }

    /// Release the slot the task `kind` holds and dismiss its notification.
    /// Nothing happens when `kind` is not the running task.
    pub(crate) fn finish_library_task(&mut self, kind: library_task::LibraryTaskKind) {
        if let Some(id) = self.library_task.finish(kind) {
            self.dismiss_notification(id);
            self.fire_library_task_observer();
        }
    }

    /// Install the observer fired whenever a library task starts or ends.
    /// Pair it with [`Self::clear_library_task_observer`] when the view
    /// that installed it goes away. Same re-entrancy contract as the
    /// other observers.
    pub fn set_library_task_observer(&mut self, observer: LibraryTaskObserver) {
        self.library_task_observer = Some(observer);
    }

    /// Drop the observer installed by [`Self::set_library_task_observer`].
    pub fn clear_library_task_observer(&mut self) {
        self.library_task_observer = None;
    }

    fn fire_library_task_observer(&self) {
        if let Some(observer) = &self.library_task_observer {
            observer();
        }
    }

    /// Replace the running task's progress text, while `kind` runs.
    pub(crate) fn update_library_task_progress(
        &mut self,
        kind: library_task::LibraryTaskKind,
        body: String,
    ) {
        if let Some(id) = self.library_task.notification(kind) {
            self.update_notification_body(id, body);
        }
    }

    // Asks whichever library task is running to stop, if it can; the
    // slot stays occupied until its result arrives. Idempotent: calling
    // this with no task running is a no-op, as is calling it twice while
    // one is winding down. Also pokes the notification observer so the
    // lane can repaint the running notification's label as
    // "Cancelling..." without waiting for the next worker poll tick.
    pub fn request_background_task_cancellation(&self) {
        self.library_task.request_cancellation();
        // A device sync runs on its own worker (not part of the
        // mutually-exclusive library-task set), so cancel it here too:
        // this is the method the status-bar Cancel button invokes, and
        // the device-sync notification it may be cancelling is
        // cancellable. The flag is reset when the next sync starts, so
        // a stale request can never abort a future sync.
        self.device_sync_scheduler.request_cancellation();
        self.notify_notification_observer();
    }

    // True while a cancellation request has been issued but the
    // background task has not yet reported back with its final status.
    // UI surfaces use this to flip the status label to "Cancelling..."
    // so the user sees their click was received.
    pub fn background_task_cancellation_requested(&self) -> bool {
        self.library_task.cancellation_requested()
            // The device sync worker is not part of the mutually-exclusive
            // library-task set and tracks its own cancel flag, so consult
            // it directly — otherwise the lane never shows "Cancelling..."
            // after the user cancels a running sync.
            || self.device_sync_scheduler.is_cancelling()
    }

    /// Read-only view onto the notification surface for renderers.
    pub fn notifications(&self) -> &NotificationCenter {
        &self.notifications
    }

    /// Install the observer that the runtime fires after every
    /// notification mutation. The observer must not synchronously
    /// reach back into the runtime — it runs while a mutable borrow
    /// is held — so implementations should defer their work onto the
    /// main loop (e.g. `glib::idle_add_local_once`).
    pub fn set_notification_observer(&mut self, observer: NotificationObserver) {
        self.notification_observer = Some(observer);
    }

    pub fn push_persistent_notification(
        &mut self,
        category: NotificationCategory,
        severity: NotificationSeverity,
        body: String,
        cancellable: bool,
    ) -> NotificationId {
        let id = self
            .notifications
            .push_persistent(category, severity, body, cancellable);
        self.notify_notification_observer();
        id
    }

    pub fn push_ephemeral_notification(
        &mut self,
        category: NotificationCategory,
        severity: NotificationSeverity,
        body: String,
    ) -> NotificationId {
        let id = self.notifications.push_ephemeral(category, severity, body);
        self.notify_notification_observer();
        id
    }

    /// [`Self::push_ephemeral_notification`] for an outcome offering
    /// `action`.
    pub fn push_actionable_ephemeral_notification(
        &mut self,
        category: NotificationCategory,
        severity: NotificationSeverity,
        body: String,
        action: NotificationAction,
    ) -> NotificationId {
        let id = self
            .notifications
            .push_actionable_ephemeral(category, severity, body, action);
        self.notify_notification_observer();
        id
    }

    pub fn dismiss_notification(&mut self, id: NotificationId) {
        self.notifications.dismiss(id);
        self.notify_notification_observer();
    }

    /// Replace the body text of an existing notification in place,
    /// firing the observer so the lane re-renders without animating
    /// through a dismiss+repush.
    pub fn update_notification_body(&mut self, id: NotificationId, body: String) {
        if self.notifications.update_body(id, body) {
            self.notify_notification_observer();
        }
    }

    /// Pop the displayed ephemeral `id`, if it still is the one
    /// displayed. Called by the widget when its display timer has
    /// elapsed; the widget then renders the next head (or falls back to
    /// the persistent stack).
    pub fn expire_ephemeral_notification(&mut self, id: NotificationId) -> Option<Notification> {
        let expired = self.notifications.expire_ephemeral(id);
        if expired.is_some() {
            self.notify_notification_observer();
        }
        expired
    }

    fn notify_notification_observer(&self) {
        if let Some(observer) = &self.notification_observer {
            observer();
        }
    }

    /// Install the channel sender background workers use to announce
    /// that a single track's persisted state has changed under us
    /// (analysis filled BPM, online lyrics/tags wrote a row, etc.).
    /// The UI shell holds the matching receiver and forwards each id
    /// into [`Self::apply_track_updated`] on the main loop.
    pub fn set_track_updated_sink(&mut self, sink: async_channel::Sender<TrackUpdated>) {
        self.track_updated_sink = Some(sink);
    }

    /// Install the observer fired when committed library changes start
    /// waiting for [`Self::take_library_changes`]. Fires at once when
    /// changes already wait, so none recorded before the install is
    /// stranded. The observer must not synchronously re-enter the
    /// runtime — same contract as [`Self::set_notification_observer`].
    pub fn set_library_changes_observer(&mut self, observer: LibraryChangesObserver) {
        if !self.library_changes.is_empty() {
            observer();
        }
        self.library_changes_observer = Some(observer);
    }

    /// Every committed library change recorded since the last take, merged
    /// per track.
    pub fn take_library_changes(&mut self) -> LibraryChanges {
        self.library_changes.take()
    }

    /// Record what a committed write changed about `track_id`, waking
    /// the observer when the change is the first one waiting.
    fn record_track_change(&mut self, track_id: TrackId, change: TrackChange) {
        if self.library_changes.record_track(track_id, change) {
            self.wake_library_changes_observer();
        }
    }

    /// Record that a committed write changed the entries of `playlist_id`.
    fn record_playlist_entries_change(&mut self, playlist_id: PlaylistId) {
        if self.library_changes.record_playlist_entries(playlist_id) {
            self.wake_library_changes_observer();
        }
    }

    fn wake_library_changes_observer(&self) {
        if let Some(observer) = &self.library_changes_observer {
            observer();
        }
    }

    /// Install the observer fired whenever Smart Shuffle's state
    /// changes — a training run starts, completes, or a previously
    /// persisted model is adopted. The Shuffle preferences tab
    /// installs this on open so its captions stay live; it must
    /// pair with [`Self::clear_smart_shuffle_state_observer`] on
    /// close. Same re-entrancy contract as the other observers.
    pub fn set_smart_shuffle_state_observer(&mut self, observer: SmartShuffleStateObserver) {
        self.smart_shuffle_state_observer = Some(observer);
    }

    /// Drop the observer installed by
    /// [`Self::set_smart_shuffle_state_observer`]. Called by the
    /// Shuffle preferences tab when its window closes so the closure
    /// (and any widgets it captures) can be dropped.
    pub fn clear_smart_shuffle_state_observer(&mut self) {
        self.smart_shuffle_state_observer = None;
    }

    fn fire_smart_shuffle_state_observer(&self) {
        if let Some(observer) = &self.smart_shuffle_state_observer {
            observer();
        }
    }

    /// Reload the announced track from the library store, replace its
    /// entry in `library_tracks` (preserving sort order: the vec is
    /// kept sorted by id and we never reorder), and record what changed
    /// for the views. No-op when the track has vanished from the store
    /// between push and drain — the next reload of the whole library
    /// publishes the deletion. A failed read keeps the track for a
    /// retry, announced again on the track-updated sink after a
    /// backoff, and shows a notification until every such track has
    /// been read back.
    pub fn apply_track_updated(&mut self, update: TrackUpdated) {
        let TrackUpdated { track_id, analysis } = update;
        let Some(store) = self.library_store.as_deref() else {
            return;
        };
        // One keyed SQLite lookup, not a full-library decode. A 10k-track
        // analysis sweep emits one event per persisted per-track update;
        // re-reading and scanning every row here would be ~O(n^2) decodes
        // on the GTK thread.
        let refreshed = match store.track(track_id) {
            Ok(Some(track)) => track,
            Ok(None) => {
                self.track_reconciled(track_id);
                return;
            }
            Err(error) => {
                self.track_reconciliation_failed(update, &error);
                return;
            }
        };
        // A failed earlier read of the track may have been announced as an
        // analysis change this announcement does not repeat.
        let analysis = self.track_reconciled(track_id) || analysis;
        match self.library_track_index(track_id) {
            Some(index) => self.store_library_track(index, refreshed),
            // Track became visible to the store between the original load
            // and now.
            None => self.insert_library_tracks(vec![refreshed]),
        }
        // Reading the track back cannot reveal its analysis.
        if analysis {
            self.record_track_change(track_id, TrackChange::analysis());
        }
    }

    fn track_reconciliation_failed(&mut self, update: TrackUpdated, error: &StoreError) {
        let track_id = update.track_id;
        let sink = self.track_updated_sink.as_ref();
        if self.track_reconciliation.read_failed(update, sink) {
            eprintln!(
                "Sustain: could not read track {} back from the library database: {error:?}",
                track_id.get()
            );
        }
        if self.track_reconciliation.notification().is_none() {
            let id = self.push_persistent_notification(
                NotificationCategory::TrackReconciliation,
                NotificationSeverity::Warning,
                notifications::track_reconciliation_retry_text(),
                false,
            );
            self.track_reconciliation.set_notification(Some(id));
        }
    }

    /// Forget `track_id` as unresolved. Returns whether a failed
    /// announcement of it said its analysis changed.
    fn track_reconciled(&mut self, track_id: TrackId) -> bool {
        let resolved = self.track_reconciliation.resolved(track_id);
        if resolved.settled
            && let Some(id) = self.track_reconciliation.notification()
        {
            self.track_reconciliation.set_notification(None);
            self.dismiss_notification(id);
        }
        resolved.analysis
    }

    pub fn playback_state(&self) -> PlaybackState {
        self.playback_service
            .as_deref()
            .map(PlaybackService::state)
            .unwrap_or_default()
    }

    pub fn set_playback_event_callback(&self, callback: PlaybackEventCallback) {
        if let Some(service) = self.playback_service.as_deref() {
            service.set_on_event(callback);
        }
    }

    pub fn playback_options(&self) -> PlaybackOptions {
        self.playback_queue.options()
    }

    pub fn playback_queue_current_track_id(&self) -> Option<PlayableId> {
        self.playback_queue.current_track_id()
    }

    pub fn playback_queue_next_track_id(&self) -> Option<PlayableId> {
        self.playback_queue.next_track_id()
    }

    pub fn playback_queue_uses_lazy_continuation(&self) -> bool {
        self.playback_queue.uses_lazy_continuation()
    }

    /// Bounded projection for the queue popover: every explicitly curated
    /// Up Next entry, followed by at most `continuation_limit` tracks from
    /// the source playthrough. A library queue may hold 10,000 tracks
    /// internally without ever becoming a 10,000-row GTK model.
    pub fn playback_queue_upcoming_preview(
        &self,
        continuation_limit: usize,
    ) -> Vec<PlaybackQueueEntry> {
        self.playback_queue.upcoming_preview(continuation_limit)
    }

    /// The tracks behind the current one in the queue, nearest first, at
    /// most `limit`: what Previous steps back to, press after press.
    pub fn playback_queue_previous_preview(&self, limit: usize) -> Vec<PlayableId> {
        self.playback_queue.previous_preview(limit)
    }

    pub fn now_playing(&self) -> NowPlaying {
        let state = self.playback_state();
        let item = state.playable().and_then(|playable| match playable {
            PlayableId::Library(track_id) => self
                .library_track(track_id)
                .cloned()
                .map(NowPlayingItem::Library),
            PlayableId::AudioCdTrack { number } => self
                .audio_cd_track(number)
                .cloned()
                .map(NowPlayingItem::AudioCd),
        });

        NowPlaying {
            item,
            state,
            options: self.playback_queue.options(),
        }
    }

    /// Load optional time-coded lyrics for a display surface. Plain lyrics on
    /// [`TrackMetadata`] remain authoritative for whether a track has lyrics;
    /// synced lines only enrich rendering after that predicate is already true.
    pub fn load_synced_lyrics(
        &self,
        track_id: TrackId,
    ) -> ApplicationRuntimeResult<Option<SyncedLyrics>> {
        let Some(store) = self.library_store.as_deref() else {
            return Err(ApplicationRuntimeError::LibraryServicesUnavailable);
        };
        store
            .load_synced_lyrics(track_id)
            .map(|stored| stored.map(|stored| stored.lyrics))
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)
    }

    /// Load the preview waveform of a track's latest audio analysis, for
    /// a display surface. `None` when the track has none: it was never
    /// analysed, or its analysis produced no waveform.
    pub fn load_waveform_preview(
        &self,
        track_id: TrackId,
    ) -> ApplicationRuntimeResult<Option<WaveformSegments>> {
        let Some(store) = self.library_store.as_deref() else {
            return Err(ApplicationRuntimeError::LibraryServicesUnavailable);
        };
        store
            .load_waveform_preview(track_id)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)
    }

    pub fn read_artwork(&self, path: &Path) -> Option<Vec<u8>> {
        self.metadata_service
            .as_deref()
            .and_then(|service| service.read_artwork(path).ok().flatten())
    }

    pub fn absolute_track_path(&self, track: &Track) -> Option<PathBuf> {
        self.library_root()
            .map(|library_path| track.location.absolute_path(library_path))
    }

    /// Ids of the given tracks whose audio file is not a readable regular file
    /// on disk right now. Duplicate consolidation hard-links, rewrites, and
    /// removes every selected file, so a single missing one would strand the
    /// merge half-done (#126). The `is_missing` flag only reflects the last
    /// playback/scan, so a file the user never touched can be gone without it
    /// being set; this probes the filesystem directly. With no library folder
    /// configured every track counts as unreachable.
    pub fn duplicate_consolidation_missing_files(&self, tracks: &[Track]) -> Vec<TrackId> {
        let Some(library_path) = self.library_root() else {
            return tracks.iter().map(|track| track.id).collect();
        };
        tracks
            .iter()
            .filter(|track| {
                managed_library::file_ops::regular_file_identity(
                    &track.location.absolute_path(library_path),
                )
                .is_err()
            })
            .map(|track| track.id)
            .collect()
    }

    /// Persist the playback volume preference. The audio path is updated
    /// separately via `PlaybackCommand::SetVolume` (which the UI dispatches
    /// immediately for responsive feedback) — this method only writes the
    /// user setting so the choice survives a restart.
    pub fn save_playback_volume(&mut self, volume: VolumePercent) -> ApplicationRuntimeResult<()> {
        if self.settings.playback.volume == volume {
            return Ok(());
        }
        self.settings.playback.volume = volume;
        self.persist_settings_with_visible_failure()
    }

    /// Persist the current in-memory `settings` and, on failure, surface
    /// the problem through the NotificationCenter so a normal-operation
    /// save error (debounced volume drag, sidebar state) is never silently
    /// swallowed. The in-memory value already took effect; the user only
    /// needs to know it will not survive a restart. The error is still
    /// returned for callers that want to react.
    ///
    /// This is for *live* saves. The close-time UI-state save has no
    /// visible surface left (the window is tearing down) and is handled
    /// deliberately at its call site with a logged fallback instead.
    fn persist_settings_with_visible_failure(&mut self) -> ApplicationRuntimeResult<()> {
        let save_result = match self.settings_store.as_ref() {
            Some(store) => store.save_settings(self.settings.clone()),
            None => Ok(()),
        };
        if save_result.is_err() {
            self.push_ephemeral_notification(
                NotificationCategory::Settings,
                NotificationSeverity::Warning,
                runtime_error_text(&ApplicationRuntimeError::SettingsSaveFailed),
            );
            return Err(ApplicationRuntimeError::SettingsSaveFailed);
        }
        Ok(())
    }

    /// Result channel the UI shell drains on idle ticks to receive
    /// completed Smart Shuffle index rebuilds.
    pub fn smart_shuffle_rebuild_result_receiver(
        &self,
    ) -> async_channel::Receiver<SmartShuffleRebuildResult> {
        self.smart_shuffle_scheduler.result_receiver()
    }

    pub fn smart_shuffle_is_rebuilding(&self) -> bool {
        self.smart_shuffle_scheduler.is_rebuilding()
    }

    pub fn smart_shuffle_metadata(&self) -> Option<SmartShuffleIndexMetadata> {
        self.smart_shuffle_metadata
    }

    pub fn smart_shuffle_index_is_loaded(&self) -> bool {
        self.smart_shuffle_index.is_some()
    }

    /// Try to load the persisted Smart Shuffle index from the library
    /// store. Called once during runtime setup; silently discards a
    /// blob whose schema version no longer matches the current scorer
    /// so we never feed a stale-shaped index to the picker.
    pub fn load_smart_shuffle_index_from_store(&mut self) -> ApplicationRuntimeResult<()> {
        let Some(store) = self.library_store.as_ref() else {
            return Ok(());
        };
        self.smart_shuffle_index = library_hydration::load_smart_shuffle_index(store.as_ref())?;
        self.smart_shuffle_metadata = self.smart_shuffle_index.as_ref().map(index_metadata);
        Ok(())
    }

    /// Schedule a fresh Smart Shuffle index rebuild on the background
    /// worker. Returns `false` when the scheduler is already busy or
    /// there is no library to index. The result is delivered through
    /// [`Self::smart_shuffle_rebuild_result_receiver`] and applied via
    /// [`Self::apply_smart_shuffle_rebuild_result`].
    pub fn request_smart_shuffle_rebuild(&mut self) -> bool {
        // Cheap in-memory guard — no clone. With no library there is
        // nothing to index.
        if self.library_tracks.is_empty() {
            return false;
        }
        let Some(store) = self.library_store.clone() else {
            return false;
        };
        // The snapshot clone and the `load_all_acoustics` SQLite sweep
        // used to run here, on the GTK thread, allocating O(library-size)
        // and reading every acoustic row before any work left the main
        // loop (#93). They now run inside this closure on the rebuild
        // worker. The GTK side only clones an `Arc` and builds the
        // closure — bounded regardless of library size.
        let prepare: smart_shuffle_scheduler::RebuildPreparation = Box::new(move || {
            // The library snapshot is read from the store (its source of
            // truth) rather than cloned from the runtime, so no library
            // vector is duplicated on the GTK thread. A failed read
            // aborts the rebuild so a transient error never replaces a
            // good index with an empty one.
            let tracks = store.tracks().ok()?;
            if tracks.is_empty() {
                return None;
            }
            // Acoustics are the enhancement layer (§13): the index caches
            // them for the timbral terms and the loudness guard, but
            // Smart Shuffle works without them. A load error degrades
            // gracefully to a zero-coverage, metadata-only index.
            let versions = sustain_analysis::ANALYZER_VERSIONS;
            let acoustics = store.load_all_acoustics(versions).unwrap_or_default();
            Some(smart_shuffle_scheduler::RebuildInputs {
                tracks,
                acoustics,
                acoustics_analyzer_version: versions.audio,
            })
        });
        let now = self.clock.now();
        let scheduled = self.smart_shuffle_scheduler.request_rebuild(prepare, now);
        if scheduled {
            self.fire_smart_shuffle_state_observer();
        }
        scheduled
    }

    /// Apply a completed index rebuild: persist the new index's blob
    /// and adopt it in memory. The Smart Shuffle state observer is
    /// fired exactly once on the way out — the scheduler's
    /// `is_rebuilding` flag flipped from true to false, so a
    /// subscribed preferences tab must re-read its state. Rebuilds are
    /// otherwise silent (they happen on a background cadence; a toast
    /// on every daily rebuild would be noise).
    pub fn apply_smart_shuffle_rebuild_result(&mut self, result: SmartShuffleRebuildResult) {
        self.apply_smart_shuffle_rebuild_result_inner(result);
        self.fire_smart_shuffle_state_observer();
        // If a rebuild was requested while this one was in flight, the
        // library may have advanced since this index was built. Re-run
        // from the latest store state so a coalesced request never
        // leaves the index stale against a newer library version (#93).
        if self.smart_shuffle_scheduler.take_rerun_requested() {
            self.request_smart_shuffle_rebuild();
        }
    }

    fn apply_smart_shuffle_rebuild_result_inner(&mut self, result: SmartShuffleRebuildResult) {
        let index = result.index;
        let Ok(blob) = index.to_blob() else {
            self.push_ephemeral_notification(
                NotificationCategory::SmartShuffle,
                NotificationSeverity::Warning,
                gettext("Enhanced Shuffle: failed to serialise the rebuilt index."),
            );
            return;
        };
        let stored = sustain_library_store::StoredSmartShuffleIndex {
            index_blob: blob,
            schema_version: SMART_SHUFFLE_INDEX_SCHEMA_VERSION,
        };
        if let Some(store) = self.library_store.as_ref()
            && store.save_smart_shuffle_index(&stored).is_err()
        {
            self.push_ephemeral_notification(
                NotificationCategory::SmartShuffle,
                NotificationSeverity::Warning,
                gettext("Enhanced Shuffle: failed to persist the rebuilt index."),
            );
            return;
        }
        self.smart_shuffle_metadata = Some(index_metadata(&index));
        self.smart_shuffle_index = Some(index);
    }

    /// Hook invoked from the shuffle-mode command handler. When the
    /// user switches to Smart and no index exists yet, kick off a
    /// background rebuild so the picker has genre IDF to work with;
    /// until it lands the picker degrades gracefully to near-uniform
    /// picks rather than refusing to play.
    pub(crate) fn on_shuffle_mode_changed(&mut self) {
        let mode = self.playback_queue.options().shuffle_mode;
        if !matches!(mode, ShuffleMode::Smart) {
            return;
        }
        if self.smart_shuffle_index.is_some() {
            return;
        }
        if !self.smart_shuffle_scheduler.is_rebuilding() {
            self.request_smart_shuffle_rebuild();
        }
    }

    /// Mirror the current playback queue's shuffle mode into the persisted
    /// user settings. Called from the shuffle command handler so the choice
    /// survives a restart, the same way [`Self::save_playback_volume`] does.
    pub(crate) fn persist_playback_shuffle_mode(&mut self) -> ApplicationRuntimeResult<()> {
        let shuffle_mode = self.playback_queue.options().shuffle_mode;
        if self.settings.playback.shuffle_mode == shuffle_mode {
            return Ok(());
        }
        self.settings.playback.shuffle_mode = shuffle_mode;
        if let Some(store) = self.settings_store.as_ref() {
            store
                .save_settings(self.settings.clone())
                .map_err(|_| ApplicationRuntimeError::SettingsSaveFailed)?;
        }
        Ok(())
    }

    pub fn save_ui_settings(&mut self, ui: UiSettings) -> ApplicationRuntimeResult<()> {
        if self.settings.ui == ui {
            return Ok(());
        }
        self.settings.ui = ui;
        if let Some(store) = self.settings_store.as_ref() {
            store
                .save_settings(self.settings.clone())
                .map_err(|_| ApplicationRuntimeError::SettingsSaveFailed)?;
        }
        Ok(())
    }

    pub fn load_track_column_layout(
        &mut self,
        scope: TrackColumnLayoutScope,
    ) -> ApplicationRuntimeResult<Option<TrackColumnLayout>> {
        if let Some(layout) = self.track_column_layouts.borrow().get(scope) {
            return Ok(layout.into_loaded());
        }
        let Some(store) = self.library_store.as_deref() else {
            return Ok(None);
        };
        // Columns that could not be read are not "no columns saved": the
        // view falls back all the same, but the user is told why (#365).
        let Ok(layout) = store.load_track_column_layout(scope) else {
            self.push_ephemeral_notification(
                NotificationCategory::ColumnLayout,
                NotificationSeverity::Warning,
                gettext("Saved columns could not be read; default columns are shown."),
            );
            return Err(ApplicationRuntimeError::LibraryStoreFailed);
        };
        self.track_column_layouts
            .borrow_mut()
            .store(scope, layout.clone());
        Ok(layout)
    }

    /// Save `layout` as `scope`'s columns. A failure reaches the user as a
    /// notification (#365): the columns stay as set this session, but will
    /// not survive a restart.
    pub fn save_track_column_layout(
        &mut self,
        scope: TrackColumnLayoutScope,
        layout: &TrackColumnLayout,
    ) -> ApplicationRuntimeResult<()> {
        let saved = self
            .library_store
            .as_deref()
            .ok_or(StoreError::StoreUnavailable)
            .and_then(|store| store.save_track_column_layout(scope, layout));
        if saved.is_err() {
            self.push_ephemeral_notification(
                NotificationCategory::ColumnLayout,
                NotificationSeverity::Warning,
                gettext("Column changes could not be saved and will not survive a restart."),
            );
            return Err(ApplicationRuntimeError::LibraryStoreFailed);
        }
        self.track_column_layouts
            .borrow_mut()
            .store(scope, Some(layout.clone()));
        Ok(())
    }

    pub(crate) fn forget_track_column_layout(&self, scope: TrackColumnLayoutScope) {
        self.track_column_layouts.borrow_mut().forget(scope);
    }

    pub(crate) fn clear_track_column_layout_cache(&self) {
        self.track_column_layouts
            .replace(TrackColumnLayoutCache::default());
    }

    pub fn smart_playlist_matching_tracks(
        &self,
        smart_playlist_id: SmartPlaylistId,
    ) -> Vec<&Track> {
        let Some(smart_playlist) = self.smart_playlist(smart_playlist_id) else {
            return Vec::new();
        };
        matching_tracks(
            &self.library_tracks,
            &smart_playlist.rules,
            self.clock.as_ref(),
        )
    }

    /// The tracks a smart playlist selects now, and the earliest instant
    /// time passing alone can change them — a track leaving a relative
    /// date rule's window — so a view showing them knows when to look
    /// again. Both come from one reading of the clock. An unknown id
    /// selects nothing, for good.
    pub fn smart_playlist_selection(
        &self,
        smart_playlist_id: SmartPlaylistId,
    ) -> PlaylistItemSelection<'_> {
        let Some(smart_playlist) = self.smart_playlist(smart_playlist_id) else {
            return PlaylistItemSelection {
                tracks: Vec::new(),
                changes_at: None,
            };
        };
        let matcher = SmartPlaylistMatcher::new(&smart_playlist.rules, self.clock.as_ref());
        PlaylistItemSelection {
            tracks: matcher.select(&self.library_tracks),
            changes_at: matcher.selection_changes_at(&self.library_tracks),
        }
    }

    /// The tracks a folder lists: those of every playlist and smart
    /// playlist nested in it, in sidebar order, each track once where it
    /// first appears; and the earliest instant time passing alone can
    /// change them. An unknown id selects nothing.
    pub fn playlist_folder_selection(
        &self,
        folder_id: PlaylistFolderId,
    ) -> PlaylistItemSelection<'_> {
        let mut seen = HashSet::new();
        let mut tracks = Vec::new();
        let mut changes_at = None;
        for node in self.playlist_tree().depth_first_under(Some(folder_id)) {
            let selection = match node.item {
                PlaylistItem::Playlist(playlist_id) => PlaylistItemSelection {
                    tracks: self.playlist_tracks(playlist_id),
                    changes_at: None,
                },
                PlaylistItem::SmartPlaylist(smart_playlist_id) => {
                    self.smart_playlist_selection(smart_playlist_id)
                }
                PlaylistItem::Folder(_) => continue,
            };
            tracks.extend(
                selection
                    .tracks
                    .into_iter()
                    .filter(|track| seen.insert(track.id)),
            );
            changes_at = earliest(changes_at, selection.changes_at);
        }
        PlaylistItemSelection { tracks, changes_at }
    }

    /// Where each of `track_ids` stands relative to a folder after a
    /// background mutation, as [`Self::smart_playlist_track_verdicts`]
    /// tells for one smart playlist: a track is in the folder when a
    /// nested playlist holds it or a nested smart playlist selects it.
    /// A change to a nested playlist's entries is not a verdict: the
    /// caller learns of it from the playlists the mutation touched.
    pub fn playlist_folder_track_verdicts(
        &self,
        folder_id: PlaylistFolderId,
        track_ids: &[TrackId],
    ) -> SmartPlaylistTrackVerdicts {
        let mut statuses = vec![SmartPlaylistTrackStatus::Excluded; track_ids.len()];
        let mut changes_at = None;
        for node in self.playlist_tree().depth_first_under(Some(folder_id)) {
            let nested_statuses = match node.item {
                PlaylistItem::Playlist(playlist_id) => {
                    let held: HashSet<TrackId> = self
                        .playlists
                        .iter()
                        .filter(|playlist| playlist.id == playlist_id)
                        .flat_map(|playlist| playlist.entries.iter().map(|entry| entry.track_id))
                        .collect();
                    track_ids
                        .iter()
                        .map(|track_id| {
                            if held.contains(track_id) {
                                SmartPlaylistTrackStatus::Included
                            } else {
                                SmartPlaylistTrackStatus::Excluded
                            }
                        })
                        .collect()
                }
                PlaylistItem::SmartPlaylist(smart_playlist_id) => {
                    let verdicts = self.smart_playlist_track_verdicts(smart_playlist_id, track_ids);
                    changes_at = earliest(changes_at, verdicts.changes_at);
                    verdicts.statuses
                }
                PlaylistItem::Folder(_) => continue,
            };
            for (status, nested) in statuses.iter_mut().zip(nested_statuses) {
                *status = match (*status, nested) {
                    (SmartPlaylistTrackStatus::RequiresFullRebuild, _)
                    | (_, SmartPlaylistTrackStatus::RequiresFullRebuild) => {
                        SmartPlaylistTrackStatus::RequiresFullRebuild
                    }
                    (SmartPlaylistTrackStatus::Included, _)
                    | (_, SmartPlaylistTrackStatus::Included) => SmartPlaylistTrackStatus::Included,
                    _ => SmartPlaylistTrackStatus::Excluded,
                };
            }
        }
        SmartPlaylistTrackVerdicts {
            statuses,
            changes_at,
        }
    }

    /// A regular playlist's library tracks in entry order.
    fn playlist_tracks(&self, playlist_id: PlaylistId) -> Vec<&Track> {
        let Some(playlist) = self
            .playlists
            .iter()
            .find(|playlist| playlist.id == playlist_id)
        else {
            return Vec::new();
        };
        let mut entries: Vec<&PlaylistEntry> = playlist.entries.iter().collect();
        entries.sort_by_key(|entry| entry.position);
        entries
            .into_iter()
            .filter_map(|entry| self.library_track(entry.track_id))
            .collect()
    }

    fn smart_playlist(&self, smart_playlist_id: SmartPlaylistId) -> Option<&SmartPlaylist> {
        self.smart_playlists
            .iter()
            .find(|smart_playlist| smart_playlist.id == smart_playlist_id)
    }

    /// Where each of `track_ids` stands relative to a smart playlist
    /// after a background mutation — included, excluded, or
    /// "indeterminable without a full re-evaluation" — and the earliest
    /// instant time passing alone changes a verdict on one of them. The
    /// third status covers limit-based smart playlists (Top-N), where
    /// updating track X can evict track Y from the visible set — partial
    /// inspection of just track X is not enough.
    ///
    /// The UI shell uses this to decide whether a track update can
    /// be applied as an in-place row refresh (preserves scroll and
    /// selection) or has to fall back to a full table rebuild, and, when
    /// the rows stay, when to look at them again. The statuses and the
    /// instant come from one reading of the clock, so a verdict that
    /// changes between them cannot be missed. A non-existent
    /// smart-playlist id excludes every track — none is in the (empty)
    /// view.
    pub fn smart_playlist_track_verdicts(
        &self,
        smart_playlist_id: SmartPlaylistId,
        track_ids: &[TrackId],
    ) -> SmartPlaylistTrackVerdicts {
        let Some(smart_playlist) = self.smart_playlist(smart_playlist_id) else {
            return SmartPlaylistTrackVerdicts {
                statuses: vec![SmartPlaylistTrackStatus::Excluded; track_ids.len()],
                changes_at: None,
            };
        };
        let matcher = SmartPlaylistMatcher::new(&smart_playlist.rules, self.clock.as_ref());
        // Limit-based: a per-track check cannot capture the eviction
        // effect, so admit we don't know and let the caller rebuild.
        let limited = smart_playlist.rules.limit.is_some();
        let tracks: Vec<Option<&Track>> = track_ids
            .iter()
            .map(|&track_id| self.library_track(track_id))
            .collect();
        let statuses = tracks
            .iter()
            .map(|track| {
                if limited {
                    SmartPlaylistTrackStatus::RequiresFullRebuild
                } else if track.is_some_and(|track| matcher.matches(track)) {
                    SmartPlaylistTrackStatus::Included
                } else {
                    SmartPlaylistTrackStatus::Excluded
                }
            })
            .collect();
        let changes_at = tracks
            .into_iter()
            .flatten()
            .filter_map(|track| matcher.verdict_changes_at(track))
            .min();
        SmartPlaylistTrackVerdicts {
            statuses,
            changes_at,
        }
    }

    /// Resolve the track IDs of a playlist sidebar entry, in its order:
    /// a regular playlist's entries, a smart playlist's current
    /// rule-evaluated set, or a folder's nested lists (see
    /// [`Self::playlist_folder_selection`]). `None` when the supplied id
    /// is unknown; an empty `Vec` for a known-but-empty entry.
    pub fn playlist_item_track_ids(&self, item: PlaylistItem) -> Option<Vec<TrackId>> {
        let tracks = match item {
            PlaylistItem::Playlist(id) => {
                self.playlists.iter().find(|playlist| playlist.id == id)?;
                self.playlist_tracks(id)
            }
            PlaylistItem::SmartPlaylist(id) => {
                self.smart_playlist(id)?;
                self.smart_playlist_matching_tracks(id)
            }
            PlaylistItem::Folder(id) => {
                self.playlist_folders
                    .iter()
                    .find(|folder| folder.id == id)?;
                self.playlist_folder_selection(id).tracks
            }
        };
        Some(tracks.into_iter().map(|track| track.id).collect())
    }

    /// Every regular playlist and deterministically-evaluated smart playlist
    /// that currently contains `track_id`, each listed once.
    ///
    /// Folders and `Random`-limited smart playlists are omitted: folders are
    /// organizational containers rather than membership targets, and a
    /// `Random`-limited list draws a fresh sample on every evaluation.
    /// Returns an empty list when `track_id` is not in the library.
    pub fn playlists_containing_track(&self, track_id: TrackId) -> Vec<PlaylistItem> {
        let Some(track_index) = self.library_track_index(track_id) else {
            return Vec::new();
        };
        let mut matches = Vec::new();
        for playlist in &self.playlists {
            if playlist
                .entries
                .iter()
                .any(|entry| entry.track_id == track_id)
            {
                matches.push(PlaylistItem::Playlist(playlist.id));
            }
        }
        for smart_playlist in &self.smart_playlists {
            let matcher = SmartPlaylistMatcher::new(&smart_playlist.rules, self.clock.as_ref());
            if matcher.selects_track_at(&self.library_tracks, track_index) {
                matches.push(PlaylistItem::SmartPlaylist(smart_playlist.id));
            }
        }
        matches
    }

    /// How many tracks each playlist, smart playlist and folder lists, as
    /// its view lists them: a playlist counts each of its entries, a
    /// folder each track of its lists once.
    pub fn playlist_item_track_counts(&self) -> HashMap<PlaylistItem, usize> {
        let tree = self.playlist_tree();
        let mut lists: HashMap<PlaylistItem, Vec<TrackId>> = HashMap::new();
        for node in tree.depth_first_under(None) {
            let tracks = match node.item {
                PlaylistItem::Playlist(id) => self.playlist_tracks(id),
                PlaylistItem::SmartPlaylist(id) => self.smart_playlist_matching_tracks(id),
                PlaylistItem::Folder(_) => continue,
            };
            lists.insert(node.item, tracks.iter().map(|track| track.id).collect());
        }
        let mut counts: HashMap<PlaylistItem, usize> = lists
            .iter()
            .map(|(item, track_ids)| (*item, track_ids.len()))
            .collect();
        for folder in &self.playlist_folders {
            let tracks: HashSet<TrackId> = tree
                .depth_first_under(Some(folder.id))
                .into_iter()
                .filter_map(|node| lists.get(&node.item))
                .flatten()
                .copied()
                .collect();
            counts.insert(PlaylistItem::Folder(folder.id), tracks.len());
        }
        counts
    }

    /// Request an analysis run for the tracks resolved from a sidebar
    /// playlist entry. Folders, unknown ids, and empty playlists all
    /// short-circuit to [`RunDecision::TargetEmpty`]; otherwise the
    /// track set is forwarded to [`Self::request_tracks_analysis_run`].
    pub fn request_playlist_analysis_run(
        &mut self,
        item: PlaylistItem,
        request: AnalysisRunRequest,
    ) -> RunDecision {
        let Some(track_ids) = self.playlist_item_track_ids(item) else {
            return RunDecision::TargetEmpty;
        };
        self.request_tracks_analysis_run(track_ids, request)
    }

    /// Request an online-retrieval run for the tracks resolved from a
    /// sidebar playlist entry. Symmetric to
    /// [`Self::request_playlist_analysis_run`] but targets the online
    /// scheduler.
    pub fn request_playlist_online_run(
        &mut self,
        item: PlaylistItem,
        request: OnlineRunRequest,
    ) -> RunDecision {
        let Some(track_ids) = self.playlist_item_track_ids(item) else {
            return RunDecision::TargetEmpty;
        };
        self.request_tracks_online_run(track_ids, request)
    }

    /// Request an analysis run for an explicit set of track ids.
    ///
    /// Decision tree:
    ///   * `Single(capability)` with the matching global toggle on
    ///     -> [`RunDecision::DeniedBackgroundEnabled`] (the background
    ///     sweep is already going to process every track that needs
    ///     this capability, the per-set trigger would be redundant).
    ///   * Empty track set -> [`RunDecision::TargetEmpty`].
    ///   * Library store not installed -> [`RunDecision::SchedulerUnavailable`]
    ///     (we cannot filter, so we refuse to dispatch).
    ///   * Track set non-empty but the filter prunes every track
    ///     (all requested capabilities are already cached) ->
    ///     [`RunDecision::AlreadyComplete`].
    ///   * Scheduler not started -> [`RunDecision::SchedulerUnavailable`].
    ///   * Otherwise -> [`RunDecision::Accepted`] and the filtered
    ///     subset is dispatched.
    ///
    /// `All` always submits the full BPM+key+audio mask regardless
    /// of which global toggles are on; the filter still applies so
    /// re-running `All` on a fully-analyzed playlist is a no-op.
    pub fn request_tracks_analysis_run(
        &mut self,
        track_ids: Vec<TrackId>,
        request: AnalysisRunRequest,
    ) -> RunDecision {
        if let AnalysisRunRequest::Single(capability) = request {
            let global_on = match capability {
                AnalysisCapability::Bpm => self.settings.analysis.bpm,
                AnalysisCapability::Key => self.settings.analysis.key,
                AnalysisCapability::Audio => self.settings.analysis.audio,
            };
            if global_on {
                self.push_ephemeral_notification(
                    NotificationCategory::AnalysisBackground,
                    NotificationSeverity::Info,
                    capability.background_enabled_text(),
                );
                return RunDecision::DeniedBackgroundEnabled;
            }
        }
        if track_ids.is_empty() {
            return RunDecision::TargetEmpty;
        }
        let capabilities = request.capabilities();
        let Some(library_store) = self.library_store.clone() else {
            return RunDecision::SchedulerUnavailable;
        };
        let original_count = track_ids.len();
        let filtered = match library_store.filter_tracks_needing_analysis(
            &track_ids,
            capabilities,
            sustain_analysis::ANALYZER_VERSIONS,
        ) {
            Ok(filtered) => filtered,
            Err(_) => return RunDecision::SchedulerUnavailable,
        };
        if filtered.is_empty() {
            self.push_ephemeral_notification(
                NotificationCategory::AnalysisBackground,
                NotificationSeverity::Info,
                request.already_complete_text(original_count),
            );
            return RunDecision::AlreadyComplete;
        }
        let Some(scheduler) = self.analysis_scheduler.as_ref() else {
            return RunDecision::SchedulerUnavailable;
        };
        let count = filtered.len();
        scheduler.request_explicit_run(filtered);
        self.push_ephemeral_notification(
            NotificationCategory::AnalysisBackground,
            NotificationSeverity::Info,
            request.queued_text(count),
        );
        RunDecision::Accepted
    }

    /// Request an online retrieval run for an explicit set of track
    /// ids. Unlike [`Self::request_tracks_analysis_run`], this is a
    /// *force* path: it ignores the `*_attempted_at_unix` stamps so a
    /// manual click re-contacts tracks that previously came back empty,
    /// and it fires even when the matching background toggle is on
    /// (the user asked for it now). It is safe to skip the pre-filter
    /// because the online scheduler's per-track guard is missing-only —
    /// tracks with stored lyrics / embedded artwork / an existing tag
    /// are skipped there, and tag fills never overwrite — so only the
    /// previously-empty tracks are actually contacted (see issue #61
    /// and the `online_scheduler` module header).
    pub fn request_tracks_online_run(
        &mut self,
        track_ids: Vec<TrackId>,
        request: OnlineRunRequest,
    ) -> RunDecision {
        if track_ids.is_empty() {
            return RunDecision::TargetEmpty;
        }
        let capabilities = request.capabilities();
        let Some(scheduler) = self.online_scheduler.as_ref() else {
            return RunDecision::SchedulerUnavailable;
        };
        let count = track_ids.len();
        scheduler.request_explicit_run(track_ids, capabilities);
        self.push_ephemeral_notification(
            NotificationCategory::OnlineBackground,
            NotificationSeverity::Info,
            request.queued_text(count),
        );
        RunDecision::Accepted
    }
}

/// Mirror the live index's bookkeeping into the cached metadata the
/// Preferences caption reads.
/// `configured` by its real path, through any symbolic link on the way to
/// it. A folder that cannot be resolved now (an unmounted disk) is kept as
/// configured, so it reads as unavailable rather than as no library.
fn resolve_library_root(configured: Option<&Path>) -> Option<PathBuf> {
    configured.map(|folder| std::fs::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf()))
}

fn index_metadata(index: &SmartShuffleIndex) -> SmartShuffleIndexMetadata {
    SmartShuffleIndexMetadata {
        indexed_track_count: index.indexed_track_count(),
        analysis_coverage: index.analysis_coverage(),
        built_at: std::time::UNIX_EPOCH
            + std::time::Duration::from_secs(index.built_at_unix().max(0) as u64),
    }
}

/// The earlier of two optional instants.
fn earliest(first: Option<SystemTime>, second: Option<SystemTime>) -> Option<SystemTime> {
    match (first, second) {
        (Some(first), Some(second)) => Some(first.min(second)),
        (first, second) => first.or(second),
    }
}

/// What [`ApplicationRuntime::smart_playlist_selection`] and
/// [`ApplicationRuntime::playlist_folder_selection`] return.
#[derive(Debug)]
pub struct PlaylistItemSelection<'a> {
    /// The selected tracks, a smart playlist's limit applied.
    pub tracks: Vec<&'a Track>,
    /// The earliest instant time passing alone can change `tracks`, or
    /// `None` when only a change to the library can.
    pub changes_at: Option<SystemTime>,
}

/// What [`ApplicationRuntime::smart_playlist_track_verdicts`] returns.
#[derive(Debug, Eq, PartialEq)]
pub struct SmartPlaylistTrackVerdicts {
    /// Each track's status, in the order asked for.
    pub statuses: Vec<SmartPlaylistTrackStatus>,
    /// The earliest instant time passing alone changes a verdict on one
    /// of the tracks, or `None` when only a change to them can.
    pub changes_at: Option<SystemTime>,
}

/// Outcome of [`ApplicationRuntime::smart_playlist_track_verdicts`], per track.
/// Drives the UI shell's decision between an in-place row refresh
/// and a full table rebuild after a background track mutation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SmartPlaylistTrackStatus {
    /// The track currently matches the smart playlist's rules.
    Included,
    /// The track does not match the smart playlist's rules.
    Excluded,
    /// The smart playlist has a limit; partial inspection is not
    /// sufficient because the limit may evict other tracks when this
    /// one's data changes. Callers should fall back to a full
    /// re-evaluation of the playlist.
    RequiresFullRebuild,
}

/// Single-capability selector for an analysis run. The right-click
/// menus expose one per-capability menu entry per variant; each is
/// rendered insensitive when its matching global toggle is on (the
/// background sweep is already going to cover it).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnalysisCapability {
    Bpm,
    Key,
    Audio,
}

impl AnalysisCapability {
    /// Why a per-set run is refused while the background sweep for this
    /// capability is on.
    fn background_enabled_text(self) -> String {
        match self {
            Self::Bpm => gettext(
                "Background BPM analysis is enabled. These tracks are already queued by the global sweep.",
            ),
            Self::Key => gettext(
                "Background key detection is enabled. These tracks are already queued by the global sweep.",
            ),
            Self::Audio => gettext(
                "Background audio analysis is enabled. These tracks are already queued by the global sweep.",
            ),
        }
    }
}

/// Single-capability selector for an online retrieval run.
/// Counterpart to [`AnalysisCapability`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnlineCapability {
    Lyrics,
    Artwork,
    Tags,
}

/// Shape of an analysis-run request submitted by the right-click
/// menus. `Single(cap)` corresponds to a per-capability menu item;
/// `All` corresponds to the bundle entry that submits BPM+Key+
/// Audio in a single dispatch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AnalysisRunRequest {
    Single(AnalysisCapability),
    All,
}

impl AnalysisRunRequest {
    /// Bitmask the scheduler should run for this request.
    pub fn capabilities(self) -> AnalysisCapabilities {
        match self {
            Self::Single(AnalysisCapability::Bpm) => AnalysisCapabilities {
                bpm: true,
                key: false,
                audio: false,
            },
            Self::Single(AnalysisCapability::Key) => AnalysisCapabilities {
                bpm: false,
                key: true,
                audio: false,
            },
            Self::Single(AnalysisCapability::Audio) => AnalysisCapabilities {
                bpm: false,
                key: false,
                audio: true,
            },
            Self::All => AnalysisCapabilities {
                bpm: true,
                key: true,
                audio: true,
            },
        }
    }

    /// The notification for an accepted run of `count` tracks.
    fn queued_text(self, count: usize) -> String {
        let n = plural_count(count);
        let message = match self {
            Self::Single(AnalysisCapability::Bpm) => ngettext(
                "Queued {count} track for BPM analysis.",
                "Queued {count} tracks for BPM analysis.",
                n,
            ),
            Self::Single(AnalysisCapability::Key) => ngettext(
                "Queued {count} track for key detection.",
                "Queued {count} tracks for key detection.",
                n,
            ),
            Self::Single(AnalysisCapability::Audio) => ngettext(
                "Queued {count} track for audio analysis.",
                "Queued {count} tracks for audio analysis.",
                n,
            ),
            Self::All => ngettext(
                "Queued {count} track for analysis.",
                "Queued {count} tracks for analysis.",
                n,
            ),
        };
        tr_format!(message, count = count)
    }

    /// The notification for a request whose `count` tracks all have what
    /// it would measure.
    fn already_complete_text(self, count: usize) -> String {
        let n = plural_count(count);
        let message = match self {
            Self::Single(AnalysisCapability::Bpm) => ngettext(
                "That track already has BPM analysis — nothing to queue.",
                "All {count} tracks already have BPM analysis — nothing to queue.",
                n,
            ),
            Self::Single(AnalysisCapability::Key) => ngettext(
                "That track already has key detection — nothing to queue.",
                "All {count} tracks already have key detection — nothing to queue.",
                n,
            ),
            Self::Single(AnalysisCapability::Audio) => ngettext(
                "That track already has audio analysis — nothing to queue.",
                "All {count} tracks already have audio analysis — nothing to queue.",
                n,
            ),
            Self::All => ngettext(
                "That track already has analysis — nothing to queue.",
                "All {count} tracks already have analysis — nothing to queue.",
                n,
            ),
        };
        tr_format!(message, count = count)
    }
}

/// Shape of an online-retrieval-run request submitted by the
/// right-click menus. Counterpart to [`AnalysisRunRequest`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OnlineRunRequest {
    Single(OnlineCapability),
    All,
}

impl OnlineRunRequest {
    pub fn capabilities(self) -> OnlineCapabilities {
        match self {
            Self::Single(OnlineCapability::Lyrics) => OnlineCapabilities {
                lyrics: true,
                artwork: false,
                tags: false,
            },
            Self::Single(OnlineCapability::Artwork) => OnlineCapabilities {
                lyrics: false,
                artwork: true,
                tags: false,
            },
            Self::Single(OnlineCapability::Tags) => OnlineCapabilities {
                lyrics: false,
                artwork: false,
                tags: true,
            },
            Self::All => OnlineCapabilities {
                lyrics: true,
                artwork: true,
                tags: true,
            },
        }
    }

    /// The notification for an accepted run of `count` tracks.
    fn queued_text(self, count: usize) -> String {
        let n = plural_count(count);
        let message = match self {
            Self::Single(OnlineCapability::Lyrics) => ngettext(
                "Queued {count} track for lyrics retrieval.",
                "Queued {count} tracks for lyrics retrieval.",
                n,
            ),
            Self::Single(OnlineCapability::Artwork) => ngettext(
                "Queued {count} track for artwork retrieval.",
                "Queued {count} tracks for artwork retrieval.",
                n,
            ),
            Self::Single(OnlineCapability::Tags) => ngettext(
                "Queued {count} track for tag enrichment.",
                "Queued {count} tracks for tag enrichment.",
                n,
            ),
            Self::All => ngettext(
                "Queued {count} track for online retrieval.",
                "Queued {count} tracks for online retrieval.",
                n,
            ),
        };
        tr_format!(message, count = count)
    }
}

/// Outcome of a per-set run request. The runtime always pushes an
/// ephemeral notification matching the decision; the value is
/// returned so callers (UI code, tests) can observe what happened
/// without having to scrape the notification lane.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunDecision {
    /// Submitted to the matching scheduler. The user will see a
    /// "Queued N tracks..." notification followed by the regular
    /// background-progress notification while the work runs.
    Accepted,
    /// The corresponding global setting toggle is on, so the tracks
    /// are already going to be processed by the background sweep.
    /// The per-set trigger is redundant and the request is rejected.
    /// Only [`AnalysisRunRequest::Single`] / [`OnlineRunRequest::Single`]
    /// can be denied this way; the `All` variants always proceed.
    DeniedBackgroundEnabled,
    /// The supplied target resolves to no tracks (folder row, unknown
    /// playlist id, empty playlist, or empty explicit Vec).
    TargetEmpty,
    /// The supplied target had tracks, but every one of them already
    /// has the requested capability cached (BPM/key/waveform for
    /// analysis; tag/artwork/lyrics for online). Nothing is queued.
    /// The user sees a notification distinguishing this from the
    /// `Accepted` path so a no-op click on a fully-analyzed playlist
    /// is visible.
    AlreadyComplete,
    /// The matching scheduler has not been started (e.g. headless
    /// runtime, tests). Nothing to dispatch to.
    SchedulerUnavailable,
}

impl Default for ApplicationRuntime {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::panic, reason = "test failures use panic! to report context")]
#[path = "lib_tests.rs"]
mod tests;
