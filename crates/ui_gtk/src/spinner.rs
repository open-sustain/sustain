// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Sustain's activity spinner: the working icon, turned by `app.css` for as
//! long as it is on screen.
//!
//! Not a [`gtk::Spinner`]: since GTK 4.24 that one pauses its animation when
//! it is unmapped and never resumes it, so a spinner shown a second time
//! stands still (#487).
//!
//! The spinner carries its turning class only while it is mapped. A CSS
//! animation runs for as long as its widget is visible, on screen or not:
//! a spinner on a stack's hidden page, visible but not mapped, would keep
//! the window's frame clock running, and the application awake, for
//! nothing.

use gtk::prelude::*;

/// The class `app.css` turns.
const TURNING_CLASS: &str = "activity-spinner";

/// A spinner `pixel_size` across. It turns while it is on screen: show it
/// to start it, hide it, or what holds it, to stop it.
pub(crate) fn activity_spinner(pixel_size: i32) -> gtk::Image {
    let spinner = gtk::Image::from_icon_name("process-working-symbolic");
    spinner.set_pixel_size(pixel_size);
    spinner.connect_map(|spinner| spinner.add_css_class(TURNING_CLASS));
    spinner.connect_unmap(|spinner| spinner.remove_css_class(TURNING_CLASS));
    spinner
}

#[cfg(test)]
mod tests {
    use gtk::prelude::*;

    use super::{TURNING_CLASS, activity_spinner};

    /// On a stack's hidden page the spinner is visible but off screen: it
    /// must not turn there.
    #[test]
    fn a_spinner_turns_only_while_on_screen() {
        crate::test_support::with_gtk(|| {
            let spinner = activity_spinner(16);
            let stack = gtk::Stack::new();
            stack.add_named(&gtk::Label::new(None), Some("other"));
            stack.add_named(&spinner, Some("spinner"));
            let window = gtk::Window::new();
            window.set_child(Some(&stack));
            window.present();
            assert!(spinner.is_visible() && !spinner.is_mapped());
            assert!(!spinner.has_css_class(TURNING_CLASS));

            stack.set_visible_child_name("spinner");
            assert!(spinner.has_css_class(TURNING_CLASS));

            stack.set_visible_child_name("other");
            assert!(!spinner.has_css_class(TURNING_CLASS));
            window.destroy();
        });
    }
}
