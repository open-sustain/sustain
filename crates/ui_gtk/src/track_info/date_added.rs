// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::time::SystemTime;

use gtk::prelude::*;
use sustain_i18n::gettext;

use crate::date_format::{format_system_time_short, parse_system_time_short};

/// Room for a date and its time, such as 31/12/2005 18:30.
const DATE_ADDED_WIDTH_CHARS: i32 = 16;

/// The field a date added is given by hand in (#476). Empty, it shows in
/// grey the date the track has, which the track keeps; a date typed
/// there takes its place.
#[derive(Clone)]
pub(super) struct DateAddedField {
    pub(super) entry: gtk::Entry,
}

impl DateAddedField {
    pub(super) fn new(current: Option<SystemTime>) -> Self {
        let entry = gtk::Entry::new();
        entry.set_width_chars(DATE_ADDED_WIDTH_CHARS);
        entry.set_max_width_chars(DATE_ADDED_WIDTH_CHARS);
        entry.set_hexpand(false);
        entry.set_halign(gtk::Align::Start);
        entry.set_activates_default(true);
        let field = Self { entry };
        field.reload(current);
        field
    }

    /// Show `current` as the date kept, and forget what was typed.
    pub(super) fn reload(&self, current: Option<SystemTime>) {
        self.entry.set_text("");
        self.entry
            .set_placeholder_text(current.and_then(format_system_time_short).as_deref());
    }

    /// The date typed, `None` in an empty field, or why the text is not
    /// one.
    pub(super) fn typed(&self) -> Result<Option<SystemTime>, String> {
        let text = self.entry.text();
        if text.trim().is_empty() {
            return Ok(None);
        }
        parse_system_time_short(&text).map(Some).ok_or_else(|| {
            gettext("Date added must be a date such as 31/12/2005, or 31/12/2005 18:30.")
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use gtk::prelude::*;

    use super::DateAddedField;
    use crate::date_format::format_system_time_short;
    use crate::test_support::with_gtk;

    #[test]
    fn the_field_shows_the_date_kept_and_gives_only_a_date_typed() {
        with_gtk(|| {
            let imported = UNIX_EPOCH + Duration::from_secs(1_579_089_600);
            let discovered = UNIX_EPOCH + Duration::from_secs(1_105_790_400);
            let written = |time| format_system_time_short(time).expect("a date");
            let field = DateAddedField::new(Some(imported));

            assert_eq!(field.entry.text(), "");
            assert_eq!(
                field.entry.placeholder_text().as_deref(),
                Some(written(imported).as_str())
            );
            assert_eq!(field.typed(), Ok(None));

            field.entry.set_text(&written(discovered));
            assert_eq!(field.typed(), Ok(Some(discovered)));

            field.entry.set_text("last spring");
            assert!(field.typed().is_err());

            field.reload(None);
            assert_eq!(field.entry.text(), "");
            assert!(
                field
                    .entry
                    .placeholder_text()
                    .is_none_or(|shown| shown.is_empty())
            );
            assert_eq!(field.typed(), Ok(None));
        });
    }
}
