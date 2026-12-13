// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Crash recovery for YouTube audio replacement publication.

use std::{
    fs,
    io::{Read, Write},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use sustain_domain::{TrackContentHash, TrackId, TrackRelativePath};
use sustain_library_store::LibraryStore;
#[cfg(test)]
use sustain_metadata::hash_file_content;
use sustain_metadata::hash_reader_content;

use crate::{
    ApplicationRuntimeError, ApplicationRuntimeResult,
    managed_library::file_ops::{
        FileIdentity, FileMoveError, PinnedFilePath, open_regular_file,
        publish_pinned_file_without_overwrite, regular_file_capability_from_file,
        regular_file_identity, remove_file_and_sync_parent,
        remove_regular_file_matching_capability,
    },
};

const JOURNAL_FILE_NAME: &str = ".sustain-youtube-replacement-journal";
const JOURNAL_HEADER: &str = "# sustain youtube audio replacement journal v1";
const MAX_JOURNAL_BYTES: u64 = 16 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct YoutubeReplacementJournalEntry {
    pub(crate) track_id: TrackId,
    pub(crate) original_identity: FileIdentity,
    pub(crate) original_relative_path: TrackRelativePath,
    pub(crate) replacement_content_hash: TrackContentHash,
    pub(crate) replacement_size_bytes: u64,
    pub(crate) replacement_relative_path: TrackRelativePath,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct YoutubeReplacementRecoveryOutcome {
    pub(crate) original_retained: bool,
}

pub(crate) fn write_youtube_replacement_journal(
    library_root: &Path,
    entry: &YoutubeReplacementJournalEntry,
) -> ApplicationRuntimeResult<()> {
    if regular_file_identity(&entry.original_relative_path.resolve(library_root))
        != Ok(entry.original_identity)
        || !path_entry_is_missing(&entry.replacement_relative_path.resolve(library_root))?
    {
        return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
    }

    let journal_path = journal_path(library_root);
    if !path_entry_is_missing(&journal_path)? {
        return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
    }
    let temporary_path = temporary_journal_path(library_root);
    let result = (|| {
        let temporary = PinnedFilePath::existing_parent(&temporary_path)
            .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
        let mut file = temporary
            .create_new_file()
            .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
        let temporary_capability = regular_file_capability_from_file(
            file.try_clone()
                .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?,
        )
        .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
        writeln!(file, "{JOURNAL_HEADER}")
            .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
        writeln!(
            file,
            "replace\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            entry.track_id.get(),
            entry.original_identity.device,
            entry.original_identity.inode,
            entry.replacement_content_hash.as_str(),
            entry.replacement_size_bytes,
            encode_relative_path(&entry.original_relative_path),
            encode_relative_path(&entry.replacement_relative_path),
        )
        .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
        file.flush()
            .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
        file.sync_all()
            .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
        let journal = PinnedFilePath::existing_parent(&journal_path)
            .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
        publish_pinned_file_without_overwrite(&temporary, &journal, &temporary_capability)
            .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)
    })();
    if result.is_err() {
        let _ = remove_file_and_sync_parent(&temporary_path);
    }
    result
}

pub(crate) fn remove_youtube_replacement_journal_if_present(
    library_root: &Path,
) -> ApplicationRuntimeResult<()> {
    let path = journal_path(library_root);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => {
            let journal = open_regular_file(&path)
                .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
            remove_regular_file_matching_capability(&path, &journal)
                .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)
        }
        Err(_) => Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed),
    }
}

pub(crate) fn recover_youtube_replacement_journal(
    library_root: &Path,
    store: &dyn LibraryStore,
) -> ApplicationRuntimeResult<YoutubeReplacementRecoveryOutcome> {
    recover_youtube_replacement_journal_with(library_root, store)
}

fn recover_youtube_replacement_journal_with(
    library_root: &Path,
    store: &dyn LibraryStore,
) -> ApplicationRuntimeResult<YoutubeReplacementRecoveryOutcome> {
    let path = journal_path(library_root);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(YoutubeReplacementRecoveryOutcome::default());
        }
        Ok(_) => {}
        Err(_) => return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed),
    }
    let entry = read_youtube_replacement_journal(library_root)?;
    let track = store
        .track(entry.track_id)
        .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?
        .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
    let original_path = entry.original_relative_path.resolve(library_root);
    let replacement_path = entry.replacement_relative_path.resolve(library_root);
    let original = inspect_path(&original_path, entry.original_identity)?;
    let replacement = inspect_replacement_path(
        &replacement_path,
        &entry.replacement_content_hash,
        entry.replacement_size_bytes,
    )?;

    let original_is_authoritative = track.location.relative_path == entry.original_relative_path
        && !track.location.is_missing();
    let replacement_is_authoritative = track.location.relative_path
        == entry.replacement_relative_path
        && !track.location.is_missing();

    let original_retained = if original_is_authoritative {
        if !matches!(original, JournalPathState::Expected(_)) {
            return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
        }
        store
            .flush_durable()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        match replacement {
            JournalPathState::Missing => {}
            JournalPathState::Expected(identity) => {
                remove_matching_file(&replacement_path, identity)?;
            }
            JournalPathState::Unexpected => {
                return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
            }
        }
        false
    } else if replacement_is_authoritative {
        if !matches!(replacement, JournalPathState::Expected(_)) {
            return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
        }
        store
            .flush_durable()
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        match original {
            JournalPathState::Missing => false,
            // Recovery has no live descriptor from the original publication
            // attempt. Retain any surviving old pathname rather than deleting
            // a file based on a historical `(device, inode)` pair.
            JournalPathState::Expected(_) => true,
            JournalPathState::Unexpected => true,
        }
    } else {
        return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
    };

    remove_youtube_replacement_journal_if_present(library_root)?;
    Ok(YoutubeReplacementRecoveryOutcome { original_retained })
}

fn remove_matching_file(path: &Path, identity: FileIdentity) -> ApplicationRuntimeResult<()> {
    let source = open_regular_file(path)
        .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
    if source.identity() != identity {
        return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
    }
    remove_regular_file_matching_capability(path, &source)
        .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum JournalPathState {
    Missing,
    Expected(FileIdentity),
    Unexpected,
}

fn inspect_path(path: &Path, expected: FileIdentity) -> ApplicationRuntimeResult<JournalPathState> {
    match open_regular_file(path) {
        Ok(source) if source.identity() == expected => Ok(JournalPathState::Expected(expected)),
        Ok(_) => Ok(JournalPathState::Unexpected),
        Err(_) if path_entry_is_missing(path)? => Ok(JournalPathState::Missing),
        Err(_) => Ok(JournalPathState::Unexpected),
    }
}

fn inspect_replacement_path(
    path: &Path,
    expected_content_hash: &TrackContentHash,
    expected_size_bytes: u64,
) -> ApplicationRuntimeResult<JournalPathState> {
    match open_regular_file(path) {
        Ok(source) => {
            let mut file = source
                .try_clone_file()
                .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
            if file
                .metadata()
                .map(|metadata| metadata.len())
                .unwrap_or_default()
                == expected_size_bytes
                && hash_reader_content(&mut file) == Ok(expected_content_hash.clone())
            {
                Ok(JournalPathState::Expected(source.identity()))
            } else {
                Ok(JournalPathState::Unexpected)
            }
        }
        Err(_) if path_entry_is_missing(path)? => Ok(JournalPathState::Missing),
        Err(_) => Ok(JournalPathState::Unexpected),
    }
}

fn read_youtube_replacement_journal(
    library_root: &Path,
) -> ApplicationRuntimeResult<YoutubeReplacementJournalEntry> {
    let file = open_regular_file(&journal_path(library_root))
        .and_then(|journal| {
            journal
                .try_clone_file()
                .map_err(|_| FileMoveError::SourceUnavailable)
        })
        .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
    let mut contents = String::new();
    file.take(MAX_JOURNAL_BYTES + 1)
        .read_to_string(&mut contents)
        .map_err(|_| ApplicationRuntimeError::YoutubeAudioReplacementFailed)?;
    if contents.len() as u64 > MAX_JOURNAL_BYTES {
        return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
    }
    let mut lines = contents.lines();
    if lines.next() != Some(JOURNAL_HEADER) {
        return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
    }
    let mut parts = lines
        .next()
        .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementFailed)?
        .split('\t');
    let entry = YoutubeReplacementJournalEntry {
        track_id: match parts.next() {
            Some("replace") => parts
                .next()
                .and_then(|value| value.parse::<i64>().ok())
                .and_then(TrackId::new)
                .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementFailed)?,
            _ => return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed),
        },
        original_identity: FileIdentity {
            device: parse_u64(parts.next())?,
            inode: parse_u64(parts.next())?,
        },
        replacement_content_hash: parts
            .next()
            .and_then(TrackContentHash::new)
            .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementFailed)?,
        replacement_size_bytes: parse_u64(parts.next())?,
        original_relative_path: parts
            .next()
            .and_then(decode_relative_path)
            .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementFailed)?,
        replacement_relative_path: parts
            .next()
            .and_then(decode_relative_path)
            .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementFailed)?,
    };
    if parts.next().is_some() || lines.any(|line| !line.trim().is_empty()) {
        return Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed);
    }
    Ok(entry)
}

fn path_entry_is_missing(path: &Path) -> ApplicationRuntimeResult<bool> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Ok(_) => Ok(false),
        Err(_) => Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed),
    }
}

fn parse_u64(value: Option<&str>) -> ApplicationRuntimeResult<u64> {
    value
        .and_then(|value| value.parse().ok())
        .ok_or(ApplicationRuntimeError::YoutubeAudioReplacementFailed)
}

fn journal_path(library_root: &Path) -> PathBuf {
    library_root.join(JOURNAL_FILE_NAME)
}

fn temporary_journal_path(library_root: &Path) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    library_root.join(format!(
        ".sustain-youtube-replacement-journal-{}-{unique}.tmp",
        std::process::id()
    ))
}

fn encode_relative_path(relative_path: &TrackRelativePath) -> String {
    relative_path
        .as_path()
        .as_os_str()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn decode_relative_path(value: &str) -> Option<TrackRelativePath> {
    if !value.len().is_multiple_of(2) {
        return None;
    }
    let bytes = value
        .as_bytes()
        .chunks_exact(2)
        .map(|chunk| Some((hex_value(chunk[0])? << 4) | hex_value(chunk[1])?))
        .collect::<Option<Vec<_>>>()?;
    TrackRelativePath::new(PathBuf::from(std::ffi::OsString::from_vec(bytes)))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fs::{CWD, Mode, mkfifoat};
    use std::os::unix::fs::symlink;
    use sustain_domain::{
        PlayStatistics, Rating, Track, TrackAudioProperties, TrackLocation, TrackMetadata,
    };
    use sustain_library_store::SqliteLibraryStore;

    #[test]
    fn recovery_rejects_symlink_journal() {
        let root = tempfile::tempdir().expect("library root");
        let external = tempfile::NamedTempFile::new().expect("external file");
        symlink(external.path(), journal_path(root.path())).expect("create journal symlink");

        assert_eq!(
            recover_youtube_replacement_journal(
                root.path(),
                &SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store")
            ),
            Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed)
        );
    }

    #[test]
    fn recovery_rejects_fifo_journal_without_blocking() {
        let root = tempfile::tempdir().expect("library root");
        mkfifoat(CWD, journal_path(root.path()), Mode::RUSR | Mode::WUSR)
            .expect("create journal FIFO");

        assert_eq!(
            recover_youtube_replacement_journal(
                root.path(),
                &SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store")
            ),
            Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed)
        );
    }

    #[test]
    fn recovery_rolls_back_published_copy_when_sqlite_still_names_original() {
        let fixture = Fixture::new();

        let outcome = recover_youtube_replacement_journal_with(fixture.root.path(), &fixture.store)
            .expect("recover");

        assert_eq!(outcome, YoutubeReplacementRecoveryOutcome::default());
        assert!(fixture.original_path.exists());
        assert!(!fixture.replacement_path.exists());
        assert!(!journal_path(fixture.root.path()).exists());
    }

    #[test]
    fn recovery_clears_intent_when_copy_was_not_published() {
        let fixture = Fixture::intent_only();

        let outcome = recover_youtube_replacement_journal_with(fixture.root.path(), &fixture.store)
            .expect("recover");

        assert_eq!(outcome, YoutubeReplacementRecoveryOutcome::default());
        assert!(fixture.original_path.exists());
        assert!(!fixture.replacement_path.exists());
        assert!(!journal_path(fixture.root.path()).exists());
    }

    #[test]
    fn recovery_retains_old_source_after_sqlite_rebind_without_a_live_capability() {
        let fixture = Fixture::new();
        fixture.rebind_to_replacement();

        let outcome = recover_youtube_replacement_journal_with(fixture.root.path(), &fixture.store)
            .expect("recover");

        assert!(outcome.original_retained);
        assert!(fixture.original_path.exists());
        assert!(fixture.replacement_path.exists());
        assert!(!journal_path(fixture.root.path()).exists());
    }

    #[test]
    fn recovery_retains_unexpected_old_path_after_sqlite_rebind() {
        let fixture = Fixture::new();
        fixture.rebind_to_replacement();
        fs::remove_file(&fixture.original_path).expect("remove original");
        fs::write(&fixture.original_path, b"unrelated bytes").expect("replace original path");

        let outcome = recover_youtube_replacement_journal_with(fixture.root.path(), &fixture.store)
            .expect("recover");

        assert!(outcome.original_retained);
        assert_eq!(
            fs::read(&fixture.original_path).expect("read unrelated file"),
            b"unrelated bytes"
        );
        assert!(!journal_path(fixture.root.path()).exists());
    }

    #[test]
    fn recovery_retains_journal_when_replacement_identity_is_uncertain() {
        let fixture = Fixture::new();
        fixture.rebind_to_replacement();
        fs::remove_file(&fixture.replacement_path).expect("remove replacement");
        fs::write(&fixture.replacement_path, b"unrelated bytes!!").expect("replace destination");

        assert_eq!(
            recover_youtube_replacement_journal_with(fixture.root.path(), &fixture.store),
            Err(ApplicationRuntimeError::YoutubeAudioReplacementFailed)
        );
        assert!(journal_path(fixture.root.path()).exists());
    }

    struct Fixture {
        root: tempfile::TempDir,
        store: SqliteLibraryStore,
        original_path: PathBuf,
        replacement_path: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let fixture = Self::intent_only();
            fs::write(&fixture.replacement_path, b"replacement audio")
                .expect("publish replacement");
            fixture
        }

        fn intent_only() -> Self {
            let root = tempfile::tempdir().expect("library root");
            let original_path = root.path().join("old.mp3");
            let replacement_path = root.path().join("new.opus");
            fs::write(&original_path, b"old audio").expect("write original");
            fs::write(&replacement_path, b"replacement audio").expect("write replacement");
            let replacement_content_hash =
                hash_file_content(&replacement_path).expect("replacement content hash");
            fs::remove_file(&replacement_path).expect("reserve unpublished replacement path");
            let store = SqliteLibraryStore::open_in_memory().expect("in-memory SQLite store");
            let track_id = TrackId::new(1).expect("track id");
            store
                .save_track(Track {
                    id: track_id,
                    location: TrackLocation::available(relative("old.mp3")),
                    metadata: TrackMetadata::default(),
                    rating: Rating::unrated(),
                    checked: true,
                    statistics: PlayStatistics::default(),
                    file_size_bytes: Some(9),
                    has_embedded_artwork: Some(false),
                    file_modified_at: None,
                })
                .expect("save track");
            write_youtube_replacement_journal(
                root.path(),
                &YoutubeReplacementJournalEntry {
                    track_id,
                    original_identity: regular_file_identity(&original_path)
                        .expect("original identity"),
                    original_relative_path: relative("old.mp3"),
                    replacement_content_hash,
                    replacement_size_bytes: b"replacement audio".len() as u64,
                    replacement_relative_path: relative("new.opus"),
                },
            )
            .expect("write journal");
            Self {
                root,
                store,
                original_path,
                replacement_path,
            }
        }

        fn rebind_to_replacement(&self) {
            self.store
                .replace_track_audio(
                    TrackId::new(1).expect("track id"),
                    &TrackLocation::available(relative("new.opus")),
                    TrackAudioProperties::default(),
                    b"replacement audio".len() as u64,
                    false,
                )
                .expect("replace track audio");
        }
    }

    fn relative(path: &str) -> TrackRelativePath {
        TrackRelativePath::new(path).expect("relative path")
    }
}
