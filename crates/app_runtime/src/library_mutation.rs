// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use sustain_artwork::validate_encoded_artwork;
use sustain_domain::{
    LibraryManagementMode, MetadataChange, PlayableId, PlaybackCommand, Rating, TrackId,
    TrackLocation, TrackRelativePath,
};
use sustain_i18n::gettext;
use sustain_metadata::audio_format_from_path;

use crate::{
    ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult, ArtworkFetchResult,
    ManagedMetadataRetargetResult, MissingTrackRelocationResult,
    artwork_fetcher::{ArtworkFetchRequest, query_from_metadata},
    freedesktop_trash,
    managed_library::{
        file_ops::open_regular_file_if_present, held_by_another_track,
        metadata_change_affects_managed_path, prune_empty_ancestor_directories_for_sources,
        relocate_managed_missing_track, retarget_managed_metadata,
    },
};

impl ApplicationRuntime {
    pub(super) fn relocate_missing_track(
        &mut self,
        track_id: TrackId,
        replacement_path: &Path,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_conflicting_library_mutation()?;
        if !self
            .library_tracks
            .iter()
            .any(|track| track.id == track_id && track.location.is_missing())
        {
            return Err(ApplicationRuntimeError::TrackUnavailable);
        }
        if let Some(writer) = self.metadata_writer() {
            if !writer.relocate_missing_track(
                track_id,
                replacement_path.to_path_buf(),
                self.settings.library.management_mode,
            ) {
                return Err(ApplicationRuntimeError::LibraryServicesUnavailable);
            }
            self.register_pending_missing_track_relocation(track_id);
            return Ok(());
        }

        let library_path = self
            .library_root()
            .ok_or(ApplicationRuntimeError::LibraryPathUnavailable)?
            .to_path_buf();
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let outcome = relocate_missing_track_with_store(
            &library_path,
            self.settings.library.management_mode,
            library_store.as_ref(),
            &self.managed_library_filesystem_validator,
            track_id,
            replacement_path,
        )?;
        self.apply_missing_track_relocation(track_id, outcome.empty_directory_cleanup_failed);
        Ok(())
    }

    pub(crate) fn apply_missing_track_relocation_result(
        &mut self,
        result: MissingTrackRelocationResult,
    ) {
        self.finish_pending_missing_track_relocation(result.track_id);
        match result.outcome {
            Ok(()) => {
                self.apply_missing_track_relocation(
                    result.track_id,
                    result.empty_directory_cleanup_failed,
                );
            }
            Err(error) => {
                if !self.report_managed_library_filesystem_error(&error) {
                    self.push_ephemeral_notification(
                        crate::NotificationCategory::Command,
                        crate::NotificationSeverity::Error,
                        crate::runtime_error_text(&error),
                    );
                }
            }
        }
    }

    fn apply_missing_track_relocation(
        &mut self,
        track_id: TrackId,
        empty_directory_cleanup_failed: bool,
    ) {
        // The actor may have run concurrently with optimistic rating or
        // metadata edits. Reload SQLite by id rather than applying the
        // relocation planner's older snapshot over newer authoritative data.
        self.apply_track_updated(crate::TrackUpdated {
            track_id,
            analysis: false,
        });
        self.refresh_playback_queue_track_ids();
        self.nudge_metadata_writer();
        // A missing track is skipped by the sweeps; located, it is due.
        self.wake_background_sweeps();
        if empty_directory_cleanup_failed {
            self.push_ephemeral_notification(
                crate::NotificationCategory::LibraryImport,
                crate::NotificationSeverity::Warning,
                gettext("The track was located, but empty library folders could not be removed."),
            );
        }
    }

    pub(super) fn set_rating(
        &mut self,
        track_id: TrackId,
        rating: Rating,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let track_index = self
            .library_track_index(track_id)
            .filter(|&index| !self.library_tracks[index].location.is_missing())
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
        // Apply the authoritative row and durable mirror intent in one
        // transaction so a crash cannot lose the courtesy file-tag write.
        let mut track = self.library_tracks[track_index].clone();
        track.rating = rating;
        library_store
            .update_track_rating_and_enqueue_mirror(track_id, rating)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        self.store_library_track(track_index, track);
        self.nudge_metadata_writer();

        Ok(())
    }

    pub(super) fn update_metadata(
        &mut self,
        track_id: TrackId,
        change: MetadataChange,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let track_index = self
            .library_track_index(track_id)
            .filter(|&index| !self.library_tracks[index].location.is_missing())
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
        let managed_rename_needed = self.settings.library.management_mode
            == LibraryManagementMode::CopyAddedFilesIntoLibrary
            && metadata_change_affects_managed_path(&change);

        if managed_rename_needed {
            // Serialize retargets with every courtesy tag rewrite. The actor
            // reloads current SQLite state by id, durably moves first, then
            // commits metadata/path plus outbox intent atomically. It never
            // mirrors tags against an obsolete pathname.
            if let Some(writer) = self.metadata_writer() {
                if !writer.retarget_managed_metadata(track_id, change) {
                    return Err(ApplicationRuntimeError::LibraryServicesUnavailable);
                }
                self.register_pending_managed_metadata_retarget(track_id);
                return Ok(());
            }

            // Tests and headless callers may omit the actor. With no worker
            // there is no concurrent tag rewrite, so run the same retarget
            // operation synchronously and drain its durable mirror intent
            // through the common fallback below.
            let library_path = self
                .library_root()
                .ok_or(ApplicationRuntimeError::LibraryPathUnavailable)?;
            let outcome = retarget_managed_metadata(
                library_path,
                library_store.as_ref(),
                &self.managed_library_filesystem_validator,
                track_id,
                &change,
            );
            let empty_directory_cleanup_failed = outcome
                .as_ref()
                .is_ok_and(|outcome| outcome.empty_directory_cleanup_failed);
            let outcome = outcome.map(|_| ());
            self.apply_managed_metadata_retarget_result(ManagedMetadataRetargetResult {
                track_id,
                outcome: outcome.clone(),
                empty_directory_cleanup_failed,
                releases_to_analysis: change.releases_to_analysis(),
            });
            outcome?;
            self.nudge_metadata_writer();
            return Ok(());
        }

        // Optimistic path: apply in-memory + SQLite synchronously; ship
        // the durable tag-mirror intent to the async writer so the UI
        // returns immediately.
        let mut track = self.library_tracks[track_index].clone();
        track.metadata.apply_change(&change);
        library_store
            .apply_track_metadata_change_and_enqueue_mirror(track_id, &change)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        self.store_library_track(track_index, track);
        self.nudge_metadata_writer();
        if change.releases_to_analysis() {
            self.wake_background_sweeps();
        }

        Ok(())
    }

    pub(super) fn set_artwork(
        &mut self,
        track_id: TrackId,
        artwork: Option<Vec<u8>>,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        if let Some(bytes) = artwork.as_deref() {
            validate_encoded_artwork(bytes)
                .map_err(|_| ApplicationRuntimeError::ArtworkRejected)?;
        }
        let track_index = self
            .library_track_index(track_id)
            .filter(|&index| !self.library_tracks[index].location.is_missing())
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        library_store
            .enqueue_tag_mirror_artwork(track_id, artwork.as_deref())
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        // The store records the new embedded-artwork state with the
        // mirror intent; hold the same, so Song Info reopened before the
        // file is rescanned knows whether there is a cover to remove (#472).
        let mut track = self.library_tracks[track_index].clone();
        track.has_embedded_artwork = Some(artwork.is_some());
        self.store_library_track(track_index, track);
        let revision = self.artwork_revision(track_id).next();
        self.artwork_revisions.insert(track_id, revision);
        self.nudge_metadata_writer();

        Ok(())
    }

    /// Set `artwork`, fetched from revision `fetched_at`, unless the
    /// track's artwork was set or cleared since (#372).
    pub(super) fn set_fetched_artwork(
        &mut self,
        track_id: TrackId,
        artwork: Vec<u8>,
        fetched_at: sustain_domain::ArtworkRevision,
    ) -> ApplicationRuntimeResult<()> {
        if self.artwork_revision(track_id) != fetched_at {
            return Err(ApplicationRuntimeError::FetchedArtworkSuperseded);
        }
        self.set_artwork(track_id, Some(artwork))
    }

    fn artwork_revision(&self, track_id: TrackId) -> sustain_domain::ArtworkRevision {
        self.artwork_revisions
            .get(&track_id)
            .copied()
            .unwrap_or_default()
    }

    /// Submit a remote artwork fetch for `track_id`. Returns
    /// `Err(ArtworkFetchingUnavailable)` if no remote service is
    /// installed or the fetcher worker was never started — both are
    /// build-time conditions, not runtime ones, so the UI can decide
    /// up front whether to expose the click-to-fetch affordance.
    ///
    /// The fetch itself is asynchronous: the worker runs the network
    /// roundtrip and posts an [`ArtworkFetchResult`] through the
    /// runtime's result sink. The UI consumer dispatches a follow-up
    /// `SetArtwork` command on success to persist via the existing
    /// tag-writing path.
    pub(super) fn fetch_artwork(&self, track_id: TrackId) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        let track = self
            .library_track(track_id)
            .filter(|track| !track.location.is_missing())
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
        let fetcher = self
            .artwork_fetcher()
            .ok_or(ApplicationRuntimeError::ArtworkFetchingUnavailable)?;

        let query = query_from_metadata(&track.metadata);
        let fetched_at = self.artwork_revision(track_id);
        let sink = self.artwork_fetch_result_sink();
        let completion: crate::artwork_fetcher::ArtworkFetchCompletionCallback =
            Box::new(move |outcome| {
                if let Some(sink) = sink {
                    let _ = sink.try_send(ArtworkFetchResult {
                        track_id,
                        fetched_at,
                        outcome,
                    });
                }
            });
        fetcher.submit(ArtworkFetchRequest { query, completion });
        Ok(())
    }

    pub(super) fn reset_play_count(&mut self, track_id: TrackId) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let track_index = self
            .library_track_index(track_id)
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;

        let mut track = self.library_tracks[track_index].clone();
        track.statistics.play_count = 0;
        track.statistics.skip_count = 0;
        track.statistics.last_played_at = None;
        track.statistics.last_skipped_at = None;
        library_store
            .update_track_statistics(track_id, &track.statistics)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        self.store_library_track(track_index, track);

        Ok(())
    }

    /// Remove `track_ids` from the library, all or none, leaving their
    /// files on disk.
    pub(super) fn remove_tracks_from_library(
        &mut self,
        track_ids: &[TrackId],
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_conflicting_library_mutation()?;
        let removed = track_ids.iter().copied().collect::<HashSet<_>>();
        self.stop_playback_if_playing_any(&removed);
        let library_store = self
            .library_store
            .as_ref()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        library_store
            .delete_tracks(track_ids)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        self.remove_library_tracks(&removed);
        self.playback_queue
            .remove_tracks(&removed.iter().copied().map(PlayableId::Library).collect());
        for track_id in removed {
            self.dismiss_all_metadata_write_warnings(track_id);
        }
        Ok(())
    }

    pub(super) fn move_track_to_trash(
        &mut self,
        track_id: TrackId,
    ) -> ApplicationRuntimeResult<()> {
        self.move_track_to_trash_with_token(
            track_id,
            |path| open_regular_file_if_present(path).map_err(|_| ()),
            |path, source| freedesktop_trash::trash_regular_file(path, &source).map_err(|_| ()),
        )
    }

    /// Fail-closed core of [`Self::move_track_to_trash`], parameterised over
    /// the file-identity `probe` and the `trash` operation so the success,
    /// confirmed-absence, probe-error, and trash-backend-failure paths can
    /// be exercised deterministically.
    ///
    /// The library row is removed only after the file has entered the trash
    /// or its absence has been *proven*. An unresolved library root or a
    /// probe error (permission, transient I/O) leaves the row in place: the
    /// user asked to trash the file, so deleting the record while the file
    /// may still be live on disk would be the worst outcome.
    #[cfg(test)]
    pub(super) fn move_track_to_trash_with(
        &mut self,
        track_id: TrackId,
        probe: impl Fn(&Path) -> Result<Option<crate::managed_library::file_ops::FileIdentity>, ()>,
        trash: impl Fn(&Path, crate::managed_library::file_ops::FileIdentity) -> Result<(), ()>,
    ) -> ApplicationRuntimeResult<()> {
        self.move_track_to_trash_with_token(track_id, probe, trash)
    }

    fn move_track_to_trash_with_token<T>(
        &mut self,
        track_id: TrackId,
        probe: impl Fn(&Path) -> Result<Option<T>, ()>,
        trash: impl Fn(&Path, T) -> Result<(), ()>,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_conflicting_library_mutation()?;
        let track = self
            .library_track(track_id)
            .cloned()
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;

        self.stop_playback_if_playing(track_id);

        // An unresolved library root means the file cannot be located at
        // all — fail closed rather than treating it as permission to drop
        // the library row.
        let path = self
            .absolute_track_path(&track)
            .ok_or(ApplicationRuntimeError::TrackTrashFailed)?;

        match probe(&path) {
            Ok(Some(source)) => {
                trash(&path, source).map_err(|()| ApplicationRuntimeError::TrackTrashFailed)?;
            }
            // Confirmed gone: there is nothing to trash and removing the
            // stale row is exactly what the user wanted.
            Ok(None) => {}
            // A permission or transient I/O error means we cannot tell
            // whether the file is still there. Fail closed.
            Err(()) => {
                return Err(ApplicationRuntimeError::TrackTrashFailed);
            }
        }

        if self.settings.library.management_mode == LibraryManagementMode::CopyAddedFilesIntoLibrary
            && let Some(library_root) = self.library_root()
        {
            let prune_outcome = prune_empty_ancestor_directories_for_sources(
                library_root,
                std::slice::from_ref(&path),
            );
            if prune_outcome.failed {
                self.push_managed_library_cleanup_warning();
            }
        }

        self.remove_tracks_from_library(&[track_id])
    }

    pub(crate) fn stop_playback_if_playing(&mut self, track_id: TrackId) {
        self.stop_playback_if_playing_any(&HashSet::from([track_id]));
    }

    fn stop_playback_if_playing_any(&mut self, track_ids: &HashSet<TrackId>) {
        let Some(service) = self.playback_service.as_deref() else {
            return;
        };
        let playing = service.state().playable();
        if playing
            .and_then(PlayableId::library_track_id)
            .is_some_and(|playing| track_ids.contains(&playing))
        {
            let _ = self.handle_playback_command(PlaybackCommand::Stop);
        }
    }

    fn ensure_no_background_library_task(&self) -> ApplicationRuntimeResult<()> {
        self.ensure_library_hydrated()?;
        if self.library_task.is_occupied() {
            return Err(ApplicationRuntimeError::BackgroundTaskRunning);
        }

        Ok(())
    }

    pub(crate) fn ensure_no_conflicting_library_mutation(&self) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        if self.has_pending_track_file_work() {
            return Err(ApplicationRuntimeError::BackgroundTaskRunning);
        }

        Ok(())
    }

    /// Work still in flight that resolves a track's file against the
    /// current library root when it lands: a managed retarget, a
    /// missing-track relocation, or a YouTube audio replacement.
    pub(crate) fn has_pending_track_file_work(&self) -> bool {
        self.has_pending_managed_metadata_retarget()
            || self.has_pending_missing_track_relocation()
            || self.has_pending_youtube_audio_replacement()
    }

    /// Wake the durable outbox worker. Tests and headless callers that do not
    /// install the worker drain eligible rows synchronously through the same
    /// implementation so behavior remains deterministic.
    fn nudge_metadata_writer(&self) {
        match self.metadata_writer() {
            Some(writer) => writer.nudge(),
            None => {
                let (Some(metadata_service), Some(library_store)) =
                    (self.metadata_service.as_ref(), self.library_store.as_ref())
                else {
                    return;
                };
                crate::metadata_writer::drain_due_synchronously(
                    metadata_service.as_ref(),
                    library_store.as_ref(),
                    self.library_root.as_ref(),
                    self.metadata_writer_event_sink.as_ref(),
                );
            }
        }
    }
}

pub(crate) struct MissingTrackRelocationOutcome {
    pub(crate) empty_directory_cleanup_failed: bool,
}

pub(crate) fn relocate_missing_track_with_store(
    library_path: &Path,
    management_mode: LibraryManagementMode,
    library_store: &dyn sustain_library_store::LibraryStore,
    managed_library_filesystem_validator: &crate::managed_library::ManagedLibraryFilesystemValidator,
    track_id: TrackId,
    replacement_path: &Path,
) -> ApplicationRuntimeResult<MissingTrackRelocationOutcome> {
    let (replacement_path, replacement_file_size_bytes) =
        validate_missing_track_replacement(replacement_path)?;
    let track = library_store
        .track(track_id)
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
        .filter(|track| track.location.is_missing())
        .ok_or(ApplicationRuntimeError::TrackUnavailable)?;

    match management_mode {
        LibraryManagementMode::ReferenceFilesInPlace => {
            let relative_path = relative_replacement_path(&replacement_path, library_path)?;
            if held_by_another_track(library_store, &relative_path, track_id)? {
                return Err(ApplicationRuntimeError::TrackReplacementAlreadyInLibrary);
            }
            let mut updated_track = track;
            updated_track.location = TrackLocation::available(relative_path);
            updated_track.file_size_bytes = Some(replacement_file_size_bytes);
            updated_track.has_embedded_artwork = None;
            updated_track.file_modified_at = None;
            library_store
                .relocate_track_and_enqueue_mirror(
                    track_id,
                    &updated_track.location,
                    replacement_file_size_bytes,
                )
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
            Ok(MissingTrackRelocationOutcome {
                empty_directory_cleanup_failed: false,
            })
        }
        LibraryManagementMode::CopyAddedFilesIntoLibrary => {
            let outcome = relocate_managed_missing_track(
                library_path,
                library_store,
                managed_library_filesystem_validator,
                track_id,
                &replacement_path,
                replacement_file_size_bytes,
            )?;
            Ok(MissingTrackRelocationOutcome {
                empty_directory_cleanup_failed: outcome.empty_directory_cleanup_failed,
            })
        }
    }
}

fn validate_missing_track_replacement(path: &Path) -> ApplicationRuntimeResult<(PathBuf, u64)> {
    let canonical_path =
        fs::canonicalize(path).map_err(|_| ApplicationRuntimeError::TrackRelocationFailed)?;
    let metadata = fs::metadata(&canonical_path)
        .map_err(|_| ApplicationRuntimeError::TrackRelocationFailed)?;
    if !metadata.is_file() {
        return Err(ApplicationRuntimeError::TrackRelocationFailed);
    }
    audio_format_from_path(&canonical_path)
        .map_err(|_| ApplicationRuntimeError::TrackReplacementUnsupported)?;
    Ok((canonical_path, metadata.len()))
}

fn relative_replacement_path(
    replacement_path: &Path,
    library_path: &Path,
) -> ApplicationRuntimeResult<TrackRelativePath> {
    let canonical_library_path = fs::canonicalize(library_path)
        .map_err(|_| ApplicationRuntimeError::LibraryPathUnavailable)?;
    replacement_path
        .strip_prefix(canonical_library_path)
        .ok()
        .and_then(|relative_path| TrackRelativePath::new(relative_path.to_path_buf()))
        .ok_or(ApplicationRuntimeError::TrackReplacementOutsideLibrary)
}
