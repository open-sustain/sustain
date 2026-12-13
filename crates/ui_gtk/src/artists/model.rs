// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::collections::HashMap;

use sustain_app_runtime::{CollationKey, PlaybackQueueRequest, PlaybackQueueSource, TrackId};

use crate::albums::AlbumViewModel;

/// An artist and the albums filed under them, by release year.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ArtistViewModel {
    pub(super) key: CollationKey,
    pub(super) name: String,
    pub(super) albums: Vec<AlbumViewModel>,
}

/// An artist the Artists view lists under the current search, with the
/// albums of theirs it shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct ShownArtist {
    /// The artist's index among all artists.
    pub(super) artist: usize,
    /// The shown albums' indices among the artist's albums, in order.
    pub(super) albums: Vec<usize>,
}

/// The artists `albums` file under, in the order the first album of each
/// files in, each with their albums by release year: oldest first, the
/// undated ones last, in filing order among equals.
pub(super) fn group_artists(albums: Vec<AlbumViewModel>) -> Vec<ArtistViewModel> {
    let mut artists = Vec::<ArtistViewModel>::new();
    let mut index_of = HashMap::<CollationKey, usize>::new();
    for album in albums {
        let key = album.key.artist().clone();
        let index = *index_of.entry(key.clone()).or_insert_with(|| {
            artists.push(ArtistViewModel {
                key,
                name: album.grouping_artist.clone(),
                albums: Vec::new(),
            });
            artists.len() - 1
        });
        artists[index].albums.push(album);
    }
    for artist in &mut artists {
        artist
            .albums
            .sort_by_key(|album| (album.year.is_none(), album.year));
    }
    artists
}

/// The artists a search for `search_text` lists, with the albums it
/// shows of each: an album shows when each word of the search is in its
/// title, its year or its artist's name, so searching an artist's name
/// shows all of their albums, or when the search finds one of its songs
/// (`finds_song`).
pub(super) fn shown_artists(
    artists: &[ArtistViewModel],
    search_text: &str,
    finds_song: impl Fn(TrackId) -> bool,
) -> Vec<ShownArtist> {
    artists
        .iter()
        .enumerate()
        .filter_map(|(artist_index, artist)| {
            let albums: Vec<usize> = artist
                .albums
                .iter()
                .enumerate()
                .filter(|(_, album)| album.is_found_by(&artist.name, search_text, &finds_song))
                .map(|(album_index, _)| album_index)
                .collect();
            (!albums.is_empty()).then_some(ShownArtist {
                artist: artist_index,
                albums,
            })
        })
        .collect()
}

impl ShownArtist {
    /// The shown albums of this artist, among `artists`.
    pub(super) fn albums<'a>(
        &'a self,
        artists: &'a [ArtistViewModel],
    ) -> impl Iterator<Item = &'a AlbumViewModel> {
        let albums = &artists[self.artist].albums;
        self.albums.iter().map(move |index| &albums[*index])
    }

    /// The queue playing the shown albums of this artist, in order.
    pub(super) fn queue_request(&self, artists: &[ArtistViewModel]) -> PlaybackQueueRequest {
        PlaybackQueueRequest {
            source: PlaybackQueueSource::Artist,
            ordered_track_ids: self.track_ids(artists).collect(),
        }
    }

    pub(super) fn track_ids<'a>(
        &'a self,
        artists: &'a [ArtistViewModel],
    ) -> impl Iterator<Item = TrackId> + 'a {
        self.albums(artists)
            .flat_map(|album| album.tracks.iter().map(|track| track.id))
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use sustain_app_runtime::{
        PlayStatistics, Rating, Track, TrackId, TrackLocation, TrackMetadata, TrackRelativePath,
    };

    use super::{group_artists, shown_artists};
    use crate::albums::group_albums;

    fn track(id: i64, artist: &str, album: &str, year: Option<i32>) -> Track {
        Track {
            id: TrackId::new(id).expect("valid track id"),
            location: TrackLocation::available(
                TrackRelativePath::new(PathBuf::from(format!("{id}.flac"))).expect("relative path"),
            ),
            metadata: TrackMetadata {
                title: Some(format!("Song {id}")),
                artist: Some(artist.to_owned()),
                album: Some(album.to_owned()),
                year,
                duration: Some(Duration::from_secs(180)),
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

    fn compilation_track(id: i64, artist: &str, album: &str) -> Track {
        let mut track = track(id, artist, album, None);
        track.metadata.compilation = Some(true);
        track
    }

    fn artist_albums(tracks: &[Track]) -> Vec<(String, Vec<String>)> {
        group_artists(group_albums(tracks, None, true))
            .into_iter()
            .map(|artist| {
                (
                    artist.name,
                    artist.albums.into_iter().map(|album| album.title).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn artists_list_in_filing_order_with_their_albums_oldest_first() {
        let tracks = [
            track(1, "Muse", "Drones", Some(2015)),
            track(2, "Air", "Talkie Walkie", Some(2004)),
            track(3, "Muse", "Showbiz", Some(1999)),
            track(4, "Muse", "Demos", None),
            track(5, "Air", "Moon Safari", Some(1998)),
        ];

        assert_eq!(
            artist_albums(&tracks),
            [
                (
                    "Air".to_owned(),
                    vec!["Moon Safari".to_owned(), "Talkie Walkie".to_owned()]
                ),
                (
                    "Muse".to_owned(),
                    vec![
                        "Showbiz".to_owned(),
                        "Drones".to_owned(),
                        "Demos".to_owned()
                    ]
                ),
            ]
        );
    }

    #[test]
    fn a_compilation_without_an_album_artist_files_under_various_artists() {
        let tracks = [
            compilation_track(1, "Air", "Lounge"),
            compilation_track(2, "Muse", "Lounge"),
            track(3, "Air", "Moon Safari", Some(1998)),
        ];

        assert_eq!(
            artist_albums(&tracks),
            [
                ("Air".to_owned(), vec!["Moon Safari".to_owned()]),
                ("Various Artists".to_owned(), vec!["Lounge".to_owned()]),
            ]
        );
    }

    #[test]
    fn a_search_for_an_artist_shows_all_their_albums_and_one_for_a_title_only_it() {
        let tracks = [
            track(1, "Air", "Moon Safari", Some(1998)),
            track(2, "Air", "Talkie Walkie", Some(2004)),
            track(3, "Muse", "Showbiz", Some(1999)),
        ];
        let artists = group_artists(group_albums(&tracks, None, true));
        let shown = |search: &str| {
            shown_artists(&artists, search, |track_id| {
                search == "song 3" && track_id.get() == 3
            })
            .iter()
            .map(|shown| {
                shown
                    .albums(&artists)
                    .map(|album| album.title.clone())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
        };

        assert_eq!(shown("air"), [vec!["Moon Safari", "Talkie Walkie"]]);
        assert_eq!(shown("air talkie"), [vec!["Talkie Walkie"]]);
        assert_eq!(shown("showbiz"), [vec!["Showbiz"]]);
        assert_eq!(shown("1999"), [vec!["Showbiz"]]);
        assert_eq!(shown("song 3"), [vec!["Showbiz"]]);
        assert!(shown("nothing").is_empty());
    }

    #[test]
    fn an_artist_queue_plays_the_shown_albums_in_order() {
        let tracks = [
            track(1, "Air", "Talkie Walkie", Some(2004)),
            track(2, "Air", "Moon Safari", Some(1998)),
            track(3, "Air", "Moon Safari", Some(1998)),
        ];
        let artists = group_artists(group_albums(&tracks, None, true));
        let shown = shown_artists(&artists, "", |_| false);

        let queue = shown[0].queue_request(&artists);

        assert_eq!(
            queue.source,
            sustain_app_runtime::PlaybackQueueSource::Artist
        );
        assert_eq!(
            queue.ordered_track_ids,
            [2, 3, 1].map(|id| TrackId::new(id).expect("valid track id"))
        );
    }
}
