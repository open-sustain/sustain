// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

use gtk::prelude::*;
use gtk::{gdk, glib};

use super::{
    APP_ID, MINI_PLAYER_HEIGHT, NOW_PLAYING_ICON_SIZE, NOW_PLAYING_SIDE_WIDTH, SharedRuntime,
    TITLEBAR_HEIGHT,
    artwork_color::ArtworkPalette,
    artwork_loader::{ArtworkLoader, ArtworkSource, DecodedArtwork},
    command_controller::SharedCommandController,
    shuffle_icon::ShuffleShineIcon,
};
use model::{
    artist_album_text, item_title, playback_position, progress_fraction, remaining_time_text,
    time_text,
};
use progress_hit_area::ProgressHitArea;
use sustain_app_runtime::{
    ApplicationCommand, NotificationCategory, NotificationId, NotificationSeverity, NowPlaying,
    NowPlayingItem, PlayableId, PlaybackCommand, RepeatMode, ShuffleMode, Track, TrackId,
};
use sustain_i18n::{gettext, pgettext};

mod color_fill;
mod lyrics_overlay;
mod marquee;
mod model;
mod progress_hit_area;
mod waveform_bars;

use color_fill::ColorFill;
use lyrics_overlay::LyricsOverlayFace;
use marquee::{MarqueeLabel, MarqueeOverflow};

/// CSS class added to the artwork box while it sits in the missing
/// state and is therefore clickable. Lets the stylesheet shift the
/// cursor and apply a hover tint without the now-playing module
/// reaching for runtime cursor APIs.
const ARTWORK_CLICKABLE_CLASS: &str = "now-playing-artwork-clickable";

const ARTWORK_INNER_STACK_PRESENT: &str = "present";
const ARTWORK_INNER_STACK_MISSING: &str = "missing";
const ARTWORK_INNER_STACK_FETCHING: &str = "fetching";
/// Sustain's own icon, shown while nothing is loaded.
const ARTWORK_INNER_STACK_IDLE: &str = "idle";

/// In the mini player, the gap between the line of the times and the
/// artist, and the waveform under it.
const MINI_PLAYER_BOTTOM_LINE_GAP: i32 = 9;

/// Icon shown in the inner stack's "missing" page. Standard freedesktop
/// symbolic icon name; falls back gracefully on systems with a
/// different theme.
const ARTWORK_MISSING_ICON_NAME: &str = "image-missing-symbolic";

#[derive(Clone)]
pub(crate) struct NowPlayingView {
    runtime: SharedRuntime,
    area: gtk::Box,
    /// Everything the tile shows. The top bar's `area` holds it, except
    /// while the mini player borrows it.
    stack: gtk::Stack,
    /// Above the title, the row the mini player puts the transport
    /// controls in, between shuffle and repeat; empty and hidden in the
    /// top bar.
    transport_slot: gtk::Box,
    /// The shuffle and repeat columns, each its button above its time in
    /// the top bar, only the time in the mini player.
    side_columns: [gtk::Box; 2],
    /// Between the side columns: the transport row, then the title and
    /// artist lines.
    center: gtk::Box,
    /// The title and artist lines.
    metadata: gtk::Box,
    /// Makes the times as high as the artist line while the mini player
    /// shows them beside it, so the three stand level.
    mini_player_bottom_line: gtk::SizeGroup,
    /// Whether the mini player holds the tile.
    in_mini_player: Rc<Cell<bool>>,
    /// Whether anything is loaded to play, as of the last refresh.
    loaded: Rc<Cell<bool>>,
    title: MarqueeLabel,
    artist_album: MarqueeLabel,
    elapsed: gtk::Label,
    remaining: gtk::Label,
    hit_area: ProgressHitArea,
    shuffle_icon: ShuffleShineIcon,
    shuffle_button: gtk::Button,
    repeat_icon: gtk::Image,
    repeat_button: gtk::Button,
    artwork_box: gtk::Overlay,
    /// Inner stack of three pages — `present` (the artwork itself),
    /// `missing` (the click-to-fetch icon), `fetching` (the spinner).
    /// Switching pages keeps the tile geometry stable even while the
    /// content swaps in and out.
    artwork_inner_stack: gtk::Stack,
    artwork_image: gtk::Image,
    artwork_missing_icon: gtk::Image,
    artwork_idle_icon: gtk::Image,
    lyrics_chip: gtk::Button,
    artwork_loader: ArtworkLoader,
    /// Last absolute path passed to the artwork loader, used to avoid
    /// re-issuing a request when `refresh()` runs on the same track
    /// (the playback poll triggers `refresh()` every second).
    artwork_path: Rc<RefCell<Option<PathBuf>>>,
    prefetched_artwork_path: Rc<RefCell<Option<PathBuf>>>,
    /// Monotonic counter bumped on every track change. Callbacks queued
    /// against the loader capture the value they were issued with and
    /// drop themselves if the track has changed since, so a slow decode
    /// for a previous track never paints over the current one.
    artwork_generation: Rc<Cell<u64>>,
    /// The artwork's dominant color behind a cover that does not fill
    /// the tile; without one, the tile's own neutral tint shows.
    artwork_fill: ColorFill,
    /// Track for which a remote artwork fetch is currently in flight.
    /// Used to show the spinner on the right tile (even across track
    /// switches mid-fetch) and to make additional clicks during the
    /// fetch idempotent.
    pending_fetch_track_id: Rc<Cell<Option<TrackId>>>,
    /// Id of the persistent notification that mirrors the in-flight
    /// fetch in the status bar's notification lane. Stored here so
    /// `notify_artwork_fetch_complete` can dismiss the exact entry it
    /// owns once the result arrives.
    pending_fetch_notification_id: Rc<Cell<Option<NotificationId>>>,
    duration: Rc<Cell<Duration>>,
    /// The track whose waveform the progress shows, or `None` when it
    /// shows the progress bar for want of a waveform to load: no track,
    /// or the waveform turned off in the Views settings.
    waveform_track: Rc<Cell<Option<TrackId>>>,
}

const EMPTY_STACK_NAME: &str = "no-track";
const LOADED_STACK_NAME: &str = "loaded";
const EMPTY_STATE_ICON_SIZE: i32 = 48;
/// Per-line scroll speeds in pixels per frame. The title and the
/// artist/album line scroll at deliberately different rates (issue #116)
/// so two overflowing lines never crawl in lockstep — that lockstep reads
/// as one rigid block sliding, whereas independent rates give the pair a
/// looser, layered motion. The title (the dominant line) keeps the
/// original pace; the secondary line trails slightly slower.
const MARQUEE_SPEED_TITLE: f64 = 0.75;
const MARQUEE_SPEED_ARTIST: f64 = 0.55;
const MARQUEE_VIEWPORT_WIDTH: i32 = 400;
/// Reduced title-viewport cap used while the LCD chips share the title's
/// line. The chips sit inline immediately after the title, so the title
/// gives up width to keep the combined row from overflowing into the
/// shuffle/repeat side controls; longer titles scroll within this width.
/// Restored to [`MARQUEE_VIEWPORT_WIDTH`] when the track has no chips.
const MARQUEE_TITLE_CHIP_WIDTH: i32 = 240;
/// Gap, in pixels, between the title and the inline LCD chip strip.
const MARQUEE_CHIP_GAP: i32 = 6;

impl NowPlayingView {
    pub(crate) fn new(
        runtime: SharedRuntime,
        command_controller: SharedCommandController,
        artwork_loader: ArtworkLoader,
    ) -> Self {
        let area = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        area.add_css_class("now-playing-area");
        // The title bar sets its width.
        area.set_height_request(TITLEBAR_HEIGHT);
        area.set_hexpand(false);
        area.set_valign(gtk::Align::Fill);

        let artwork_box = gtk::Overlay::new();
        artwork_box.add_css_class("now-playing-artwork");
        artwork_box.set_overflow(gtk::Overflow::Hidden);
        // Pin the tile to its square `size_request`: never claim extra
        // space on either axis (so the horizontal `loaded_view` doesn't
        // widen it past the square) and centre it vertically rather than
        // filling the bar's height. Same square enforcement the queue
        // rows use.
        artwork_box.set_hexpand(false);
        artwork_box.set_vexpand(false);
        artwork_box.set_valign(gtk::Align::Center);

        // `set_artwork_side` pins the tile, the image and the missing icon
        // to their square. Pinning the image keeps a non-square cover
        // letterboxed inside the tile instead of stretching the container's
        // aspect — the same square enforcement the queue rows use.
        let artwork_image = gtk::Image::new();
        artwork_image.set_hexpand(false);
        artwork_image.set_vexpand(false);
        artwork_image.set_halign(gtk::Align::Fill);
        artwork_image.set_valign(gtk::Align::Fill);

        let artwork_missing_icon = gtk::Image::from_icon_name(ARTWORK_MISSING_ICON_NAME);
        artwork_missing_icon.add_css_class("now-playing-artwork-missing-icon");
        artwork_missing_icon.set_halign(gtk::Align::Center);
        artwork_missing_icon.set_valign(gtk::Align::Center);

        let artwork_idle_icon = gtk::Image::from_icon_name(APP_ID);
        artwork_idle_icon.set_halign(gtk::Align::Center);
        artwork_idle_icon.set_valign(gtk::Align::Center);

        let artwork_spinner = crate::spinner::activity_spinner(16);
        artwork_spinner.set_halign(gtk::Align::Center);
        artwork_spinner.set_valign(gtk::Align::Center);

        let artwork_inner_stack = gtk::Stack::new();
        // Fill the square tile via alignment, never via expand — an
        // expanding child would propagate up and stretch the tile wider
        // than tall inside the horizontal now-playing row.
        artwork_inner_stack.set_hexpand(false);
        artwork_inner_stack.set_vexpand(false);
        artwork_inner_stack.add_named(&artwork_image, Some(ARTWORK_INNER_STACK_PRESENT));
        artwork_inner_stack.add_named(&artwork_missing_icon, Some(ARTWORK_INNER_STACK_MISSING));
        artwork_inner_stack.add_named(&artwork_spinner, Some(ARTWORK_INNER_STACK_FETCHING));
        artwork_inner_stack.add_named(&artwork_idle_icon, Some(ARTWORK_INNER_STACK_IDLE));
        // The first refresh picks the page, and with it the tile's chrome.
        let artwork_fill = ColorFill::new();
        artwork_box.set_child(Some(&artwork_fill));
        artwork_box.add_overlay(&artwork_inner_stack);

        let artwork_path: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
        let prefetched_artwork_path: Rc<RefCell<Option<PathBuf>>> = Rc::new(RefCell::new(None));
        let pending_fetch_track_id: Rc<Cell<Option<TrackId>>> = Rc::new(Cell::new(None));
        let pending_fetch_notification_id: Rc<Cell<Option<NotificationId>>> =
            Rc::new(Cell::new(None));

        let details = gtk::Box::new(gtk::Orientation::Vertical, 0);
        details.set_hexpand(true);
        details.set_vexpand(true);

        let title = MarqueeLabel::new(
            "now-playing-title",
            MARQUEE_SPEED_TITLE,
            MARQUEE_VIEWPORT_WIDTH,
        );
        let artist_album = MarqueeLabel::new(
            "now-playing-artist",
            MARQUEE_SPEED_ARTIST,
            MARQUEE_VIEWPORT_WIDTH,
        );

        // Vintage-LCD readout chip that sits inline after the title. This
        // is where the lyrics affordance lives now — moved off the artwork
        // cover, which was cramped and visually noisy. Shown only when the
        // track has lyrics; while shown, the title truncates instead of
        // scrolling so the chip stays pinned to its trailing edge.
        let lyrics_chip = gtk::Button::with_label(&gettext("Lyrics"));
        lyrics_chip.add_css_class("now-playing-lcd-chip");
        lyrics_chip.set_tooltip_text(Some(&gettext("Show lyrics")));
        lyrics_chip.set_cursor_from_name(Some("pointer"));
        lyrics_chip.set_valign(gtk::Align::Center);
        lyrics_chip.set_visible(false);

        let metadata = metadata_box(&title, &artist_album, &lyrics_chip);

        let elapsed = time_label();
        let remaining = time_label();

        let shuffle_icon =
            ShuffleShineIcon::new("media-playlist-shuffle-symbolic", NOW_PLAYING_ICON_SIZE);
        let (shuffle_widget, shuffle_button) = side_status_chrome(
            &shuffle_icon,
            &pgettext("playback control", "Shuffle"),
            &elapsed,
        );

        let repeat_icon = gtk::Image::from_icon_name(REPEAT_ICON);
        repeat_icon.add_css_class("now-playing-side-icon");
        repeat_icon.set_pixel_size(NOW_PLAYING_ICON_SIZE);
        repeat_icon.set_halign(gtk::Align::Center);
        let (repeat_widget, repeat_button) = side_status_chrome(
            &repeat_icon,
            &pgettext("playback control", "Repeat"),
            &remaining,
        );

        let detail_content = gtk::CenterBox::new();
        detail_content.set_hexpand(true);
        detail_content.set_vexpand(true);
        detail_content.set_valign(gtk::Align::Fill);
        detail_content.set_start_widget(Some(&shuffle_widget));
        let transport_slot = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        transport_slot.set_halign(gtk::Align::Center);
        transport_slot.set_visible(false);
        let center = gtk::Box::new(gtk::Orientation::Vertical, 0);
        center.set_valign(gtk::Align::Center);
        center.append(&transport_slot);
        center.append(&metadata);
        detail_content.set_center_widget(Some(&center));
        detail_content.set_end_widget(Some(&repeat_widget));

        let duration = Rc::new(Cell::new(Duration::ZERO));
        let hit_area = ProgressHitArea::new(command_controller.clone(), duration.clone());

        details.append(&detail_content);
        details.append(hit_area.widget());

        let loaded_view = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        loaded_view.set_hexpand(true);
        loaded_view.set_vexpand(true);
        loaded_view.append(&artwork_box);
        loaded_view.append(&details);

        let empty_view = empty_state_view();

        let stack = gtk::Stack::new();
        stack.set_hexpand(true);
        stack.set_vexpand(true);
        stack.set_hhomogeneous(true);
        stack.set_vhomogeneous(true);
        stack.add_named(&empty_view, Some(EMPTY_STACK_NAME));
        stack.add_named(&loaded_view, Some(LOADED_STACK_NAME));
        stack.set_visible_child_name(EMPTY_STACK_NAME);
        area.append(&stack);

        // On the stack, which the mini player borrows, rather than the area.
        hit_area.install_hover_visibility_on(&stack);
        install_hover_pause(&stack, &title, &artist_album);

        let view = Self {
            runtime: runtime.clone(),
            area,
            stack,
            transport_slot,
            side_columns: [shuffle_widget, repeat_widget],
            center,
            metadata,
            mini_player_bottom_line: gtk::SizeGroup::new(gtk::SizeGroupMode::Vertical),
            in_mini_player: Rc::new(Cell::new(false)),
            loaded: Rc::new(Cell::new(false)),
            title,
            artist_album,
            elapsed,
            remaining,
            hit_area,
            shuffle_icon,
            shuffle_button,
            repeat_icon,
            repeat_button,
            artwork_box,
            artwork_inner_stack,
            artwork_image,
            artwork_missing_icon,
            artwork_idle_icon,
            lyrics_chip,
            artwork_loader,
            artwork_path,
            prefetched_artwork_path,
            artwork_generation: Rc::new(Cell::new(0)),
            artwork_fill,
            pending_fetch_track_id,
            pending_fetch_notification_id,
            duration,
            waveform_track: Rc::new(Cell::new(None)),
        };
        view.set_artwork_side(TITLEBAR_HEIGHT);
        install_playback_option_controls(&view, command_controller.clone());
        install_artwork_click_handler(&view, command_controller);
        install_lyrics_chip_handler(&view);
        view.refresh(&runtime.borrow().now_playing());
        install_refresh_timer(&view, runtime);
        view
    }

    /// Called by the result consumer when a remote artwork fetch
    /// finishes. Clears the pending-fetch state if this is the track
    /// we were waiting on, dismisses the fetch's progress notification,
    /// and resets the tracked artwork path so the next refresh
    /// re-evaluates from the (now-primed) cache instead of
    /// short-circuiting on "same track, same path". Without that reset
    /// the freshly primed cache entry would never be drawn until
    /// something else caused a track-change refresh.
    /// Run `callback` once the user has moved the playback with the
    /// progress bar.
    pub(crate) fn connect_seeked(&self, callback: Rc<dyn Fn()>) {
        self.hit_area.connect_seeked(callback);
    }

    pub(crate) fn notify_artwork_fetch_complete(&self, track_id: TrackId) {
        if self.pending_fetch_track_id.get() == Some(track_id) {
            self.pending_fetch_track_id.set(None);
        }
        if let Some(id) = self.pending_fetch_notification_id.take() {
            self.runtime.borrow_mut().dismiss_notification(id);
        }
        if self.runtime.borrow().playback_queue_current_track_id()
            == Some(PlayableId::Library(track_id))
        {
            *self.artwork_path.borrow_mut() = None;
        }
    }

    /// Lend the tile to the mini player, laid out for it: a cover as tall
    /// as the window, `transport` above the title, a taller waveform and,
    /// by `app.css`, larger text. Returns the widget the mini player shows.
    pub(crate) fn lend_to_mini_player(&self, transport: &impl IsA<gtk::Widget>) -> gtk::Widget {
        self.area.remove(&self.stack);
        self.in_mini_player.set(true);
        let [shuffle_column, repeat_column] = &self.side_columns;
        shuffle_column.remove(&self.shuffle_button);
        repeat_column.remove(&self.repeat_button);
        self.transport_slot.append(&self.shuffle_button);
        self.transport_slot.append(transport);
        self.transport_slot.append(&self.repeat_button);
        self.transport_slot.set_visible(true);
        for widget in self.bottom_line_widgets() {
            self.mini_player_bottom_line.add_widget(&widget);
        }
        self.set_artwork_side(MINI_PLAYER_HEIGHT);
        self.hit_area
            .set_waveform_height(progress_hit_area::WAVEFORM_HEIGHT * 6 / 5);
        self.stack.add_css_class("mini-player-tile");
        self.refresh(&self.runtime.borrow().now_playing());
        self.stack.clone().upcast()
    }

    /// Take the tile back into the top bar, once the mini player has let
    /// go of it, leaving its transport controls unparented for the top bar.
    pub(crate) fn return_from_mini_player(&self) {
        while let Some(child) = self.transport_slot.first_child() {
            self.transport_slot.remove(&child);
        }
        self.transport_slot.set_visible(false);
        let [shuffle_column, repeat_column] = &self.side_columns;
        shuffle_column.prepend(&self.shuffle_button);
        repeat_column.prepend(&self.repeat_button);
        self.in_mini_player.set(false);
        for widget in self.bottom_line_widgets() {
            self.mini_player_bottom_line.remove_widget(&widget);
        }
        self.set_artwork_side(TITLEBAR_HEIGHT);
        self.hit_area
            .set_waveform_height(progress_hit_area::WAVEFORM_HEIGHT);
        self.stack.remove_css_class("mini-player-tile");
        self.area.append(&self.stack);
        self.refresh(&self.runtime.borrow().now_playing());
    }

    /// The cover tile's side: the top bar's height, or the mini player's.
    fn set_artwork_side(&self, side: i32) {
        self.artwork_box.set_size_request(side, side);
        self.artwork_image.set_pixel_size(side);
        self.artwork_image.set_size_request(side, side);
        self.artwork_missing_icon.set_pixel_size(side / 2);
        // As large in its tile as the top bar's idle icon is in the bar.
        self.artwork_idle_icon
            .set_pixel_size(side * EMPTY_STATE_ICON_SIZE / TITLEBAR_HEIGHT);
    }

    /// The times and the artist line, which the mini player shows level.
    fn bottom_line_widgets(&self) -> [gtk::Widget; 3] {
        [
            self.elapsed.clone().upcast(),
            self.artist_album.widget().clone().upcast(),
            self.remaining.clone().upcast(),
        ]
    }

    /// Places the tile's parts for where it is shown, and for whether
    /// anything is loaded. In the top bar each time sits under its button,
    /// and the title and artist stand centred between them. In the mini
    /// player, where the buttons join the transport row, the times sit at
    /// the bottom corners and the controls and lines rest on that same
    /// line, the artist level with the times, a little above the waveform;
    /// with nothing loaded the controls stand alone, centred in the window.
    fn sync_layout(&self) {
        let loaded = self.loaded.get();
        let in_mini_player = self.in_mini_player.get();
        let valign = if in_mini_player && loaded {
            gtk::Align::End
        } else {
            gtk::Align::Center
        };
        let gap = if in_mini_player && loaded {
            MINI_PLAYER_BOTTOM_LINE_GAP
        } else {
            0
        };
        let [shuffle_column, repeat_column] = &self.side_columns;
        for part in [shuffle_column, &self.center, repeat_column] {
            part.set_valign(valign);
            part.set_margin_bottom(gap);
        }
        let shows_track = loaded || !in_mini_player;
        self.metadata.set_visible(shows_track);
        self.hit_area.widget().set_visible(shows_track);
    }

    pub(crate) fn widget(&self) -> gtk::Box {
        self.area.clone()
    }

    fn sync_artwork(&self, track: Option<&Track>) {
        let new_source = track.and_then(|track| self.artwork_source(track));
        let new_path = new_source.as_ref().map(absolute_path_of);
        let track_id = track.map(|track| track.id);
        let same_track = *self.artwork_path.borrow() == new_path;
        if same_track {
            let Some(source) = new_source else {
                self.apply_decoded_artwork(&DecodedArtwork::default());
                self.apply_artwork_state(track_id, None);
                return;
            };
            // The source path did not change, but the cache entry may have:
            // remote fetches and Song Info edits prime the shared loader under
            // the same key. Re-apply resident artwork, and if a current-track
            // entry was evicted or invalidated, re-request it without treating
            // the track itself as changed.
            self.apply_or_request_artwork(track_id, source, self.artwork_generation.get(), false);
            return;
        }
        *self.artwork_path.borrow_mut() = new_path;

        // Bump the per-track generation so any callback still in flight
        // for the previous track no-ops when it lands. Snapshot the new
        // value into each closure below; without the snapshot the
        // callback would read whatever generation happened to be
        // current at delivery time and apply unconditionally.
        let generation_snapshot = self.artwork_generation.get().wrapping_add(1);
        self.artwork_generation.set(generation_snapshot);

        let Some(source) = new_source else {
            self.apply_decoded_artwork(&DecodedArtwork::default());
            self.apply_artwork_state(track_id, None);
            return;
        };

        self.apply_or_request_artwork(track_id, source, generation_snapshot, true);
    }

    fn apply_or_request_artwork(
        &self,
        track_id: Option<TrackId>,
        source: ArtworkSource,
        generation_snapshot: u64,
        warm_detail: bool,
    ) {
        if warm_detail {
            // Warm the larger detail cover off the main thread. The tile path
            // below only resolves the small texture, but clicking the tile opens
            // the lyrics/artwork overlay, which wants the full-resolution detail.
            // Loading it now means that click is instant and crisp instead of
            // falling back to the upscaled tile; the detail cache is bounded, so
            // this pins at most the current track's cover.
            self.artwork_loader
                .request_detail(source.clone(), Box::new(|_| {}));
        }
        // Synchronous cache hit (in-memory) — apply immediately to
        // avoid a one-tick gap where the previous artwork's color
        // would still be visible. Cold cache requests fall through to
        // the async loader.
        if let Some(decoded) = self.artwork_loader.cached(&source) {
            self.apply_decoded_artwork(&decoded);
            self.apply_artwork_state(track_id, Some(&source));
            return;
        }

        // Show the neutral placeholder while the worker decodes, so a
        // stale dominant color from the previous track doesn't linger
        // in the gap before the new palette arrives.
        self.apply_decoded_artwork(&DecodedArtwork::default());
        self.apply_artwork_state(track_id, Some(&source));

        let view = self.clone();
        let source_for_callback = source.clone();
        let track_id_for_callback = track_id;
        self.artwork_loader.request(
            source,
            Box::new(move |decoded| {
                if view.artwork_generation.get() != generation_snapshot {
                    return;
                }
                view.apply_decoded_artwork(&decoded);
                view.apply_artwork_state(track_id_for_callback, Some(&source_for_callback));
            }),
        );
    }

    /// Pick the inner stack page and clickable affordance based on
    /// what we currently know about the track's artwork. Called both
    /// after the synchronous cache check and after the async loader
    /// callback lands.
    fn apply_artwork_state(&self, track_id: Option<TrackId>, source: Option<&ArtworkSource>) {
        let pending = self.pending_fetch_track_id.get();
        let is_fetching = match (track_id, pending) {
            (Some(track_id), Some(pending)) => track_id == pending,
            _ => false,
        };
        if is_fetching {
            self.set_artwork_inner_page(ARTWORK_INNER_STACK_FETCHING, false);
            return;
        }
        let shows_cover = source
            .and_then(|source| self.artwork_loader.cached(source))
            .is_some_and(|decoded| {
                decoded.tile_texture.is_some() || decoded.detail_texture.is_some()
            });
        if shows_cover {
            self.set_artwork_inner_page(ARTWORK_INNER_STACK_PRESENT, true);
        } else if !self.loaded.get() {
            self.set_artwork_inner_page(ARTWORK_INNER_STACK_IDLE, false);
        } else {
            // Only a library track has artwork to fetch: a disc track's
            // missing cover is not clickable; nor is one not yet known to
            // be missing.
            let fetchable = track_id.is_some()
                && source.is_some_and(|source| self.artwork_confirmed_missing(source));
            self.set_artwork_inner_page(ARTWORK_INNER_STACK_MISSING, fetchable);
        }
    }

    /// Whether `source` is known to have no cover: not while its artwork
    /// loads, nor after it failed to load, nor when it has one that cannot
    /// be drawn. Only then may a fetch run, so a fetched cover never
    /// replaces one the track has.
    fn artwork_confirmed_missing(&self, source: &ArtworkSource) -> bool {
        self.artwork_loader
            .cached(source)
            .is_some_and(|decoded| !decoded.has_cover())
    }

    /// Show the inner artwork page `name`; the present and missing pages
    /// take clicks when `clickable`.
    fn set_artwork_inner_page(&self, name: &'static str, clickable: bool) {
        self.artwork_inner_stack.set_visible_child_name(name);
        if clickable && (name == ARTWORK_INNER_STACK_MISSING || name == ARTWORK_INNER_STACK_PRESENT)
        {
            self.artwork_box.add_css_class(ARTWORK_CLICKABLE_CLASS);
            let tooltip = if name == ARTWORK_INNER_STACK_MISSING {
                gettext("Fetch artwork")
            } else {
                gettext("Zoom artwork")
            };
            self.artwork_box.set_tooltip_text(Some(&tooltip));
            // GTK4's CSS `cursor` property is honoured inconsistently
            // across distributions, so set the cursor on the widget
            // directly. Falls back to the parent's cursor when the
            // named cursor isn't available on the active theme.
            let cursor = gdk::Cursor::from_name("pointer", None);
            self.artwork_box.set_cursor(cursor.as_ref());
        } else {
            self.artwork_box.remove_css_class(ARTWORK_CLICKABLE_CLASS);
            self.artwork_box.set_tooltip_text(None);
            self.artwork_box.set_cursor(None);
        }
    }

    /// Click handler entry point. Returns true if a fetch was
    /// dispatched (so the caller knows to refresh into the spinner
    /// state); false if the click was ignored (no current track, no
    /// fetch path, or another fetch already in flight for this
    /// track).
    fn handle_artwork_click(&self, command_controller: &SharedCommandController) -> bool {
        match self.artwork_inner_stack.visible_child_name().as_deref() {
            Some(ARTWORK_INNER_STACK_PRESENT) => {
                return self.open_artwork_lyrics_overlay(LyricsOverlayFace::Artwork);
            }
            Some(ARTWORK_INNER_STACK_MISSING) => {}
            _ => return false,
        }
        // Artwork is fetched for library tracks; a disc track has none
        // to fetch.
        let Some(track_id) = self
            .runtime
            .borrow()
            .playback_queue_current_track_id()
            .and_then(PlayableId::library_track_id)
        else {
            return false;
        };
        // PLAN: "The click is idempotent: further clicks while a fetch
        // is in flight do nothing." We additionally treat a click as
        // idempotent if any other track is being fetched for, because
        // the worker is single-slot and we don't want to enqueue
        // background work the user has no surface for.
        if self.pending_fetch_track_id.get().is_some() {
            return false;
        }
        // The tile may show a state the artwork has since left, such as a
        // cover given meanwhile in Song Info: ask the loader.
        let source = self
            .runtime
            .borrow()
            .library_track(track_id)
            .cloned()
            .and_then(|track| self.artwork_source(&track));
        if !source.is_some_and(|source| self.artwork_confirmed_missing(&source)) {
            return false;
        }
        if !command_controller.dispatch_succeeded(ApplicationCommand::FetchArtwork { track_id }) {
            // Dispatch already surfaced the error through the
            // notification lane (e.g. OnlineRetrievalUnavailable).
            // Leave the tile in the missing state so the user can
            // retry once whatever blocked the call is resolved.
            return false;
        }
        self.pending_fetch_track_id.set(Some(track_id));
        self.set_artwork_inner_page(ARTWORK_INNER_STACK_FETCHING, false);
        // Mirror the tile-local spinner with a persistent notification
        // so an in-flight fetch is noticeable even when the user
        // isn't looking at the artwork tile. The fetch worker is
        // short-lived but uncancellable from here.
        let notification_id = self.runtime.borrow_mut().push_persistent_notification(
            NotificationCategory::ArtworkFetch,
            NotificationSeverity::Info,
            gettext("Fetching artwork…"),
            false,
        );
        self.pending_fetch_notification_id
            .set(Some(notification_id));
        true
    }

    fn open_artwork_lyrics_overlay(&self, initial_face: LyricsOverlayFace) -> bool {
        // Over whichever window shows the tile: the main one, or the mini
        // player while it holds the tile.
        let Some(parent) = self.stack.root().and_downcast::<gtk::Window>() else {
            return false;
        };
        let Some(NowPlayingItem::Library(track)) = self.runtime.borrow().now_playing().item else {
            return false;
        };
        if initial_face == LyricsOverlayFace::Lyrics && !track.has_lyrics() {
            return false;
        }

        // Prefer the prewarmed detail cover; fall back to the tile only for
        // the brief window before the detail decode lands, so the overlay
        // still opens (a touch softer) rather than refusing to.
        let decoded = self.artwork_source(&track).as_ref().and_then(|source| {
            self.artwork_loader
                .cached_detail(source)
                .or_else(|| self.artwork_loader.cached(source))
        });
        let texture = decoded.as_ref().and_then(|decoded| {
            decoded
                .detail_texture
                .as_ref()
                .or(decoded.tile_texture.as_ref())
        });
        if initial_face == LyricsOverlayFace::Artwork && texture.is_none() {
            return false;
        }

        let synced_lyrics = if track.has_lyrics() {
            match self.runtime.borrow().load_synced_lyrics(track.id) {
                Ok(lyrics) => lyrics,
                Err(error) => {
                    eprintln!("sustain: could not load synced lyrics for overlay: {error:?}");
                    None
                }
            }
        } else {
            None
        };
        let lyrics_text = synced_lyrics
            .as_ref()
            .map(synced_lyrics_text)
            .filter(|text| !text.trim().is_empty())
            .or_else(|| {
                track
                    .metadata
                    .lyrics
                    .clone()
                    .filter(|lyrics| !lyrics.trim().is_empty())
            });
        lyrics_overlay::open(
            &parent,
            texture,
            decoded.as_ref().and_then(|decoded| decoded.palette),
            lyrics_text.as_deref(),
            initial_face,
        );
        true
    }

    fn artwork_source(&self, track: &Track) -> Option<ArtworkSource> {
        let runtime = self.runtime.borrow();
        let absolute = runtime.absolute_track_path(track)?;
        // The disk cache is keyed by the library-relative path so it
        // survives library-root moves; the worker also needs the
        // absolute path to actually read the file. Albums uses the
        // same convention, so both views hit the same cache row.
        let cache_path = track.location.path().to_path_buf();
        Some(ArtworkSource::embedded_track(cache_path, absolute))
    }

    fn prefetch_next_artwork(&self) {
        let next_track = {
            let runtime = self.runtime.borrow();
            let Some(next_track_id) = runtime
                .playback_queue_next_track_id()
                .and_then(PlayableId::library_track_id)
            else {
                return;
            };
            runtime.library_track(next_track_id).cloned()
        };
        let Some(next_track) = next_track else {
            return;
        };
        let Some(source) = self.artwork_source(&next_track) else {
            return;
        };
        let path = absolute_path_of(&source);
        if *self.prefetched_artwork_path.borrow() == Some(path.clone()) {
            return;
        }
        *self.prefetched_artwork_path.borrow_mut() = Some(path);
        if self.artwork_loader.cached(&source).is_none() {
            self.artwork_loader.request(source, Box::new(|_| {}));
        }
    }

    /// Show `decoded`, which each refresh hands over again for the same
    /// track; only what differs from what is shown is applied.
    fn apply_decoded_artwork(&self, decoded: &DecodedArtwork) {
        // Page selection is decided by `apply_artwork_state`; this
        // method only loads the texture (or clears it). Keeping the
        // two concerns separate avoids flicker when a callback lands
        // after a fetch result has primed the cache.
        let paintable = decoded
            .tile_texture
            .as_ref()
            .or(decoded.detail_texture.as_ref())
            .map(|texture| texture.upcast_ref::<gdk::Paintable>());
        if self.artwork_image.paintable().as_ref() != paintable {
            self.artwork_image.set_paintable(paintable);
        }
        self.apply_dominant_color(decoded.palette);
    }

    fn apply_dominant_color(&self, palette: Option<ArtworkPalette>) {
        self.artwork_fill
            .set_color(palette.map(ArtworkPalette::background_rgba));
        self.hit_area
            .set_cover_color(palette.and_then(ArtworkPalette::waveform_rgba));
    }

    /// Show the waveform of `track_id` as the progress when the Views
    /// settings ask for it and the track has one; the progress bar
    /// otherwise. Reads the waveform only when the track changes.
    fn sync_waveform(&self, track_id: Option<TrackId>) {
        let wanted = {
            let runtime = self.runtime.borrow();
            track_id.filter(|_| runtime.settings().ui.now_playing_waveform)
        };
        if wanted == self.waveform_track.get() {
            return;
        }
        self.waveform_track.set(wanted);
        let amplitudes = wanted.and_then(|track_id| {
            // A waveform that cannot be read is shown as none, as the
            // synced lyrics are: the progress bar does the same job.
            let preview = match self.runtime.borrow().load_waveform_preview(track_id) {
                Ok(preview) => preview,
                Err(error) => {
                    eprintln!("sustain: could not load the Now Playing waveform: {error:?}");
                    None
                }
            }?;
            Some(
                preview
                    .segments
                    .iter()
                    .map(|segment| segment.amplitude)
                    .collect(),
            )
        });
        self.hit_area.set_waveform(amplitudes);
    }

    /// The persisted audio analysis of these tracks changed: read the
    /// playing track's waveform again if it is one of them.
    pub(crate) fn analysis_changed(&self, track_ids: &BTreeSet<TrackId>) {
        let Some(track_id) = self.waveform_track.get() else {
            return;
        };
        if track_ids.contains(&track_id) {
            self.waveform_track.set(None);
            self.sync_waveform(Some(track_id));
        }
    }

    /// Refresh the inline Lyrics chip for the current track. The chip is
    /// shown only when the track carries lyrics. While it is shown the
    /// title gives up width and truncates (holding still, fading its right
    /// edge) instead of scrolling, so the chip stays pinned to the title's
    /// trailing edge; without lyrics the title reclaims the full viewport
    /// and scrolls as usual.
    fn update_lyrics_chip(&self, has_lyrics: bool) {
        self.lyrics_chip.set_visible(has_lyrics);
        if has_lyrics {
            self.title.set_max_width(MARQUEE_TITLE_CHIP_WIDTH);
            self.title.set_overflow_behavior(MarqueeOverflow::Truncate);
        } else {
            self.title.set_max_width(MARQUEE_VIEWPORT_WIDTH);
            self.title.set_overflow_behavior(MarqueeOverflow::Scroll);
        }
    }

    pub(crate) fn refresh(&self, now_playing: &NowPlaying) {
        self.loaded.set(now_playing.item.is_some());
        let library_track = now_playing
            .item
            .as_ref()
            .and_then(NowPlayingItem::library_track);
        self.sync_artwork(library_track);
        self.sync_waveform(library_track.map(|track| track.id));

        self.sync_layout();
        let Some(item) = &now_playing.item else {
            // The mini player keeps its controls even with nothing loaded.
            self.stack
                .set_visible_child_name(if self.in_mini_player.get() {
                    LOADED_STACK_NAME
                } else {
                    EMPTY_STACK_NAME
                });
            self.title.set_text("");
            self.artist_album.set_text("");
            self.elapsed.set_text("");
            self.remaining.set_text("");
            self.hit_area.set_position(0.0, false);
            self.duration.set(Duration::ZERO);
            self.lyrics_chip.set_visible(false);
            sync_shuffle_icon(&self.shuffle_icon, now_playing.options.shuffle_mode);
            sync_repeat_icon(&self.repeat_icon, now_playing.options.repeat_mode);
            return;
        };

        self.stack.set_visible_child_name(LOADED_STACK_NAME);
        self.update_lyrics_chip(library_track.is_some_and(Track::has_lyrics));

        let metadata = item.metadata();
        let duration = metadata.duration.unwrap_or_default();
        self.duration.set(duration);
        let position = playback_position(&now_playing.state).unwrap_or_default();
        self.title.set_text(&item_title(item));
        self.artist_album.set_text(&artist_album_text(metadata));
        self.elapsed.set_text(&time_text(position));
        self.remaining
            .set_text(&remaining_time_text(position, duration));
        self.hit_area
            .set_position(progress_fraction(position, duration), true);
        sync_shuffle_icon(&self.shuffle_icon, now_playing.options.shuffle_mode);
        sync_repeat_icon(&self.repeat_icon, now_playing.options.repeat_mode);
        self.prefetch_next_artwork();
    }
}

fn synced_lyrics_text(lyrics: &sustain_app_runtime::SyncedLyrics) -> String {
    lyrics
        .lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn absolute_path_of(source: &ArtworkSource) -> PathBuf {
    match source {
        ArtworkSource::EmbeddedTrack { file_path, .. } => file_path.clone(),
    }
}

fn install_playback_option_controls(
    view: &NowPlayingView,
    command_controller: SharedCommandController,
) {
    let command_controller_for_shuffle = command_controller.clone();
    let view_for_shuffle = view.clone();
    view.shuffle_button.connect_clicked(move |_| {
        if command_controller_for_shuffle.dispatch_succeeded(ApplicationCommand::Playback(
            PlaybackCommand::CycleShuffleMode,
        )) {
            view_for_shuffle.refresh(
                &command_controller_for_shuffle
                    .runtime()
                    .borrow()
                    .now_playing(),
            );
        }
    });

    let command_controller_for_repeat = command_controller;
    let view_for_repeat = view.clone();
    view.repeat_button.connect_clicked(move |_| {
        if command_controller_for_repeat.dispatch_succeeded(ApplicationCommand::Playback(
            PlaybackCommand::CycleRepeatMode,
        )) {
            view_for_repeat.refresh(
                &command_controller_for_repeat
                    .runtime()
                    .borrow()
                    .now_playing(),
            );
        }
    });
}

fn install_artwork_click_handler(
    view: &NowPlayingView,
    command_controller: SharedCommandController,
) {
    let click = gtk::GestureClick::new();
    click.set_button(gtk::gdk::BUTTON_PRIMARY);
    let view_for_click = view.clone();
    click.connect_released(move |gesture, _n_press, _x, _y| {
        // Consume the click so it does not propagate to ancestors
        // (e.g. the titlebar drag-to-move handler). Without this,
        // clicking the artwork could also start a window drag in
        // some compositors.
        gesture.set_state(gtk::EventSequenceState::Claimed);
        let _ = view_for_click.handle_artwork_click(&command_controller);
    });
    view.artwork_inner_stack.add_controller(click);
}

fn install_lyrics_chip_handler(view: &NowPlayingView) {
    let view = view.clone();
    view.lyrics_chip.clone().connect_clicked(move |_| {
        let _ = view.open_artwork_lyrics_overlay(LyricsOverlayFace::Lyrics);
    });
}

fn install_refresh_timer(view: &NowPlayingView, runtime: SharedRuntime) {
    let view = view.clone();
    // The 1 Hz cadence here is doing double duty: it drives the
    // now-playing UI refresh (seek bar, time labels, MPRIS-adjacent
    // state) AND it is the heartbeat that lets the runtime accumulate
    // listened time toward the play threshold. Runtime accounting reads its
    // own monotonic clock, so a delayed/coalesced callback still records the
    // real interval. The two run together so that an attempt to disable one
    // (e.g. by detaching the now-playing panel) does not silently break
    // play-count tracking.
    glib::timeout_add_seconds_local(1, move || {
        let now_playing = {
            let mut runtime = runtime.borrow_mut();
            let _ = runtime.on_playback_tick();
            runtime.now_playing()
        };
        view.refresh(&now_playing);
        glib::ControlFlow::Continue
    });
}

fn metadata_box(
    title: &MarqueeLabel,
    artist_album: &MarqueeLabel,
    lyrics_chip: &gtk::Button,
) -> gtk::Box {
    let metadata = gtk::Box::new(gtk::Orientation::Vertical, 0);
    metadata.set_halign(gtk::Align::Center);
    metadata.set_valign(gtk::Align::Center);
    metadata.set_hexpand(true);

    // Title line with the Lyrics chip inline, immediately after the title.
    // The pair is centred as one unit; because the title marquee hugs its
    // text, the chip sits right at the title's trailing edge rather than
    // floating off at a fixed offset.
    let title_row = gtk::Box::new(gtk::Orientation::Horizontal, MARQUEE_CHIP_GAP);
    title_row.set_halign(gtk::Align::Center);
    title_row.set_valign(gtk::Align::Center);
    title_row.append(title.widget());
    title_row.append(lyrics_chip);

    metadata.append(&title_row);
    metadata.append(artist_album.widget());
    metadata
}

fn empty_state_view() -> gtk::Box {
    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    container.set_hexpand(true);
    container.set_vexpand(true);

    let icon = gtk::Image::from_icon_name(APP_ID);
    icon.add_css_class("now-playing-empty-icon");
    icon.set_pixel_size(EMPTY_STATE_ICON_SIZE);
    icon.set_halign(gtk::Align::Center);
    icon.set_valign(gtk::Align::Center);
    icon.set_hexpand(true);
    icon.set_vexpand(true);
    container.append(&icon);
    container
}

fn install_hover_pause(
    area: &impl IsA<gtk::Widget>,
    title: &MarqueeLabel,
    artist_album: &MarqueeLabel,
) {
    let motion = gtk::EventControllerMotion::new();
    let title_for_enter = title.clone();
    let artist_album_for_enter = artist_album.clone();
    motion.connect_enter(move |_motion, _x, _y| {
        title_for_enter.set_paused(true);
        artist_album_for_enter.set_paused(true);
    });

    let title = title.clone();
    let artist_album = artist_album.clone();
    motion.connect_leave(move |_motion| {
        title.set_paused(false);
        artist_album.set_paused(false);
    });
    area.add_controller(motion);
}

/// Build the shared chrome for a now-playing side control — a centred,
/// fixed-width column with a flat circular button above its time label —
/// around an already-built icon widget. The shuffle control passes a
/// [`ShuffleShineIcon`]; the repeat control passes a plain `gtk::Image`.
fn side_status_chrome(
    icon: &impl IsA<gtk::Widget>,
    tooltip: &str,
    time: &gtk::Label,
) -> (gtk::Box, gtk::Button) {
    let status = gtk::Box::new(gtk::Orientation::Vertical, 2);
    status.set_width_request(NOW_PLAYING_SIDE_WIDTH);
    status.set_halign(gtk::Align::Center);
    status.set_valign(gtk::Align::Center);

    let button = gtk::Button::new();
    button.add_css_class("now-playing-side-button");
    button.set_tooltip_text(Some(tooltip));
    button.set_halign(gtk::Align::Center);
    button.set_valign(gtk::Align::Center);
    button.set_child(Some(icon));

    status.append(&button);
    status.append(time);

    (status, button)
}

const REPEAT_ICON: &str = "media-playlist-repeat-symbolic";
const REPEAT_ONE_ICON: &str = "media-playlist-repeat-song-symbolic";

/// Tri-state visual sync for the repeat icon. Off is the muted glyph;
/// All and One share the active accent glyph, One drawn as the
/// single-song variant.
fn sync_repeat_icon(icon: &gtk::Image, mode: RepeatMode) {
    icon.set_icon_name(Some(if mode == RepeatMode::One {
        REPEAT_ONE_ICON
    } else {
        REPEAT_ICON
    }));
    if mode.is_enabled() {
        icon.add_css_class("now-playing-side-icon-active");
    } else {
        icon.remove_css_class("now-playing-side-icon-active");
    }
}

/// Tri-state visual sync for the shuffle icon. Off is the muted glyph,
/// Pure is the solid accent glyph (sharing the active class with
/// Repeat), and Smart adds the periodic white reflection sweep owned by
/// [`ShuffleShineIcon`].
fn sync_shuffle_icon(icon: &ShuffleShineIcon, mode: ShuffleMode) {
    match mode {
        ShuffleMode::Off => icon.set_mode(false, false),
        ShuffleMode::Pure => icon.set_mode(true, false),
        ShuffleMode::Smart => icon.set_mode(true, true),
    }
}

fn time_label() -> gtk::Label {
    let label = gtk::Label::new(None);
    label.add_css_class("now-playing-time");
    label.set_halign(gtk::Align::Center);
    label.set_xalign(0.5);
    label
}

#[cfg(test)]
mod tests {
    use super::{REPEAT_ICON, REPEAT_ONE_ICON, RepeatMode, sync_repeat_icon, synced_lyrics_text};
    use crate::test_support::with_gtk;
    use gtk::prelude::*;

    /// With nothing loaded the mini player shows its controls alone,
    /// centred, beside Sustain's icon: no empty title and artist lines, no
    /// progress bar. The top bar gets them back.
    #[test]
    fn the_mini_player_centres_its_controls_with_nothing_loaded() {
        with_gtk(|| {
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            let controller = std::rc::Rc::new(crate::command_controller::UiCommandController::new(
                runtime.clone(),
            ));
            let view = super::NowPlayingView::new(
                runtime,
                controller,
                crate::test_support::artwork_loader(),
            );
            let transport = gtk::Box::new(gtk::Orientation::Horizontal, 0);

            view.lend_to_mini_player(&transport);
            assert!(!view.metadata.is_visible());
            assert!(!view.hit_area.widget().is_visible());
            assert_eq!(view.center.valign(), gtk::Align::Center);
            assert_eq!(
                view.artwork_inner_stack.visible_child_name().as_deref(),
                Some(super::ARTWORK_INNER_STACK_IDLE),
                "Sustain's icon stands in for the cover"
            );

            view.return_from_mini_player();
            assert!(view.metadata.is_visible());
            assert!(view.hit_area.widget().is_visible());
        });
    }

    /// Each repeat mode has its own look: Off muted, All active, One
    /// active with the single-song glyph.
    #[test]
    fn the_repeat_icon_distinguishes_every_mode() {
        with_gtk(|| {
            let icon = gtk::Image::from_icon_name(REPEAT_ICON);
            let look = |mode| {
                sync_repeat_icon(&icon, mode);
                (
                    icon.icon_name().map(|name| name.to_string()),
                    icon.has_css_class("now-playing-side-icon-active"),
                )
            };
            let (all, one, off) = (
                look(RepeatMode::All),
                look(RepeatMode::One),
                look(RepeatMode::Off),
            );
            assert_eq!(all, (Some(REPEAT_ICON.to_owned()), true));
            assert_eq!(one, (Some(REPEAT_ONE_ICON.to_owned()), true));
            assert_eq!(off, (Some(REPEAT_ICON.to_owned()), false));
            assert_ne!(all.0, one.0, "Repeat One must not look like Repeat All");
        });
    }

    #[test]
    fn synced_lyrics_are_rendered_as_readable_plain_lines() {
        let lyrics =
            sustain_app_runtime::SyncedLyrics::parse_lrc("[00:01.50]Hello\n[00:03.00]World")
                .expect("parse synced lyrics");

        assert_eq!(synced_lyrics_text(&lyrics), "Hello\nWorld");
    }
}
