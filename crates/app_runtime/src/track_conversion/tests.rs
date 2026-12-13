// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Conversion worker tests: a real WAV converted through GStreamer and
//! tagged through lofty, and the rollback of a failed encode.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use sustain_domain::{
    EncodingProfile, LibraryManagementMode, PlayStatistics, Playlist, PlaylistEntry, PlaylistId,
    Rating, Track, TrackId, TrackLocation, TrackMetadata, TrackRelativePath,
};
use sustain_encode::{
    AudioFileEncoder, EncodeError, EncodeProgress, EncodeResult, GStreamerFileEncoder,
};
use sustain_library_store::{LibraryStore, SqliteLibraryStore};
use sustain_metadata::{LoftyMetadataService, MetadataService};

use super::{TrackConversionResult, TrackConversionTask, is_in_format, run_track_conversion_task};
use crate::managed_library::ManagedLibraryFilesystemValidator;

const SINE_WAV: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../metadata/testdata/sine.wav");

fn unique_root() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let root = std::env::temp_dir().join(format!(
        "sustain_track_conversion_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(root.join("Artist")).expect("create test library");
    root
}

/// A library of one WAV track, rated, played, and listed twice in a
/// playlist beside another track.
struct Library {
    root: PathBuf,
    store: Arc<SqliteLibraryStore>,
    original: Track,
}

impl Library {
    fn new() -> Self {
        let root = unique_root();
        std::fs::copy(SINE_WAV, root.join("Artist/Song.wav")).expect("copy the fixture");
        let store = Arc::new(SqliteLibraryStore::open_in_memory().expect("store"));
        let added = SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        let original = Track {
            id: TrackId::new(1).expect("id"),
            location: TrackLocation::available(
                TrackRelativePath::new("Artist/Song.wav").expect("path"),
            ),
            metadata: TrackMetadata {
                title: Some("Song".to_owned()),
                artist: Some("Artist".to_owned()),
                genre: Some("Ambient".to_owned()),
                ..TrackMetadata::default()
            },
            rating: Rating::new(4).expect("rating"),
            checked: true,
            statistics: PlayStatistics {
                play_count: 12,
                skip_count: 3,
                last_played_at: Some(added + Duration::from_secs(60)),
                ..PlayStatistics::added_at(added)
            },
            file_size_bytes: None,
            has_embedded_artwork: None,
            file_modified_at: None,
        };
        store.save_track(original.clone()).expect("save original");
        let other = Track {
            id: TrackId::new(2).expect("id"),
            location: TrackLocation::available(
                TrackRelativePath::new("Artist/Other.wav").expect("path"),
            ),
            ..original.clone()
        };
        store.save_track(other).expect("save other");
        store
            .save_playlist(playlist(&[1, 2, 1]))
            .expect("save playlist");
        Self {
            root,
            store,
            original,
        }
    }

    fn task(
        &self,
        encoder: Arc<dyn AudioFileEncoder>,
        cancellation: Arc<AtomicBool>,
    ) -> TrackConversionTask {
        TrackConversionTask {
            library_path: self.root.clone(),
            management_mode: LibraryManagementMode::ReferenceFilesInPlace,
            profile: EncodingProfile::Flac,
            originals: vec![self.original.clone()],
            first_track_id: 3,
            library_store: self.store.clone(),
            metadata_service: Arc::new(LoftyMetadataService),
            encoder,
            managed_library_filesystem_validator: ManagedLibraryFilesystemValidator::default(),
            cancellation_requested: cancellation,
        }
    }

    /// The names in the library root and the artist folder, hidden ones
    /// (staging files, the journal) included.
    fn files(&self) -> Vec<String> {
        let mut names = Vec::new();
        for folder in [self.root.clone(), self.root.join("Artist")] {
            for entry in std::fs::read_dir(folder).expect("read folder").flatten() {
                if entry.path().is_file() {
                    names.push(entry.file_name().to_string_lossy().into_owned());
                }
            }
        }
        names.sort();
        names
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn playlist(track_ids: &[i64]) -> Playlist {
    let id = PlaylistId::new(1).expect("playlist id");
    Playlist {
        id,
        name: "Mix".to_owned(),
        parent_folder_id: None,
        position: 0,
        entries: track_ids
            .iter()
            .enumerate()
            .map(|(position, track_id)| PlaylistEntry {
                playlist_id: id,
                track_id: TrackId::new(*track_id).expect("id"),
                position: position as u32,
            })
            .collect(),
    }
}

fn run(task: TrackConversionTask) -> TrackConversionResult {
    run_track_conversion_task(task, |_| {}).expect("the worker runs")
}

#[test]
fn a_converted_track_inherits_the_original_and_takes_its_playlist_places() {
    let encoder = GStreamerFileEncoder;
    if encoder.ensure_available(EncodingProfile::Flac).is_err() {
        return;
    }
    let library = Library::new();
    // A file of that name the library does not know: the new one goes
    // beside it rather than over it.
    std::fs::write(library.root.join("Artist/Song.flac"), b"someone else's").expect("occupy");

    let result = run(library.task(Arc::new(encoder), Arc::new(AtomicBool::new(false))));

    assert_eq!(result.failure, None);
    assert_eq!(result.tracks.len(), 1, "one track converted: {result:?}");
    let converted = &result.tracks[0];
    assert_eq!(converted.id.get(), 3);
    assert_eq!(converted.location.path(), Path::new("Artist/Song 2.flac"));
    assert_eq!(converted.metadata.title, library.original.metadata.title);
    assert_eq!(converted.rating, library.original.rating);
    assert_eq!(converted.statistics, library.original.statistics);
    assert!(converted.metadata.duration.is_some());
    let stored = library
        .store
        .track(converted.id)
        .expect("load")
        .expect("the new track is in the library");
    assert_eq!(stored.location, converted.location);
    assert_eq!(stored.statistics, library.original.statistics);
    assert_eq!(
        library.store.playlist(PlaylistId::new(1).expect("id")),
        Ok(Some(playlist(&[3, 2, 3])))
    );

    let written = LoftyMetadataService
        .read_persisted_tags(&library.root.join("Artist/Song 2.flac"))
        .expect("read the new file");
    assert_eq!(written.metadata.genre.as_deref(), Some("Ambient"));
    assert_eq!(written.rating, library.original.rating);
    assert_eq!(
        library.files(),
        ["Song 2.flac", "Song.flac", "Song.wav"],
        "the original stays, and neither staging nor journal is left"
    );
}

/// A FLAC deeper than the 16 bits the FLAC profile writes can be converted
/// down to them; one within them is in the format already (#486).
#[test]
fn a_flac_deeper_than_sixteen_bits_is_not_in_the_flac_format_already() {
    let flac = |bit_depth| Track {
        location: TrackLocation::available(
            TrackRelativePath::new("Artist/Song.flac").expect("path"),
        ),
        metadata: TrackMetadata {
            bit_depth,
            ..TrackMetadata::default()
        },
        ..Library::new().original.clone()
    };

    assert!(!is_in_format(&flac(Some(24)), EncodingProfile::Flac));
    assert!(is_in_format(&flac(Some(16)), EncodingProfile::Flac));
    assert!(is_in_format(&flac(None), EncodingProfile::Flac));
    assert!(!is_in_format(&flac(Some(24)), EncodingProfile::Mp3Cbr320));
    assert!(!is_in_format(
        &Library::new().original,
        EncodingProfile::Flac
    ));
}

/// Fails every encode after writing part of the file, as GStreamer leaves
/// a file it could not finish.
struct FailingEncoder;

impl AudioFileEncoder for FailingEncoder {
    fn ensure_available(&self, _profile: EncodingProfile) -> EncodeResult<()> {
        Ok(())
    }

    fn encode_file(
        &self,
        _source: &Path,
        _profile: EncodingProfile,
        destination: &Path,
        _progress: &mut dyn FnMut(EncodeProgress),
        _cancelled: &dyn Fn() -> bool,
    ) -> EncodeResult<()> {
        std::fs::write(destination, b"partial")
            .map_err(|error| EncodeError::EncodeFailed(error.to_string()))?;
        Err(EncodeError::EncodeFailed("synthetic".to_owned()))
    }
}

#[test]
fn a_failed_encode_leaves_the_library_as_it_was() {
    let library = Library::new();

    let result = run(library.task(Arc::new(FailingEncoder), Arc::new(AtomicBool::new(false))));

    assert!(result.tracks.is_empty());
    assert!(result.failure.is_some());
    assert_eq!(library.store.track(TrackId::new(3).expect("id")), Ok(None));
    assert_eq!(
        library.store.playlist(PlaylistId::new(1).expect("id")),
        Ok(Some(playlist(&[1, 2, 1])))
    );
    assert_eq!(library.files(), ["Song.wav"]);
}

#[test]
fn a_cancelled_conversion_converts_nothing() {
    let library = Library::new();

    let result = run(library.task(Arc::new(FailingEncoder), Arc::new(AtomicBool::new(true))));

    assert!(result.cancelled);
    assert!(result.tracks.is_empty());
    assert_eq!(library.files(), ["Song.wav"]);
}
