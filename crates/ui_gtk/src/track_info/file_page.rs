// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    cell::RefCell,
    fs,
    path::{Path, PathBuf},
    rc::Rc,
};

use gtk::prelude::*;
use sustain_app_runtime::Track;
use sustain_i18n::gettext;

use crate::{SharedRuntime, track_context_ops::show_path_in_folder, util::bit_depth_text};

use super::{
    form::{attach_field_pair, field_label, labelled_by, readonly_value},
    format::{
        format_channels, format_duration_label, format_kind, format_modified, format_optional_unit,
        format_sample_rate, format_size_label,
    },
};

/// The lines a location can take before it is cut short.
const LOCATION_LINES: i32 = 4;

pub(super) struct FilePage {
    pub(super) widget: gtk::Box,
    /// Shows the file in its folder. The dialog shows it in its bottom bar
    /// while the tab is shown; without a file to show, it is dimmed.
    pub(super) show_in_folder: gtk::Button,
    /// The file the button shows, the shown track's.
    shown_path: Rc<RefCell<Option<PathBuf>>>,
}

impl FilePage {
    pub(super) fn new(
        runtime: &SharedRuntime,
        track: &Track,
        absolute_path: Option<&Path>,
    ) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 6);
        widget.add_css_class("track-info-file");
        widget.set_margin_top(10);
        let shown_path: Rc<RefCell<Option<PathBuf>>> = Rc::default();
        let show_in_folder = gtk::Button::with_label(&gettext("Show in Folder"));
        show_in_folder.connect_clicked({
            let runtime = runtime.clone();
            let shown_path = shown_path.clone();
            move |button| {
                let path = shown_path.borrow().clone();
                if let (Some(path), Some(window)) =
                    (path, button.root().and_downcast::<gtk::Window>())
                {
                    show_path_in_folder(&runtime, &window, &path);
                }
            }
        });
        let page = Self {
            widget,
            show_in_folder,
            shown_path,
        };
        page.reload(track, absolute_path);
        page
    }

    pub(super) fn reload(&self, track: &Track, absolute_path: Option<&Path>) {
        while let Some(child) = self.widget.first_child() {
            self.widget.remove(&child);
        }
        self.widget.append(&build_grid(track, absolute_path));
        self.show_in_folder.set_sensitive(absolute_path.is_some());
        self.shown_path
            .replace(absolute_path.map(Path::to_path_buf));
    }
}

fn build_grid(track: &Track, absolute_path: Option<&Path>) -> gtk::Grid {
    let grid = gtk::Grid::new();
    grid.set_row_spacing(6);
    grid.set_column_spacing(10);
    grid.set_hexpand(true);

    let file_metadata = absolute_path.and_then(|path| fs::metadata(path).ok());

    let mut row: i32 = 0;
    attach_field_pair(
        &grid,
        row,
        (
            &gettext("Kind"),
            &readonly_value(&format_kind(absolute_path)),
        ),
        (
            &gettext("Duration"),
            &readonly_value(&format_duration_label(track.metadata.duration)),
        ),
    );
    row += 1;
    attach_field_pair(
        &grid,
        row,
        (
            &gettext("Size"),
            &readonly_value(&format_size_label(
                file_metadata.as_ref().map(|metadata| metadata.len()),
            )),
        ),
        (
            &gettext("Bit rate"),
            &readonly_value(&format_optional_unit(track.metadata.bitrate_kbps, "kbps")),
        ),
    );
    row += 1;
    attach_field_pair(
        &grid,
        row,
        (
            &gettext("Sample rate"),
            &readonly_value(&format_sample_rate(track.metadata.sample_rate_hz)),
        ),
        (
            &gettext("Bit depth"),
            &readonly_value(
                &track
                    .metadata
                    .bit_depth
                    .map_or_else(|| String::from("\u{2014}"), bit_depth_text),
            ),
        ),
    );
    row += 1;
    attach_field_pair(
        &grid,
        row,
        (
            &gettext("Channels"),
            &readonly_value(&format_channels(track.metadata.channels)),
        ),
        (
            &gettext("Date modified"),
            &readonly_value(&format_modified(
                file_metadata
                    .as_ref()
                    .and_then(|metadata| metadata.modified().ok()),
            )),
        ),
    );
    row += 1;

    // A location is far longer than the other values: it takes the lines
    // it needs under them.
    let location = location_value(absolute_path);
    let location_label = field_label(&gettext("Location"));
    location_label.set_valign(gtk::Align::Start);
    grid.attach(&location_label, 0, row, 1, 1);
    grid.attach(&location, 1, row, 3, 1);
    labelled_by(location.upcast_ref(), &[&location_label]);

    grid
}

/// The file's path, wrapped over as many lines as it needs up to
/// [`LOCATION_LINES`].
fn location_value(absolute_path: Option<&Path>) -> gtk::Label {
    let text = absolute_path.map_or_else(
        || String::from("\u{2014}"),
        |path| path.display().to_string(),
    );
    let location = readonly_value(&text);
    location.set_wrap(true);
    location.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    location.set_lines(LOCATION_LINES);
    location.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    // The page gives the label its width: left to its own, a wrapping
    // label asks for the whole path on one line and widens the dialog.
    location.set_width_chars(1);
    location.set_max_width_chars(1);
    location.set_tooltip_text(Some(&text));
    location
}
