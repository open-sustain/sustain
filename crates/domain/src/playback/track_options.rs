// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::time::Duration;

/// How much louder or quieter than recorded a track plays, in percent:
/// from −100 %, silent, to +100 %, twice the recorded level.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct VolumeAdjustment(i8);

impl VolumeAdjustment {
    pub const MIN_PERCENT: i8 = -100;
    pub const MAX_PERCENT: i8 = 100;

    pub fn new(percent: i64) -> Option<Self> {
        let range = i64::from(Self::MIN_PERCENT)..=i64::from(Self::MAX_PERCENT);
        range.contains(&percent).then_some(Self(percent as i8))
    }

    pub fn from_clamped(percent: f64) -> Self {
        if !percent.is_finite() {
            return Self::default();
        }
        let clamped = percent
            .round()
            .clamp(f64::from(Self::MIN_PERCENT), f64::from(Self::MAX_PERCENT));
        Self(clamped as i8)
    }

    pub const fn percent(self) -> i8 {
        self.0
    }

    /// The factor the recorded signal is multiplied by.
    pub fn gain(self) -> f64 {
        1.0 + f64::from(self.0) / 100.0
    }
}

/// The part of a track that plays: from `start`, the beginning when there
/// is none, to `stop`, the end when there is none. A stop is always after
/// its start.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PlaybackRange {
    start: Option<Duration>,
    stop: Option<Duration>,
}

impl PlaybackRange {
    /// `None` when `stop` is not after `start`. A start at the very
    /// beginning is no start.
    pub fn new(start: Option<Duration>, stop: Option<Duration>) -> Option<Self> {
        let start = start.filter(|start| !start.is_zero());
        let plays_something = stop.is_none_or(|stop| stop > start.unwrap_or(Duration::ZERO));
        plays_something.then_some(Self { start, stop })
    }

    pub const fn start(self) -> Option<Duration> {
        self.start
    }

    pub const fn stop(self) -> Option<Duration> {
        self.stop
    }

    /// How long a track of `duration` plays for.
    pub fn played_duration(self, duration: Duration) -> Duration {
        let stop = self.stop.map_or(duration, |stop| stop.min(duration));
        stop.saturating_sub(self.start.unwrap_or(Duration::ZERO))
    }
}

/// How one track plays, whatever plays it. These live in the library
/// only: no tag carries them.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TrackPlaybackOptions {
    pub volume_adjustment: VolumeAdjustment,
    pub range: PlaybackRange,
    /// A shuffle passes over the track; it still plays in order, and
    /// when asked for.
    pub skip_when_shuffling: bool,
}

impl TrackPlaybackOptions {
    pub fn apply_change(&mut self, change: &TrackPlaybackOptionsChange) {
        if let Some(volume_adjustment) = change.volume_adjustment {
            self.volume_adjustment = volume_adjustment;
        }
        if let Some(range) = change.range {
            self.range = range;
        }
        if let Some(skip_when_shuffling) = change.skip_when_shuffling {
            self.skip_when_shuffling = skip_when_shuffling;
        }
    }
}

/// The options to give a track; `None` leaves one as it is.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TrackPlaybackOptionsChange {
    pub volume_adjustment: Option<VolumeAdjustment>,
    pub range: Option<PlaybackRange>,
    pub skip_when_shuffling: Option<bool>,
}

impl TrackPlaybackOptionsChange {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{
        PlaybackRange, TrackPlaybackOptions, TrackPlaybackOptionsChange, VolumeAdjustment,
    };

    #[test]
    fn a_volume_adjustment_spans_silence_to_twice_the_recorded_level() {
        assert_eq!(
            VolumeAdjustment::new(-100).map(VolumeAdjustment::gain),
            Some(0.0)
        );
        assert_eq!(VolumeAdjustment::default().gain(), 1.0);
        assert_eq!(
            VolumeAdjustment::new(100).map(VolumeAdjustment::gain),
            Some(2.0)
        );
        assert_eq!(VolumeAdjustment::new(101), None);
        assert_eq!(VolumeAdjustment::new(-101), None);
        assert_eq!(VolumeAdjustment::from_clamped(250.0).percent(), 100);
        assert_eq!(VolumeAdjustment::from_clamped(f64::NAN).percent(), 0);
    }

    #[test]
    fn a_range_stops_after_it_starts() {
        let seconds = Duration::from_secs;
        assert!(PlaybackRange::new(Some(seconds(10)), Some(seconds(20))).is_some());
        assert!(PlaybackRange::new(Some(seconds(10)), None).is_some());
        assert!(PlaybackRange::new(None, Some(seconds(20))).is_some());
        assert_eq!(
            PlaybackRange::new(Some(seconds(20)), Some(seconds(20))),
            None
        );
        assert_eq!(
            PlaybackRange::new(Some(seconds(30)), Some(seconds(20))),
            None
        );
        assert_eq!(PlaybackRange::new(None, Some(Duration::ZERO)), None);
        assert_eq!(
            PlaybackRange::new(Some(Duration::ZERO), None),
            Some(PlaybackRange::default())
        );
    }

    #[test]
    fn a_range_plays_for_what_lies_between_its_ends() {
        let seconds = Duration::from_secs;
        let whole = PlaybackRange::default();
        assert_eq!(whole.played_duration(seconds(200)), seconds(200));
        let middle = PlaybackRange::new(Some(seconds(30)), Some(seconds(90))).expect("range");
        assert_eq!(middle.played_duration(seconds(200)), seconds(60));
        let past_the_end =
            PlaybackRange::new(Some(seconds(30)), Some(seconds(900))).expect("range");
        assert_eq!(past_the_end.played_duration(seconds(200)), seconds(170));
        let starts_past_the_end = PlaybackRange::new(Some(seconds(300)), None).expect("range");
        assert_eq!(
            starts_past_the_end.played_duration(seconds(200)),
            Duration::ZERO
        );
    }

    #[test]
    fn a_change_leaves_the_options_it_does_not_name() {
        let mut options = TrackPlaybackOptions {
            volume_adjustment: VolumeAdjustment::new(40).expect("adjustment"),
            range: PlaybackRange::new(Some(Duration::from_secs(5)), None).expect("range"),
            skip_when_shuffling: false,
        };
        let before = options;

        options.apply_change(&TrackPlaybackOptionsChange {
            skip_when_shuffling: Some(true),
            ..TrackPlaybackOptionsChange::default()
        });

        assert_eq!(
            options,
            TrackPlaybackOptions {
                skip_when_shuffling: true,
                ..before
            }
        );
    }
}
