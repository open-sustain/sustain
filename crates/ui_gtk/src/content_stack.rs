// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The pages of the main content column, one per mode, of which only the
//! page on show is visible.
//!
//! A `gtk::Stack` keeps its other pages visible, only unmapped, and their
//! style still counts. That matters because GTK restyles a window's every
//! visible node each time the pointer crosses from one widget to another,
//! as it does on every wheel step over a list, whose rows move under the
//! pointer. A table page off screen still holds its couple of hundred
//! realized rows, thousands of nodes, and made each of those steps restyle
//! them all. A hidden page is left out until it is shown again.

use gtk::glib;
use gtk::prelude::*;

use super::{
    ALBUMS_VIEW, ARTISTS_VIEW, CD_IMPORT_VIEW, DEVICES_VIEW, DUPLICATES_VIEW, HISTORY_VIEW,
    PLAYLISTS_VIEW, SONGS_VIEW, STATISTICS_VIEW, TITLEBAR_HEIGHT,
};

/// The page of each mode.
pub(crate) struct ContentPages {
    pub(crate) songs: gtk::Widget,
    pub(crate) albums: gtk::Widget,
    pub(crate) artists: gtk::Widget,
    pub(crate) duplicates: gtk::Widget,
    pub(crate) statistics: gtk::Widget,
    pub(crate) history: gtk::Widget,
    pub(crate) playlists: gtk::Widget,
    pub(crate) devices: gtk::Widget,
    pub(crate) cd_import: gtk::Widget,
}

impl ContentPages {
    /// Pages that are all empty but `songs`.
    #[cfg(test)]
    pub(crate) fn empty_but_songs(songs: &impl IsA<gtk::Widget>) -> Self {
        let empty = || gtk::Box::new(gtk::Orientation::Vertical, 0).upcast();
        Self {
            songs: songs.clone().upcast(),
            albums: empty(),
            artists: empty(),
            duplicates: empty(),
            statistics: empty(),
            history: empty(),
            playlists: empty(),
            devices: empty(),
            cd_import: empty(),
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ContentStack {
    stack: gtk::Stack,
}

impl ContentStack {
    pub(crate) fn new(pages: ContentPages) -> Self {
        let stack = gtk::Stack::new();
        stack.set_hexpand(true);
        stack.set_vexpand(true);
        // Hidden pages must not contribute to the window's minimum size. The
        // Albums page can legitimately have a wider temporary natural width
        // while it is reflowing between column counts.
        stack.set_hhomogeneous(false);
        stack.set_vhomogeneous(false);

        // The top bar floats over the top of the pages. Albums, Artists and
        // Statistics scroll under it (`scroll_under_top_bar`); the others
        // start below it. A table cannot: its rows never pass under its
        // column headers, which stay at its top (#416).
        for (page, name, under_top_bar) in [
            (pages.songs, SONGS_VIEW, false),
            (pages.albums, ALBUMS_VIEW, true),
            (pages.artists, ARTISTS_VIEW, true),
            (pages.duplicates, DUPLICATES_VIEW, false),
            (pages.statistics, STATISTICS_VIEW, true),
            (pages.history, HISTORY_VIEW, false),
            (pages.playlists, PLAYLISTS_VIEW, false),
            (pages.devices, DEVICES_VIEW, false),
            (pages.cd_import, CD_IMPORT_VIEW, false),
        ] {
            if !under_top_bar {
                page.set_margin_top(TITLEBAR_HEIGHT);
            }
            // Hidden before it is added, so the stack never switches to it
            // on its own.
            page.set_visible(name == SONGS_VIEW);
            stack.add_named(&page, Some(name));
        }

        Self { stack }
    }

    /// A content stack whose pages other than Songs are empty.
    #[cfg(test)]
    pub(crate) fn with_songs_view(songs_view: &impl IsA<gtk::Widget>) -> Self {
        Self::new(ContentPages::empty_but_songs(songs_view))
    }

    /// The stack, to place in the window.
    pub(crate) fn widget(&self) -> &gtk::Stack {
        &self.stack
    }

    /// Show the page named `name` and hide the one it replaces.
    pub(crate) fn set_visible_child_name(&self, name: &str) {
        let Some(page) = self.stack.child_by_name(name) else {
            return;
        };
        let previous = self.stack.visible_child();
        if previous.as_ref() == Some(&page) {
            return;
        }
        // The stack only switches to a visible page.
        page.set_visible(true);
        self.stack.set_visible_child(&page);
        if let Some(previous) = previous {
            previous.set_visible(false);
        }
    }

    pub(crate) fn visible_child_name(&self) -> Option<glib::GString> {
        self.stack.visible_child_name()
    }

    /// Call `f` each time another page is shown.
    pub(crate) fn connect_visible_child_name_notify(
        &self,
        f: impl Fn(&Self) + 'static,
    ) -> glib::SignalHandlerId {
        // The handler gets its own handle on the stack, so the stack does
        // not hold one to itself through it.
        self.stack.connect_visible_child_name_notify(move |stack| {
            f(&Self {
                stack: stack.clone(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages() -> Vec<gtk::Box> {
        (0..9)
            .map(|_| gtk::Box::new(gtk::Orientation::Vertical, 0))
            .collect()
    }

    fn content_stack(pages: &[gtk::Box]) -> ContentStack {
        let page = |index: usize| pages[index].clone().upcast();
        ContentStack::new(ContentPages {
            songs: page(0),
            albums: page(1),
            duplicates: page(2),
            statistics: page(3),
            history: page(4),
            playlists: page(5),
            devices: page(6),
            cd_import: page(7),
            artists: page(8),
        })
    }

    fn visible_pages(pages: &[gtk::Box]) -> Vec<usize> {
        (0..pages.len())
            .filter(|&index| pages[index].is_visible())
            .collect()
    }

    #[test]
    fn only_the_page_on_show_is_visible() {
        crate::test_support::with_gtk(|| {
            let pages = pages();
            let stack = content_stack(&pages);
            assert_eq!(stack.visible_child_name().as_deref(), Some(SONGS_VIEW));
            assert_eq!(visible_pages(&pages), [0]);

            stack.set_visible_child_name(DEVICES_VIEW);
            assert_eq!(stack.visible_child_name().as_deref(), Some(DEVICES_VIEW));
            assert_eq!(visible_pages(&pages), [6]);

            stack.set_visible_child_name(SONGS_VIEW);
            assert_eq!(stack.visible_child_name().as_deref(), Some(SONGS_VIEW));
            assert_eq!(visible_pages(&pages), [0]);
        });
    }

    #[test]
    fn a_switch_notifies_once_the_new_page_is_on_show() {
        crate::test_support::with_gtk(|| {
            let pages = pages();
            let stack = content_stack(&pages);
            let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
            {
                let shown = shown.clone();
                stack.connect_visible_child_name_notify(move |stack| {
                    shown
                        .borrow_mut()
                        .push(stack.visible_child_name().map(|name| name.to_string()));
                });
            }

            stack.set_visible_child_name(ALBUMS_VIEW);
            stack.set_visible_child_name(ALBUMS_VIEW);

            assert_eq!(*shown.borrow(), [Some(ALBUMS_VIEW.to_owned())]);
        });
    }
}
