// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{cell::Cell, rc::Rc, time::SystemTime};

use gtk::glib;
use gtk::prelude::*;
use sustain_app_runtime::{
    FieldChange, MetadataChange, MusicalKey, PlayStatistics, Rating, TrackMetadata,
};
use sustain_i18n::{gettext, pgettext};

use crate::date_format::format_system_time_short;

use crate::metadata_diff::{
    ParsedChange, bool_diff, bpm_diff, key_diff, number_diff, signed_number_diff, text_diff,
    text_diff_preserve_newlines,
};
use crate::rating_stars::RatingStars;
use crate::status_bar::grouped;

use super::{
    NUMBER_ENTRY_WIDTH_CHARS, PAIR_ENTRY_WIDTH_CHARS,
    date_added::DateAddedField,
    form::{
        attach_field, attach_field_pair, field_label, labelled_by, number_entry, number_of_total,
        text_entry,
    },
    sorting::SortedNameEntries,
};

/// Room for a tempo to two decimals, such as 130.42.
const BPM_ENTRY_WIDTH_CHARS: i32 = 6;
/// Room for the longest key code, such as G#m.
const KEY_ENTRY_WIDTH_CHARS: i32 = 5;

#[derive(Clone)]
pub(super) struct DetailsPage {
    pub(super) widget: gtk::Box,
    title: gtk::Entry,
    artist: gtk::Entry,
    album: gtk::Entry,
    album_artist: gtk::Entry,
    composer: gtk::Entry,
    grouping: gtk::Entry,
    genre: gtk::Entry,
    year: gtk::Entry,
    track_number: gtk::Entry,
    track_total: gtk::Entry,
    disc_number: gtk::Entry,
    disc_total: gtk::Entry,
    compilation: gtk::CheckButton,
    bpm: gtk::Entry,
    key: gtk::Entry,
    date_added: DateAddedField,
    comments: gtk::TextView,
    rating: RatingStars,
    play_count_reset: Rc<Cell<bool>>,
    play_count_label: gtk::Label,
    reset_button: gtk::Button,
    skip_count_label: gtk::Label,
    last_played_label: gtk::Label,
    last_skipped_label: gtk::Label,
    /// Looks online for the tags the form leaves empty (#482).
    pub(super) retrieve_button: gtk::Button,
}

impl DetailsPage {
    pub(super) fn new(
        initial: &TrackMetadata,
        initial_rating: Rating,
        initial_statistics: &PlayStatistics,
        genre_suggestions: Vec<String>,
    ) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 8);
        widget.add_css_class("track-info-details");
        widget.set_margin_top(10);

        let grid = gtk::Grid::new();
        grid.set_row_spacing(6);
        grid.set_column_spacing(10);
        grid.set_hexpand(true);

        let mut row: i32 = 0;
        let title = text_entry(initial.title.as_deref());
        attach_field(&grid, row, &gettext("Title"), &title);
        row += 1;
        let artist = text_entry(initial.artist.as_deref());
        attach_field(&grid, row, &gettext("Artist"), &artist);
        row += 1;
        let album = text_entry(initial.album.as_deref());
        attach_field(&grid, row, &gettext("Album"), &album);
        row += 1;
        let album_artist = text_entry(initial.album_artist.as_deref());
        attach_field(&grid, row, &gettext("Album artist"), &album_artist);
        row += 1;
        let composer = text_entry(initial.composer.as_deref());
        attach_field(&grid, row, &gettext("Composer"), &composer);
        row += 1;
        let grouping = text_entry(initial.grouping.as_deref());
        attach_field(&grid, row, &gettext("Grouping"), &grouping);
        row += 1;
        let genre = text_entry(initial.genre.as_deref());
        // Offer the library's existing genres as autocomplete so the user
        // reuses a spelling instead of splintering one ("Hip-Hop" vs "Hip
        // Hop") across stats and smart playlists (#160).
        crate::suggestion_entry::attach_suggestions(&genre, genre_suggestions);
        // The year closes the genre's row, which the genre fills.
        let year = number_entry(initial.year, NUMBER_ENTRY_WIDTH_CHARS);
        let year_label = field_label(&gettext("Year"));
        labelled_by(year.upcast_ref(), &[&year_label]);
        let genre_and_year = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        genre_and_year.append(&genre);
        genre_and_year.append(&year_label);
        genre_and_year.append(&year);
        let genre_label = attach_field(&grid, row, &gettext("Genre"), &genre_and_year);
        labelled_by(genre.upcast_ref(), &[&genre_label]);
        row += 1;

        let track_number = number_entry(initial.track_number, PAIR_ENTRY_WIDTH_CHARS);
        let track_total = number_entry(initial.track_total, PAIR_ENTRY_WIDTH_CHARS);
        let disc_number = number_entry(initial.disc_number, PAIR_ENTRY_WIDTH_CHARS);
        let disc_total = number_entry(initial.disc_total, PAIR_ENTRY_WIDTH_CHARS);
        let (track, track_of) = number_of_total(&track_number, &track_total);
        let (disc, disc_of) = number_of_total(&disc_number, &disc_total);
        let [track_label, disc_label] = attach_field_pair(
            &grid,
            row,
            (&gettext("Track"), &track),
            (&gettext("Disc"), &disc),
        );
        labelled_by(track_number.upcast_ref(), &[&track_label]);
        labelled_by(track_total.upcast_ref(), &[&track_label, &track_of]);
        labelled_by(disc_number.upcast_ref(), &[&disc_label]);
        labelled_by(disc_total.upcast_ref(), &[&disc_label, &disc_of]);
        row += 1;

        let compilation = gtk::CheckButton::with_label(&gettext(
            "Album is a compilation of songs by various artists",
        ));
        compilation.set_active(initial.compilation.unwrap_or(false));
        grid.attach(&compilation, 1, row, 3, 1);
        row += 1;

        // Three short fields share a row, each behind its own label.
        let bpm = number_entry(initial.bpm, BPM_ENTRY_WIDTH_CHARS);
        let key = text_entry(initial.key.map(MusicalKey::short_code));
        key.set_width_chars(KEY_ENTRY_WIDTH_CHARS);
        key.set_max_width_chars(KEY_ENTRY_WIDTH_CHARS);
        key.set_hexpand(false);
        let key_label = field_label(&pgettext("musical key", "Key"));
        labelled_by(key.upcast_ref(), &[&key_label]);
        // The one rating this dialog edits takes the keyboard.
        let rating = RatingStars::keyboard_operable();
        rating.set_valign(gtk::Align::Center);
        rating.set_rating(initial_rating);
        rating.connect_rating_chosen(RatingStars::set_rating);
        let rating_label = field_label(&gettext("Rating"));
        labelled_by(rating.upcast_ref(), &[&rating_label]);
        let tempo_key_and_rating = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        tempo_key_and_rating.append(&bpm);
        tempo_key_and_rating.append(&key_label);
        tempo_key_and_rating.append(&key);
        tempo_key_and_rating.append(&rating_label);
        tempo_key_and_rating.append(&rating);
        let bpm_label = attach_field(&grid, row, &gettext("BPM"), &tempo_key_and_rating);
        labelled_by(bpm.upcast_ref(), &[&bpm_label]);
        row += 1;

        // The listening history: the two counts, then when each last
        // moved. One Reset clears all four, so it closes the counts' row
        // rather than sit beside one of them. The labels show the values
        // as the dialog opened, or what OK will leave once Reset is
        // pressed.
        let stats_reset = Rc::new(Cell::new(false));

        let stat_label = |text: &str| {
            let label = gtk::Label::new(Some(text));
            label.set_xalign(0.0);
            label
        };
        let play_count_label = stat_label(&grouped(initial_statistics.play_count));
        let skip_count_label = stat_label(&grouped(initial_statistics.skip_count));
        skip_count_label.set_hexpand(true);
        let last_played_label = stat_label(&format_stat_date(initial_statistics.last_played_at));
        let last_skipped_label = stat_label(&format_stat_date(initial_statistics.last_skipped_at));

        let reset_button = gtk::Button::with_label(&gettext("Reset"));
        reset_button.connect_clicked({
            let stats_reset = stats_reset.clone();
            let counts = [play_count_label.clone(), skip_count_label.clone()];
            let dates = [last_played_label.clone(), last_skipped_label.clone()];
            move |button| {
                stats_reset.set(true);
                button.set_sensitive(false);
                for count in &counts {
                    count.set_text(&grouped(0));
                }
                for date in &dates {
                    date.set_text(&format_stat_date(None));
                }
            }
        });
        let skip_count_and_reset = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        skip_count_and_reset.append(&skip_count_label);
        skip_count_and_reset.append(&reset_button);
        let [_, skip_count_title] = attach_field_pair(
            &grid,
            row,
            (&gettext("Play count"), &play_count_label),
            (&gettext("Skip count"), &skip_count_and_reset),
        );
        labelled_by(skip_count_label.upcast_ref(), &[&skip_count_title]);
        row += 1;

        attach_field_pair(
            &grid,
            row,
            (&gettext("Last played"), &last_played_label),
            (&gettext("Last skipped"), &last_skipped_label),
        );
        row += 1;

        let play_count_reset = stats_reset;

        let date_added = DateAddedField::new(initial_statistics.date_added_at);
        attach_field(&grid, row, &gettext("Date added"), &date_added.entry);
        row += 1;

        let comments = gtk::TextView::new();
        comments.set_wrap_mode(gtk::WrapMode::WordChar);
        comments.set_accepts_tab(false);
        comments.set_top_margin(16);
        comments.set_bottom_margin(16);
        comments.set_left_margin(16);
        comments.set_right_margin(16);
        if let Some(text) = initial.comments.as_deref() {
            comments.buffer().set_text(text);
        }
        let comments_scroll = gtk::ScrolledWindow::new();
        comments_scroll.set_min_content_height(70);
        comments_scroll.set_hexpand(true);
        comments_scroll.set_child(Some(&comments));
        let comments_label = gtk::Label::new(Some(&gettext("Comments")));
        comments_label.set_xalign(0.0);
        comments_label.set_valign(gtk::Align::Start);
        comments_label.add_css_class("track-info-field-label");
        grid.attach(&comments_label, 0, row, 1, 1);
        grid.attach(&comments_scroll, 1, row, 3, 1);
        labelled_by(comments.upcast_ref(), &[&comments_label]);

        widget.append(&grid);

        let retrieve_button = gtk::Button::with_label(&gettext("Retrieve Tags"));
        retrieve_button.set_tooltip_text(Some(&gettext(
            "Look online for the tags left empty, and fill them in before anything is saved",
        )));
        retrieve_button.set_halign(gtk::Align::Center);
        retrieve_button.set_margin_top(4);
        widget.append(&retrieve_button);

        Self {
            widget,
            title,
            artist,
            album,
            album_artist,
            composer,
            grouping,
            genre,
            year,
            track_number,
            track_total,
            disc_number,
            disc_total,
            compilation,
            bpm,
            key,
            date_added,
            comments,
            rating,
            play_count_reset,
            play_count_label,
            reset_button,
            skip_count_label,
            last_played_label,
            last_skipped_label,
            retrieve_button,
        }
    }

    pub(super) fn reload(
        &self,
        metadata: &TrackMetadata,
        rating: Rating,
        statistics: &PlayStatistics,
    ) {
        set_text(&self.title, metadata.title.as_deref());
        set_text(&self.artist, metadata.artist.as_deref());
        set_text(&self.album, metadata.album.as_deref());
        set_text(&self.album_artist, metadata.album_artist.as_deref());
        set_text(&self.composer, metadata.composer.as_deref());
        set_text(&self.grouping, metadata.grouping.as_deref());
        set_text(&self.genre, metadata.genre.as_deref());
        set_optional_number(&self.year, metadata.year);
        set_optional_number(&self.track_number, metadata.track_number);
        set_optional_number(&self.track_total, metadata.track_total);
        set_optional_number(&self.disc_number, metadata.disc_number);
        set_optional_number(&self.disc_total, metadata.disc_total);
        self.compilation
            .set_active(metadata.compilation.unwrap_or(false));
        set_optional_number(&self.bpm, metadata.bpm);
        set_text(&self.key, metadata.key.map(MusicalKey::short_code));
        self.comments
            .buffer()
            .set_text(metadata.comments.as_deref().unwrap_or_default());

        self.rating.set_rating(rating);
        self.play_count_reset.set(false);
        self.reset_button.set_sensitive(true);
        self.play_count_label
            .set_text(&grouped(statistics.play_count));
        self.skip_count_label
            .set_text(&grouped(statistics.skip_count));
        self.last_played_label
            .set_text(&format_stat_date(statistics.last_played_at));
        self.last_skipped_label
            .set_text(&format_stat_date(statistics.last_skipped_at));
        self.date_added.reload(statistics.date_added_at);
    }

    /// The date added typed over the one the track has, `None` when it
    /// is left as it is.
    pub(super) fn date_added(&self) -> Result<Option<SystemTime>, InvalidField> {
        self.date_added.typed().map_err(|message| InvalidField {
            entry: self.date_added.entry.clone(),
            message,
        })
    }

    /// The edits typed into the tab, or the first field whose text is not
    /// a value it accepts.
    pub(super) fn metadata_diff(
        &self,
        initial: &TrackMetadata,
    ) -> Result<MetadataChange, InvalidField> {
        let track_number = &self.track_number;
        let track_total = &self.track_total;
        let disc_number = &self.disc_number;
        let disc_total = &self.disc_total;
        Ok(MetadataChange {
            title: text_diff(initial.title.as_deref(), &self.title.text()),
            artist: text_diff(initial.artist.as_deref(), &self.artist.text()),
            album: text_diff(initial.album.as_deref(), &self.album.text()),
            album_artist: text_diff(initial.album_artist.as_deref(), &self.album_artist.text()),
            composer: text_diff(initial.composer.as_deref(), &self.composer.text()),
            grouping: text_diff(initial.grouping.as_deref(), &self.grouping.text()),
            genre: text_diff(initial.genre.as_deref(), &self.genre.text()),
            track_number: read(track_number, |text| {
                number_diff(&gettext("Track number"), initial.track_number, text)
            })?,
            track_total: read(track_total, |text| {
                number_diff(&gettext("Track total"), initial.track_total, text)
            })?,
            disc_number: read(disc_number, |text| {
                number_diff(&gettext("Disc number"), initial.disc_number, text)
            })?,
            disc_total: read(disc_total, |text| {
                number_diff(&gettext("Disc total"), initial.disc_total, text)
            })?,
            year: read(&self.year, |text| {
                signed_number_diff(&gettext("Year"), initial.year, text)
            })?,
            compilation: bool_diff(initial.compilation, self.compilation.is_active()),
            bpm: read(&self.bpm, |text| bpm_diff(initial.bpm, text))?,
            key: read(&self.key, |text| key_diff(initial.key, text))?,
            comments: text_diff_preserve_newlines(
                initial.comments.as_deref(),
                &self.text_view_text(&self.comments),
            ),
            lyrics: FieldChange::Unchanged,
            ..MetadataChange::default()
        })
    }

    /// The track as the form shows it: `initial` with the tab's edits.
    pub(super) fn form_metadata(
        &self,
        initial: &TrackMetadata,
    ) -> Result<TrackMetadata, InvalidField> {
        let mut metadata = initial.clone();
        metadata.apply_change(&self.metadata_diff(initial)?);
        Ok(metadata)
    }

    /// Fill in the fields `found` has a value for, among those the form
    /// leaves empty: a field typed into while the lookup ran keeps what
    /// was typed. Saved on OK, like any edit.
    pub(super) fn fill_empty(&self, found: &MetadataChange) {
        fill_text(&self.title, &found.title);
        fill_text(&self.artist, &found.artist);
        fill_text(&self.album, &found.album);
        fill_text(&self.genre, &found.genre);
        fill_number(&self.year, &found.year);
        fill_number(&self.track_number, &found.track_number);
        fill_number(&self.track_total, &found.track_total);
        fill_number(&self.disc_number, &found.disc_number);
    }

    /// The entries holding the names the Sorting tab sorts.
    pub(super) fn sorted_name_entries(&self) -> SortedNameEntries<'_> {
        SortedNameEntries {
            title: &self.title,
            artist: &self.artist,
            album: &self.album,
            album_artist: &self.album_artist,
            composer: &self.composer,
        }
    }

    pub(super) fn current_rating(&self) -> Rating {
        self.rating.rating()
    }

    pub(super) fn play_count_reset_requested(&self) -> bool {
        self.play_count_reset.get()
    }

    fn text_view_text(&self, view: &gtk::TextView) -> glib::GString {
        let buffer = view.buffer();
        buffer.text(&buffer.start_iter(), &buffer.end_iter(), false)
    }
}

/// A Details field whose text is not a value it accepts: the entry to
/// return the user to, and the message saying what it takes.
pub(super) struct InvalidField {
    pub(super) entry: gtk::Entry,
    pub(super) message: String,
}

fn read<T>(
    entry: &gtk::Entry,
    diff: impl FnOnce(&str) -> ParsedChange<T>,
) -> Result<FieldChange<T>, InvalidField> {
    diff(&entry.text()).map_err(|message| InvalidField {
        entry: entry.clone(),
        message,
    })
}

fn set_text(entry: &gtk::Entry, value: Option<&str>) {
    entry.set_text(value.unwrap_or_default());
}

fn set_optional_number<T: ToString>(entry: &gtk::Entry, value: Option<T>) {
    entry.set_text(&value.map(|value| value.to_string()).unwrap_or_default());
}

fn fill_text(entry: &gtk::Entry, found: &FieldChange<String>) {
    if let FieldChange::Set(value) = found
        && entry.text().trim().is_empty()
    {
        entry.set_text(value);
    }
}

fn fill_number<T: ToString>(entry: &gtk::Entry, found: &FieldChange<T>) {
    if let FieldChange::Set(value) = found
        && entry.text().trim().is_empty()
    {
        entry.set_text(&value.to_string());
    }
}

fn format_stat_date(value: Option<std::time::SystemTime>) -> String {
    value
        .and_then(format_system_time_short)
        .unwrap_or_else(|| gettext("Never"))
}

#[cfg(test)]
mod tests {
    use gtk::prelude::*;
    use sustain_app_runtime::{FieldChange, MetadataChange, PlayStatistics, Rating, TrackMetadata};

    use super::DetailsPage;

    #[test]
    fn the_rating_is_operable_from_the_keyboard() {
        crate::test_support::with_gtk(|| {
            let page = DetailsPage::new(
                &TrackMetadata::default(),
                Rating::new(2).expect("valid rating"),
                &PlayStatistics::default(),
                Vec::new(),
            );

            assert!(page.rating.is_focusable());
            page.rating
                .activate_action("rating.step", Some(&1_i32.to_variant()))
                .expect("the rating takes keyboard steps");
            assert_eq!(page.current_rating(), Rating::new(3).expect("valid rating"));
        });
    }

    #[test]
    fn a_malformed_number_names_its_field_instead_of_vanishing() {
        crate::test_support::with_gtk(|| {
            let initial = TrackMetadata {
                year: Some(2004),
                ..TrackMetadata::default()
            };
            let page = DetailsPage::new(
                &initial,
                Rating::unrated(),
                &PlayStatistics::default(),
                Vec::new(),
            );
            page.title.set_text("Edited");
            page.year.set_text("20O4");

            let invalid = page
                .metadata_diff(&initial)
                .expect_err("a malformed year is refused");
            assert_eq!(invalid.entry, page.year);
            assert_eq!(invalid.message, "Year must be a whole number.");

            page.year.set_text("2005");
            let change = page
                .metadata_diff(&initial)
                .ok()
                .expect("a well-formed year is accepted");
            assert_eq!(change.year, FieldChange::Set(2005));
            assert_eq!(change.title, FieldChange::Set("Edited".to_owned()));
        });
    }

    #[test]
    fn retrieved_tags_fill_only_the_empty_fields() {
        crate::test_support::with_gtk(|| {
            let initial = TrackMetadata {
                title: Some("Kept".to_owned()),
                ..TrackMetadata::default()
            };
            let page = DetailsPage::new(
                &initial,
                Rating::unrated(),
                &PlayStatistics::default(),
                Vec::new(),
            );
            page.artist.set_text("Typed meanwhile");

            page.fill_empty(&MetadataChange {
                title: FieldChange::Set("Found title".to_owned()),
                artist: FieldChange::Set("Found artist".to_owned()),
                genre: FieldChange::Set("House".to_owned()),
                year: FieldChange::Set(1998),
                ..MetadataChange::default()
            });

            assert_eq!(page.title.text(), "Kept");
            assert_eq!(page.artist.text(), "Typed meanwhile");
            assert_eq!(page.genre.text(), "House");
            assert_eq!(page.year.text(), "1998");
            let form = page
                .form_metadata(&initial)
                .ok()
                .expect("the filled form is valid");
            assert_eq!(form.genre.as_deref(), Some("House"));
            assert_eq!(form.year, Some(1998));
        });
    }
}
