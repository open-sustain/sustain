// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Search wiring: debounced, in-place rebuilds of whichever view is visible
//! as the user types in the titlebar search entry.

use super::*;

/// Wires the topbar SearchEntry to a debounced callback that re-filters
/// the content pages (Music, Albums, Artists, Playlists) plus the
/// status-bar summary against the new query. The visible page rebuilds
/// at once; a hidden one rebuilds when it is next shown, so switching
/// pages mid-query never shows stale unfiltered content.
///
/// Filtering follows the agreed product semantics:
/// - Music view filters across the 7 track-level fields each track's
///   [`sustain_app_runtime::SearchIndex`] document holds.
/// - Albums view filters by album-level fields only (title, artist,
///   year) via [`AlbumsView::set_search_text`].
/// - Artists view lists the artists with an album the same album-level
///   search admits, via [`ArtistsView::set_search_text`].
/// - Playlist view filters within the currently selected playlist /
///   smart playlist, again on track fields.
///
/// Debouncing belongs to the search entry alone: its search delay (see
/// `titlebar`) restarts on every keystroke, so a typing burst arrives here
/// as one change, and each change rebuilds at once. A second timer here
/// would only add its delay to every search.
pub(super) struct SearchWiringContext {
    pub(super) current_search_text: Rc<RefCell<String>>,
    pub(super) command_controller: SharedCommandController,
    pub(super) runtime: SharedRuntime,
    pub(super) songs_refresh: SongsViewRefresh,
    pub(super) albums_view: AlbumsView,
    pub(super) artists_view: ArtistsView,
    pub(super) playlists_refresh: PlaylistsViewRefreshContext,
    pub(super) sidebar: PlaylistSidebar,
    pub(super) view_queues: VisibleViewQueues,
    pub(super) visible_summary_refresh: VisibleSummaryRefreshCallback,
}

/// Clears the shared search box for programmatic navigation (such as Show in
/// Playlist revealing a track hidden by the active filter) without widening
/// or replacing the active playback queue.
#[derive(Clone)]
pub(super) struct NavigationSearchClear {
    titlebar: Titlebar,
    suppress_queue_widening: Rc<Cell<bool>>,
}

impl NavigationSearchClear {
    pub(super) fn search_is_active(&self) -> bool {
        !self.titlebar.search_text().is_empty()
    }

    pub(super) fn clear(&self) {
        struct Reset<'a>(&'a Cell<bool>);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.set(false);
            }
        }
        self.suppress_queue_widening.set(true);
        let _reset = Reset(&self.suppress_queue_widening);
        self.titlebar.set_search_text("");
    }
}

pub(super) fn install_search_wiring(
    titlebar: &Titlebar,
    context: SearchWiringContext,
) -> NavigationSearchClear {
    let SearchWiringContext {
        current_search_text,
        command_controller,
        runtime,
        songs_refresh,
        albums_view,
        artists_view,
        playlists_refresh,
        sidebar,
        view_queues,
        visible_summary_refresh,
    } = context;
    let suppress_queue_widening = Rc::new(Cell::new(false));
    let suppress_for_handler = suppress_queue_widening.clone();
    connect_titlebar_search(
        titlebar,
        Rc::new(move |new_text| {
            let change_profile = sustain_profiler::ProfileScope::start();
            if *current_search_text.borrow() == new_text {
                return;
            }
            *current_search_text.borrow_mut() = new_text.clone();

            sustain_profiler::profile_mark!(change_profile, "search: text changed phase");

            songs_refresh.refresh();

            let albums_profile = sustain_profiler::ProfileScope::start();
            albums_view.set_search_text(new_text.clone());
            sustain_profiler::profile_mark!(
                albums_profile,
                "search: Albums view update phase ({} albums)",
                albums_view.visible_album_count()
            );
            artists_view.set_search_text(new_text.clone());

            let playlists_profile = sustain_profiler::ProfileScope::start();
            let playlists_refreshed = refresh_playlists_view_if_visible(
                &runtime,
                &playlists_refresh,
                sidebar.current_selection(),
                &new_text,
                RowSetUpdate::Replace,
            );
            if playlists_refreshed {
                sustain_profiler::profile_mark!(
                    playlists_profile,
                    "search: Playlists view update phase"
                );
            }

            if !playlists_refreshed {
                visible_summary_refresh();
            }

            // Clearing the search widens the play queue back to the visible
            // list, now unfiltered, so auto-advance resumes through it
            // instead of stopping at the end of the now-gone filtered set
            // (#78). The runtime no-ops when nothing is playing or the
            // playing track is not in the widened list.
            if !suppress_for_handler.get()
                && normalize_query(&new_text).is_empty()
                && let Some(request) = view_queues.widened_queue_request()
            {
                let _ = command_controller.dispatch(ApplicationCommand::Playback(
                    PlaybackCommand::RepopulateQueue(request),
                ));
            }
        }),
    );
    NavigationSearchClear {
        titlebar: titlebar.clone(),
        suppress_queue_widening,
    }
}
