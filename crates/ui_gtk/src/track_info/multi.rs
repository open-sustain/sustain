// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::time::SystemTime;

use gtk::prelude::*;
use gtk::{gdk, glib};
use sustain_app_runtime::{
    ApplicationCommand, Bpm, FieldChange, MetadataChange, MusicalKey, Track, TrackId,
    TrackPlaybackOptions, TrackPlaybackOptionsChange, VolumeAdjustment,
};
use sustain_i18n::{gettext, ngettext, pgettext, plural_count, tr_format};

use crate::artwork_loader::ArtworkLoader;
use crate::command_controller::SharedCommandController;
use crate::metadata_diff::{parse_bpm, parse_key, parse_whole_number};

use super::artwork::ArtworkChangePublisher;
use super::date_added::DateAddedField;
use super::multi_artwork::BatchArtwork;
use super::{DIALOG_SIDE_MARGIN, DIALOG_WIDTH, NUMBER_ENTRY_WIDTH_CHARS, PAIR_ENTRY_WIDTH_CHARS};

pub(crate) fn open_multi_track_info_dialog(
    parent: &gtk::Window,
    command_controller: &SharedCommandController,
    artwork_changed_holder: &crate::ArtworkChangedHolder,
    playback_changed: crate::PlaybackChangedCallback,
    artwork_loader: &ArtworkLoader,
    track_ids: Vec<TrackId>,
) {
    if track_ids.len() < 2 {
        return;
    }
    let Some(tracks) = selected_tracks(command_controller, &track_ids) else {
        return;
    };
    if tracks.len() < 2 {
        return;
    }
    let initial_values = BatchInitialValues::from_tracks(&tracks);

    let window = gtk::Window::builder()
        .title(tr_format!(
            ngettext(
                "Song Info - {count} Song",
                "Song Info - {count} Songs",
                plural_count(track_ids.len())
            ),
            count = track_ids.len()
        ))
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .default_width(DIALOG_WIDTH)
        .build();
    window.add_css_class("track-info-window");

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 12);
    outer.set_margin_top(16);
    outer.set_margin_end(DIALOG_SIDE_MARGIN);
    outer.set_margin_bottom(16);
    outer.set_margin_start(DIALOG_SIDE_MARGIN);

    let explanation = gtk::Label::new(Some(&gettext(
        "Only checked fields are applied to the selected tracks. Unchecked fields keep each track's existing value.",
    )));
    explanation.set_wrap(true);
    explanation.set_xalign(0.0);
    explanation.add_css_class("dim-label");
    outer.append(&explanation);

    let artwork = BatchArtwork::new(&window, command_controller, track_ids.len());
    outer.append(&artwork.widget);
    let artwork_publisher =
        ArtworkChangePublisher::new(artwork_changed_holder, playback_changed, artwork_loader);

    let genre_suggestions = command_controller.runtime().borrow().distinct_genres();
    let details = BatchDetailsPage::new(&initial_values, genre_suggestions);
    let playback_options = BatchPlaybackOptions::new(
        &details.widget,
        &selected_playback_options(command_controller, &track_ids),
    );
    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_propagate_natural_height(true);
    scroll.set_max_content_height(640);
    scroll.set_child(Some(&details.widget));
    outer.append(&scroll);

    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    buttons.set_halign(gtk::Align::End);
    let cancel = gtk::Button::with_label(&gettext("Cancel"));
    let ok = gtk::Button::with_label(&gettext("OK"));
    ok.add_css_class("suggested-action");
    buttons.append(&cancel);
    buttons.append(&ok);
    outer.append(&buttons);
    window.set_child(Some(&outer));
    window.set_default_widget(Some(&ok));

    let window_for_cancel = window.downgrade();
    cancel.connect_clicked(move |_| {
        if let Some(window) = window_for_cancel.upgrade() {
            window.close();
        }
    });

    let key_controller = gtk::EventControllerKey::new();
    key_controller.connect_key_pressed(|controller, key, _keycode, _state| {
        if key == gdk::Key::Escape {
            if let Some(window) = controller.widget().and_downcast::<gtk::Window>() {
                window.close();
            }
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    });
    window.add_controller(key_controller);

    let window_for_ok = window.downgrade();
    let command_controller = command_controller.clone();
    ok.connect_clicked(move |_| {
        let close = || {
            if let Some(window) = window_for_ok.upgrade() {
                window.close();
            }
        };
        // Nothing is written while a field holds text it cannot take.
        let changes = details
            .metadata_change()
            .and_then(|change| Ok((change, details.date_added()?, playback_options.change()?)));
        let (change, date_added, options_change) = match changes {
            Ok(changes) => changes,
            Err(message) => {
                command_controller.report_command_warning(message);
                return;
            }
        };
        let metadata_failures = if change == MetadataChange::default() {
            0
        } else {
            dispatch_batch_metadata_change(&command_controller, &track_ids, &change)
        };
        let date_added_set = date_added.is_none_or(|date_added| {
            command_controller.dispatch_succeeded(ApplicationCommand::SetDateAdded {
                track_ids: track_ids.clone(),
                date_added,
            })
        });
        let options_changed = options_change.is_empty()
            || command_controller.dispatch_succeeded(
                ApplicationCommand::ChangeTrackPlaybackOptions {
                    track_ids: track_ids.clone(),
                    change: options_change,
                },
            );
        let artwork_failures = artwork.apply(&command_controller, &artwork_publisher, &track_ids);
        if metadata_failures == 0 && date_added_set && options_changed && artwork_failures == 0 {
            close();
        }
    });

    window.present();
}

fn selected_tracks(
    command_controller: &SharedCommandController,
    track_ids: &[TrackId],
) -> Option<Vec<Track>> {
    let runtime = command_controller.runtime();
    let runtime = runtime.borrow();
    track_ids
        .iter()
        .map(|track_id| runtime.library_track(*track_id).cloned())
        .collect()
}

fn selected_playback_options(
    command_controller: &SharedCommandController,
    track_ids: &[TrackId],
) -> Vec<TrackPlaybackOptions> {
    let runtime = command_controller.runtime();
    let runtime = runtime.borrow();
    track_ids
        .iter()
        .map(|track_id| runtime.track_playback_options(*track_id))
        .collect()
}

/// Dispatch `change` to every track, reporting failures once for the
/// batch. Returns how many tracks could not be updated.
fn dispatch_batch_metadata_change(
    command_controller: &SharedCommandController,
    track_ids: &[TrackId],
    change: &MetadataChange,
) -> usize {
    let mut succeeded = 0usize;
    let mut failed = 0usize;
    let mut first_error = None;

    for track_id in track_ids {
        match command_controller.dispatch_unreported(ApplicationCommand::UpdateMetadata {
            track_id: *track_id,
            change: Box::new(change.clone()),
        }) {
            Ok(()) => succeeded += 1,
            Err(error) => {
                failed += 1;
                if first_error.is_none() {
                    first_error = Some(error);
                }
            }
        }
    }

    match (succeeded, first_error.as_ref()) {
        (0, Some(error)) => command_controller.report_command_error(error),
        (_, Some(_error)) => {
            command_controller
                .report_command_warning(gettext("Some selected tracks could not be updated."));
        }
        (_, None) => {}
    }

    failed
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum CommonValue<T> {
    Mixed,
    Shared(Option<T>),
}

impl<T: Clone + Eq> CommonValue<T> {
    fn from_values<'a>(mut values: impl Iterator<Item = &'a Option<T>>) -> Self
    where
        T: 'a,
    {
        let Some(first) = values.next() else {
            return Self::Mixed;
        };
        if values.all(|value| value == first) {
            Self::Shared(first.clone())
        } else {
            Self::Mixed
        }
    }

    fn shared_value(&self) -> Option<&T> {
        match self {
            Self::Shared(Some(value)) => Some(value),
            Self::Shared(None) | Self::Mixed => None,
        }
    }

    fn matches(&self, value: &Option<T>) -> bool {
        matches!(self, Self::Shared(initial) if initial == value)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct BatchInitialValues {
    title: CommonValue<String>,
    artist: CommonValue<String>,
    album: CommonValue<String>,
    album_artist: CommonValue<String>,
    composer: CommonValue<String>,
    grouping: CommonValue<String>,
    genre: CommonValue<String>,
    year: CommonValue<i32>,
    track_number: CommonValue<u32>,
    track_total: CommonValue<u32>,
    disc_number: CommonValue<u32>,
    disc_total: CommonValue<u32>,
    compilation: CommonValue<bool>,
    bpm: CommonValue<Bpm>,
    key: CommonValue<MusicalKey>,
    date_added: CommonValue<SystemTime>,
    comments: CommonValue<String>,
}

impl BatchInitialValues {
    fn from_tracks(tracks: &[Track]) -> Self {
        Self {
            title: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.title)),
            artist: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.artist)),
            album: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.album)),
            album_artist: CommonValue::from_values(
                tracks.iter().map(|track| &track.metadata.album_artist),
            ),
            composer: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.composer)),
            grouping: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.grouping)),
            genre: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.genre)),
            year: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.year)),
            track_number: CommonValue::from_values(
                tracks.iter().map(|track| &track.metadata.track_number),
            ),
            track_total: CommonValue::from_values(
                tracks.iter().map(|track| &track.metadata.track_total),
            ),
            disc_number: CommonValue::from_values(
                tracks.iter().map(|track| &track.metadata.disc_number),
            ),
            disc_total: CommonValue::from_values(
                tracks.iter().map(|track| &track.metadata.disc_total),
            ),
            compilation: CommonValue::from_values(
                tracks.iter().map(|track| &track.metadata.compilation),
            ),
            bpm: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.bpm)),
            key: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.key)),
            date_added: CommonValue::from_values(
                tracks.iter().map(|track| &track.statistics.date_added_at),
            ),
            comments: CommonValue::from_values(tracks.iter().map(|track| &track.metadata.comments)),
        }
    }
}

struct BatchDetailsPage {
    widget: gtk::Grid,
    title: OptionalEntry<String>,
    artist: OptionalEntry<String>,
    album: OptionalEntry<String>,
    album_artist: OptionalEntry<String>,
    composer: OptionalEntry<String>,
    grouping: OptionalEntry<String>,
    genre: OptionalEntry<String>,
    year: OptionalEntry<i32>,
    track_number: OptionalEntry<u32>,
    track_total: OptionalEntry<u32>,
    disc_number: OptionalEntry<u32>,
    disc_total: OptionalEntry<u32>,
    compilation: OptionalBool,
    bpm: OptionalEntry<Bpm>,
    key: OptionalEntry<MusicalKey>,
    date_added: OptionalDateAdded,
    comments: OptionalTextView,
}

impl BatchDetailsPage {
    fn new(initial: &BatchInitialValues, genre_suggestions: Vec<String>) -> Self {
        let widget = gtk::Grid::new();
        widget.set_row_spacing(6);
        widget.set_column_spacing(10);
        widget.set_hexpand(true);

        let mut row = 0;
        let title = OptionalEntry::text(&widget, row, &gettext("Title"), initial.title.clone());
        row += 1;
        let artist = OptionalEntry::text(&widget, row, &gettext("Artist"), initial.artist.clone());
        row += 1;
        let album = OptionalEntry::text(&widget, row, &gettext("Album"), initial.album.clone());
        row += 1;
        let album_artist = OptionalEntry::text(
            &widget,
            row,
            &gettext("Album artist"),
            initial.album_artist.clone(),
        );
        row += 1;
        let composer =
            OptionalEntry::text(&widget, row, &gettext("Composer"), initial.composer.clone());
        row += 1;
        let grouping =
            OptionalEntry::text(&widget, row, &gettext("Grouping"), initial.grouping.clone());
        row += 1;
        let genre = OptionalEntry::text(&widget, row, &gettext("Genre"), initial.genre.clone());
        // The library's genres, as on the single-track page (#301).
        crate::suggestion_entry::attach_suggestions(&genre.entry, genre_suggestions);
        row += 1;
        let year = OptionalEntry::number(
            &widget,
            row,
            &gettext("Year"),
            NUMBER_ENTRY_WIDTH_CHARS,
            initial.year.clone(),
        );
        row += 1;
        let track_number = OptionalEntry::number(
            &widget,
            row,
            &gettext("Track number"),
            PAIR_ENTRY_WIDTH_CHARS,
            initial.track_number.clone(),
        );
        row += 1;
        let track_total = OptionalEntry::number(
            &widget,
            row,
            &gettext("Track total"),
            PAIR_ENTRY_WIDTH_CHARS,
            initial.track_total.clone(),
        );
        row += 1;
        let disc_number = OptionalEntry::number(
            &widget,
            row,
            &gettext("Disc number"),
            PAIR_ENTRY_WIDTH_CHARS,
            initial.disc_number.clone(),
        );
        row += 1;
        let disc_total = OptionalEntry::number(
            &widget,
            row,
            &gettext("Disc total"),
            PAIR_ENTRY_WIDTH_CHARS,
            initial.disc_total.clone(),
        );
        row += 1;
        let compilation = OptionalBool::new(
            &widget,
            row,
            &gettext("Compilation"),
            &gettext("Album is a compilation of songs by various artists"),
            initial.compilation.clone(),
        );
        row += 1;
        let bpm = OptionalEntry::number(
            &widget,
            row,
            &gettext("BPM"),
            NUMBER_ENTRY_WIDTH_CHARS,
            initial.bpm.clone(),
        );
        row += 1;
        let key = OptionalEntry::new(
            &widget,
            row,
            &pgettext("musical key", "Key"),
            gtk::Entry::new(),
            initial.key.clone(),
        );
        row += 1;
        key.entry.set_width_chars(8);
        key.entry.set_hexpand(false);
        let date_added = OptionalDateAdded::new(
            &widget,
            row,
            &gettext("Date added"),
            initial.date_added.shared_value().copied(),
        );
        row += 1;
        let comments =
            OptionalTextView::new(&widget, row, &gettext("Comments"), initial.comments.clone());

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
        }
    }

    /// The date added to give every selected track, `None` to leave
    /// each its own.
    fn date_added(&self) -> Result<Option<SystemTime>, String> {
        self.date_added.selected_value()
    }

    fn metadata_change(&self) -> Result<MetadataChange, String> {
        Ok(MetadataChange {
            title: text_change(&self.title.initial, self.title.selected_text()),
            artist: text_change(&self.artist.initial, self.artist.selected_text()),
            album: text_change(&self.album.initial, self.album.selected_text()),
            album_artist: text_change(
                &self.album_artist.initial,
                self.album_artist.selected_text(),
            ),
            composer: text_change(&self.composer.initial, self.composer.selected_text()),
            grouping: text_change(&self.grouping.initial, self.grouping.selected_text()),
            genre: text_change(&self.genre.initial, self.genre.selected_text()),
            year: number_change(
                &gettext("Year"),
                &self.year.initial,
                self.year.selected_text(),
            )?,
            track_number: number_change(
                &gettext("Track number"),
                &self.track_number.initial,
                self.track_number.selected_text(),
            )?,
            track_total: number_change(
                &gettext("Track total"),
                &self.track_total.initial,
                self.track_total.selected_text(),
            )?,
            disc_number: number_change(
                &gettext("Disc number"),
                &self.disc_number.initial,
                self.disc_number.selected_text(),
            )?,
            disc_total: number_change(
                &gettext("Disc total"),
                &self.disc_total.initial,
                self.disc_total.selected_text(),
            )?,
            compilation: self.compilation.selected_value(),
            bpm: bpm_change(&self.bpm.initial, self.bpm.selected_text())?,
            key: key_change(&self.key.initial, self.key.selected_text())?,
            comments: prose_change(&self.comments.initial, self.comments.selected_text()),
            ..MetadataChange::default()
        })
    }
}

struct OptionalEntry<T> {
    enabled: gtk::CheckButton,
    entry: gtk::Entry,
    initial: CommonValue<T>,
}

impl OptionalEntry<String> {
    fn text(grid: &gtk::Grid, row: i32, label: &str, initial: CommonValue<String>) -> Self {
        Self::new(grid, row, label, gtk::Entry::new(), initial)
    }
}

impl<T> OptionalEntry<T>
where
    T: Clone + Eq + ToString + 'static,
{
    fn number(
        grid: &gtk::Grid,
        row: i32,
        label: &str,
        width_chars: i32,
        initial: CommonValue<T>,
    ) -> Self {
        let entry = gtk::Entry::new();
        entry.set_width_chars(width_chars);
        entry.set_max_width_chars(width_chars);
        entry.set_halign(gtk::Align::Start);
        let field = Self::new(grid, row, label, entry, initial);
        field.entry.set_hexpand(false);
        field
    }

    fn new(
        grid: &gtk::Grid,
        row: i32,
        label: &str,
        entry: gtk::Entry,
        initial: CommonValue<T>,
    ) -> Self {
        let enabled = gtk::CheckButton::with_label(label);
        enabled.set_valign(gtk::Align::Center);
        if let Some(value) = initial.shared_value() {
            entry.set_text(&value.to_string());
        }
        entry.set_hexpand(true);
        entry.set_activates_default(true);
        let enabled_for_change = enabled.clone();
        entry.connect_changed(move |_| enabled_for_change.set_active(true));
        grid.attach(&enabled, 0, row, 1, 1);
        grid.attach(&entry, 1, row, 1, 1);
        Self {
            enabled,
            entry,
            initial,
        }
    }

    fn selected_text(&self) -> Option<String> {
        self.enabled
            .is_active()
            .then(|| self.entry.text().to_string())
    }
}

/// A date added typed for every selected track. Empty, the field shows
/// in grey the date they share, if they share one, and gives none: a
/// track cannot be left without a date added.
struct OptionalDateAdded {
    enabled: gtk::CheckButton,
    field: DateAddedField,
}

impl OptionalDateAdded {
    fn new(grid: &gtk::Grid, row: i32, label: &str, shared: Option<SystemTime>) -> Self {
        let enabled = gtk::CheckButton::with_label(label);
        enabled.set_valign(gtk::Align::Center);
        let field = DateAddedField::new(shared);
        let enabled_for_change = enabled.clone();
        field
            .entry
            .connect_changed(move |_| enabled_for_change.set_active(true));
        grid.attach(&enabled, 0, row, 1, 1);
        grid.attach(&field.entry, 1, row, 1, 1);
        Self { enabled, field }
    }

    fn selected_value(&self) -> Result<Option<SystemTime>, String> {
        if self.enabled.is_active() {
            self.field.typed()
        } else {
            Ok(None)
        }
    }
}

struct OptionalBool {
    enabled: gtk::CheckButton,
    value: gtk::CheckButton,
    initial: CommonValue<bool>,
}

impl OptionalBool {
    fn new(
        grid: &gtk::Grid,
        row: i32,
        label: &str,
        value_label: &str,
        initial: CommonValue<bool>,
    ) -> Self {
        let enabled = gtk::CheckButton::with_label(label);
        let value = gtk::CheckButton::with_label(value_label);
        value.set_active(initial.shared_value().copied().unwrap_or(false));
        let enabled_for_value = enabled.clone();
        value.connect_toggled(move |_| enabled_for_value.set_active(true));
        grid.attach(&enabled, 0, row, 1, 1);
        grid.attach(&value, 1, row, 1, 1);
        Self {
            enabled,
            value,
            initial,
        }
    }

    fn selected_value(&self) -> FieldChange<bool> {
        if !self.enabled.is_active() {
            return FieldChange::Unchanged;
        }
        let current = Some(self.value.is_active());
        if self.initial.matches(&current) {
            FieldChange::Unchanged
        } else {
            FieldChange::Set(self.value.is_active())
        }
    }
}

/// The playback options every selected track can be given at once (#461,
/// #462), at the foot of the fields. Start and stop times belong to one
/// song and are not here.
struct BatchPlaybackOptions {
    volume_adjustment: OptionalVolumeAdjustment,
    skip_when_shuffling: OptionalBool,
}

impl BatchPlaybackOptions {
    /// Adds to `fields` the options of tracks playing with `options`.
    fn new(fields: &gtk::Grid, options: &[TrackPlaybackOptions]) -> Self {
        let volume_adjustments: Vec<_> = options
            .iter()
            .map(|options| Some(options.volume_adjustment))
            .collect();
        let shuffle_skips: Vec<_> = options
            .iter()
            .map(|options| Some(options.skip_when_shuffling))
            .collect();
        let mut row = 0;
        while fields.child_at(0, row).is_some() {
            row += 1;
        }

        let volume_adjustment = OptionalVolumeAdjustment::new(
            fields,
            row,
            &gettext("Volume adjustment"),
            CommonValue::from_values(volume_adjustments.iter()),
        );
        let skip_when_shuffling = OptionalBool::new(
            fields,
            row + 1,
            &pgettext("playback option", "Shuffle"),
            &gettext("Skip when shuffling"),
            CommonValue::from_values(shuffle_skips.iter()),
        );
        Self {
            volume_adjustment,
            skip_when_shuffling,
        }
    }

    /// What the checked fields give every selected track.
    fn change(&self) -> Result<TrackPlaybackOptionsChange, String> {
        Ok(TrackPlaybackOptionsChange {
            volume_adjustment: self.volume_adjustment.selected_value()?,
            range: None,
            skip_when_shuffling: match self.skip_when_shuffling.selected_value() {
                FieldChange::Set(skip) => Some(skip),
                FieldChange::Unchanged | FieldChange::Clear => None,
            },
        })
    }
}

/// A volume adjustment typed as a percentage. Song Info draws a slider
/// for it; among scrolled fields a slider would turn with the wheel that
/// scrolls them.
struct OptionalVolumeAdjustment {
    enabled: gtk::CheckButton,
    entry: gtk::Entry,
    initial: CommonValue<VolumeAdjustment>,
}

impl OptionalVolumeAdjustment {
    fn new(
        grid: &gtk::Grid,
        row: i32,
        label: &str,
        initial: CommonValue<VolumeAdjustment>,
    ) -> Self {
        let enabled = gtk::CheckButton::with_label(label);
        enabled.set_valign(gtk::Align::Center);
        let entry = gtk::Entry::new();
        entry.set_width_chars(NUMBER_ENTRY_WIDTH_CHARS);
        entry.set_max_width_chars(NUMBER_ENTRY_WIDTH_CHARS);
        entry.set_activates_default(true);
        if let Some(adjustment) = initial.shared_value() {
            entry.set_text(&volume_adjustment_text(*adjustment));
        }
        let enabled_for_change = enabled.clone();
        entry.connect_changed(move |_| enabled_for_change.set_active(true));
        let unit = gtk::Label::new(Some("%"));
        unit.add_css_class("dim-label");
        let field = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        field.append(&entry);
        field.append(&unit);
        grid.attach(&enabled, 0, row, 1, 1);
        grid.attach(&field, 1, row, 1, 1);
        Self {
            enabled,
            entry,
            initial,
        }
    }

    /// The adjustment to give every track: `None` while the field is
    /// unchecked, or when every track already plays at it. A checked
    /// blank removes the adjustment.
    fn selected_value(&self) -> Result<Option<VolumeAdjustment>, String> {
        if !self.enabled.is_active() {
            return Ok(None);
        }
        let text = self.entry.text();
        let adjustment = if text.trim().is_empty() {
            VolumeAdjustment::default()
        } else {
            parse_volume_adjustment(&text).ok_or_else(|| {
                gettext("The volume adjustment must be a whole number from -100 to 100.")
            })?
        };
        Ok((!self.initial.matches(&Some(adjustment))).then_some(adjustment))
    }
}

/// `adjustment` as its field shows it: `+25`, `-30`, `0`.
fn volume_adjustment_text(adjustment: VolumeAdjustment) -> String {
    match adjustment.percent() {
        0 => "0".to_owned(),
        percent => format!("{percent:+}"),
    }
}

/// The adjustment `text` writes, signed or not, with or without its `%`.
fn parse_volume_adjustment(text: &str) -> Option<VolumeAdjustment> {
    let text = text.trim();
    let percent = text.strip_suffix('%').unwrap_or(text).trim_end();
    percent.parse().ok().and_then(VolumeAdjustment::new)
}

struct OptionalTextView {
    enabled: gtk::CheckButton,
    view: gtk::TextView,
    initial: CommonValue<String>,
}

impl OptionalTextView {
    fn new(grid: &gtk::Grid, row: i32, label: &str, initial: CommonValue<String>) -> Self {
        let enabled = gtk::CheckButton::with_label(label);
        enabled.set_valign(gtk::Align::Start);
        let view = gtk::TextView::new();
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        view.set_accepts_tab(false);
        if let Some(value) = initial.shared_value() {
            view.buffer().set_text(value);
        }
        let enabled_for_buffer = enabled.clone();
        view.buffer()
            .connect_changed(move |_| enabled_for_buffer.set_active(true));
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_min_content_height(70);
        scroll.set_hexpand(true);
        scroll.set_child(Some(&view));
        grid.attach(&enabled, 0, row, 1, 1);
        grid.attach(&scroll, 1, row, 1, 1);
        Self {
            enabled,
            view,
            initial,
        }
    }

    fn selected_text(&self) -> Option<String> {
        self.enabled.is_active().then(|| {
            let buffer = self.view.buffer();
            buffer
                .text(&buffer.start_iter(), &buffer.end_iter(), true)
                .to_string()
        })
    }
}

fn text_change(initial: &CommonValue<String>, value: Option<String>) -> FieldChange<String> {
    let Some(value) = value else {
        return FieldChange::Unchanged;
    };
    let trimmed = value.trim().to_owned();
    let current = (!trimmed.is_empty()).then_some(trimmed);
    if initial.matches(&current) {
        FieldChange::Unchanged
    } else {
        match current {
            None => FieldChange::Clear,
            Some(value) => FieldChange::Set(value),
        }
    }
}

/// A key in any notation [`MusicalKey::parse`] reads.
fn key_change(
    initial: &CommonValue<MusicalKey>,
    value: Option<String>,
) -> Result<FieldChange<MusicalKey>, String> {
    parsed_change(initial, value, parse_key)
}

/// A whole or decimal tempo, as [`Bpm::parse`] reads it.
fn bpm_change(
    initial: &CommonValue<Bpm>,
    value: Option<String>,
) -> Result<FieldChange<Bpm>, String> {
    parsed_change(initial, value, parse_bpm)
}

fn prose_change(initial: &CommonValue<String>, value: Option<String>) -> FieldChange<String> {
    let Some(value) = value else {
        return FieldChange::Unchanged;
    };
    let current = (!value.trim().is_empty()).then_some(value);
    if initial.matches(&current) {
        FieldChange::Unchanged
    } else {
        match current {
            None => FieldChange::Clear,
            Some(value) => FieldChange::Set(value),
        }
    }
}

fn number_change<T>(
    label: &str,
    initial: &CommonValue<T>,
    value: Option<String>,
) -> Result<FieldChange<T>, String>
where
    T: Clone + Eq + std::str::FromStr,
{
    parsed_change(initial, value, |text| parse_whole_number(label, text))
}

/// The change an enabled batch entry makes: blank text clears the field,
/// text `parse` reads sets it unless every track already holds that
/// value, and text `parse` rejects is an error stating what the field
/// accepts. A disabled entry (`value` is `None`) changes nothing.
fn parsed_change<T: Clone + Eq>(
    initial: &CommonValue<T>,
    value: Option<String>,
    parse: impl FnOnce(&str) -> Result<T, String>,
) -> Result<FieldChange<T>, String> {
    let Some(value) = value else {
        return Ok(FieldChange::Unchanged);
    };
    let value = value.trim();
    let current = if value.is_empty() {
        None
    } else {
        Some(parse(value)?)
    };
    if initial.matches(&current) {
        Ok(FieldChange::Unchanged)
    } else {
        match current {
            None => Ok(FieldChange::Clear),
            Some(value) => Ok(FieldChange::Set(value)),
        }
    }
}

#[cfg(test)]
mod tests {
    use gtk::prelude::*;
    use sustain_app_runtime::FieldChange;

    use sustain_app_runtime::VolumeAdjustment;

    use super::{
        CommonValue, OptionalBool, OptionalDateAdded, OptionalEntry, OptionalTextView,
        OptionalVolumeAdjustment, number_change, prose_change, text_change,
    };

    #[test]
    fn the_closed_dialog_is_released() {
        crate::test_support::with_gtk(|| {
            // A genre gives the Genre field its suggestion list.
            let mut first = crate::test_support::track(1, "One");
            first.metadata.genre = Some("Rock".to_owned());
            let runtime = crate::test_support::runtime_with_tracks(vec![
                first,
                crate::test_support::track(2, "Two"),
            ]);
            let command_controller: crate::command_controller::SharedCommandController =
                std::rc::Rc::new(crate::command_controller::UiCommandController::new(runtime));
            let parent = gtk::Window::new();
            super::open_multi_track_info_dialog(
                &parent,
                &command_controller,
                &crate::ArtworkChangedHolder::default(),
                std::rc::Rc::new(|| {}),
                &crate::test_support::artwork_loader(),
                vec![
                    sustain_app_runtime::TrackId::new(1).expect("track id"),
                    sustain_app_runtime::TrackId::new(2).expect("track id"),
                ],
            );
            crate::test_support::assert_closes_and_disposes("Song Info - 2 Songs");
            parent.destroy();
        });
    }

    #[test]
    fn a_date_added_is_given_only_when_typed_and_checked() {
        crate::test_support::with_gtk(|| {
            let shared = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_579_089_600);
            let field = OptionalDateAdded::new(&gtk::Grid::new(), 0, "Date added", Some(shared));
            assert!(!field.enabled.is_active());
            assert!(field.field.entry.placeholder_text().is_some());
            assert_eq!(field.selected_value(), Ok(None));

            field.field.entry.set_text("12/04/2005");
            assert!(field.enabled.is_active(), "typing checks the field");
            assert!(matches!(field.selected_value(), Ok(Some(_))));

            field.field.entry.set_text("");
            assert_eq!(field.selected_value(), Ok(None));

            field.field.entry.set_text("last spring");
            assert!(field.selected_value().is_err());
            field.enabled.set_active(false);
            assert_eq!(field.selected_value(), Ok(None));
        });
    }

    #[test]
    fn unchecked_batch_fields_are_unchanged() {
        assert_eq!(
            text_change(&CommonValue::Mixed, None),
            FieldChange::Unchanged
        );
        assert_eq!(
            number_change::<u32>("BPM", &CommonValue::Mixed, None),
            Ok(FieldChange::Unchanged)
        );
    }

    #[test]
    fn checked_blank_mixed_batch_fields_are_cleared() {
        assert_eq!(
            text_change(&CommonValue::Mixed, Some(" ".to_owned())),
            FieldChange::Clear
        );
        assert_eq!(
            number_change::<u32>("BPM", &CommonValue::Mixed, Some(String::new())),
            Ok(FieldChange::Clear)
        );
    }

    #[test]
    fn checked_batch_fields_are_set() {
        assert_eq!(
            text_change(&CommonValue::Mixed, Some("  Album  ".to_owned())),
            FieldChange::Set("Album".to_owned())
        );
        assert_eq!(
            number_change::<u32>("BPM", &CommonValue::Mixed, Some("120".to_owned())),
            Ok(FieldChange::Set(120))
        );
        assert_eq!(
            prose_change(&CommonValue::Mixed, Some("line one\nline two".to_owned())),
            FieldChange::Set("line one\nline two".to_owned())
        );
    }

    #[test]
    fn checked_common_values_that_stay_same_are_unchanged() {
        assert_eq!(
            text_change(
                &CommonValue::Shared(Some("Album".to_owned())),
                Some("  Album  ".to_owned())
            ),
            FieldChange::Unchanged
        );
        assert_eq!(
            number_change::<u32>(
                "BPM",
                &CommonValue::Shared(Some(120)),
                Some("120".to_owned())
            ),
            Ok(FieldChange::Unchanged)
        );
        assert_eq!(
            prose_change(
                &CommonValue::Shared(Some("line one\nline two".to_owned())),
                Some("line one\nline two".to_owned())
            ),
            FieldChange::Unchanged
        );
    }

    #[test]
    fn checked_blank_common_empty_values_are_unchanged() {
        assert_eq!(
            text_change(&CommonValue::Shared(None), Some(" ".to_owned())),
            FieldChange::Unchanged
        );
        assert_eq!(
            number_change::<u32>("BPM", &CommonValue::Shared(None), Some(String::new())),
            Ok(FieldChange::Unchanged)
        );
    }

    #[test]
    fn invalid_batch_numbers_are_rejected() {
        assert_eq!(
            number_change::<u32>("BPM", &CommonValue::Mixed, Some("fast".to_owned())),
            Err("BPM must be a whole number.".to_owned())
        );
    }

    #[test]
    fn common_value_detects_identical_optional_values() {
        let first = Some("Album".to_owned());
        let second = Some("Album".to_owned());
        assert_eq!(
            CommonValue::from_values([&first, &second].into_iter()),
            CommonValue::Shared(Some("Album".to_owned()))
        );

        let third = Some("Other".to_owned());
        assert_eq!(
            CommonValue::from_values([&first, &third].into_iter()),
            CommonValue::Mixed
        );
    }

    #[test]
    fn editing_entry_enables_batch_field_without_initial_prefill_doing_so() {
        crate::test_support::with_gtk(|| {
            let grid = gtk::Grid::new();
            let field = OptionalEntry::text(
                &grid,
                0,
                "Title",
                CommonValue::Shared(Some("Original".to_owned())),
            );

            assert_eq!(field.entry.text().as_str(), "Original");
            assert!(!field.enabled.is_active());

            field.entry.set_text("Changed");

            assert!(field.enabled.is_active());
        });
    }

    #[test]
    fn editing_comments_enables_batch_field_without_initial_prefill_doing_so() {
        crate::test_support::with_gtk(|| {
            let grid = gtk::Grid::new();
            let field = OptionalTextView::new(
                &grid,
                0,
                "Comments",
                CommonValue::Shared(Some("Original".to_owned())),
            );

            assert!(!field.enabled.is_active());

            field.view.buffer().set_text("Changed");

            assert!(field.enabled.is_active());
        });
    }

    #[test]
    fn typing_a_volume_adjustment_enables_its_batch_field() {
        crate::test_support::with_gtk(|| {
            let grid = gtk::Grid::new();
            let shared = VolumeAdjustment::new(-30).expect("adjustment");
            let field = OptionalVolumeAdjustment::new(
                &grid,
                0,
                "Volume adjustment",
                CommonValue::Shared(Some(shared)),
            );

            // The adjustment the tracks share is shown without asking
            // for a change.
            assert_eq!(field.entry.text(), "-30");
            assert!(!field.enabled.is_active());
            assert_eq!(field.selected_value(), Ok(None));

            field.entry.set_text("+25 %");

            assert!(field.enabled.is_active());
            assert_eq!(field.selected_value(), Ok(VolumeAdjustment::new(25)));

            // Back on what every track already has, nothing is written.
            field.entry.set_text("-30");
            assert_eq!(field.selected_value(), Ok(None));

            for refused in ["loud", "150", "2.5"] {
                field.entry.set_text(refused);
                assert!(field.selected_value().is_err(), "{refused:?}");
            }
        });
    }

    #[test]
    fn a_checked_blank_volume_adjustment_levels_tracks_that_differ() {
        crate::test_support::with_gtk(|| {
            let grid = gtk::Grid::new();
            let field =
                OptionalVolumeAdjustment::new(&grid, 0, "Volume adjustment", CommonValue::Mixed);

            assert_eq!(field.entry.text(), "");
            field.enabled.set_active(true);

            assert_eq!(
                field.selected_value(),
                Ok(Some(VolumeAdjustment::default()))
            );
        });
    }

    #[test]
    fn toggling_boolean_value_enables_batch_field() {
        crate::test_support::with_gtk(|| {
            let grid = gtk::Grid::new();
            let field = OptionalBool::new(
                &grid,
                0,
                "Compilation",
                "Album is a compilation of songs by various artists",
                CommonValue::Shared(Some(false)),
            );

            assert!(!field.enabled.is_active());

            field.value.set_active(true);

            assert!(field.enabled.is_active());
        });
    }
}
