// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::path::PathBuf;

use super::{PlayableId, PlaybackRange, TrackPlaybackOptions, VolumeAdjustment};

/// What the playback backend is asked to play: the playable, where its
/// audio is read from, and how it plays.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlaybackSource {
    pub track_id: PlayableId,
    pub location: PlaybackLocation,
    pub volume_adjustment: VolumeAdjustment,
    pub range: PlaybackRange,
}

/// Where a playable's audio is read from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaybackLocation {
    /// An audio file of the library.
    File(PathBuf),
    /// A track of the audio CD in the optical drive at `device`.
    AudioCd { device: PathBuf, track_number: u32 },
}

impl PlaybackSource {
    /// The whole of `location`, at its recorded level.
    pub fn new(track_id: PlayableId, location: PlaybackLocation) -> Self {
        Self {
            track_id,
            location,
            volume_adjustment: VolumeAdjustment::default(),
            range: PlaybackRange::default(),
        }
    }

    /// A library file.
    pub fn file(track_id: PlayableId, path: impl Into<PathBuf>) -> Self {
        Self::new(track_id, PlaybackLocation::File(path.into()))
    }

    /// The source, played as `options` ask.
    pub fn with_options(mut self, options: &TrackPlaybackOptions) -> Self {
        self.volume_adjustment = options.volume_adjustment;
        self.range = options.range;
        self
    }
}
