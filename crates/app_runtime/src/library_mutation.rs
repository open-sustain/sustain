// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use sustain_artwork::validate_encoded_artwork;
use sustain_domain::{
    LibraryManagementMode, MetadataChange, PlayableId, PlaybackCommand, Rating, Track, TrackId,
    TrackLocation, TrackMetadata, TrackRelativePath,
};
use sustain_i18n::gettext;
use sustain_metadata::audio_format_from_path;

use crate::{
    ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult, ArtworkFetchResult,
    ManagedMetadataRetargetResult, MissingTrackRelocationResult,
    candidate_fetcher::{CandidateCompletion, CandidateRequest, query_from_metadata},
    file_presence::{FilePresence, probe_file_presence, probe_library_file_presence},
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
        self.start_missing_track_relocation(track_id, replacement_path)
    }

    /// Relocate each track of `relocations` to its file. They are one
    /// request: the relocations it starts do not stand in each other's
    /// way as work in flight. One that fails is reported as a relocation
    /// failing on the writer is, and the others go on.
    pub(super) fn relocate_missing_tracks(
        &mut self,
        relocations: Vec<(TrackId, PathBuf)>,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_conflicting_library_mutation()?;
        for (track_id, replacement_path) in relocations {
            let started = self
                .flag_missing_if_file_is_gone(track_id)
                .and_then(|()| self.start_missing_track_relocation(track_id, &replacement_path));
            if let Err(error) = started {
                self.apply_missing_track_relocation_result(MissingTrackRelocationResult {
                    track_id,
                    outcome: Err(error),
                    empty_directory_cleanup_failed: false,
                });
            }
        }
        Ok(())
    }

    /// The other tracks that the move of one explains. A track was at
    /// `missing_path` and is found at `located_path`: the folders the two
    /// paths end with in common moved along, from the folder above them
    /// in the first to the one above them in the second. A track that was
    /// under that first folder, whose file is gone from there and present
    /// at the same place under the second, is listed with that file. A
    /// track not played since the move is still recorded available (the
    /// flag is the last observation, see `play_track_with`), so the files
    /// are looked at. A file another track holds is left out, and so is
    /// every track when the two paths do not even share a file name:
    /// nothing then says what moved.
    pub fn missing_tracks_moved_with(
        &self,
        missing_path: &Path,
        located_path: &Path,
    ) -> Vec<(TrackId, PathBuf)> {
        let Some((old_folder, new_folder)) = moved_folders(missing_path, located_path) else {
            return Vec::new();
        };
        let Some(library_path) = self.library_root() else {
            return Vec::new();
        };
        // A file is held by the row at its path inside the library,
        // however the way to the library is spelled (a linked root, #430).
        let canonical_library_path = fs::canonicalize(library_path).ok();
        let held: HashSet<&Path> = self
            .library_tracks
            .iter()
            .map(|track| track.location.path())
            .collect();
        let is_held = |file: &Path| {
            canonical_library_path
                .as_deref()
                .zip(fs::canonicalize(file).ok())
                .is_some_and(|(library_path, file)| {
                    file.strip_prefix(library_path)
                        .is_ok_and(|relative_path| held.contains(relative_path))
                })
        };
        self.library_tracks
            .iter()
            .filter_map(|track| {
                let was_at = track.location.absolute_path(library_path);
                let now_at = new_folder.join(was_at.strip_prefix(old_folder).ok()?);
                let moved = (track.location.is_missing()
                    || probe_library_file_presence(&was_at) == FilePresence::Absent)
                    && probe_file_presence(&now_at) == FilePresence::Present
                    && !is_held(&now_at);
                moved.then_some((track.id, now_at))
            })
            .collect()
    }

    /// Record `track_id` missing when its file is gone and no playback
    /// attempt or scan has seen it yet.
    fn flag_missing_if_file_is_gone(&mut self, track_id: TrackId) -> ApplicationRuntimeResult<()> {
        let recorded_missing = self
            .library_track(track_id)
            .is_none_or(|track| track.location.is_missing());
        if !recorded_missing
            && probe_library_file_presence(&self.library_track_path(track_id)?)
                == FilePresence::Absent
        {
            self.mark_track_missing(track_id)?;
        }
        Ok(())
    }

    fn start_missing_track_relocation(
        &mut self,
        track_id: TrackId,
        replacement_path: &Path,
    ) -> ApplicationRuntimeResult<()> {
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

    pub(super) fn set_tracks_checked(
        &mut self,
        ids: &[TrackId],
        checked: bool,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        self.library_store()?
            .set_tracks_checked(ids, checked)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        for &id in ids {
            if let Some(index) = self.library_track_index(id) {
                self.library_tracks[index].checked = checked;
                self.record_track_change(
                    id,
                    crate::TrackChange::fields(sustain_domain::TrackFields::CHECKED),
                );
            }
        }
        self.update_queue_exclusions();
        Ok(())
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
    /// `Err(OnlineRetrievalUnavailable)` if no remote service is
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
        let fetched_at = self.artwork_revision(track_id);
        let sink = self.artwork_fetch_result_sink();
        self.fetch_artwork_candidate(
            track_id,
            Box::new(move |outcome| {
                if let Some(sink) = sink {
                    let _ = sink.try_send(ArtworkFetchResult {
                        track_id,
                        fetched_at,
                        outcome,
                    });
                }
            }),
        )
    }

    /// Look online for `track_id`'s cover without setting it. `completion`
    /// is given what the lookup found, on the fetcher's thread: Song Info
    /// shows that cover for the user to take or leave (#470). Unlike the
    /// sweep, it looks whether or not the track has a cover already.
    pub fn fetch_artwork_candidate(
        &self,
        track_id: TrackId,
        completion: CandidateCompletion<crate::ArtworkFetchOutcome>,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        let track = self
            .library_track(track_id)
            .filter(|track| !track.location.is_missing())
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
        self.submit_candidate_request(CandidateRequest::Artwork {
            query: query_from_metadata(&track.metadata),
            completion,
        })
    }

    /// Look online for the tags `metadata` lacks, without setting them.
    /// `metadata` is what Song Info shows, unsaved edits included;
    /// `completion` is given what the lookup found, on the fetcher's
    /// thread, for Song Info to fill into its empty fields (#482).
    pub fn fetch_tags_candidate(
        &self,
        metadata: TrackMetadata,
        completion: CandidateCompletion<crate::TagsFetchOutcome>,
    ) -> ApplicationRuntimeResult<()> {
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        self.submit_candidate_request(CandidateRequest::Tags {
            metadata: Box::new(metadata),
            library_store,
            completion,
        })
    }

    /// Look online for the lyrics of the track `metadata` describes,
    /// without setting them. `completion` is given what the lookup found,
    /// on the fetcher's thread, for Song Info to show (#482).
    pub fn fetch_lyrics_candidate(
        &self,
        metadata: &TrackMetadata,
        completion: CandidateCompletion<crate::LyricsFetchOutcome>,
    ) -> ApplicationRuntimeResult<()> {
        self.submit_candidate_request(CandidateRequest::Lyrics {
            query: query_from_metadata(metadata),
            completion,
        })
    }

    fn submit_candidate_request(&self, request: CandidateRequest) -> ApplicationRuntimeResult<()> {
        self.candidate_fetcher()
            .ok_or(ApplicationRuntimeError::OnlineRetrievalUnavailable)?
            .submit(request);
        Ok(())
    }

    pub(super) fn reset_play_count(&mut self, track_id: TrackId) -> ApplicationRuntimeResult<()> {
        self.set_play_statistics(track_id, 0, 0, None, None)
    }

    /// See [`sustain_domain::ApplicationCommand::SetPlayStatistics`]. The
    /// dates keep their whole seconds, which is what the library stores.
    pub(super) fn set_play_statistics(
        &mut self,
        track_id: TrackId,
        play_count: u64,
        skip_count: u64,
        last_played_at: Option<SystemTime>,
        last_skipped_at: Option<SystemTime>,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let track_index = self
            .library_track_index(track_id)
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;

        let mut track = self.library_tracks[track_index].clone();
        track
            .statistics
            .set_listening(play_count, skip_count, last_played_at, last_skipped_at);
        library_store
            .update_track_statistics(track_id, &track.statistics)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        self.store_library_track(track_index, track);

        Ok(())
    }

    /// See [`sustain_domain::ApplicationCommand::SetDateAdded`]. A track
    /// no longer in the library is passed over.
    pub(super) fn set_date_added(
        &mut self,
        track_ids: &[TrackId],
        date_added: SystemTime,
    ) -> ApplicationRuntimeResult<()> {
        self.ensure_no_background_library_task()?;
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let redated: Vec<(usize, Track)> = track_ids
            .iter()
            .filter_map(|track_id| self.library_track_index(*track_id))
            .filter_map(|track_index| {
                let mut track = self.library_tracks[track_index].clone();
                track.statistics.set_date_added(date_added);
                (track.statistics != self.library_tracks[track_index].statistics)
                    .then_some((track_index, track))
            })
            .collect();
        if redated.is_empty() {
            return Ok(());
        }
        let redated_ids: Vec<TrackId> = redated.iter().map(|(_, track)| track.id).collect();
        library_store
            .set_date_added(&redated_ids, date_added)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        for (track_index, track) in redated {
            self.store_library_track(track_index, track);
        }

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
            |path| {
                open_regular_file_if_present(path).map_err(|error| {
                    eprintln!(
                        "Sustain: could not inspect {} before moving to trash: {error:?}",
                        path.display()
                    );
                })
            },
            |path, source| {
                freedesktop_trash::trash_regular_file(path, &source).map_err(|error| {
                    eprintln!(
                        "Sustain: could not move {} to trash: {error}",
                        path.display()
                    );
                })
            },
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
            || self.has_pending_audio_replacement()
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

/// The folder a file left and the one it is in now, when it moved with
/// the folders around it: `missing_path` and `located_path` without the
/// trailing components they share. `None` when they share none, or
/// differ in nothing.
fn moved_folders<'a>(
    missing_path: &'a Path,
    located_path: &'a Path,
) -> Option<(&'a Path, &'a Path)> {
    let shared = missing_path
        .components()
        .rev()
        .zip(located_path.components().rev())
        .take_while(|(missing, located)| missing == located)
        .count();
    let old_folder = missing_path.ancestors().nth(shared)?;
    let new_folder = located_path.ancestors().nth(shared)?;
    (shared > 0 && old_folder != new_folder).then_some((old_folder, new_folder))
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
