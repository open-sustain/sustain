// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! How large the song lists and the sidebar draw their rows (#465).
//!
//! The sizes are style: a rule each for a list's text and for the room
//! around it, loaded for the whole display and rewritten when the
//! preference changes. A size up adds more room than it adds text.

use std::cell::RefCell;

use gtk::gdk;
use sustain_app_runtime::ListSize;

/// A hairline under each song row, part of the row's pitch.
const SONG_ROW_SEPARATOR_PX: i32 = 1;

thread_local! {
    static APPLIED: RefCell<Option<AppliedListSizes>> = const { RefCell::new(None) };
}

struct AppliedListSizes {
    provider: gtk::CssProvider,
    song_list: ListSize,
}

/// A song row's text, as a multiple of the interface font, and the
/// height its cells are at least.
struct SongRowSize {
    font_scale: &'static str,
    cell_height_px: i32,
}

impl SongRowSize {
    const fn of(size: ListSize) -> Self {
        match size {
            // The dense table.
            ListSize::Small => Self {
                font_scale: "1",
                cell_height_px: 28,
            },
            ListSize::Medium => Self {
                font_scale: "1.08",
                cell_height_px: 34,
            },
            ListSize::Large => Self {
                font_scale: "1.16",
                cell_height_px: 42,
            },
        }
    }
}

/// A sidebar row's text, as a multiple of the interface font, and the
/// room above and below it.
struct SidebarRowSize {
    font_scale: &'static str,
    vertical_padding_px: i32,
}

impl SidebarRowSize {
    const fn of(size: ListSize) -> Self {
        match size {
            ListSize::Small => Self {
                font_scale: "0.96",
                vertical_padding_px: 3,
            },
            ListSize::Medium => Self {
                font_scale: "1.05",
                vertical_padding_px: 6,
            },
            ListSize::Large => Self {
                font_scale: "1.14",
                vertical_padding_px: 10,
            },
        }
    }
}

/// Draws every song list at `song_list` and the sidebar at `sidebar`,
/// now and until the next call.
pub(crate) fn apply_list_sizes(song_list: ListSize, sidebar: ListSize) {
    let Some(display) = gdk::Display::default() else {
        return;
    };
    APPLIED.with(|applied| {
        let mut applied = applied.borrow_mut();
        let applied = applied.get_or_insert_with(|| {
            let provider = gtk::CssProvider::new();
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
            AppliedListSizes {
                provider,
                song_list,
            }
        });
        applied.song_list = song_list;
        applied
            .provider
            .load_from_string(&list_size_css(song_list, sidebar));
    });
}

/// The distance from one song row to the next, in pixels, at the size
/// the song lists are drawn. The empty rows painted under a short list
/// continue the real ones at this pitch.
pub(crate) fn song_row_pitch() -> i32 {
    let size = APPLIED.with(|applied| {
        applied
            .borrow()
            .as_ref()
            .map_or(ListSize::Small, |applied| applied.song_list)
    });
    SongRowSize::of(size).cell_height_px + SONG_ROW_SEPARATOR_PX
}

fn list_size_css(song_list: ListSize, sidebar: ListSize) -> String {
    let song_row = SongRowSize::of(song_list);
    let sidebar_row = SidebarRowSize::of(sidebar);
    format!(
        r#"
        /* The header takes the rows' text size with them. */
        columnview.track-table,
        .track-table-playlist-position-sample {{
            font-size: {song_font}em;
        }}

        .track-table-cell {{
            min-height: {song_height}px;
            border-bottom-width: {separator}px;
        }}

        /* Section headers and counts are sized against the sidebar's
           text and follow it. */
        .playlist-sidebar {{
            font-size: {sidebar_font}em;
        }}

        .playlist-sidebar-row {{
            padding-top: {sidebar_padding}px;
            padding-bottom: {sidebar_padding}px;
        }}

        /* The Artists list is that view's sidebar and reads at its size. */
        listview.artist-list {{
            font-size: {sidebar_font}em;
        }}
        "#,
        song_font = song_row.font_scale,
        song_height = song_row.cell_height_px,
        separator = SONG_ROW_SEPARATOR_PX,
        sidebar_font = sidebar_row.font_scale,
        sidebar_padding = sidebar_row.vertical_padding_px,
    )
}

#[cfg(test)]
mod tests {
    use gtk::prelude::*;
    use sustain_app_runtime::{ListSize, UiSettings};

    use super::{apply_list_sizes, song_row_pitch};
    use crate::test_support::with_gtk;

    fn song_cell() -> gtk::Box {
        let cell = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        cell.add_css_class("track-table-cell");
        cell.append(&gtk::Label::new(Some("Song")));
        cell
    }

    fn sidebar_row() -> gtk::Box {
        let sidebar = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sidebar.add_css_class("playlist-sidebar");
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        row.add_css_class("playlist-sidebar-row");
        row.append(&gtk::Label::new(Some("Playlist")));
        sidebar.append(&row);
        sidebar
    }

    fn height(widget: &impl IsA<gtk::Widget>) -> i32 {
        widget.measure(gtk::Orientation::Vertical, -1).0
    }

    #[test]
    fn a_song_row_is_as_tall_as_the_pitch_the_empty_rows_are_painted_at() {
        with_gtk(|| {
            let defaults = UiSettings::default();
            let mut pitches = Vec::new();
            for size in [ListSize::Small, ListSize::Medium, ListSize::Large] {
                apply_list_sizes(size, defaults.sidebar_size);
                assert_eq!(height(&song_cell()), song_row_pitch(), "{size:?}");
                pitches.push(song_row_pitch());
            }
            assert!(pitches.is_sorted_by(|smaller, larger| smaller < larger));
            apply_list_sizes(defaults.song_list_size, defaults.sidebar_size);
            assert_eq!(song_row_pitch(), 29, "the dense table is the default");
        });
    }

    #[test]
    fn the_sidebar_grows_with_its_size_and_leaves_the_song_lists_alone() {
        with_gtk(|| {
            let defaults = UiSettings::default();
            let mut heights = Vec::new();
            for size in [ListSize::Small, ListSize::Medium, ListSize::Large] {
                apply_list_sizes(defaults.song_list_size, size);
                heights.push(height(&sidebar_row()));
                assert_eq!(song_row_pitch(), 29);
            }
            assert!(heights.is_sorted_by(|smaller, larger| smaller < larger));
            apply_list_sizes(defaults.song_list_size, defaults.sidebar_size);
        });
    }
}
