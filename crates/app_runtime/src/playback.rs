// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sustain_domain::{
    ListeningEvent, ListeningEventKind, PlayableId, PlaybackCommand, PlaybackQueue,
    PlaybackQueueRequest, PlaybackQueueSource, PlaybackSession, PlaybackSource, PlaybackState,
    ShuffleMode, Track, TrackAvailability, TrackId,
};
use sustain_i18n::{gettext, tr_format};
use sustain_playback::{PlaybackBackendError, PlaybackService};
use sustain_smart_shuffle::{PickContext, format_debug, pick_next_track};

use crate::{
    ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult, NotificationCategory,
    NotificationSeverity,
    file_presence::{FilePresence, probe_file_presence},
};

/// Failed starts in a row after which recovery stops playback instead of
/// moving on. A dead audio output fails every start: without a limit,
/// Repeat All would cycle the queue for ever.
const MAX_CONSECUTIVE_FAILED_STARTS: u32 = 5;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PendingPlayRegistration {
    session_id: u64,
    track_id: TrackId,
    registered_at: SystemTime,
}

impl ApplicationRuntime {
    pub(super) fn handle_playback_command(
        &mut self,
        command: PlaybackCommand,
    ) -> ApplicationRuntimeResult<()> {
        // A playback command, a track that played to its end or the user
        // acting on playback, ends a run of failed starts.
        self.consecutive_failed_starts = 0;
        match command {
            PlaybackCommand::CycleShuffleMode => {
                self.playback_queue
                    .cycle_shuffle_mode(playback_shuffle_seed());
                self.on_shuffle_mode_changed();
                self.persist_playback_shuffle_mode()
            }
            PlaybackCommand::SetShuffleMode(mode) => {
                self.playback_queue
                    .set_shuffle_mode(mode, playback_shuffle_seed());
                self.on_shuffle_mode_changed();
                self.persist_playback_shuffle_mode()
            }
            PlaybackCommand::CycleRepeatMode => {
                self.playback_queue.cycle_repeat_mode();
                Ok(())
            }
            PlaybackCommand::PlayTrack { track_id, queue } => {
                let new_queue = self.build_playback_queue(track_id, queue)?;
                self.play_track(track_id)?;
                self.playback_queue = new_queue;
                self.playing_disc = None;
                Ok(())
            }
            PlaybackCommand::PlayList { queue, shuffle } => self.play_list(queue, shuffle),
            PlaybackCommand::PlayQueueTrack(track_id) => self.play_queue_track(track_id),
            PlaybackCommand::PlayEarlierQueueEntry {
                steps_back,
                track_id,
            } => self.play_earlier_queue_entry(steps_back, track_id),
            PlaybackCommand::PlayPreviousTrack => self.play_previous_track(),
            PlaybackCommand::PlayNextTrack => self.play_next_track(),
            PlaybackCommand::SkipCurrentTrack => self.skip_current_track(),
            PlaybackCommand::EnqueueNext(track_ids) => {
                let track_ids = self.playables_among(&track_ids);
                self.playback_queue.enqueue_after_current(&track_ids);
                Ok(())
            }
            PlaybackCommand::EnqueueLast(track_ids) => {
                let track_ids = self.playables_among(&track_ids);
                self.playback_queue.enqueue_at_end(&track_ids);
                Ok(())
            }
            PlaybackCommand::RemoveFromQueue(track_id) => {
                self.playback_queue.remove_from_queue(track_id);
                Ok(())
            }
            PlaybackCommand::ClearQueue => {
                self.playback_queue.clear_curated();
                Ok(())
            }
            PlaybackCommand::ReorderQueue {
                track_id,
                target_track_id,
                place_after,
            } => {
                self.playback_queue
                    .move_within_queue(track_id, target_track_id, place_after);
                Ok(())
            }
            PlaybackCommand::RepopulateQueue(request) => {
                self.repopulate_queue(request);
                Ok(())
            }
            PlaybackCommand::ResortQueue(request) => {
                if self.playback_queue.source() == &request.source {
                    self.playback_queue
                        .reorder_source(&playables(&request.ordered_track_ids));
                }
                Ok(())
            }
            PlaybackCommand::Pause => self.pause_playback(),
            PlaybackCommand::Resume => self.resume_playback(),
            PlaybackCommand::TogglePlayPause => match self.playback_service()?.state() {
                PlaybackState::Playing { .. } => self.pause_playback(),
                PlaybackState::Paused { .. } => self.resume_playback(),
                PlaybackState::Stopped | PlaybackState::Loading { .. } => Ok(()),
            },
            PlaybackCommand::Stop => self.stop_playback(),
            PlaybackCommand::Seek(position) => self.seek_playback(position),
            PlaybackCommand::SetVolume(volume) => self
                .playback_service()?
                .set_volume(volume)
                .map_err(|_| ApplicationRuntimeError::PlaybackFailed),
        }
    }

    pub(crate) fn playback_service(&self) -> ApplicationRuntimeResult<&dyn PlaybackService> {
        self.playback_service
            .as_deref()
            .ok_or(ApplicationRuntimeError::PlaybackServiceUnavailable)
    }

    pub fn handle_playback_backend_error(
        &mut self,
        error: PlaybackBackendError,
    ) -> ApplicationRuntimeResult<()> {
        self.freeze_current_playback_session();
        self.log_playback_backend_error(&error);
        // A track that had started ends a run of failed starts.
        self.consecutive_failed_starts = if error.started {
            0
        } else {
            self.consecutive_failed_starts + 1
        };
        let stops = self.consecutive_failed_starts >= MAX_CONSECUTIVE_FAILED_STARTS;
        let text = if stops {
            gettext("Playback stopped: several tracks in a row failed to play.")
        } else {
            self.playback_backend_error_text(&error)
        };
        self.push_ephemeral_notification(
            NotificationCategory::Playback,
            NotificationSeverity::Error,
            text,
        );
        // A start that failed left the cursor on the track before it:
        // advance from the failed track, or Next would offer it again,
        // forever. The failed track did not end either: replaying it
        // under Repeat One would fail again, forever.
        if let Some(failed) = error.track_id {
            let _moved = self.playback_queue.move_to_track(failed);
        }
        if stops {
            // Stopping ends the run: whatever plays next counts afresh.
            self.consecutive_failed_starts = 0;
            return self.stop_playback();
        }
        self.play_track_after_current()
    }

    /// The sound server asked playback to pause — the output device went
    /// away, or a stream with priority claimed it. Pausing through the
    /// user's path keeps the listening session, the transport controls,
    /// and MPRIS consistent; the notification says why the music stopped.
    /// Nothing happens unless a track is actually playing. Playback does
    /// not resume by itself when the device comes back: music suddenly
    /// restarting is worse than a press of Play.
    pub fn handle_playback_pause_request(&mut self) -> ApplicationRuntimeResult<()> {
        if !matches!(self.playback_state(), PlaybackState::Playing { .. }) {
            return Ok(());
        }
        self.pause_playback()?;
        self.push_ephemeral_notification(
            NotificationCategory::Playback,
            NotificationSeverity::Info,
            gettext("Paused: the audio output was disconnected or taken by another application."),
        );
        Ok(())
    }

    fn playback_backend_error_text(&self, error: &PlaybackBackendError) -> String {
        let Some(playable) = error.track_id else {
            return gettext("Playback failed. Skipping to the next track.");
        };
        let track_name = match playable {
            PlayableId::Library(track_id) => self
                .library_track(track_id)
                .and_then(track_display_name)
                .unwrap_or_else(|| format!("#{}", track_id.get())),
            PlayableId::AudioCdTrack { number } => self
                .audio_cd_track(number)
                .and_then(|track| track.metadata.title.clone())
                .unwrap_or_else(|| tr_format!(gettext("CD track {number}"), number = number)),
        };

        tr_format!(
            gettext("Playback failed for {track_name}. Skipping to the next track."),
            track_name = track_name
        )
    }

    fn log_playback_backend_error(&self, error: &PlaybackBackendError) {
        let detail = error.message.trim();
        if detail.is_empty() {
            return;
        }

        match error.track_id {
            Some(PlayableId::Library(track_id)) => eprintln!(
                "Sustain: playback backend error for track {}: {detail}",
                track_id.get()
            ),
            Some(PlayableId::AudioCdTrack { number }) => {
                eprintln!("Sustain: playback backend error for CD track {number}: {detail}");
            }
            None => eprintln!("Sustain: playback backend error: {detail}"),
        }
    }

    fn pause_playback(&mut self) -> ApplicationRuntimeResult<()> {
        self.settle_current_playing_session();
        self.playback_service()?
            .pause()
            .map_err(|_| ApplicationRuntimeError::PlaybackFailed)?;
        self.freeze_current_playback_session();
        Ok(())
    }

    fn resume_playback(&mut self) -> ApplicationRuntimeResult<()> {
        self.playback_service()?
            .resume()
            .map_err(|_| ApplicationRuntimeError::PlaybackFailed)?;
        if matches!(self.playback_state(), PlaybackState::Playing { .. }) {
            let now = self.monotonic_clock.now();
            if let Some(session) = self.playback_session.as_mut() {
                session.resume_accounting(now);
            }
        }
        Ok(())
    }

    fn stop_playback(&mut self) -> ApplicationRuntimeResult<()> {
        self.settle_current_playing_session();
        self.playback_service()?
            .stop()
            .map_err(|_| ApplicationRuntimeError::PlaybackFailed)?;
        self.playback_session = None;
        Ok(())
    }

    fn seek_playback(&mut self, position: Duration) -> ApplicationRuntimeResult<()> {
        // Settle real listening before changing transport position. The
        // baseline remains anchored at the seek instant, so jumping forward
        // contributes no artificial listening time.
        self.settle_current_playing_session();
        self.playback_service()?
            .seek(position)
            .map_err(|_| ApplicationRuntimeError::PlaybackFailed)
    }

    fn build_playback_queue(
        &self,
        track_id: TrackId,
        request: PlaybackQueueRequest,
    ) -> ApplicationRuntimeResult<PlaybackQueue> {
        // Resolving the track here also serves as the "track exists and is
        // playable" precondition for the whole command — same role
        // `library_playback_queue` played before. If it fails we never get
        // to play_track.
        let _path = self.library_track_path(track_id)?;
        let (source, ordered_track_ids) = self.resolve_playback_queue_request(request);
        let mut queue = PlaybackQueue::new(
            source,
            ordered_track_ids,
            track_id.into(),
            self.playback_queue.options(),
            playback_shuffle_seed(),
        );
        queue.set_playback_exclusions(self.unchecked_tracks(), self.tracks_a_shuffle_skips());
        Ok(queue)
    }

    /// See [`PlaybackCommand::PlayList`]. The start track is picked from
    /// the playable tracks before anything changes, so a list with none
    /// leaves the shuffle mode and playback as they were. A shuffle starts
    /// on a track it does not pass over, and so does nothing in a list of
    /// tracks it passes over.
    fn play_list(
        &mut self,
        queue: PlaybackQueueRequest,
        shuffle: bool,
    ) -> ApplicationRuntimeResult<()> {
        let playable: Vec<TrackId> = queue
            .ordered_track_ids
            .iter()
            .copied()
            .filter(|track_id| {
                self.track_is_playable(*track_id)
                    && self
                        .library_track(*track_id)
                        .is_some_and(|track| track.checked)
            })
            .collect();
        let start = if shuffle {
            let shuffled: Vec<TrackId> = playable
                .into_iter()
                .filter(|track_id| !self.shuffle_skips(*track_id))
                .collect();
            let index = playback_shuffle_seed() % shuffled.len().max(1) as u64;
            shuffled.get(index as usize).copied()
        } else {
            playable.first().copied()
        };
        let Some(track_id) = start else {
            return Ok(());
        };
        let shuffle_mode = if shuffle {
            ShuffleMode::Pure
        } else {
            ShuffleMode::Off
        };
        self.handle_playback_command(PlaybackCommand::SetShuffleMode(shuffle_mode))?;
        self.handle_playback_command(PlaybackCommand::PlayTrack { track_id, queue })
    }

    fn resolve_playback_queue_request(
        &self,
        request: PlaybackQueueRequest,
    ) -> (PlaybackQueueSource, Vec<PlayableId>) {
        // Membership and playability are checked per id against the
        // id-sorted in-memory library (a binary search each) instead of
        // materializing a whole-library id set for every queue build.
        let ordered_track_ids = request
            .ordered_track_ids
            .into_iter()
            .filter(|id| self.track_is_playable(*id))
            .map(PlayableId::Library)
            .collect();
        (request.source, ordered_track_ids)
    }

    /// Re-derive the play queue from `request`, keeping the currently
    /// playing track and the transport untouched (the audio is not
    /// reloaded). Backs [`PlaybackCommand::RepopulateQueue`].
    ///
    /// No-op in four cases, each of which would otherwise corrupt the
    /// queue or surprise the user:
    /// - Nothing is playing — there is no anchor track to preserve.
    /// - The queue is an album — album playback "always queues the album,
    ///   nothing more, nothing less" (#78); an album is never built from a
    ///   search filter, so there is nothing to widen and widening it would
    ///   break that contract no matter which view the user cleared from.
    ///   An artist queue, the artist's albums, holds to the same contract.
    /// - The widened request does not contain the playing track — the
    ///   browsing context changed (e.g. the user switched views before
    ///   clearing the search); widening to it would orphan the queue's
    ///   current track and break auto-advance.
    /// - The resolved track pool is identical to the current one — the
    ///   queue was never actually narrowed, so rebuilding would needlessly
    ///   re-roll a shuffle order.
    fn repopulate_queue(&mut self, request: PlaybackQueueRequest) {
        let Some(current_track_id) = self.playback_queue.current_track_id() else {
            return;
        };
        if matches!(
            self.playback_queue.source(),
            PlaybackQueueSource::Album | PlaybackQueueSource::Artist
        ) {
            return;
        }
        let (source, ordered_track_ids) = self.resolve_playback_queue_request(request);
        if !ordered_track_ids.contains(&current_track_id) {
            return;
        }
        if self.playback_queue.source() == &source
            && ordered_track_ids == self.playback_queue.ordered_track_ids()
        {
            return;
        }
        let available_track_ids = playables(&self.playable_track_ids());
        self.playback_queue.replace_source(
            source,
            ordered_track_ids,
            &available_track_ids,
            playback_shuffle_seed(),
        );
    }

    /// Play `playable`: a library track, or a track of the disc being
    /// played.
    pub(super) fn play_playable(&mut self, playable: PlayableId) -> ApplicationRuntimeResult<()> {
        match playable {
            PlayableId::Library(track_id) => self.play_track(track_id),
            PlayableId::AudioCdTrack { number } => self.play_audio_cd_track(number),
        }
    }

    fn play_track(&mut self, track_id: TrackId) -> ApplicationRuntimeResult<()> {
        self.play_track_with(track_id, probe_file_presence)
    }

    pub(super) fn play_track_with(
        &mut self,
        track_id: TrackId,
        probe: impl Fn(&Path) -> FilePresence,
    ) -> ApplicationRuntimeResult<()> {
        let path = self.library_track_path(track_id)?;
        // Lazy availability reconciliation: every play attempt
        // re-stats the resolved path and brings the persisted
        // `is_missing` flag into agreement with what is actually on
        // disk right now. The flag is therefore a *cache* of the
        // last observed availability — never a gate that prevents
        // future plays. This is how a track recovers after the user
        // renames its file back into place: the click flows through
        // here, the fallible filesystem probe sees the file again, the
        // flag flips back to Available, and playback proceeds.
        let recorded_missing = self
            .library_track(track_id)
            .map(|track| track.location.is_missing())
            .unwrap_or(false);
        match (probe(&path), recorded_missing) {
            (FilePresence::Absent, true) => {
                return Err(ApplicationRuntimeError::TrackUnavailable);
            }
            (FilePresence::Absent, false) => {
                self.mark_track_missing(track_id)?;
                return Err(ApplicationRuntimeError::TrackUnavailable);
            }
            (FilePresence::Present, true) => self.mark_track_available(track_id)?,
            (FilePresence::Present, false) => {}
            (FilePresence::ProbeFailed, _) => {
                return Err(ApplicationRuntimeError::TrackUnavailable);
            }
        }
        self.settle_current_playing_session();
        let options = self.track_playback_options(track_id);
        self.playback_service()?
            .play_track(PlaybackSource::file(track_id.into(), path).with_options(&options))
            .map_err(|_| ApplicationRuntimeError::PlaybackFailed)?;
        // Every new playback starts a fresh session: any unfinished
        // listening on the previous track ends here without registering
        // either a play or a skip (unless the caller — see
        // `skip_current_track` — committed one first). Capturing the
        // duration up front means immediate Next clicks still see a
        // session and can decide skip eligibility correctly, instead
        // of racing the 1 Hz tick that would otherwise create it.
        self.start_playback_session(track_id, self.played_duration(track_id));
        Ok(())
    }

    /// Resolves the absolute on-disk path for `track_id`. Does NOT
    /// consult the persisted `is_missing` flag — that flag is a
    /// cache of the last observed availability, and the caller
    /// ([`Self::play_track`]) reconciles it against the live filesystem on
    /// every play. Returning `TrackUnavailable` here therefore means
    /// the runtime cannot even form a candidate path (track id not
    /// in the library, or no library root configured), not that the
    /// file is necessarily gone.
    pub(crate) fn library_track_path(
        &self,
        track_id: TrackId,
    ) -> ApplicationRuntimeResult<PathBuf> {
        let track = self
            .library_track(track_id)
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
        self.absolute_track_path(track)
            .ok_or(ApplicationRuntimeError::TrackUnavailable)
    }

    /// Flip a track's persisted availability to `Missing` after a live
    /// playback attempt has proven the file is gone. Persists the
    /// updated row and rebuilds the playback queue so the missing
    /// track stops appearing in next/previous navigation. No-op when
    /// the track is already flagged missing or no library store is
    /// installed.
    pub(crate) fn mark_track_missing(&mut self, track_id: TrackId) -> ApplicationRuntimeResult<()> {
        self.set_track_availability(track_id, TrackAvailability::Missing)
    }

    /// Counterpart to [`Self::mark_track_missing`]: flip a previously-missing
    /// track back to `Available` once a live playback attempt has
    /// proven the file is reachable again (e.g. the user renamed it
    /// back, restored from trash, or remounted the volume). Same
    /// persistence and observer plumbing.
    fn mark_track_available(&mut self, track_id: TrackId) -> ApplicationRuntimeResult<()> {
        self.set_track_availability(track_id, TrackAvailability::Available)
    }

    fn set_track_availability(
        &mut self,
        track_id: TrackId,
        availability: TrackAvailability,
    ) -> ApplicationRuntimeResult<()> {
        let Some(index) = self.library_track_index(track_id) else {
            return Ok(());
        };
        if self.library_tracks[index].location.availability == availability {
            return Ok(());
        }
        let mut updated = self.library_tracks[index].clone();
        updated.location = updated.location.with_availability(availability);
        if let Some(store) = self.library_store.as_ref() {
            store
                .update_track_location(track_id, &updated.location)
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        }
        self.store_library_track(index, updated);
        self.refresh_playback_queue_track_ids();
        if availability == TrackAvailability::Available {
            self.wake_background_sweeps();
        }
        Ok(())
    }

    fn play_previous_track(&mut self) -> ApplicationRuntimeResult<()> {
        self.play_adjacent_playable_track(|runtime| runtime.playback_queue.previous_track_id())
    }

    /// Start an upcoming queue entry while preserving the existing play
    /// order. The row may be stale if playback advanced between rendering
    /// and activation; treating that case as a no-op keeps the UI command
    /// race-free without letting this path become an arbitrary track
    /// activation surface.
    fn play_queue_track(&mut self, track_id: PlayableId) -> ApplicationRuntimeResult<()> {
        if !self.playback_queue.contains_upcoming_track(track_id) {
            return Ok(());
        }
        self.play_playable(track_id)?;
        let moved = self.playback_queue.move_to_track(track_id);
        debug_assert!(
            moved,
            "an upcoming queue track must remain movable after playback"
        );
        Ok(())
    }

    /// Go back to the entry `steps_back` behind the current track, when
    /// the track there is still the `track_id` the list showed: a list
    /// drawn before playback moved on names another entry, and stepping
    /// to it would play a track the user did not pick.
    fn play_earlier_queue_entry(
        &mut self,
        steps_back: usize,
        track_id: PlayableId,
    ) -> ApplicationRuntimeResult<()> {
        if self.playback_queue.track_behind(steps_back) != Some(track_id) {
            return Ok(());
        }
        self.play_playable(track_id)?;
        let moved = self.playback_queue.move_back(steps_back);
        debug_assert!(moved, "an entry behind the current track can be stepped to");
        Ok(())
    }

    /// Continue after the current track ended by itself: play it again
    /// under Repeat One, otherwise move on.
    fn play_next_track(&mut self) -> ApplicationRuntimeResult<()> {
        self.play_adjacent_playable_track(|runtime| {
            runtime
                .playback_queue
                .repeated_track_id()
                .or_else(|| runtime.next_track_candidate())
        })
    }

    /// Step past the current track, which Repeat One does not hold back:
    /// the user skipped it, or it failed to play.
    fn play_track_after_current(&mut self) -> ApplicationRuntimeResult<()> {
        self.play_adjacent_playable_track(Self::next_track_candidate)
    }

    /// The track the queue plays after the current one.
    fn next_track_candidate(&mut self) -> Option<PlayableId> {
        // Smart Shuffle path: the lazy queue hasn't decided a next
        // track yet (the picker is consulted on demand). Resolve a
        // pick first and append it to the queue's history, so it goes
        // through the same auto-advance machinery as Eager playback.
        // Pure / Off shuffle queues short-circuit here because
        // `needs_lazy_pick` returns false for them.
        if self.playback_queue.needs_lazy_pick()
            && let Some(picked_track_id) = self.pick_smart_shuffle_next()
        {
            return Some(picked_track_id);
        }
        self.playback_queue.next_track_id()
    }

    /// Play the queue's `neighbour` of the current track, moving past
    /// every neighbour whose file turns out to be gone. A file deleted
    /// since it was last seen is still recorded as available, so the queue
    /// still holds its track; the play attempt finds it missing, which
    /// takes it out of the queue, and the neighbour is asked for again.
    /// Any other failure, or a missing track the queue keeps offering, is
    /// reported as it is.
    fn play_adjacent_playable_track(
        &mut self,
        neighbour: impl Fn(&mut Self) -> Option<PlayableId>,
    ) -> ApplicationRuntimeResult<()> {
        let mut found_missing = None;
        loop {
            let candidate = neighbour(self);
            let result = self.play_adjacent_track(candidate);
            let is_missing = result == Err(ApplicationRuntimeError::TrackUnavailable)
                && candidate.is_some_and(|track_id| !self.playable_is_available(track_id));
            if !is_missing || candidate == found_missing {
                return result;
            }
            found_missing = candidate;
        }
    }

    /// Consult the Smart Shuffle picker for the next track to play,
    /// then append it to the queue's history. Returns `None` when
    /// no candidates remain or the queue is not in lazy layout.
    /// Emits the `SUSTAIN_LOG_SMART_SHUFFLE=1` trace line on stderr
    /// when the env var is set.
    fn pick_smart_shuffle_next(&mut self) -> Option<PlayableId> {
        let context = self.playback_queue.lazy_pick_context()?;

        let skipped = context.skipped_when_shuffling;
        // The candidate pool is the whole library, so each id resolves to
        // its live `&Track` by the keyed lookup rather than a linear scan.
        // Smart Shuffle only runs over library sources, so every playable
        // here is a library track.
        let seed = self.library_track(context.seed_track_id.library_track_id()?)?;
        // Candidate pool: every library track, minus missing files so
        // the picker never proposes something we cannot play, and minus
        // the tracks a shuffle passes over. The picker itself drops the
        // seed and applies the guards.
        let candidate_refs: Vec<&Track> = context
            .candidate_pool
            .iter()
            .filter(|playable| !skipped.contains(playable))
            .filter_map(|playable| playable.library_track_id())
            .filter_map(|track_id| self.library_track(track_id))
            .filter(|track| !track.location.is_missing())
            .collect();
        // Played history, most-recent-last, resolved to tracks for the
        // anti-repeat set and the same-artist streak.
        let history_refs: Vec<&Track> = context
            .played_history
            .iter()
            .filter_map(|playable| playable.library_track_id())
            .filter_map(|track_id| self.library_track(track_id))
            .collect();

        let pick_context = PickContext {
            seed,
            candidates: &candidate_refs,
            played_history: &history_refs,
            entropy: self.settings.playback.smart_shuffle_entropy,
            now: self.clock.now(),
        };
        let (picked, debug) = pick_next_track(self.smart_shuffle_index.as_ref(), pick_context)?;

        if let Some(debug) = debug {
            let label = |track_id: TrackId| -> String {
                self.library_track(track_id)
                    .and_then(|track| track.metadata.title.clone())
                    .unwrap_or_else(|| format!("#{}", track_id.get()))
            };
            eprintln!("{}", format_debug(&debug, label));
        }

        let picked = PlayableId::Library(picked.track_id);
        self.playback_queue.lazy_append_pick(picked);
        Some(picked)
    }

    fn play_adjacent_track(
        &mut self,
        track_id: Option<PlayableId>,
    ) -> ApplicationRuntimeResult<()> {
        let Some(track_id) = track_id else {
            // End of queue (or no neighbour in the current direction). Stop
            // the backend so its state stops reporting the previous track as
            // still playing — otherwise the auto-advance triggered by EOS
            // would leave the UI showing the last track at a stale position.
            self.settle_current_playing_session();
            if let Some(service) = self.playback_service.as_deref() {
                let _ = service.stop();
            }
            self.playback_session = None;
            return Ok(());
        };

        self.play_playable(track_id)?;
        let _moved = self.playback_queue.move_to_track(track_id);
        Ok(())
    }

    fn skip_current_track(&mut self) -> ApplicationRuntimeResult<()> {
        self.settle_current_playing_session();
        // Register a skip on the current session only when one exists
        // AND the play threshold has not already been reached. After
        // the threshold there is no skip — the play is already counted
        // or retained for retry.
        // This is the only entry point that ever increments skip_count;
        // EOS auto-advance and Previous never do.
        let pending_skip = self.playback_session.as_ref().and_then(|session| {
            (!session.is_play_registered() && !session.is_play_registration_pending())
                .then_some(session.track_id())
        });
        if let Some(track_id) = pending_skip {
            let now = self.clock.now();
            self.commit_skip_increment(track_id, now)?;
        }
        self.play_track_after_current()
    }

    /// Drive play-statistics accounting from the injected monotonic clock.
    /// The UI calls this on a nominal cadence, but delayed or coalesced
    /// callbacks still account the real elapsed interval. Accumulation only
    /// happens while the playback service reports [`PlaybackState::Playing`]
    /// and only against the track currently associated with the session.
    ///
    /// When the cumulative listened time crosses the play threshold
    /// (see [`PlaybackSession::play_threshold`]), the play count is
    /// incremented exactly once, `last_played_at` is updated, and the
    /// new statistics are flushed to SQLite. No file-tag write is
    /// emitted — listening statistics live exclusively in the
    /// library, per the persistence policy in AGENTS.md.
    pub fn on_playback_tick(&mut self) -> ApplicationRuntimeResult<()> {
        let now = self.monotonic_clock.now();
        let state = self.playback_state();
        match state {
            PlaybackState::Playing { track_id, .. } => {
                // Listening statistics belong to library tracks: a disc
                // track plays without a session.
                if let Some(track_id) = track_id.library_track_id() {
                    self.ensure_session_for_track(track_id, now);
                    if let Some(session) = self.playback_session.as_mut() {
                        session.account_playing_until(now);
                    }
                    self.enqueue_play_registration_if_needed();
                }
            }
            PlaybackState::Paused { .. }
            | PlaybackState::Stopped
            | PlaybackState::Loading { .. } => self.freeze_current_playback_session_at(now),
        }

        self.retry_pending_play_registrations()
    }

    fn ensure_session_for_track(&mut self, track_id: TrackId, now: Duration) {
        if let Some(session) = self.playback_session.as_ref()
            && session.track_id() == track_id
        {
            return;
        }
        self.start_playback_session_at(track_id, self.played_duration(track_id), now);
    }

    /// How long `track_id` plays for: its duration, less what its start
    /// and stop times leave out. A play counts against this.
    fn played_duration(&self, track_id: TrackId) -> Duration {
        let duration = self
            .library_track(track_id)
            .and_then(|track| track.metadata.duration)
            .unwrap_or(Duration::ZERO);
        self.track_playback_options(track_id)
            .range
            .played_duration(duration)
    }

    fn start_playback_session(&mut self, track_id: TrackId, duration: Duration) {
        self.start_playback_session_at(track_id, duration, self.monotonic_clock.now());
    }

    fn start_playback_session_at(&mut self, track_id: TrackId, duration: Duration, now: Duration) {
        let session_id = self.next_playback_session_id;
        self.next_playback_session_id = self
            .next_playback_session_id
            .checked_add(1)
            .expect("playback session id exhausted");
        let mut session = PlaybackSession::new(session_id, track_id, duration);
        session.resume_accounting(now);
        self.playback_session = Some(session);
    }

    pub(crate) fn settle_current_playing_session(&mut self) {
        if matches!(self.playback_state(), PlaybackState::Playing { .. }) {
            let now = self.monotonic_clock.now();
            if let Some(session) = self.playback_session.as_mut() {
                session.account_playing_until(now);
            }
            self.enqueue_play_registration_if_needed();
        }
        let _ = self.retry_pending_play_registrations();
    }

    fn freeze_current_playback_session(&mut self) {
        self.freeze_current_playback_session_at(self.monotonic_clock.now());
    }

    fn freeze_current_playback_session_at(&mut self, now: Duration) {
        if let Some(session) = self.playback_session.as_mut() {
            session.freeze_accounting(now);
        }
        self.enqueue_play_registration_if_needed();
    }

    fn enqueue_play_registration_if_needed(&mut self) {
        let Some(session) = self.playback_session.as_mut() else {
            return;
        };
        if !session.begin_play_registration() {
            return;
        }
        self.pending_play_registrations
            .push_back(PendingPlayRegistration {
                session_id: session.session_id(),
                track_id: session.track_id(),
                registered_at: self.clock.now(),
            });
    }

    fn retry_pending_play_registrations(&mut self) -> ApplicationRuntimeResult<()> {
        while let Some(pending) = self.pending_play_registrations.front().copied() {
            if let Err(error) = self.commit_play_increment(pending.track_id, pending.registered_at)
            {
                self.push_or_update_playback_statistics_warning();
                return Err(error);
            }
            self.pending_play_registrations.pop_front();
            if let Some(session) = self.playback_session.as_mut()
                && session.session_id() == pending.session_id
            {
                session.confirm_play_registration();
            }
        }

        self.dismiss_playback_statistics_warning();
        Ok(())
    }

    fn push_or_update_playback_statistics_warning(&mut self) {
        let body = gettext(
            "Sustain could not save listening statistics. The pending play count is retained in memory and will retry automatically.",
        );
        if let Some(id) = self.playback_statistics_notification_id {
            self.update_notification_body(id, body);
        } else {
            let id = self.push_persistent_notification(
                NotificationCategory::PlaybackStatistics,
                NotificationSeverity::Error,
                body,
                false,
            );
            self.playback_statistics_notification_id = Some(id);
        }
    }

    fn dismiss_playback_statistics_warning(&mut self) {
        if let Some(id) = self.playback_statistics_notification_id.take() {
            self.dismiss_notification(id);
        }
    }

    fn commit_play_increment(
        &mut self,
        track_id: TrackId,
        at: SystemTime,
    ) -> ApplicationRuntimeResult<()> {
        self.record_listening(track_id, ListeningEventKind::Play, at)
    }

    fn commit_skip_increment(
        &mut self,
        track_id: TrackId,
        at: SystemTime,
    ) -> ApplicationRuntimeResult<()> {
        self.record_listening(track_id, ListeningEventKind::Skip, at)
    }

    // Counts a play or skip in a track's in-memory statistics, persists
    // the updated statistics together with the listening-history entry,
    // and records the change so the affected table row repaints its
    // play-count / last-played / skip columns live (issue #46). When no
    // library store is installed — for instance in headless tests — only
    // the in-memory copy is updated; the SQLite write is a no-op so the
    // same code path stays callable.
    fn record_listening(
        &mut self,
        track_id: TrackId,
        kind: ListeningEventKind,
        at: SystemTime,
    ) -> ApplicationRuntimeResult<()> {
        let Some(track_index) = self.library_track_index(track_id) else {
            return Ok(());
        };
        let mut updated = self.library_tracks[track_index].clone();
        match kind {
            ListeningEventKind::Play => updated.statistics.record_play(at),
            ListeningEventKind::Skip => updated.statistics.record_skip(at),
        }
        if let Some(store) = self.library_store.as_ref() {
            store
                .record_listening(
                    track_id,
                    &updated.statistics,
                    &ListeningEvent::of(&updated, kind, at),
                )
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        }
        self.store_library_track(track_index, updated);
        Ok(())
    }

    fn playable_track_ids(&self) -> Vec<TrackId> {
        self.library_tracks
            .iter()
            .filter(|track| !track.location.is_missing())
            .map(|track| track.id)
            .collect()
    }

    /// Whether `track_id` is in the library and not missing on disk —
    /// the per-id form of [`Self::playable_track_ids`]'s filter.
    /// The tracks of `track_ids` the queue can take: a missing one would
    /// fail at its turn and hold up everything queued behind it. A track
    /// recorded missing whose file is back is taken; its play attempt
    /// records it available.
    fn playables_among(&self, track_ids: &[TrackId]) -> Vec<PlayableId> {
        track_ids
            .iter()
            .copied()
            .filter(|track_id| {
                self.track_is_playable(*track_id)
                    || self
                        .library_track_path(*track_id)
                        .is_ok_and(|path| probe_file_presence(&path) == FilePresence::Present)
            })
            .map(PlayableId::Library)
            .collect()
    }

    fn track_is_playable(&self, track_id: TrackId) -> bool {
        self.library_track(track_id)
            .is_some_and(|track| !track.location.is_missing())
    }

    /// Whether `playable` can be played: a library track that is not
    /// missing, or a track of the disc being played.
    fn playable_is_available(&self, playable: PlayableId) -> bool {
        match playable {
            PlayableId::Library(track_id) => self.track_is_playable(track_id),
            PlayableId::AudioCdTrack { number } => self.audio_cd_track(number).is_some(),
        }
    }

    /// Bring the queue up to date with the library after a library-level
    /// mutation (scan, library move/import, settings update, track
    /// removal, a file going missing or coming back, a playlist edit)
    /// without disturbing
    /// what the user lined up: tracks that are no longer playable leave
    /// the queue, and tracks that joined the queue's source are appended
    /// after the rest of its playthrough. Everything else keeps its place
    /// — the view's sort order, a rolled shuffle, the curated Up Next.
    ///
    /// Only the library and a playlist can gain tracks: the runtime knows
    /// their membership. The other sources (Album, Artist, SmartPlaylist,
    /// PlaylistFolder, SearchResults, Duplicates, History) are lists the user started from a view;
    /// the runtime cannot re-derive them without UI context, so they only
    /// shed tracks.
    pub(super) fn refresh_playback_queue_track_ids(&mut self) {
        let unplayable: HashSet<PlayableId> = self
            .playback_queue
            .track_ids()
            .filter(|id| !self.playable_is_available(*id))
            .collect();
        if !unplayable.is_empty() {
            self.playback_queue.remove_tracks(&unplayable);
        }
        let joined = self.tracks_joining_queue_source();
        if !joined.is_empty() {
            self.playback_queue.append_to_source(&joined);
        }
    }

    /// The playable members of the queue's source that the queue does not
    /// hold yet, in the source's own order: id order for the library,
    /// entry order for a playlist.
    fn tracks_joining_queue_source(&self) -> Vec<PlayableId> {
        let queued: HashSet<PlayableId> = self
            .playback_queue
            .ordered_track_ids()
            .iter()
            .copied()
            .collect();
        match self.playback_queue.source() {
            PlaybackQueueSource::Library => self
                .playable_track_ids()
                .into_iter()
                .map(PlayableId::Library)
                .filter(|id| !queued.contains(id))
                .collect(),
            PlaybackQueueSource::Playlist(playlist_id) => {
                let Some(playlist) = self
                    .playlists()
                    .iter()
                    .find(|playlist| playlist.id == *playlist_id)
                else {
                    return Vec::new();
                };
                let mut entries: Vec<_> = playlist.entries.iter().collect();
                entries.sort_by_key(|entry| entry.position);
                entries
                    .into_iter()
                    .map(|entry| entry.track_id)
                    .filter(|id| self.track_is_playable(*id))
                    .map(PlayableId::Library)
                    .filter(|id| !queued.contains(id))
                    .collect()
            }
            PlaybackQueueSource::Album
            | PlaybackQueueSource::Artist
            | PlaybackQueueSource::SmartPlaylist(_)
            | PlaybackQueueSource::PlaylistFolder(_)
            | PlaybackQueueSource::SearchResults { .. }
            | PlaybackQueueSource::Duplicates
            | PlaybackQueueSource::History
            | PlaybackQueueSource::AudioCd => Vec::new(),
        }
    }
}

/// Library track ids as playables.
fn playables(track_ids: &[TrackId]) -> Vec<PlayableId> {
    track_ids.iter().copied().map(PlayableId::Library).collect()
}

pub(super) fn playback_shuffle_seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0)
}

fn track_display_name(track: &Track) -> Option<String> {
    track
        .metadata
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            track
                .location
                .path()
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .filter(|stem| !stem.trim().is_empty())
        })
}
