// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Double-clicking a column's divider fits the column to its widest value
//! (#449).
//!
//! GTK's own double-click there sets the column to its natural width,
//! which a table cell keeps to a few characters so that a new text only
//! redraws it, and the click also reaches the header and sorts the
//! column. The table claims the double-click before GTK sees it.

use std::cell::Cell;
use std::collections::HashSet;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use super::{ManagedColumn, RatingBindings, TrackTableColumn, TrackTableRow};
use crate::table_cell::fitting_text_width;

/// Half the strip around a divider that GTK resizes the column from.
const DIVIDER_REACH: f32 = 4.0;

/// The widest a fitted column grows, however long its longest value.
const MAX_FITTED_WIDTH: i32 = 480;

pub(super) fn install_column_fit(
    table: &gtk::ColumnView,
    managed_columns: Rc<Vec<ManagedColumn>>,
    store: gio::ListStore,
    rating_bindings: RatingBindings,
) {
    // GTK's column resize claims every press on a divider, which resets
    // the click count of any other gesture: the second press of a
    // double-click on a divider is told from the first by hand.
    let last_divider_press: Rc<Cell<Option<DividerPress>>> = Rc::new(Cell::new(None));
    let gesture = gtk::GestureClick::new();
    gesture.set_button(gtk::gdk::BUTTON_PRIMARY);
    gesture.set_propagation_phase(gtk::PropagationPhase::Capture);
    gesture.connect_pressed(move |gesture, _n_press, x, y| {
        let Some(table) = gesture.widget().and_downcast::<gtk::ColumnView>() else {
            return;
        };
        let Some((index, managed, title)) = managed_columns
            .iter()
            .enumerate()
            .filter(|(_, managed)| managed.column.is_visible() && managed.column.is_resizable())
            .find_map(|(index, managed)| {
                let title = column_title(&table, &managed.column)?;
                on_divider(&table, &title, x, y).then_some((index, managed, title))
            })
        else {
            last_divider_press.set(None);
            return;
        };
        let press = DividerPress {
            column: index,
            time: gesture.current_event_time(),
            x,
            y,
        };
        let previous = last_divider_press.replace(Some(press));
        if !previous.is_some_and(|previous| press.doubles(previous, &table.settings())) {
            return;
        }
        last_divider_press.set(None);
        gesture.set_state(gtk::EventSequenceState::Claimed);
        fit_column(&table, managed, &title, &store, &rating_bindings);
    });
    table.add_controller(gesture);
}

/// Set `managed` to the width that shows its heading, in `title`, and
/// every row's value in `store` whole, up to [`MAX_FITTED_WIDTH`].
fn fit_column(
    table: &gtk::ColumnView,
    managed: &ManagedColumn,
    title: &gtk::Widget,
    store: &gio::ListStore,
    rating_bindings: &RatingBindings,
) {
    let cells_width = if managed.kind == TrackTableColumn::Rating {
        // Every row shows the same stars.
        rating_bindings.natural_width().unwrap_or(0)
    } else {
        let texts: HashSet<String> = (0..store.n_items())
            .filter_map(|position| store.item(position).and_downcast::<glib::BoxedAnyObject>())
            .filter_map(|row| {
                row.try_borrow::<TrackTableRow>()
                    .ok()
                    .map(|row| managed.kind.text(&row))
            })
            .collect();
        fitting_text_width(table, texts.iter().map(String::as_str), MAX_FITTED_WIDTH)
    };
    managed
        .column
        .set_fixed_width(cells_width.max(title_width(title)).min(MAX_FITTED_WIDTH));
}

/// A press on the divider of the managed column at `column`.
#[derive(Clone, Copy)]
struct DividerPress {
    column: usize,
    time: u32,
    x: f64,
    y: f64,
}

impl DividerPress {
    /// Whether this press makes a double-click with `previous`, by the
    /// desktop's double-click time and distance.
    fn doubles(self, previous: Self, settings: &gtk::Settings) -> bool {
        let distance = f64::from(settings.gtk_double_click_distance());
        self.column == previous.column
            && self.time.wrapping_sub(previous.time)
                <= u32::try_from(settings.gtk_double_click_time()).unwrap_or(0)
            && (self.x - previous.x).abs() <= distance
            && (self.y - previous.y).abs() <= distance
    }
}

/// The header title of `column`. The header is the table's first child,
/// and holds a title for each column, which shows the column's heading.
/// The titles are found by heading, not by place: a column dragged across
/// the header and dropped back where it was keeps its title last.
fn column_title(table: &gtk::ColumnView, column: &gtk::ColumnViewColumn) -> Option<gtk::Widget> {
    let heading = column.title()?;
    let header = table.first_child()?;
    std::iter::successors(header.first_child(), gtk::Widget::next_sibling).find(|title| {
        title_content(title)
            .and_then(|content| content.first_child())
            .and_downcast::<gtk::Label>()
            .is_some_and(|label| label.label() == heading)
    })
}

/// What `title` shows: its heading and sort indicator.
fn title_content(title: &gtk::Widget) -> Option<gtk::Widget> {
    title.first_child()
}

/// The width `title` needs to show its heading and sort indicator whole.
/// A title reports its column's width as its own, so its content is
/// measured, and the title's padding and border added.
fn title_width(title: &gtk::Widget) -> i32 {
    let Some(content) = title_content(title) else {
        return 0;
    };
    let (_, natural, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
    let border_box_width = title
        .compute_bounds(title)
        .map_or(0, |bounds| bounds.width().ceil() as i32);
    natural + (border_box_width - title.width()).max(0)
}

/// Whether `(x, y)`, in `table` coordinates, lies on the divider at the
/// trailing edge of `title`.
fn on_divider(table: &gtk::ColumnView, title: &gtk::Widget, x: f64, y: f64) -> bool {
    let Some(bounds) = title.compute_bounds(table) else {
        return false;
    };
    let divider_x = if table.direction() == gtk::TextDirection::Rtl {
        bounds.x()
    } else {
        bounds.x() + bounds.width()
    };
    let (x, y) = (x as f32, y as f32);
    (x - divider_x).abs() <= DIVIDER_REACH && y >= bounds.y() && y <= bounds.y() + bounds.height()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track_table::build_track_table;

    fn named_row(id: i64, track_name: &str) -> TrackTableRow {
        let mut row = TrackTableRow::test_row(id);
        row.track_name = track_name.to_owned();
        row
    }

    fn settle() {
        let context = glib::MainContext::default();
        for _ in 0..50 {
            while context.iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// A table of `rows`, shown, with the managed column `column_id` and
    /// its header title.
    fn shown_column(
        rows: Vec<TrackTableRow>,
        column_id: &str,
    ) -> (
        gtk::Window,
        crate::track_table::TrackTable,
        ManagedColumn,
        gtk::Widget,
    ) {
        let table = build_track_table(rows, None, None, None, None, None);
        let window = gtk::Window::new();
        window.set_default_size(1200, 400);
        window.set_child(Some(&table.widget()));
        window.present();
        settle();
        let managed = table
            .managed_columns
            .iter()
            .find(|managed| managed.column_id == column_id)
            .expect("the table has the column")
            .clone();
        let title = column_title(&table.table, &managed.column).expect("the column has a title");
        (window, table, managed, title)
    }

    #[test]
    fn a_column_fits_its_longest_value() {
        crate::test_support::with_gtk(|| {
            let longest = "A song title long enough to be wider than its column";
            let (window, table, managed, title) = shown_column(
                vec![
                    named_row(1, "Short"),
                    named_row(2, longest),
                    named_row(3, "Mid length"),
                ],
                "track_name",
            );

            fit_column(
                &table.table,
                &managed,
                &title,
                &table.store,
                &table.rating_bindings,
            );

            assert_eq!(
                managed.column.fixed_width(),
                fitting_text_width(&table.table, [longest], MAX_FITTED_WIDTH)
            );
            assert!(managed.column.fixed_width() > title_width(&title));
            window.destroy();
        });
    }

    #[test]
    fn a_column_of_short_values_shows_its_heading_whole() {
        crate::test_support::with_gtk(|| {
            let (window, table, managed, title) =
                shown_column(vec![named_row(1, "A"), named_row(2, "B")], "track_name");

            fit_column(
                &table.table,
                &managed,
                &title,
                &table.store,
                &table.rating_bindings,
            );
            settle();

            let content = title_content(&title).expect("the title shows a heading");
            let (_, natural, _, _) = content.measure(gtk::Orientation::Horizontal, -1);
            // A title gives its content at least the content's minimum,
            // and clips what overflows its own content box.
            assert!(title.width() >= natural, "the heading is not clipped");
            assert!(
                managed.column.fixed_width() < 120,
                "the column fits its heading"
            );
            window.destroy();
        });
    }

    #[test]
    fn the_rating_column_fits_its_stars() {
        crate::test_support::with_gtk(|| {
            let (window, table, managed, title) = shown_column(vec![named_row(1, "A")], "rating");
            managed.column.set_fixed_width(300);
            settle();

            fit_column(
                &table.table,
                &managed,
                &title,
                &table.store,
                &table.rating_bindings,
            );

            let stars = table
                .rating_bindings
                .natural_width()
                .expect("a rating cell");
            assert_eq!(managed.column.fixed_width(), stars.max(title_width(&title)));
            assert!(managed.column.fixed_width() < 300);
            window.destroy();
        });
    }

    /// GTK moves a title dragged across the header to the header's end,
    /// and leaves it there when it is dropped back where it was.
    #[test]
    fn a_column_title_is_found_after_its_title_moved_in_the_header() {
        crate::test_support::with_gtk(|| {
            let (window, table, managed, title) =
                shown_column(vec![named_row(1, "A")], "track_name");
            let header = table.table.first_child().expect("a header");
            title.insert_after(&header, header.last_child().as_ref());

            assert_eq!(column_title(&table.table, &managed.column), Some(title));
            let artist = table
                .managed_columns
                .iter()
                .find(|managed| managed.column_id == "artist")
                .expect("an artist column");
            let artist_title =
                column_title(&table.table, &artist.column).expect("the artist title");
            assert_eq!(
                title_content(&artist_title)
                    .and_then(|content| content.first_child())
                    .and_downcast::<gtk::Label>()
                    .map(|label| label.label()),
                artist.column.title()
            );
            window.destroy();
        });
    }

    #[test]
    fn a_fitted_column_grows_no_wider_than_the_limit() {
        crate::test_support::with_gtk(|| {
            let (window, table, managed, title) =
                shown_column(vec![named_row(1, &"Long ".repeat(200))], "track_name");

            fit_column(
                &table.table,
                &managed,
                &title,
                &table.store,
                &table.rating_bindings,
            );

            assert_eq!(managed.column.fixed_width(), MAX_FITTED_WIDTH);
            window.destroy();
        });
    }

    #[test]
    fn two_presses_on_one_divider_double_within_the_desktop_limits() {
        crate::test_support::with_gtk(|| {
            let settings = gtk::Settings::default().expect("a default display");
            let time = u32::try_from(settings.gtk_double_click_time()).expect("a positive time");
            let distance = f64::from(settings.gtk_double_click_distance());
            let first = DividerPress {
                column: 1,
                time: 1000,
                x: 200.0,
                y: 10.0,
            };
            let second = DividerPress {
                time: 1000 + time,
                ..first
            };

            assert!(second.doubles(first, &settings));
            assert!(
                !DividerPress {
                    column: 2,
                    ..second
                }
                .doubles(first, &settings)
            );
            assert!(
                !DividerPress {
                    time: 1001 + time,
                    ..second
                }
                .doubles(first, &settings)
            );
            assert!(
                !DividerPress {
                    x: 201.0 + distance,
                    ..second
                }
                .doubles(first, &settings)
            );
        });
    }
}
