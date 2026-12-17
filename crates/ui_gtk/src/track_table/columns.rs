// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::cmp::Ordering as CmpOrdering;
use std::time::SystemTime;

use sustain_app_runtime::compare_optional_text;
use sustain_i18n::{gettext, pgettext};

use super::inline_edit::EditableField;
use super::row::TrackTableRow;
use crate::date_format::format_system_time_short;
use crate::util::bit_depth_text;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum TrackTableColumn {
    TrackName,
    Artist,
    Album,
    Genre,
    Comments,
    Lyrics,
    Year,
    Bpm,
    MusicKey,
    Bitrate,
    BitDepth,
    FileType,
    Duration,
    Rating,
    Plays,
    Skips,
    LastPlayed,
    LastSkipped,
    DateAdded,
    TrackNumber,
    /// When a listening-history entry played; only the History table has
    /// it.
    DatePlayed,
}

pub(super) const TRACK_TABLE_COLUMNS: &[TrackTableColumn] = &[
    TrackTableColumn::TrackName,
    TrackTableColumn::Artist,
    TrackTableColumn::Album,
    TrackTableColumn::Genre,
    TrackTableColumn::Comments,
    TrackTableColumn::Lyrics,
    TrackTableColumn::Year,
    TrackTableColumn::Bpm,
    TrackTableColumn::MusicKey,
    TrackTableColumn::Bitrate,
    TrackTableColumn::BitDepth,
    TrackTableColumn::FileType,
    TrackTableColumn::Duration,
    TrackTableColumn::Rating,
    TrackTableColumn::Plays,
    TrackTableColumn::Skips,
    TrackTableColumn::LastPlayed,
    TrackTableColumn::LastSkipped,
    TrackTableColumn::DateAdded,
    TrackTableColumn::TrackNumber,
];

/// The listening history's columns: when each entry played, then every
/// other table's.
pub(super) fn history_table_columns() -> Vec<TrackTableColumn> {
    std::iter::once(TrackTableColumn::DatePlayed)
        .chain(TRACK_TABLE_COLUMNS.iter().copied())
        .collect()
}

impl TrackTableColumn {
    pub(super) fn title(self) -> String {
        match self {
            Self::TrackName => gettext("Track Name"),
            Self::Artist => gettext("Artist"),
            Self::Album => gettext("Album"),
            Self::Genre => gettext("Genre"),
            Self::Comments => gettext("Comments"),
            Self::Lyrics => gettext("Lyrics"),
            Self::Year => gettext("Year"),
            Self::Bpm => gettext("BPM"),
            Self::MusicKey => pgettext("musical key", "Key"),
            Self::Bitrate => gettext("Bitrate"),
            Self::BitDepth => gettext("Bit Depth"),
            Self::FileType => pgettext("file type column", "Type"),
            Self::Duration => gettext("Duration"),
            Self::Rating => gettext("Rating"),
            Self::Plays => gettext("Plays"),
            Self::Skips => gettext("Skips"),
            Self::LastPlayed => gettext("Last Played"),
            Self::LastSkipped => gettext("Last Skipped"),
            Self::DateAdded => gettext("Date Added"),
            Self::TrackNumber => gettext("Track #"),
            Self::DatePlayed => gettext("Date Played"),
        }
    }

    pub(super) fn action_name(self) -> &'static str {
        match self {
            Self::TrackName => "track_name",
            Self::Artist => "artist",
            Self::Album => "album",
            Self::Genre => "genre",
            Self::Comments => "comments",
            Self::Lyrics => "lyrics",
            Self::Year => "year",
            Self::Bpm => "bpm",
            Self::MusicKey => "music_key",
            Self::Bitrate => "bitrate",
            Self::BitDepth => "bit_depth",
            Self::FileType => "file_type",
            Self::Duration => "duration",
            Self::Rating => "rating",
            Self::Plays => "plays",
            Self::Skips => "skips",
            Self::LastPlayed => "last_played",
            Self::LastSkipped => "last_skipped",
            Self::DateAdded => "date_added",
            Self::TrackNumber => "track_number",
            Self::DatePlayed => "date_played",
        }
    }

    pub(super) fn default_width(self) -> i32 {
        match self {
            Self::TrackName => 220,
            Self::Artist => 150,
            Self::Album => 170,
            Self::Genre => 120,
            Self::Comments => 200,
            Self::Lyrics => 72,
            Self::Year => 72,
            Self::Bpm => 72,
            Self::MusicKey => 64,
            Self::Bitrate => 90,
            Self::BitDepth => 86,
            Self::FileType => 72,
            Self::Duration => 86,
            Self::Rating => 94,
            Self::Plays => 76,
            Self::Skips => 76,
            Self::LastPlayed => 120,
            Self::LastSkipped => 120,
            Self::DateAdded => 120,
            Self::TrackNumber => 86,
            Self::DatePlayed => 140,
        }
    }

    pub(super) fn expands(self) -> bool {
        false
    }

    pub(super) fn default_visible(self) -> bool {
        // Skips and Last Skipped exist for users who care about the
        // signal but are noisier than most tracks need, so they ship
        // off by default. The user surfaces them through the column
        // selector menu like any other optional column. Music Key is
        // a niche analysis output most listeners don't think in terms
        // of, so it ships off by default too, as does Bit Depth, which
        // only lossless files have. Comments, as in iTunes, are there
        // for the users who organize with them.
        !matches!(
            self,
            Self::Skips
                | Self::LastSkipped
                | Self::MusicKey
                | Self::Lyrics
                | Self::BitDepth
                | Self::Comments
        )
    }

    /// The metadata field this column edits inline, or `None` for columns
    /// that are derived, statistical, or otherwise read-only (Bitrate, Bit Depth,
    /// Type, Duration, Rating — which has its own star widget — Plays,
    /// Skips, Last Played, Last Skipped, Date Added).
    pub(super) fn editable_field(self) -> Option<EditableField> {
        match self {
            Self::TrackName => Some(EditableField::Title),
            Self::Artist => Some(EditableField::Artist),
            Self::Album => Some(EditableField::Album),
            Self::Genre => Some(EditableField::Genre),
            Self::Comments => Some(EditableField::Comments),
            Self::Year => Some(EditableField::Year),
            Self::Bpm => Some(EditableField::Bpm),
            Self::MusicKey => Some(EditableField::Key),
            Self::TrackNumber => Some(EditableField::TrackNumber),
            Self::Bitrate
            | Self::BitDepth
            | Self::FileType
            | Self::Lyrics
            | Self::Duration
            | Self::Rating
            | Self::Plays
            | Self::Skips
            | Self::LastPlayed
            | Self::LastSkipped
            | Self::DateAdded
            | Self::DatePlayed => None,
        }
    }

    pub(super) fn xalign(self) -> f32 {
        match self {
            Self::TrackName
            | Self::Artist
            | Self::Album
            | Self::Genre
            | Self::Comments
            | Self::Lyrics
            | Self::FileType
            | Self::LastPlayed
            | Self::LastSkipped
            | Self::DateAdded
            | Self::DatePlayed => 0.0,
            Self::MusicKey => 0.5,
            Self::Year
            | Self::Bpm
            | Self::Bitrate
            | Self::BitDepth
            | Self::Duration
            | Self::Rating
            | Self::Plays
            | Self::Skips
            | Self::TrackNumber => 1.0,
        }
    }

    pub(super) fn text(self, row: &TrackTableRow) -> String {
        match self {
            Self::TrackName => row.track_name.clone(),
            Self::Artist => row.artist.clone(),
            Self::Album => row.album.clone(),
            Self::Genre => row.genre.clone(),
            Self::Comments => row.comments.clone(),
            Self::Lyrics => yes_no_text(row.has_lyrics),
            Self::Year => optional_number_text(row.year),
            Self::Bpm => optional_number_text(row.bpm),
            Self::MusicKey => row.music_key.clone().unwrap_or_default(),
            Self::Bitrate => row
                .bitrate_kbps
                .map(|bitrate| format!("{bitrate} kbps"))
                .unwrap_or_default(),
            Self::BitDepth => row.bit_depth.map(bit_depth_text).unwrap_or_default(),
            Self::FileType => row.file_type.label().to_owned(),
            Self::Duration => track_duration_text(row.duration_seconds),
            Self::Rating => row.rating.to_string(),
            Self::Plays => row.plays.to_string(),
            Self::Skips => row.skips.to_string(),
            Self::LastPlayed => optional_date_text(row.last_played),
            Self::LastSkipped => optional_date_text(row.last_skipped),
            Self::DateAdded => optional_date_text(row.date_added),
            Self::TrackNumber => optional_number_text(row.track_number),
            Self::DatePlayed => optional_date_text(row.placement.played_at),
        }
    }

    pub(super) fn compare(self, left: &TrackTableRow, right: &TrackTableRow) -> CmpOrdering {
        match self {
            // Text columns order by keys collated at row-build time, so a
            // whole-table sort does no per-comparison normalization. The
            // columns with parallel "sort as" tags resolve them into their
            // keys (issue #13), so "The Beatles" files under B.
            Self::TrackName => left.track_name_sort_key.cmp(&right.track_name_sort_key),
            Self::Artist => left.artist_sort_key.cmp(&right.artist_sort_key),
            Self::Album => left.album_sort_key.cmp(&right.album_sort_key),
            Self::Genre => left.genre_sort_key.cmp(&right.genre_sort_key),
            Self::Comments => left.comments_sort_key.cmp(&right.comments_sort_key),
            Self::Lyrics => left.has_lyrics.cmp(&right.has_lyrics),
            Self::Year => left.year.cmp(&right.year),
            Self::Bpm => left.bpm.cmp(&right.bpm),
            Self::MusicKey => {
                compare_optional_text(left.music_key.as_deref(), right.music_key.as_deref())
            }
            Self::Bitrate => left.bitrate_kbps.cmp(&right.bitrate_kbps),
            Self::BitDepth => left.bit_depth.cmp(&right.bit_depth),
            Self::FileType => left.file_type.label().cmp(right.file_type.label()),
            Self::Duration => left.duration_seconds.cmp(&right.duration_seconds),
            Self::Rating => left.rating.cmp(&right.rating),
            Self::Plays => left.plays.cmp(&right.plays),
            Self::Skips => left.skips.cmp(&right.skips),
            Self::LastPlayed => left.last_played.cmp(&right.last_played),
            Self::LastSkipped => left.last_skipped.cmp(&right.last_skipped),
            Self::DateAdded => left.date_added.cmp(&right.date_added),
            Self::TrackNumber => left.track_number.cmp(&right.track_number),
            Self::DatePlayed => left.placement.played_at.cmp(&right.placement.played_at),
        }
    }
}

fn optional_number_text<T: std::fmt::Display>(value: Option<T>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

fn yes_no_text(value: bool) -> String {
    if value { gettext("Yes") } else { gettext("No") }
}

fn optional_date_text(value: Option<SystemTime>) -> String {
    value.and_then(format_system_time_short).unwrap_or_default()
}

fn track_duration_text(duration_seconds: u64) -> String {
    let hours = duration_seconds / 3_600;
    let minutes = duration_seconds % 3_600 / 60;
    let seconds = duration_seconds % 60;

    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_columns_match_the_product_contract() {
        let titles: Vec<String> = TRACK_TABLE_COLUMNS
            .iter()
            .map(|column| column.title())
            .collect();

        assert_eq!(
            titles,
            vec![
                "Track Name",
                "Artist",
                "Album",
                "Genre",
                "Comments",
                "Lyrics",
                "Year",
                "BPM",
                "Key",
                "Bitrate",
                "Bit Depth",
                "Type",
                "Duration",
                "Rating",
                "Plays",
                "Skips",
                "Last Played",
                "Last Skipped",
                "Date Added",
                "Track #",
            ]
        );
    }

    #[test]
    fn table_columns_have_stable_action_names() {
        let action_names: Vec<&str> = TRACK_TABLE_COLUMNS
            .iter()
            .map(|column| column.action_name())
            .collect();

        assert_eq!(
            action_names,
            vec![
                "track_name",
                "artist",
                "album",
                "genre",
                "comments",
                "lyrics",
                "year",
                "bpm",
                "music_key",
                "bitrate",
                "bit_depth",
                "file_type",
                "duration",
                "rating",
                "plays",
                "skips",
                "last_played",
                "last_skipped",
                "date_added",
                "track_number",
            ]
        );
    }

    #[test]
    fn track_duration_text_uses_minutes_until_an_hour() {
        assert_eq!(track_duration_text(244), "4:04");
    }

    #[test]
    fn track_duration_text_uses_hours_when_needed() {
        assert_eq!(track_duration_text(3_904), "1:05:04");
    }

    #[test]
    fn lyrics_column_is_hidden_by_default_and_uses_yes_no_text() {
        assert!(!TrackTableColumn::Lyrics.default_visible());
        assert_eq!(yes_no_text(true), "Yes");
        assert_eq!(yes_no_text(false), "No");
    }
}
