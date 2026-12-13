// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! How each track plays: its volume adjustment, the part of it that
//! plays, and whether a shuffle passes over it. Kept in the library only;
//! no tag carries these.

use std::collections::{HashMap, HashSet};

use sustain_domain::{PlayableId, TrackId, TrackPlaybackOptions, TrackPlaybackOptionsChange};

use crate::{ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult, TrackChange};

impl ApplicationRuntime {
    /// How `track_id` plays: the defaults, unless it was given options.
    pub fn track_playback_options(&self, track_id: TrackId) -> TrackPlaybackOptions {
        self.track_playback_options
            .get(&track_id)
            .copied()
            .unwrap_or_default()
    }

    /// Read every track's options from the library.
    pub(crate) fn reload_track_playback_options(&mut self) -> ApplicationRuntimeResult<()> {
        let Some(store) = self.library_store.as_ref() else {
            return Ok(());
        };
        let options = store
            .track_playback_options()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        self.adopt_track_playback_options(options);
        Ok(())
    }

    /// Take `options` as how the library's tracks play.
    pub(crate) fn adopt_track_playback_options(
        &mut self,
        options: HashMap<TrackId, TrackPlaybackOptions>,
    ) {
        self.track_playback_options = options;
        self.update_queue_exclusions();
    }

    /// Forget how the tracks no longer in the library played, as the
    /// store does when it deletes them: a track imported later can be
    /// given a deleted one's id.
    pub(crate) fn forget_playback_options_of_removed_tracks(&mut self) {
        let options = std::mem::take(&mut self.track_playback_options);
        let known = options.len();
        self.track_playback_options = options
            .into_iter()
            .filter(|(track_id, _)| self.library_track(*track_id).is_some())
            .collect();
        if self.track_playback_options.len() != known {
            self.update_queue_exclusions();
        }
    }

    /// See [`sustain_domain::ApplicationCommand::ChangeTrackPlaybackOptions`].
    /// The track being played takes a new volume adjustment at once; new
    /// start and stop times wait for its next play. Each changed track is
    /// recorded for the views, which mark the tracks a shuffle skips.
    pub(crate) fn change_track_playback_options(
        &mut self,
        track_ids: &[TrackId],
        change: &TrackPlaybackOptionsChange,
    ) -> ApplicationRuntimeResult<()> {
        let changed: Vec<(TrackId, TrackPlaybackOptions)> = track_ids
            .iter()
            .copied()
            .filter(|track_id| self.library_track(*track_id).is_some())
            .filter_map(|track_id| {
                let before = self.track_playback_options(track_id);
                let mut after = before;
                after.apply_change(change);
                (after != before).then_some((track_id, after))
            })
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        if let Some(store) = self.library_store.as_ref() {
            store
                .save_track_playback_options(&changed)
                .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        }
        let playing = self
            .playback_state()
            .playable()
            .and_then(PlayableId::library_track_id);
        for (track_id, options) in changed {
            if options == TrackPlaybackOptions::default() {
                self.track_playback_options.remove(&track_id);
            } else {
                self.track_playback_options.insert(track_id, options);
            }
            if playing == Some(track_id)
                && let Some(service) = self.playback_service.as_deref()
            {
                service.set_volume_adjustment(options.volume_adjustment);
            }
            self.record_track_change(track_id, TrackChange::playback_options());
        }
        self.update_queue_exclusions();
        Ok(())
    }

    /// Whether a shuffle passes over `track_id`.
    pub fn shuffle_skips(&self, track_id: TrackId) -> bool {
        self.track_playback_options(track_id).skip_when_shuffling
    }

    pub(crate) fn tracks_a_shuffle_skips(&self) -> HashSet<PlayableId> {
        self.track_playback_options
            .iter()
            .filter(|(_, options)| options.skip_when_shuffling)
            .map(|(track_id, _)| PlayableId::Library(*track_id))
            .collect()
    }

    pub(super) fn unchecked_tracks(&self) -> HashSet<PlayableId> {
        self.library_tracks
            .iter()
            .filter(|track| !track.checked)
            .map(|track| PlayableId::Library(track.id))
            .collect()
    }

    pub(super) fn update_queue_exclusions(&mut self) {
        let skipped = self.tracks_a_shuffle_skips();
        self.playback_queue
            .set_playback_exclusions(self.unchecked_tracks(), skipped);
    }
}
