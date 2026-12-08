// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Header strip drawn above the Playlists view's track table. Mirrors the
//! album-detail "cover + title + play/shuffle + summary" layout but for
//! the sidebar's currently selected entry (regular playlist, smart
//! playlist, folder, or the Library pseudo-row). Hidden with no selection.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use sustain_app_runtime::PlaylistItem;
use sustain_i18n::{gettext, pgettext, phrase_list};

use crate::albums::{apply_cover_texture, build_cover_widget};
use crate::artwork_loader::{ArtworkLoader, ArtworkSource};
use crate::status_bar::{duration_text, songs_text};
use crate::track_summary::TrackSummary;

/// The side of the header's square cover. The stylesheet pads the strip
/// by the same amount on every side, so the cover sits as far from the
/// strip's top and bottom as from its leading edge, and the strip is that
/// much taller than the cover.
const COVER_SIZE: i32 = 104;

/// What the header's cover shows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PlaylistCover {
    /// The picture the user chose for the list, encoded.
    Picture(Vec<u8>),
    /// The cover of the album most of the list's tracks come from.
    Album(ArtworkSource),
    /// No track of the list has artwork.
    None,
}

/// Snapshot of what the header should display. Computed once per refresh
/// alongside the table rows; `None` means "no playable selection — hide
/// the header entirely".
pub(crate) struct PlaylistsHeaderState {
    pub(crate) item: PlaylistItem,
    pub(crate) title: String,
    pub(crate) summary: TrackSummary,
    pub(crate) cover: PlaylistCover,
}

/// Called with the shown item when the user picks a cover menu entry.
type CoverActionCallback = Rc<RefCell<Option<Rc<dyn Fn(PlaylistItem)>>>>;

#[derive(Clone)]
pub(crate) struct PlaylistsHeader {
    root: gtk::Box,
    cover: gtk::Overlay,
    title: gtk::Label,
    subtitle: gtk::Label,
    play_button: gtk::Button,
    shuffle_button: gtk::Button,
    artwork_loader: ArtworkLoader,
    item: Rc<Cell<Option<PlaylistItem>>>,
    /// What the cover shows or is loading.
    shown_cover: Rc<RefCell<PlaylistCover>>,
    /// Advanced on every cover change, so a load that finishes after a
    /// later one started is dropped.
    cover_generation: Rc<Cell<u64>>,
    choose_picture: CoverActionCallback,
    use_album_artwork: CoverActionCallback,
    /// Enabled while the shown item has a picture of its own to drop.
    use_album_artwork_action: gio::SimpleAction,
}

impl PlaylistsHeader {
    pub(crate) fn new(artwork_loader: &ArtworkLoader) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        root.add_css_class("playlists-header");
        root.add_css_class("with-cover");
        root.set_hexpand(true);
        root.set_visible(false);

        let cover = build_cover_widget(COVER_SIZE, "album-cover");
        cover.set_valign(gtk::Align::Center);
        apply_cover_texture(&cover, None, COVER_SIZE);
        let cover_button = gtk::MenuButton::new();
        cover_button.add_css_class("playlists-header-cover-button");
        cover_button.set_child(Some(&cover));
        cover_button.set_valign(gtk::Align::Center);
        cover_button.set_tooltip_text(Some(&gettext("Change Picture")));
        cover_button.set_menu_model(Some(&cover_menu()));
        root.append(&cover_button);

        let title_block = gtk::Box::new(gtk::Orientation::Vertical, 4);
        title_block.set_valign(gtk::Align::Center);
        title_block.set_hexpand(false);

        let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);

        let title = gtk::Label::new(None);
        title.add_css_class("playlists-header-title");
        title.set_xalign(0.0);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_row.append(&title);

        let play_button = header_icon_button(
            "media-playback-start-symbolic",
            &pgettext("playback control", "Play"),
        );
        title_row.append(&play_button);

        let shuffle_button = header_icon_button(
            "media-playlist-shuffle-symbolic",
            &pgettext("playback control", "Shuffle"),
        );
        title_row.append(&shuffle_button);

        title_block.append(&title_row);

        let subtitle = gtk::Label::new(None);
        subtitle.add_css_class("playlists-header-subtitle");
        subtitle.set_xalign(0.0);
        subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_block.append(&subtitle);

        root.append(&title_block);

        // Trailing spacer absorbs the rest of the row so the title block
        // stays anchored to the left rather than being pushed around by
        // the title's natural width.
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        root.append(&spacer);

        let header = Self {
            root,
            cover,
            title,
            subtitle,
            play_button,
            shuffle_button,
            artwork_loader: artwork_loader.clone(),
            item: Rc::new(Cell::new(None)),
            shown_cover: Rc::new(RefCell::new(PlaylistCover::None)),
            cover_generation: Rc::new(Cell::new(0)),
            choose_picture: Rc::new(RefCell::new(None)),
            use_album_artwork: Rc::new(RefCell::new(None)),
            use_album_artwork_action: gio::SimpleAction::new("use-album-artwork", None),
        };
        header.install_cover_actions();
        header
    }

    fn install_cover_actions(&self) {
        let actions = gio::SimpleActionGroup::new();
        let choose_picture = gio::SimpleAction::new("choose-picture", None);
        for (action, callback) in [
            (&choose_picture, &self.choose_picture),
            (&self.use_album_artwork_action, &self.use_album_artwork),
        ] {
            let item = self.item.clone();
            let callback = callback.clone();
            action.connect_activate(move |_, _| {
                let callback = callback.borrow().clone();
                if let (Some(item), Some(callback)) = (item.get(), callback) {
                    callback(item);
                }
            });
            actions.add_action(action);
        }
        self.root
            .insert_action_group("playlist-header", Some(&actions));
    }

    pub(crate) fn widget(&self) -> &gtk::Box {
        &self.root
    }

    pub(crate) fn set_state(&self, state: Option<PlaylistsHeaderState>) {
        match state {
            Some(state) => {
                self.item.set(Some(state.item));
                self.set_title(&state.title);
                self.set_summary(state.summary);
                self.set_cover(state.cover);
                self.root.set_visible(true);
            }
            None => {
                self.item.set(None);
                self.root.set_visible(false);
            }
        }
    }

    /// Show `cover`. A picture already shown is not decoded again; an
    /// album cover is asked of the loader each time, which answers at once
    /// from its cache, so a cover changed in Song Info shows here too.
    fn set_cover(&self, cover: PlaylistCover) {
        self.use_album_artwork_action
            .set_enabled(matches!(cover, PlaylistCover::Picture(_)));
        if matches!(cover, PlaylistCover::Picture(_)) && *self.shown_cover.borrow() == cover {
            return;
        }
        let generation = self.cover_generation.get().wrapping_add(1);
        self.cover_generation.set(generation);
        self.shown_cover.replace(cover.clone());
        let show = {
            let cover = self.cover.clone();
            let cover_generation = self.cover_generation.clone();
            move |texture: Option<gdk::Texture>| {
                if cover_generation.get() == generation {
                    apply_cover_texture(&cover, texture, COVER_SIZE);
                }
            }
        };
        match cover {
            PlaylistCover::Picture(bytes) => {
                glib::MainContext::default().spawn_local(async move {
                    // The bytes passed validation when chosen; one that no
                    // longer decodes shows the placeholder.
                    let texture = gio::spawn_blocking(move || {
                        gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)).ok()
                    })
                    .await
                    .ok()
                    .flatten();
                    show(texture);
                });
            }
            PlaylistCover::Album(source) => self
                .artwork_loader
                .request(source, Box::new(move |artwork| show(artwork.tile_texture))),
            PlaylistCover::None => show(None),
        }
    }

    /// Run `callback` with the shown item when the user asks to choose a
    /// picture for it.
    pub(crate) fn connect_choose_picture(&self, callback: Rc<dyn Fn(PlaylistItem)>) {
        self.choose_picture.replace(Some(callback));
    }

    /// Run `callback` with the shown item when the user asks it to show
    /// its album artwork again instead of its picture.
    pub(crate) fn connect_use_album_artwork(&self, callback: Rc<dyn Fn(PlaylistItem)>) {
        self.use_album_artwork.replace(Some(callback));
    }

    /// Show the shown item's name, after a rename that kept it selected.
    pub(crate) fn set_title(&self, title: &str) {
        self.title.set_text(title);
    }

    /// Show the summary of the rows the table now holds, after they
    /// changed in place under an unchanged selection.
    pub(crate) fn set_summary(&self, summary: TrackSummary) {
        self.subtitle
            .set_text(&summary_text(summary.track_count, summary.duration_seconds));
    }

    pub(crate) fn connect_play(&self, callback: Rc<dyn Fn()>) {
        self.play_button
            .connect_clicked(move |_| callback.as_ref()());
    }

    pub(crate) fn connect_shuffle(&self, callback: Rc<dyn Fn()>) {
        self.shuffle_button
            .connect_clicked(move |_| callback.as_ref()());
    }
}

/// The cover's menu: choose a picture, or drop the one the item has. Both
/// are always listed, the second dimmed while there is no picture to drop.
fn cover_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    menu.append(
        Some(&gettext("Choose Picture…")),
        Some("playlist-header.choose-picture"),
    );
    menu.append(
        Some(&gettext("Use Album Artwork")),
        Some("playlist-header.use-album-artwork"),
    );
    menu
}

fn summary_text(track_count: usize, duration_seconds: u64) -> String {
    phrase_list(&[songs_text(track_count), duration_text(duration_seconds)])
}

pub(crate) fn header_icon_button(icon_name: &str, tooltip: &str) -> gtk::Button {
    let image = gtk::Image::from_icon_name(icon_name);
    image.set_pixel_size(18);

    let button = gtk::Button::new();
    button.add_css_class("playlists-header-icon-button");
    button.set_child(Some(&image));
    button.set_tooltip_text(Some(tooltip));
    button.set_valign(gtk::Align::Center);
    button
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gtk::prelude::*;
    use sustain_app_runtime::{PlaylistId, PlaylistItem};

    use super::{PlaylistCover, PlaylistsHeader, PlaylistsHeaderState, summary_text};
    use crate::{test_support, track_summary::TrackSummary};

    #[test]
    fn the_cover_menu_acts_on_the_shown_list() {
        test_support::with_gtk(|| {
            let header = PlaylistsHeader::new(&test_support::artwork_loader());
            let asked = Rc::new(RefCell::new(Vec::new()));
            for (name, connect) in [
                (
                    "choose",
                    PlaylistsHeader::connect_choose_picture as fn(&_, _),
                ),
                ("album", PlaylistsHeader::connect_use_album_artwork),
            ] {
                let asked = asked.clone();
                connect(
                    &header,
                    Rc::new(move |item| asked.borrow_mut().push((name, item))),
                );
            }
            let item = PlaylistItem::Playlist(PlaylistId::new(7).expect("valid id"));
            let show = |cover| {
                header.set_state(Some(PlaylistsHeaderState {
                    item,
                    title: "Calm".to_owned(),
                    summary: TrackSummary::default(),
                    cover,
                }));
            };
            let activate_both = || {
                for action in ["choose-picture", "use-album-artwork"] {
                    header
                        .widget()
                        .activate_action(&format!("playlist-header.{action}"), None)
                        .expect("the header offers the action");
                }
            };

            // Without a picture of its own there is none to drop.
            show(PlaylistCover::None);
            activate_both();
            assert_eq!(*asked.borrow(), [("choose", item)]);

            asked.borrow_mut().clear();
            show(PlaylistCover::Picture(vec![0]));
            activate_both();
            assert_eq!(*asked.borrow(), [("choose", item), ("album", item)]);
        });
    }

    /// The cover is as far from the strip's top and bottom as from its
    /// leading edge (#467).
    #[test]
    fn the_cover_has_the_same_margin_above_and_below_as_before_it() {
        test_support::with_gtk(|| {
            let header = PlaylistsHeader::new(&test_support::artwork_loader());
            let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
            column.append(header.widget());
            let window = gtk::Window::new();
            window.set_default_size(700, 300);
            window.set_child(Some(&column));
            header.set_state(Some(PlaylistsHeaderState {
                item: PlaylistItem::Playlist(PlaylistId::new(1).expect("a playlist id")),
                title: "Road Trip".to_owned(),
                summary: TrackSummary {
                    track_count: 42,
                    duration_seconds: 10_260,
                    size_bytes: 0,
                },
                cover: PlaylistCover::None,
            }));
            window.present();
            let context = gtk::glib::MainContext::default();
            while context.iteration(false) {}

            let strip = header
                .widget()
                .compute_bounds(&column)
                .expect("the strip is laid out");
            let cover = header
                .cover
                .compute_bounds(&column)
                .expect("the cover is laid out");
            assert_eq!(cover.width(), super::COVER_SIZE as f32);
            assert_eq!(cover.height(), super::COVER_SIZE as f32);
            let before = cover.x() - strip.x();
            let above = cover.y() - strip.y();
            // The hairline under the strip is not margin.
            let below = strip.y() + strip.height() - (cover.y() + cover.height()) - 1.0;
            assert!(before > 0.0, "the cover is inset");
            assert_eq!(above, before);
            assert_eq!(below, before);
            window.destroy();
        });
    }

    #[test]
    fn summary_uses_plural_and_hours() {
        assert_eq!(summary_text(12, 7_200), "12 songs, 2 hours");
    }

    #[test]
    fn summary_uses_singular_song_and_minute() {
        assert_eq!(summary_text(1, 60), "1 song, 1 minute");
    }

    #[test]
    fn summary_uses_days_for_very_long_lists() {
        assert_eq!(summary_text(500, 172_800), "500 songs, 2 days");
    }
}
