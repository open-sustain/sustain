// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use gtk::prelude::*;
use sustain_app_runtime::{FieldChange, TrackMetadata};
use sustain_i18n::gettext;

use crate::metadata_diff::text_diff_preserve_newlines;

#[derive(Clone)]
pub(super) struct LyricsPage {
    pub(super) widget: gtk::Box,
    view: gtk::TextView,
    /// Looks the lyrics up online (#482).
    pub(super) retrieve_button: gtk::Button,
}

impl LyricsPage {
    pub(super) fn new(initial: &TrackMetadata) -> Self {
        let view = gtk::TextView::new();
        view.add_css_class("track-info-lyrics-view");
        view.set_wrap_mode(gtk::WrapMode::WordChar);
        view.set_accepts_tab(false);
        view.set_top_margin(16);
        view.set_bottom_margin(16);
        view.set_left_margin(16);
        view.set_right_margin(16);
        if let Some(text) = initial.lyrics.as_deref() {
            view.buffer().set_text(text);
        }

        let scroller = gtk::ScrolledWindow::new();
        scroller.add_css_class("track-info-lyrics");
        scroller.set_hexpand(true);
        scroller.set_vexpand(true);
        scroller.set_min_content_height(280);
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_child(Some(&view));

        let retrieve_button = gtk::Button::with_label(&gettext("Retrieve Lyrics"));
        retrieve_button.set_tooltip_text(Some(&gettext(
            "Look for the lyrics online, and show them before anything is replaced",
        )));
        retrieve_button.set_halign(gtk::Align::Center);

        let widget = gtk::Box::new(gtk::Orientation::Vertical, 12);
        widget.set_margin_top(10);
        widget.append(&scroller);
        widget.append(&retrieve_button);

        Self {
            widget,
            view,
            retrieve_button,
        }
    }

    pub(super) fn lyrics_diff(&self, initial: &TrackMetadata) -> FieldChange<String> {
        let buffer = self.view.buffer();
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        text_diff_preserve_newlines(initial.lyrics.as_deref(), &text)
    }

    /// Show `lyrics`, found online, in place of the text: saved on OK,
    /// like any edit.
    pub(super) fn show_found(&self, lyrics: &str) {
        self.view.buffer().set_text(lyrics);
    }

    pub(super) fn reload(&self, metadata: &TrackMetadata) {
        self.view
            .buffer()
            .set_text(metadata.lyrics.as_deref().unwrap_or_default());
    }
}
