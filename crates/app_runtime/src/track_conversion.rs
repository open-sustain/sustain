// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Track conversion: a new version of library tracks, encoded in the
//! format the Encoding preferences choose.
//!
//! A conversion leaves the original alone and adds the new file as a new
//! library track that inherits everything the library knows of the
//! original — metadata, rating, play and skip counts, the dates it was
//! added and last played — and takes its place in every playlist. The user
//! then deletes the original, or keeps both.
//!
//! The task follows the CD import's shape: prepare on the GTK thread,
//! claiming the library task slot; run on a worker thread; apply or fail
//! back on the GTK thread. Each track is encoded to an unpublished staging
//! file beneath the library root, takes the library's tags, rating, and the
//! original's artwork, and is published with the no-overwrite move and
//! committed as its row in one step, journaled across the filesystem/SQLite
//! boundary like a CD rip.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sustain_domain::{
    EncodingProfile, LibraryManagementMode, ManagedTrackPathInput, ManagedTrackPathPlanner, Track,
    TrackId, TrackLocation, TrackRelativePath,
};
use sustain_encode::{AudioFileEncoder, EncodeError, EncodeProgress};
use sustain_library_store::LibraryStore;
use sustain_metadata::{MetadataService, SUSTAIN_WORKSPACE_NAME_PREFIX};

use crate::library_task::LibraryTaskKind;
use crate::managed_library::ManagedLibraryFilesystemValidator;
use crate::managed_library::file_ops::{
    move_file_without_copy_or_overwrite_matching_capability, open_regular_file,
    remove_file_and_sync_parent, remove_regular_file_matching_capability,
};
use crate::new_track_journal as journal;
use crate::{
    ApplicationRuntime, ApplicationRuntimeError, ApplicationRuntimeResult, NotificationCategory,
    NotificationSeverity, library_scan, notifications,
};

/// A prepared, slot-claiming conversion, handed to
/// [`run_track_conversion_task`] on a worker thread. Built only by
/// [`ApplicationRuntime::prepare_track_conversion`].
pub struct TrackConversionTask {
    library_path: PathBuf,
    management_mode: LibraryManagementMode,
    profile: EncodingProfile,
    originals: Vec<Track>,
    first_track_id: i64,
    library_store: Arc<dyn LibraryStore>,
    metadata_service: Arc<dyn MetadataService>,
    encoder: Arc<dyn AudioFileEncoder>,
    managed_library_filesystem_validator: ManagedLibraryFilesystemValidator,
    cancellation_requested: Arc<AtomicBool>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrackConversionProgress {
    pub completed_tracks: usize,
    pub total_tracks: usize,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackConversionResult {
    /// The new tracks, committed to the store.
    pub tracks: Vec<Track>,
    pub requested_tracks: usize,
    pub cancelled: bool,
    /// `Some` when a track failed; the tracks converted before it stay.
    pub failure: Option<String>,
}

impl ApplicationRuntime {
    /// Install the file encoder. The `app` composition root builds the
    /// concrete [`sustain_encode::GStreamerFileEncoder`]; tests inject fakes.
    pub fn set_audio_file_encoder(&mut self, encoder: Arc<dyn AudioFileEncoder>) {
        self.audio_file_encoder = Some(encoder);
    }

    /// The profile a conversion started now encodes into.
    pub fn conversion_profile(&self) -> EncodingProfile {
        self.settings.encoding.profile
    }

    /// Whether `track` can be converted: its file is there, and is not in
    /// the conversion's format already. A FLAC deeper than the FLAC
    /// profile's 16 bits is not: it can be converted down to them.
    pub fn can_convert_track(&self, track: &Track) -> bool {
        self.audio_file_encoder.is_some()
            && !track.location.is_missing()
            && !is_in_format(track, self.conversion_profile())
    }

    pub fn prepare_track_conversion(
        &mut self,
        track_ids: &[TrackId],
    ) -> ApplicationRuntimeResult<TrackConversionTask> {
        self.ensure_no_conflicting_library_mutation()?;
        let encoder = self
            .audio_file_encoder
            .clone()
            .ok_or(ApplicationRuntimeError::TrackConversionFailed)?;
        let metadata_service = self
            .metadata_service
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let library_store = self
            .library_store
            .clone()
            .ok_or(ApplicationRuntimeError::LibraryServicesUnavailable)?;
        let originals: Vec<Track> = track_ids
            .iter()
            .filter_map(|track_id| self.library_track(*track_id))
            .filter(|track| self.can_convert_track(track))
            .cloned()
            .collect();
        if originals.is_empty() {
            return Err(ApplicationRuntimeError::TrackUnavailable);
        }

        // The new files are published with the no-overwrite move beneath
        // the library path, which the filesystem must support.
        let library_path = self
            .library_root()
            .ok_or(ApplicationRuntimeError::LibraryPathUnavailable)?
            .to_path_buf();
        self.ensure_managed_library_filesystem_supported_at(&library_path)?;

        let profile = self.conversion_profile();
        if let Err(error) = encoder.ensure_available(profile) {
            self.push_ephemeral_notification(
                NotificationCategory::TrackConversion,
                NotificationSeverity::Error,
                error.to_string(),
            );
            return Err(ApplicationRuntimeError::TrackConversionFailed);
        }

        let first_track_id = library_scan::next_track_id(&self.library_tracks)?;
        let cancellation_requested = Arc::new(AtomicBool::new(false));
        self.start_library_task(
            LibraryTaskKind::TrackConversion,
            NotificationCategory::TrackConversion,
            notifications::track_conversion_running_text(),
            Some(cancellation_requested.clone()),
        )?;

        Ok(TrackConversionTask {
            library_path,
            management_mode: self.settings.library.management_mode,
            profile,
            originals,
            first_track_id,
            library_store,
            metadata_service,
            encoder,
            managed_library_filesystem_validator: self.managed_library_filesystem_validator.clone(),
            cancellation_requested,
        })
    }

    pub fn update_track_conversion_progress(&mut self, progress: TrackConversionProgress) {
        self.update_library_task_progress(
            LibraryTaskKind::TrackConversion,
            notifications::track_conversion_progress_text(
                progress.completed_tracks,
                progress.total_tracks,
            ),
        );
    }

    pub fn apply_track_conversion_result(&mut self, result: TrackConversionResult) {
        let converted = result.tracks.len();
        let profile = self.conversion_profile();
        self.insert_library_tracks(result.tracks);
        // The new tracks took the originals' places in the playlists, and
        // play as the originals do.
        if let Err(error) = self
            .reload_playlist_state()
            .and_then(|()| self.reload_track_playback_options())
        {
            self.push_ephemeral_notification(
                NotificationCategory::TrackConversion,
                NotificationSeverity::Error,
                notifications::runtime_error_text(&error),
            );
        }
        self.refresh_playback_queue_track_ids();
        self.wake_background_sweeps();
        self.finish_library_task(LibraryTaskKind::TrackConversion);
        let severity = if result.failure.is_some() {
            NotificationSeverity::Warning
        } else {
            NotificationSeverity::Info
        };
        self.push_ephemeral_notification(
            NotificationCategory::TrackConversion,
            severity,
            notifications::track_conversion_outcome_text(
                converted,
                result.requested_tracks,
                profile.format_name(),
                result.cancelled,
                result.failure.as_deref(),
            ),
        );
    }

    /// End the running conversion with `error`.
    pub fn fail_track_conversion(&mut self, error: ApplicationRuntimeError) {
        self.finish_library_task(LibraryTaskKind::TrackConversion);
        self.report_track_conversion_error(&error);
    }

    /// Tell the user why [`Self::prepare_track_conversion`] refused to
    /// start. The refusal claimed nothing.
    pub fn report_track_conversion_error(&mut self, error: &ApplicationRuntimeError) {
        if !self.report_managed_library_filesystem_error(error) {
            self.push_ephemeral_notification(
                NotificationCategory::TrackConversion,
                NotificationSeverity::Error,
                notifications::runtime_error_text(error),
            );
        }
    }
}

/// Whether `track`'s file is in `profile`'s format already: of its
/// extension, and no deeper than the bit depth it writes.
fn is_in_format(track: &Track, profile: EncodingProfile) -> bool {
    let has_extension = track
        .location
        .path()
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case(profile.file_extension()));
    let is_deeper = matches!(
        (track.metadata.bit_depth, profile.bit_depth()),
        (Some(bits), Some(written)) if bits > written
    );
    has_extension && !is_deeper
}

/// Convert every track of `task`, in order, stopping at the first failure
/// or at cancellation. The tracks converted until then stay converted.
pub fn run_track_conversion_task(
    task: TrackConversionTask,
    mut progress: impl FnMut(TrackConversionProgress),
) -> ApplicationRuntimeResult<TrackConversionResult> {
    task.managed_library_filesystem_validator
        .validate(&task.library_path)
        .map_err(ApplicationRuntimeError::ManagedLibraryFilesystemUnsupported)?;
    // Finish or roll back a publish an earlier crash interrupted.
    journal::recover(&task.library_path, task.library_store.as_ref())
        .map_err(|_| ApplicationRuntimeError::TrackConversionFailed)?;

    let total = task.originals.len();
    let mut result = TrackConversionResult {
        tracks: Vec::new(),
        requested_tracks: total,
        cancelled: false,
        failure: None,
    };
    for (index, original) in task.originals.iter().enumerate() {
        if task.cancellation_requested.load(Ordering::SeqCst) {
            result.cancelled = true;
            break;
        }
        progress(TrackConversionProgress {
            completed_tracks: index,
            total_tracks: total,
        });
        let track_id = TrackId::new(task.first_track_id + result.tracks.len() as i64)
            .ok_or(ApplicationRuntimeError::LibraryStoreFailed)?;
        match convert_track(&task, index, original, track_id) {
            Ok(Converted::Durable(track)) => result.tracks.push(track),
            Ok(Converted::NotYetDurable(track)) => {
                // Committed, but the next publish would replace the journal
                // entry that still covers this one: stop here.
                result.tracks.push(track);
                result.failure = Some(crate::runtime_error_text(
                    &ApplicationRuntimeError::LibraryStoreFailed,
                ));
                break;
            }
            Err(ConversionStop::Cancelled) => {
                result.cancelled = true;
                break;
            }
            Err(ConversionStop::Failed(message)) => {
                result.failure = Some(message);
                break;
            }
        }
    }
    Ok(result)
}

enum Converted {
    Durable(Track),
    /// Committed and visible, but its journal entry stays until the next
    /// recovery has made the row durable.
    NotYetDurable(Track),
}

enum ConversionStop {
    Cancelled,
    Failed(String),
}

impl ConversionStop {
    fn from_error(error: &ApplicationRuntimeError) -> Self {
        Self::Failed(crate::runtime_error_text(error))
    }
}

fn convert_track(
    task: &TrackConversionTask,
    index: usize,
    original: &Track,
    track_id: TrackId,
) -> Result<Converted, ConversionStop> {
    let root = &task.library_path;
    let source = original.location.absolute_path(root);
    let staging = staging_path(root, task.profile, index);
    let destination = destination(task, original, &staging)
        .map_err(|error| ConversionStop::from_error(&error))?;

    let cancellation = task.cancellation_requested.clone();
    if let Err(error) = task.encoder.encode_file(
        &source,
        task.profile,
        &staging,
        &mut |_: EncodeProgress| {},
        &|| cancellation.load(Ordering::SeqCst),
    ) {
        let _ = remove_file_and_sync_parent(&staging);
        return Err(match error {
            EncodeError::Cancelled => ConversionStop::Cancelled,
            other => ConversionStop::Failed(other.to_string()),
        });
    }

    let Some(track) = tagged_track(task, original, track_id, destination, &source, &staging) else {
        let _ = remove_file_and_sync_parent(&staging);
        return Err(ConversionStop::from_error(
            &ApplicationRuntimeError::TrackConversionFailed,
        ));
    };
    publish_and_commit(task, &staging, &track, original.id)
}

/// The staged file takes the library's tags, rating, and the original's
/// artwork; the new track, at `destination`, is the original with the
/// staged file's own facts: its audio properties, size, and artwork.
fn tagged_track(
    task: &TrackConversionTask,
    original: &Track,
    track_id: TrackId,
    destination: TrackRelativePath,
    source: &Path,
    staging: &Path,
) -> Option<Track> {
    let service = task.metadata_service.as_ref();
    let staged = service.read_persisted_tags(staging).ok()?;
    let artwork = service.read_artwork(source).ok()?;
    crate::staged_tags::mirror_onto_staged_file(
        service,
        staging,
        &staged.metadata,
        &original.metadata,
        original.rating,
        &artwork,
    )
    .ok()?;
    let file_size_bytes = fs::metadata(staging).ok()?.len();

    let mut track = original.clone();
    track.id = track_id;
    track.location = TrackLocation::available(destination);
    track
        .metadata
        .replace_audio_properties(staged.metadata.audio_properties());
    track.file_size_bytes = Some(file_size_bytes);
    track.has_embedded_artwork = Some(artwork.is_some());
    track.file_modified_at = None;
    Some(track)
}

/// Publish the staged file with the no-overwrite move, then commit the
/// track's row — with the playlist places and synced lyrics it takes over —
/// and flush it, the transition recorded in the crash-recovery journal. A
/// failure before the commit rolls back through the same recovery a crash
/// would take.
fn publish_and_commit(
    task: &TrackConversionTask,
    staging: &Path,
    track: &Track,
    original: TrackId,
) -> Result<Converted, ConversionStop> {
    let failed = |error| ConversionStop::from_error(&error);
    let root = &task.library_path;
    let store = task.library_store.as_ref();
    let destination = track.location.absolute_path(root);
    let Ok(file) = open_regular_file(staging) else {
        let _ = remove_file_and_sync_parent(staging);
        return Err(failed(ApplicationRuntimeError::TrackConversionFailed));
    };
    if journal::write_pending(root, &destination, staging, file.identity()).is_err() {
        let _ = remove_regular_file_matching_capability(staging, &file);
        return Err(failed(ApplicationRuntimeError::TrackConversionFailed));
    }

    let error =
        if move_file_without_copy_or_overwrite_matching_capability(staging, &destination, &file)
            .is_err()
        {
            ApplicationRuntimeError::TrackConversionFailed
        } else if store.save_converted_track(track.clone(), original).is_err() {
            ApplicationRuntimeError::LibraryStoreFailed
        } else if store.flush_durable().is_err() {
            return Ok(Converted::NotYetDurable(track.clone()));
        } else {
            // A failure to clear the journal is self-healing: recovery will
            // see the row and keep the file.
            let _ = journal::clear_pending(root);
            return Ok(Converted::Durable(track.clone()));
        };
    let _ = journal::recover(root, store);
    Err(failed(error))
}

/// Where the new file goes: beside the original in a library of files
/// referenced in place, where the library files them in a managed one —
/// the first such path no track holds and no file occupies.
fn destination(
    task: &TrackConversionTask,
    original: &Track,
    staging: &Path,
) -> ApplicationRuntimeResult<TrackRelativePath> {
    let candidates: Box<dyn Iterator<Item = Option<TrackRelativePath>>> = match task.management_mode
    {
        LibraryManagementMode::ReferenceFilesInPlace => {
            Box::new(beside(original, task.profile.file_extension()))
        }
        LibraryManagementMode::CopyAddedFilesIntoLibrary => Box::new(
            ManagedTrackPathPlanner::default()
                .candidates(ManagedTrackPathInput {
                    metadata: &original.metadata,
                    source_path: staging,
                })
                .map_err(|_| ApplicationRuntimeError::TrackConversionFailed)?
                .map(|candidate| candidate.ok().map(|plan| plan.relative_path)),
        ),
    };
    for candidate in candidates {
        let candidate = candidate.ok_or(ApplicationRuntimeError::TrackConversionFailed)?;
        let holder = task
            .library_store
            .track_id_at(&candidate)
            .map_err(|_| ApplicationRuntimeError::LibraryStoreFailed)?;
        if holder.is_none() && !candidate.resolve(&task.library_path).exists() {
            return Ok(candidate);
        }
    }
    Err(ApplicationRuntimeError::TrackConversionFailed)
}

/// `Song.wav` → `Song.flac`, then `Song 2.flac`, `Song 3.flac`, … in the
/// original's folder.
fn beside(original: &Track, extension: &str) -> impl Iterator<Item = Option<TrackRelativePath>> {
    let path = original.location.path();
    let parent = path.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .map(ToOwned::to_owned);
    let extension = extension.to_owned();
    std::iter::once(String::new())
        .chain((2..10_000).map(|n| format!(" {n}")))
        .map(move |suffix| {
            let stem = stem.as_deref()?;
            TrackRelativePath::new(parent.join(format!("{stem}{suffix}.{extension}")))
        })
}

fn staging_path(library_path: &Path, profile: EncodingProfile, index: usize) -> PathBuf {
    library_path.join(format!(
        "{SUSTAIN_WORKSPACE_NAME_PREFIX}convert-{}-{index}.{}",
        std::process::id(),
        profile.file_extension()
    ))
}

#[cfg(test)]
mod tests;
