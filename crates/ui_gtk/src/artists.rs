// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The Artists view (#396): the library's artists listed on the left, and
//! the albums of the one selected on the right, each beside its cover with
//! its tracks in one column, or in two where the pane is wide enough. Shown
//! as a list (#464), the right side holds a table of the artist's songs
//! instead, in the order of their albums; as a carousel, the same table
//! under their covers.
//!
//! The view costs nothing until first shown: grouping the library and
//! building rows wait for it. Both lists are virtualized, so an artist
//! filed with hundreds of compilations builds only the sections around
//! those on screen.

mod album_section;
mod model;
mod palettes;

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use sustain_app_runtime::{
    PlaybackQueueRequest, PlaybackQueueSource, TrackId, ViewAs, normalize_query,
};
use sustain_i18n::{gettext, npgettext, phrase_list, plural_count, tr_format};

use crate::albums::{
    AlbumMenu, AlbumTrackSelection, AlbumTrackViewModel, HiddenChanges, album_track, group_albums,
    replace_tracks_in_albums,
};
use crate::artwork_loader::{ArtworkLoader, ArtworkSource};
use crate::backdrop_blur::BackdropBlur;
use crate::carousel::Carousel;
use crate::cell_registry::{BindingRegistry, CellBinding};
use crate::command_controller::SharedCommandController;
use crate::list_playback::{ListPlaybackAction, ListPlayer};
use crate::main_window::VisibleSummaryRefreshCallback;
use crate::missing_track::LocateMissingTrackCallback;
use crate::playlists_header::header_icon_button;
use crate::status_bar::{duration_text, grouped, songs_text};
use crate::track_context::TrackRowContextMenu;
use crate::track_summary::TrackSummary;
use crate::track_table::{RowSetUpdate, TrackTable, TrackTableRow};
use crate::{PlaybackChangedCallback, SharedRuntime, TITLEBAR_HEIGHT, scroll_under_top_bar};
use album_section::{AlbumSectionItem, ArtistAlbumSection, TWO_COLUMN_MIN_WIDTH};
use model::{ArtistViewModel, ShownArtist, group_artists, shown_artists};
use palettes::SectionPalettes;

/// The width of the artist list, which the user can drag wider but not
/// narrower.
const ARTIST_LIST_MIN_WIDTH: i32 = 240;
/// The side of an artist's thumbnail in the list.
const ARTIST_THUMBNAIL_SIZE: i32 = 32;
/// The height of the selected artist's header, which floats over the
/// albums below the top bar: as tall as the Playlists header. `app.css`
/// starts the albums below it, `.artist-albums`.
const ARTIST_HEADER_HEIGHT: i32 = TITLEBAR_HEIGHT;
const ARTIST_PLACEHOLDER_ICON: &str = "avatar-default-symbolic";
const EMPTY_PAGE: &str = "empty";
const ARTIST_PAGE: &str = "artist";
/// What the artist page shows below its header: their albums, or a table
/// of their songs.
const ALBUMS_BODY: &str = "albums";
const SONGS_BODY: &str = "songs";

/// What an album section needs to play and offer its tracks.
#[derive(Clone)]
struct SectionServices {
    context_menu: TrackRowContextMenu,
    command_controller: SharedCommandController,
    playback_changed: PlaybackChangedCallback,
    locate_missing_track: LocateMissingTrackCallback,
    artwork_loader: ArtworkLoader,
    /// A cover's menu, which also plays an album from its header.
    album_menu: AlbumMenu,
    palettes: SectionPalettes,
    /// The tracks selected in the shown artist's albums, over all of them.
    track_selection: AlbumTrackSelection,
}

/// What a row of the artist list shows.
struct ArtistRow {
    name: String,
    artwork_source: Option<ArtworkSource>,
}

#[derive(Clone)]
pub(crate) struct ArtistsView {
    inner: Rc<Inner>,
}

struct Inner {
    root: gtk::Paned,
    runtime: SharedRuntime,
    list_player: ListPlayer,
    artwork_loader: ArtworkLoader,
    artist_store: gio::ListStore,
    artist_selection: gtk::SingleSelection,
    artist_list: gtk::ListView,
    detail: gtk::Stack,
    header_title: gtk::Label,
    header_subtitle: gtk::Label,
    album_store: gio::ListStore,
    album_list: gtk::GridView,
    album_scroller: gtk::ScrolledWindow,
    /// The table of the selected artist's songs, which the artist page
    /// shows when the view is shown as a list or as a carousel.
    songs: TrackTable,
    /// The songs table under its Carousel strip.
    songs_carousel: Carousel,
    /// The album sections or the songs table.
    body: gtk::Stack,
    view_as: Cell<ViewAs>,
    /// The album sections built, to lay out and mark anew in place.
    sections: BindingRegistry<SectionBinding>,
    /// Every artist of the library, from the last grouping. Empty until
    /// the view is first shown.
    artists: RefCell<Vec<ArtistViewModel>>,
    /// The artists the list shows under the current search, in order.
    shown: RefCell<Vec<ShownArtist>>,
    search_text: RefCell<String>,
    /// Whether the view was ever shown, and so grouped.
    activated: Cell<bool>,
    /// Whether the Artists page is the visible view.
    page_shown: Cell<bool>,
    /// What changed while the built view was hidden.
    hidden_changes: Cell<HiddenChanges>,
    /// How many columns the album sections lay their tracks out in.
    columns: Cell<usize>,
    /// Whether a layout sync is queued for the next frame.
    layout_sync_queued: Cell<bool>,
    playing_track_id: Cell<Option<TrackId>>,
    /// The queue the selected artist's tracks play in, which every album
    /// section shown holds.
    artist_queue: RefCell<Option<Rc<PlaybackQueueRequest>>>,
    /// The tracks selected in the album sections, and the artist they are
    /// of: showing another artist selects none.
    track_selection: AlbumTrackSelection,
    track_selection_artist: RefCell<Option<sustain_app_runtime::CollationKey>>,
    /// Recomputes the status pill's summary, which follows the selected
    /// artist. Set once, by [`ArtistsView::set_summary_refresh`].
    summary_refresh: OnceCell<VisibleSummaryRefreshCallback>,
}

struct SectionBinding {
    section: glib::WeakRef<ArtistAlbumSection>,
}

impl CellBinding for SectionBinding {
    type Live = ArtistAlbumSection;

    fn upgrade(&self) -> Option<Self::Live> {
        self.section.upgrade()
    }
}

impl ArtistsView {
    /// The view, its artist page showing the selected artist's songs in
    /// `songs`' table when shown as a list or as a carousel, and their
    /// albums until [`Self::show_as`] says otherwise.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        runtime: SharedRuntime,
        command_controller: SharedCommandController,
        playback_changed: PlaybackChangedCallback,
        context_menu: TrackRowContextMenu,
        locate_missing_track: LocateMissingTrackCallback,
        artwork_loader: ArtworkLoader,
        songs: Carousel,
        artist_list_width: Option<u32>,
    ) -> Self {
        let list_player = ListPlayer::new(&command_controller, &playback_changed);
        let services = SectionServices {
            album_menu: AlbumMenu::new(list_player.clone(), context_menu.clone()),
            context_menu,
            command_controller,
            playback_changed,
            locate_missing_track,
            artwork_loader: artwork_loader.clone(),
            palettes: SectionPalettes::default(),
            track_selection: AlbumTrackSelection::default(),
        };
        let track_selection = services.track_selection.clone();

        let root = gtk::Paned::new(gtk::Orientation::Horizontal);
        root.add_css_class("artists-view");
        root.set_wide_handle(false);
        root.set_resize_start_child(false);
        root.set_shrink_start_child(false);
        root.set_resize_end_child(true);
        root.set_shrink_end_child(false);
        root.set_hexpand(true);
        root.set_vexpand(true);

        let artist_store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let artist_selection = gtk::SingleSelection::new(Some(artist_store.clone()));
        artist_selection.set_autoselect(false);
        artist_selection.set_can_unselect(true);
        let artist_list =
            gtk::ListView::new(Some(artist_selection.clone()), None::<gtk::ListItemFactory>);
        artist_list.add_css_class("artist-list");
        artist_list.set_single_click_activate(false);
        let artist_scroller = gtk::ScrolledWindow::new();
        artist_scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll_under_top_bar(&artist_scroller);
        artist_scroller.set_size_request(ARTIST_LIST_MIN_WIDTH, -1);
        artist_scroller.set_vexpand(true);
        artist_scroller.set_child(Some(&artist_list));
        root.set_start_child(Some(&artist_scroller));
        root.set_position(
            artist_list_width
                .and_then(|width| i32::try_from(width).ok())
                .map_or(ARTIST_LIST_MIN_WIDTH, |width| {
                    width.max(ARTIST_LIST_MIN_WIDTH)
                }),
        );

        let (header, header_title, header_subtitle, play_button, shuffle_button) =
            build_artist_header();
        let album_store = gio::ListStore::new::<glib::BoxedAnyObject>();
        // A one-column grid rather than a list view: a GtkListView keeps up
        // to 200 rows built whatever it shows, and a section, with its
        // cover and track lists, is too heavy to build 200 of for an artist
        // filed with hundreds of compilations. A grid keeps 30 rows a column.
        let album_list = gtk::GridView::new(
            Some(gtk::NoSelection::new(Some(album_store.clone()))),
            None::<gtk::ListItemFactory>,
        );
        album_list.set_max_columns(1);
        album_list.add_css_class("artist-albums");
        let album_scroller = gtk::ScrolledWindow::new();
        album_scroller.add_css_class("artist-albums-scroller");
        album_scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        album_scroller.set_vexpand(true);
        album_scroller.set_hexpand(true);
        album_scroller.set_child(Some(&album_list));
        track_selection.clear_on_press_beside(&album_scroller);
        // The albums scroll under the header, frosted as the top bar is.
        // The page starts below the top bar, as the Playlists view does:
        // two frosted bars stacked over the same scrolling albums would
        // read as two panes of glass split by the top bar's hairline.
        album_scroller
            .vscrollbar()
            .set_margin_top(ARTIST_HEADER_HEIGHT);
        // The songs start below the header: the table's column titles stay
        // at its top.
        let songs_widget = songs.widget();
        songs_widget.set_margin_top(ARTIST_HEADER_HEIGHT);
        let body = gtk::Stack::new();
        body.set_hhomogeneous(false);
        body.set_vhomogeneous(false);
        body.add_named(&album_scroller, Some(ALBUMS_BODY));
        body.add_named(songs_widget, Some(SONGS_BODY));
        let frosted_header = BackdropBlur::new(&header, &body);
        frosted_header.set_valign(gtk::Align::Start);
        let artist_page = gtk::Overlay::new();
        artist_page.set_margin_top(TITLEBAR_HEIGHT);
        artist_page.set_child(Some(&body));
        artist_page.add_overlay(&frosted_header);

        let empty_page = gtk::Label::new(Some(&gettext("Select an artist")));
        empty_page.add_css_class("album-empty-state");
        let detail = gtk::Stack::new();
        detail.set_hexpand(true);
        detail.set_vexpand(true);
        detail.set_hhomogeneous(false);
        detail.add_named(&empty_page, Some(EMPTY_PAGE));
        detail.add_named(&artist_page, Some(ARTIST_PAGE));
        detail.set_visible_child_name(EMPTY_PAGE);
        root.set_end_child(Some(&detail));

        let view = Self {
            inner: Rc::new(Inner {
                root,
                runtime,
                list_player,
                artwork_loader,
                artist_store,
                artist_selection,
                artist_list,
                detail,
                header_title,
                header_subtitle,
                album_store,
                album_list,
                album_scroller,
                songs: songs.table().clone(),
                songs_carousel: songs,
                body,
                view_as: Cell::new(ViewAs::Albums),
                sections: BindingRegistry::default(),
                artists: RefCell::new(Vec::new()),
                shown: RefCell::new(Vec::new()),
                search_text: RefCell::new(String::new()),
                activated: Cell::new(false),
                page_shown: Cell::new(false),
                hidden_changes: Cell::new(HiddenChanges::None),
                columns: Cell::new(1),
                layout_sync_queued: Cell::new(false),
                playing_track_id: Cell::new(None),
                artist_queue: RefCell::new(None),
                track_selection,
                track_selection_artist: RefCell::new(None),
                summary_refresh: OnceCell::new(),
            }),
        };
        view.inner
            .artist_list
            .set_factory(Some(&view.artist_row_factory()));
        view.inner
            .album_list
            .set_factory(Some(&view.album_section_factory(services)));
        view.connect_artist_list();
        for (button, action) in [
            (play_button, ListPlaybackAction::Play),
            (shuffle_button, ListPlaybackAction::Shuffle),
        ] {
            let view = view.downgrade();
            button.connect_clicked(move |_| {
                if let Some(view) = upgrade(&view) {
                    view.play_selected_artist(action);
                }
            });
        }
        view
    }

    fn downgrade(&self) -> Weak<Inner> {
        Rc::downgrade(&self.inner)
    }

    pub(crate) fn widget(&self) -> gtk::Paned {
        self.inner.root.clone()
    }

    /// Show the selected artist's tracks as `view_as` says: their albums,
    /// or a table of their songs, under their covers as a carousel.
    pub(crate) fn show_as(&self, view_as: ViewAs) {
        self.inner.view_as.set(view_as);
        self.inner.body.set_visible_child_name(match view_as {
            ViewAs::List | ViewAs::Carousel => SONGS_BODY,
            ViewAs::Albums => ALBUMS_BODY,
        });
        self.inner
            .songs_carousel
            .set_shown(view_as == ViewAs::Carousel);
        self.fill_songs(RowSetUpdate::Replace);
    }

    /// The table of the selected artist's songs, while the view shows one.
    pub(crate) fn shown_table(&self) -> Option<&TrackTable> {
        (self.inner.view_as.get() != ViewAs::Albums).then_some(&self.inner.songs)
    }

    /// The selected artist's tracks, in the order the view shows them.
    pub(crate) fn ordered_track_ids(&self) -> Vec<TrackId> {
        match self.shown_table() {
            Some(songs) => songs.ordered_track_ids(),
            None => self
                .inner
                .artist_queue
                .borrow()
                .as_ref()
                .map(|queue| queue.ordered_track_ids.clone())
                .unwrap_or_default(),
        }
    }

    /// The selected tracks, in the order the view shows them.
    pub(crate) fn selected_track_ids(&self) -> Vec<TrackId> {
        match self.shown_table() {
            Some(songs) => songs.selected_track_ids(),
            None => self
                .inner
                .track_selection
                .selected_in(&self.ordered_track_ids()),
        }
    }

    pub(crate) fn select_all(&self) {
        match self.shown_table() {
            Some(songs) => songs.select_all(),
            None => self
                .inner
                .track_selection
                .select_all(&self.ordered_track_ids()),
        }
    }

    pub(crate) fn unselect_all(&self) {
        match self.shown_table() {
            Some(songs) => songs.unselect_all(),
            None => {
                self.inner.track_selection.clear();
            }
        }
    }

    /// Bring the songs table to the selected artist's songs, as the albums
    /// shown list them, when the view shows the table.
    fn fill_songs(&self, update: RowSetUpdate) {
        let Some(songs) = self.shown_table() else {
            return;
        };
        let rows = {
            let runtime = self.inner.runtime.borrow();
            let artists = self.inner.artists.borrow();
            let shown = self.inner.shown.borrow();
            shown
                .get(self.inner.artist_selection.selected() as usize)
                .map(|shown| {
                    shown
                        .track_ids(&artists)
                        .filter_map(|track_id| runtime.library_track(track_id))
                        .map(|track| TrackTableRow::of_library_track(&runtime, track))
                        .collect()
                })
                .unwrap_or_default()
        };
        songs.show_rows(rows, update);
    }

    /// Repaint the songs table's rows of these tracks in place.
    pub(crate) fn update_song_rows(&self, rows: &HashMap<TrackId, TrackTableRow>) {
        if let Some(songs) = self.shown_table() {
            songs.update_rows(rows);
        }
    }

    /// The width of the artist list, to restore at the next launch.
    pub(crate) fn artist_list_width(&self) -> u32 {
        self.inner.root.position().unsigned_abs()
    }

    /// Follow the Artists page being shown or hidden. Showing it brings
    /// the view up to date.
    pub(crate) fn set_shown(&self, shown: bool) {
        self.inner.page_shown.set(shown);
        if shown {
            self.activate();
        }
    }

    /// Build the view the first time, then apply what changed while it
    /// was hidden.
    fn activate(&self) {
        if !self.inner.activated.replace(true) {
            self.inner.hidden_changes.set(HiddenChanges::None);
            self.install_layout_triggers();
            self.regroup();
            return;
        }
        match self.inner.hidden_changes.replace(HiddenChanges::None) {
            HiddenChanges::None => {}
            HiddenChanges::Search => self.apply_search(),
            HiddenChanges::Library => self.regroup(),
        }
    }

    /// Defer `change` until the view is next shown, if it is hidden.
    /// Returns whether it was deferred.
    fn defer_while_hidden(&self, change: HiddenChanges) -> bool {
        if self.inner.page_shown.get() {
            return false;
        }
        let hidden_changes = &self.inner.hidden_changes;
        hidden_changes.set(hidden_changes.get().max(change));
        true
    }

    /// Whether the grouped artists reflect the library.
    fn has_current_grouping(&self) -> bool {
        self.inner.activated.get() && self.inner.hidden_changes.get() != HiddenChanges::Library
    }

    /// Group the library anew, after a change to which album or artist
    /// its tracks file under.
    pub(crate) fn replace_tracks(&self) {
        if !self.inner.activated.get() || self.defer_while_hidden(HiddenChanges::Library) {
            return;
        }
        self.regroup();
    }

    pub(crate) fn set_search_text(&self, search_text: String) {
        if *self.inner.search_text.borrow() == search_text {
            return;
        }
        *self.inner.search_text.borrow_mut() = search_text;
        if !self.inner.activated.get() || self.defer_while_hidden(HiddenChanges::Search) {
            return;
        }
        self.apply_search();
    }

    fn regroup(&self) {
        let albums = {
            let runtime = self.inner.runtime.borrow();
            let settings = runtime.settings();
            group_albums(
                runtime.library_tracks(),
                settings.library_path(),
                settings.library.honor_sort_tags,
            )
        };
        // Read before the regrouping: the selection indexes the old artists.
        let selected = self.selected_artist_key();
        *self.inner.artists.borrow_mut() = group_artists(albums);
        self.list_artists(selected);
    }

    fn apply_search(&self) {
        self.list_artists(self.selected_artist_key());
    }

    /// List the artists the search admits, keeping `selected` selected if
    /// it still is.
    fn list_artists(&self, selected: Option<sustain_app_runtime::CollationKey>) {
        let (rows, position) = {
            let artists = self.inner.artists.borrow();
            let runtime = self.inner.runtime.borrow();
            let search_text = self.inner.search_text.borrow();
            let query = normalize_query(&search_text);
            let shown = shown_artists(&artists, &search_text, |track_id| {
                runtime.search_matches(track_id, &query)
            });
            let rows: Vec<glib::BoxedAnyObject> = shown
                .iter()
                .map(|shown| glib::BoxedAnyObject::new(artist_row(&artists[shown.artist])))
                .collect();
            let position = selected.and_then(|key| {
                shown
                    .iter()
                    .position(|shown| artists[shown.artist].key == key)
            });
            *self.inner.shown.borrow_mut() = shown;
            (rows, position)
        };
        // Replacing the rows clears the selection, and showing an artist
        // follows each selection change.
        let store = &self.inner.artist_store;
        store.splice(0, store.n_items(), &rows);
        if let Some(position) = position {
            self.inner.artist_selection.set_selected(position as u32);
        }
    }

    fn selected_artist_key(&self) -> Option<sustain_app_runtime::CollationKey> {
        let artists = self.inner.artists.borrow();
        let shown = self.inner.shown.borrow();
        let shown = shown.get(self.inner.artist_selection.selected() as usize)?;
        Some(artists.get(shown.artist)?.key.clone())
    }

    fn connect_artist_list(&self) {
        let view = self.downgrade();
        self.inner
            .artist_selection
            .connect_selected_notify(move |_| {
                if let Some(view) = upgrade(&view) {
                    view.show_selected_artist();
                }
            });
        // A double-click or Enter on an artist plays their albums.
        let view = self.downgrade();
        self.inner.artist_list.connect_activate(move |_, position| {
            if let Some(view) = upgrade(&view)
                && let Some(queue) = view.artist_queue(position)
            {
                view.inner
                    .list_player
                    .perform(queue, ListPlaybackAction::Play);
            }
        });
    }

    /// The queue playing the shown albums of the artist listed at
    /// `position`.
    fn artist_queue(&self, position: u32) -> Option<PlaybackQueueRequest> {
        let artists = self.inner.artists.borrow();
        let shown = self.inner.shown.borrow();
        Some(shown.get(position as usize)?.queue_request(&artists))
    }

    fn play_selected_artist(&self, action: ListPlaybackAction) {
        if let Some(queue) = self.artist_queue(self.inner.artist_selection.selected()) {
            self.inner.list_player.perform(queue, action);
        }
    }

    /// Show the albums of the selected artist, or the placeholder when
    /// none is selected.
    fn show_selected_artist(&self) {
        let inner = &self.inner;
        // Listing the artists anew, after a library change, unselects the
        // artist shown before selecting them again: the tracks selected in
        // their albums stay selected.
        let artist = self.selected_artist_key();
        if artist.is_some() && *inner.track_selection_artist.borrow() != artist {
            inner.track_selection.clear();
            inner.track_selection_artist.replace(artist);
        }
        let shown_content = {
            let artists = inner.artists.borrow();
            let shown = inner.shown.borrow();
            shown
                .get(inner.artist_selection.selected() as usize)
                .map(|shown| {
                    let artist_queue = Rc::new(shown.queue_request(&artists));
                    inner.artist_queue.replace(Some(artist_queue.clone()));
                    let items: Vec<glib::BoxedAnyObject> = shown
                        .albums(&artists)
                        .map(|album| {
                            glib::BoxedAnyObject::new(AlbumSectionItem {
                                album: album.clone(),
                                artist_queue: artist_queue.clone(),
                            })
                        })
                        .collect();
                    let subtitle = artist_subtitle(shown, &artists);
                    (artists[shown.artist].name.clone(), subtitle, items)
                })
        };
        let store = &inner.album_store;
        match shown_content {
            None => {
                inner.artist_queue.replace(None);
                store.remove_all();
                inner.detail.set_visible_child_name(EMPTY_PAGE);
            }
            Some((name, subtitle, items)) => {
                inner.header_title.set_text(&name);
                inner.header_subtitle.set_text(&subtitle);
                store.splice(0, store.n_items(), &items);
                inner.detail.set_visible_child_name(ARTIST_PAGE);
                inner.album_scroller.vadjustment().set_value(0.0);
            }
        }
        self.fill_songs(RowSetUpdate::Replace);
        if let Some(refresh) = inner.summary_refresh.get() {
            refresh();
        }
    }

    /// Bring the albums holding `track_ids` up to date in place, after
    /// changes that keep every track in its album: the selected artist's
    /// sections that changed rebind, and nothing else moves.
    pub(crate) fn update_tracks(&self, track_ids: &[TrackId]) {
        if !self.has_current_grouping() {
            return;
        }
        let (new_tracks, library_root) = {
            let runtime = self.inner.runtime.borrow();
            let new_tracks: HashMap<TrackId, AlbumTrackViewModel> = track_ids
                .iter()
                .filter_map(|track_id| {
                    runtime
                        .library_track(*track_id)
                        .map(|track| (*track_id, album_track(track)))
                })
                .collect();
            (
                new_tracks,
                runtime.settings().library_path().map(ToOwned::to_owned),
            )
        };
        if new_tracks.is_empty() {
            return;
        }
        let selected_artist = self
            .inner
            .shown
            .borrow()
            .get(self.inner.artist_selection.selected() as usize)
            .map(|shown| shown.artist);
        let mut selected_artist_updates = Vec::new();
        for (index, artist) in self.inner.artists.borrow_mut().iter_mut().enumerate() {
            let updated =
                replace_tracks_in_albums(&mut artist.albums, &new_tracks, library_root.as_deref());
            if Some(index) == selected_artist {
                selected_artist_updates = updated;
            }
        }
        if !selected_artist_updates.is_empty() {
            self.rebind_albums(&selected_artist_updates);
            self.fill_songs(RowSetUpdate::Reconcile);
        }
    }

    /// Rebind the sections of the selected artist's albums at `updated`,
    /// their indices among the artist's albums, to the albums as they now
    /// are, keeping the scroll position.
    fn rebind_albums(&self, updated: &[usize]) {
        let inner = &self.inner;
        let artists = inner.artists.borrow();
        let shown = inner.shown.borrow();
        let Some(shown) = shown.get(inner.artist_selection.selected() as usize) else {
            return;
        };
        // An update can reorder an album's tracks, and so the queue every
        // section plays its tracks in: then they all rebind to the new one.
        let artist_queue = shown.queue_request(&artists);
        let reordered = inner
            .artist_queue
            .borrow()
            .as_ref()
            .is_none_or(|queue| queue.ordered_track_ids != artist_queue.ordered_track_ids);
        let artist_queue = Rc::new(artist_queue);
        inner.artist_queue.replace(Some(artist_queue.clone()));
        let albums = &artists[shown.artist].albums;
        for (position, album_index) in shown.albums.iter().enumerate() {
            if reordered || updated.contains(album_index) {
                let item = glib::BoxedAnyObject::new(AlbumSectionItem {
                    album: albums[*album_index].clone(),
                    artist_queue: artist_queue.clone(),
                });
                inner.album_store.splice(position as u32, 1, &[item]);
            }
        }
        inner
            .header_subtitle
            .set_text(&artist_subtitle(shown, &artists));
    }

    /// Show the artwork of `track_id`'s files anew, which changed.
    pub(crate) fn refresh_track_artwork(&self, track_id: TrackId) {
        if !self.has_current_grouping() {
            return;
        }
        let holds_track =
            |tracks: &[AlbumTrackViewModel]| tracks.iter().any(|track| track.id == track_id);
        self.inner.sections.for_each_live(|_, section| {
            if section.shows_album_with(holds_track) {
                section.reload_artwork();
            }
        });
        // Their thumbnails rebind: the same items, so the selection stays.
        let positions: Vec<u32> = {
            let artists = self.inner.artists.borrow();
            self.inner
                .shown
                .borrow()
                .iter()
                .enumerate()
                .filter(|(_, shown)| {
                    shown
                        .albums(&artists)
                        .any(|album| holds_track(&album.tracks))
                })
                .map(|(position, _)| position as u32)
                .collect()
        };
        for position in positions {
            self.inner.artist_store.items_changed(position, 1, 1);
        }
    }

    pub(crate) fn set_playing_track_id(&self, playing_track_id: Option<TrackId>) {
        if self.inner.playing_track_id.replace(playing_track_id) == playing_track_id {
            return;
        }
        self.inner
            .sections
            .for_each_live(|_, section| section.set_playing_track_id(playing_track_id));
        self.inner.songs.set_playing_track_id(playing_track_id);
    }

    /// The tracks the view shows under the current search: the selected
    /// artist's, or every listed artist's while none is selected.
    pub(crate) fn summary(&self) -> TrackSummary {
        let runtime = self.inner.runtime.borrow();
        let artists = self.inner.artists.borrow();
        let shown = self.inner.shown.borrow();
        let summed = match shown.get(self.inner.artist_selection.selected() as usize) {
            Some(selected) => std::slice::from_ref(selected),
            None => shown.as_slice(),
        };
        TrackSummary::of_tracks(
            summed
                .iter()
                .flat_map(|shown| shown.track_ids(&artists))
                .filter_map(|track_id| runtime.library_track(track_id)),
        )
    }

    /// Install what recomputes the status pill's summary, which the view
    /// calls when the selected artist changes. Call once.
    pub(crate) fn set_summary_refresh(&self, refresh: VisibleSummaryRefreshCallback) {
        assert!(
            self.inner.summary_refresh.set(refresh).is_ok(),
            "the Artists view refreshes one summary"
        );
    }

    /// The selected artist's side of the view, right of the artist list,
    /// which the status pill centres on.
    pub(crate) fn detail(&self) -> &gtk::Stack {
        &self.inner.detail
    }

    /// What Play starts with nothing loaded: the selected artist, in the
    /// order their songs table lists them when it shows, or the first
    /// artist listed.
    pub(crate) fn first_queue_request(&self) -> Option<PlaybackQueueRequest> {
        let selected = self.inner.artist_selection.selected();
        let selected_queue = self.artist_queue(selected);
        if selected_queue.is_some()
            && let Some(songs) = self.shown_table()
        {
            return Some(PlaybackQueueRequest {
                source: PlaybackQueueSource::Artist,
                ordered_track_ids: songs.ordered_track_ids(),
            });
        }
        selected_queue.or_else(|| self.artist_queue(0))
    }

    /// Select the artist holding `track_id` and bring its album into view.
    /// Returns `false` when no listed artist holds it.
    pub(crate) fn reveal_track(&self, track_id: TrackId) -> bool {
        self.activate();
        let found = {
            let artists = self.inner.artists.borrow();
            self.inner
                .shown
                .borrow()
                .iter()
                .enumerate()
                .find_map(|(position, shown)| {
                    shown
                        .albums(&artists)
                        .position(|album| album.tracks.iter().any(|track| track.id == track_id))
                        .map(|album_position| (position as u32, album_position as u32))
                })
        };
        let Some((artist_position, album_position)) = found else {
            return false;
        };
        if self.inner.artist_selection.selected() != artist_position {
            self.inner.artist_selection.set_selected(artist_position);
        }
        self.inner
            .artist_list
            .scroll_to(artist_position, gtk::ListScrollFlags::NONE, None);
        match self.shown_table() {
            Some(songs) => {
                songs.reveal_track(track_id);
            }
            None => {
                self.inner
                    .album_list
                    .scroll_to(album_position, gtk::ListScrollFlags::NONE, None)
            }
        }
        true
    }

    fn install_layout_triggers(&self) {
        let scroller = &self.inner.album_scroller;
        for adjustment in [scroller.hadjustment(), scroller.vadjustment()] {
            let view = self.downgrade();
            adjustment.connect_changed(move |_| {
                if let Some(view) = upgrade(&view) {
                    view.queue_layout_sync();
                }
            });
        }
        let view = self.downgrade();
        scroller.connect_map(move |_| {
            if let Some(view) = upgrade(&view) {
                view.queue_layout_sync();
            }
        });
    }

    /// Lay the sections out for the album list's width at the next frame,
    /// once however many triggers fire before it: the adjustments signal
    /// from inside the list's allocation, where rows must not change.
    fn queue_layout_sync(&self) {
        if self.inner.layout_sync_queued.replace(true) {
            return;
        }
        let view = self.downgrade();
        self.inner
            .album_scroller
            .add_tick_callback(move |scroller, _clock| {
                if let Some(view) = upgrade(&view) {
                    view.inner.layout_sync_queued.set(false);
                    view.set_columns(columns_for_width(scroller.width()));
                }
                glib::ControlFlow::Break
            });
    }

    fn set_columns(&self, columns: usize) {
        if self.inner.columns.replace(columns) == columns {
            return;
        }
        self.inner
            .sections
            .for_each_live(|_, section| section.set_columns(columns));
    }

    fn artist_row_factory(&self) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        let view = self.downgrade();
        factory.connect_setup(move |_, item| {
            let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            row.add_css_class("artist-row");
            let thumbnail = gtk::Image::new();
            thumbnail.add_css_class("artist-thumbnail");
            thumbnail.set_pixel_size(ARTIST_THUMBNAIL_SIZE);
            thumbnail.set_overflow(gtk::Overflow::Hidden);
            row.append(&thumbnail);
            let name = gtk::Label::new(None);
            name.set_xalign(0.0);
            name.set_hexpand(true);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            row.append(&name);

            // Right-click: the Play / Shuffle / Play Next / Add to Queue
            // menu of the artist under the pointer.
            let context_click = gtk::GestureClick::new();
            context_click.set_button(gdk::BUTTON_SECONDARY);
            let list_item_for_menu = list_item.downgrade();
            let view_for_menu = view.clone();
            context_click.connect_pressed(move |gesture, _, x, y| {
                let (Some(anchor), Some(view), Some(list_item)) = (
                    gesture.widget(),
                    upgrade(&view_for_menu),
                    list_item_for_menu.upgrade(),
                ) else {
                    return;
                };
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let position = list_item.position();
                let view_for_queue = view.downgrade();
                view.inner.list_player.popup_menu(
                    &anchor,
                    x,
                    y,
                    Rc::new(move || upgrade(&view_for_queue)?.artist_queue(position)),
                );
            });
            row.add_controller(context_click);
            list_item.set_child(Some(&row));
        });
        let loader = self.inner.artwork_loader.clone();
        factory.connect_bind(move |_, item| {
            let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let Some((thumbnail, name)) = artist_row_widgets(list_item) else {
                return;
            };
            let Some(row_object) = list_item.item().and_downcast::<glib::BoxedAnyObject>() else {
                return;
            };
            let source = {
                let row = row_object.borrow::<ArtistRow>();
                name.set_text(&row.name);
                row.artwork_source.clone()
            };
            bind_thumbnail(&loader, list_item, &row_object, &thumbnail, source);
        });
        factory
    }

    fn album_section_factory(&self, services: SectionServices) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        let sections = self.inner.sections.clone();
        factory.connect_setup(move |_, item| {
            let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            // Focus goes to the tracks; the section itself is no stop.
            list_item.set_activatable(false);
            list_item.set_selectable(false);
            list_item.set_focusable(false);
            let section = ArtistAlbumSection::new(&services);
            sections.push(SectionBinding {
                section: section.downgrade(),
            });
            list_item.set_child(Some(&section));
        });
        let view = self.downgrade();
        factory.connect_bind(move |_, item| {
            let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let (Some(view), Some(section), Some(row_object)) = (
                upgrade(&view),
                list_item.child().and_downcast::<ArtistAlbumSection>(),
                list_item.item().and_downcast::<glib::BoxedAnyObject>(),
            ) else {
                return;
            };
            section.bind(
                &row_object.borrow::<AlbumSectionItem>(),
                view.inner.columns.get(),
                view.inner.playing_track_id.get(),
            );
        });
        factory
    }
}

fn upgrade(view: &Weak<Inner>) -> Option<ArtistsView> {
    Some(ArtistsView {
        inner: view.upgrade()?,
    })
}

/// How many columns the album sections lay their tracks out in, for an
/// album list `width` wide: two when both fit, else one.
fn columns_for_width(width: i32) -> usize {
    if width >= TWO_COLUMN_MIN_WIDTH { 2 } else { 1 }
}

fn artist_row(artist: &ArtistViewModel) -> ArtistRow {
    // The cover of the artist's latest dated album, else of their first.
    let album = artist
        .albums
        .iter()
        .rev()
        .find(|album| album.year.is_some())
        .or_else(|| artist.albums.first());
    ArtistRow {
        name: artist.name.clone(),
        artwork_source: album.and_then(|album| album.artwork_source.clone()),
    }
}

/// "3 albums, 36 songs, 2 hours" for the albums `shown` of an artist.
fn artist_subtitle(shown: &ShownArtist, artists: &[ArtistViewModel]) -> String {
    let (track_count, duration_seconds) = shown
        .albums(artists)
        .flat_map(|album| &album.tracks)
        .fold((0, 0), |(count, duration), track| {
            (count + 1, duration + track.duration_seconds)
        });
    phrase_list(&[
        albums_text(shown.albums.len()),
        songs_text(track_count),
        duration_text(duration_seconds),
    ])
}

fn albums_text(album_count: usize) -> String {
    tr_format!(
        npgettext(
            "count of albums",
            "{count} album",
            "{count} albums",
            plural_count(album_count)
        ),
        count = grouped(album_count as u64)
    )
}

/// The pinned header above the selected artist's albums: their name, Play
/// and Shuffle, and what their albums hold.
fn build_artist_header() -> (gtk::Box, gtk::Label, gtk::Label, gtk::Button, gtk::Button) {
    let header = gtk::Box::new(gtk::Orientation::Vertical, 0);
    header.add_css_class("playlists-header");
    header.add_css_class("artist-header");
    header.set_height_request(ARTIST_HEADER_HEIGHT);
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_vexpand(true);
    text.set_valign(gtk::Align::Center);
    header.append(&text);
    let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let title = gtk::Label::new(None);
    title.add_css_class("playlists-header-title");
    title.set_xalign(0.0);
    title.set_ellipsize(gtk::pango::EllipsizeMode::End);
    title_row.append(&title);
    let play_button = header_icon_button(
        "media-playback-start-symbolic",
        &sustain_i18n::pgettext("playback control", "Play"),
    );
    title_row.append(&play_button);
    let shuffle_button = header_icon_button(
        "media-playlist-shuffle-symbolic",
        &sustain_i18n::pgettext("playback control", "Shuffle"),
    );
    title_row.append(&shuffle_button);
    text.append(&title_row);
    let subtitle = gtk::Label::new(None);
    subtitle.add_css_class("playlists-header-subtitle");
    subtitle.set_xalign(0.0);
    subtitle.set_ellipsize(gtk::pango::EllipsizeMode::End);
    text.append(&subtitle);
    (header, title, subtitle, play_button, shuffle_button)
}

fn artist_row_widgets(list_item: &gtk::ListItem) -> Option<(gtk::Image, gtk::Label)> {
    let row = list_item.child()?;
    let thumbnail = row.first_child()?.downcast::<gtk::Image>().ok()?;
    let name = thumbnail.next_sibling()?.downcast::<gtk::Label>().ok()?;
    Some((thumbnail, name))
}

/// Show the cover `source` names in `thumbnail`, at once when the loader
/// holds it, else once loaded if the row still shows `row_object` then.
fn bind_thumbnail(
    loader: &ArtworkLoader,
    list_item: &gtk::ListItem,
    row_object: &glib::BoxedAnyObject,
    thumbnail: &gtk::Image,
    source: Option<ArtworkSource>,
) {
    let cached = source.as_ref().and_then(|source| loader.cached(source));
    if let Some(decoded) = cached {
        show_thumbnail(thumbnail, decoded.tile_texture);
        return;
    }
    show_thumbnail(thumbnail, None);
    let Some(source) = source else {
        return;
    };
    let list_item = list_item.downgrade();
    let row_object = row_object.downgrade();
    loader.request(
        source,
        Box::new(move |decoded| {
            let (Some(list_item), Some(row_object)) = (list_item.upgrade(), row_object.upgrade())
            else {
                return;
            };
            if list_item.item().as_ref() != Some(row_object.upcast_ref()) {
                return;
            }
            if let Some((thumbnail, _)) = artist_row_widgets(&list_item) {
                show_thumbnail(&thumbnail, decoded.tile_texture);
            }
        }),
    );
}

fn show_thumbnail(thumbnail: &gtk::Image, texture: Option<gdk::Texture>) {
    match texture {
        Some(texture) => {
            thumbnail.set_paintable(Some(&texture));
            thumbnail.add_css_class("has-artwork");
        }
        None => {
            thumbnail.set_icon_name(Some(ARTIST_PLACEHOLDER_ICON));
            thumbnail.remove_css_class("has-artwork");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use gtk::prelude::*;

    use super::{TWO_COLUMN_MIN_WIDTH, TrackTable, columns_for_width};

    #[test]
    fn tracks_split_over_two_columns_only_where_both_fit() {
        assert_eq!(columns_for_width(TWO_COLUMN_MIN_WIDTH - 1), 1);
        assert_eq!(columns_for_width(TWO_COLUMN_MIN_WIDTH), 2);
    }

    /// An Artists view over `tracks`, in a window of its own, with the
    /// table it shows the selected artist's songs in.
    fn artists_view(
        tracks: Vec<sustain_app_runtime::Track>,
    ) -> (super::ArtistsView, gtk::Window, TrackTable) {
        let runtime = crate::test_support::runtime_with_tracks(tracks);
        let window = gtk::Window::new();
        let songs = crate::track_table::build_track_table(Vec::new(), None, None, None, None, None);
        let songs_carousel = crate::carousel::Carousel::new(
            &songs,
            runtime.clone(),
            crate::test_support::artwork_loader(),
            crate::test_support::album_menu(runtime.clone()),
        );
        let view = super::ArtistsView::new(
            runtime.clone(),
            std::rc::Rc::new(crate::command_controller::UiCommandController::new(runtime)),
            std::rc::Rc::new(|| {}),
            crate::track_context::TrackRowContextMenu::new(
                crate::track_context::TrackContextActionSet::new(Vec::new()),
                window.clone(),
                crate::track_context::TrackContextInvocationState::default(),
            ),
            std::rc::Rc::new(|_, _| {}),
            crate::test_support::artwork_loader(),
            songs_carousel,
            None,
        );
        (view, window, songs)
    }

    /// The status pill sums the selected artist's tracks, and every listed
    /// artist's while none is selected; selecting an artist refreshes it
    /// (#480).
    #[test]
    fn the_summary_is_the_selected_artist_s() {
        crate::test_support::with_gtk(|| {
            let tracks = [(1, "Air"), (2, "Air"), (3, "Muse")]
                .into_iter()
                .map(|(id, artist)| {
                    let mut track = crate::test_support::track(id, &format!("Song {id}"));
                    track.metadata.artist = Some(artist.to_owned());
                    track
                })
                .collect();
            let (view, window, _) = artists_view(tracks);
            let refreshes = std::rc::Rc::new(Cell::new(0));
            {
                let refreshes = refreshes.clone();
                view.set_summary_refresh(std::rc::Rc::new(move || {
                    refreshes.set(refreshes.get() + 1);
                }));
            }
            view.set_shown(true);
            assert_eq!(view.summary().track_count, 3, "every artist, none selected");

            let before = refreshes.get();
            view.inner.artist_selection.set_selected(0);
            assert!(
                refreshes.get() > before,
                "a selection refreshes the summary"
            );
            assert_eq!(view.summary().track_count, 2, "Air's two songs");

            view.inner.artist_selection.set_selected(1);
            assert_eq!(view.summary().track_count, 1, "Muse's one song");
            window.destroy();
        });
    }

    /// Shown as a list, the artist page holds a table of the selected
    /// artist's songs, in their albums' order, following the selection.
    #[test]
    fn a_list_shows_the_selected_artist_s_songs_in_album_order() {
        crate::test_support::with_gtk(|| {
            let tracks = [
                (1, "Air", "Talkie Walkie", 2004, 2),
                (2, "Air", "Moon Safari", 1998, 1),
                (3, "Air", "Talkie Walkie", 2004, 1),
                (4, "Muse", "Absolution", 2003, 1),
            ]
            .into_iter()
            .map(|(id, artist, album, year, number)| {
                let mut track = crate::test_support::track(id, &format!("Song {id}"));
                track.metadata.artist = Some(artist.to_owned());
                track.metadata.album = Some(album.to_owned());
                track.metadata.year = Some(year);
                track.metadata.track_number = Some(number);
                track
            })
            .collect();
            let (view, window, songs) = artists_view(tracks);
            let id = |id| sustain_app_runtime::TrackId::new(id).expect("positive id");
            view.set_shown(true);
            view.inner.artist_selection.set_selected(0);
            assert!(
                view.shown_table().is_none(),
                "albums until a list is chosen"
            );

            view.show_as(sustain_app_runtime::ViewAs::List);
            assert!(view.shown_table().is_some());
            // The oldest album first, each in its track order.
            assert_eq!(songs.ordered_track_ids(), [id(2), id(3), id(1)]);

            view.inner.artist_selection.set_selected(1);
            assert_eq!(songs.ordered_track_ids(), [id(4)]);

            view.show_as(sustain_app_runtime::ViewAs::Albums);
            assert!(view.shown_table().is_none());
            window.destroy();
        });
    }

    /// A regroup that moves the selected artist's place keeps that artist
    /// selected, not whoever now holds the place.
    #[test]
    fn a_library_change_keeps_the_selected_artist_selected() {
        crate::test_support::with_gtk(|| {
            let root = std::env::temp_dir()
                .join(format!("sustain-ui-artists-regroup-{}", std::process::id()));
            let tracks = ["ABBA", "Air", "Muse"]
                .into_iter()
                .zip(1..)
                .map(|(artist, id)| {
                    let mut track = crate::test_support::track(id, artist);
                    track.metadata.artist = Some(artist.to_owned());
                    track
                })
                .collect();
            let runtime = crate::test_support::playable_runtime_with_tracks(&root, tracks);
            let window = gtk::Window::new();
            let view = super::ArtistsView::new(
                runtime.clone(),
                std::rc::Rc::new(crate::command_controller::UiCommandController::new(
                    runtime.clone(),
                )),
                std::rc::Rc::new(|| {}),
                crate::track_context::TrackRowContextMenu::new(
                    crate::track_context::TrackContextActionSet::new(Vec::new()),
                    window.clone(),
                    crate::track_context::TrackContextInvocationState::default(),
                ),
                std::rc::Rc::new(|_, _| {}),
                crate::test_support::artwork_loader(),
                crate::carousel::Carousel::new(
                    &crate::track_table::build_track_table(
                        Vec::new(),
                        None,
                        None,
                        None,
                        None,
                        None,
                    ),
                    runtime.clone(),
                    crate::test_support::artwork_loader(),
                    crate::test_support::album_menu(runtime.clone()),
                ),
                None,
            );
            let selected_name = || {
                let key = view.selected_artist_key()?;
                let artists = view.inner.artists.borrow();
                let artist = artists.iter().find(|artist| artist.key == key)?;
                Some(artist.name.clone())
            };
            view.set_shown(true);
            view.inner.artist_selection.set_selected(2);
            assert_eq!(selected_name().as_deref(), Some("Muse"));

            runtime
                .borrow_mut()
                .handle_command(
                    sustain_app_runtime::ApplicationCommand::RemoveTracksFromLibrary {
                        track_ids: vec![sustain_app_runtime::TrackId::new(1).expect("positive id")],
                    },
                )
                .expect("the track leaves the library");
            view.replace_tracks();

            assert_eq!(selected_name().as_deref(), Some("Muse"));
            window.destroy();
            std::fs::remove_dir_all(&root).expect("the library folder is removed");
        });
    }
}
