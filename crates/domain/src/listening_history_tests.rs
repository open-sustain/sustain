// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::{
    ListeningEvent, ListeningEventKind, RankedAlbum, RankedName, YearRetrospective, listening_years,
};
use crate::{
    PlayStatistics, Rating, Track, TrackId, TrackLocation, TrackMetadata, TrackRelativePath,
};

/// 365-day years from 1970: enough for these tests' instants.
fn year_of(at: SystemTime) -> Option<i32> {
    let seconds = at.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(1970 + i32::try_from(seconds / (365 * 86_400)).ok()?)
}

fn in_year(year: i32, second: u64) -> SystemTime {
    UNIX_EPOCH
        + Duration::from_secs(u64::try_from(year - 1970).expect("year") * 365 * 86_400)
        + Duration::from_secs(second)
}

fn track(id: i64, title: Option<&str>, artist: &str, album: &str) -> Track {
    Track {
        id: TrackId::new(id).expect("id"),
        location: TrackLocation::available(
            TrackRelativePath::new(format!("Song {id}.flac")).expect("path"),
        ),
        metadata: TrackMetadata {
            title: title.map(str::to_owned),
            artist: Some(artist.to_owned()),
            album: Some(album.to_owned()),
            duration: Some(Duration::from_secs(200)),
            ..TrackMetadata::default()
        },
        rating: Rating::unrated(),
        checked: true,
        statistics: PlayStatistics::default(),
        file_size_bytes: None,
        has_embedded_artwork: None,
        file_modified_at: None,
    }
}

fn play(track: &Track, at: SystemTime) -> ListeningEvent {
    ListeningEvent::of(track, ListeningEventKind::Play, at)
}

#[test]
fn an_entry_keeps_what_the_track_was_and_names_an_untitled_one_after_its_file() {
    let at = UNIX_EPOCH + Duration::new(1_800_000_000, 750_000_000);
    let event = ListeningEvent::of(
        &track(7, None, "Artist", "Album"),
        ListeningEventKind::Skip,
        at,
    );
    assert_eq!(event.title, "Song 7");
    assert_eq!(event.artist.as_deref(), Some("Artist"));
    assert_eq!(event.album.as_deref(), Some("Album"));
    assert_eq!(event.duration, Some(Duration::from_secs(200)));
    assert_eq!(
        event.at,
        UNIX_EPOCH + Duration::from_secs(1_800_000_000),
        "to the whole second"
    );
}

#[test]
fn a_retrospective_counts_its_years_plays_and_ranks_them_ties_to_the_first_played() {
    let one = track(1, Some("One"), "A", "First");
    let two = track(2, Some("Two"), "B", "Second");
    let three = track(3, Some("Three"), "A", "First");
    let mut removed = play(&two, in_year(2027, 5));
    removed.track_id = None;
    let events = vec![
        play(&one, in_year(2026, 1)),
        play(&two, in_year(2027, 1)),
        play(&one, in_year(2027, 2)),
        ListeningEvent::of(&three, ListeningEventKind::Skip, in_year(2027, 3)),
        play(&three, in_year(2027, 4)),
        play(&one, in_year(2027, 4)),
        // Track 2 after it left the library: a song of its own.
        removed.clone(),
        removed,
        play(&one, in_year(2028, 1)),
    ];

    let retrospective = YearRetrospective::of(&events, 2027, year_of);

    assert_eq!(retrospective.plays, 6);
    assert_eq!(retrospective.skips, 1);
    assert_eq!(retrospective.listening_time, Duration::from_secs(6 * 200));
    assert_eq!(retrospective.songs, 4);
    let songs: Vec<(Option<i64>, &str, u64)> = retrospective
        .top_songs
        .iter()
        .map(|song| {
            (
                song.track_id.map(TrackId::get),
                song.title.as_str(),
                song.plays,
            )
        })
        .collect();
    assert_eq!(
        songs,
        [
            (Some(1), "One", 2),
            (None, "Two", 2),
            (Some(2), "Two", 1),
            (Some(3), "Three", 1)
        ]
    );
    assert_eq!(
        retrospective.top_artists,
        [
            RankedName {
                name: "B".to_owned(),
                plays: 3
            },
            RankedName {
                name: "A".to_owned(),
                plays: 3
            },
        ]
    );
    assert_eq!(
        retrospective.top_albums[0],
        RankedAlbum {
            title: "Second".to_owned(),
            artist: Some("B".to_owned()),
            plays: 3
        }
    );
    assert_eq!(
        listening_years(
            &[
                in_year(2026, 1),
                in_year(2028, 1),
                in_year(2026, 2),
                in_year(2027, 1)
            ],
            year_of
        ),
        [2028, 2027, 2026]
    );
}
