// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The image file picker shared by every place a picture is chosen: a
//! track's artwork in Song Info, a playlist's picture in its header. And
//! what the user is told when a cover looked for online does not come.

use gtk::{FileDialog, FileFilter, gio};
use sustain_app_runtime::{ArtworkFetchOutcome, NotificationSeverity};
use sustain_i18n::gettext;

/// The image formats artwork is accepted in, as MIME types: the picker's
/// filter and the clipboard formats a paste asks for.
pub(crate) const ARTWORK_MIME_TYPES: [&str; 4] =
    ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// A modal picker titled `title`, offering image files only.
pub(crate) fn artwork_file_dialog(title: &str) -> FileDialog {
    let dialog = FileDialog::builder().title(title).modal(true).build();
    let filter = FileFilter::new();
    filter.set_name(Some(&gettext("Images")));
    for mime_type in ARTWORK_MIME_TYPES {
        filter.add_mime_type(mime_type);
    }
    let filters = gio::ListStore::new::<FileFilter>();
    filters.append(&filter);
    dialog.set_filters(Some(&filters));
    dialog.set_default_filter(Some(&filter));
    dialog
}

/// What to tell the user about an online artwork lookup that brought no
/// cover; `None` for one that did.
pub(crate) fn unsuccessful_artwork_fetch_notice(
    outcome: &ArtworkFetchOutcome,
) -> Option<(NotificationSeverity, String)> {
    match outcome {
        ArtworkFetchOutcome::Fetched(_) => None,
        ArtworkFetchOutcome::NoMatch => Some((
            NotificationSeverity::Info,
            gettext("No cover art found for this track."),
        )),
        ArtworkFetchOutcome::Rejected => Some((
            NotificationSeverity::Warning,
            gettext(
                "The fetched cover art was rejected because it is unsupported, corrupt, or too large.",
            ),
        )),
        ArtworkFetchOutcome::Failed => Some((
            NotificationSeverity::Error,
            gettext("Could not fetch cover art."),
        )),
    }
}
