// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::time::Duration;

use gtk::prelude::*;
use sustain_app_runtime::{
    PlaybackRange, TrackPlaybackOptions, TrackPlaybackOptionsChange, VolumeAdjustment,
};
use sustain_i18n::{gettext, pgettext, tr_format};

use super::details::InvalidField;
use super::form::{attach_field, attach_field_pair, number_entry};

const TIME_ENTRY_WIDTH_CHARS: i32 = 9;

/// How one song plays (#460, #461, #462): louder or quieter than
/// recorded, from a start time to a stop time, and passed over by a
/// shuffle or not. An empty time plays from the beginning, or to the end.
pub(super) struct OptionsPage {
    pub(super) widget: gtk::Grid,
    volume: gtk::Scale,
    start: gtk::Entry,
    stop: gtk::Entry,
    skip_when_shuffling: gtk::CheckButton,
}

impl OptionsPage {
    /// The options of a song lasting `duration`.
    pub(super) fn new(options: &TrackPlaybackOptions, duration: Option<Duration>) -> Self {
        let widget = gtk::Grid::new();
        widget.set_margin_top(10);
        widget.set_row_spacing(6);
        widget.set_column_spacing(10);
        widget.set_hexpand(true);

        let volume = volume_adjustment_scale();
        attach_field(&widget, 0, &gettext("Volume adjustment"), &volume);
        // Beside the slider, which is the top of its row: the marks are
        // under it.
        if let Some(label) = widget.child_at(0, 0) {
            label.set_valign(gtk::Align::Start);
        }
        let start = number_entry(None::<String>, TIME_ENTRY_WIDTH_CHARS);
        start.set_placeholder_text(Some(&format_time(Duration::ZERO)));
        let stop = number_entry(None::<String>, TIME_ENTRY_WIDTH_CHARS);
        attach_field_pair(
            &widget,
            1,
            (&pgettext("playback time", "Start"), &start),
            (&pgettext("playback time", "Stop"), &stop),
        );
        let skip_when_shuffling = gtk::CheckButton::with_label(&gettext("Skip when shuffling"));
        widget.attach(&skip_when_shuffling, 1, 2, 3, 1);

        let page = Self {
            widget,
            volume,
            start,
            stop,
            skip_when_shuffling,
        };
        page.reload(options, duration);
        page
    }

    pub(super) fn reload(&self, options: &TrackPlaybackOptions, duration: Option<Duration>) {
        let time_text = |time: Option<Duration>| time.map(format_time).unwrap_or_default();
        self.volume
            .set_value(f64::from(options.volume_adjustment.percent()));
        self.start.set_text(&time_text(options.range.start()));
        self.stop.set_text(&time_text(options.range.stop()));
        self.stop
            .set_placeholder_text(duration.map(format_time).as_deref());
        self.skip_when_shuffling
            .set_active(options.skip_when_shuffling);
    }

    /// The change the fields make to `baseline`, the options of a song
    /// lasting `duration`.
    pub(super) fn change(
        &self,
        baseline: &TrackPlaybackOptions,
        duration: Option<Duration>,
    ) -> Result<TrackPlaybackOptionsChange, InvalidField> {
        let invalid = |entry: &gtk::Entry, message: String| InvalidField {
            entry: entry.clone(),
            message,
        };
        let start = read_time(&self.start).map_err(|()| {
            let message = gettext("The start time must be a time such as 1:30.");
            invalid(&self.start, message)
        })?;
        let stop = read_time(&self.stop).map_err(|()| {
            let message = gettext("The stop time must be a time such as 1:30.");
            invalid(&self.stop, message)
        })?;
        if let (Some(start), Some(duration)) = (start, duration)
            && start >= duration
        {
            let message = gettext("The start time is past the end of the song.");
            return Err(invalid(&self.start, message));
        }
        // A stop at the end of the song, or past it, is no stop.
        let stop = stop.filter(|stop| duration.is_none_or(|duration| *stop < duration));
        let range = PlaybackRange::new(start, stop).ok_or_else(|| {
            let message = gettext("The stop time must be after the start time.");
            invalid(&self.stop, message)
        })?;
        let volume_adjustment = VolumeAdjustment::from_clamped(self.volume.value());
        let skip_when_shuffling = self.skip_when_shuffling.is_active();
        Ok(TrackPlaybackOptionsChange {
            volume_adjustment: (volume_adjustment != baseline.volume_adjustment)
                .then_some(volume_adjustment),
            range: (range != baseline.range).then_some(range),
            skip_when_shuffling: (skip_when_shuffling != baseline.skip_when_shuffling)
                .then_some(skip_when_shuffling),
        })
    }
}

/// A slider from −100 % to +100 % resting on no adjustment, in the
/// middle, as iTunes draws it. It shows the adjustment it is set to.
fn volume_adjustment_scale() -> gtk::Scale {
    let lowest = f64::from(VolumeAdjustment::MIN_PERCENT);
    let highest = f64::from(VolumeAdjustment::MAX_PERCENT);
    let scale = gtk::Scale::with_range(gtk::Orientation::Horizontal, lowest, highest, 1.0);
    // A new range sits at its lowest value.
    scale.set_value(0.0);
    scale.adjustment().set_page_increment(10.0);
    scale.set_round_digits(0);
    scale.set_hexpand(true);
    scale.set_draw_value(true);
    scale.set_value_pos(gtk::PositionType::Right);
    scale.set_format_value_func(|_, percent| volume_adjustment_text(percent));
    for mark in [lowest, 0.0, highest] {
        let label = volume_adjustment_text(mark);
        scale.add_mark(mark, gtk::PositionType::Bottom, Some(&label));
    }
    scale
}

fn volume_adjustment_text(percent: f64) -> String {
    match VolumeAdjustment::from_clamped(percent).percent() {
        0 => pgettext("volume adjustment", "None"),
        percent => tr_format!(
            // Translators: a volume adjustment, as in "+40%" or "-25%".
            pgettext("volume adjustment", "{percent}%"),
            percent = format!("{percent:+}")
        ),
    }
}

/// The time typed into `entry`: `None` for an empty one, `Err` for text
/// that is no time.
fn read_time(entry: &gtk::Entry) -> Result<Option<Duration>, ()> {
    let text = entry.text();
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    parse_time(text).map(Some).ok_or(())
}

/// `time` as minutes and seconds, `1:30`, with hours ahead of them from
/// an hour on and the fraction of a second there is, `1:30.5`.
fn format_time(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    let mut text = if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    };
    let milliseconds = time.subsec_millis();
    if milliseconds > 0 {
        text.push_str(format!(".{milliseconds:03}").trim_end_matches('0'));
    }
    text
}

/// The time `text` writes: seconds, `90` or `90.5`, minutes and seconds,
/// `1:30`, or hours, minutes and seconds, `1:02:03`, to the millisecond.
/// The fraction takes a comma as well as a point.
fn parse_time(text: &str) -> Option<Duration> {
    let mut parts: Vec<&str> = text.split(':').map(str::trim).collect();
    if parts.len() > 3 {
        return None;
    }
    let seconds = parts.pop()?.replace(',', ".");
    let is_decimal = seconds
        .chars()
        .all(|character| character.is_ascii_digit() || character == '.');
    if !is_decimal {
        return None;
    }
    let seconds: f64 = seconds.parse().ok()?;
    // Under a larger unit, minutes and seconds stay below sixty.
    if !parts.is_empty() && seconds >= 60.0 {
        return None;
    }
    let mut minutes: u64 = 0;
    for (index, part) in parts.iter().enumerate() {
        if !part.chars().all(|character| character.is_ascii_digit()) {
            return None;
        }
        let value: u64 = part.parse().ok()?;
        if index > 0 && value >= 60 {
            return None;
        }
        minutes = minutes.checked_mul(60)?.checked_add(value)?;
    }
    let milliseconds = (seconds * 1000.0).round();
    if milliseconds > 1e15 {
        return None;
    }
    minutes
        .checked_mul(60_000)?
        .checked_add(milliseconds as u64)
        .map(Duration::from_millis)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gtk::prelude::*;
    use sustain_app_runtime::{
        PlaybackRange, TrackPlaybackOptions, TrackPlaybackOptionsChange, VolumeAdjustment,
    };

    use super::{OptionsPage, format_time, parse_time};

    const FOUR_MINUTES: Option<Duration> = Some(Duration::from_secs(240));

    #[test]
    fn a_time_is_written_and_read_in_minutes_and_seconds() {
        let milliseconds = Duration::from_millis;
        for (text, time) in [
            ("0:00", 0),
            ("1:30", 90_000),
            ("1:30.5", 90_500),
            ("0:07.025", 7_025),
            ("1:02:03", 3_723_000),
        ] {
            assert_eq!(format_time(milliseconds(time)), text);
            assert_eq!(parse_time(text), Some(milliseconds(time)));
        }
        assert_eq!(parse_time("90"), Some(milliseconds(90_000)));
        assert_eq!(parse_time("90,5"), Some(milliseconds(90_500)));
        assert_eq!(parse_time(" 2 : 05 "), Some(milliseconds(125_000)));
        for not_a_time in [
            "", "abc", "1:75", "1:60:00", "1:2:3:4", "-5", "1:", ":", "1e3",
        ] {
            assert_eq!(parse_time(not_a_time), None, "{not_a_time:?}");
        }
    }

    #[test]
    fn the_page_shows_a_songs_options_and_changes_only_what_was_edited() {
        crate::test_support::with_gtk(|| {
            let options = TrackPlaybackOptions {
                volume_adjustment: VolumeAdjustment::new(-20).expect("adjustment"),
                range: PlaybackRange::new(Some(Duration::from_secs(10)), None).expect("range"),
                skip_when_shuffling: true,
            };
            let page = OptionsPage::new(&options, FOUR_MINUTES);

            assert_eq!(page.volume.value(), -20.0);
            assert_eq!(page.start.text(), "0:10");
            assert_eq!(page.stop.text(), "");
            assert_eq!(page.stop.placeholder_text().as_deref(), Some("4:00"));
            assert!(page.skip_when_shuffling.is_active());
            assert_eq!(
                page.change(&options, FOUR_MINUTES).ok(),
                Some(TrackPlaybackOptionsChange::default())
            );

            page.stop.set_text("3:30");
            page.volume.set_value(35.0);
            assert_eq!(
                page.change(&options, FOUR_MINUTES).ok(),
                Some(TrackPlaybackOptionsChange {
                    volume_adjustment: VolumeAdjustment::new(35),
                    range: PlaybackRange::new(
                        Some(Duration::from_secs(10)),
                        Some(Duration::from_secs(210))
                    ),
                    skip_when_shuffling: None,
                })
            );

            // Emptied times play the whole song again.
            page.start.set_text("");
            page.stop.set_text("");
            page.skip_when_shuffling.set_active(false);
            assert_eq!(
                page.change(&options, FOUR_MINUTES).ok(),
                Some(TrackPlaybackOptionsChange {
                    volume_adjustment: VolumeAdjustment::new(35),
                    range: Some(PlaybackRange::default()),
                    skip_when_shuffling: Some(false),
                })
            );
        });
    }

    #[test]
    fn times_that_play_nothing_are_refused_on_their_field() {
        crate::test_support::with_gtk(|| {
            let options = TrackPlaybackOptions::default();
            let page = OptionsPage::new(&options, FOUR_MINUTES);
            let refused_on = |page: &OptionsPage| {
                let invalid = page.change(&options, FOUR_MINUTES).err()?;
                Some(invalid.entry)
            };

            page.start.set_text("soon");
            assert_eq!(refused_on(&page), Some(page.start.clone()));
            page.start.set_text("4:00");
            assert_eq!(refused_on(&page), Some(page.start.clone()));
            page.start.set_text("2:00");
            page.stop.set_text("1:00");
            assert_eq!(refused_on(&page), Some(page.stop.clone()));
            page.stop.set_text("later");
            assert_eq!(refused_on(&page), Some(page.stop.clone()));

            // A stop past the end of the song is no stop.
            page.stop.set_text("9:00");
            assert_eq!(
                page.change(&options, FOUR_MINUTES).ok(),
                Some(TrackPlaybackOptionsChange {
                    range: PlaybackRange::new(Some(Duration::from_secs(120)), None),
                    ..TrackPlaybackOptionsChange::default()
                })
            );
        });
    }
}
