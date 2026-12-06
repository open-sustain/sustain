// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The click on an already-selected row that edits it in place: a track
//! table's cell, or a sidebar playlist's name.
//!
//! A double-click plays the row, so the edit must not open on the first
//! press of a double-click. Only time separates a lone click from the
//! first of a double-click, so the click's release *arms* the edit, which
//! opens one double-click interval later; the second press of a
//! double-click cancels it first. This is the standard desktop
//! rename-versus-open disambiguation, driven by the system's own
//! `gtk-double-click-time`.

use std::{cell::RefCell, rc::Rc, time::Duration};

use gtk::glib;

/// Fallback double-click interval when the display has no settings object.
const DEFAULT_DOUBLE_CLICK_MS: i32 = 400;
/// Slack added to the double-click interval before an armed edit opens, so
/// the second press of a double-click (which lands *after* the first
/// release) always arrives in time to cancel it.
const OPEN_DELAY_MARGIN_MS: u64 = 60;

/// The one edit a click armed, until it opens or is cancelled. Arming
/// another cancels it. Cheaply cloneable: clones share the armed edit.
#[derive(Clone)]
pub(crate) struct SlowClick {
    armed: Rc<RefCell<Option<glib::SourceId>>>,
    delay: Duration,
}

impl SlowClick {
    pub(crate) fn new() -> Self {
        let double_click_ms = gtk::Settings::default()
            .map(|settings| settings.gtk_double_click_time())
            .unwrap_or(DEFAULT_DOUBLE_CLICK_MS);
        Self {
            armed: Rc::default(),
            delay: Duration::from_millis(
                u64::try_from(double_click_ms).unwrap_or(0) + OPEN_DELAY_MARGIN_MS,
            ),
        }
    }

    /// Run `open` once a double-click could no longer follow the click
    /// that armed it, unless cancelled before. `open` checks that the row
    /// it edits is still the one clicked: the row may have been recycled,
    /// deselected or left by the keyboard focus in the meantime.
    pub(crate) fn arm(&self, open: impl FnOnce() + 'static) {
        self.cancel();
        let armed = self.armed.clone();
        let source = glib::timeout_add_local_once(self.delay, move || {
            armed.borrow_mut().take();
            open();
        });
        *self.armed.borrow_mut() = Some(source);
    }

    /// Drop the armed edit, if any: a double-click's second press, or the
    /// row leaving service.
    pub(crate) fn cancel(&self) {
        if let Some(source) = self.armed.borrow_mut().take() {
            source.remove();
        }
    }

    /// Whether an edit is armed and has not opened yet.
    #[cfg(test)]
    pub(crate) fn is_armed(&self) -> bool {
        self.armed.borrow().is_some()
    }
}
