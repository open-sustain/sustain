// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Off-thread driver for the single-track online lookups: a cover, the
//! missing tags, or the lyrics of one track, fetched for the user to see
//! before anything is written.
//!
//! Reaching out to MusicBrainz, Cover Art Archive or LRCLIB is a
//! multi-step network operation: a Lucene search, optionally an AcoustID
//! roundtrip, then one or more follow-up requests. End-to-end latency on a
//! healthy network is ~1-2 seconds; on a sluggish one it can easily climb
//! past 10. None of that work belongs on the GTK main thread.
//!
//! This module mirrors the shape of [`crate::metadata_writer`]:
//!
//! * Owns a single worker thread that drains a request channel.
//! * Per-job completion fires a caller-supplied callback on the worker
//!   thread; the caller forwards the outcome to the UI's main loop.
//! * Shutdown drops the sender, drains the queue, and joins the
//!   thread.
//!
//! Network errors collapse into a `Failed` outcome and "nothing found"
//! into `NoMatch`. The UI cares about both states (one is retryable, the
//! other is "no source has this") but the found value is the only
//! happy-path payload.

use std::{
    sync::{
        Arc,
        mpsc::{self, Sender},
    },
    thread::{self, JoinHandle},
};

use sustain_artwork::normalize_artwork;
use sustain_domain::{MetadataChange, TrackId, TrackMetadata};
use sustain_library_store::LibraryStore;
use sustain_metadata_remote::{RemoteError, RemoteMetadataService, TrackQuery};

use crate::online_scheduler::{MissingTags, fills_nothing, identify_for_tags, missing_tags_fill};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ArtworkFetchOutcome {
    /// A cover was found and downloaded, then downscaled to Sustain's
    /// artwork ceiling and re-encoded to a compact JPEG so an oversized
    /// provider image is not embedded verbatim into the track's tags.
    /// The caller writes these bytes through the standard tag-writing
    /// path.
    Fetched(Vec<u8>),
    /// Identification succeeded but no front cover was on file, or
    /// identification itself returned no confident match. From the
    /// UI's perspective these collapse into the same state ("we
    /// looked, nothing came back") — distinguishing them would only
    /// matter for a richer diagnostic.
    NoMatch,
    /// The provider returned bytes that violate Sustain's artwork resource
    /// policy. Retrying the same response would not help.
    Rejected,
    /// A network or remote-service failure. Retryable: the user may
    /// have lost connectivity, or the service may have been briefly
    /// unavailable.
    Failed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ArtworkFetchResult {
    pub track_id: TrackId,
    /// The track's artwork revision when the fetch started; see
    /// [`sustain_domain::ApplicationCommand::SetFetchedArtwork`].
    pub fetched_at: sustain_domain::ArtworkRevision,
    pub outcome: ArtworkFetchOutcome,
}

/// What a lookup of a track's missing tags found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TagsFetchOutcome {
    /// The values found for the tags the track lacks. Only empty fields
    /// are set: like the background retrieval, the lookup never replaces
    /// a value the track already has.
    Filled(Box<MetadataChange>),
    /// Every tag the lookup can fill already has a value; nothing was
    /// looked up.
    NothingMissing,
    /// No confident match, or a match with nothing for the missing tags.
    NoMatch,
    /// A network or remote-service failure. Retryable.
    Failed,
}

/// What a lookup of a track's lyrics found.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum LyricsFetchOutcome {
    /// The track's plain lyrics.
    Fetched(String),
    /// No plain lyrics on file for the track.
    NoMatch,
    /// A network or remote-service failure. Retryable.
    Failed,
}

/// The callback a single-track lookup gives its outcome to, on the fetcher's
/// thread.
pub type CandidateCompletion<Outcome> = Box<dyn FnOnce(Outcome) + Send + 'static>;

/// One lookup for the worker. Each carries the callback given its outcome.
pub(crate) enum CandidateRequest {
    Artwork {
        query: TrackQuery,
        completion: CandidateCompletion<ArtworkFetchOutcome>,
    },
    /// The tags `metadata` lacks. `library_store` gives the library's
    /// genres, which bias the genre picked.
    Tags {
        metadata: Box<TrackMetadata>,
        library_store: Arc<dyn LibraryStore>,
        completion: CandidateCompletion<TagsFetchOutcome>,
    },
    Lyrics {
        query: TrackQuery,
        completion: CandidateCompletion<LyricsFetchOutcome>,
    },
}

/// Owns a single worker thread that serialises the single-track lookups
/// against the underlying [`RemoteMetadataService`].
pub(crate) struct CandidateFetcher {
    sender: Sender<CandidateRequest>,
    handle: Option<JoinHandle<()>>,
}

impl CandidateFetcher {
    pub(crate) fn start(service: Arc<dyn RemoteMetadataService>) -> Self {
        let (sender, receiver) = mpsc::channel::<CandidateRequest>();
        let handle = thread::Builder::new()
            .name("sustain-candidate-fetcher".to_owned())
            .spawn(move || worker_loop(receiver, service))
            .expect("spawn candidate fetcher thread");
        Self {
            sender,
            handle: Some(handle),
        }
    }

    pub(crate) fn submit(&self, request: CandidateRequest) {
        // Send only fails on a closed channel, which means the worker
        // has exited and a shutdown is in progress. Dropping the
        // request silently is correct in that case — there is no UI
        // observer left to inform.
        let _ = self.sender.send(request);
    }

    /// Drop the sender so the worker stops receiving new requests,
    /// then wait for the queue to drain. Safe to call at app
    /// shutdown.
    pub(crate) fn shutdown(mut self) {
        let (placeholder, _) = mpsc::channel();
        let _ = std::mem::replace(&mut self.sender, placeholder);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for CandidateFetcher {
    fn drop(&mut self) {
        let (placeholder, _) = mpsc::channel();
        let _ = std::mem::replace(&mut self.sender, placeholder);
    }
}

fn worker_loop(
    receiver: mpsc::Receiver<CandidateRequest>,
    service: Arc<dyn RemoteMetadataService>,
) {
    while let Ok(request) = receiver.recv() {
        match request {
            CandidateRequest::Artwork { query, completion } => {
                completion(fetch_artwork(&query, service.as_ref()));
            }
            CandidateRequest::Tags {
                metadata,
                library_store,
                completion,
            } => completion(fetch_tags(
                &metadata,
                service.as_ref(),
                library_store.as_ref(),
            )),
            CandidateRequest::Lyrics { query, completion } => {
                completion(fetch_lyrics(&query, service.as_ref()));
            }
        }
    }
}

fn fetch_artwork(query: &TrackQuery, service: &dyn RemoteMetadataService) -> ArtworkFetchOutcome {
    match service.fetch_artwork(query, None) {
        Ok(Some(artwork)) => match normalize_artwork(&artwork.bytes) {
            Ok(bytes) => ArtworkFetchOutcome::Fetched(bytes),
            Err(error) => {
                eprintln!("Sustain: artwork fetch returned rejected bytes: {error}");
                ArtworkFetchOutcome::Rejected
            }
        },
        Ok(None) => ArtworkFetchOutcome::NoMatch,
        Err(RemoteError::ArtworkRejected(error)) => {
            eprintln!("Sustain: artwork fetch returned rejected bytes: {error}");
            ArtworkFetchOutcome::Rejected
        }
        Err(RemoteError::PayloadTooLarge) => {
            eprintln!("Sustain: artwork fetch returned an oversized payload");
            ArtworkFetchOutcome::Rejected
        }
        Err(error) => {
            // Log so a failed click is diagnosable from a terminal
            // run. The user-facing message stays generic; this
            // line is the only place the underlying provider error
            // surfaces.
            eprintln!("Sustain: artwork fetch failed: {error}");
            ArtworkFetchOutcome::Failed
        }
    }
}

fn fetch_tags(
    metadata: &TrackMetadata,
    service: &dyn RemoteMetadataService,
    library_store: &dyn LibraryStore,
) -> TagsFetchOutcome {
    let missing = MissingTags::of(metadata);
    if !missing.any() {
        return TagsFetchOutcome::NothingMissing;
    }
    let matched = match identify_for_tags(&query_from_metadata(metadata), service, missing) {
        Ok(Some(matched)) => matched,
        Ok(None) => return TagsFetchOutcome::NoMatch,
        Err(error) => {
            eprintln!("Sustain: tags fetch failed: {error}");
            return TagsFetchOutcome::Failed;
        }
    };
    let change = missing_tags_fill(metadata, &matched, &mut None, || {
        library_store.genre_track_counts().unwrap_or_default()
    });
    if fills_nothing(&change) {
        TagsFetchOutcome::NoMatch
    } else {
        TagsFetchOutcome::Filled(Box::new(change))
    }
}

fn fetch_lyrics(query: &TrackQuery, service: &dyn RemoteMetadataService) -> LyricsFetchOutcome {
    match service.fetch_lyrics(query) {
        Ok(fetched) => fetched
            .and_then(|lyrics| lyrics.plain)
            .filter(|plain| !plain.trim().is_empty())
            .map_or(LyricsFetchOutcome::NoMatch, LyricsFetchOutcome::Fetched),
        Err(error) => {
            eprintln!("Sustain: lyrics fetch failed: {error}");
            LyricsFetchOutcome::Failed
        }
    }
}

/// Build a [`TrackQuery`] from the metadata Sustain already knows
/// about a track. The fingerprint slot is always left empty here —
/// Chromaprint computation belongs to a later pass over the audio
/// file and is gated by a separate user opt-in.
pub(crate) fn query_from_metadata(metadata: &TrackMetadata) -> TrackQuery {
    TrackQuery {
        artist: metadata
            .artist
            .clone()
            .filter(|value| !value.trim().is_empty()),
        title: metadata
            .title
            .clone()
            .filter(|value| !value.trim().is_empty()),
        album: metadata
            .album
            .clone()
            .filter(|value| !value.trim().is_empty()),
        album_artist: metadata
            .album_artist
            .clone()
            .filter(|value| !value.trim().is_empty()),
        duration_ms: metadata
            .duration
            .map(|duration| duration.as_millis().min(u128::from(u64::MAX)) as u64),
        fingerprint: None,
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use sustain_domain::{FieldChange, MetadataChange, TrackMetadata};
    use sustain_library_store::SqliteLibraryStore;
    use sustain_metadata_remote::{
        FetchedArtwork, FetchedLyrics, RemoteResult, TrackMatch, TrackMatchSource, TrackQuery,
    };

    use super::{
        LyricsFetchOutcome, RemoteMetadataService, TagsFetchOutcome, fetch_lyrics, fetch_tags,
        query_from_metadata,
    };

    /// Identifies every track as one recording, with plain lyrics only.
    struct OneRecording;

    impl RemoteMetadataService for OneRecording {
        fn identify_track(&self, _query: &TrackQuery) -> RemoteResult<Option<TrackMatch>> {
            Ok(Some(TrackMatch {
                recording_mbid: "recording".to_owned(),
                title: Some("Found title".to_owned()),
                artist: Some("Found artist".to_owned()),
                first_release_year: Some(1998),
                genres: Vec::new(),
                releases: Vec::new(),
                source: TrackMatchSource::AcoustIdFingerprint,
            }))
        }

        fn fetch_artwork(
            &self,
            _query: &TrackQuery,
            _known_match: Option<&TrackMatch>,
        ) -> RemoteResult<Option<FetchedArtwork>> {
            Ok(None)
        }

        fn fetch_lyrics(&self, _query: &TrackQuery) -> RemoteResult<Option<FetchedLyrics>> {
            Ok(Some(FetchedLyrics {
                plain: Some("Found lyrics".to_owned()),
                synced_lrc: None,
            }))
        }
    }

    #[test]
    fn the_tags_lookup_fills_only_what_the_track_lacks() {
        let store = SqliteLibraryStore::open_in_memory().expect("in-memory store");
        let metadata = TrackMetadata {
            title: Some("Kept".to_owned()),
            ..TrackMetadata::default()
        };

        assert_eq!(
            fetch_tags(&metadata, &OneRecording, &store),
            TagsFetchOutcome::Filled(Box::new(MetadataChange {
                artist: FieldChange::Set("Found artist".to_owned()),
                year: FieldChange::Set(1998),
                ..MetadataChange::default()
            }))
        );
    }

    #[test]
    fn a_track_with_every_tag_is_not_looked_up() {
        let store = SqliteLibraryStore::open_in_memory().expect("in-memory store");
        let metadata = TrackMetadata {
            title: Some("Title".to_owned()),
            artist: Some("Artist".to_owned()),
            album: Some("Album".to_owned()),
            year: Some(2001),
            genre: Some("House".to_owned()),
            track_number: Some(1),
            track_total: Some(9),
            disc_number: Some(1),
            ..TrackMetadata::default()
        };

        assert_eq!(
            fetch_tags(&metadata, &OneRecording, &store),
            TagsFetchOutcome::NothingMissing
        );
    }

    #[test]
    fn the_lyrics_lookup_gives_the_plain_lyrics() {
        assert_eq!(
            fetch_lyrics(&TrackQuery::default(), &OneRecording),
            LyricsFetchOutcome::Fetched("Found lyrics".to_owned())
        );
    }

    #[test]
    fn blank_fields_are_filtered_out() {
        let metadata = TrackMetadata {
            artist: Some("  ".to_owned()),
            title: Some("".to_owned()),
            album: Some("Real Album".to_owned()),
            album_artist: Some(" ".to_owned()),
            duration: Some(Duration::from_secs(200)),
            ..TrackMetadata::default()
        };
        let query = query_from_metadata(&metadata);
        assert_eq!(query.artist, None);
        assert_eq!(query.album_artist, None);
        assert_eq!(query.title, None);
        assert_eq!(query.album.as_deref(), Some("Real Album"));
        assert_eq!(query.duration_ms, Some(200_000));
    }

    #[test]
    fn duration_in_milliseconds_is_propagated() {
        let metadata = TrackMetadata {
            duration: Some(Duration::from_millis(187_500)),
            ..TrackMetadata::default()
        };
        let query = query_from_metadata(&metadata);
        assert_eq!(query.duration_ms, Some(187_500));
    }
}
