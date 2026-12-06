// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The counts at the right of the sidebar's rows: the library's tracks on
//! the Music row, its albums and artists on the Albums and Artists rows,
//! and the tracks of every
//! playlist, smart playlist and folder on theirs, recounted on idle after
//! the library or a list changes.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gtk::glib;
use gtk::prelude::*;
use sustain_app_runtime::PlaylistItem;

use crate::{SharedRuntime, albums::album_and_artist_counts, status_bar::grouped};

#[derive(Clone)]
pub(super) struct SidebarCounts {
    runtime: SharedRuntime,
    music: gtk::Label,
    albums: gtk::Label,
    artists: gtk::Label,
    counts: Rc<RefCell<HashMap<PlaylistItem, usize>>>,
    /// The count label each bound playlist row shows, by the item it
    /// stands for. A recycled row's label moves to its new item; a row
    /// the list drops takes its label with it.
    bound: Rc<RefCell<HashMap<PlaylistItem, glib::WeakRef<gtk::Label>>>>,
    shown: Rc<Cell<bool>>,
    recount_pending: Rc<Cell<bool>>,
}

impl SidebarCounts {
    pub(super) fn new(runtime: SharedRuntime, shown: bool) -> Self {
        let music = count_label();
        music.set_visible(shown);
        let albums = count_label();
        albums.set_visible(shown);
        let artists = count_label();
        artists.set_visible(shown);
        Self {
            runtime,
            music,
            albums,
            artists,
            counts: Rc::default(),
            bound: Rc::default(),
            shown: Rc::new(Cell::new(shown)),
            recount_pending: Rc::default(),
        }
    }

    /// The Music row's count label.
    pub(super) fn music_label(&self) -> &gtk::Label {
        &self.music
    }

    /// The Albums row's count label.
    pub(super) fn albums_label(&self) -> &gtk::Label {
        &self.albums
    }

    /// The Artists row's count label.
    pub(super) fn artists_label(&self) -> &gtk::Label {
        &self.artists
    }

    /// A count label for a playlist row; [`Self::bind`] fills it.
    pub(super) fn new_label(&self) -> gtk::Label {
        let label = count_label();
        label.set_visible(self.shown.get());
        label
    }

    /// Show `item`'s count in `label`, and keep it current.
    pub(super) fn bind(&self, item: PlaylistItem, label: &gtk::Label) {
        let mut bound = self.bound.borrow_mut();
        bound.retain(|_, bound_label| {
            bound_label
                .upgrade()
                .is_some_and(|bound_label| &bound_label != label)
        });
        bound.insert(item, label.downgrade());
        label.set_text(&count_text(self.counts.borrow().get(&item)));
    }

    pub(super) fn set_shown(&self, shown: bool) {
        self.shown.set(shown);
        self.music.set_visible(shown);
        self.albums.set_visible(shown);
        self.artists.set_visible(shown);
        for label in self
            .bound
            .borrow()
            .values()
            .filter_map(glib::WeakRef::upgrade)
        {
            label.set_visible(shown);
        }
        if shown {
            self.request_recount();
        }
    }

    /// Recount once the main loop is idle; requests made before then are
    /// answered by the same count.
    pub(super) fn request_recount(&self) {
        if !self.shown.get() || self.recount_pending.replace(true) {
            return;
        }
        let counts = self.clone();
        glib::idle_add_local_full(glib::Priority::LOW, move || {
            counts.recount_pending.set(false);
            counts.recount();
            glib::ControlFlow::Break
        });
    }

    fn recount(&self) {
        let (library, (albums, artists), counts) = {
            let runtime = self.runtime.borrow();
            (
                runtime.library_tracks().len(),
                album_and_artist_counts(runtime.library_tracks()),
                runtime.playlist_item_track_counts(),
            )
        };
        self.music.set_text(&count_text(Some(&library)));
        self.albums.set_text(&count_text(Some(&albums)));
        self.artists.set_text(&count_text(Some(&artists)));
        for (item, label) in self.bound.borrow().iter() {
            if let Some(label) = label.upgrade() {
                label.set_text(&count_text(counts.get(item)));
            }
        }
        self.counts.replace(counts);
    }
}

/// A count, or nothing until one is known.
fn count_text(count: Option<&usize>) -> String {
    count.map_or_else(String::new, |count| grouped(*count as u64))
}

fn count_label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.add_css_class("playlist-sidebar-count");
    label.set_xalign(1.0);
    label
}
