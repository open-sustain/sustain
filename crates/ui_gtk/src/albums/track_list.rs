// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use sustain_app_runtime::{PlaybackQueueRequest, PlaybackQueueSource, TrackId};

use super::{
    ensure_shuffle_disabled,
    model::{AlbumTrackViewModel, duration_text, track_number_text},
};
use crate::{
    PlaybackChangedCallback,
    cell_registry::{BindingRegistry, CellBinding},
    command_controller::SharedCommandController,
    missing_track::{LocateMissingTrackCallback, play_track_or_offer_locate},
    track_context::TrackRowContextMenu,
};

const STATUS_ICON_SIZE: i32 = 14;
const NUMBER_OR_STATUS_CELL_WIDTH: i32 = 24;
const TRACK_NUMBER_MIN_CHARS: i32 = 2;
const TRACK_TITLE_MAX_CHARS: i32 = 56;
const STATUS_ICON_PLAYING: &str = "audio-volume-high-symbolic";
const STATUS_ICON_MISSING: &str = "dialog-warning-symbolic";

mod selection;

pub(crate) use selection::AlbumTrackSelection;

/// An album's track list: number, title and duration rows, which play on
/// double-click or Enter and offer the track menu on right-click. A click
/// selects a track in the selection the view's lists share
/// ([`AlbumTrackSelection`]), which the menu acts on; GTK's own selection
/// is not used, as it could not span the lists.
#[derive(Clone)]
pub(crate) struct AlbumTrackListView {
    widget: gtk::ScrolledWindow,
    store: gio::ListStore,
    /// What activating a row plays, from that row on.
    queue: Rc<RefCell<PlaybackQueueRequest>>,
    playing_track_id: Rc<Cell<Option<TrackId>>>,
    rows: AlbumTrackRows,
}

impl AlbumTrackListView {
    pub(crate) fn new(
        context_menu: TrackRowContextMenu,
        selection: AlbumTrackSelection,
        command_controller: SharedCommandController,
        playback_changed: PlaybackChangedCallback,
        locate_missing_track: LocateMissingTrackCallback,
    ) -> Self {
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let no_selection = gtk::NoSelection::new(Some(store.clone()));
        let queue = Rc::new(RefCell::new(PlaybackQueueRequest {
            source: PlaybackQueueSource::Album,
            ordered_track_ids: Vec::new(),
        }));
        let playing_track_id = Rc::new(Cell::new(None));

        let rows = AlbumTrackRows::new(context_menu, selection, queue.clone());
        let factory = build_row_factory(rows.clone(), playing_track_id.clone());

        let list = gtk::ListView::new(Some(no_selection.clone()), Some(factory));
        list.add_css_class("album-track-table");
        list.set_show_separators(false);
        list.set_single_click_activate(false);
        list.set_hexpand(true);
        list.set_vexpand(false);
        rows.install_controllers(&list);

        let queue_for_activate = queue.clone();
        let selection_for_activate = rows.selection.clone();
        list.connect_activate(move |_list, position| {
            let Some(track_id) = row_track_id(no_selection.item(position)) else {
                return;
            };
            // Playing leaves no track selected: the selection is there to
            // act on tracks, and a double-click, which plays, selects its
            // track on its first press.
            selection_for_activate.clear();
            ensure_shuffle_disabled(&command_controller);
            play_track_or_offer_locate(
                &command_controller,
                track_id,
                queue_for_activate.borrow().clone(),
                &playback_changed,
                &locate_missing_track,
            );
        });

        // `GtkListView` implements `GtkScrollable` and expects to live inside a
        // `GtkScrolledWindow`. Wrap it in a non-scrolling one with
        // `propagate-natural-height` so the list requests the full height of
        // its rows and the enclosing view's scroller handles overflow.
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Never);
        scroller.set_propagate_natural_height(true);
        scroller.set_propagate_natural_width(false);
        scroller.set_hexpand(true);
        scroller.set_vexpand(false);
        scroller.add_css_class("album-track-table-scroller");
        scroller.set_child(Some(&list));

        Self {
            widget: scroller,
            store,
            queue,
            playing_track_id,
            rows,
        }
    }

    pub(crate) fn widget(&self) -> gtk::ScrolledWindow {
        self.widget.clone()
    }

    /// List `tracks`. Activating one plays `queue` from it: the album, or
    /// whatever wider list the view shows the album in.
    pub(crate) fn set_tracks(&self, tracks: &[AlbumTrackViewModel], queue: PlaybackQueueRequest) {
        let rows: Vec<glib::BoxedAnyObject> = tracks
            .iter()
            .map(|track| glib::BoxedAnyObject::new(track.clone()))
            .collect();
        *self.queue.borrow_mut() = queue;
        self.store.splice(0, self.store.n_items(), &rows);
    }

    /// Mark the row of the playing track, if listed, with the speaker.
    pub(crate) fn set_playing_track_id(&self, playing_track_id: Option<TrackId>) {
        if self.playing_track_id.replace(playing_track_id) == playing_track_id {
            return;
        }
        self.rows.rows.for_each_live(|_, (row, list_item)| {
            let Some((status_icon, number, _, _)) =
                row.downcast_ref::<gtk::Box>().and_then(row_widgets)
            else {
                return;
            };
            refresh_status_icon(&list_item, &status_icon, &number, playing_track_id);
        });
    }
}

fn build_row_factory(
    rows: AlbumTrackRows,
    playing_track_id: Rc<Cell<Option<TrackId>>>,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();

    // The album-detail palette classes are always added; they are inert
    // until the detail panel installs the artwork-derived palette
    // provider display-wide (which happens asynchronously once the cover
    // decodes, #107). Albums without artwork never install a provider, so
    // the classes simply resolve to the default theme.
    let rows_for_setup = rows.clone();
    factory.connect_setup(move |_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        row.add_css_class("album-track-row");
        row.set_hexpand(true);

        // First cell: track number, replaced by speaker (playing) or
        // warning (missing) icon when one of those states applies. The
        // icon and the number live in the same Box; visibility is toggled
        // in `refresh_status_icon` so only one is shown at a time and the
        // cell width stays stable.
        let number_or_status = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        number_or_status.add_css_class("album-track-number-cell");
        number_or_status.set_halign(gtk::Align::End);
        number_or_status.set_valign(gtk::Align::Center);
        number_or_status.set_size_request(NUMBER_OR_STATUS_CELL_WIDTH, -1);

        let status_icon = gtk::Image::new();
        status_icon.set_pixel_size(STATUS_ICON_SIZE);
        status_icon.set_halign(gtk::Align::End);
        status_icon.set_valign(gtk::Align::Center);
        status_icon.add_css_class("track-table-status-icon");
        status_icon.set_visible(false);
        number_or_status.append(&status_icon);

        let number = gtk::Label::new(None);
        number.add_css_class("album-track-number");
        number.set_xalign(1.0);
        number.set_width_chars(TRACK_NUMBER_MIN_CHARS);
        number.add_css_class("album-detail-palette-muted");
        number_or_status.append(&number);

        row.append(&number_or_status);

        let title = gtk::Label::new(None);
        title.add_css_class("album-track-title");
        title.set_xalign(0.0);
        title.set_hexpand(true);
        title.set_width_chars(1);
        title.set_max_width_chars(TRACK_TITLE_MAX_CHARS);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title.add_css_class("album-detail-palette-primary");
        row.append(&title);

        let duration = gtk::Label::new(None);
        duration.add_css_class("album-track-duration");
        duration.set_xalign(1.0);
        duration.add_css_class("album-detail-palette-muted");
        row.append(&duration);

        rows_for_setup.register_row(list_item, &row);

        list_item.set_child(Some(&row));
    });

    factory.connect_bind(move |_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(row) = list_item
            .child()
            .and_then(|child| child.downcast::<gtk::Box>().ok())
        else {
            return;
        };
        let Some((status_icon, number, title, duration)) = row_widgets(&row) else {
            return;
        };
        let Some(row_object) = list_item
            .item()
            .and_then(|item| item.downcast::<glib::BoxedAnyObject>().ok())
        else {
            return;
        };
        let Ok(track) = row_object.try_borrow::<AlbumTrackViewModel>() else {
            return;
        };

        number.set_text(&track_number_text(&track));
        title.set_text(&track.title);
        duration.set_text(&duration_text(track.duration_seconds));

        sync_missing_class(&title, track.is_missing);
        rows.selection.mark_row(row.upcast_ref(), track.id);
        drop(track);

        refresh_status_icon(list_item, &status_icon, &number, playing_track_id.get());
    });

    factory
}

fn row_widgets(row: &gtk::Box) -> Option<(gtk::Image, gtk::Label, gtk::Label, gtk::Label)> {
    let number_or_status = row.first_child()?.downcast::<gtk::Box>().ok()?;
    let status = number_or_status
        .first_child()?
        .downcast::<gtk::Image>()
        .ok()?;
    let number = status.next_sibling()?.downcast::<gtk::Label>().ok()?;
    let title = number_or_status
        .next_sibling()?
        .downcast::<gtk::Label>()
        .ok()?;
    let duration = title.next_sibling()?.downcast::<gtk::Label>().ok()?;
    Some((status, number, title, duration))
}

fn sync_missing_class(title: &gtk::Label, is_missing: bool) {
    if is_missing {
        title.add_css_class("album-track-missing");
    } else {
        title.remove_css_class("album-track-missing");
    }
}

fn row_track_id(item: Option<glib::Object>) -> Option<TrackId> {
    let row_object = item?.downcast::<glib::BoxedAnyObject>().ok()?;
    let track = row_object.try_borrow::<AlbumTrackViewModel>().ok()?;
    Some(track.id)
}

/// The rows of a track list, what a click on one selects and the menu a
/// right-click on one pops up.
#[derive(Clone)]
struct AlbumTrackRows {
    menu: TrackRowContextMenu,
    selection: AlbumTrackSelection,
    queue: Rc<RefCell<PlaybackQueueRequest>>,
    rows: BindingRegistry<AlbumTrackRow>,
}

impl AlbumTrackRows {
    fn new(
        menu: TrackRowContextMenu,
        selection: AlbumTrackSelection,
        queue: Rc<RefCell<PlaybackQueueRequest>>,
    ) -> Self {
        Self {
            menu,
            selection,
            queue,
            rows: BindingRegistry::default(),
        }
    }

    fn install_controllers(&self, list: &gtk::ListView) {
        // Watched before the row handles the press, and left to it: the
        // row still takes focus, and plays on a double-click.
        let click = gtk::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let rows = self.clone();
        click.connect_pressed(move |gesture, n_press, x, y| {
            if n_press == 1
                && let Some(list) = gesture.widget()
            {
                rows.click(&list, x, y, gesture.current_event_state());
            }
        });
        list.add_controller(click);

        let context_click = gtk::GestureClick::new();
        context_click.set_button(gdk::BUTTON_SECONDARY);
        context_click.set_propagation_phase(gtk::PropagationPhase::Capture);
        let rows = self.clone();
        context_click.connect_released(move |gesture, _n_press, x, y| {
            if let Some(list) = gesture.widget()
                && rows.popup_menu(&list, x, y)
            {
                gesture.set_state(gtk::EventSequenceState::Claimed);
            }
        });
        list.add_controller(context_click);

        // Watched before the list's own bindings, which move the focus
        // without selecting.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let rows = self.clone();
        keys.connect_key_pressed(
            move |controller, key, _, modifiers| match controller.widget() {
                Some(list) if rows.key_pressed(&list, key, modifiers) => glib::Propagation::Stop,
                _ => glib::Propagation::Proceed,
            },
        );
        list.add_controller(keys);
    }

    /// Select as `key`, `modifiers` held, does in `list`: Up and Down move
    /// the selection, Shift extends it, Escape clears it. Whether the key
    /// did.
    fn key_pressed(&self, list: &gtk::Widget, key: gdk::Key, modifiers: gdk::ModifierType) -> bool {
        let extend = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
        if !(modifiers - gdk::ModifierType::SHIFT_MASK).is_empty() {
            return false;
        }
        let forward = match key {
            gdk::Key::Down | gdk::Key::KP_Down => true,
            gdk::Key::Up | gdk::Key::KP_Up => false,
            gdk::Key::Escape if !extend => return self.selection.clear(),
            _ => return false,
        };
        let focused = list.focus_child().and_then(|item| {
            self.rows.find_map_live(|_, (row, list_item)| {
                (row.parent().as_ref() == Some(&item))
                    .then(|| row_track_id(list_item.item()))
                    .flatten()
            })
        });
        let order = self.queue.borrow().ordered_track_ids.clone();
        if let Some(track_id) = self.selection.step(focused, forward, extend, &order) {
            self.selection.focus_row(track_id);
        }
        // At either end too: the arrows move the selection, never the
        // focus alone.
        true
    }

    /// Select as a click at `x`, `y` in `list`, `modifiers` held, does.
    fn click(&self, list: &gtk::Widget, x: f64, y: f64, modifiers: gdk::ModifierType) {
        let Some(track_id) = self
            .row_at(list, x, y)
            .and_then(|(_, list_item)| row_track_id(list_item.item()))
        else {
            return;
        };
        self.selection
            .click(track_id, modifiers, &self.queue.borrow().ordered_track_ids);
    }

    /// Pop the track menu up at `x`, `y` in `list`, for the selection if
    /// the row there is selected, for its track alone if not. Whether a
    /// row is there.
    fn popup_menu(&self, list: &gtk::Widget, x: f64, y: f64) -> bool {
        let Some((row, list_item)) = self.row_at(list, x, y) else {
            return false;
        };
        let Some(track_id) = row_track_id(list_item.item()) else {
            return false;
        };
        self.selection.select_for_menu(track_id);
        let ordered_track_ids = self.queue.borrow().ordered_track_ids.clone();
        let track_ids = self.selection.selected_in(&ordered_track_ids);
        // Parented on the row rather than the list: a popover takes its
        // size from its parent's layout, which a GtkListView, laying its
        // rows out itself, never runs, so the menu would keep whatever
        // size it first measured (#507).
        self.menu
            .popup_at_parent(track_ids, ordered_track_ids, list, &row, x, y);
        true
    }

    fn register_row(&self, list_item: &gtk::ListItem, row: &gtk::Box) {
        let row = || AlbumTrackRow {
            widget: row.clone().upcast::<gtk::Widget>().downgrade(),
            list_item: list_item.downgrade(),
        };
        self.rows.push(row());
        self.selection.register_row(row());
    }

    /// The row at `x`, `y` in `list`, and the list item it shows.
    fn row_at(&self, list: &gtk::Widget, x: f64, y: f64) -> Option<(gtk::Widget, gtk::ListItem)> {
        row_at(&self.rows, list, x, y)
    }
}

/// The row among `rows` at `x`, `y` in `area`, and the list item it shows.
fn row_at(
    rows: &BindingRegistry<AlbumTrackRow>,
    area: &gtk::Widget,
    x: f64,
    y: f64,
) -> Option<(gtk::Widget, gtk::ListItem)> {
    let mut current = area.pick(x, y, gtk::PickFlags::DEFAULT);
    while let Some(widget) = current {
        if let Some(hit) =
            rows.find_map_live(|_, (row, list_item)| (row == widget).then_some((row, list_item)))
        {
            return Some(hit);
        }
        current = widget.parent();
    }
    None
}

/// A row of a track list, and the list item it shows.
struct AlbumTrackRow {
    widget: glib::WeakRef<gtk::Widget>,
    list_item: glib::WeakRef<gtk::ListItem>,
}

impl CellBinding for AlbumTrackRow {
    type Live = (gtk::Widget, gtk::ListItem);

    fn upgrade(&self) -> Option<Self::Live> {
        Some((self.widget.upgrade()?, self.list_item.upgrade()?))
    }
}

fn refresh_status_icon(
    list_item: &gtk::ListItem,
    icon: &gtk::Image,
    number: &gtk::Label,
    playing_track_id: Option<TrackId>,
) {
    let Some(row_object) = list_item
        .item()
        .and_then(|item| item.downcast::<glib::BoxedAnyObject>().ok())
    else {
        clear_status_icon(icon, number);
        return;
    };
    let Ok(track) = row_object.try_borrow::<AlbumTrackViewModel>() else {
        clear_status_icon(icon, number);
        return;
    };

    icon.remove_css_class("track-table-status-playing");
    icon.remove_css_class("track-table-status-missing");

    if track.is_missing {
        icon.set_icon_name(Some(STATUS_ICON_MISSING));
        icon.add_css_class("track-table-status-missing");
        icon.set_visible(true);
        number.set_visible(false);
        return;
    }

    if matches!(playing_track_id, Some(playing_id) if track.id == playing_id) {
        icon.set_icon_name(Some(STATUS_ICON_PLAYING));
        icon.add_css_class("track-table-status-playing");
        icon.set_visible(true);
        number.set_visible(false);
        return;
    }

    clear_status_icon(icon, number);
}

fn clear_status_icon(icon: &gtk::Image, number: &gtk::Label) {
    icon.set_icon_name(None);
    icon.set_visible(false);
    number.set_visible(true);
}

#[cfg(test)]
#[allow(clippy::panic, reason = "test failures use panic! to report context")]
mod tests {
    use std::path::PathBuf;
    use std::rc::Rc;

    use gtk::prelude::*;
    use sustain_app_runtime::{PlaybackQueueRequest, PlaybackQueueSource, TrackId};

    use super::{AlbumTrackListView, AlbumTrackSelection, AlbumTrackViewModel};
    use crate::command_controller::UiCommandController;
    use crate::test_support;
    use crate::track_context::{
        TrackContextActionSet, TrackContextInvocationState, TrackRowContextMenu,
    };

    fn id(id: i64) -> TrackId {
        TrackId::new(id).expect("valid test track id")
    }

    fn track(track_id: i64) -> AlbumTrackViewModel {
        AlbumTrackViewModel {
            id: id(track_id),
            file_path: PathBuf::from(format!("/music/{track_id}.flac")),
            title: format!("Track {track_id}"),
            disc_number: None,
            track_number: u32::try_from(track_id).ok(),
            duration_seconds: 180,
            is_missing: false,
        }
    }

    fn wait_until(reached: impl Fn() -> bool) {
        let context = gtk::glib::MainContext::default();
        for _ in 0..1000 {
            if reached() {
                break;
            }
            context.iteration(true);
        }
        assert!(reached(), "the track list never got there");
    }

    /// The row showing `track_id`, and its middle in `list`'s coordinates.
    fn row_of(
        view: &AlbumTrackListView,
        list: &gtk::Widget,
        track_id: i64,
    ) -> (gtk::Widget, f64, f64) {
        let row = view
            .rows
            .rows
            .find_map_live(|_, (row, list_item)| {
                (super::row_track_id(list_item.item()) == Some(id(track_id))).then_some(row)
            })
            .unwrap_or_else(|| panic!("no row shows track {track_id}"));
        let middle = row
            .compute_point(
                list,
                &gtk::graphene::Point::new(row.width() as f32 / 2.0, row.height() as f32 / 2.0),
            )
            .expect("the row is in the list");
        (row, f64::from(middle.x()), f64::from(middle.y()))
    }

    fn selected_rows(view: &AlbumTrackListView) -> Vec<TrackId> {
        let mut selected = Vec::new();
        view.rows.rows.for_each_live(|_, (row, list_item)| {
            if row.has_css_class("album-track-selected")
                && let Some(track_id) = super::row_track_id(list_item.item())
            {
                selected.push(track_id);
            }
        });
        selected.sort_unstable();
        selected
    }

    /// A list of tracks 1 to 4 in `window`, laid out, the selection its
    /// clicks make, the order it lists them in, and the list widget.
    fn shown_list(
        window: &gtk::Window,
    ) -> (
        AlbumTrackListView,
        AlbumTrackSelection,
        Vec<TrackId>,
        gtk::Widget,
    ) {
        let runtime = test_support::runtime_with_tracks(Vec::new());
        let selection = AlbumTrackSelection::default();
        let view = AlbumTrackListView::new(
            TrackRowContextMenu::new(
                TrackContextActionSet::new(Vec::new()),
                window.clone(),
                TrackContextInvocationState::default(),
            ),
            selection.clone(),
            Rc::new(UiCommandController::new(runtime)),
            Rc::new(|| {}),
            Rc::new(|_, _| {}),
        );
        let order: Vec<TrackId> = (1..=4).map(id).collect();
        view.set_tracks(
            &(1..=4).map(track).collect::<Vec<_>>(),
            PlaybackQueueRequest {
                source: PlaybackQueueSource::Album,
                ordered_track_ids: order.clone(),
            },
        );
        window.set_default_size(400, 300);
        window.set_child(Some(&view.widget()));
        window.present();
        let list = view.widget().child().expect("the scroller holds the list");
        wait_until(|| {
            view.rows
                .rows
                .find_map_live(|_, (row, _)| (row.height() > 0).then_some(()))
                .is_some()
        });
        (view, selection, order, list)
    }

    #[test]
    fn clicks_select_tracks_and_a_right_click_opens_the_menu_on_its_row() {
        test_support::with_gtk(|| {
            let window = gtk::Window::new();
            let (view, selection, order, list) = shown_list(&window);

            let (_, x, y) = row_of(&view, &list, 2);
            view.rows
                .click(&list, x, y, gtk::gdk::ModifierType::empty());
            let (_, x, y) = row_of(&view, &list, 4);
            view.rows
                .click(&list, x, y, gtk::gdk::ModifierType::SHIFT_MASK);
            assert_eq!(selection.selected_in(&order), vec![id(2), id(3), id(4)]);
            assert_eq!(selected_rows(&view), vec![id(2), id(3), id(4)]);

            // A right-click on a track outside the selection acts on it
            // alone; its menu is a child of its row, which sizes it.
            let (row, x, y) = row_of(&view, &list, 1);
            assert!(view.rows.popup_menu(&list, x, y));
            assert_eq!(selection.selected_in(&order), vec![id(1)]);
            assert_eq!(selected_rows(&view), vec![id(1)]);
            assert!(
                test_support::descendants(&row)
                    .iter()
                    .any(|child| child.is::<gtk::PopoverMenu>()),
                "the menu is parented on the row"
            );

            window.destroy();
        });
    }

    #[test]
    fn arrows_move_the_selection_escape_clears_it_and_playing_selects_none() {
        test_support::with_gtk(|| {
            let window = gtk::Window::new();
            let (view, selection, order, list) = shown_list(&window);
            let key = |key, modifiers| view.rows.key_pressed(&list, key, modifiers);
            let none = gtk::gdk::ModifierType::empty();
            let shift = gtk::gdk::ModifierType::SHIFT_MASK;

            let (_, x, y) = row_of(&view, &list, 2);
            view.rows.click(&list, x, y, none);
            assert!(key(gtk::gdk::Key::Down, none));
            assert_eq!(selection.selected_in(&order), vec![id(3)]);
            let (row, _, _) = row_of(&view, &list, 3);
            assert_eq!(list.focus_child(), row.parent(), "the focus follows");
            assert!(key(gtk::gdk::Key::Down, shift));
            assert_eq!(selected_rows(&view), vec![id(3), id(4)]);
            assert!(key(gtk::gdk::Key::Down, shift), "kept at the end");
            assert_eq!(selected_rows(&view), vec![id(3), id(4)]);

            assert!(key(gtk::gdk::Key::Escape, none));
            assert_eq!(selected_rows(&view), Vec::<TrackId>::new());
            assert!(
                !key(gtk::gdk::Key::Escape, none),
                "with nothing selected, Escape is left to the view"
            );

            // A double-click selects its track on its first press, then
            // plays it, which leaves none selected.
            let (_, x, y) = row_of(&view, &list, 1);
            view.rows.click(&list, x, y, none);
            list.emit_by_name::<()>("activate", &[&0_u32]);
            assert_eq!(selected_rows(&view), Vec::<TrackId>::new());

            window.destroy();
        });
    }
}
