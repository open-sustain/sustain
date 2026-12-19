// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{cell::Cell, rc::Rc};

use gtk::prelude::*;
use sustain_app_runtime::{TrackId, ViewAs};

use crate::{
    albums::AlbumsView, carousel::Carousel, playlists_header::PlaylistsHeader,
    track_table::TrackTable,
};

/// The playlists page: the shown list's header, and below it the list's
/// tracks, as a table, as their albums or as a carousel, as the
/// playlists' View As says (#464). The table always holds the tracks the
/// list shows; the album grid and the Carousel group the same tracks.
#[derive(Clone)]
pub(crate) struct PlaylistsPage {
    root: gtk::Box,
    header: PlaylistsHeader,
    table: TrackTable,
    /// The table, under its Carousel strip.
    carousel: Carousel,
    albums: AlbumsView,
    /// The table or the album grid.
    shown_as: gtk::Stack,
    /// Whether the content stack shows the page.
    page_shown: Rc<Cell<bool>>,
}

/// [`PlaylistsPage::shown_as`]'s children.
const LIST_CHILD: &str = "list";
const ALBUMS_CHILD: &str = "albums";

impl PlaylistsPage {
    pub(crate) fn new(
        header: &PlaylistsHeader,
        carousel: Carousel,
        albums: AlbumsView,
        view_as: ViewAs,
    ) -> Self {
        let shown_as = gtk::Stack::new();
        shown_as.set_hexpand(true);
        shown_as.set_vexpand(true);
        // The child not shown must not set the page's size.
        shown_as.set_hhomogeneous(false);
        shown_as.set_vhomogeneous(false);
        shown_as.add_named(carousel.widget(), Some(LIST_CHILD));
        shown_as.add_named(&albums.widget(), Some(ALBUMS_CHILD));
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);
        root.append(header.widget());
        root.append(&shown_as);
        let page = Self {
            root,
            header: header.clone(),
            table: carousel.table().clone(),
            carousel,
            albums,
            shown_as,
            page_shown: Rc::default(),
        };
        page.show_as(view_as);
        page
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub(crate) fn header(&self) -> &PlaylistsHeader {
        &self.header
    }

    /// The table holding the list's tracks, shown or not.
    pub(crate) fn table(&self) -> &TrackTable {
        &self.table
    }

    /// The table, while the page shows the list's tracks as one.
    pub(crate) fn shown_table(&self) -> Option<&TrackTable> {
        (!self.shows_albums()).then_some(&self.table)
    }

    /// Reveals `track_id` in the table, or its album in the grid, as the
    /// page shows the list. Returns whether the list holds it.
    pub(crate) fn reveal_track(&self, track_id: TrackId) -> bool {
        if self.shows_albums() {
            self.albums.reveal_album_for_track(track_id)
        } else {
            self.table.reveal_track(track_id)
        }
    }

    /// The list's tracks, in the order the page shows them: the table's,
    /// or the open album's.
    pub(crate) fn ordered_track_ids(&self) -> Vec<TrackId> {
        match self.shown_table() {
            Some(table) => table.ordered_track_ids(),
            None => self.albums.ordered_track_ids(),
        }
    }

    /// The selected tracks, in the order the page shows them.
    pub(crate) fn selected_track_ids(&self) -> Vec<TrackId> {
        match self.shown_table() {
            Some(table) => table.selected_track_ids(),
            None => self.albums.selected_track_ids(),
        }
    }

    pub(crate) fn select_all(&self) {
        match self.shown_table() {
            Some(table) => table.select_all(),
            None => self.albums.select_all(),
        }
    }

    pub(crate) fn unselect_all(&self) {
        match self.shown_table() {
            Some(table) => table.unselect_all(),
            None => self.albums.unselect_all(),
        }
    }

    /// The grid showing the list's tracks as albums.
    pub(crate) fn albums(&self) -> &AlbumsView {
        &self.albums
    }

    /// Whether the page shows the list's tracks as albums.
    pub(crate) fn shows_albums(&self) -> bool {
        self.shown_as.visible_child_name().as_deref() == Some(ALBUMS_CHILD)
    }

    pub(crate) fn show_as(&self, view_as: ViewAs) {
        self.shown_as.set_visible_child_name(match view_as {
            ViewAs::List | ViewAs::Carousel => LIST_CHILD,
            ViewAs::Albums => ALBUMS_CHILD,
        });
        self.carousel.set_shown(view_as == ViewAs::Carousel);
        self.sync_albums_shown();
    }

    /// Follow the content stack showing the page or another.
    pub(crate) fn set_shown(&self, shown: bool) {
        self.page_shown.set(shown);
        self.sync_albums_shown();
    }

    fn sync_albums_shown(&self) {
        self.albums
            .set_shown(self.page_shown.get() && self.shows_albums());
    }

    /// Group the tracks the table holds anew, after rows left it.
    pub(crate) fn regroup_from_table(&self) {
        self.albums.set_tracks(self.table.ordered_track_ids());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::albums::AlbumsSource;

    #[test]
    fn the_page_shows_the_list_as_its_view_as_says() {
        crate::test_support::with_gtk(|| {
            let table =
                crate::track_table::build_track_table(Vec::new(), None, None, None, None, None);
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            let page = PlaylistsPage::new(
                &PlaylistsHeader::new(&crate::test_support::artwork_loader()),
                Carousel::new(
                    &table,
                    runtime.clone(),
                    crate::test_support::artwork_loader(),
                    crate::test_support::album_menu(runtime.clone()),
                ),
                crate::test_support::albums_view(AlbumsSource::List, runtime, &gtk::Window::new()),
                ViewAs::Albums,
            );
            assert!(page.shows_albums());
            assert!(page.shown_table().is_none(), "no table to act on");

            page.show_as(ViewAs::List);
            assert!(!page.shows_albums());
            assert!(page.shown_table().is_some());

            page.show_as(ViewAs::Carousel);
            assert!(!page.shows_albums());
            assert!(page.shown_table().is_some(), "the table under the covers");
        });
    }
}
