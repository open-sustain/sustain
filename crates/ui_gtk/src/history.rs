// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The History view: every play since the history was last cleared,
//! latest first, in a song table that also shows when each played; and
//! the controls to clear the history, purge it, or open a year's
//! retrospective.
//!
//! The view lists plays only; skips are logged for the retrospectives.
//! An entry whose track left the library shows what it recorded of it.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gtk::prelude::*;
use gtk::{gio, glib};
use sustain_app_runtime::{
    ApplicationCommand, ApplicationRuntime, ListeningEvent, ListeningEventKind,
    ListeningHistoryScope, TrackId, YearRetrospective, listening_years,
};
use sustain_i18n::gettext;

use crate::{
    SharedRuntime,
    command_controller::SharedCommandController,
    confirmation::show_confirmation_alert,
    main_window::VisibleSummaryRefreshCallback,
    retrospective::open_retrospective_window,
    statistics::local_year,
    track_context::TrackRowContextMenu,
    track_summary::TrackSummary,
    track_table::{
        BeginEditCallback, RatingChangedCallback, RowSetUpdate, TrackActivatedCallback, TrackTable,
        TrackTableRow, build_history_track_table,
    },
};

const ACTION_GROUP: &str = "history";
const RETROSPECTIVE_ACTION: &str = "retrospective";

#[derive(Clone)]
pub(crate) struct HistoryView {
    root: gtk::Box,
    table: Rc<RefCell<Option<TrackTable>>>,
    context_menu: TrackRowContextMenu,
    track_activated: TrackActivatedCallback,
    rating_changed: RatingChangedCallback,
    inline_edit: BeginEditCallback,
    runtime: SharedRuntime,
    command_controller: SharedCommandController,
    status: gtk::Label,
    retrospectives: gtk::MenuButton,
    clear: gtk::Button,
    purge: gtk::Button,
    active: Rc<Cell<bool>>,
    on_summary_refresh: Rc<RefCell<Option<VisibleSummaryRefreshCallback>>>,
}

impl HistoryView {
    pub(crate) fn new(
        runtime: SharedRuntime,
        command_controller: SharedCommandController,
        context_menu: TrackRowContextMenu,
        track_activated: TrackActivatedCallback,
        rating_changed: RatingChangedCallback,
        inline_edit: BeginEditCallback,
    ) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.set_hexpand(true);
        root.set_vexpand(true);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        header.set_margin_top(8);
        header.set_margin_end(10);
        header.set_margin_bottom(8);
        header.set_margin_start(10);
        let status = gtk::Label::new(Some(&gettext(
            "No plays since the history was last cleared.",
        )));
        status.add_css_class("dim-label");
        status.set_xalign(0.0);
        let retrospectives = gtk::MenuButton::builder()
            .label(gettext("Retrospective"))
            .tooltip_text(gettext(
                "Open a year's most played songs, artists and albums",
            ))
            .build();
        let clear = gtk::Button::with_label(&gettext("Clear"));
        clear.set_tooltip_text(Some(&gettext(
            "Hide these plays; the year retrospectives still count them",
        )));
        let purge = gtk::Button::with_label(&gettext("Purge\u{2026}"));
        purge.add_css_class("destructive-action");
        purge.set_tooltip_text(Some(&gettext(
            "Delete the listening history, retrospectives included",
        )));
        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        controls.set_hexpand(true);
        controls.set_halign(gtk::Align::End);
        controls.append(&retrospectives);
        controls.append(&clear);
        controls.append(&purge);
        header.append(&status);
        header.append(&controls);
        root.append(&header);

        let view = Self {
            root,
            table: Rc::new(RefCell::new(None)),
            context_menu,
            track_activated,
            rating_changed,
            inline_edit,
            runtime,
            command_controller,
            status,
            retrospectives,
            clear,
            purge,
            active: Rc::new(Cell::new(false)),
            on_summary_refresh: Rc::new(RefCell::new(None)),
        };

        let actions = gio::SimpleActionGroup::new();
        let open_retrospective =
            gio::SimpleAction::new(RETROSPECTIVE_ACTION, Some(glib::VariantTy::INT32));
        let view_for_retrospective = view.clone();
        open_retrospective.connect_activate(move |_, year| {
            if let Some(year) = year.and_then(i32::from_variant) {
                view_for_retrospective.open_retrospective(year);
            }
        });
        actions.add_action(&open_retrospective);
        view.root.insert_action_group(ACTION_GROUP, Some(&actions));

        let view_for_clear = view.clone();
        view.clear.connect_clicked(move |_| {
            view_for_clear.run(ApplicationCommand::ClearListeningHistory);
        });
        let view_for_purge = view.clone();
        view.purge
            .connect_clicked(move |_| view_for_purge.confirm_purge());
        view
    }

    pub(crate) fn widget(&self) -> gtk::Box {
        self.root.clone()
    }

    pub(crate) fn set_active(&self, active: bool) {
        let was_active = self.active.replace(active);
        if active && !was_active {
            self.reload();
        }
    }

    /// Reload after a play or skip was logged, when the view is shown.
    pub(crate) fn refresh_if_active(&self) {
        if self.active.get() {
            self.reload();
        }
    }

    /// Install the callback that recomputes the status-bar summary. The
    /// view fires it whenever its rows change.
    pub(crate) fn set_summary_refresh(&self, refresh: VisibleSummaryRefreshCallback) {
        self.on_summary_refresh.replace(Some(refresh));
    }

    /// The plays the view lists, a song counted each time it played.
    pub(crate) fn summary(&self) -> TrackSummary {
        self.table
            .borrow()
            .as_ref()
            .map(TrackTable::summary)
            .unwrap_or_default()
    }

    pub(crate) fn selected_track_ids(&self) -> Vec<TrackId> {
        self.table
            .borrow()
            .as_ref()
            .map(TrackTable::selected_track_ids)
            .unwrap_or_default()
    }

    pub(crate) fn ordered_track_ids(&self) -> Vec<TrackId> {
        self.table
            .borrow()
            .as_ref()
            .map(TrackTable::ordered_track_ids)
            .unwrap_or_default()
    }

    pub(crate) fn select_all(&self) {
        if let Some(table) = self.table.borrow().as_ref() {
            table.select_all();
        }
    }

    pub(crate) fn unselect_all(&self) {
        if let Some(table) = self.table.borrow().as_ref() {
            table.unselect_all();
        }
    }

    /// Repaint the rows of these tracks in place, in one table pass.
    pub(crate) fn update_rows(&self, rows: &HashMap<TrackId, TrackTableRow>) {
        if let Some(table) = self.table.borrow().as_ref() {
            table.update_rows(rows);
        }
    }

    /// See [`TrackTable::refresh_bound_cells`].
    pub(crate) fn refresh_bound_cells(&self) {
        let table = self.table.borrow().clone();
        if let Some(table) = table {
            table.refresh_bound_cells();
        }
    }

    /// See [`TrackTable::flush_pending_edits`].
    pub(crate) fn flush_pending_edits(&self) {
        let table = self.table.borrow().clone();
        if let Some(table) = table {
            table.flush_pending_edits();
        }
    }

    fn ensure_table(&self) -> TrackTable {
        if let Some(table) = self.table.borrow().as_ref() {
            return table.clone();
        }
        let table = build_history_track_table(
            self.track_activated.clone(),
            self.context_menu.clone(),
            self.rating_changed.clone(),
            self.inline_edit.clone(),
        );
        // The history's order is the order things played in.
        table.disable_sorting_and_column_reordering();
        self.root.append(&table.widget());
        self.table.borrow_mut().replace(table.clone());
        table
    }

    /// Show the history as the library holds it now. The rows start over:
    /// a track listed several times defeats a reconciliation by track.
    fn reload(&self) {
        let table = self.ensure_table();
        let loaded = {
            let runtime = self.runtime.borrow();
            runtime.play_times().and_then(|play_times| {
                let shown = runtime.listening_history(ListeningHistoryScope::Shown)?;
                Ok((
                    play_rows(&runtime, &shown),
                    listening_years(&play_times, local_year),
                ))
            })
        };
        let (rows, years) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                self.command_controller.report_command_error(&error);
                return;
            }
        };
        let plays = rows.len();
        table.show_rows(rows, RowSetUpdate::Replace);
        // The status bar counts the plays; this says why there are none.
        self.status.set_visible(plays == 0);
        self.clear.set_sensitive(plays > 0);
        self.purge.set_sensitive(!years.is_empty());
        self.retrospectives.set_sensitive(!years.is_empty());
        let menu = gio::Menu::new();
        for year in years {
            menu.append(
                Some(&year.to_string()),
                Some(&format!("{ACTION_GROUP}.{RETROSPECTIVE_ACTION}({year})")),
            );
        }
        self.retrospectives.set_menu_model(Some(&menu));
        let refresh = self.on_summary_refresh.borrow().clone();
        if let Some(refresh) = refresh {
            refresh();
        }
    }

    /// Run `command` on the history, then show what is left of it.
    fn run(&self, command: ApplicationCommand) {
        if self.command_controller.dispatch_succeeded(command) {
            self.reload();
        }
    }

    fn confirm_purge(&self) {
        let Some(window) = self.root.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let view = self.clone();
        show_confirmation_alert(
            &window,
            &gettext("Purge the listening history?"),
            &gettext(
                "Every logged play and skip is deleted, cleared ones included. No year's retrospective can be made from them anymore.",
            ),
            &gettext("Purge"),
            move || view.run(ApplicationCommand::PurgeListeningHistory),
        );
    }

    fn open_retrospective(&self, year: i32) {
        let Some(window) = self.root.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let events = match self
            .runtime
            .borrow()
            .listening_history(ListeningHistoryScope::All)
        {
            Ok(events) => events,
            Err(error) => {
                self.command_controller.report_command_error(&error);
                return;
            }
        };
        open_retrospective_window(&window, &YearRetrospective::of(&events, year, local_year));
    }
}

/// The rows of the plays among `events`, latest first.
fn play_rows(runtime: &ApplicationRuntime, events: &[ListeningEvent]) -> Vec<TrackTableRow> {
    let honor_sort_tags = runtime.settings().library.honor_sort_tags;
    // A track's row is built once, however often it played.
    let mut track_rows: HashMap<TrackId, Option<TrackTableRow>> = HashMap::new();
    events
        .iter()
        .rev()
        .filter(|event| event.kind == ListeningEventKind::Play)
        .map(|event| {
            let track_row = event.track_id.and_then(|track_id| {
                track_rows
                    .entry(track_id)
                    .or_insert_with(|| {
                        runtime
                            .library_track(track_id)
                            .map(|track| TrackTableRow::from_track(track, honor_sort_tags))
                    })
                    .clone()
            });
            match track_row {
                Some(row) => row.with_played_at(event.at),
                None => TrackTableRow::from_departed_listening(event),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::time::{Duration, SystemTime};

    use sustain_app_runtime::{ApplicationCommand, ListeningEvent, ListeningEventKind, TrackId};
    use sustain_library_store::{LibraryStore, SqliteLibraryStore};

    use gtk::prelude::*;

    use super::HistoryView;
    use crate::{command_controller::UiCommandController, test_support};

    fn id(id: i64) -> TrackId {
        TrackId::new(id).expect("valid test track id")
    }

    #[test]
    fn the_history_lists_plays_latest_first_and_clear_keeps_the_retrospectives() {
        test_support::with_gtk(|| {
            let root = std::env::temp_dir()
                .join(format!("sustain-ui-test-history-{}", std::process::id()));
            std::fs::create_dir_all(&root).expect("the library folder is created");
            let store = SqliteLibraryStore::open_in_memory().expect("an in-memory store opens");
            let tracks: Vec<_> = (1..=3)
                .map(|track_id| test_support::track(track_id, &format!("Song {track_id}")))
                .collect();
            for track in &tracks {
                store
                    .save_track(track.clone())
                    .expect("the store saves the track");
            }
            let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
            for (minute, index, kind) in [
                (0, 0, ListeningEventKind::Play),
                (1, 2, ListeningEventKind::Play),
                (2, 1, ListeningEventKind::Skip),
                (3, 1, ListeningEventKind::Play),
                (4, 0, ListeningEventKind::Play),
            ] {
                let track = &tracks[index];
                store
                    .record_listening(
                        track.id,
                        &track.statistics,
                        &ListeningEvent::of(track, kind, start + Duration::from_secs(60 * minute)),
                    )
                    .expect("the store logs the event");
            }
            // Song 3 leaves the library; its play stays listed.
            store
                .delete_track(id(3))
                .expect("the store deletes the track");
            let runtime = test_support::runtime_with_store(&root, store);
            let controller = Rc::new(UiCommandController::new(runtime.clone()));
            let window = gtk::Window::new();
            let view = HistoryView::new(
                runtime,
                controller,
                crate::track_context::TrackRowContextMenu::new(
                    crate::track_context::TrackContextActionSet::new(Vec::new()),
                    window,
                    crate::track_context::TrackContextInvocationState::default(),
                ),
                Rc::new(|_| {}),
                Rc::new(|_, _| true),
                Rc::new(|_, _| None),
            );

            view.set_active(true);
            assert_eq!(view.ordered_track_ids(), [id(1), id(2), id(1)]);
            assert_eq!(view.summary().track_count, 4, "the departed play is listed");
            assert!(!view.status.is_visible());
            assert!(view.retrospectives.is_sensitive());

            view.run(ApplicationCommand::ClearListeningHistory);
            assert!(view.ordered_track_ids().is_empty());
            assert!(view.status.is_visible() && !view.clear.is_sensitive());
            assert!(
                view.retrospectives.is_sensitive() && view.purge.is_sensitive(),
                "the cleared plays still make a retrospective"
            );

            view.run(ApplicationCommand::PurgeListeningHistory);
            assert!(!view.retrospectives.is_sensitive() && !view.purge.is_sensitive());
            let _ = std::fs::remove_dir_all(root);
        });
    }
}
