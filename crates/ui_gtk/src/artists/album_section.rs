// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! One album of the artist the Artists view shows: its cover beside its
//! title, year and tracks, the tracks in one column or split over two.
//!
//! A section is a row of the view's album list, recycled as that list
//! scrolls: binding it to another album refills its track lists in place.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use sustain_app_runtime::{PlaybackQueueRequest, TrackId};
use sustain_i18n::gettext;

use crate::albums::{
    ALBUM_TILE_COVER_SIZE, AlbumTrackListView, AlbumTrackViewModel, AlbumViewModel,
    album_queue_request, apply_cover_texture, build_cover_widget, detail_icon_button,
};
use crate::artwork_color::ArtworkPalette;
use crate::artwork_loader::{ArtworkLoader, ArtworkSource};
use crate::list_playback::ListPlaybackAction;

use super::SectionServices;
use super::palettes::SectionPalettes;

/// The side of an album's cover: large enough for the cover to carry the
/// section its colours tint. Drawn from the detail texture, which covers
/// it without upscaling.
const COVER_SIZE: i32 = 2 * ALBUM_TILE_COVER_SIZE;
/// Space between the cover and the album's text and tracks.
const COVER_SPACING: i32 = 24;
/// Space between the two track columns.
const TRACK_COLUMN_SPACING: i32 = 40;
/// The narrowest a track column gets before the tracks take one column.
const TRACK_COLUMN_MIN_WIDTH: i32 = 300;
/// A section's horizontal padding on each side, as `app.css` sets it on
/// `.artist-album-section`.
const SECTION_HORIZONTAL_PADDING: i32 = 14;

/// The narrowest album list that splits tracks over two columns.
pub(super) const TWO_COLUMN_MIN_WIDTH: i32 = 2 * SECTION_HORIZONTAL_PADDING
    + COVER_SIZE
    + COVER_SPACING
    + 2 * TRACK_COLUMN_MIN_WIDTH
    + TRACK_COLUMN_SPACING;

/// What a section shows: an album, and the queue its tracks play in.
pub(super) struct AlbumSectionItem {
    pub(super) album: AlbumViewModel,
    /// The artist's shown albums, which a track plays on through.
    pub(super) artist_queue: Rc<PlaybackQueueRequest>,
}

struct SectionParts {
    cover: gtk::Overlay,
    title: gtk::Label,
    year: gtk::Label,
    track_lists: [AlbumTrackListView; 2],
    artwork_loader: ArtworkLoader,
    palettes: SectionPalettes,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ArtistAlbumSection {
        pub(super) parts: OnceCell<SectionParts>,
        /// The album shown, and the queue its tracks play in.
        pub(super) bound: RefCell<Option<(AlbumViewModel, Rc<PlaybackQueueRequest>)>>,
        pub(super) columns: Cell<usize>,
        pub(super) artwork_source: RefCell<Option<ArtworkSource>>,
        /// Advanced on every cover change, so a load that finishes after
        /// the section moved on to another album is dropped.
        pub(super) artwork_generation: Cell<u64>,
        /// The cover's colours the section is tinted in, and their class.
        pub(super) palette: RefCell<Option<(ArtworkPalette, String)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ArtistAlbumSection {
        const NAME: &'static str = "SustainArtistAlbumSection";
        type Type = super::ArtistAlbumSection;
        type ParentType = gtk::Box;
    }

    impl ObjectImpl for ArtistAlbumSection {
        fn dispose(&self) {
            if let (Some(parts), Some((palette, _))) = (self.parts.get(), self.palette.take()) {
                parts.palettes.release(palette);
            }
        }
    }
    impl WidgetImpl for ArtistAlbumSection {}
    impl BoxImpl for ArtistAlbumSection {}
}

glib::wrapper! {
    pub struct ArtistAlbumSection(ObjectSubclass<imp::ArtistAlbumSection>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl ArtistAlbumSection {
    pub(super) fn new(services: &SectionServices) -> Self {
        let section: Self = glib::Object::new();
        section.set_orientation(gtk::Orientation::Horizontal);
        section.set_spacing(COVER_SPACING);
        section.add_css_class("artist-album-section");

        let cover = build_cover_widget(COVER_SIZE, "album-cover");
        apply_cover_texture(&cover, None, COVER_SIZE);
        let context_click = gtk::GestureClick::new();
        context_click.set_button(gtk::gdk::BUTTON_SECONDARY);
        let section_for_menu = section.downgrade();
        let album_menu = services.album_menu.clone();
        context_click.connect_pressed(move |gesture, _, x, y| {
            let (Some(cover), Some(section)) = (gesture.widget(), section_for_menu.upgrade())
            else {
                return;
            };
            gesture.set_state(gtk::EventSequenceState::Claimed);
            // The album the section shows when an item is picked: the
            // section is reused as the list scrolls.
            let section = section.downgrade();
            album_menu.popup(
                &cover,
                x,
                y,
                Rc::new(move || {
                    let section = section.upgrade()?;
                    let bound = section.imp().bound.borrow();
                    bound.as_ref().map(|(album, _)| album_queue_request(album))
                }),
            );
        });
        cover.add_controller(context_click);
        section.append(&cover);

        let column = gtk::Box::new(gtk::Orientation::Vertical, 2);
        column.set_hexpand(true);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let title = gtk::Label::new(None);
        title.add_css_class("artist-album-title");
        title.add_css_class("album-detail-palette-primary");
        title.set_xalign(0.0);
        title.set_wrap(true);
        title.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        title.set_lines(2);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        header.append(&title);
        for (icon, tooltip, action) in [
            (
                "media-playback-start-symbolic",
                gettext("Play album"),
                ListPlaybackAction::Play,
            ),
            (
                "media-playlist-shuffle-symbolic",
                gettext("Shuffle album"),
                ListPlaybackAction::Shuffle,
            ),
        ] {
            let button = detail_icon_button(icon, &tooltip);
            let section = section.downgrade();
            let list_player = services.album_menu.list_player().clone();
            button.connect_clicked(move |_| {
                let Some(section) = section.upgrade() else {
                    return;
                };
                let queue = section
                    .imp()
                    .bound
                    .borrow()
                    .as_ref()
                    .map(|(album, _)| album_queue_request(album));
                if let Some(queue) = queue {
                    list_player.perform(queue, action);
                }
            });
            header.append(&button);
        }
        column.append(&header);

        let year = gtk::Label::new(None);
        year.add_css_class("album-detail-subtitle");
        year.add_css_class("album-detail-palette-secondary");
        year.set_xalign(0.0);
        column.append(&year);

        let lists = gtk::Box::new(gtk::Orientation::Horizontal, TRACK_COLUMN_SPACING);
        lists.set_homogeneous(true);
        lists.set_margin_top(10);
        let track_list = || {
            let list = AlbumTrackListView::new(
                services.context_menu.clone(),
                services.track_selection.clone(),
                services.command_controller.clone(),
                services.playback_changed.clone(),
                services.locate_missing_track.clone(),
            );
            lists.append(&list.widget());
            list
        };
        let track_lists = [track_list(), track_list()];
        column.append(&lists);
        section.append(&column);

        let parts = SectionParts {
            cover,
            title,
            year,
            track_lists,
            artwork_loader: services.artwork_loader.clone(),
            palettes: services.palettes.clone(),
        };
        if section.imp().parts.set(parts).is_err() {
            unreachable!("a new section has no parts yet");
        }
        section.imp().columns.set(1);
        section
    }

    fn parts(&self) -> &SectionParts {
        self.imp()
            .parts
            .get()
            .unwrap_or_else(|| unreachable!("a section is built with its parts"))
    }

    /// Show `item`'s album, its tracks over `columns` columns.
    pub(super) fn bind(
        &self,
        item: &AlbumSectionItem,
        columns: usize,
        playing_track_id: Option<TrackId>,
    ) {
        let parts = self.parts();
        let album = &item.album;
        parts.title.set_text(&album.title);
        match album.year {
            Some(year) => {
                parts.year.set_text(&year.to_string());
                parts.year.set_visible(true);
            }
            None => parts.year.set_visible(false),
        }
        self.bind_artwork(album.artwork_source.clone());
        self.imp()
            .bound
            .replace(Some((album.clone(), item.artist_queue.clone())));
        self.imp().columns.set(columns);
        self.split_tracks();
        self.set_playing_track_id(playing_track_id);
    }

    /// Lay the tracks out over `columns` columns.
    pub(super) fn set_columns(&self, columns: usize) {
        if self.imp().columns.replace(columns) != columns {
            self.split_tracks();
        }
    }

    pub(super) fn set_playing_track_id(&self, playing_track_id: Option<TrackId>) {
        for list in &self.parts().track_lists {
            list.set_playing_track_id(playing_track_id);
        }
    }

    /// Fill the track lists: the first holds every track in one column,
    /// or the first half in two, the second the rest.
    fn split_tracks(&self) {
        let bound = self.imp().bound.borrow();
        let Some((album, queue)) = bound.as_ref() else {
            return;
        };
        let tracks = &album.tracks;
        let split = if self.imp().columns.get() >= 2 {
            tracks.len().div_ceil(2)
        } else {
            tracks.len()
        };
        let [first, second] = &self.parts().track_lists;
        first.set_tracks(&tracks[..split], queue.as_ref().clone());
        second.set_tracks(&tracks[split..], queue.as_ref().clone());
        second.widget().set_visible(split < tracks.len());
    }

    fn bind_artwork(&self, source: Option<ArtworkSource>) {
        let imp = self.imp();
        if *imp.artwork_source.borrow() == source {
            return;
        }
        imp.artwork_source.replace(source.clone());
        let generation = imp.artwork_generation.get().wrapping_add(1);
        imp.artwork_generation.set(generation);
        let parts = self.parts();
        let cached = source
            .as_ref()
            .and_then(|source| parts.artwork_loader.cached_detail(source));
        if let Some(decoded) = cached {
            apply_cover_texture(&parts.cover, decoded.detail_texture, COVER_SIZE);
            self.show_palette(decoded.palette);
            return;
        }
        apply_cover_texture(&parts.cover, None, COVER_SIZE);
        self.show_palette(None);
        let Some(source) = source else {
            return;
        };
        let section = self.downgrade();
        parts.artwork_loader.request_detail(
            source,
            Box::new(move |decoded| {
                let Some(section) = section.upgrade() else {
                    return;
                };
                if section.imp().artwork_generation.get() != generation {
                    return;
                }
                apply_cover_texture(&section.parts().cover, decoded.detail_texture, COVER_SIZE);
                section.show_palette(decoded.palette);
            }),
        );
    }

    /// Tint the section in `palette`, its cover's colours, or not at all
    /// when the cover yields none.
    fn show_palette(&self, palette: Option<ArtworkPalette>) {
        let imp = self.imp();
        if imp.palette.borrow().as_ref().map(|(shown, _)| *shown) == palette {
            return;
        }
        let palettes = &self.parts().palettes;
        if let Some((previous, class)) = imp.palette.take() {
            self.remove_css_class(&class);
            palettes.release(previous);
        }
        if let Some(palette) = palette {
            let class = palettes.acquire(palette);
            self.add_css_class(&class);
            imp.palette.replace(Some((palette, class)));
        }
    }

    /// Whether the section shows an album whose tracks answer `holds`.
    pub(super) fn shows_album_with(&self, holds: impl Fn(&[AlbumTrackViewModel]) -> bool) -> bool {
        self.imp()
            .bound
            .borrow()
            .as_ref()
            .is_some_and(|(album, _)| holds(&album.tracks))
    }

    /// Load the cover again, after the artwork of the album's files changed.
    pub(super) fn reload_artwork(&self) {
        let source = self.imp().artwork_source.take();
        self.bind_artwork(source);
    }
}
