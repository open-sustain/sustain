// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use gtk::prelude::*;
use sustain_i18n::pgettext;

/// The label in front of a field.
pub(super) fn field_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.set_xalign(1.0);
    label.set_valign(gtk::Align::Center);
    label.add_css_class("track-info-field-label");
    label
}

/// Attach a field taking the whole row, behind its label. Returns the
/// label, for a field made of several widgets to name each of them.
pub(super) fn attach_field(
    grid: &gtk::Grid,
    row: i32,
    label_text: &str,
    field: &impl IsA<gtk::Widget>,
) -> gtk::Label {
    let label = field_label(label_text);
    grid.attach(&label, 0, row, 1, 1);
    grid.attach(field, 1, row, 3, 1);
    labelled_by(field.upcast_ref(), &[&label]);
    label
}

/// Attach two short fields side by side on one row, each behind its
/// label. The second takes what the row has left. Returns the labels, for
/// a field made of several widgets to name each of them.
pub(super) fn attach_field_pair(
    grid: &gtk::Grid,
    row: i32,
    (first_label, first): (&str, &impl IsA<gtk::Widget>),
    (second_label, second): (&str, &impl IsA<gtk::Widget>),
) -> [gtk::Label; 2] {
    let first_label = field_label(first_label);
    let second_label = field_label(second_label);
    second.set_hexpand(true);
    grid.attach(&first_label, 0, row, 1, 1);
    grid.attach(first, 1, row, 1, 1);
    grid.attach(&second_label, 2, row, 1, 1);
    grid.attach(second, 3, row, 1, 1);
    labelled_by(first.upcast_ref(), &[&first_label]);
    labelled_by(second.upcast_ref(), &[&second_label]);
    [first_label, second_label]
}

/// Name `field` for assistive technology by the label(s) shown beside it.
pub(super) fn labelled_by(field: &gtk::Widget, labels: &[&gtk::Label]) {
    let labels: Vec<&gtk::Accessible> = labels.iter().map(|label| label.upcast_ref()).collect();
    field.update_relation(&[gtk::accessible::Relation::LabelledBy(&labels)]);
}

/// A number and its total side by side, as in "3 of 12", and the
/// word between them, which names the total together with the field's
/// label.
pub(super) fn number_of_total(number: &gtk::Entry, total: &gtk::Entry) -> (gtk::Box, gtk::Label) {
    let pair = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    pair.set_halign(gtk::Align::Start);
    // Translators: between a number and its total, as in "Track [3] of [12]".
    let separator = gtk::Label::new(Some(&pgettext("number of total", "of")));
    separator.add_css_class("dim-label");
    pair.append(number);
    pair.append(&separator);
    pair.append(total);
    (pair, separator)
}

pub(super) fn attach_readonly_field(grid: &gtk::Grid, row: i32, label_text: &str, value: &str) {
    let label = field_label(label_text);
    grid.attach(&label, 0, row, 1, 1);

    // Single-line ellipsize keeps the row at a known height regardless of
    // value length. A wrapping label with no line cap reports
    // min_height = full_text_wrapped_at_minimum_width when GTK measures it
    // narrow, which makes the whole dialog claim thousands of pixels of
    // minimum height. Ellipsize-Middle is the standard idiom for paths.
    let value_label = gtk::Label::new(Some(value));
    value_label.set_xalign(0.0);
    value_label.set_valign(gtk::Align::Center);
    value_label.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    value_label.set_selectable(true);
    value_label.set_hexpand(true);
    value_label.set_tooltip_text(Some(value));
    grid.attach(&value_label, 1, row, 1, 1);
    labelled_by(value_label.upcast_ref(), &[&label]);
}

pub(super) fn text_entry(initial: Option<&str>) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_hexpand(true);
    // Enter in any single-line field commits the dialog via its default
    // widget (the OK button); multi-line TextViews never activate the
    // default, so they keep inserting newlines. See issue #57.
    entry.set_activates_default(true);
    if let Some(text) = initial {
        entry.set_text(text);
    }
    entry
}

pub(super) fn number_entry<T: ToString>(initial: Option<T>, width_chars: i32) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_width_chars(width_chars);
    entry.set_max_width_chars(width_chars);
    entry.set_hexpand(false);
    entry.set_halign(gtk::Align::Start);
    entry.set_activates_default(true);
    if let Some(value) = initial {
        entry.set_text(&value.to_string());
    }
    entry
}
