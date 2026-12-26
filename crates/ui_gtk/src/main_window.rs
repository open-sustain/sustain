// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
};

use gtk::prelude::*;
use gtk::{gio, glib};
use sustain_app_runtime::{
    CdImportProgress, CdImportRequest, CdImportResult, DeviceTarget, MetadataChange,
    NotificationAction, PlaybackCommand, PlaybackEvent, PlaybackQueueRequest, PlaybackQueueSource,
    PlaybackState, PlaylistEntry, PlaylistFolder, PlaylistFolderId, PlaylistItem, Rating,
    TocSnapshot, Track, TrackColumnLayout, TrackColumnLayoutScope, TrackId, TrackMetadata,
    UiSettings, UiSidebarSelection, UiWindowSize, ViewAs, normalize_query,
};
use sustain_i18n::gettext;

use super::{
    ALBUMS_VIEW, APP_ID, ARTISTS_VIEW, AnalysisProgressReceiver, ApplicationCommand,
    ApplicationRuntime, ApplicationRuntimeError, ArtworkChangedHolder, ArtworkFetchResultReceiver,
    CD_IMPORT_VIEW, CdLookupEventReceiver, ConnectedDevice, DEVICES_VIEW, DUPLICATES_VIEW,
    DevicePlanResultReceiver, DeviceSyncEventReceiver, HISTORY_VIEW,
    LibraryHydrationResultReceiver, MetadataWriterEventReceiver, MprisCommandReceiver,
    MtpDiscoveryResultReceiver, OnlineProgressReceiver, OpticalDiscoveryResultReceiver,
    PLAYLISTS_VIEW, PlaybackChangedCallback, SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MAX_WIDTH,
    SIDEBAR_MIN_WIDTH, SONGS_VIEW, STATISTICS_VIEW, SharedMprisService, SharedRuntime,
    ShowAlbumAction, ShowAlbumHolder, SmartPlaylistTrackStatus, SmartShuffleRebuildResultReceiver,
    TrackUpdatedReceiver, YoutubeAudioDownloadResultReceiver,
    accent::install_accent_css,
    albums::{AlbumMenu, AlbumsSource, AlbumsView},
    app_css::install_app_css,
    appearance::apply_appearance,
    artists::ArtistsView,
    artwork_loader::ArtworkLoader,
    backdrop_blur::BackdropBlur,
    carousel::Carousel,
    cd_import_panel::{CdImportPanel, CdImportRequestedCallback},
    command_controller::{SharedCommandController, UiCommandController},
    content_stack::{ContentPages, ContentStack},
    device_panel::DeviceSyncPanel,
    duplicate_consolidation::consolidate_duplicates_callback,
    duplicates::DuplicatesView,
    history::HistoryView,
    library_consolidation::{
        library_consolidation_requested_callback, maybe_auto_resume_library_consolidation,
    },
    library_import::{
        LIBRARY_DROP_INDICATOR_CLASS, install_file_drop_target, library_import_requested_callback,
    },
    library_scan::library_scan_requested_callback,
    list_playback::ListPlayer,
    list_size::apply_list_sizes,
    local_time_zone_monitor::LocalTimeZoneMonitor,
    mini_player::MiniPlayer,
    missing_track::{
        LocateMissingTrackCallback, PendingLocations, locate_missing_track_callback,
        missing_track_relocation_completed_callback, play_track_or_offer_locate,
    },
    now_playing::NowPlayingView,
    playlists_header::{PlaylistsHeader, PlaylistsHeaderState},
    playlists_page::PlaylistsPage,
    preferences::{
        PreferencesHooks, SortTagsChangedCallback, ViewSettingsChangedCallback,
        install_preferences_action,
    },
    queue_view::QueueView,
    shortcuts::{
        GlobalShortcutContext, create_new_playlist, install_global_shortcuts,
        open_new_smart_playlist_editor,
    },
    sidebar::{PlaylistSidebar, SidebarDeviceEntry, SidebarSelection, build_content_area},
    sidebar_context::{
        SidebarActionCallback, SidebarContextAction, SidebarContextMenu,
        new_playlist_folder_default_name, unique_default_name,
    },
    smart_playlist_editor::{SmartPlaylistEditorMode, open_smart_playlist_editor},
    statistics::StatisticsView,
    status_bar::StatusBar,
    titlebar::{
        Titlebar, build_titlebar, connect_titlebar_play_button, connect_titlebar_playback_controls,
        connect_titlebar_search, sync_play_pause_icon,
    },
    track_context::{
        AddToPlaylistCallback, AddToPlaylistEntry, AddToPlaylistProvider, ShowInPlaylistCallback,
        ShowInPlaylistEntry, ShowInPlaylistProvider, TrackActionCallback, TrackActionInvocation,
        TrackActionVisibility, TrackAnalyzeEnabledQuery, TrackAnalyzeRunCallback,
        TrackContextAction, TrackContextActionSet, TrackContextInvocationState,
        TrackRetrieveBusyQuery, TrackRetrieveRunCallback, TrackRowContextMenu,
    },
    track_context_ops::{
        GetInfoCallbackContext, add_to_queue_callback, copy_files_callback, get_info_callback,
        look_up_on_discogs_callback, play_next_callback, playback_has_current_track_visibility,
        show_album_callback, show_in_folder_callback, track_has_album_visibility,
    },
    track_summary::TrackSummary,
    track_table::{
        BeginEditCallback, EditSession, EditableField, RatingChangedCallback, RowDropPosition,
        RowReorderCallback, RowReorderDrop, RowSetUpdate, TrackActivatedCallback, TrackActivation,
        TrackTable, TrackTableRow, build_track_table,
    },
    view_as::{ViewAsChoice, ViewAsPane},
    youtube_audio_replacement::{
        youtube_audio_replacement_callback, youtube_audio_replacement_visibility,
    },
};

/// The main window's size until a session has saved one.
const DEFAULT_WINDOW_SIZE: UiWindowSize = UiWindowSize {
    width: 1100,
    height: 720,
};

mod mpris_bridge;
mod playback;
mod playlists;
mod result_consumers;
mod search;
mod sidebar_callbacks;
mod sidebar_collapse;
mod songs;
mod track_callbacks;
mod track_conversion;

pub(crate) use sidebar_collapse::{SHOW_SIDEBAR_ACTION, SidebarCollapseController};

use mpris_bridge::{MprisPublisher, install_mpris_command_consumer};
use playback::{
    VisibleViewQueues, current_track_metadata_changed_callback, install_playback_event_callback,
    install_playlists_header_playback, install_queue_resort, make_open_and_play,
    make_shuffle_library, make_shuffle_play, make_toggle_or_start_playback,
    playback_changed_callback, playlists_queue_source, songs_queue_source,
    track_activated_callback, update_play_pause_sensitivity,
};
use playlists::{
    PlaylistsViewRefreshContext, add_to_playlist_callback, add_to_playlist_provider,
    install_playlists_header_picture, install_playlists_view_activator,
    refresh_playlists_view_if_visible, refresh_shown_folder_callback, show_in_playlist_in_view,
    show_in_playlist_provider, update_playlists_view_tracks,
};
use result_consumers::{
    ArtworkFetchResultConsumerContext, LibraryHydrationResultConsumerContext,
    install_analysis_progress_consumer, install_artwork_fetch_result_consumer,
    install_device_plan_result_consumer, install_device_sync_event_consumer,
    install_library_changes_observer, install_library_hydration_result_consumer,
    install_metadata_writer_event_consumer, install_mtp_discovery_consumer,
    install_online_progress_consumer, install_smart_shuffle_launch_rebuild,
    install_smart_shuffle_rebuild_result_consumer, install_track_updated_consumer,
    install_youtube_audio_download_result_consumer,
};
use search::{NavigationSearchClear, SearchWiringContext, install_search_wiring};
use sidebar_callbacks::{
    sidebar_action_callback, sidebar_analysis_enabled_query, sidebar_analysis_run_callback,
    sidebar_delete_callback, sidebar_edit_smart_playlist_callback, sidebar_move_callback,
    sidebar_online_busy_query, sidebar_online_run_callback, sidebar_rename_callback,
    sidebar_selection_changed_callback, sidebar_tracks_drop_callback,
};
use songs::SongsViewRefresh;
use track_callbacks::{
    LibraryViewUpdateContext, artwork_changed_callback, begin_inline_edit_callback,
    library_view_update_callback, playlist_row_reorder_callback, playlist_track_context_actions,
    rating_changed_callback, track_context_actions,
};

/// Recompute the status-bar summary (track count, total duration) for
/// whichever view is currently visible. Fired after sidebar-driven
/// view switches, library mutations, and search keystrokes.
pub(crate) type VisibleSummaryRefreshCallback = Rc<dyn Fn()>;
/// Bring every library view but Songs up to date with the runtime's
/// library; see [`library_views_refresh_callback`].
type LibraryViewsRefreshCallback = Rc<dyn Fn()>;
type PostHydrationStartup = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

/// Channel receivers the main window installs as glib consumers on
/// the GTK main loop. Bundled into a struct rather than passed as
/// individual `build_main_window` parameters so the function signature
/// stays under clippy's argument-count threshold and so adding the
/// next background worker is a one-line struct extension instead of
/// touching every call site.
pub(crate) struct MainWindowAsyncReceivers {
    pub mpris_command_rx: MprisCommandReceiver,
    pub metadata_writer_event_rx: MetadataWriterEventReceiver,
    pub artwork_fetch_result_rx: ArtworkFetchResultReceiver,
    pub youtube_audio_download_result_rx: YoutubeAudioDownloadResultReceiver,
    pub analysis_progress_rx: AnalysisProgressReceiver,
    pub online_progress_rx: OnlineProgressReceiver,
    pub track_updated_rx: TrackUpdatedReceiver,
    pub smart_shuffle_rebuild_result_rx: SmartShuffleRebuildResultReceiver,
    pub device_sync_event_rx: DeviceSyncEventReceiver,
    pub device_plan_result_rx: DevicePlanResultReceiver,
    pub mtp_discovery_rx: MtpDiscoveryResultReceiver,
    pub optical_discovery_rx: OpticalDiscoveryResultReceiver,
    pub cd_lookup_rx: CdLookupEventReceiver,
    pub library_hydration_result_rx: LibraryHydrationResultReceiver,
}

pub(crate) fn build_main_window(
    app: &gtk::Application,
    runtime: SharedRuntime,
    mpris_service: Option<SharedMprisService>,
    artwork_cache_dir: PathBuf,
    database_path: PathBuf,
    receivers: MainWindowAsyncReceivers,
    launch_profile: Option<sustain_profiler::ProfileScope>,
) -> BuiltMainWindow {
    let MainWindowAsyncReceivers {
        mpris_command_rx,
        metadata_writer_event_rx,
        artwork_fetch_result_rx,
        youtube_audio_download_result_rx,
        analysis_progress_rx,
        online_progress_rx,
        track_updated_rx,
        smart_shuffle_rebuild_result_rx,
        device_sync_event_rx,
        device_plan_result_rx,
        mtp_discovery_rx,
        optical_discovery_rx,
        cd_lookup_rx,
        library_hydration_result_rx,
    } = receivers;
    let window_profile = sustain_profiler::ProfileScope::start();
    sustain_profiler::profile_mark!(window_profile, "build_main_window entered");
    // Coarse timing landmarks live in this function (and in `main` /
    // `ui_gtk::run`) so a launch regression is visible when profiling
    // is enabled. Keep them sparse: only phases that can plausibly grow
    // with library size or new features warrant a print. Per-callback
    // timings inside hot paths are intentionally absent.
    let initial_ui_settings = runtime.borrow().settings().ui.clone();
    let window_size = initial_ui_settings
        .window_size
        .unwrap_or(DEFAULT_WINDOW_SIZE);
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title(gettext("Sustain"))
        .default_width(i32::try_from(window_size.width).unwrap_or(i32::MAX))
        .default_height(i32::try_from(window_size.height).unwrap_or(i32::MAX))
        .maximized(initial_ui_settings.window_maximized)
        .build();
    install_app_icon();
    window.set_icon_name(Some(APP_ID));
    install_app_css();
    install_accent_css();
    apply_appearance(initial_ui_settings.appearance);
    apply_list_sizes(
        initial_ui_settings.song_list_size,
        initial_ui_settings.sidebar_size,
    );

    let initial_search_text = initial_ui_settings.search_text.trim().to_owned();

    // Shared current-search-text state. Captured by all view-rebuild paths
    // and persisted on normal shutdown with the rest of the UI session.
    let current_search_text: Rc<RefCell<String>> =
        Rc::new(RefCell::new(initial_search_text.clone()));

    // Library hydration is always deferred in the app path (`main.rs`
    // hydrates synchronously only for the force-backfill CLI command,
    // which never reaches the window). The library is therefore empty
    // while this function runs: the songs table and the status bar start
    // from explicitly empty rows — like the playlists table below — and
    // the hydration-complete consumer populates them.
    sustain_profiler::profile_mark!(
        window_profile,
        "library rows materialized (0 rows; hydration deferred)"
    );
    let status_bar = {
        let runtime_for_cancel = runtime.clone();
        let window_for_action = window.downgrade();
        StatusBar::new(
            Rc::new(move || {
                runtime_for_cancel
                    .borrow()
                    .request_background_task_cancellation();
            }),
            Rc::new(move |action| {
                let Some(window) = window_for_action.upgrade() else {
                    return;
                };
                match action {
                    NotificationAction::ShowImportFailures(report) => {
                        crate::import_failures_dialog::show_import_failures(
                            window.upcast_ref(),
                            report,
                        );
                    }
                }
            }),
        )
    };
    let command_controller: SharedCommandController =
        Rc::new(UiCommandController::new(runtime.clone()));
    // Wire the lane to observe runtime notifications before any
    // callback can push a notification — otherwise an early ephemeral
    // would land in the queue without a renderer attached.
    status_bar.attach_to_runtime(&runtime);

    let songs_table_holder: Rc<RefCell<Option<TrackTable>>> = Rc::new(RefCell::new(None));
    // The album grids: the library's, and the playlists'.
    let album_grids_holder: Rc<RefCell<Vec<AlbumsView>>> = Rc::default();
    let artists_view_holder: Rc<RefCell<Option<ArtistsView>>> = Rc::new(RefCell::new(None));
    let playlists_table_holder: Rc<RefCell<Option<TrackTable>>> = Rc::new(RefCell::new(None));
    // The queue popover is built after the titlebar (it parents itself to
    // the Next button), but the playback-changed callback is built before
    // it; the holder lets that callback reach the queue once it exists so
    // skipping a track refreshes an open queue live.
    let queue_view_holder: Rc<RefCell<Option<QueueView>>> = Rc::new(RefCell::new(None));

    // One artwork loader for the whole window. Sharing it across views
    // means the on-disk cache, in-memory cache, and worker pool are all
    // single-instance — a track resolved by the Albums grid is
    // immediately available to the now-playing tile and vice versa.
    // Construction launches worker threads, so do it once after the
    // metadata service is installed and before any view subscribes.
    let metadata_service = runtime
        .borrow()
        .metadata_service()
        .expect("metadata service must be installed before building the main window");
    let artwork_loader = ArtworkLoader::new(metadata_service, artwork_cache_dir.clone());
    let mpris = mpris_service.map(|service| {
        MprisPublisher::new(
            service,
            runtime.clone(),
            artwork_loader.clone(),
            &artwork_cache_dir,
        )
    });

    let now_playing = NowPlayingView::new(
        runtime.clone(),
        command_controller.clone(),
        artwork_loader.clone(),
    );
    let initial_volume = runtime.borrow().settings().playback.volume;
    let titlebar = build_titlebar(now_playing.widget(), initial_volume);
    titlebar.set_search_text(&initial_search_text);
    let cd_import_panel_holder: Rc<RefCell<Option<CdImportPanel>>> = Rc::new(RefCell::new(None));
    let playback_changed = playback_changed_callback(
        &runtime,
        &now_playing,
        &titlebar,
        songs_table_holder.clone(),
        album_grids_holder.clone(),
        artists_view_holder.clone(),
        cd_import_panel_holder.clone(),
        playlists_table_holder.clone(),
        queue_view_holder.clone(),
        mpris.clone(),
    );
    connect_titlebar_playback_controls(
        &titlebar,
        &runtime,
        command_controller.clone(),
        playback_changed.clone(),
        {
            let mpris = mpris.clone();
            Rc::new(move |volume| {
                if let Some(mpris) = &mpris {
                    mpris.publish_volume(volume);
                }
            })
        },
    );
    // A seek with the progress bar moves the position MPRIS reports.
    now_playing.connect_seeked(playback_changed.clone());
    install_playback_event_callback(&runtime, &command_controller, &playback_changed);
    install_mpris_command_consumer(
        mpris_command_rx,
        command_controller.clone(),
        playback_changed.clone(),
        titlebar.clone(),
        app.clone(),
        window.clone(),
    );

    let sidebar = PlaylistSidebar::new(
        runtime.clone(),
        initial_ui_settings.playlists_section_collapsed,
    );
    sidebar.collapse_playlist_folders(&initial_ui_settings.collapsed_playlist_folders);
    let sidebar_widget = sidebar.widget();

    let artwork_changed_holder: ArtworkChangedHolder = Rc::new(RefCell::new(None));
    let parent_window = window.clone().upcast::<gtk::Window>();
    let pending_locations: PendingLocations = Rc::new(RefCell::new(HashMap::new()));
    let missing_track_relocation_completed = missing_track_relocation_completed_callback(
        &parent_window,
        &command_controller,
        &pending_locations,
        playback_changed.clone(),
        &artwork_loader,
    );
    let locate_missing_track = locate_missing_track_callback(
        &parent_window,
        &command_controller,
        &pending_locations,
        &missing_track_relocation_completed,
        &artwork_loader,
    );
    // What the Songs and Playlists tables list, read when a row is
    // activated or the user re-sorts: the queue those define.
    let songs_list_source = {
        let current_search_text = current_search_text.clone();
        move || Some(songs_queue_source(&current_search_text.borrow()))
    };
    let playlists_list_source = {
        let sidebar = sidebar.clone();
        let current_search_text = current_search_text.clone();
        move || playlists_queue_source(sidebar.current_selection(), &current_search_text.borrow())
    };
    let library_track_activated = track_activated_callback(
        &command_controller,
        playback_changed.clone(),
        &locate_missing_track,
        songs_list_source.clone(),
    );
    let show_album_holder: ShowAlbumHolder = Rc::new(RefCell::new(None));
    let show_in_playlist_content_stack: Rc<RefCell<Option<ContentStack>>> =
        Rc::new(RefCell::new(None));
    let show_in_playlist_holder: Rc<RefCell<Option<ShowInPlaylistCallback>>> =
        Rc::new(RefCell::new(None));
    let track_context_invocation = TrackContextInvocationState::default();
    let context_actions = track_context_actions(
        &runtime,
        &parent_window,
        &show_album_holder,
        &command_controller,
        playback_changed.clone(),
        artwork_changed_holder.clone(),
        &artwork_loader,
    );
    let add_to_playlist_provider = add_to_playlist_provider(&runtime);
    let add_to_playlist_callback = add_to_playlist_callback(&command_controller);
    let show_in_playlist_provider =
        show_in_playlist_provider(&runtime, &sidebar, &show_in_playlist_content_stack);
    let show_in_playlist_callback: ShowInPlaylistCallback = {
        let holder = show_in_playlist_holder.clone();
        Rc::new(move |item, track_id| {
            let action = holder.borrow().clone();
            if let Some(action) = action {
                action(item, track_id);
            }
        })
    };
    let context_menu = TrackRowContextMenu::new(
        context_actions,
        parent_window.clone(),
        track_context_invocation.clone(),
    )
    .with_add_to_playlist(
        add_to_playlist_provider.clone(),
        add_to_playlist_callback.clone(),
    )
    .with_show_in_playlist(
        show_in_playlist_provider.clone(),
        show_in_playlist_callback.clone(),
    )
    .with_analyze_menu(
        track_analyze_run_callback(&runtime),
        analysis_enabled_query(&runtime),
    )
    .with_retrieve_menu(
        track_retrieve_run_callback(&runtime),
        online_busy_query(&runtime),
        youtube_audio_replacement_callback(&parent_window, &command_controller),
        youtube_audio_replacement_visibility(&runtime),
    );
    let playlist_context_actions = playlist_track_context_actions(
        &runtime,
        &parent_window,
        &show_album_holder,
        &command_controller,
        playback_changed.clone(),
        artwork_changed_holder.clone(),
        &artwork_loader,
        &sidebar,
    );
    let playlist_context_menu = TrackRowContextMenu::new(
        playlist_context_actions,
        parent_window.clone(),
        track_context_invocation.clone(),
    )
    .with_add_to_playlist(add_to_playlist_provider, add_to_playlist_callback)
    .with_show_in_playlist(show_in_playlist_provider, show_in_playlist_callback)
    .with_analyze_menu(
        track_analyze_run_callback(&runtime),
        analysis_enabled_query(&runtime),
    )
    .with_retrieve_menu(
        track_retrieve_run_callback(&runtime),
        online_busy_query(&runtime),
        youtube_audio_replacement_callback(&parent_window, &command_controller),
        youtube_audio_replacement_visibility(&runtime),
    );
    let rating_changed = rating_changed_callback(&command_controller);
    let songs_inline_edit = begin_inline_edit_callback(&runtime, &command_controller);
    let songs_table = build_track_table(
        Vec::new(),
        Some(library_track_activated.clone()),
        Some(context_menu.clone()),
        Some(rating_changed.clone()),
        None,
        Some(songs_inline_edit),
    );
    sustain_profiler::profile_mark!(
        window_profile,
        "Songs table populated (0 rows; hydration deferred)"
    );
    songs_table_holder.replace(Some(songs_table.clone()));
    let albums_view = AlbumsView::new(
        AlbumsSource::Library,
        runtime.clone(),
        command_controller.clone(),
        playback_changed.clone(),
        context_menu.clone(),
        locate_missing_track.clone(),
        artwork_loader.clone(),
    );
    album_grids_holder.borrow_mut().push(albums_view.clone());
    // The selected artist's songs, which Artists shows as a list or in
    // Carousel: played in the order the table lists them.
    let artist_songs_table = build_track_table(
        Vec::new(),
        Some(track_activated_callback(
            &command_controller,
            playback_changed.clone(),
            &locate_missing_track,
            || Some(PlaybackQueueSource::Artist),
        )),
        Some(context_menu.clone()),
        Some(rating_changed.clone()),
        None,
        Some(begin_inline_edit_callback(&runtime, &command_controller)),
    );
    install_queue_resort(&artist_songs_table, &command_controller, || {
        Some(PlaybackQueueSource::Artist)
    });
    let list_player = ListPlayer::new(&command_controller, &playback_changed);
    let artist_songs_carousel = Carousel::new(
        &artist_songs_table,
        runtime.clone(),
        artwork_loader.clone(),
        AlbumMenu::new(list_player.clone(), context_menu.clone()),
    );
    let artists_view = ArtistsView::new(
        runtime.clone(),
        command_controller.clone(),
        playback_changed.clone(),
        context_menu.clone(),
        locate_missing_track.clone(),
        artwork_loader.clone(),
        artist_songs_carousel.clone(),
        initial_ui_settings.artist_list_width,
    );
    artists_view.show_as(initial_ui_settings.artists_view_as);
    artists_view_holder.replace(Some(artists_view.clone()));
    // The search restored from the last session. The search wiring only
    // forwards changes to it, so the views would otherwise start unfiltered.
    albums_view.set_search_text(initial_search_text.clone());
    artists_view.set_search_text(initial_search_text.clone());
    let duplicates_view = DuplicatesView::new(
        runtime.clone(),
        command_controller.clone(),
        context_menu.clone(),
        track_activated_callback(
            &command_controller,
            playback_changed.clone(),
            &locate_missing_track,
            || Some(PlaybackQueueSource::Duplicates),
        ),
        rating_changed.clone(),
        begin_inline_edit_callback(&runtime, &command_controller),
    );
    let history_view = HistoryView::new(
        runtime.clone(),
        command_controller.clone(),
        context_menu.clone(),
        track_activated_callback(
            &command_controller,
            playback_changed.clone(),
            &locate_missing_track,
            || Some(PlaybackQueueSource::History),
        ),
        rating_changed.clone(),
        begin_inline_edit_callback(&runtime, &command_controller),
    );
    let playlist_row_reorder =
        playlist_row_reorder_callback(&command_controller, &runtime, &sidebar);
    let playlist_track_activated = track_activated_callback(
        &command_controller,
        playback_changed.clone(),
        &locate_missing_track,
        playlists_list_source.clone(),
    );
    // Inline editing in the Playlists view (regular and smart playlists
    // share this table). A separate hooks instance from the Songs table's
    // because each `InlineEditController` owns its table's open-edit state.
    // Edits route through the same `UpdateMetadata` path, and reach the
    // view as a committed track change: for a smart playlist whose
    // membership the edit changes, the view reflows; otherwise the row
    // refreshes in place.
    // Dragging rows to reorder them does not contend with the edit click:
    // the click never claims its press, and a drag starts only once the
    // pointer moves past the drag threshold (#158).
    let playlists_inline_edit = begin_inline_edit_callback(&runtime, &command_controller);
    let playlists_table = build_track_table(
        Vec::new(),
        Some(playlist_track_activated),
        Some(playlist_context_menu.clone()),
        Some(rating_changed),
        Some(playlist_row_reorder),
        Some(playlists_inline_edit),
    );
    playlists_table_holder.replace(Some(playlists_table.clone()));
    install_queue_resort(&songs_table, &command_controller, songs_list_source);
    install_queue_resort(&playlists_table, &command_controller, playlists_list_source);
    let playlists_columns_scope = PlaylistsColumnsScope::default();
    install_track_column_layout_persistence(
        &runtime,
        &songs_table,
        &playlists_table,
        &artist_songs_table,
        &playlists_columns_scope,
    );
    playback_changed();
    sustain_profiler::profile_mark!(window_profile, "tables/playback wired");
    let playlists_header = PlaylistsHeader::new(&artwork_loader);
    let playlist_albums = AlbumsView::new(
        AlbumsSource::List,
        runtime.clone(),
        command_controller.clone(),
        playback_changed.clone(),
        context_menu.clone(),
        locate_missing_track.clone(),
        artwork_loader.clone(),
    );
    album_grids_holder
        .borrow_mut()
        .push(playlist_albums.clone());
    let playlists_carousel = Carousel::new(
        &playlists_table,
        runtime.clone(),
        artwork_loader.clone(),
        AlbumMenu::new(list_player.clone(), playlist_context_menu.clone()),
    );
    let playlists_page = PlaylistsPage::new(
        &playlists_header,
        playlists_carousel.clone(),
        playlist_albums.clone(),
        initial_ui_settings.playlists_view_as,
    );
    let songs_drop_indicator = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    songs_drop_indicator.add_css_class(LIBRARY_DROP_INDICATOR_CLASS);
    songs_drop_indicator.set_can_target(false);
    songs_drop_indicator.set_hexpand(true);
    songs_drop_indicator.set_vexpand(true);

    let songs_drop_overlay = gtk::Overlay::new();
    songs_drop_overlay.set_hexpand(true);
    songs_drop_overlay.set_vexpand(true);
    // Music shows its list's page as a carousel too, the strip shown.
    let music_carousel = Carousel::new(
        &songs_table,
        runtime.clone(),
        artwork_loader.clone(),
        AlbumMenu::new(list_player.clone(), context_menu.clone()),
    );
    music_carousel.set_shown(initial_ui_settings.music_view_as == ViewAs::Carousel);
    songs_drop_overlay.set_child(Some(music_carousel.widget()));
    songs_drop_overlay.add_overlay(&songs_drop_indicator);

    let device_panel = DeviceSyncPanel::new(runtime.clone(), command_controller.clone());
    window.connect_is_active_notify({
        let device_panel = device_panel.clone();
        move |window| {
            if window.is_active() {
                device_panel.recheck_blocked_plan();
            }
        }
    });
    let cd_import_panel = CdImportPanel::new(runtime.clone());
    cd_import_panel_holder.replace(Some(cd_import_panel.clone()));
    install_audio_cd_playback(
        &cd_import_panel,
        &runtime,
        &command_controller,
        &playback_changed,
    );
    let statistics_view = StatisticsView::new(runtime.clone());
    let content_stack = ContentStack::new(ContentPages {
        songs: songs_drop_overlay.clone().upcast(),
        albums: albums_view.widget().upcast(),
        artists: artists_view.widget().upcast(),
        duplicates: duplicates_view.widget().upcast(),
        statistics: statistics_view.widget().upcast(),
        history: history_view.widget().upcast(),
        playlists: playlists_page.widget().clone().upcast(),
        devices: device_panel.widget().clone().upcast(),
        cd_import: cd_import_panel.widget().clone().upcast(),
    });
    show_in_playlist_content_stack.replace(Some(content_stack.clone()));
    install_albums_view_activator(&content_stack, &albums_view);
    install_artists_view_activator(&content_stack, &artists_view);
    install_duplicates_view(&content_stack, &sidebar, &duplicates_view);
    install_history_view(&window, &content_stack, &sidebar, &history_view);
    install_statistics_view_activator(&content_stack, &statistics_view);
    install_devices_section(DevicesSectionContext {
        content_stack: &content_stack,
        sidebar: &sidebar,
        device_panel: &device_panel,
        cd_import_panel: &cd_import_panel,
        runtime: &runtime,
        mtp_discovery_rx,
        optical_discovery_rx,
        cd_lookup_rx,
        playback_changed: playback_changed.clone(),
    });
    // The playlists table is built empty. It only needs to be populated
    // when the user actually opens the Playlists view; rebuilding it on
    // every library change / selection change while Songs is visible
    // is wasted work and dominates startup time on large libraries
    // (measured: ~672ms for 8890 rows in `replace_rows`).
    let playlists_dirty: Rc<Cell<bool>> = Rc::new(Cell::new(true));
    let time_zone = LocalTimeZoneMonitor::new().expect("watch the local time zone");
    install_local_time_zone_redraw(
        &time_zone,
        &[&songs_table, &playlists_table, &artist_songs_table],
        &duplicates_view,
        &history_view,
        &statistics_view,
    );
    let playlists_refresh = PlaylistsViewRefreshContext::new(
        &content_stack,
        &playlists_page,
        &status_bar,
        &playlists_dirty,
        &time_zone,
    );
    install_playlists_view_activator(&playlists_refresh, &runtime, &sidebar, &current_search_text);
    install_playlists_header_picture(
        &playlists_refresh,
        &runtime,
        &command_controller,
        &sidebar,
        &current_search_text,
    );
    let songs_refresh =
        SongsViewRefresh::install(&content_stack, &songs_table, &runtime, &current_search_text);
    sustain_profiler::profile_mark!(window_profile, "content stack + activators installed");
    let view_queues = VisibleViewQueues {
        content_stack: content_stack.clone(),
        songs_refresh: songs_refresh.clone(),
        albums_view: albums_view.clone(),
        artists_view: artists_view.clone(),
        playlists_table: playlists_table.clone(),
        duplicates_view: duplicates_view.clone(),
        history_view: history_view.clone(),
        sidebar: sidebar.clone(),
        current_search_text: current_search_text.clone(),
        cd_import_panel: cd_import_panel.clone(),
    };
    install_playlists_header_playback(
        &playlists_header,
        &command_controller,
        &view_queues,
        &playback_changed,
    );
    sidebar.set_list_player(list_player);
    sidebar.set_open_and_play_callback(make_open_and_play(
        &command_controller,
        &view_queues,
        &playback_changed,
    ));
    sidebar.set_shuffle_library_callback(make_shuffle_library(
        &command_controller,
        &view_queues,
        &playback_changed,
    ));
    // The Play button's behaviour depends on the visible view, which now
    // exists. One shared closure drives both the button and the Space
    // shortcut so the two surfaces never diverge.
    let toggle_or_start_playback = make_toggle_or_start_playback(
        &command_controller,
        &runtime,
        &view_queues,
        &playback_changed,
    );
    connect_titlebar_play_button(&titlebar, toggle_or_start_playback.clone());
    let shuffle_play = make_shuffle_play(&command_controller, &view_queues, &playback_changed);
    let visible_summary_refresh = visible_summary_refresh_callback(
        &runtime,
        &content_stack,
        &status_bar,
        &songs_table,
        &playlists_table,
        &playlists_header,
        &duplicates_view,
        &history_view,
        &albums_view,
        &artists_view,
        &current_search_text,
    );
    device_panel.set_summary_refresh(visible_summary_refresh.clone());
    device_panel.set_device_forgotten_callback({
        let sidebar = sidebar.clone();
        Rc::new(move || sidebar.restore_persistent_selection())
    });
    duplicates_view.set_summary_refresh(visible_summary_refresh.clone());
    history_view.set_summary_refresh(visible_summary_refresh.clone());
    artists_view.set_summary_refresh(visible_summary_refresh.clone());
    let library_views_refresh = library_views_refresh_callback(
        &runtime,
        &albums_view,
        &artists_view,
        &duplicates_view,
        &history_view,
        &statistics_view,
        &playlists_refresh,
        &sidebar,
        &titlebar,
        &current_search_text,
        visible_summary_refresh.clone(),
    );
    let library_view_update = library_view_update_callback(LibraryViewUpdateContext {
        runtime: &runtime,
        songs_table: &songs_table,
        albums_view: &albums_view,
        playlist_albums: &playlist_albums,
        artists_view: &artists_view,
        carousels: &[
            music_carousel.clone(),
            artist_songs_carousel.clone(),
            playlists_carousel.clone(),
        ],
        duplicates_view: &duplicates_view,
        history_view: &history_view,
        statistics_view: &statistics_view,
        playlists_refresh: &playlists_refresh,
        sidebar: &sidebar,
        titlebar: &titlebar,
        visible_summary_refresh: visible_summary_refresh.clone(),
        current_search_text: &current_search_text,
        device_panel: &device_panel,
        now_playing: &now_playing,
        current_track_metadata_changed: current_track_metadata_changed_callback(
            &runtime,
            &now_playing,
            mpris.clone(),
        ),
        queue_view_holder: queue_view_holder.clone(),
    });
    artwork_changed_holder.replace(Some(artwork_changed_callback(library_view_update.clone())));
    install_metadata_writer_event_consumer(
        metadata_writer_event_rx,
        runtime.clone(),
        artwork_changed_holder.clone(),
        missing_track_relocation_completed,
        artwork_loader.clone(),
    );
    install_artwork_fetch_result_consumer(ArtworkFetchResultConsumerContext {
        receiver: artwork_fetch_result_rx,
        runtime: runtime.clone(),
        command_controller: command_controller.clone(),
        artwork_loader: artwork_loader.clone(),
        now_playing: now_playing.clone(),
        playback_changed: playback_changed.clone(),
        artwork_changed_holder: artwork_changed_holder.clone(),
    });
    install_youtube_audio_download_result_consumer(
        youtube_audio_download_result_rx,
        runtime.clone(),
    );
    install_analysis_progress_consumer(analysis_progress_rx, runtime.clone());
    install_online_progress_consumer(online_progress_rx, runtime.clone());
    install_library_changes_observer(&runtime, library_view_update);
    install_track_updated_consumer(track_updated_rx, runtime.clone());
    install_smart_shuffle_rebuild_result_consumer(smart_shuffle_rebuild_result_rx, runtime.clone());
    install_device_plan_result_consumer(
        device_plan_result_rx,
        runtime.clone(),
        device_panel.clone(),
    );
    install_device_sync_event_consumer(
        device_sync_event_rx,
        runtime.clone(),
        sidebar.clone(),
        device_panel.clone(),
    );
    // The sidebar is now the sole navigation surface: its selection,
    // with Music's View As, chooses which content-stack page is visible
    // (Music → SONGS_VIEW or ALBUMS_VIEW, an Item → PLAYLISTS_VIEW). The
    // non-default pages are shown AFTER first-frame by
    // [`DeferredStartup`] so the cold-start budget covers only the
    // cheap Music list.
    let view_as = ViewAsChoice::new(
        app,
        initial_ui_settings.music_view_as,
        initial_ui_settings.artists_view_as,
        initial_ui_settings.playlists_view_as,
    );
    {
        let sidebar = sidebar.clone();
        let artists_view = artists_view.clone();
        let playlists_page = playlists_page.clone();
        view_as.connect_changed(move |pane, view_as| match pane {
            ViewAsPane::Music => {
                music_carousel.set_shown(view_as == ViewAs::Carousel);
                sidebar.select_music();
            }
            ViewAsPane::Artists => artists_view.show_as(view_as),
            ViewAsPane::Playlists => playlists_page.show_as(view_as),
        });
    }
    view_as.follow_page(content_stack.visible_child_name().as_deref());
    {
        let view_as = view_as.clone();
        content_stack.connect_visible_child_name_notify(move |stack| {
            view_as.follow_page(stack.visible_child_name().as_deref());
        });
    }
    sidebar.set_selection_changed(sidebar_selection_changed_callback(
        &runtime,
        &playlists_table,
        &playlists_columns_scope,
        &playlists_refresh,
        &content_stack,
        &view_as,
        visible_summary_refresh.clone(),
        &current_search_text,
    ));
    let device_populate: Box<dyn FnOnce()> = {
        let sidebar = sidebar.clone();
        let runtime = runtime.clone();
        Box::new(move || {
            // Kick the async Android/MTP and optical-disc probes so a phone
            // or audio CD already present at launch appears once the workers
            // resolve (their discovery consumers re-render); show block
            // devices immediately. Both probes run only after this
            // first-idle landmark, so they never count against cold start.
            runtime.borrow_mut().refresh_mtp_devices();
            runtime.borrow_mut().refresh_optical_discs();
            sidebar.set_devices(&device_entries(&runtime));
        })
    };
    let resume_pending_metadata_writes: Box<dyn FnOnce()> = {
        let runtime = runtime.clone();
        Box::new(move || runtime.borrow().resume_pending_metadata_writes())
    };
    let initialize_queue_view: Box<dyn FnOnce()> = {
        let runtime = runtime.clone();
        let command_controller = command_controller.clone();
        let artwork_loader = artwork_loader.clone();
        let playback_changed = playback_changed.clone();
        let next_button = titlebar.next_button();
        let previous_button = titlebar.previous_button();
        let window = window.clone();
        let queue_view_holder = queue_view_holder.clone();
        Box::new(move || {
            // The queue popover opens on a secondary click on the Next
            // button, or the Menu key or Shift+F10 while it has focus. Construct it after the first-idle landmark so startup
            // does not realize its list factory before the first paint.
            let queue_view = QueueView::new(
                runtime,
                command_controller,
                artwork_loader,
                playback_changed,
                &next_button,
                &previous_button,
                window.upcast_ref(),
            );
            queue_view_holder.replace(Some(queue_view));
        })
    };
    let consolidation_requested = library_consolidation_requested_callback(&runtime);
    let deferred_startup = DeferredStartup::new(
        launch_selection(
            initial_ui_settings.sidebar_selection,
            initial_ui_settings.music_view_as,
        ),
        sidebar.clone(),
        initialize_queue_view,
        device_populate,
        resume_pending_metadata_writes,
        runtime.clone(),
        consolidation_requested.clone(),
    );
    install_library_hydration_result_consumer(LibraryHydrationResultConsumerContext {
        receiver: library_hydration_result_rx,
        runtime: runtime.clone(),
        songs_table: songs_table.clone(),
        sidebar: sidebar.clone(),
        current_search_text: current_search_text.clone(),
        library_views_refresh: library_views_refresh.clone(),
        post_hydration_startup: deferred_startup.post_hydration_startup(),
        launch_profile,
    });
    let navigation_search_clear = install_search_wiring(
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
            view_queues: view_queues.clone(),
            visible_summary_refresh: visible_summary_refresh.clone(),
        },
    );
    sidebar.install_context_menu(SidebarContextMenu::new(sidebar_action_callback(
        &window,
        &command_controller,
        &runtime,
        &sidebar,
    )));
    let refresh_shown_folder =
        refresh_shown_folder_callback(&runtime, &playlists_refresh, &sidebar, &current_search_text);
    sidebar.set_move_callback(sidebar_move_callback(
        &command_controller,
        &runtime,
        &sidebar,
        &refresh_shown_folder,
    ));
    sidebar.set_rename_callback(sidebar_rename_callback(
        &command_controller,
        &runtime,
        &sidebar,
        &playlists_refresh,
    ));
    sidebar.set_delete_callback(sidebar_delete_callback(
        &command_controller,
        &sidebar,
        &refresh_shown_folder,
    ));
    sidebar.set_tracks_drop_callback(sidebar_tracks_drop_callback(&command_controller));
    sidebar.set_duplicate_callback(sidebar_callbacks::sidebar_duplicate_callback(
        &command_controller,
        &runtime,
        &sidebar,
    ));
    sidebar.set_edit_smart_playlist_callback(sidebar_edit_smart_playlist_callback(
        &window,
        &command_controller,
        &runtime,
        &sidebar,
        &playlists_refresh,
        &current_search_text,
        &refresh_shown_folder,
    ));
    sidebar.set_analysis_run_callback(sidebar_analysis_run_callback(&runtime));
    sidebar.set_online_run_callback(sidebar_online_run_callback(&runtime));
    sidebar.set_analysis_enabled_query(sidebar_analysis_enabled_query(&runtime));
    sidebar.set_online_busy_query(sidebar_online_busy_query(&runtime));
    let scan_requested = library_scan_requested_callback(&runtime);
    install_cd_import_requested(&cd_import_panel, &sidebar, &runtime, &playback_changed);
    let import_requested = library_import_requested_callback(&runtime);
    install_file_drop_target(&songs_drop_overlay, &songs_drop_indicator, import_requested);
    // Re-applies the Views toggles to the live UI the instant they
    // change: the sidebar's optional Library rows and the Now
    // Playing waveform.
    let apply_checkboxes = {
        let tables = [
            songs_table.clone(),
            playlists_table.clone(),
            artist_songs_table.clone(),
        ];
        let controller = command_controller.clone();
        move || {
            let show = controller
                .runtime()
                .borrow()
                .settings()
                .library
                .show_track_checkboxes;
            for table in &tables {
                let controller = controller.clone();
                table.show_checkboxes(show, move |track_ids, checked| {
                    let _ = controller
                        .dispatch(ApplicationCommand::SetTracksChecked { track_ids, checked });
                });
            }
        }
    };
    apply_checkboxes();
    let view_settings_changed: ViewSettingsChangedCallback = {
        let sidebar = sidebar.clone();
        let now_playing = now_playing.clone();
        let playlists_table = playlists_table.clone();
        let runtime = runtime.clone();
        std::rc::Rc::new(move || {
            apply_checkboxes();
            playlists_table.refresh_status_column_width();
            let now_playing_state = {
                let runtime = runtime.borrow();
                let ui = &runtime.settings().ui;
                sidebar.apply_view_settings(ui);
                runtime.now_playing()
            };
            now_playing.refresh(&now_playing_state);
        })
    };

    // Re-files the Songs table and every other library list under the
    // sort-tag preference the instant it changes.
    let sort_tags_changed: SortTagsChangedCallback = {
        let songs_refresh = songs_refresh.clone();
        let library_views_refresh = library_views_refresh.clone();
        std::rc::Rc::new(move || {
            songs_refresh.refresh();
            library_views_refresh();
        })
    };
    let preferences_hooks = PreferencesHooks {
        scan_requested: scan_requested.clone(),
        consolidation_requested: consolidation_requested.clone(),
        view_settings_changed,
        sort_tags_changed,
    };

    install_preferences_action(
        app,
        &window,
        command_controller.clone(),
        database_path.clone(),
        preferences_hooks.clone(),
    );

    let main_content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    main_content.set_hexpand(true);
    main_content.set_vexpand(true);
    let command_controller_for_global_shortcuts = command_controller.clone();

    main_content.append(content_stack.widget());

    // gtk::Paned keeps drag-resize between SIDEBAR_MIN_WIDTH and
    // SIDEBAR_MAX_WIDTH, with the user's manually-set width preserved
    // for the next launch via the sidebar collapse controller. The
    // collapse animation tweens the Paned position rather than
    // hiding the sidebar widget, so the existing min/max clamp and
    // drag handle survive untouched. Construct the controller before
    // wiring shortcuts so Ctrl+N / Ctrl+Alt+N can re-expand a
    // collapsed sidebar before arming a row rename.
    // The status pill floats over the content column alone, so it centres
    // on it rather than on the window.
    let content_column = gtk::Overlay::new();
    content_column.set_child(Some(&main_content));
    status_bar.float_over(&content_column, &main_content);
    // On Artists, the summary is the selected artist's, so the pill
    // centres on their side of the view, and follows the artist list's
    // edge as it is dragged.
    status_bar.centre_over(artists_view.detail());
    {
        let status_bar = status_bar.clone();
        artists_view
            .widget()
            .connect_position_notify(move |_| status_bar.relayout());
    }
    let content_area = build_content_area(&sidebar_widget, &content_column);
    let collapse_controller = SidebarCollapseController::new(
        content_area.clone(),
        initial_ui_settings.sidebar_collapsed,
        initial_ui_settings.sidebar_width,
    );

    let albums_view_for_reveal = albums_view.clone();
    let sidebar_for_show_album = sidebar.clone();
    let titlebar_for_show_album = titlebar.clone();
    let view_as_for_show_album = view_as.clone();
    let show_album_action: ShowAlbumAction = Rc::new(move |track_id| {
        view_as_for_show_album.show_music(ViewAs::Albums, &sidebar_for_show_album);
        if albums_view_for_reveal.reveal_album_for_track(track_id)
            || !albums_view_for_reveal.groups_track(track_id)
        {
            return;
        }
        // The album is there but the search hides it: the Albums page
        // searches album fields, so a search that found the track need
        // not find its album. Clear the shared search, then reveal.
        titlebar_for_show_album.set_search_text("");
        albums_view_for_reveal.reveal_album_for_track(track_id);
    });
    show_album_holder.replace(Some(show_album_action));
    {
        let runtime = runtime.clone();
        let sidebar = sidebar.clone();
        let view_as = view_as.clone();
        let playlists_page = playlists_page.clone();
        let navigation_search_clear = navigation_search_clear.clone();
        show_in_playlist_holder.replace(Some(Rc::new(move |target, track_id| {
            show_in_playlist_in_view(
                &runtime,
                &sidebar,
                &view_as,
                &playlists_page,
                &navigation_search_clear,
                target,
                track_id,
            );
        })));
    }
    install_global_shortcuts(GlobalShortcutContext {
        app: app.clone(),
        window: window.clone(),
        command_controller: command_controller_for_global_shortcuts,
        runtime: runtime.clone(),
        sidebar: sidebar.clone(),
        view_as: view_as.clone(),
        sidebar_collapse: collapse_controller.clone(),
        titlebar: titlebar.clone(),
        mini_player: MiniPlayer::new(&window, titlebar.clone(), now_playing.clone()),
        songs_table: songs_table.clone(),
        playlists_page: playlists_page.clone(),
        duplicates_view: duplicates_view.clone(),
        history_view: history_view.clone(),
        albums_view: albums_view.clone(),
        artists_view: artists_view.clone(),
        content_stack: content_stack.clone(),
        toggle_or_start_playback: toggle_or_start_playback.clone(),
        shuffle_play,
        playback_changed: playback_changed.clone(),
        artwork_changed_holder: artwork_changed_holder.clone(),
        artwork_loader: artwork_loader.clone(),
        track_context_invocation,
    });

    // The top bar floats over the top of the window, and the status pill
    // over the bottom of the content column, both frosted: the content
    // scrolls under them blurred (#316, #416). Albums, Statistics, the
    // Artists view's artist list and the sidebar scroll under the top bar;
    // the other pages and the selected artist's albums start below it. The
    // pill keeps no room under the views' last rows: it fades out of the
    // pointer's way.
    //
    // An empty titlebar, hidden, keeps GTK's frame around the window, so
    // the shadow, the rounded corners and the resize edges are the
    // desktop's own, and the shadow is not part of the window (#404).
    let no_titlebar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    no_titlebar.set_visible(false);
    window.set_titlebar(Some(&no_titlebar));
    let content_layer = gtk::Overlay::new();
    content_layer.set_child(Some(&content_area));
    let top_bar_layer = BackdropBlur::new(&titlebar.widget, &content_area);
    top_bar_layer.set_valign(gtk::Align::Start);
    content_layer.add_overlay(&top_bar_layer);
    // The window stays as wide as the top bar needs.
    content_layer.set_measure_overlay(&top_bar_layer, true);
    window.set_child(Some(&content_layer));

    // Any debounced save scheduled within the debounce window of shutdown,
    // and any inline edit still open or waiting for its write, would
    // otherwise be lost: the main loop that runs them stops with the window.
    let songs_table_for_close = songs_table.clone();
    let playlists_table_for_close = playlists_table.clone();
    let duplicates_view_for_close = duplicates_view.clone();
    let history_view_for_close = history_view.clone();
    let titlebar_for_close = titlebar.clone();
    let runtime_for_close = runtime.clone();
    let sidebar_for_close = sidebar.clone();
    let view_as_for_close = view_as.clone();
    let artists_view_for_close = artists_view.clone();
    let artist_songs_table_for_close = artist_songs_table.clone();
    let collapse_controller_for_close = collapse_controller.clone();
    // The window's views listen to the time zone while it is open.
    let time_zone_for_close = time_zone.clone();
    window.connect_close_request(move |window| {
        time_zone_for_close.stop();
        songs_table_for_close.flush_pending_edits();
        playlists_table_for_close.flush_pending_edits();
        duplicates_view_for_close.flush_pending_edits();
        history_view_for_close.flush_pending_edits();
        artist_songs_table_for_close.flush_pending_edits();
        songs_table_for_close.flush_pending_layout_save();
        playlists_table_for_close.flush_pending_layout_save();
        titlebar_for_close.flush_pending_volume_save();
        // Deliberate close-time policy: the window is tearing down, so the
        // NotificationCenter has no surface left to show a failure on.
        // Persisting UI state is best-effort here; on failure log a clear
        // line to stderr rather than silently dropping it, and never block
        // the close on a settings write.
        let current_ui = runtime_for_close.borrow().settings().ui.clone();
        let ui_to_save = ui_settings_from_widgets(
            window,
            &titlebar_for_close,
            &sidebar_for_close,
            &view_as_for_close,
            &artists_view_for_close,
            &collapse_controller_for_close,
            &current_ui,
        );
        if let Err(error) = runtime_for_close.borrow_mut().save_ui_settings(ui_to_save) {
            eprintln!("sustain: failed to persist UI state on close: {error:?}");
        }
        glib::Propagation::Proceed
    });

    sustain_profiler::profile_mark!(window_profile, "widgets assembled");
    BuiltMainWindow {
        window,
        deferred_startup,
    }
}

pub(crate) struct BuiltMainWindow {
    pub(crate) window: gtk::ApplicationWindow,
    deferred_startup: DeferredStartup,
}

impl BuiltMainWindow {
    pub(crate) fn run_deferred_startup(self) {
        self.deferred_startup.run();
    }
}

/// Post-first-frame work scheduled to keep the cold-start budget tight.
///
/// The Music list is the cheap default and is already built into the
/// content stack by the time `present()` returns. Restoring Music as
/// albums or a specific playlist as the persisted selection would
/// otherwise drag album-grouping or playlist-table population into the
/// startup critical path — both wait for the end of the library load instead,
/// which also brings the playlists, unless the user navigates first.
struct DeferredStartup {
    runtime: SharedRuntime,
    first_idle_startup: Box<dyn FnOnce()>,
    post_hydration_startup: PostHydrationStartup,
}

/// What the sidebar selects once the library has loaded, to restore the
/// previous session's view: nothing when that is Music as a list, which
/// is already showing.
fn launch_selection(
    selection: UiSidebarSelection,
    music_view_as: ViewAs,
) -> Option<SidebarSelection> {
    match selection {
        UiSidebarSelection::Music => match music_view_as {
            ViewAs::List | ViewAs::Carousel => None,
            ViewAs::Albums => Some(SidebarSelection::Music),
        },
        UiSidebarSelection::Artists => Some(SidebarSelection::Artists),
        UiSidebarSelection::Statistics => Some(SidebarSelection::Statistics),
        UiSidebarSelection::Playlist(item) => Some(SidebarSelection::Item(item)),
    }
}

impl DeferredStartup {
    fn new(
        launch_selection: Option<SidebarSelection>,
        sidebar: PlaylistSidebar,
        initialize_queue_view: Box<dyn FnOnce()>,
        populate_devices: Box<dyn FnOnce()>,
        resume_pending_metadata_writes: Box<dyn FnOnce()>,
        runtime: SharedRuntime,
        consolidation_requested: crate::library_consolidation::LibraryConsolidationRequestedCallback,
    ) -> Self {
        if let Some(launch_selection) = launch_selection {
            sidebar.defer_launch_selection(launch_selection);
        }
        let post_hydration_startup: PostHydrationStartup = Rc::new(RefCell::new(Some(Box::new({
            let runtime = runtime.clone();
            move || {
                sidebar.apply_launch_selection();
                // Device enumeration probes the filesystem, so it runs
                // after the first-idle gate and initial hydration.
                populate_devices();
                // Restored mirror retries can parse audio tags and
                // garbage-collect external artwork blobs.
                resume_pending_metadata_writes();
                if runtime.borrow().library_hydration_state() == crate::LibraryHydrationState::Ready
                {
                    maybe_auto_resume_library_consolidation(&runtime, &consolidation_requested);
                    install_smart_shuffle_launch_rebuild(&runtime);
                }
            }
        }))));
        Self {
            runtime,
            first_idle_startup: initialize_queue_view,
            post_hydration_startup,
        }
    }

    fn post_hydration_startup(&self) -> PostHydrationStartup {
        self.post_hydration_startup.clone()
    }

    fn run(self) {
        let Self {
            runtime,
            first_idle_startup,
            post_hydration_startup,
        } = self;
        first_idle_startup();
        if !runtime.borrow_mut().start_library_hydration()
            && let Some(callback) = post_hydration_startup.borrow_mut().take()
        {
            callback();
        }
    }
}

/// Defer the cost of populating the Albums view until the user
/// actually switches to it. Activation groups the current library into
/// album rows and lets the virtualized Albums view bind only visible
/// rows; doing that at startup provides no benefit while Music is the
/// initial visible page. Hooking into the content stack's
/// visible-child notification keeps the activation trigger in one
/// place — any caller that flips the stack to `ALBUMS_VIEW`
/// automatically picks it up. `activate()` is idempotent, so the
/// notification firing on every later switch is harmless.
/// The dynamic DEVICES sidebar section holds two kinds of transient entry —
/// removable sync targets (opening the device-sync panel) and inserted audio
/// CDs (opening the CD-import page). They share one rendering and one set of
/// discovery sources, so they are wired together here.
struct DevicesSectionContext<'a> {
    content_stack: &'a ContentStack,
    sidebar: &'a PlaylistSidebar,
    device_panel: &'a DeviceSyncPanel,
    cd_import_panel: &'a CdImportPanel,
    runtime: &'a SharedRuntime,
    mtp_discovery_rx: MtpDiscoveryResultReceiver,
    optical_discovery_rx: OpticalDiscoveryResultReceiver,
    cd_lookup_rx: CdLookupEventReceiver,
    /// Losing a disc ends its playback.
    playback_changed: PlaybackChangedCallback,
}

/// The current DEVICES entries: removable sync targets followed by inserted
/// audio CDs, both rebuilt from live runtime state.
fn device_entries(runtime: &SharedRuntime) -> Vec<SidebarDeviceEntry> {
    let runtime = runtime.borrow();
    let mut entries: Vec<SidebarDeviceEntry> = runtime
        .connected_devices()
        .into_iter()
        .map(SidebarDeviceEntry::SyncTarget)
        .collect();
    entries.extend(
        runtime
            .optical_discs()
            .iter()
            .cloned()
            .map(SidebarDeviceEntry::AudioCd),
    );
    entries
}

/// Wire the DEVICES sidebar section to the device-sync panel and the
/// CD-import page, and keep the entry list live.
///
/// Selecting an entry shows its page and flips the content stack to it;
/// switching to any other page clears the row highlight so only one
/// navigation surface looks active at a time. Discovery (Android/MTP and
/// optical disc) runs off the main thread; GIO's [`gio::VolumeMonitor`] is
/// the native mount/media-change source and re-runs it. The monitor is a
/// process singleton GIO finalises once its last reference drops, so it is
/// parked in the content-stack notify closure below, owned for the whole
/// session and freed with the UI — anchoring it there avoids a
/// sidebar↔monitor reference cycle.
fn install_devices_section(context: DevicesSectionContext<'_>) {
    let DevicesSectionContext {
        content_stack,
        sidebar,
        device_panel,
        cd_import_panel,
        runtime,
        mtp_discovery_rx,
        optical_discovery_rx,
        cd_lookup_rx,
        playback_changed,
    } = context;

    {
        let content_stack = content_stack.clone();
        let device_panel = device_panel.clone();
        sidebar.set_device_selected_callback(Rc::new(move |connected: ConnectedDevice| {
            // Switch the stack first so `show_device`'s summary refresh
            // resolves against the device page, not the outgoing view.
            content_stack.set_visible_child_name(DEVICES_VIEW);
            device_panel.show_device(connected);
        }));
    }
    {
        let content_stack = content_stack.clone();
        let cd_import_panel = cd_import_panel.clone();
        let runtime = runtime.clone();
        sidebar.set_cd_selected_callback(Rc::new(move |snapshot: TocSnapshot| {
            content_stack.set_visible_child_name(CD_IMPORT_VIEW);
            cd_import_panel.show_disc(snapshot.clone());
            // Read-only MusicBrainz lookup off the main thread; results land
            // on the CD-lookup consumer below. Only show the "searching"
            // artwork when a lookup actually started — without a remote
            // service nothing would ever resolve it.
            if runtime.borrow_mut().lookup_disc_releases(&snapshot) {
                cd_import_panel.mark_lookup_started();
            }
        }));
    }
    {
        let runtime = runtime.clone();
        sidebar.set_device_eject_callback(Rc::new(move |device: ConnectedDevice| {
            eject_usb_device(&device, &runtime);
        }));
    }
    {
        let runtime = runtime.clone();
        let playback_changed = playback_changed.clone();
        sidebar.set_cd_eject_callback(Rc::new(move |snapshot: TocSnapshot| {
            eject_optical_disc(&snapshot.device_path, &runtime, &playback_changed);
        }));
    }
    {
        let runtime = runtime.clone();
        let playback_changed = playback_changed.clone();
        cd_import_panel.set_eject_requested_callback(Rc::new(move |snapshot: TocSnapshot| {
            eject_optical_disc(&snapshot.device_path, &runtime, &playback_changed);
        }));
    }

    // Render both kinds of DEVICES entry from current runtime state, refresh
    // the device panel, and — when the hardware backing a transient view has
    // gone away — leave that view for the selection that preceded it.
    let render_devices: Rc<dyn Fn()> = {
        let sidebar = sidebar.clone();
        let device_panel = device_panel.clone();
        let cd_import_panel = cd_import_panel.clone();
        let content_stack = content_stack.clone();
        let runtime = runtime.clone();
        Rc::new(move || {
            let connected = runtime.borrow().connected_devices();

            // Resolve "is the thing this transient view shows still here?"
            // before `set_devices` drops the (now stale) transient highlight.
            let shown_disc_gone = match cd_import_panel.current_snapshot() {
                Some(shown) => !runtime
                    .borrow()
                    .optical_discs()
                    .iter()
                    .any(|disc| disc.identity() == shown.identity()),
                None => false,
            };
            let shown_device_gone = match device_panel.shown_device() {
                Some(device) => !connected.iter().any(|other| other.id == device.id),
                None => false,
            };
            let visible = content_stack.visible_child_name();
            let on_cd_page = visible.as_deref() == Some(CD_IMPORT_VIEW);
            let on_device_page = visible.as_deref() == Some(DEVICES_VIEW);

            sidebar.set_devices(&device_entries(&runtime));
            device_panel.connected_devices_changed(&connected);

            if shown_disc_gone {
                cd_import_panel.forget_disc();
                runtime.borrow_mut().invalidate_cd_metadata();
                if on_cd_page {
                    sidebar.restore_persistent_selection();
                }
            }
            if shown_device_gone && on_device_page {
                sidebar.restore_persistent_selection();
            }
            // A disc that left its drive took its playback with it.
            playback_changed();
        })
    };
    // A full refresh kicks the asynchronous Android/MTP and optical-disc
    // probes (cheap on the main thread; their results re-render through the
    // discovery consumers) and renders immediately with what is known. The
    // optical probe is skipped while a CD import owns the drive.
    let refresh_devices: Rc<dyn Fn()> = {
        let render_devices = render_devices.clone();
        let runtime = runtime.clone();
        Rc::new(move || {
            {
                let mut runtime = runtime.borrow_mut();
                runtime.refresh_mtp_devices();
                if !matches!(
                    runtime.background_task_status(),
                    sustain_app_runtime::BackgroundTaskStatus::CdImportRunning
                ) {
                    runtime.refresh_optical_discs();
                }
            }
            render_devices();
        })
    };
    install_mtp_discovery_consumer(mtp_discovery_rx, runtime.clone(), render_devices.clone());

    // Optical-disc discovery results re-render the section.
    {
        let receiver = optical_discovery_rx;
        let runtime = runtime.clone();
        let render_devices = render_devices.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Ok(result) = receiver.recv().await {
                if runtime.borrow_mut().apply_optical_discovery(result) {
                    render_devices();
                }
            }
        });
    }

    // MusicBrainz disc lookup + cover results, dropped when their generation
    // no longer matches the disc currently on the page.
    {
        let receiver = cd_lookup_rx;
        let runtime = runtime.clone();
        let cd_import_panel = cd_import_panel.clone();
        glib::MainContext::default().spawn_local(async move {
            while let Ok(event) = receiver.recv().await {
                match event {
                    sustain_app_runtime::CdLookupEvent::Releases {
                        generation,
                        releases,
                        failed,
                        ..
                    } => {
                        if !runtime
                            .borrow()
                            .is_current_cd_metadata_generation(generation)
                        {
                            continue;
                        }
                        if failed {
                            runtime.borrow_mut().push_ephemeral_notification(
                                sustain_app_runtime::NotificationCategory::CdImport,
                                sustain_app_runtime::NotificationSeverity::Warning,
                                gettext("Could not reach MusicBrainz; using fallback CD metadata."),
                            );
                        }
                        cd_import_panel.apply_releases(releases, failed);
                    }
                    sustain_app_runtime::CdLookupEvent::Cover { generation, cover } => {
                        if runtime
                            .borrow()
                            .is_current_cd_metadata_generation(generation)
                        {
                            cd_import_panel.apply_cover(cover);
                        }
                    }
                }
            }
        });
    }

    let volume_monitor = gio::VolumeMonitor::get();
    {
        let refresh_devices = refresh_devices.clone();
        volume_monitor.connect_mount_added(move |_monitor, _mount| refresh_devices());
    }
    {
        let refresh_devices = refresh_devices.clone();
        volume_monitor.connect_mount_removed(move |_monitor, _mount| refresh_devices());
    }

    let sidebar = sidebar.clone();
    content_stack.connect_visible_child_name_notify(move |stack| {
        // `volume_monitor` is captured (not otherwise used here) so the
        // singleton lives as long as the content stack; see the doc comment.
        let _keep_monitor_alive = &volume_monitor;
        // Leaving a transient view's page (device panel or CD-import page)
        // drops its sidebar highlight so the persistent selection shows
        // through.
        if !matches!(
            stack.visible_child_name().as_deref(),
            Some(DEVICES_VIEW | CD_IMPORT_VIEW | DUPLICATES_VIEW | HISTORY_VIEW)
        ) {
            sidebar.clear_transient_highlight();
        }
    });
}

/// Eject the optical disc in `device_path` via GIO, so the desktop's normal
/// eject machinery (GVfs) runs rather than us touching the device directly.
/// The removal propagates back through the volume monitor, which refreshes
/// the DEVICES section and — if the CD page is showing this disc — leaves it.
/// A failed eject is reported through the notification lane.
fn eject_optical_disc(
    device_path: &std::path::Path,
    runtime: &SharedRuntime,
    playback_changed: &PlaybackChangedCallback,
) {
    // Free the drive before asking it to eject: a disc being played keeps
    // it open.
    runtime.borrow_mut().release_disc_drive(device_path);
    playback_changed();
    let Some(device) = device_path.to_str() else {
        return;
    };
    let monitor = gio::VolumeMonitor::get();
    let Some(drive) = monitor
        .connected_drives()
        .into_iter()
        .find(|drive| drive.identifier("unix-device").as_deref() == Some(device))
    else {
        return;
    };
    if !drive.can_eject() {
        return;
    }
    let runtime = runtime.clone();
    drive.eject_with_operation(
        gio::MountUnmountFlags::NONE,
        Some(&gio::MountOperation::new()),
        gio::Cancellable::NONE,
        move |result| {
            if result.is_err() {
                runtime.borrow_mut().push_ephemeral_notification(
                    sustain_app_runtime::NotificationCategory::CdImport,
                    sustain_app_runtime::NotificationSeverity::Warning,
                    gettext("Could not eject the disc."),
                );
            }
        },
    );
}

/// Eject or unmount a mounted USB sync target through GIO. Eject is
/// preferred when the backend exposes it; otherwise unmount keeps the user
/// action useful for ordinary removable filesystems whose desktop stack only
/// advertises unmount. Failures go through the notification lane.
fn eject_usb_device(device: &ConnectedDevice, runtime: &SharedRuntime) {
    let DeviceTarget::Filesystem { mount_path } = &device.target else {
        return;
    };
    let monitor = gio::VolumeMonitor::get();
    let Some(mount) = monitor
        .mounts()
        .into_iter()
        .find(|mount| mount.root().path().as_deref() == Some(mount_path.as_path()))
    else {
        runtime.borrow_mut().push_ephemeral_notification(
            sustain_app_runtime::NotificationCategory::DeviceSync,
            sustain_app_runtime::NotificationSeverity::Warning,
            gettext("Could not find the mounted device to eject."),
        );
        return;
    };

    let runtime = runtime.clone();
    if mount.can_eject() {
        mount.eject_with_operation(
            gio::MountUnmountFlags::NONE,
            Some(&gio::MountOperation::new()),
            gio::Cancellable::NONE,
            move |result| {
                if result.is_err() {
                    runtime.borrow_mut().push_ephemeral_notification(
                        sustain_app_runtime::NotificationCategory::DeviceSync,
                        sustain_app_runtime::NotificationSeverity::Warning,
                        gettext("Could not eject the device."),
                    );
                }
            },
        );
    } else if mount.can_unmount() {
        mount.unmount_with_operation(
            gio::MountUnmountFlags::NONE,
            Some(&gio::MountOperation::new()),
            gio::Cancellable::NONE,
            move |result| {
                if result.is_err() {
                    runtime.borrow_mut().push_ephemeral_notification(
                        sustain_app_runtime::NotificationCategory::DeviceSync,
                        sustain_app_runtime::NotificationSeverity::Warning,
                        gettext("Could not unmount the device."),
                    );
                }
            },
        );
    } else {
        runtime.borrow_mut().push_ephemeral_notification(
            sustain_app_runtime::NotificationCategory::DeviceSync,
            sustain_app_runtime::NotificationSeverity::Warning,
            gettext("This device cannot be ejected by the desktop."),
        );
    }
}

/// One event from the CD-import worker thread.
enum CdImportWorkerEvent {
    Progress(CdImportProgress),
    Finished(Result<CdImportResult, ApplicationRuntimeError>),
}

/// Wire the CD page's `Import CD` button to the runtime's prepare /
/// background-worker / apply path, mirroring library import: prepare claims
/// the library task slot on the main thread, the rip runs on a worker, and its
/// Wire the CD page's playback: a double-clicked track plays the disc from
/// it, and a renamed disc renames the disc being played.
fn install_audio_cd_playback(
    cd_import_panel: &CdImportPanel,
    runtime: &SharedRuntime,
    command_controller: &SharedCommandController,
    playback_changed: &PlaybackChangedCallback,
) {
    {
        let runtime = runtime.clone();
        let command_controller = command_controller.clone();
        let playback_changed = playback_changed.clone();
        cd_import_panel.set_play_requested_callback(Rc::new(
            move |disc: sustain_app_runtime::AudioCdDescription, track_number: u32| {
                let played = runtime.borrow_mut().play_audio_cd(disc, track_number);
                if let Err(error) = played {
                    command_controller.report_command_error(&error);
                }
                playback_changed();
            },
        ));
    }
    let runtime = runtime.clone();
    let playback_changed = playback_changed.clone();
    cd_import_panel.set_described_callback(Rc::new(
        move |disc: sustain_app_runtime::AudioCdDescription| {
            let renamed = runtime.borrow_mut().redescribe_playing_disc(&disc);
            if renamed {
                playback_changed();
            }
        },
    ));
}

/// progress/outcome are applied back on the GTK loop.
fn install_cd_import_requested(
    cd_import_panel: &CdImportPanel,
    sidebar: &PlaylistSidebar,
    runtime: &SharedRuntime,
    playback_changed: &PlaybackChangedCallback,
) {
    let runtime = runtime.clone();
    let panel = cd_import_panel.clone();
    let sidebar = sidebar.clone();
    let playback_changed = playback_changed.clone();
    let callback: CdImportRequestedCallback = Rc::new(move |request: CdImportRequest| {
        let task = {
            let mut runtime = runtime.borrow_mut();
            match runtime.prepare_cd_import(request) {
                Ok(task) => task,
                Err(error) => {
                    runtime.report_cd_import_start_failure(error);
                    return;
                }
            }
        };
        // The slot is claimed; reflect it on the button and the sidebar's
        // disc row immediately. The rip took the drive from a disc being
        // played.
        panel.refresh_import_sensitivity();
        sidebar.refresh_transfer_badges();
        playback_changed();

        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let outcome = crate::run_cd_import_task(task, |progress| {
                let _sent = tx.send(CdImportWorkerEvent::Progress(progress));
            });
            let _sent = tx.send(CdImportWorkerEvent::Finished(outcome));
        });
        poll_cd_import(rx, runtime.clone(), panel.clone(), sidebar.clone());
    });
    cd_import_panel.set_import_requested_callback(callback);
}

fn poll_cd_import(
    rx: std::sync::mpsc::Receiver<CdImportWorkerEvent>,
    runtime: SharedRuntime,
    cd_import_panel: CdImportPanel,
    sidebar: PlaylistSidebar,
) {
    glib::timeout_add_local(std::time::Duration::from_millis(100), move || {
        let mut latest_progress = None;
        let mut finished = None;
        loop {
            match rx.try_recv() {
                Ok(CdImportWorkerEvent::Progress(progress)) => latest_progress = Some(progress),
                Ok(CdImportWorkerEvent::Finished(outcome)) => {
                    finished = Some(outcome);
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    finished = Some(Err(ApplicationRuntimeError::CdImportFailed));
                    break;
                }
            }
        }
        if let Some(progress) = latest_progress {
            runtime
                .borrow_mut()
                .update_cd_import_progress(progress.completed_tracks, progress.total_tracks);
            // Reflect the rip inline in the track table's status column
            // (issue #195): done ticks for the completed tracks, a spinner on
            // the one being ripped.
            cd_import_panel
                .apply_import_progress(progress.completed_tracks, progress.current_track_number);
        }
        match finished {
            Some(Ok(result)) => {
                let imported = result.summary.imported_tracks;
                runtime.borrow_mut().apply_cd_import_result(result);
                sidebar.refresh_transfer_badges();
                cd_import_panel.finish_import_display(imported);
                cd_import_panel.refresh_import_sensitivity();
                glib::ControlFlow::Break
            }
            Some(Err(error)) => {
                runtime.borrow_mut().fail_cd_import(error);
                sidebar.refresh_transfer_badges();
                // The prepare/dispatch failed before any track was imported;
                // clear every spinner.
                cd_import_panel.finish_import_display(0);
                cd_import_panel.refresh_import_sensitivity();
                glib::ControlFlow::Break
            }
            None => glib::ControlFlow::Continue,
        }
    });
}

fn install_duplicates_view(
    content_stack: &ContentStack,
    sidebar: &PlaylistSidebar,
    duplicates_view: &DuplicatesView,
) {
    let content_stack_for_sidebar = content_stack.clone();
    sidebar.set_duplicates_selected_callback(Rc::new(move || {
        content_stack_for_sidebar.set_visible_child_name(DUPLICATES_VIEW);
    }));
    let duplicates_view = duplicates_view.clone();
    content_stack.connect_visible_child_name_notify(move |stack| {
        duplicates_view.set_active(stack.visible_child_name().as_deref() == Some(DUPLICATES_VIEW));
    });
}

fn install_history_view(
    window: &gtk::ApplicationWindow,
    content_stack: &ContentStack,
    sidebar: &PlaylistSidebar,
    history_view: &HistoryView,
) {
    // The main menu reaches the view's Clear and Purge through the window.
    window.insert_action_group(crate::history::ACTION_GROUP, Some(history_view.actions()));
    let content_stack_for_sidebar = content_stack.clone();
    sidebar.set_history_selected_callback(Rc::new(move || {
        content_stack_for_sidebar.set_visible_child_name(HISTORY_VIEW);
    }));
    let history_view = history_view.clone();
    content_stack.connect_visible_child_name_notify(move |stack| {
        history_view.set_active(stack.visible_child_name().as_deref() == Some(HISTORY_VIEW));
    });
}

fn install_albums_view_activator(content_stack: &ContentStack, albums_view: &AlbumsView) {
    let albums_view = albums_view.clone();
    content_stack.connect_visible_child_name_notify(move |stack| {
        albums_view.set_shown(stack.visible_child_name().as_deref() == Some(ALBUMS_VIEW));
    });
}

fn install_artists_view_activator(content_stack: &ContentStack, artists_view: &ArtistsView) {
    let artists_view = artists_view.clone();
    content_stack.connect_visible_child_name_notify(move |stack| {
        artists_view.set_shown(stack.visible_child_name().as_deref() == Some(ARTISTS_VIEW));
    });
}

/// Redraws what shows local dates when the local time zone changes: the
/// cells on screen of every track table, and the Statistics page if it is
/// shown (its Year Added buckets are local years). Dialogs show what they
/// read when they opened, statistics included.
fn install_local_time_zone_redraw(
    time_zone: &LocalTimeZoneMonitor,
    tables: &[&TrackTable],
    duplicates_view: &DuplicatesView,
    history_view: &HistoryView,
    statistics_view: &StatisticsView,
) {
    let tables: Vec<TrackTable> = tables.iter().map(|table| (*table).clone()).collect();
    let duplicates_view = duplicates_view.clone();
    let history_view = history_view.clone();
    let statistics_view = statistics_view.clone();
    time_zone.connect_change(move || {
        for table in &tables {
            table.refresh_bound_cells();
        }
        duplicates_view.refresh_bound_cells();
        history_view.refresh_bound_cells();
        statistics_view.refresh_if_visible();
    });
}

/// Rebuild the Statistics page each time it becomes the visible view, so
/// its figures are current without doing the work during cold start or
/// while it is hidden. `refresh` is cheap (one O(n) pass plus a few dozen
/// small widgets), so an unconditional rebuild on every visit is simpler
/// — and always-fresh — versus dirty-flag bookkeeping.
fn install_statistics_view_activator(
    content_stack: &ContentStack,
    statistics_view: &StatisticsView,
) {
    let statistics_view = statistics_view.clone();
    content_stack.connect_visible_child_name_notify(move |stack| {
        if stack.visible_child_name().as_deref() == Some(STATISTICS_VIEW) {
            statistics_view.refresh();
        }
    });
}

fn ui_settings_from_widgets(
    window: &gtk::ApplicationWindow,
    titlebar: &Titlebar,
    sidebar: &PlaylistSidebar,
    view_as: &ViewAsChoice,
    artists_view: &ArtistsView,
    sidebar_collapse: &SidebarCollapseController,
    current: &UiSettings,
) -> UiSettings {
    UiSettings {
        // Set in the Views tab, like the toggles below.
        appearance: current.appearance,
        search_text: titlebar.search_text(),
        // `persisted_selection` (not `current_selection`) so a transient
        // view that is showing right now — e.g. a connected device — is
        // never what gets saved/restored; the persistent view beneath it
        // is. Re-opening a transient view at launch could fail or be
        // costly.
        sidebar_selection: match sidebar.persisted_selection() {
            Some(SidebarSelection::Music) | None => UiSidebarSelection::Music,
            Some(SidebarSelection::Artists) => UiSidebarSelection::Artists,
            Some(SidebarSelection::Statistics) => UiSidebarSelection::Statistics,
            Some(SidebarSelection::Item(item)) => UiSidebarSelection::Playlist(item),
        },
        music_view_as: view_as.choice(ViewAsPane::Music),
        playlists_view_as: view_as.choice(ViewAsPane::Playlists),
        artists_view_as: view_as.choice(ViewAsPane::Artists),
        sidebar_collapsed: sidebar_collapse.is_collapsed(),
        sidebar_width: Some(sidebar_collapse.expanded_width()),
        artist_list_width: Some(artists_view.artist_list_width()),
        library_section_collapsed: sidebar.library_section_collapsed(),
        playlists_section_collapsed: sidebar.playlists_section_collapsed(),
        collapsed_playlist_folders: sidebar.collapsed_playlist_folders(),
        // View-preference toggles are set in the Views tab, not derived
        // from any widget here, so carry the current values forward
        // unchanged — otherwise this close-time save would reset them.
        sidebar_show_artists: current.sidebar_show_artists,
        sidebar_show_duplicates: current.sidebar_show_duplicates,
        sidebar_show_statistics: current.sidebar_show_statistics,
        sidebar_show_history: current.sidebar_show_history,
        sidebar_show_counts: current.sidebar_show_counts,
        now_playing_waveform: current.now_playing_waveform,
        song_list_size: current.song_list_size,
        sidebar_size: current.sidebar_size,
        // GTK keeps the default size at the size the window has when it
        // is neither maximized nor full screen, so a maximized window
        // still records the size it restores to.
        window_size: match window.default_size() {
            (width @ 1.., height @ 1..) => Some(UiWindowSize {
                width: width.unsigned_abs(),
                height: height.unsigned_abs(),
            }),
            _ => current.window_size,
        },
        window_maximized: window.is_maximized(),
    }
}

/// Bring every library view but Songs up to date with the runtime's
/// library. Startup calls this alone once the library has loaded: Songs
/// has just published its rows by then, while a view opened during the
/// load still shows the empty library it found.
#[allow(clippy::too_many_arguments)]
fn library_views_refresh_callback(
    runtime: &SharedRuntime,
    albums_view: &AlbumsView,
    artists_view: &ArtistsView,
    duplicates_view: &DuplicatesView,
    history_view: &HistoryView,
    statistics_view: &StatisticsView,
    playlists_refresh: &PlaylistsViewRefreshContext,
    sidebar: &PlaylistSidebar,
    titlebar: &Titlebar,
    current_search_text: &Rc<RefCell<String>>,
    visible_summary_refresh: VisibleSummaryRefreshCallback,
) -> LibraryViewsRefreshCallback {
    let runtime = runtime.clone();
    let albums_view = albums_view.clone();
    let artists_view = artists_view.clone();
    let duplicates_view = duplicates_view.clone();
    let history_view = history_view.clone();
    let statistics_view = statistics_view.clone();
    let playlists_refresh = playlists_refresh.clone();
    let sidebar = sidebar.clone();
    let titlebar = titlebar.clone();
    let current_search_text = current_search_text.clone();

    Rc::new(move || {
        // AlbumsView re-derives the visible album set from the runtime's
        // current library using the search text it already holds, so we
        // pass no track snapshot and need not call set_search_text here.
        albums_view.replace_tracks();
        artists_view.replace_tracks();
        duplicates_view.refresh_if_active();
        history_view.refresh_if_active();
        sidebar.request_count_refresh();
        // The Statistics page is library-wide; rebuild it only when it is
        // the visible view (otherwise its activator refreshes it on the
        // next visit), so a scan/import does not pay for an off-screen
        // rebuild.
        statistics_view.refresh_if_visible();
        // A scan leaves the playlist tree alone but can change any
        // playlist's rows (tracks gone, smart rules newly matching).
        let search_text = current_search_text.borrow().clone();
        refresh_playlists_view_if_visible(
            &runtime,
            &playlists_refresh,
            sidebar.current_selection(),
            &search_text,
            RowSetUpdate::Replace,
        );
        // A scan/import/removal can flip the library between empty and
        // non-empty, which decides whether the Play button can cold-start
        // anything.
        update_play_pause_sensitivity(&titlebar, &runtime.borrow());
        visible_summary_refresh();
    })
}

#[allow(clippy::too_many_arguments)]
fn visible_summary_refresh_callback(
    runtime: &SharedRuntime,
    content_stack: &ContentStack,
    status_bar: &StatusBar,
    songs_table: &TrackTable,
    playlists_table: &TrackTable,
    playlists_header: &PlaylistsHeader,
    duplicates_view: &DuplicatesView,
    history_view: &HistoryView,
    albums_view: &AlbumsView,
    artists_view: &ArtistsView,
    current_search_text: &Rc<RefCell<String>>,
) -> VisibleSummaryRefreshCallback {
    let runtime = runtime.clone();
    let content_stack = content_stack.clone();
    let status_bar = status_bar.clone();
    let songs_table = songs_table.clone();
    let playlists_table = playlists_table.clone();
    let playlists_header = playlists_header.clone();
    let duplicates_view = duplicates_view.clone();
    let history_view = history_view.clone();
    let albums_view = albums_view.clone();
    let artists_view = artists_view.clone();
    let current_search_text = current_search_text.clone();

    Rc::new(move || {
        let summary = match content_stack.visible_child_name().as_deref() {
            // Statistics and a device's sync page say what they sum
            // themselves: a summary in the pill would only cover them.
            Some(STATISTICS_VIEW | DEVICES_VIEW) => None,
            // A visible table is current: it shows exactly what to sum.
            Some(SONGS_VIEW) => Some(songs_table.summary()),
            // The playlist header sums the same rows.
            Some(PLAYLISTS_VIEW) => {
                let summary = playlists_table.summary();
                playlists_header.set_summary(summary);
                Some(summary)
            }
            // The duplicate groups, which the search does not filter.
            Some(DUPLICATES_VIEW) => Some(duplicates_view.summary()),
            // The logged plays, which the search does not filter.
            Some(HISTORY_VIEW) => Some(history_view.summary()),
            // The albums the grid admits, which its own filter decides.
            Some(ALBUMS_VIEW) => Some(albums_view.summary()),
            // The selected artist's tracks, or those of every artist the list
            // shows under the search while none is selected.
            Some(ARTISTS_VIEW) => Some(artists_view.summary()),
            // The other library pages: the library under the current
            // search, summed without building its rows.
            _ => {
                let runtime = runtime.borrow();
                let normalized = normalize_query(&current_search_text.borrow());
                Some(TrackSummary::of_tracks(
                    runtime.library_tracks().iter().filter(|track| {
                        normalized.is_empty() || runtime.search_matches(track.id, &normalized)
                    }),
                ))
            }
        };
        status_bar.update_summary(summary);
    })
}

fn track_analyze_run_callback(runtime: &SharedRuntime) -> TrackAnalyzeRunCallback {
    let runtime = runtime.clone();
    Rc::new(move |track_ids, request| {
        let _ = runtime
            .borrow_mut()
            .request_tracks_analysis_run(track_ids, request);
    })
}

fn track_retrieve_run_callback(runtime: &SharedRuntime) -> TrackRetrieveRunCallback {
    let runtime = runtime.clone();
    Rc::new(move |track_ids, request| {
        let _ = runtime
            .borrow_mut()
            .request_tracks_online_run(track_ids, request);
    })
}

fn analysis_enabled_query(runtime: &SharedRuntime) -> TrackAnalyzeEnabledQuery {
    let runtime = runtime.clone();
    Rc::new(move |capability| analysis_capability_enabled(&runtime, capability))
}

/// Whether the online retrieval process is running right now. Shared by
/// the sidebar's per-playlist Retrieve submenu and the track-table's
/// per-track Retrieve submenu so both grey out their entries together
/// while a run is in flight, and offer them otherwise — independent of
/// the background toggle (issue #61).
fn online_busy_query(runtime: &SharedRuntime) -> TrackRetrieveBusyQuery {
    let runtime = runtime.clone();
    Rc::new(move || runtime.borrow().is_online_retrieval_running())
}

/// Read the global analysis-capability toggle from the live settings.
/// Shared by the sidebar's per-playlist submenu and the track-table's
/// per-track submenu so both see the exact same "is the background
/// sweep covering this capability?" answer.
fn analysis_capability_enabled(
    runtime: &SharedRuntime,
    capability: sustain_app_runtime::AnalysisCapability,
) -> bool {
    let runtime = runtime.borrow();
    let analysis = runtime.settings().analysis;
    match capability {
        sustain_app_runtime::AnalysisCapability::Bpm => analysis.bpm,
        sustain_app_runtime::AnalysisCapability::Key => analysis.key,
        sustain_app_runtime::AnalysisCapability::Audio => analysis.audio,
    }
}

/// Wires the persisted-layout machinery for the track tables.
///
/// - The Songs view always writes to the [`Default`] scope — it *is* the
///   "general song list view" the user asked for.
/// - The Playlists view writes to a per-playlist override only when a real
///   playlist or smart playlist is selected. Library / Folder / empty
///   selections are transient and never produce override rows (matches the
///   "user owns their changes; we don't fabricate them" semantics).
/// - The Songs view's initial layout is applied here. The Playlists view's
///   initial layout is applied by the synthetic first call that
///   [`PlaylistSidebar::set_selection_changed`] makes on its handler.
/// - The Artists view's songs table shows the Songs view's columns, but
///   not its sort: an artist's songs come in their albums' order. Its own
///   column changes are not kept, as a folder's are not.
fn install_track_column_layout_persistence(
    runtime: &SharedRuntime,
    songs_table: &TrackTable,
    playlists_table: &TrackTable,
    artist_songs_table: &TrackTable,
    playlists_columns_scope: &PlaylistsColumnsScope,
) {
    let runtime_for_songs = runtime.clone();
    songs_table.set_layout_changed_callback(Rc::new(move |layout| {
        // A failure is reported by the runtime as a notification.
        let _ = runtime_for_songs
            .borrow_mut()
            .save_track_column_layout(TrackColumnLayoutScope::Default, &layout);
    }));

    // The scope the columns belong to, not the sidebar's live selection: a
    // save still pending when the selection moves is flushed for the
    // playlist it was made in (#365).
    let runtime_for_playlists = runtime.clone();
    let scope_for_playlists = playlists_columns_scope.clone();
    playlists_table.set_layout_changed_callback(Rc::new(move |layout| {
        let Some(scope) = scope_for_playlists.get() else {
            return;
        };
        // A failure is reported by the runtime as a notification.
        let _ = runtime_for_playlists
            .borrow_mut()
            .save_track_column_layout(scope, &layout);
    }));

    if let Ok(Some(default)) = runtime
        .borrow_mut()
        .load_track_column_layout(TrackColumnLayoutScope::Default)
    {
        songs_table.apply_layout(&default);
        artist_songs_table.apply_layout(&TrackColumnLayout {
            sort: None,
            ..default
        });
    }
}

/// The layout `selection` shows in the playlists table: its own, else the
/// default one, else `factory` — never the previous selection's (#365).
/// The scope whose columns the playlists table shows: a playlist's or
/// smart playlist's own, and none for any other selection, whose column
/// changes are not kept.
#[derive(Clone, Default)]
pub(super) struct PlaylistsColumnsScope(Rc<Cell<Option<TrackColumnLayoutScope>>>);

impl PlaylistsColumnsScope {
    pub(super) fn get(&self) -> Option<TrackColumnLayoutScope> {
        self.0.get()
    }

    pub(super) fn set(&self, scope: Option<TrackColumnLayoutScope>) {
        self.0.set(scope);
    }
}

/// The override scope of `selection`'s columns, if it has one.
pub(super) fn layout_scope_of(
    selection: Option<SidebarSelection>,
) -> Option<TrackColumnLayoutScope> {
    match selection {
        Some(SidebarSelection::Item(PlaylistItem::Playlist(id))) => {
            Some(TrackColumnLayoutScope::Playlist(id))
        }
        Some(SidebarSelection::Item(PlaylistItem::SmartPlaylist(id))) => {
            Some(TrackColumnLayoutScope::SmartPlaylist(id))
        }
        _ => None,
    }
}

fn layout_for_selection(
    runtime: &mut ApplicationRuntime,
    selection: Option<SidebarSelection>,
    factory: TrackColumnLayout,
) -> TrackColumnLayout {
    if let Some(scope) = layout_scope_of(selection)
        && let Ok(Some(layout)) = runtime.load_track_column_layout(scope)
    {
        return layout;
    }
    runtime
        .load_track_column_layout(TrackColumnLayoutScope::Default)
        .ok()
        .flatten()
        .unwrap_or(factory)
}

fn runtime_library_table_rows(
    runtime: &ApplicationRuntime,
    search_text: &str,
) -> Vec<TrackTableRow> {
    // Normalize the query once, then test each track against the runtime's
    // precomputed search index — no per-track metadata cloning or
    // re-lowercasing on a 10k-track keystroke.
    let normalized = normalize_query(search_text);
    runtime
        .library_tracks()
        .iter()
        .filter(|track| normalized.is_empty() || runtime.search_matches(track.id, &normalized))
        .map(|track| TrackTableRow::of_library_track(runtime, track))
        .collect()
}

fn install_app_icon() {
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let theme = gtk::IconTheme::for_display(&display);

    // During development (cargo run), icons live under data/icons in the project tree.
    // At compile time, CARGO_MANIFEST_DIR points to crates/ui_gtk/.
    let dev_icons = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../data/icons");
    if dev_icons.exists() {
        theme.add_search_path(dev_icons);
    }
}
