// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use gtk::prelude::*;
use sustain_app_runtime::{
    FieldChange, MetadataChange, TrackMetadata, default_sort_name, sort_name_override,
    sort_name_reset,
};
use sustain_i18n::gettext;

use crate::metadata_diff::text_diff;

use super::form::{attach_field, text_entry};

/// The five names a track is sorted by in place of the ones it shows
/// (#463). A field holds an override only: empty, the track sorts by the
/// default name, which the field shows in grey.
#[derive(Clone)]
pub(super) struct SortingPage {
    pub(super) widget: gtk::Box,
    title: SortNameField,
    artist: SortNameField,
    album: SortNameField,
    album_artist: SortNameField,
    composer: SortNameField,
}

/// The entry of one sort name, and the Details entry of the name it
/// sorts.
#[derive(Clone)]
struct SortNameField {
    entry: gtk::Entry,
    name: gtk::Entry,
}

impl SortNameField {
    /// The edit typed into the field of a track that held `sort_name`
    /// for `name`. An emptied field takes the sort name back to the
    /// default of the name as it is now typed.
    fn diff(&self, sort_name: Option<&str>, name: Option<&str>) -> FieldChange<String> {
        match text_diff(sort_name_override(sort_name, name), &self.entry.text()) {
            FieldChange::Clear => sort_name_reset(&self.name.text()),
            typed => typed,
        }
    }
}

/// The Details entries holding the names the Sorting tab sorts.
pub(super) struct SortedNameEntries<'a> {
    pub(super) title: &'a gtk::Entry,
    pub(super) artist: &'a gtk::Entry,
    pub(super) album: &'a gtk::Entry,
    pub(super) album_artist: &'a gtk::Entry,
    pub(super) composer: &'a gtk::Entry,
}

impl SortingPage {
    /// `names` are the entries the shown names are edited in: each
    /// default follows its name as it is typed. `sort_names_honored` is
    /// the Library preference without which no sort name is used.
    pub(super) fn new(
        initial: &TrackMetadata,
        names: &SortedNameEntries<'_>,
        sort_names_honored: bool,
    ) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        widget.add_css_class("track-info-sorting");
        widget.set_margin_top(10);

        widget.append(&note(&gettext(
            "Sort this song by these names instead of the ones it shows. \
             An empty field sorts by the name in grey.",
        )));

        let grid = gtk::Grid::new();
        grid.set_row_spacing(6);
        grid.set_column_spacing(10);
        grid.set_hexpand(true);
        let field = |row: i32, label: &str, name: &gtk::Entry| {
            let entry = text_entry(None);
            attach_field(&grid, row, label, &entry);
            follow_default_sort_name(&entry, name);
            SortNameField {
                entry,
                name: name.clone(),
            }
        };
        let title = field(0, &gettext("Title"), names.title);
        let artist = field(1, &gettext("Artist"), names.artist);
        let album = field(2, &gettext("Album"), names.album);
        let album_artist = field(3, &gettext("Album artist"), names.album_artist);
        let composer = field(4, &gettext("Composer"), names.composer);
        widget.append(&grid);

        if !sort_names_honored {
            widget.append(&note(&gettext(
                "These names are not used while \u{201C}Sort using sort-order tags\u{201D} \
                 is off in the Library settings.",
            )));
        }

        let page = Self {
            widget,
            title,
            artist,
            album,
            album_artist,
            composer,
        };
        page.reload(initial);
        page
    }

    pub(super) fn reload(&self, metadata: &TrackMetadata) {
        for (field, sort_name, name) in self.fields(metadata) {
            field
                .entry
                .set_text(sort_name_override(sort_name, name).unwrap_or_default());
        }
    }

    /// Write the edits typed into the tab to `change`.
    pub(super) fn write_diff(&self, initial: &TrackMetadata, change: &mut MetadataChange) {
        let [title, artist, album, album_artist, composer] = self
            .fields(initial)
            .map(|(field, sort_name, name)| field.diff(sort_name, name));
        change.title_sort = title;
        change.artist_sort = artist;
        change.album_sort = album;
        change.album_artist_sort = album_artist;
        change.composer_sort = composer;
    }

    /// Each field with the sort name and the shown name `metadata` holds
    /// for it.
    fn fields<'a>(
        &'a self,
        metadata: &'a TrackMetadata,
    ) -> [(&'a SortNameField, Option<&'a str>, Option<&'a str>); 5] {
        [
            (
                &self.title,
                metadata.title_sort.as_deref(),
                metadata.title.as_deref(),
            ),
            (
                &self.artist,
                metadata.artist_sort.as_deref(),
                metadata.artist.as_deref(),
            ),
            (
                &self.album,
                metadata.album_sort.as_deref(),
                metadata.album.as_deref(),
            ),
            (
                &self.album_artist,
                metadata.album_artist_sort.as_deref(),
                metadata.album_artist.as_deref(),
            ),
            (
                &self.composer,
                metadata.composer_sort.as_deref(),
                metadata.composer.as_deref(),
            ),
        ]
    }
}

/// Show in grey, in the empty `sort_entry`, the name the text of `name`
/// sorts under by default, now and as it is typed.
fn follow_default_sort_name(sort_entry: &gtk::Entry, name: &gtk::Entry) {
    let show_default = |sort_entry: &gtk::Entry, name: &gtk::Entry| {
        sort_entry.set_placeholder_text(Some(&default_sort_name(&name.text())));
    };
    show_default(sort_entry, name);
    // The name entry owns this closure, which holds the sort entry only.
    let sort_entry = sort_entry.clone();
    name.connect_changed(move |name| show_default(&sort_entry, name));
}

fn note(text: &str) -> gtk::Label {
    let note = gtk::Label::new(Some(text));
    note.add_css_class("dim-label");
    note.set_wrap(true);
    note.set_xalign(0.0);
    note
}

#[cfg(test)]
mod tests {
    use gtk::prelude::*;
    use sustain_app_runtime::{FieldChange, MetadataChange, TrackMetadata};

    use super::{SortedNameEntries, SortingPage};
    use crate::test_support::with_gtk;

    /// A Sorting page over `metadata`, with the entry its artist is named
    /// in.
    fn sorting_page(metadata: &TrackMetadata) -> (SortingPage, gtk::Entry) {
        let name = |text: &Option<String>| {
            let entry = gtk::Entry::new();
            entry.set_text(text.as_deref().unwrap_or_default());
            entry
        };
        let artist = name(&metadata.artist);
        let page = SortingPage::new(
            metadata,
            &SortedNameEntries {
                title: &name(&metadata.title),
                artist: &artist,
                album: &name(&metadata.album),
                album_artist: &name(&metadata.album_artist),
                composer: &name(&metadata.composer),
            },
            true,
        );
        (page, artist)
    }

    fn diff(page: &SortingPage, initial: &TrackMetadata) -> MetadataChange {
        let mut change = MetadataChange::default();
        page.write_diff(initial, &mut change);
        change
    }

    /// A field holds an override only. The default sort name, Sustain's
    /// own or the name as shown, is the grey text of an empty field, and
    /// follows the name as it is typed.
    #[test]
    fn a_field_shows_an_override_and_an_empty_one_the_default_in_grey() {
        with_gtk(|| {
            let mut metadata = TrackMetadata {
                title: Some("Yesterday".to_owned()),
                title_sort: Some("Yesterday (Remastered)".to_owned()),
                artist: Some("The Beatles".to_owned()),
                ..TrackMetadata::default()
            };
            metadata.fill_missing_generated_sort_fields();
            let (page, artist_name) = sorting_page(&metadata);

            assert_eq!(page.title.entry.text(), "Yesterday (Remastered)");
            assert_eq!(page.artist.entry.text(), "", "the default is no override");
            assert_eq!(
                page.artist.entry.placeholder_text().as_deref(),
                Some("Beatles (The)")
            );
            assert_eq!(diff(&page, &metadata), MetadataChange::default());

            artist_name.set_text("The Rolling Stones");
            assert_eq!(
                page.artist.entry.placeholder_text().as_deref(),
                Some("Rolling Stones (The)")
            );
        });
    }

    /// Typing a name sets the override, and emptying a field clears it.
    #[test]
    fn typing_sets_an_override_and_emptying_the_field_clears_it() {
        with_gtk(|| {
            let metadata = TrackMetadata {
                title: Some("Yesterday".to_owned()),
                title_sort: Some("Yesterday (Remastered)".to_owned()),
                artist: Some("The Beatles".to_owned()),
                artist_sort: Some("Beatles (The)".to_owned()),
                ..TrackMetadata::default()
            };
            let (page, _artist_name) = sorting_page(&metadata);

            page.title.entry.set_text("");
            page.artist.entry.set_text("Fab Four");

            let change = diff(&page, &metadata);
            assert_eq!(change.title_sort, FieldChange::Clear);
            assert_eq!(change.artist_sort, FieldChange::Set("Fab Four".to_owned()));
            assert_eq!(change.album_sort, FieldChange::Unchanged);
        });
    }

    /// Emptying the field of a name with a leading article takes it back
    /// to Sustain's own sort name, that of the name as it is now typed.
    #[test]
    fn an_emptied_field_goes_back_to_the_default_of_the_name_now_typed() {
        with_gtk(|| {
            let metadata = TrackMetadata {
                artist: Some("The Beatles".to_owned()),
                artist_sort: Some("Fab Four".to_owned()),
                ..TrackMetadata::default()
            };
            let (page, artist_name) = sorting_page(&metadata);

            page.artist.entry.set_text("");
            assert_eq!(
                diff(&page, &metadata).artist_sort,
                FieldChange::Set("Beatles (The)".to_owned())
            );

            artist_name.set_text("The Rolling Stones");
            assert_eq!(
                diff(&page, &metadata).artist_sort,
                FieldChange::Set("Rolling Stones (The)".to_owned())
            );
        });
    }
}
