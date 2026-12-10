// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Small leaf helpers shared across the GTK view models.

use sustain_app_runtime::{Track, TrackMetadata};
use sustain_i18n::{gettext, tr_format};

/// Returns the trimmed text of an optional string field, or `None` when the
/// value is absent or blank once trimmed. Used by the view models to fall back
/// to placeholder text for missing metadata.
pub(crate) fn non_empty_text(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

/// Display title for a track: its tag title, falling back to the file
/// stem when the title tag is blank. Shared by the now-playing tile and
/// the play-queue popover so both render identical titles.
pub(crate) fn display_title(track: &Track) -> String {
    non_empty_text(&track.metadata.title)
        .or_else(|| {
            track
                .location
                .path()
                .file_stem()
                .and_then(|stem| stem.to_str())
                .map(str::trim)
                .filter(|stem| !stem.is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_default()
}

/// Display artist for a track's metadata, falling back to a neutral
/// placeholder when the artist tag is blank. Used where a row always
/// needs a populated second line (the play-queue popover), unlike the
/// now-playing tile which leaves the line empty.
pub(crate) fn display_artist(metadata: &TrackMetadata) -> String {
    non_empty_text(&metadata.artist).unwrap_or_else(|| gettext("Unknown Artist"))
}

/// "24-bit": the sample width of a lossless track, as the Songs table and
/// Song Info show it.
pub(crate) fn bit_depth_text(bits: u8) -> String {
    tr_format!(
        // Translators: the bit depth of an audio file, as in "24-bit".
        gettext("{bits}-bit"),
        bits = bits
    )
}
