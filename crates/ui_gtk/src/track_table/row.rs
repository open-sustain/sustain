// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{path::Path, time::SystemTime};

use sustain_app_runtime::{
    ApplicationRuntime, Bpm, CollationKey, ListeningEvent, Track, TrackId, effective_sort_key,
};

use crate::util::non_empty_text;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AudioFileType {
    Flac,
    M4a,
    Mp4,
    Mp3,
    Ogg,
    Wav,
    Aiff,
    Unknown,
}

impl AudioFileType {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Flac => "FLAC",
            Self::M4a => "M4A",
            Self::Mp4 => "MP4",
            Self::Mp3 => "MP3",
            Self::Ogg => "OGG",
            Self::Wav => "WAV",
            Self::Aiff => "AIFF",
            Self::Unknown => "",
        }
    }

    fn from_path(path: &Path) -> Self {
        match path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("flac") => Self::Flac,
            Some("m4a") | Some("m4b") => Self::M4a,
            Some("mp4") => Self::Mp4,
            Some("mp3") => Self::Mp3,
            Some("ogg") | Some("oga") | Some("opus") => Self::Ogg,
            Some("wav") => Self::Wav,
            Some("aif") | Some("aiff") | Some("aifc") => Self::Aiff,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TrackTableRow {
    pub(crate) track_id: Option<TrackId>,
    pub(crate) track_name: String,
    pub(crate) artist: String,
    pub(crate) album: String,
    pub(crate) genre: String,
    /// The comments on one line: a table cell has no room for their line
    /// breaks.
    pub(crate) comments: String,
    pub(crate) has_lyrics: bool,
    /// Effective sort keys for the text columns, resolved at row-build
    /// time from the track's "sort as" tags and the live
    /// honor-sort-tags preference (issue #13), then built into a
    /// [`CollationKey`] once so the column comparators only compare. The keys
    /// order "The Beatles" under B while the row still displays as
    /// written.
    pub(super) track_name_sort_key: CollationKey,
    pub(super) artist_sort_key: CollationKey,
    pub(super) album_sort_key: CollationKey,
    /// The genre and the comments, keyed the same way; neither has a
    /// "sort as" tag.
    pub(super) genre_sort_key: CollationKey,
    pub(super) comments_sort_key: CollationKey,
    pub(crate) year: Option<i32>,
    pub(crate) bpm: Option<Bpm>,
    pub(crate) music_key: Option<String>,
    pub(crate) bitrate_kbps: Option<u32>,
    pub(super) bit_depth: Option<u8>,
    pub(super) file_type: AudioFileType,
    pub(crate) duration_seconds: u64,
    pub(crate) checked: bool,
    pub(crate) rating: u8,
    pub(crate) plays: u64,
    pub(crate) skips: u64,
    pub(crate) last_played: Option<SystemTime>,
    pub(crate) last_skipped: Option<SystemTime>,
    pub(crate) date_added: Option<SystemTime>,
    pub(crate) track_number: Option<u32>,
    pub(crate) file_size_bytes: u64,
    pub(crate) is_missing: bool,
    /// Whether a shuffle passes over the track (#478).
    pub(crate) skipped_when_shuffling: bool,
    pub(crate) placement: RowPlacement,
}

/// Where a row sits in the table that shows it, as opposed to the track it
/// shows. An in-place update of the track's data keeps the placement: the
/// track is still at the same place in the same playlist or group.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct RowPlacement {
    /// Authoritative position of this track inside the currently-displayed
    /// regular playlist, mirrored straight from
    /// [`sustain_app_runtime::PlaylistEntry::position`]. `None` for any row
    /// not sourced from a regular playlist (Songs view, Albums view's track
    /// list, Library / Smart Playlist selections, etc.). The status column
    /// sorts by this field, so its non-None value defines the "play order"
    /// the user can click back to after sorting by another column.
    pub(crate) playlist_position: Option<u32>,
    /// Optional stable band for derived grouped views such as Duplicates.
    /// `None` keeps ordinary alternating row striping.
    pub(crate) group_band: Option<bool>,
    /// When the listening-history entry the row shows played. `None` for
    /// any row not sourced from the history.
    pub(crate) played_at: Option<SystemTime>,
}

impl TrackTableRow {
    /// The row's duration column for `track`: whole seconds, 0 when unknown.
    pub(crate) fn duration_seconds_of(track: &Track) -> u64 {
        track
            .metadata
            .duration
            .map(|duration| duration.as_secs())
            .unwrap_or_default()
    }

    /// The row's size column for `track`: 0 when unknown.
    pub(crate) fn file_size_bytes_of(track: &Track) -> u64 {
        track.file_size_bytes.unwrap_or(0)
    }

    /// The row of `track` as `runtime`'s library holds it: sorted by its
    /// "sort as" tags when the preference says so, and marked when a
    /// shuffle passes over it.
    pub(crate) fn of_library_track(runtime: &ApplicationRuntime, track: &Track) -> Self {
        Self::from_track(
            track,
            runtime.settings().library.honor_sort_tags,
            runtime.shuffle_skips(track.id),
        )
    }

    pub(crate) fn from_track(
        track: &Track,
        honor_sort_tags: bool,
        skipped_when_shuffling: bool,
    ) -> Self {
        let track_name = non_empty_text(&track.metadata.title)
            .or_else(|| file_stem_text(track.location.path()))
            .unwrap_or_default();
        let artist = non_empty_text(&track.metadata.artist).unwrap_or_default();
        let album = non_empty_text(&track.metadata.album).unwrap_or_default();
        let track_name_sort_key = sort_key(
            track.metadata.title_sort.as_deref(),
            &track_name,
            honor_sort_tags,
        );
        let artist_sort_key = sort_key(
            track.metadata.artist_sort.as_deref(),
            &artist,
            honor_sort_tags,
        );
        let album_sort_key = sort_key(
            track.metadata.album_sort.as_deref(),
            &album,
            honor_sort_tags,
        );
        let genre = non_empty_text(&track.metadata.genre).unwrap_or_default();
        let genre_sort_key = CollationKey::new(&genre);
        let comments = track
            .metadata
            .comments
            .as_deref()
            .map(one_line)
            .unwrap_or_default();
        let comments_sort_key = CollationKey::new(&comments);
        Self {
            track_id: Some(track.id),
            track_name,
            artist,
            album,
            genre,
            comments,
            has_lyrics: track.has_lyrics(),
            track_name_sort_key,
            artist_sort_key,
            album_sort_key,
            genre_sort_key,
            comments_sort_key,
            year: track.metadata.year,
            bpm: track.metadata.bpm,
            music_key: track.metadata.key.map(|key| key.short_code().to_owned()),
            bitrate_kbps: track.metadata.bitrate_kbps,
            bit_depth: track.metadata.bit_depth,
            file_type: AudioFileType::from_path(track.location.path()),
            duration_seconds: Self::duration_seconds_of(track),
            checked: track.checked,
            rating: track.rating.stars(),
            plays: track.statistics.play_count,
            skips: track.statistics.skip_count,
            last_played: track.statistics.last_played_at,
            last_skipped: track.statistics.last_skipped_at,
            date_added: track.statistics.date_added_at,
            track_number: track.metadata.track_number,
            file_size_bytes: Self::file_size_bytes_of(track),
            is_missing: track.location.is_missing(),
            skipped_when_shuffling,
            placement: RowPlacement::default(),
        }
    }

    pub(crate) fn with_playlist_position(mut self, playlist_position: Option<u32>) -> Self {
        self.placement.playlist_position = playlist_position;
        self
    }

    pub(crate) fn with_group_band(mut self, group_band: bool) -> Self {
        self.placement.group_band = Some(group_band);
        self
    }

    /// The row of a listening-history entry that played at `at`.
    pub(crate) fn with_played_at(mut self, at: SystemTime) -> Self {
        self.placement.played_at = Some(at);
        self
    }

    /// The row of a listening-history entry whose track has left the
    /// library: what the entry recorded of it, and nothing to act on.
    pub(crate) fn from_departed_listening(event: &ListeningEvent) -> Self {
        let artist = non_empty_text(&event.artist).unwrap_or_default();
        let album = non_empty_text(&event.album).unwrap_or_default();
        Self {
            track_id: None,
            track_name_sort_key: CollationKey::new(&event.title),
            track_name: event.title.clone(),
            artist_sort_key: CollationKey::new(&artist),
            artist,
            album_sort_key: CollationKey::new(&album),
            album,
            genre: String::new(),
            genre_sort_key: CollationKey::new(""),
            comments: String::new(),
            comments_sort_key: CollationKey::new(""),
            has_lyrics: false,
            year: None,
            bpm: None,
            music_key: None,
            bitrate_kbps: None,
            bit_depth: None,
            file_type: AudioFileType::Unknown,
            duration_seconds: event.duration.map_or(0, |duration| duration.as_secs()),
            checked: true,
            rating: 0,
            plays: 0,
            skips: 0,
            last_played: None,
            last_skipped: None,
            date_added: None,
            track_number: None,
            file_size_bytes: 0,
            is_missing: false,
            skipped_when_shuffling: false,
            placement: RowPlacement::default(),
        }
        .with_played_at(event.at)
    }

    /// Show `updated`'s track data while keeping this row's placement.
    pub(super) fn update_track_data(&mut self, updated: &TrackTableRow) {
        *self = Self {
            placement: self.placement,
            ..updated.clone()
        };
    }
}

/// The effective sort key for a text column: the tag-derived "sort as"
/// value when the preference is on and one is present, otherwise the
/// already-resolved display string — keyed once so sorting compares
/// stored keys instead of folding the text again per comparison
/// (issue #13).
fn sort_key(sort_field: Option<&str>, display: &str, honor_sort_tags: bool) -> CollationKey {
    CollationKey::new(
        effective_sort_key(sort_field, Some(display), honor_sort_tags).unwrap_or(display),
    )
}

/// `text`'s lines joined by a space, blank lines dropped.
fn one_line(text: &str) -> String {
    if !text.contains(['\n', '\r']) {
        return text.trim().to_owned();
    }
    text.split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn file_stem_text(path: &Path) -> Option<String> {
    path.file_stem()
        .and_then(|file_stem| file_stem.to_str())
        .map(str::trim)
        .filter(|file_stem| !file_stem.is_empty())
        .map(ToOwned::to_owned)
}

#[cfg(test)]
impl TrackTableRow {
    /// A bare row for track `id`, named "Track {id}", for table tests.
    pub(crate) fn test_row(id: i64) -> Self {
        Self {
            track_id: TrackId::new(id),
            track_name: format!("Track {id}"),
            artist: String::new(),
            album: String::new(),
            genre: String::new(),
            comments: String::new(),
            has_lyrics: false,
            track_name_sort_key: CollationKey::new(&format!("Track {id}")),
            artist_sort_key: CollationKey::default(),
            album_sort_key: CollationKey::default(),
            genre_sort_key: CollationKey::default(),
            comments_sort_key: CollationKey::default(),
            year: None,
            bpm: None,
            music_key: None,
            bitrate_kbps: None,
            bit_depth: None,
            file_type: AudioFileType::Unknown,
            duration_seconds: 0,
            checked: true,
            rating: 0,
            plays: 0,
            skips: 0,
            last_played: None,
            last_skipped: None,
            date_added: None,
            track_number: None,
            file_size_bytes: 0,
            is_missing: false,
            skipped_when_shuffling: false,
            placement: RowPlacement::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use sustain_app_runtime::{
        CollationKey, PlayStatistics, Rating, Track, TrackId, TrackLocation, TrackMetadata,
        TrackRelativePath,
    };

    use super::TrackTableRow;

    #[test]
    fn text_columns_sort_by_sort_tags_only_while_honoring_them() {
        let track = Track {
            id: TrackId::new(1).expect("positive track id"),
            location: TrackLocation::available(
                TrackRelativePath::new(PathBuf::from("1.flac")).expect("valid relative path"),
            ),
            metadata: TrackMetadata {
                title: Some("Été".to_owned()),
                artist: Some("The Beatles".to_owned()),
                artist_sort: Some("Beatles, The".to_owned()),
                album: Some("Abbey Road".to_owned()),
                album_sort: Some("   ".to_owned()),
                genre: Some("Trip-Hop".to_owned()),
                ..TrackMetadata::default()
            },
            rating: Rating::default(),
            checked: true,
            statistics: PlayStatistics::default(),
            file_size_bytes: None,
            has_embedded_artwork: None,
            file_modified_at: None,
        };

        let honoring = TrackTableRow::from_track(&track, true, false);
        assert_eq!(honoring.artist, "The Beatles", "the display name stays");
        assert_eq!(honoring.artist_sort_key, CollationKey::new("beatles, the"));
        assert_eq!(
            honoring.album_sort_key,
            CollationKey::new("abbey road"),
            "a blank sort tag falls back to the display name"
        );
        assert_eq!(
            honoring.track_name_sort_key,
            CollationKey::new("été"),
            "sort keys fold case but keep accents"
        );
        assert_eq!(
            honoring.genre_sort_key,
            CollationKey::new("trip-hop"),
            "a genre has no sort tag but is keyed like the others"
        );

        let ignoring = TrackTableRow::from_track(&track, false, false);
        assert_eq!(ignoring.artist_sort_key, CollationKey::new("the beatles"));
    }

    #[test]
    fn comments_show_on_one_line() {
        let track = |comments: &str| Track {
            id: TrackId::new(1).expect("positive track id"),
            location: TrackLocation::available(
                TrackRelativePath::new(PathBuf::from("1.flac")).expect("valid relative path"),
            ),
            metadata: TrackMetadata {
                comments: Some(comments.to_owned()),
                ..TrackMetadata::default()
            },
            rating: Rating::default(),
            checked: true,
            statistics: PlayStatistics::default(),
            file_size_bytes: None,
            has_embedded_artwork: None,
            file_modified_at: None,
        };

        let row = TrackTableRow::from_track(&track("Warm-up\r\n\n  Slow build \n"), true, false);
        assert_eq!(row.comments, "Warm-up Slow build");
        assert_eq!(
            row.comments_sort_key,
            CollationKey::new("warm-up slow build")
        );

        let row = TrackTableRow::from_track(&track(" Closing "), true, false);
        assert_eq!(row.comments, "Closing");
    }
}
