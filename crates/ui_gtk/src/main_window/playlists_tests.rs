// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    collections::BTreeSet,
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use sustain_app_runtime::{
    ApplicationCommand, CommandOutcome, PlaylistId, Rating, SmartPlaylistDateField,
    SmartPlaylistMatchKind, SmartPlaylistNumberOperator, SmartPlaylistRule, SmartPlaylistRuleSet,
    Track,
};

use super::*;
use crate::{
    library_view_update::{AlbumsUpdate, DuplicatesUpdate},
    test_support::{SettableClock, runtime_with_tracks_and_clock, track, with_gtk},
};

const DAY: Duration = Duration::from_secs(86_400);
const NANOSECOND: Duration = Duration::from_nanos(1);

/// The present the tests' runtime reads: a whole second (the library
/// stores dates to the second) far enough ahead of the wall clock that
/// the alarm, set to instants after it, never rings on its own during a
/// test. A test rings it when it means to.
fn test_now() -> SystemTime {
    let ahead = SystemTime::now() + 1_000 * DAY;
    let seconds = ahead
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs();
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

/// The shown Playlists view of a runtime holding `tracks` and one smart
/// playlist matching any of `rules`, its time read from `clock`.
struct ShownSmartPlaylist {
    runtime: SharedRuntime,
    view: PlaylistsViewRefreshContext,
    sidebar: PlaylistSidebar,
    search_text: Rc<RefCell<String>>,
}

impl ShownSmartPlaylist {
    fn new(tracks: Vec<Track>, rules: Vec<SmartPlaylistRule>, clock: Arc<SettableClock>) -> Self {
        let runtime = runtime_with_tracks_and_clock(tracks, clock);
        runtime
            .borrow_mut()
            .handle_command(ApplicationCommand::CreateSmartPlaylist {
                name: "Smart".to_owned(),
                parent_folder_id: None,
                rules: SmartPlaylistRuleSet {
                    match_kind: SmartPlaylistMatchKind::Any,
                    rules,
                    limit: None,
                },
            })
            .expect("create the smart playlist");
        let page = PlaylistsPage::new(
            &PlaylistsHeader::new(&crate::test_support::artwork_loader()),
            crate::carousel::Carousel::new(
                &build_track_table(Vec::new(), None, None, None, None, None),
                runtime.clone(),
                crate::test_support::artwork_loader(),
                crate::test_support::album_menu(runtime.clone()),
            ),
            crate::test_support::albums_view(
                AlbumsSource::List,
                runtime.clone(),
                &gtk::Window::new(),
            ),
            ViewAs::List,
        );
        let content_stack = ContentStack::new(ContentPages {
            playlists: page.widget().clone().upcast(),
            ..ContentPages::empty_but_songs(&gtk::Box::new(gtk::Orientation::Vertical, 0))
        });
        let view = PlaylistsViewRefreshContext::new(
            &content_stack,
            &page,
            &StatusBar::new(Rc::new(|| {}), Rc::new(|_| {})),
            &Rc::new(Cell::new(true)),
            &LocalTimeZoneMonitor::new().expect("watch the local time zone"),
        );
        let sidebar = PlaylistSidebar::new(runtime.clone(), false);
        // The one created above, after the starter set a library opens with.
        let created = runtime
            .borrow()
            .smart_playlists()
            .iter()
            .find(|smart_playlist| smart_playlist.name == "Smart")
            .expect("the created smart playlist")
            .id;
        sidebar.select_item(PlaylistItem::SmartPlaylist(created));
        let search_text = Rc::new(RefCell::new(String::new()));
        install_playlists_view_activator(&view, &runtime, &sidebar, &search_text);
        content_stack.set_visible_child_name(PLAYLISTS_VIEW);
        Self {
            runtime,
            view,
            sidebar,
            search_text,
        }
    }

    /// The tracks the view shows, in id order.
    fn shown(&self) -> Vec<TrackId> {
        let mut shown = self.view.playlists_table.ordered_track_ids();
        shown.sort();
        shown
    }

    fn alarm_rings_at(&self) -> Option<SystemTime> {
        self.view.reevaluation_alarm.rings_at()
    }

    /// Runs the main loop until the view shows `expected`, for at most
    /// five seconds.
    fn run_until_shown(&self, expected: &[TrackId]) {
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_secs(5);
        while self.shown() != expected && Instant::now() < deadline {
            context.iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

fn played_at(id: i64, last_played_at: SystemTime) -> Track {
    let mut track = track(id, "Played");
    track.statistics.last_played_at = Some(last_played_at);
    track
}

fn played_in_last_two_days() -> SmartPlaylistRule {
    SmartPlaylistRule::DateInLast {
        field: SmartPlaylistDateField::LastPlayed,
        days: NonZeroU32::new(2).expect("positive days"),
    }
}

#[test]
fn a_shown_smart_playlist_is_re_evaluated_when_a_track_leaves_its_window() {
    with_gtk(|| {
        let now = test_now();
        let clock = Arc::new(SettableClock::new(now));
        // Leaves the two-day window ten seconds from now; the other one
        // a day later.
        let leaving = played_at(1, now - 2 * DAY + Duration::from_secs(10));
        let staying = played_at(2, now - DAY);
        let shown = ShownSmartPlaylist::new(
            vec![leaving.clone(), staying.clone()],
            vec![played_in_last_two_days()],
            clock.clone(),
        );
        assert_eq!(shown.shown(), [leaving.id, staying.id]);
        let first_exit = now + Duration::from_secs(10) + NANOSECOND;
        assert_eq!(shown.alarm_rings_at(), Some(first_exit));

        // The instant comes, and the alarm rings.
        clock.set(first_exit);
        shown.view.reevaluation_alarm.ring_now();
        shown.run_until_shown(&[staying.id]);

        assert_eq!(shown.shown(), [staying.id]);
        assert_eq!(shown.alarm_rings_at(), Some(now + DAY + NANOSECOND));
    });
}

#[test]
fn a_ring_brings_back_a_track_the_clock_was_set_back_for() {
    with_gtk(|| {
        let now = test_now();
        let clock = Arc::new(SettableClock::new(now));
        // Left the two-day window a minute ago: nothing to wait for.
        let left = played_at(1, now - 2 * DAY - Duration::from_secs(60));
        let shown = ShownSmartPlaylist::new(
            vec![left.clone()],
            vec![played_in_last_two_days()],
            clock.clone(),
        );
        assert_eq!(shown.shown(), []);
        assert_eq!(shown.alarm_rings_at(), None);

        // The wall clock is set two minutes back, which rings the alarm.
        clock.set(now - Duration::from_secs(120));
        shown.view.reevaluation_alarm.ring_now();
        shown.run_until_shown(&[left.id]);

        assert_eq!(shown.shown(), [left.id]);
    });
}

#[test]
fn a_track_kept_in_place_brings_the_re_evaluation_forward() {
    with_gtk(|| {
        let now = test_now();
        let clock = Arc::new(SettableClock::new(now));
        // Five stars, and leaving the two-day window ten seconds from
        // now: shown either way, until it loses its stars.
        let mut rated = played_at(1, now - 2 * DAY + Duration::from_secs(10));
        rated.rating = Rating::new(5).expect("rating in range");
        let shown = ShownSmartPlaylist::new(
            vec![rated.clone()],
            vec![
                SmartPlaylistRule::Rating {
                    operator: SmartPlaylistNumberOperator::Equal,
                    value: Rating::new(5).expect("rating in range"),
                },
                played_in_last_two_days(),
            ],
            clock,
        );
        assert_eq!(shown.shown(), [rated.id]);
        // As if the window's first exit were another track's, later.
        let later = now + 60 * DAY;
        shown.view.reevaluation_alarm.set(Some(later));

        // Unrated, it is shown only for its play, which leaves the window
        // before the alarm rings.
        shown
            .runtime
            .borrow_mut()
            .handle_command(ApplicationCommand::SetRating {
                track_id: rated.id,
                rating: Rating::unrated(),
            })
            .expect("unrate the track");
        let unrated = shown
            .runtime
            .borrow()
            .library_track(rated.id)
            .cloned()
            .expect("the library holds the track");
        update_playlists_view_tracks(
            &shown.runtime,
            &shown.view,
            &shown.sidebar,
            &shown.search_text,
            &LibraryViewUpdate {
                track_ids: vec![rated.id],
                albums: AlbumsUpdate::Unaffected,
                duplicates: DuplicatesUpdate::Rows,
                statistics: false,
                history: false,
                playlist_entries: BTreeSet::new(),
                analysed: BTreeSet::new(),
            },
            &HashMap::from([(rated.id, TrackTableRow::from_track(&unrated, false, false))]),
            &HashSet::new(),
        );

        assert!(
            !shown.view.dirty(),
            "the rows stay in place, without a rebuild"
        );
        assert_eq!(shown.shown(), [rated.id]);
        assert_eq!(
            shown.alarm_rings_at(),
            Some(now + Duration::from_secs(10) + NANOSECOND)
        );
    });
}

#[test]
fn a_ring_leaves_a_smart_playlist_that_does_not_read_the_time_alone() {
    with_gtk(|| {
        let clock = Arc::new(SettableClock::new(test_now()));
        let mut rated = track(1, "Rated");
        rated.rating = Rating::new(5).expect("rating in range");
        let unrated = track(2, "Unrated");
        let shown = ShownSmartPlaylist::new(
            vec![rated.clone(), unrated.clone()],
            vec![SmartPlaylistRule::Rating {
                operator: SmartPlaylistNumberOperator::Equal,
                value: Rating::new(5).expect("rating in range"),
            }],
            clock,
        );
        assert_eq!(shown.shown(), [rated.id]);
        // The library changes behind the view, which only a
        // re-evaluation would show.
        shown
            .runtime
            .borrow_mut()
            .handle_command(ApplicationCommand::SetRating {
                track_id: unrated.id,
                rating: Rating::new(5).expect("rating in range"),
            })
            .expect("rate the track");

        shown.view.reevaluation_alarm.ring_now();
        let context = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < deadline {
            context.iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }

        assert_eq!(shown.alarm_rings_at(), None, "the alarm rang");
        assert_eq!(shown.shown(), [rated.id], "and the view stayed as it was");
    });
}

fn create_folder(
    runtime: &SharedRuntime,
    name: &str,
    parent_folder_id: Option<sustain_app_runtime::PlaylistFolderId>,
) -> sustain_app_runtime::PlaylistFolderId {
    let outcome = runtime
        .borrow_mut()
        .handle_command(ApplicationCommand::CreatePlaylistFolder {
            name: name.to_owned(),
            parent_folder_id,
        })
        .expect("create folder");
    match outcome {
        CommandOutcome::Created(PlaylistItem::Folder(id)) => id,
        _ => unreachable!("CreatePlaylistFolder returns Created(Folder)"),
    }
}

fn create_playlist(
    runtime: &SharedRuntime,
    name: &str,
    parent_folder_id: Option<sustain_app_runtime::PlaylistFolderId>,
) -> PlaylistId {
    let outcome = runtime
        .borrow_mut()
        .handle_command(ApplicationCommand::CreatePlaylist {
            name: name.to_owned(),
            parent_folder_id,
        })
        .expect("create playlist");
    match outcome {
        CommandOutcome::Created(PlaylistItem::Playlist(id)) => id,
        _ => unreachable!("CreatePlaylist returns Created(Playlist)"),
    }
}

fn create_smart_playlist(
    runtime: &SharedRuntime,
    name: &str,
    parent_folder_id: Option<sustain_app_runtime::PlaylistFolderId>,
    rules: SmartPlaylistRuleSet,
) -> sustain_app_runtime::SmartPlaylistId {
    let outcome = runtime
        .borrow_mut()
        .handle_command(ApplicationCommand::CreateSmartPlaylist {
            name: name.to_owned(),
            parent_folder_id,
            rules,
        })
        .expect("create smart playlist");
    match outcome {
        CommandOutcome::Created(PlaylistItem::SmartPlaylist(id)) => id,
        _ => unreachable!("CreateSmartPlaylist returns Created(SmartPlaylist)"),
    }
}

#[test]
fn show_in_playlist_provider_excludes_only_active_playlist_and_collates_folder_paths() {
    with_gtk(|| {
        let clock = Arc::new(SettableClock::new(test_now()));
        let mut t1 = track(1, "Alpha");
        t1.metadata.genre = Some("Ambient".to_owned());
        t1.statistics.play_count = 40;
        let mut t2 = track(2, "Beta");
        t2.metadata.genre = Some("Ambient".to_owned());
        t2.statistics.play_count = 5;
        let runtime = runtime_with_tracks_and_clock(vec![t1.clone(), t2.clone()], clock);
        // Remove starter smart playlists so the test controls exact matches.
        let starter_ids: Vec<_> = runtime
            .borrow()
            .smart_playlists()
            .iter()
            .map(|smart| smart.id)
            .collect();
        for smart_playlist_id in starter_ids {
            runtime
                .borrow_mut()
                .handle_command(ApplicationCommand::DeleteSmartPlaylist { smart_playlist_id })
                .expect("remove starter smart playlist");
        }

        let folder_a = create_folder(&runtime, "Work", None);
        let folder_b = create_folder(&runtime, "Archive", None);
        // Two same-named playlists in different folders.
        let p_work = create_playlist(&runtime, "Favorites", Some(folder_a));
        let p_archive = create_playlist(&runtime, "Favorites", Some(folder_b));
        runtime
            .borrow_mut()
            .handle_command(ApplicationCommand::AddTracksToPlaylist {
                playlist_id: p_work,
                track_ids: vec![t1.id],
            })
            .expect("add t1 to Work/Favorites");
        runtime
            .borrow_mut()
            .handle_command(ApplicationCommand::AddTracksToPlaylist {
                playlist_id: p_archive,
                track_ids: vec![t1.id, t2.id],
            })
            .expect("add t1, t2 to Archive/Favorites");

        // Deterministic limited smart playlist (top 1 Ambient by plays -> t1 only).
        let smart_top = create_smart_playlist(
            &runtime,
            "Top Ambient",
            None,
            SmartPlaylistRuleSet {
                match_kind: SmartPlaylistMatchKind::All,
                rules: vec![SmartPlaylistRule::Text {
                    field: sustain_app_runtime::SmartPlaylistTextField::Genre,
                    operator: sustain_app_runtime::SmartPlaylistTextOperator::Is,
                    value: "Ambient".to_owned(),
                }],
                limit: Some(sustain_app_runtime::SmartPlaylistLimit {
                    count: NonZeroU32::new(1).expect("positive"),
                    selection: sustain_app_runtime::SmartPlaylistLimitSelection::MostOftenPlayed,
                }),
            },
        );

        let sidebar = PlaylistSidebar::new(runtime.clone(), false);
        let content_stack = ContentStack::new(ContentPages::empty_but_songs(&gtk::Box::new(
            gtk::Orientation::Vertical,
            0,
        )));
        let stack_holder = Rc::new(RefCell::new(Some(content_stack.clone())));
        let provider = show_in_playlist_provider(&runtime, &sidebar, &stack_holder);

        // Viewing Music: all matching destinations shown, collated by path,
        // even if sidebar had a playlist selected while another view is active.
        content_stack.set_visible_child_name(SONGS_VIEW);
        sidebar.select_item(PlaylistItem::Playlist(p_archive));
        let in_songs = provider(t1.id);
        assert_eq!(
            in_songs,
            vec![
                ShowInPlaylistEntry {
                    item: PlaylistItem::Playlist(p_archive),
                    display_path: "Archive / Favorites".to_owned(),
                },
                ShowInPlaylistEntry {
                    item: PlaylistItem::SmartPlaylist(smart_top),
                    display_path: "Top Ambient".to_owned(),
                },
                ShowInPlaylistEntry {
                    item: PlaylistItem::Playlist(p_work),
                    display_path: "Work / Favorites".to_owned(),
                },
            ],
            "remembered sidebar selection in another view must not suppress a match"
        );

        // Viewing Archive/Favorites in Playlists: excludes only Archive/Favorites.
        content_stack.set_visible_child_name(PLAYLISTS_VIEW);
        let in_archive = provider(t1.id);
        assert_eq!(
            in_archive
                .iter()
                .map(|entry| entry.item)
                .collect::<Vec<_>>(),
            vec![
                PlaylistItem::SmartPlaylist(smart_top),
                PlaylistItem::Playlist(p_work),
            ]
        );

        // Track 2's sole match is Archive/Favorites (misses Top Ambient cutoff):
        // when viewing Archive/Favorites, no destination remains (submenu hidden).
        assert!(provider(t2.id).is_empty());
        // Outside Playlists view (e.g. History), Archive/Favorites IS offered.
        content_stack.set_visible_child_name(HISTORY_VIEW);
        assert_eq!(
            provider(t2.id)
                .iter()
                .map(|entry| entry.item)
                .collect::<Vec<_>>(),
            vec![PlaylistItem::Playlist(p_archive)]
        );
    });
}

#[test]
fn show_in_playlist_expands_collapsed_ancestors_switches_to_list_handles_search_and_stale_targets()
{
    with_gtk(|| {
        let clock = Arc::new(SettableClock::new(test_now()));
        let root = std::env::temp_dir().join(format!(
            "sustain-ui-test-show-in-playlist-{}",
            std::process::id()
        ));
        let t1 = track(1, "Alpha Song");
        let t2 = track(2, "Zebra Song");
        let t3 = track(3, "Gamma Song");
        let runtime = crate::test_support::playable_runtime_with_tracks(
            &root,
            vec![t1.clone(), t2.clone(), t3.clone()],
        );
        let _ = clock;
        let command_controller: SharedCommandController =
            Rc::new(UiCommandController::new(runtime.clone()));

        let outer = create_folder(&runtime, "Outer", None);
        let inner = create_folder(&runtime, "Inner", Some(outer));
        let unrelated = create_folder(&runtime, "Unrelated", None);
        let dest = create_playlist(&runtime, "Deep Mix", Some(inner));
        runtime
            .borrow_mut()
            .handle_command(ApplicationCommand::AddTracksToPlaylist {
                playlist_id: dest,
                track_ids: vec![t1.id, t2.id],
            })
            .expect("add tracks");

        // Start playback from a Library queue [t1, t3] (t3 is NOT in `dest`).
        // Navigating to `dest` and clearing search must not replace this queue.
        runtime
            .borrow_mut()
            .handle_command(ApplicationCommand::Playback(
                sustain_app_runtime::PlaybackCommand::PlayTrack {
                    track_id: t1.id,
                    queue: sustain_app_runtime::PlaybackQueueRequest {
                        source: sustain_app_runtime::PlaybackQueueSource::Library,
                        ordered_track_ids: vec![t1.id, t3.id],
                    },
                },
            ))
            .expect("start playback");
        let initial_playback = runtime.borrow().playback_state();
        let initial_upcoming: Vec<_> = runtime
            .borrow()
            .playback_queue_upcoming_preview(10)
            .into_iter()
            .map(|entry| entry.track_id())
            .collect();

        let app = gtk::Application::builder()
            .application_id("io.github.open_sustain.sustain.ShowInPlaylistTest")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        let view_as = ViewAsChoice::new(&app, ViewAs::List, ViewAs::Albums, ViewAs::Albums);
        let songs_table = build_track_table(Vec::new(), None, None, None, None, None);
        let playlists_table = build_track_table(Vec::new(), None, None, None, None, None);
        let page = PlaylistsPage::new(
            &PlaylistsHeader::new(&crate::test_support::artwork_loader()),
            crate::carousel::Carousel::new(
                &playlists_table,
                runtime.clone(),
                crate::test_support::artwork_loader(),
                crate::test_support::album_menu(runtime.clone()),
            ),
            crate::test_support::albums_view(
                AlbumsSource::List,
                runtime.clone(),
                &gtk::Window::new(),
            ),
            ViewAs::Albums,
        );
        {
            let page = page.clone();
            view_as.connect_changed(move |pane, choice| {
                if pane == ViewAsPane::Playlists {
                    page.show_as(choice);
                }
            });
        }
        let albums_view = crate::test_support::albums_view(
            AlbumsSource::Library,
            runtime.clone(),
            &gtk::Window::new(),
        );
        let artists_table = build_track_table(Vec::new(), None, None, None, None, None);
        let empty_menu = || {
            TrackRowContextMenu::new(
                TrackContextActionSet::new(Vec::new()),
                gtk::Window::new(),
                TrackContextInvocationState::default(),
            )
        };
        let artists_view = ArtistsView::new(
            runtime.clone(),
            command_controller.clone(),
            Rc::new(|| {}),
            empty_menu(),
            Rc::new(|_, _| {}),
            crate::test_support::artwork_loader(),
            crate::carousel::Carousel::new(
                &artists_table,
                runtime.clone(),
                crate::test_support::artwork_loader(),
                crate::test_support::album_menu(runtime.clone()),
            ),
            Some(240),
        );
        let duplicates_view = DuplicatesView::new(
            runtime.clone(),
            command_controller.clone(),
            empty_menu(),
            Rc::new(|_| {}),
            Rc::new(|_, _| false),
            Rc::new(|_, _| None),
        );
        let history_view = HistoryView::new(
            runtime.clone(),
            command_controller.clone(),
            empty_menu(),
            Rc::new(|_| {}),
            Rc::new(|_, _| false),
            Rc::new(|_, _| None),
        );
        let cd_import_panel = CdImportPanel::new(runtime.clone());
        let content_stack = ContentStack::new(ContentPages {
            playlists: page.widget().clone().upcast(),
            ..ContentPages::empty_but_songs(&songs_table.widget())
        });
        let playlists_refresh = PlaylistsViewRefreshContext::new(
            &content_stack,
            &page,
            &StatusBar::new(Rc::new(|| {}), Rc::new(|_| {})),
            &Rc::new(Cell::new(true)),
            &LocalTimeZoneMonitor::new().expect("time zone monitor"),
        );
        let sidebar = PlaylistSidebar::new(runtime.clone(), false);
        sidebar.collapse_playlist_folders(&[outer, inner, unrelated]);
        let current_search_text = Rc::new(RefCell::new(String::new()));
        let songs_refresh =
            SongsViewRefresh::install(&content_stack, &songs_table, &runtime, &current_search_text);
        let titlebar = build_titlebar(
            gtk::Box::new(gtk::Orientation::Horizontal, 0),
            sustain_app_runtime::VolumePercent::from_clamped(
                sustain_app_runtime::DEFAULT_PLAYBACK_VOLUME_PERCENT,
            ),
        );
        let search_clear = install_search_wiring(
            &titlebar,
            SearchWiringContext {
                current_search_text: current_search_text.clone(),
                command_controller: command_controller.clone(),
                runtime: runtime.clone(),
                songs_refresh: songs_refresh.clone(),
                albums_view: albums_view.clone(),
                artists_view: artists_view.clone(),
                playlists_refresh: playlists_refresh.clone(),
                sidebar: sidebar.clone(),
                view_queues: VisibleViewQueues {
                    content_stack: content_stack.clone(),
                    songs_refresh,
                    albums_view,
                    artists_view,
                    playlists_table: playlists_table.clone(),
                    duplicates_view,
                    history_view,
                    sidebar: sidebar.clone(),
                    current_search_text: current_search_text.clone(),
                    cd_import_panel,
                },
                visible_summary_refresh: Rc::new(|| {}),
            },
        );
        install_playlists_view_activator(
            &playlists_refresh,
            &runtime,
            &sidebar,
            &current_search_text,
        );
        sidebar.set_selection_changed(sidebar_selection_changed_callback(
            &runtime,
            &playlists_table,
            &PlaylistsColumnsScope::default(),
            &playlists_refresh,
            &content_stack,
            &view_as,
            Rc::new(|| {}),
            &current_search_text,
        ));

        // 1. Start in Music with search matching t1 ("Alpha"), Playlists in Albums
        //    mode, and all folders collapsed.
        sidebar.select_music();
        titlebar.set_search_text("Alpha");
        *current_search_text.borrow_mut() = "Alpha".to_owned();
        assert!(page.shows_albums());

        let dest_item = PlaylistItem::Playlist(dest);
        show_in_playlist_in_view(
            &runtime,
            &sidebar,
            &view_as,
            &page,
            &search_clear,
            dest_item,
            t1.id,
        );
        assert_eq!(
            content_stack.visible_child_name().as_deref(),
            Some(PLAYLISTS_VIEW)
        );
        assert_eq!(
            sidebar.current_selection(),
            Some(SidebarSelection::Item(dest_item))
        );
        assert!(!page.shows_albums(), "switched to List view");
        assert_eq!(view_as.choice(ViewAsPane::Playlists), ViewAs::List);
        assert_eq!(page.selected_track_ids(), vec![t1.id]);
        assert_eq!(
            titlebar.search_text(),
            "Alpha",
            "search preserved when track is visible under it"
        );
        assert_eq!(
            sidebar.collapsed_playlist_folders(),
            vec![unrelated],
            "only ancestors opened; unrelated folder stayed collapsed"
        );
        assert_eq!(
            runtime.borrow().playback_state(),
            initial_playback,
            "navigation must leave playback untouched"
        );

        // 2. Now search hides t2 ("Alpha"), jumping to t2 clears search and reveals t2
        //    WITHOUT replacing the active Library playback queue [t1, t3].
        sidebar.select_music();
        show_in_playlist_in_view(
            &runtime,
            &sidebar,
            &view_as,
            &page,
            &search_clear,
            dest_item,
            t2.id,
        );
        assert_eq!(
            titlebar.search_text(),
            "",
            "search cleared to reveal hidden track"
        );
        assert_eq!(page.selected_track_ids(), vec![t2.id]);
        assert_eq!(
            runtime.borrow().playback_state(),
            initial_playback,
            "clearing search during Show in Playlist must leave playback untouched"
        );
        let upcoming_after: Vec<_> = runtime
            .borrow()
            .playback_queue_upcoming_preview(10)
            .into_iter()
            .map(|entry| entry.track_id())
            .collect();
        assert_eq!(
            upcoming_after, initial_upcoming,
            "clearing search during Show in Playlist must not replace the active playback queue"
        );

        // 3. A stale target must never silently navigate to Music or clear state.
        let stale = PlaylistItem::Playlist(PlaylistId::new(9999).expect("positive id"));
        show_in_playlist_in_view(
            &runtime,
            &sidebar,
            &view_as,
            &page,
            &search_clear,
            stale,
            t1.id,
        );
        assert_eq!(
            sidebar.current_selection(),
            Some(SidebarSelection::Item(dest_item)),
            "stale target left the current selection untouched"
        );
        assert_eq!(
            content_stack.visible_child_name().as_deref(),
            Some(PLAYLISTS_VIEW)
        );
        let _ = std::fs::remove_dir_all(&root);
    });
}

#[test]
fn shared_playlists_table_switches_leading_column_between_regular_empty_smart_and_folder() {
    with_gtk(|| {
        let clock = Arc::new(SettableClock::new(test_now()));
        let tc = track(1, "C");
        let ta = track(2, "A");
        let tb = track(3, "B");
        let runtime =
            runtime_with_tracks_and_clock(vec![tc.clone(), ta.clone(), tb.clone()], clock);

        let folder = create_folder(&runtime, "Mixes", None);
        let regular = create_playlist(&runtime, "Ordered", Some(folder));
        let empty_regular = create_playlist(&runtime, "Empty", None);
        runtime
            .borrow_mut()
            .handle_command(ApplicationCommand::AddTracksToPlaylist {
                playlist_id: regular,
                track_ids: vec![tc.id, ta.id, tb.id],
            })
            .expect("populate regular playlist");
        let smart = create_smart_playlist(
            &runtime,
            "All Checked",
            None,
            SmartPlaylistRuleSet {
                match_kind: SmartPlaylistMatchKind::All,
                rules: vec![SmartPlaylistRule::Bool(
                    sustain_app_runtime::SmartPlaylistBoolRule {
                        field: sustain_app_runtime::SmartPlaylistBoolField::Checked,
                        equals: true,
                    },
                )],
                limit: None,
            },
        );

        let app = gtk::Application::builder()
            .application_id("io.github.open_sustain.sustain.PlaylistPositionSwitchTest")
            .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
            .build();
        let view_as = ViewAsChoice::new(&app, ViewAs::List, ViewAs::Albums, ViewAs::List);
        let playlists_table =
            build_track_table(Vec::new(), None, None, None, Some(Rc::new(|_| true)), None);
        let page = PlaylistsPage::new(
            &PlaylistsHeader::new(&crate::test_support::artwork_loader()),
            crate::carousel::Carousel::new(
                &playlists_table,
                runtime.clone(),
                crate::test_support::artwork_loader(),
                crate::test_support::album_menu(runtime.clone()),
            ),
            crate::test_support::albums_view(
                AlbumsSource::List,
                runtime.clone(),
                &gtk::Window::new(),
            ),
            ViewAs::List,
        );
        let content_stack = ContentStack::new(ContentPages {
            playlists: page.widget().clone().upcast(),
            ..ContentPages::empty_but_songs(&gtk::Box::new(gtk::Orientation::Vertical, 0))
        });
        let playlists_refresh = PlaylistsViewRefreshContext::new(
            &content_stack,
            &page,
            &StatusBar::new(Rc::new(|| {}), Rc::new(|_| {})),
            &Rc::new(Cell::new(true)),
            &LocalTimeZoneMonitor::new().expect("time zone monitor"),
        );
        let sidebar = PlaylistSidebar::new(runtime.clone(), false);
        let current_search_text = Rc::new(RefCell::new(String::new()));
        install_playlists_view_activator(
            &playlists_refresh,
            &runtime,
            &sidebar,
            &current_search_text,
        );
        sidebar.set_selection_changed(sidebar_selection_changed_callback(
            &runtime,
            &playlists_table,
            &PlaylistsColumnsScope::default(),
            &playlists_refresh,
            &content_stack,
            &view_as,
            Rc::new(|| {}),
            &current_search_text,
        ));

        let window = gtk::Window::new();
        window.set_default_size(800, 320);
        window.set_child(Some(content_stack.widget()));
        window.present();
        let drain = || {
            let ctx = glib::MainContext::default();
            for _ in 0..100 {
                if !ctx.iteration(false) {
                    break;
                }
            }
        };
        let visible_positions = || {
            crate::test_support::descendants(&playlists_table.widget())
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                .filter(|label| label.has_css_class("track-table-playlist-position"))
                .filter(|label| label.is_mapped())
                .map(|label| label.text().to_string())
                .collect::<Vec<_>>()
        };
        let leading_column = || {
            crate::test_support::descendants(&playlists_table.widget())
                .into_iter()
                .find_map(|widget| widget.downcast::<gtk::ColumnView>().ok())
                .and_then(|view| view.columns().item(0))
                .and_downcast::<gtk::ColumnViewColumn>()
                .expect("leading status column")
        };

        // Regular playlist: shows `#`, wide width, positions 1..3.
        sidebar.select_item(PlaylistItem::Playlist(regular));
        drain();
        let col = leading_column();
        assert_eq!(col.title().as_deref(), Some("#"));
        let wide = col.fixed_width();
        assert!(wide > 26);
        assert_eq!(visible_positions(), vec!["1", "2", "3"]);

        // Smart playlist: icon-only, no `#` title, no positions.
        sidebar.select_item(PlaylistItem::SmartPlaylist(smart));
        drain();
        assert_eq!(col.title(), None);
        assert_eq!(col.fixed_width(), 26);
        assert!(visible_positions().is_empty());

        // Folder aggregate: icon-only, no `#` title, no positions.
        sidebar.select_item(PlaylistItem::Folder(folder));
        drain();
        assert_eq!(col.title(), None);
        assert_eq!(col.fixed_width(), 26);
        assert!(visible_positions().is_empty());

        // Empty regular playlist: still shows `#` header and full width.
        sidebar.select_item(PlaylistItem::Playlist(empty_regular));
        drain();
        assert_eq!(col.title().as_deref(), Some("#"));
        assert_eq!(col.fixed_width(), wide);
        assert!(visible_positions().is_empty());

        // Back to populated regular playlist, then filter to B -> shows "3".
        sidebar.select_item(PlaylistItem::Playlist(regular));
        *current_search_text.borrow_mut() = "B".to_owned();
        refresh_playlists_view_if_visible(
            &runtime,
            &playlists_refresh,
            sidebar.current_selection(),
            "B",
            RowSetUpdate::Replace,
        );
        drain();
        assert_eq!(visible_positions(), vec!["3"]);

        window.destroy();
    });
}

#[test]
fn show_in_playlist_menu_open_on_ten_thousand_tracks_with_broad_limited_lists() {
    with_gtk(|| {
        let now = test_now();
        let clock = Arc::new(SettableClock::new(now));
        let tracks: Vec<Track> = (1..=10_000_i64)
            .map(|id| {
                let mut t = track(id, &format!("Song {:05}", 10_001 - id));
                t.metadata.artist = Some(format!("Artist {:03}", id % 200));
                t.rating = Rating::new((id % 6) as u8).expect("valid rating");
                t.statistics.play_count = (id % 250) as u64;
                t.statistics.last_played_at = Some(now - Duration::from_secs((10_001 - id) as u64));
                t.statistics.date_added_at = Some(now - Duration::from_secs((10_001 - id) as u64));
                t
            })
            .collect();
        let runtime = runtime_with_tracks_and_clock(tracks, clock);
        let folder = create_folder(&runtime, "Sets", None);
        for p in 1..=20_i64 {
            let pid = create_playlist(&runtime, &format!("Mix {p:02}"), Some(folder));
            let track_ids = ((p - 1) * 100 + 1..=p * 100)
                .map(|id| TrackId::new(id).expect("positive"))
                .collect();
            runtime
                .borrow_mut()
                .handle_command(ApplicationCommand::AddTracksToPlaylist {
                    playlist_id: pid,
                    track_ids,
                })
                .expect("populate playlist");
        }
        let all_checked = vec![SmartPlaylistRule::Bool(
            sustain_app_runtime::SmartPlaylistBoolRule {
                field: sustain_app_runtime::SmartPlaylistBoolField::Checked,
                equals: true,
            },
        )];
        for (name, selection, count) in [
            (
                "Top 500 Title",
                sustain_app_runtime::SmartPlaylistLimitSelection::TitleAscending,
                500,
            ),
            (
                "Top 500 Artist",
                sustain_app_runtime::SmartPlaylistLimitSelection::ArtistAscending,
                500,
            ),
            (
                "Top 250 Plays",
                sustain_app_runtime::SmartPlaylistLimitSelection::MostOftenPlayed,
                250,
            ),
            (
                "Top 250 Rating",
                sustain_app_runtime::SmartPlaylistLimitSelection::HighestRating,
                250,
            ),
            (
                "Top 100 Played",
                sustain_app_runtime::SmartPlaylistLimitSelection::MostRecentlyPlayed,
                100,
            ),
            (
                "Top 100 Added",
                sustain_app_runtime::SmartPlaylistLimitSelection::MostRecentlyAdded,
                100,
            ),
        ] {
            create_smart_playlist(
                &runtime,
                name,
                Some(folder),
                SmartPlaylistRuleSet {
                    match_kind: SmartPlaylistMatchKind::All,
                    rules: all_checked.clone(),
                    limit: Some(sustain_app_runtime::SmartPlaylistLimit {
                        count: NonZeroU32::new(count).expect("positive"),
                        selection,
                    }),
                },
            );
        }

        let sidebar = PlaylistSidebar::new(runtime.clone(), false);
        let content_stack = ContentStack::new(ContentPages::empty_but_songs(&gtk::Box::new(
            gtk::Orientation::Vertical,
            0,
        )));
        content_stack.set_visible_child_name(SONGS_VIEW);
        let stack_holder = Rc::new(RefCell::new(Some(content_stack)));
        let provider = show_in_playlist_provider(&runtime, &sidebar, &stack_holder);
        let window = gtk::Window::new();
        let anchor = gtk::Box::new(gtk::Orientation::Vertical, 0);
        window.set_child(Some(&anchor));
        window.present();
        let menu = TrackRowContextMenu::new(
            TrackContextActionSet::new(Vec::new()),
            window.clone(),
            TrackContextInvocationState::default(),
        )
        .with_add_to_playlist(add_to_playlist_provider(&runtime), Rc::new(|_, _| {}))
        .with_show_in_playlist(provider.clone(), Rc::new(|_, _| {}));

        let target = TrackId::new(10_000).expect("positive");
        let start_provider = Instant::now();
        let entries = provider(target);
        let provider_elapsed = start_provider.elapsed();

        let start_popup = Instant::now();
        menu.popup_at_parent(vec![target], vec![target], &anchor, &anchor, 0.0, 0.0);
        let popup_elapsed = start_popup.elapsed();

        eprintln!(
            "[PERF] 10k-track UI Show in Playlist: provider+collation={provider_elapsed:?} ({} entries), full popup_at_parent={popup_elapsed:?}",
            entries.len()
        );
        assert!(!entries.is_empty());

        let ctx = glib::MainContext::default();
        while ctx.iteration(false) {}
        window.destroy();
    });
}
