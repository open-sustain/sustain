// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Carousel (#464): a list shown with its albums' covers on a strip
//! above it, flipped through one album at a time.
//!
//! A [`Carousel`] holds a pane's track table under a divider, the strip
//! above it shown only while the pane's View As is Carousel: as a list,
//! the pane is the table alone. The strip shows the albums of the table's
//! rows, in the order the table first meets each, so it follows the
//! table's sort and search. Strip and table follow each other: selecting a
//! row brings its album to the centre, and flipping to an album selects
//! its first row once its cover reaches the centre, leaving keyboard focus
//! on the strip. The albums flipped past on the way are not selected.
//!
//! The strip is built the first time it is shown, and only then starts
//! following the table: a pane never viewed as a carousel pays nothing
//! for it. From then on the albums are regrouped from the table's rows
//! whenever the table announces its rows or their order changed, or the
//! window that the library changed the tracks' albums
//! ([`Carousel::albums_changed`]), coalesced into one regroup at
//! low-priority idle: a change no album shows, a play count or an
//! analysis, costs nothing. While the strip is off screen it lets
//! them lag and regroups when it is next shown.

mod geometry;
mod stage;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gtk::glib;
use gtk::prelude::*;
use sustain_app_runtime::TrackId;
use sustain_i18n::gettext;

use crate::SharedRuntime;
use crate::albums::{
    AlbumKey, AlbumMenu, AlbumViewModel, album_queue_request, group_album_runs, group_albums,
};
use crate::artwork_loader::ArtworkLoader;
use crate::list_playback::ListPlaybackAction;
use crate::track_table::TrackTable;
use stage::CarouselStage;

/// How tall the strip stands at first, in logical pixels.
const STRIP_HEIGHT: i32 = 320;
/// How short the divider can make the strip: tall enough that the title
/// and artist stand below the covers' feet.
const STRIP_MIN_HEIGHT: i32 = 240;
/// How wide the slider is.
const SLIDER_WIDTH: i32 = 360;

#[derive(Clone)]
pub(crate) struct Carousel {
    inner: Rc<CarouselInner>,
}

struct CarouselInner {
    paned: gtk::Paned,
    table: TrackTable,
    runtime: SharedRuntime,
    artwork_loader: ArtworkLoader,
    /// A cover's menu, which also plays a double-clicked album.
    album_menu: AlbumMenu,
    /// The strip, built the first time it is shown: a pane never viewed
    /// as a carousel holds nothing of it, and nothing follows its table.
    strip: OnceCell<Strip>,
    albums: RefCell<CarouselAlbums>,
    /// Whether the albums lag the table's rows, to be regrouped when the
    /// strip is next shown.
    stale: Cell<bool>,
    regroup_queued: Cell<bool>,
    /// Set while the slider is moved to follow the stage, so it does not
    /// move the stage in turn.
    slider_following: Cell<bool>,
}

/// The strip above the table: the stage, the centre album's title and
/// artist over its foot, and the slider.
struct Strip {
    root: gtk::Box,
    stage: CarouselStage,
    /// The stage under its caption, which parents a cover's menu: the
    /// stage lays out no children.
    stage_with_caption: gtk::Overlay,
    title: gtk::Label,
    artist: gtk::Label,
    slider: gtk::Scale,
}

impl Strip {
    fn new(artwork_loader: ArtworkLoader) -> Self {
        let stage = CarouselStage::new(artwork_loader);
        stage.update_property(&[gtk::accessible::Property::Label(&gettext("Carousel"))]);

        let title = strip_label("carousel-title");
        let artist = strip_label("carousel-artist");
        let slider = gtk::Scale::new(gtk::Orientation::Horizontal, None::<&gtk::Adjustment>);
        slider.add_css_class("carousel-slider");
        slider.set_draw_value(false);
        slider.set_digits(0);
        slider.set_round_digits(0);
        slider.set_halign(gtk::Align::Center);
        slider.set_width_request(SLIDER_WIDTH);
        slider.update_property(&[gtk::accessible::Property::Label(&gettext("Album"))]);

        // The title and artist stand over the foot of the stage, on the
        // reflections fading out there; the pointer goes through them to
        // the stage.
        let caption = gtk::Box::new(gtk::Orientation::Vertical, 0);
        caption.set_valign(gtk::Align::End);
        caption.set_can_target(false);
        caption.append(&title);
        caption.append(&artist);
        let stage_with_caption = gtk::Overlay::new();
        stage_with_caption.set_child(Some(&stage));
        stage_with_caption.add_overlay(&caption);

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("carousel");
        root.set_height_request(STRIP_MIN_HEIGHT);
        root.append(&stage_with_caption);
        root.append(&slider);
        Self {
            root,
            stage,
            stage_with_caption,
            title,
            artist,
            slider,
        }
    }
}

/// The albums on the strip, by their place on it: each a run of the
/// table's consecutive tracks from one album.
#[derive(Default)]
struct CarouselAlbums {
    keys: Vec<AlbumKey>,
    titles: Vec<String>,
    artists: Vec<String>,
    /// Each album's first track in the table.
    first_tracks: Vec<TrackId>,
    /// The album each of the table's tracks belongs to.
    album_of: HashMap<TrackId, usize>,
}

impl CarouselAlbums {
    /// The album runs `albums` of `ordered`, the table's tracks.
    fn new(albums: Vec<AlbumViewModel>, ordered: &[TrackId]) -> Self {
        let mut album_of = HashMap::with_capacity(ordered.len());
        for (index, album) in albums.iter().enumerate() {
            for track in &album.tracks {
                album_of.insert(track.id, index);
            }
        }
        // The runs follow the table, so each run's first track is met just
        // after the one before's.
        let mut first_tracks = Vec::with_capacity(albums.len());
        for track_id in ordered {
            if album_of.get(track_id) == Some(&first_tracks.len()) {
                first_tracks.push(*track_id);
            }
        }
        let mut carousel = Self {
            first_tracks,
            album_of,
            ..Self::default()
        };
        for album in albums {
            carousel.keys.push(album.key);
            carousel.titles.push(album.title);
            carousel.artists.push(album.artist);
        }
        carousel
    }
}

impl Carousel {
    /// A Carousel over `table`, which it takes into its pane, showing
    /// the table alone until [`Self::set_shown`] shows the strip.
    pub(crate) fn new(
        table: &TrackTable,
        runtime: SharedRuntime,
        artwork_loader: ArtworkLoader,
        album_menu: AlbumMenu,
    ) -> Self {
        let paned = gtk::Paned::new(gtk::Orientation::Vertical);
        paned.set_end_child(Some(&table.widget()));
        paned.set_resize_start_child(false);
        paned.set_shrink_start_child(false);
        paned.set_shrink_end_child(false);
        paned.set_hexpand(true);
        paned.set_vexpand(true);
        Self {
            inner: Rc::new(CarouselInner {
                paned,
                table: table.clone(),
                runtime,
                artwork_loader,
                album_menu,
                strip: OnceCell::new(),
                albums: RefCell::new(CarouselAlbums::default()),
                stale: Cell::new(true),
                regroup_queued: Cell::new(false),
                slider_following: Cell::new(false),
            }),
        }
    }

    /// The pane, to place where the table would go.
    pub(crate) fn widget(&self) -> &gtk::Paned {
        &self.inner.paned
    }

    /// The table under the strip.
    pub(crate) fn table(&self) -> &TrackTable {
        &self.inner.table
    }

    /// Shows the strip above the table, or the table alone.
    pub(crate) fn set_shown(&self, shown: bool) {
        let strip = match self.inner.strip.get() {
            Some(strip) => strip,
            None if shown => self.build_strip(),
            None => return,
        };
        strip.root.set_visible(shown);
    }

    /// Groups the albums again, after the library changed what the
    /// table's tracks tell of their albums: their grouping, or the tracks
    /// within them.
    pub(crate) fn albums_changed(&self) {
        if self.inner.strip.get().is_some() {
            self.inner.regroup_soon(&Rc::downgrade(&self.inner));
        }
    }

    /// Reads every cover on the strip again, after covers changed.
    pub(crate) fn reload_artwork(&self) {
        if let Some(strip) = self.inner.strip.get() {
            strip.stage.reload_artwork();
        }
    }

    /// Builds the strip into the pane, and has strip and table follow each
    /// other from now on.
    fn build_strip(&self) -> &Strip {
        let inner = &self.inner;
        let strip = inner
            .strip
            .get_or_init(|| Strip::new(inner.artwork_loader.clone()));

        let weak = Rc::downgrade(inner);
        inner.table.connect_rows_changed({
            let weak = weak.clone();
            move || with(&weak, |inner| inner.regroup_soon(&weak))
        });
        inner.table.connect_selection_changed({
            let weak = weak.clone();
            move || with(&weak, CarouselInner::follow_selection)
        });
        strip.stage.connect_moved({
            let weak = weak.clone();
            move |album| with(&weak, |inner| inner.moved(album))
        });
        strip.stage.connect_arrived({
            let weak = weak.clone();
            move |album| with(&weak, |inner| inner.arrived(album))
        });
        strip.stage.connect_activated({
            let weak = weak.clone();
            move |album| with(&weak, |inner| inner.activated(album))
        });
        strip.stage.connect_menu_requested({
            let weak = weak.clone();
            move |album, x, y| with(&weak, |inner| inner.menu_requested(&weak, album, x, y))
        });
        strip.slider.connect_value_changed({
            let weak = weak.clone();
            move |slider| {
                with(&weak, |inner| {
                    if !inner.slider_following.get() {
                        inner.strip().stage.choose(slider.value().round() as usize);
                    }
                });
            }
        });
        strip.root.connect_map(move |_| {
            with(&weak, |inner| {
                if inner.stale.get() {
                    inner.regroup();
                }
            });
        });
        // Placed last: on a pane already on screen the strip maps as it
        // goes in, and its albums are grouped as it maps.
        inner.paned.set_start_child(Some(&strip.root));
        inner.paned.set_position(STRIP_HEIGHT);
        strip
    }
}

/// Runs `work` on the carousel `weak` points to, if it is still there.
fn with(weak: &Weak<CarouselInner>, work: impl FnOnce(&CarouselInner)) {
    if let Some(inner) = weak.upgrade() {
        work(&inner);
    }
}

impl CarouselInner {
    /// The strip, which every caller here runs after it is built.
    fn strip(&self) -> &Strip {
        self.strip
            .get()
            .expect("the strip is built before it is followed")
    }

    /// The albums lag the table: they follow once the main loop has
    /// nothing more pressing, so rows streaming in batches regroup once,
    /// or when the strip is next shown.
    fn regroup_soon(&self, weak: &Weak<Self>) {
        self.stale.set(true);
        if !self.strip().root.is_mapped() || self.regroup_queued.replace(true) {
            return;
        }
        let carousel = weak.clone();
        glib::idle_add_local_full(glib::Priority::LOW, move || {
            with(&carousel, |inner| {
                inner.regroup_queued.set(false);
                if inner.stale.get() && inner.strip().root.is_mapped() {
                    inner.regroup();
                }
            });
            glib::ControlFlow::Break
        });
    }

    /// Groups the table's rows into the strip's albums, keeping the album
    /// at the centre where it can: the one the user is flipping to, which
    /// the table does not select yet, else the selected row's, else the
    /// same album as before.
    fn regroup(&self) {
        self.stale.set(false);
        let strip = self.strip();
        let ordered = self.table.ordered_track_ids();
        let (albums, covers) = {
            let runtime = self.runtime.borrow();
            let settings = runtime.settings();
            let tracks: Vec<_> = ordered
                .iter()
                .filter_map(|track_id| runtime.library_track(*track_id))
                .collect();
            let albums = group_album_runs(
                &tracks,
                settings.library_path(),
                settings.library.honor_sort_tags,
            );
            let covers = albums
                .iter()
                .map(|album| album.artwork_source.clone())
                .collect();
            (CarouselAlbums::new(albums, &ordered), covers)
        };
        let previous = self
            .albums
            .borrow()
            .keys
            .get(strip.stage.target())
            .and_then(|previous| albums.keys.iter().position(|key| key == previous));
        let chosen = previous.filter(|_| strip.stage.arrival_owed());
        let target = chosen
            .or_else(|| {
                let track_id = self.table.first_selected_track_id()?;
                albums.album_of.get(&track_id).copied()
            })
            .or(previous)
            .unwrap_or(0);
        let count = albums.keys.len();
        self.albums.replace(albums);
        self.slider_following.set(true);
        strip
            .slider
            .set_range(0.0, count.saturating_sub(1).max(1) as f64);
        self.slider_following.set(false);
        strip.slider.set_sensitive(count > 1);
        strip.stage.set_covers(covers, target);
        // The new set stands at rest at the user's choice.
        if let Some(album) = chosen {
            self.arrived(album);
        }
    }

    /// Brings the selected row's album to the centre.
    fn follow_selection(&self) {
        if self.stale.get() {
            return;
        }
        let album = self
            .table
            .first_selected_track_id()
            .and_then(|track_id| self.albums.borrow().album_of.get(&track_id).copied());
        if let Some(album) = album {
            self.strip().stage.follow(album);
        }
    }

    /// The stage moves to `album`: its title and the slider follow.
    fn moved(&self, album: usize) {
        let strip = self.strip();
        let (title, artist) = {
            let albums = self.albums.borrow();
            (
                albums.titles.get(album).cloned().unwrap_or_default(),
                albums.artists.get(album).cloned().unwrap_or_default(),
            )
        };
        strip.title.set_text(&title);
        strip.artist.set_text(&artist);
        self.slider_following.set(true);
        strip.slider.set_value(album as f64);
        self.slider_following.set(false);
    }

    /// The user's choice, `album`, came to the centre: the table selects
    /// its first row. The albums flipped past on the way there are not
    /// selected: each selection jumps the table to its row, which would
    /// redraw the table once per album passed.
    fn arrived(&self, album: usize) {
        let first_track = self.albums.borrow().first_tracks.get(album).copied();
        if let Some(track_id) = first_track {
            self.table.select_track(track_id);
        }
    }

    /// A cover on the stage was double-clicked: plays its whole album as
    /// the table lists it, through the same list-playback path as the
    /// Albums grid.
    fn activated(&self, album: usize) {
        let Some(key) = self.albums.borrow().keys.get(album).cloned() else {
            return;
        };
        if let Some(queue) = self.album_queue(&key) {
            self.album_menu
                .list_player()
                .perform(queue, ListPlaybackAction::Play);
        }
    }

    /// A cover on the stage was right-clicked at `x`, `y`: pops its
    /// album's menu up there.
    fn menu_requested(&self, weak: &Weak<Self>, album: usize, x: f64, y: f64) {
        let Some(key) = self.albums.borrow().keys.get(album).cloned() else {
            return;
        };
        let strip = self.strip();
        let Some(point) = strip.stage.compute_point(
            &strip.stage_with_caption,
            &gtk::graphene::Point::new(x as f32, y as f32),
        ) else {
            return;
        };
        let weak = weak.clone();
        self.album_menu.popup(
            strip.stage_with_caption.upcast_ref(),
            f64::from(point.x()),
            f64::from(point.y()),
            Rc::new(move || weak.upgrade()?.album_queue(&key)),
        );
    }

    /// The whole album `key` names as the table lists it, not only one run
    /// of it on the strip.
    fn album_queue(&self, key: &AlbumKey) -> Option<sustain_app_runtime::PlaybackQueueRequest> {
        let runtime = self.runtime.borrow();
        let settings = runtime.settings();
        let tracks: Vec<_> = self
            .table
            .ordered_track_ids()
            .iter()
            .filter_map(|track_id| runtime.library_track(*track_id))
            .collect();
        group_albums(
            tracks,
            settings.library_path(),
            settings.library.honor_sort_tags,
        )
        .into_iter()
        .find(|album| album.key == *key)
        .map(|album| album_queue_request(&album))
    }
}

fn strip_label(css_class: &str) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.add_css_class(css_class);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label.set_justify(gtk::Justification::Center);
    label.set_halign(gtk::Align::Center);
    label.set_max_width_chars(60);
    label
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use gtk::prelude::*;
    use sustain_app_runtime::{PlayableId, PlaybackState, ShuffleMode, Track, TrackId};

    use super::Carousel;
    use crate::albums::AlbumMenu;
    use crate::command_controller::UiCommandController;
    use crate::list_playback::ListPlayer;
    use crate::track_table::{TrackTableRow, build_track_table};

    fn track_on(id: i64, album: &str, number: u32) -> Track {
        let mut track = crate::test_support::track(id, &format!("Song {id}"));
        track.metadata.artist = Some("Air".to_owned());
        track.metadata.album = Some(album.to_owned());
        track.metadata.track_number = Some(number);
        track
    }

    /// Runs the main loop, and the stage's glide with it, until `reached`.
    fn wait_until(reached: impl Fn() -> bool) {
        let context = gtk::glib::MainContext::default();
        for _ in 0..1000 {
            if reached() {
                break;
            }
            context.iteration(true);
        }
        assert!(reached(), "the carousel never got there");
    }

    fn id(id: i64) -> TrackId {
        TrackId::new(id).expect("positive id")
    }

    /// Nothing of the strip is built, nor follows the table, until it is
    /// first shown.
    #[test]
    fn a_carousel_never_shown_is_the_table_alone() {
        crate::test_support::with_gtk(|| {
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            let table = build_track_table(Vec::new(), None, None, None, None, None);
            let carousel = Carousel::new(
                &table,
                runtime.clone(),
                crate::test_support::artwork_loader(),
                crate::test_support::album_menu(runtime),
            );

            carousel.set_shown(false);
            carousel.reload_artwork();
            assert!(carousel.inner.strip.get().is_none());
            assert!(carousel.widget().start_child().is_none());
            assert_eq!(
                carousel.widget().end_child().as_ref(),
                Some(table.widget().upcast_ref())
            );
        });
    }

    /// The strip shows the table's albums in the order the table first
    /// meets them; selecting a row brings its album to the centre, and
    /// choosing an album selects its first row.
    #[test]
    fn strip_and_table_follow_each_other() {
        crate::test_support::with_gtk(|| {
            let tracks = vec![
                track_on(1, "Talkie Walkie", 2),
                track_on(2, "Moon Safari", 1),
                track_on(3, "Talkie Walkie", 1),
                track_on(4, "Pocket Symphony", 1),
            ];
            let rows = tracks
                .iter()
                .map(|track| TrackTableRow::from_track(track, false, false))
                .collect();
            let runtime = crate::test_support::runtime_with_tracks(tracks);
            let table = build_track_table(Vec::new(), None, None, None, None, None);
            table.replace_rows(rows);
            let carousel = Carousel::new(
                &table,
                runtime.clone(),
                crate::test_support::artwork_loader(),
                crate::test_support::album_menu(runtime),
            );
            let window = gtk::Window::new();
            window.set_child(Some(carousel.widget()));
            carousel.set_shown(true);
            window.present();

            let inner = &carousel.inner;
            let strip = inner.strip.get().expect("a strip once shown");
            // Talkie Walkie, scattered by the table, shows once per run.
            assert_eq!(
                inner.albums.borrow().titles,
                [
                    "Talkie Walkie",
                    "Moon Safari",
                    "Talkie Walkie",
                    "Pocket Symphony"
                ]
            );
            assert_eq!(strip.title.text(), "Talkie Walkie");

            // Stepping down the rows steps along the strip, one cover at
            // a time, never back to an album's first run.
            for (track, cover) in [(2, 1), (3, 2), (4, 3)] {
                assert!(table.select_track(id(track)));
                assert_eq!(strip.stage.target(), cover);
            }
            assert_eq!(strip.title.text(), "Pocket Symphony");

            // The title and the slider follow a choice at once, the table
            // once the cover is at the centre.
            strip.stage.choose(1);
            assert_eq!(strip.title.text(), "Moon Safari");
            assert_eq!(strip.slider.value(), 1.0);
            wait_until(|| table.first_selected_track_id() == Some(id(2)));

            // Choosing the first album selects its first row in the table,
            // not its first track by number.
            strip.stage.choose(0);
            wait_until(|| table.first_selected_track_id() == Some(id(1)));

            // The albums flipped past are not selected, only the one the
            // flipping ends at.
            let selected = Rc::new(RefCell::new(Vec::new()));
            table.connect_selection_changed({
                let table = table.clone();
                let selected = selected.clone();
                move || {
                    selected
                        .borrow_mut()
                        .extend(table.first_selected_track_id())
                }
            });
            strip.stage.choose(1);
            strip.stage.choose(2);
            strip.stage.choose(3);
            wait_until(|| table.first_selected_track_id() == Some(id(4)));
            assert_eq!(*selected.borrow(), [id(4)]);

            // Albums grouped again during a flip stay on the user's choice,
            // which the table does not select yet.
            strip.stage.choose(0);
            inner.regroup();
            assert_eq!(strip.stage.target(), 0);
            assert_eq!(table.first_selected_track_id(), Some(id(1)));

            // A row selected during a flip is not given up for the first
            // row of the album flipped to.
            strip.stage.choose(3);
            assert!(table.select_track(id(2)));
            wait_until(|| !strip.stage.arrival_owed() && strip.stage.target() == 1);
            assert_eq!(table.first_selected_track_id(), Some(id(2)));
            window.destroy();
        });
    }

    /// A pane already on screen shown as a carousel fills its strip at
    /// once.
    #[test]
    fn a_carousel_chosen_on_screen_shows_its_albums() {
        crate::test_support::with_gtk(|| {
            let tracks = vec![
                track_on(1, "Moon Safari", 1),
                track_on(2, "Talkie Walkie", 1),
            ];
            let rows = tracks
                .iter()
                .map(|track| TrackTableRow::from_track(track, false, false))
                .collect();
            let runtime = crate::test_support::runtime_with_tracks(tracks);
            let table = build_track_table(Vec::new(), None, None, None, None, None);
            table.replace_rows(rows);
            let carousel = Carousel::new(
                &table,
                runtime.clone(),
                crate::test_support::artwork_loader(),
                crate::test_support::album_menu(runtime),
            );
            let window = gtk::Window::new();
            window.set_child(Some(carousel.widget()));
            window.present();
            assert!(carousel.widget().is_mapped());

            carousel.set_shown(true);

            let strip = carousel.inner.strip.get().expect("a strip once shown");
            assert_eq!(
                carousel.inner.albums.borrow().titles,
                ["Moon Safari", "Talkie Walkie"]
            );
            assert_eq!(strip.title.text(), "Moon Safari");
            window.destroy();
        });
    }

    /// Double-clicking a cover (side or centre) flips to it and plays its
    /// album in album track order through `ListPlayer`; double-clicking
    /// empty stage space does not change playback.
    #[test]
    fn double_clicking_a_cover_plays_its_album() {
        crate::test_support::with_gtk(|| {
            let root = std::env::temp_dir().join(format!(
                "sustain-ui-test-carousel-play-{}",
                std::process::id()
            ));
            let tracks = vec![
                track_on(1, "Talkie Walkie", 2),
                track_on(2, "Moon Safari", 2),
                track_on(3, "Talkie Walkie", 1),
                track_on(4, "Moon Safari", 1),
                track_on(5, "Pocket Symphony", 1),
            ];
            let rows = tracks
                .iter()
                .map(|track| TrackTableRow::from_track(track, false, false))
                .collect();
            let runtime = crate::test_support::playable_runtime_with_tracks(&root, tracks);
            let playback_changes = Rc::new(Cell::new(0usize));
            let player = ListPlayer::new(
                &Rc::new(UiCommandController::new(runtime.clone())),
                &(Rc::new({
                    let playback_changes = playback_changes.clone();
                    move || playback_changes.set(playback_changes.get() + 1)
                }) as crate::PlaybackChangedCallback),
            );
            let table = build_track_table(Vec::new(), None, None, None, None, None);
            table.replace_rows(rows);
            let carousel = Carousel::new(
                &table,
                runtime.clone(),
                crate::test_support::artwork_loader(),
                AlbumMenu::new(
                    player,
                    crate::track_context::TrackRowContextMenu::new(
                        crate::track_context::TrackContextActionSet::new(Vec::new()),
                        gtk::Window::new(),
                        crate::track_context::TrackContextInvocationState::default(),
                    ),
                ),
            );
            let window = gtk::Window::new();
            window.set_default_size(1000, 600);
            window.set_child(Some(carousel.widget()));
            carousel.set_shown(true);
            window.present();
            let strip = carousel.inner.strip.get().expect("a strip once shown");
            let context = gtk::glib::MainContext::default();
            for _ in 0..100 {
                if strip.stage.width() > 0 && strip.stage.height() > 0 {
                    break;
                }
                context.iteration(true);
            }
            assert!(strip.stage.width() > 0 && strip.stage.height() > 0);
            let stage_geom = super::geometry::Stage {
                width: f64::from(strip.stage.width()),
                height: f64::from(strip.stage.height()),
            };
            let centre_x = stage_geom.width / 2.0;
            let cover_size = stage_geom.cover_size();
            let mid_y = stage_geom.floor_y() - cover_size / 2.0;
            let right_cover_x = centre_x + 0.7 * cover_size;

            // The table interleaves the albums, so each cover is a run of
            // one row. Double-click the first side cover to the right (Moon
            // Safari's run of track 2, index 1): the first click flips to it
            // and selects its row, and the second press plays the whole
            // album in its track order (track 4 then track 2), and no other.
            strip.stage.pointer_pressed(1);
            strip.stage.pointer_released(1, right_cover_x, mid_y);
            assert_eq!(strip.stage.target(), 1);
            assert_eq!(playback_changes.get(), 0);

            strip.stage.pointer_pressed(2);
            strip.stage.pointer_released(2, right_cover_x, mid_y);
            assert_eq!(strip.stage.target(), 1);
            assert_eq!(playback_changes.get(), 1);
            wait_until(|| table.first_selected_track_id() == Some(id(2)));
            {
                let runtime = runtime.borrow();
                assert_eq!(
                    runtime.playback_state().playable(),
                    Some(PlayableId::Library(id(4)))
                );
                assert!(matches!(
                    runtime.playback_state(),
                    PlaybackState::Playing { .. }
                ));
                assert_eq!(runtime.playback_options().shuffle_mode, ShuffleMode::Off);
                let upcoming: Vec<PlayableId> = runtime
                    .playback_queue_upcoming_preview(10)
                    .iter()
                    .map(|entry| entry.track_id())
                    .collect();
                assert_eq!(upcoming, [PlayableId::Library(id(2))]);
            }

            // Double-click the reflection below the floor line: no cover hit,
            // playback stays on "Moon Safari".
            let reflection_y = stage_geom.floor_y() + 10.0;
            strip.stage.pointer_pressed(1);
            strip.stage.pointer_released(1, centre_x, reflection_y);
            strip.stage.pointer_pressed(2);
            strip.stage.pointer_released(2, centre_x, reflection_y);
            assert_eq!(playback_changes.get(), 1);

            // Flip left to "Talkie Walkie" (index 0) and double-click the
            // centre cover: plays track 3 then track 1.
            strip.stage.choose(0);
            wait_until(|| table.first_selected_track_id() == Some(id(1)));
            strip.stage.pointer_pressed(1);
            strip.stage.pointer_released(1, centre_x, mid_y);
            strip.stage.pointer_pressed(2);
            strip.stage.pointer_released(2, centre_x, mid_y);
            assert_eq!(playback_changes.get(), 2);
            assert_eq!(
                runtime.borrow().playback_state().playable(),
                Some(PlayableId::Library(id(3)))
            );

            window.destroy();
            let _ = std::fs::remove_dir_all(root);
        });
    }
}
