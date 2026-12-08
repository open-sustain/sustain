// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The play-queue popover (issue #80).
//!
//! Rather than carrying a dedicated button or growing the LIBRARY
//! section, the queue hangs off the transport Next control: a right-click
//! on Next opens an arrow popover listing explicit Up Next entries followed
//! by a bounded peek at the source continuation. The internal play order can
//! cover a 10,000-track library without ever becoming a 10,000-row model.
//!
//! Each row is a two-line cell (title over artist) with the track's
//! artwork on the left. Every row exposes a remove control that fades in
//! on hover. Any row reorders by drag-and-drop, which makes it and
//! every row above where it lands part of Up Next (see
//! [`sustain_app_runtime::PlaybackQueue::move_within_queue`]). Double-clicking
//! either kind starts that track
//! within the existing queue. Mutations flow through [`PlaybackCommand`] so
//! the runtime's `PlaybackQueue` stays the single source of truth. A
//! secondary (right) click or a long press on the Next button opens the popover; being
//! autohide, it dismisses on click-outside or Escape. Tracks dragged out
//! of a track list are dropped on the Next button itself to queue them.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use sustain_app_runtime::{
    ApplicationCommand, PlayableId, PlaybackCommand, PlaybackQueueEntry, TrackId,
};
use sustain_i18n::gettext;

use crate::{
    PlaybackChangedCallback, SharedRuntime,
    artwork_loader::{ArtworkLoader, ArtworkSource, DecodedArtwork},
    backdrop_blur::BackdropBlur,
    command_controller::SharedCommandController,
    sidebar::parse_tracks_payload,
    util::{display_artist, display_title},
};

mod earlier_tracks;

use earlier_tracks::EarlierTracks;

/// Edge length of a row's artwork tile. A touch smaller than the
/// now-playing tile ([`crate::TITLEBAR_HEIGHT`] = 72) so a row stays
/// compact enough to fit ten-plus in the popover, while still reading as
/// the same kind of cover thumbnail.
const QUEUE_ROW_ARTWORK_SIZE: i32 = 56;

/// Vertical padding applied to each row in the stylesheet, mirrored here
/// only to estimate the popover's capped height.
const QUEUE_ROW_VERTICAL_PADDING: i32 = 6;

/// How many rows are visible before the list begins to scroll inside the
/// popover. The issue asks for "about 10/12 tracks".
const QUEUE_VISIBLE_ROWS: i32 = 11;

/// Source playthrough is informational context, not a 10,000-row browser.
/// Explicitly curated Up Next entries are always included in full.
const QUEUE_CONTINUATION_PREVIEW_ROWS: usize = 10;

/// Fixed popover content width. Titles and artists ellipsize within it so
/// a long title never stretches the popover.
const QUEUE_CONTENT_WIDTH: i32 = 304;
const QUEUE_ROW_TINTED_CLASS: &str = "queue-row-tinted";
const QUEUE_ROW_FIRST_CLASS: &str = "queue-row-first";
const QUEUE_ROW_LAST_CLASS: &str = "queue-row-last";

const QUEUE_PAGE_LIST: &str = "list";
const QUEUE_PAGE_EMPTY: &str = "empty";
const QUEUE_EVICT_ICON: &str = "window-close-symbolic";
const QUEUE_ARTWORK_MISSING_ICON: &str = "image-missing-symbolic";
const QUEUE_ARTWORK_MISSING_ICON_SIZE: i32 = QUEUE_ROW_ARTWORK_SIZE / 2;

/// Per-row context shared with the list factory: everything a row's
/// handlers need to render, reorder, or evict without reaching back into
/// the [`QueueView`].
#[derive(Clone)]
struct QueueRowContext {
    runtime: SharedRuntime,
    artwork_loader: ArtworkLoader,
    command_controller: SharedCommandController,
    /// Rebuilds the model and refreshes now-playing/MPRIS after an evict
    /// or reorder changes the queue.
    on_mutated: Rc<dyn Fn()>,
    /// The popover the rows live in. Weak: the popover owns the list,
    /// hence the factory holding this context.
    popover: glib::WeakRef<gtk::Popover>,
}

#[derive(Clone)]
struct QueueEmptyState {
    widget: gtk::Box,
    title: gtk::Label,
    helper: gtk::Label,
}

impl QueueEmptyState {
    fn new() -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Vertical, 2);
        widget.add_css_class("queue-empty");
        widget.set_halign(gtk::Align::Center);
        widget.set_valign(gtk::Align::Center);
        widget.set_width_request(QUEUE_CONTENT_WIDTH);

        let title = gtk::Label::new(Some(&gettext("Nothing up next")));
        title.add_css_class("queue-empty-title");
        title.set_halign(gtk::Align::Center);
        title.set_justify(gtk::Justification::Center);
        title.set_wrap(true);
        widget.append(&title);

        let helper = gtk::Label::new(None);
        helper.add_css_class("queue-empty-helper");
        helper.set_halign(gtk::Align::Center);
        helper.set_justify(gtk::Justification::Center);
        helper.set_wrap(true);
        helper.set_visible(false);
        widget.append(&helper);

        Self {
            widget,
            title,
            helper,
        }
    }

    fn sync(&self, uses_lazy_continuation: bool) {
        let (title, helper) = empty_queue_text(uses_lazy_continuation);
        self.title.set_text(&title);
        self.helper.set_text(helper.as_deref().unwrap_or_default());
        self.helper.set_visible(helper.is_some());
    }
}

/// What a rebuild of the queue fills in.
#[derive(Clone)]
struct QueueContents {
    store: gio::ListStore,
    stack: gtk::Stack,
    empty_state: QueueEmptyState,
    /// Clears the tracks queued by hand; shown while there are some.
    clear_queue: gtk::Button,
}

#[derive(Clone)]
pub(crate) struct QueueView {
    runtime: SharedRuntime,
    contents: QueueContents,
    is_open: Rc<Cell<bool>>,
    artwork_loader: ArtworkLoader,
    /// Every row the list has set up, so a changed track's row can be
    /// redrawn in place.
    list_items: QueueListItems,
    /// The tracks before the current one, listed from Previous.
    earlier_tracks: EarlierTracks,
}

/// The list items a queue list has set up, held weakly: GTK owns them.
type QueueListItems = Rc<RefCell<Vec<glib::WeakRef<gtk::ListItem>>>>;

impl QueueView {
    pub(crate) fn new(
        runtime: SharedRuntime,
        command_controller: SharedCommandController,
        artwork_loader: ArtworkLoader,
        playback_changed: PlaybackChangedCallback,
        next_button: &gtk::Button,
        previous_button: &gtk::Button,
        window: &gtk::Window,
    ) -> Self {
        let contents = QueueContents {
            store: gio::ListStore::new::<glib::BoxedAnyObject>(),
            stack: gtk::Stack::new(),
            empty_state: QueueEmptyState::new(),
            clear_queue: build_clear_queue_button(),
        };
        let QueueContents {
            store,
            stack,
            empty_state,
            clear_queue,
        } = contents.clone();
        let is_open = Rc::new(Cell::new(false));
        let command_controller_for_drop = command_controller.clone();
        let earlier_tracks = EarlierTracks::new(
            runtime.clone(),
            command_controller.clone(),
            playback_changed.clone(),
            previous_button,
            window,
        );

        let popover = gtk::Popover::new();
        popover.add_css_class("queue-popover");
        // Click-driven: a secondary-click on Next opens it, and autohide
        // gives click-outside / Escape dismissal for free — far simpler and
        // more robust than a hover bridge, and what the maintainer asked
        // for. Drag-to-reorder is initiated by a press inside the popover,
        // which does not trip the autohide dismissal.
        popover.set_autohide(true);
        popover.set_position(gtk::PositionType::Bottom);
        popover.set_has_arrow(true);
        // Anchored by its start edge to Next's, then moved to hang from
        // the transport controls at each opening (`hang_from_controls`).
        popover.set_halign(gtk::Align::Start);

        let on_mutated: Rc<dyn Fn()> = {
            let runtime = runtime.clone();
            let contents = contents.clone();
            Rc::new(move || {
                rebuild_queue_model(&runtime, &contents);
                playback_changed();
            })
        };

        let list_items = QueueListItems::default();
        let factory = build_queue_row_factory(
            QueueRowContext {
                runtime: runtime.clone(),
                artwork_loader: artwork_loader.clone(),
                command_controller: command_controller.clone(),
                on_mutated: on_mutated.clone(),
                popover: popover.downgrade(),
            },
            list_items.clone(),
            contents.store.clone(),
        );

        let selection = gtk::NoSelection::new(Some(store.clone()));
        let list = gtk::ListView::new(Some(selection), Some(factory));
        list.add_css_class("queue-list");
        list.set_show_separators(false);
        list.set_single_click_activate(false);
        {
            let store = store.clone();
            let command_controller = command_controller.clone();
            let on_mutated = on_mutated.clone();
            list.connect_activate(move |_, position| {
                let Some(entry) = queue_row_entry(store.item(position)) else {
                    return;
                };
                if command_controller.dispatch_succeeded(ApplicationCommand::Playback(
                    PlaybackCommand::PlayQueueTrack(entry.track_id()),
                )) {
                    on_mutated();
                }
            });
        }
        clear_queue.connect_clicked(move |_| {
            if command_controller
                .dispatch_succeeded(ApplicationCommand::Playback(PlaybackCommand::ClearQueue))
            {
                on_mutated();
            }
        });

        let scroller = gtk::ScrolledWindow::new();
        scroller.add_css_class("queue-scroller");
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_propagate_natural_height(true);
        scroller.set_propagate_natural_width(false);
        scroller.set_min_content_width(QUEUE_CONTENT_WIDTH);
        scroller.set_max_content_width(QUEUE_CONTENT_WIDTH);
        scroller.set_max_content_height(
            QUEUE_VISIBLE_ROWS * (QUEUE_ROW_ARTWORK_SIZE + 2 * QUEUE_ROW_VERTICAL_PADDING),
        );
        scroller.set_child(Some(&list));

        stack.add_named(&scroller, Some(QUEUE_PAGE_LIST));
        stack.add_named(&empty_state.widget, Some(QUEUE_PAGE_EMPTY));
        stack.set_visible_child_name(QUEUE_PAGE_EMPTY);

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.add_css_class("queue-popover-content");
        content.append(&stack);
        content.append(&clear_queue);
        // Frosted glass: the window shows through the popover blurred.
        popover.set_child(Some(&BackdropBlur::new(&content, window)));
        popover.set_parent(next_button);

        {
            let store = store.clone();
            let is_open = is_open.clone();
            popover.connect_closed(move |_| {
                is_open.set(false);
                // Release the (potentially large) model while the popover is
                // down; the next open rebuilds it.
                store.remove_all();
            });
        }

        {
            // A popover attached with `set_parent` must be unparented before
            // its parent is finalized or GTK warns and leaks the surface.
            let popover = popover.clone();
            next_button.connect_destroy(move |_| {
                if popover.parent().is_some() {
                    popover.unparent();
                }
            });
        }

        let view = Self {
            runtime,
            contents,
            is_open,
            artwork_loader,
            list_items,
            earlier_tracks,
        };
        install_queue_open(next_button, previous_button, &popover, &view);
        install_tracks_drop(next_button, &view.runtime, &command_controller_for_drop);
        view
    }

    /// Rebuild the queue from the runtime.
    fn rebuild(&self) {
        rebuild_queue_model(&self.runtime, &self.contents);
    }

    /// Rebuild the visible queue if the popover is currently open. Wired
    /// into the shared playback-changed callback so skipping or
    /// auto-advancing a track while the queue is on screen keeps it live.
    pub(crate) fn refresh_if_visible(&self) {
        if self.is_open.get() {
            self.rebuild();
        }
        self.earlier_tracks.refresh_if_visible();
    }

    /// Bring the open queue up to date after a library change, in which
    /// `track_ids` changed or left the library. The change may have moved
    /// the runtime's queue — a removed or missing track dropped from it, an
    /// imported one joining the source it plays — so a queue that no longer
    /// matches the runtime's is rebuilt. Otherwise the rows of the changed
    /// tracks are redrawn in place, keeping focus, hover and scroll: a row
    /// shows its track as it was when bound.
    pub(crate) fn library_changed(&self, track_ids: &HashSet<TrackId>) {
        if !self.is_open.get() {
            return;
        }
        let store = &self.contents.store;
        let shown: Vec<_> = (0..store.n_items())
            .filter_map(|position| queue_row_entry(store.item(position)))
            .collect();
        let upcoming = self
            .runtime
            .borrow()
            .playback_queue_upcoming_preview(QUEUE_CONTINUATION_PREVIEW_ROWS);
        if shown != upcoming {
            self.rebuild();
            return;
        }
        let list_items: Vec<_> = self
            .list_items
            .borrow()
            .iter()
            .filter_map(glib::WeakRef::upgrade)
            .collect();
        for list_item in list_items {
            if let Some(PlayableId::Library(track_id)) = queue_row_track_id(list_item.item())
                && track_ids.contains(&track_id)
            {
                show_queue_row_track(
                    &list_item,
                    &self.runtime,
                    &self.artwork_loader,
                    CoverWhileLoading::Current,
                );
            }
        }
    }
}

/// Replace the model with explicit Up Next plus a bounded source-continuation
/// peek and switch to the matching page. Releases the
/// runtime borrow before the splice so the synchronous re-bind it
/// triggers can look tracks back up freely.
fn rebuild_queue_model(runtime: &SharedRuntime, contents: &QueueContents) {
    let QueueContents {
        store,
        stack,
        empty_state,
        clear_queue,
    } = contents;
    let (upcoming, uses_lazy_continuation) = {
        let runtime = runtime.borrow();
        (
            runtime.playback_queue_upcoming_preview(QUEUE_CONTINUATION_PREVIEW_ROWS),
            runtime.playback_queue_uses_lazy_continuation(),
        )
    };
    clear_queue.set_visible(upcoming.iter().any(|entry| entry.is_curated()));
    if upcoming.is_empty() {
        empty_state.sync(uses_lazy_continuation);
        store.remove_all();
        stack.set_visible_child_name(QUEUE_PAGE_EMPTY);
        return;
    }
    let objects: Vec<glib::BoxedAnyObject> = upcoming
        .into_iter()
        .map(glib::BoxedAnyObject::new)
        .collect();
    store.splice(0, store.n_items(), &objects);
    stack.set_visible_child_name(QUEUE_PAGE_LIST);
}

/// Open the queue from the Next button it hangs from. The popover is
/// autohide, so click-outside and Escape dismiss it; we only have to build
/// the model and pop it up. The model is rebuilt on each open so the queue
/// is always current.
fn install_queue_open(
    next_button: &gtk::Button,
    previous_button: &gtk::Button,
    popover: &gtk::Popover,
    view: &QueueView,
) {
    let popover = popover.clone();
    let view = view.clone();
    let next_button_weak = next_button.downgrade();
    let previous_button = previous_button.downgrade();
    install_popup_openers(
        next_button,
        Rc::new(move || {
            view.rebuild();
            if let (Some(next_button), Some(previous_button)) =
                (next_button_weak.upgrade(), previous_button.upgrade())
            {
                hang_from_controls(&popover, &next_button, &previous_button);
            }
            view.is_open.set(true);
            popover.popup();
        }),
    );
}

/// Run `open` on the requests that open a context menu, for the popover
/// hanging from the transport `button`: a secondary (right) click, a long
/// press, which is that request from a touch screen, and the Menu key or
/// Shift+F10 while the button has focus.
fn install_popup_openers(button: &gtk::Button, open: Rc<dyn Fn()>) {
    let click = gtk::GestureClick::new();
    click.set_button(gdk::BUTTON_SECONDARY);
    let open_on_click = open.clone();
    click.connect_pressed(move |gesture, _n_press, _x, _y| {
        // Claim the press so it does not also reach the window-drag handler
        // on the titlebar handle behind the button.
        gesture.set_state(gtk::EventSequenceState::Claimed);
        open_on_click();
    });
    button.add_controller(click);

    let long_press = gtk::GestureLongPress::new();
    let open_on_long_press = open.clone();
    long_press.connect_pressed(move |gesture, _x, _y| {
        // Claimed, so that releasing the press does not click the button.
        gesture.set_state(gtk::EventSequenceState::Claimed);
        open_on_long_press();
    });
    button.add_controller(long_press);

    let keys = gtk::ShortcutController::new();
    keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Menu|<Shift>F10"),
        Some(gtk::CallbackAction::new(move |_, _| {
            open();
            glib::Propagation::Stop
        })),
    ));
    button.add_controller(keys);
}

/// Make the Next button, which the queue hangs from, a place to drop the
/// tracks dragged out of a track list: they join Up Next as Add to Queue
/// adds them, after the tracks already queued by hand. The popover cannot
/// take that drop itself: the press that starts a drag in a list closes
/// it. Nothing playing, no queue to add to: the drop is refused, as the
/// menu then offers no Add to Queue.
fn install_tracks_drop(
    next_button: &gtk::Button,
    runtime: &SharedRuntime,
    command_controller: &SharedCommandController,
) {
    let drop_target = gtk::DropTarget::new(glib::Type::STRING, gdk::DragAction::COPY);
    drop_target.set_preload(true);

    let runtime = runtime.clone();
    drop_target.connect_motion(move |target, _, _| {
        let carries_tracks = target
            .value()
            .and_then(|value| value.get::<String>().ok())
            .is_some_and(|text| parse_tracks_payload(&text).is_some());
        if carries_tracks && runtime.borrow().playback_queue_current_track_id().is_some() {
            gdk::DragAction::COPY
        } else {
            gdk::DragAction::empty()
        }
    });

    let command_controller = command_controller.clone();
    drop_target.connect_drop(move |_, value, _, _| {
        let Some(track_ids) = value
            .get::<String>()
            .ok()
            .and_then(|text| parse_tracks_payload(&text))
        else {
            return false;
        };
        command_controller.dispatch_succeeded(ApplicationCommand::Playback(
            PlaybackCommand::EnqueueLast(track_ids),
        ))
    });

    next_button.add_controller(drop_target);
}

/// How much of the gap between the transport controls and the window's
/// edge a popover hung from them leaves before its start edge.
const POPOVER_LEADING_GAP_KEPT: f32 = 2.0 / 3.0;

/// Moves `popover`, whose start edge GTK lines up with its anchor's,
/// `anchor`, so it hangs from the transport controls (#379), its start edge
/// a third of the way from the first control's, `controls_start`, towards
/// the window's: the arrow on Previous stays clear of the popover's corner.
/// Measured at each opening, as the top bar's gaps shrink in a narrow
/// window. GTK keeps the arrow on the anchor.
fn hang_from_controls(popover: &gtk::Popover, anchor: &gtk::Button, controls_start: &gtk::Button) {
    let Some(window) = anchor.root() else {
        return;
    };
    if let (Some(anchor), Some(controls_start)) = (
        anchor.compute_bounds(&window),
        controls_start.compute_bounds(&window),
    ) {
        popover.set_offset(
            popover_start_offset(
                &anchor,
                &controls_start,
                window.width() as f32,
                popover.direction(),
            ),
            0,
        );
    }
}

/// The offset [`hang_from_controls`] gives a popover, with `anchor` and
/// `controls_start` in the coordinates of a window `window_width` wide.
fn popover_start_offset(
    anchor: &gtk::graphene::Rect,
    controls_start: &gtk::graphene::Rect,
    window_width: f32,
    direction: gtk::TextDirection,
) -> i32 {
    let offset = if direction == gtk::TextDirection::Rtl {
        let controls_end = controls_start.x() + controls_start.width();
        let popover_end = window_width - (window_width - controls_end) * POPOVER_LEADING_GAP_KEPT;
        popover_end - (anchor.x() + anchor.width())
    } else {
        controls_start.x() * POPOVER_LEADING_GAP_KEPT - anchor.x()
    };
    offset.round() as i32
}

/// The button under the list that clears the tracks queued by hand. It
/// stays out of the scrolling list, so it is in reach however long the
/// queue is.
fn build_clear_queue_button() -> gtk::Button {
    let button = gtk::Button::with_label(&gettext("Clear Queue"));
    button.add_css_class("queue-clear");
    button.add_css_class("flat");
    button.set_halign(gtk::Align::Center);
    button.set_tooltip_text(Some(&gettext(
        "Remove the tracks added with Play Next and Add to Queue",
    )));
    button.set_visible(false);
    button
}

fn empty_queue_text(uses_lazy_continuation: bool) -> (String, Option<String>) {
    if uses_lazy_continuation {
        (
            gettext("No manually queued track"),
            Some(gettext("Enhanced Shuffle will choose the next track.")),
        )
    } else {
        (gettext("Nothing up next"), None)
    }
}

fn build_queue_row_factory(
    ctx: QueueRowContext,
    list_items: QueueListItems,
    store: gio::ListStore,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();

    let setup_ctx = ctx.clone();
    factory.connect_setup(move |_, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let row = build_queue_row();
        install_queue_row_handlers(&row, list_item, &setup_ctx);
        list_item.set_child(Some(&row));
        let mut list_items = list_items.borrow_mut();
        list_items.retain(|known| known.upgrade().is_some());
        list_items.push(list_item.downgrade());
    });

    let runtime = ctx.runtime.clone();
    let artwork_loader = ctx.artwork_loader.clone();
    factory.connect_bind(move |_, item| {
        bind_queue_row(item, &runtime, &artwork_loader, store.n_items());
    });

    factory
}

fn build_queue_row() -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    row.add_css_class("queue-row");
    row.set_hexpand(true);

    let artwork = gtk::Box::new(gtk::Orientation::Vertical, 0);
    artwork.add_css_class("queue-row-artwork");
    artwork.set_size_request(QUEUE_ROW_ARTWORK_SIZE, QUEUE_ROW_ARTWORK_SIZE);
    artwork.set_hexpand(false);
    artwork.set_vexpand(false);
    artwork.set_overflow(gtk::Overflow::Hidden);
    artwork.set_valign(gtk::Align::Center);

    let image = gtk::Image::from_icon_name(QUEUE_ARTWORK_MISSING_ICON);
    image.add_css_class("queue-row-artwork-missing-icon");
    image.set_pixel_size(QUEUE_ARTWORK_MISSING_ICON_SIZE);
    image.set_size_request(QUEUE_ROW_ARTWORK_SIZE, QUEUE_ROW_ARTWORK_SIZE);
    image.set_hexpand(false);
    image.set_vexpand(false);
    image.set_halign(gtk::Align::Fill);
    image.set_valign(gtk::Align::Fill);
    artwork.append(&image);
    row.append(&artwork);

    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.add_css_class("queue-row-text");
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);

    text.append(&queue_row_title_label());
    text.append(&queue_row_artist_label());
    row.append(&text);

    let evict = gtk::Button::from_icon_name(QUEUE_EVICT_ICON);
    evict.add_css_class("queue-row-evict");
    evict.add_css_class("flat");
    evict.set_valign(gtk::Align::Center);
    evict.set_tooltip_text(Some(&gettext("Remove from queue")));
    // Shown while the row is hovered; kept allocated (opacity, not
    // visibility) so revealing it never shifts the title's width. It
    // takes clicks even before it is revealed: removing an entry rebinds
    // the rows, and the next one slides under a pointer that has not
    // moved, so no hover reveals its control; clicking the same spot
    // again must remove that entry too, not land on the row, where two
    // clicks start the song (#452).
    evict.set_opacity(0.0);
    row.append(&evict);

    row
}

/// The title line of a row: it ellipsizes rather than widen the popover.
fn queue_row_title_label() -> gtk::Label {
    queue_row_label("queue-row-title")
}

/// The artist line of a row, under its title.
fn queue_row_artist_label() -> gtk::Label {
    queue_row_label("queue-row-artist")
}

fn queue_row_label(css_class: &str) -> gtk::Label {
    let label = gtk::Label::new(None);
    label.add_css_class(css_class);
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_width_chars(1);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);
    label
}

fn install_queue_row_handlers(row: &gtk::Box, list_item: &gtk::ListItem, ctx: &QueueRowContext) {
    let Some((_, _, _, evict)) = queue_row_widgets(row) else {
        return;
    };

    {
        let list_item = list_item.downgrade();
        let command_controller = ctx.command_controller.clone();
        let on_mutated = ctx.on_mutated.clone();
        evict.connect_clicked(move |_| {
            let Some(list_item) = list_item.upgrade() else {
                return;
            };
            let Some(entry) = queue_row_entry(list_item.item()) else {
                return;
            };
            if command_controller.dispatch_succeeded(ApplicationCommand::Playback(
                PlaybackCommand::RemoveFromQueue(entry.track_id()),
            )) {
                on_mutated();
            }
        });
    }

    {
        let motion = gtk::EventControllerMotion::new();
        let evict_enter = evict.clone();
        motion.connect_enter(move |_, _, _| {
            evict_enter.set_opacity(1.0);
        });
        let evict_leave = evict.clone();
        motion.connect_leave(move |_| {
            evict_leave.set_opacity(0.0);
        });
        row.add_controller(motion);
    }

    install_queue_row_drag(row, list_item, ctx);
    install_queue_row_drop(row, list_item, ctx);
}

fn install_queue_row_drag(row: &gtk::Box, list_item: &gtk::ListItem, ctx: &QueueRowContext) {
    let drag_source = gtk::DragSource::new();
    drag_source.set_actions(gdk::DragAction::MOVE);

    let list_item = list_item.downgrade();
    drag_source.connect_prepare(move |_, _, _| {
        let list_item = list_item.upgrade()?;
        let entry = queue_row_entry(list_item.item())?;
        Some(gdk::ContentProvider::for_value(
            &queue_drag_payload(entry.track_id()).to_value(),
        ))
    });

    drag_source.connect_drag_begin(|source, _| {
        let paintable = gtk::WidgetPaintable::new(source.widget().as_ref());
        source.set_icon(Some(&paintable), 0, 0);
    });

    close_after_drag_on_x11(&drag_source, ctx.popover.clone());

    row.add_controller(drag_source);
}

/// Closes `popover` when a drag from one of its rows ends, on X11 only
/// (issue #453).
///
/// GDK's X11 drag (`drag_grab` / `drag_ungrab` in `gdk/x11/gdkdrag-x11.c`)
/// takes the pointer grab of the autohide popover it starts in and, when
/// it ends, releases it instead of handing it back, while the popover
/// keeps its keyboard grab. Dropped inside the popover or anywhere else,
/// the popover is left on top of every window: clicks outside Sustain no
/// longer dismiss it and it holds the keyboard until Escape. Presenting a
/// mapped popup again does not grab again, so closing it is the only way
/// out. Wayland, where the compositor owns the popup grab, keeps the
/// popover open for several reorders in a row.
///
/// TODO: remove once GTK fixes the X11 drag grab upstream:
/// <https://gitlab.gnome.org/GNOME/gtk/-/work_items/8607>
fn close_after_drag_on_x11(drag_source: &gtk::DragSource, popover: glib::WeakRef<gtk::Popover>) {
    drag_source.connect_drag_end(move |_, drag, _| {
        if !drag.display().is::<gdk_x11::X11Display>() {
            return;
        }
        if let Some(popover) = popover.upgrade() {
            popover.popdown();
        }
    });
}

fn install_queue_row_drop(row: &gtk::Box, list_item: &gtk::ListItem, ctx: &QueueRowContext) {
    let drop_target = gtk::DropTarget::new(glib::Type::STRING, gdk::DragAction::MOVE);
    drop_target.set_preload(true);

    let item_for_motion = list_item.downgrade();
    drop_target.connect_motion(move |target, _, y| {
        if peek_queue_payload(target).is_none() {
            return gdk::DragAction::empty();
        }
        let (Some(list_item), Some(row)) = (item_for_motion.upgrade(), target.widget()) else {
            return gdk::DragAction::empty();
        };
        if queue_row_entry(list_item.item()).is_none() {
            return gdk::DragAction::empty();
        }
        set_queue_drop_indicator(&row, drop_after(&row, y));
        gdk::DragAction::MOVE
    });

    drop_target.connect_leave(|target| {
        if let Some(row) = target.widget() {
            clear_queue_drop_indicator(&row);
        }
    });

    let list_item = list_item.downgrade();
    let command_controller = ctx.command_controller.clone();
    let on_mutated = ctx.on_mutated.clone();
    drop_target.connect_drop(move |target, value, _, y| {
        let Some(row) = target.widget() else {
            return false;
        };
        clear_queue_drop_indicator(&row);
        let Ok(text) = value.get::<String>() else {
            return false;
        };
        let Some(dragged) = parse_queue_payload(&text) else {
            return false;
        };
        let Some(list_item) = list_item.upgrade() else {
            return false;
        };
        let Some(target) = queue_row_entry(list_item.item()) else {
            return false;
        };
        let target_id = target.track_id();
        if dragged == target_id {
            return false;
        }
        let place_after = drop_after(&row, y);
        if command_controller.dispatch_succeeded(ApplicationCommand::Playback(
            PlaybackCommand::ReorderQueue {
                track_id: dragged,
                target_track_id: target_id,
                place_after,
            },
        )) {
            on_mutated();
            true
        } else {
            false
        }
    });

    row.add_controller(drop_target);
}

/// Binds a row of a queue of `row_count`: the queue is replaced whole, so
/// every row is bound knowing how long it is.
fn bind_queue_row(
    item: &glib::Object,
    runtime: &SharedRuntime,
    artwork_loader: &ArtworkLoader,
    row_count: u32,
) {
    let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
        return;
    };
    let Some(row) = list_item
        .child()
        .and_then(|child| child.downcast::<gtk::Box>().ok())
    else {
        return;
    };
    let Some(entry) = queue_row_entry(list_item.item()) else {
        return;
    };
    apply_queue_row_tint(&row, list_item.position());
    apply_queue_row_end(&row, list_item.position(), row_count);
    apply_queue_row_kind(&row, entry);
    show_queue_row_track(
        list_item,
        runtime,
        artwork_loader,
        CoverWhileLoading::Placeholder,
    );
}

/// What a row shows while its track's cover loads.
#[derive(Clone, Copy)]
enum CoverWhileLoading {
    /// The placeholder: a recycled row must never show the previous
    /// track's cover.
    Placeholder,
    /// The cover shown: the row is redrawn for the same track.
    Current,
}

/// Show `list_item`'s track — title, artist, cover — in its row.
fn show_queue_row_track(
    list_item: &gtk::ListItem,
    runtime: &SharedRuntime,
    artwork_loader: &ArtworkLoader,
    while_loading: CoverWhileLoading,
) {
    let Some(row) = list_item
        .child()
        .and_then(|child| child.downcast::<gtk::Box>().ok())
    else {
        return;
    };
    let Some((image, title, artist, _evict)) = queue_row_widgets(&row) else {
        return;
    };
    let Some(track_id) = queue_row_track_id(list_item.item()) else {
        return;
    };

    // Resolve text and artwork source under a single short borrow, dropped
    // before any work (the splice-driven rebind, the async request) that
    // could re-enter the runtime.
    let resolved = {
        let runtime = runtime.borrow();
        playable_title_and_artist(&runtime, track_id).map(|text| {
            let source = match track_id {
                PlayableId::Library(track_id) => runtime
                    .library_track(track_id)
                    .and_then(|track| track_artwork_source(&runtime, track)),
                PlayableId::AudioCdTrack { .. } => None,
            };
            (text, source)
        })
    };

    let Some(((title_text, artist_text), source)) = resolved else {
        title.set_text("");
        artist.set_text("");
        apply_queue_missing_artwork(&image);
        return;
    };
    title.set_text(&title_text);
    artist.set_text(&artist_text);

    let Some(source) = source else {
        apply_queue_missing_artwork(&image);
        return;
    };
    if let Some(decoded) = artwork_loader.cached(&source) {
        apply_queue_artwork(&image, &decoded);
        return;
    }
    match while_loading {
        CoverWhileLoading::Placeholder => apply_queue_missing_artwork(&image),
        CoverWhileLoading::Current => {}
    }

    // Async decode: only paint if this recycled row still shows a track
    // whose cover is this one when the texture lands — the same track, and
    // its file not moved since.
    let list_item_weak = list_item.downgrade();
    let image_weak = image.downgrade();
    let runtime = runtime.clone();
    let requested = source.clone();
    artwork_loader.request(
        source,
        Box::new(move |decoded| {
            let Some(list_item) = list_item_weak.upgrade() else {
                return;
            };
            let Some(PlayableId::Library(track_id)) = queue_row_track_id(list_item.item()) else {
                return;
            };
            let current = {
                let runtime = runtime.borrow();
                runtime
                    .library_track(track_id)
                    .and_then(|track| track_artwork_source(&runtime, track))
            };
            if current.as_ref() != Some(&requested) {
                return;
            }
            let Some(image) = image_weak.upgrade() else {
                return;
            };
            apply_queue_artwork(&image, &decoded);
        }),
    );
}

/// The title and artist a queue row shows for `playable`, when it is
/// still in the library or on the disc.
fn playable_title_and_artist(
    runtime: &sustain_app_runtime::ApplicationRuntime,
    playable: PlayableId,
) -> Option<(String, String)> {
    match playable {
        PlayableId::Library(track_id) => runtime
            .library_track(track_id)
            .map(|track| (display_title(track), display_artist(&track.metadata))),
        PlayableId::AudioCdTrack { number } => runtime.audio_cd_track(number).map(|track| {
            (
                track.metadata.title.clone().unwrap_or_default(),
                display_artist(&track.metadata),
            )
        }),
    }
}

/// Where the cover of `track`, a library track, is read from.
fn track_artwork_source(
    runtime: &sustain_app_runtime::ApplicationRuntime,
    track: &sustain_app_runtime::Track,
) -> Option<ArtworkSource> {
    runtime.absolute_track_path(track).map(|absolute| {
        ArtworkSource::embedded_track(track.location.path().to_path_buf(), absolute)
    })
}

fn apply_queue_artwork(image: &gtk::Image, decoded: &DecodedArtwork) {
    match decoded
        .tile_texture
        .as_ref()
        .or(decoded.detail_texture.as_ref())
    {
        Some(texture) => {
            image.set_pixel_size(QUEUE_ROW_ARTWORK_SIZE);
            image.set_paintable(Some(texture));
        }
        None => apply_queue_missing_artwork(image),
    }
}

fn apply_queue_missing_artwork(image: &gtk::Image) {
    image.set_pixel_size(QUEUE_ARTWORK_MISSING_ICON_SIZE);
    image.set_icon_name(Some(QUEUE_ARTWORK_MISSING_ICON));
}

/// Tints every other row, starting with the second: the first keeps the
/// popover's own surface, so the arrow above it flows into it (#379).
fn apply_queue_row_tint(row: &gtk::Box, position: u32) {
    set_css_class(row, QUEUE_ROW_TINTED_CLASS, queue_row_is_tinted(position));
}

/// Marks the rows at the two ends of the queue, which keep as much room
/// from the popover's edge above or below them as from its side.
fn apply_queue_row_end(row: &gtk::Box, position: u32, row_count: u32) {
    set_css_class(row, QUEUE_ROW_FIRST_CLASS, position == 0);
    set_css_class(row, QUEUE_ROW_LAST_CLASS, position + 1 == row_count);
}

fn set_css_class(row: &gtk::Box, class: &str, present: bool) {
    if present {
        row.add_css_class(class);
    } else {
        row.remove_css_class(class);
    }
}

fn queue_row_is_tinted(position: u32) -> bool {
    !position.is_multiple_of(2)
}

fn apply_queue_row_kind(row: &gtk::Box, entry: PlaybackQueueEntry) {
    let Some((_, _, _, evict)) = queue_row_widgets(row) else {
        return;
    };
    // A rebound row keeps its place under the pointer, hovered or not.
    let hovered = row.state_flags().contains(gtk::StateFlags::PRELIGHT);
    evict.set_opacity(if hovered { 1.0 } else { 0.0 });
    if entry.is_curated() {
        row.remove_css_class("queue-row-continuation");
    } else {
        row.add_css_class("queue-row-continuation");
    }
}

fn queue_row_widgets(row: &gtk::Box) -> Option<(gtk::Image, gtk::Label, gtk::Label, gtk::Button)> {
    let artwork = row.first_child()?.downcast::<gtk::Box>().ok()?;
    let image = artwork.first_child()?.downcast::<gtk::Image>().ok()?;
    let text = artwork.next_sibling()?.downcast::<gtk::Box>().ok()?;
    let title = text.first_child()?.downcast::<gtk::Label>().ok()?;
    let artist = title.next_sibling()?.downcast::<gtk::Label>().ok()?;
    let evict = text.next_sibling()?.downcast::<gtk::Button>().ok()?;
    Some((image, title, artist, evict))
}

fn queue_row_track_id(item: Option<glib::Object>) -> Option<PlayableId> {
    queue_row_entry(item).map(PlaybackQueueEntry::track_id)
}

fn queue_row_entry(item: Option<glib::Object>) -> Option<PlaybackQueueEntry> {
    let boxed = item?.downcast::<glib::BoxedAnyObject>().ok()?;
    let entry = boxed.try_borrow::<PlaybackQueueEntry>().ok()?;
    Some(*entry)
}

fn drop_after(row: &gtk::Widget, y: f64) -> bool {
    y > f64::from(row.height()) / 2.0
}

fn set_queue_drop_indicator(row: &gtk::Widget, place_after: bool) {
    row.remove_css_class("queue-row-drop-above");
    row.remove_css_class("queue-row-drop-below");
    if place_after {
        row.add_css_class("queue-row-drop-below");
    } else {
        row.add_css_class("queue-row-drop-above");
    }
}

fn clear_queue_drop_indicator(row: &gtk::Widget) {
    row.remove_css_class("queue-row-drop-above");
    row.remove_css_class("queue-row-drop-below");
}

/// Reorder payload prefix, deliberately distinct from the `tracks:`
/// payload the library tables emit so a queue-row drag only ever reorders
/// within the queue and is rejected by playlist/sidebar drop targets.
fn queue_drag_payload(track_id: PlayableId) -> String {
    match track_id {
        PlayableId::Library(track_id) => format!("queue-track:{}", track_id.get()),
        PlayableId::AudioCdTrack { number } => format!("queue-cd-track:{number}"),
    }
}

fn parse_queue_payload(text: &str) -> Option<PlayableId> {
    let (kind, id) = text.split_once(':')?;
    let id = id.trim();
    match kind {
        "queue-track" => id
            .parse::<i64>()
            .ok()
            .and_then(TrackId::new)
            .map(PlayableId::Library),
        "queue-cd-track" => id
            .parse::<u32>()
            .ok()
            .map(|number| PlayableId::AudioCdTrack { number }),
        _ => None,
    }
}

fn peek_queue_payload(target: &gtk::DropTarget) -> Option<PlayableId> {
    let value = target.value()?;
    let text = value.get::<String>().ok()?;
    parse_queue_payload(&text)
}

#[cfg(test)]
mod tests {
    use super::{
        empty_queue_text, parse_queue_payload, popover_start_offset, queue_drag_payload,
        queue_row_is_tinted,
    };
    use gtk::glib;
    use gtk::graphene::Rect;
    use sustain_app_runtime::{PlayableId, TrackId};

    #[test]
    fn the_menu_key_on_the_next_button_opens_the_queue() {
        crate::test_support::with_gtk(|| {
            use gtk::prelude::*;
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            let command_controller: crate::command_controller::SharedCommandController =
                std::rc::Rc::new(crate::command_controller::UiCommandController::new(
                    runtime.clone(),
                ));
            let next = gtk::Button::new();
            let previous = gtk::Button::new();
            let controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            controls.append(&previous);
            controls.append(&next);
            let window = gtk::Window::new();
            window.set_child(Some(&controls));
            window.present();
            let view = super::QueueView::new(
                runtime,
                command_controller,
                crate::test_support::artwork_loader(),
                std::rc::Rc::new(|| {}),
                &next,
                &previous,
                &window,
            );

            let controllers = next.observe_controllers();
            let keys = (0..controllers.n_items())
                .find_map(|index| {
                    controllers
                        .item(index)
                        .and_downcast::<gtk::ShortcutController>()
                })
                .expect("the Next button handles keys");
            let shortcut = keys
                .item(0)
                .and_downcast::<gtk::Shortcut>()
                .expect("a shortcut");
            let trigger = shortcut.trigger().expect("a trigger").to_str();
            assert!(
                trigger.contains("Menu") && trigger.contains("F10"),
                "the context-menu keys, not {trigger}"
            );
            shortcut.action().expect("an action").activate(
                gtk::ShortcutActionFlags::empty(),
                &next,
                None,
            );

            assert!(view.is_open.get(), "the queue opened");
            window.destroy();
        });
    }

    /// A library edit redraws the edited track's queue row in place — the
    /// same row widget, so focus and hover survive — while a track the
    /// runtime dropped from its queue makes the open queue rebuild.
    #[test]
    fn library_changes_redraw_queue_rows_in_place_and_drop_departed_tracks() {
        crate::test_support::with_gtk(|| {
            use gtk::prelude::*;
            use sustain_app_runtime::{
                ApplicationCommand, FieldChange, MetadataChange, PlaybackCommand,
                PlaybackQueueRequest, PlaybackQueueSource,
            };
            let id = |value| TrackId::new(value).expect("valid test track id");
            let root = std::env::temp_dir().join(format!(
                "sustain-ui-test-queue-refresh-{}",
                std::process::id()
            ));
            let runtime = crate::test_support::playable_runtime_with_tracks(
                &root,
                vec![
                    crate::test_support::track(1, "One"),
                    crate::test_support::track(2, "Two"),
                    crate::test_support::track(3, "Three"),
                ],
            );
            for command in [
                PlaybackCommand::PlayTrack {
                    track_id: id(1),
                    queue: PlaybackQueueRequest {
                        source: PlaybackQueueSource::Library,
                        ordered_track_ids: vec![id(1)],
                    },
                },
                PlaybackCommand::EnqueueLast(vec![id(2), id(3)]),
            ] {
                runtime
                    .borrow_mut()
                    .handle_command(ApplicationCommand::Playback(command))
                    .expect("the command runs");
            }
            let (window, view) = open_queue_view(&runtime);
            let row_of = |track: i64| {
                view.list_items
                    .borrow()
                    .iter()
                    .filter_map(glib::WeakRef::upgrade)
                    .find(|list_item| {
                        super::queue_row_track_id(list_item.item()) == Some(track_id(track))
                    })
                    .and_then(|list_item| list_item.child())
                    .and_then(|child| child.downcast::<gtk::Box>().ok())
                    .expect("the track has a bound row")
            };
            let title_of = |row: &gtk::Box| {
                super::queue_row_widgets(row)
                    .expect("a queue row")
                    .1
                    .text()
                    .to_string()
            };
            let row = row_of(2);
            assert_eq!(title_of(&row), "Two");

            runtime
                .borrow_mut()
                .handle_command(ApplicationCommand::UpdateMetadata {
                    track_id: id(2),
                    change: Box::new(MetadataChange {
                        title: FieldChange::Set("Deux".to_owned()),
                        ..MetadataChange::default()
                    }),
                })
                .expect("the title changes");
            view.library_changed(&std::iter::once(id(2)).collect());
            assert_eq!(row_of(2), row, "the row was redrawn, not replaced");
            assert_eq!(title_of(&row), "Deux");

            runtime
                .borrow_mut()
                .handle_command(ApplicationCommand::RemoveTracksFromLibrary {
                    track_ids: vec![id(3)],
                })
                .expect("the track leaves the library");
            view.library_changed(&std::iter::once(id(3)).collect());
            assert_eq!(
                view.contents.store.n_items(),
                1,
                "the departed track's row is gone"
            );
            window.destroy();
            std::fs::remove_dir_all(&root).expect("the library folder is removed");
        });
    }

    /// Every Up Next row's remove control takes clicks before any hover
    /// reveals it: removing an entry rebinds the rows under a pointer
    /// that has not moved, and a click aimed at the control must not
    /// land on the row, where two clicks start the song (#452).
    #[test]
    fn up_next_remove_controls_take_clicks_after_the_rows_rebind() {
        crate::test_support::with_gtk(|| {
            use gtk::prelude::*;
            use sustain_app_runtime::{
                ApplicationCommand, PlaybackCommand, PlaybackQueueRequest, PlaybackQueueSource,
            };
            let id = |value| TrackId::new(value).expect("valid test track id");
            let root = std::env::temp_dir().join(format!(
                "sustain-ui-test-queue-evict-{}",
                std::process::id()
            ));
            let runtime = crate::test_support::playable_runtime_with_tracks(
                &root,
                vec![
                    crate::test_support::track(1, "One"),
                    crate::test_support::track(2, "Two"),
                    crate::test_support::track(3, "Three"),
                ],
            );
            for command in [
                PlaybackCommand::PlayTrack {
                    track_id: id(1),
                    queue: PlaybackQueueRequest {
                        source: PlaybackQueueSource::Library,
                        ordered_track_ids: vec![id(1)],
                    },
                },
                PlaybackCommand::EnqueueLast(vec![id(2), id(3)]),
            ] {
                runtime
                    .borrow_mut()
                    .handle_command(ApplicationCommand::Playback(command))
                    .expect("the command runs");
            }
            let (window, view) = open_queue_view(&runtime);
            let evict_targets = || {
                view.list_items
                    .borrow()
                    .iter()
                    .filter_map(glib::WeakRef::upgrade)
                    // A released list item keeps its item until reused.
                    .filter(|list_item| {
                        list_item.item().is_some()
                            && list_item.item() == view.contents.store.item(list_item.position())
                    })
                    .filter_map(|list_item| list_item.child())
                    .filter_map(|child| child.downcast::<gtk::Box>().ok())
                    .map(|row| super::queue_row_widgets(&row).expect("a queue row").3)
                    .map(|evict| evict.can_target())
                    .collect::<Vec<_>>()
            };
            assert_eq!(evict_targets(), [true, true]);

            runtime
                .borrow_mut()
                .handle_command(ApplicationCommand::Playback(
                    PlaybackCommand::RemoveFromQueue(track_id(2)),
                ))
                .expect("the entry leaves Up Next");
            view.rebuild();
            drain_main_context();
            assert_eq!(evict_targets(), [true]);
            window.destroy();
            std::fs::remove_dir_all(&root).expect("the library folder is removed");
        });
    }

    /// The first row keeps room above it and the last one below it, and
    /// they still do once the queue has changed length.
    #[test]
    fn the_rows_at_the_ends_of_the_queue_are_marked_as_such() {
        crate::test_support::with_gtk(|| {
            use gtk::prelude::*;
            use sustain_app_runtime::{
                ApplicationCommand, PlaybackCommand, PlaybackQueueRequest, PlaybackQueueSource,
            };
            let id = |value| TrackId::new(value).expect("valid test track id");
            let root = std::env::temp_dir()
                .join(format!("sustain-ui-test-queue-ends-{}", std::process::id()));
            let runtime = crate::test_support::playable_runtime_with_tracks(
                &root,
                vec![
                    crate::test_support::track(1, "One"),
                    crate::test_support::track(2, "Two"),
                    crate::test_support::track(3, "Three"),
                    crate::test_support::track(4, "Four"),
                ],
            );
            for command in [
                PlaybackCommand::PlayTrack {
                    track_id: id(1),
                    queue: PlaybackQueueRequest {
                        source: PlaybackQueueSource::Library,
                        ordered_track_ids: vec![id(1)],
                    },
                },
                PlaybackCommand::EnqueueLast(vec![id(2), id(3), id(4)]),
            ] {
                runtime
                    .borrow_mut()
                    .handle_command(ApplicationCommand::Playback(command))
                    .expect("the command runs");
            }
            let (window, view) = open_queue_view(&runtime);
            // Each row's place and whether it is marked first, last.
            let ends = || {
                let mut ends: Vec<(u32, bool, bool)> = view
                    .list_items
                    .borrow()
                    .iter()
                    .filter_map(glib::WeakRef::upgrade)
                    // A released list item keeps its item until reused.
                    .filter(|list_item| {
                        list_item.item().is_some()
                            && list_item.item() == view.contents.store.item(list_item.position())
                    })
                    .filter_map(|list_item| {
                        let row = list_item.child()?;
                        Some((
                            list_item.position(),
                            row.has_css_class(super::QUEUE_ROW_FIRST_CLASS),
                            row.has_css_class(super::QUEUE_ROW_LAST_CLASS),
                        ))
                    })
                    .collect();
                ends.sort_unstable();
                ends
            };
            assert_eq!(
                ends(),
                [(0, true, false), (1, false, false), (2, false, true)]
            );

            for removed in [3, 4] {
                runtime
                    .borrow_mut()
                    .handle_command(ApplicationCommand::Playback(
                        PlaybackCommand::RemoveFromQueue(track_id(removed)),
                    ))
                    .expect("the entry leaves Up Next");
            }
            view.rebuild();
            drain_main_context();
            assert_eq!(ends(), [(0, true, true)]);
            window.destroy();
            std::fs::remove_dir_all(&root).expect("the library folder is removed");
        });
    }

    /// A song coming from the list being played has a remove control
    /// too, the last one included: clicking it takes the song out of
    /// what plays next (#451).
    #[test]
    fn a_continuation_row_is_removed_by_its_control() {
        crate::test_support::with_gtk(|| {
            use gtk::prelude::*;
            use sustain_app_runtime::{
                ApplicationCommand, PlaybackCommand, PlaybackQueueRequest, PlaybackQueueSource,
            };
            let id = |value| TrackId::new(value).expect("valid test track id");
            let root = std::env::temp_dir().join(format!(
                "sustain-ui-test-queue-continuation-{}",
                std::process::id()
            ));
            let runtime = crate::test_support::playable_runtime_with_tracks(
                &root,
                vec![
                    crate::test_support::track(1, "One"),
                    crate::test_support::track(2, "Two"),
                ],
            );
            runtime
                .borrow_mut()
                .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
                    track_id: id(1),
                    queue: PlaybackQueueRequest {
                        source: PlaybackQueueSource::Library,
                        ordered_track_ids: vec![id(1), id(2)],
                    },
                }))
                .expect("the track plays");
            let (window, view) = open_queue_view(&runtime);
            let row = view
                .list_items
                .borrow()
                .iter()
                .filter_map(glib::WeakRef::upgrade)
                .find(|list_item| super::queue_row_track_id(list_item.item()) == Some(track_id(2)))
                .and_then(|list_item| list_item.child())
                .and_then(|child| child.downcast::<gtk::Box>().ok())
                .expect("the continuation row");
            let remove = super::queue_row_widgets(&row).expect("a queue row").3;
            assert!(remove.can_target(), "the control takes clicks");

            remove.emit_clicked();
            drain_main_context();

            assert!(
                runtime
                    .borrow()
                    .playback_queue_upcoming_preview(10)
                    .is_empty(),
                "the song no longer plays next"
            );
            assert_eq!(view.contents.store.n_items(), 0, "its row is gone");
            window.destroy();
            std::fs::remove_dir_all(&root).expect("the library folder is removed");
        });
    }

    /// Tracks dragged out of a track list and dropped on Next join Up
    /// Next, ahead of the list being played (#475).
    #[test]
    fn tracks_dropped_on_next_join_up_next() {
        crate::test_support::with_gtk(|| {
            use gtk::prelude::*;
            use sustain_app_runtime::{
                ApplicationCommand, PlaybackCommand, PlaybackQueueRequest, PlaybackQueueSource,
            };
            let id = |value| TrackId::new(value).expect("valid test track id");
            let root = std::env::temp_dir().join(format!(
                "sustain-ui-test-queue-tracks-drop-{}",
                std::process::id()
            ));
            let runtime = crate::test_support::playable_runtime_with_tracks(
                &root,
                vec![
                    crate::test_support::track(1, "One"),
                    crate::test_support::track(2, "Two"),
                    crate::test_support::track(3, "Three"),
                ],
            );
            runtime
                .borrow_mut()
                .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
                    track_id: id(1),
                    queue: PlaybackQueueRequest {
                        source: PlaybackQueueSource::Library,
                        ordered_track_ids: vec![id(1), id(2), id(3)],
                    },
                }))
                .expect("the track plays");
            let (window, _view) = open_queue_view(&runtime);
            let next = window
                .child()
                .and_then(|controls| controls.last_child())
                .expect("the Next button");
            let controllers = next.observe_controllers();
            let drop_target = (0..controllers.n_items())
                .find_map(|index| controllers.item(index).and_downcast::<gtk::DropTarget>())
                .expect("the Next button takes drops");

            let dropped = drop_target.emit_by_name::<bool>(
                "drop",
                &[
                    &glib::BoxedValue(crate::sidebar::tracks_drag_payload(&[id(3)]).to_value()),
                    &0.0_f64,
                    &0.0_f64,
                ],
            );

            assert!(dropped, "the drop is taken");
            let upcoming = runtime.borrow().playback_queue_upcoming_preview(10);
            assert_eq!(
                upcoming
                    .iter()
                    .map(|entry| entry.track_id())
                    .collect::<Vec<_>>(),
                [track_id(3), track_id(2)]
            );
            assert!(upcoming[0].is_curated(), "the dropped track is queued");
            assert!(
                !drop_target.emit_by_name::<bool>(
                    "drop",
                    &[
                        &glib::BoxedValue("queue-track:2".to_value()),
                        &0.0_f64,
                        &0.0_f64,
                    ],
                ),
                "a queue row is not dropped on Next"
            );
            window.destroy();
            std::fs::remove_dir_all(&root).expect("the library folder is removed");
        });
    }

    /// Clear Queue shows while tracks are queued by hand, and takes out
    /// those only: the tracks coming from the list being played stay
    /// (#455).
    #[test]
    fn clear_queue_removes_the_queued_tracks_and_keeps_the_continuation() {
        crate::test_support::with_gtk(|| {
            use gtk::prelude::*;
            use sustain_app_runtime::{
                ApplicationCommand, PlaybackCommand, PlaybackQueueRequest, PlaybackQueueSource,
            };
            let id = |value| TrackId::new(value).expect("valid test track id");
            let root = std::env::temp_dir().join(format!(
                "sustain-ui-test-queue-clear-{}",
                std::process::id()
            ));
            let runtime = crate::test_support::playable_runtime_with_tracks(
                &root,
                vec![
                    crate::test_support::track(1, "One"),
                    crate::test_support::track(2, "Two"),
                    crate::test_support::track(3, "Three"),
                ],
            );
            for command in [
                PlaybackCommand::PlayTrack {
                    track_id: id(1),
                    queue: PlaybackQueueRequest {
                        source: PlaybackQueueSource::Library,
                        ordered_track_ids: vec![id(1), id(2)],
                    },
                },
                PlaybackCommand::EnqueueNext(vec![id(3)]),
            ] {
                runtime
                    .borrow_mut()
                    .handle_command(ApplicationCommand::Playback(command))
                    .expect("the command runs");
            }
            let (window, view) = open_queue_view(&runtime);
            let clear_queue = &view.contents.clear_queue;
            assert!(clear_queue.is_visible(), "a track is queued");

            clear_queue.emit_clicked();
            drain_main_context();

            let upcoming: Vec<_> = runtime
                .borrow()
                .playback_queue_upcoming_preview(10)
                .into_iter()
                .map(|entry| entry.track_id())
                .collect();
            assert_eq!(upcoming, [track_id(2)], "the continuation stays");
            assert_eq!(view.contents.store.n_items(), 1);
            assert!(!clear_queue.is_visible(), "nothing is queued any more");
            assert_eq!(
                runtime.borrow().playback_state().playable(),
                Some(track_id(1)),
                "the current track plays on"
            );
            window.destroy();
            std::fs::remove_dir_all(&root).expect("the library folder is removed");
        });
    }

    /// A queue view over `runtime`, opened in a window of its own.
    fn open_queue_view(runtime: &crate::SharedRuntime) -> (gtk::Window, super::QueueView) {
        use gtk::prelude::*;
        let command_controller: crate::command_controller::SharedCommandController =
            std::rc::Rc::new(crate::command_controller::UiCommandController::new(
                runtime.clone(),
            ));
        let next = gtk::Button::new();
        let previous = gtk::Button::new();
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        controls.append(&previous);
        controls.append(&next);
        let window = gtk::Window::new();
        window.set_child(Some(&controls));
        window.present();
        let view = super::QueueView::new(
            runtime.clone(),
            command_controller,
            crate::test_support::artwork_loader(),
            std::rc::Rc::new(|| {}),
            &next,
            &previous,
            &window,
        );
        let controllers = next.observe_controllers();
        let keys = (0..controllers.n_items())
            .find_map(|index| {
                controllers
                    .item(index)
                    .and_downcast::<gtk::ShortcutController>()
            })
            .expect("the Next button handles keys");
        keys.item(0)
            .and_downcast::<gtk::Shortcut>()
            .and_then(|shortcut| shortcut.action())
            .expect("the queue shortcut")
            .activate(gtk::ShortcutActionFlags::empty(), &next, None);
        drain_main_context();
        assert!(view.is_open.get(), "the queue opened");
        (window, view)
    }

    /// A track joining the playlist being played joins its continuation,
    /// and the open queue lists it, though no listed track changed.
    #[test]
    fn a_track_joining_the_played_playlist_joins_the_open_queue() {
        crate::test_support::with_gtk(|| {
            use gtk::prelude::*;
            use sustain_app_runtime::{
                ApplicationCommand, PlaybackCommand, PlaybackQueueRequest, PlaybackQueueSource,
            };
            let id = |value| TrackId::new(value).expect("valid test track id");
            let root = std::env::temp_dir()
                .join(format!("sustain-ui-test-queue-join-{}", std::process::id()));
            let runtime = crate::test_support::playable_runtime_with_tracks(
                &root,
                vec![
                    crate::test_support::track(1, "One"),
                    crate::test_support::track(2, "Two"),
                ],
            );
            let run = |command| {
                runtime
                    .borrow_mut()
                    .handle_command(command)
                    .expect("the command runs");
            };
            run(ApplicationCommand::CreatePlaylist {
                name: "Mix".to_owned(),
                parent_folder_id: None,
            });
            let playlist_id = runtime.borrow().playlists()[0].id;
            run(ApplicationCommand::AddTracksToPlaylist {
                playlist_id,
                track_ids: vec![id(1)],
            });
            run(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
                track_id: id(1),
                queue: PlaybackQueueRequest {
                    source: PlaybackQueueSource::Playlist(playlist_id),
                    ordered_track_ids: vec![id(1)],
                },
            }));
            let (window, view) = open_queue_view(&runtime);
            assert_eq!(view.contents.store.n_items(), 0, "nothing is up next");

            run(ApplicationCommand::AddTracksToPlaylist {
                playlist_id,
                track_ids: vec![id(2)],
            });
            view.library_changed(&std::collections::HashSet::new());
            assert_eq!(
                super::queue_row_track_id(view.contents.store.item(0)),
                Some(track_id(2)),
                "the joining track is up next"
            );
            window.destroy();
            std::fs::remove_dir_all(&root).expect("the library folder is removed");
        });
    }

    fn drain_main_context() {
        let context = glib::MainContext::default();
        let mut iterations = 0;
        while context.iteration(false) && iterations < 200 {
            iterations += 1;
        }
    }

    fn track_id(value: i64) -> PlayableId {
        PlayableId::Library(TrackId::new(value).expect("valid test track id"))
    }

    #[test]
    fn queue_payload_round_trips() {
        assert_eq!(
            parse_queue_payload(&queue_drag_payload(track_id(42))),
            Some(track_id(42))
        );
        let disc_track = PlayableId::AudioCdTrack { number: 7 };
        assert_eq!(
            parse_queue_payload(&queue_drag_payload(disc_track)),
            Some(disc_track)
        );
    }

    #[test]
    fn queue_payload_rejects_foreign_prefixes() {
        assert_eq!(parse_queue_payload("tracks:42"), None);
        assert_eq!(parse_queue_payload("playlist:7"), None);
        assert_eq!(parse_queue_payload("queue-track:not-a-number"), None);
    }

    #[test]
    fn the_first_row_is_untinted_then_every_other() {
        let tinted: Vec<bool> = (0..4).map(queue_row_is_tinted).collect();
        assert_eq!(tinted, [false, true, false, true]);
    }

    #[test]
    fn the_popover_starts_a_third_of_the_way_from_the_controls_to_the_window_edge() {
        // Left to right, Previous starts 36 from the window's left edge,
        // Next 100 after it: the popover starts 24 from the edge.
        let previous = Rect::new(36.0, 0.0, 30.0, 42.0);
        let next = Rect::new(136.0, 0.0, 42.0, 42.0);
        assert_eq!(
            popover_start_offset(&next, &previous, 1000.0, gtk::TextDirection::Ltr),
            -112
        );
        assert_eq!(
            popover_start_offset(&previous, &previous, 1000.0, gtk::TextDirection::Ltr),
            -12
        );
        // Right to left, Previous ends 36 from the window's right edge:
        // the popover ends 24 from it.
        let previous = Rect::new(934.0, 0.0, 30.0, 42.0);
        let next = Rect::new(800.0, 0.0, 42.0, 42.0);
        assert_eq!(
            popover_start_offset(&next, &previous, 1000.0, gtk::TextDirection::Rtl),
            134
        );
        assert_eq!(
            popover_start_offset(&previous, &previous, 1000.0, gtk::TextDirection::Rtl),
            12
        );
    }

    #[test]
    fn smart_shuffle_empty_text_explains_on_demand_continuation() {
        assert_eq!(
            empty_queue_text(false),
            ("Nothing up next".to_owned(), None)
        );
        assert_eq!(
            empty_queue_text(true),
            (
                "No manually queued track".to_owned(),
                Some("Enhanced Shuffle will choose the next track.".to_owned())
            )
        );
    }
}
