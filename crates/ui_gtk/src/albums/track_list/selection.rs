// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The tracks selected in the track lists of an album view (#507).

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use gtk::gdk;
use gtk::prelude::*;
use sustain_app_runtime::TrackId;

use super::{AlbumTrackRow, row_at, row_track_id};
use crate::cell_registry::BindingRegistry;

/// The class of a selected track's row, which `app.css` outlines in the
/// colour of the row's text: the cover's, on an album tinted in its
/// colours.
const SELECTED_CLASS: &str = "album-track-selected";

/// The tracks selected in the track lists of an album view, one selection
/// over every list the view shows: the open album's two columns in an
/// Albums grid, the columns of all the artist's albums in the Artists
/// view.
///
/// A click selects a track, a Ctrl-click adds it or takes it out, and a
/// Shift-click selects the tracks from the last one clicked to it, in the
/// order the view lists them. Up and Down select the track before or after
/// the last one clicked or moved to, and extend the selection with Shift.
/// A right-click acts on the selection, and so do Song Info and the other
/// actions on the selected tracks. Escape, a click beside the tracks, and
/// playing one select none.
#[derive(Clone, Default)]
pub(crate) struct AlbumTrackSelection {
    picked: Rc<RefCell<Picked>>,
    /// The rows of every list sharing the selection, to mark the selected.
    rows: BindingRegistry<AlbumTrackRow>,
}

impl AlbumTrackSelection {
    /// Mark `row` as its track is selected, now and on every change.
    pub(super) fn register_row(&self, row: AlbumTrackRow) {
        self.rows.push(row);
    }

    /// Mark `row`, which now shows `track_id`, as that track is selected.
    pub(super) fn mark_row(&self, row: &gtk::Widget, track_id: TrackId) {
        mark(row, self.picked.borrow().tracks.contains(&track_id));
    }

    /// Select as a click on `track_id`, `modifiers` held, does in a view
    /// listing its tracks in `order`.
    pub(super) fn click(&self, track_id: TrackId, modifiers: gdk::ModifierType, order: &[TrackId]) {
        self.picked.borrow_mut().click(
            track_id,
            modifiers.contains(gdk::ModifierType::CONTROL_MASK),
            modifiers.contains(gdk::ModifierType::SHIFT_MASK),
            order,
        );
        self.mark_rows();
    }

    /// Select as Down, `forward`, or Up does, with Shift held to `extend`
    /// the selection: the track after or before the last one clicked or
    /// moved to, or `focused`, the track whose row has the focus, when
    /// there is none. The track selected, to move the focus to; `None` at
    /// either end of `order`.
    pub(super) fn step(
        &self,
        focused: Option<TrackId>,
        forward: bool,
        extend: bool,
        order: &[TrackId],
    ) -> Option<TrackId> {
        let target = self.picked.borrow().step_target(focused, forward, order)?;
        self.picked.borrow_mut().click(target, false, extend, order);
        self.mark_rows();
        Some(target)
    }

    /// Give the keyboard focus to the row of `track_id`, if a list shows it.
    pub(super) fn focus_row(&self, track_id: TrackId) {
        let row = self.rows.find_map_live(|_, (row, list_item)| {
            (row_track_id(list_item.item()) == Some(track_id)).then_some(row)
        });
        // The list's item widget around the row is what takes the focus.
        if let Some(item) = row.and_then(|row| row.parent()) {
            item.grab_focus();
        }
    }

    /// Select no track on a press in `area` beside the tracks' rows: on the
    /// album's cover, its title, the space between the lists.
    pub(crate) fn clear_on_press_beside(&self, area: &impl IsA<gtk::Widget>) {
        // Watched before any widget in `area` handles the press, which
        // could claim it, and left to them.
        let press = gtk::GestureClick::new();
        press.set_button(gdk::BUTTON_PRIMARY);
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        let selection = self.clone();
        press.connect_pressed(move |gesture, _, x, y| {
            if let Some(area) = gesture.widget()
                && row_at(&selection.rows, &area, x, y).is_none()
            {
                selection.clear();
            }
        });
        area.add_controller(press);
    }

    /// Select `track_id` alone, unless it is selected: a right-click acts
    /// on the selection when it lands on it, and on its own track when not.
    pub(super) fn select_for_menu(&self, track_id: TrackId) {
        if self.picked.borrow().tracks.contains(&track_id) {
            return;
        }
        self.picked.borrow_mut().click(track_id, false, false, &[]);
        self.mark_rows();
    }

    /// The selected tracks among `order`, in its order.
    pub(crate) fn selected_in(&self, order: &[TrackId]) -> Vec<TrackId> {
        let picked = self.picked.borrow();
        order
            .iter()
            .copied()
            .filter(|track_id| picked.tracks.contains(track_id))
            .collect()
    }

    /// Select every track of `order`.
    pub(crate) fn select_all(&self, order: &[TrackId]) {
        *self.picked.borrow_mut() = Picked {
            tracks: order.iter().copied().collect(),
            anchor: order.first().copied(),
            cursor: order.last().copied(),
        };
        self.mark_rows();
    }

    /// Select no track. Whether any was selected.
    pub(crate) fn clear(&self) -> bool {
        if self.picked.replace(Picked::default()).tracks.is_empty() {
            return false;
        }
        self.mark_rows();
        true
    }

    fn mark_rows(&self) {
        let picked = self.picked.borrow();
        self.rows.for_each_live(|_, (row, list_item)| {
            let selected = row_track_id(list_item.item())
                .is_some_and(|track_id| picked.tracks.contains(&track_id));
            mark(&row, selected);
        });
    }
}

fn mark(row: &gtk::Widget, selected: bool) {
    if selected {
        row.add_css_class(SELECTED_CLASS);
    } else {
        row.remove_css_class(SELECTED_CLASS);
    }
}

/// The selected tracks, where a Shift-click selects from, and where the
/// arrow keys move from.
#[derive(Debug, Default)]
struct Picked {
    tracks: HashSet<TrackId>,
    /// The track last clicked without Shift.
    anchor: Option<TrackId>,
    /// The track last clicked or moved to.
    cursor: Option<TrackId>,
}

impl Picked {
    /// Select as a click on `track_id` does, adding to the selection or
    /// taking from it with `toggle` (Ctrl), selecting from the anchor to
    /// it with `extend` (Shift), in `order`.
    fn click(&mut self, track_id: TrackId, toggle: bool, extend: bool, order: &[TrackId]) {
        self.cursor = Some(track_id);
        let range = self
            .anchor
            .filter(|_| extend)
            .and_then(|anchor| span(order, anchor, track_id));
        match range {
            Some(range) => {
                if !toggle {
                    self.tracks.clear();
                }
                self.tracks.extend(range.iter().copied());
            }
            None if toggle => {
                if !self.tracks.remove(&track_id) {
                    self.tracks.insert(track_id);
                }
                self.anchor = Some(track_id);
            }
            None => {
                self.tracks = HashSet::from([track_id]);
                self.anchor = Some(track_id);
            }
        }
    }

    /// The track an arrow key selects: the one after the cursor in
    /// `order`, `forward`, or before it; `focused` without a cursor.
    fn step_target(
        &self,
        focused: Option<TrackId>,
        forward: bool,
        order: &[TrackId],
    ) -> Option<TrackId> {
        let Some(cursor) = self.cursor.filter(|cursor| order.contains(cursor)) else {
            return focused;
        };
        let position = order.iter().position(|track_id| *track_id == cursor)?;
        let target = if forward {
            position.checked_add(1)?
        } else {
            position.checked_sub(1)?
        };
        order.get(target).copied()
    }
}

/// The tracks of `order` from `from` to `to`, both included, whichever
/// comes first; `None` when `order` lists either not.
fn span(order: &[TrackId], from: TrackId, to: TrackId) -> Option<&[TrackId]> {
    let from = order.iter().position(|track_id| *track_id == from)?;
    let to = order.iter().position(|track_id| *track_id == to)?;
    order.get(from.min(to)..=from.max(to))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(id: i64) -> TrackId {
        TrackId::new(id).expect("valid test track id")
    }

    fn ids(ids: &[i64]) -> Vec<TrackId> {
        ids.iter().map(|&value| id(value)).collect()
    }

    fn selected(picked: &Picked, order: &[TrackId]) -> Vec<TrackId> {
        order
            .iter()
            .copied()
            .filter(|track_id| picked.tracks.contains(track_id))
            .collect()
    }

    #[test]
    fn a_click_selects_a_track_alone_and_ctrl_adds_or_takes_one() {
        let order = ids(&[1, 2, 3, 4]);
        let mut picked = Picked::default();
        picked.click(id(2), false, false, &order);
        picked.click(id(3), false, false, &order);
        assert_eq!(selected(&picked, &order), ids(&[3]));

        picked.click(id(1), true, false, &order);
        assert_eq!(selected(&picked, &order), ids(&[1, 3]));
        picked.click(id(3), true, false, &order);
        assert_eq!(selected(&picked, &order), ids(&[1]));
    }

    #[test]
    fn shift_selects_from_the_last_track_clicked_either_way() {
        let order = ids(&[1, 2, 3, 4, 5]);
        let mut picked = Picked::default();
        picked.click(id(4), false, false, &order);
        picked.click(id(2), false, true, &order);
        assert_eq!(selected(&picked, &order), ids(&[2, 3, 4]));

        // The range moves with the next Shift-click, from the same track.
        picked.click(id(5), false, true, &order);
        assert_eq!(selected(&picked, &order), ids(&[4, 5]));

        // Ctrl and Shift add the range to what is selected.
        picked.click(id(1), true, false, &order);
        picked.click(id(2), true, true, &order);
        assert_eq!(selected(&picked, &order), ids(&[1, 2, 4, 5]));
    }

    #[test]
    fn arrows_move_from_the_last_track_clicked_and_shift_extends() {
        let order = ids(&[1, 2, 3, 4]);
        let mut picked = Picked::default();
        assert_eq!(
            picked.step_target(Some(id(2)), true, &order),
            Some(id(2)),
            "with nothing clicked, the focused track first"
        );

        picked.click(id(2), false, false, &order);
        let down = picked
            .step_target(None, true, &order)
            .expect("a track below");
        picked.click(down, false, true, &order);
        let down = picked
            .step_target(None, true, &order)
            .expect("a track below");
        picked.click(down, false, true, &order);
        assert_eq!(selected(&picked, &order), ids(&[2, 3, 4]));
        assert_eq!(picked.step_target(None, true, &order), None, "the last");

        let up = picked
            .step_target(None, false, &order)
            .expect("a track above");
        picked.click(up, false, false, &order);
        assert_eq!(selected(&picked, &order), ids(&[3]));
    }

    #[test]
    fn shift_with_nothing_clicked_before_selects_the_track_alone() {
        let order = ids(&[1, 2, 3]);
        let mut picked = Picked::default();
        picked.click(id(3), false, true, &order);
        assert_eq!(selected(&picked, &order), ids(&[3]));
    }
}
