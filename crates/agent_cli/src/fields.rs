// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The track fields an agent can change, named after the SQLite columns
//! that hold them.
//!
//! An agent reads the library database and writes back through Sustain, so
//! a field is the column of the same name and holds exactly what the column
//! does: what the agent read, it can put in `expect` unchanged.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use sustain_app_runtime::{Bpm, MusicalKey, Rating, Track, TrackPlaybackOptions, VolumeAdjustment};

use crate::value::Value;

/// The last second a date may name: the end of the year 9999.
const LATEST_UNIX_SECONDS: i64 = 253_402_300_799;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum Field {
    Title,
    Artist,
    Album,
    AlbumArtist,
    Composer,
    Grouping,
    Genre,
    TrackNumber,
    TrackTotal,
    DiscNumber,
    DiscTotal,
    Year,
    Compilation,
    BpmHundredths,
    MusicalKey,
    Comments,
    Lyrics,
    TitleSort,
    ArtistSort,
    AlbumSort,
    AlbumArtistSort,
    ComposerSort,
    Rating,
    Checked,
    DateAddedAtUnix,
    PlayCount,
    SkipCount,
    LastPlayedAtUnix,
    LastSkippedAtUnix,
    VolumeAdjustmentPercent,
    StartMs,
    StopMs,
    SkipWhenShuffling,
}

/// The table whose column holds a field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Table {
    Tracks,
    /// A track without a row here plays with the defaults: no volume
    /// adjustment, the whole track, not passed over by a shuffle.
    TrackPlaybackOptions,
}

impl Table {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Tracks => "tracks",
            Self::TrackPlaybackOptions => "track_playback_options",
        }
    }
}

impl Field {
    pub(crate) const ALL: [Self; 33] = [
        Self::Title,
        Self::Artist,
        Self::Album,
        Self::AlbumArtist,
        Self::Composer,
        Self::Grouping,
        Self::Genre,
        Self::TrackNumber,
        Self::TrackTotal,
        Self::DiscNumber,
        Self::DiscTotal,
        Self::Year,
        Self::Compilation,
        Self::BpmHundredths,
        Self::MusicalKey,
        Self::Comments,
        Self::Lyrics,
        Self::TitleSort,
        Self::ArtistSort,
        Self::AlbumSort,
        Self::AlbumArtistSort,
        Self::ComposerSort,
        Self::Rating,
        Self::Checked,
        Self::DateAddedAtUnix,
        Self::PlayCount,
        Self::SkipCount,
        Self::LastPlayedAtUnix,
        Self::LastSkippedAtUnix,
        Self::VolumeAdjustmentPercent,
        Self::StartMs,
        Self::StopMs,
        Self::SkipWhenShuffling,
    ];

    /// The name of the field and of its column.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::AlbumArtist => "album_artist",
            Self::Composer => "composer",
            Self::Grouping => "grouping",
            Self::Genre => "genre",
            Self::TrackNumber => "track_number",
            Self::TrackTotal => "track_total",
            Self::DiscNumber => "disc_number",
            Self::DiscTotal => "disc_total",
            Self::Year => "year",
            Self::Compilation => "compilation",
            Self::BpmHundredths => "bpm_hundredths",
            Self::MusicalKey => "musical_key",
            Self::Comments => "comments",
            Self::Lyrics => "lyrics",
            Self::TitleSort => "title_sort",
            Self::ArtistSort => "artist_sort",
            Self::AlbumSort => "album_sort",
            Self::AlbumArtistSort => "album_artist_sort",
            Self::ComposerSort => "composer_sort",
            Self::Rating => "rating",
            Self::Checked => "checked",
            Self::DateAddedAtUnix => "date_added_at_unix",
            Self::PlayCount => "play_count",
            Self::SkipCount => "skip_count",
            Self::LastPlayedAtUnix => "last_played_at_unix",
            Self::LastSkippedAtUnix => "last_skipped_at_unix",
            Self::VolumeAdjustmentPercent => "volume_adjustment_percent",
            Self::StartMs => "start_ms",
            Self::StopMs => "stop_ms",
            Self::SkipWhenShuffling => "skip_when_shuffling",
        }
    }

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }

    pub(crate) const fn table(self) -> Table {
        match self {
            Self::VolumeAdjustmentPercent
            | Self::StartMs
            | Self::StopMs
            | Self::SkipWhenShuffling => Table::TrackPlaybackOptions,
            _ => Table::Tracks,
        }
    }

    /// The name the field is the "sort as" name of. Left out of a metadata
    /// change, a sort name Sustain generated follows that name when the
    /// change gives it another value.
    pub(crate) const fn sort_name_of(self) -> Option<Self> {
        match self {
            Self::TitleSort => Some(Self::Title),
            Self::ArtistSort => Some(Self::Artist),
            Self::AlbumSort => Some(Self::Album),
            Self::AlbumArtistSort => Some(Self::AlbumArtist),
            Self::ComposerSort => Some(Self::Composer),
            _ => None,
        }
    }

    /// Whether changing the field writes the track's file tags, which
    /// needs the file to be there.
    pub(crate) const fn writes_tags(self) -> bool {
        !matches!(
            self,
            Self::Checked
                | Self::DateAddedAtUnix
                | Self::PlayCount
                | Self::SkipCount
                | Self::LastPlayedAtUnix
                | Self::LastSkippedAtUnix
                | Self::VolumeAdjustmentPercent
                | Self::StartMs
                | Self::StopMs
                | Self::SkipWhenShuffling
        )
    }

    /// Whether the library may hold no value for the field.
    const fn may_be_null(self) -> bool {
        !matches!(
            self,
            Self::Rating
                | Self::Checked
                | Self::PlayCount
                | Self::SkipCount
                | Self::VolumeAdjustmentPercent
                | Self::SkipWhenShuffling
        )
    }

    /// The column's SQLite type and what it accepts, for the schema.
    pub(crate) const fn description(self) -> (&'static str, &'static str) {
        match self {
            Self::Title
            | Self::Artist
            | Self::Album
            | Self::AlbumArtist
            | Self::Composer
            | Self::Grouping
            | Self::Genre
            | Self::Comments
            | Self::Lyrics => ("TEXT", "text; null clears it"),
            Self::TitleSort
            | Self::ArtistSort
            | Self::AlbumSort
            | Self::AlbumArtistSort
            | Self::ComposerSort => (
                "TEXT",
                "text; null clears it. Left unchanged, a sort name Sustain generated follows its display name when that changes",
            ),
            Self::TrackNumber | Self::TrackTotal | Self::DiscNumber | Self::DiscTotal => {
                ("INTEGER", "0 to 4294967295; null clears it")
            }
            Self::Year => ("INTEGER", "a year; null clears it"),
            Self::Compilation => ("INTEGER", "1 or 0; null clears it"),
            Self::BpmHundredths => (
                "INTEGER",
                "the tempo times 100 (12800 is 128 BPM), 1 to 65500. Set, it counts as typed by the user: analysis keeps it and it is written to the file's tags. null clears it and lets analysis measure it",
            ),
            Self::MusicalKey => (
                "TEXT",
                "one of C Db D Eb E F Gb G Ab A Bb B Cm C#m Dm Ebm Em Fm F#m Gm Abm Am Bbm Bm. Set, it counts as typed by the user: analysis keeps it and it is written to the file's tags. null clears it and lets analysis measure it",
            ),
            Self::Rating => ("INTEGER", "stars, 0 (unrated) to 5"),
            Self::Checked => (
                "INTEGER",
                "1 or 0: whether the track plays when its list plays",
            ),
            Self::DateAddedAtUnix => ("INTEGER", "Unix seconds; cannot be cleared"),
            Self::PlayCount | Self::SkipCount => ("INTEGER", "0 or more"),
            Self::LastPlayedAtUnix | Self::LastSkippedAtUnix => {
                ("INTEGER", "Unix seconds; null clears it")
            }
            Self::VolumeAdjustmentPercent => ("INTEGER", "-100 (silent) to 100 (twice as loud)"),
            Self::StartMs | Self::StopMs => (
                "INTEGER",
                "milliseconds from the start of the track, 1 or more; null plays from the beginning or to the end. The stop must come after the start",
            ),
            Self::SkipWhenShuffling => ("INTEGER", "1 or 0"),
        }
    }

    /// What the library holds for the field, as its column holds it.
    pub(crate) fn current(self, track: &Track, options: &TrackPlaybackOptions) -> Value {
        let metadata = &track.metadata;
        let whole = |value: Option<u32>| Value::integer(value.map(i64::from));
        match self {
            Self::Title => Value::text(metadata.title.as_deref()),
            Self::Artist => Value::text(metadata.artist.as_deref()),
            Self::Album => Value::text(metadata.album.as_deref()),
            Self::AlbumArtist => Value::text(metadata.album_artist.as_deref()),
            Self::Composer => Value::text(metadata.composer.as_deref()),
            Self::Grouping => Value::text(metadata.grouping.as_deref()),
            Self::Genre => Value::text(metadata.genre.as_deref()),
            Self::TrackNumber => whole(metadata.track_number),
            Self::TrackTotal => whole(metadata.track_total),
            Self::DiscNumber => whole(metadata.disc_number),
            Self::DiscTotal => whole(metadata.disc_total),
            Self::Year => Value::integer(metadata.year.map(i64::from)),
            Self::Compilation => Value::integer(metadata.compilation.map(i64::from)),
            Self::BpmHundredths => whole(metadata.bpm.map(Bpm::hundredths)),
            Self::MusicalKey => Value::text(metadata.key.map(MusicalKey::short_code)),
            Self::Comments => Value::text(metadata.comments.as_deref()),
            Self::Lyrics => Value::text(metadata.lyrics.as_deref()),
            Self::TitleSort => Value::text(metadata.title_sort.as_deref()),
            Self::ArtistSort => Value::text(metadata.artist_sort.as_deref()),
            Self::AlbumSort => Value::text(metadata.album_sort.as_deref()),
            Self::AlbumArtistSort => Value::text(metadata.album_artist_sort.as_deref()),
            Self::ComposerSort => Value::text(metadata.composer_sort.as_deref()),
            Self::Rating => Value::Integer(i64::from(track.rating.stars())),
            Self::Checked => Value::flag(track.checked),
            Self::DateAddedAtUnix => unix_seconds(track.statistics.date_added_at),
            Self::PlayCount => count(track.statistics.play_count),
            Self::SkipCount => count(track.statistics.skip_count),
            Self::LastPlayedAtUnix => unix_seconds(track.statistics.last_played_at),
            Self::LastSkippedAtUnix => unix_seconds(track.statistics.last_skipped_at),
            Self::VolumeAdjustmentPercent => {
                Value::Integer(i64::from(options.volume_adjustment.percent()))
            }
            Self::StartMs => milliseconds(options.range.start()),
            Self::StopMs => milliseconds(options.range.stop()),
            Self::SkipWhenShuffling => Value::flag(options.skip_when_shuffling),
        }
    }

    /// Whether `value` is one the library could hold for the field, which
    /// is what `expect` may name: a value it can be given, blank text, or
    /// no value at all where the library may hold none.
    pub(crate) fn check_expected(self, value: &Value) -> Result<(), String> {
        match value {
            Value::Null if self.may_be_null() => Ok(()),
            Value::Text(text) if text.trim().is_empty() && self.holds_free_text() => Ok(()),
            _ => self.assignment(value).map(|_| ()),
        }
    }

    const fn holds_free_text(self) -> bool {
        matches!(
            self,
            Self::Title
                | Self::Artist
                | Self::Album
                | Self::AlbumArtist
                | Self::Composer
                | Self::Grouping
                | Self::Genre
                | Self::Comments
                | Self::Lyrics
                | Self::TitleSort
                | Self::ArtistSort
                | Self::AlbumSort
                | Self::AlbumArtistSort
                | Self::ComposerSort
        )
    }

    /// The assignment of `value` to the field, or why it cannot be one.
    pub(crate) fn assignment(self, value: &Value) -> Result<Assignment, String> {
        Ok(match self {
            Self::Title => Assignment::Title(text(value)?),
            Self::Artist => Assignment::Artist(text(value)?),
            Self::Album => Assignment::Album(text(value)?),
            Self::AlbumArtist => Assignment::AlbumArtist(text(value)?),
            Self::Composer => Assignment::Composer(text(value)?),
            Self::Grouping => Assignment::Grouping(text(value)?),
            Self::Genre => Assignment::Genre(text(value)?),
            Self::TrackNumber => Assignment::TrackNumber(optional(value, whole_number)?),
            Self::TrackTotal => Assignment::TrackTotal(optional(value, whole_number)?),
            Self::DiscNumber => Assignment::DiscNumber(optional(value, whole_number)?),
            Self::DiscTotal => Assignment::DiscTotal(optional(value, whole_number)?),
            Self::Year => Assignment::Year(optional(value, year)?),
            Self::Compilation => Assignment::Compilation(optional(value, flag)?),
            Self::BpmHundredths => Assignment::Bpm(optional(value, tempo)?),
            Self::MusicalKey => Assignment::Key(optional(value, key)?),
            Self::Comments => Assignment::Comments(text(value)?),
            Self::Lyrics => Assignment::Lyrics(text(value)?),
            Self::TitleSort => Assignment::TitleSort(text(value)?),
            Self::ArtistSort => Assignment::ArtistSort(text(value)?),
            Self::AlbumSort => Assignment::AlbumSort(text(value)?),
            Self::AlbumArtistSort => Assignment::AlbumArtistSort(text(value)?),
            Self::ComposerSort => Assignment::ComposerSort(text(value)?),
            Self::Rating => Assignment::Rating(required(value, rating)?),
            Self::Checked => Assignment::Checked(required(value, flag)?),
            Self::DateAddedAtUnix => Assignment::DateAdded(
                required(value, moment).map_err(|error| cannot_clear(value, error))?,
            ),
            Self::PlayCount => Assignment::PlayCount(required(value, tally)?),
            Self::SkipCount => Assignment::SkipCount(required(value, tally)?),
            Self::LastPlayedAtUnix => Assignment::LastPlayed(optional(value, moment)?),
            Self::LastSkippedAtUnix => Assignment::LastSkipped(optional(value, moment)?),
            Self::VolumeAdjustmentPercent => {
                Assignment::VolumeAdjustment(required(value, volume_adjustment)?)
            }
            Self::StartMs => Assignment::Start(optional(value, offset)?),
            Self::StopMs => Assignment::Stop(optional(value, offset)?),
            Self::SkipWhenShuffling => Assignment::SkipWhenShuffling(required(value, flag)?),
        })
    }
}

/// A value given to a field, in the type the library keeps it in.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Assignment {
    Title(Option<String>),
    Artist(Option<String>),
    Album(Option<String>),
    AlbumArtist(Option<String>),
    Composer(Option<String>),
    Grouping(Option<String>),
    Genre(Option<String>),
    TrackNumber(Option<u32>),
    TrackTotal(Option<u32>),
    DiscNumber(Option<u32>),
    DiscTotal(Option<u32>),
    Year(Option<i32>),
    Compilation(Option<bool>),
    Bpm(Option<Bpm>),
    Key(Option<MusicalKey>),
    Comments(Option<String>),
    Lyrics(Option<String>),
    TitleSort(Option<String>),
    ArtistSort(Option<String>),
    AlbumSort(Option<String>),
    AlbumArtistSort(Option<String>),
    ComposerSort(Option<String>),
    Rating(Rating),
    Checked(bool),
    DateAdded(SystemTime),
    PlayCount(u64),
    SkipCount(u64),
    LastPlayed(Option<SystemTime>),
    LastSkipped(Option<SystemTime>),
    VolumeAdjustment(VolumeAdjustment),
    Start(Option<Duration>),
    Stop(Option<Duration>),
    SkipWhenShuffling(bool),
}

impl Assignment {
    pub(crate) const fn field(&self) -> Field {
        match self {
            Self::Title(_) => Field::Title,
            Self::Artist(_) => Field::Artist,
            Self::Album(_) => Field::Album,
            Self::AlbumArtist(_) => Field::AlbumArtist,
            Self::Composer(_) => Field::Composer,
            Self::Grouping(_) => Field::Grouping,
            Self::Genre(_) => Field::Genre,
            Self::TrackNumber(_) => Field::TrackNumber,
            Self::TrackTotal(_) => Field::TrackTotal,
            Self::DiscNumber(_) => Field::DiscNumber,
            Self::DiscTotal(_) => Field::DiscTotal,
            Self::Year(_) => Field::Year,
            Self::Compilation(_) => Field::Compilation,
            Self::Bpm(_) => Field::BpmHundredths,
            Self::Key(_) => Field::MusicalKey,
            Self::Comments(_) => Field::Comments,
            Self::Lyrics(_) => Field::Lyrics,
            Self::TitleSort(_) => Field::TitleSort,
            Self::ArtistSort(_) => Field::ArtistSort,
            Self::AlbumSort(_) => Field::AlbumSort,
            Self::AlbumArtistSort(_) => Field::AlbumArtistSort,
            Self::ComposerSort(_) => Field::ComposerSort,
            Self::Rating(_) => Field::Rating,
            Self::Checked(_) => Field::Checked,
            Self::DateAdded(_) => Field::DateAddedAtUnix,
            Self::PlayCount(_) => Field::PlayCount,
            Self::SkipCount(_) => Field::SkipCount,
            Self::LastPlayed(_) => Field::LastPlayedAtUnix,
            Self::LastSkipped(_) => Field::LastSkippedAtUnix,
            Self::VolumeAdjustment(_) => Field::VolumeAdjustmentPercent,
            Self::Start(_) => Field::StartMs,
            Self::Stop(_) => Field::StopMs,
            Self::SkipWhenShuffling(_) => Field::SkipWhenShuffling,
        }
    }

    /// The value as its column holds it once the assignment is made.
    pub(crate) fn value(&self) -> Value {
        let whole = |value: &Option<u32>| Value::integer(value.map(i64::from));
        match self {
            Self::Title(text)
            | Self::Artist(text)
            | Self::Album(text)
            | Self::AlbumArtist(text)
            | Self::Composer(text)
            | Self::Grouping(text)
            | Self::Genre(text)
            | Self::Comments(text)
            | Self::Lyrics(text)
            | Self::TitleSort(text)
            | Self::ArtistSort(text)
            | Self::AlbumSort(text)
            | Self::AlbumArtistSort(text)
            | Self::ComposerSort(text) => Value::text(text.as_deref()),
            Self::TrackNumber(number)
            | Self::TrackTotal(number)
            | Self::DiscNumber(number)
            | Self::DiscTotal(number) => whole(number),
            Self::Year(year) => Value::integer(year.map(i64::from)),
            Self::Compilation(compilation) => Value::integer(compilation.map(i64::from)),
            Self::Bpm(bpm) => whole(&bpm.map(Bpm::hundredths)),
            Self::Key(key) => Value::text(key.map(MusicalKey::short_code)),
            Self::Rating(rating) => Value::Integer(i64::from(rating.stars())),
            Self::Checked(flag) | Self::SkipWhenShuffling(flag) => Value::flag(*flag),
            Self::DateAdded(at) => unix_seconds(Some(*at)),
            Self::PlayCount(tally) | Self::SkipCount(tally) => count(*tally),
            Self::LastPlayed(at) | Self::LastSkipped(at) => unix_seconds(*at),
            Self::VolumeAdjustment(adjustment) => Value::Integer(i64::from(adjustment.percent())),
            Self::Start(offset) | Self::Stop(offset) => milliseconds(*offset),
        }
    }
}

fn text(value: &Value) -> Result<Option<String>, String> {
    match value {
        Value::Null => Ok(None),
        Value::Text(text) if text.trim().is_empty() => {
            Err("is blank: write null to clear it".to_owned())
        }
        Value::Text(text) => Ok(Some(text.clone())),
        Value::Integer(_) => Err("must be text".to_owned()),
    }
}

fn optional<T>(
    value: &Value,
    convert: impl FnOnce(&Value) -> Result<T, String>,
) -> Result<Option<T>, String> {
    match value {
        Value::Null => Ok(None),
        value => convert(value).map(Some),
    }
}

fn required<T>(
    value: &Value,
    convert: impl FnOnce(&Value) -> Result<T, String>,
) -> Result<T, String> {
    match value {
        Value::Null => Err("always holds a value".to_owned()),
        value => convert(value),
    }
}

fn cannot_clear(value: &Value, error: String) -> String {
    match value {
        Value::Null => "cannot be cleared".to_owned(),
        _ => error,
    }
}

fn integer(value: &Value) -> Result<i64, String> {
    match value {
        Value::Integer(integer) => Ok(*integer),
        _ => Err("must be a whole number".to_owned()),
    }
}

fn whole_number(value: &Value) -> Result<u32, String> {
    u32::try_from(integer(value)?).map_err(|_| "must be from 0 to 4294967295".to_owned())
}

fn year(value: &Value) -> Result<i32, String> {
    i32::try_from(integer(value)?).map_err(|_| "is not a year".to_owned())
}

fn flag(value: &Value) -> Result<bool, String> {
    match integer(value)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err("must be 1 or 0".to_owned()),
    }
}

fn tempo(value: &Value) -> Result<Bpm, String> {
    u32::try_from(integer(value)?)
        .ok()
        .and_then(Bpm::from_hundredths)
        .ok_or_else(|| "must be the tempo times 100, from 1 to 65500".to_owned())
}

fn key(value: &Value) -> Result<MusicalKey, String> {
    match value {
        Value::Text(code) => MusicalKey::from_short_code(code)
            .ok_or_else(|| format!("'{code}' is not one of the keys the library stores")),
        _ => Err("must be text".to_owned()),
    }
}

fn rating(value: &Value) -> Result<Rating, String> {
    u8::try_from(integer(value)?)
        .ok()
        .and_then(Rating::new)
        .ok_or_else(|| "must be from 0 to 5".to_owned())
}

fn moment(value: &Value) -> Result<SystemTime, String> {
    let seconds = integer(value)?;
    if !(0..=LATEST_UNIX_SECONDS).contains(&seconds) {
        return Err("must be Unix seconds from 0 to the end of the year 9999".to_owned());
    }
    u64::try_from(seconds)
        .ok()
        .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
        .ok_or_else(|| "is not a date".to_owned())
}

fn tally(value: &Value) -> Result<u64, String> {
    u64::try_from(integer(value)?).map_err(|_| "must be 0 or more".to_owned())
}

fn volume_adjustment(value: &Value) -> Result<VolumeAdjustment, String> {
    VolumeAdjustment::new(integer(value)?).ok_or_else(|| "must be from -100 to 100".to_owned())
}

fn offset(value: &Value) -> Result<Duration, String> {
    u64::try_from(integer(value)?)
        .ok()
        .filter(|milliseconds| *milliseconds > 0)
        .map(Duration::from_millis)
        .ok_or_else(|| {
            "must be 1 or more milliseconds: null is the beginning or the end".to_owned()
        })
}

/// A time as the library stores it: whole Unix seconds, none before 1970.
fn unix_seconds(at: Option<SystemTime>) -> Value {
    Value::integer(
        at.and_then(|at| at.duration_since(UNIX_EPOCH).ok())
            .and_then(|since| i64::try_from(since.as_secs()).ok()),
    )
}

fn count(tally: u64) -> Value {
    Value::Integer(i64::try_from(tally).unwrap_or(i64::MAX))
}

fn milliseconds(offset: Option<Duration>) -> Value {
    Value::integer(offset.and_then(|offset| i64::try_from(offset.as_millis()).ok()))
}

#[cfg(test)]
mod tests {
    use super::{Field, Value};

    fn example(field: Field) -> Value {
        match field {
            Field::MusicalKey => Value::Text("F#m".to_owned()),
            Field::BpmHundredths => Value::Integer(12_850),
            Field::Rating => Value::Integer(4),
            Field::Compilation | Field::Checked | Field::SkipWhenShuffling => Value::Integer(1),
            Field::DateAddedAtUnix | Field::LastPlayedAtUnix | Field::LastSkippedAtUnix => {
                Value::Integer(1_366_000_000)
            }
            Field::VolumeAdjustmentPercent => Value::Integer(-35),
            Field::StartMs | Field::StopMs => Value::Integer(12_345),
            Field::TrackNumber
            | Field::TrackTotal
            | Field::DiscNumber
            | Field::DiscTotal
            | Field::PlayCount
            | Field::SkipCount => Value::Integer(7),
            Field::Year => Value::Integer(1997),
            _ => Value::Text("Drum & Bass".to_owned()),
        }
    }

    #[test]
    fn every_field_is_named_after_its_column_and_found_by_it() {
        for field in Field::ALL {
            assert_eq!(Field::named(field.name()), Some(field));
        }
        assert_eq!(Field::named("relative_path"), None, "not editable");
    }

    #[test]
    fn an_assigned_value_reads_back_as_the_column_holds_it() {
        for field in Field::ALL {
            let value = example(field);
            let assignment = field.assignment(&value).expect("a valid value");
            assert_eq!(assignment.field(), field);
            assert_eq!(assignment.value(), value, "{}", field.name());
            assert_eq!(field.check_expected(&value), Ok(()), "{}", field.name());
        }
    }

    #[test]
    fn a_value_the_library_cannot_hold_is_refused() {
        let refused = [
            (Field::Title, Value::Text("  ".to_owned())),
            (Field::Title, Value::Integer(3)),
            (Field::Rating, Value::Integer(6)),
            (Field::Rating, Value::Null),
            (Field::Checked, Value::Integer(2)),
            (Field::MusicalKey, Value::Text("8A".to_owned())),
            (Field::BpmHundredths, Value::Integer(0)),
            (Field::DateAddedAtUnix, Value::Null),
            (Field::DateAddedAtUnix, Value::Integer(-1)),
            (Field::PlayCount, Value::Integer(-1)),
            (Field::VolumeAdjustmentPercent, Value::Integer(101)),
            (Field::StartMs, Value::Integer(0)),
            (Field::TrackNumber, Value::Integer(-1)),
        ];
        for (field, value) in refused {
            assert!(
                field.assignment(&value).is_err(),
                "{} = {value:?}",
                field.name()
            );
        }
    }

    #[test]
    fn expect_may_name_what_the_library_holds_but_cannot_be_given() {
        assert_eq!(
            Field::Title.check_expected(&Value::Text(String::new())),
            Ok(())
        );
        assert_eq!(Field::DateAddedAtUnix.check_expected(&Value::Null), Ok(()));
        assert!(Field::Rating.check_expected(&Value::Null).is_err());
        assert!(
            Field::MusicalKey
                .check_expected(&Value::Text("8A".to_owned()))
                .is_err()
        );
    }

    #[test]
    fn only_listening_and_playback_fields_leave_the_file_alone() {
        let without_tags: Vec<&str> = Field::ALL
            .into_iter()
            .filter(|field| !field.writes_tags())
            .map(Field::name)
            .collect();
        assert_eq!(
            without_tags,
            [
                "checked",
                "date_added_at_unix",
                "play_count",
                "skip_count",
                "last_played_at_unix",
                "last_skipped_at_unix",
                "volume_adjustment_percent",
                "start_ms",
                "stop_ms",
                "skip_when_shuffling",
            ]
        );
    }
}
