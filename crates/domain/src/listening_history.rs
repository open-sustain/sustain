// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The listening history: every play and every skip, in the order they
//! happened, and the year retrospectives drawn from it.
//!
//! An entry keeps the track's title, artists, album and duration as they
//! were when it was logged, so it still counts once the track has left
//! the library.

use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use crate::{Track, TrackId, statistics::whole_second};

/// What the history logged.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum ListeningEventKind {
    /// A play that reached the play threshold.
    Play,
    /// A track the user skipped before it reached the play threshold.
    Skip,
}

/// One play or skip.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ListeningEvent {
    /// The track, while it is in the library.
    pub track_id: Option<TrackId>,
    pub kind: ListeningEventKind,
    /// When it happened, to the whole second.
    pub at: SystemTime,
    /// The track's title, or its file name when it has none.
    pub title: String,
    pub artist: Option<String>,
    pub album_artist: Option<String>,
    pub album: Option<String>,
    pub duration: Option<Duration>,
}

impl ListeningEvent {
    /// `track` played or skipped at `at`.
    pub fn of(track: &Track, kind: ListeningEventKind, at: SystemTime) -> Self {
        let title = track
            .metadata
            .title
            .clone()
            .filter(|title| !title.trim().is_empty())
            .or_else(|| {
                track
                    .location
                    .path()
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        Self {
            track_id: Some(track.id),
            kind,
            at: whole_second(at),
            title,
            artist: track.metadata.artist.clone(),
            album_artist: track.metadata.album_artist.clone(),
            album: track.metadata.album.clone(),
            duration: track.metadata.duration,
        }
    }
}

/// Which entries of the history a reader asks for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ListeningHistoryScope {
    /// The entries logged since the history was last cleared: what the
    /// History view lists.
    Shown,
    /// Every entry, cleared or not: what the retrospectives count.
    All,
}

/// How many songs, artists and albums a retrospective ranks.
pub const RETROSPECTIVE_RANKED: usize = 10;

/// A year of listening, as its retrospective tells it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct YearRetrospective {
    pub year: i32,
    pub plays: u64,
    pub skips: u64,
    /// The summed durations of the plays; a play of a track whose
    /// duration was unknown adds nothing.
    pub listening_time: Duration,
    /// How many different songs played.
    pub songs: usize,
    pub top_songs: Vec<RankedSong>,
    pub top_artists: Vec<RankedName>,
    pub top_albums: Vec<RankedAlbum>,
}

/// A song of a retrospective and how often it played.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RankedSong {
    /// The track, while it is in the library.
    pub track_id: Option<TrackId>,
    pub title: String,
    pub artist: Option<String>,
    pub plays: u64,
}

/// An artist of a retrospective and how often it played.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RankedName {
    pub name: String,
    pub plays: u64,
}

/// An album of a retrospective and how often it played.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RankedAlbum {
    pub title: String,
    /// Its album artist, else the artist of its tracks.
    pub artist: Option<String>,
    pub plays: u64,
}

/// The years `events` hold a play in, latest first. `year_of` reads an
/// instant's year on the local calendar.
pub fn listening_years(
    events: &[ListeningEvent],
    year_of: impl Fn(SystemTime) -> Option<i32>,
) -> Vec<i32> {
    let mut years: Vec<i32> = events
        .iter()
        .filter(|event| event.kind == ListeningEventKind::Play)
        .filter_map(|event| year_of(event.at))
        .collect();
    years.sort_unstable_by(|left, right| right.cmp(left));
    years.dedup();
    years
}

impl YearRetrospective {
    /// `year`'s retrospective from `events`, in the order they happened.
    /// `year_of` reads an instant's year on the local calendar. Ranks are
    /// by plays; a tie goes to what played first.
    pub fn of(
        events: &[ListeningEvent],
        year: i32,
        year_of: impl Fn(SystemTime) -> Option<i32>,
    ) -> Self {
        let mut retrospective = Self {
            year,
            ..Self::default()
        };
        let mut songs = Ranking::default();
        let mut artists = Ranking::default();
        let mut albums = Ranking::default();
        for event in events
            .iter()
            .filter(|event| year_of(event.at) == Some(year))
        {
            match event.kind {
                ListeningEventKind::Skip => retrospective.skips += 1,
                ListeningEventKind::Play => {
                    retrospective.plays += 1;
                    retrospective.listening_time += event.duration.unwrap_or_default();
                    songs.count(SongKey::of(event), event);
                    if let Some(artist) = non_blank(&event.artist) {
                        artists.count(artist.to_owned(), event);
                    }
                    if let Some(album) = non_blank(&event.album) {
                        let artist = non_blank(&event.album_artist)
                            .or_else(|| non_blank(&event.artist))
                            .map(str::to_owned);
                        albums.count((album.to_owned(), artist), event);
                    }
                }
            }
        }
        retrospective.songs = songs.len();
        retrospective.top_songs = songs
            .top()
            .map(|(event, plays)| RankedSong {
                track_id: event.track_id,
                title: event.title.clone(),
                artist: event.artist.clone(),
                plays,
            })
            .collect();
        retrospective.top_artists = artists
            .top_keys()
            .map(|(name, plays)| RankedName { name, plays })
            .collect();
        retrospective.top_albums = albums
            .top_keys()
            .map(|((title, artist), plays)| RankedAlbum {
                title,
                artist,
                plays,
            })
            .collect();
        retrospective
    }
}

/// What makes two plays the same song: the track while it is in the
/// library, else what the entries recorded of it.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
enum SongKey {
    Track(TrackId),
    Recorded {
        title: String,
        artist: Option<String>,
        album: Option<String>,
    },
}

impl SongKey {
    fn of(event: &ListeningEvent) -> Self {
        match event.track_id {
            Some(track_id) => Self::Track(track_id),
            None => Self::Recorded {
                title: event.title.clone(),
                artist: event.artist.clone(),
                album: event.album.clone(),
            },
        }
    }
}

/// Plays counted per key, each key with the latest entry that counted
/// for it and the order it first played in.
struct Ranking<'a, K> {
    counts: HashMap<K, (usize, u64, &'a ListeningEvent)>,
}

impl<K> Default for Ranking<'_, K> {
    fn default() -> Self {
        Self {
            counts: HashMap::new(),
        }
    }
}

impl<'a, K: Eq + std::hash::Hash> Ranking<'a, K> {
    fn count(&mut self, key: K, event: &'a ListeningEvent) {
        let first_order = self.counts.len();
        let entry = self.counts.entry(key).or_insert((first_order, 0, event));
        entry.1 += 1;
        entry.2 = event;
    }

    fn len(&self) -> usize {
        self.counts.len()
    }

    fn ranked(self) -> Vec<(K, u64, &'a ListeningEvent)> {
        let mut ranked: Vec<_> = self
            .counts
            .into_iter()
            .map(|(key, (order, plays, event))| (order, key, plays, event))
            .collect();
        ranked.sort_unstable_by(|left, right| right.2.cmp(&left.2).then(left.0.cmp(&right.0)));
        ranked
            .into_iter()
            .take(RETROSPECTIVE_RANKED)
            .map(|(_, key, plays, event)| (key, plays, event))
            .collect()
    }

    fn top(self) -> impl Iterator<Item = (&'a ListeningEvent, u64)> {
        self.ranked()
            .into_iter()
            .map(|(_, plays, event)| (event, plays))
    }

    fn top_keys(self) -> impl Iterator<Item = (K, u64)> {
        self.ranked()
            .into_iter()
            .map(|(key, plays, _)| (key, plays))
    }
}

fn non_blank(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|text| !text.trim().is_empty())
}

#[cfg(test)]
#[path = "listening_history_tests.rs"]
mod tests;
