// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use gtk::prelude::*;
use gtk::{FileDialog, FileFilter, gio};
use sustain_app_runtime::{
    ApplicationCommand, ApplicationRuntimeError, PlaybackCommand, PlaybackQueueRequest, TrackId,
};
use sustain_i18n::{gettext, ngettext, plural_count, tr_format};

use crate::{
    PlaybackChangedCallback,
    artwork_loader::{ArtworkLoader, ArtworkSource},
    command_controller::SharedCommandController,
};

pub(crate) type LocateMissingTrackCallback = Rc<dyn Fn(TrackId, PlaybackQueueRequest)>;
pub(crate) type MissingTrackRelocationCompletedCallback = Rc<dyn Fn(TrackId, bool)>;
pub(crate) type PendingLocations = Rc<RefCell<HashMap<TrackId, PendingLocation>>>;

/// A missing track the user is locating, from the request to the
/// relocation's completion.
pub(crate) struct PendingLocation {
    /// What playing the track asked for, started once it is located.
    queue: PlaybackQueueRequest,
    /// Where the track was and the file chosen for it, once one is.
    moved: Option<(PathBuf, PathBuf)>,
}

pub(crate) fn play_track_or_offer_locate(
    command_controller: &SharedCommandController,
    track_id: TrackId,
    queue: PlaybackQueueRequest,
    playback_changed: &PlaybackChangedCallback,
    locate_missing_track: &LocateMissingTrackCallback,
) {
    match command_controller.dispatch_unreported(ApplicationCommand::Playback(
        PlaybackCommand::PlayTrack {
            track_id,
            queue: queue.clone(),
        },
    )) {
        Ok(()) => playback_changed(),
        Err(ApplicationRuntimeError::TrackUnavailable)
            if command_controller
                .runtime()
                .borrow()
                .library_track(track_id)
                .is_some_and(|track| track.location.is_missing()) =>
        {
            locate_missing_track(track_id, queue);
        }
        Err(error) => command_controller.report_command_error(&error),
    }
}

pub(crate) fn missing_track_relocation_completed_callback(
    parent: &gtk::Window,
    command_controller: &SharedCommandController,
    pending_locations: &PendingLocations,
    playback_changed: PlaybackChangedCallback,
    artwork_loader: &ArtworkLoader,
) -> MissingTrackRelocationCompletedCallback {
    let parent = parent.clone();
    let command_controller = command_controller.clone();
    let pending_locations = pending_locations.clone();
    let artwork_loader = artwork_loader.clone();
    Rc::new(move |track_id, succeeded| {
        let pending = pending_locations.borrow_mut().remove(&track_id);
        if !succeeded {
            return;
        }
        if let Some(source) =
            ArtworkSource::of_library_track(&command_controller.runtime().borrow(), track_id)
        {
            artwork_loader.invalidate(&source);
        }
        // A track located with the others of its folder has no request
        // pending: the user located one, and it is that one that plays.
        let Some(PendingLocation { queue, moved }) = pending else {
            return;
        };
        if command_controller.dispatch_succeeded(ApplicationCommand::Playback(
            PlaybackCommand::PlayTrack { track_id, queue },
        )) {
            playback_changed();
        }
        if let Some((missing_path, located_path)) = moved {
            offer_to_locate_tracks_moved_with(
                &parent,
                &command_controller,
                &missing_path,
                &located_path,
            );
        }
    })
}

/// A track that was at `missing_path` has just been located at
/// `located_path`. When other missing tracks have their file at the same
/// place under the folder it moved to (#456), say how many and offer to
/// locate them all; each keeps its row, so its rating, its playlists and
/// its listening history.
fn offer_to_locate_tracks_moved_with(
    parent: &gtk::Window,
    command_controller: &SharedCommandController,
    missing_path: &Path,
    located_path: &Path,
) {
    const LOCATE_BUTTON: i32 = 1;
    let relocations = command_controller
        .runtime()
        .borrow()
        .missing_tracks_moved_with(missing_path, located_path);
    if relocations.is_empty() {
        return;
    }
    let count = relocations.len();
    let dialog = gtk::AlertDialog::builder()
        .modal(true)
        .message(tr_format!(
            ngettext(
                "{count} other missing track was found in the same place",
                "{count} other missing tracks were found in the same place",
                plural_count(count),
            ),
            count = count
        ))
        .detail(ngettext(
            "Locate it too?",
            "Locate them too?",
            plural_count(count),
        ))
        .buttons([gettext("Cancel").as_str(), gettext("Locate").as_str()])
        .cancel_button(0)
        .default_button(LOCATE_BUTTON)
        .build();
    let command_controller = command_controller.clone();
    dialog.choose(Some(parent), None::<&gio::Cancellable>, move |response| {
        if matches!(response, Ok(LOCATE_BUTTON)) {
            command_controller
                .dispatch_succeeded(ApplicationCommand::RelocateMissingTracks { relocations });
        }
    });
}

pub(crate) fn locate_missing_track_callback(
    parent: &gtk::Window,
    command_controller: &SharedCommandController,
    pending_locations: &PendingLocations,
    relocation_completed: &MissingTrackRelocationCompletedCallback,
    artwork_loader: &ArtworkLoader,
) -> LocateMissingTrackCallback {
    let parent = parent.clone();
    let command_controller = command_controller.clone();
    let pending_locations = pending_locations.clone();
    let relocation_completed = relocation_completed.clone();
    let artwork_loader = artwork_loader.clone();

    Rc::new(move |track_id, queue| {
        pending_locations
            .borrow_mut()
            .insert(track_id, PendingLocation { queue, moved: None });

        let dialog = FileDialog::builder()
            .title(gettext("Locate Missing Track"))
            .accept_label(gettext("Locate"))
            .modal(true)
            .build();
        install_audio_filters(&dialog);

        let missing_path = {
            let runtime = command_controller.runtime();
            let runtime = runtime.borrow();
            runtime
                .library_track(track_id)
                .and_then(|track| runtime.absolute_track_path(track))
        };
        let initial_parent = missing_path
            .as_deref()
            .and_then(|path| path.parent())
            .filter(|path| path.is_dir());
        if let Some(parent_path) = initial_parent {
            dialog.set_initial_folder(Some(&gio::File::for_path(parent_path)));
        }

        let pending_locations = pending_locations.clone();
        let command_controller = command_controller.clone();
        let relocation_completed = relocation_completed.clone();
        let artwork_loader = artwork_loader.clone();
        dialog.open(Some(&parent), None::<&gio::Cancellable>, move |result| {
            let Some(replacement_path) = result.ok().and_then(|file| file.path()) else {
                pending_locations.borrow_mut().remove(&track_id);
                return;
            };
            if let Some(source) =
                ArtworkSource::of_library_track(&command_controller.runtime().borrow(), track_id)
            {
                artwork_loader.invalidate(&source);
            }
            if let Some(pending) = pending_locations.borrow_mut().get_mut(&track_id) {
                pending.moved =
                    missing_path.map(|missing_path| (missing_path, replacement_path.clone()));
            }
            if !command_controller.dispatch_succeeded(ApplicationCommand::RelocateMissingTrack {
                track_id,
                replacement_path,
            }) {
                pending_locations.borrow_mut().remove(&track_id);
                return;
            }

            // Without the metadata-writer actor (headless/test builds), the
            // command completes synchronously. Desktop builds keep the row
            // missing until the actor reports completion through its event
            // consumer.
            let relocated = command_controller
                .runtime()
                .borrow()
                .library_track(track_id)
                .is_some_and(|track| !track.location.is_missing());
            if relocated {
                relocation_completed(track_id, true);
            }
        });
    })
}

fn install_audio_filters(dialog: &FileDialog) {
    let filter = FileFilter::new();
    filter.set_name(Some(&gettext("Audio Files")));
    // Suffixes match in any letter case, as the importer does.
    for suffix in [
        "mp3", "ogg", "oga", "opus", "flac", "m4a", "m4b", "mp4", "wav", "aif", "aiff", "aifc",
    ] {
        filter.add_suffix(suffix);
    }
    let filters = gio::ListStore::new::<FileFilter>();
    filters.append(&filter);
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&filter));
}
