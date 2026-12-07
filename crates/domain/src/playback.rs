// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::time::Duration;

use crate::TrackId;

mod options;
mod playable;
mod queue;
mod shuffle;
mod source;
mod track_options;
mod volume;

pub use options::{PlaybackOptions, RepeatMode, ShuffleMode};
pub use playable::PlayableId;
pub use queue::{
    LazyPickContext, PlaybackQueue, PlaybackQueueEntry, PlaybackQueueEntryKind,
    PlaybackQueueRequest, PlaybackQueueSource,
};
pub use source::{PlaybackLocation, PlaybackSource};
pub use track_options::{
    PlaybackRange, TrackPlaybackOptions, TrackPlaybackOptionsChange, VolumeAdjustment,
};
pub use volume::VolumePercent;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaybackCommand {
    /// Start playback at `track_id` and set the play queue from `queue`.
    /// The queue request is part of the command — not derived inside the
    /// runtime — so the caller (UI / MPRIS / test) decides what context
    /// the activation runs in. Activating a track from the Songs view
    /// passes the library as the view lists it; activating from a
    /// playlist passes the playlist's tracks so auto-advance stays within
    /// the playlist.
    PlayTrack {
        track_id: TrackId,
        queue: PlaybackQueueRequest,
    },
    /// Play a whole list — a playlist, folder, album — from its start:
    /// in order with shuffle off, or with Pure shuffle from a random
    /// track. The Play and Shuffle controls of every list dispatch this.
    /// Neither playback nor the shuffle mode changes when the list holds
    /// no playable track.
    PlayList {
        queue: PlaybackQueueRequest,
        shuffle: bool,
    },
    /// Start playback at an already-upcoming queue entry without rebuilding
    /// the queue. Dispatched by double-clicking a row in the queue popover so
    /// the existing curated region and source continuation remain intact.
    /// No-op when `track_id` is no longer upcoming by the time the command is
    /// handled.
    PlayQueueTrack(PlayableId),
    /// Go back to the queue entry `steps_back` entries behind the current
    /// one, 1 being the one Previous steps to, without rebuilding the
    /// queue. Dispatched by picking a track in the list the Previous
    /// button opens. No-op when that entry is no longer `track_id` by the
    /// time the command is handled: playback moved on under the list.
    PlayEarlierQueueEntry {
        steps_back: usize,
        track_id: PlayableId,
    },
    PlayPreviousTrack,
    /// Auto-advance to the next track. Used by the GStreamer EOS callback
    /// when the current track ends naturally. NOT a user-initiated skip;
    /// does not affect skip statistics.
    PlayNextTrack,
    /// User-initiated skip of the currently playing track. Counts as a
    /// skip (increments `skip_count`, sets `last_skipped_at`) when the
    /// play threshold has not yet been reached, then advances to the
    /// next track. Dispatched by the titlebar Next button and any other
    /// surface where the user is explicitly choosing to abandon the
    /// current track in favor of the next one (e.g. media-key Next).
    SkipCurrentTrack,
    /// Insert explicitly requested tracks at the head of the curated Up
    /// Next region, immediately after the current track.
    EnqueueNext(Vec<TrackId>),
    /// Append explicitly requested tracks to the tail of the curated Up
    /// Next region, before the source playthrough continuation.
    EnqueueLast(Vec<TrackId>),
    /// Remove a single upcoming track, queued by hand or coming from the
    /// source, without disturbing the rest of the play order or the
    /// shuffle seed (see [`PlaybackQueue::remove_from_queue`]). Dispatched
    /// by the queue popover's per-track remove control.
    RemoveFromQueue(PlayableId),
    /// Remove every explicitly queued Up Next track, leaving the current
    /// track playing and the source continuation in place. Dispatched by
    /// the queue popover's Clear Queue button.
    ClearQueue,
    /// Move one upcoming track immediately before or after another; it and
    /// every upcoming track above it join Up Next (see
    /// [`PlaybackQueue::move_within_queue`]). Dispatched by the queue
    /// popover's drag-to-reorder.
    ReorderQueue {
        track_id: PlayableId,
        target_track_id: PlayableId,
        place_after: bool,
    },
    /// Re-derive the play queue from `request` while keeping the currently
    /// playing track and transport state untouched. Dispatched when the
    /// browsing context that defined the queue widens — e.g. the search
    /// filter is cleared after the user played a track from a narrow
    /// result set — so auto-advance continues through the full view
    /// instead of stopping at the end of the now-stale filtered queue
    /// (#78). No-op when nothing is playing, when the widened queue would
    /// not contain the playing track (the browsing context changed out
    /// from under it), or when the resolved track pool is unchanged.
    RepopulateQueue(PlaybackQueueRequest),
    /// The list that defined the queue was re-sorted: adopt `request`'s
    /// order for the source playthrough (see
    /// [`PlaybackQueue::reorder_source`]). No-op unless the request names
    /// the queue's source, so re-sorting any other list — another
    /// playlist, another search — never touches the queue.
    ResortQueue(PlaybackQueueRequest),
    /// Advance to the next mode in the shuffle cycle
    /// (`Off → Pure → Smart → Off`). The transport's shuffle button
    /// dispatches this on every click.
    CycleShuffleMode,
    /// Explicitly set the shuffle mode without relying on the caller's
    /// view of the current option state. Used by source-specific Play /
    /// Shuffle controls that always want a definite outcome (e.g. the
    /// Album header's "Shuffle" button always wants Pure).
    SetShuffleMode(ShuffleMode),
    /// Advance to the next mode in the repeat cycle
    /// (`Off → All → One → Off`). The transport's repeat button
    /// dispatches this on every click.
    CycleRepeatMode,
    Pause,
    Resume,
    TogglePlayPause,
    Stop,
    Seek(Duration),
    SetVolume(VolumePercent),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum PlaybackState {
    #[default]
    Stopped,
    Loading {
        track_id: PlayableId,
    },
    Playing {
        track_id: PlayableId,
        position: Duration,
    },
    Paused {
        track_id: PlayableId,
        position: Duration,
    },
}

impl PlaybackState {
    /// What is loading, playing or paused, if anything.
    pub fn playable(&self) -> Option<PlayableId> {
        match self {
            Self::Loading { track_id }
            | Self::Playing { track_id, .. }
            | Self::Paused { track_id, .. } => Some(*track_id),
            Self::Stopped => None,
        }
    }
}
