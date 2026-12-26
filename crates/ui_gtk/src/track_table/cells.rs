// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{cell::Cell, collections::HashSet, rc::Rc};

use gtk::prelude::*;
use gtk::{gdk, glib};
use sustain_app_runtime::{Rating, TrackId};
use sustain_i18n::gettext;

use super::{
    RatingChangedCallback, columns::TrackTableColumn, inline_edit::InlineEditController,
    row::TrackTableRow,
};
use crate::cell_registry::{BindingRegistry, CellBinding};
use crate::rating_stars::RatingStars;
use crate::table_cell::TableCell;
use crate::track_context::{TrackContextActionId, TrackRowContextMenu};

pub(super) const STATUS_COLUMN_WIDTH: i32 = 26;
pub(super) const MIN_PLAYLIST_POSITION_DIGITS: usize = 3;
const STATUS_ICON_SIZE: i32 = 14;
const STATUS_POSITION_START_MARGIN: i32 = 6;
const STATUS_POSITION_ICON_GAP: i32 = 4;
const STATUS_POSITION_END_MARGIN: i32 = 8;
const STATUS_ICON_PLAYING: &str = "audio-volume-high-symbolic";
const STATUS_ICON_MISSING: &str = "dialog-warning-symbolic";
const STATUS_ICON_SKIPPED: &str = "sustain-skipped-when-shuffling-symbolic";

/// Pop `menu` up for the selected tracks on a secondary click on a row of
/// `table`, first selecting the clicked row if it is not part of the
/// selection; or, from the keyboard, on the Menu key or Shift+F10, at the
/// focused row.
///
/// Delete and Backspace run the menu's removal actions on the selection,
/// with the confirmation the menu asks for: Delete moves the files to the
/// Trash; Backspace removes from the playlist where the menu offers that,
/// and from the library elsewhere. A cell that uses those keys itself, a
/// rating or an inline edit, sees them first.
pub(super) fn install_context_menu(
    table: &gtk::ColumnView,
    menu: TrackRowContextMenu,
    selection: gtk::MultiSelection,
) {
    let gesture = gtk::GestureClick::new();
    gesture.set_button(gdk::BUTTON_SECONDARY);
    gesture.set_propagation_phase(gtk::PropagationPhase::Capture);

    let menu_for_click = menu.clone();
    let selection_for_click = selection.clone();
    gesture.connect_released(move |gesture, _n_press, x, y| {
        let Some(table) = gesture.widget().and_downcast::<gtk::ColumnView>() else {
            return;
        };
        let Some(cell) = TableCell::at(&table, x, y) else {
            return;
        };
        let Some(list_item) = cell.list_item() else {
            return;
        };

        gesture.set_state(gtk::EventSequenceState::Claimed);
        let position = list_item.position();
        if position == gtk::INVALID_LIST_POSITION {
            return;
        }
        if !selection_for_click.is_selected(position) {
            selection_for_click.select_item(position, true);
        }
        popup_for_selection(&menu_for_click, &selection_for_click, &table, &cell, x, y);
    });
    table.add_controller(gesture);

    let keys = gtk::ShortcutController::new();
    let menu_for_popup = menu.clone();
    let selection_for_popup = selection.clone();
    keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Menu|<Shift>F10"),
        Some(gtk::CallbackAction::new(move |table, _| {
            // Under the focused row, the one the keyboard is on; under the
            // table's top edge when focus is elsewhere in it.
            let focused = table
                .root()
                .and_then(|root| root.focus())
                .filter(|focus| focus.is_ancestor(table));
            let anchor = focused.as_ref().unwrap_or(table);
            popup_for_selection(
                &menu_for_popup,
                &selection_for_popup,
                anchor,
                anchor,
                0.0,
                f64::from(anchor.height()),
            );
            glib::Propagation::Stop
        })),
    ));
    for (trigger, actions) in [
        ("Delete|KP_Delete", &[TrackContextActionId::MoveToTrash][..]),
        (
            "BackSpace",
            &[
                TrackContextActionId::RemoveFromPlaylist,
                TrackContextActionId::RemoveFromLibrary,
            ],
        ),
    ] {
        let menu = menu.clone();
        let selection = selection.clone();
        keys.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string(trigger),
            Some(gtk::CallbackAction::new(move |_table, _| {
                let track_ids = collect_selected_track_ids(&selection);
                let ran = actions.iter().any(|action| {
                    menu.run_action(*action, &track_ids, super::ordered_track_ids(&selection))
                });
                if ran {
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            })),
        ));
    }
    table.add_controller(keys);
}

/// Pop `menu` up for the selected tracks from `popover_parent`, a widget
/// of the table, at (`x`, `y`) in `point_in`'s coordinates. Nothing
/// selected, nothing to act on: no menu.
fn popup_for_selection(
    menu: &TrackRowContextMenu,
    selection: &gtk::MultiSelection,
    point_in: &impl IsA<gtk::Widget>,
    popover_parent: &impl IsA<gtk::Widget>,
    x: f64,
    y: f64,
) {
    let track_ids = collect_selected_track_ids(selection);
    if track_ids.is_empty() {
        return;
    }
    menu.popup_at_parent(
        track_ids,
        super::ordered_track_ids(selection),
        point_in,
        popover_parent,
        x,
        y,
    );
}

/// Which bound cells a refresh re-derives from their row payload.
#[derive(Clone, Copy)]
pub(super) enum RefreshScope<'a> {
    /// Every bound cell: payloads moved between list items — a re-sort, a
    /// replacement swap — so any cell may now show another row.
    AllRows,
    /// The cells showing one of these tracks, whose payloads were updated
    /// in place. No other cell's content changed.
    Tracks(&'a HashSet<TrackId>),
}

impl RefreshScope<'_> {
    fn includes(self, list_item: &gtk::ListItem) -> bool {
        match self {
            Self::AllRows => true,
            Self::Tracks(track_ids) => {
                row_track_id(list_item.item()).is_some_and(|track_id| track_ids.contains(&track_id))
            }
        }
    }
}

struct CheckBinding {
    item: glib::WeakRef<gtk::ListItem>,
    button: glib::WeakRef<gtk::CheckButton>,
}

impl CellBinding for CheckBinding {
    type Live = (gtk::ListItem, gtk::CheckButton);
    fn upgrade(&self) -> Option<Self::Live> {
        Some((self.item.upgrade()?, self.button.upgrade()?))
    }
}

#[derive(Clone, Default)]
pub(super) struct CheckBindings(BindingRegistry<CheckBinding>);

impl CheckBindings {
    pub(super) fn refresh(&self, scope: RefreshScope<'_>) {
        self.0.for_each_live(|_, (item, button)| {
            if scope.includes(&item) {
                refresh_check(&item, &button);
            }
        });
    }

    pub(super) fn factory(
        &self,
        selection: gtk::MultiSelection,
        changed: impl Fn(Vec<TrackId>, bool) + 'static,
    ) -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();
        let bindings = self.clone();
        let changed = Rc::new(changed);
        factory.connect_setup(move |_, object| {
            let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let cell = new_track_cell(item);
            let button = gtk::CheckButton::new();
            button.set_tooltip_text(Some(&gettext("Include in automatic playback")));
            button.set_valign(gtk::Align::Center);
            button.set_halign(gtk::Align::Center);
            let weak = item.downgrade();
            let changed = changed.clone();
            let selection = selection.clone();
            button.connect_toggled(move |button| {
                let Some(item) = weak.upgrade() else { return };
                let Some((id, checked)) = check_state(&item) else {
                    return;
                };
                if button.is_active() == checked {
                    return;
                }
                let ids = if selection.is_selected(item.position()) {
                    collect_selected_track_ids(&selection)
                } else {
                    vec![id]
                };
                changed(ids, button.is_active());
                refresh_check(&item, button);
            });
            cell.append(&button);
            item.set_child(Some(&cell));
            bindings.0.push(CheckBinding {
                item: item.downgrade(),
                button: button.downgrade(),
            });
        });
        factory.connect_bind(|_, object| {
            let Some(item) = object.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            if let Some(button) = item
                .child()
                .and_then(|cell| cell.first_child())
                .and_downcast::<gtk::CheckButton>()
            {
                refresh_check(item, &button);
            }
        });
        factory
    }
}

fn check_state(item: &gtk::ListItem) -> Option<(TrackId, bool)> {
    let object = item.item().and_downcast::<glib::BoxedAnyObject>()?;
    let row = object.try_borrow::<TrackTableRow>().ok()?;
    Some((row.track_id?, row.checked))
}

fn refresh_check(item: &gtk::ListItem, button: &gtk::CheckButton) {
    if let Some((_, checked)) = check_state(item) {
        button.set_active(checked);
    }
    restyle_cell_of(button, item);
}

struct StatusBinding {
    list_item: glib::WeakRef<gtk::ListItem>,
    content: glib::WeakRef<gtk::Box>,
    pair: glib::WeakRef<gtk::Box>,
    icon: glib::WeakRef<gtk::Image>,
    position: glib::WeakRef<gtk::Label>,
}

impl CellBinding for StatusBinding {
    type Live = (gtk::ListItem, gtk::Box, gtk::Box, gtk::Image, gtk::Label);

    fn upgrade(&self) -> Option<Self::Live> {
        Some((
            self.list_item.upgrade()?,
            self.content.upgrade()?,
            self.pair.upgrade()?,
            self.icon.upgrade()?,
            self.position.upgrade()?,
        ))
    }
}

#[derive(Clone, Default)]
pub(super) struct StatusBindings(BindingRegistry<StatusBinding>);

impl StatusBindings {
    /// Re-derive every bound status icon: the playing track or a missing
    /// flag changed, the row payloads did not.
    pub(super) fn refresh_icons(&self, playing_track_id: Option<TrackId>) {
        self.0.for_each_live(|_, (list_item, _, _, icon, _)| {
            refresh_status_icon(&list_item, &icon, playing_track_id);
        });
    }

    /// Re-derive the status cells in `scope` from their row payload: the
    /// icon, the playlist position number when shown, and the row band.
    pub(super) fn refresh(
        &self,
        scope: RefreshScope<'_>,
        playing_track_id: Option<TrackId>,
        show_playlist_position: bool,
    ) {
        self.0
            .for_each_live(|_, (list_item, content, pair, icon, position)| {
                if scope.includes(&list_item) {
                    refresh_status_cell(
                        &list_item,
                        &content,
                        &pair,
                        &icon,
                        &position,
                        playing_track_id,
                        show_playlist_position,
                    );
                    restyle_cell_of(&content, &list_item);
                }
            });
    }
}

struct TextBinding {
    list_item: glib::WeakRef<gtk::ListItem>,
    cell: glib::WeakRef<TableCell>,
    column: TrackTableColumn,
}

impl CellBinding for TextBinding {
    type Live = (gtk::ListItem, TableCell);

    fn upgrade(&self) -> Option<Self::Live> {
        Some((self.list_item.upgrade()?, self.cell.upgrade()?))
    }
}

#[derive(Clone, Default)]
pub(super) struct TextBindings(BindingRegistry<TextBinding>);

impl TextBindings {
    /// The list item of the row whose text cells sit inside `widget`. GTK
    /// does not expose which row holds keyboard focus; asking with the
    /// focused row widget answers that.
    pub(super) fn row_within(&self, widget: &gtk::Widget) -> Option<gtk::ListItem> {
        self.0
            .find_map_live(|_, (list_item, cell)| cell.is_ancestor(widget).then_some(list_item))
    }

    /// Re-derive the text cells in `scope` from their row payload.
    pub(super) fn refresh(&self, scope: RefreshScope<'_>) {
        self.0.for_each_live(|binding, (list_item, cell)| {
            if scope.includes(&list_item) {
                refresh_text_cell(&list_item, &cell, binding.column);
            }
        });
    }
}

struct RatingBinding {
    list_item: glib::WeakRef<gtk::ListItem>,
    stars: glib::WeakRef<RatingStars>,
}

impl CellBinding for RatingBinding {
    type Live = (gtk::ListItem, RatingStars);

    fn upgrade(&self) -> Option<Self::Live> {
        Some((self.list_item.upgrade()?, self.stars.upgrade()?))
    }
}

#[derive(Clone, Default)]
pub(super) struct RatingBindings(BindingRegistry<RatingBinding>);

impl RatingBindings {
    /// The width a rating cell needs to show its stars whole, read from a
    /// realized one; `None` while none is.
    pub(super) fn natural_width(&self) -> Option<i32> {
        let mut width = None;
        self.0.for_each_live(|_, (_, stars)| {
            if width.is_none() {
                let (_, natural, _, _) = stars.measure(gtk::Orientation::Horizontal, -1);
                width = Some(natural + stars.margin_start() + stars.margin_end());
            }
        });
        width
    }

    /// Re-derive the rating cells in `scope` from their row payload.
    pub(super) fn refresh(&self, scope: RefreshScope<'_>) {
        self.0.for_each_live(|_, (list_item, stars)| {
            if scope.includes(&list_item) {
                refresh_rating_cell(&list_item, &stars);
            }
        });
    }
}

struct FillerBinding {
    list_item: glib::WeakRef<gtk::ListItem>,
    cell: glib::WeakRef<TableCell>,
}

impl CellBinding for FillerBinding {
    type Live = (gtk::ListItem, TableCell);

    fn upgrade(&self) -> Option<Self::Live> {
        Some((self.list_item.upgrade()?, self.cell.upgrade()?))
    }
}

/// The filler cells, which show nothing but their row's band.
#[derive(Clone, Default)]
pub(super) struct FillerBindings(BindingRegistry<FillerBinding>);

impl FillerBindings {
    /// Re-derive the band of the filler cells in `scope` from their row
    /// payload.
    pub(super) fn refresh(&self, scope: RefreshScope<'_>) {
        self.0.for_each_live(|_, (list_item, cell)| {
            if scope.includes(&list_item) {
                apply_row_style(&cell, &list_item);
            }
        });
    }
}

pub(super) fn build_status_column(
    playing_track_id: Rc<Cell<Option<TrackId>>>,
    show_playlist_position: Rc<Cell<bool>>,
    bindings: StatusBindings,
) -> gtk::ColumnViewColumn {
    let factory = build_status_cell_factory(playing_track_id, show_playlist_position, bindings);
    let table_column = gtk::ColumnViewColumn::new(None, Some(factory));
    table_column.set_resizable(false);
    table_column.set_fixed_width(STATUS_COLUMN_WIDTH);
    table_column.set_visible(true);
    table_column
}

/// Width of the leading `#` column in regular playlists: room for a status
/// icon right beside `digits` (at least [`MIN_PLAYLIST_POSITION_DIGITS`])
/// tabular digits at the active song-list font size.
pub(super) fn playlist_position_column_width(digits: usize) -> i32 {
    let digits = digits.max(MIN_PLAYLIST_POSITION_DIGITS);
    let probe = gtk::Label::new(None);
    probe.add_css_class("track-table-playlist-position");
    probe.add_css_class("track-table-playlist-position-sample");
    let digits_width = ['0', '8', '9']
        .into_iter()
        .map(|digit| {
            let sample: String = std::iter::repeat_n(digit, digits).collect();
            probe.set_text(&sample);
            probe.measure(gtk::Orientation::Horizontal, -1).1
        })
        .max()
        .unwrap_or(0);
    (STATUS_POSITION_START_MARGIN
        + STATUS_ICON_SIZE
        + STATUS_POSITION_ICON_GAP
        + digits_width
        + STATUS_POSITION_END_MARGIN)
        .max(STATUS_COLUMN_WIDTH)
}

pub(super) fn build_text_cell_factory(
    column: TrackTableColumn,
    bindings: TextBindings,
    inline_edit: Option<InlineEditController>,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let inline_edit_for_setup = inline_edit.clone();
    let editable_field = column.editable_field();
    let bindings_for_setup = bindings.clone();
    factory.connect_setup(move |_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };

        let cell = new_track_text_cell(list_item, column.xalign());
        list_item.set_child(Some(&cell));

        // Editable columns on an inline-editing table register their cells,
        // which the table's edit click and Tab hops look up.
        if let (Some(controller), Some(field)) = (inline_edit_for_setup.as_ref(), editable_field) {
            controller.register_editable_cell(list_item, &cell, field);
        }

        bindings_for_setup.0.push(TextBinding {
            list_item: list_item.downgrade(),
            cell: cell.downgrade(),
            column,
        });
    });

    // A cell about to be recycled to another row must not keep an open
    // editor: commit and close it first so the entry is gone before the
    // slot is reused. Unbind also precedes teardown, so this hook covers a
    // cell being destroyed mid-edit too — there is deliberately no
    // teardown hook (see `cell_registry`).
    let inline_edit_for_unbind = inline_edit;
    factory.connect_unbind(move |_factory, item| {
        let Some(controller) = inline_edit_for_unbind.as_ref() else {
            return;
        };
        let Some(cell) = item
            .downcast_ref::<gtk::ListItem>()
            .and_then(|list_item| list_item.child())
            .and_downcast::<TableCell>()
        else {
            return;
        };
        controller.finish_if_editing_cell(&cell);
    });

    factory.connect_bind(move |_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(cell) = list_item.child().and_downcast::<TableCell>() else {
            return;
        };
        apply_row_style(&cell, list_item);

        let Some(row_object) = list_item
            .item()
            .and_then(|item| item.downcast::<glib::BoxedAnyObject>().ok())
        else {
            return;
        };
        let Ok(row) = row_object.try_borrow::<TrackTableRow>() else {
            return;
        };

        cell.set_text(&column.text(&row));
    });

    factory
}

pub(super) fn build_rating_cell_factory(
    bindings: RatingBindings,
    rating_changed: Option<RatingChangedCallback>,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    let rating_changed_for_setup = rating_changed;
    let bindings_for_setup = bindings;
    factory.connect_setup(move |_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };

        let cell = new_track_cell(list_item);
        let stars = RatingStars::new();
        stars.set_margin_start(6);
        stars.set_margin_end(6);
        stars.set_halign(gtk::Align::End);
        stars.set_valign(gtk::Align::Center);
        if let Some(rating_changed) = rating_changed_for_setup.clone() {
            let list_item = list_item.downgrade();
            stars.connect_rating_chosen(move |stars, rating| {
                let Some(track_id) = list_item
                    .upgrade()
                    .and_then(|list_item| row_track_id(list_item.item()))
                else {
                    return;
                };
                if rating_changed(track_id, rating) {
                    stars.set_rating(rating);
                }
            });
        }

        cell.append(&stars);
        list_item.set_child(Some(&cell));
        bindings_for_setup.0.push(RatingBinding {
            list_item: list_item.downgrade(),
            stars: stars.downgrade(),
        });
    });

    factory.connect_bind(|_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(cell) = list_item.child().and_downcast::<TableCell>() else {
            return;
        };
        apply_row_style(&cell, list_item);
        if let Some(stars) = cell.first_child().and_downcast::<RatingStars>() {
            stars.set_rating(row_rating(list_item.item()));
        }
    });

    factory
}

pub(super) fn build_filler_column(bindings: FillerBindings) -> gtk::ColumnViewColumn {
    let table_column = gtk::ColumnViewColumn::new(None, Some(build_filler_factory(bindings)));
    table_column.set_expand(true);
    table_column.set_resizable(false);
    table_column.set_visible(true);
    table_column
}

fn build_status_cell_factory(
    playing_track_id: Rc<Cell<Option<TrackId>>>,
    show_playlist_position: Rc<Cell<bool>>,
    bindings: StatusBindings,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();

    let bindings_for_setup = bindings.clone();
    factory.connect_setup(move |_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };

        let cell = new_track_cell(list_item);

        let content = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        content.set_hexpand(true);
        content.set_valign(gtk::Align::Center);

        // `pair` holds the icon directly beside the position number so the
        // two stay snug together when right-aligned in regular playlists,
        // and centered when icon-only elsewhere.
        let pair = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        pair.set_hexpand(true);
        pair.set_halign(gtk::Align::Center);
        pair.set_valign(gtk::Align::Center);

        let icon = gtk::Image::new();
        icon.set_pixel_size(STATUS_ICON_SIZE);
        icon.set_halign(gtk::Align::Center);
        icon.set_valign(gtk::Align::Center);
        icon.add_css_class("track-table-status-icon");

        let position = gtk::Label::new(None);
        position.set_xalign(1.0);
        position.set_valign(gtk::Align::Center);
        position.set_single_line_mode(true);
        position.add_css_class("track-table-playlist-position");
        position.set_visible(false);

        pair.append(&icon);
        pair.append(&position);
        content.append(&pair);
        cell.append(&content);

        list_item.set_child(Some(&cell));

        bindings_for_setup.0.push(StatusBinding {
            list_item: list_item.downgrade(),
            content: content.downgrade(),
            pair: pair.downgrade(),
            icon: icon.downgrade(),
            position: position.downgrade(),
        });
    });

    let playing_for_bind = playing_track_id;
    let show_position_for_bind = show_playlist_position;
    factory.connect_bind(move |_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(cell) = list_item.child().and_downcast::<TableCell>() else {
            return;
        };
        apply_row_style(&cell, list_item);

        let Some(content) = cell.first_child().and_downcast::<gtk::Box>() else {
            return;
        };
        let Some(pair) = content.first_child().and_downcast::<gtk::Box>() else {
            return;
        };
        let Some(icon) = pair.first_child().and_downcast::<gtk::Image>() else {
            return;
        };
        let Some(position) = icon.next_sibling().and_downcast::<gtk::Label>() else {
            return;
        };
        refresh_status_cell(
            list_item,
            &content,
            &pair,
            &icon,
            &position,
            playing_for_bind.get(),
            show_position_for_bind.get(),
        );
    });

    factory
}

fn build_filler_factory(bindings: FillerBindings) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };

        let cell = new_track_cell(list_item);
        list_item.set_child(Some(&cell));
        bindings.0.push(FillerBinding {
            list_item: list_item.downgrade(),
            cell: cell.downgrade(),
        });
    });

    factory.connect_bind(move |_factory, item| {
        let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(cell) = list_item.child().and_downcast::<TableCell>() else {
            return;
        };
        apply_row_style(&cell, list_item);
    });

    factory
}

/// A track-table cell that shows the widget its factory appends — rating
/// stars, a status icon, or nothing for the filler column.
fn new_track_cell(list_item: &gtk::ListItem) -> TableCell {
    track_cell(list_item, TableCell::new(list_item))
}

/// A track-table cell that shows a text aligned to `xalign`.
fn new_track_text_cell(list_item: &gtk::ListItem, xalign: f32) -> TableCell {
    track_cell(list_item, TableCell::with_text(list_item, xalign))
}

/// `cell`, kept banded along with its row. A selected row needs nothing
/// from its cells: the stylesheet reads the row's own `:selected` state.
fn track_cell(list_item: &gtk::ListItem, cell: TableCell) -> TableCell {
    cell.add_css_class("track-table-cell");
    install_cell_row_style_sync(list_item, &cell);
    cell
}

fn install_cell_row_style_sync(list_item: &gtk::ListItem, cell: &TableCell) {
    let cell_for_position = cell.clone();
    list_item.connect_position_notify(move |list_item| {
        apply_row_style(&cell_for_position, list_item);
    });
}

/// Collect selected track ids from the table selection in model order.
/// Rows without a track id are ignored.
pub(super) fn collect_selected_track_ids(selection: &gtk::MultiSelection) -> Vec<TrackId> {
    let bitset = selection.selection();
    let Some((iter, first)) = gtk::BitsetIter::init_first(&bitset) else {
        return Vec::new();
    };

    std::iter::once(first)
        .chain(iter)
        .filter_map(|position| row_track_id(selection.item(position)))
        .collect()
}

pub(crate) fn row_track_id(item: Option<glib::Object>) -> Option<TrackId> {
    let row_object = item?.downcast::<glib::BoxedAnyObject>().ok()?;
    let row = row_object.try_borrow::<TrackTableRow>().ok()?;
    row.track_id
}

fn refresh_text_cell(list_item: &gtk::ListItem, cell: &TableCell, column: TrackTableColumn) {
    let Some(row_object) = list_item
        .item()
        .and_then(|item| item.downcast::<glib::BoxedAnyObject>().ok())
    else {
        cell.set_text("");
        return;
    };
    let Ok(row) = row_object.try_borrow::<TrackTableRow>() else {
        return;
    };
    cell.set_text(&column.text(&row));
    drop(row);
    apply_row_style(cell, list_item);
}

fn row_rating(item: Option<glib::Object>) -> Rating {
    item.and_downcast::<glib::BoxedAnyObject>()
        .and_then(|row_object| {
            let row = row_object.try_borrow::<TrackTableRow>().ok()?;
            Rating::new(row.rating)
        })
        .unwrap_or_else(Rating::unrated)
}

fn refresh_rating_cell(list_item: &gtk::ListItem, stars: &RatingStars) {
    stars.set_rating(row_rating(list_item.item()));
    restyle_cell_of(stars, list_item);
}

fn refresh_status_cell(
    list_item: &gtk::ListItem,
    content: &gtk::Box,
    pair: &gtk::Box,
    icon: &gtk::Image,
    position: &gtk::Label,
    playing_track_id: Option<TrackId>,
    show_playlist_position: bool,
) {
    refresh_status_icon(list_item, icon, playing_track_id);
    let was_showing = content.has_css_class("track-table-status-with-position");
    if show_playlist_position != was_showing {
        if show_playlist_position {
            content.add_css_class("track-table-status-with-position");
            pair.set_halign(gtk::Align::End);
            position.set_visible(true);
        } else {
            content.remove_css_class("track-table-status-with-position");
            pair.set_halign(gtk::Align::Center);
            position.set_visible(false);
            if !position.text().is_empty() {
                position.set_text("");
            }
        }
    }
    if show_playlist_position {
        let text = row_playlist_position_text(list_item.item());
        if position.text().as_str() != text {
            position.set_text(&text);
        }
    }
}

fn row_playlist_position_text(item: Option<glib::Object>) -> String {
    item.and_downcast::<glib::BoxedAnyObject>()
        .and_then(|row_object| {
            let row = row_object.try_borrow::<TrackTableRow>().ok()?;
            row.placement
                .playlist_position
                .map(|position| (u64::from(position) + 1).to_string())
        })
        .unwrap_or_default()
}

fn refresh_status_icon(
    list_item: &gtk::ListItem,
    icon: &gtk::Image,
    playing_track_id: Option<TrackId>,
) {
    let Some(row_object) = list_item
        .item()
        .and_then(|item| item.downcast::<glib::BoxedAnyObject>().ok())
    else {
        clear_status_icon(icon);
        return;
    };
    let Ok(row) = row_object.try_borrow::<TrackTableRow>() else {
        clear_status_icon(icon);
        return;
    };

    // One icon at a time: a missing file matters most, and the playing
    // track needs no word that a shuffle passes over it.
    let shown = if row.is_missing {
        Some((STATUS_ICON_MISSING, "track-table-status-missing"))
    } else if matches!(
        (row.track_id, playing_track_id),
        (Some(track_id), Some(playing_id)) if track_id == playing_id
    ) {
        Some((STATUS_ICON_PLAYING, "track-table-status-playing"))
    } else if row.skipped_when_shuffling {
        Some((STATUS_ICON_SKIPPED, "track-table-status-skipped"))
    } else {
        None
    };
    drop(row);
    match shown {
        Some((icon_name, class)) => show_status_icon(icon, icon_name, class),
        None => clear_status_icon(icon),
    }
}

const STATUS_ICON_CLASSES: [&str; 3] = [
    "track-table-status-missing",
    "track-table-status-playing",
    "track-table-status-skipped",
];

/// Show `icon_name` styled by `class`. Only what differs from the icon's
/// current state is touched: setting an icon name re-resolves the icon
/// and resizes the image even when the name is unchanged.
fn show_status_icon(icon: &gtk::Image, icon_name: &str, class: &str) {
    for other in STATUS_ICON_CLASSES
        .into_iter()
        .filter(|other| *other != class)
    {
        icon.remove_css_class(other);
    }
    icon.add_css_class(class);
    if icon.icon_name().as_deref() != Some(icon_name) {
        icon.set_icon_name(Some(icon_name));
        icon.set_tooltip_text(
            (icon_name == STATUS_ICON_SKIPPED)
                .then(|| gettext("Skipped when shuffling"))
                .as_deref(),
        );
    }
    icon.set_visible(true);
}

fn clear_status_icon(icon: &gtk::Image) {
    for class in STATUS_ICON_CLASSES {
        icon.remove_css_class(class);
    }
    if icon.icon_name().is_some() {
        icon.set_icon_name(None);
        icon.set_tooltip_text(None);
    }
    icon.set_visible(false);
}

/// Re-apply the row band to the track cell holding `content`, whose row
/// payload may have changed in place (a Duplicates group band, say).
fn restyle_cell_of(content: &impl IsA<gtk::Widget>, list_item: &gtk::ListItem) {
    if let Some(cell) = content.parent().and_downcast::<TableCell>() {
        apply_row_style(&cell, list_item);
    }
}

fn apply_row_style(cell: &TableCell, list_item: &gtk::ListItem) {
    let (checked, group_band) = list_item
        .item()
        .and_then(|item| item.downcast::<glib::BoxedAnyObject>().ok())
        .and_then(|row| {
            let row = row.try_borrow::<TrackTableRow>().ok()?;
            Some((row.checked, row.placement.group_band))
        })
        .unwrap_or((true, None));
    if checked {
        cell.remove_css_class("dim-label");
    } else {
        cell.add_css_class("dim-label");
    }
    cell.set_banded(group_band.unwrap_or_else(|| list_item.position().is_multiple_of(2)));
}

#[cfg(test)]
mod tests {
    use gtk::glib;
    use gtk::prelude::*;

    use super::super::{
        RowDropPosition, build_track_table, drag_drop::drop_position_from_offset,
        row::TrackTableRow,
    };
    use crate::track_context::{
        TrackContextAction, TrackContextActionSet, TrackContextInvocationState, TrackRowContextMenu,
    };
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    #[test]
    fn the_menu_key_opens_the_track_menu_for_the_selection() {
        crate::test_support::with_gtk(|| {
            let window = gtk::Window::new();
            let menu = TrackRowContextMenu::new(
                TrackContextActionSet::new(Vec::new()),
                window.clone(),
                TrackContextInvocationState::default(),
            );
            let table = build_track_table(
                vec![TrackTableRow::test_row(1)],
                None,
                Some(menu),
                None,
                None,
                None,
            );
            window.set_default_size(700, 260);
            window.set_child(Some(&table.widget()));
            window.present();
            let context = glib::MainContext::default();
            while context.iteration(false) {}
            table.selection.select_item(0, true);

            let controllers = table.table.observe_controllers();
            let keys = (0..controllers.n_items())
                .filter_map(|index| {
                    controllers
                        .item(index)
                        .and_downcast::<gtk::ShortcutController>()
                })
                .find_map(|keys| {
                    let shortcut = keys.item(0).and_downcast::<gtk::Shortcut>()?;
                    let trigger = shortcut.trigger()?.to_str();
                    (trigger.contains("Menu") && trigger.contains("F10")).then_some(shortcut)
                })
                .expect("the table opens its menu from the context-menu keys");
            keys.action().expect("an action").activate(
                gtk::ShortcutActionFlags::empty(),
                &table.table,
                None,
            );

            let opened = crate::test_support::descendants(&table.widget())
                .iter()
                .any(|widget| widget.type_().name() == "GtkPopoverMenu");
            assert!(opened, "the track menu opened");
            window.destroy();
        });
    }

    /// The action of the table's shortcut whose trigger names `key`.
    fn table_key_action(table: &gtk::ColumnView, key: &str) -> gtk::ShortcutAction {
        let controllers = table.observe_controllers();
        (0..controllers.n_items())
            .filter_map(|index| {
                controllers
                    .item(index)
                    .and_downcast::<gtk::ShortcutController>()
            })
            .flat_map(|keys| {
                (0..keys.n_items())
                    .filter_map(move |index| keys.item(index).and_downcast::<gtk::Shortcut>())
            })
            .find(|shortcut| {
                shortcut
                    .trigger()
                    .is_some_and(|trigger| trigger.to_str().contains(key))
            })
            .and_then(|shortcut| shortcut.action())
            .expect("the table binds the key")
    }

    #[test]
    fn backspace_removes_the_selection_from_the_playlist_where_the_menu_offers_it() {
        crate::test_support::with_gtk(|| {
            let window = gtk::Window::new();
            let in_playlist = Rc::new(Cell::new(true));
            let removed = Rc::new(RefCell::new(Vec::new()));
            let removed_for_action = removed.clone();
            let in_playlist_for_action = in_playlist.clone();
            let menu = TrackRowContextMenu::new(
                TrackContextActionSet::new(vec![TrackContextAction::remove_from_playlist(
                    Rc::new(move |invocation| {
                        removed_for_action
                            .borrow_mut()
                            .extend(invocation.selected_track_ids);
                    }),
                    Rc::new(move |_| in_playlist_for_action.get()),
                )]),
                window.clone(),
                TrackContextInvocationState::default(),
            );
            let table = build_track_table(
                vec![TrackTableRow::test_row(1), TrackTableRow::test_row(2)],
                None,
                Some(menu),
                None,
                None,
                None,
            );
            window.set_child(Some(&table.widget()));
            let backspace = table_key_action(&table.table, "BackSpace");
            let press =
                || backspace.activate(gtk::ShortcutActionFlags::empty(), &table.table, None);

            assert!(!press(), "nothing selected, nothing to remove");

            table.selection.select_item(1, true);
            assert!(press());
            assert_eq!(*removed.borrow(), [table.selected_track_ids()[0]]);

            // Outside a playlist the menu does not offer the removal, and
            // this menu has no other: the key is left to whoever wants it.
            in_playlist.set(false);
            assert!(!press());
            assert_eq!(removed.borrow().len(), 1);
            window.destroy();
        });
    }

    #[test]
    fn drop_position_splits_row_height_in_half() {
        assert_eq!(drop_position_from_offset(4.0, 40), RowDropPosition::Above);
        assert_eq!(drop_position_from_offset(20.0, 40), RowDropPosition::Below);
        assert_eq!(drop_position_from_offset(39.9, 40), RowDropPosition::Below);
    }

    #[test]
    fn drop_position_falls_back_to_above_for_zero_height() {
        // A cell with no measured height (transient layout state) cannot
        // produce a meaningful split; defaulting to Above keeps motion
        // deterministic until the row size is known.
        assert_eq!(drop_position_from_offset(10.0, 0), RowDropPosition::Above);
    }
}
