// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Replacing a track's audio with another file, in place: the track keeps
//! its id, its library fields, rating, statistics and playlists, and its
//! analysis starts over.
//!
//! The replacement is published so that a crash at any point leaves the
//! track on the original file or on the replacement, never on neither. The
//! library's tags, rating and cover are written onto the staged file; a
//! journal names both files; the staged file is copied into the library
//! folder beside the original and verified; the database is pointed at the
//! copy; and only then does the original go to the trash. In an organized
//! library the copy then takes the place the original held, when it had to
//! take a numbered name beside it.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use sustain_domain::{
    LibraryManagementMode, ManagedTrackPathInput, ManagedTrackPathPlanner, Track,
    TrackAudioProperties, TrackId, TrackLocation, TrackMetadata, TrackRelativePath,
};
use sustain_i18n::gettext;
use sustain_library_store::LibraryStore;
use sustain_metadata::{MetadataService, audio_format_from_path, hash_file_content};
use tempfile::TempDir;

use crate::{
    ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult, CommandOutcome,
    NotificationCategory, NotificationSeverity,
    audio_replacement_journal::{
        AudioReplacementJournalEntry, remove_audio_replacement_journal_if_present,
        write_audio_replacement_journal,
    },
    managed_library::{
        ManagedLibraryFilesystemValidator,
        file_ops::{RegularFileCapability, copy_file_verified, open_regular_file},
        move_managed_track_to_organized_place,
    },
    metadata_writer::AudioReplacementResult,
    youtube_audio_replacement,
};

/// Where a track's replacement audio comes from, which decides what it
/// must satisfy and how it is named beside the original.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AudioReplacementSource {
    /// A YouTube download: only for a track of at most 192 kbps, and only
    /// with audio of the same length and no lower bitrate.
    Youtube,
    /// A file chosen by the user or their agent, who judge that it is the
    /// same recording: any track, with any file Sustain reads as audio.
    File,
}

impl AudioReplacementSource {
    fn ensure_track_is_eligible(self, track: &Track) -> ApplicationRuntimeResult<()> {
        match self {
            Self::Youtube => youtube_audio_replacement::ensure_track_is_eligible(track),
            Self::File => Ok(()),
        }
    }

    fn validate_replacement(
        self,
        track: &Track,
        replacement: &TrackMetadata,
    ) -> ApplicationRuntimeResult<()> {
        match self {
            Self::Youtube => {
                youtube_audio_replacement::validate_downloaded_audio(track, replacement)
            }
            Self::File => replacement
                .duration
                .map(|_| ())
                .ok_or(ApplicationRuntimeError::AudioReplacementFailed),
        }
    }

    /// What a replacement kept beside the original, in a library whose
    /// files stay where they are, adds to the original's file name.
    fn side_by_side_label(self) -> &'static str {
        match self {
            Self::Youtube => " (YouTube)",
            Self::File => "",
        }
    }
}

/// Replacement audio in a private folder that goes with it: publishing
/// writes the library's tags onto this file, never onto the one it came
/// from.
#[derive(Debug)]
pub(crate) struct StagedAudio {
    pub(crate) _directory: TempDir,
    pub(crate) path: PathBuf,
}

impl StagedAudio {
    /// Stage a copy of the file at `source`, under the same name.
    pub(crate) fn copy_of(source: &Path) -> io::Result<Self> {
        let file_name = source
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "not a file path"))?;
        let directory = tempfile::tempdir()?;
        let path = directory.path().join(file_name);
        fs::copy(source, &path)?;
        Ok(Self {
            _directory: directory,
            path,
        })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AudioReplacementOutcome {
    /// The original file could not go to the trash, and is still in the
    /// library folder, no longer part of the library.
    pub(crate) original_retained: bool,
}

impl ApplicationRuntime {
    /// The audio properties of the file at `path`, checked as a
    /// replacement of `track_id`'s audio, as
    /// [`ApplicationCommand::ReplaceTrackAudio`] checks it, without
    /// changing anything.
    ///
    /// [`ApplicationCommand::ReplaceTrackAudio`]: sustain_domain::ApplicationCommand::ReplaceTrackAudio
    pub fn check_track_audio_replacement(
        &self,
        track_id: TrackId,
        path: &Path,
    ) -> ApplicationRuntimeResult<TrackAudioProperties> {
        let track = self
            .library_track(track_id)
            .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
        let metadata_service = self
            .metadata_service
            .as_deref()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        check_replacement_audio(metadata_service, track, path, AudioReplacementSource::File)
            .map(|replacement| replacement.audio_properties())
    }

    /// Replace `track_id`'s audio with a copy of the file at `path`.
    /// Without the tag writer, as from the command line, the replacement
    /// is made before this returns, and the outcome says whether the
    /// original stayed out of the trash.
    pub(super) fn replace_track_audio_from_file(
        &mut self,
        track_id: TrackId,
        path: &Path,
    ) -> ApplicationRuntimeResult<CommandOutcome> {
        self.ensure_no_conflicting_library_mutation()?;
        self.check_track_audio_replacement(track_id, path)?;
        let library_root = self
            .library_root()
            .ok_or(ApplicationRuntimeError::LibraryPathUnavailable)?
            .to_path_buf();
        let store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let metadata_service = self
            .metadata_service
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let staged = StagedAudio::copy_of(path)
            .map_err(|_| ApplicationRuntimeError::AudioReplacementFailed)?;

        self.stop_playback_if_playing(track_id);
        self.register_pending_audio_replacement(track_id);
        let source = AudioReplacementSource::File;
        let management_mode = self.settings.library.management_mode;
        if let Some(writer) = self.metadata_writer() {
            if writer.replace_track_audio(track_id, staged, source, management_mode) {
                return Ok(CommandOutcome::Done);
            }
            let error = ApplicationRuntimeError::AudioReplacementFailed;
            self.apply_audio_replacement_result(AudioReplacementResult {
                track_id,
                source,
                outcome: Err(error.clone()),
                original_retained: false,
            });
            return Err(error);
        }

        let outcome = replace_track_audio(
            &library_root,
            management_mode,
            store.as_ref(),
            metadata_service.as_ref(),
            &self.managed_library_filesystem_validator,
            track_id,
            staged,
            source,
            crate::freedesktop_trash::trash_regular_file,
        );
        let original_retained = outcome
            .as_ref()
            .is_ok_and(|outcome| outcome.original_retained);
        let command_outcome = outcome
            .as_ref()
            .map(|_| CommandOutcome::AudioReplaced { original_retained })
            .map_err(Clone::clone);
        self.apply_audio_replacement_result(AudioReplacementResult {
            track_id,
            source,
            outcome: outcome.map(|_| ()),
            original_retained,
        });
        command_outcome
    }

    /// Take in a finished replacement of a track's audio.
    pub(crate) fn apply_audio_replacement_result(&mut self, result: AudioReplacementResult) {
        if result.outcome.is_ok() {
            // The new audio discards the old file's analysis.
            self.apply_track_updated(crate::TrackUpdated {
                track_id: result.track_id,
                analysis: true,
            });
            self.refresh_playback_queue_track_ids();
            self.wake_background_sweeps();
            self.smart_shuffle_index = None;
            self.smart_shuffle_metadata = None;
            self.request_smart_shuffle_rebuild();
        }
        match result.source {
            AudioReplacementSource::Youtube => self.report_youtube_audio_replacement(&result),
            // Its caller reports it: the command line prints the outcome.
            AudioReplacementSource::File => {
                self.finish_pending_audio_replacement(result.track_id);
            }
        }
    }

    pub(crate) fn report_audio_replacement_recovery(
        &mut self,
        outcome: crate::audio_replacement_journal::AudioReplacementRecoveryOutcome,
    ) {
        if outcome.original_retained {
            self.push_ephemeral_notification(
                NotificationCategory::AudioReplacement,
                NotificationSeverity::Warning,
                gettext(
                    "Recovered an interrupted audio replacement, but retained the previous pathname because its identity could not be proven.",
                ),
            );
        }
    }

    pub(crate) fn has_pending_audio_replacement(&self) -> bool {
        !self.pending_audio_replacements.is_empty()
    }

    pub(crate) fn register_pending_audio_replacement(&mut self, track_id: TrackId) {
        *self.pending_audio_replacements.entry(track_id).or_default() += 1;
    }

    /// Count one replacement of `track_id`'s audio as finished; `false`
    /// when none was under way.
    pub(crate) fn finish_pending_audio_replacement(&mut self, track_id: TrackId) -> bool {
        let Some(count) = self.pending_audio_replacements.get_mut(&track_id) else {
            return false;
        };
        *count -= 1;
        if *count == 0 {
            self.pending_audio_replacements.remove(&track_id);
        }
        true
    }
}

/// The audio properties of the file at `path`, checked as a replacement of
/// `track`'s audio from `source`, as [`replace_track_audio`] checks it.
pub(crate) fn check_replacement_audio(
    metadata_service: &dyn MetadataService,
    track: &Track,
    path: &Path,
    source: AudioReplacementSource,
) -> ApplicationRuntimeResult<TrackMetadata> {
    if track.location.is_missing() {
        return Err(ApplicationRuntimeError::TrackUnavailable);
    }
    source.ensure_track_is_eligible(track)?;
    audio_format_from_path(path).map_err(|_| ApplicationRuntimeError::AudioReplacementFailed)?;
    let replacement = metadata_service
        .read_persisted_tags(path)
        .map_err(|_| ApplicationRuntimeError::AudioReplacementFailed)?;
    source.validate_replacement(track, &replacement.metadata)?;
    Ok(replacement.metadata)
}

/// Replace `track_id`'s audio with the `staged` file from `source`. Once
/// the library points at the replacement, `trash_original` moves the
/// original file to the trash (the desktop trash in production); a failure
/// leaves the original in place and is reported as retained.
#[allow(
    clippy::too_many_arguments,
    reason = "the library's services and the replacement, each passed once"
)]
pub(crate) fn replace_track_audio(
    library_root: &Path,
    management_mode: LibraryManagementMode,
    store: &dyn LibraryStore,
    metadata_service: &dyn MetadataService,
    filesystem_validator: &ManagedLibraryFilesystemValidator,
    track_id: TrackId,
    staged: StagedAudio,
    source: AudioReplacementSource,
    trash_original: impl FnOnce(&Path, &RegularFileCapability) -> io::Result<()>,
) -> ApplicationRuntimeResult<AudioReplacementOutcome> {
    let canonical_root = fs::canonicalize(library_root)
        .map_err(|_| ApplicationRuntimeError::LibraryPathUnavailable)?;
    let track = store
        .track(track_id)
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
        .ok_or(ApplicationRuntimeError::TrackUnavailable)?;
    let replacement = check_replacement_audio(metadata_service, &track, &staged.path, source)?;
    let original_path = track.location.absolute_path(&canonical_root);
    let original =
        open_regular_file(&original_path).map_err(|_| ApplicationRuntimeError::TrackUnavailable)?;

    let artwork = metadata_service
        .read_artwork(&original_path)
        .map_err(|_| ApplicationRuntimeError::AudioReplacementFailed)?;
    crate::staged_tags::mirror_onto_staged_file(
        metadata_service,
        &staged.path,
        &replacement,
        &track.metadata,
        track.rating,
        &artwork,
    )
    .map_err(|_| ApplicationRuntimeError::AudioReplacementFailed)?;

    let destination_relative_path = replacement_destination(
        &canonical_root,
        management_mode,
        store,
        &track,
        &staged.path,
        source,
    )?;
    let destination_path = destination_relative_path.resolve(&canonical_root);
    let content_hash = hash_file_content(&staged.path)
        .map_err(|_| ApplicationRuntimeError::AudioReplacementFailed)?;
    let replacement_size_bytes = fs::metadata(&staged.path)
        .map_err(|_| ApplicationRuntimeError::AudioReplacementFailed)?
        .len();
    write_audio_replacement_journal(
        &canonical_root,
        &AudioReplacementJournalEntry {
            track_id: track.id,
            original_identity: original.identity(),
            original_relative_path: track.location.relative_path.clone(),
            replacement_content_hash: content_hash.clone(),
            replacement_size_bytes,
            replacement_relative_path: destination_relative_path.clone(),
        },
    )?;
    let copy = match copy_file_verified(&staged.path, &destination_path, &content_hash) {
        Ok(copy) => copy,
        Err(_) => {
            if fs::symlink_metadata(&destination_path)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                let _ = remove_audio_replacement_journal_if_present(&canonical_root);
            }
            return Err(ApplicationRuntimeError::AudioReplacementFailed);
        }
    };
    let location = TrackLocation::available(destination_relative_path);
    if store
        .replace_track_audio(
            track.id,
            &location,
            replacement.audio_properties(),
            copy.bytes_copied,
            artwork.is_some(),
        )
        .is_err()
    {
        return Err(ApplicationRuntimeError::LibraryStoreFailed);
    }
    store
        .flush_durable()
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;

    let original_retained = trash_original(&original_path, &original).is_err();
    remove_audio_replacement_journal_if_present(&canonical_root)?;
    if management_mode == LibraryManagementMode::CopyAddedFilesIntoLibrary && !original_retained {
        // The replacement is complete. A move that fails leaves it under
        // its numbered name, which Organize my library renames later.
        let _ = move_managed_track_to_organized_place(
            &canonical_root,
            store,
            filesystem_validator,
            track.id,
        );
    }
    Ok(AudioReplacementOutcome { original_retained })
}

/// Where the replacement of `track` goes: the first candidate path that no
/// library track, the original included, holds and no file occupies.
fn replacement_destination(
    library_root: &Path,
    management_mode: LibraryManagementMode,
    store: &dyn LibraryStore,
    track: &Track,
    staged_path: &Path,
    source: AudioReplacementSource,
) -> ApplicationRuntimeResult<TrackRelativePath> {
    match management_mode {
        LibraryManagementMode::ReferenceFilesInPlace => {
            side_by_side_destination(library_root, store, track, staged_path, source)
        }
        LibraryManagementMode::CopyAddedFilesIntoLibrary => {
            managed_destination(library_root, store, track, staged_path)
        }
    }
}

fn is_free(
    library_root: &Path,
    store: &dyn LibraryStore,
    relative: &TrackRelativePath,
) -> ApplicationRuntimeResult<bool> {
    let holder = store
        .track_id_at(relative)
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
    Ok(holder.is_none() && !relative.resolve(library_root).exists())
}

fn side_by_side_destination(
    library_root: &Path,
    store: &dyn LibraryStore,
    track: &Track,
    staged_path: &Path,
    source: AudioReplacementSource,
) -> ApplicationRuntimeResult<TrackRelativePath> {
    let parent = track
        .location
        .relative_path
        .as_path()
        .parent()
        .unwrap_or_else(|| Path::new(""));
    let stem = track
        .location
        .relative_path
        .as_path()
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or(ApplicationRuntimeError::AudioReplacementFailed)?;
    let extension = staged_path
        .extension()
        .and_then(|extension| extension.to_str())
        .ok_or(ApplicationRuntimeError::AudioReplacementFailed)?;
    let label = source.side_by_side_label();
    for suffix in std::iter::once(String::new()).chain((2..10_000).map(|n| format!(" {n}"))) {
        let relative =
            TrackRelativePath::new(parent.join(format!("{stem}{label}{suffix}.{extension}")))
                .ok_or(ApplicationRuntimeError::AudioReplacementFailed)?;
        if is_free(library_root, store, &relative)? {
            return Ok(relative);
        }
    }
    Err(ApplicationRuntimeError::AudioReplacementFailed)
}

fn managed_destination(
    library_root: &Path,
    store: &dyn LibraryStore,
    track: &Track,
    staged_path: &Path,
) -> ApplicationRuntimeResult<TrackRelativePath> {
    let candidates = ManagedTrackPathPlanner::default()
        .candidates(ManagedTrackPathInput {
            metadata: &track.metadata,
            source_path: staged_path,
        })
        .map_err(|_| ApplicationRuntimeError::AudioReplacementFailed)?;
    for candidate in candidates {
        let plan = candidate.map_err(|_| ApplicationRuntimeError::AudioReplacementFailed)?;
        if is_free(library_root, store, &plan.relative_path)? {
            return Ok(plan.relative_path);
        }
    }
    Err(ApplicationRuntimeError::AudioReplacementFailed)
}

#[cfg(test)]
#[allow(clippy::panic, reason = "test failures use panic! to report context")]
mod tests {
    use std::time::{Duration, SystemTime};

    use sustain_domain::{PlayStatistics, Rating};
    use sustain_library_store::SqliteLibraryStore;
    use sustain_metadata::LoftyMetadataService;

    use super::*;

    #[test]
    fn reference_mode_publishes_side_by_side_using_the_replacement_extension() {
        let root = tempfile::tempdir().expect("tempdir");
        let track = sample_track("old.mp3");
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        store.save_track(track.clone()).expect("save track");
        fs::write(root.path().join("old (YouTube).opus"), b"occupied").expect("write collision");

        let youtube = side_by_side_destination(
            root.path(),
            &store,
            &track,
            Path::new("/staged/audio.opus"),
            AudioReplacementSource::Youtube,
        )
        .expect("destination");
        let file = side_by_side_destination(
            root.path(),
            &store,
            &track,
            Path::new("/staged/audio.flac"),
            AudioReplacementSource::File,
        )
        .expect("destination");

        assert_eq!(youtube.as_path(), Path::new("old (YouTube) 2.opus"));
        assert_eq!(file.as_path(), Path::new("old.flac"));
    }

    #[test]
    fn an_analysed_tempo_the_download_does_not_carry_still_verifies() {
        use sustain_domain::{Bpm, KeyOrigin, MusicalKey};

        let root = tempfile::tempdir().expect("library root");
        fs::write(root.path().join("old.mp3"), mp3_frames(4)).expect("write original");
        let staged = staged_mp3("audio.mp3", 4);

        // The library holds a measured tempo and key; the download has no
        // analysis tags, and the mirror leaves measured values off it.
        let mut track = sample_track("old.mp3");
        track.metadata.duration = Some(Duration::ZERO);
        track.metadata.title = Some("Kept".to_owned());
        track.metadata.bpm = Bpm::from_whole(120);
        track.metadata.bpm_set_by_user = false;
        track.metadata.key = Some(MusicalKey::CMajor);
        track.metadata.key_origin = KeyOrigin::Measured;
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        store.save_track(track.clone()).expect("save track");

        replace(
            root.path(),
            LibraryManagementMode::ReferenceFilesInPlace,
            &store,
            track.id,
            staged,
            AudioReplacementSource::Youtube,
        )
        .expect("a correctly mirrored download verifies");

        let replaced = store
            .track(track.id)
            .expect("load track")
            .expect("track exists");
        assert_eq!(replaced.metadata.bpm, Bpm::from_whole(120));
        assert_eq!(replaced.metadata.title.as_deref(), Some("Kept"));
    }

    #[test]
    fn a_file_replaces_any_track_and_keeps_its_library_fields() {
        let root = tempfile::tempdir().expect("library root");
        fs::write(root.path().join("old.mp3"), mp3_frames(4)).expect("write original");
        let mut track = sample_track("old.mp3");
        // Above YouTube's 192 kbps, and longer than the file: a file
        // replacement asks neither.
        track.metadata.bitrate_kbps = Some(320);
        track.metadata.title = Some("Kept".to_owned());
        track.rating = Rating::new(4).expect("rating");
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        store.save_track(track.clone()).expect("save track");

        replace(
            root.path(),
            LibraryManagementMode::ReferenceFilesInPlace,
            &store,
            track.id,
            staged_mp3("better.mp3", 8),
            AudioReplacementSource::File,
        )
        .expect("replaced");

        let replaced = store.track(track.id).expect("load").expect("track");
        assert_eq!(
            replaced.location.relative_path.as_path(),
            Path::new("old 2.mp3")
        );
        assert_eq!(replaced.metadata.title.as_deref(), Some("Kept"));
        assert_eq!(replaced.rating, track.rating);
        assert_eq!(replaced.metadata.bitrate_kbps, Some(128));
        assert!(root.path().join("old 2.mp3").is_file());
    }

    #[test]
    fn a_file_without_a_length_is_refused_before_anything_changes() {
        let root = tempfile::tempdir().expect("library root");
        fs::write(root.path().join("old.mp3"), mp3_frames(4)).expect("write original");
        let track = sample_track("old.mp3");
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        store.save_track(track.clone()).expect("save track");
        let staging = tempfile::tempdir().expect("staging");
        let path = staging.path().join("not-audio.mp3");
        fs::write(&path, b"not audio").expect("write");

        let result = replace(
            root.path(),
            LibraryManagementMode::ReferenceFilesInPlace,
            &store,
            track.id,
            StagedAudio {
                _directory: staging,
                path,
            },
            AudioReplacementSource::File,
        );

        assert_eq!(result, Err(ApplicationRuntimeError::AudioReplacementFailed));
        let unchanged = store.track(track.id).expect("load").expect("track");
        assert_eq!(unchanged.location, track.location);
        assert_eq!(
            fs::read_dir(root.path()).expect("list").count(),
            1,
            "only the original is in the library folder"
        );
    }

    #[test]
    fn an_organized_library_gives_the_replacement_the_original_s_place() {
        let root = tempfile::tempdir().expect("library root");
        let mut track = sample_track("Artist/Album/01 Song.mp3");
        track.metadata.title = Some("Song".to_owned());
        track.metadata.artist = Some("Artist".to_owned());
        track.metadata.album = Some("Album".to_owned());
        track.metadata.track_number = Some(1);
        let original = root.path().join("Artist/Album/01 Song.mp3");
        fs::create_dir_all(original.parent().expect("folder")).expect("create folders");
        fs::write(&original, mp3_frames(4)).expect("write original");
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        store.save_track(track.clone()).expect("save track");
        let trash = tempfile::tempdir().expect("trash");

        replace_track_audio(
            root.path(),
            LibraryManagementMode::CopyAddedFilesIntoLibrary,
            &store,
            &LoftyMetadataService,
            &ManagedLibraryFilesystemValidator::default(),
            track.id,
            staged_mp3("upgrade.mp3", 8),
            AudioReplacementSource::File,
            |path, _capability| fs::rename(path, trash.path().join("trashed.mp3")),
        )
        .expect("replaced");

        let replaced = store.track(track.id).expect("load").expect("track");
        assert_eq!(
            replaced.location.relative_path.as_path(),
            Path::new("Artist/Album/01 Song.mp3")
        );
        assert_eq!(
            fs::read_dir(original.parent().expect("folder"))
                .expect("list")
                .count(),
            1,
            "the replacement alone, under the original's name"
        );
        assert_eq!(
            fs::read(trash.path().join("trashed.mp3")).expect("trashed original"),
            mp3_frames(4)
        );
    }

    #[test]
    fn an_original_kept_out_of_the_trash_keeps_its_name_and_the_replacement_its_numbered_one() {
        let root = tempfile::tempdir().expect("library root");
        let mut track = sample_track("Artist/Album/01 Song.mp3");
        track.metadata.title = Some("Song".to_owned());
        track.metadata.artist = Some("Artist".to_owned());
        track.metadata.album = Some("Album".to_owned());
        track.metadata.track_number = Some(1);
        let original = root.path().join("Artist/Album/01 Song.mp3");
        fs::create_dir_all(original.parent().expect("folder")).expect("create folders");
        fs::write(&original, mp3_frames(4)).expect("write original");
        let store = SqliteLibraryStore::open_in_memory().expect("store");
        store.save_track(track.clone()).expect("save track");

        let outcome = replace_track_audio(
            root.path(),
            LibraryManagementMode::CopyAddedFilesIntoLibrary,
            &store,
            &LoftyMetadataService,
            &ManagedLibraryFilesystemValidator::default(),
            track.id,
            staged_mp3("upgrade.mp3", 8),
            AudioReplacementSource::File,
            |_path, _capability| Err(io::Error::other("no trash")),
        )
        .expect("replaced");

        assert!(outcome.original_retained);
        let replaced = store.track(track.id).expect("load").expect("track");
        assert_eq!(
            replaced.location.relative_path.as_path(),
            Path::new("Artist/Album/01 Song 2.mp3")
        );
        assert!(original.is_file());
    }

    fn replace(
        root: &Path,
        management_mode: LibraryManagementMode,
        store: &SqliteLibraryStore,
        track_id: TrackId,
        staged: StagedAudio,
        source: AudioReplacementSource,
    ) -> ApplicationRuntimeResult<AudioReplacementOutcome> {
        replace_track_audio(
            root,
            management_mode,
            store,
            &LoftyMetadataService,
            &ManagedLibraryFilesystemValidator::default(),
            track_id,
            staged,
            source,
            // Keep the test's files out of every real trash.
            |_original, _capability| Ok(()),
        )
    }

    /// `count` 128 kbps MPEG-1 Layer III frames: a real, if short, MP3.
    fn mp3_frames(count: usize) -> Vec<u8> {
        let mut frame = vec![0xFF, 0xFB, 0x90, 0x00];
        frame.resize(417, 0);
        frame.repeat(count)
    }

    fn staged_mp3(name: &str, frames: usize) -> StagedAudio {
        let directory = tempfile::tempdir().expect("staging directory");
        let path = directory.path().join(name);
        fs::write(&path, mp3_frames(frames)).expect("write staged audio");
        StagedAudio {
            _directory: directory,
            path,
        }
    }

    fn sample_track(relative_path: &str) -> Track {
        Track {
            id: TrackId::new(1).expect("track id"),
            location: TrackLocation::available(
                TrackRelativePath::new(relative_path).expect("relative path"),
            ),
            metadata: TrackMetadata {
                duration: Some(Duration::from_secs(180)),
                bitrate_kbps: Some(96),
                ..TrackMetadata::default()
            },
            rating: Rating::unrated(),
            checked: true,
            statistics: PlayStatistics::default(),
            file_size_bytes: Some(1),
            has_embedded_artwork: Some(false),
            file_modified_at: Some(SystemTime::UNIX_EPOCH),
        }
    }
}
