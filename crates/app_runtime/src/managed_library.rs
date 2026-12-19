// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Managed-library entry points: the [`ApplicationRuntime`] methods that drive
//! import and consolidation, plus the metadata-edit retarget path. The heavy
//! lifting lives in the submodules — `import` (adding files), `consolidation`
//! (relocating to the canonical layout), `journal` (crash recovery), and
//! `file_ops` (verified copies and no-overwrite moves).

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
};

use sustain_domain::{
    FieldChange, LibraryManagementMode, MetadataChange, Track, TrackId, TrackRelativePath,
};
use sustain_library_store::StoreResult;
use sustain_metadata::hash_file_content;

use crate::{
    ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult, ImportFailureReport,
    LibraryConsolidationResult, LibraryConsolidationTask, LibraryImportFiles, LibraryImportResult,
    LibraryImportTask, NotificationAction, NotificationCategory, NotificationSeverity,
    library_task::LibraryTaskKind, notifications,
};

mod capabilities;
mod consolidation;
pub(crate) mod file_ops;
mod import;
mod journal;

pub use capabilities::ManagedLibraryFilesystemError;
pub(crate) use consolidation::run_library_consolidation_task;
pub use import::{run_library_import_task, run_library_import_task_with_progress};
pub(crate) use journal::recover_library_consolidation_journal;

pub(crate) use capabilities::ManagedLibraryFilesystemValidator;
use consolidation::{plan_managed_missing_track_relocation, plan_managed_track_retarget};
pub(crate) use file_ops::prune_empty_ancestor_directories_for_sources;
use file_ops::{
    copy_file_verified, move_file_without_copy_or_overwrite_matching_capability,
    remove_copied_files, rollback_file_move,
};
use journal::open_consolidation_recovery_source;
use journal::{remove_consolidation_journal_if_present, write_consolidation_journal};

impl ApplicationRuntime {
    pub(super) fn add_external_library_items(
        &mut self,
        paths: Vec<PathBuf>,
    ) -> ApplicationRuntimeResult<()> {
        let task = self.prepare_library_import(paths)?;
        match run_library_import_task(task) {
            Ok(result) => {
                self.apply_library_import_result(result);
                Ok(())
            }
            Err(error) => {
                self.fail_library_import(error.clone());
                Err(error)
            }
        }
    }

    pub fn prepare_library_import(
        &mut self,
        paths: Vec<PathBuf>,
    ) -> ApplicationRuntimeResult<LibraryImportTask> {
        self.ensure_no_conflicting_library_mutation()?;
        if self.settings.library.management_mode == LibraryManagementMode::CopyAddedFilesIntoLibrary
        {
            self.ensure_managed_library_filesystem_supported()?;
        }

        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let metadata_service = self
            .metadata_service
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;

        let cancellation_requested = Arc::new(AtomicBool::new(false));
        self.start_library_task(
            LibraryTaskKind::Import,
            NotificationCategory::LibraryImport,
            notifications::library_import_running_text(),
            Some(cancellation_requested.clone()),
        )?;

        Ok(LibraryImportTask {
            paths,
            library_folder: self.settings.library.path.clone(),
            library_root: self.library_root.clone(),
            management_mode: self.settings.library.management_mode,
            existing_tracks: self.library_tracks.clone(),
            library_store,
            metadata_service,
            managed_library_filesystem_validator: self.managed_library_filesystem_validator.clone(),
            cancellation_requested,
        })
    }

    /// The files adding `paths` to the library would consider, found as
    /// [`run_library_import_task`] finds them, without adding anything.
    pub fn library_import_files(
        &self,
        paths: Vec<PathBuf>,
    ) -> ApplicationRuntimeResult<LibraryImportFiles> {
        let management_mode = self.settings.library.management_mode;
        let library_path = match management_mode {
            LibraryManagementMode::CopyAddedFilesIntoLibrary => self.library_root.as_deref(),
            LibraryManagementMode::ReferenceFilesInPlace => self.settings.library.path.as_deref(),
        }
        .ok_or(ApplicationRuntimeError::LibraryPathUnavailable)?;
        Ok(import::discover_import_files(
            paths,
            management_mode,
            library_path,
            &self.library_tracks,
            &AtomicBool::new(false),
        )
        .into())
    }

    /// Publishes the import's tracks and reports its outcome. The files
    /// it left out are offered from the outcome notification, for the
    /// user to list.
    pub fn apply_library_import_result(&mut self, result: LibraryImportResult) {
        let LibraryImportResult {
            tracks,
            summary,
            failures,
        } = result;
        self.last_library_import_summary = Some(summary.clone());
        self.insert_library_tracks(tracks);
        self.refresh_playback_queue_track_ids();
        self.wake_background_sweeps();
        self.finish_library_task(LibraryTaskKind::Import);
        let body = notifications::library_import_outcome_text(&summary);
        if failures.is_empty() {
            self.push_ephemeral_notification(
                NotificationCategory::LibraryImport,
                NotificationSeverity::Info,
                body,
            );
        } else {
            self.push_actionable_ephemeral_notification(
                NotificationCategory::LibraryImport,
                NotificationSeverity::Info,
                body,
                NotificationAction::ShowImportFailures(ImportFailureReport {
                    failures: failures.into(),
                    import_finished: !summary.cancelled && !summary.stopped_on_error,
                }),
            );
        }
    }

    pub fn update_library_import_progress(&mut self, processed_files: usize, total_files: usize) {
        self.update_library_task_progress(
            LibraryTaskKind::Import,
            notifications::library_import_progress_text(processed_files, total_files),
        );
    }

    pub fn fail_library_import(&mut self, error: ApplicationRuntimeError) {
        self.finish_library_task(LibraryTaskKind::Import);
        if !self.report_managed_library_filesystem_error(&error) {
            self.push_ephemeral_notification(
                NotificationCategory::LibraryImport,
                NotificationSeverity::Error,
                notifications::runtime_error_text(&error),
            );
        }
    }

    /// Serialize planning and moves with atomic tag replacements on the same files.
    pub fn start_library_consolidation(
        &mut self,
    ) -> ApplicationRuntimeResult<
        async_channel::Receiver<ApplicationRuntimeResult<LibraryConsolidationResult>>,
    > {
        let task = self.prepare_library_consolidation()?;
        let Some(writer) = self.metadata_writer() else {
            self.finish_library_task(LibraryTaskKind::Organize);
            return Err(ApplicationRuntimeError::LibraryServicesUnavailable);
        };
        let (tx, rx) = async_channel::bounded(1);
        writer.organize(task, tx);
        Ok(rx)
    }

    pub(crate) fn prepare_library_consolidation(
        &mut self,
    ) -> ApplicationRuntimeResult<LibraryConsolidationTask> {
        self.ensure_no_conflicting_library_mutation()?;
        if self.settings.library.management_mode != LibraryManagementMode::CopyAddedFilesIntoLibrary
        {
            return Err(ApplicationRuntimeError::LibraryConsolidationFailed);
        }
        self.ensure_managed_library_filesystem_supported()?;

        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let cancellation_requested = Arc::new(AtomicBool::new(false));
        self.start_library_task(
            LibraryTaskKind::Organize,
            NotificationCategory::LibraryConsolidation,
            notifications::library_consolidation_running_text(),
            Some(cancellation_requested.clone()),
        )?;

        Ok(LibraryConsolidationTask {
            library_root: self.library_root.clone(),
            existing_tracks: self.library_tracks.clone(),
            library_store,
            managed_library_filesystem_validator: self.managed_library_filesystem_validator.clone(),
            cancellation_requested,
        })
    }

    pub fn apply_library_consolidation_result(&mut self, result: LibraryConsolidationResult) {
        let summary = result.summary;
        self.last_library_consolidation_summary = Some(summary.clone());
        // `result.tracks` carries the relocated tracks and the planner's
        // availability corrections; adopting them publishes both. A track
        // that is available again may be owed background work.
        let restores_availability = result.tracks.iter().any(|track| {
            !track.location.is_missing()
                && self
                    .library_track(track.id)
                    .is_some_and(|current| current.location.is_missing())
        });
        self.adopt_library_track_locations(result.tracks);
        self.refresh_playback_queue_track_ids();
        if restores_availability {
            self.wake_background_sweeps();
        }
        self.finish_library_task(LibraryTaskKind::Organize);
        // An auto-resume that found nothing to move and nothing
        // missing is silenced by the auto-dismiss timer just like any
        // ephemeral — no special "boring success" branch needed.
        self.push_ephemeral_notification(
            NotificationCategory::LibraryConsolidation,
            if summary.empty_directory_cleanup_failed {
                NotificationSeverity::Warning
            } else {
                NotificationSeverity::Info
            },
            notifications::library_consolidation_outcome_text(&summary),
        );
    }

    pub fn fail_library_consolidation(&mut self, error: ApplicationRuntimeError) {
        self.finish_library_task(LibraryTaskKind::Organize);
        if !self.report_managed_library_filesystem_error(&error) {
            self.push_ephemeral_notification(
                NotificationCategory::LibraryConsolidation,
                NotificationSeverity::Error,
                notifications::runtime_error_text(&error),
            );
        }
    }

    pub(crate) fn ensure_managed_library_filesystem_supported(
        &mut self,
    ) -> ApplicationRuntimeResult<()> {
        let library_path = self
            .library_root()
            .ok_or(ApplicationRuntimeError::LibraryPathUnavailable)?
            .to_path_buf();
        self.ensure_managed_library_filesystem_supported_at(&library_path)
    }

    pub(crate) fn ensure_managed_library_filesystem_supported_at(
        &mut self,
        library_path: &Path,
    ) -> ApplicationRuntimeResult<()> {
        match self
            .managed_library_filesystem_validator
            .validate(library_path)
        {
            Ok(()) => {
                self.dismiss_managed_library_filesystem_warning();
                Ok(())
            }
            Err(error) => {
                let error = ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported(error);
                self.report_managed_library_filesystem_error(&error);
                Err(error)
            }
        }
    }

    pub(crate) fn report_managed_library_filesystem_error(
        &mut self,
        error: &ApplicationRuntimeError,
    ) -> bool {
        let ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported(error) = error else {
            return false;
        };
        let body = error.user_message();
        if let Some(id) = self.managed_library_filesystem_notification_id {
            self.update_notification_body(id, body);
        } else {
            let id = self.push_persistent_notification(
                NotificationCategory::ManagedLibraryFilesystem,
                NotificationSeverity::Error,
                body,
                false,
            );
            self.managed_library_filesystem_notification_id = Some(id);
        }
        true
    }

    pub(crate) fn dismiss_managed_library_filesystem_warning(&mut self) {
        if let Some(id) = self.managed_library_filesystem_notification_id.take() {
            self.dismiss_notification(id);
        }
    }

    pub(crate) fn push_managed_library_cleanup_warning(&mut self) {
        self.push_ephemeral_notification(
            NotificationCategory::ManagedLibraryFilesystem,
            NotificationSeverity::Warning,
            notifications::managed_library_cleanup_failed_text(),
        );
    }
}

pub(super) fn metadata_change_affects_managed_path(change: &MetadataChange) -> bool {
    !matches!(change.title, FieldChange::Unchanged)
        || !matches!(change.artist, FieldChange::Unchanged)
        || !matches!(change.album, FieldChange::Unchanged)
        || !matches!(change.album_artist, FieldChange::Unchanged)
        || !matches!(change.composer, FieldChange::Unchanged)
        || !matches!(change.track_number, FieldChange::Unchanged)
        || !matches!(change.disc_number, FieldChange::Unchanged)
        || !matches!(change.disc_total, FieldChange::Unchanged)
        || !matches!(change.compilation, FieldChange::Unchanged)
}

/// Whether a library track other than `track_id` is stored at `path`.
pub(crate) fn held_by_another_track(
    library_store: &dyn sustain_library_store::LibraryStore,
    path: &TrackRelativePath,
    track_id: TrackId,
) -> ApplicationRuntimeResult<bool> {
    let holder = library_store
        .track_id_at(path)
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    Ok(holder.is_some_and(|holder| holder != track_id))
}

pub(crate) fn retarget_managed_metadata(
    library_path: &Path,
    library_store: &dyn sustain_library_store::LibraryStore,
    managed_library_filesystem_validator: &ManagedLibraryFilesystemValidator,
    track_id: TrackId,
    change: &MetadataChange,
) -> ApplicationRuntimeResult<ManagedMetadataRetargetOutcome> {
    retarget_managed_metadata_with_persist(
        library_path,
        library_store,
        managed_library_filesystem_validator,
        track_id,
        change,
        |updated_track| {
            library_store.apply_track_metadata_change_and_location_and_enqueue_mirror(
                updated_track.id,
                change,
                &updated_track.location,
            )
        },
    )
}

fn retarget_managed_metadata_with_persist(
    library_path: &Path,
    library_store: &dyn sustain_library_store::LibraryStore,
    managed_library_filesystem_validator: &ManagedLibraryFilesystemValidator,
    track_id: TrackId,
    change: &MetadataChange,
    persist_moved_track: impl FnOnce(&Track) -> StoreResult<()>,
) -> ApplicationRuntimeResult<ManagedMetadataRetargetOutcome> {
    let mut track = present_managed_track(
        library_path,
        library_store,
        managed_library_filesystem_validator,
        track_id,
    )?;
    track.metadata.apply_change(change);

    let plan = plan_managed_track_retarget(library_path, library_store, track)?;
    let Some(planned_move) = plan else {
        library_store
            .apply_track_metadata_change_and_enqueue_mirror(track_id, change)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        return Ok(ManagedMetadataRetargetOutcome::default());
    };
    move_planned_track(
        library_path,
        library_store,
        planned_move,
        persist_moved_track,
    )
}

/// Move `track_id`'s file to the place its library fields give it in an
/// organized library, when it is elsewhere and that place is free: a
/// track whose audio was replaced took a numbered name beside the
/// original, and the original's name is free once the original is gone.
pub(crate) fn move_managed_track_to_organized_place(
    library_path: &Path,
    library_store: &dyn sustain_library_store::LibraryStore,
    managed_library_filesystem_validator: &ManagedLibraryFilesystemValidator,
    track_id: TrackId,
) -> ApplicationRuntimeResult<()> {
    let track = present_managed_track(
        library_path,
        library_store,
        managed_library_filesystem_validator,
        track_id,
    )?;
    let Some(planned_move) = plan_managed_track_retarget(library_path, library_store, track)?
    else {
        return Ok(());
    };
    move_planned_track(library_path, library_store, planned_move, |moved_track| {
        library_store.update_track_location(moved_track.id, &moved_track.location)
    })
    .map(|_| ())
}

/// `track_id`, present in the managed library at `library_path`, once an
/// interrupted reorganization of it is recovered.
fn present_managed_track(
    library_path: &Path,
    library_store: &dyn sustain_library_store::LibraryStore,
    managed_library_filesystem_validator: &ManagedLibraryFilesystemValidator,
    track_id: TrackId,
) -> ApplicationRuntimeResult<Track> {
    managed_library_filesystem_validator
        .validate(library_path)
        .map_err(ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported)?;
    recover_library_consolidation_journal(
        library_path,
        library_store,
        managed_library_filesystem_validator,
    )?;
    let track = library_store
        .track(track_id)
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
        .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
    if track.location.is_missing() {
        return Err(ApplicationRuntimeError::TrackUnavailable);
    }
    Ok(track)
}

/// Move a track's file as `planned_move` says, under the consolidation
/// journal, and record its new place with `persist_moved_track`; the file
/// moves back when the record fails.
fn move_planned_track(
    library_path: &Path,
    library_store: &dyn sustain_library_store::LibraryStore,
    planned_move: consolidation::PlannedLibraryConsolidationMove,
    persist_moved_track: impl FnOnce(&Track) -> StoreResult<()>,
) -> ApplicationRuntimeResult<ManagedMetadataRetargetOutcome> {
    write_consolidation_journal(library_path, std::slice::from_ref(&planned_move))?;

    let source = open_consolidation_recovery_source(&planned_move)?;
    if move_file_without_copy_or_overwrite_matching_capability(
        &planned_move.source_path,
        &planned_move.destination_path,
        &source,
    )
    .is_err()
    {
        prune_empty_ancestor_directories_for_sources(
            library_path,
            std::slice::from_ref(&planned_move.destination_path),
        );
        return Err(ApplicationRuntimeError::LibraryConsolidationFailed);
    }

    let updated_track = planned_move.updated_track;
    if persist_moved_track(&updated_track).is_err() {
        rollback_file_move(&planned_move.source_path, &planned_move.destination_path).ok();
        prune_empty_ancestor_directories_for_sources(
            library_path,
            std::slice::from_ref(&planned_move.destination_path),
        );
        return Err(ApplicationRuntimeError::LibraryStoreFailed);
    }

    library_store
        .flush_durable()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    remove_consolidation_journal_if_present(library_path)?;
    let prune_outcome = prune_empty_ancestor_directories_for_sources(
        library_path,
        std::slice::from_ref(&planned_move.source_path),
    );
    Ok(ManagedMetadataRetargetOutcome {
        empty_directory_cleanup_failed: prune_outcome.failed,
    })
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ManagedMetadataRetargetOutcome {
    pub(crate) empty_directory_cleanup_failed: bool,
}

pub(crate) fn relocate_managed_missing_track(
    library_path: &Path,
    library_store: &dyn sustain_library_store::LibraryStore,
    managed_library_filesystem_validator: &ManagedLibraryFilesystemValidator,
    track_id: TrackId,
    replacement_path: &Path,
    replacement_file_size_bytes: u64,
) -> ApplicationRuntimeResult<ManagedMissingTrackRelocationOutcome> {
    managed_library_filesystem_validator
        .validate(library_path)
        .map_err(ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported)?;
    recover_library_consolidation_journal(
        library_path,
        library_store,
        managed_library_filesystem_validator,
    )?;

    let canonical_library_path = fs::canonicalize(library_path)
        .map_err(|_| ApplicationRuntimeError::TrackRelocationFailed)?;
    let track = library_store
        .track(track_id)
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
        .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
    if !track.location.is_missing() {
        return Err(ApplicationRuntimeError::TrackUnavailable);
    }

    let source_relative_path = replacement_path
        .strip_prefix(&canonical_library_path)
        .ok()
        .and_then(|relative| TrackRelativePath::new(relative.to_path_buf()));
    if let Some(relative_path) = &source_relative_path
        && held_by_another_track(library_store, relative_path, track_id)?
    {
        return Err(ApplicationRuntimeError::TrackReplacementAlreadyInLibrary);
    }

    let (updated_track, planned_move) = plan_managed_missing_track_relocation(
        &canonical_library_path,
        library_store,
        track,
        replacement_path,
        source_relative_path.as_ref(),
    )?;
    let destination_path = updated_track
        .location
        .absolute_path(&canonical_library_path);

    let empty_directory_cleanup_failed = if let Some(planned_move) = planned_move {
        write_consolidation_journal(&canonical_library_path, std::slice::from_ref(&planned_move))?;
        let source = open_consolidation_recovery_source(&planned_move)
            .map_err(|_| ApplicationRuntimeError::TrackRelocationFailed)?;
        if move_file_without_copy_or_overwrite_matching_capability(
            &planned_move.source_path,
            &planned_move.destination_path,
            &source,
        )
        .is_err()
        {
            prune_empty_ancestor_directories_for_sources(
                &canonical_library_path,
                std::slice::from_ref(&planned_move.destination_path),
            );
            return Err(ApplicationRuntimeError::TrackRelocationFailed);
        }
        if library_store
            .relocate_track_and_enqueue_mirror(
                track_id,
                &updated_track.location,
                replacement_file_size_bytes,
            )
            .is_err()
        {
            rollback_file_move(&planned_move.source_path, &planned_move.destination_path).ok();
            prune_empty_ancestor_directories_for_sources(
                &canonical_library_path,
                std::slice::from_ref(&planned_move.destination_path),
            );
            return Err(ApplicationRuntimeError::LibraryStoreFailed);
        }
        library_store
            .flush_durable()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        remove_consolidation_journal_if_present(&canonical_library_path)?;
        prune_empty_ancestor_directories_for_sources(
            &canonical_library_path,
            std::slice::from_ref(&planned_move.source_path),
        )
        .failed
    } else if source_relative_path.is_some() {
        library_store
            .relocate_track_and_enqueue_mirror(
                track_id,
                &updated_track.location,
                replacement_file_size_bytes,
            )
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        false
    } else {
        let content_hash = hash_file_content(replacement_path)
            .map_err(|_| ApplicationRuntimeError::TrackRelocationFailed)?;
        let copy = copy_file_verified(replacement_path, &destination_path, &content_hash)
            .map_err(|_| ApplicationRuntimeError::TrackRelocationFailed)?;
        if library_store
            .relocate_track_and_enqueue_mirror(
                track_id,
                &updated_track.location,
                replacement_file_size_bytes,
            )
            .is_err()
        {
            let _ = remove_copied_files(std::slice::from_ref(&copy));
            prune_empty_ancestor_directories_for_sources(
                &canonical_library_path,
                std::slice::from_ref(&destination_path),
            );
            return Err(ApplicationRuntimeError::LibraryStoreFailed);
        }
        false
    };

    Ok(ManagedMissingTrackRelocationOutcome {
        empty_directory_cleanup_failed,
    })
}

pub(crate) struct ManagedMissingTrackRelocationOutcome {
    pub(crate) empty_directory_cleanup_failed: bool,
}

impl ApplicationRuntime {
    /// Adopt the locations of `updated_tracks` into the library, leaving
    /// every other field as the library holds it.
    fn adopt_library_track_locations(&mut self, updated_tracks: Vec<Track>) {
        for updated_track in updated_tracks {
            if let Some(index) = self.library_track_index(updated_track.id) {
                let mut track = self.library_tracks[index].clone();
                track.location = updated_track.location;
                self.store_library_track(index, track);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    use sustain_domain::{
        FieldChange, MetadataChange, PlayStatistics, Rating, Track, TrackLocation, TrackMetadata,
        TrackRelativePath,
    };
    use sustain_library_store::{LibraryStore, SqliteLibraryStore, StoreError};

    use super::{
        ApplicationRuntimeError, ManagedLibraryFilesystemValidator,
        recover_library_consolidation_journal, retarget_managed_metadata_with_persist,
    };

    #[test]
    fn managed_metadata_retarget_rolls_back_file_move_when_store_commit_fails() {
        let root = unique_test_directory();
        let source_relative_path = relative_path("loose/song.flac");
        let source_path = source_relative_path.resolve(&root);
        fs::create_dir_all(source_path.parent().expect("source parent"))
            .expect("create source parent");
        fs::write(&source_path, b"audio").expect("write source");

        let store = SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store");
        let track = Track {
            id: track_id(1),
            location: TrackLocation::available(source_relative_path.clone()),
            metadata: TrackMetadata {
                title: Some("Old title".to_owned()),
                artist: Some("Artist".to_owned()),
                album: Some("Album".to_owned()),
                ..TrackMetadata::default()
            },
            rating: Rating::unrated(),
            checked: true,
            statistics: PlayStatistics::default(),
            file_size_bytes: None,
            has_embedded_artwork: None,
            file_modified_at: None,
        };
        store.save_track(track.clone()).expect("save track");

        let change = MetadataChange {
            title: FieldChange::Set("New title".to_owned()),
            ..MetadataChange::default()
        };
        let destination_path = RefCell::new(None);
        let validator = ManagedLibraryFilesystemValidator::default();
        let outcome = retarget_managed_metadata_with_persist(
            &root,
            &store,
            &validator,
            track.id,
            &change,
            |updated| {
                destination_path.replace(Some(updated.location.absolute_path(&root)));
                Err(StoreError::StoreUnavailable)
            },
        );

        assert_eq!(outcome, Err(ApplicationRuntimeError::LibraryStoreFailed));
        assert!(
            source_path.exists(),
            "rollback restores the original pathname"
        );
        assert!(
            !destination_path
                .borrow()
                .as_ref()
                .expect("planned destination")
                .exists(),
            "rollback removes the proposed canonical pathname"
        );
        assert!(
            !destination_path
                .borrow()
                .as_ref()
                .expect("planned destination")
                .parent()
                .expect("planned destination parent")
                .exists(),
            "rollback removes abandoned destination folders"
        );
        assert_eq!(store.track(track.id).expect("reload track"), Some(track));
        assert!(
            root.join(".sustain-consolidation-journal").exists(),
            "the retained journal lets restart recovery prove the final state"
        );
        assert!(store.tag_mirrors_due(0, 10).expect("outbox").is_empty());

        recover_library_consolidation_journal(&root, &store, &validator)
            .expect("recover retained journal");
        assert!(!root.join(".sustain-consolidation-journal").exists());
        fs::remove_dir_all(root).expect("remove fixture root");
    }

    fn track_id(value: i64) -> sustain_domain::TrackId {
        sustain_domain::TrackId::new(value).expect("positive track id")
    }

    fn relative_path(path: &str) -> TrackRelativePath {
        TrackRelativePath::new(path).expect("relative path")
    }

    fn unique_test_directory() -> PathBuf {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        std::env::temp_dir().join(format!(
            "sustain_managed_metadata_retarget_test_{}_{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ))
    }
}
