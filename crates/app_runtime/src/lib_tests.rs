// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

#![allow(
    clippy::unwrap_in_result,
    reason = "test doubles use expect to state fixture and synchronization invariants"
)]

use std::{
    collections::BTreeSet,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
    },
};

use super::{
    AnalysisCapability, AnalysisRunRequest, OnlineCapability, OnlineRunRequest, RunDecision,
    SmartPlaylistTrackStatus,
};
use sustain_domain::{
    ApplicationCommand, CatalogueRecord, Clock, DeviceRelativePath, FieldChange,
    LibraryManagementMode, MonotonicClock, PlayStatistics, PlaybackCommand, PlaybackOptions,
    PlaybackState, Playlist, PlaylistFolderId, PlaylistId, PlaylistItem, Rating, RepeatMode,
    ShuffleMode, SmartPlaylist, SmartPlaylistDateField, SmartPlaylistId, SmartPlaylistLimit,
    SmartPlaylistLimitSelection, SmartPlaylistMatchKind, SmartPlaylistRule, SmartPlaylistRuleSet,
    SmartPlaylistTextField, SmartPlaylistTextOperator, Track, TrackId, TrackLocation,
    TrackMetadata, TrackRelativePath, UiSettings, UiSidebarSelection, UiWindowSize, UserSettings,
    VolumePercent,
};
use sustain_library_store::{
    AcousticFeatures, AnalysisCapabilities, AnalysisContext, AnalysisDue, AnalyzerVersions,
    DuplicateConsolidationPlan, LibraryStore, OnlineCapabilities, OnlineContext, PendingTagMirror,
    PlaylistFolder, SourceFingerprint, SqliteLibraryStore, StoreError, StoreResult,
    StoredSmartShuffleIndex, StoredSyncedLyrics, StoredTagMirrorArtwork, StoredWaveform,
    SyncDevice, SyncDeviceId, SyncManifestEntry, SyncedLyrics, TrackAnalysis, TrackColumnEntry,
    TrackColumnLayout, TrackColumnLayoutScope, TrackColumnSort,
};
use sustain_metadata::{
    InitialTagRead, InitialTags, LibraryScan, MalformedTagError, MetadataChange, MetadataError,
    MetadataRepair, MetadataResult, ScannedTrack, TagWrite,
};
use sustain_playback::NullPlaybackService;
use sustain_settings::{SettingsError, SettingsResult, SettingsStore};

use super::{
    ApplicationRuntime, ApplicationRuntimeError, CommandOutcome, LibraryConsolidationSummary,
    LibraryScanSummary, MetadataService, NotificationCategory, NotificationSeverity,
    PlaybackBackendError, PlaybackQueueEntryKind, PlaybackQueueRequest, PlaybackQueueSource,
    normalize_query, run_library_consolidation_task, run_library_import_task,
    run_library_import_task_with_progress, run_library_scan_task,
};
use crate::{
    TrackChange, TrackChanges, TrackFields, TrackUpdated,
    file_presence::{
        FilePresence, probe_file_presence, probe_library_file_presence, probe_path_entry_presence,
    },
    managed_library::{
        ManagedLibraryFilesystemError, ManagedLibraryFilesystemValidator, file_ops::FileIdentity,
    },
};

#[test]
fn runtime_starts_with_default_settings() {
    let runtime = ApplicationRuntime::new();

    assert_eq!(runtime.settings().library_path(), None);
}

#[test]
fn runtime_accepts_settings_command() {
    let mut runtime = ApplicationRuntime::new();

    // A new library root must be a folder on disk.
    let settings = UserSettings::with_library_path(Some(std::env::temp_dir()));

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(settings.clone())),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(runtime.settings(), &settings);
}

#[test]
fn a_failed_device_sync_reports_why() {
    let mut runtime = ApplicationRuntime::new();
    let receiver = runtime.device_sync_event_receiver();
    assert!(matches!(
        runtime
            .device_sync_scheduler
            .start_test_task(|_progress, _cancel| Err(crate::DeviceSyncFailure::new(
                "No space left on device".to_owned()
            ))),
        crate::DeviceSyncStartOutcome::Started(_)
    ));
    apply_device_sync_run(&mut runtime, &receiver);

    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("failure notification");
    assert_eq!(notification.category, NotificationCategory::DeviceSync);
    assert_eq!(notification.severity, NotificationSeverity::Error);
    assert_eq!(
        notification.body,
        "Device sync failed: No space left on device"
    );
}

#[test]
fn a_cancelled_device_sync_reports_that_it_stopped() {
    let mut runtime = ApplicationRuntime::new();
    let receiver = runtime.device_sync_event_receiver();
    assert!(matches!(
        runtime
            .device_sync_scheduler
            .start_test_task(|_progress, _cancel| Ok(sustain_device_sync::SyncOutcome {
                cancelled: true,
                ..Default::default()
            })),
        crate::DeviceSyncStartOutcome::Started(_)
    ));
    apply_device_sync_run(&mut runtime, &receiver);

    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("cancellation notification");
    assert_eq!(notification.category, NotificationCategory::DeviceSync);
    assert_eq!(notification.severity, NotificationSeverity::Warning);
    assert!(notification.body.contains("Sync stopped"));
}

/// Apply a sync run's events through its completion.
fn apply_device_sync_run(
    runtime: &mut ApplicationRuntime,
    receiver: &async_channel::Receiver<crate::DeviceSyncEvent>,
) {
    loop {
        let event = receiver.recv_blocking().expect("sync event");
        let finished = matches!(event, crate::DeviceSyncEvent::Finished { .. });
        runtime.apply_device_sync_event(event);
        if finished {
            return;
        }
    }
}

#[test]
fn completing_a_sync_clears_the_syncing_device() {
    let mut runtime = ApplicationRuntime::new();
    let receiver = runtime.device_sync_event_receiver();
    assert!(matches!(
        runtime
            .device_sync_scheduler
            .start_test_task(|_progress, _cancel| Ok(sustain_device_sync::SyncOutcome::default())),
        crate::DeviceSyncStartOutcome::Started(_)
    ));
    let device = SyncDeviceId::new("usb-stick").expect("valid device id");
    runtime.syncing_device = Some(device.clone());
    assert_eq!(runtime.syncing_device(), Some(&device));

    apply_device_sync_run(&mut runtime, &receiver);
    assert_eq!(runtime.syncing_device(), None);
}

/// A runtime over a [`FaultyStore`](crate::test_store::FaultyStore) that
/// holds the saved configuration of one device.
fn runtime_with_saved_device() -> (
    ApplicationRuntime,
    Arc<crate::test_store::FaultyStore>,
    SyncDeviceId,
) {
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    let device_id = SyncDeviceId::new("usb-stick").expect("valid device id");
    store
        .save_sync_device(&SyncDevice {
            id: device_id.clone(),
            label: "Stick".to_owned(),
            kind: sustain_domain::DeviceKind::UsbDrive,
            layout: sustain_domain::DeviceLayout::M3u,
            sub_path: DeviceRelativePath::root(),
            files_per_folder_cap: sustain_domain::FilesPerFolderCap::Unlimited,
            sync_entire_library: false,
            volume_id: None,
        })
        .expect("save the device");
    let runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");
    (runtime, store, device_id)
}

#[test]
fn forgetting_a_device_reports_through_the_notification_lane() {
    let (mut runtime, store, device_id) = runtime_with_saved_device();

    assert_eq!(
        runtime.handle_command(ApplicationCommand::ForgetDevice {
            device_id: device_id.clone()
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(store.sync_device(&device_id), Ok(None));
    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("forget notification");
    assert_eq!(notification.category, NotificationCategory::DeviceSync);
    assert!(notification.body.starts_with("Device forgotten."));
}

#[test]
fn a_device_the_store_fails_to_forget_is_not_reported_forgotten() {
    let (mut runtime, store, device_id) = runtime_with_saved_device();
    store.set_fail_delete_sync_device(true);

    assert!(
        runtime
            .handle_command(ApplicationCommand::ForgetDevice { device_id })
            .is_err()
    );
    assert!(runtime.notifications().current_ephemeral().is_none());
}

#[test]
fn stale_device_sync_completion_is_ignored() {
    let mut runtime = ApplicationRuntime::new();
    let receiver = runtime.device_sync_event_receiver();
    let started = runtime
        .device_sync_scheduler
        .start_test_task(|_progress, _cancel| Ok(sustain_device_sync::SyncOutcome::default()));
    let crate::DeviceSyncStartOutcome::Started(run_id) = started else {
        panic!("the sync starts: {started:?}");
    };

    apply_device_sync_run(&mut runtime, &receiver);
    assert_eq!(runtime.notifications().ephemeral_queue().len(), 1);
    runtime.apply_device_sync_event(crate::DeviceSyncEvent::Finished {
        run_id,
        result: Err(crate::DeviceSyncFailure::new("stale".to_owned())),
    });
    assert_eq!(
        runtime.notifications().ephemeral_queue().len(),
        1,
        "a stale completion must not be reported"
    );
}

#[test]
fn runtime_handles_every_application_command_intentionally() {
    let track_id = track_id(1);
    let playlist_id = playlist_id(1);
    let rating = Rating::new(4).expect("valid test rating");
    let metadata_change = MetadataChange::default();
    let settings = UserSettings::with_library_path(Some(std::env::temp_dir()));

    let cases = vec![
        (
            ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
                track_id,
                queue: PlaybackQueueRequest {
                    source: PlaybackQueueSource::Library,
                    ordered_track_ids: vec![track_id],
                },
            }),
            Err(ApplicationRuntimeError::TrackUnavailable),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::PlayPreviousTrack),
            Ok(CommandOutcome::Done),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::PlayQueueTrack(track_id.into())),
            Ok(CommandOutcome::Done),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack),
            Ok(CommandOutcome::Done),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::CycleShuffleMode),
            Ok(CommandOutcome::Done),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::SetShuffleMode(ShuffleMode::Off)),
            Ok(CommandOutcome::Done),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::CycleRepeatMode),
            Ok(CommandOutcome::Done),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::Pause),
            Err(ApplicationRuntimeError::PlaybackServiceUnavailable),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::Resume),
            Err(ApplicationRuntimeError::PlaybackServiceUnavailable),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::TogglePlayPause),
            Err(ApplicationRuntimeError::PlaybackServiceUnavailable),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::Stop),
            Err(ApplicationRuntimeError::PlaybackServiceUnavailable),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::Seek(std::time::Duration::ZERO)),
            Err(ApplicationRuntimeError::PlaybackServiceUnavailable),
        ),
        (
            ApplicationCommand::Playback(PlaybackCommand::SetVolume(VolumePercent::from_clamped(
                50,
            ))),
            Err(ApplicationRuntimeError::PlaybackServiceUnavailable),
        ),
        (
            ApplicationCommand::SetRating { track_id, rating },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::CreatePlaylist {
                name: "Favorites".to_owned(),
                parent_folder_id: None,
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::RenamePlaylist {
                playlist_id,
                name: "Renamed".to_owned(),
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::DeletePlaylist { playlist_id },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::AddTracksToPlaylist {
                playlist_id,
                track_ids: vec![track_id],
            },
            Err(ApplicationRuntimeError::TrackUnavailable),
        ),
        (
            ApplicationCommand::RemoveTracksFromPlaylist {
                playlist_id,
                track_ids: vec![track_id],
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::MovePlaylistEntries {
                playlist_id,
                track_ids: vec![track_id],
                new_position: 2,
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::CreatePlaylistFolder {
                name: "Mixes".to_owned(),
                parent_folder_id: None,
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::RenamePlaylistFolder {
                folder_id: folder_id(1),
                name: "Renamed".to_owned(),
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::DeletePlaylistFolder {
                folder_id: folder_id(1),
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::CreateSmartPlaylist {
                name: "Recent".to_owned(),
                parent_folder_id: None,
                rules: test_rule_set(),
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::UpdateSmartPlaylist {
                smart_playlist_id: smart_id(1),
                name: "Updated".to_owned(),
                rules: test_rule_set(),
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::DeleteSmartPlaylist {
                smart_playlist_id: smart_id(1),
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::MovePlaylistItem {
                item: PlaylistItem::Playlist(playlist_id),
                target_parent_folder_id: None,
                position: 0,
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::UpdateMetadata {
                track_id,
                change: Box::new(metadata_change.clone()),
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::RemoveTracksFromLibrary {
                track_ids: vec![track_id],
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::MoveTrackToTrash { track_id },
            Err(ApplicationRuntimeError::TrackUnavailable),
        ),
        (
            ApplicationCommand::RelocateMissingTrack {
                track_id,
                replacement_path: PathBuf::from("/music/replacement.flac"),
            },
            Err(ApplicationRuntimeError::TrackUnavailable),
        ),
        (
            ApplicationCommand::FetchArtwork { track_id },
            Err(ApplicationRuntimeError::TrackUnavailable),
        ),
        (
            ApplicationCommand::AddExternalLibraryItems {
                paths: vec![PathBuf::from("/music/track.flac")],
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
        (
            ApplicationCommand::UpdateSettings(settings.clone()),
            Ok(CommandOutcome::Done),
        ),
        (
            ApplicationCommand::ScanLibrary {
                library_path: PathBuf::from("/music"),
            },
            Err(ApplicationRuntimeError::LibraryServicesUnavailable),
        ),
    ];

    for (command, expected_result) in cases {
        let mut runtime = ApplicationRuntime::new();

        assert_eq!(runtime.handle_command(command), expected_result);
    }
}

#[test]
fn runtime_records_manual_scan_request() {
    let mut runtime = ApplicationRuntime::new();
    let library_path = PathBuf::from("/music");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::ScanLibrary {
            library_path: library_path.clone()
        }),
        Err(ApplicationRuntimeError::LibraryServicesUnavailable)
    );

    assert_eq!(
        runtime.last_scan_library_path(),
        Some(library_path.as_path())
    );
}

#[test]
fn runtime_scans_library_with_services() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let track_path = root.join("track.mp3");
    std::fs::write(&track_path, b"not real audio").expect("write fake track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let metadata_service = Arc::new(TestMetadataService);
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, metadata_service)
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::ScanLibrary {
            library_path: root.clone()
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(runtime.library_tracks().len(), 1);
    assert_eq!(
        runtime
            .last_scan_summary()
            .map(|summary| summary.added_tracks),
        Some(1)
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn deferred_library_hydration_loads_after_start_and_gates_mutations_until_publication() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let track = test_track(track_id(1), "loaded-later.flac");
    assert_eq!(store.save_track(track.clone()), Ok(()));
    let playback_options = sustain_domain::TrackPlaybackOptions {
        skip_when_shuffling: true,
        ..Default::default()
    };
    assert_eq!(
        store.save_track_playback_options(&[(track.id, playback_options)]),
        Ok(())
    );
    let mut runtime = ApplicationRuntime::new();
    runtime
        .set_library_services_deferred_hydration(store, Arc::new(TestMetadataService))
        .expect("install deferred library services");

    assert_eq!(
        runtime.library_hydration_state(),
        crate::LibraryHydrationState::Pending
    );
    assert!(runtime.library_tracks().is_empty());
    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylist {
            name: "Too early".to_owned(),
            parent_folder_id: None,
        }),
        Err(ApplicationRuntimeError::LibraryHydrationPending)
    );

    let receiver = runtime.library_hydration_result_receiver();
    assert!(runtime.start_library_hydration());
    assert_eq!(
        runtime.library_hydration_state(),
        crate::LibraryHydrationState::Loading
    );
    assert_eq!(
        runtime
            .notifications()
            .current_persistent()
            .map(|n| n.category),
        Some(NotificationCategory::LibraryHydration)
    );

    let result = receiver.recv_blocking().expect("hydration result");
    assert!(runtime.apply_library_hydration_result(result));
    assert_eq!(
        runtime.library_hydration_state(),
        crate::LibraryHydrationState::Publishing
    );
    assert_eq!(runtime.library_tracks(), std::slice::from_ref(&track));
    assert_eq!(runtime.track_playback_options(track.id), playback_options);
    assert!(runtime.search_matches(track.id, &normalize_query("loaded-later")));
    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylist {
            name: "Still too early".to_owned(),
            parent_folder_id: None,
        }),
        Err(ApplicationRuntimeError::LibraryHydrationPending)
    );

    runtime.finish_library_hydration_publication();
    assert_eq!(
        runtime.library_hydration_state(),
        crate::LibraryHydrationState::Ready
    );
    assert!(runtime.notifications().current_persistent().is_none());
    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylist {
            name: "Ready".to_owned(),
            parent_folder_id: None,
        }),
        Ok(CommandOutcome::Created(PlaylistItem::Playlist(
            playlist_id(1)
        )))
    );
}

#[test]
fn deferred_library_hydration_failure_surfaces_persistent_error() {
    use std::sync::atomic::Ordering;

    let counts = Arc::new(StoreCallCounts::default());
    let store: Arc<dyn LibraryStore> = Arc::new(CallCountingLibraryStore {
        inner: SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"),
        counts: counts.clone(),
        statistics_failures_remaining: std::sync::atomic::AtomicUsize::new(0),
        tracks_failures_remaining: std::sync::atomic::AtomicUsize::new(1),
    });
    let mut runtime = ApplicationRuntime::new();
    runtime
        .set_library_services_deferred_hydration(store, Arc::new(TestMetadataService))
        .expect("install deferred library services");
    assert_eq!(
        counts.tracks.load(Ordering::SeqCst),
        0,
        "service installation must not decode tracks before first idle",
    );

    let receiver = runtime.library_hydration_result_receiver();
    assert!(runtime.start_library_hydration());
    let result = receiver.recv_blocking().expect("hydration result");
    assert!(!runtime.apply_library_hydration_result(result));

    assert_eq!(
        runtime.library_hydration_state(),
        crate::LibraryHydrationState::Failed
    );
    let notification = runtime
        .notifications()
        .current_persistent()
        .expect("failure notification");
    assert_eq!(
        notification.category,
        NotificationCategory::LibraryHydration
    );
    assert_eq!(notification.severity, NotificationSeverity::Error);
}

#[test]
fn cancelled_scan_preserves_existing_tracks_without_marking_them_missing() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let existing_track = test_track(track_id(1), "leftover.mp3");
    assert_eq!(store.save_track(existing_track.clone()), Ok(()));

    let metadata_service = Arc::new(TestMetadataService);
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, metadata_service)
        .expect("library services initialize");

    // Trip the cancellation flag *before* the worker observes it.
    // That is the worst case for the missing-track sweep: the
    // walker aborts on its first iteration without indexing the
    // empty library, and we must not interpret the unwalked
    // existing track as missing.
    let task = runtime
        .prepare_library_scan(root.clone())
        .expect("prepare scan");
    runtime.request_background_task_cancellation();
    let result = run_library_scan_task(task).expect("scan finishes cleanly");
    runtime.apply_library_scan_result(result);

    let summary = runtime.last_scan_summary().expect("scan summary present");
    assert!(summary.cancelled, "cancellation flag must propagate");
    assert_eq!(
        summary.missing_tracks, 0,
        "a partial scan must not mark unwalked tracks as missing"
    );
    let tracks = runtime.library_tracks();
    assert_eq!(tracks.len(), 1, "the pre-existing track must be preserved");
    assert_eq!(tracks[0].id, existing_track.id);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn incomplete_scan_keeps_unvisited_rows_unchanged_but_applies_safe_rows() {
    let known = test_track(track_id(1), "known.mp3");
    let unvisited = test_track(track_id(2), "unvisited.mp3");
    let scan = LibraryScan {
        tracks: vec![
            test_scanned_track("known.mp3"),
            test_scanned_track("new.mp3"),
        ],
        complete_for_missing_reconciliation: false,
        ..LibraryScan::default()
    };

    let result = crate::library_scan::reconcile_library_scan_with_probe(
        Path::new("/library"),
        vec![known, unvisited.clone()],
        scan,
        |_| panic!("partial scans must not probe unvisited rows"),
    )
    .expect("reconcile incomplete scan");

    assert_eq!(result.summary.added_tracks, 1);
    assert_eq!(result.summary.updated_tracks, 1);
    assert_eq!(result.summary.missing_tracks, 0);
    assert!(result.summary.missing_reconciliation_skipped);
    assert_eq!(
        result
            .tracks
            .iter()
            .find(|track| track.id == unvisited.id)
            .expect("unvisited track survives"),
        &unvisited
    );
}

#[test]
fn reconciliation_probe_failure_preserves_every_unvisited_row() {
    let first = test_track(track_id(1), "first.mp3");
    let second = test_track(track_id(2), "second.mp3");
    let result = crate::library_scan::reconcile_library_scan_with_probe(
        Path::new("/library"),
        vec![first.clone(), second.clone()],
        LibraryScan::default(),
        |path| {
            if path.ends_with("first.mp3") {
                FilePresence::Absent
            } else {
                FilePresence::ProbeFailed
            }
        },
    )
    .expect("reconcile probe failure");

    assert!(result.summary.missing_reconciliation_skipped);
    assert_eq!(result.summary.missing_tracks, 0);
    assert_eq!(result.tracks, vec![first, second]);
}

#[test]
fn reconcile_keeps_unchanged_rows_present_without_reparsing() {
    // Files the scanner skipped because their fingerprint matched: the row
    // is kept verbatim, a previously-Missing one is restored to Available,
    // they count as unchanged (not added/updated/missing), and they are
    // never probed (#71).
    let mut present = test_track(track_id(1), "present.mp3");
    present.statistics.play_count = 9; // a library-owned value must survive untouched
    let mut reappeared = test_track(track_id(2), "reappeared.mp3");
    reappeared.location = missing_track_location("reappeared.mp3");

    let scan = LibraryScan {
        unchanged: vec![
            relative_path("present.mp3"),
            relative_path("reappeared.mp3"),
        ],
        ..LibraryScan::default()
    };

    let result = crate::library_scan::reconcile_library_scan_with_probe(
        Path::new("/library"),
        vec![present.clone(), reappeared.clone()],
        scan,
        |_| panic!("unchanged files are already known present; must not be probed"),
    )
    .expect("reconcile unchanged scan");

    assert_eq!(result.summary.unchanged_tracks, 2);
    assert_eq!(result.summary.added_tracks, 0);
    assert_eq!(result.summary.updated_tracks, 0);
    assert_eq!(result.summary.missing_tracks, 0);

    let present_row = result
        .tracks
        .iter()
        .find(|track| track.id == track_id(1))
        .expect("present row survives");
    assert_eq!(present_row, &present, "unchanged row kept verbatim");

    let reappeared_row = result
        .tracks
        .iter()
        .find(|track| track.id == track_id(2))
        .expect("reappeared row survives");
    assert!(
        !reappeared_row.location.is_missing(),
        "a reappeared unchanged file is restored to Available"
    );
}

#[test]
fn rescan_with_no_on_disk_changes_reparses_nothing() {
    // End-to-end seam for #71: a first scan imports + records each file's
    // mtime; a second scan with nothing changed on disk must re-parse zero
    // files (the cold-scan cost is not paid again) yet still report every
    // track present.
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct CountingMetadataService {
        parses: AtomicUsize,
    }
    impl MetadataService for CountingMetadataService {
        fn read_initial_tags(&self, _path: &Path) -> MetadataResult<InitialTags> {
            self.parses.fetch_add(1, Ordering::SeqCst);
            Ok(InitialTags {
                metadata: TrackMetadata {
                    title: Some("Track".to_owned()),
                    ..TrackMetadata::default()
                },
                rating: Rating::unrated(),
                has_embedded_artwork: false,
            })
        }
        fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
            Ok(())
        }
        fn read_artwork(&self, _: &Path) -> MetadataResult<Option<Vec<u8>>> {
            Ok(None)
        }
    }

    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("a.mp3"), b"audio a").expect("write a");
    std::fs::write(root.join("b.flac"), b"audio b").expect("write b");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("store"));
    let metadata = Arc::new(CountingMetadataService::default());
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), metadata.clone())
        .expect("library services initialize");

    // First scan: both files are new, so both are parsed.
    let task = runtime
        .prepare_library_scan(root.clone())
        .expect("prepare scan 1");
    let result = run_library_scan_task(task).expect("run scan 1");
    runtime.apply_library_scan_result(result);
    assert_eq!(metadata.parses.load(Ordering::SeqCst), 2);
    assert_eq!(
        runtime.last_scan_summary().expect("summary 1").added_tracks,
        2
    );

    // Second scan, nothing changed on disk: zero re-parses, both present.
    let task = runtime
        .prepare_library_scan(root.clone())
        .expect("prepare scan 2");
    let result = run_library_scan_task(task).expect("run scan 2");
    runtime.apply_library_scan_result(result);
    assert_eq!(
        metadata.parses.load(Ordering::SeqCst),
        2,
        "an unchanged rescan must not re-parse any file"
    );
    let summary = runtime.last_scan_summary().expect("summary 2").clone();
    assert_eq!(summary.unchanged_tracks, 2);
    assert_eq!(summary.added_tracks, 0);
    assert_eq!(summary.updated_tracks, 0);
    assert_eq!(runtime.library_tracks().len(), 2);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_scan_preserves_existing_track_identity_for_known_location() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let track_path = root.join("track.mp3");
    std::fs::write(&track_path, b"not real audio").expect("write fake track");

    let track_id = track_id(7);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut existing_track = test_track(track_id, "track.mp3");
    existing_track.statistics.play_count = 12;
    assert_eq!(store.save_track(existing_track), Ok(()));

    let metadata_service = Arc::new(TestMetadataService);
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, metadata_service)
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::ScanLibrary {
            library_path: root.clone()
        }),
        Ok(CommandOutcome::Done)
    );

    let tracks = runtime.library_tracks();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].id, track_id);
    assert_eq!(tracks[0].statistics.play_count, 12);
    assert_eq!(
        runtime.last_scan_summary(),
        Some(&LibraryScanSummary {
            added_tracks: 0,
            updated_tracks: 1,
            unchanged_tracks: 0,
            missing_tracks: 0,
            skipped_unsupported_files: 0,
            failed_files: 0,
            missing_reconciliation_skipped: false,
            cancelled: false,
        })
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn scan_snapshot_cannot_clobber_newer_statistics_in_store_or_runtime() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("track.mp3"), b"not real audio").expect("write fake track");

    let track_id = track_id(8);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("store"));
    let existing = test_track(track_id, "track.mp3");
    store.save_track(existing).expect("seed track");
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    // `prepare` is the deterministic barrier: the task now owns its stale
    // pre-scan snapshot. Commit newer playback statistics before allowing
    // that task to reconcile and publish its result.
    let task = runtime
        .prepare_library_scan(root.clone())
        .expect("prepare scan");
    let newer_statistics = PlayStatistics {
        play_count: 41,
        ..PlayStatistics::default()
    };
    store
        .update_track_statistics(track_id, &newer_statistics)
        .expect("commit newer statistics");
    runtime.apply_track_updated(background_update(track_id));

    let result = run_library_scan_task(task).expect("run scan");
    runtime.apply_library_scan_result(result);

    assert_eq!(
        store
            .track(track_id)
            .expect("load stored track")
            .expect("stored track")
            .statistics
            .play_count,
        41
    );
    assert_eq!(runtime.library_tracks()[0].statistics.play_count, 41);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_scan_preserves_existing_track_identity_after_library_root_changes() {
    let root = unique_test_directory();
    let old_root = root.join("old-library");
    let new_root = root.join("new-library");
    let relative_path = "Artist/Album/track.mp3";
    let track_path = new_root.join(relative_path);
    std::fs::create_dir_all(track_path.parent().expect("test path has parent"))
        .expect("create test album directory");
    std::fs::write(&track_path, b"not real audio").expect("write fake track");

    let track_id = track_id(11);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut existing_track = test_track(track_id, relative_path);
    existing_track.statistics.play_count = 22;
    assert_eq!(store.save_track(existing_track), Ok(()));

    let settings_store = Box::new(TestSettingsStore::new(UserSettings::with_library_path(
        Some(old_root),
    )));
    let mut runtime =
        ApplicationRuntime::with_settings_store(settings_store).expect("load settings");
    runtime = runtime
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    // Startup no longer re-polls every track's on-disk existence (iTunes-
    // like lazy availability), so the loaded track keeps the persisted
    // Available flag here. The scan below is what reconciles availability
    // against the new library root.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(
            UserSettings::with_library_path(Some(new_root.clone()))
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::ScanLibrary {
            library_path: new_root.clone()
        }),
        Ok(CommandOutcome::Done)
    );

    let tracks = runtime.library_tracks();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].id, track_id);
    assert_eq!(tracks[0].statistics.play_count, 22);
    assert!(!tracks[0].location.is_missing());
    assert_eq!(
        runtime.last_scan_summary(),
        Some(&LibraryScanSummary {
            added_tracks: 0,
            updated_tracks: 1,
            unchanged_tracks: 0,
            missing_tracks: 0,
            skipped_unsupported_files: 0,
            failed_files: 0,
            missing_reconciliation_skipped: false,
            cancelled: false,
        })
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn managed_import_copies_external_files_into_planned_library_path() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join("source.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write external source");
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddExternalLibraryItems {
            paths: vec![source_path.clone()]
        }),
        Ok(CommandOutcome::Done)
    );

    // Import is a copy operation, not a link or move. The source may live on
    // another device; only the already-copied staging file is later published
    // inside the managed library filesystem.
    let expected_destination = library_root
        .join("Unknown Artist")
        .join("Unknown Album")
        .join("Track.flac");
    assert_eq!(
        std::fs::read(&expected_destination).expect("copied file exists"),
        b"audio bytes"
    );
    assert_eq!(
        std::fs::read(&source_path).expect("source remains untouched"),
        b"audio bytes"
    );
    assert_eq!(
        runtime.last_library_import_summary(),
        Some(&super::LibraryImportSummary {
            discovered_files: 1,
            imported_tracks: 1,
            duplicate_files: 0,
            failed_files: 0,
            cancelled: false,
            stopped_on_error: false,
        })
    );

    let tracks = runtime.library_tracks();
    assert_eq!(tracks.len(), 1);
    assert_eq!(
        tracks[0].location.relative_path.as_path(),
        std::path::Path::new("Unknown Artist/Unknown Album/Track.flac")
    );
    assert_eq!(tracks[0].rating, Rating::new(3).expect("valid rating"));
    assert_eq!(store.tracks().expect("store tracks"), tracks);
    assert_eq!(store.operation_log(), vec!["save_tracks", "flush_durable"]);
    assert_eq!(store.save_tracks_calls(), 1);
    assert_eq!(store.flush_durable_calls(), 1);

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

/// A library folder reached through a symbolic link (`~/Music` linked to a
/// data disk) is organized like any other: the file operations work on
/// the folder's real path.
#[test]
fn managed_import_works_in_a_library_folder_reached_through_a_link() {
    let test_root = unique_test_directory();
    let real_root = test_root.join("data-disk");
    let linked_root = test_root.join("Music");
    let external_root = test_root.join("external");
    std::fs::create_dir_all(&real_root).expect("create library folder");
    std::fs::create_dir_all(&external_root).expect("create external root");
    std::os::unix::fs::symlink(&real_root, &linked_root).expect("link the library folder");
    let source_path = external_root.join("source.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write external source");
    let store: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut settings = UserSettings::with_library_path(Some(linked_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddExternalLibraryItems {
            paths: vec![source_path]
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        std::fs::read(real_root.join("Unknown Artist/Unknown Album/Track.flac"))
            .expect("copied into the real folder"),
        b"audio bytes"
    );
    assert_eq!(
        runtime.settings().library_path(),
        Some(linked_root.as_path())
    );

    std::fs::remove_dir_all(test_root).expect("remove test root");
}

#[test]
fn managed_import_repairs_owned_staging_copy_not_external_source() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join("source.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write external source");
    let store: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let metadata_service = Arc::new(RepairingImportMetadataService::default());
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), metadata_service.clone())
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddExternalLibraryItems {
            paths: vec![source_path.clone()]
        }),
        Ok(CommandOutcome::Done)
    );

    let repaired_paths = metadata_service.repaired_paths();
    assert_eq!(repaired_paths.len(), 1);
    assert_ne!(repaired_paths[0], source_path);
    // Staged under the source's own name, in a workspace folder of its own
    // in the library folder.
    assert_eq!(
        repaired_paths[0].file_name(),
        Some(std::ffi::OsStr::new("source.flac"))
    );
    let workspace = repaired_paths[0].parent().expect("a staging folder");
    assert_eq!(workspace.parent(), Some(library_root.as_path()));
    assert!(
        workspace
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(".sustain-copy-"))
    );
    assert!(
        !workspace.exists(),
        "the staging folder is gone once published"
    );
    assert_eq!(
        std::fs::read(&source_path).expect("source remains untouched"),
        b"audio bytes"
    );

    let expected_destination = library_root
        .join("Unknown Artist")
        .join("Unknown Album")
        .join("Repaired Track.flac");
    assert_eq!(
        std::fs::read(&expected_destination).expect("copied file exists"),
        b"audio bytes"
    );
    assert_eq!(
        runtime.library_tracks()[0].metadata.title.as_deref(),
        Some("Repaired Track")
    );
    assert_eq!(
        store.tracks().expect("store tracks"),
        runtime.library_tracks()
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

/// An MP3 whose ID3v2.4 tag holds `frames`, each an id and its content
/// (the text encoding byte first, for a text frame).
fn mp3_with_id3v2_4_frames(frames: &[(&str, &[u8])]) -> Vec<u8> {
    fn synchsafe(value: usize) -> [u8; 4] {
        let value = u32::try_from(value).expect("a small tag");
        [
            ((value >> 21) & 0x7f) as u8,
            ((value >> 14) & 0x7f) as u8,
            ((value >> 7) & 0x7f) as u8,
            (value & 0x7f) as u8,
        ]
    }
    let mut body = Vec::new();
    for (id, content) in frames {
        body.extend_from_slice(id.as_bytes());
        body.extend_from_slice(&synchsafe(content.len()));
        body.extend_from_slice(&[0x00, 0x00]);
        body.extend_from_slice(content);
    }
    let mut bytes = b"ID3\x04\x00\x00".to_vec();
    bytes.extend_from_slice(&synchsafe(body.len()));
    bytes.extend_from_slice(&body);
    bytes.extend_from_slice(&mp3_frames());
    bytes
}

/// A managed import of `source` into an empty library at `library_root`,
/// read and repaired by `metadata_service`.
fn managed_import_with(
    metadata_service: Arc<dyn MetadataService>,
    library_root: &Path,
    source: &Path,
) -> super::LibraryImportResult {
    let result = managed_import_allowing_failures(metadata_service, library_root, source);
    assert!(result.failures.is_empty(), "{:?}", result.failures);
    result
}

/// Imports `source` into `library_root`, managed, failed files included.
fn managed_import_allowing_failures(
    metadata_service: Arc<dyn MetadataService>,
    library_root: &Path,
    source: &Path,
) -> super::LibraryImportResult {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut settings = UserSettings::with_library_path(Some(library_root.to_path_buf()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, metadata_service)
            .expect("library services initialize");
    let task = runtime
        .prepare_library_import(vec![source.to_path_buf()])
        .expect("import starts");
    super::run_library_import_task(task).expect("the import completes")
}

/// No folder Sustain stages in is left in `library_root`.
fn assert_no_workspace_left(library_root: &Path) {
    let left: Vec<_> = std::fs::read_dir(library_root)
        .expect("list the library folder")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(".sustain-"))
        .map(|entry| entry.path())
        .collect();
    assert_eq!(left, Vec::<PathBuf>::new());
}

#[test]
fn a_managed_import_repairs_a_malformed_tag_and_keeps_what_it_held() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join("bad timestamp.mp3");
    let source = mp3_with_id3v2_4_frames(&[("TIT2", b"\x00Good Title"), ("TDRC", b"\x0020XX")]);
    std::fs::write(&source_path, &source).expect("write external source");

    let result = managed_import_with(
        Arc::new(sustain_metadata::LoftyMetadataService),
        &library_root,
        &source_path,
    );

    assert_eq!(result.tracks.len(), 1);
    assert_eq!(
        result.tracks[0].metadata.title.as_deref(),
        Some("Good Title")
    );
    let copied = result.tracks[0].location.absolute_path(&library_root);
    assert_eq!(
        sustain_metadata::LoftyMetadataService
            .read_initial_tags_with_diagnostics(&copied)
            .expect("read the copy")
            .repair,
        None,
        "the copy is repaired"
    );
    assert_eq!(
        std::fs::read(&source_path).expect("read the source"),
        source,
        "the source is not"
    );
    assert_no_workspace_left(&library_root);

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn a_managed_import_titles_a_repaired_untitled_track_by_its_source_name() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join("Concert.mp3");
    std::fs::write(
        &source_path,
        mp3_with_id3v2_4_frames(&[("TDRC", b"\x0020XX")]),
    )
    .expect("write external source");

    let result = managed_import_with(
        Arc::new(sustain_metadata::LoftyMetadataService),
        &library_root,
        &source_path,
    );

    assert_eq!(result.tracks.len(), 1);
    assert_eq!(result.tracks[0].metadata.title.as_deref(), Some("Concert"));
    assert_eq!(
        sustain_metadata::LoftyMetadataService
            .read_initial_tags_with_diagnostics(
                &result.tracks[0].location.absolute_path(&library_root)
            )
            .expect("read the copy")
            .repair,
        None,
        "the copy is repaired"
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn a_managed_import_repairs_every_malformation_a_tag_has() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join("two faults.mp3");
    std::fs::write(
        &source_path,
        mp3_with_id3v2_4_frames(&[
            ("TIT2", b"\x00Real Title"),
            ("TALB", b"\x00Real Album"),
            ("TDRC", b"\x0020XX"),
            ("TCOM", b"\x03Bad \xff byte"),
        ]),
    )
    .expect("write external source");

    let result = managed_import_with(
        Arc::new(sustain_metadata::LoftyMetadataService),
        &library_root,
        &source_path,
    );

    assert_eq!(result.tracks.len(), 1);
    assert_eq!(
        result.tracks[0].metadata.title.as_deref(),
        Some("Real Title")
    );
    assert_eq!(
        result.tracks[0].metadata.album.as_deref(),
        Some("Real Album")
    );
    let copied = result.tracks[0].location.absolute_path(&library_root);
    assert_eq!(
        sustain_metadata::LoftyMetadataService
            .read_initial_tags_with_diagnostics(&copied)
            .expect("read the copy")
            .repair,
        None
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn a_managed_import_titles_a_dropped_link_by_the_name_it_was_dropped_by() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    std::fs::write(
        external_root.join("take.mp3"),
        mp3_with_id3v2_4_frames(&[("TDRC", b"\x0020XX")]),
    )
    .expect("write external source");
    std::os::unix::fs::symlink(
        external_root.join("take.mp3"),
        external_root.join("Concert.mp3"),
    )
    .expect("link the source");

    let result = managed_import_with(
        Arc::new(sustain_metadata::LoftyMetadataService),
        &library_root,
        &external_root.join("Concert.mp3"),
    );

    assert_eq!(result.tracks.len(), 1);
    assert_eq!(result.tracks[0].metadata.title.as_deref(), Some("Concert"));

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

/// Tags that say which file they were read from: a staged copy, or not.
struct TagsTellingWhereRead;

impl MetadataService for TagsTellingWhereRead {
    fn read_initial_tags(&self, path: &Path) -> MetadataResult<InitialTags> {
        let staged = path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|folder| folder.to_string_lossy().starts_with(".sustain-copy-"));
        Ok(initial_tags_with_title(if staged {
            "the copy"
        } else {
            "elsewhere"
        }))
    }

    fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
        Ok(())
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[test]
fn a_managed_import_takes_the_tags_of_the_copy_it_publishes() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    std::fs::write(external_root.join("source.flac"), b"audio").expect("write external source");

    let result = managed_import_with(
        Arc::new(TagsTellingWhereRead),
        &library_root,
        &external_root.join("source.flac"),
    );

    assert_eq!(result.tracks.len(), 1);
    assert_eq!(result.tracks[0].metadata.title.as_deref(), Some("the copy"));

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

/// A repair that rewrites the file, then fails as a directory sync after
/// the exchange can.
struct RepairFailingAfterRewrite;

impl MetadataService for RepairFailingAfterRewrite {
    fn read_initial_tags(&self, path: &Path) -> MetadataResult<InitialTags> {
        self.read_initial_tags_with_diagnostics(path)
            .map(|read| read.tags)
    }

    fn read_initial_tags_with_diagnostics(&self, path: &Path) -> MetadataResult<InitialTagRead> {
        let repaired = std::fs::read(path)
            .map_err(|_| sustain_metadata::MetadataError::ReadFailed)?
            == b"repaired";
        Ok(InitialTagRead {
            tags: initial_tags_with_title(if repaired { "Repaired" } else { "Fallback" }),
            repair: (!repaired).then_some(MetadataRepair::MalformedTag(
                MalformedTagError::BadTimestamp,
            )),
        })
    }

    fn repair_malformed_tags(&self, path: &Path, _repair: MetadataRepair) -> MetadataResult<bool> {
        let replacement = path.with_file_name(".sustain-test-replacement");
        std::fs::write(&replacement, b"repaired").expect("write the replacement");
        std::fs::rename(&replacement, path).expect("exchange it");
        Err(sustain_metadata::MetadataError::WriteFailed)
    }

    fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
        Ok(())
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[test]
fn a_managed_import_leaves_out_a_copy_its_repair_rewrote_then_failed_on() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join("source.flac");
    std::fs::write(&source_path, b"malformed").expect("write external source");

    let result = managed_import_allowing_failures(
        Arc::new(RepairFailingAfterRewrite),
        &library_root,
        &source_path,
    );

    assert!(result.tracks.is_empty(), "{:?}", result.tracks);
    assert_eq!(
        result.failures,
        vec![crate::ImportFailure {
            path: source_path.clone(),
            reason: crate::ImportFailureReason::CopyFailed,
        }]
    );
    assert_eq!(
        std::fs::read_dir(&library_root)
            .expect("list the library folder")
            .count(),
        0
    );
    assert_eq!(
        std::fs::read(&source_path).expect("read the source"),
        b"malformed"
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn a_managed_import_titles_a_track_whose_name_is_not_utf8_as_its_name_reads() {
    use std::os::unix::ffi::OsStrExt;

    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join(std::ffi::OsStr::from_bytes(b"Song\xe9.mp3"));
    std::fs::write(&source_path, mp3_frames()).expect("write external source");

    let result = managed_import_with(
        Arc::new(sustain_metadata::LoftyMetadataService),
        &library_root,
        &source_path,
    );

    assert_eq!(result.tracks.len(), 1);
    assert_eq!(
        result.tracks[0].metadata.title.as_deref(),
        Some("Song\u{fffd}")
    );
    assert_no_workspace_left(&library_root);

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn an_import_takes_no_file_sustain_left_in_its_workspace_for_a_track() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(library_root.join(".sustain-copy-1-2-0")).expect("create workspace");
    std::fs::write(library_root.join(".sustain-copy-1-2-0/song.flac"), b"audio")
        .expect("a copy an interrupted import left");
    std::fs::write(library_root.join("track.flac"), b"other audio").expect("write a track");

    assert_eq!(
        reference_imported_paths(&library_root, None, vec![library_root.clone()]),
        vec![PathBuf::from("track.flac")]
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn managed_import_save_tracks_failure_rolls_back_copied_files() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join("source.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write external source");
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store.set_fail_save_tracks(true);
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    let task = runtime
        .prepare_library_import(vec![source_path.clone()])
        .expect("prepare import");
    let result = run_library_import_task(task).expect("the refused file is reported");

    assert_eq!(
        result.failures,
        vec![super::ImportFailure {
            path: source_path.clone(),
            reason: super::ImportFailureReason::NotRecorded,
        }]
    );
    assert_eq!(
        result.summary,
        super::LibraryImportSummary {
            discovered_files: 1,
            failed_files: 1,
            stopped_on_error: true,
            ..super::LibraryImportSummary::default()
        }
    );
    assert_eq!(store.operation_log(), vec!["save_tracks"]);
    assert_eq!(store.save_tracks_calls(), 1);
    assert_eq!(store.flush_durable_calls(), 0);
    assert!(store.tracks().expect("store tracks").is_empty());
    assert!(
        !library_root
            .join("Unknown Artist/Unknown Album/Track.flac")
            .exists(),
        "copied file is rolled back when save_tracks fails"
    );
    assert!(
        !library_root.join("Unknown Artist").exists(),
        "rollback prunes directories created only for the failed import"
    );
    assert_eq!(
        std::fs::read(&source_path).expect("source remains intact"),
        b"audio bytes"
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn managed_import_flush_durable_failure_keeps_copied_files() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join("source.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write external source");
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store.set_fail_flush_durable(true);
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    let task = runtime
        .prepare_library_import(vec![source_path])
        .expect("prepare import");
    let result = run_library_import_task(task).expect("flush_durable failure returns saved rows");

    assert_eq!(
        result.summary,
        super::LibraryImportSummary {
            discovered_files: 1,
            imported_tracks: 1,
            duplicate_files: 0,
            failed_files: 0,
            cancelled: false,
            stopped_on_error: true,
        }
    );
    assert_eq!(result.tracks.len(), 1);
    assert_eq!(store.operation_log(), vec!["save_tracks", "flush_durable"]);
    assert_eq!(store.save_tracks_calls(), 1);
    assert_eq!(store.flush_durable_calls(), 1);
    assert_eq!(store.tracks().expect("store tracks").len(), 1);
    assert_eq!(
        std::fs::read(library_root.join("Unknown Artist/Unknown Album/Track.flac"))
            .expect("copied file remains after flush failure"),
        b"audio bytes"
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn managed_import_commits_large_batches_in_bounded_chunks_with_stable_progress() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_paths = write_numbered_flac_sources(&external_root, 65);
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");
    let task = runtime
        .prepare_library_import(source_paths)
        .expect("prepare import");
    let mut progress = Vec::new();

    let result = run_library_import_task_with_progress(task, |update| progress.push(update))
        .expect("chunked import completes");
    runtime.apply_library_import_result(result);

    assert_eq!(store.save_tracks_calls(), 3);
    assert_eq!(store.flush_durable_calls(), 3);
    assert_eq!(
        store.operation_log(),
        vec![
            "save_tracks",
            "flush_durable",
            "save_tracks",
            "flush_durable",
            "save_tracks",
            "flush_durable",
        ]
    );
    assert_eq!(progress.len(), 65);
    for (index, update) in progress.iter().enumerate() {
        assert_eq!(update.processed_files, index + 1);
        assert_eq!(update.total_files, 65);
    }
    assert_eq!(runtime.library_tracks().len(), 65);
    assert_eq!(store.tracks().expect("load tracks").len(), 65);
    assert_eq!(
        runtime.last_library_import_summary(),
        Some(&super::LibraryImportSummary {
            discovered_files: 65,
            imported_tracks: 65,
            duplicate_files: 0,
            failed_files: 0,
            cancelled: false,
            stopped_on_error: false,
        })
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn imported_tracks_and_a_cleared_bpm_wake_an_idle_analysis_sweep() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_paths = write_numbered_flac_sources(&external_root, 2);
    let store: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    settings.analysis.bpm = true;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");
    let (sink, progress) = async_channel::unbounded();
    runtime.set_analysis_progress_sink(sink);
    runtime
        .start_analysis_scheduler()
        .expect("start analysis scheduler");
    // The empty library leaves the sweep idle. From here on nothing but
    // a wake can make it poll the store again.
    assert_eq!(next_analysis_sweep_idle(&progress), 0);

    let task = runtime
        .prepare_library_import(source_paths)
        .expect("prepare import");
    let result = run_library_import_task(task).expect("import completes");
    runtime.apply_library_import_result(result);
    assert_eq!(next_analysis_sweep_idle(&progress), 2);

    // Clearing the BPM hands it back to analysis.
    let track_id = runtime.library_tracks()[0].id;
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateMetadata {
            track_id,
            change: Box::new(MetadataChange {
                bpm: FieldChange::Clear,
                ..MetadataChange::default()
            }),
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(next_analysis_sweep_idle(&progress), 1);

    runtime.shutdown_analysis_scheduler();
    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn a_track_with_no_decodable_audio_is_recorded_as_a_failed_analysis() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_paths = write_numbered_flac_sources(&external_root, 1);
    let store: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    settings.analysis.bpm = true;
    settings.analysis.key = true;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");
    let (sink, progress) = async_channel::unbounded();
    runtime.set_analysis_progress_sink(sink);
    runtime
        .start_analysis_scheduler()
        .expect("start analysis scheduler");
    assert_eq!(next_analysis_sweep_outcome(&progress), (0, 0));

    let task = runtime
        .prepare_library_import(source_paths)
        .expect("prepare import");
    let result = run_library_import_task(task).expect("import completes");
    runtime.apply_library_import_result(result);
    assert_eq!(
        next_analysis_sweep_outcome(&progress),
        (0, 1),
        "an undecodable file is a failed analysis, not one that found nothing"
    );

    runtime.shutdown_analysis_scheduler();
    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

/// Wait for the analysis sweep to go idle and return how many tracks
/// its run attempted. The fixture files hold no decodable audio, so an
/// attempt may land as completed or failed; both count.
fn next_analysis_sweep_idle(progress: &async_channel::Receiver<crate::AnalysisProgress>) -> u32 {
    let (completed, failed) = next_analysis_sweep_outcome(progress);
    completed + failed
}

/// Wait for the analysis sweep to go idle and return how many of its
/// run's tracks were analysed and how many failed.
fn next_analysis_sweep_outcome(
    progress: &async_channel::Receiver<crate::AnalysisProgress>,
) -> (u32, u32) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        match progress.try_recv() {
            Ok(crate::AnalysisProgress::Idle {
                completed, failed, ..
            }) => return (completed, failed),
            Ok(crate::AnalysisProgress::Tick { .. }) => {}
            Ok(crate::AnalysisProgress::PersistenceError { detail }) => {
                panic!("analysis sweep failed to persist: {detail}")
            }
            Err(async_channel::TryRecvError::Empty) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(error) => panic!("analysis sweep did not go idle in time: {error:?}"),
        }
    }
}

#[test]
fn managed_import_save_failure_after_committed_chunk_keeps_committed_tracks() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_paths = write_numbered_flac_sources(&external_root, 33);
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store.set_fail_save_tracks_on_call(2);
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");
    let task = runtime
        .prepare_library_import(source_paths)
        .expect("prepare import");

    let result = run_library_import_task(task).expect("committed chunk returns as partial result");
    runtime.apply_library_import_result(result);

    assert_eq!(
        store.operation_log(),
        vec!["save_tracks", "flush_durable", "save_tracks"]
    );
    assert_eq!(store.save_tracks_calls(), 2);
    assert_eq!(store.flush_durable_calls(), 1);
    assert_eq!(runtime.library_tracks().len(), 32);
    assert_eq!(store.tracks().expect("load tracks").len(), 32);
    assert_eq!(regular_file_count(&library_root), 32);
    assert_eq!(
        runtime.last_library_import_summary(),
        Some(&super::LibraryImportSummary {
            discovered_files: 33,
            imported_tracks: 32,
            duplicate_files: 0,
            failed_files: 1,
            cancelled: false,
            stopped_on_error: true,
        })
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn managed_import_revalidates_root_before_worker_filesystem_mutation() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let source_path = external_root.join("source.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write external source");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let validator = ManagedLibraryFilesystemValidator::fail_after(
        1,
        ManagedLibraryFilesystemError::HardLinkFailed,
    );
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_managed_library_filesystem_validator(validator)
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    let task = runtime
        .prepare_library_import(vec![source_path.clone()])
        .expect("preparation validates the first root state");
    let error = run_library_import_task(task).expect_err("worker revalidation rejects remount");
    assert_eq!(
        error,
        ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported(
            ManagedLibraryFilesystemError::HardLinkFailed
        )
    );
    runtime.fail_library_import(error);

    assert_eq!(
        std::fs::read(&source_path).expect("source intact"),
        b"audio bytes"
    );
    assert!(runtime.library_tracks().is_empty());
    assert_eq!(store.tracks(), Ok(Vec::new()));
    assert_eq!(
        runtime.notifications().persistent_stack()[0].category,
        NotificationCategory::ManagedLibraryFilesystem
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn managed_import_skips_duplicate_content_hashes_in_same_batch() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let first_source = external_root.join("first.flac");
    let second_source = external_root.join("second.flac");
    std::fs::write(&first_source, b"same audio").expect("write first source");
    std::fs::write(&second_source, b"same audio").expect("write second source");
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddExternalLibraryItems {
            paths: vec![first_source, second_source]
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(runtime.library_tracks().len(), 1);
    assert_eq!(
        runtime.last_library_import_summary(),
        Some(&super::LibraryImportSummary {
            discovered_files: 2,
            imported_tracks: 1,
            duplicate_files: 1,
            failed_files: 0,
            cancelled: false,
            stopped_on_error: false,
        })
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn cancelling_reference_import_keeps_the_failures_already_found() {
    let test_root = unique_test_directory();
    // Named so the outside file sorts, and is examined, first.
    let external_root = test_root.join("a-outside");
    let library_root = test_root.join("b-library");
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let outside = external_root.join("outside.flac");
    let inside = library_root.join("inside.flac");
    std::fs::write(&outside, b"outside audio").expect("write outside source");
    std::fs::write(&inside, b"inside audio").expect("write inside source");
    let settings = UserSettings::with_library_path(Some(library_root.clone()));
    let store: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");
    let task = runtime
        .prepare_library_import(vec![outside.clone(), inside])
        .expect("prepare import");

    let result = run_library_import_task_with_progress(task, |update| {
        if update.processed_files == 1 {
            runtime.request_background_task_cancellation();
        }
    })
    .expect("cancelled import completes");

    assert_eq!(
        result.failures,
        vec![super::ImportFailure {
            path: outside,
            reason: super::ImportFailureReason::OutsideLibraryFolder,
        }]
    );
    assert_eq!(
        result.summary,
        super::LibraryImportSummary {
            discovered_files: 2,
            imported_tracks: 0,
            duplicate_files: 0,
            failed_files: 1,
            cancelled: true,
            stopped_on_error: false,
        }
    );
    assert!(store.tracks().expect("load tracks").is_empty());

    std::fs::remove_dir_all(test_root).expect("remove test root");
}

#[test]
fn cancelling_managed_import_keeps_completed_tracks_and_reports_progress() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let first_source = external_root.join("first.flac");
    let second_source = external_root.join("second.flac");
    std::fs::write(&first_source, b"first audio").expect("write first source");
    std::fs::write(&second_source, b"second audio").expect("write second source");
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");
    let task = runtime
        .prepare_library_import(vec![first_source, second_source])
        .expect("prepare import");
    let mut progress = Vec::new();

    let result = run_library_import_task_with_progress(task, |update| {
        progress.push(update);
        if update.processed_files == 1 {
            runtime.request_background_task_cancellation();
        }
    })
    .expect("cancelled import completes");
    runtime.apply_library_import_result(result);

    assert_eq!(progress.len(), 1);
    assert_eq!(progress[0].processed_files, 1);
    assert_eq!(progress[0].total_files, 2);
    assert_eq!(runtime.library_tracks().len(), 1);
    assert_eq!(store.tracks().expect("load tracks").len(), 1);
    assert_eq!(store.operation_log(), vec!["save_tracks", "flush_durable"]);
    assert_eq!(store.save_tracks_calls(), 1);
    assert_eq!(store.flush_durable_calls(), 1);
    assert_eq!(
        runtime.last_library_import_summary(),
        Some(&super::LibraryImportSummary {
            discovered_files: 2,
            imported_tracks: 1,
            duplicate_files: 0,
            failed_files: 0,
            cancelled: true,
            stopped_on_error: false,
        })
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn managed_import_lazily_hashes_same_size_existing_tracks_for_duplicates() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let existing_path = library_root.join("existing.flac");
    let source_path = external_root.join("source.flac");
    std::fs::write(&existing_path, b"same audio").expect("write existing track");
    std::fs::write(&source_path, b"same audio").expect("write external source");

    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let existing_track = test_track(track_id(7), "existing.flac");
    assert_eq!(store.save_track(existing_track.clone()), Ok(()));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddExternalLibraryItems {
            paths: vec![source_path]
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(runtime.library_tracks(), &[existing_track]);
    assert_eq!(
        runtime.last_library_import_summary(),
        Some(&super::LibraryImportSummary {
            discovered_files: 1,
            imported_tracks: 0,
            duplicate_files: 1,
            failed_files: 0,
            cancelled: false,
            stopped_on_error: false,
        })
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn managed_import_skips_strict_exact_duplicate_already_on_disk_without_a_row() {
    // The disk is ground truth even when the database does not know a
    // file. After dropping the database, the library folder still holds
    // every copied file; importing one of those again before a scan
    // re-indexes it used to find the canonical name free of any row, bump
    // to a numbered name, and write a byte-identical copy. With no row to
    // dedup against, the disk-anchored guard in plan_destination catches
    // the identical occupant and skips it.
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    let canonical_dir = library_root.join("Unknown Artist").join("Unknown Album");
    std::fs::create_dir_all(&canonical_dir).expect("create canonical dir");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let canonical_path = canonical_dir.join("Track.flac");
    let source_path = external_root.join("source.flac");
    std::fs::write(&canonical_path, b"same audio").expect("write orphan library file");
    std::fs::write(&source_path, b"same audio").expect("write external source");

    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddExternalLibraryItems {
            paths: vec![source_path]
        }),
        Ok(CommandOutcome::Done)
    );

    assert!(
        runtime.library_tracks().is_empty(),
        "an already-present file must not be imported as a new row"
    );
    assert!(
        !canonical_dir.join("Track 2.flac").exists(),
        "import must not write a byte-identical numbered copy"
    );
    assert_eq!(
        runtime.last_library_import_summary(),
        Some(&super::LibraryImportSummary {
            discovered_files: 1,
            imported_tracks: 0,
            duplicate_files: 1,
            failed_files: 0,
            cancelled: false,
            stopped_on_error: false,
        })
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn managed_import_takes_no_link_named_unlike_its_target_for_the_track_already_there() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    let canonical_dir = library_root.join("Unknown Artist").join("Unknown Album");
    std::fs::create_dir_all(&canonical_dir).expect("create canonical dir");
    std::fs::create_dir_all(&external_root).expect("create external root");
    std::fs::write(library_root.join("backup.bin"), b"same audio").expect("write backup");
    std::os::unix::fs::symlink(
        library_root.join("backup.bin"),
        canonical_dir.join("Track.flac"),
    )
    .expect("a link at the planned destination, to a file a scan does not take");
    let source_path = external_root.join("source.flac");
    std::fs::write(&source_path, b"same audio").expect("write external source");

    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddExternalLibraryItems {
            paths: vec![source_path]
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(runtime.library_tracks().len(), 1);
    assert!(canonical_dir.join("Track 2.flac").is_file());

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn unmanaged_external_import_indexes_library_files_in_place() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let source_path = library_root.join("source.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write source");
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddExternalLibraryItems {
            paths: vec![source_path.clone()]
        }),
        Ok(CommandOutcome::Done)
    );

    let tracks = runtime.library_tracks();
    assert_eq!(tracks.len(), 1);
    assert_eq!(
        tracks[0].location.relative_path.as_path(),
        Path::new("source.flac")
    );
    assert_eq!(store.tracks().expect("store tracks"), tracks);
    assert_eq!(store.operation_log(), vec!["save_tracks"]);
    assert_eq!(store.save_tracks_calls(), 1);
    assert_eq!(store.flush_durable_calls(), 0);
    assert_eq!(
        runtime.last_library_import_summary(),
        Some(&super::LibraryImportSummary {
            discovered_files: 1,
            imported_tracks: 1,
            duplicate_files: 0,
            failed_files: 0,
            cancelled: false,
            stopped_on_error: false,
        })
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn unmanaged_external_import_skips_files_outside_library_path_and_reports_them() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let outside_path = external_root.join("outside.flac");
    let inside_path = library_root.join("inside.flac");
    std::fs::write(&outside_path, b"outside bytes").expect("write outside source");
    std::fs::write(&inside_path, b"inside bytes").expect("write inside source");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    let task = runtime
        .prepare_library_import(vec![outside_path.clone(), inside_path])
        .expect("import starts");
    let result = super::run_library_import_task(task).expect("the import completes");

    assert_eq!(
        result.failures,
        vec![super::ImportFailure {
            path: outside_path,
            reason: super::ImportFailureReason::OutsideLibraryFolder,
        }]
    );
    assert_eq!(result.summary.imported_tracks, 1);
    assert_eq!(result.summary.failed_files, 1);
    assert!(!result.summary.stopped_on_error);
    assert_eq!(
        result.tracks[0].location.relative_path.as_path(),
        std::path::Path::new("inside.flac")
    );
    assert_eq!(store.tracks().expect("store tracks"), result.tracks);

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

/// The library paths a reference import of `paths` into `library_root`
/// adds, after one of `existing` already in the library.
fn reference_imported_paths(
    library_root: &Path,
    existing: Option<&Path>,
    paths: Vec<PathBuf>,
) -> Vec<PathBuf> {
    reference_imported_paths_reading_with(
        Arc::new(TestMetadataService),
        library_root,
        existing,
        paths,
    )
}

fn reference_imported_paths_reading_with(
    metadata_service: Arc<dyn MetadataService>,
    library_root: &Path,
    existing: Option<&Path>,
    paths: Vec<PathBuf>,
) -> Vec<PathBuf> {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.to_path_buf())),
    )))
    .expect("load settings")
    .with_library_services(store, metadata_service)
    .expect("library services initialize");
    if let Some(existing) = existing {
        assert_eq!(
            runtime.handle_command(ApplicationCommand::AddExternalLibraryItems {
                paths: vec![existing.to_path_buf()]
            }),
            Ok(CommandOutcome::Done)
        );
    }
    let task = runtime
        .prepare_library_import(paths)
        .expect("import starts");
    let result = super::run_library_import_task(task).expect("the import completes");
    assert!(result.failures.is_empty(), "{:?}", result.failures);
    result
        .tracks
        .iter()
        .map(|track| track.location.relative_path.to_path_buf())
        .collect()
}

#[test]
fn a_reference_import_names_a_linked_folder_track_as_the_library_folder_does() {
    let library_root = unique_test_directory();
    let elsewhere = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(elsewhere.join("album")).expect("create linked folder");
    std::fs::write(elsewhere.join("album/song.flac"), b"audio").expect("write linked track");
    std::os::unix::fs::symlink(elsewhere.join("album"), library_root.join("album"))
        .expect("link the folder into the library");

    assert_eq!(
        reference_imported_paths(&library_root, None, vec![library_root.join("album")]),
        vec![PathBuf::from("album/song.flac")]
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_reference_import_through_a_link_to_a_library_file_adds_nothing() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(library_root.join("real")).expect("create library folder");
    let real = library_root.join("real/song.flac");
    std::fs::write(&real, b"audio").expect("write track");
    std::os::unix::fs::symlink(library_root.join("real"), library_root.join("alias"))
        .expect("alias the folder");

    assert_eq!(
        reference_imported_paths(&library_root, Some(&real), vec![library_root.join("alias")]),
        Vec::<PathBuf>::new()
    );
    assert_eq!(
        reference_imported_paths(&library_root, None, vec![library_root.join("alias")]),
        vec![PathBuf::from("real/song.flac")],
        "a file in the library folder is referenced where it is"
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn a_reference_import_of_a_file_and_its_library_link_keeps_the_link() {
    // The file's own path sorts before the library's link to it.
    let base = unique_test_directory();
    let library_root = base.join("z-library");
    let elsewhere = base.join("a-elsewhere");
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&elsewhere).expect("create linked folder");
    let file = elsewhere.join("song.flac");
    std::fs::write(&file, b"audio").expect("write linked track");
    std::os::unix::fs::symlink(&file, library_root.join("song.flac")).expect("link the file");

    assert_eq!(
        reference_imported_paths(
            &library_root,
            None,
            vec![file, library_root.join("song.flac")]
        ),
        vec![PathBuf::from("song.flac")]
    );

    std::fs::remove_dir_all(base).expect("remove test folders");
}

#[test]
fn a_reference_import_of_a_folder_and_its_library_link_keeps_the_link() {
    // The file's own path sorts before the library's link to it.
    let base = unique_test_directory();
    let library_root = base.join("z-library");
    let elsewhere = base.join("a-elsewhere");
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(elsewhere.join("album")).expect("create linked folder");
    std::fs::write(elsewhere.join("album/song.flac"), b"audio").expect("write linked track");
    std::os::unix::fs::symlink(elsewhere.join("album"), library_root.join("album"))
        .expect("link the folder");

    assert_eq!(
        reference_imported_paths(
            &library_root,
            None,
            vec![elsewhere.join("album"), library_root.join("album")]
        ),
        vec![PathBuf::from("album/song.flac")]
    );

    std::fs::remove_dir_all(base).expect("remove test folders");
}

#[test]
fn a_reference_import_names_a_file_the_same_whatever_the_drop_order() {
    let library_root = unique_test_directory();
    let elsewhere = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&elsewhere).expect("create linked folder");
    std::fs::write(elsewhere.join("song.flac"), b"audio").expect("write linked track");
    for name in ["a.flac", "z.flac"] {
        std::os::unix::fs::symlink(elsewhere.join("song.flac"), library_root.join(name))
            .expect("link the file");
    }

    for drop in [["a.flac", "z.flac"], ["z.flac", "a.flac"]] {
        assert_eq!(
            reference_imported_paths(
                &library_root,
                None,
                drop.iter().map(|name| library_root.join(name)).collect()
            ),
            vec![PathBuf::from("a.flac")]
        );
    }

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

pub(crate) fn mp3_frames() -> Vec<u8> {
    let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
    frame.resize(417, 0);
    frame.repeat(4)
}

#[test]
fn a_reference_import_takes_no_link_named_unlike_what_it_links_to() {
    let library_root = unique_test_directory();
    let elsewhere = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&elsewhere).expect("create linked folder");
    std::fs::write(elsewhere.join("song.mp3"), mp3_frames()).expect("write MP3 frames");
    std::fs::write(elsewhere.join("audio"), mp3_frames()).expect("write MP3 frames");
    for (name, target) in [
        ("a.flac", "song.mp3"),
        ("b.mp3", "song.mp3"),
        ("c.mp3", "audio"),
    ] {
        std::os::unix::fs::symlink(elsewhere.join(target), library_root.join(name))
            .expect("link the file");
    }

    assert_eq!(
        reference_imported_paths_reading_with(
            Arc::new(sustain_metadata::LoftyMetadataService),
            &library_root,
            None,
            vec![library_root.clone()]
        ),
        vec![PathBuf::from("b.mp3")]
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_managed_import_takes_no_link_named_unlike_what_it_links_to() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(external_root.join("drop")).expect("create external root");
    std::fs::write(external_root.join("song.mp3"), mp3_frames()).expect("write MP3 frames");
    std::fs::write(external_root.join("audio"), mp3_frames().repeat(2)).expect("write MP3 frames");
    for (name, target) in [
        ("a.flac", "song.mp3"),
        ("b.mp3", "song.mp3"),
        ("c.mp3", "audio"),
    ] {
        std::os::unix::fs::symlink(
            external_root.join(target),
            external_root.join("drop").join(name),
        )
        .expect("link the file");
    }
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(sustain_metadata::LoftyMetadataService))
            .expect("library services initialize");

    let task = runtime
        .prepare_library_import(vec![external_root.join("drop")])
        .expect("import starts");
    let result = super::run_library_import_task(task).expect("the import completes");
    assert!(result.failures.is_empty(), "{:?}", result.failures);
    assert_eq!(result.tracks.len(), 1);
    assert_eq!(
        result.tracks[0]
            .location
            .relative_path
            .as_path()
            .extension()
            .and_then(|extension| extension.to_str()),
        Some("mp3")
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

/// A reference import of `paths` into the library at `library_root`, which
/// holds `tracks`.
fn reference_import_into(
    library_root: &Path,
    tracks: &[Track],
    paths: Vec<PathBuf>,
) -> super::LibraryImportResult {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    store
        .save_tracks(tracks)
        .expect("the library holds its tracks");
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.to_path_buf())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize");
    let task = runtime
        .prepare_library_import(paths)
        .expect("import starts");
    let result = super::run_library_import_task(task).expect("the import completes");
    assert!(result.failures.is_empty(), "{:?}", result.failures);
    result
}

#[test]
fn a_reference_import_knows_a_track_the_library_holds_through_a_folder_alias() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(library_root.join("real")).expect("create library folder");
    std::fs::write(library_root.join("real/song.flac"), b"audio").expect("write track");
    std::os::unix::fs::symlink(library_root.join("real"), library_root.join("alias"))
        .expect("alias the folder");

    let result = reference_import_into(
        &library_root,
        &[test_track(track_id(1), "alias/song.flac")],
        vec![library_root.clone()],
    );

    assert_eq!(result.tracks, Vec::new());
    assert_eq!(result.summary.duplicate_files, 1);

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn a_reference_import_of_a_library_folder_by_its_resolved_path_knows_its_tracks() {
    let base = unique_test_directory();
    std::fs::create_dir_all(base.join("disk/sub/real")).expect("create library folder");
    std::fs::write(base.join("disk/sub/real/song.flac"), b"audio").expect("write track");
    std::os::unix::fs::symlink(base.join("disk/sub/real"), base.join("disk/sub/alias"))
        .expect("alias the folder");
    std::os::unix::fs::symlink(base.join("disk"), base.join("Music"))
        .expect("the library path is a link");

    let result = reference_import_into(
        &base.join("Music"),
        &[test_track(track_id(1), "sub/alias/song.flac")],
        vec![base.join("disk/sub")],
    );

    assert_eq!(result.tracks, Vec::new());
    assert_eq!(result.summary.duplicate_files, 1);

    std::fs::remove_dir_all(base).expect("remove test folders");
}

#[test]
fn a_reference_import_of_a_link_to_the_library_keeps_its_linked_albums() {
    let base = unique_test_directory();
    std::fs::create_dir_all(base.join("music")).expect("create library root");
    std::fs::create_dir_all(base.join("archive/album")).expect("create archive");
    std::fs::write(base.join("archive/album/song.flac"), b"audio").expect("write track");
    std::os::unix::fs::symlink(base.join("archive/album"), base.join("music/album"))
        .expect("link the album into the library");
    std::os::unix::fs::symlink(base.join("music"), base.join("shortcut"))
        .expect("a shortcut to the library");

    assert_eq!(
        reference_import_into(&base.join("music"), &[], vec![base.join("shortcut")])
            .tracks
            .iter()
            .map(|track| track.location.relative_path.to_path_buf())
            .collect::<Vec<_>>(),
        vec![PathBuf::from("album/song.flac")]
    );

    std::fs::remove_dir_all(base).expect("remove test folders");
}

#[test]
fn a_reference_import_knows_a_track_by_a_link_to_another_name_of_its_file() {
    let library_root = unique_test_directory();
    let elsewhere = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&elsewhere).expect("create external folder");
    std::fs::write(library_root.join("song.flac"), b"audio").expect("write track");
    std::fs::hard_link(library_root.join("song.flac"), elsewhere.join("song.flac"))
        .expect("another name for the file, outside the library");
    std::os::unix::fs::symlink(
        library_root.join("song.flac"),
        library_root.join("alias.flac"),
    )
    .expect("a link to the track");

    let result = reference_import_into(
        &library_root,
        &[test_track(track_id(1), "song.flac")],
        vec![library_root.join("alias.flac"), elsewhere.join("song.flac")],
    );

    assert_eq!(result.tracks, Vec::new());
    assert_eq!(result.summary.duplicate_files, 1);

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(elsewhere).expect("remove external folder");
}

#[test]
fn a_reference_import_of_a_folder_holding_the_library_keeps_its_linked_albums() {
    let base = unique_test_directory();
    std::fs::create_dir_all(base.join("collection/library")).expect("create library root");
    std::fs::create_dir_all(base.join("collection/archive/album")).expect("create archive");
    std::fs::write(base.join("collection/archive/album/song.flac"), b"audio")
        .expect("write archived track");
    std::os::unix::fs::symlink(
        base.join("collection/archive/album"),
        base.join("collection/library/album"),
    )
    .expect("link the album into the library");
    let library_root = base.join("collection/library");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize");
    let task = runtime
        .prepare_library_import(vec![base.join("collection")])
        .expect("import starts");
    let result = super::run_library_import_task(task).expect("the import completes");

    assert_eq!(
        result
            .tracks
            .iter()
            .map(|track| track.location.relative_path.to_path_buf())
            .collect::<Vec<_>>(),
        vec![PathBuf::from("album/song.flac")]
    );

    std::fs::remove_dir_all(base).expect("remove test folders");
}

#[test]
fn a_reference_import_names_a_file_where_no_link_leads_as_a_scan_does() {
    let library_root = unique_test_directory();
    let elsewhere = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&elsewhere).expect("create external folder");
    std::fs::write(elsewhere.join("song.flac"), b"audio").expect("write external track");
    std::fs::hard_link(elsewhere.join("song.flac"), library_root.join("z.flac"))
        .expect("a second name for the file in the library");
    std::os::unix::fs::symlink(elsewhere.join("song.flac"), library_root.join("a.flac"))
        .expect("a link to the file");

    assert_eq!(
        reference_imported_paths(&library_root, None, vec![library_root.clone()]),
        vec![PathBuf::from("z.flac")]
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(elsewhere).expect("remove external folder");
}

#[test]
fn a_managed_import_takes_a_file_a_broken_track_link_leads_to_for_new() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    std::fs::write(external_root.join("other.flac"), b"audio").expect("write dropped file");
    // The track's link was turned to a file of another kind: the track is
    // gone, and the file is not it.
    std::os::unix::fs::symlink(
        external_root.join("other.flac"),
        library_root.join("song.mp3"),
    )
    .expect("link the track");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    store
        .save_tracks(&[test_track(track_id(1), "song.mp3")])
        .expect("the library holds the track");
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");

    let task = runtime
        .prepare_library_import(vec![external_root.join("other.flac")])
        .expect("import starts");
    let result = super::run_library_import_task(task).expect("the import completes");

    assert!(result.failures.is_empty(), "{:?}", result.failures);
    assert_eq!(result.tracks.len(), 1);
    assert_eq!(result.summary.duplicate_files, 0);

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn a_managed_import_names_a_linked_folder_the_same_whatever_the_drop_order() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(external_root.join("album")).expect("create external album");
    std::fs::write(external_root.join("album/bad.mp3"), b"not audio").expect("write bad file");
    for name in ["a", "z"] {
        std::os::unix::fs::symlink(external_root.join("album"), external_root.join(name))
            .expect("link the album");
    }

    for drop in [["a", "z"], ["z", "a"]] {
        let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
        let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
        settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
        let mut runtime =
            ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
                .expect("load settings")
                .with_library_services(store, Arc::new(sustain_metadata::LoftyMetadataService))
                .expect("library services initialize");
        let task = runtime
            .prepare_library_import(drop.iter().map(|name| external_root.join(name)).collect())
            .expect("import starts");
        let result = super::run_library_import_task(task).expect("the import completes");

        assert_eq!(
            result
                .failures
                .iter()
                .map(|failure| failure.path.clone())
                .collect::<Vec<_>>(),
            vec![external_root.join("a/bad.mp3")]
        );
    }

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn a_reference_import_names_a_linked_folder_the_same_whatever_the_drop_order() {
    let library_root = unique_test_directory();
    let elsewhere = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(elsewhere.join("album")).expect("create linked folder");
    std::fs::write(elsewhere.join("album/song.flac"), b"audio").expect("write linked track");
    for name in ["a", "z"] {
        std::os::unix::fs::symlink(elsewhere.join("album"), library_root.join(name))
            .expect("link the folder");
    }

    for drop in [["a", "z"], ["z", "a"]] {
        assert_eq!(
            reference_imported_paths(
                &library_root,
                None,
                drop.iter().map(|name| library_root.join(name)).collect()
            ),
            vec![PathBuf::from("a/song.flac")]
        );
    }

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_reference_import_of_a_folder_holding_a_link_and_of_its_target_keeps_the_link() {
    let library_root = unique_test_directory();
    let elsewhere = unique_test_directory();
    std::fs::create_dir_all(library_root.join("music")).expect("create library folder");
    std::fs::create_dir_all(elsewhere.join("album")).expect("create linked folder");
    std::fs::write(elsewhere.join("album/song.flac"), b"audio").expect("write linked track");
    std::os::unix::fs::symlink(elsewhere.join("album"), library_root.join("music/album"))
        .expect("link the folder");

    assert_eq!(
        reference_imported_paths(
            &library_root,
            None,
            vec![library_root.join("music"), elsewhere.join("album")]
        ),
        vec![PathBuf::from("music/album/song.flac")]
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(elsewhere).expect("remove linked folder");
}

#[test]
fn a_managed_import_of_a_link_copies_what_it_links_to() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    std::fs::write(external_root.join("source.flac"), b"audio bytes").expect("write source");
    let link = external_root.join("link.flac");
    std::os::unix::fs::symlink(external_root.join("source.flac"), &link).expect("link the file");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddExternalLibraryItems { paths: vec![link] }),
        Ok(CommandOutcome::Done)
    );

    let copy = library_root.join("Unknown Artist/Unknown Album/Track.flac");
    assert!(
        !std::fs::symlink_metadata(&copy)
            .expect("copied file exists")
            .file_type()
            .is_symlink()
    );
    assert_eq!(std::fs::read(&copy).expect("read copy"), b"audio bytes");
    assert_eq!(runtime.library_tracks().len(), 1);

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn managed_import_skips_unreadable_files_and_imports_the_rest() {
    let library_root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let first = external_root.join("first.flac");
    let broken = external_root.join("broken.flac");
    let last = external_root.join("last.flac");
    let vanished = external_root.join("vanished.flac");
    std::fs::write(&first, b"first bytes").expect("write first source");
    std::fs::write(&broken, b"broken bytes").expect("write broken source");
    std::fs::write(&last, b"last bytes").expect("write last source");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(
                store.clone(),
                Arc::new(UnreadableTagsMetadataService {
                    unreadable_stem: "broken",
                }),
            )
            .expect("library services initialize");

    let task = runtime
        .prepare_library_import(vec![external_root.clone(), vanished.clone()])
        .expect("import starts");
    let result = super::run_library_import_task(task).expect("the import completes");

    assert_eq!(
        result.failures,
        vec![
            super::ImportFailure {
                path: vanished,
                reason: super::ImportFailureReason::Unreadable,
            },
            super::ImportFailure {
                path: broken,
                reason: super::ImportFailureReason::UnreadableTags,
            },
        ]
    );
    assert_eq!(
        result.summary,
        super::LibraryImportSummary {
            discovered_files: 3,
            imported_tracks: 2,
            duplicate_files: 0,
            failed_files: 2,
            cancelled: false,
            stopped_on_error: false,
        }
    );
    let mut titles = result
        .tracks
        .iter()
        .filter_map(|track| track.metadata.title.clone())
        .collect::<Vec<_>>();
    titles.sort();
    assert_eq!(titles, ["first", "last"]);
    assert_eq!(store.tracks().expect("store tracks"), result.tracks);
    // The skipped file left nothing behind in the library folder.
    let mut library_files = Vec::new();
    collect_files(&library_root, &mut library_files);
    assert_eq!(library_files.len(), 2, "{library_files:?}");

    std::fs::remove_dir_all(library_root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

fn collect_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(directory).expect("read test directory") {
        let path = entry.expect("test directory entry").path();
        if path.is_dir() {
            collect_files(&path, files);
        } else {
            files.push(path);
        }
    }
}

fn organized_test_track(id: i64, relative_path: &str) -> Track {
    let mut track = test_track(track_id(id), relative_path);
    track.metadata.artist = Some("Artist".to_owned());
    track.metadata.album = Some("Album".to_owned());
    track.metadata.title = Some("Song".to_owned());
    track.metadata.track_number = Some(1);
    track
}

fn managed_runtime_over(library_root: &Path, store: Arc<SqliteLibraryStore>) -> ApplicationRuntime {
    let mut settings = UserSettings::with_library_path(Some(library_root.to_path_buf()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
        .expect("load settings")
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize")
}

#[test]
fn consolidation_cancelled_before_it_starts_moves_and_journals_nothing() {
    let library_root = unique_test_directory();
    let source_path = library_root.join("Loose/loose.flac");
    std::fs::create_dir_all(source_path.parent().expect("source parent"))
        .expect("create source parent");
    std::fs::write(&source_path, b"audio bytes").expect("write existing file");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(
        store.save_track(organized_test_track(21, "Loose/loose.flac")),
        Ok(())
    );
    let mut runtime = managed_runtime_over(&library_root, store);

    let task = runtime
        .prepare_library_consolidation()
        .expect("prepare consolidation");
    runtime.request_background_task_cancellation();
    let result = run_library_consolidation_task(task).expect("run consolidation");

    assert_eq!(
        result.summary,
        LibraryConsolidationSummary {
            cancelled: true,
            ..LibraryConsolidationSummary::default()
        }
    );
    assert_eq!(
        std::fs::read(&source_path).expect("source stays in place"),
        b"audio bytes"
    );
    let mut remaining = Vec::new();
    collect_files(&library_root, &mut remaining);
    assert_eq!(remaining, vec![source_path], "no journal or recovery link");

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn consolidation_restoring_a_track_wakes_an_idle_analysis_sweep() {
    let library_root = unique_test_directory();
    let organized_path = library_root.join("Artist/Album/01 Song.flac");
    std::fs::create_dir_all(organized_path.parent().expect("organized parent"))
        .expect("create organized parent");
    std::fs::write(&organized_path, b"audio bytes").expect("write returned file");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = organized_test_track(21, "Artist/Album/01 Song.flac");
    track.location = track
        .location
        .with_availability(sustain_domain::TrackAvailability::Missing);
    assert_eq!(store.save_track(track), Ok(()));
    // Checked so: the track went missing since.
    assert_eq!(
        store.record_track_availability_check(&[], Some(&library_root)),
        Ok(vec![])
    );
    let mut runtime = managed_runtime_over(&library_root, store);
    let mut settings = runtime.settings().clone();
    settings.analysis.bpm = true;
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(settings)),
        Ok(CommandOutcome::Done)
    );
    let (sink, progress) = async_channel::unbounded();
    runtime.set_analysis_progress_sink(sink);
    runtime
        .start_analysis_scheduler()
        .expect("start analysis scheduler");
    // The only track is missing, so the sweep goes idle with no work.
    assert_eq!(next_analysis_sweep_idle(&progress), 0);

    let task = runtime
        .prepare_library_consolidation()
        .expect("prepare consolidation");
    let result = run_library_consolidation_task(task).expect("run consolidation");
    runtime.apply_library_consolidation_result(result);

    assert_eq!(next_analysis_sweep_idle(&progress), 1);
    runtime.shutdown_analysis_scheduler();
    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn consolidation_marks_a_returned_already_organized_file_available() {
    let library_root = unique_test_directory();
    let organized_path = library_root.join("Artist/Album/01 Song.flac");
    std::fs::create_dir_all(organized_path.parent().expect("organized parent"))
        .expect("create organized parent");
    std::fs::write(&organized_path, b"audio bytes").expect("write returned file");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = organized_test_track(21, "Artist/Album/01 Song.flac");
    track.location = track
        .location
        .with_availability(sustain_domain::TrackAvailability::Missing);
    assert_eq!(store.save_track(track.clone()), Ok(()));
    let mut runtime = managed_runtime_over(&library_root, store.clone());

    let task = runtime
        .prepare_library_consolidation()
        .expect("prepare consolidation");
    let result = run_library_consolidation_task(task).expect("run consolidation");
    runtime.apply_library_consolidation_result(result);

    assert!(
        !store
            .track(track.id)
            .expect("load track")
            .expect("track")
            .location
            .is_missing()
    );
    assert!(
        !runtime
            .library_tracks()
            .iter()
            .find(|runtime_track| runtime_track.id == track.id)
            .expect("runtime track")
            .location
            .is_missing()
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn managed_consolidation_moves_existing_tracks_to_planned_paths() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let source_path = library_root.join("Loose/Album/loose.flac");
    std::fs::create_dir_all(source_path.parent().expect("source parent"))
        .expect("create source parent");
    std::fs::write(&source_path, b"audio bytes").expect("write existing file");

    let track_id = track_id(21);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = test_track(track_id, "Loose/Album/loose.flac");
    track.metadata.artist = Some("Artist".to_owned());
    track.metadata.album = Some("Album".to_owned());
    track.metadata.title = Some("Song".to_owned());
    track.metadata.track_number = Some(1);
    track.rating = Rating::new(5).expect("valid rating");
    track.statistics.play_count = 9;
    assert_eq!(store.save_track(track), Ok(()));

    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    store
        .update_track_rating_and_enqueue_mirror(track_id, Rating::new(5).expect("rating"))
        .expect("pending tag write");
    runtime.start_metadata_writer().expect("start writer");
    runtime.resume_pending_metadata_writes();
    let result = runtime
        .start_library_consolidation()
        .expect("queue consolidation")
        .recv_blocking()
        .expect("writer reply")
        .expect("organize");
    runtime.shutdown_metadata_writer();
    runtime.apply_library_consolidation_result(result);

    let destination_path = library_root.join("Artist/Album/01 Song.flac");
    assert!(!source_path.exists());
    assert_eq!(
        std::fs::read(&destination_path).expect("destination exists"),
        b"audio bytes"
    );
    assert_eq!(
        runtime.last_library_consolidation_summary(),
        Some(&LibraryConsolidationSummary {
            planned_tracks: 1,
            moved_tracks: 1,
            already_organized_tracks: 0,
            missing_tracks: 0,
            empty_directory_cleanup_failed: false,
            cancelled: false,
        })
    );
    assert!(!library_root.join("Loose").exists());

    let runtime_track = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == track_id)
        .expect("runtime track exists");
    assert_eq!(
        runtime_track.location.relative_path.as_path(),
        Path::new("Artist/Album/01 Song.flac")
    );
    assert_eq!(runtime_track.rating, Rating::new(5).expect("valid rating"));
    assert_eq!(runtime_track.statistics.play_count, 9);
    assert_eq!(
        store
            .track(track_id)
            .expect("load stored track")
            .map(|track| track.location.relative_path.to_path_buf()),
        Some(PathBuf::from("Artist/Album/01 Song.flac"))
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn auto_resume_preparation_revalidates_already_configured_managed_root() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_managed_library_filesystem_validator(
                ManagedLibraryFilesystemValidator::rejecting(
                    ManagedLibraryFilesystemError::HardLinkFailed,
                ),
            )
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert!(matches!(
        runtime.prepare_library_consolidation(),
        Err(
            ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported(
                ManagedLibraryFilesystemError::HardLinkFailed
            )
        )
    ));
    assert!(!runtime.background_task_status().is_running());
    assert_eq!(
        runtime.notifications().persistent_stack()[0].category,
        NotificationCategory::ManagedLibraryFilesystem
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn managed_consolidation_revalidates_root_before_worker_filesystem_mutation() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let source_path = library_root.join("loose.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write existing file");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = test_track(track_id(25), "loose.flac");
    track.metadata.title = Some("Song".to_owned());
    assert_eq!(store.save_track(track), Ok(()));
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let validator = ManagedLibraryFilesystemValidator::fail_after(
        1,
        ManagedLibraryFilesystemError::HardLinkFailed,
    );
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_managed_library_filesystem_validator(validator)
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    let task = runtime
        .prepare_library_consolidation()
        .expect("preparation validates the first root state");
    let error =
        run_library_consolidation_task(task).expect_err("worker revalidation rejects remount");
    assert_eq!(
        error,
        ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported(
            ManagedLibraryFilesystemError::HardLinkFailed
        )
    );
    runtime.fail_library_consolidation(error);

    assert_eq!(
        std::fs::read(&source_path).expect("source intact"),
        b"audio bytes"
    );
    assert!(
        !library_root
            .join("Unknown Artist/Unknown Album/Song.flac")
            .exists()
    );
    assert_eq!(
        store
            .track(track_id(25))
            .expect("stored track")
            .expect("track exists")
            .location
            .relative_path
            .as_path(),
        Path::new("loose.flac")
    );
    assert_eq!(
        runtime.notifications().persistent_stack()[0].category,
        NotificationCategory::ManagedLibraryFilesystem
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn consolidation_snapshot_cannot_clobber_newer_statistics_in_store_or_runtime() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    std::fs::write(library_root.join("loose.flac"), b"audio bytes").expect("write source");

    let track_id = track_id(24);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("store"));
    let mut track = test_track(track_id, "loose.flac");
    track.metadata.artist = Some("Artist".to_owned());
    track.metadata.album = Some("Album".to_owned());
    track.metadata.title = Some("Song".to_owned());
    track.metadata.track_number = Some(1);
    store.save_track(track).expect("seed track");

    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    // The prepared task carries the stale location-planning snapshot. Commit
    // newer listening statistics before resuming the filesystem move.
    let task = runtime
        .prepare_library_consolidation()
        .expect("prepare consolidation");
    let newer_statistics = PlayStatistics {
        play_count: 73,
        ..PlayStatistics::default()
    };
    store
        .update_track_statistics(track_id, &newer_statistics)
        .expect("commit newer statistics");
    runtime.apply_track_updated(background_update(track_id));

    let result = run_library_consolidation_task(task).expect("run consolidation");
    runtime.apply_library_consolidation_result(result);

    let stored = store
        .track(track_id)
        .expect("load stored track")
        .expect("stored track");
    assert_eq!(stored.statistics.play_count, 73);
    assert_eq!(
        stored.location.relative_path.as_path(),
        Path::new("Artist/Album/01 Song.flac")
    );
    let runtime_track = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == track_id)
        .expect("runtime track");
    assert_eq!(runtime_track.statistics.play_count, 73);
    assert_eq!(
        runtime_track.location.relative_path.as_path(),
        Path::new("Artist/Album/01 Song.flac")
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn disabling_managed_mode_requests_consolidation_cancellation() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let source_path = library_root.join("loose.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write existing file");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = test_track(track_id(22), "loose.flac");
    track.metadata.title = Some("Song".to_owned());
    assert_eq!(store.save_track(track), Ok(()));

    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    let task = runtime
        .prepare_library_consolidation()
        .expect("prepare consolidation");
    assert_eq!(
        runtime.handle_command(ApplicationCommand::ScanLibrary {
            library_path: library_root.clone()
        }),
        Err(ApplicationRuntimeError::BackgroundTaskRunning)
    );

    let mut updated_settings = runtime.settings().clone();
    updated_settings.library.management_mode = LibraryManagementMode::ReferenceFilesInPlace;
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(updated_settings)),
        Ok(CommandOutcome::Done)
    );

    let result = run_library_consolidation_task(task).expect("run cancelled consolidation");
    runtime.apply_library_consolidation_result(result);

    assert!(source_path.exists());
    assert!(
        !library_root
            .join("Unknown Artist/Unknown Album/Song.flac")
            .exists()
    );
    // Cancelled before planning reached the track: nothing was planned.
    assert_eq!(
        runtime.last_library_consolidation_summary(),
        Some(&LibraryConsolidationSummary {
            cancelled: true,
            ..LibraryConsolidationSummary::default()
        })
    );
    assert_eq!(
        runtime.settings().library.management_mode,
        LibraryManagementMode::ReferenceFilesInPlace
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn consolidation_journal_recovery_retargets_moved_tracks_on_startup() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(library_root.join("Artist/Album"))
        .expect("create destination directory");
    std::fs::create_dir_all(library_root.join("Loose/Album")).expect("create old source directory");
    let destination_path = library_root.join("Artist/Album/01 Song.flac");
    std::fs::write(&destination_path, b"audio bytes").expect("write moved file");
    let destination_metadata = std::fs::metadata(&destination_path).expect("destination metadata");
    std::fs::write(
        library_root.join(".sustain-consolidation-journal"),
        format!(
            "# sustain managed library consolidation journal v3\nmove\t23\t{}\t{}\tlocation\t{}\t{}\n",
            destination_metadata.dev(),
            destination_metadata.ino(),
            hex_path("Loose/Album/loose.flac"),
            hex_path("Artist/Album/01 Song.flac")
        ),
    )
    .expect("write journal");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let track_id = track_id(23);
    assert_eq!(
        store.save_track(test_track(track_id, "Loose/Album/loose.flac")),
        Ok(())
    );
    let mut settings = UserSettings::with_library_path(Some(library_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;

    let runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.library_tracks()[0].location.relative_path.as_path(),
        Path::new("Artist/Album/01 Song.flac")
    );
    assert!(!library_root.join(".sustain-consolidation-journal").exists());
    assert!(!library_root.join("Loose").exists());
    assert_eq!(
        store
            .track(track_id)
            .expect("load recovered track")
            .map(|track| track.location.relative_path.to_path_buf()),
        Some(PathBuf::from("Artist/Album/01 Song.flac"))
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn reference_mode_accepts_a_root_that_cannot_support_managed_moves() {
    let first_root = unique_test_directory();
    let second_root = unique_test_directory();
    std::fs::create_dir_all(&first_root).expect("create first root");
    std::fs::create_dir_all(&second_root).expect("create second root");
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(first_root.clone())),
    )))
    .expect("load settings")
    .with_managed_library_filesystem_validator(ManagedLibraryFilesystemValidator::rejecting(
        ManagedLibraryFilesystemError::HardLinkFailed,
    ));

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(
            UserSettings::with_library_path(Some(second_root.clone()))
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.settings().library_path(),
        Some(second_root.as_path())
    );
    assert!(runtime.notifications().persistent_stack().is_empty());

    std::fs::remove_dir_all(first_root).expect("remove first root");
    std::fs::remove_dir_all(second_root).expect("remove second root");
}

#[test]
fn enabling_managed_mode_rejects_incompatible_root_before_settings_save() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create root");
    let settings = UserSettings::with_library_path(Some(root.clone()));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings.clone())))
            .expect("load settings")
            .with_managed_library_filesystem_validator(
                ManagedLibraryFilesystemValidator::rejecting(
                    ManagedLibraryFilesystemError::HardLinkFailed,
                ),
            );
    let mut updated = settings.clone();
    updated.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(updated)),
        Err(
            ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported(
                ManagedLibraryFilesystemError::HardLinkFailed
            )
        )
    );
    assert_eq!(runtime.settings(), &settings);
    assert_eq!(
        runtime.notifications().persistent_stack()[0].category,
        NotificationCategory::ManagedLibraryFilesystem
    );

    std::fs::remove_dir_all(root).expect("remove root");
}

#[test]
fn managed_path_change_rejects_incompatible_root_before_persist_or_reconciliation() {
    let old_root = unique_test_directory();
    let new_root = unique_test_directory();
    std::fs::create_dir_all(&old_root).expect("create old root");
    std::fs::create_dir_all(&new_root).expect("create new root");
    std::fs::write(old_root.join("track.flac"), b"audio").expect("write old track");
    let track_id = track_id(26);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id, "track.flac")), Ok(()));
    let mut settings = UserSettings::with_library_path(Some(old_root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings.clone())))
            .expect("load settings")
            .with_managed_library_filesystem_validator(
                ManagedLibraryFilesystemValidator::rejecting(
                    ManagedLibraryFilesystemError::HardLinkFailed,
                ),
            )
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");
    let mut updated = settings.clone();
    updated.library.path = Some(new_root.clone());

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(updated)),
        Err(
            ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported(
                ManagedLibraryFilesystemError::HardLinkFailed
            )
        )
    );
    assert_eq!(runtime.settings(), &settings);
    assert!(!runtime.library_tracks()[0].location.is_missing());
    assert!(
        !store
            .track(track_id)
            .expect("stored track")
            .expect("track exists")
            .location
            .is_missing()
    );
    assert_eq!(
        runtime.notifications().persistent_stack()[0].category,
        NotificationCategory::ManagedLibraryFilesystem
    );

    std::fs::remove_dir_all(old_root).expect("remove old root");
    std::fs::remove_dir_all(new_root).expect("remove new root");
}

#[test]
fn update_settings_does_not_re_stat_existing_tracks_when_path_is_unchanged() {
    // UpdateSettings re-stats tracks ONLY when the user changes
    // `library.path` (see
    // `update_settings_re_stats_existing_tracks_when_library_path_changes`).
    // Every other settings mutation — management-mode toggle,
    // playback volume, anything stored on `UserSettings` — must
    // stay free of stat() syscalls so toggling a Preferences
    // checkbox on a 10k library does not freeze the UI thread.
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create test library");
    let track_path = library_root.join("track.flac");
    std::fs::write(&track_path, b"audio bytes").expect("write track");

    let track_id = track_id(7);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id, "track.flac")), Ok(()));

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize");

    assert!(!runtime.library_tracks()[0].location.is_missing());

    // Remove the file behind the runtime's back, then dispatch
    // UpdateSettings. The track must keep its persisted
    // Available flag — UpdateSettings has no business
    // discovering missing files.
    std::fs::remove_file(&track_path).expect("remove track from disk");
    let settings = runtime.settings().clone();
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(settings)),
        Ok(CommandOutcome::Done)
    );
    assert!(!runtime.library_tracks()[0].location.is_missing());

    std::fs::remove_dir_all(library_root).expect("remove test library");
}

#[test]
fn update_settings_re_stats_existing_tracks_when_library_path_changes() {
    // A library-path change is structural reconciliation: every
    // persisted track must be re-stat'd against the new root and
    // its availability flag flushed to SQLite, so the missing-file
    // indicator lights up the moment the user confirms the new
    // path instead of waiting for the next scan.
    let old_root = unique_test_directory();
    let new_root = unique_test_directory();
    std::fs::create_dir_all(&old_root).expect("create old library root");
    std::fs::create_dir_all(&new_root).expect("create new library root");
    std::fs::write(old_root.join("present.flac"), b"audio").expect("write present file");
    std::fs::write(new_root.join("present.flac"), b"audio").expect("mirror present file");
    // `vanished.flac` lives under the OLD root only. After the
    // path change, its persisted relative path resolves to a
    // non-existent file under `new_root`.
    std::fs::write(old_root.join("vanished.flac"), b"audio").expect("write vanished file");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let present_id = track_id(101);
    let vanished_id = track_id(102);
    assert_eq!(
        store.save_track(test_track(present_id, "present.flac")),
        Ok(())
    );
    assert_eq!(
        store.save_track(test_track(vanished_id, "vanished.flac")),
        Ok(())
    );

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(old_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    for track in runtime.library_tracks() {
        assert!(!track.location.is_missing());
    }

    let new_settings = UserSettings::with_library_path(Some(new_root.clone()));
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(new_settings)),
        Ok(CommandOutcome::Done)
    );

    let present = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == present_id)
        .expect("present track survives path change");
    let vanished = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == vanished_id)
        .expect("vanished track survives path change");
    assert!(!present.location.is_missing(), "mirrored file resolves");
    assert!(
        vanished.location.is_missing(),
        "absent file flips to Missing"
    );

    // SQLite is the source of truth — the flag must be durable
    // across a reload, not merely flipped in memory.
    let reloaded = store
        .track(vanished_id)
        .expect("reload vanished")
        .expect("vanished row exists");
    assert!(reloaded.location.is_missing());

    std::fs::remove_dir_all(old_root).expect("remove old library root");
    std::fs::remove_dir_all(new_root).expect("remove new library root");
}

#[test]
fn a_root_change_whose_check_failed_is_checked_as_the_library_next_opens() {
    let old_root = unique_test_directory();
    let new_root = unique_test_directory();
    std::fs::create_dir_all(&old_root).expect("create old library root");
    std::fs::create_dir_all(&new_root).expect("create new library root");
    std::fs::write(old_root.join("track.flac"), b"audio").expect("write track");
    // The new root holds another of the tracks: it is the library's.
    std::fs::write(new_root.join("present.flac"), b"audio").expect("write present track");
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    let id = track_id(105);
    assert_eq!(store.save_track(test_track(id, "track.flac")), Ok(()));
    assert_eq!(
        store.save_track(test_track(track_id(205), "present.flac")),
        Ok(())
    );
    assert_eq!(
        store.record_track_availability_check(&[], Some(&old_root)),
        Ok(vec![])
    );
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(old_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");
    assert_eq!(store.checked_library_root(), Ok(Some(old_root.clone())));

    // The settings are saved; the check that follows is not committed,
    // which is reported without rejecting the save.
    store.set_fail_record_track_availability_check(true);
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(
            UserSettings::with_library_path(Some(new_root.clone()))
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.settings().library.path, Some(new_root.clone()));
    assert_eq!(store.checked_library_root(), Ok(None));
    assert!(
        runtime
            .library_tracks()
            .iter()
            .all(|track| !track.location.is_missing())
    );
    assert_eq!(
        runtime
            .notifications()
            .current_ephemeral()
            .expect("failed check warning")
            .body,
        crate::notifications::library_root_check_failed_text()
    );

    // The next start opens the library under the saved root.
    store.set_fail_record_track_availability_check(false);
    let reopened = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(new_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");
    let track = reopened
        .library_tracks()
        .iter()
        .find(|track| track.id == id)
        .expect("runtime track");
    assert!(track.location.is_missing());
    assert!(
        store
            .track(id)
            .expect("reload track")
            .expect("track row")
            .location
            .is_missing()
    );
    assert_eq!(store.checked_library_root(), Ok(Some(new_root.clone())));

    std::fs::remove_dir_all(old_root).expect("remove old library root");
    std::fs::remove_dir_all(new_root).expect("remove new library root");
}

#[test]
fn a_root_chosen_again_is_not_taken_as_checked_until_its_check_commits() {
    let first_root = unique_test_directory();
    let second_root = unique_test_directory();
    std::fs::create_dir_all(&first_root).expect("create first library root");
    std::fs::create_dir_all(&second_root).expect("create second library root");
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    assert_eq!(
        store.record_track_availability_check(&[], Some(&first_root)),
        Ok(vec![])
    );
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(first_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    // Away and back, neither check committing: the first root's earlier
    // check no longer stands for its tracks.
    store.set_fail_record_track_availability_check(true);
    for root in [&second_root, &first_root] {
        assert_eq!(
            runtime.handle_command(ApplicationCommand::UpdateSettings(
                UserSettings::with_library_path(Some(root.clone()))
            )),
            Ok(CommandOutcome::Done)
        );
    }
    assert_eq!(store.checked_library_root(), Ok(None));

    std::fs::remove_dir_all(first_root).expect("remove first library root");
    std::fs::remove_dir_all(second_root).expect("remove second library root");
}

#[test]
fn a_root_change_restoring_a_track_wakes_an_idle_analysis_sweep_to_it() {
    let old_root = unique_test_directory();
    let new_root = unique_test_directory();
    std::fs::create_dir_all(&old_root).expect("create old library root");
    std::fs::create_dir_all(&new_root).expect("create new library root");
    std::fs::write(new_root.join("track.flac"), b"audio").expect("write track");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = test_track(track_id(107), "track.flac");
    track.location = track
        .location
        .with_availability(sustain_domain::TrackAvailability::Missing);
    assert_eq!(store.save_track(track), Ok(()));
    assert_eq!(
        store.record_track_availability_check(&[], Some(&old_root)),
        Ok(vec![])
    );
    let mut settings = UserSettings::with_library_path(Some(old_root.clone()));
    settings.analysis.bpm = true;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings.clone())))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");
    let (sink, progress) = async_channel::unbounded();
    runtime.set_analysis_progress_sink(sink);
    runtime
        .start_analysis_scheduler()
        .expect("start analysis scheduler");
    // The only track is missing, so the sweep goes idle with no work.
    assert_eq!(next_analysis_sweep_idle(&progress), 0);

    // The track is found under the new root before the sweep is told it.
    settings.library.path = Some(new_root.clone());
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(settings)),
        Ok(CommandOutcome::Done)
    );
    assert!(!runtime.library_tracks()[0].location.is_missing());

    assert_eq!(next_analysis_sweep_idle(&progress), 1);
    runtime.shutdown_analysis_scheduler();
    std::fs::remove_dir_all(old_root).expect("remove old library root");
    std::fs::remove_dir_all(new_root).expect("remove new library root");
}

#[test]
fn a_library_opened_under_another_root_than_it_was_checked_against_is_checked() {
    let checked_root = unique_test_directory();
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(106);
    assert_eq!(store.save_track(test_track(id, "track.flac")), Ok(()));
    // The root holds one of the tracks: it is the library's.
    std::fs::write(library_root.join("present.flac"), b"audio").expect("write present track");
    assert_eq!(
        store.save_track(test_track(track_id(206), "present.flac")),
        Ok(())
    );
    assert_eq!(
        store.record_track_availability_check(&[], Some(&checked_root)),
        Ok(vec![])
    );

    let runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    assert!(runtime.library_tracks()[0].location.is_missing());
    assert!(
        store
            .track(id)
            .expect("reload track")
            .expect("track row")
            .location
            .is_missing()
    );
    assert_eq!(store.checked_library_root(), Ok(Some(library_root.clone())));

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn a_library_hydrated_after_start_is_checked_before_its_rows_are_published() {
    let checked_root = unique_test_directory();
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(107);
    assert_eq!(store.save_track(test_track(id, "track.flac")), Ok(()));
    // The root holds one of the tracks: it is the library's.
    std::fs::write(library_root.join("present.flac"), b"audio").expect("write present track");
    assert_eq!(
        store.save_track(test_track(track_id(207), "present.flac")),
        Ok(())
    );
    assert_eq!(
        store.record_track_availability_check(&[], Some(&checked_root)),
        Ok(vec![])
    );
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings");
    runtime
        .set_library_services_deferred_hydration(store.clone(), Arc::new(TestMetadataService))
        .expect("install deferred library services");
    let receiver = runtime.library_hydration_result_receiver();
    assert!(runtime.start_library_hydration());
    let result = receiver.recv_blocking().expect("hydration result");
    assert!(runtime.apply_library_hydration_result(result));

    // The rows are published as checked: nothing to change after.
    assert!(runtime.library_tracks()[0].location.is_missing());
    assert!(runtime.take_library_changes().tracks.is_empty());
    assert_eq!(
        runtime
            .notifications()
            .current_ephemeral()
            .map(|notification| notification.severity),
        Some(NotificationSeverity::Warning)
    );
    assert_eq!(store.checked_library_root(), Ok(Some(library_root.clone())));

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn a_library_with_no_checked_root_is_checked_as_it_opens() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(108);
    assert_eq!(store.save_track(test_track(id, "absent.flac")), Ok(()));
    // The root holds one of the tracks: it is the library's.
    std::fs::write(library_root.join("present.flac"), b"audio").expect("write present track");
    assert_eq!(
        store.save_track(test_track(track_id(208), "present.flac")),
        Ok(())
    );

    let runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    assert!(runtime.library_tracks()[0].location.is_missing());
    // The folder did not change: the outcome says what was checked.
    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("check outcome");
    assert_eq!(notification.severity, NotificationSeverity::Warning);
    assert_eq!(
        notification.body,
        crate::notifications::library_root_check_outcome_text(1, 0, 2)
    );
    assert_eq!(store.checked_library_root(), Ok(Some(library_root.clone())));

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn a_failed_check_as_the_library_opens_is_reported() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store.set_fail_record_track_availability_check(true);

    let runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("failed check warning");
    assert_eq!(notification.severity, NotificationSeverity::Warning);
    assert_eq!(
        notification.body,
        crate::notifications::library_root_check_failed_text()
    );
    assert_eq!(store.checked_library_root(), Ok(None));

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn library_path_change_probe_failure_preserves_existing_availability() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(103);
    assert_eq!(store.save_track(test_track(id, "track.flac")), Ok(()));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    let summary = runtime
        .check_chosen_root_availability_with(&root, |_| FilePresence::ProbeFailed)
        .expect("preserve availability after unresolved probe")
        .expect("a store to check against");

    assert!(!runtime.library_tracks()[0].location.is_missing());
    assert!(
        !store
            .track(id)
            .expect("reload track")
            .expect("track row")
            .location
            .is_missing()
    );
    assert_eq!(summary.unresolved, 1);
    assert_eq!(summary.changed, 0);
    // No root is recorded, so the track it could not reach is checked
    // again as the library next opens.
    assert_eq!(store.checked_library_root(), Ok(None));

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_library_opened_under_an_unreachable_root_waits_for_it_to_be_checked() {
    let checked_root = unique_test_directory();
    let unplugged_root = unique_test_directory();
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(109);
    assert_eq!(store.save_track(test_track(id, "track.flac")), Ok(()));
    assert_eq!(
        store.record_track_availability_check(&[], Some(&checked_root)),
        Ok(vec![])
    );

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(unplugged_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");
    // Nor does saving the settings again check it while it is away.
    let mut settings = runtime.settings().clone();
    settings.library.honor_sort_tags = !settings.library.honor_sort_tags;
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(settings)),
        Ok(CommandOutcome::Done)
    );

    assert!(!runtime.library_tracks()[0].location.is_missing());
    assert!(runtime.notifications().current_ephemeral().is_none());
    assert_eq!(store.checked_library_root(), Ok(Some(checked_root.clone())));

    let reopen = || {
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
            UserSettings::with_library_path(Some(unplugged_root.clone())),
        )))
        .expect("load settings")
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize")
    };
    // An empty folder in its place, as a mountpoint without its drive,
    // holds none of the tracks: the check waits too.
    std::fs::create_dir_all(&unplugged_root).expect("leave an empty mountpoint");
    assert!(!reopen().library_tracks()[0].location.is_missing());
    assert_eq!(store.checked_library_root(), Ok(Some(checked_root.clone())));

    // Back, it is checked as the library next opens.
    std::fs::write(unplugged_root.join("present.flac"), b"audio").expect("plug the drive back");
    assert_eq!(
        store.save_track(test_track(track_id(209), "present.flac")),
        Ok(())
    );
    let reopened = reopen();
    assert!(reopened.library_tracks()[0].location.is_missing());
    assert!(!reopened.library_tracks()[1].location.is_missing());
    assert_eq!(
        store.checked_library_root(),
        Ok(Some(unplugged_root.clone()))
    );

    std::fs::remove_dir_all(unplugged_root).expect("remove library root");
}

#[test]
fn library_path_change_adopts_no_availability_the_store_did_not_commit() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    let id = track_id(104);
    assert_eq!(store.save_track(test_track(id, "track.flac")), Ok(()));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");
    store.set_fail_record_track_availability_check(true);

    let result = runtime.check_chosen_root_availability_with(&root, |_| FilePresence::Absent);

    assert_eq!(result, Err(ApplicationRuntimeError::LibraryStoreFailed));
    assert!(!runtime.library_tracks()[0].location.is_missing());
    assert!(runtime.take_library_changes().tracks.is_empty());

    store.set_fail_record_track_availability_check(false);
    runtime
        .check_chosen_root_availability_with(&root, |_| FilePresence::Absent)
        .expect("mark the track missing");

    assert!(runtime.library_tracks()[0].location.is_missing());
    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([(id, fields_changed(TrackFields::LOCATION))])
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn play_track_flips_is_missing_when_file_has_vanished() {
    // Lazy availability detection: clicking a track whose file is
    // no longer on disk must (a) return TrackUnavailable so the
    // UI shows the missing-file feedback, and (b) flip the
    // persisted `is_missing` flag so the table's warning
    // indicator lights up immediately and subsequent reads of
    // SQLite see the corrected state.
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let track_path = library_root.join("ghost.flac");
    std::fs::write(&track_path, b"audio").expect("write track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(33);
    assert_eq!(store.save_track(test_track(id, "ghost.flac")), Ok(()));

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    assert!(!runtime.library_tracks()[0].location.is_missing());

    std::fs::remove_file(&track_path).expect("remove track");

    let outcome =
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: id,
            queue: library_queue(&runtime),
        }));
    assert_eq!(outcome, Err(ApplicationRuntimeError::TrackUnavailable));
    assert!(runtime.library_tracks()[0].location.is_missing());

    let reloaded = store
        .track(id)
        .expect("reload track")
        .expect("track row exists");
    assert!(reloaded.location.is_missing());

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn play_track_recovers_availability_when_file_reappears() {
    // The `is_missing` flag is a cache of the last observed
    // availability, never a gate. Once a track has been flipped
    // to Missing, a subsequent play attempt must still re-stat
    // the path: if the file is back (rename undone, volume
    // remounted, restored from trash), the flag flips back to
    // Available and playback proceeds. Without this, a typo'd
    // rename would soft-brick the row forever.
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let track_path = library_root.join("returning.flac");
    std::fs::write(&track_path, b"audio").expect("write track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(34);
    assert_eq!(store.save_track(test_track(id, "returning.flac")), Ok(()));

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));

    // Step 1: remove the file, fail a play, observe the flag flip.
    std::fs::remove_file(&track_path).expect("remove track");
    let first = runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
        track_id: id,
        queue: library_queue(&runtime),
    }));
    assert_eq!(first, Err(ApplicationRuntimeError::TrackUnavailable));
    assert!(runtime.library_tracks()[0].location.is_missing());

    // Step 2: put the file back. The flag still says Missing —
    // nothing else has touched the row.
    std::fs::write(&track_path, b"audio").expect("restore track");
    assert!(runtime.library_tracks()[0].location.is_missing());

    // Step 3: a fresh play succeeds because `play_track` re-stats
    // the resolved path; both the in-memory and persisted flags
    // flip back to Available.
    let second = runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
        track_id: id,
        queue: library_queue(&runtime),
    }));
    assert_eq!(second, Ok(CommandOutcome::Done));
    assert!(!runtime.library_tracks()[0].location.is_missing());

    let reloaded = store
        .track(id)
        .expect("reload track")
        .expect("track row exists");
    assert!(!reloaded.location.is_missing());

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn play_track_probe_failure_does_not_create_a_missing_marker() {
    let library_root = unique_test_directory();
    std::fs::create_dir_all(&library_root).expect("create library root");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(35);
    assert_eq!(store.save_track(test_track(id, "unresolved.flac")), Ok(()));
    // Checked available: the file went away since.
    assert_eq!(
        store.record_track_availability_check(&[], Some(&library_root)),
        Ok(vec![])
    );
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(library_root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    assert_eq!(
        runtime.play_track_with(id, |_| FilePresence::ProbeFailed),
        Err(ApplicationRuntimeError::TrackUnavailable)
    );
    assert!(!runtime.library_tracks()[0].location.is_missing());
    assert!(
        !store
            .track(id)
            .expect("reload track")
            .expect("track row")
            .location
            .is_missing()
    );

    std::fs::remove_dir_all(library_root).expect("remove library root");
}

#[test]
fn reference_relocation_preserves_authoritative_track_identity_and_library_data() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create library root");
    let replacement_path = root.join("replacement.flac");
    std::fs::write(&replacement_path, b"replacement audio").expect("write replacement");

    let id = track_id(36);
    let mut missing = test_track(id, "missing.flac");
    missing.location = missing_track_location("missing.flac");
    missing.metadata.title = Some("Canonical title".to_owned());
    missing.rating = Rating::new(4).expect("rating");
    missing.statistics = PlayStatistics {
        play_count: 7,
        skip_count: 3,
        last_played_at: Some(std::time::SystemTime::UNIX_EPOCH),
        ..PlayStatistics::default()
    };
    missing.file_size_bytes = Some(12);
    missing.has_embedded_artwork = Some(true);
    missing.file_modified_at = Some(std::time::SystemTime::UNIX_EPOCH);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    store.save_track(missing.clone()).expect("seed missing row");
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::RelocateMissingTrack {
            track_id: id,
            replacement_path: replacement_path.clone(),
        }),
        Ok(CommandOutcome::Done)
    );

    let relocated = store.track(id).expect("load row").expect("track exists");
    assert_eq!(relocated.id, id);
    assert_eq!(relocated.location, track_location("replacement.flac"));
    assert_eq!(relocated.metadata, missing.metadata);
    assert_eq!(relocated.rating, missing.rating);
    assert_eq!(relocated.statistics, missing.statistics);
    assert_eq!(
        relocated.file_size_bytes,
        Some(b"replacement audio".len() as u64)
    );
    assert_eq!(relocated.has_embedded_artwork, None);
    assert_eq!(relocated.file_modified_at, None);
    assert_eq!(runtime.library_track(id), Some(&relocated));

    std::fs::remove_dir_all(root).expect("remove library root");
}

#[test]
fn reference_relocation_rejects_a_path_attached_to_another_track() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create library root");
    let replacement_path = root.join("existing.flac");
    std::fs::write(&replacement_path, b"audio").expect("write replacement");

    let missing_id = track_id(37);
    let mut missing = test_track(missing_id, "missing.flac");
    missing.location = missing_track_location("missing.flac");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    store.save_track(missing).expect("seed missing row");
    store
        .save_track(test_track(track_id(38), "existing.flac"))
        .expect("seed existing row");
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::RelocateMissingTrack {
            track_id: missing_id,
            replacement_path,
        }),
        Err(ApplicationRuntimeError::TrackReplacementAlreadyInLibrary)
    );

    std::fs::remove_dir_all(root).expect("remove library root");
}

/// One track of a moved folder located: the other missing tracks that
/// were under that folder are found at the same places under the new one,
/// and relocated as one request.
#[test]
fn the_missing_tracks_of_a_moved_folder_are_found_and_relocated_together() {
    let root = unique_test_directory();
    for file in ["New/Album/a.flac", "New/Album/b.flac", "New/Other/c.flac"] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().expect("a folder")).expect("create the folder");
        std::fs::write(path, b"audio").expect("write the file");
    }
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let missing = [
        (40, "Old/Album/a.flac"),
        (41, "Old/Album/b.flac"),
        (42, "Old/Other/c.flac"),
        (43, "Old/Other/gone.flac"),
        (44, "Unrelated/b.flac"),
    ];
    for (id, path) in missing {
        let mut track = test_track(track_id(id), path);
        // Track 41 was not played since the move: still recorded available.
        if id != 41 {
            track.location = missing_track_location(path);
        }
        store
            .save_track(track)
            .expect("seed a row whose file is gone");
    }
    // The file at the new place of track 42 already belongs to a track.
    store
        .save_track(test_track(track_id(45), "New/Other/c.flac"))
        .expect("seed the holder");
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");
    let was_at = root.join("Old/Album/a.flac");
    let located_at = root.join("New/Album/a.flac");
    runtime
        .handle_command(ApplicationCommand::RelocateMissingTrack {
            track_id: track_id(40),
            replacement_path: located_at.clone(),
        })
        .expect("the first track is located");

    let moved_along = runtime.missing_tracks_moved_with(&was_at, &located_at);

    assert_eq!(
        moved_along,
        [(track_id(41), root.join("New/Album/b.flac"))],
        "not the track whose file is gone, nor the one whose file is held, \
         nor the one that was not under the moved folder"
    );
    assert_eq!(
        runtime.missing_tracks_moved_with(&was_at, &root.join("New/Album/renamed.flac")),
        [],
        "a renamed file does not say what moved"
    );

    let mut relocations = moved_along;
    relocations.push((track_id(43), root.join("New/Other/gone.flac")));
    assert_eq!(
        runtime.handle_command(ApplicationCommand::RelocateMissingTracks { relocations }),
        Ok(CommandOutcome::Done)
    );

    let location = |id| {
        store
            .track(track_id(id))
            .expect("load")
            .expect("row")
            .location
    };
    assert_eq!(location(41), track_location("New/Album/b.flac"));
    assert!(location(43).is_missing(), "the failed one stays missing");

    std::fs::remove_dir_all(root).expect("remove library root");
}

#[test]
fn managed_relocation_copies_external_replacement_into_owned_layout() {
    let root = unique_test_directory();
    let external_root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create library root");
    std::fs::create_dir_all(&external_root).expect("create external root");
    let replacement_path = external_root.join("replacement.flac");
    std::fs::write(&replacement_path, b"replacement audio").expect("write replacement");

    let id = track_id(39);
    let mut missing = test_track(id, "missing.flac");
    missing.location = missing_track_location("missing.flac");
    missing.metadata.artist = Some("Artist".to_owned());
    missing.metadata.album = Some("Album".to_owned());
    missing.metadata.title = Some("Title".to_owned());
    missing.metadata.track_number = Some(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    store.save_track(missing).expect("seed missing row");
    let mut settings = UserSettings::with_library_path(Some(root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::RelocateMissingTrack {
            track_id: id,
            replacement_path: replacement_path.clone(),
        }),
        Ok(CommandOutcome::Done)
    );

    let relocated = store.track(id).expect("load row").expect("track exists");
    let owned_path = relocated.location.absolute_path(&root);
    assert!(!relocated.location.is_missing());
    assert_eq!(
        std::fs::read(&owned_path).expect("read owned copy"),
        b"replacement audio"
    );
    assert_eq!(
        std::fs::read(&replacement_path).expect("read original"),
        b"replacement audio"
    );

    std::fs::remove_dir_all(root).expect("remove library root");
    std::fs::remove_dir_all(external_root).expect("remove external root");
}

#[test]
fn runtime_scan_keeps_missing_tracks_visible() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");

    let track_id = track_id(9);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(
        store.save_track(test_track(track_id, "missing.mp3")),
        Ok(())
    );

    let metadata_service = Arc::new(TestMetadataService);
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, metadata_service)
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::ScanLibrary {
            library_path: root.clone()
        }),
        Ok(CommandOutcome::Done)
    );

    let tracks = runtime.library_tracks();
    assert_eq!(tracks.len(), 1);
    assert_eq!(tracks[0].id, track_id);
    assert!(tracks[0].location.is_missing());
    assert_eq!(
        runtime
            .last_scan_summary()
            .map(|summary| summary.missing_tracks),
        Some(1)
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_loads_and_saves_with_settings_store() {
    let store = Box::new(TestSettingsStore::new(UserSettings::with_library_path(
        Some(PathBuf::from("/initial")),
    )));
    let mut runtime =
        ApplicationRuntime::with_settings_store(store).expect("load settings from test store");
    let updated_settings = UserSettings::with_library_path(Some(std::env::temp_dir()));

    assert_eq!(
        runtime.settings(),
        &UserSettings::with_library_path(Some(PathBuf::from("/initial")))
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(updated_settings.clone())),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.settings(), &updated_settings);
}

#[test]
fn runtime_saves_ui_settings_with_settings_store() {
    let store = Box::new(TestSettingsStore::new(UserSettings::default()));
    let mut runtime =
        ApplicationRuntime::with_settings_store(store).expect("load settings from test store");
    let ui = UiSettings {
        appearance: crate::Appearance::Light,
        search_text: "jazz".to_owned(),
        sidebar_selection: UiSidebarSelection::Artists,
        music_view_as: crate::ViewAs::Albums,
        playlists_view_as: crate::ViewAs::Albums,
        artists_view_as: crate::ViewAs::List,
        sidebar_collapsed: true,
        sidebar_width: Some(212),
        artist_list_width: Some(280),
        library_section_collapsed: true,
        playlists_section_collapsed: false,
        collapsed_playlist_folders: Vec::new(),
        sidebar_show_artists: false,
        sidebar_show_duplicates: false,
        sidebar_show_statistics: true,
        sidebar_show_history: true,
        sidebar_show_counts: true,
        now_playing_waveform: true,
        song_list_size: crate::ListSize::Medium,
        sidebar_size: crate::ListSize::Large,
        window_size: Some(UiWindowSize {
            width: 1280,
            height: 800,
        }),
        window_maximized: false,
    };

    assert_eq!(runtime.save_ui_settings(ui.clone()), Ok(()));

    assert_eq!(runtime.settings().ui, ui);
}

#[test]
fn runtime_caches_loaded_track_column_layouts() {
    let counts = Arc::new(StoreCallCounts::default());
    let inner = SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store");
    inner
        .save_playlist(Playlist {
            id: playlist_id(1),
            name: "Favorites".to_owned(),
            parent_folder_id: None,
            position: 0,
            entries: Vec::new(),
        })
        .expect("seed playlist");
    let scope = TrackColumnLayoutScope::Playlist(playlist_id(1));
    let layout = sample_track_column_layout();
    inner
        .save_track_column_layout(scope, &layout)
        .expect("seed layout");
    let store: Arc<dyn LibraryStore> =
        Arc::new(CallCountingLibraryStore::new(inner, counts.clone()));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.load_track_column_layout(scope),
        Ok(Some(layout.clone()))
    );
    assert_eq!(runtime.load_track_column_layout(scope), Ok(Some(layout)));
    assert_eq!(
        counts.track_column_layout_loads.load(Ordering::SeqCst),
        1,
        "playlist selection must not touch SQLite after the layout snapshot is cached",
    );
}

#[test]
fn runtime_caches_missing_track_column_layouts() {
    let counts = Arc::new(StoreCallCounts::default());
    let store: Arc<dyn LibraryStore> = Arc::new(CallCountingLibraryStore::new(
        SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"),
        counts.clone(),
    ));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");
    let scope = TrackColumnLayoutScope::SmartPlaylist(smart_playlist_id(1));

    assert_eq!(runtime.load_track_column_layout(scope), Ok(None));
    assert_eq!(runtime.load_track_column_layout(scope), Ok(None));
    assert_eq!(
        counts.track_column_layout_loads.load(Ordering::SeqCst),
        1,
        "missing playlist overrides are cached too",
    );
}

#[test]
fn runtime_track_column_layout_save_updates_the_hot_path_cache() {
    let counts = Arc::new(StoreCallCounts::default());
    let store: Arc<dyn LibraryStore> = Arc::new(CallCountingLibraryStore::new(
        SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"),
        counts.clone(),
    ));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");
    let layout = sample_track_column_layout();

    runtime
        .save_track_column_layout(TrackColumnLayoutScope::Default, &layout)
        .expect("save layout");

    assert_eq!(
        runtime.load_track_column_layout(TrackColumnLayoutScope::Default),
        Ok(Some(layout)),
    );
    assert_eq!(
        counts.track_column_layout_loads.load(Ordering::SeqCst),
        0,
        "loading immediately after a successful save should use the updated runtime snapshot",
    );
}

#[test]
fn a_failed_column_layout_save_surfaces_a_notification() {
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store.set_fail_save_track_column_layout(true);
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    let result = runtime.save_track_column_layout(
        TrackColumnLayoutScope::Default,
        &sample_track_column_layout(),
    );

    assert_eq!(result, Err(ApplicationRuntimeError::LibraryStoreFailed));
    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("a column-layout save failure notification");
    assert_eq!(notification.category, NotificationCategory::ColumnLayout);
    assert_eq!(notification.severity, NotificationSeverity::Warning);
    // Not kept as saved: the next load asks the store again.
    assert_eq!(
        runtime.load_track_column_layout(TrackColumnLayoutScope::Default),
        Ok(None)
    );
}

#[test]
fn columns_that_cannot_be_read_are_reported_not_taken_for_none() {
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store.set_fail_load_track_column_layout(true);
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    let result = runtime.load_track_column_layout(TrackColumnLayoutScope::Default);

    assert_eq!(result, Err(ApplicationRuntimeError::LibraryStoreFailed));
    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("a column-layout read failure notification");
    assert_eq!(notification.category, NotificationCategory::ColumnLayout);
    assert_eq!(notification.severity, NotificationSeverity::Warning);
}

#[test]
fn live_settings_save_failure_surfaces_a_notification() {
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(FailingSettingsStore)).expect("load");

    // A debounced volume change is a normal-operation save: a failure must
    // reach the user through the NotificationCenter and propagate as Err,
    // never be silently discarded.
    let result = runtime.save_playback_volume(VolumePercent::from_clamped(42));
    assert_eq!(result, Err(ApplicationRuntimeError::SettingsSaveFailed));

    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("a settings-save failure notification");
    assert_eq!(notification.category, NotificationCategory::Settings);
    assert_eq!(notification.severity, NotificationSeverity::Warning);
}

#[test]
fn runtime_plays_tracks_through_playback_service() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("track.flac"), b"not real audio").expect("write fake track");

    let track_id = positive_track_id();
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let track = Track {
        id: track_id,
        location: track_location("track.flac"),
        metadata: TrackMetadata::default(),
        rating: Rating::unrated(),
        checked: true,
        statistics: PlayStatistics::default(),
        file_size_bytes: None,
        has_embedded_artwork: None,
        file_modified_at: None,
    };
    assert_eq!(store.save_track(track), Ok(()));

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id,
            queue: library_queue(&runtime),
        })),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: track_id.into(),
            position: std::time::Duration::ZERO,
        }
    );
    assert_eq!(
        runtime.now_playing().item.map(|item| item.playable()),
        Some(track_id.into())
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn playback_backend_errors_keep_status_text_concise() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);

    runtime
        .handle_playback_backend_error(PlaybackBackendError {
            track_id: Some(playable(1)),
            message: format!(
                "No decoder available. {}",
                "debug/plugin-search-detail ".repeat(64)
            ),
            started: false,
        })
        .expect("handle backend error");

    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("playback notification");
    assert_eq!(notification.category, NotificationCategory::Playback);
    assert_eq!(
        notification.body,
        "Playback failed for a. Skipping to the next track."
    );
    assert!(!notification.body.contains("debug/plugin-search-detail"));

    std::fs::remove_dir_all(root).expect("remove test library");
}

/// #353 A5-11: Play Next does not take a track whose file is missing.
#[test]
fn play_next_skips_a_missing_track() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    std::fs::remove_file(root.join("c.flac")).expect("remove c.flac");
    // The play attempt finds the file gone and records it missing.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(3),
            queue: library_queue(&runtime),
        })),
        Err(ApplicationRuntimeError::TrackUnavailable)
    );
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play track 1");

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::EnqueueNext(
            vec![track_id(3)],
        )))
        .expect("enqueue");

    assert_eq!(runtime.playback_queue_next_track_id(), Some(playable(2)));

    // Once the file is back, the track is taken.
    std::fs::write(root.join("c.flac"), b"not real audio").expect("restore c.flac");
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::EnqueueNext(
            vec![track_id(3)],
        )))
        .expect("enqueue");
    assert_eq!(runtime.playback_queue_next_track_id(), Some(playable(3)));

    std::fs::remove_dir_all(root).expect("remove test library");
}

/// #352 A5-2: a start that fails leaves the queue on the track before
/// it. The error must advance past the failed track, not offer it again.
#[test]
fn a_track_that_fails_to_start_is_not_offered_again() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play track 1");

    runtime
        .handle_playback_backend_error(PlaybackBackendError {
            track_id: Some(playable(2)),
            message: "No decoder available.".to_owned(),
            started: false,
        })
        .expect("handle backend error");

    assert!(matches!(
        runtime.playback_state(),
        PlaybackState::Playing { track_id, .. } if track_id == playable(3)
    ));

    std::fs::remove_dir_all(root).expect("remove test library");
}

/// #431: a dead audio output fails every start. Under Repeat All the
/// recovery would cycle the queue for ever; five failures in a row stop.
#[test]
fn playback_stops_after_five_starts_fail_in_a_row() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::CycleRepeatMode,
        ))
        .expect("repeat all");
    assert_eq!(runtime.playback_options().repeat_mode, RepeatMode::All);
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play track 1");
    let fail_current = |runtime: &mut ApplicationRuntime| {
        let PlaybackState::Playing { track_id, .. } = runtime.playback_state() else {
            panic!("a track is playing");
        };
        runtime
            .handle_playback_backend_error(PlaybackBackendError {
                track_id: Some(track_id),
                message: "Could not open the audio device.".to_owned(),
                started: false,
            })
            .expect("handle backend error");
    };

    for _ in 0..4 {
        fail_current(&mut runtime);
    }
    assert!(matches!(
        runtime.playback_state(),
        PlaybackState::Playing { .. }
    ));
    fail_current(&mut runtime);

    assert_eq!(runtime.playback_state(), PlaybackState::Stopped);
    assert_eq!(
        runtime
            .notifications()
            .ephemeral_queue()
            .back()
            .map(|notification| notification.body.as_str()),
        Some("Playback stopped: several tracks in a row failed to play.")
    );
    // Stopping ends the run, so a start that bypasses playback commands
    // (an audio CD's Play) counts afresh.
    assert_eq!(runtime.consecutive_failed_starts, 0);

    std::fs::remove_dir_all(root).expect("remove test library");
}

/// #431: only failed starts in a row count. A track that plays to its
/// end, or starts and fails mid-track, starts the count again.
#[test]
fn a_track_that_plays_resets_the_failed_start_count() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::CycleRepeatMode,
        ))
        .expect("repeat all");
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play track 1");
    let fail_current = |runtime: &mut ApplicationRuntime, started: bool| {
        let PlaybackState::Playing { track_id, .. } = runtime.playback_state() else {
            panic!("a track is playing");
        };
        runtime
            .handle_playback_backend_error(PlaybackBackendError {
                track_id: Some(track_id),
                message: "No decoder available.".to_owned(),
                started,
            })
            .expect("handle backend error");
    };

    for _ in 0..4 {
        fail_current(&mut runtime, false);
    }
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack))
        .expect("the playing track ends");
    for _ in 0..4 {
        fail_current(&mut runtime, false);
    }
    // A track that started, then failed mid-track, is not a failed start.
    fail_current(&mut runtime, true);
    for _ in 0..4 {
        fail_current(&mut runtime, false);
    }

    assert!(matches!(
        runtime.playback_state(),
        PlaybackState::Playing { .. }
    ));

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_pause_request_from_the_sound_server_pauses_playing_audio_and_says_why() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play");

    runtime
        .handle_playback_pause_request()
        .expect("handle pause request");

    assert!(matches!(
        runtime.playback_state(),
        PlaybackState::Paused { track_id: paused, .. } if paused == playable(1)
    ));
    let notification = runtime
        .notifications()
        .current_ephemeral()
        .expect("playback notification");
    assert_eq!(notification.category, NotificationCategory::Playback);
    assert!(notification.body.starts_with("Paused:"));

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_pause_request_while_nothing_plays_changes_nothing() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);

    runtime
        .handle_playback_pause_request()
        .expect("handle pause request");

    assert_eq!(runtime.playback_state(), PlaybackState::Stopped);
    assert!(runtime.notifications().current_ephemeral().is_none());

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_cycles_shuffle_mode_without_playback_service() {
    let mut runtime = ApplicationRuntime::new();

    assert_eq!(runtime.playback_options(), PlaybackOptions::default());
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::CycleShuffleMode
        )),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.playback_options(),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Pure,
            repeat_mode: RepeatMode::Off,
        }
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::CycleShuffleMode
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playback_options().shuffle_mode, ShuffleMode::Smart);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::CycleShuffleMode
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playback_options().shuffle_mode, ShuffleMode::Off);
}

#[test]
fn runtime_persists_shuffle_cycle_to_settings_store() {
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::default(),
    )))
    .expect("load settings from test store");

    assert_eq!(
        runtime.settings().playback.shuffle_mode,
        ShuffleMode::Off,
        "fresh settings start with shuffle off"
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::CycleShuffleMode
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.settings().playback.shuffle_mode, ShuffleMode::Pure);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SetShuffleMode(ShuffleMode::Off)
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.settings().playback.shuffle_mode, ShuffleMode::Off);
}

#[test]
fn runtime_restores_persisted_shuffle_at_startup() {
    let mut initial_settings = UserSettings::default();
    initial_settings.playback.shuffle_mode = ShuffleMode::Smart;
    let runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(initial_settings)))
            .expect("load settings from test store");

    assert_eq!(runtime.playback_options().shuffle_mode, ShuffleMode::Smart);
}

#[test]
fn runtime_sets_shuffle_mode_without_playback_service() {
    let mut runtime = ApplicationRuntime::new();

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SetShuffleMode(ShuffleMode::Pure)
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playback_options().shuffle_mode, ShuffleMode::Pure);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SetShuffleMode(ShuffleMode::Off)
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playback_options().shuffle_mode, ShuffleMode::Off);
}

#[test]
fn runtime_cycles_repeat_without_playback_service() {
    let mut runtime = ApplicationRuntime::new();

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::CycleRepeatMode
        )),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.playback_options(),
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Off,
            repeat_mode: RepeatMode::All,
        }
    );
}

#[test]
fn now_playing_reports_playback_options() {
    let mut runtime = ApplicationRuntime::new();

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::CycleShuffleMode
        )),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.now_playing().options,
        PlaybackOptions {
            shuffle_mode: ShuffleMode::Pure,
            repeat_mode: RepeatMode::Off,
        }
    );
}

#[test]
fn runtime_play_next_track_skips_missing_tracks() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("first.flac"), b"not real audio").expect("write first track");
    std::fs::write(root.join("third.flac"), b"not real audio").expect("write third track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let first_track = test_track(track_id(1), "first.flac");
    let mut missing_track = test_track(track_id(2), "missing.flac");
    missing_track.location = missing_track_location("missing.flac");
    let third_track = test_track(track_id(3), "third.flac");
    assert_eq!(store.save_track(first_track), Ok(()));
    assert_eq!(store.save_track(missing_track), Ok(()));
    assert_eq!(store.save_track(third_track), Ok(()));

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        })),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack)),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(3),
            position: std::time::Duration::ZERO,
        }
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

/// Under Repeat One a track that ends by itself plays again, while the
/// user's Next still moves on, as in iTunes.
#[test]
fn repeat_one_replays_a_finished_track_but_lets_the_user_skip() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        })),
        Ok(CommandOutcome::Done)
    );
    for _ in 0..2 {
        assert_eq!(
            runtime.handle_command(ApplicationCommand::Playback(
                PlaybackCommand::CycleRepeatMode
            )),
            Ok(CommandOutcome::Done)
        );
    }
    assert_eq!(runtime.playback_options().repeat_mode, RepeatMode::One);
    let playing = |runtime: &ApplicationRuntime| match runtime.playback_state() {
        PlaybackState::Playing { track_id, position } => Some((track_id, position)),
        _ => None,
    };
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::Seek(
            std::time::Duration::from_secs(30)
        ))),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack)),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        playing(&runtime),
        Some((playable(1), std::time::Duration::ZERO)),
        "the ended track replays from the start"
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SkipCurrentTrack
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        playing(&runtime).map(|(track_id, _)| track_id),
        Some(playable(2)),
        "Next moves on"
    );

    assert_eq!(
        runtime.handle_playback_backend_error(PlaybackBackendError {
            track_id: Some(playable(2)),
            message: "No decoder available.".to_owned(),
            started: false,
        }),
        Ok(())
    );
    assert_eq!(
        playing(&runtime).map(|(track_id, _)| track_id),
        Some(playable(3)),
        "a track that failed to play is not replayed"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

/// #78: a track played from a 1-result search has a single-track queue;
/// clearing the search must widen the queue to the full view so
/// auto-advance continues instead of stopping.
fn three_track_playback_runtime(root: &std::path::Path) -> ApplicationRuntime {
    std::fs::create_dir_all(root).expect("create test library");
    for name in ["a.flac", "b.flac", "c.flac"] {
        std::fs::write(root.join(name), b"not real audio").expect("write track");
    }
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for (id, name) in [(1, "a.flac"), (2, "b.flac"), (3, "c.flac")] {
        assert_eq!(store.save_track(test_track(track_id(id), name)), Ok(()));
    }
    ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.to_path_buf())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()))
}

#[test]
fn repopulate_queue_widens_searched_results_so_auto_advance_continues() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);

    // Play track 1 from a search narrowed to just that track.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: PlaybackQueueRequest {
                source: library_search_results(),
                ordered_track_ids: vec![track_id(1)],
            },
        })),
        Ok(CommandOutcome::Done)
    );

    // Clearing the search widens the queue to the whole library.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::RepopulateQueue(library_queue(&runtime))
        )),
        Ok(CommandOutcome::Done)
    );
    // The playing track and transport are untouched — no reload.
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(1),
            position: std::time::Duration::ZERO,
        }
    );

    // Auto-advance now continues through the full library instead of
    // stopping at the end of the one-track search queue.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack)),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(2),
            position: std::time::Duration::ZERO,
        }
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn play_queue_track_starts_upcoming_entry_without_rebuilding_the_queue() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        })),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::PlayQueueTrack(playable(2))
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(2),
            position: std::time::Duration::ZERO,
        }
    );
    assert_eq!(
        runtime
            .playback_queue_upcoming_preview(10)
            .iter()
            .map(|entry| entry.track_id())
            .collect::<Vec<_>>(),
        &[playable(3)]
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack)),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(3),
            position: std::time::Duration::ZERO,
        }
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

fn change_playback_options(
    runtime: &mut ApplicationRuntime,
    track_ids: &[i64],
    change: sustain_domain::TrackPlaybackOptionsChange,
) {
    assert_eq!(
        runtime.handle_command(ApplicationCommand::ChangeTrackPlaybackOptions {
            track_ids: track_ids.iter().copied().map(track_id).collect(),
            change,
        }),
        Ok(CommandOutcome::Done)
    );
}

fn skipped_when_shuffling(skip: bool) -> sustain_domain::TrackPlaybackOptionsChange {
    sustain_domain::TrackPlaybackOptionsChange {
        skip_when_shuffling: Some(skip),
        ..Default::default()
    }
}

fn volume_adjusted_by(percent: i64) -> sustain_domain::TrackPlaybackOptionsChange {
    sustain_domain::TrackPlaybackOptionsChange {
        volume_adjustment: sustain_domain::VolumeAdjustment::new(percent),
        ..Default::default()
    }
}

fn upcoming_tracks(runtime: &ApplicationRuntime) -> Vec<sustain_domain::PlayableId> {
    runtime
        .playback_queue_upcoming_preview(10)
        .iter()
        .map(|entry| entry.track_id())
        .collect()
}

#[test]
fn a_track_plays_at_its_volume_adjustment_from_its_start_time() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    let start = std::time::Duration::from_secs(5);
    change_playback_options(
        &mut runtime,
        &[1],
        sustain_domain::TrackPlaybackOptionsChange {
            volume_adjustment: sustain_domain::VolumeAdjustment::new(40),
            range: sustain_domain::PlaybackRange::new(Some(start), None),
            ..Default::default()
        },
    );

    let play = |runtime: &mut ApplicationRuntime, id: i64| {
        let queue = library_queue(runtime);
        runtime
            .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
                track_id: track_id(id),
                queue,
            }))
            .expect("play track");
    };
    let adjustment = |runtime: &ApplicationRuntime| {
        let service = runtime.playback_service().expect("playback service");
        service.volume_adjustment().percent()
    };

    play(&mut runtime, 1);
    assert_eq!(adjustment(&runtime), 40);
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(1),
            position: start,
        }
    );

    // The track being played takes a new adjustment at once.
    change_playback_options(&mut runtime, &[1, 2], volume_adjusted_by(-25));
    assert_eq!(adjustment(&runtime), -25);
    change_playback_options(&mut runtime, &[2], volume_adjusted_by(60));
    assert_eq!(adjustment(&runtime), -25, "track 2 is not the one playing");

    play(&mut runtime, 3);
    assert_eq!(adjustment(&runtime), 0);
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(3),
            position: std::time::Duration::ZERO,
        }
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_date_added_set_by_hand_is_kept_in_the_library_and_told_to_the_views() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for (id, name) in [(1, "a.flac"), (2, "b.flac"), (3, "c.flac")] {
        assert_eq!(store.save_track(test_track(track_id(id), name)), Ok(()));
    }
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");
    let _ = runtime.take_library_changes();
    // The library keeps whole seconds.
    let discovered = std::time::UNIX_EPOCH + std::time::Duration::new(1_113_300_000, 500);
    let kept = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_113_300_000);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetDateAdded {
            track_ids: vec![track_id(1), track_id(3), track_id(9)],
            date_added: discovered,
        }),
        Ok(CommandOutcome::Done),
        "track 9 is not in the library"
    );

    let dates_added = |tracks: &[Track]| {
        tracks
            .iter()
            .map(|track| (track.id.get(), track.statistics.date_added_at))
            .collect::<Vec<_>>()
    };
    let expected = vec![(1, Some(kept)), (2, None), (3, Some(kept))];
    assert_eq!(dates_added(runtime.library_tracks()), expected);
    assert_eq!(dates_added(&store.tracks().expect("tracks")), expected);
    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([
            (track_id(1), fields_changed(TrackFields::STATISTICS)),
            (track_id(3), fields_changed(TrackFields::STATISTICS)),
        ])
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn play_statistics_carried_over_replace_the_counts_and_dates_but_not_the_date_added() {
    let added = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    let mut track = test_track(track_id(1), "a.flac");
    track.statistics = PlayStatistics::added_at(added);
    track.statistics.record_play(added);
    let (mut runtime, store) = runtime_holding(vec![track]);
    let _ = runtime.take_library_changes();
    // The library keeps whole seconds.
    let played = std::time::UNIX_EPOCH + std::time::Duration::new(1_400_000_000, 250);
    let skipped = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_300_000_000);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetPlayStatistics {
            track_id: track_id(1),
            play_count: 42,
            skip_count: 3,
            last_played_at: Some(played),
            last_skipped_at: Some(skipped),
        }),
        Ok(CommandOutcome::Done)
    );

    let expected = PlayStatistics {
        play_count: 42,
        skip_count: 3,
        last_played_at: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_400_000_000)),
        last_skipped_at: Some(skipped),
        date_added_at: Some(added),
    };
    assert_eq!(runtime.library_tracks()[0].statistics, expected);
    assert_eq!(store.tracks().expect("tracks")[0].statistics, expected);
    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([(track_id(1), fields_changed(TrackFields::STATISTICS))])
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetPlayStatistics {
            track_id: track_id(9),
            play_count: 1,
            skip_count: 0,
            last_played_at: None,
            last_skipped_at: None,
        }),
        Err(ApplicationRuntimeError::TrackUnavailable),
        "track 9 is not in the library"
    );
}

#[test]
fn analysis_held_back_on_battery_is_told_once_while_the_hold_lasts() {
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::default(),
    )))
    .expect("load settings");
    let announced = |runtime: &ApplicationRuntime| {
        let notices = runtime.notifications();
        let is_pause = |notice: &&crate::Notification| {
            notice.body == crate::notifications::analysis_paused_on_battery_text()
        };
        assert_eq!(
            notices.persistent_stack().iter().filter(is_pause).count(),
            0,
            "a lasting notice would turn its spinner while nothing works"
        );
        notices.ephemeral_queue().iter().filter(is_pause).count()
    };
    let idle = |paused_on_battery| crate::AnalysisProgress::Idle {
        completed: 0,
        failed: 0,
        audio_recorded: false,
        paused_on_battery,
    };

    runtime.set_on_battery(true);
    runtime.apply_analysis_progress(idle(true));
    runtime.apply_analysis_progress(idle(true));
    assert_eq!(
        announced(&runtime),
        1,
        "announced once, however often it idles"
    );

    runtime.set_on_battery(false);
    assert_eq!(announced(&runtime), 0, "mains power ends the pause");

    runtime.set_on_battery(true);
    runtime.apply_analysis_progress(idle(true));
    assert_eq!(announced(&runtime), 1, "a new pause is told again");

    let mut settings = runtime.settings().clone();
    settings.background_jobs.analyze_on_battery = true;
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(settings)),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        announced(&runtime),
        0,
        "letting analysis run on battery ends the pause"
    );
}

#[test]
fn changed_playback_options_are_recorded_for_the_views() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for (id, name) in [(1, "a.flac"), (2, "b.flac")] {
        assert_eq!(store.save_track(test_track(track_id(id), name)), Ok(()));
    }
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize");
    change_playback_options(&mut runtime, &[2], skipped_when_shuffling(true));
    let _ = runtime.take_library_changes();

    change_playback_options(&mut runtime, &[1, 2], skipped_when_shuffling(true));

    assert!(runtime.shuffle_skips(track_id(1)));
    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([(track_id(1), TrackChange::playback_options())]),
        "track 2 was skipped already"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn playback_options_are_kept_in_the_library_and_default_ones_forgotten() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for (id, name) in [(1, "a.flac"), (2, "b.flac")] {
        assert_eq!(store.save_track(test_track(track_id(id), name)), Ok(()));
    }
    let runtime_over = |store: Arc<SqliteLibraryStore>| {
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
            UserSettings::with_library_path(Some(root.clone())),
        )))
        .expect("load settings")
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize")
    };
    let mut runtime = runtime_over(store.clone());

    change_playback_options(&mut runtime, &[1, 2, 9], skipped_when_shuffling(true));
    change_playback_options(&mut runtime, &[2], volume_adjusted_by(-30));
    change_playback_options(&mut runtime, &[1], skipped_when_shuffling(false));

    let expected = sustain_domain::TrackPlaybackOptions {
        volume_adjustment: sustain_domain::VolumeAdjustment::new(-30).expect("adjustment"),
        skip_when_shuffling: true,
        ..Default::default()
    };
    assert_eq!(runtime.track_playback_options(track_id(2)), expected);
    assert_eq!(
        store.track_playback_options(),
        Ok(std::collections::HashMap::from([(track_id(2), expected)])),
        "track 1 is back to the defaults and track 9 is not in the library"
    );

    let reopened = runtime_over(store);
    assert_eq!(reopened.track_playback_options(track_id(2)), expected);
    assert_eq!(
        reopened.track_playback_options(track_id(1)),
        sustain_domain::TrackPlaybackOptions::default()
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_track_removed_from_the_library_leaves_no_playback_options_behind() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for (id, name) in [(1, "a.flac"), (2, "b.flac")] {
        assert_eq!(store.save_track(test_track(track_id(id), name)), Ok(()));
    }
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize");
    change_playback_options(&mut runtime, &[2], volume_adjusted_by(-30));

    assert_eq!(
        runtime.handle_command(ApplicationCommand::RemoveTracksFromLibrary {
            track_ids: vec![track_id(2)],
        }),
        Ok(CommandOutcome::Done)
    );

    // The next track imported can be given the id 2.
    assert_eq!(
        runtime.track_playback_options(track_id(2)),
        sustain_domain::TrackPlaybackOptions::default()
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_shuffle_passes_over_the_tracks_marked_to_skip() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    change_playback_options(&mut runtime, &[2], skipped_when_shuffling(true));

    // In order, the track plays like any other.
    let queue = library_queue(&runtime);
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue,
        }))
        .expect("play track");
    assert_eq!(upcoming_tracks(&runtime), &[playable(2), playable(3)]);

    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SetShuffleMode(ShuffleMode::Pure),
        ))
        .expect("shuffle");
    assert_eq!(upcoming_tracks(&runtime), &[playable(3)]);

    // A queue started while shuffling leaves it out too, and a track
    // marked while it waits in a shuffle leaves the shuffle.
    let queue = library_queue(&runtime);
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue,
        }))
        .expect("play track");
    assert_eq!(upcoming_tracks(&runtime), &[playable(3)]);
    change_playback_options(&mut runtime, &[3], skipped_when_shuffling(true));
    assert_eq!(upcoming_tracks(&runtime), &[]);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn smart_shuffle_does_not_pick_a_track_marked_to_skip() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    change_playback_options(&mut runtime, &[2, 3], skipped_when_shuffling(true));
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SetShuffleMode(ShuffleMode::Smart),
        ))
        .expect("smart shuffle");
    let queue = library_queue(&runtime);
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue,
        }))
        .expect("play track");
    assert!(runtime.playback_queue_uses_lazy_continuation());

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack))
        .expect("next");
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Stopped,
        "nothing is left to pick"
    );

    change_playback_options(&mut runtime, &[3], skipped_when_shuffling(false));
    let queue = library_queue(&runtime);
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue,
        }))
        .expect("play track");
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack))
        .expect("next");
    assert_eq!(runtime.playback_state().playable(), Some(playable(3)));

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn shuffling_a_list_starts_on_a_track_the_shuffle_does_not_skip() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    change_playback_options(&mut runtime, &[1, 2], skipped_when_shuffling(true));
    let shuffle_the_library = |runtime: &mut ApplicationRuntime| {
        let queue = library_queue(runtime);
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayList {
            queue,
            shuffle: true,
        }))
    };

    assert_eq!(shuffle_the_library(&mut runtime), Ok(CommandOutcome::Done));
    assert_eq!(runtime.playback_state().playable(), Some(playable(3)));
    assert_eq!(upcoming_tracks(&runtime), &[]);

    // A list of nothing but skipped tracks leaves playback as it was.
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::Stop))
        .expect("stop");
    change_playback_options(&mut runtime, &[3], skipped_when_shuffling(true));
    assert_eq!(shuffle_the_library(&mut runtime), Ok(CommandOutcome::Done));
    assert_eq!(runtime.playback_state(), PlaybackState::Stopped);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_play_counts_against_the_part_of_the_track_that_plays() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("song.flac"), b"not real audio").expect("write fake track");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(1);
    let mut track = test_track(id, "song.flac");
    track.metadata.duration = Some(std::time::Duration::from_secs(600));
    assert_eq!(store.save_track(track), Ok(()));
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));
    // Twenty seconds of the ten minutes play: half of them make a play.
    change_playback_options(
        &mut runtime,
        &[1],
        sustain_domain::TrackPlaybackOptionsChange {
            range: sustain_domain::PlaybackRange::new(
                Some(std::time::Duration::from_secs(100)),
                Some(std::time::Duration::from_secs(120)),
            ),
            ..Default::default()
        },
    );
    let queue = library_queue(&runtime);
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: id,
            queue,
        }))
        .expect("play track");
    let play_count =
        |runtime: &ApplicationRuntime| runtime.library_tracks()[0].statistics.play_count;

    for _ in 0..9 {
        advance_playback_tick(
            &mut runtime,
            monotonic_clock.as_ref(),
            std::time::Duration::from_secs(1),
        )
        .expect("tick");
    }
    assert_eq!(play_count(&runtime), 0);
    advance_playback_tick(
        &mut runtime,
        monotonic_clock.as_ref(),
        std::time::Duration::from_secs(1),
    )
    .expect("tick");
    assert_eq!(play_count(&runtime), 1);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn unchecked_songs_stay_in_the_library_and_play_only_on_request() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    let queue = library_queue(&runtime);
    runtime
        .handle_command(ApplicationCommand::SetTracksChecked {
            track_ids: vec![track_id(1), track_id(3)],
            checked: false,
        })
        .expect("uncheck");
    assert!(
        !runtime
            .library_store()
            .expect("store")
            .track(track_id(1))
            .expect("read")
            .expect("track")
            .checked
    );
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayList {
            queue: queue.clone(),
            shuffle: false,
        }))
        .expect("play");
    assert_eq!(runtime.playback_state().playable(), Some(playable(2)));
    assert!(upcoming_tracks(&runtime).is_empty());
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue,
        }))
        .expect("explicit play");
    assert_eq!(runtime.playback_state().playable(), Some(playable(1)));
    assert_eq!(upcoming_tracks(&runtime), vec![playable(2)]);
    runtime
        .handle_command(ApplicationCommand::SetTracksChecked {
            track_ids: vec![track_id(2)],
            checked: false,
        })
        .expect("uncheck last");
    assert!(upcoming_tracks(&runtime).is_empty());
    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn play_list_starts_the_first_track_in_order_with_shuffle_off() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SetShuffleMode(ShuffleMode::Smart)
        )),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayList {
            queue: PlaybackQueueRequest {
                source: PlaybackQueueSource::Album,
                ordered_track_ids: vec![track_id(3), track_id(1), track_id(2)],
            },
            shuffle: false,
        })),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(runtime.playback_options().shuffle_mode, ShuffleMode::Off);
    assert_eq!(runtime.playback_state().playable(), Some(playable(3)));
    assert_eq!(
        runtime
            .playback_queue_upcoming_preview(10)
            .iter()
            .map(|entry| entry.track_id())
            .collect::<Vec<_>>(),
        &[playable(1), playable(2)]
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn play_list_shuffled_starts_anywhere_in_the_list_with_pure_shuffle() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    let list = vec![track_id(1), track_id(2), track_id(3)];

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayList {
            queue: PlaybackQueueRequest {
                source: PlaybackQueueSource::Album,
                ordered_track_ids: list.clone(),
            },
            shuffle: true,
        })),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(runtime.playback_options().shuffle_mode, ShuffleMode::Pure);
    let Some(sustain_domain::PlayableId::Library(started)) = runtime.playback_state().playable()
    else {
        panic!("a shuffled list starts playing");
    };
    assert!(list.contains(&started));
    assert_eq!(runtime.playback_queue_upcoming_preview(10).len(), 2);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn shuffle_play_keeps_enhanced_for_search_results_on_advance_and_skip() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    runtime.settings.playback.smart_shuffle_entropy = sustain_domain::SmartShuffleEntropy::Focused;
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SetShuffleMode(ShuffleMode::Smart),
        ))
        .expect("enable enhanced shuffle");
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayList {
            queue: PlaybackQueueRequest {
                source: library_search_results(),
                ordered_track_ids: vec![track_id(1), track_id(2)],
            },
            shuffle: true,
        }))
        .expect("shuffle search results");

    assert_eq!(runtime.settings().playback.shuffle_mode, ShuffleMode::Smart);
    assert!(runtime.playback_queue.needs_lazy_pick());
    let first = runtime.playback_state().playable().expect("started");
    let second = if first == playable(1) {
        playable(2)
    } else {
        playable(1)
    };
    assert!([playable(1), playable(2)].contains(&first));
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack))
        .expect("advance");
    assert_eq!(runtime.playback_state().playable(), Some(second));

    // Repeat All allows the first result back into the pool on a skip.
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::CycleRepeatMode,
        ))
        .expect("repeat all");
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SkipCurrentTrack,
        ))
        .expect("skip");
    assert_eq!(runtime.playback_state().playable(), Some(first));

    // Once repeat is off the exhausted list stops, after explicit requests.
    runtime.playback_queue.set_repeat_mode(RepeatMode::Off);
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::EnqueueNext(
            vec![track_id(3)],
        )))
        .expect("queue another track");
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack))
        .expect("play queued track");
    assert_eq!(runtime.playback_state().playable(), Some(playable(3)));
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack))
        .expect("end of results");
    assert_eq!(runtime.playback_state(), PlaybackState::Stopped);
    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn play_list_without_a_playable_track_changes_nothing() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayList {
            queue: PlaybackQueueRequest {
                source: PlaybackQueueSource::Album,
                ordered_track_ids: vec![track_id(99)],
            },
            shuffle: true,
        })),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(runtime.playback_options().shuffle_mode, ShuffleMode::Off);
    assert_eq!(runtime.playback_state(), PlaybackState::Stopped);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn repopulate_queue_preserves_curated_up_next_before_widened_continuation() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: PlaybackQueueRequest {
                source: library_search_results(),
                ordered_track_ids: vec![track_id(1)],
            },
        })),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::EnqueueLast(
            vec![track_id(3)]
        ))),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::RepopulateQueue(library_queue(&runtime))
        )),
        Ok(CommandOutcome::Done)
    );

    let preview = runtime.playback_queue_upcoming_preview(10);
    assert_eq!(
        preview
            .iter()
            .map(|entry| (entry.track_id(), entry.kind()))
            .collect::<Vec<_>>(),
        &[
            (playable(3), PlaybackQueueEntryKind::Curated),
            (playable(2), PlaybackQueueEntryKind::Continuation),
        ]
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn repopulate_queue_is_left_alone_when_playing_track_absent_from_request() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);

    // Play track 1 from a two-track search result.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: PlaybackQueueRequest {
                source: library_search_results(),
                ordered_track_ids: vec![track_id(1), track_id(2)],
            },
        })),
        Ok(CommandOutcome::Done)
    );

    // A repopulate request that does not contain the playing track (the
    // user switched views before clearing the search) must be ignored so
    // the queue keeps its anchor.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::RepopulateQueue(PlaybackQueueRequest {
                source: library_search_results(),
                ordered_track_ids: vec![track_id(3)],
            })
        )),
        Ok(CommandOutcome::Done)
    );

    // The original [1, 2] queue is intact, so Next still advances to 2.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack)),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(2),
            position: std::time::Duration::ZERO,
        }
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn repopulate_queue_never_widens_an_album_queue() {
    assert_repopulate_queue_never_widens(PlaybackQueueSource::Album);
}

#[test]
fn repopulate_queue_never_widens_an_artist_queue() {
    assert_repopulate_queue_never_widens(PlaybackQueueSource::Artist);
}

fn assert_repopulate_queue_never_widens(source: PlaybackQueueSource) {
    // "Playing in an album ALWAYS queues the album, nothing more, nothing
    // less" (#78): clearing a search must not widen an album queue, even
    // when the user has since switched to the Songs view (which would ask
    // to repopulate from the full library).
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);

    // Play track 1 as part of a two-track album that excludes track 3.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: PlaybackQueueRequest {
                source,
                ordered_track_ids: vec![track_id(1), track_id(2)],
            },
        })),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::RepopulateQueue(library_queue(&runtime))
        )),
        Ok(CommandOutcome::Done)
    );

    // The album queue is intact: Next reaches the album's second track,
    // and a further Next stops rather than spilling into track 3.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack)),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(2),
            position: std::time::Duration::ZERO,
        }
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack)),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playback_state(), PlaybackState::Stopped);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn repopulate_queue_is_a_noop_when_nothing_is_playing() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);

    // No track playing: there is no anchor to preserve, so the command
    // must succeed without starting playback.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::RepopulateQueue(library_queue(&runtime))
        )),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playback_state(), PlaybackState::Stopped);

    std::fs::remove_dir_all(root).expect("remove test library");
}

fn upcoming_track_ids(runtime: &ApplicationRuntime) -> Vec<TrackId> {
    runtime
        .playback_queue_upcoming_preview(usize::MAX)
        .into_iter()
        .map(|entry| {
            entry
                .track_id()
                .library_track_id()
                .expect("a library queue holds library tracks")
        })
        .collect()
}

fn play_from_library_in_order(
    runtime: &mut ApplicationRuntime,
    playing: TrackId,
    ordered_track_ids: Vec<TrackId>,
) {
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: playing,
            queue: PlaybackQueueRequest {
                source: PlaybackQueueSource::Library,
                ordered_track_ids,
            },
        })),
        Ok(CommandOutcome::Done)
    );
}

#[test]
fn resort_queue_follows_the_view_that_defined_the_queue() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    play_from_library_in_order(
        &mut runtime,
        track_id(2),
        vec![track_id(1), track_id(2), track_id(3)],
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::ResortQueue(
            PlaybackQueueRequest {
                source: PlaybackQueueSource::Library,
                ordered_track_ids: vec![track_id(3), track_id(2), track_id(1)],
            }
        ))),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(upcoming_track_ids(&runtime), vec![track_id(1)]);

    // Re-sorting another list — here a search over the library — leaves
    // the queue alone.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::ResortQueue(
            PlaybackQueueRequest {
                source: library_search_results(),
                ordered_track_ids: vec![track_id(2), track_id(3), track_id(1)],
            }
        ))),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(upcoming_track_ids(&runtime), vec![track_id(1)]);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn tracks_added_to_the_playing_playlist_join_its_queue() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylist {
            name: "Mix".to_owned(),
            parent_folder_id: None,
        }),
        Ok(CommandOutcome::Created(PlaylistItem::Playlist(
            playlist_id(1)
        )))
    );
    let playlist_id = runtime.playlists()[0].id;
    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddTracksToPlaylist {
            playlist_id,
            track_ids: vec![track_id(2), track_id(1)],
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(2),
            queue: PlaybackQueueRequest {
                source: PlaybackQueueSource::Playlist(playlist_id),
                ordered_track_ids: vec![track_id(2), track_id(1)],
            },
        })),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddTracksToPlaylist {
            playlist_id,
            track_ids: vec![track_id(3)],
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(upcoming_track_ids(&runtime), vec![track_id(1), track_id(3)]);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_track_going_missing_leaves_the_queue_order_alone() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    play_from_library_in_order(
        &mut runtime,
        track_id(3),
        vec![track_id(3), track_id(1), track_id(2)],
    );

    // A failed play marks the track missing; the queue sheds it and
    // keeps the order the view gave it rather than falling back to id
    // order.
    std::fs::remove_file(root.join("b.flac")).expect("remove track");
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(2),
            queue: library_queue(&runtime),
        })),
        Err(ApplicationRuntimeError::TrackUnavailable)
    );
    assert_eq!(upcoming_track_ids(&runtime), vec![track_id(1)]);
    assert_eq!(runtime.playback_queue_current_track_id(), Some(playable(3)));

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_play_previous_track_skips_missing_tracks() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("first.flac"), b"not real audio").expect("write first track");
    std::fs::write(root.join("third.flac"), b"not real audio").expect("write third track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let first_track = test_track(track_id(1), "first.flac");
    let mut missing_track = test_track(track_id(2), "missing.flac");
    missing_track.location = missing_track_location("missing.flac");
    let third_track = test_track(track_id(3), "third.flac");
    assert_eq!(store.save_track(first_track), Ok(()));
    assert_eq!(store.save_track(missing_track), Ok(()));
    assert_eq!(store.save_track(third_track), Ok(()));

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(3),
            queue: library_queue(&runtime),
        })),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::PlayPreviousTrack
        )),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.playback_state(),
        PlaybackState::Playing {
            track_id: playable(1),
            position: std::time::Duration::ZERO,
        }
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

/// A file deleted behind Sustain's back is still recorded as available:
/// the track is found missing only when playback reaches it. Moving on
/// from it, in either direction, is what skipping a missing track means.
#[test]
fn runtime_adjacent_playback_moves_past_tracks_found_missing_on_the_way() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for (id, name) in [(1, "a.flac"), (2, "b.flac"), (3, "c.flac"), (4, "d.flac")] {
        std::fs::write(root.join(name), b"not real audio").expect("write track");
        assert_eq!(store.save_track(test_track(track_id(id), name)), Ok(()));
    }
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));
    let playing = |runtime: &ApplicationRuntime, id: i64| {
        assert_eq!(
            runtime.playback_state(),
            PlaybackState::Playing {
                track_id: playable(id),
                position: std::time::Duration::ZERO,
            }
        );
    };

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        })),
        Ok(CommandOutcome::Done)
    );
    std::fs::remove_file(root.join("b.flac")).expect("delete the second track's file");
    std::fs::remove_file(root.join("c.flac")).expect("delete the third track's file");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack)),
        Ok(CommandOutcome::Done)
    );
    playing(&runtime, 4);
    for id in [2, 3] {
        let stored = store.track(track_id(id)).expect("reload").expect("row");
        assert!(stored.location.is_missing(), "track {id} is marked missing");
    }

    std::fs::remove_file(root.join("a.flac")).expect("delete the first track's file");
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(
            PlaybackCommand::PlayPreviousTrack
        )),
        Ok(CommandOutcome::Done)
    );
    // Nothing playable lies before the fourth track any more: playback
    // stops there, as it does at the start of any queue.
    assert_eq!(runtime.playback_state(), PlaybackState::Stopped);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_set_rating_writes_metadata_and_updates_store_cache() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let track_path = root.join("track.flac");
    std::fs::write(&track_path, b"not real audio").expect("write fake track");

    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id, "track.flac")), Ok(()));
    let metadata_service = Arc::new(RecordingMetadataService::new(false));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), metadata_service.clone())
    .expect("library services initialize");
    let rating = Rating::new(5).expect("valid test rating");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetRating { track_id, rating }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        metadata_service.rating_writes(),
        vec![(track_path.clone(), rating)]
    );
    assert_eq!(runtime.library_tracks()[0].rating, rating);
    assert_eq!(
        store
            .track(track_id)
            .expect("load updated track")
            .map(|track| track.rating),
        Some(rating)
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_set_rating_applies_optimistic_update_and_reports_tag_write_failure() {
    // The new contract: the in-memory + SQLite update is applied
    // immediately and SetRating returns Ok(()) synchronously, so the
    // UI never blocks on the tag write. Tag-write failure surfaces
    // through the result sink rather than as a command error — the
    // durable outbox keeps retrying the courtesy file-tag mirror.
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let track_path = root.join("track.flac");
    std::fs::write(&track_path, b"not real audio").expect("write fake track");

    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id, "track.flac")), Ok(()));
    let metadata_service = Arc::new(RecordingMetadataService::new(true));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), metadata_service.clone())
    .expect("library services initialize");
    let (result_tx, result_rx) = async_channel::unbounded::<crate::MetadataWriterEvent>();
    runtime.set_metadata_writer_event_sink(result_tx);
    let rating = Rating::new(4).expect("valid test rating");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetRating { track_id, rating }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        metadata_service.rating_writes(),
        vec![(track_path.clone(), rating)]
    );
    // Optimistic state: in-memory + SQLite both reflect the new rating,
    // even though the disk tag write failed.
    assert_eq!(runtime.library_tracks()[0].rating, rating);
    assert_eq!(
        store
            .track(track_id)
            .expect("load updated track")
            .map(|track| track.rating),
        Some(rating)
    );
    // Failure is reported to the sink (UI surfaces a status-bar
    // message and refreshes the affected row).
    let crate::MetadataWriterEvent::Mirror(posted) = result_rx
        .try_recv()
        .expect("metadata writer posts the failure")
    else {
        panic!("expected mirror result");
    };
    assert_eq!(posted.track_id, track_id);
    assert_eq!(posted.kind, crate::MetadataWriteKind::Rating);
    assert_eq!(posted.outcome, crate::MetadataWriteOutcome::Failed);
    assert_eq!(
        std::fs::read(&track_path).expect("reference-mode audio remains readable"),
        b"not real audio"
    );
    assert_eq!(
        store
            .tag_mirrors_due(i64::MAX, 10)
            .expect("pending mirror")
            .len(),
        1
    );
    runtime.apply_metadata_writer_event(crate::MetadataWriterEvent::Mirror(posted));
    assert_eq!(
        runtime.notifications().persistent_stack()[0].category,
        NotificationCategory::MetadataWrite
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_fetched_cover_is_not_applied_over_artwork_set_since_the_fetch_began() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("track.flac"), b"not real audio").expect("write fake track");
    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id, "track.flac")), Ok(()));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(RecordingMetadataService::new(false)))
    .expect("library services initialize");
    let fetched_at = sustain_domain::ArtworkRevision::default();
    let fetched = || ApplicationCommand::SetFetchedArtwork {
        track_id,
        artwork: crate::test_artwork::valid_artwork(),
        fetched_at,
    };

    // The user clears the cover while the fetch is out (#372).
    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetArtwork {
            track_id,
            artwork: None,
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(fetched()),
        Err(ApplicationRuntimeError::FetchedArtworkSuperseded)
    );

    // A fetch from the current revision applies.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetFetchedArtwork {
            track_id,
            artwork: crate::test_artwork::valid_artwork(),
            fetched_at: fetched_at.next(),
        }),
        Ok(CommandOutcome::Done)
    );
    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn setting_or_clearing_artwork_updates_the_held_track() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("track.flac"), b"not real audio").expect("write fake track");
    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id, "track.flac")), Ok(()));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(RecordingMetadataService::new(false)))
    .expect("library services initialize");
    let has_embedded_artwork =
        |runtime: &ApplicationRuntime| runtime.library_tracks()[0].has_embedded_artwork;

    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetArtwork {
            track_id,
            artwork: Some(crate::test_artwork::valid_artwork()),
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(has_embedded_artwork(&runtime), Some(true));

    // Song Info reopened after Remove Artwork reads this (#472).
    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetArtwork {
            track_id,
            artwork: None,
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(has_embedded_artwork(&runtime), Some(false));

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_rejects_invalid_artwork_before_submitting_tag_write() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("track.flac"), b"not real audio").expect("write fake track");

    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id, "track.flac")), Ok(()));
    let metadata_service = Arc::new(RecordingMetadataService::new(false));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, metadata_service.clone())
    .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetArtwork {
            track_id,
            artwork: Some(b"not an image".to_vec()),
        }),
        Err(ApplicationRuntimeError::ArtworkRejected)
    );
    assert!(metadata_service.artwork_writes().is_empty());

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_update_metadata_writes_tags_and_updates_store_cache() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let track_path = root.join("track.flac");
    std::fs::write(&track_path, b"not real audio").expect("write fake track");

    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = test_track(track_id, "track.flac");
    track.metadata.title = Some("Old".to_owned());
    track.metadata.artist = Some("Artist".to_owned());
    assert_eq!(store.save_track(track), Ok(()));
    let metadata_service = Arc::new(RecordingMetadataService::new(false));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), metadata_service.clone())
    .expect("library services initialize");
    let change = MetadataChange {
        title: FieldChange::Set("New".to_owned()),
        artist: FieldChange::Clear,
        year: FieldChange::Set(2001),
        ..MetadataChange::default()
    };

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateMetadata {
            track_id,
            change: Box::new(change.clone()),
        }),
        Ok(CommandOutcome::Done)
    );

    let writes = metadata_service.metadata_writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, track_path);
    // The file takes the edited fields and leaves the rest as it holds them.
    assert_eq!(writes[0].1, change);
    assert_eq!(
        runtime.library_tracks()[0].metadata.title.as_deref(),
        Some("New")
    );
    assert_eq!(runtime.library_tracks()[0].metadata.artist, None);
    assert_eq!(runtime.library_tracks()[0].metadata.year, Some(2001));
    let stored = store
        .track(track_id)
        .expect("load updated track")
        .expect("track exists");
    assert_eq!(stored.metadata.title.as_deref(), Some("New"));
    assert_eq!(stored.metadata.artist, None);
    assert_eq!(stored.metadata.year, Some(2001));

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn metadata_edit_updates_the_search_index_immediately() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("track.flac"), b"not real audio").expect("write fake track");

    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    // Path is neutral ("track.flac") so the title is the only carrier of
    // "Before"/"After" in the search document.
    let mut track = test_track(track_id, "track.flac");
    track.metadata.title = Some("Before".to_owned());
    assert_eq!(store.save_track(track), Ok(()));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(RecordingMetadataService::new(false)))
    .expect("library services initialize");

    // Built during library load.
    assert!(runtime.search_matches(track_id, &normalize_query("before")));

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateMetadata {
            track_id,
            change: Box::new(MetadataChange {
                title: FieldChange::Set("After".to_owned()),
                ..MetadataChange::default()
            }),
        }),
        Ok(CommandOutcome::Done)
    );

    assert!(
        runtime.search_matches(track_id, &normalize_query("after")),
        "the edited title is searchable immediately"
    );
    assert!(
        !runtime.search_matches(track_id, &normalize_query("before")),
        "the stale title no longer matches after the edit"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn managed_metadata_update_moves_file_when_planned_path_changes() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let source_path = root.join("loose.flac");
    std::fs::write(&source_path, b"audio bytes").expect("write fake track");

    let track_id = track_id(31);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = test_track(track_id, "loose.flac");
    track.metadata.title = Some("Old".to_owned());
    track.metadata.artist = Some("Old Artist".to_owned());
    track.metadata.album = Some("Old Album".to_owned());
    assert_eq!(store.save_track(track), Ok(()));
    let mut settings = UserSettings::with_library_path(Some(root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let metadata_service = Arc::new(RecordingMetadataService::new(false));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), metadata_service.clone())
            .expect("library services initialize");
    let change = MetadataChange {
        title: FieldChange::Set("Song".to_owned()),
        artist: FieldChange::Set("Artist".to_owned()),
        album: FieldChange::Set("Album".to_owned()),
        track_number: FieldChange::Set(3),
        ..MetadataChange::default()
    };

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateMetadata {
            track_id,
            change: Box::new(change.clone()),
        }),
        Ok(CommandOutcome::Done)
    );

    let destination_path = root.join("Artist/Album/03 Song.flac");
    assert!(!source_path.exists());
    assert_eq!(
        std::fs::read(&destination_path).expect("destination exists"),
        b"audio bytes"
    );
    assert_eq!(
        metadata_service.metadata_writes(),
        vec![(
            destination_path.clone(),
            MetadataChange {
                title: FieldChange::Set("Song".to_owned()),
                artist: FieldChange::Set("Artist".to_owned()),
                album: FieldChange::Set("Album".to_owned()),
                // The track total the edit left alone stays as the file
                // holds it.
                track_number: FieldChange::Set(3),
                ..MetadataChange::default()
            }
        )]
    );
    assert_eq!(
        runtime.library_tracks()[0].location.relative_path.as_path(),
        Path::new("Artist/Album/03 Song.flac")
    );
    assert_eq!(
        store
            .track(track_id)
            .expect("load updated track")
            .map(|track| track.location.relative_path.to_path_buf()),
        Some(PathBuf::from("Artist/Album/03 Song.flac"))
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn managed_metadata_update_skips_a_path_another_track_holds_without_its_file() {
    // The canonical path belongs to a track whose file is missing: the disk
    // has nothing there, yet the path is the other track's.
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("loose.flac"), b"audio bytes").expect("write fake track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(
        store.save_track(test_track(track_id(1), "Artist/Album/Song.flac")),
        Ok(())
    );
    let moving_id = track_id(2);
    assert_eq!(
        store.save_track(test_track(moving_id, "loose.flac")),
        Ok(())
    );
    let mut settings = UserSettings::with_library_path(Some(root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(
                store.clone(),
                Arc::new(RecordingMetadataService::new(false)),
            )
            .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateMetadata {
            track_id: moving_id,
            change: Box::new(MetadataChange {
                title: FieldChange::Set("Song".to_owned()),
                artist: FieldChange::Set("Artist".to_owned()),
                album: FieldChange::Set("Album".to_owned()),
                ..MetadataChange::default()
            }),
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        std::fs::read(root.join("Artist/Album/Song 2.flac")).expect("moved file"),
        b"audio bytes"
    );
    assert_eq!(
        store
            .track(moving_id)
            .expect("load moved track")
            .map(|track| track.location.relative_path.to_path_buf()),
        Some(PathBuf::from("Artist/Album/Song 2.flac"))
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn managed_metadata_update_keeps_file_in_place_for_non_path_fields() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let track_path = root.join("Artist/Album/01 Song.flac");
    std::fs::create_dir_all(track_path.parent().expect("test path has parent"))
        .expect("create album directory");
    std::fs::write(&track_path, b"audio bytes").expect("write fake track");

    let track_id = track_id(32);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = test_track(track_id, "Artist/Album/01 Song.flac");
    track.metadata.title = Some("Song".to_owned());
    track.metadata.artist = Some("Artist".to_owned());
    track.metadata.album = Some("Album".to_owned());
    track.metadata.track_number = Some(1);
    assert_eq!(store.save_track(track), Ok(()));
    let mut settings = UserSettings::with_library_path(Some(root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let metadata_service = Arc::new(RecordingMetadataService::new(false));
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store.clone(), metadata_service.clone())
            .expect("library services initialize");
    let change = MetadataChange {
        year: FieldChange::Set(1999),
        genre: FieldChange::Set("Rock".to_owned()),
        ..MetadataChange::default()
    };

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateMetadata {
            track_id,
            change: Box::new(change.clone()),
        }),
        Ok(CommandOutcome::Done)
    );

    assert!(track_path.exists());
    let writes = metadata_service.metadata_writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, track_path);
    assert_eq!(writes[0].1, change);
    assert_eq!(
        runtime.library_tracks()[0].location.relative_path.as_path(),
        Path::new("Artist/Album/01 Song.flac")
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_update_metadata_applies_optimistic_update_and_reports_tag_write_failure() {
    // Same contract as set_rating in the non-managed-rename branch:
    // in-memory + SQLite update is applied synchronously, tag write
    // is dispatched to the async writer, failure surfaces on the
    // result sink.
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let track_path = root.join("track.flac");
    std::fs::write(&track_path, b"not real audio").expect("write fake track");

    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = test_track(track_id, "track.flac");
    track.metadata.title = Some("Old".to_owned());
    assert_eq!(store.save_track(track), Ok(()));
    let metadata_service = Arc::new(RecordingMetadataService::with_metadata_write_failure());
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), metadata_service.clone())
    .expect("library services initialize");
    let (result_tx, result_rx) = async_channel::unbounded::<crate::MetadataWriterEvent>();
    runtime.set_metadata_writer_event_sink(result_tx);
    let change = MetadataChange {
        title: FieldChange::Set("New".to_owned()),
        ..MetadataChange::default()
    };

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateMetadata {
            track_id,
            change: Box::new(change.clone()),
        }),
        Ok(CommandOutcome::Done)
    );

    let writes = metadata_service.metadata_writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, track_path);
    assert_eq!(writes[0].1, change);
    // Optimistic state holds even though the disk tag write failed.
    assert_eq!(
        runtime.library_tracks()[0].metadata.title.as_deref(),
        Some("New")
    );
    assert_eq!(
        store
            .track(track_id)
            .expect("load updated track")
            .and_then(|track| track.metadata.title),
        Some("New".to_owned())
    );
    let crate::MetadataWriterEvent::Mirror(posted) = result_rx
        .try_recv()
        .expect("metadata writer posts the failure")
    else {
        panic!("expected mirror result");
    };
    assert_eq!(posted.track_id, track_id);
    assert_eq!(posted.kind, crate::MetadataWriteKind::Metadata);
    assert_eq!(posted.outcome, crate::MetadataWriteOutcome::Failed);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn metadata_write_retry_notice_is_aggregated_until_every_failed_track_succeeds() {
    let mut runtime = ApplicationRuntime::new();
    let observer_calls = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let observer_calls_for_callback = observer_calls.clone();
    runtime.set_notification_observer(Box::new(move || {
        observer_calls_for_callback.fetch_add(1, Ordering::SeqCst);
    }));
    let first_failed = crate::MetadataWriteResult {
        track_id: track_id(1),
        kind: crate::MetadataWriteKind::Metadata,
        outcome: crate::MetadataWriteOutcome::Failed,
    };
    let second_failed = crate::MetadataWriteResult {
        track_id: track_id(2),
        ..first_failed
    };

    runtime.apply_metadata_write_result(first_failed);
    runtime.apply_metadata_write_result(first_failed);
    runtime.apply_metadata_write_result(second_failed);
    assert_eq!(runtime.notifications().persistent_stack().len(), 1);
    assert_eq!(
        observer_calls.load(Ordering::SeqCst),
        1,
        "retries and additional failed tracks must not re-announce the warning"
    );
    assert_eq!(
        runtime.notifications().persistent_stack()[0].body,
        "Some changes could not be mirrored to audio files. Sustain will retry."
    );

    runtime.apply_metadata_write_result(crate::MetadataWriteResult {
        outcome: crate::MetadataWriteOutcome::Succeeded,
        ..first_failed
    });
    assert_eq!(
        runtime.notifications().persistent_stack().len(),
        1,
        "the aggregate notice remains while another track is pending"
    );

    runtime.apply_metadata_write_result(crate::MetadataWriteResult {
        outcome: crate::MetadataWriteOutcome::Succeeded,
        ..second_failed
    });
    assert!(runtime.notifications().persistent_stack().is_empty());
    assert_eq!(observer_calls.load(Ordering::SeqCst), 2);
}

#[test]
fn deferred_missing_metadata_write_clears_warning_and_refreshes_availability() {
    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(
        store.save_track(test_track(track_id, "missing.flac")),
        Ok(())
    );
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");
    let failed = crate::MetadataWriteResult {
        track_id,
        kind: crate::MetadataWriteKind::Metadata,
        outcome: crate::MetadataWriteOutcome::Failed,
    };
    runtime.apply_metadata_write_result(failed);
    assert_eq!(runtime.notifications().persistent_stack().len(), 1);

    let missing = track_location("missing.flac")
        .with_availability(sustain_domain::TrackAvailability::Missing);
    store
        .update_track_location(track_id, &missing)
        .expect("persist missing availability");
    runtime.apply_metadata_writer_event(crate::MetadataWriterEvent::TrackAvailabilityChanged(
        track_id,
    ));
    assert!(
        runtime.notifications().persistent_stack().is_empty(),
        "proven missing availability clears the stale write-failure warning independently"
    );
    runtime.apply_metadata_write_result(crate::MetadataWriteResult {
        outcome: crate::MetadataWriteOutcome::DeferredMissing,
        ..failed
    });

    assert!(
        runtime
            .library_track(track_id)
            .expect("track")
            .location
            .is_missing()
    );
    assert!(runtime.notifications().persistent_stack().is_empty());
}

#[test]
fn runtime_removes_tracks_from_library_and_stops_playback() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("track.flac"), b"not real audio").expect("write fake track");

    let removed_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(
        store.save_track(test_track(removed_id, "track.flac")),
        Ok(())
    );

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));
    runtime.apply_metadata_write_result(crate::MetadataWriteResult {
        track_id: removed_id,
        kind: crate::MetadataWriteKind::Metadata,
        outcome: crate::MetadataWriteOutcome::Failed,
    });
    assert_eq!(runtime.notifications().persistent_stack().len(), 1);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: removed_id,
            queue: library_queue(&runtime),
        })),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::RemoveTracksFromLibrary {
            track_ids: vec![removed_id],
        }),
        Ok(CommandOutcome::Done)
    );

    assert!(runtime.library_tracks().is_empty());
    assert_eq!(store.track(removed_id), Ok(None));
    assert_eq!(runtime.playback_state(), PlaybackState::Stopped);
    assert!(
        runtime.notifications().persistent_stack().is_empty(),
        "removing a track also removes it from the aggregate mirror warning"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_removes_a_batch_of_tracks_from_library_and_queue() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    for name in ["a.flac", "b.flac", "c.flac"] {
        std::fs::write(root.join(name), b"not real audio").expect("write fake track");
    }
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let kept = test_track(track_id(1), "a.flac");
    store
        .save_tracks(&[
            kept.clone(),
            test_track(track_id(2), "b.flac"),
            test_track(track_id(3), "c.flac"),
        ])
        .expect("save tracks");
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));
    assert_eq!(
        runtime.handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        })),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playback_queue_next_track_id(), Some(playable(2)));

    assert_eq!(
        runtime.handle_command(ApplicationCommand::RemoveTracksFromLibrary {
            track_ids: vec![track_id(3), track_id(2)],
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(runtime.library_tracks(), std::slice::from_ref(&kept));
    assert_eq!(store.tracks(), Ok(vec![kept]));
    assert_eq!(runtime.playback_queue_current_track_id(), Some(playable(1)));
    assert_eq!(runtime.playback_queue_next_track_id(), None);

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn move_to_trash_removes_track_and_underlying_file_after_backend_success() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let track_path = root.join("track.flac");
    std::fs::write(&track_path, b"not real audio").expect("write fake track");

    let trashed_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(
        store.save_track(test_track(trashed_id, "track.flac")),
        Ok(())
    );

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));

    assert_eq!(
        runtime.move_track_to_trash_with(
            trashed_id,
            |_| Ok(Some(dummy_file_identity())),
            |path, _| std::fs::remove_file(path).map_err(|_| ()),
        ),
        Ok(())
    );

    assert!(runtime.library_tracks().is_empty());
    assert_eq!(store.track(trashed_id), Ok(None));
    assert!(!track_path.exists(), "audio file should be moved to trash");

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn managed_metadata_retarget_event_reloads_sqlite_and_surfaces_failure() {
    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut track = test_track(track_id, "loose.flac");
    track.metadata.title = Some("Old".to_owned());
    assert_eq!(store.save_track(track), Ok(()));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");
    store
        .apply_track_metadata_change_and_location_and_enqueue_mirror(
            track_id,
            &MetadataChange {
                title: FieldChange::Set("New".to_owned()),
                ..MetadataChange::default()
            },
            &track_location("Artist/Album/New.flac"),
        )
        .expect("commit retarget");
    runtime.apply_metadata_write_result(crate::MetadataWriteResult {
        track_id,
        kind: crate::MetadataWriteKind::Metadata,
        outcome: crate::MetadataWriteOutcome::Failed,
    });

    runtime.apply_metadata_writer_event(crate::MetadataWriterEvent::ManagedRetarget(
        crate::ManagedMetadataRetargetResult {
            track_id,
            outcome: Ok(()),
            empty_directory_cleanup_failed: false,
            releases_to_analysis: false,
        },
    ));

    assert_eq!(
        runtime.library_tracks()[0].location.relative_path.as_path(),
        Path::new("Artist/Album/New.flac")
    );
    assert_eq!(
        runtime.library_tracks()[0].metadata.title.as_deref(),
        Some("New")
    );
    assert_eq!(
        runtime.notifications().persistent_stack().len(),
        1,
        "durable retarget does not prove the queued mirror converged"
    );
    runtime.apply_metadata_writer_event(crate::MetadataWriterEvent::Mirror(
        crate::MetadataWriteResult {
            track_id,
            kind: crate::MetadataWriteKind::Metadata,
            outcome: crate::MetadataWriteOutcome::Succeeded,
        },
    ));
    assert!(runtime.notifications().persistent_stack().is_empty());

    runtime.apply_metadata_writer_event(crate::MetadataWriterEvent::ManagedRetarget(
        crate::ManagedMetadataRetargetResult {
            track_id,
            outcome: Err(ApplicationRuntimeError::LibraryConsolidationFailed),
            empty_directory_cleanup_failed: false,
            releases_to_analysis: false,
        },
    ));
    assert_eq!(runtime.notifications().persistent_stack().len(), 1);
    assert!(
        runtime.notifications().persistent_stack()[0]
            .body
            .contains("could not finish safely")
    );
    runtime.apply_metadata_writer_event(crate::MetadataWriterEvent::Mirror(
        crate::MetadataWriteResult {
            track_id,
            kind: crate::MetadataWriteKind::Metadata,
            outcome: crate::MetadataWriteOutcome::Succeeded,
        },
    ));
    assert_eq!(
        runtime.notifications().persistent_stack().len(),
        1,
        "an ordinary mirror success does not resolve a managed-retarget failure"
    );
    runtime.apply_metadata_writer_event(crate::MetadataWriterEvent::ManagedRetarget(
        crate::ManagedMetadataRetargetResult {
            track_id,
            outcome: Ok(()),
            empty_directory_cleanup_failed: false,
            releases_to_analysis: false,
        },
    ));
    assert!(runtime.notifications().persistent_stack().is_empty());
}

/// A runtime over a fresh in-memory store holding `tracks`.
fn runtime_holding(tracks: Vec<Track>) -> (ApplicationRuntime, Arc<SqliteLibraryStore>) {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for track in tracks {
        assert_eq!(store.save_track(track), Ok(()));
    }
    let runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");
    (runtime, store)
}

#[test]
fn track_changes_wake_their_observer_once_per_take() {
    let (mut runtime, _store) = runtime_holding(vec![
        test_track(track_id(1), "a.flac"),
        test_track(track_id(2), "b.flac"),
    ]);
    let wakes = count_track_change_wakes(&mut runtime);
    let rate = |runtime: &mut ApplicationRuntime, id: i64, stars: u8| {
        runtime
            .handle_command(ApplicationCommand::SetRating {
                track_id: track_id(id),
                rating: Rating::new(stars).expect("rating"),
            })
            .expect("rate");
    };

    rate(&mut runtime, 1, 3);
    rate(&mut runtime, 2, 4);
    rate(&mut runtime, 1, 5);
    assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([
            (track_id(1), fields_changed(TrackFields::RATING)),
            (track_id(2), fields_changed(TrackFields::RATING)),
        ])
    );

    // A change committed after the take, as while the views apply the
    // batch, wakes the observer again rather than waiting unseen.
    rate(&mut runtime, 2, 1);
    assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[test]
fn an_observer_installed_after_changes_is_woken_at_once() {
    let (mut runtime, _store) = runtime_holding(vec![test_track(track_id(1), "a.flac")]);
    runtime
        .handle_command(ApplicationCommand::SetRating {
            track_id: track_id(1),
            rating: Rating::new(2).expect("rating"),
        })
        .expect("rate");

    let wakes = count_track_change_wakes(&mut runtime);

    assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
fn a_write_that_changes_nothing_publishes_nothing() {
    let (mut runtime, _store) = runtime_holding(vec![test_track(track_id(1), "a.flac")]);
    let wakes = count_track_change_wakes(&mut runtime);

    runtime.apply_track_updated(background_update(track_id(1)));

    assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(runtime.take_library_changes().tracks.is_empty());
}

#[test]
fn an_analysis_announcement_publishes_an_analysis_change_even_with_an_unchanged_row() {
    // Analysis can persist a waveform and acoustics while leaving a
    // user-set BPM and key alone: the row reads back unchanged.
    let (mut runtime, _store) = runtime_holding(vec![test_track(track_id(1), "a.flac")]);

    runtime.apply_track_updated(TrackUpdated {
        track_id: track_id(1),
        analysis: true,
    });

    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([(track_id(1), TrackChange::analysis())])
    );
}

#[test]
fn an_adopted_snapshot_publishes_the_changes_nobody_announced() {
    let (mut runtime, store) = runtime_holding(vec![
        test_track(track_id(1), "a.flac"),
        test_track(track_id(2), "b.flac"),
        test_track(track_id(3), "c.flac"),
    ]);
    // A background write lands in SQLite before a wholesale reload reads
    // the library, and is only announced after it: reading the track back
    // then finds nothing new.
    retitle(store.as_ref(), track_id(2), "Enriched");
    let mut snapshot = store.tracks().expect("snapshot");
    snapshot.retain(|track| track.id != track_id(3));

    runtime.adopt_library_tracks(snapshot);
    runtime.apply_track_updated(background_update(track_id(2)));

    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([
            (track_id(2), fields_changed(TrackFields::TITLE)),
            (track_id(3), TrackChange::EVERYTHING),
        ]),
        "the reload publishes the enrichment and the track that left"
    );
}

#[test]
fn a_track_read_back_before_the_task_that_added_it_reports_keeps_the_newer_version() {
    let (mut runtime, store) = runtime_holding(vec![test_track(track_id(1), "a.flac")]);
    // An import commits track 2; a background worker enriches it and
    // announces it before the import reports.
    assert_eq!(store.save_track(test_track(track_id(2), "b.flac")), Ok(()));
    retitle(store.as_ref(), track_id(2), "Enriched");
    runtime.apply_track_updated(background_update(track_id(2)));
    runtime.take_library_changes();

    runtime.insert_library_tracks(vec![
        test_track(track_id(3), "c.flac"),
        test_track(track_id(2), "b.flac"),
    ]);

    assert_eq!(
        runtime
            .library_tracks()
            .iter()
            .map(|track| track.id)
            .collect::<Vec<_>>(),
        vec![track_id(1), track_id(2), track_id(3)]
    );
    assert_eq!(
        library_title(&runtime, track_id(2)).as_deref(),
        Some("Enriched")
    );
    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([(track_id(3), TrackChange::EVERYTHING)]),
        "the import's older copy of track 2 is not news"
    );
}

#[test]
fn removed_tracks_leave_the_playlists_that_listed_them_as_in_the_store() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for id in [1, 2, 3] {
        assert_eq!(
            store.save_track(test_track(track_id(id), &format!("track-{id}.flac"))),
            Ok(())
        );
    }
    assert_eq!(
        store.save_playlist(Playlist {
            id: playlist_id(1),
            name: "Favorites".to_owned(),
            parent_folder_id: None,
            position: 0,
            entries: [1, 2, 3]
                .into_iter()
                .enumerate()
                .map(|(position, id)| crate::PlaylistEntry {
                    playlist_id: playlist_id(1),
                    track_id: track_id(id),
                    position: position as u32,
                })
                .collect(),
        }),
        Ok(())
    );
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::RemoveTracksFromLibrary {
            track_ids: vec![track_id(2)],
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.playlists(),
        store.playlists().expect("stored playlists").as_slice()
    );
    assert_eq!(
        runtime.playlists()[0]
            .entries
            .iter()
            .map(|entry| (entry.track_id, entry.position))
            .collect::<Vec<_>>(),
        vec![(track_id(1), 0), (track_id(3), 2)],
        "the entries that stay keep their positions"
    );
    let changes = runtime.take_library_changes();
    assert_eq!(
        changes.tracks,
        TrackChanges::from([(track_id(2), TrackChange::EVERYTHING)])
    );
    assert_eq!(changes.playlist_entries, BTreeSet::from([playlist_id(1)]));
}

#[test]
fn a_playlist_entry_change_is_published() {
    let (mut runtime, _store) = runtime_holding(vec![test_track(track_id(1), "a.flac")]);
    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylist {
            name: "Favorites".to_owned(),
            parent_folder_id: None,
        }),
        Ok(CommandOutcome::Created(PlaylistItem::Playlist(
            playlist_id(1)
        )))
    );
    let playlist_id = runtime.playlists()[0].id;
    assert!(
        runtime.take_library_changes().is_empty(),
        "a new empty playlist has no entries to show"
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddTracksToPlaylist {
            playlist_id,
            track_ids: vec![track_id(1)],
        }),
        Ok(CommandOutcome::Done)
    );

    assert_eq!(
        runtime.take_library_changes().playlist_entries,
        BTreeSet::from([playlist_id])
    );
}

#[test]
fn a_managed_edit_publishes_when_its_retarget_commits_not_when_it_is_accepted() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create library root");
    std::fs::write(root.join("a.flac"), b"audio").expect("write track");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id(1), "a.flac")), Ok(()));
    let mut settings = UserSettings::with_library_path(Some(root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");
    let (sink, events) = async_channel::unbounded();
    runtime.set_metadata_writer_event_sink(sink);
    runtime.start_metadata_writer().expect("start writer");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateMetadata {
            track_id: track_id(1),
            change: Box::new(MetadataChange {
                title: FieldChange::Set("Renamed".to_owned()),
                ..MetadataChange::default()
            }),
        }),
        Ok(CommandOutcome::Done)
    );
    assert!(
        runtime.take_library_changes().tracks.is_empty(),
        "accepting the edit commits nothing yet"
    );

    let retarget = loop {
        let event = events
            .recv_blocking()
            .expect("the writer reports the retarget");
        if matches!(event, crate::MetadataWriterEvent::ManagedRetarget(_)) {
            break event;
        }
        runtime.apply_metadata_writer_event(event);
    };
    runtime.apply_metadata_writer_event(retarget);
    runtime.shutdown_metadata_writer();

    let change = runtime
        .take_library_changes()
        .tracks
        .remove(&track_id(1))
        .expect("the committed retarget is published");
    assert!(
        change
            .fields
            .contains(TrackFields::TITLE | TrackFields::LOCATION)
    );
    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn a_retarget_that_fails_after_committing_still_publishes_the_committed_row() {
    let (mut runtime, store) = runtime_holding(vec![test_track(track_id(1), "loose.flac")]);
    store
        .apply_track_metadata_change_and_location_and_enqueue_mirror(
            track_id(1),
            &MetadataChange {
                title: FieldChange::Set("New".to_owned()),
                ..MetadataChange::default()
            },
            &track_location("Artist/Album/New.flac"),
        )
        .expect("commit retarget");

    runtime.apply_metadata_writer_event(crate::MetadataWriterEvent::ManagedRetarget(
        crate::ManagedMetadataRetargetResult {
            track_id: track_id(1),
            outcome: Err(ApplicationRuntimeError::LibraryConsolidationFailed),
            empty_directory_cleanup_failed: false,
            releases_to_analysis: false,
        },
    ));

    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([(
            track_id(1),
            fields_changed(TrackFields::TITLE | TrackFields::LOCATION)
        )])
    );
}

/// #341 A4-3: a replacement resolves its track against the root current
/// when the download lands, so the root must not change before then.
#[test]
fn a_pending_youtube_replacement_blocks_a_library_root_change() {
    let root = unique_test_directory();
    let mut runtime = three_track_playback_runtime(&root);
    runtime.register_pending_audio_replacement(track_id(1));

    let mut settings = runtime.settings().clone();
    settings.library.path = Some(root.join("other-root"));
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(settings)),
        Err(ApplicationRuntimeError::BackgroundTaskRunning)
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn pending_managed_metadata_retarget_blocks_structural_library_operations_only() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let track_path = root.join("track.flac");
    std::fs::write(&track_path, b"not real audio").expect("write fake track");
    let track_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id, "track.flac")), Ok(()));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");
    runtime.register_pending_managed_metadata_retarget(track_id);

    assert!(matches!(
        runtime.prepare_library_scan(root.clone()),
        Err(ApplicationRuntimeError::BackgroundTaskRunning)
    ));
    assert!(matches!(
        runtime.prepare_library_import(vec![track_path.clone()]),
        Err(ApplicationRuntimeError::BackgroundTaskRunning)
    ));
    assert!(matches!(
        runtime.prepare_library_consolidation(),
        Err(ApplicationRuntimeError::BackgroundTaskRunning)
    ));
    assert_eq!(
        runtime.handle_command(ApplicationCommand::RemoveTracksFromLibrary {
            track_ids: vec![track_id],
        }),
        Err(ApplicationRuntimeError::BackgroundTaskRunning)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::MoveTrackToTrash { track_id }),
        Err(ApplicationRuntimeError::BackgroundTaskRunning)
    );
    let mut settings = runtime.settings().clone();
    settings.library.path = Some(root.join("other-root"));
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(settings)),
        Err(ApplicationRuntimeError::BackgroundTaskRunning)
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetRating {
            track_id,
            rating: Rating::new(4).expect("rating"),
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateMetadata {
            track_id,
            change: Box::new(MetadataChange {
                genre: FieldChange::Set("Rock".to_owned()),
                ..MetadataChange::default()
            }),
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(
        store
            .track(track_id)
            .expect("load track")
            .map(|track| (track.rating, track.metadata.genre)),
        Some((Rating::new(4).expect("rating"), Some("Rock".to_owned())))
    );
    assert!(track_path.exists());

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_move_to_trash_succeeds_when_file_is_already_missing() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");

    let trashed_id = track_id(1);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut missing = test_track(trashed_id, "absent.flac");
    missing.location = missing_track_location("absent.flac");
    assert_eq!(store.save_track(missing), Ok(()));

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));

    assert_eq!(
        runtime.handle_command(ApplicationCommand::MoveTrackToTrash {
            track_id: trashed_id,
        }),
        Ok(CommandOutcome::Done)
    );
    assert!(runtime.library_tracks().is_empty());
    assert_eq!(store.track(trashed_id), Ok(None));

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn runtime_creates_renames_and_deletes_playlists() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylist {
            name: "  Favorites  ".to_owned(),
            parent_folder_id: None,
        }),
        Ok(CommandOutcome::Created(PlaylistItem::Playlist(
            playlist_id(1)
        )))
    );
    let playlist_id = playlist_id(1);
    assert_eq!(runtime.playlists()[0].name, "Favorites");
    assert_eq!(
        store
            .playlist(playlist_id)
            .expect("playlist loads")
            .map(|playlist| playlist.name),
        Some("Favorites".to_owned())
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::RenamePlaylist {
            playlist_id,
            name: "Road".to_owned(),
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playlists()[0].name, "Road");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::DeletePlaylist { playlist_id }),
        Ok(CommandOutcome::Done)
    );
    assert!(runtime.playlists().is_empty());
    assert_eq!(store.playlist(playlist_id), Ok(None));
}

#[test]
fn duplicating_a_playlist_copies_its_order_and_gives_entries_the_new_id() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("store"));
    for id in [1, 2] {
        store
            .save_track(test_track(track_id(id), &format!("{id}.flac")))
            .expect("song");
    }
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("runtime");
    runtime
        .handle_command(ApplicationCommand::CreatePlaylist {
            name: "Set".into(),
            parent_folder_id: None,
        })
        .expect("create");
    let source = runtime.playlists()[0].id;
    let ids = vec![track_id(2), track_id(1)];
    runtime
        .handle_command(ApplicationCommand::AddTracksToPlaylist {
            playlist_id: source,
            track_ids: ids.clone(),
        })
        .expect("add");
    let PlaylistItem::Playlist(copy_id) = runtime
        .duplicate_playlist(PlaylistItem::Playlist(source))
        .expect("duplicate")
    else {
        panic!("expected a regular playlist")
    };
    assert_ne!(copy_id, source);
    let copy = runtime
        .playlists()
        .iter()
        .find(|p| p.id == copy_id)
        .expect("copy");
    assert_eq!(copy.name, "Set 2");
    assert_playlist_track_ids(runtime.playlists(), copy.id, &ids);
    assert!(copy.entries.iter().all(|e| e.playlist_id == copy.id));
    assert_eq!(store.playlist(copy.id).expect("read").as_ref(), Some(copy));
}

#[test]
fn runtime_updates_playlist_entries_in_store_and_cache() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for id in [1, 2, 3] {
        assert_eq!(
            store.save_track(test_track(track_id(id), &format!("track-{id}.flac"))),
            Ok(())
        );
    }
    let playlist_id = playlist_id(1);
    assert_eq!(
        store.save_playlist(Playlist {
            id: playlist_id,
            name: "Favorites".to_owned(),
            parent_folder_id: None,
            position: 0,
            entries: Vec::new(),
        }),
        Ok(())
    );
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddTracksToPlaylist {
            playlist_id,
            track_ids: vec![track_id(2), track_id(1), track_id(2)],
        }),
        Ok(CommandOutcome::Done)
    );
    assert_playlist_track_ids(
        runtime.playlists(),
        playlist_id,
        &[track_id(2), track_id(1)],
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::MovePlaylistEntries {
            playlist_id,
            track_ids: vec![track_id(1)],
            new_position: 0,
        }),
        Ok(CommandOutcome::Done)
    );
    assert_playlist_track_ids(
        runtime.playlists(),
        playlist_id,
        &[track_id(1), track_id(2)],
    );

    assert_eq!(
        runtime.handle_command(ApplicationCommand::RemoveTracksFromPlaylist {
            playlist_id,
            track_ids: vec![track_id(2)],
        }),
        Ok(CommandOutcome::Done)
    );
    assert_playlist_track_ids(runtime.playlists(), playlist_id, &[track_id(1)]);
    assert_playlist_track_ids(
        &[store
            .playlist(playlist_id)
            .expect("playlist loads")
            .expect("playlist exists")],
        playlist_id,
        &[track_id(1)],
    );
}

#[test]
fn runtime_move_playlist_entries_relocates_a_contiguous_block_atomically() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for id in 1..=5 {
        assert_eq!(
            store.save_track(test_track(track_id(id), &format!("track-{id}.flac"))),
            Ok(())
        );
    }
    let playlist_id = playlist_id(1);
    assert_eq!(
        store.save_playlist(Playlist {
            id: playlist_id,
            name: "Set".to_owned(),
            parent_folder_id: None,
            position: 0,
            entries: Vec::new(),
        }),
        Ok(())
    );
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::AddTracksToPlaylist {
            playlist_id,
            track_ids: (1..=5).map(track_id).collect(),
        }),
        Ok(CommandOutcome::Done)
    );
    assert_playlist_track_ids(
        runtime.playlists(),
        playlist_id,
        &[
            track_id(1),
            track_id(2),
            track_id(3),
            track_id(4),
            track_id(5),
        ],
    );

    // Move tracks 3 and 4 to the head: post-removal list is
    // [1, 2, 5] (len 3), insertion at index 0 lands the block ahead
    // of every other entry.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::MovePlaylistEntries {
            playlist_id,
            track_ids: vec![track_id(3), track_id(4)],
            new_position: 0,
        }),
        Ok(CommandOutcome::Done)
    );
    assert_playlist_track_ids(
        runtime.playlists(),
        playlist_id,
        &[
            track_id(3),
            track_id(4),
            track_id(1),
            track_id(2),
            track_id(5),
        ],
    );

    // Move tracks 4 and 1 to the tail: caller passes them in arbitrary
    // order, but the post-removal block must reflect the playlist's
    // own current order (1 comes before 4 in [3, 4, 1, 2, 5]),
    // landing as [..., 4, 1] would be wrong; the correct outcome is
    // [3, 2, 5, 4, 1] because at extraction time 4 still precedes 1
    // in the playlist's entries. Saturating new_position to u32::MAX
    // pins the block at the tail.
    assert_eq!(
        runtime.handle_command(ApplicationCommand::MovePlaylistEntries {
            playlist_id,
            track_ids: vec![track_id(1), track_id(4)],
            new_position: u32::MAX,
        }),
        Ok(CommandOutcome::Done)
    );
    assert_playlist_track_ids(
        runtime.playlists(),
        playlist_id,
        &[
            track_id(3),
            track_id(2),
            track_id(5),
            track_id(4),
            track_id(1),
        ],
    );

    // Same outcome must be visible in the underlying store, not just
    // the runtime cache.
    assert_playlist_track_ids(
        &[store
            .playlist(playlist_id)
            .expect("playlist loads")
            .expect("playlist exists")],
        playlist_id,
        &[
            track_id(3),
            track_id(2),
            track_id(5),
            track_id(4),
            track_id(1),
        ],
    );
}

#[test]
fn runtime_move_playlist_entries_rejects_empty_track_list() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let playlist_id = playlist_id(1);
    assert_eq!(
        store.save_playlist(Playlist {
            id: playlist_id,
            name: "Set".to_owned(),
            parent_folder_id: None,
            position: 0,
            entries: Vec::new(),
        }),
        Ok(())
    );
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::MovePlaylistEntries {
            playlist_id,
            track_ids: Vec::new(),
            new_position: 0,
        }),
        Err(ApplicationRuntimeError::PlaylistEntryNotFound),
    );
}

#[test]
fn runtime_rejects_blank_playlist_names() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylist {
            name: "   ".to_owned(),
            parent_folder_id: None,
        }),
        Err(ApplicationRuntimeError::InvalidPlaylistName)
    );
}

#[test]
fn runtime_creates_renames_and_deletes_playlist_folders() {
    let store = Arc::new(library_without_starter_set());
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: "  Mixes  ".to_owned(),
            parent_folder_id: None,
        }),
        Ok(CommandOutcome::Created(PlaylistItem::Folder(folder_id(1))))
    );
    let folder_id = folder_id(1);
    assert_eq!(runtime.playlist_folders().len(), 1);
    assert_eq!(runtime.playlist_folders()[0].name, "Mixes");
    assert_eq!(runtime.playlist_folders()[0].position, 0);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::RenamePlaylistFolder {
            folder_id,
            name: "Long Drives".to_owned(),
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playlist_folders()[0].name, "Long Drives");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::DeletePlaylistFolder { folder_id }),
        Ok(CommandOutcome::Done)
    );
    assert!(runtime.playlist_folders().is_empty());
    assert_eq!(store.playlist_folder(folder_id), Ok(None));
}

#[test]
fn a_list_keeps_the_picture_chosen_for_it_until_it_returns_to_album_artwork() {
    let store = Arc::new(library_without_starter_set());
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");
    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: "Mixes".to_owned(),
            parent_folder_id: None,
        }),
        Ok(CommandOutcome::Created(PlaylistItem::Folder(folder_id(1))))
    );
    let item = PlaylistItem::Folder(folder_id(1));
    let picture = crate::test_artwork::valid_artwork();

    assert_eq!(runtime.playlist_item_picture(item), Ok(None));
    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetPlaylistItemPicture {
            item,
            picture: Some(picture.clone()),
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playlist_item_picture(item), Ok(Some(picture)));
    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetPlaylistItemPicture {
            item,
            picture: Some(b"not an image".to_vec()),
        }),
        Err(ApplicationRuntimeError::ArtworkRejected)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetPlaylistItemPicture {
            item: PlaylistItem::Folder(folder_id(2)),
            picture: None,
        }),
        Err(ApplicationRuntimeError::PlaylistFolderNotFound)
    );
    assert_eq!(
        runtime.handle_command(ApplicationCommand::SetPlaylistItemPicture {
            item,
            picture: None,
        }),
        Ok(CommandOutcome::Done)
    );
    assert_eq!(runtime.playlist_item_picture(item), Ok(None));
}

#[test]
fn runtime_rejects_blank_playlist_folder_names() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: "  ".to_owned(),
            parent_folder_id: None,
        }),
        Err(ApplicationRuntimeError::InvalidPlaylistFolderName)
    );
}

#[test]
fn runtime_rejects_creating_folder_under_missing_parent() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: "Inside".to_owned(),
            parent_folder_id: Some(folder_id(999)),
        }),
        Err(ApplicationRuntimeError::PlaylistFolderNotFound)
    );
}

#[test]
fn deleting_a_folder_cascades_and_reloads_runtime_state() {
    let store = Arc::new(library_without_starter_set());
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    runtime
        .handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: "Mixes".to_owned(),
            parent_folder_id: None,
        })
        .expect("create folder");
    let folder_id_value = folder_id(1);

    runtime
        .handle_command(ApplicationCommand::CreatePlaylist {
            name: "Inside".to_owned(),
            parent_folder_id: Some(folder_id_value),
        })
        .expect("create playlist inside folder");
    runtime
        .handle_command(ApplicationCommand::CreateSmartPlaylist {
            name: "Smart Inside".to_owned(),
            parent_folder_id: Some(folder_id_value),
            rules: test_rule_set(),
        })
        .expect("create smart playlist inside folder");

    assert_eq!(runtime.playlists().len(), 1);
    assert_eq!(runtime.smart_playlists().len(), 1);

    runtime
        .handle_command(ApplicationCommand::DeletePlaylistFolder {
            folder_id: folder_id_value,
        })
        .expect("delete folder cascades");

    assert!(runtime.playlist_folders().is_empty());
    assert!(runtime.playlists().is_empty());
    assert!(runtime.smart_playlists().is_empty());
}

#[test]
fn a_folder_lists_its_nested_lists_in_sidebar_order_each_track_once() {
    let store = Arc::new(library_without_starter_set());
    for id in 1..=5 {
        let mut track = test_track(track_id(id), &format!("{id}.flac"));
        if id == 3 {
            track.metadata.artist = Some("Portishead".to_owned());
        }
        store.save_track(track).expect("save track");
    }
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");
    let mut run = |command| runtime.handle_command(command).expect("command succeeds");
    run(ApplicationCommand::CreatePlaylistFolder {
        name: "Mixes".to_owned(),
        parent_folder_id: None,
    });
    run(ApplicationCommand::CreatePlaylist {
        name: "First".to_owned(),
        parent_folder_id: Some(folder_id(1)),
    });
    run(ApplicationCommand::AddTracksToPlaylist {
        playlist_id: playlist_id(1),
        track_ids: vec![track_id(2), track_id(1)],
    });
    run(ApplicationCommand::CreatePlaylistFolder {
        name: "Inner".to_owned(),
        parent_folder_id: Some(folder_id(1)),
    });
    run(ApplicationCommand::CreateSmartPlaylist {
        name: "Portishead".to_owned(),
        parent_folder_id: Some(folder_id(2)),
        rules: test_rule_set(),
    });
    run(ApplicationCommand::CreatePlaylist {
        name: "Second".to_owned(),
        parent_folder_id: Some(folder_id(2)),
    });
    run(ApplicationCommand::AddTracksToPlaylist {
        playlist_id: playlist_id(2),
        track_ids: vec![track_id(1), track_id(4)],
    });

    assert_eq!(
        runtime.playlist_item_track_ids(PlaylistItem::Folder(folder_id(1))),
        Some(vec![track_id(2), track_id(1), track_id(3), track_id(4)])
    );
    assert_eq!(
        runtime.playlist_item_track_ids(PlaylistItem::Folder(folder_id(2))),
        Some(vec![track_id(3), track_id(1), track_id(4)])
    );
    assert_eq!(
        runtime.playlist_item_track_ids(PlaylistItem::Folder(folder_id(9))),
        None
    );
    // Each sidebar count is the length of the list its view shows.
    let counts = runtime.playlist_item_track_counts();
    assert_eq!(counts.len(), 5);
    for (item, count) in counts {
        assert_eq!(
            Some(count),
            runtime.playlist_item_track_ids(item).map(|ids| ids.len()),
            "{item:?}"
        );
    }
    assert_eq!(
        runtime
            .playlist_folder_track_verdicts(folder_id(1), &[track_id(4), track_id(3), track_id(5)])
            .statuses,
        [
            SmartPlaylistTrackStatus::Included,
            SmartPlaylistTrackStatus::Included,
            SmartPlaylistTrackStatus::Excluded,
        ]
    );
}

#[test]
fn duplicating_a_smart_playlist_returns_its_own_id_and_copies_the_rules() {
    let store = Arc::new(library_without_starter_set());
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("runtime");
    runtime
        .handle_command(ApplicationCommand::CreateSmartPlaylist {
            name: "Recent".into(),
            parent_folder_id: None,
            rules: test_rule_set(),
        })
        .expect("create");
    let source = runtime.smart_playlists()[0].id;
    let PlaylistItem::SmartPlaylist(id) = runtime
        .duplicate_playlist(PlaylistItem::SmartPlaylist(source))
        .expect("duplicate")
    else {
        panic!("expected a smart playlist")
    };
    assert_ne!(source, id);
    let copy = runtime
        .smart_playlists()
        .iter()
        .find(|p| p.id == id)
        .expect("copy");
    assert_eq!(copy.name, "Recent 2");
    assert_eq!(copy.rules, test_rule_set());
}

#[test]
fn runtime_creates_updates_and_deletes_smart_playlists() {
    let store = Arc::new(library_without_starter_set());
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    runtime
        .handle_command(ApplicationCommand::CreateSmartPlaylist {
            name: "Recent".to_owned(),
            parent_folder_id: None,
            rules: test_rule_set(),
        })
        .expect("create smart playlist");
    let smart_id_value = smart_id(1);
    assert_eq!(runtime.smart_playlists().len(), 1);
    assert_eq!(runtime.smart_playlists()[0].name, "Recent");

    let new_rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::Any,
        limit: None,
        rules: vec![SmartPlaylistRule::Text {
            field: SmartPlaylistTextField::Genre,
            operator: SmartPlaylistTextOperator::Is,
            value: "Trip-Hop".to_owned(),
        }],
    };
    runtime
        .handle_command(ApplicationCommand::UpdateSmartPlaylist {
            smart_playlist_id: smart_id_value,
            name: "Renamed".to_owned(),
            rules: new_rules.clone(),
        })
        .expect("update smart playlist");
    assert_eq!(runtime.smart_playlists()[0].name, "Renamed");
    assert_eq!(runtime.smart_playlists()[0].rules, new_rules);

    runtime
        .handle_command(ApplicationCommand::DeleteSmartPlaylist {
            smart_playlist_id: smart_id_value,
        })
        .expect("delete smart playlist");
    assert!(runtime.smart_playlists().is_empty());
}

#[test]
fn smart_playlist_track_verdicts_distinguish_included_excluded_and_unknowable() {
    // Three scenarios in one test:
    //   1. Limit-less rule, track matches      -> Included.
    //   2. Limit-less rule, track doesn't      -> Excluded.
    //   3. Limit-bearing rule, any track       -> RequiresFullRebuild
    //      (single-track inspection can't reason about eviction).
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let store = Arc::new(library_without_starter_set());

    let matching = Track {
        id: track_id(1),
        location: track_location("portishead.flac"),
        metadata: TrackMetadata {
            artist: Some("Portishead".to_owned()),
            ..TrackMetadata::default()
        },
        rating: Rating::unrated(),
        checked: true,
        statistics: PlayStatistics::default(),
        file_size_bytes: None,
        has_embedded_artwork: None,
        file_modified_at: None,
    };
    let non_matching = Track {
        id: track_id(2),
        location: track_location("other.flac"),
        metadata: TrackMetadata {
            artist: Some("Some Other Band".to_owned()),
            ..TrackMetadata::default()
        },
        rating: Rating::unrated(),
        checked: true,
        statistics: PlayStatistics::default(),
        file_size_bytes: None,
        has_embedded_artwork: None,
        file_modified_at: None,
    };
    store.save_track(matching.clone()).expect("save matching");
    store.save_track(non_matching.clone()).expect("save other");

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root)),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize");

    runtime
        .handle_command(ApplicationCommand::CreateSmartPlaylist {
            name: "Portishead-only".to_owned(),
            parent_folder_id: None,
            rules: test_rule_set(),
        })
        .expect("create smart playlist");
    let smart_id_value = smart_id(1);

    assert_eq!(
        runtime
            .smart_playlist_track_verdicts(smart_id_value, &[matching.id, non_matching.id])
            .statuses,
        [
            SmartPlaylistTrackStatus::Included,
            SmartPlaylistTrackStatus::Excluded
        ]
    );

    // Re-rule with a limit; even the previously-Included track
    // must now report RequiresFullRebuild.
    let limited_rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: vec![SmartPlaylistRule::Text {
            field: SmartPlaylistTextField::Artist,
            operator: SmartPlaylistTextOperator::Contains,
            value: "Portishead".to_owned(),
        }],
        limit: Some(SmartPlaylistLimit {
            count: std::num::NonZeroU32::new(5).expect("non-zero"),
            selection: SmartPlaylistLimitSelection::MostRecentlyAdded,
        }),
    };
    runtime
        .handle_command(ApplicationCommand::UpdateSmartPlaylist {
            smart_playlist_id: smart_id_value,
            name: "Limited".to_owned(),
            rules: limited_rules,
        })
        .expect("update smart playlist");
    assert_eq!(
        runtime
            .smart_playlist_track_verdicts(smart_id_value, &[matching.id])
            .statuses,
        [SmartPlaylistTrackStatus::RequiresFullRebuild]
    );
}

/// An in-memory library whose user deleted the starter smart playlists a
/// new library opens with: playlist tests start from an empty sidebar.
fn library_without_starter_set() -> SqliteLibraryStore {
    let store = SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store");
    for smart_playlist in store.smart_playlists().expect("starter set") {
        store
            .delete_smart_playlist(smart_playlist.id)
            .expect("delete a starter playlist");
    }
    store
}

#[test]
fn a_new_library_opens_with_the_starter_set() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    let names: Vec<&str> = runtime
        .smart_playlists()
        .iter()
        .map(|smart| smart.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec![
            "Recently Added",
            "Recently Played",
            "Top 25 Most Played",
            "4+ Stars",
            "Unplayed",
            "Missing Tags",
            "Missing Files",
        ]
    );
}

#[test]
fn smart_playlist_evaluation_uses_injected_clock() {
    use std::num::NonZeroU32;
    use std::time::{Duration, SystemTime};

    let last_played = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));

    let mut track = test_track(track_id(1), "track.flac");
    track.statistics.last_played_at = Some(last_played);
    store.save_track(track).expect("save track");

    let recently_played = SmartPlaylist {
        id: smart_id(1),
        name: "Recently Played".to_owned(),
        parent_folder_id: None,
        position: 0,
        rules: SmartPlaylistRuleSet {
            match_kind: SmartPlaylistMatchKind::All,
            rules: vec![SmartPlaylistRule::DateInLast {
                field: SmartPlaylistDateField::LastPlayed,
                days: NonZeroU32::new(7).expect("positive days"),
            }],
            limit: None,
        },
    };
    store
        .save_smart_playlist(recently_played)
        .expect("save smart playlist");

    let fake_clock = Arc::new(FakeClock::new(last_played));
    let runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize")
        .with_clock(fake_clock.clone());

    fake_clock.set(last_played + Duration::from_secs(86_400));
    assert_eq!(
        runtime.smart_playlist_matching_tracks(smart_id(1)).len(),
        1,
        "track played within the window must match"
    );

    fake_clock.set(last_played + Duration::from_secs(86_400 * 10));
    assert_eq!(
        runtime.smart_playlist_matching_tracks(smart_id(1)).len(),
        0,
        "track played outside the window must not match"
    );
}

#[test]
fn a_smart_playlist_selection_knows_when_time_changes_it() {
    use std::num::NonZeroU32;
    use std::time::{Duration, SystemTime};

    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10_000_000);
    let store = Arc::new(library_without_starter_set());
    // Played one and three days ago, and never.
    for (id, days_ago) in [(1, Some(1)), (2, Some(3)), (3, None)] {
        let mut track = test_track(track_id(id), &format!("track-{id}.flac"));
        track.statistics.last_played_at =
            days_ago.map(|days: u64| now - Duration::from_secs(days * 86_400));
        store.save_track(track).expect("save track");
    }
    store
        .save_smart_playlist(SmartPlaylist {
            id: smart_id(1),
            name: "Recently Played".to_owned(),
            parent_folder_id: None,
            position: 0,
            rules: SmartPlaylistRuleSet {
                match_kind: SmartPlaylistMatchKind::All,
                rules: vec![SmartPlaylistRule::DateInLast {
                    field: SmartPlaylistDateField::LastPlayed,
                    days: NonZeroU32::new(7).expect("positive days"),
                }],
                limit: None,
            },
        })
        .expect("save smart playlist");
    let runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize")
        .with_clock(Arc::new(FakeClock::new(now)));
    // The track played three days ago leaves the seven-day window first.
    let first_exit = now + Duration::from_secs(4 * 86_400) + Duration::from_nanos(1);

    let selection = runtime.smart_playlist_selection(smart_id(1));
    let mut selected: Vec<_> = selection.tracks.iter().map(|track| track.id).collect();
    selected.sort();
    assert_eq!(selected, [track_id(1), track_id(2)]);
    assert_eq!(selection.changes_at, Some(first_exit));
    assert_eq!(
        runtime
            .smart_playlist_track_verdicts(smart_id(1), &[track_id(1), track_id(3)])
            .changes_at,
        Some(now + Duration::from_secs(6 * 86_400) + Duration::from_nanos(1))
    );
    assert_eq!(
        runtime
            .smart_playlist_track_verdicts(smart_id(1), &[track_id(3)])
            .changes_at,
        None
    );
    let unknown = runtime.smart_playlist_selection(smart_id(2));
    assert!(unknown.tracks.is_empty());
    assert_eq!(unknown.changes_at, None);
}

#[test]
fn playlists_containing_track_covers_regular_and_deterministic_smart_playlists() {
    use std::num::NonZeroU32;
    use sustain_domain::PlaylistEntry;

    let store = Arc::new(library_without_starter_set());
    for (id, genre, plays) in [
        (1, "Electronic", 50),
        (2, "Electronic", 10),
        (3, "Jazz", 90),
    ] {
        let mut track = test_track(track_id(id), &format!("track-{id}.flac"));
        track.metadata.genre = Some(genre.to_owned());
        track.statistics.play_count = plays;
        store.save_track(track).expect("save track");
    }

    let folder_id = PlaylistFolderId::new(1).expect("positive folder id");
    store
        .save_playlist_folder(PlaylistFolder {
            id: folder_id,
            name: "Sets".to_owned(),
            parent_folder_id: None,
            position: 0,
        })
        .expect("save folder");
    // Regular playlist holding track 1 and track 2.
    let regular_id = PlaylistId::new(1).expect("positive playlist id");
    store
        .save_playlist(Playlist {
            id: regular_id,
            name: "Warmup".to_owned(),
            parent_folder_id: Some(folder_id),
            position: 0,
            entries: vec![
                PlaylistEntry {
                    playlist_id: regular_id,
                    track_id: track_id(1),
                    position: 0,
                },
                PlaylistEntry {
                    playlist_id: regular_id,
                    track_id: track_id(2),
                    position: 1,
                },
            ],
        })
        .expect("save regular playlist");
    // Unlimited smart playlist: Genre is Electronic -> tracks 1 and 2.
    let electronic_rule = vec![SmartPlaylistRule::Text {
        field: SmartPlaylistTextField::Genre,
        operator: SmartPlaylistTextOperator::Is,
        value: "Electronic".to_owned(),
    }];
    store
        .save_smart_playlist(SmartPlaylist {
            id: smart_id(1),
            name: "All Electronic".to_owned(),
            parent_folder_id: None,
            position: 1,
            rules: SmartPlaylistRuleSet {
                match_kind: SmartPlaylistMatchKind::All,
                rules: electronic_rule.clone(),
                limit: None,
            },
        })
        .expect("save unlimited smart playlist");
    // Deterministic limited smart playlist: Top 1 Electronic by plays -> track 1 only.
    store
        .save_smart_playlist(SmartPlaylist {
            id: smart_id(2),
            name: "Top Electronic".to_owned(),
            parent_folder_id: Some(folder_id),
            position: 1,
            rules: SmartPlaylistRuleSet {
                match_kind: SmartPlaylistMatchKind::All,
                rules: electronic_rule.clone(),
                limit: Some(SmartPlaylistLimit {
                    count: NonZeroU32::new(1).expect("positive"),
                    selection: SmartPlaylistLimitSelection::MostOftenPlayed,
                }),
            },
        })
        .expect("save limited smart playlist");
    // Random-limited smart playlist: must always be excluded.
    store
        .save_smart_playlist(SmartPlaylist {
            id: smart_id(3),
            name: "Random Electronic".to_owned(),
            parent_folder_id: None,
            position: 2,
            rules: SmartPlaylistRuleSet {
                match_kind: SmartPlaylistMatchKind::All,
                rules: electronic_rule,
                limit: Some(SmartPlaylistLimit {
                    count: NonZeroU32::new(5).expect("positive"),
                    selection: SmartPlaylistLimitSelection::Random,
                }),
            },
        })
        .expect("save random smart playlist");

    let runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    // Track 1 makes the deterministic cutoff, omits Random and folders.
    assert_eq!(
        runtime.playlists_containing_track(track_id(1)),
        vec![
            PlaylistItem::Playlist(regular_id),
            PlaylistItem::SmartPlaylist(smart_id(1)),
            PlaylistItem::SmartPlaylist(smart_id(2)),
        ]
    );
    // Track 2 matches the Electronic rule but misses the Top 1 cutoff.
    assert_eq!(
        runtime.playlists_containing_track(track_id(2)),
        vec![
            PlaylistItem::Playlist(regular_id),
            PlaylistItem::SmartPlaylist(smart_id(1)),
        ]
    );
    // Track 3 is in no playlist.
    assert!(runtime.playlists_containing_track(track_id(3)).is_empty());
    // Non-library track id returns empty.
    assert!(runtime.playlists_containing_track(track_id(999)).is_empty());
}

#[test]
fn playlists_containing_track_handles_ten_thousand_tracks_with_broad_limited_lists() {
    use std::num::NonZeroU32;
    use std::time::{Duration, Instant, SystemTime};
    use sustain_domain::PlaylistEntry;

    let genres = ["Rock", "Electronic", "Jazz", "Classical", "Ambient"];
    let base_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let tracks: Vec<Track> = (1..=10_000_i64)
        .map(|id| {
            let mut track = test_track(track_id(id), &format!("t{id:05}.flac"));
            track.metadata.title = Some(format!("Song {:05}", 10_001 - id));
            track.metadata.artist = Some(format!("Artist {:03}", id % 200));
            track.metadata.genre = Some(genres[(id as usize) % genres.len()].to_owned());
            track.rating = Rating::new((id % 6) as u8).expect("rating 0..=5");
            track.statistics.play_count = (id % 250) as u64;
            track.statistics.last_played_at = Some(base_time + Duration::from_secs(id as u64));
            track.statistics.date_added_at = Some(base_time + Duration::from_secs((id * 2) as u64));
            track
        })
        .collect();
    let store = Arc::new(library_without_starter_set());
    store.save_tracks(&tracks).expect("save 10k tracks");

    // 20 regular playlists (100 entries each).
    for p in 1..=20_i64 {
        let pid = PlaylistId::new(p).expect("positive id");
        let entries = (0..100_i64)
            .map(|offset| PlaylistEntry {
                playlist_id: pid,
                track_id: track_id((p - 1) * 100 + offset + 1),
                position: offset as u32,
            })
            .collect();
        store
            .save_playlist(Playlist {
                id: pid,
                name: format!("Mix {p}"),
                parent_folder_id: None,
                position: p as u32,
                entries,
            })
            .expect("save playlist");
    }

    // 6 broad deterministic limited smart playlists + 2 unlimited + 2 Random.
    let all_checked = vec![SmartPlaylistRule::Bool(
        sustain_domain::SmartPlaylistBoolRule {
            field: sustain_domain::SmartPlaylistBoolField::Checked,
            equals: true,
        },
    )];
    let specs = [
        (1, "All Checked", None),
        (
            2,
            "Top 500 Title",
            Some(SmartPlaylistLimit {
                count: NonZeroU32::new(500).expect("positive"),
                selection: SmartPlaylistLimitSelection::TitleAscending,
            }),
        ),
        (
            3,
            "Top 500 Artist",
            Some(SmartPlaylistLimit {
                count: NonZeroU32::new(500).expect("positive"),
                selection: SmartPlaylistLimitSelection::ArtistAscending,
            }),
        ),
        (
            4,
            "Top 250 Plays",
            Some(SmartPlaylistLimit {
                count: NonZeroU32::new(250).expect("positive"),
                selection: SmartPlaylistLimitSelection::MostOftenPlayed,
            }),
        ),
        (
            5,
            "Top 250 Rating",
            Some(SmartPlaylistLimit {
                count: NonZeroU32::new(250).expect("positive"),
                selection: SmartPlaylistLimitSelection::HighestRating,
            }),
        ),
        (
            6,
            "Top 100 Played",
            Some(SmartPlaylistLimit {
                count: NonZeroU32::new(100).expect("positive"),
                selection: SmartPlaylistLimitSelection::MostRecentlyPlayed,
            }),
        ),
        (
            7,
            "Top 100 Added",
            Some(SmartPlaylistLimit {
                count: NonZeroU32::new(100).expect("positive"),
                selection: SmartPlaylistLimitSelection::MostRecentlyAdded,
            }),
        ),
        (
            8,
            "Random 250",
            Some(SmartPlaylistLimit {
                count: NonZeroU32::new(250).expect("positive"),
                selection: SmartPlaylistLimitSelection::Random,
            }),
        ),
    ];
    for (id, name, limit) in specs {
        store
            .save_smart_playlist(SmartPlaylist {
                id: smart_id(id),
                name: name.to_owned(),
                parent_folder_id: None,
                position: (20 + id) as u32,
                rules: SmartPlaylistRuleSet {
                    match_kind: SmartPlaylistMatchKind::All,
                    rules: all_checked.clone(),
                    limit,
                },
            })
            .expect("save smart playlist");
    }

    let runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    // Track 10_000 has title "Song 00001" (makes TitleAscending, MostRecentlyPlayed,
    // MostRecentlyAdded) -> worst case linear scans; track 1 misses cutoffs -> early exit.
    let start_worst = Instant::now();
    let worst_matches = runtime.playlists_containing_track(track_id(10_000));
    let worst_elapsed = start_worst.elapsed();

    let start_miss = Instant::now();
    let miss_matches = runtime.playlists_containing_track(track_id(1));
    let miss_elapsed = start_miss.elapsed();

    eprintln!(
        "[PERF] 10k-track playlists_containing_track: top-of-cutoffs={worst_elapsed:?} ({} matches), miss-cutoffs={miss_elapsed:?} ({} matches)",
        worst_matches.len(),
        miss_matches.len()
    );
    assert!(worst_matches.contains(&PlaylistItem::SmartPlaylist(smart_id(1))));
    assert!(worst_matches.contains(&PlaylistItem::SmartPlaylist(smart_id(2))));
    assert!(worst_matches.contains(&PlaylistItem::SmartPlaylist(smart_id(6))));
    assert!(worst_matches.contains(&PlaylistItem::SmartPlaylist(smart_id(7))));
    assert!(!worst_matches.contains(&PlaylistItem::SmartPlaylist(smart_id(8))));
    assert!(miss_matches.contains(&PlaylistItem::Playlist(
        PlaylistId::new(1).expect("positive")
    )));
    assert!(!miss_matches.contains(&PlaylistItem::SmartPlaylist(smart_id(2))));
}

#[derive(Debug)]
struct FakeClock {
    now: Mutex<std::time::SystemTime>,
}

impl FakeClock {
    fn new(now: std::time::SystemTime) -> Self {
        Self {
            now: Mutex::new(now),
        }
    }

    fn set(&self, now: std::time::SystemTime) {
        *self.now.lock().expect("fake clock lock") = now;
    }
}

impl Clock for FakeClock {
    fn now(&self) -> std::time::SystemTime {
        *self.now.lock().expect("fake clock lock")
    }

    fn calendar(&self) -> Arc<dyn sustain_domain::Calendar> {
        Arc::new(sustain_domain::FixedOffsetCalendar::UTC)
    }
}

#[derive(Debug, Default)]
struct FakeMonotonicClock {
    now: Mutex<std::time::Duration>,
}

impl FakeMonotonicClock {
    fn advance(&self, elapsed: std::time::Duration) {
        let mut now = self.now.lock().expect("fake monotonic clock lock");
        *now = now.saturating_add(elapsed);
    }
}

impl MonotonicClock for FakeMonotonicClock {
    fn now(&self) -> std::time::Duration {
        *self.now.lock().expect("fake monotonic clock lock")
    }
}

fn advance_playback_tick(
    runtime: &mut ApplicationRuntime,
    clock: &FakeMonotonicClock,
    elapsed: std::time::Duration,
) -> super::ApplicationRuntimeResult<()> {
    clock.advance(elapsed);
    runtime.on_playback_tick()
}

#[test]
fn runtime_rejects_smart_playlist_without_rules() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    let empty_rules = SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: Vec::new(),
        limit: None,
    };
    assert_eq!(
        runtime.handle_command(ApplicationCommand::CreateSmartPlaylist {
            name: "Empty".to_owned(),
            parent_folder_id: None,
            rules: empty_rules,
        }),
        Err(ApplicationRuntimeError::InvalidSmartPlaylistRules)
    );
}

#[test]
fn new_siblings_get_distinct_positions_across_types() {
    let store = Arc::new(library_without_starter_set());
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    runtime
        .handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: "Mixes".to_owned(),
            parent_folder_id: None,
        })
        .expect("folder");
    runtime
        .handle_command(ApplicationCommand::CreatePlaylist {
            name: "Manual".to_owned(),
            parent_folder_id: None,
        })
        .expect("playlist");
    runtime
        .handle_command(ApplicationCommand::CreateSmartPlaylist {
            name: "Smart".to_owned(),
            parent_folder_id: None,
            rules: test_rule_set(),
        })
        .expect("smart");

    assert_eq!(runtime.playlist_folders()[0].position, 0);
    assert_eq!(runtime.playlists()[0].position, 1);
    assert_eq!(runtime.smart_playlists()[0].position, 2);
}

#[test]
fn moving_a_playlist_within_its_folder_reorders_siblings() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    for name in ["A", "B", "C"] {
        runtime
            .handle_command(ApplicationCommand::CreatePlaylist {
                name: name.to_owned(),
                parent_folder_id: None,
            })
            .expect("create");
    }
    let playlist_b_id = runtime
        .playlists()
        .iter()
        .find(|playlist| playlist.name == "B")
        .map(|playlist| playlist.id)
        .expect("playlist B exists");

    runtime
        .handle_command(ApplicationCommand::MovePlaylistItem {
            item: PlaylistItem::Playlist(playlist_b_id),
            target_parent_folder_id: None,
            position: 0,
        })
        .expect("move within folder");

    let mut ordered: Vec<&Playlist> = runtime.playlists().iter().collect();
    ordered.sort_by_key(|playlist| playlist.position);
    let names: Vec<&str> = ordered
        .iter()
        .map(|playlist| playlist.name.as_str())
        .collect();
    assert_eq!(names, vec!["B", "A", "C"]);
}

#[test]
fn moving_a_playlist_down_its_folder_lands_in_the_slot_it_was_dropped_on() {
    let store = Arc::new(library_without_starter_set());
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");
    for name in ["A", "B", "C"] {
        runtime
            .handle_command(ApplicationCommand::CreatePlaylist {
                name: name.to_owned(),
                parent_folder_id: None,
            })
            .expect("create");
    }
    let playlist_a_id = runtime
        .playlists()
        .iter()
        .find(|playlist| playlist.name == "A")
        .map(|playlist| playlist.id)
        .expect("playlist A exists");
    let names = |runtime: &ApplicationRuntime| {
        let mut ordered: Vec<&Playlist> = runtime.playlists().iter().collect();
        ordered.sort_by_key(|playlist| playlist.position);
        ordered
            .iter()
            .map(|playlist| playlist.name.clone())
            .collect::<Vec<_>>()
    };

    // Dropping A just above B (slot 1) leaves the order as it was;
    // dropping it just below B (slot 2) puts it between B and C.
    for (slot, expected) in [(1, ["A", "B", "C"]), (2, ["B", "A", "C"])] {
        runtime
            .handle_command(ApplicationCommand::MovePlaylistItem {
                item: PlaylistItem::Playlist(playlist_a_id),
                target_parent_folder_id: None,
                position: slot,
            })
            .expect("move within folder");
        assert_eq!(names(&runtime), expected, "slot {slot}");
    }
}

#[test]
fn moving_a_playlist_across_folders_resequences_both_sides() {
    let store = Arc::new(library_without_starter_set());
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    runtime
        .handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: "Folder".to_owned(),
            parent_folder_id: None,
        })
        .expect("folder");
    let folder = folder_id(1);
    runtime
        .handle_command(ApplicationCommand::CreatePlaylist {
            name: "Top A".to_owned(),
            parent_folder_id: None,
        })
        .expect("top a");
    runtime
        .handle_command(ApplicationCommand::CreatePlaylist {
            name: "Top B".to_owned(),
            parent_folder_id: None,
        })
        .expect("top b");
    let top_a_id = runtime
        .playlists()
        .iter()
        .find(|playlist| playlist.name == "Top A")
        .map(|playlist| playlist.id)
        .expect("Top A exists");

    runtime
        .handle_command(ApplicationCommand::MovePlaylistItem {
            item: PlaylistItem::Playlist(top_a_id),
            target_parent_folder_id: Some(folder),
            position: 0,
        })
        .expect("move into folder");

    let in_folder: Vec<&Playlist> = runtime
        .playlists()
        .iter()
        .filter(|playlist| playlist.parent_folder_id == Some(folder))
        .collect();
    assert_eq!(in_folder.len(), 1);
    assert_eq!(in_folder[0].name, "Top A");
    assert_eq!(in_folder[0].position, 0);

    let at_top: Vec<&Playlist> = runtime
        .playlists()
        .iter()
        .filter(|playlist| playlist.parent_folder_id.is_none())
        .collect();
    assert_eq!(at_top.len(), 1);
    assert_eq!(at_top[0].name, "Top B");
    assert_eq!(at_top[0].position, 1);
    assert_eq!(runtime.playlist_folders()[0].position, 0);
}

#[test]
fn moving_a_folder_into_its_own_descendant_is_rejected() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    runtime
        .handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: "Outer".to_owned(),
            parent_folder_id: None,
        })
        .expect("outer");
    let outer = folder_id(1);
    runtime
        .handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: "Inner".to_owned(),
            parent_folder_id: Some(outer),
        })
        .expect("inner");
    let inner = folder_id(2);

    assert_eq!(
        runtime.handle_command(ApplicationCommand::MovePlaylistItem {
            item: PlaylistItem::Folder(outer),
            target_parent_folder_id: Some(inner),
            position: 0,
        }),
        Err(ApplicationRuntimeError::PlaylistFolderWouldCycle)
    );
}

fn folder_id(value: i64) -> PlaylistFolderId {
    match PlaylistFolderId::new(value) {
        Some(folder_id) => folder_id,
        None => unreachable!("hard-coded positive folder id should be valid"),
    }
}

fn smart_id(value: i64) -> SmartPlaylistId {
    match SmartPlaylistId::new(value) {
        Some(smart_id) => smart_id,
        None => unreachable!("hard-coded positive smart-playlist id should be valid"),
    }
}

fn test_rule_set() -> SmartPlaylistRuleSet {
    SmartPlaylistRuleSet {
        match_kind: SmartPlaylistMatchKind::All,
        rules: vec![SmartPlaylistRule::Text {
            field: SmartPlaylistTextField::Artist,
            operator: SmartPlaylistTextOperator::Contains,
            value: "Portishead".to_owned(),
        }],
        limit: None,
    }
}

#[derive(Debug)]
struct TestSettingsStore {
    settings: Mutex<UserSettings>,
}

impl TestSettingsStore {
    fn new(settings: UserSettings) -> Self {
        Self {
            settings: Mutex::new(settings),
        }
    }

    fn settings_guard(&self) -> SettingsResult<MutexGuard<'_, UserSettings>> {
        self.settings
            .lock()
            .map_err(|_| SettingsError::StoreUnavailable)
    }
}

impl SettingsStore for TestSettingsStore {
    fn load_settings(&self) -> SettingsResult<UserSettings> {
        Ok(self.settings_guard()?.clone())
    }

    fn save_settings(&self, settings: UserSettings) -> SettingsResult<()> {
        *self.settings_guard()? = settings;
        Ok(())
    }
}

/// Loads cleanly but rejects every save, standing in for a disk-full or
/// read-only `settings.toml` so a live persistence failure can be observed.
#[derive(Debug, Default)]
struct FailingSettingsStore;

impl SettingsStore for FailingSettingsStore {
    fn load_settings(&self) -> SettingsResult<UserSettings> {
        Ok(UserSettings::default())
    }

    fn save_settings(&self, _settings: UserSettings) -> SettingsResult<()> {
        Err(SettingsError::SaveFailed)
    }
}

#[derive(Debug)]
struct TestMetadataService;

impl MetadataService for TestMetadataService {
    fn read_initial_tags(&self, _path: &Path) -> MetadataResult<InitialTags> {
        Ok(InitialTags {
            metadata: TrackMetadata {
                title: Some("Track".to_owned()),
                ..TrackMetadata::default()
            },
            rating: Rating::new(3).expect("valid test rating"),
            has_embedded_artwork: false,
        })
    }

    fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
        Ok(())
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

/// Reads every file's tags as titled by its file stem, except the files
/// named `unreadable_stem`, whose tags cannot be read.
#[derive(Debug)]
struct UnreadableTagsMetadataService {
    unreadable_stem: &'static str,
}

impl MetadataService for UnreadableTagsMetadataService {
    fn read_initial_tags(&self, path: &Path) -> MetadataResult<InitialTags> {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default();
        if stem == self.unreadable_stem {
            return Err(MetadataError::ReadFailed);
        }
        Ok(initial_tags_with_title(stem))
    }

    fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
        Ok(())
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[derive(Debug, Default)]
struct RepairingImportMetadataService {
    repaired_paths: Mutex<Vec<PathBuf>>,
}

impl RepairingImportMetadataService {
    fn repaired_paths(&self) -> Vec<PathBuf> {
        self.repaired_paths
            .lock()
            .expect("repair path lock not poisoned")
            .clone()
    }
}

impl MetadataService for RepairingImportMetadataService {
    fn read_initial_tags(&self, _path: &Path) -> MetadataResult<InitialTags> {
        Ok(initial_tags_with_title("Repaired Track"))
    }

    /// Malformed until repaired, as a real file is.
    fn read_initial_tags_with_diagnostics(&self, path: &Path) -> MetadataResult<InitialTagRead> {
        if self
            .repaired_paths()
            .iter()
            .any(|repaired| repaired == path)
        {
            return Ok(InitialTagRead::clean(initial_tags_with_title(
                "Repaired Track",
            )));
        }
        Ok(InitialTagRead {
            tags: initial_tags_with_title("Fallback Track"),
            repair: Some(MetadataRepair::MalformedTag(
                MalformedTagError::BadTimestamp,
            )),
        })
    }

    fn repair_malformed_tags(&self, path: &Path, repair: MetadataRepair) -> MetadataResult<bool> {
        assert_eq!(
            repair,
            MetadataRepair::MalformedTag(MalformedTagError::BadTimestamp)
        );
        self.repaired_paths
            .lock()
            .expect("repair path lock not poisoned")
            .push(path.to_path_buf());
        Ok(true)
    }

    fn write_tags(&self, _path: &Path, _write: TagWrite) -> MetadataResult<()> {
        Ok(())
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

fn initial_tags_with_title(title: &str) -> InitialTags {
    InitialTags {
        metadata: TrackMetadata {
            title: Some(title.to_owned()),
            ..TrackMetadata::default()
        },
        rating: Rating::new(3).expect("valid test rating"),
        has_embedded_artwork: false,
    }
}

#[derive(Debug)]
struct RecordingMetadataService {
    fail_rating_writes: bool,
    fail_metadata_writes: bool,
    rating_writes: Mutex<Vec<(PathBuf, Rating)>>,
    metadata_writes: Mutex<Vec<(PathBuf, MetadataChange)>>,
    artwork_writes: Mutex<Vec<Option<Vec<u8>>>>,
}

impl RecordingMetadataService {
    fn new(fail_rating_writes: bool) -> Self {
        Self {
            fail_rating_writes,
            fail_metadata_writes: false,
            rating_writes: Mutex::new(Vec::new()),
            metadata_writes: Mutex::new(Vec::new()),
            artwork_writes: Mutex::new(Vec::new()),
        }
    }

    fn with_metadata_write_failure() -> Self {
        Self {
            fail_rating_writes: false,
            fail_metadata_writes: true,
            rating_writes: Mutex::new(Vec::new()),
            metadata_writes: Mutex::new(Vec::new()),
            artwork_writes: Mutex::new(Vec::new()),
        }
    }

    fn rating_writes(&self) -> Vec<(PathBuf, Rating)> {
        self.rating_writes
            .lock()
            .expect("rating writes lock is available")
            .clone()
    }

    fn metadata_writes(&self) -> Vec<(PathBuf, MetadataChange)> {
        self.metadata_writes
            .lock()
            .expect("metadata writes lock is available")
            .clone()
    }

    fn artwork_writes(&self) -> Vec<Option<Vec<u8>>> {
        self.artwork_writes
            .lock()
            .expect("artwork writes lock is available")
            .clone()
    }
}

impl MetadataService for RecordingMetadataService {
    fn read_initial_tags(&self, _path: &Path) -> MetadataResult<InitialTags> {
        Ok(InitialTags {
            metadata: TrackMetadata {
                title: Some("Track".to_owned()),
                ..TrackMetadata::default()
            },
            rating: Rating::new(3).expect("valid test rating"),
            has_embedded_artwork: false,
        })
    }

    fn write_tags(&self, path: &Path, write: TagWrite) -> MetadataResult<()> {
        let writes_metadata = write.metadata != MetadataChange::default();
        let fails = (self.fail_metadata_writes && writes_metadata)
            || (self.fail_rating_writes && write.rating.is_some());
        if writes_metadata {
            self.metadata_writes
                .lock()
                .expect("metadata writes lock is available")
                .push((path.to_path_buf(), write.metadata));
        }
        if let Some(rating) = write.rating {
            self.rating_writes
                .lock()
                .expect("rating writes lock is available")
                .push((path.to_path_buf(), rating));
        }
        let artwork = match write.artwork {
            FieldChange::Unchanged => None,
            FieldChange::Set(artwork) => Some(Some(artwork)),
            FieldChange::Clear => Some(None),
        };
        if let Some(artwork) = artwork {
            self.artwork_writes
                .lock()
                .expect("artwork writes lock is available")
                .push(artwork);
        }
        if fails {
            Err(MetadataError::WriteFailed)
        } else {
            Ok(())
        }
    }

    fn read_artwork(&self, _path: &Path) -> MetadataResult<Option<Vec<u8>>> {
        Ok(None)
    }
}

#[test]
fn force_backfill_rewrites_present_tracks_and_skips_missing() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut present_a = test_track(track_id(1), "a.flac");
    present_a.rating = Rating::new(4).expect("valid rating");
    let present_b = test_track(track_id(2), "b.flac");
    let mut missing = test_track(track_id(3), "gone.flac");
    missing.location = TrackLocation::missing(
        TrackRelativePath::new(PathBuf::from("gone.flac")).expect("valid relative path"),
    );
    for track in [present_a, present_b, missing] {
        assert_eq!(store.save_track(track), Ok(()));
    }
    for present in ["a.flac", "b.flac"] {
        std::fs::write(root.join(present), b"audio").expect("write present track");
    }

    let metadata = Arc::new(RecordingMetadataService::new(false));
    let runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, metadata.clone())
    .expect("library services initialize");

    let mut reported = Vec::new();
    let summary = runtime
        .force_backfill_tags(|progress| reported.push(progress.done))
        .expect("backfill runs");

    assert_eq!(summary.total, 3);
    assert_eq!(summary.written, 2);
    assert_eq!(summary.skipped_missing, 1);
    assert_eq!(summary.failed, 0);
    // Every track is reported exactly once, numbered over the whole pass.
    assert_eq!(reported, vec![1, 2, 3]);

    // Both present tracks are rewritten at their absolute library path; the
    // missing one is never touched. Order is store-defined, so assert as a set.
    let metadata_paths: Vec<PathBuf> = metadata
        .metadata_writes()
        .into_iter()
        .map(|(path, _)| path)
        .collect();
    assert_eq!(metadata_paths.len(), 2);
    assert!(metadata_paths.contains(&root.join("a.flac")));
    assert!(metadata_paths.contains(&root.join("b.flac")));
    assert!(!metadata_paths.contains(&root.join("gone.flac")));
    // A rating is mirrored alongside the metadata for every present track.
    assert_eq!(metadata.rating_writes().len(), 2);

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn force_backfill_records_failures_without_aborting() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for id in [1, 2] {
        let name = format!("track{id}.flac");
        assert_eq!(store.save_track(test_track(track_id(id), &name)), Ok(()));
        std::fs::write(root.join(name), b"audio").expect("write track");
    }

    let metadata = Arc::new(RecordingMetadataService::with_metadata_write_failure());
    let runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, metadata.clone())
    .expect("library services initialize");

    let summary = runtime.force_backfill_tags(|_| {}).expect("backfill runs");
    assert_eq!(summary.total, 2);
    assert_eq!(summary.written, 0);
    assert_eq!(summary.skipped_missing, 0);
    // A write failure is recorded and the pass keeps going to the next track.
    assert_eq!(summary.failed, 2);
    assert_eq!(metadata.metadata_writes().len(), 2);

    std::fs::remove_dir_all(&root).ok();
}

#[test]
fn force_backfill_requires_a_configured_library_path() {
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    assert_eq!(store.save_track(test_track(track_id(1), "a.flac")), Ok(()));
    let runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(None),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(RecordingMetadataService::new(false)))
    .expect("library services initialize");

    assert_eq!(
        runtime.force_backfill_tags(|_| {}),
        Err(ApplicationRuntimeError::LibraryPathUnavailable)
    );
}

#[test]
fn on_playback_tick_registers_play_after_threshold() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("song.flac"), b"not real audio").expect("write fake track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(1);
    let mut track = test_track(id, "song.flac");
    track.metadata.duration = Some(std::time::Duration::from_secs(60));
    assert_eq!(store.save_track(track), Ok(()));
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: id,
            queue: library_queue(&runtime),
        }))
        .expect("play track");

    // Threshold for a 60s track is 30s. 29 ticks of 1s each must
    // not be enough to register the play.
    for _ in 0..29 {
        advance_playback_tick(
            &mut runtime,
            monotonic_clock.as_ref(),
            std::time::Duration::from_secs(1),
        )
        .expect("tick");
    }
    let track = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == id)
        .expect("track present");
    assert_eq!(
        track.statistics.play_count, 0,
        "play count must not increment before threshold cross"
    );

    advance_playback_tick(
        &mut runtime,
        monotonic_clock.as_ref(),
        std::time::Duration::from_secs(1),
    )
    .expect("tick that crosses threshold");
    let track = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == id)
        .expect("track present");
    assert_eq!(
        track.statistics.play_count, 1,
        "play count must increment exactly once when threshold is crossed"
    );
    assert!(
        track.statistics.last_played_at.is_some(),
        "last_played_at must be set when play registers"
    );

    // Further ticks past threshold must not re-increment within the
    // same listening session.
    for _ in 0..60 {
        advance_playback_tick(
            &mut runtime,
            monotonic_clock.as_ref(),
            std::time::Duration::from_secs(1),
        )
        .expect("post-threshold tick");
    }
    let track = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == id)
        .expect("track present");
    assert_eq!(
        track.statistics.play_count, 1,
        "play must register exactly once per session"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn delayed_playback_tick_accounts_real_monotonic_interval() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("song.flac"), b"not real audio").expect("write fake track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(1);
    let mut track = test_track(id, "song.flac");
    track.metadata.duration = Some(std::time::Duration::from_secs(60));
    assert_eq!(store.save_track(track), Ok(()));
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: id,
            queue: library_queue(&runtime),
        }))
        .expect("play track");
    advance_playback_tick(
        &mut runtime,
        monotonic_clock.as_ref(),
        std::time::Duration::from_secs(30),
    )
    .expect("single delayed tick");

    assert_eq!(runtime.library_tracks()[0].statistics.play_count, 1);
    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn pause_and_seek_forward_do_not_count_as_listening() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("song.flac"), b"not real audio").expect("write fake track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(1);
    let mut track = test_track(id, "song.flac");
    track.metadata.duration = Some(std::time::Duration::from_secs(60));
    assert_eq!(store.save_track(track), Ok(()));
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: id,
            queue: library_queue(&runtime),
        }))
        .expect("play track");
    advance_playback_tick(
        &mut runtime,
        monotonic_clock.as_ref(),
        std::time::Duration::from_secs(10),
    )
    .expect("listen before pause");
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::Pause))
        .expect("pause");
    monotonic_clock.advance(std::time::Duration::from_secs(100));
    runtime.on_playback_tick().expect("paused tick");
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::Resume))
        .expect("resume");
    advance_playback_tick(
        &mut runtime,
        monotonic_clock.as_ref(),
        std::time::Duration::from_secs(19),
    )
    .expect("listen after resume");
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::Seek(
            std::time::Duration::from_secs(59),
        )))
        .expect("seek forward");
    runtime
        .on_playback_tick()
        .expect("same-instant tick after seek");
    assert_eq!(
        runtime.library_tracks()[0].statistics.play_count,
        0,
        "paused duration and seek distance must not cross the threshold"
    );

    advance_playback_tick(
        &mut runtime,
        monotonic_clock.as_ref(),
        std::time::Duration::from_secs(1),
    )
    .expect("one final listened second");
    assert_eq!(runtime.library_tracks()[0].statistics.play_count, 1);
    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn failed_play_registration_retries_after_stop_without_double_incrementing() {
    use std::sync::atomic::Ordering;

    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("song.flac"), b"not real audio").expect("write fake track");

    let inner = SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store");
    let id = track_id(1);
    let mut track = test_track(id, "song.flac");
    track.metadata.duration = Some(std::time::Duration::from_secs(60));
    inner.save_track(track).expect("seed inner store");
    let counts = Arc::new(StoreCallCounts::default());
    let store = Arc::new(CallCountingLibraryStore {
        inner,
        counts: counts.clone(),
        statistics_failures_remaining: std::sync::atomic::AtomicUsize::new(1),
        tracks_failures_remaining: std::sync::atomic::AtomicUsize::new(0),
    });
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: id,
            queue: library_queue(&runtime),
        }))
        .expect("play track");
    assert_eq!(
        advance_playback_tick(
            &mut runtime,
            monotonic_clock.as_ref(),
            std::time::Duration::from_secs(30),
        ),
        Err(ApplicationRuntimeError::LibraryStoreFailed)
    );
    assert_eq!(runtime.library_tracks()[0].statistics.play_count, 0);
    assert_eq!(
        store
            .track(id)
            .expect("stored track")
            .expect("track exists")
            .statistics
            .play_count,
        0
    );
    assert_eq!(runtime.notifications().persistent_stack().len(), 1);
    assert_eq!(
        runtime.notifications().persistent_stack()[0].category,
        NotificationCategory::PlaybackStatistics
    );

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::Stop))
        .expect("stop retries pending registration");
    assert_eq!(runtime.library_tracks()[0].statistics.play_count, 1);
    assert_eq!(
        store
            .track(id)
            .expect("stored track")
            .expect("track exists")
            .statistics
            .play_count,
        1
    );
    assert!(runtime.notifications().persistent_stack().is_empty());
    assert_eq!(counts.statistics_updates.load(Ordering::SeqCst), 2);

    runtime
        .on_playback_tick()
        .expect("stopped retry is a no-op");
    runtime
        .on_playback_tick()
        .expect("repeated retry is a no-op");
    assert_eq!(runtime.library_tracks()[0].statistics.play_count, 1);
    assert_eq!(counts.statistics_updates.load(Ordering::SeqCst), 2);
    assert_eq!(
        runtime
            .listening_history(sustain_domain::ListeningHistoryScope::All)
            .expect("history")
            .len(),
        1,
        "the retried play is logged once"
    );
    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn the_history_logs_skips_and_plays_and_clear_hides_what_purge_deletes() {
    use sustain_domain::{ListeningEventKind, ListeningHistoryScope};

    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("a.flac"), b"audio").expect("write a");
    std::fs::write(root.join("b.flac"), b"audio").expect("write b");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for (id, path) in [(1, "a.flac"), (2, "b.flac")] {
        let mut track = test_track(track_id(id), path);
        track.metadata.duration = Some(std::time::Duration::from_secs(60));
        assert_eq!(store.save_track(track), Ok(()));
    }
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));
    let history = |runtime: &ApplicationRuntime, scope| {
        runtime
            .listening_history(scope)
            .expect("history")
            .into_iter()
            .map(|event| (event.track_id, event.kind))
            .collect::<Vec<_>>()
    };

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play A");
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SkipCurrentTrack,
        ))
        .expect("skip A");
    advance_playback_tick(
        &mut runtime,
        monotonic_clock.as_ref(),
        std::time::Duration::from_secs(30),
    )
    .expect("play B through the threshold");
    assert_eq!(
        history(&runtime, ListeningHistoryScope::Shown),
        [
            (Some(track_id(1)), ListeningEventKind::Skip),
            (Some(track_id(2)), ListeningEventKind::Play),
        ]
    );

    runtime
        .handle_command(ApplicationCommand::ClearListeningHistory)
        .expect("clear");
    assert!(history(&runtime, ListeningHistoryScope::Shown).is_empty());
    assert_eq!(history(&runtime, ListeningHistoryScope::All).len(), 2);

    runtime
        .handle_command(ApplicationCommand::PurgeListeningHistory)
        .expect("purge");
    assert!(history(&runtime, ListeningHistoryScope::All).is_empty());
    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn registering_a_play_publishes_the_statistics_change() {
    // Regression for issue #46: committing a play increment must
    // reach the UI so the table row repaints its play-count and
    // last-played columns live, rather than only after a restart.
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("song.flac"), b"not real audio").expect("write fake track");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let id = track_id(1);
    let mut track = test_track(id, "song.flac");
    track.metadata.duration = Some(std::time::Duration::from_secs(60));
    assert_eq!(store.save_track(track), Ok(()));
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: id,
            queue: library_queue(&runtime),
        }))
        .expect("play track");

    // Ticks below the 30s threshold mutate no statistics, so the
    // observer must stay silent.
    for _ in 0..29 {
        advance_playback_tick(
            &mut runtime,
            monotonic_clock.as_ref(),
            std::time::Duration::from_secs(1),
        )
        .expect("tick");
    }
    assert!(
        !runtime
            .take_library_changes()
            .tracks
            .values()
            .any(|change| change.fields.intersects(TrackFields::STATISTICS)),
        "no statistics change before a play is committed"
    );

    // The tick that crosses the threshold commits the play.
    advance_playback_tick(
        &mut runtime,
        monotonic_clock.as_ref(),
        std::time::Duration::from_secs(1),
    )
    .expect("tick that crosses threshold");
    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([(id, fields_changed(TrackFields::STATISTICS))]),
        "committing a play publishes the played track's statistics"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn skip_current_track_registers_skip_before_play_threshold() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("a.flac"), b"audio").expect("write a");
    std::fs::write(root.join("b.flac"), b"audio").expect("write b");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut a = test_track(track_id(1), "a.flac");
    a.metadata.duration = Some(std::time::Duration::from_secs(60));
    let mut b = test_track(track_id(2), "b.flac");
    b.metadata.duration = Some(std::time::Duration::from_secs(60));
    assert_eq!(store.save_track(a), Ok(()));
    assert_eq!(store.save_track(b), Ok(()));
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play A");

    // Listen briefly — well short of the 30s threshold — then skip.
    for _ in 0..5 {
        advance_playback_tick(
            &mut runtime,
            monotonic_clock.as_ref(),
            std::time::Duration::from_secs(1),
        )
        .expect("tick");
    }

    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SkipCurrentTrack,
        ))
        .expect("skip current track");

    let track_a = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == track_id(1))
        .expect("track A present");
    assert_eq!(
        track_a.statistics.skip_count, 1,
        "skip must increment when threshold not yet reached"
    );
    assert!(
        track_a.statistics.last_skipped_at.is_some(),
        "last_skipped_at must be set on skip"
    );
    assert_eq!(
        track_a.statistics.play_count, 0,
        "skip must not also register a play"
    );

    // Track B is now playing as a result of the advance.
    match runtime.playback_state() {
        PlaybackState::Playing {
            track_id: playing, ..
        } => assert_eq!(playing, playable(2)),
        other => panic!("expected B to be playing, got {other:?}"),
    }

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn skip_current_track_does_not_register_skip_after_play_threshold() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("a.flac"), b"audio").expect("write a");
    std::fs::write(root.join("b.flac"), b"audio").expect("write b");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut a = test_track(track_id(1), "a.flac");
    a.metadata.duration = Some(std::time::Duration::from_secs(60));
    let b = test_track(track_id(2), "b.flac");
    assert_eq!(store.save_track(a), Ok(()));
    assert_eq!(store.save_track(b), Ok(()));
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play A");

    // Cross the play threshold for the 60s track.
    for _ in 0..30 {
        advance_playback_tick(
            &mut runtime,
            monotonic_clock.as_ref(),
            std::time::Duration::from_secs(1),
        )
        .expect("tick");
    }

    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SkipCurrentTrack,
        ))
        .expect("skip after play registered");

    let track_a = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == track_id(1))
        .expect("track A present");
    assert_eq!(
        track_a.statistics.play_count, 1,
        "play already counted before skip"
    );
    assert_eq!(
        track_a.statistics.skip_count, 0,
        "post-threshold next must not increment skip"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn play_next_track_never_registers_skip() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("a.flac"), b"audio").expect("write a");
    std::fs::write(root.join("b.flac"), b"audio").expect("write b");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut a = test_track(track_id(1), "a.flac");
    a.metadata.duration = Some(std::time::Duration::from_secs(60));
    let b = test_track(track_id(2), "b.flac");
    assert_eq!(store.save_track(a), Ok(()));
    assert_eq!(store.save_track(b), Ok(()));
    let monotonic_clock = Arc::new(FakeMonotonicClock::default());

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_monotonic_clock(monotonic_clock.clone())
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play A");

    // Briefly listen — well short of the play threshold.
    for _ in 0..5 {
        advance_playback_tick(
            &mut runtime,
            monotonic_clock.as_ref(),
            std::time::Duration::from_secs(1),
        )
        .expect("tick");
    }

    // EOS-style auto-advance must never affect skip statistics,
    // regardless of how much of the previous track was listened.
    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayNextTrack))
        .expect("auto-advance");

    let track_a = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == track_id(1))
        .expect("track A present");
    assert_eq!(
        track_a.statistics.skip_count, 0,
        "auto-advance must never inflate skip count"
    );
    assert_eq!(
        track_a.statistics.play_count, 0,
        "auto-advance below threshold must not register a play either"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn on_playback_tick_does_not_accumulate_when_stopped() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));

    // No PlayTrack — runtime is in the Stopped state, no session.
    for _ in 0..100 {
        runtime
            .on_playback_tick()
            .expect("tick is a no-op while stopped");
    }
    assert!(
        runtime.playback_session.is_none(),
        "no session should be created when nothing is playing"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn play_track_starts_session_immediately_so_rapid_skip_counts() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("a.flac"), b"audio").expect("write a");
    std::fs::write(root.join("b.flac"), b"audio").expect("write b");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut a = test_track(track_id(1), "a.flac");
    a.metadata.duration = Some(std::time::Duration::from_secs(60));
    let b = test_track(track_id(2), "b.flac");
    assert_eq!(store.save_track(a), Ok(()));
    assert_eq!(store.save_track(b), Ok(()));

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play A");

    // No ticks have fired yet. Skip immediately. The session must
    // already exist (populated synchronously by play_track) so the
    // skip is captured rather than silently dropped.
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SkipCurrentTrack,
        ))
        .expect("immediate skip");

    let track_a = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == track_id(1))
        .expect("track A present");
    assert_eq!(
        track_a.statistics.skip_count, 1,
        "skip must register even with zero listened time"
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

#[test]
fn rapid_double_skip_does_not_double_count() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("a.flac"), b"audio").expect("write a");
    std::fs::write(root.join("b.flac"), b"audio").expect("write b");
    std::fs::write(root.join("c.flac"), b"audio").expect("write c");

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut a = test_track(track_id(1), "a.flac");
    a.metadata.duration = Some(std::time::Duration::from_secs(60));
    let mut b = test_track(track_id(2), "b.flac");
    b.metadata.duration = Some(std::time::Duration::from_secs(60));
    let c = test_track(track_id(3), "c.flac");
    assert_eq!(store.save_track(a), Ok(()));
    assert_eq!(store.save_track(b), Ok(()));
    assert_eq!(store.save_track(c), Ok(()));

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("library services initialize")
    .with_playback_service(Box::new(NullPlaybackService::new()));

    runtime
        .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
            track_id: track_id(1),
            queue: library_queue(&runtime),
        }))
        .expect("play A");
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SkipCurrentTrack,
        ))
        .expect("first skip — A → B");
    // Immediately skip again before any tick has accumulated time
    // on B. A second skip on A would be a double-count bug; this
    // exercises the "play_track installs a fresh session" guard.
    runtime
        .handle_command(ApplicationCommand::Playback(
            PlaybackCommand::SkipCurrentTrack,
        ))
        .expect("second skip — B → C");

    let track_a = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == track_id(1))
        .expect("track A present");
    let track_b = runtime
        .library_tracks()
        .iter()
        .find(|track| track.id == track_id(2))
        .expect("track B present");
    assert_eq!(track_a.statistics.skip_count, 1, "A skipped exactly once");
    assert_eq!(track_b.statistics.skip_count, 1, "B skipped exactly once");

    std::fs::remove_dir_all(root).expect("remove test library");
}

pub(crate) fn unique_test_directory() -> PathBuf {
    static NEXT_SUFFIX: AtomicU64 = AtomicU64::new(0);

    let unique_suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after unix epoch")
        .as_nanos();
    let sequence = NEXT_SUFFIX.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("sustain_runtime_test_{unique_suffix}_{sequence}"))
}

fn positive_track_id() -> TrackId {
    track_id(1)
}

/// A search over the library, as the Songs view labels its results.
fn library_search_results() -> PlaybackQueueSource {
    PlaybackQueueSource::SearchResults {
        within: Box::new(PlaybackQueueSource::Library),
        query: "test".to_owned(),
    }
}

/// The whole library as a Songs view sorted by id would queue it.
fn library_queue(runtime: &ApplicationRuntime) -> PlaybackQueueRequest {
    PlaybackQueueRequest {
        source: PlaybackQueueSource::Library,
        ordered_track_ids: runtime
            .library_tracks()
            .iter()
            .map(|track| track.id)
            .collect(),
    }
}

fn playable(value: i64) -> sustain_domain::PlayableId {
    sustain_domain::PlayableId::Library(track_id(value))
}

fn track_id(value: i64) -> TrackId {
    match TrackId::new(value) {
        Some(track_id) => track_id,
        None => unreachable!("hard-coded positive track id should be valid"),
    }
}

fn playlist_id(value: i64) -> PlaylistId {
    match PlaylistId::new(value) {
        Some(playlist_id) => playlist_id,
        None => unreachable!("hard-coded positive playlist id should be valid"),
    }
}

fn smart_playlist_id(value: i64) -> SmartPlaylistId {
    match SmartPlaylistId::new(value) {
        Some(smart_playlist_id) => smart_playlist_id,
        None => unreachable!("hard-coded positive smart playlist id should be valid"),
    }
}

fn sample_track_column_layout() -> TrackColumnLayout {
    TrackColumnLayout {
        entries: vec![TrackColumnEntry {
            column_id: "title".to_owned(),
            visible: true,
            width_px: 240,
        }],
        sort: Some(TrackColumnSort {
            column_id: "title".to_owned(),
            ascending: true,
        }),
    }
}

fn assert_playlist_track_ids(
    playlists: &[Playlist],
    playlist_id: PlaylistId,
    expected_track_ids: &[TrackId],
) {
    let playlist = playlists
        .iter()
        .find(|playlist| playlist.id == playlist_id)
        .expect("playlist exists");
    let track_ids = playlist
        .entries
        .iter()
        .map(|entry| entry.track_id)
        .collect::<Vec<_>>();
    let positions = playlist
        .entries
        .iter()
        .map(|entry| entry.position)
        .collect::<Vec<_>>();

    assert_eq!(track_ids, expected_track_ids);
    assert_eq!(
        positions,
        (0..expected_track_ids.len() as u32).collect::<Vec<_>>()
    );
}

#[test]
fn apply_track_updated_reloads_from_store_and_publishes_what_changed() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create test library");
    std::fs::write(root.join("a.flac"), b"audio").expect("write a");

    let store: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let mut original = test_track(track_id(1), "a.flac");
    original.metadata.title = Some("Before".to_owned());
    store.save_track(original.clone()).expect("seed");

    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    // The in-memory library copy starts with the seeded value.
    assert_eq!(
        runtime
            .library_tracks()
            .iter()
            .find(|track| track.id == track_id(1))
            .and_then(|t| t.metadata.title.as_deref()),
        Some("Before")
    );

    // Mutate the store out-of-band (simulates a worker write).
    store
        .apply_track_metadata_change(
            original.id,
            &MetadataChange {
                title: FieldChange::Set("After".to_owned()),
                ..MetadataChange::default()
            },
        )
        .expect("mutate");

    let wakes = count_track_change_wakes(&mut runtime);

    runtime.apply_track_updated(background_update(track_id(1)));

    assert_eq!(
        runtime
            .library_tracks()
            .iter()
            .find(|track| track.id == track_id(1))
            .and_then(|t| t.metadata.title.as_deref()),
        Some("After"),
        "in-memory copy must be refreshed from the store"
    );
    assert_eq!(wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([(track_id(1), fields_changed(TrackFields::TITLE))])
    );

    std::fs::remove_dir_all(root).expect("remove test library");
}

/// A runtime over `store` that announces track updates on the returned
/// receiver, for the track-reconciliation tests.
fn reconciling_runtime(
    store: Arc<crate::test_store::FaultyStore>,
) -> (ApplicationRuntime, async_channel::Receiver<TrackUpdated>) {
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");
    let (sink, announced) = async_channel::unbounded();
    runtime.set_track_updated_sink(sink);
    (runtime, announced)
}

fn retitle(store: &dyn LibraryStore, track_id: TrackId, title: &str) {
    store
        .apply_track_metadata_change(
            track_id,
            &MetadataChange {
                title: FieldChange::Set(title.to_owned()),
                ..MetadataChange::default()
            },
        )
        .expect("retitle in the store");
}

fn library_title(runtime: &ApplicationRuntime, track_id: TrackId) -> Option<String> {
    runtime
        .library_track(track_id)
        .and_then(|track| track.metadata.title.clone())
}

fn reconciliation_notifications(runtime: &ApplicationRuntime) -> usize {
    runtime
        .notifications()
        .persistent_stack()
        .iter()
        .filter(|notification| notification.category == NotificationCategory::TrackReconciliation)
        .count()
}

/// The next track the runtime announces on its track-updated sink.
fn next_announced(announced: &async_channel::Receiver<TrackUpdated>) -> TrackUpdated {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if let Ok(update) = announced.try_recv() {
            return update;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no track announced within 5 s"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn a_failed_track_read_back_is_retried_and_adopts_the_latest_change() {
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store
        .save_track(test_track(track_id(1), "a.flac"))
        .expect("seed");
    let (mut runtime, announced) = reconciling_runtime(store.clone());

    retitle(store.as_ref(), track_id(1), "Committed");
    store.set_fail_track_read(true);
    runtime.apply_track_updated(background_update(track_id(1)));
    runtime.apply_track_updated(background_update(track_id(1)));

    assert_eq!(library_title(&runtime, track_id(1)), None);
    assert_eq!(
        reconciliation_notifications(&runtime),
        1,
        "repeated failures share one notification"
    );

    // A newer change lands before the retry; the retry reads it, not the
    // one whose announcement failed.
    retitle(store.as_ref(), track_id(1), "Newer");
    store.set_fail_track_read(false);
    let retried = next_announced(&announced);
    assert_eq!(retried, background_update(track_id(1)));
    runtime.apply_track_updated(retried);

    assert_eq!(
        library_title(&runtime, track_id(1)).as_deref(),
        Some("Newer")
    );
    assert_eq!(reconciliation_notifications(&runtime), 0);
    assert!(
        announced.is_empty(),
        "the coalesced failures are retried once"
    );
}

#[test]
fn a_successful_read_publishes_the_analysis_change_of_a_failed_one() {
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store
        .save_track(test_track(track_id(1), "a.flac"))
        .expect("seed");
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store.clone(), Arc::new(TestMetadataService))
        .expect("library services initialize");

    store.set_fail_track_read(true);
    runtime.apply_track_updated(TrackUpdated {
        track_id: track_id(1),
        analysis: true,
    });
    // An announcement that does not touch the analysis reads the track
    // back before any retry does.
    store.set_fail_track_read(false);
    runtime.apply_track_updated(background_update(track_id(1)));

    assert_eq!(
        runtime.take_library_changes().tracks,
        TrackChanges::from([(track_id(1), TrackChange::analysis())])
    );
    assert_eq!(reconciliation_notifications(&runtime), 0);
}

#[test]
fn a_retried_track_deleted_meanwhile_is_resolved_without_coming_back() {
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store
        .save_track(test_track(track_id(1), "a.flac"))
        .expect("seed");
    let (mut runtime, announced) = reconciling_runtime(store.clone());

    store.set_fail_track_read(true);
    runtime.apply_track_updated(background_update(track_id(1)));
    store.set_fail_track_read(false);
    runtime
        .handle_command(ApplicationCommand::RemoveTracksFromLibrary {
            track_ids: vec![track_id(1)],
        })
        .expect("remove the track");

    let retried = next_announced(&announced);
    runtime.apply_track_updated(retried);

    assert!(runtime.library_track(track_id(1)).is_none());
    assert_eq!(reconciliation_notifications(&runtime), 0);
}

#[test]
fn a_track_read_that_keeps_failing_keeps_being_retried() {
    let backing: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let store = Arc::new(crate::test_store::FaultyStore::new(backing));
    store
        .save_track(test_track(track_id(1), "a.flac"))
        .expect("seed");
    let (mut runtime, announced) = reconciling_runtime(store.clone());

    store.set_fail_track_read(true);
    runtime.apply_track_updated(background_update(track_id(1)));
    let retried = next_announced(&announced);
    runtime.apply_track_updated(retried);

    assert_eq!(reconciliation_notifications(&runtime), 1);
    assert_eq!(
        next_announced(&announced),
        background_update(track_id(1)),
        "a failed retry schedules the next one"
    );
}

#[test]
fn apply_track_updated_performs_one_keyed_lookup_and_no_full_scan() {
    use std::sync::atomic::Ordering;

    let inner = SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store");
    inner
        .save_track(test_track(track_id(7), "a.flac"))
        .expect("seed inner store");

    let counts = Arc::new(StoreCallCounts::default());
    let store: Arc<dyn LibraryStore> = Arc::new(CallCountingLibraryStore {
        inner,
        counts: counts.clone(),
        statistics_failures_remaining: std::sync::atomic::AtomicUsize::new(0),
        tracks_failures_remaining: std::sync::atomic::AtomicUsize::new(0),
    });

    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("install library services");

    // Setup (load_library_tracks) legitimately calls tracks() once; reset
    // so the assertion measures only the per-track refresh.
    counts.track.store(0, Ordering::SeqCst);
    counts.tracks.store(0, Ordering::SeqCst);

    runtime.apply_track_updated(background_update(track_id(7)));

    assert_eq!(
        counts.track.load(Ordering::SeqCst),
        1,
        "applying one update must perform exactly one keyed track(id) lookup"
    );
    assert_eq!(
        counts.tracks.load(Ordering::SeqCst),
        0,
        "applying one update must never decode the whole library via tracks()"
    );
}

#[test]
fn library_track_keyed_lookup_finds_by_id_and_reports_absence() {
    let store: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    for id in [1, 2, 3] {
        store
            .save_track(test_track(track_id(id), &format!("track-{id}.flac")))
            .expect("seed track");
    }
    let runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::default(),
    )))
    .expect("load settings")
    .with_library_services(store, Arc::new(TestMetadataService))
    .expect("install library services");

    assert_eq!(
        runtime.library_track(track_id(2)).map(|track| track.id),
        Some(track_id(2))
    );
    assert!(runtime.library_track(track_id(99)).is_none());
}

fn runtime_with_one_track(library_path: Option<PathBuf>) -> ApplicationRuntime {
    let store: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    store
        .save_track(test_track(track_id(1), "a.flac"))
        .expect("seed track");
    let settings = match library_path {
        Some(path) => UserSettings::with_library_path(Some(path)),
        None => UserSettings::default(),
    };
    ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
        .expect("load settings")
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize")
}

fn library_has_track(runtime: &ApplicationRuntime, id: TrackId) -> bool {
    runtime.library_tracks().iter().any(|track| track.id == id)
}

fn dummy_file_identity() -> FileIdentity {
    FileIdentity {
        device: 1,
        inode: 1,
    }
}

#[test]
fn move_to_trash_removes_the_row_only_after_a_successful_trash() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut runtime = runtime_with_one_track(Some(PathBuf::from("/library")));
    let trash_calls = Arc::new(AtomicUsize::new(0));
    let calls = trash_calls.clone();

    let result = runtime.move_track_to_trash_with(
        track_id(1),
        |_| Ok(Some(dummy_file_identity())),
        move |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );

    assert_eq!(result, Ok(()));
    assert!(!library_has_track(&runtime, track_id(1)));
    assert_eq!(trash_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn move_to_trash_prunes_empty_folders_only_in_managed_mode() {
    let root = unique_test_directory();
    let track_path = root.join("Loose/Album/song.flac");
    std::fs::create_dir_all(track_path.parent().expect("track parent"))
        .expect("create track parent");
    std::fs::write(&track_path, b"audio").expect("write track");
    let track_id = track_id(1);
    let store: Arc<dyn LibraryStore> =
        Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    store
        .save_track(test_track(track_id, "Loose/Album/song.flac"))
        .expect("seed track");
    let mut settings = UserSettings::with_library_path(Some(root.clone()));
    settings.library.management_mode = LibraryManagementMode::CopyAddedFilesIntoLibrary;
    let mut runtime =
        ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(settings)))
            .expect("load settings")
            .with_library_services(store, Arc::new(TestMetadataService))
            .expect("library services initialize");

    assert_eq!(
        runtime.move_track_to_trash_with(
            track_id,
            |_| Ok(Some(dummy_file_identity())),
            |path, _| std::fs::remove_file(path).map_err(|_| ()),
        ),
        Ok(())
    );

    assert!(root.exists());
    assert!(!root.join("Loose").exists());
    assert!(!library_has_track(&runtime, track_id));

    std::fs::remove_dir_all(root).expect("remove test root");
}

#[test]
fn move_to_trash_keeps_the_row_when_the_trash_backend_fails() {
    let mut runtime = runtime_with_one_track(Some(PathBuf::from("/library")));

    let result = runtime.move_track_to_trash_with(
        track_id(1),
        |_| Ok(Some(dummy_file_identity())),
        |_, _| Err(()),
    );

    assert_eq!(result, Err(ApplicationRuntimeError::TrackTrashFailed));
    assert!(
        library_has_track(&runtime, track_id(1)),
        "a failed trash must not delete the library record"
    );
}

#[test]
fn move_to_trash_removes_a_proven_absent_file_without_trashing() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut runtime = runtime_with_one_track(Some(PathBuf::from("/library")));
    let trash_calls = Arc::new(AtomicUsize::new(0));
    let calls = trash_calls.clone();

    let result = runtime.move_track_to_trash_with(
        track_id(1),
        |_| Ok(None),
        move |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );

    assert_eq!(result, Ok(()));
    assert!(!library_has_track(&runtime, track_id(1)));
    assert_eq!(
        trash_calls.load(Ordering::SeqCst),
        0,
        "a confirmed-absent file is removed from the library without a trash call"
    );
}

#[test]
fn move_to_trash_keeps_the_row_on_a_probe_error() {
    let mut runtime = runtime_with_one_track(Some(PathBuf::from("/library")));

    // A permission or transient-I/O probe failure must not read as "the
    // file is gone".
    let result = runtime.move_track_to_trash_with(track_id(1), |_| Err(()), |_, _| Ok(()));

    assert_eq!(result, Err(ApplicationRuntimeError::TrackTrashFailed));
    assert!(library_has_track(&runtime, track_id(1)));
}

#[test]
fn move_to_trash_fails_closed_when_the_library_root_is_unresolved() {
    let mut runtime = runtime_with_one_track(None);

    // The probe would say "present", but the path cannot be resolved
    // without a library root, so the row must be preserved.
    let result = runtime.move_track_to_trash_with(
        track_id(1),
        |_| Ok(Some(dummy_file_identity())),
        |_, _| Ok(()),
    );

    assert_eq!(result, Err(ApplicationRuntimeError::TrackTrashFailed));
    assert!(library_has_track(&runtime, track_id(1)));
}

#[test]
fn file_presence_probes_distinguish_reachable_files_from_directory_entries() {
    let dir = unique_test_directory();
    std::fs::create_dir_all(&dir).expect("create probe directory");
    let present = dir.join("here.flac");
    std::fs::write(&present, b"x").expect("write present file");
    let absent = dir.join("gone.flac");

    assert_eq!(probe_file_presence(&present), FilePresence::Present);
    assert_eq!(probe_file_presence(&absent), FilePresence::Absent);
    let reused_as_directory = dir.join("reused.flac");
    std::fs::create_dir(&reused_as_directory).expect("create directory at a track path");
    assert_eq!(
        probe_file_presence(&reused_as_directory),
        FilePresence::Absent
    );
    let dangling_link = dir.join("dangling");
    std::os::unix::fs::symlink(&absent, &dangling_link).expect("create dangling symlink");
    assert_eq!(probe_file_presence(&dangling_link), FilePresence::Absent);
    assert_eq!(
        probe_file_presence(&present.join("under-a-file.flac")),
        FilePresence::Absent
    );
    assert_eq!(
        probe_path_entry_presence(&dangling_link),
        FilePresence::Present
    );

    std::fs::remove_dir_all(&dir).expect("remove probe directory");
}

#[test]
fn a_library_check_cannot_tell_a_track_behind_a_link_that_leads_nowhere() {
    let dir = unique_test_directory();
    std::fs::create_dir_all(dir.join("local")).expect("create a local folder");
    std::fs::write(dir.join("local/here.flac"), b"x").expect("write a local track");
    std::os::unix::fs::symlink(dir.join("unmounted-drive"), dir.join("external"))
        .expect("link to an unmounted drive");
    std::os::unix::fs::symlink(dir.join("deleted.flac"), dir.join("local/take.flac"))
        .expect("link to a deleted file");

    assert_eq!(
        probe_library_file_presence(&dir.join("local/here.flac")),
        FilePresence::Present
    );
    assert_eq!(
        probe_library_file_presence(&dir.join("local/gone.flac")),
        FilePresence::Absent
    );
    assert_eq!(
        probe_library_file_presence(&dir.join("external/album/song.flac")),
        FilePresence::ProbeFailed
    );
    assert_eq!(
        probe_library_file_presence(&dir.join("local/take.flac")),
        FilePresence::ProbeFailed
    );
    std::os::unix::fs::symlink(dir.join("local/loop.flac"), dir.join("local/loop.flac"))
        .expect("link in a loop");
    assert_eq!(
        probe_library_file_presence(&dir.join("local/loop.flac")),
        FilePresence::ProbeFailed
    );
    std::os::unix::fs::symlink(
        dir.join("local/here.flac/inner.flac"),
        dir.join("local/through.flac"),
    )
    .expect("link through a file");
    assert_eq!(
        probe_library_file_presence(&dir.join("local/through.flac")),
        FilePresence::ProbeFailed
    );
    assert_eq!(
        probe_file_presence(&dir.join("external/album/song.flac")),
        FilePresence::Absent
    );

    std::fs::remove_dir_all(&dir).expect("remove probe directory");
}

#[test]
fn a_track_whose_link_now_leads_to_another_kind_of_file_is_absent() {
    let dir = unique_test_directory();
    std::fs::create_dir_all(&dir).expect("create probe directory");
    std::fs::write(dir.join("song.mp3"), b"x").expect("write the track's file");
    std::fs::write(dir.join("other.flac"), b"x").expect("write another file");
    let link = dir.join("track.mp3");
    std::os::unix::fs::symlink(dir.join("song.mp3"), &link).expect("link the track");
    assert_eq!(probe_file_presence(&link), FilePresence::Present);
    assert_eq!(
        crate::metadata_writer::track_file_to_write(&link).expect("resolve"),
        dir.join("song.mp3")
    );

    std::fs::remove_file(&link).expect("unlink");
    std::os::unix::fs::symlink(dir.join("other.flac"), &link).expect("retarget the link");

    assert_eq!(probe_file_presence(&link), FilePresence::Absent);
    assert!(crate::metadata_writer::track_file_to_write(&link).is_err());

    std::fs::remove_dir_all(&dir).expect("remove probe directory");
}

fn background_update(track_id: TrackId) -> TrackUpdated {
    TrackUpdated {
        track_id,
        analysis: false,
    }
}

fn fields_changed(fields: TrackFields) -> TrackChange {
    TrackChange::fields(fields)
}

/// Count how often the runtime wakes its track-changes observer.
fn count_track_change_wakes(
    runtime: &mut ApplicationRuntime,
) -> Arc<std::sync::atomic::AtomicUsize> {
    let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = wakes.clone();
    runtime.set_library_changes_observer(Box::new(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }));
    wakes
}

fn test_track(track_id: TrackId, path: &str) -> Track {
    Track {
        id: track_id,
        location: track_location(path),
        metadata: TrackMetadata::default(),
        rating: Rating::unrated(),
        checked: true,
        statistics: PlayStatistics::default(),
        file_size_bytes: None,
        has_embedded_artwork: None,
        file_modified_at: None,
    }
}

fn write_numbered_flac_sources(root: &Path, count: usize) -> Vec<PathBuf> {
    (0..count)
        .map(|index| {
            let path = root.join(format!("source-{index:03}.flac"));
            std::fs::write(&path, format!("audio bytes {index}")).expect("write source");
            path
        })
        .collect()
}

fn regular_file_count(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    entries
        .map(|entry| entry.expect("directory entry is readable").path())
        .map(|path| {
            let metadata = std::fs::metadata(&path).expect("path metadata is readable");
            if metadata.is_dir() {
                regular_file_count(&path)
            } else {
                usize::from(metadata.is_file())
            }
        })
        .sum()
}

fn test_scanned_track(path: &str) -> ScannedTrack {
    ScannedTrack {
        relative_path: TrackRelativePath::new(PathBuf::from(path)).expect("valid relative path"),
        metadata: TrackMetadata::default(),
        rating: Rating::unrated(),
        file_size_bytes: None,
        has_embedded_artwork: false,
        file_modified_at: None,
    }
}

fn track_location(path: &str) -> TrackLocation {
    TrackLocation::available(relative_path(path))
}

fn missing_track_location(path: &str) -> TrackLocation {
    TrackLocation::missing(relative_path(path))
}

fn relative_path(path: &str) -> super::TrackRelativePath {
    super::TrackRelativePath::new(PathBuf::from(path)).expect("test path is relative")
}

fn hex_path(path: &str) -> String {
    path.as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn _assert_store_result_is_public<T>(result: StoreResult<T>) -> StoreResult<T> {
    result
}

fn _assert_playlist_types_are_public(playlist: Playlist, playlist_id: PlaylistId) {
    let _value = (playlist, playlist_id);
}

fn _assert_metadata_error_is_public(error: MetadataError) -> MetadataError {
    error
}

#[test]
fn request_run_decides_per_global_setting_and_target() {
    // The decision tree for the per-set right-click actions:
    //   * Single(cap) with the matching global toggle on
    //                              -> DeniedBackgroundEnabled
    //   * empty track set / folder -> TargetEmpty
    //   * scheduler not started    -> SchedulerUnavailable
    // The Accepted path needs a live scheduler and is covered by
    // the scheduler's own integration tests.
    //
    // `All` is also exercised here: even with every global toggle
    // on the runtime accepts the request and forwards the full
    // mask to the scheduler (the explicit run is the user's
    // override for the bundle case).
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));

    let track = Track {
        id: track_id(1),
        location: track_location("t.flac"),
        metadata: TrackMetadata::default(),
        rating: Rating::unrated(),
        checked: true,
        statistics: PlayStatistics::default(),
        file_size_bytes: None,
        has_embedded_artwork: None,
        file_modified_at: None,
    };
    store.save_track(track.clone()).expect("save");
    let playlist = Playlist {
        id: PlaylistId::new(1).expect("non-zero"),
        name: "Mix Set".to_owned(),
        parent_folder_id: None,
        position: 0,
        entries: vec![sustain_domain::PlaylistEntry {
            playlist_id: PlaylistId::new(1).expect("non-zero"),
            track_id: track.id,
            position: 0,
        }],
    };
    store.save_playlist(playlist.clone()).expect("save");

    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    // Background analysis off, no scheduler started -> the
    // scheduler is missing, so we surface that uniformly.
    assert_eq!(
        runtime.request_playlist_analysis_run(
            PlaylistItem::Playlist(playlist.id),
            AnalysisRunRequest::Single(AnalysisCapability::Bpm),
        ),
        RunDecision::SchedulerUnavailable
    );

    // Flip background BPM on -> deny path fires before the
    // scheduler check (the rule is purely about the global
    // toggle).
    let mut settings = runtime.settings().clone();
    settings.analysis.bpm = true;
    runtime
        .handle_command(ApplicationCommand::UpdateSettings(settings.clone()))
        .expect("apply settings");
    assert_eq!(
        runtime.request_playlist_analysis_run(
            PlaylistItem::Playlist(playlist.id),
            AnalysisRunRequest::Single(AnalysisCapability::Bpm),
        ),
        RunDecision::DeniedBackgroundEnabled
    );

    // Key capability is still off globally -> deny does not
    // trigger, but the scheduler is still missing.
    assert_eq!(
        runtime.request_playlist_analysis_run(
            PlaylistItem::Playlist(playlist.id),
            AnalysisRunRequest::Single(AnalysisCapability::Key),
        ),
        RunDecision::SchedulerUnavailable
    );

    // All-capabilities request ignores every per-capability
    // global toggle: the user explicitly asked for the bundle.
    let mut settings = runtime.settings().clone();
    settings.analysis.key = true;
    settings.analysis.audio = true;
    runtime
        .handle_command(ApplicationCommand::UpdateSettings(settings))
        .expect("apply settings");
    assert_eq!(
        runtime.request_playlist_analysis_run(
            PlaylistItem::Playlist(playlist.id),
            AnalysisRunRequest::All,
        ),
        RunDecision::SchedulerUnavailable
    );

    // Unknown playlist id -> TargetEmpty, regardless of which
    // request the user picked.
    let phantom = PlaylistId::new(999).expect("non-zero");
    assert_eq!(
        runtime.request_playlist_analysis_run(
            PlaylistItem::Playlist(phantom),
            AnalysisRunRequest::Single(AnalysisCapability::Key),
        ),
        RunDecision::TargetEmpty
    );

    // The online runner is a force path: it never denies based on
    // the global toggle. With no scheduler started, a non-empty
    // target surfaces SchedulerUnavailable...
    assert_eq!(
        runtime.request_playlist_online_run(
            PlaylistItem::Playlist(playlist.id),
            OnlineRunRequest::Single(OnlineCapability::Lyrics),
        ),
        RunDecision::SchedulerUnavailable
    );
    // ...and turning the matching background sweep on does NOT
    // change that — a manual retrieval still fires (issue #61),
    // unlike the analysis path which would deny here.
    let mut settings = runtime.settings().clone();
    settings.online.lyrics = true;
    runtime
        .handle_command(ApplicationCommand::UpdateSettings(settings))
        .expect("apply settings");
    assert_eq!(
        runtime.request_playlist_online_run(
            PlaylistItem::Playlist(playlist.id),
            OnlineRunRequest::Single(OnlineCapability::Lyrics),
        ),
        RunDecision::SchedulerUnavailable
    );

    // Folders are never a valid target for the per-track-set
    // actions.
    let phantom_folder = sustain_domain::PlaylistFolderId::new(1).expect("non-zero");
    assert_eq!(
        runtime.request_playlist_online_run(
            PlaylistItem::Folder(phantom_folder),
            OnlineRunRequest::Single(OnlineCapability::Artwork),
        ),
        RunDecision::TargetEmpty
    );

    // Track-scoped path: `All` bypasses the deny check entirely
    // and resolves to TargetEmpty for an empty Vec.
    assert_eq!(
        runtime.request_tracks_analysis_run(Vec::new(), AnalysisRunRequest::All),
        RunDecision::TargetEmpty
    );
    assert_eq!(
        runtime.request_tracks_online_run(Vec::new(), OnlineRunRequest::All),
        RunDecision::TargetEmpty
    );
    // A Single request with the matching global toggle on stops
    // at the deny check before the emptiness check fires: deny
    // is a stronger signal ("the work is already being done") than
    // "no targets". Same precedence as the playlist-scoped path.
    assert_eq!(
        runtime.request_tracks_analysis_run(
            Vec::new(),
            AnalysisRunRequest::Single(AnalysisCapability::Key),
        ),
        RunDecision::DeniedBackgroundEnabled
    );
}

#[test]
fn request_run_skips_tracks_whose_capability_is_already_cached() {
    // A re-run of BPM analysis on a track that already has BPM
    // recorded must NOT queue the track. The scheduler is never
    // started in this test — if the filter were skipped, the
    // dispatch would surface SchedulerUnavailable. AlreadyComplete
    // proves the filter caught the work before the scheduler
    // would have run. (Online retrieval is deliberately a force
    // path with no such runtime-level pre-filter — see
    // `online_run_is_a_force_path_that_does_not_pre_filter`.)
    use sustain_library_store::{AnalysisCapabilities, AnalysisContext};

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let track = Track {
        id: track_id(1),
        location: track_location("t.flac"),
        metadata: TrackMetadata::default(),
        rating: Rating::unrated(),
        checked: true,
        statistics: PlayStatistics::default(),
        file_size_bytes: None,
        has_embedded_artwork: None,
        file_modified_at: None,
    };
    store.save_track(track.clone()).expect("save");

    // Stamp BPM analysis and lyrics retrieval as already complete
    // at the current versions used by the runtime.
    let empty_analysis = sustain_domain::TrackAnalysis {
        bpm: None,
        key: None,
        beat_grid: None,
        waveform_preview: sustain_domain::WaveformSegments::empty(),
        waveform_detail: sustain_domain::WaveformSegments::empty(),
        acoustics: None,
    };
    store
        .record_analysis(
            track.id,
            &empty_analysis,
            AnalysisCapabilities {
                bpm: true,
                key: false,
                audio: false,
            },
            AnalysisContext {
                now_unix: 100,
                versions: sustain_analysis::ANALYZER_VERSIONS,
            },
        )
        .expect("record bpm");

    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");

    // BPM is cached -> AlreadyComplete, no SchedulerUnavailable.
    assert_eq!(
        runtime.request_tracks_analysis_run(
            vec![track.id],
            AnalysisRunRequest::Single(AnalysisCapability::Bpm),
        ),
        RunDecision::AlreadyComplete
    );
    // Key has never been analyzed -> filter passes, scheduler
    // check then fires.
    assert_eq!(
        runtime.request_tracks_analysis_run(
            vec![track.id],
            AnalysisRunRequest::Single(AnalysisCapability::Key),
        ),
        RunDecision::SchedulerUnavailable
    );
    // `All` finds at least one missing capability (key, audio)
    // -> filter passes the track through.
    assert_eq!(
        runtime.request_tracks_analysis_run(vec![track.id], AnalysisRunRequest::All),
        RunDecision::SchedulerUnavailable
    );
}

#[test]
fn online_run_is_a_force_path_that_does_not_pre_filter() {
    // Manual retrieval ignores the attempt stamp: a track whose
    // lyrics were already attempted (with the background toggle on)
    // must NOT short-circuit to AlreadyComplete the way analysis
    // does. With no scheduler started the runtime reaches the
    // dispatch and surfaces SchedulerUnavailable, proving both the
    // runtime-level pre-filter and the background-enabled deny are
    // gone (issue #61). Skipping already-satisfied tracks is the
    // scheduler's missing-only job, covered by the online_scheduler
    // tests.
    use sustain_library_store::{OnlineCapabilities, OnlineContext};

    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let track = Track {
        id: track_id(1),
        location: track_location("t.flac"),
        metadata: TrackMetadata::default(),
        rating: Rating::unrated(),
        checked: true,
        statistics: PlayStatistics::default(),
        file_size_bytes: None,
        has_embedded_artwork: None,
        file_modified_at: None,
    };
    store.save_track(track.clone()).expect("save");
    store
        .record_online_attempt(
            track.id,
            OnlineCapabilities {
                artwork: false,
                tags: false,
                lyrics: true,
            },
            OnlineContext {
                now_unix: 100,
                provider_version: super::ONLINE_PROVIDER_VERSION,
            },
        )
        .expect("record lyrics attempt");

    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");
    // Turn the lyrics background sweep on; the force path ignores it.
    let mut settings = runtime.settings().clone();
    settings.online.lyrics = true;
    runtime
        .handle_command(ApplicationCommand::UpdateSettings(settings))
        .expect("apply settings");

    assert_eq!(
        runtime.request_tracks_online_run(
            vec![track.id],
            OnlineRunRequest::Single(OnlineCapability::Lyrics),
        ),
        RunDecision::SchedulerUnavailable
    );
}

/// Counts the two read paths whose amplification #95 fixed.
#[derive(Default)]
struct StoreCallCounts {
    track: std::sync::atomic::AtomicUsize,
    tracks: std::sync::atomic::AtomicUsize,
    track_column_layout_loads: std::sync::atomic::AtomicUsize,
    statistics_updates: std::sync::atomic::AtomicUsize,
}

/// A transparent [`LibraryStore`] decorator that counts `track` and
/// `tracks` calls and delegates everything else to an inner
/// [`SqliteLibraryStore`]. It lets a test prove `apply_track_updated`
/// reloads a single row by keyed id rather than decoding the whole
/// library.
struct CallCountingLibraryStore {
    inner: SqliteLibraryStore,
    counts: Arc<StoreCallCounts>,
    statistics_failures_remaining: std::sync::atomic::AtomicUsize,
    tracks_failures_remaining: std::sync::atomic::AtomicUsize,
}

impl CallCountingLibraryStore {
    fn new(inner: SqliteLibraryStore, counts: Arc<StoreCallCounts>) -> Self {
        Self {
            inner,
            counts,
            statistics_failures_remaining: std::sync::atomic::AtomicUsize::new(0),
            tracks_failures_remaining: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Count a write of listening statistics, failing it while
    /// `statistics_failures_remaining` says so.
    fn count_statistics_write(&self) -> StoreResult<()> {
        self.counts
            .statistics_updates
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self
            .statistics_failures_remaining
            .fetch_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |remaining| remaining.checked_sub(1),
            )
            .is_ok()
        {
            return Err(StoreError::StoreUnavailable);
        }
        Ok(())
    }
}

impl LibraryStore for CallCountingLibraryStore {
    fn save_track(&self, track: Track) -> StoreResult<()> {
        self.inner.save_track(track)
    }

    fn save_converted_track(&self, track: Track, original: TrackId) -> StoreResult<()> {
        self.inner.save_converted_track(track, original)
    }

    fn reconcile_scanned_tracks(&self, tracks: &[Track]) -> StoreResult<()> {
        self.inner.reconcile_scanned_tracks(tracks)
    }

    fn update_track_location(
        &self,
        track_id: TrackId,
        location: &TrackLocation,
    ) -> StoreResult<()> {
        self.inner.update_track_location(track_id, location)
    }

    fn checked_library_root(&self) -> StoreResult<Option<std::path::PathBuf>> {
        self.inner.checked_library_root()
    }

    fn forget_checked_library_root(&self) -> StoreResult<()> {
        self.inner.forget_checked_library_root()
    }

    fn record_track_availability_check(
        &self,
        updates: &[(TrackId, TrackLocation)],
        checked_root: Option<&std::path::Path>,
    ) -> StoreResult<Vec<bool>> {
        self.inner
            .record_track_availability_check(updates, checked_root)
    }

    fn update_track_availability_if_path_matches(
        &self,
        track_id: TrackId,
        location: &TrackLocation,
    ) -> StoreResult<bool> {
        self.inner
            .update_track_availability_if_path_matches(track_id, location)
    }

    fn relocate_track_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        location: &TrackLocation,
        file_size_bytes: u64,
    ) -> StoreResult<()> {
        self.inner
            .relocate_track_and_enqueue_mirror(track_id, location, file_size_bytes)
    }

    fn replace_track_audio(
        &self,
        track_id: TrackId,
        location: &TrackLocation,
        audio_properties: sustain_library_store::TrackAudioProperties,
        file_size_bytes: u64,
        has_embedded_artwork: bool,
    ) -> StoreResult<()> {
        self.inner.replace_track_audio(
            track_id,
            location,
            audio_properties,
            file_size_bytes,
            has_embedded_artwork,
        )
    }

    fn set_tracks_checked(&self, ids: &[TrackId], checked: bool) -> StoreResult<()> {
        self.inner.set_tracks_checked(ids, checked)
    }
    fn update_track_rating(&self, track_id: TrackId, rating: Rating) -> StoreResult<()> {
        self.inner.update_track_rating(track_id, rating)
    }

    fn update_track_rating_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        rating: Rating,
    ) -> StoreResult<()> {
        self.inner
            .update_track_rating_and_enqueue_mirror(track_id, rating)
    }

    fn update_track_statistics(
        &self,
        track_id: TrackId,
        statistics: &PlayStatistics,
    ) -> StoreResult<()> {
        self.count_statistics_write()?;
        self.inner.update_track_statistics(track_id, statistics)
    }

    fn set_date_added(
        &self,
        track_ids: &[TrackId],
        date_added: std::time::SystemTime,
    ) -> StoreResult<()> {
        self.inner.set_date_added(track_ids, date_added)
    }

    fn record_listening(
        &self,
        track_id: TrackId,
        statistics: &PlayStatistics,
        event: &sustain_domain::ListeningEvent,
    ) -> StoreResult<()> {
        self.count_statistics_write()?;
        self.inner.record_listening(track_id, statistics, event)
    }

    fn listening_history(
        &self,
        scope: sustain_domain::ListeningHistoryScope,
    ) -> StoreResult<Vec<sustain_domain::ListeningEvent>> {
        self.inner.listening_history(scope)
    }

    fn play_times(&self) -> StoreResult<Vec<std::time::SystemTime>> {
        self.inner.play_times()
    }

    fn clear_listening_history(&self) -> StoreResult<()> {
        self.inner.clear_listening_history()
    }

    fn purge_listening_history(&self) -> StoreResult<()> {
        self.inner.purge_listening_history()
    }

    fn track_playback_options(
        &self,
    ) -> StoreResult<std::collections::HashMap<TrackId, sustain_domain::TrackPlaybackOptions>> {
        self.inner.track_playback_options()
    }

    fn save_track_playback_options(
        &self,
        options: &[(TrackId, sustain_domain::TrackPlaybackOptions)],
    ) -> StoreResult<()> {
        self.inner.save_track_playback_options(options)
    }

    fn apply_track_metadata_change(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
    ) -> StoreResult<()> {
        self.inner.apply_track_metadata_change(track_id, change)
    }

    fn apply_track_metadata_change_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
    ) -> StoreResult<()> {
        self.inner
            .apply_track_metadata_change_and_enqueue_mirror(track_id, change)
    }

    fn fill_missing_track_metadata(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
    ) -> StoreResult<()> {
        self.inner.fill_missing_track_metadata(track_id, change)
    }

    fn fill_missing_track_metadata_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
    ) -> StoreResult<bool> {
        self.inner
            .fill_missing_track_metadata_and_enqueue_mirror(track_id, change)
    }

    fn apply_track_metadata_change_and_location_and_enqueue_mirror(
        &self,
        track_id: TrackId,
        change: &MetadataChange,
        location: &TrackLocation,
    ) -> StoreResult<()> {
        self.inner
            .apply_track_metadata_change_and_location_and_enqueue_mirror(track_id, change, location)
    }

    fn delete_track(&self, track_id: TrackId) -> StoreResult<()> {
        self.inner.delete_track(track_id)
    }

    fn delete_tracks(&self, track_ids: &[TrackId]) -> StoreResult<()> {
        self.inner.delete_tracks(track_ids)
    }

    fn commit_duplicate_consolidation(&self, plan: &DuplicateConsolidationPlan) -> StoreResult<()> {
        self.inner.commit_duplicate_consolidation(plan)
    }

    fn track(&self, track_id: TrackId) -> StoreResult<Option<Track>> {
        self.counts
            .track
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.track(track_id)
    }

    fn track_id_at(&self, relative_path: &TrackRelativePath) -> StoreResult<Option<TrackId>> {
        self.inner.track_id_at(relative_path)
    }

    fn tracks(&self) -> StoreResult<Vec<Track>> {
        self.counts
            .tracks
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self
            .tracks_failures_remaining
            .fetch_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |remaining| remaining.checked_sub(1),
            )
            .is_ok()
        {
            return Err(StoreError::StoreUnavailable);
        }
        self.inner.tracks()
    }

    fn flush_durable(&self) -> StoreResult<()> {
        self.inner.flush_durable()
    }

    fn enqueue_tag_mirror_artwork(
        &self,
        track_id: TrackId,
        artwork: Option<&[u8]>,
    ) -> StoreResult<()> {
        self.inner.enqueue_tag_mirror_artwork(track_id, artwork)
    }

    fn enqueue_retrieved_tag_mirror_artwork(
        &self,
        track_id: TrackId,
        bytes: &[u8],
    ) -> StoreResult<bool> {
        self.inner
            .enqueue_retrieved_tag_mirror_artwork(track_id, bytes)
    }

    fn tag_mirrors_due(&self, now_unix: i64, limit: usize) -> StoreResult<Vec<PendingTagMirror>> {
        self.inner.tag_mirrors_due(now_unix, limit)
    }

    fn next_tag_mirror_attempt_at(&self) -> StoreResult<Option<i64>> {
        self.inner.next_tag_mirror_attempt_at()
    }

    fn complete_tag_mirror(&self, track_id: TrackId, generation: u64) -> StoreResult<bool> {
        self.inner.complete_tag_mirror(track_id, generation)
    }

    fn record_tag_mirror_failure(
        &self,
        track_id: TrackId,
        generation: u64,
        next_attempt_at_unix: i64,
        error: &str,
    ) -> StoreResult<bool> {
        self.inner
            .record_tag_mirror_failure(track_id, generation, next_attempt_at_unix, error)
    }

    fn read_tag_mirror_artwork(&self, artwork: &StoredTagMirrorArtwork) -> StoreResult<Vec<u8>> {
        self.inner.read_tag_mirror_artwork(artwork)
    }

    fn garbage_collect_tag_mirror_artwork(&self) -> StoreResult<()> {
        self.inner.garbage_collect_tag_mirror_artwork()
    }

    fn save_playlist(&self, playlist: Playlist) -> StoreResult<()> {
        self.inner.save_playlist(playlist)
    }

    fn playlist(&self, playlist_id: PlaylistId) -> StoreResult<Option<Playlist>> {
        self.inner.playlist(playlist_id)
    }

    fn playlists(&self) -> StoreResult<Vec<Playlist>> {
        self.inner.playlists()
    }

    fn delete_playlist(&self, playlist_id: PlaylistId) -> StoreResult<()> {
        self.inner.delete_playlist(playlist_id)
    }

    fn save_playlist_folder(&self, folder: PlaylistFolder) -> StoreResult<()> {
        self.inner.save_playlist_folder(folder)
    }

    fn playlist_folder(&self, folder_id: PlaylistFolderId) -> StoreResult<Option<PlaylistFolder>> {
        self.inner.playlist_folder(folder_id)
    }

    fn playlist_folders(&self) -> StoreResult<Vec<PlaylistFolder>> {
        self.inner.playlist_folders()
    }

    fn delete_playlist_folder(&self, folder_id: PlaylistFolderId) -> StoreResult<()> {
        self.inner.delete_playlist_folder(folder_id)
    }

    fn save_smart_playlist(&self, smart_playlist: SmartPlaylist) -> StoreResult<()> {
        self.inner.save_smart_playlist(smart_playlist)
    }

    fn smart_playlist(
        &self,
        smart_playlist_id: SmartPlaylistId,
    ) -> StoreResult<Option<SmartPlaylist>> {
        self.inner.smart_playlist(smart_playlist_id)
    }

    fn smart_playlists(&self) -> StoreResult<Vec<SmartPlaylist>> {
        self.inner.smart_playlists()
    }

    fn delete_smart_playlist(&self, smart_playlist_id: SmartPlaylistId) -> StoreResult<()> {
        self.inner.delete_smart_playlist(smart_playlist_id)
    }

    fn playlist_item_picture(&self, item: PlaylistItem) -> StoreResult<Option<Vec<u8>>> {
        self.inner.playlist_item_picture(item)
    }

    fn set_playlist_item_picture(
        &self,
        item: PlaylistItem,
        picture: Option<&[u8]>,
    ) -> StoreResult<()> {
        self.inner.set_playlist_item_picture(item, picture)
    }

    fn load_track_column_layout(
        &self,
        scope: TrackColumnLayoutScope,
    ) -> StoreResult<Option<TrackColumnLayout>> {
        self.counts
            .track_column_layout_loads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner.load_track_column_layout(scope)
    }

    fn save_track_column_layout(
        &self,
        scope: TrackColumnLayoutScope,
        layout: &TrackColumnLayout,
    ) -> StoreResult<()> {
        self.inner.save_track_column_layout(scope, layout)
    }

    fn delete_track_column_layout(&self, scope: TrackColumnLayoutScope) -> StoreResult<()> {
        self.inner.delete_track_column_layout(scope)
    }

    fn record_analysis(
        &self,
        track_id: TrackId,
        analysis: &TrackAnalysis,
        capabilities: AnalysisCapabilities,
        context: AnalysisContext,
    ) -> StoreResult<()> {
        self.inner
            .record_analysis(track_id, analysis, capabilities, context)
    }

    fn record_analysis_attempt_failure(
        &self,
        track_id: TrackId,
        capabilities: AnalysisCapabilities,
        context: AnalysisContext,
    ) -> StoreResult<()> {
        self.inner
            .record_analysis_attempt_failure(track_id, capabilities, context)
    }

    fn tracks_needing_analysis(
        &self,
        capabilities: AnalysisCapabilities,
        versions: AnalyzerVersions,
        limit: usize,
    ) -> StoreResult<Vec<AnalysisDue>> {
        self.inner
            .tracks_needing_analysis(capabilities, versions, limit)
    }

    fn filter_tracks_needing_analysis(
        &self,
        track_ids: &[TrackId],
        capabilities: AnalysisCapabilities,
        versions: AnalyzerVersions,
    ) -> StoreResult<Vec<AnalysisDue>> {
        self.inner
            .filter_tracks_needing_analysis(track_ids, capabilities, versions)
    }

    fn load_waveform(&self, track_id: TrackId) -> StoreResult<Option<StoredWaveform>> {
        self.inner.load_waveform(track_id)
    }

    fn load_waveform_preview(
        &self,
        track_id: TrackId,
    ) -> StoreResult<Option<sustain_library_store::WaveformSegments>> {
        self.inner.load_waveform_preview(track_id)
    }

    fn waveform_versions(
        &self,
    ) -> StoreResult<std::collections::HashMap<TrackId, sustain_library_store::WaveformVersion>>
    {
        self.inner.waveform_versions()
    }

    fn load_beat_grid(&self, track_id: TrackId) -> StoreResult<Option<sustain_domain::BeatGrid>> {
        self.inner.load_beat_grid(track_id)
    }

    fn load_beat_grids(
        &self,
        track_ids: &[TrackId],
    ) -> StoreResult<std::collections::HashMap<TrackId, sustain_domain::BeatGrid>> {
        self.inner.load_beat_grids(track_ids)
    }

    fn load_all_acoustics(
        &self,
        versions: sustain_domain::AnalyzerVersions,
    ) -> StoreResult<Vec<(TrackId, AcousticFeatures)>> {
        self.inner.load_all_acoustics(versions)
    }

    fn record_synced_lyrics(
        &self,
        track_id: TrackId,
        lyrics: &SyncedLyrics,
        source: &str,
    ) -> StoreResult<()> {
        self.inner.record_synced_lyrics(track_id, lyrics, source)
    }

    fn load_synced_lyrics(&self, track_id: TrackId) -> StoreResult<Option<StoredSyncedLyrics>> {
        self.inner.load_synced_lyrics(track_id)
    }

    fn clear_synced_lyrics(&self, track_id: TrackId) -> StoreResult<()> {
        self.inner.clear_synced_lyrics(track_id)
    }

    fn record_online_attempt(
        &self,
        track_id: TrackId,
        capabilities: OnlineCapabilities,
        context: OnlineContext,
    ) -> StoreResult<()> {
        self.inner
            .record_online_attempt(track_id, capabilities, context)
    }

    fn tracks_needing_online(
        &self,
        capabilities: OnlineCapabilities,
        provider_version: u32,
        limit: usize,
    ) -> StoreResult<Vec<TrackId>> {
        self.inner
            .tracks_needing_online(capabilities, provider_version, limit)
    }

    fn filter_tracks_needing_online(
        &self,
        track_ids: &[TrackId],
        capabilities: OnlineCapabilities,
        provider_version: u32,
    ) -> StoreResult<Vec<TrackId>> {
        self.inner
            .filter_tracks_needing_online(track_ids, capabilities, provider_version)
    }

    fn save_smart_shuffle_index(&self, index: &StoredSmartShuffleIndex) -> StoreResult<()> {
        self.inner.save_smart_shuffle_index(index)
    }

    fn load_smart_shuffle_index(&self) -> StoreResult<Option<StoredSmartShuffleIndex>> {
        self.inner.load_smart_shuffle_index()
    }

    fn clear_smart_shuffle_index(&self) -> StoreResult<()> {
        self.inner.clear_smart_shuffle_index()
    }

    fn source_fingerprint(&self, track_id: TrackId) -> StoreResult<Option<SourceFingerprint>> {
        self.inner.source_fingerprint(track_id)
    }

    fn save_source_fingerprint(
        &self,
        track_id: TrackId,
        fingerprint: &SourceFingerprint,
    ) -> StoreResult<()> {
        self.inner.save_source_fingerprint(track_id, fingerprint)
    }

    fn invalidate_source_fingerprint(&self, track_id: TrackId) -> StoreResult<()> {
        self.inner.invalidate_source_fingerprint(track_id)
    }

    fn save_sync_device(&self, device: &SyncDevice) -> StoreResult<()> {
        self.inner.save_sync_device(device)
    }

    fn sync_device(&self, id: &SyncDeviceId) -> StoreResult<Option<SyncDevice>> {
        self.inner.sync_device(id)
    }

    fn sync_devices(&self) -> StoreResult<Vec<SyncDevice>> {
        self.inner.sync_devices()
    }

    fn delete_sync_device(&self, id: &SyncDeviceId) -> StoreResult<()> {
        self.inner.delete_sync_device(id)
    }

    fn save_device_selection(
        &self,
        id: &SyncDeviceId,
        selection: &[PlaylistItem],
    ) -> StoreResult<()> {
        self.inner.save_device_selection(id, selection)
    }

    fn device_selection(&self, id: &SyncDeviceId) -> StoreResult<Vec<PlaylistItem>> {
        self.inner.device_selection(id)
    }

    fn save_device_artist_selection(
        &self,
        id: &SyncDeviceId,
        artists: &[String],
    ) -> StoreResult<()> {
        self.inner.save_device_artist_selection(id, artists)
    }

    fn device_artist_selection(&self, id: &SyncDeviceId) -> StoreResult<Vec<String>> {
        self.inner.device_artist_selection(id)
    }

    fn save_device_manifest(
        &self,
        id: &SyncDeviceId,
        entries: &[SyncManifestEntry],
    ) -> StoreResult<()> {
        self.inner.save_device_manifest(id, entries)
    }

    fn record_device_manifest_entry(
        &self,
        id: &SyncDeviceId,
        entry: &SyncManifestEntry,
    ) -> StoreResult<()> {
        self.inner.record_device_manifest_entry(id, entry)
    }

    fn forget_device_manifest_entry(
        &self,
        id: &SyncDeviceId,
        path: &DeviceRelativePath,
    ) -> StoreResult<()> {
        self.inner.forget_device_manifest_entry(id, path)
    }

    fn device_manifest(&self, id: &SyncDeviceId) -> StoreResult<Vec<SyncManifestEntry>> {
        self.inner.device_manifest(id)
    }

    fn save_device_playlist_files(
        &self,
        id: &SyncDeviceId,
        paths: &[DeviceRelativePath],
    ) -> StoreResult<()> {
        self.inner.save_device_playlist_files(id, paths)
    }

    fn device_playlist_files(&self, id: &SyncDeviceId) -> StoreResult<Vec<DeviceRelativePath>> {
        self.inner.device_playlist_files(id)
    }
    fn save_device_catalogue(
        &self,
        id: &SyncDeviceId,
        record: &CatalogueRecord,
    ) -> StoreResult<()> {
        self.inner.save_device_catalogue(id, record)
    }

    fn device_catalogue(&self, id: &SyncDeviceId) -> StoreResult<CatalogueRecord> {
        self.inner.device_catalogue(id)
    }
}

#[test]
fn smart_shuffle_rebuild_request_does_not_block_the_caller_on_store_reads() {
    use std::time::{Duration, Instant};

    use crate::test_store::FaultyStore;

    // A track is hydrated into the runtime with the store responding
    // instantly, so `library_tracks` is populated and the in-memory
    // emptiness guard passes.
    let faulty = Arc::new(FaultyStore::new(Arc::new(
        SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"),
    )));
    faulty
        .save_track(test_track(track_id(1), "alpha.flac"))
        .expect("seed track");
    let store: Arc<dyn LibraryStore> = faulty.clone();
    let mut runtime = ApplicationRuntime::new()
        .with_library_services(store, Arc::new(TestMetadataService))
        .expect("library services initialize");
    assert_eq!(runtime.library_tracks().len(), 1);

    // Now make the bulk reads the rebuild needs (tracks + acoustics)
    // expensive. Before #93 these ran on the calling thread; the request
    // must now return promptly because that work moved to the worker.
    faulty.set_read_delay(Duration::from_millis(400));

    let start = Instant::now();
    let scheduled = runtime.request_smart_shuffle_rebuild();
    let elapsed = start.elapsed();

    assert!(scheduled, "a non-empty library schedules a rebuild");
    assert!(
        elapsed < Duration::from_millis(100),
        "request must not block on the store reads (took {elapsed:?}); they belong on the worker"
    );
}

#[test]
fn the_library_task_observer_fires_when_a_task_starts_and_when_it_ends() {
    use crate::library_task::LibraryTaskKind;

    let mut runtime = ApplicationRuntime::new();
    let fired = std::rc::Rc::new(std::cell::Cell::new(0));
    let fired_for_observer = fired.clone();
    runtime.set_library_task_observer(Box::new(move || {
        fired_for_observer.set(fired_for_observer.get() + 1);
    }));

    runtime
        .start_library_task(
            LibraryTaskKind::Scan,
            NotificationCategory::LibraryScan,
            "Scanning".to_owned(),
            None,
        )
        .expect("the slot is free");
    assert_eq!(fired.get(), 1);

    // A refused start and a finish for a task that is not running leave
    // the status unchanged, so they do not fire.
    assert!(
        runtime
            .start_library_task(
                LibraryTaskKind::Import,
                NotificationCategory::LibraryScan,
                "Importing".to_owned(),
                None,
            )
            .is_err()
    );
    runtime.finish_library_task(LibraryTaskKind::Import);
    assert_eq!(fired.get(), 1);

    runtime.finish_library_task(LibraryTaskKind::Scan);
    assert_eq!(fired.get(), 2);
    assert!(!runtime.background_task_status().is_running());

    runtime.clear_library_task_observer();
    runtime
        .start_library_task(
            LibraryTaskKind::Scan,
            NotificationCategory::LibraryScan,
            "Scanning".to_owned(),
            None,
        )
        .expect("the slot is free");
    assert_eq!(fired.get(), 2);
}

#[test]
fn an_import_outcome_offers_the_files_it_left_out() {
    let mut runtime = ApplicationRuntime::new();
    let left_out = crate::ImportFailure {
        path: PathBuf::from("/music/broken.flac"),
        reason: crate::ImportFailureReason::Unreadable,
    };

    runtime.apply_library_import_result(super::LibraryImportResult {
        tracks: Vec::new(),
        summary: crate::LibraryImportSummary {
            discovered_files: 1,
            failed_files: 1,
            cancelled: true,
            ..crate::LibraryImportSummary::default()
        },
        failures: vec![left_out.clone()],
    });
    runtime.apply_library_import_result(super::LibraryImportResult {
        tracks: Vec::new(),
        summary: crate::LibraryImportSummary::default(),
        failures: Vec::new(),
    });

    let queue = runtime.notifications().ephemeral_queue();
    assert_eq!(
        queue[0].action,
        Some(crate::NotificationAction::ShowImportFailures(
            crate::ImportFailureReport {
                failures: [left_out].into(),
                import_finished: false,
            }
        ))
    );
    assert_eq!(queue[1].action, None, "nothing was left out");
}

#[test]
fn a_library_root_that_is_not_a_folder_is_refused_and_marks_nothing_missing() {
    let root = unique_test_directory();
    std::fs::create_dir_all(&root).expect("create library root");
    std::fs::write(root.join("present.flac"), b"audio").expect("write present file");
    let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store"));
    let present_id = track_id(101);
    assert_eq!(
        store.save_track(test_track(present_id, "present.flac")),
        Ok(())
    );
    let mut runtime = ApplicationRuntime::with_settings_store(Box::new(TestSettingsStore::new(
        UserSettings::with_library_path(Some(root.clone())),
    )))
    .expect("load settings")
    .with_library_services(store.clone(), Arc::new(TestMetadataService))
    .expect("library services initialize");

    let half_typed = root.join("does-not-exist");
    assert_eq!(
        runtime.handle_command(ApplicationCommand::UpdateSettings(
            UserSettings::with_library_path(Some(half_typed))
        )),
        Err(ApplicationRuntimeError::LibraryPathNotAFolder)
    );

    assert_eq!(runtime.settings().library.path, Some(root.clone()));
    assert!(!runtime.library_tracks()[0].location.is_missing());
    let stored = store
        .track(present_id)
        .expect("reload the track")
        .expect("the track row exists");
    assert!(!stored.location.is_missing());
    std::fs::remove_dir_all(root).expect("remove test library");
}
