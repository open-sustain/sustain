// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{FileLauncher, gdk, gio, glib};
use sustain_app_runtime::{
    ApplicationCommand, NotificationCategory, NotificationSeverity, PlaybackCommand, TrackId,
    TrackMetadata,
};
use sustain_i18n::{gettext, tr_format};

use super::{
    ArtworkChangedHolder, PlaybackChangedCallback, SharedRuntime, ShowAlbumHolder,
    artwork_loader::ArtworkLoader,
    command_controller::SharedCommandController,
    track_context::{TrackActionCallback, TrackActionInvocation, TrackActionVisibility},
    track_info::{open_multi_track_info_dialog, open_track_info_dialog},
};

pub(crate) fn copy_files_callback(
    runtime: &SharedRuntime,
    window: &gtk::Window,
) -> TrackActionCallback {
    let runtime = runtime.clone();
    let window = window.clone();
    Rc::new(move |invocation: TrackActionInvocation| {
        let track_ids = invocation.selected_track_ids;
        let paths = absolute_paths_for_tracks(&runtime, &track_ids);
        if paths.is_empty() {
            return;
        }
        copy_paths_to_clipboard(&runtime, &window, &paths);
    })
}

pub(crate) struct GetInfoCallbackContext<'a> {
    pub(crate) parent_window: &'a gtk::Window,
    pub(crate) runtime: &'a SharedRuntime,
    pub(crate) command_controller: &'a SharedCommandController,
    pub(crate) artwork_changed_holder: &'a ArtworkChangedHolder,
    pub(crate) playback_changed: PlaybackChangedCallback,
    pub(crate) artwork_loader: &'a ArtworkLoader,
}

pub(crate) fn get_info_callback(context: GetInfoCallbackContext<'_>) -> TrackActionCallback {
    let parent_window = context.parent_window.clone();
    let runtime = context.runtime.clone();
    let command_controller = context.command_controller.clone();
    let artwork_changed_holder = context.artwork_changed_holder.clone();
    let playback_changed = context.playback_changed.clone();
    let artwork_loader = context.artwork_loader.clone();
    Rc::new(move |invocation: TrackActionInvocation| {
        let track_ids = invocation.selected_track_ids;
        if track_ids.len() > 1 {
            open_multi_track_info_dialog(
                &parent_window,
                &command_controller,
                &artwork_changed_holder,
                playback_changed.clone(),
                &artwork_loader,
                track_ids,
            );
            return;
        }
        let Some(&track_id) = track_ids.first() else {
            return;
        };
        let Some(start_index) = invocation
            .displayed_track_ids
            .iter()
            .position(|candidate| *candidate == track_id)
        else {
            return;
        };
        open_track_info_dialog(
            &parent_window,
            &runtime,
            &command_controller,
            &artwork_changed_holder,
            playback_changed.clone(),
            &artwork_loader,
            invocation.displayed_track_ids,
            start_index,
        );
    })
}

pub(crate) fn play_next_callback(
    command_controller: &SharedCommandController,
) -> TrackActionCallback {
    let command_controller = command_controller.clone();
    Rc::new(move |invocation: TrackActionInvocation| {
        let track_ids = invocation.selected_track_ids;
        if track_ids.is_empty() {
            return;
        }
        let _result = command_controller.dispatch(ApplicationCommand::Playback(
            PlaybackCommand::EnqueueNext(track_ids),
        ));
    })
}

pub(crate) fn add_to_queue_callback(
    command_controller: &SharedCommandController,
) -> TrackActionCallback {
    let command_controller = command_controller.clone();
    Rc::new(move |invocation: TrackActionInvocation| {
        let track_ids = invocation.selected_track_ids;
        if track_ids.is_empty() {
            return;
        }
        let _result = command_controller.dispatch(ApplicationCommand::Playback(
            PlaybackCommand::EnqueueLast(track_ids),
        ));
    })
}

pub(crate) fn playback_has_current_track_visibility(
    runtime: &SharedRuntime,
) -> TrackActionVisibility {
    let runtime = runtime.clone();
    Rc::new(move |_track_ids: &[TrackId]| {
        runtime.borrow().playback_queue_current_track_id().is_some()
    })
}

pub(crate) fn show_album_callback(holder: &ShowAlbumHolder) -> TrackActionCallback {
    let holder = holder.clone();
    Rc::new(move |invocation: TrackActionInvocation| {
        let track_ids = invocation.selected_track_ids;
        let Some(&track_id) = track_ids.first() else {
            return;
        };
        let action = holder.borrow().clone();
        if let Some(action) = action {
            action(track_id);
        }
    })
}

pub(crate) fn track_has_album_visibility(runtime: &SharedRuntime) -> TrackActionVisibility {
    let runtime = runtime.clone();
    Rc::new(move |track_ids: &[TrackId]| {
        let Some(&track_id) = track_ids.first() else {
            return false;
        };
        let runtime_borrow = runtime.borrow();
        runtime_borrow
            .library_track(track_id)
            .and_then(|track| track.metadata.album.as_deref())
            .map(|album| !album.trim().is_empty())
            .unwrap_or(false)
    })
}

pub(crate) fn show_in_folder_callback(
    runtime: &SharedRuntime,
    window: &gtk::Window,
) -> TrackActionCallback {
    let runtime = runtime.clone();
    let window = window.clone();
    Rc::new(move |invocation: TrackActionInvocation| {
        let track_ids = invocation.selected_track_ids;
        let Some(path) = absolute_paths_for_tracks(&runtime, &track_ids)
            .into_iter()
            .next()
        else {
            return;
        };
        show_path_in_folder(&runtime, &window, &path);
    })
}

/// Open a Discogs search for the selected track's release, to find its
/// artwork, label or year (#321).
pub(crate) fn look_up_on_discogs_callback(
    runtime: &SharedRuntime,
    window: &gtk::Window,
) -> TrackActionCallback {
    let runtime = runtime.clone();
    let window = window.clone();
    Rc::new(move |invocation: TrackActionInvocation| {
        let Some(url) = invocation.selected_track_ids.first().and_then(|track_id| {
            runtime
                .borrow()
                .library_track(*track_id)
                .map(|track| discogs_search_url(&track.metadata))
        }) else {
            return;
        };
        let runtime = runtime.clone();
        gtk::UriLauncher::new(&url).launch(
            Some(&window),
            None::<&gio::Cancellable>,
            move |result| {
                if let Err(error) = result
                    && !error.matches(gtk::DialogError::Dismissed)
                {
                    report_action_failure(
                        &runtime,
                        tr_format!(gettext("Could not open Discogs: {error}."), error = error),
                    );
                }
            },
        );
    })
}

/// Discogs search URL for a track's artist and album, or its title when
/// it has no album. Label, year and artwork belong to the release, so the
/// album is the better query whenever there is one.
fn discogs_search_url(metadata: &TrackMetadata) -> String {
    fn present(field: &Option<String>) -> Option<&str> {
        field
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
    let release_or_song = present(&metadata.album).or_else(|| present(&metadata.title));
    let query = [present(&metadata.artist), release_or_song]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    format!(
        "https://www.discogs.com/search?q={}&type=all",
        glib::uri_escape_string(query.as_str(), None::<&str>, false)
    )
}

fn absolute_paths_for_tracks(runtime: &SharedRuntime, track_ids: &[TrackId]) -> Vec<PathBuf> {
    let runtime_borrow = runtime.borrow();
    track_ids
        .iter()
        .filter_map(|track_id| {
            runtime_borrow
                .library_track(*track_id)
                .and_then(|track| runtime_borrow.absolute_track_path(track))
        })
        .collect()
}

/// Tell the user a track action did not happen.
fn report_action_failure(runtime: &SharedRuntime, body: String) {
    runtime.borrow_mut().push_ephemeral_notification(
        NotificationCategory::Command,
        NotificationSeverity::Warning,
        body,
    );
}

fn copy_paths_to_clipboard(runtime: &SharedRuntime, window: &gtk::Window, paths: &[PathBuf]) {
    let files: Vec<gio::File> = paths.iter().map(gio::File::for_path).collect();
    let file_list = gdk::FileList::from_array(&files);
    let provider = gdk::ContentProvider::for_value(&file_list.to_value());
    if let Err(error) = window.clipboard().set_content(Some(&provider)) {
        report_action_failure(
            runtime,
            tr_format!(gettext("Could not copy the files: {error}."), error = error),
        );
    }
}

/// Show `path`'s folder in the desktop's file manager, the file selected
/// where the file manager can.
pub(crate) fn show_path_in_folder(runtime: &SharedRuntime, window: &gtk::Window, path: &Path) {
    // `FileLauncher` asks the OpenURI portal for the directory when the
    // portal is there, and `org.freedesktop.FileManager1.ShowItems`
    // otherwise (GTK 4.18, `gtkfilelauncher.c`), which is what a direct
    // D-Bus call would have to do again. Neither path falls back to
    // opening the parent directory: a desktop without a file manager
    // answering either one is reported as a failure.
    let file = gio::File::for_path(path);
    let launcher = FileLauncher::new(Some(&file));
    let runtime = runtime.clone();
    launcher.open_containing_folder(Some(window), None::<&gio::Cancellable>, move |result| {
        // Dismissing a chooser the desktop put up is the user's answer,
        // not a failure.
        if let Err(error) = result
            && !error.matches(gtk::DialogError::Dismissed)
        {
            report_action_failure(
                &runtime,
                tr_format!(
                    gettext("Could not show the file's folder: {error}."),
                    error = error
                ),
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use sustain_app_runtime::TrackMetadata;

    use super::discogs_search_url;

    fn metadata(artist: Option<&str>, album: Option<&str>, title: Option<&str>) -> TrackMetadata {
        TrackMetadata {
            artist: artist.map(str::to_owned),
            album: album.map(str::to_owned),
            title: title.map(str::to_owned),
            ..TrackMetadata::default()
        }
    }

    #[test]
    fn discogs_search_queries_the_artist_and_album() {
        assert_eq!(
            discogs_search_url(&metadata(
                Some("Daft Punk"),
                Some("Discovery"),
                Some("Aerodynamic")
            )),
            "https://www.discogs.com/search?q=Daft%20Punk%20Discovery&type=all"
        );
    }

    #[test]
    fn discogs_search_falls_back_to_the_title_without_an_album() {
        assert_eq!(
            discogs_search_url(&metadata(Some("Moby"), Some("  "), Some("Porcelain & Co"))),
            "https://www.discogs.com/search?q=Moby%20Porcelain%20%26%20Co&type=all"
        );
    }
}
