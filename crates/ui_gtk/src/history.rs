// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The History view: every play since the history was last cleared,
//! latest first, in a song table that also shows when each played. Its
//! Clear and Purge actions sit in the main menu, shown while the view is
//! ([`menu_section`]).
//!
//! The view lists plays only; skips are logged too. An entry whose track
//! left the library shows what it recorded of it.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    rc::Rc,
};

use gtk::gio;
use gtk::prelude::*;
use sustain_app_runtime::{
    ApplicationCommand, ApplicationRuntime, ListeningEvent, ListeningEventKind,
    ListeningHistoryScope, TrackId,
};
use sustain_i18n::gettext;

use crate::{
    SharedRuntime,
    command_controller::SharedCommandController,
    confirmation::show_confirmation_alert,
    main_window::VisibleSummaryRefreshCallback,
    track_context::TrackRowContextMenu,
    track_summary::TrackSummary,
    track_table::{
        BeginEditCallback, RatingChangedCallback, RowSetUpdate, TrackActivatedCallback, TrackTable,
        TrackTableRow, build_history_track_table,
    },
};

/// The window's action group holding the view's actions.
pub(crate) const ACTION_GROUP: &str = "history";
const CLEAR_ACTION: &str = "clear";
const PURGE_ACTION: &str = "purge";

/// The main menu's Clear and Purge items. Their actions are enabled only
/// while the view is shown and has something to clear or purge, and the
/// items are hidden otherwise.
pub(crate) fn menu_section() -> gio::Menu {
    let section = gio::Menu::new();
    for (label, action) in [
        (gettext("Clear History"), CLEAR_ACTION),
        (gettext("Purge History\u{2026}"), PURGE_ACTION),
    ] {
        let item = gio::MenuItem::new(Some(&label), Some(&format!("{ACTION_GROUP}.{action}")));
        item.set_attribute_value("hidden-when", Some(&"action-disabled".to_variant()));
        section.append_item(&item);
    }
    section
}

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
    actions: gio::SimpleActionGroup,
    clear: gio::SimpleAction,
    purge: gio::SimpleAction,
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

        let actions = gio::SimpleActionGroup::new();
        let clear = gio::SimpleAction::new(CLEAR_ACTION, None);
        let purge = gio::SimpleAction::new(PURGE_ACTION, None);
        for action in [&clear, &purge] {
            action.set_enabled(false);
            actions.add_action(action);
        }

        let view = Self {
            root,
            table: Rc::new(RefCell::new(None)),
            context_menu,
            track_activated,
            rating_changed,
            inline_edit,
            runtime,
            command_controller,
            actions,
            clear,
            purge,
            active: Rc::new(Cell::new(false)),
            on_summary_refresh: Rc::new(RefCell::new(None)),
        };

        let view_for_clear = view.clone();
        view.clear.connect_activate(move |_, _| {
            view_for_clear.run(ApplicationCommand::ClearListeningHistory);
        });
        let view_for_purge = view.clone();
        view.purge
            .connect_activate(move |_, _| view_for_purge.confirm_purge());
        view
    }

    pub(crate) fn widget(&self) -> gtk::Box {
        self.root.clone()
    }

    /// The Clear and Purge actions, for the window to hold under
    /// [`ACTION_GROUP`].
    pub(crate) fn actions(&self) -> &gio::SimpleActionGroup {
        &self.actions
    }

    pub(crate) fn set_active(&self, active: bool) {
        let was_active = self.active.replace(active);
        if active && !was_active {
            self.reload();
        } else if !active {
            self.clear.set_enabled(false);
            self.purge.set_enabled(false);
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
                Ok((play_rows(&runtime, &shown), !play_times.is_empty()))
            })
        };
        let (rows, logged) = match loaded {
            Ok(loaded) => loaded,
            Err(error) => {
                self.command_controller.report_command_error(&error);
                return;
            }
        };
        let shown_plays = !rows.is_empty();
        table.show_rows(rows, RowSetUpdate::Replace);
        // Cleared plays are still logged, and still purged.
        self.clear.set_enabled(shown_plays);
        self.purge.set_enabled(logged);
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
            &gettext("Every logged play and skip is deleted, cleared ones included."),
            &gettext("Purge"),
            move || view.run(ApplicationCommand::PurgeListeningHistory),
        );
    }
}

/// The rows of the plays among `events`, latest first.
fn play_rows(runtime: &ApplicationRuntime, events: &[ListeningEvent]) -> Vec<TrackTableRow> {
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
                            .map(|track| TrackTableRow::of_library_track(runtime, track))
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
    fn the_history_lists_plays_latest_first_and_clear_leaves_them_to_purge() {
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
            assert!(view.clear.is_enabled() && view.purge.is_enabled());
            view.set_active(false);
            assert!(
                !view.clear.is_enabled() && !view.purge.is_enabled(),
                "the menu offers neither outside the view"
            );
            view.set_active(true);

            view.run(ApplicationCommand::ClearListeningHistory);
            assert!(view.ordered_track_ids().is_empty());
            assert!(!view.clear.is_enabled());
            assert!(
                view.purge.is_enabled(),
                "the cleared plays are still logged"
            );

            view.run(ApplicationCommand::PurgeListeningHistory);
            assert!(!view.purge.is_enabled());
            let _ = std::fs::remove_dir_all(root);
        });
    }
}
