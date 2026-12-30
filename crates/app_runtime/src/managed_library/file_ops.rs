// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Filesystem primitives for the managed library: verified copies and
//! hard-link moves that never overwrite an existing destination, plus the
//! small `stat`-based helpers the import, consolidation, and journal-recovery
//! paths share.

use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    io::{BufReader, BufWriter, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, RawFd},
        unix::fs::MetadataExt,
    },
    path::{Component, Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

use rustix::{
    fd::OwnedFd,
    fs::{
        AtFlags, CWD, FileType, Mode, OFlags, RenameFlags, linkat, mkdirat, openat, renameat,
        renameat_with, statat, unlinkat,
    },
    io::Errno,
};
use sustain_domain::TrackContentHash;
use sustain_metadata::{copy_and_hash_reader_content, hash_reader_content};

#[derive(Clone, Debug)]
pub(crate) struct VerifiedFileCopy {
    pub(crate) destination_path: PathBuf,
    pub(crate) bytes_copied: u64,
    destination: PinnedFilePath,
    capability: RegularFileCapability,
}

impl VerifiedFileCopy {
    /// Removes the published copy, provided the destination still holds
    /// exactly the file this copy published.
    pub(crate) fn remove(&self) -> Result<(), ()> {
        remove_pinned_regular_file_matching_capability(&self.destination, &self.capability)
            .map_err(|_| ())
    }
}

#[derive(Clone, Debug)]
pub(crate) struct VerifiedFileStaging {
    temporary: PinnedFilePath,
    pub(crate) bytes_copied: u64,
    pub(crate) content_hash: TrackContentHash,
    capability: RegularFileCapability,
}

impl VerifiedFileStaging {
    pub(crate) fn path(&self) -> &Path {
        self.temporary.path()
    }
}

/// What a file held at one moment, as far as the filesystem tells: its
/// size and its modification and status-change times. Any write to the
/// file changes at least its status-change time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FileContentVersion {
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct FileIdentity {
    pub(crate) device: u64,
    pub(crate) inode: u64,
}

impl FileIdentity {
    /// The identity of the file `metadata` describes.
    pub(crate) fn of(metadata: &fs::Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct RegularFileCapability {
    file: Arc<File>,
    identity: FileIdentity,
}

#[derive(Clone, Debug)]
pub(super) enum RegularFileProbe {
    Present(RegularFileCapability),
    MissingOrNonRegular,
}

#[derive(Clone, Debug)]
pub(crate) struct PinnedFilePath {
    path: PathBuf,
    parent: Arc<File>,
    file_name: OsString,
}

impl RegularFileCapability {
    pub(crate) fn identity(&self) -> FileIdentity {
        self.identity
    }

    /// The version of the file's content now. An edit in place keeps the
    /// file's identity but changes its version (#383).
    pub(crate) fn content_version(&self) -> io::Result<FileContentVersion> {
        let metadata = self.file.metadata()?;
        Ok(FileContentVersion {
            size: metadata.size(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    pub(crate) fn try_clone_file(&self) -> io::Result<File> {
        self.file.try_clone()
    }
}

impl PinnedFilePath {
    pub(crate) fn existing_parent(path: &Path) -> io::Result<Self> {
        Self::new(path, false)
    }

    pub(crate) fn creating_parent(path: &Path) -> io::Result<Self> {
        Self::new(path, true)
    }

    pub(crate) fn in_open_parent(
        parent_path: &Path,
        parent: Arc<File>,
        file_name: &OsStr,
    ) -> io::Result<Self> {
        if !is_single_normal_component(file_name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "filesystem mutation target is not a single normal component",
            ));
        }
        Ok(Self {
            path: parent_path.join(file_name),
            parent,
            file_name: file_name.to_os_string(),
        })
    }

    fn new(path: &Path, create_parent: bool) -> io::Result<Self> {
        let parent_path = path.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "filesystem mutation target has no parent directory",
            )
        })?;
        let file_name = path.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "filesystem mutation target has no file name",
            )
        })?;
        if !is_single_normal_component(file_name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "filesystem mutation target is not a single normal component",
            ));
        }
        let parent = if create_parent {
            ensure_directory_all_open(parent_path, DEFAULT_DIRECTORY_MODE)?
        } else {
            open_directory_path(parent_path)?
        };
        Ok(Self {
            path: path.to_path_buf(),
            parent: Arc::new(parent),
            file_name: file_name.to_os_string(),
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn exists(&self) -> io::Result<bool> {
        match statat(
            self.parent.as_ref(),
            &self.file_name,
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(_) => Ok(true),
            Err(Errno::NOENT) => Ok(false),
            Err(error) => Err(io::Error::from(error)),
        }
    }

    pub(crate) fn refers_to(&self, capability: &RegularFileCapability) -> io::Result<bool> {
        match statat(
            self.parent.as_ref(),
            &self.file_name,
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(metadata) if FileType::from_raw_mode(metadata.st_mode) == FileType::RegularFile => {
                Ok(FileIdentity {
                    device: metadata.st_dev,
                    inode: metadata.st_ino,
                } == capability.identity)
            }
            Ok(_) => Ok(false),
            Err(error) => Err(io::Error::from(error)),
        }
    }

    pub(crate) fn open_regular_file(&self) -> Result<RegularFileCapability, FileMoveError> {
        let file = openat(
            self.parent.as_ref(),
            &self.file_name,
            REGULAR_FILE_OPEN_FLAGS,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(|_| FileMoveError::SourceUnavailable)?;
        regular_file_capability_from_file(file)
    }

    pub(crate) fn create_new_file(&self) -> io::Result<File> {
        openat(
            self.parent.as_ref(),
            &self.file_name,
            CREATE_REGULAR_FILE_FLAGS,
            PRIVATE_FILE_MODE,
        )
        .map(File::from)
        .map_err(io::Error::from)
    }

    pub(crate) fn open_directory(&self) -> io::Result<File> {
        openat(
            self.parent.as_ref(),
            &self.file_name,
            DIRECTORY_OPEN_FLAGS,
            Mode::empty(),
        )
        .map(File::from)
        .map_err(io::Error::from)
    }

    pub(crate) fn refers_to_directory(&self, directory: &File) -> io::Result<bool> {
        let retained = directory.metadata()?;
        match statat(
            self.parent.as_ref(),
            &self.file_name,
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(pathname) => Ok(retained.is_dir()
                && FileType::from_raw_mode(pathname.st_mode) == FileType::Directory
                && retained.dev() == pathname.st_dev
                && retained.ino() == pathname.st_ino),
            Err(error) => Err(io::Error::from(error)),
        }
    }

    pub(crate) fn link_from(&self, capability: &RegularFileCapability) -> io::Result<()> {
        let source = proc_self_fd_path(capability.file.as_raw_fd());
        linkat(
            CWD,
            &source,
            self.parent.as_ref(),
            &self.file_name,
            AtFlags::SYMLINK_FOLLOW,
        )
        .map_err(io::Error::from)
    }

    /// Renames `self` to `destination` without overwriting an existing entry.
    ///
    /// Uses `renameat2(..., RENAME_NOREPLACE)` where the filesystem supports
    /// it. Drivers that do not implement `renameat2` flags (such as `ntfs-3g`
    /// over FUSE and some network filesystems) reject the call with `EINVAL`,
    /// `ENOSYS`, or `EOPNOTSUPP`; on those, falls back to checking that
    /// `destination` does not exist and calling `renameat`.
    pub(crate) fn rename_without_overwrite_to(&self, destination: &Self) -> io::Result<()> {
        self.rename_without_overwrite_with(destination, |source, target| {
            renameat_with(
                source.parent.as_ref(),
                &source.file_name,
                target.parent.as_ref(),
                &target.file_name,
                RenameFlags::NOREPLACE,
            )
        })
    }

    fn rename_without_overwrite_with(
        &self,
        destination: &Self,
        noreplace: impl FnOnce(&Self, &Self) -> Result<(), Errno>,
    ) -> io::Result<()> {
        match noreplace(self, destination) {
            Ok(()) => Ok(()),
            Err(Errno::INVAL | Errno::NOSYS | Errno::OPNOTSUPP) => {
                if destination.exists()? {
                    return Err(io::Error::from(Errno::EXIST));
                }
                renameat(
                    self.parent.as_ref(),
                    &self.file_name,
                    destination.parent.as_ref(),
                    &destination.file_name,
                )
                .map_err(io::Error::from)
            }
            Err(error) => Err(io::Error::from(error)),
        }
    }

    pub(crate) fn unlink(&self) -> io::Result<()> {
        unlinkat(self.parent.as_ref(), &self.file_name, AtFlags::empty()).map_err(io::Error::from)
    }

    pub(crate) fn create_directory(&self, mode: Mode) -> io::Result<()> {
        mkdirat(self.parent.as_ref(), &self.file_name, mode).map_err(io::Error::from)?;
        self.sync_parent()
    }

    pub(crate) fn remove_directory(&self) -> io::Result<()> {
        unlinkat(self.parent.as_ref(), &self.file_name, AtFlags::REMOVEDIR)
            .map_err(io::Error::from)?;
        self.sync_parent()
    }

    pub(crate) fn sync_parent(&self) -> io::Result<()> {
        self.parent.sync_all()
    }

    fn temporary_sibling(&self, kind: &str) -> io::Result<Self> {
        static NEXT_TEMPORARY_ID: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let id = NEXT_TEMPORARY_ID.fetch_add(1, Ordering::Relaxed);
            let file_name =
                OsString::from(format!(".sustain-{kind}-{}-{id}.tmp", std::process::id()));
            let candidate = Self {
                path: self.path.with_file_name(&file_name),
                parent: self.parent.clone(),
                file_name,
            };
            if !candidate.exists()? {
                return Ok(candidate);
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not reserve temporary sibling pathname",
        ))
    }
}

const DIRECTORY_OPEN_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const REGULAR_FILE_OPEN_FLAGS: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
const CREATE_REGULAR_FILE_FLAGS: OFlags = OFlags::RDWR
    .union(OFlags::CREATE)
    .union(OFlags::EXCL)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const DEFAULT_DIRECTORY_MODE: Mode = Mode::RUSR
    .union(Mode::WUSR)
    .union(Mode::XUSR)
    .union(Mode::RGRP)
    .union(Mode::XGRP)
    .union(Mode::ROTH)
    .union(Mode::XOTH);
pub(crate) const PRIVATE_DIRECTORY_MODE: Mode = Mode::RUSR.union(Mode::WUSR).union(Mode::XUSR);
const PRIVATE_FILE_MODE: Mode = Mode::RUSR.union(Mode::WUSR);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct EmptyDirectoryPruneOutcome {
    pub(crate) failed: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum EmptyDirectoryPruneError {
    RootUnavailable,
    SourceOutsideManagedRoot,
    InspectDirectoryFailed,
    RemoveDirectoryFailed,
    SyncParentDirectoryFailed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum VerifiedFileCopyError {
    SourceUnavailable,
    SourceIsNotFile,
    DestinationHasNoParent,
    DestinationExists,
    CreateDestinationDirectoryFailed,
    CreateTemporaryFileFailed,
    CopyFailed,
    SizeMismatch {
        expected: u64,
        actual: u64,
    },
    HashMismatch {
        expected: TrackContentHash,
        actual: TrackContentHash,
    },
    SyncCopiedFileFailed,
    FinalizeFailed,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FileMoveError {
    SourceUnavailable,
    SourceIsNotFile,
    DestinationExists,
    CreateDestinationDirectoryFailed,
    SourceChanged,
    LinkFailed,
    SyncDestinationDirectoryFailed,
    RemoveSourceFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FileTrashError {
    SourceUnavailable,
    SourceIsNotFile,
    SourceChanged,
    StageFailed,
    SyncParentDirectoryFailed,
    TrashBackendFailed,
    RestoreFailed,
}

pub(crate) fn copy_file_verified(
    source_path: &Path,
    destination_path: &Path,
    expected_hash: &TrackContentHash,
) -> Result<VerifiedFileCopy, VerifiedFileCopyError> {
    if destination_path.exists() {
        return Err(VerifiedFileCopyError::DestinationExists);
    }

    let destination_parent = destination_path
        .parent()
        .ok_or(VerifiedFileCopyError::DestinationHasNoParent)?;
    ensure_directory_all(destination_parent)
        .map_err(|_| VerifiedFileCopyError::CreateDestinationDirectoryFailed)?;
    let staged_name = destination_path
        .file_name()
        .ok_or(VerifiedFileCopyError::DestinationHasNoParent)?;
    let staging = copy_file_to_staging_verified(source_path, staged_name, destination_parent)?;
    if &staging.content_hash != expected_hash {
        let actual = staging.content_hash.clone();
        remove_staged_file(staging);
        return Err(VerifiedFileCopyError::HashMismatch {
            expected: expected_hash.clone(),
            actual,
        });
    }
    publish_staged_file(staging, destination_path)
}

/// Copy the file at `source_path` into a staging file named `staged_name`,
/// in a workspace folder of its own in `staging_directory`, and verify the
/// copy. The name is the one the copy is to be read by: what it is read
/// and repaired as before publication goes by it.
pub(crate) fn copy_file_to_staging_verified(
    source_path: &Path,
    staged_name: &OsStr,
    staging_directory: &Path,
) -> Result<VerifiedFileStaging, VerifiedFileCopyError> {
    let source = open_regular_file(source_path).map_err(map_source_copy_error)?;
    let source_metadata = source
        .file
        .metadata()
        .map_err(|_| VerifiedFileCopyError::SourceUnavailable)?;
    ensure_directory_all(staging_directory)
        .map_err(|_| VerifiedFileCopyError::CreateDestinationDirectoryFailed)?;
    let temporary = create_temporary_copy_path(staging_directory, staged_name)?;
    let workspace = temporary
        .path()
        .parent()
        .map(Path::to_path_buf)
        .ok_or(VerifiedFileCopyError::CreateTemporaryFileFailed)?;
    let Ok(file) = temporary.create_new_file() else {
        remove_staging_directory(&workspace);
        return Err(VerifiedFileCopyError::CreateTemporaryFileFailed);
    };
    let Ok(capability) = regular_file_capability_from_file(file) else {
        // The file was made, in a folder of this copy's own, a moment ago.
        let _ = fs::remove_file(temporary.path());
        remove_staging_directory(&workspace);
        return Err(VerifiedFileCopyError::CreateTemporaryFileFailed);
    };
    let result = copy_file_to_staging_verified_inner(
        &source,
        &capability,
        source_metadata.len(),
        source_metadata.permissions(),
    );
    match result {
        Ok((bytes_copied, content_hash)) => Ok(VerifiedFileStaging {
            temporary,
            bytes_copied,
            content_hash,
            capability,
        }),
        Err(error) => {
            discard_staging(&temporary, &capability);
            Err(error)
        }
    }
}

fn copy_file_to_staging_verified_inner(
    source: &RegularFileCapability,
    temporary: &RegularFileCapability,
    expected_size: u64,
    source_permissions: fs::Permissions,
) -> Result<(u64, TrackContentHash), VerifiedFileCopyError> {
    let mut reader = BufReader::new(
        source
            .file
            .try_clone()
            .map_err(|_| VerifiedFileCopyError::CopyFailed)?,
    );
    let mut writer = BufWriter::new(
        temporary
            .file
            .try_clone()
            .map_err(|_| VerifiedFileCopyError::CopyFailed)?,
    );
    let (bytes_copied, content_hash) = copy_and_hash_reader_content(&mut reader, &mut writer)
        .map_err(|_| VerifiedFileCopyError::CopyFailed)?;
    writer
        .flush()
        .map_err(|_| VerifiedFileCopyError::CopyFailed)?;
    if bytes_copied != expected_size {
        return Err(VerifiedFileCopyError::SizeMismatch {
            expected: expected_size,
            actual: bytes_copied,
        });
    }

    temporary
        .file
        .set_permissions(source_permissions)
        .map_err(|_| VerifiedFileCopyError::CopyFailed)?;
    temporary
        .file
        .sync_all()
        .map_err(|_| VerifiedFileCopyError::SyncCopiedFileFailed)?;
    let mut staged_reader = temporary
        .file
        .try_clone()
        .map_err(|_| VerifiedFileCopyError::CopyFailed)?;
    staged_reader
        .seek(SeekFrom::Start(0))
        .map_err(|_| VerifiedFileCopyError::CopyFailed)?;
    let actual_hash =
        hash_reader_content(&mut staged_reader).map_err(|_| VerifiedFileCopyError::CopyFailed)?;
    if actual_hash != content_hash {
        return Err(VerifiedFileCopyError::HashMismatch {
            expected: content_hash,
            actual: actual_hash,
        });
    }
    Ok((bytes_copied, actual_hash))
}

/// Publishes the staged copy at `destination_path` without overwriting.
/// Publication owns the staging file: on every failure the staged copy is
/// removed, so a refused destination never leaves a hidden full copy behind.
pub(crate) fn publish_staged_file(
    staging: VerifiedFileStaging,
    destination_path: &Path,
) -> Result<VerifiedFileCopy, VerifiedFileCopyError> {
    let destination = match PinnedFilePath::creating_parent(destination_path) {
        Ok(destination) => destination,
        Err(_) => {
            remove_staged_file(staging);
            return Err(VerifiedFileCopyError::CreateDestinationDirectoryFailed);
        }
    };
    match destination.exists() {
        Ok(false) => {}
        Ok(true) => {
            remove_staged_file(staging);
            return Err(VerifiedFileCopyError::DestinationExists);
        }
        Err(_) => {
            remove_staged_file(staging);
            return Err(VerifiedFileCopyError::FinalizeFailed);
        }
    }

    // `rename` replaces existing files on Unix. A hard link created in the same
    // directory gives us no-overwrite finalization: it fails if the destination
    // appeared while we were copying. The inode is synced before publication;
    // syncing the directory after the link and again after removing the temp
    // name makes the final namespace durable before SQLite can reference it.
    destination.link_from(&staging.capability).map_err(|_| {
        remove_staged_file(staging.clone());
        VerifiedFileCopyError::FinalizeFailed
    })?;
    if !destination.refers_to(&staging.capability).unwrap_or(false)
        || destination.sync_parent().is_err()
    {
        let _ = remove_pinned_regular_file_matching_capability(&destination, &staging.capability);
        remove_staged_file(staging);
        return Err(VerifiedFileCopyError::FinalizeFailed);
    }
    if remove_pinned_regular_file_matching_capability(&staging.temporary, &staging.capability)
        .is_err()
    {
        let _ = remove_pinned_regular_file_matching_capability(&destination, &staging.capability);
        if let Some(directory) = staging.temporary.path().parent() {
            remove_staging_directory(directory);
        }
        return Err(VerifiedFileCopyError::FinalizeFailed);
    }
    if let Some(directory) = staging.temporary.path().parent() {
        remove_staging_directory(directory);
    }

    Ok(VerifiedFileCopy {
        destination_path: destination_path.to_path_buf(),
        bytes_copied: staging.bytes_copied,
        destination,
        capability: staging.capability,
    })
}

pub(crate) fn remove_staged_file(staging: VerifiedFileStaging) {
    discard_staging(&staging.temporary, &staging.capability);
}

pub(crate) fn refresh_verified_staging(
    staging: &mut VerifiedFileStaging,
) -> Result<(), VerifiedFileCopyError> {
    let capability = staging
        .temporary
        .open_regular_file()
        .map_err(|_| VerifiedFileCopyError::FinalizeFailed)?;
    if !staging
        .temporary
        .refers_to(&capability)
        .map_err(|_| VerifiedFileCopyError::FinalizeFailed)?
    {
        return Err(VerifiedFileCopyError::FinalizeFailed);
    }
    // The staged file is this one now, so removing the staging removes it
    // even if verifying it fails below.
    staging.capability = capability;

    let metadata = staging
        .capability
        .file
        .metadata()
        .map_err(|_| VerifiedFileCopyError::FinalizeFailed)?;
    let mut reader = staging
        .capability
        .try_clone_file()
        .map_err(|_| VerifiedFileCopyError::FinalizeFailed)?;
    let content_hash =
        hash_reader_content(&mut reader).map_err(|_| VerifiedFileCopyError::FinalizeFailed)?;

    staging.bytes_copied = metadata.len();
    staging.content_hash = content_hash;
    Ok(())
}

/// A staging path for a copy of the file named `file_name`: that name, in
/// a workspace folder of its own made in `parent`. A staged copy is read
/// and repaired before it is published, and metadata operations go by a
/// file's name — its format by the extension, a missing title by the rest
/// — so the copy is read as its source would be (#375). The workspace
/// prefix keeps a scan or an import from taking it for a track.
fn create_temporary_copy_path(
    parent: &Path,
    file_name: &OsStr,
) -> Result<PinnedFilePath, VerifiedFileCopyError> {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();

    for attempt in 0..100u32 {
        let directory = parent.join(format!(
            ".sustain-copy-{}-{unique}-{attempt}",
            std::process::id()
        ));
        match mkdirat(CWD, &directory, PRIVATE_DIRECTORY_MODE) {
            Ok(()) => {
                return PinnedFilePath::existing_parent(&directory.join(file_name)).map_err(|_| {
                    remove_staging_directory(&directory);
                    VerifiedFileCopyError::CreateTemporaryFileFailed
                });
            }
            Err(Errno::EXIST) => {}
            Err(_) => return Err(VerifiedFileCopyError::CreateTemporaryFileFailed),
        }
    }

    Err(VerifiedFileCopyError::CreateTemporaryFileFailed)
}

/// Remove the workspace folder a staged copy was made in, once the copy
/// is gone from it. A folder left behind by a crash is empty, or holds an
/// unpublished copy; either way scans pass it by.
fn remove_staging_directory(directory: &Path) {
    let _ = fs::remove_dir(directory);
}

/// Remove a staged copy and the workspace folder it was made in.
fn discard_staging(temporary: &PinnedFilePath, capability: &RegularFileCapability) {
    if remove_pinned_regular_file_matching_capability(temporary, capability).is_ok()
        && let Some(directory) = temporary.path().parent()
    {
        remove_staging_directory(directory);
    }
}

pub(crate) fn move_file_without_copy_or_overwrite(
    source_path: &Path,
    destination_path: &Path,
) -> Result<(), FileMoveError> {
    let source = open_regular_file(source_path)?;
    move_file_without_copy_or_overwrite_matching_capability(source_path, destination_path, &source)
}

pub(crate) fn move_file_without_copy_or_overwrite_matching_capability(
    source_path: &Path,
    destination_path: &Path,
    source: &RegularFileCapability,
) -> Result<(), FileMoveError> {
    let source_path = PinnedFilePath::existing_parent(source_path)
        .map_err(|_| FileMoveError::SourceUnavailable)?;
    if !source_path
        .refers_to(source)
        .map_err(|_| FileMoveError::SourceUnavailable)?
    {
        return Err(FileMoveError::SourceChanged);
    }
    let destination = PinnedFilePath::creating_parent(destination_path)
        .map_err(|_| FileMoveError::CreateDestinationDirectoryFailed)?;
    if destination
        .exists()
        .map_err(|_| FileMoveError::SourceUnavailable)?
    {
        return Err(FileMoveError::DestinationExists);
    }
    destination
        .link_from(source)
        .map_err(|_| FileMoveError::LinkFailed)?;
    if !destination.refers_to(source).unwrap_or(false) {
        let _ = remove_pinned_regular_file_matching_capability(&destination, source);
        return Err(FileMoveError::SourceChanged);
    }
    if destination.sync_parent().is_err() {
        let _ = remove_pinned_regular_file_matching_capability(&destination, source);
        return Err(FileMoveError::SyncDestinationDirectoryFailed);
    }
    if remove_pinned_regular_file_matching_capability(&source_path, source).is_err() {
        let _ = remove_pinned_regular_file_matching_capability(&destination, source);
        return Err(FileMoveError::RemoveSourceFailed);
    }

    Ok(())
}

pub(crate) fn open_regular_file(path: &Path) -> Result<RegularFileCapability, FileMoveError> {
    PinnedFilePath::existing_parent(path)
        .map_err(|_| FileMoveError::SourceUnavailable)?
        .open_regular_file()
}

/// Probe one consolidation source without collapsing resource, permission, or
/// unsafe-parent errors into a missing-file result.
pub(super) fn probe_regular_file(path: &Path) -> io::Result<RegularFileProbe> {
    let pinned = match PinnedFilePath::existing_parent(path) {
        Ok(pinned) => pinned,
        Err(error) if is_missing_or_non_regular_path_error(&error) => {
            return Ok(RegularFileProbe::MissingOrNonRegular);
        }
        Err(error) => return Err(error),
    };
    let file = match openat(
        pinned.parent.as_ref(),
        &pinned.file_name,
        REGULAR_FILE_OPEN_FLAGS,
        Mode::empty(),
    ) {
        Ok(file) => File::from(file),
        Err(Errno::NOENT | Errno::NOTDIR | Errno::LOOP) => {
            return Ok(RegularFileProbe::MissingOrNonRegular);
        }
        Err(error) => return Err(io::Error::from(error)),
    };
    let metadata = file.metadata()?;
    if !metadata.file_type().is_file() {
        return Ok(RegularFileProbe::MissingOrNonRegular);
    }
    Ok(RegularFileProbe::Present(RegularFileCapability {
        identity: FileIdentity::of(&metadata),
        file: Arc::new(file),
    }))
}

fn is_missing_or_non_regular_path_error(error: &io::Error) -> bool {
    error.raw_os_error() == Some(libc::ENOENT)
}

pub(crate) fn regular_file_capability_from_file(
    file: File,
) -> Result<RegularFileCapability, FileMoveError> {
    let metadata = file
        .metadata()
        .map_err(|_| FileMoveError::SourceUnavailable)?;
    if !metadata.file_type().is_file() {
        return Err(FileMoveError::SourceIsNotFile);
    }
    Ok(RegularFileCapability {
        identity: FileIdentity::of(&metadata),
        file: Arc::new(file),
    })
}

fn map_source_copy_error(error: FileMoveError) -> VerifiedFileCopyError {
    match error {
        FileMoveError::SourceIsNotFile => VerifiedFileCopyError::SourceIsNotFile,
        _ => VerifiedFileCopyError::SourceUnavailable,
    }
}

pub(crate) fn path_refers_to_capability(
    path: &Path,
    capability: &RegularFileCapability,
) -> Result<bool, FileMoveError> {
    PinnedFilePath::existing_parent(path)
        .map_err(|_| FileMoveError::SourceUnavailable)?
        .refers_to(capability)
        .map_err(|_| FileMoveError::SourceUnavailable)
}

pub(crate) fn link_file_capability(
    capability: &RegularFileCapability,
    destination_path: &Path,
) -> io::Result<()> {
    PinnedFilePath::creating_parent(destination_path)?.link_from(capability)
}

pub(crate) fn publish_file_capability(
    capability: &RegularFileCapability,
    destination_path: &Path,
) -> io::Result<PinnedFilePath> {
    let destination = PinnedFilePath::creating_parent(destination_path)?;
    publish_file_capability_to_pinned_path(capability, &destination)?;
    Ok(destination)
}

pub(crate) fn publish_file_capability_to_pinned_path(
    capability: &RegularFileCapability,
    destination: &PinnedFilePath,
) -> io::Result<()> {
    destination.link_from(capability)?;
    if !destination.refers_to(capability)? || destination.sync_parent().is_err() {
        let _ = remove_pinned_regular_file_matching_capability(destination, capability);
        return Err(io::Error::other(
            "published pathname could not be durably verified",
        ));
    }
    Ok(())
}

pub(crate) fn publish_pinned_file_without_overwrite(
    temporary: &PinnedFilePath,
    destination: &PinnedFilePath,
    capability: &RegularFileCapability,
) -> io::Result<()> {
    if !temporary.refers_to(capability)? {
        return Err(io::Error::other(
            "temporary publication pathname no longer refers to the retained file",
        ));
    }
    destination.link_from(capability)?;
    if !destination.refers_to(capability)? || destination.sync_parent().is_err() {
        let _ = remove_pinned_regular_file_matching_capability(destination, capability);
        return Err(io::Error::other(
            "published pathname does not refer to the retained file",
        ));
    }
    remove_pinned_regular_file_matching_capability(temporary, capability)
        .map_err(|_| io::Error::other("could not remove temporary publication alias"))
}

fn proc_self_fd_path(fd: RawFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{fd}"))
}

pub(crate) fn regular_file_identity(path: &Path) -> Result<FileIdentity, FileMoveError> {
    open_regular_file(path).map(|source| source.identity())
}

pub(crate) fn open_regular_file_if_present(
    path: &Path,
) -> Result<Option<RegularFileCapability>, FileTrashError> {
    match open_regular_file(path) {
        Ok(source) => Ok(Some(source)),
        Err(FileMoveError::SourceUnavailable)
            if fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        Err(FileMoveError::SourceIsNotFile) => Err(FileTrashError::SourceIsNotFile),
        Err(_) => Err(FileTrashError::SourceUnavailable),
    }
}

/// Move the open regular file to an unpredictable sibling name before handing
/// a pathname to a trash backend. The retained descriptor pins the inode, so a
/// replacement pathname cannot pass verification through immediate inode
/// reuse. If the source changes before the rename, the unrelated entry is
/// restored and retained.
#[cfg(test)]
pub(crate) fn trash_regular_file_matching_capability(
    path: &Path,
    source: &RegularFileCapability,
    trash_backend: impl FnOnce(&Path) -> Result<(), ()>,
) -> Result<(), FileTrashError> {
    let source_path =
        PinnedFilePath::existing_parent(path).map_err(|_| FileTrashError::StageFailed)?;
    let handoff = source_path
        .temporary_sibling("trash")
        .map_err(|_| FileTrashError::StageFailed)?;
    source_path
        .rename_without_overwrite_to(&handoff)
        .map_err(|_| FileTrashError::StageFailed)?;
    if source_path.sync_parent().is_err() {
        rollback_retained_handoff(&handoff, &source_path)?;
        return Err(FileTrashError::SyncParentDirectoryFailed);
    }

    let staged = handoff
        .open_regular_file()
        .map_err(|_| FileTrashError::SourceChanged)?;
    if staged.identity() != source.identity() {
        rollback_trash_handoff(&handoff, &source_path, &staged)?;
        return Err(FileTrashError::SourceChanged);
    }

    if trash_backend(handoff.path()).is_err() {
        rollback_trash_handoff(&handoff, &source_path, source)?;
        return Err(FileTrashError::TrashBackendFailed);
    }
    Ok(())
}

pub(crate) fn remove_regular_file_matching_capability(
    path: &Path,
    source: &RegularFileCapability,
) -> Result<(), FileTrashError> {
    let path = PinnedFilePath::existing_parent(path).map_err(|_| FileTrashError::StageFailed)?;
    remove_pinned_regular_file_matching_capability(&path, source)
}

pub(crate) fn remove_pinned_regular_file_matching_capability(
    path: &PinnedFilePath,
    source: &RegularFileCapability,
) -> Result<(), FileTrashError> {
    let handoff = path
        .temporary_sibling("remove")
        .map_err(|_| FileTrashError::StageFailed)?;
    path.rename_without_overwrite_to(&handoff)
        .map_err(|_| FileTrashError::StageFailed)?;
    if path.sync_parent().is_err() {
        rollback_retained_handoff(&handoff, path)?;
        return Err(FileTrashError::SyncParentDirectoryFailed);
    }
    let staged = handoff
        .open_regular_file()
        .map_err(|_| FileTrashError::SourceChanged)?;
    if staged.identity() != source.identity() {
        rollback_trash_handoff(&handoff, path, &staged)?;
        return Err(FileTrashError::SourceChanged);
    }
    handoff
        .unlink()
        .map_err(|_| FileTrashError::TrashBackendFailed)?;
    handoff
        .sync_parent()
        .map_err(|_| FileTrashError::SyncParentDirectoryFailed)
}

fn rollback_trash_handoff(
    handoff_path: &PinnedFilePath,
    source_path: &PinnedFilePath,
    expected: &RegularFileCapability,
) -> Result<(), FileTrashError> {
    if !handoff_path.refers_to(expected).unwrap_or(false) {
        return Err(FileTrashError::RestoreFailed);
    }
    handoff_path
        .rename_without_overwrite_to(source_path)
        .map_err(|_| FileTrashError::RestoreFailed)?;
    source_path
        .sync_parent()
        .map_err(|_| FileTrashError::RestoreFailed)
}

fn rollback_retained_handoff(
    handoff_path: &PinnedFilePath,
    source_path: &PinnedFilePath,
) -> Result<(), FileTrashError> {
    let staged = handoff_path
        .open_regular_file()
        .map_err(|_| FileTrashError::RestoreFailed)?;
    rollback_trash_handoff(handoff_path, source_path, &staged)
}

pub(super) fn rollback_file_move(
    source_path: &Path,
    destination_path: &Path,
) -> Result<(), FileMoveError> {
    match (
        path_is_regular_file(source_path),
        path_is_regular_file(destination_path),
    ) {
        (true, true) if paths_refer_to_same_file(source_path, destination_path) => {
            let source = open_regular_file(source_path)?;
            remove_regular_file_matching_capability(destination_path, &source)
                .map_err(|_| FileMoveError::RemoveSourceFailed)
        }
        (true, false) => Ok(()),
        (false, true) => move_file_without_copy_or_overwrite(destination_path, source_path),
        _ => Err(FileMoveError::SourceUnavailable),
    }
}

pub(super) fn path_is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_file())
        .unwrap_or(false)
}

pub(super) fn paths_refer_to_same_file(left: &Path, right: &Path) -> bool {
    match (fs::metadata(left), fs::metadata(right)) {
        (Ok(left), Ok(right)) => left.dev() == right.dev() && left.ino() == right.ino(),
        _ => false,
    }
}

pub(crate) fn remove_copied_files(copies: &[VerifiedFileCopy]) -> Result<(), ()> {
    let mut failed = false;
    for copy in copies.iter().rev() {
        if copy.remove().is_err() {
            failed = true;
        }
    }
    (!failed).then_some(()).ok_or(())
}

pub(crate) fn remove_file_and_sync_parent(path: &Path) -> io::Result<()> {
    let path = PinnedFilePath::existing_parent(path)?;
    match path.open_regular_file() {
        Ok(source) => remove_pinned_regular_file_matching_capability(&path, &source)
            .map_err(|_| io::Error::other("could not remove retained regular file")),
        Err(FileMoveError::SourceUnavailable) if !path.exists()? => Ok(()),
        Err(_) => Err(io::Error::other(
            "refused to remove a non-regular or unresolved pathname",
        )),
    }
}

pub(crate) fn prune_empty_ancestor_directories_for_sources(
    library_root: &Path,
    source_paths: &[PathBuf],
) -> EmptyDirectoryPruneOutcome {
    let mut outcome = EmptyDirectoryPruneOutcome::default();
    for source_path in source_paths {
        match prune_empty_ancestor_directories(library_root, source_path) {
            Ok(_) => {}
            Err(error) => {
                eprintln!(
                    "Sustain: could not prune empty managed-library folders above {}: {error:?}",
                    source_path.display()
                );
                outcome.failed = true;
            }
        }
    }
    outcome
}

fn prune_empty_ancestor_directories(
    library_root: &Path,
    source_path: &Path,
) -> Result<usize, EmptyDirectoryPruneError> {
    if source_path.strip_prefix(library_root).is_err() {
        return Err(EmptyDirectoryPruneError::SourceOutsideManagedRoot);
    }
    let root =
        open_directory_path(library_root).map_err(|_| EmptyDirectoryPruneError::RootUnavailable)?;
    if !root
        .metadata()
        .map_err(|_| EmptyDirectoryPruneError::RootUnavailable)?
        .is_dir()
    {
        return Err(EmptyDirectoryPruneError::RootUnavailable);
    }
    let mut removed_directories = 0;
    let mut directory = source_path.parent();

    while let Some(candidate) = directory {
        if candidate == library_root {
            break;
        }
        if candidate.strip_prefix(library_root).is_err() {
            return Err(EmptyDirectoryPruneError::SourceOutsideManagedRoot);
        }
        let relative_candidate = candidate
            .strip_prefix(library_root)
            .map_err(|_| EmptyDirectoryPruneError::SourceOutsideManagedRoot)?;
        match remove_empty_descendant_directory(&root, relative_candidate)? {
            EmptyDirectoryRemoveOutcome::Removed => {
                removed_directories += 1;
            }
            EmptyDirectoryRemoveOutcome::Missing => {}
            EmptyDirectoryRemoveOutcome::Stop => break,
        }

        directory = candidate.parent();
    }

    Ok(removed_directories)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EmptyDirectoryRemoveOutcome {
    Removed,
    Missing,
    Stop,
}

fn remove_empty_descendant_directory(
    root: &File,
    relative_directory: &Path,
) -> Result<EmptyDirectoryRemoveOutcome, EmptyDirectoryPruneError> {
    let mut components = relative_directory.components().collect::<Vec<_>>();
    let Some(Component::Normal(directory_name)) = components.pop() else {
        return Err(EmptyDirectoryPruneError::SourceOutsideManagedRoot);
    };
    let parent = match open_descendant_directory(root, &components) {
        Ok(parent) => parent,
        Err(DescendantDirectoryOpenError::Missing) => {
            return Ok(EmptyDirectoryRemoveOutcome::Missing);
        }
        Err(DescendantDirectoryOpenError::Unsafe) => {
            return Ok(EmptyDirectoryRemoveOutcome::Stop);
        }
        Err(DescendantDirectoryOpenError::Failed) => {
            return Err(EmptyDirectoryPruneError::InspectDirectoryFailed);
        }
    };

    match unlinkat(&parent, directory_name, AtFlags::REMOVEDIR) {
        Ok(()) => {
            File::from(parent)
                .sync_all()
                .map_err(|_| EmptyDirectoryPruneError::SyncParentDirectoryFailed)?;
            Ok(EmptyDirectoryRemoveOutcome::Removed)
        }
        Err(Errno::NOENT) => Ok(EmptyDirectoryRemoveOutcome::Missing),
        Err(Errno::LOOP | Errno::NOTDIR | Errno::NOTEMPTY) => Ok(EmptyDirectoryRemoveOutcome::Stop),
        Err(_) => Err(EmptyDirectoryPruneError::RemoveDirectoryFailed),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum DescendantDirectoryOpenError {
    Missing,
    Unsafe,
    Failed,
}

fn open_descendant_directory(
    root: &File,
    components: &[Component<'_>],
) -> Result<OwnedFd, DescendantDirectoryOpenError> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory =
        openat(root, ".", flags, Mode::empty()).map_err(map_descendant_directory_open_error)?;
    for component in components {
        let Component::Normal(name) = component else {
            return Err(DescendantDirectoryOpenError::Unsafe);
        };
        directory = openat(&directory, *name, flags, Mode::empty())
            .map_err(map_descendant_directory_open_error)?;
    }
    Ok(directory)
}

fn map_descendant_directory_open_error(error: Errno) -> DescendantDirectoryOpenError {
    match error {
        Errno::NOENT => DescendantDirectoryOpenError::Missing,
        Errno::LOOP | Errno::NOTDIR => DescendantDirectoryOpenError::Unsafe,
        _ => DescendantDirectoryOpenError::Failed,
    }
}

pub(crate) fn ensure_directory_all(path: &Path) -> io::Result<()> {
    ensure_directory_all_open(path, DEFAULT_DIRECTORY_MODE).map(drop)
}

pub(crate) fn sync_directory(path: &Path) -> io::Result<()> {
    open_directory_path(path)?.sync_all()
}

pub(crate) fn open_directory_path(path: &Path) -> io::Result<File> {
    open_or_create_directory_path(path, None)
}

pub(crate) fn ensure_directory_all_open(path: &Path, mode: Mode) -> io::Result<File> {
    open_or_create_directory_path(path, Some(mode))
}

fn open_or_create_directory_path(path: &Path, create_mode: Option<Mode>) -> io::Result<File> {
    let mut directory = openat(CWD, ".", DIRECTORY_OPEN_FLAGS, Mode::empty())
        .map(File::from)
        .map_err(io::Error::from)?;
    for component in path.components() {
        match component {
            Component::RootDir => {
                directory = openat(CWD, "/", DIRECTORY_OPEN_FLAGS, Mode::empty())
                    .map(File::from)
                    .map_err(io::Error::from)?;
            }
            Component::CurDir => {}
            Component::Normal(name) => {
                directory = open_or_create_descendant_directory(&directory, name, create_mode)?;
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "directory path contains an unsafe component",
                ));
            }
        }
    }
    Ok(directory)
}

fn open_or_create_descendant_directory(
    parent: &File,
    name: &OsStr,
    create_mode: Option<Mode>,
) -> io::Result<File> {
    match openat(parent, name, DIRECTORY_OPEN_FLAGS, Mode::empty()) {
        Ok(directory) => Ok(File::from(directory)),
        Err(Errno::NOENT) if create_mode.is_some() => {
            let mode = create_mode.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "missing directory creation mode",
                )
            })?;
            mkdirat(parent, name, mode).map_err(io::Error::from)?;
            parent.sync_all()?;
            openat(parent, name, DIRECTORY_OPEN_FLAGS, Mode::empty())
                .map(File::from)
                .map_err(io::Error::from)
        }
        Err(error) => Err(io::Error::from(error)),
    }
}

fn is_single_normal_component(name: &OsStr) -> bool {
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::MetadataExt, path::PathBuf};

    use sustain_metadata::hash_file_content;

    use super::{
        EmptyDirectoryPruneError, FileMoveError, FileTrashError, VerifiedFileCopyError,
        copy_file_to_staging_verified, copy_file_verified, open_regular_file,
        prune_empty_ancestor_directories, publish_staged_file,
        trash_regular_file_matching_capability,
    };

    #[test]
    fn a_refused_destination_parent_removes_the_staged_copy() {
        let root = unique_test_directory();
        let source = root.join("source.flac");
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(&source, b"audio bytes").expect("write source");
        // A regular file where the destination's artist folder belongs.
        fs::write(root.join("Artist"), b"not a folder").expect("obstruct destination parent");
        let staging =
            copy_file_to_staging_verified(&source, std::ffi::OsStr::new("song.flac"), &root)
                .expect("stage copy");

        let result = publish_staged_file(staging, &root.join("Artist/Album/01 Song.flac"));

        assert!(matches!(
            result,
            Err(VerifiedFileCopyError::CreateDestinationDirectoryFailed)
        ));
        let mut names = fs::read_dir(&root)
            .expect("list test directory")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(
            names,
            ["Artist", "source.flac"],
            "no staged copy left behind"
        );

        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn verified_copy_copies_and_verifies_file_before_finalizing() {
        let root = unique_test_directory();
        let source = root.join("source.flac");
        let destination = root.join("Artist").join("Album").join("01 Song.flac");
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(&source, b"audio bytes").expect("write source");
        let hash = hash_file_content(&source).expect("hash source");

        let copy = copy_file_verified(&source, &destination, &hash).expect("copy succeeds");

        assert_eq!(copy.destination_path, destination);
        assert_eq!(copy.bytes_copied, 11);
        assert_eq!(
            fs::read(&copy.destination_path).expect("read dest"),
            b"audio bytes"
        );
        assert_no_temporary_files(&root);

        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn verified_copy_refuses_to_overwrite_existing_destination() {
        let root = unique_test_directory();
        let source = root.join("source.flac");
        let destination = root.join("dest.flac");
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(&source, b"new bytes").expect("write source");
        fs::write(&destination, b"existing bytes").expect("write destination");
        let hash = hash_file_content(&source).expect("hash source");

        let result = copy_file_verified(&source, &destination, &hash);

        assert!(matches!(
            result,
            Err(VerifiedFileCopyError::DestinationExists)
        ));
        assert_eq!(
            fs::read(&destination).expect("read destination"),
            b"existing bytes"
        );
        assert_no_temporary_files(&root);

        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn verified_copy_removes_temporary_file_on_hash_mismatch() {
        let root = unique_test_directory();
        let source = root.join("source.flac");
        let destination = root.join("dest.flac");
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(&source, b"new bytes").expect("write source");
        let wrong_hash = sustain_domain::TrackContentHash::new(
            "0000000000000000000000000000000000000000000000000000000000000000",
        )
        .expect("valid hash");

        let result = copy_file_verified(&source, &destination, &wrong_hash);

        assert!(matches!(
            result,
            Err(VerifiedFileCopyError::HashMismatch { .. })
        ));
        assert!(!destination.exists());
        assert_no_temporary_files(&root);

        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn managed_move_uses_metadata_operations_and_refuses_overwrite() {
        let root = unique_test_directory();
        let source = root.join("source.flac");
        let destination = root.join("Artist").join("Album").join("01 Song.flac");
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(&source, b"audio bytes").expect("write source");
        let source_metadata = fs::metadata(&source).expect("source metadata");

        super::move_file_without_copy_or_overwrite(&source, &destination).expect("move succeeds");

        assert!(!source.exists());
        let destination_metadata = fs::metadata(&destination).expect("destination metadata");
        assert_eq!(source_metadata.dev(), destination_metadata.dev());
        assert_eq!(source_metadata.ino(), destination_metadata.ino());

        let second_source = root.join("second.flac");
        fs::write(&second_source, b"other bytes").expect("write second source");
        assert_eq!(
            super::move_file_without_copy_or_overwrite(&second_source, &destination),
            Err(FileMoveError::DestinationExists)
        );
        assert!(second_source.exists());

        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn managed_move_removes_long_valid_source_name() {
        let root = unique_test_directory();
        let source_name = format!("{}.flac", "a".repeat(235));
        let source = root.join(source_name);
        let destination = root.join("Artist").join("Album").join("01 Song.flac");
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(&source, b"audio bytes").expect("write source");
        let source_metadata = fs::metadata(&source).expect("source metadata");

        super::move_file_without_copy_or_overwrite(&source, &destination).expect("move succeeds");

        assert!(!source.exists());
        let destination_metadata = fs::metadata(&destination).expect("destination metadata");
        assert_eq!(source_metadata.dev(), destination_metadata.dev());
        assert_eq!(source_metadata.ino(), destination_metadata.ino());
        assert_no_temporary_files(&root);

        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn managed_move_refuses_source_inode_replacement_after_planning() {
        let root = unique_test_directory();
        let source = root.join("source.flac");
        let destination = root.join("Artist").join("Album").join("01 Song.flac");
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(&source, b"original bytes").expect("write source");
        let source_capability = open_regular_file(&source).expect("open source");
        fs::remove_file(&source).expect("remove original source");
        fs::write(&source, b"replacement bytes").expect("write replacement source");

        assert_eq!(
            super::move_file_without_copy_or_overwrite_matching_capability(
                &source,
                &destination,
                &source_capability,
            ),
            Err(FileMoveError::SourceChanged)
        );
        assert_eq!(
            fs::read(&source).expect("read replacement"),
            b"replacement bytes"
        );
        assert!(!destination.exists());

        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn trash_handoff_refuses_to_delete_a_replaced_source_path() {
        let root = unique_test_directory();
        let source = root.join("song.flac");
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(&source, b"original bytes").expect("write source");
        let source_capability = open_regular_file(&source).expect("open source");
        fs::remove_file(&source).expect("remove original");
        fs::write(&source, b"unrelated replacement").expect("write replacement");
        let mut backend_called = false;

        let result = trash_regular_file_matching_capability(&source, &source_capability, |_| {
            backend_called = true;
            Ok(())
        });

        assert_eq!(result, Err(FileTrashError::SourceChanged));
        assert!(!backend_called);
        assert_eq!(
            fs::read(&source).expect("read replacement"),
            b"unrelated replacement"
        );
        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn trash_handoff_restores_source_when_backend_fails() {
        let root = unique_test_directory();
        let source = root.join("song.flac");
        fs::create_dir_all(&root).expect("create test directory");
        fs::write(&source, b"audio bytes").expect("write source");
        let source_capability = open_regular_file(&source).expect("open source");

        let result =
            trash_regular_file_matching_capability(&source, &source_capability, |_| Err(()));

        assert_eq!(result, Err(FileTrashError::TrashBackendFailed));
        assert_eq!(
            fs::read(&source).expect("read restored source"),
            b"audio bytes"
        );
        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn empty_directory_prune_removes_empty_ancestors_but_not_library_root() {
        let root = unique_test_directory();
        let source = root.join("Loose").join("Album").join("song.flac");
        fs::create_dir_all(source.parent().expect("source parent")).expect("create source parent");

        assert_eq!(prune_empty_ancestor_directories(&root, &source), Ok(2));
        assert!(root.exists());
        assert!(!root.join("Loose").exists());

        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn empty_directory_prune_stops_at_sidecar_file() {
        let root = unique_test_directory();
        let album = root.join("Loose").join("Album");
        let source = album.join("song.flac");
        fs::create_dir_all(&album).expect("create album");
        fs::write(album.join(".keep"), b"sidecar").expect("write sidecar");

        assert_eq!(prune_empty_ancestor_directories(&root, &source), Ok(0));
        assert!(album.exists());

        fs::remove_dir_all(root).expect("remove test directory");
    }

    #[test]
    fn empty_directory_prune_refuses_paths_outside_library_root() {
        let root = unique_test_directory();
        let outside = unique_test_directory();
        fs::create_dir_all(&root).expect("create root");
        fs::create_dir_all(&outside).expect("create outside");

        assert_eq!(
            prune_empty_ancestor_directories(&root, &outside.join("song.flac")),
            Err(EmptyDirectoryPruneError::SourceOutsideManagedRoot)
        );
        assert!(outside.exists());

        fs::remove_dir_all(root).expect("remove test root");
        fs::remove_dir_all(outside).expect("remove test outside");
    }

    #[test]
    fn empty_directory_prune_never_follows_symlink_out_of_library_root() {
        let root = unique_test_directory();
        let outside = unique_test_directory();
        fs::create_dir_all(&root).expect("create root");
        fs::create_dir_all(outside.join("Album")).expect("create outside album");
        std::os::unix::fs::symlink(&outside, root.join("linked")).expect("create symlink");

        assert_eq!(
            prune_empty_ancestor_directories(&root, &root.join("linked/Album/song.flac")),
            Ok(0)
        );
        assert!(outside.join("Album").exists());
        assert!(root.join("linked").exists());

        fs::remove_dir_all(root).expect("remove test root");
        fs::remove_dir_all(outside).expect("remove test outside");
    }

    #[test]
    fn managed_directory_creation_refuses_symlink_components() {
        let root = unique_test_directory();
        let outside = unique_test_directory();
        fs::create_dir_all(&root).expect("create root");
        fs::create_dir_all(&outside).expect("create outside");
        std::os::unix::fs::symlink(&outside, root.join("linked")).expect("create symlink");

        assert!(super::ensure_directory_all(&root.join("linked/Album")).is_err());
        assert!(!outside.join("Album").exists());

        fs::remove_dir_all(root).expect("remove test root");
        fs::remove_dir_all(outside).expect("remove test outside");
    }

    #[test]
    fn pinned_publication_does_not_follow_a_replaced_parent_directory() {
        let root = unique_test_directory();
        let outside = unique_test_directory();
        let managed = root.join("managed");
        let displaced = root.join("displaced");
        let source = root.join("source.flac");
        fs::create_dir_all(&managed).expect("create managed directory");
        fs::create_dir_all(&outside).expect("create outside directory");
        fs::write(&source, b"audio bytes").expect("write source");
        let source = open_regular_file(&source).expect("open source");
        let destination =
            super::PinnedFilePath::existing_parent(&managed.join("song.flac")).expect("pin parent");
        fs::rename(&managed, &displaced).expect("displace pinned parent");
        std::os::unix::fs::symlink(&outside, &managed).expect("redirect original parent path");

        destination
            .link_from(&source)
            .expect("publish retained file");
        destination.sync_parent().expect("sync pinned parent");

        assert_eq!(
            fs::read(displaced.join("song.flac")).expect("read pinned publication"),
            b"audio bytes"
        );
        assert!(!outside.join("song.flac").exists());
        fs::remove_dir_all(root).expect("remove test root");
        fs::remove_dir_all(outside).expect("remove test outside");
    }

    #[test]
    fn rename_without_overwrite_falls_back_when_noreplace_is_unsupported() {
        for unsupported in [
            rustix::io::Errno::INVAL,
            rustix::io::Errno::NOSYS,
            rustix::io::Errno::OPNOTSUPP,
        ] {
            let root = tempfile::tempdir().expect("create test root");
            let source_path = root.path().join("source.flac");
            let destination_path = root.path().join("trashed.flac");
            fs::write(&source_path, b"audio bytes").expect("write source");
            let source = super::PinnedFilePath::existing_parent(&source_path).expect("pin source");
            let destination =
                super::PinnedFilePath::existing_parent(&destination_path).expect("pin destination");

            source
                .rename_without_overwrite_with(&destination, |_, _| Err(unsupported))
                .expect("fall back to plain renameat");

            assert!(!source_path.exists());
            assert_eq!(
                fs::read(&destination_path).expect("read renamed file"),
                b"audio bytes"
            );
        }
    }

    #[test]
    fn rename_without_overwrite_fallback_refuses_to_overwrite_existing_entry() {
        let root = tempfile::tempdir().expect("create test root");
        let source_path = root.path().join("source.flac");
        let existing_file = root.path().join("existing.flac");
        let dangling_link = root.path().join("dangling.flac");
        fs::write(&source_path, b"source bytes").expect("write source");
        fs::write(&existing_file, b"existing bytes").expect("write existing");
        std::os::unix::fs::symlink(root.path().join("absent"), &dangling_link)
            .expect("create dangling symlink");
        let source = super::PinnedFilePath::existing_parent(&source_path).expect("pin source");

        for target_path in [&existing_file, &dangling_link] {
            let destination =
                super::PinnedFilePath::existing_parent(target_path).expect("pin target");
            let error = source
                .rename_without_overwrite_with(&destination, |_, _| Err(rustix::io::Errno::INVAL))
                .expect_err("must refuse existing destination");
            assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        }

        assert_eq!(
            fs::read(&source_path).expect("source must remain"),
            b"source bytes"
        );
        assert_eq!(
            fs::read(&existing_file).expect("existing file must remain untouched"),
            b"existing bytes"
        );
        assert!(
            fs::symlink_metadata(&dangling_link).is_ok(),
            "dangling symlink must remain untouched"
        );
    }

    #[test]
    fn rename_without_overwrite_does_not_fall_back_on_other_errors() {
        let root = tempfile::tempdir().expect("create test root");
        let source_path = root.path().join("source.flac");
        let destination_path = root.path().join("trashed.flac");
        fs::write(&source_path, b"audio bytes").expect("write source");
        let source = super::PinnedFilePath::existing_parent(&source_path).expect("pin source");
        let destination =
            super::PinnedFilePath::existing_parent(&destination_path).expect("pin destination");

        let error = source
            .rename_without_overwrite_with(&destination, |_, _| Err(rustix::io::Errno::XDEV))
            .expect_err("unexpected error must propagate");

        assert_eq!(error.raw_os_error(), Some(libc::EXDEV));
        assert!(source_path.exists());
        assert!(!destination_path.exists());
    }

    fn assert_no_temporary_files(root: &std::path::Path) {
        let entries = fs::read_dir(root).expect("read test directory");
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            assert!(
                !name.contains(".sustain-copy-"),
                "temporary file left behind: {name}"
            );
        }
    }

    fn unique_test_directory() -> PathBuf {
        let unique_suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock after unix epoch")
            .as_nanos();
        std::env::temp_dir().join(format!("sustain_managed_copy_test_{unique_suffix}"))
    }
}
