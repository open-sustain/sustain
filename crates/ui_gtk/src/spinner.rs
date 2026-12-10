// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Sustain's activity spinner: the working icon, turned by `app.css` for as
//! long as it is shown.
//!
//! Not a [`gtk::Spinner`]: since GTK 4.24 that one pauses its animation when
//! it is unmapped and never resumes it, so a spinner shown a second time
//! stands still (#487). A CSS animation runs whenever its widget is shown,
//! on every GTK version.

use gtk::prelude::*;

/// A spinner `pixel_size` across. It turns while it is visible: show it to
/// start it, hide it to stop it.
pub(crate) fn activity_spinner(pixel_size: i32) -> gtk::Image {
    let spinner = gtk::Image::from_icon_name("process-working-symbolic");
    spinner.set_pixel_size(pixel_size);
    spinner.add_css_class("activity-spinner");
    spinner
}
