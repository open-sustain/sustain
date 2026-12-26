// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use sustain_app_runtime::{
    AnalysisCapability, AnalysisRunRequest, ConnectedDevice, DeviceKind, DeviceTarget,
    DiscIdentity, OnlineRunRequest, PlaylistFolderId, PlaylistItem, PlaylistTreeNode,
    SmartPlaylistId, SyncDeviceId, TocSnapshot, TrackId, UiSettings,
};
use sustain_i18n::{gettext, pgettext};

use super::{
    SIDEBAR_DEFAULT_WIDTH, SIDEBAR_MAX_WIDTH, SIDEBAR_MIN_WIDTH, SharedRuntime,
    leading_icon::{self, LeadingIcon},
    sidebar_context::SidebarContextMenu,
};
use crate::{
    TITLEBAR_HEIGHT, list_playback::ListPlayer, scroll_under_top_bar, slow_click::SlowClick,
};

mod counts;
mod drag_drop;
mod model;
mod row_context;

use counts::SidebarCounts;
pub(crate) use drag_drop::{DropPosition, parse_tracks_payload, tracks_drag_payload};
use drag_drop::{SharedDropIndicator, attach_drag_and_drop};
use model::{SidebarTree, row_position, select_item, selected_item, selected_node};
pub(crate) use model::{device_kind_icon, playlist_item_icon};
use row_context::{
    SidebarRowActions, attach_rename_entry_signals, attach_row_context_menu,
    attach_slow_click_rename, begin_rename, confirm_and_delete,
};

pub(crate) type SidebarSelectionChangedCallback = Rc<dyn Fn(Option<SidebarSelection>)>;
pub(crate) type SidebarMoveCallback = Rc<dyn Fn(PlaylistItem, PlaylistItem, DropPosition)>;
pub(crate) type SidebarRenameCallback = Rc<dyn Fn(PlaylistItem, String)>;
pub(crate) type SidebarItemCallback = Rc<dyn Fn(PlaylistItem)>;
pub(crate) type SidebarTracksDropCallback = Rc<dyn Fn(PlaylistItem, Vec<TrackId>)>;
pub(crate) type SidebarEditSmartPlaylistCallback = Rc<dyn Fn(SmartPlaylistId)>;
/// Invoked when the user picks any item inside the "Analyze"
/// submenu on a playlist or smart playlist sidebar row. The
/// `AnalysisRunRequest` carries either a single capability or the
/// `All` bundle, matching exactly which menu entry was clicked.
pub(crate) type SidebarAnalysisRunCallback = Rc<dyn Fn(PlaylistItem, AnalysisRunRequest)>;
/// Invoked when the user picks any item inside the "Retrieve"
/// submenu on a playlist or smart playlist sidebar row.
pub(crate) type SidebarOnlineRunCallback = Rc<dyn Fn(PlaylistItem, OnlineRunRequest)>;
/// Invoked when the user clicks a removable-sync-target row under the
/// Devices section. Carries the connected device so the panel can render
/// and sync it.
pub(crate) type SidebarDeviceSelectedCallback = Rc<dyn Fn(ConnectedDevice)>;
/// Invoked when the user clicks the eject control on a mounted USB device
/// row. Carries the connected device so the caller can resolve the GIO
/// mount and request a desktop eject/unmount.
pub(crate) type SidebarDeviceEjectCallback = Rc<dyn Fn(ConnectedDevice)>;
/// Invoked when the user clicks an inserted-audio-CD row under the Devices
/// section. Carries the probed disc snapshot so the CD-import page can
/// render it.
pub(crate) type SidebarCdSelectedCallback = Rc<dyn Fn(TocSnapshot)>;
/// Invoked when the user clicks the eject control on an audio-CD row.
/// Carries the disc snapshot so the caller can resolve and eject the drive.
pub(crate) type SidebarCdEjectCallback = Rc<dyn Fn(TocSnapshot)>;
/// Invoked when the user opens a transient library view: Duplicates or
/// History.
pub(crate) type SidebarTransientViewSelectedCallback = Rc<dyn Fn()>;
type TransientViewSelectedHolder = Rc<RefCell<Option<SidebarTransientViewSelectedCallback>>>;

/// A transient entry shown under the Devices section. The two kinds open
/// different pages — a removable sync target opens the device-sync panel; an
/// inserted audio CD opens the CD-import page — so the row model is typed
/// rather than forcing one shape onto both.
#[derive(Clone)]
pub(crate) enum SidebarDeviceEntry {
    /// A mounted, writable sync target (USB stick, SD card, Android phone).
    SyncTarget(ConnectedDevice),
    /// An inserted, readable audio CD.
    AudioCd(TocSnapshot),
}
/// Queries whether a given analysis capability is enabled globally
/// (i.e. covered by the background sweep). The sidebar renders the
/// matching submenu item insensitive whenever this returns `true`.
pub(crate) type SidebarAnalysisEnabledQuery = Rc<dyn Fn(AnalysisCapability) -> bool>;
/// Queries whether the online retrieval process is running right now.
/// The sidebar renders the Retrieve submenu entries insensitive while
/// it returns `true`; when idle they are clickable regardless of the
/// background toggle so a manual retrieval can re-contact tracks that
/// previously found nothing (issue #61).
pub(crate) type SidebarOnlineBusyQuery = Rc<dyn Fn() -> bool>;

/// The sidebar's top-level selection targets.
///
/// The sidebar drives every top-level navigation choice:
/// - `Music` — the Library → Music row, the whole library, as a track
///   table or as an album grid (see [`crate::view_as`]).
/// - `Artists` — the Library → Artists row, the artist list beside the
///   selected artist's albums.
/// - `Statistics` — the Library → Statistics row, the library-wide
///   diagnostic charts.
/// - `Item` — a row under the Playlists section (regular playlist,
///   smart playlist, or folder).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SidebarSelection {
    Music,
    Artists,
    Statistics,
    Item(PlaylistItem),
}

type MoveCallbackHolder = Rc<RefCell<Option<SidebarMoveCallback>>>;
type RenameCallbackHolder = Rc<RefCell<Option<SidebarRenameCallback>>>;
type ItemCallbackHolder = Rc<RefCell<Option<SidebarItemCallback>>>;
type TracksDropCallbackHolder = Rc<RefCell<Option<SidebarTracksDropCallback>>>;
type EditSmartPlaylistCallbackHolder = Rc<RefCell<Option<SidebarEditSmartPlaylistCallback>>>;
type AnalysisRunCallbackHolder = Rc<RefCell<Option<SidebarAnalysisRunCallback>>>;
type OnlineRunCallbackHolder = Rc<RefCell<Option<SidebarOnlineRunCallback>>>;
type AnalysisEnabledQueryHolder = Rc<RefCell<Option<SidebarAnalysisEnabledQuery>>>;
type OnlineBusyQueryHolder = Rc<RefCell<Option<SidebarOnlineBusyQuery>>>;
type ListPlayerHolder = Rc<RefCell<Option<ListPlayer>>>;
/// Plays the list the view just opened shows, from its start.
type OpenAndPlayHolder = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
type ShuffleLibraryHolder = Rc<RefCell<Option<Rc<dyn Fn()>>>>;

/// Which row under the Library section is currently active. Mutually
/// exclusive with a playlist selection in the list view.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum LibraryRowState {
    #[default]
    Music,
    Artists,
    Statistics,
    /// A playlist (or no row at all) is selected — no library row paints
    /// itself active.
    None,
}

#[derive(Clone)]
pub(crate) struct PlaylistSidebar {
    /// The sidebar as placed in the window: one scroller over the whole
    /// column, which runs under the top bar.
    scroller: gtk::ScrolledWindow,
    /// The column of sections: Library, Devices, Playlists.
    root: gtk::Box,
    tree: Rc<SidebarTree>,
    selection: gtk::SingleSelection,
    list_view: gtk::ListView,
    library_rows: LibraryRows,
    duplicates_row: gtk::Box,
    history_row: gtk::Box,
    counts: SidebarCounts,
    library_state: Rc<Cell<LibraryRowState>>,
    runtime: SharedRuntime,
    on_selection_changed: Rc<RefCell<Option<SidebarSelectionChangedCallback>>>,
    on_move: MoveCallbackHolder,
    on_rename: RenameCallbackHolder,
    on_duplicate: ItemCallbackHolder,
    on_delete: ItemCallbackHolder,
    on_tracks_drop: TracksDropCallbackHolder,
    on_edit_smart_playlist: EditSmartPlaylistCallbackHolder,
    on_analysis_run: AnalysisRunCallbackHolder,
    on_online_run: OnlineRunCallbackHolder,
    analysis_enabled_query: AnalysisEnabledQueryHolder,
    online_busy_query: OnlineBusyQueryHolder,
    list_player: ListPlayerHolder,
    open_and_play: OpenAndPlayHolder,
    shuffle_library: ShuffleLibraryHolder,
    pending_rename: Rc<RefCell<Option<PlaylistItem>>>,
    /// Fold state of the Playlists disclosure section.
    playlists_section_collapsed: Rc<Cell<bool>>,
    /// Folds (`true`) or unfolds the Playlists section.
    set_playlists_section_collapsed: Rc<dyn Fn(bool)>,
    /// Static header for the dynamically-rebuilt Devices rows. Hidden with
    /// the body while there are no device rows.
    devices_header: gtk::Box,
    /// Container holding the dynamically-rebuilt Devices rows.
    devices_body: gtk::Box,
    on_device_selected: Rc<RefCell<Option<SidebarDeviceSelectedCallback>>>,
    on_device_eject: Rc<RefCell<Option<SidebarDeviceEjectCallback>>>,
    on_cd_selected: Rc<RefCell<Option<SidebarCdSelectedCallback>>>,
    on_cd_eject: Rc<RefCell<Option<SidebarCdEjectCallback>>>,
    /// The transfer badge of each Devices row on screen, by what the row
    /// stands for.
    transfer_badges: Rc<RefCell<Vec<(DeviceRowSubject, gtk::Image)>>>,
    on_duplicates_selected: TransientViewSelectedHolder,
    on_history_selected: TransientViewSelectedHolder,
    /// The currently highlighted *transient* row (a device today, the
    /// future Duplicates scan), for single-selection CSS. Mutually
    /// exclusive with the persistent highlight.
    active_transient: Rc<RefCell<Option<ActiveTransient>>>,
    /// The persistent selection live just before a transient view took
    /// over. While a transient view is active this is what gets persisted
    /// and restored — never the transient view itself, which could fail
    /// or be costly to re-open at launch.
    persistent_selection: Rc<Cell<SidebarSelection>>,
    /// The selection the previous session ended on, waiting for the library
    /// load that brings the playlists it may name. Any navigation before
    /// then supersedes it.
    launch_selection: Rc<Cell<Option<SidebarSelection>>>,
}

impl PlaylistSidebar {
    pub(crate) fn new(runtime: SharedRuntime, playlists_collapsed: bool) -> Self {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("playlist-sidebar");
        root.set_vexpand(true);
        root.set_size_request(SIDEBAR_MIN_WIDTH, -1);

        let library_header = build_static_section_header(&gettext("Library"));
        root.append(&library_header);

        let counts = SidebarCounts::new(
            runtime.clone(),
            runtime.borrow().settings().ui.sidebar_show_counts,
        );
        let music_row = {
            let parts =
                build_standalone_sidebar_row_parts(&gettext("Music"), "audio-x-generic-symbolic");
            parts.content.append(counts.music_label());
            parts.row
        };
        let artists_row = {
            let parts =
                build_standalone_sidebar_row_parts(&gettext("Artists"), "avatar-default-symbolic");
            parts.content.append(counts.artists_label());
            parts.row
        };
        let duplicates_row =
            build_standalone_sidebar_row(&gettext("Duplicates"), "edit-copy-symbolic");
        let statistics_row =
            build_standalone_sidebar_row(&gettext("Statistics"), "sustain-statistics-symbolic");
        let history_row =
            build_standalone_sidebar_row(&gettext("History"), "document-open-recent-symbolic");
        // Artists, Duplicates, Statistics and History are optional library
        // rows, toggled in the Views preferences (all shown by default).
        {
            let runtime_ref = runtime.borrow();
            let ui = &runtime_ref.settings().ui;
            artists_row.set_visible(ui.sidebar_show_artists);
            duplicates_row.set_visible(ui.sidebar_show_duplicates);
            statistics_row.set_visible(ui.sidebar_show_statistics);
            history_row.set_visible(ui.sidebar_show_history);
        }
        root.append(&music_row);
        root.append(&artists_row);
        root.append(&duplicates_row);
        root.append(&statistics_row);
        root.append(&history_row);

        // Devices section: connected USB sticks / SD cards. Sits between
        // Library and Playlists only when relevant hardware is present.
        // Rows are rebuilt dynamically from device discovery, which runs
        // after first-frame to keep startup cheap.
        let devices_header = build_static_section_header(&gettext("Devices"));
        devices_header.set_visible(false);
        root.append(&devices_header);
        let devices_body = gtk::Box::new(gtk::Orientation::Vertical, 0);
        devices_body.add_css_class("playlist-sidebar-devices");
        devices_body.set_visible(false);
        root.append(&devices_body);
        let on_device_selected: Rc<RefCell<Option<SidebarDeviceSelectedCallback>>> =
            Rc::new(RefCell::new(None));
        let on_device_eject: Rc<RefCell<Option<SidebarDeviceEjectCallback>>> =
            Rc::new(RefCell::new(None));
        let on_cd_selected: Rc<RefCell<Option<SidebarCdSelectedCallback>>> =
            Rc::new(RefCell::new(None));
        let on_cd_eject: Rc<RefCell<Option<SidebarCdEjectCallback>>> = Rc::new(RefCell::new(None));
        let on_duplicates_selected: TransientViewSelectedHolder = Rc::new(RefCell::new(None));
        let on_history_selected: TransientViewSelectedHolder = Rc::new(RefCell::new(None));
        let active_transient: Rc<RefCell<Option<ActiveTransient>>> = Rc::new(RefCell::new(None));
        let persistent_selection = Rc::new(Cell::new(SidebarSelection::Music));
        let launch_selection = Rc::new(Cell::new(None));

        let (playlists_header, playlists_caret) =
            build_disclosure_section_header(&gettext("Playlists"));
        root.append(&playlists_header);

        let tree = Rc::new(SidebarTree::new(&runtime.borrow()));
        let selection = gtk::SingleSelection::new(Some(tree.model().clone()));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);

        let on_move: MoveCallbackHolder = Rc::new(RefCell::new(None));
        let on_rename: RenameCallbackHolder = Rc::new(RefCell::new(None));
        let on_duplicate: ItemCallbackHolder = Rc::new(RefCell::new(None));
        let on_delete: ItemCallbackHolder = Rc::new(RefCell::new(None));
        let on_tracks_drop: TracksDropCallbackHolder = Rc::new(RefCell::new(None));
        let on_edit_smart_playlist: EditSmartPlaylistCallbackHolder = Rc::new(RefCell::new(None));
        let on_analysis_run: AnalysisRunCallbackHolder = Rc::new(RefCell::new(None));
        let on_online_run: OnlineRunCallbackHolder = Rc::new(RefCell::new(None));
        let analysis_enabled_query: AnalysisEnabledQueryHolder = Rc::new(RefCell::new(None));
        let online_busy_query: OnlineBusyQueryHolder = Rc::new(RefCell::new(None));
        let list_player: ListPlayerHolder = Rc::new(RefCell::new(None));
        let open_and_play: OpenAndPlayHolder = Rc::new(RefCell::new(None));
        let shuffle_library: ShuffleLibraryHolder = Rc::new(RefCell::new(None));
        let pending_rename: Rc<RefCell<Option<PlaylistItem>>> = Rc::new(RefCell::new(None));
        let list_view = gtk::ListView::new(
            Some(selection.clone()),
            Some(build_row_factory(
                on_move.clone(),
                on_rename.clone(),
                on_duplicate.clone(),
                on_delete.clone(),
                on_tracks_drop.clone(),
                on_edit_smart_playlist.clone(),
                on_analysis_run.clone(),
                on_online_run.clone(),
                analysis_enabled_query.clone(),
                online_busy_query.clone(),
                list_player.clone(),
                pending_rename.clone(),
                counts.clone(),
            )),
        );
        list_view.add_css_class("playlist-sidebar-list");
        list_view.set_vexpand(true);
        list_view.set_single_click_activate(false);
        // A double-click or Enter on a playlist row opens it and plays it.
        let selection_for_activate = selection.clone();
        let open_and_play_for_activate = open_and_play.clone();
        list_view.connect_activate(move |_, position| {
            selection_for_activate.set_selected(position);
            let open_and_play = open_and_play_for_activate.borrow().clone();
            if let Some(open_and_play) = open_and_play {
                open_and_play();
            }
        });

        install_delete_key(&list_view, &selection, &on_delete);
        root.append(&list_view);

        // The whole column scrolls as one, Library rows included, under the
        // frosted top bar: it rests one bar's height down, clear of the bar,
        // until scrolled under it. Its background and border are the
        // column's, so at rest the bar shows the window's background over
        // the sidebar, as it does over the content.
        root.set_margin_top(TITLEBAR_HEIGHT);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_vexpand(true);
        scroller.set_child(Some(&root));
        scroll_under_top_bar(&scroller);

        // Wire the Playlists disclosure section. Folding hides the list view.
        let playlists_section_collapsed = Rc::new(Cell::new(playlists_collapsed));
        let set_playlists_section_collapsed = connect_section_toggle(
            &playlists_header,
            &playlists_caret,
            playlists_section_collapsed.clone(),
            vec![list_view.clone().upcast::<gtk::Widget>()],
        );

        let library_state = Rc::new(Cell::new(LibraryRowState::Music));
        let on_selection_changed: Rc<RefCell<Option<SidebarSelectionChangedCallback>>> =
            Rc::new(RefCell::new(None));

        let library_rows = LibraryRows {
            music: music_row,
            artists: artists_row,
            statistics: statistics_row,
        };
        let playback = LibraryRowPlayback {
            open_and_play: open_and_play.clone(),
            shuffle_library: shuffle_library.clone(),
        };
        for (row, state, playback) in [
            (
                &library_rows.music,
                LibraryRowState::Music,
                Some(playback.clone()),
            ),
            (
                &library_rows.artists,
                LibraryRowState::Artists,
                Some(playback),
            ),
            (&library_rows.statistics, LibraryRowState::Statistics, None),
        ] {
            connect_library_row(
                row,
                state,
                playback,
                &library_rows,
                &library_state,
                &selection,
                &launch_selection,
                on_selection_changed.clone(),
            );
        }
        connect_selection_signal(
            &selection,
            &library_rows,
            &library_state,
            &launch_selection,
            on_selection_changed.clone(),
        );

        // Music is the default landing entry for a fresh session.
        // The SingleSelection's default behavior could otherwise pick
        // the first row of the playlist tree as "selected", which
        // would render two rows highlighted simultaneously (Music via
        // its CSS class and a playlist via the list selection). Force
        // an empty playlist selection up front; the Library state is
        // the only thing live at this point.
        library_rows.music.add_css_class("selected");
        selection.set_selected(gtk::INVALID_LIST_POSITION);

        for (row, subject, on_selected) in [
            (
                &duplicates_row,
                TransientSubject::Duplicates,
                &on_duplicates_selected,
            ),
            (
                &history_row,
                TransientSubject::History,
                &on_history_selected,
            ),
        ] {
            connect_transient_library_row(
                row,
                subject,
                on_selected.clone(),
                &active_transient,
                &persistent_selection,
                &launch_selection,
                &library_state,
                &selection,
                &on_selection_changed,
                &library_rows,
            );
        }

        Self {
            scroller,
            root,
            tree,
            selection,
            list_view,
            library_rows,
            duplicates_row,
            history_row,
            counts,
            library_state,
            runtime,
            on_selection_changed,
            on_move,
            on_rename,
            on_duplicate,
            on_delete,
            on_tracks_drop,
            on_edit_smart_playlist,
            on_analysis_run,
            on_online_run,
            analysis_enabled_query,
            online_busy_query,
            list_player,
            open_and_play,
            shuffle_library,
            pending_rename,
            playlists_section_collapsed,
            set_playlists_section_collapsed,
            devices_header,
            devices_body,
            on_device_selected,
            on_device_eject,
            on_cd_selected,
            on_cd_eject,
            transfer_badges: Rc::new(RefCell::new(Vec::new())),
            on_duplicates_selected,
            on_history_selected,
            active_transient,
            persistent_selection,
            launch_selection,
        }
    }

    /// Library is a static section now; report expanded so any old persisted
    /// collapsed state is cleared on the next settings save.
    pub(crate) fn library_section_collapsed(&self) -> bool {
        false
    }

    /// Whether the Playlists disclosure section is currently folded shut.
    pub(crate) fn playlists_section_collapsed(&self) -> bool {
        self.playlists_section_collapsed.get()
    }

    /// The playlist folders folded shut, in id order.
    pub(crate) fn collapsed_playlist_folders(&self) -> Vec<PlaylistFolderId> {
        let mut folders: Vec<_> = self.tree.collapsed_folders().into_iter().collect();
        folders.sort_unstable();
        folders
    }

    /// Fold `folders` shut, as a session left them.
    pub(crate) fn collapse_playlist_folders(&self, folders: &[PlaylistFolderId]) {
        self.tree.collapse(&folders.iter().copied().collect());
    }

    pub(crate) fn widget(&self) -> gtk::ScrolledWindow {
        self.scroller.clone()
    }

    /// Show or hide the optional Library rows and the track counts per
    /// the Views preferences. Called live when the toggles change so the
    /// sidebar updates without a relaunch.
    pub(crate) fn apply_view_settings(&self, ui: &UiSettings) {
        self.library_rows
            .artists
            .set_visible(ui.sidebar_show_artists);
        self.duplicates_row.set_visible(ui.sidebar_show_duplicates);
        self.library_rows
            .statistics
            .set_visible(ui.sidebar_show_statistics);
        self.history_row.set_visible(ui.sidebar_show_history);
        self.counts.set_shown(ui.sidebar_show_counts);
    }

    /// Recount the tracks of the Music row and of every list, once idle:
    /// after the library or a list changed.
    pub(crate) fn request_count_refresh(&self) {
        self.counts.request_recount();
    }

    pub(crate) fn set_selection_changed(&self, callback: SidebarSelectionChangedCallback) {
        let initial = callback.clone();
        self.on_selection_changed.replace(Some(callback));
        initial(self.current_selection());
    }

    pub(crate) fn set_move_callback(&self, callback: SidebarMoveCallback) {
        self.on_move.replace(Some(callback));
    }

    pub(crate) fn set_rename_callback(&self, callback: SidebarRenameCallback) {
        self.on_rename.replace(Some(callback));
    }

    pub(crate) fn set_duplicate_callback(&self, callback: SidebarItemCallback) {
        self.on_duplicate.replace(Some(callback));
    }

    pub(crate) fn set_delete_callback(&self, callback: SidebarItemCallback) {
        self.on_delete.replace(Some(callback));
    }

    /// Gives playlist rows their Play, Shuffle, Play Next and Add to Queue
    /// menu items.
    pub(crate) fn set_list_player(&self, list_player: ListPlayer) {
        self.list_player.replace(Some(list_player));
    }

    /// What a double-click or Enter on Music or a playlist row does
    /// once the row's view is open: play the list it shows.
    pub(crate) fn set_open_and_play_callback(&self, callback: Rc<dyn Fn()>) {
        self.open_and_play.replace(Some(callback));
    }

    /// What Shuffle in the menu of the Music and Artists rows does:
    /// play the whole library shuffled.
    pub(crate) fn set_shuffle_library_callback(&self, callback: Rc<dyn Fn()>) {
        self.shuffle_library.replace(Some(callback));
    }

    pub(crate) fn set_tracks_drop_callback(&self, callback: SidebarTracksDropCallback) {
        self.on_tracks_drop.replace(Some(callback));
    }

    pub(crate) fn set_edit_smart_playlist_callback(
        &self,
        callback: SidebarEditSmartPlaylistCallback,
    ) {
        self.on_edit_smart_playlist.replace(Some(callback));
    }

    pub(crate) fn set_analysis_run_callback(&self, callback: SidebarAnalysisRunCallback) {
        self.on_analysis_run.replace(Some(callback));
    }

    pub(crate) fn set_online_run_callback(&self, callback: SidebarOnlineRunCallback) {
        self.on_online_run.replace(Some(callback));
    }

    pub(crate) fn set_analysis_enabled_query(&self, query: SidebarAnalysisEnabledQuery) {
        self.analysis_enabled_query.replace(Some(query));
    }

    pub(crate) fn set_online_busy_query(&self, query: SidebarOnlineBusyQuery) {
        self.online_busy_query.replace(Some(query));
    }

    pub(crate) fn set_device_selected_callback(&self, callback: SidebarDeviceSelectedCallback) {
        self.on_device_selected.replace(Some(callback));
    }

    pub(crate) fn set_device_eject_callback(&self, callback: SidebarDeviceEjectCallback) {
        self.on_device_eject.replace(Some(callback));
    }

    pub(crate) fn set_cd_selected_callback(&self, callback: SidebarCdSelectedCallback) {
        self.on_cd_selected.replace(Some(callback));
    }

    pub(crate) fn set_cd_eject_callback(&self, callback: SidebarCdEjectCallback) {
        self.on_cd_eject.replace(Some(callback));
    }

    /// Re-activate the persistent selection that preceded a transient view.
    /// Used when a transient view's backing hardware goes away (an audio CD
    /// is ejected, a sync device is unplugged) while that view is on screen:
    /// the page is no longer meaningful, so we fall back to the library row
    /// or playlist the user was on before. Re-selecting fires the normal
    /// selection-changed path, which switches the content area and clears the
    /// (already-stale) transient highlight.
    pub(crate) fn restore_persistent_selection(&self) {
        self.select(self.persistent_selection.get());
    }

    /// Land on `selection`, the one the previous session ended on, once
    /// [`Self::apply_launch_selection`] runs at the end of the library
    /// load — unless the user navigates first. Until then it is what
    /// [`Self::persisted_selection`] reports, so a session closed during
    /// the load keeps it.
    pub(crate) fn defer_launch_selection(&self, selection: SidebarSelection) {
        self.launch_selection.set(Some(selection));
    }

    /// Select the deferred launch selection, if no navigation superseded it.
    pub(crate) fn apply_launch_selection(&self) {
        if let Some(selection) = self.launch_selection.take() {
            self.select(selection);
        }
    }

    fn select(&self, selection: SidebarSelection) {
        match selection {
            SidebarSelection::Music => self.select_music(),
            SidebarSelection::Artists => self.select_artists(),
            SidebarSelection::Statistics => self.select_statistics(),
            // `select_item` falls back to Music if the playlist is gone.
            SidebarSelection::Item(item) => self.select_item(item),
        }
    }

    pub(crate) fn set_duplicates_selected_callback(
        &self,
        callback: SidebarTransientViewSelectedCallback,
    ) {
        self.on_duplicates_selected.replace(Some(callback));
    }

    pub(crate) fn set_history_selected_callback(
        &self,
        callback: SidebarTransientViewSelectedCallback,
    ) {
        self.on_history_selected.replace(Some(callback));
    }

    /// Rebuild the Devices section from the current set of transient
    /// entries — removable sync targets and inserted audio CDs. A device
    /// whose view is shown keeps its highlight on its new row; Duplicates,
    /// not a Devices row, keeps its own.
    pub(crate) fn set_devices(&self, entries: &[SidebarDeviceEntry]) {
        while let Some(child) = self.devices_body.first_child() {
            self.devices_body.remove(&child);
        }
        self.transfer_badges.borrow_mut().clear();
        let has_devices = !entries.is_empty();
        self.devices_header.set_visible(has_devices);
        self.devices_body.set_visible(has_devices);

        if entries.is_empty() {
            return;
        }

        for entry in entries {
            let row = match entry {
                SidebarDeviceEntry::SyncTarget(device) => {
                    let row_parts = build_standalone_sidebar_row_parts(
                        &device.label,
                        device_kind_icon(device.kind),
                    );
                    let row = row_parts.row;
                    let sync_badge = sidebar_transfer_badge(&gettext("Syncing"));
                    row_parts.content.append(&sync_badge);
                    self.transfer_badges
                        .borrow_mut()
                        .push((DeviceRowSubject::SyncTarget(device.id.clone()), sync_badge));
                    if matches!(device.kind, DeviceKind::UsbDrive | DeviceKind::Ipod)
                        && matches!(&device.target, DeviceTarget::Filesystem { .. })
                    {
                        let eject = sidebar_eject_button({
                            let sidebar = self.clone();
                            let device = device.clone();
                            move || {
                                if let Some(callback) = sidebar.on_device_eject.borrow().as_ref() {
                                    callback(device.clone());
                                }
                            }
                        });
                        row_parts.content.append(&eject);
                    }
                    let subject = DeviceRowSubject::SyncTarget(device.id.clone());
                    self.rebind_active_device_row(&subject, &row);
                    let sidebar = self.clone();
                    let device = device.clone();
                    connect_row_activation(&row, move |sidebar_row, _| {
                        sidebar.activate_transient_view(
                            TransientSubject::Device(subject.clone()),
                            sidebar_row,
                        );
                        if let Some(callback) = sidebar.on_device_selected.borrow().as_ref() {
                            callback(device.clone());
                        }
                    });
                    row
                }
                SidebarDeviceEntry::AudioCd(snapshot) => {
                    let row_parts = build_standalone_sidebar_row_parts(
                        &gettext("Audio CD"),
                        "media-optical-symbolic",
                    );
                    let row = row_parts.row;
                    let rip_badge = sidebar_transfer_badge(&gettext("Importing"));
                    row_parts.content.append(&rip_badge);
                    self.transfer_badges
                        .borrow_mut()
                        .push((DeviceRowSubject::Disc(snapshot.identity()), rip_badge));
                    let eject = sidebar_eject_button({
                        let sidebar = self.clone();
                        let snapshot = snapshot.clone();
                        move || {
                            if let Some(callback) = sidebar.on_cd_eject.borrow().as_ref() {
                                callback(snapshot.clone());
                            }
                        }
                    });
                    row_parts.content.append(&eject);
                    let subject = DeviceRowSubject::Disc(snapshot.identity());
                    self.rebind_active_device_row(&subject, &row);
                    let sidebar = self.clone();
                    let snapshot = snapshot.clone();
                    connect_row_activation(&row, move |sidebar_row, _| {
                        sidebar.activate_transient_view(
                            TransientSubject::Device(subject.clone()),
                            sidebar_row,
                        );
                        if let Some(callback) = sidebar.on_cd_selected.borrow().as_ref() {
                            callback(snapshot.clone());
                        }
                    });
                    row
                }
            };
            self.devices_body.append(&row);
        }
        self.refresh_transfer_badges();
    }

    /// Show the transfer badge on the Devices rows the runtime is moving
    /// music through — the Audio CD being ripped (#197), the device being
    /// synced — and on no other: a sync icon turning on green, as iTunes
    /// marks a disc it imports or a device it syncs. Called when a rip or
    /// a sync starts or ends; rebuilt rows take it up themselves.
    pub(crate) fn refresh_transfer_badges(&self) {
        let (ripping, syncing) = {
            let runtime = self.runtime.borrow();
            (
                runtime.ripping_disc().cloned(),
                runtime.syncing_device().cloned(),
            )
        };
        self.show_transfer_badges(ripping.as_ref(), syncing.as_ref());
    }

    fn show_transfer_badges(&self, ripping: Option<&DiscIdentity>, syncing: Option<&SyncDeviceId>) {
        for (subject, badge) in self.transfer_badges.borrow().iter() {
            badge.set_visible(match subject {
                DeviceRowSubject::Disc(disc) => ripping == Some(disc),
                DeviceRowSubject::SyncTarget(device) => syncing == Some(device),
            });
        }
    }

    /// Make `row` the sidebar's sole active highlight on behalf of a
    /// *transient* view — a connected device or the deferred Duplicates
    /// scan. The persistent selection
    /// (Music / Artists / a playlist) that was live is visually
    /// deactivated but remembered, so it — not this transient view — is
    /// what [`Self::persisted_selection`] reports and what is restored on
    /// the next launch. Transient views are never persisted: re-opening
    /// one at startup could fail (the device is gone) or be expensive.
    fn activate_transient_view(&self, subject: TransientSubject, row: &gtk::Widget) {
        activate_transient_view_state(
            subject,
            row,
            &self.active_transient,
            &self.persistent_selection,
            &self.launch_selection,
            &self.library_state,
            &self.selection,
            &self.on_selection_changed,
            &self.library_rows,
        );
    }

    /// Drop the transient-view highlight — called when a persistent
    /// sidebar surface (a library row or a playlist) becomes active.
    pub(crate) fn clear_transient_highlight(&self) {
        if let Some(previous) = self.active_transient.borrow_mut().take() {
            previous.row.remove_css_class("selected");
        }
    }

    /// Move the highlight of the shown device's view onto `row`, the row a
    /// Devices rebuild made for `subject`, if `subject` is that device.
    fn rebind_active_device_row(&self, subject: &DeviceRowSubject, row: &gtk::Box) {
        let mut active = self.active_transient.borrow_mut();
        if let Some(active) = active.as_mut()
            && active.subject == TransientSubject::Device(subject.clone())
        {
            row.add_css_class("selected");
            active.row = row.clone().upcast();
        }
    }

    /// The selection to persist and restore on launch. Before the launch
    /// selection is applied this is that selection. While a transient view
    /// is active this is the persistent selection that preceded it (never
    /// the transient view itself); otherwise it is the live selection.
    pub(crate) fn persisted_selection(&self) -> Option<SidebarSelection> {
        if let Some(selection) = self.launch_selection.get() {
            Some(selection)
        } else if self.active_transient.borrow().is_some() {
            Some(self.persistent_selection.get())
        } else {
            self.current_selection()
        }
    }

    /// Arm an inline rename for `item` on the next bind that matches it.
    /// Designed for the "create then immediately name" flow: callers set this
    /// before calling [`Self::refresh`], which brings the new row into view,
    /// so it enters edit mode the moment it is bound.
    pub(crate) fn arm_pending_rename(&self, item: PlaylistItem) {
        *self.pending_rename.borrow_mut() = Some(item);
    }

    pub(crate) fn current_selection(&self) -> Option<SidebarSelection> {
        current_selection(self.library_state.get(), &self.selection)
    }

    pub(crate) fn select_music(&self) {
        self.activate_library_row(LibraryRowState::Music);
    }

    pub(crate) fn select_artists(&self) {
        self.activate_library_row(LibraryRowState::Artists);
    }

    /// Whether the optional Artists row is shown (see
    /// [`Self::apply_view_settings`]).
    pub(crate) fn shows_artists(&self) -> bool {
        self.library_rows.artists.get_visible()
    }

    pub(crate) fn select_statistics(&self) {
        self.activate_library_row(LibraryRowState::Statistics);
    }

    /// Whether `item` exists anywhere in the playlist tree, visible or inside
    /// a collapsed folder.
    pub(crate) fn contains_item(&self, item: PlaylistItem) -> bool {
        self.tree.contains(item)
    }

    /// Expand only `item`'s ancestor folders and select it without falling back
    /// to Music when `item` is missing. Returns `true` when `item` was found
    /// and selected.
    pub(crate) fn try_select_item(&self, item: PlaylistItem) -> bool {
        if !self.tree.expand_ancestors(item) {
            return false;
        }
        let Some(position) = row_position(&self.selection, item) else {
            return false;
        };
        self.launch_selection.set(None);
        self.library_state.set(LibraryRowState::None);
        self.paint_library_rows();
        (self.set_playlists_section_collapsed)(false);
        if self.selection.selected() == position {
            if let Some(callback) = self.on_selection_changed.borrow().as_ref() {
                callback(self.current_selection());
            }
        } else {
            self.selection.set_selected(position);
        }
        self.list_view
            .scroll_to(position, gtk::ListScrollFlags::NONE, None);
        true
    }

    pub(crate) fn select_item(&self, item: PlaylistItem) {
        if !self.try_select_item(item) {
            // The playlist no longer exists (e.g. deleted between
            // sessions). Fall back to the default landing surface.
            self.activate_library_row(LibraryRowState::Music);
        }
    }

    fn activate_library_row(&self, target: LibraryRowState) {
        self.launch_selection.set(None);
        self.library_state.set(target);
        self.paint_library_rows();
        self.selection.set_selected(gtk::INVALID_LIST_POSITION);
        if let Some(callback) = self.on_selection_changed.borrow().as_ref() {
            callback(self.current_selection());
        }
    }

    fn paint_library_rows(&self) {
        self.library_rows.paint(self.library_state.get());
    }

    pub(crate) fn install_context_menu(&self, menu: SidebarContextMenu) {
        menu.install_on(self.root.upcast_ref::<gtk::Widget>());
    }

    /// Rebuild the tree from the runtime's playlists, folders, and smart
    /// playlists, keeping the selected item selected.
    ///
    /// The selection callback fires only when the selection itself
    /// changes — the selected item was deleted, so the sidebar falls back
    /// to Music. A refresh that keeps the shown item does not announce it
    /// again: that would rebuild its view, losing the scroll position,
    /// selection, and column sort. A caller whose change alters what the
    /// shown item displays (its name, its rules) updates that view itself.
    pub(crate) fn refresh(&self) {
        let transient_active = self.active_transient.borrow().is_some();
        let previous = self.current_selection();
        let rename = *self.pending_rename.borrow();
        // Suppress the selection callback while we update the tree and
        // restore the previous selection. A splice over the selected row
        // and `select_item` each emit `selected_notify` synchronously, and
        // the connected notify handler would otherwise fire the callback
        // up to twice — each call rebuilds the playlists table, which
        // dominates refresh cost on a large library. Suspend, do the
        // surgery, restore, and fire the callback at most once, with the
        // final selection.
        let row_focus_taken = self.take_row_focus();
        let suspended = self.on_selection_changed.borrow_mut().take();
        self.tree.update(&self.runtime.borrow());
        self.counts.request_recount();
        match previous {
            Some(SidebarSelection::Item(item)) => {
                self.library_state.set(LibraryRowState::None);
                self.paint_library_rows();
                if !select_item(&self.selection, item) {
                    self.library_state.set(LibraryRowState::Music);
                    self.paint_library_rows();
                }
            }
            Some(SidebarSelection::Music)
            | Some(SidebarSelection::Artists)
            | Some(SidebarSelection::Statistics)
            | None => {
                // The library-row CSS state was left untouched; only
                // ensure the playlist list view shows no selection.
                self.selection.set_selected(gtk::INVALID_LIST_POSITION);
            }
        }
        *self.on_selection_changed.borrow_mut() = suspended;
        if row_focus_taken {
            // GTK's focus tracker kept the focused row's position through
            // the update, so this lands on the same row, or on the one
            // that took a removed row's place, without scrolling.
            self.list_view.grab_focus();
        }
        if let Some(item) = rename {
            self.reveal_rename(item);
        }
        let selection = self.current_selection();
        if transient_active || selection == previous {
            // A transient view owns the content area, or the shown item
            // survived the rebuild: keep the current page as it is.
            return;
        }
        if let Some(callback) = self.on_selection_changed.borrow().as_ref() {
            callback(selection);
        }
    }

    /// Unfold the Playlists section for a rename armed for this refresh:
    /// the row's entry opens as the row is bound, and takes the focus once
    /// laid out, which scrolls the sidebar to it. An item the tree does not
    /// show disarms the rename, lest a later update open one the user no
    /// longer expects.
    fn reveal_rename(&self, item: PlaylistItem) {
        if let Some(position) = row_position(self.tree.model(), item) {
            (self.set_playlists_section_collapsed)(false);
            // Virtualized rows only bind (and consume the rename) near the viewport.
            self.list_view
                .scroll_to(position, gtk::ListScrollFlags::NONE, None);
        } else {
            *self.pending_rename.borrow_mut() = None;
        }
    }

    /// Take keyboard focus off the playlist list, ahead of a tree update
    /// that may replace the focused row: GTK refocuses a list from its
    /// start, scrolling it to the top, when the focused row goes away.
    /// Returns whether the list held focus.
    fn take_row_focus(&self) -> bool {
        let Some(root) = self.list_view.root() else {
            return false;
        };
        if !root
            .focus()
            .is_some_and(|focus| focus.is_ancestor(&self.list_view))
        {
            return false;
        }
        root.set_focus(None::<&gtk::Widget>);
        true
    }
}

/// How a standalone sidebar row was activated.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RowActivation {
    /// A click: open the row.
    Open,
    /// A double-click or Enter: open the row and play what it lists.
    OpenAndPlay,
}

/// Make a standalone sidebar row (a Library destination, a Devices row)
/// activate on a primary click, and on Enter once focused, both through
/// `on_activate`, which learns whether the user also asked to play. Not
/// Space: that is play/pause everywhere.
///
/// The handler reaches its row through the controller rather than a
/// captured clone: the row owns its controllers, so a clone would keep
/// every row a device refresh removes alive.
fn connect_row_activation(
    row: &gtk::Box,
    on_activate: impl Fn(&gtk::Widget, RowActivation) + 'static,
) {
    let on_activate = Rc::new(on_activate);
    row.set_focusable(true);

    let gesture = gtk::GestureClick::new();
    gesture.set_button(gdk::BUTTON_PRIMARY);
    let on_click = on_activate.clone();
    gesture.connect_pressed(move |gesture, n_press, x, y| {
        let Some(row) = gesture.widget() else {
            return;
        };
        // A press on a button in the row, such as Eject, is the button's.
        // A button acts when the press is released: claimed here, the press
        // would open the row and take the click from the button.
        if lands_on_button(&row, x, y) {
            gesture.set_state(gtk::EventSequenceState::Denied);
            return;
        }
        gesture.set_state(gtk::EventSequenceState::Claimed);
        let activation = if n_press == 2 {
            RowActivation::OpenAndPlay
        } else {
            RowActivation::Open
        };
        on_click(&row, activation);
    });
    row.add_controller(gesture);

    let keys = gtk::ShortcutController::new();
    keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Return|KP_Enter"),
        Some(gtk::CallbackAction::new(move |row, _| {
            on_activate(row, RowActivation::OpenAndPlay);
            glib::Propagation::Stop
        })),
    ));
    row.add_controller(keys);
}

/// Whether the point (`x`, `y`) of `row` is on a button inside it.
fn lands_on_button(row: &gtk::Widget, x: f64, y: f64) -> bool {
    let mut target = row.pick(x, y, gtk::PickFlags::DEFAULT);
    while let Some(widget) = target {
        if &widget == row {
            return false;
        }
        if widget.is::<gtk::Button>() {
            return true;
        }
        target = widget.parent();
    }
    false
}

/// Builds a standalone top-level sidebar row (Music, Artists, Devices, …).
///
/// Rendered with the same `.playlist-sidebar-row` styling as a playlist
/// row so the Library, Devices, and Playlists sections present a uniform list of
/// selectable items.
fn build_standalone_sidebar_row(label_text: &str, icon_name: &str) -> gtk::Box {
    build_standalone_sidebar_row_parts(label_text, icon_name).row
}

struct StandaloneSidebarRowParts {
    row: gtk::Box,
    content: gtk::Box,
}

fn build_standalone_sidebar_row_parts(
    label_text: &str,
    icon_name: &str,
) -> StandaloneSidebarRowParts {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.add_css_class("playlist-sidebar-row");

    let content = gtk::Box::new(gtk::Orientation::Horizontal, SIDEBAR_ROW_SPACING);
    content.set_hexpand(true);

    let icon = gtk::Image::from_icon_name(icon_name);
    icon.add_css_class("playlist-sidebar-icon");

    let label = gtk::Label::new(Some(label_text));
    label.set_xalign(0.0);
    label.set_hexpand(true);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);

    content.append(&icon);
    content.append(&label);
    row.append(&content);

    StandaloneSidebarRowParts { row, content }
}

/// Trailing eject control for transient device rows. It is a flat per-row
/// affordance and claims the press before the row's own select gesture, so
/// clicking eject never also opens the device/CD page.
fn sidebar_eject_button(on_eject: impl Fn() + 'static) -> gtk::Button {
    let eject = gtk::Button::from_icon_name("media-eject-symbolic");
    eject.add_css_class("flat");
    eject.add_css_class("playlist-sidebar-eject");
    eject.set_tooltip_text(Some(&gettext("Eject")));
    eject.set_valign(gtk::Align::Center);
    // The button's own activation, so Enter ejects as a click does. The
    // row leaves a press on the button to it, so a click ejects without
    // also opening the row.
    eject.connect_clicked(move |_| on_eject());
    eject
}

/// The transient view the sidebar highlights: identified by what it
/// shows, not by its row, so a rebuild of the Devices rows keeps it.
#[derive(Clone, Debug, PartialEq)]
enum TransientSubject {
    Duplicates,
    History,
    Device(DeviceRowSubject),
}

/// The shown transient view and the row that currently stands for it.
struct ActiveTransient {
    subject: TransientSubject,
    row: gtk::Widget,
}

/// What a Devices row stands for, so a transfer badge lands on its row.
#[derive(Clone, Debug, PartialEq)]
enum DeviceRowSubject {
    Disc(DiscIdentity),
    SyncTarget(SyncDeviceId),
}

/// The badge a Devices row shows while music moves through it — a disc
/// ripped, a device synced; it turns by a CSS animation. `tooltip` names
/// the transfer.
fn sidebar_transfer_badge(tooltip: &str) -> gtk::Image {
    let badge = gtk::Image::from_icon_name("view-refresh-symbolic");
    badge.set_pixel_size(12);
    badge.add_css_class("device-analysis-badge");
    badge.add_css_class("ok");
    badge.add_css_class("playlist-sidebar-transfer-badge");
    badge.set_tooltip_text(Some(tooltip));
    badge.set_valign(gtk::Align::Center);
    badge
}

/// Builds a non-interactive sidebar section header, used for sections that
/// are always expanded when visible.
fn build_static_section_header(text: &str) -> gtk::Box {
    let header = build_section_header_row();
    let label = build_section_header_label(text);
    header.append(&label);
    header
}

/// Builds a clickable disclosure header for a sidebar section. The small
/// label is followed by a caret that reflects (and toggles) whether the
/// section is folded. Returns the header row and its caret image; the caller
/// wires the fold behaviour via [`connect_section_toggle`].
///
/// The whole row is the click/focus target. It is focusable so the
/// Left/Right arrow keys can drive the fold once the header is focused.
fn build_disclosure_section_header(text: &str) -> (gtk::Box, gtk::Image) {
    let header = build_section_header_row();
    header.add_css_class("playlist-sidebar-section-header-toggle");
    header.set_focusable(true);

    let label = build_section_header_label(text);
    header.append(&label);

    let caret = gtk::Image::from_icon_name(SECTION_EXPANDED_ICON);
    caret.add_css_class("playlist-sidebar-section-caret");
    header.append(&caret);

    (header, caret)
}

fn build_section_header_row() -> gtk::Box {
    let header = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    header.add_css_class("playlist-sidebar-section-header-row");
    header.set_hexpand(true);
    header
}

fn build_section_header_label(text: &str) -> gtk::Label {
    let label = gtk::Label::new(Some(text));
    label.add_css_class("playlist-sidebar-section-header");
    label.set_xalign(0.0);
    label
}

/// Caret icon for an expanded (open) disclosure section — points down.
const SECTION_EXPANDED_ICON: &str = "pan-down-symbolic";
/// Caret icon for a collapsed (folded) disclosure section — points to
/// the inline-end edge (right in LTR).
const SECTION_COLLAPSED_ICON: &str = "pan-end-symbolic";
/// Space between a sidebar row's icon, name and count. A playlist row's
/// icon is drawn by [`LeadingIcon`], which keeps the same space.
const SIDEBAR_ROW_SPACING: i32 = leading_icon::SPACING;

/// Paints a section's current fold state: swaps the caret glyph and
/// shows or hides every body widget belonging to the section.
fn apply_section_visual(caret: &gtk::Image, bodies: &[gtk::Widget], collapsed: bool) {
    caret.set_icon_name(Some(if collapsed {
        SECTION_COLLAPSED_ICON
    } else {
        SECTION_EXPANDED_ICON
    }));
    for body in bodies {
        body.set_visible(!collapsed);
    }
}

/// Wires a disclosure header so that clicking it (or pressing
/// Enter/Space while it is focused) toggles the section, while Left
/// folds and Right unfolds it. `collapsed` is the persisted fold cell;
/// `bodies` are the widgets shown only while the section is open. The
/// initial visual state is applied immediately from `collapsed`. Returns
/// the setter that folds (`true`) or unfolds the section.
fn connect_section_toggle(
    header: &gtk::Box,
    caret: &gtk::Image,
    collapsed: Rc<Cell<bool>>,
    bodies: Vec<gtk::Widget>,
) -> Rc<dyn Fn(bool)> {
    apply_section_visual(caret, &bodies, collapsed.get());

    let set_collapsed: Rc<dyn Fn(bool)> = {
        let caret = caret.clone();
        let collapsed = collapsed.clone();
        Rc::new(move |want: bool| {
            if collapsed.get() == want {
                return;
            }
            collapsed.set(want);
            apply_section_visual(&caret, &bodies, want);
        })
    };

    let gesture = gtk::GestureClick::new();
    gesture.set_button(gdk::BUTTON_PRIMARY);
    {
        let header = header.clone();
        let set_collapsed = set_collapsed.clone();
        let collapsed = collapsed.clone();
        gesture.connect_pressed(move |gesture, _n_press, _x, _y| {
            gesture.set_state(gtk::EventSequenceState::Claimed);
            // Take focus so the arrow-key controller below acts on this
            // header immediately after a click.
            header.grab_focus();
            set_collapsed(!collapsed.get());
        });
    }
    header.add_controller(gesture);

    let keys = gtk::EventControllerKey::new();
    {
        let set_collapsed = set_collapsed.clone();
        keys.connect_key_pressed(move |_controller, key, _code, _modifiers| match key {
            gdk::Key::Left => {
                set_collapsed(true);
                glib::Propagation::Stop
            }
            gdk::Key::Right => {
                set_collapsed(false);
                glib::Propagation::Stop
            }
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::space => {
                set_collapsed(!collapsed.get());
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
    }
    header.add_controller(keys);
    set_collapsed
}

/// Delete on the selected playlist, smart playlist or folder offers to
/// delete it, as its menu's Delete does. A rename's entry keeps the key.
fn install_delete_key(
    list_view: &gtk::ListView,
    selection: &gtk::SingleSelection,
    on_delete: &ItemCallbackHolder,
) {
    let keys = gtk::EventControllerKey::new();
    let selection = selection.clone();
    let on_delete = on_delete.clone();
    keys.connect_key_pressed(move |controller, key, _code, modifiers| {
        if !matches!(key, gdk::Key::Delete | gdk::Key::KP_Delete)
            || modifiers.intersects(
                gdk::ModifierType::CONTROL_MASK
                    | gdk::ModifierType::SHIFT_MASK
                    | gdk::ModifierType::ALT_MASK,
            )
        {
            return glib::Propagation::Proceed;
        }
        let Some(list) = controller.widget() else {
            return glib::Propagation::Proceed;
        };
        let renaming = list
            .root()
            .and_then(|root| root.focus())
            .is_some_and(|focus| focus.is::<gtk::Text>());
        match selected_node(&selection) {
            Some(node) if !renaming => {
                confirm_and_delete(&list, node.item, node.name, on_delete.clone());
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        }
    });
    list_view.add_controller(keys);
}

/// Toggle the `.selected` highlight on a single Library row.
fn set_row_selected(row: &gtk::Box, selected: bool) {
    if selected {
        row.add_css_class("selected");
    } else {
        row.remove_css_class("selected");
    }
}

/// The Library rows a [`LibraryRowState`] selects among.
#[derive(Clone)]
struct LibraryRows {
    music: gtk::Box,
    artists: gtk::Box,
    statistics: gtk::Box,
}

impl LibraryRows {
    /// Paint the `.selected` highlight onto the row matching `state`,
    /// clearing it from the others.
    fn paint(&self, state: LibraryRowState) {
        set_row_selected(&self.music, state == LibraryRowState::Music);
        set_row_selected(&self.artists, state == LibraryRowState::Artists);
        set_row_selected(&self.statistics, state == LibraryRowState::Statistics);
    }
}

/// Map a Library row's state to the selection it represents. Returns
/// `None` for [`LibraryRowState::None`], which is not a row.
fn library_row_selection(state: LibraryRowState) -> Option<SidebarSelection> {
    match state {
        LibraryRowState::Music => Some(SidebarSelection::Music),
        LibraryRowState::Artists => Some(SidebarSelection::Artists),
        LibraryRowState::Statistics => Some(SidebarSelection::Statistics),
        LibraryRowState::None => None,
    }
}

fn current_selection(
    library_state: LibraryRowState,
    selection: &gtk::SingleSelection,
) -> Option<SidebarSelection> {
    library_row_selection(library_state)
        .or_else(|| selected_item(selection).map(SidebarSelection::Item))
}

#[allow(clippy::too_many_arguments)]
fn activate_transient_view_state(
    subject: TransientSubject,
    row: &gtk::Widget,
    active_transient: &Rc<RefCell<Option<ActiveTransient>>>,
    persistent_selection: &Rc<Cell<SidebarSelection>>,
    launch_selection: &Rc<Cell<Option<SidebarSelection>>>,
    library_state: &Rc<Cell<LibraryRowState>>,
    selection: &gtk::SingleSelection,
    on_selection_changed: &Rc<RefCell<Option<SidebarSelectionChangedCallback>>>,
    library_rows: &LibraryRows,
) {
    launch_selection.set(None);
    // Entering the transient state from a persistent one: snapshot the
    // persistent selection. Switching transient-to-transient keeps the
    // original snapshot.
    if active_transient.borrow().is_none()
        && let Some(selection) = current_selection(library_state.get(), selection)
    {
        persistent_selection.set(selection);
    }
    if let Some(previous) = active_transient.borrow_mut().take() {
        previous.row.remove_css_class("selected");
    }
    // Clear the persistent highlight without firing the selection callback:
    // that would switch the content area back to a library or playlist view.
    let suspended = on_selection_changed.borrow_mut().take();
    library_state.set(LibraryRowState::None);
    library_rows.paint(LibraryRowState::None);
    selection.set_selected(gtk::INVALID_LIST_POSITION);
    *on_selection_changed.borrow_mut() = suspended;

    row.add_css_class("selected");
    active_transient.replace(Some(ActiveTransient {
        subject,
        row: row.clone(),
    }));
}

/// Wire a Library row whose view is transient, never restored at launch:
/// activating it highlights it as `subject` and runs `on_selected`.
#[allow(clippy::too_many_arguments)]
fn connect_transient_library_row(
    row: &gtk::Box,
    subject: TransientSubject,
    on_selected: TransientViewSelectedHolder,
    active_transient: &Rc<RefCell<Option<ActiveTransient>>>,
    persistent_selection: &Rc<Cell<SidebarSelection>>,
    launch_selection: &Rc<Cell<Option<SidebarSelection>>>,
    library_state: &Rc<Cell<LibraryRowState>>,
    selection: &gtk::SingleSelection,
    on_selection_changed: &Rc<RefCell<Option<SidebarSelectionChangedCallback>>>,
    library_rows: &LibraryRows,
) {
    let sidebar_row = row.clone().upcast::<gtk::Widget>();
    let active_transient = active_transient.clone();
    let persistent_selection = persistent_selection.clone();
    let launch_selection = launch_selection.clone();
    let library_state = library_state.clone();
    let selection = selection.clone();
    let on_selection_changed = on_selection_changed.clone();
    let library_rows = library_rows.clone();
    connect_row_activation(row, move |_, _| {
        activate_transient_view_state(
            subject.clone(),
            &sidebar_row,
            &active_transient,
            &persistent_selection,
            &launch_selection,
            &library_state,
            &selection,
            &on_selection_changed,
            &library_rows,
        );
        if let Some(callback) = on_selected.borrow().as_ref() {
            callback();
        }
    });
}

/// How the Library rows whose views list tracks, Music and Artists,
/// play them.
#[derive(Clone)]
struct LibraryRowPlayback {
    open_and_play: OpenAndPlayHolder,
    shuffle_library: ShuffleLibraryHolder,
}

/// Wire a Library row. `playback` is `Some` for a row whose view lists
/// tracks to play: a double-click or Enter plays what it lists, and a
/// secondary click, the Menu key or Shift+F10 offers Play, which does the
/// same, and Shuffle, which shuffles the whole library.
#[allow(clippy::too_many_arguments)]
fn connect_library_row(
    target_row: &gtk::Box,
    target_state: LibraryRowState,
    playback: Option<LibraryRowPlayback>,
    library_rows: &LibraryRows,
    library_state: &Rc<Cell<LibraryRowState>>,
    selection: &gtk::SingleSelection,
    launch_selection: &Rc<Cell<Option<SidebarSelection>>>,
    on_selection_changed: Rc<RefCell<Option<SidebarSelectionChangedCallback>>>,
) {
    let library_rows = library_rows.clone();
    let library_state = library_state.clone();
    let selection = selection.clone();
    let launch_selection = launch_selection.clone();
    let open_and_play = playback
        .as_ref()
        .map(|playback| playback.open_and_play.clone());
    let activate: Rc<dyn Fn(RowActivation)> = Rc::new(move |activation| {
        launch_selection.set(None);
        let already_active = library_state.get() == target_state;
        if !already_active {
            library_state.set(target_state);
            library_rows.paint(target_state);
            selection.set_selected(gtk::INVALID_LIST_POSITION);
        }
        if let Some(callback) = on_selection_changed.borrow().as_ref()
            && let Some(selection) = library_row_selection(target_state)
        {
            callback(Some(selection));
        }
        if activation == RowActivation::OpenAndPlay {
            let play = open_and_play
                .as_ref()
                .and_then(|holder| holder.borrow().clone());
            if let Some(play) = play {
                play();
            }
        }
    });
    let activate_row = activate.clone();
    connect_row_activation(target_row, move |_, activation| activate_row(activation));
    if let Some(playback) = playback {
        let play: Rc<dyn Fn()> = Rc::new(move || activate(RowActivation::OpenAndPlay));
        let shuffle: Rc<dyn Fn()> = Rc::new(move || {
            let shuffle = playback.shuffle_library.borrow().clone();
            if let Some(shuffle) = shuffle {
                shuffle();
            }
        });
        install_library_row_menu(target_row, play, shuffle);
    }
}

/// Open the Play / Shuffle menu of a Library row on a secondary click, or
/// on the Menu key or Shift+F10 while the row has focus.
fn install_library_row_menu(row: &gtk::Box, play: Rc<dyn Fn()>, shuffle: Rc<dyn Fn()>) {
    let popup = Rc::new(move |row: &gtk::Widget, x: f64, y: f64| {
        const GROUP: &str = "library-row";
        let action_group = gio::SimpleActionGroup::new();
        let menu = gio::Menu::new();
        for (name, label, run) in [
            ("play", pgettext("playback control", "Play"), play.clone()),
            (
                "shuffle",
                pgettext("playback control", "Shuffle"),
                shuffle.clone(),
            ),
        ] {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(move |_, _| run());
            action_group.add_action(&action);
            menu.append(Some(&label), Some(&format!("{GROUP}.{name}")));
        }
        row.insert_action_group(GROUP, Some(&action_group));
        let popover = gtk::PopoverMenu::from_model(Some(&menu));
        popover.set_has_arrow(false);
        popover.set_parent(row);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        // Unparented once the picked action has run, which follows the
        // closing.
        popover.connect_closed(|popover| {
            let popover = popover.clone();
            glib::idle_add_local_once(move || popover.unparent());
        });
        popover.popup();
    });

    let gesture = gtk::GestureClick::new();
    gesture.set_button(gdk::BUTTON_SECONDARY);
    let popup_on_click = popup.clone();
    gesture.connect_pressed(move |gesture, _n_press, x, y| {
        // Claimed, so the sidebar's own menu does not open under this one.
        gesture.set_state(gtk::EventSequenceState::Claimed);
        if let Some(row) = gesture.widget() {
            popup_on_click(&row, x, y);
        }
    });
    row.add_controller(gesture);

    let keys = gtk::ShortcutController::new();
    keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Menu|<Shift>F10"),
        Some(gtk::CallbackAction::new(move |row, _| {
            popup(row, 0.0, f64::from(row.height()));
            glib::Propagation::Stop
        })),
    ));
    row.add_controller(keys);
}

fn connect_selection_signal(
    selection: &gtk::SingleSelection,
    library_rows: &LibraryRows,
    library_state: &Rc<Cell<LibraryRowState>>,
    launch_selection: &Rc<Cell<Option<SidebarSelection>>>,
    on_selection_changed: Rc<RefCell<Option<SidebarSelectionChangedCallback>>>,
) {
    let selection_clone = selection.clone();
    let library_rows = library_rows.clone();
    let library_state = library_state.clone();
    let launch_selection = launch_selection.clone();
    selection.connect_selected_notify(move |_selection| {
        let item = selected_item(&selection_clone);
        let new_selection = if let Some(item) = item {
            // A playlist row was just picked. Any active Library row
            // loses its highlight.
            launch_selection.set(None);
            if library_state.get() != LibraryRowState::None {
                library_state.set(LibraryRowState::None);
                library_rows.paint(LibraryRowState::None);
            }
            Some(SidebarSelection::Item(item))
        } else {
            library_row_selection(library_state.get())
        };
        if let Some(callback) = on_selection_changed.borrow().as_ref() {
            callback(new_selection);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn build_row_factory(
    on_move: MoveCallbackHolder,
    on_rename: RenameCallbackHolder,
    on_duplicate: ItemCallbackHolder,
    on_delete: ItemCallbackHolder,
    on_tracks_drop: TracksDropCallbackHolder,
    on_edit_smart_playlist: EditSmartPlaylistCallbackHolder,
    on_analysis_run: AnalysisRunCallbackHolder,
    on_online_run: OnlineRunCallbackHolder,
    analysis_enabled_query: AnalysisEnabledQueryHolder,
    online_busy_query: OnlineBusyQueryHolder,
    list_player: ListPlayerHolder,
    pending_rename: Rc<RefCell<Option<PlaylistItem>>>,
    counts: SidebarCounts,
) -> gtk::SignalListItemFactory {
    let current_indicator: SharedDropIndicator = Rc::new(RefCell::new(None));
    // One armed rename for the whole list: a click on another row drops it.
    let slow_click = SlowClick::new();
    let factory = gtk::SignalListItemFactory::new();
    let counts_for_setup = counts.clone();
    factory.connect_setup(move |_factory, list_item| {
        let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let name_stack = gtk::Stack::new();
        name_stack.set_hexpand(true);
        name_stack.set_transition_type(gtk::StackTransitionType::None);
        // Without this, the Stack reserves the tall rename Entry's natural
        // height even when the compact Label is the visible child, padding
        // every sidebar row to ~32px. Sizing to the visible child keeps the
        // row tight in display mode and lets the entry briefly grow when
        // rename starts.
        name_stack.set_vhomogeneous(false);

        let label = gtk::Label::new(None);
        label.set_xalign(0.0);
        label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        label.set_hexpand(true);

        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        entry.add_css_class("playlist-sidebar-rename-entry");

        name_stack.add_named(&label, Some("label"));
        name_stack.add_named(&entry, Some("entry"));
        name_stack.set_visible_child_name("label");

        // The icon is drawn by the row itself; see `LeadingIcon`. The frame
        // (padding, border-radius, drop indicators) lives on the TreeExpander
        // below so it spans the full row width.
        let content = gtk::Box::new(gtk::Orientation::Horizontal, SIDEBAR_ROW_SPACING);
        content.append(&name_stack);
        content.append(&counts_for_setup.new_label());
        let row = LeadingIcon::new(&content);
        row.add_css_class("playlist-sidebar-icon");

        // Only a folder shows a disclosure triangle, ahead of its icon; a
        // row without one keeps no room for it, so top-level icons line up
        // with the section headings and the Library rows.
        let expander = gtk::TreeExpander::new();
        expander.set_indent_for_icon(false);
        expander.add_css_class("playlist-sidebar-row");
        expander.set_child(Some(&row));
        list_item.set_child(Some(&expander));

        attach_rename_entry_signals(&entry, &name_stack, &label, list_item, on_rename.clone());
        attach_slow_click_rename(&name_stack, &label, &entry, list_item, slow_click.clone());
        attach_drag_and_drop(
            expander.upcast_ref(),
            list_item,
            on_move.clone(),
            on_tracks_drop.clone(),
            current_indicator.clone(),
        );
        attach_row_context_menu(
            expander.upcast_ref(),
            list_item,
            SidebarRowActions {
                name_stack,
                label,
                entry,
                on_duplicate: on_duplicate.clone(),
                on_delete: on_delete.clone(),
                on_edit_smart_playlist: on_edit_smart_playlist.clone(),
                on_analysis_run: on_analysis_run.clone(),
                on_online_run: on_online_run.clone(),
                analysis_enabled_query: analysis_enabled_query.clone(),
                online_busy_query: online_busy_query.clone(),
                list_player: list_player.clone(),
            },
        );
    });

    factory.connect_bind(move |_factory, list_item| {
        let Some(list_item) = list_item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(expander_widget) = list_item.child() else {
            return;
        };
        let Ok(expander) = expander_widget.downcast::<gtk::TreeExpander>() else {
            return;
        };
        let Some(item_object) = list_item.item() else {
            return;
        };
        let Ok(tree_row) = item_object.downcast::<gtk::TreeListRow>() else {
            return;
        };
        expander.set_list_row(Some(&tree_row));

        let Some(inner_object) = tree_row.item() else {
            return;
        };
        let Some(boxed) = inner_object.downcast_ref::<glib::BoxedAnyObject>() else {
            return;
        };
        let Ok(sidebar_item) = boxed.try_borrow::<PlaylistTreeNode>() else {
            return;
        };
        let playlist_item = sidebar_item.item;
        let label_text = sidebar_item.name.clone();
        let icon_name = playlist_item_icon(sidebar_item.item);
        drop(sidebar_item);

        let Some(row_widget) = expander.child() else {
            return;
        };
        let Ok(row) = row_widget.downcast::<LeadingIcon>() else {
            return;
        };
        let Some(content) = row.child() else {
            return;
        };
        let Some(name_stack) = content.first_child().and_downcast::<gtk::Stack>() else {
            return;
        };
        let Some(count) = content.last_child().and_downcast::<gtk::Label>() else {
            return;
        };
        counts.bind(playlist_item, &count);
        let Some(label) = name_stack
            .child_by_name("label")
            .and_then(|child| child.downcast::<gtk::Label>().ok())
        else {
            return;
        };
        let Some(entry) = name_stack
            .child_by_name("entry")
            .and_then(|child| child.downcast::<gtk::Entry>().ok())
        else {
            return;
        };

        row.set_icon_name(icon_name);
        label.set_text(&label_text);
        entry.set_text(&label_text);
        name_stack.set_visible_child_name("label");

        // If a caller armed `arm_pending_rename` for this item, immediately
        // enter rename mode now that the row is bound and its widgets exist.
        let should_rename = {
            let mut pending = pending_rename.borrow_mut();
            if pending.as_ref() == Some(&playlist_item) {
                *pending = None;
                true
            } else {
                false
            }
        };
        if should_rename {
            begin_rename(&name_stack, &label, &entry);
        }
    });

    factory
}

/// Assembles the horizontal split between the sidebar and the main
/// content column. The Paned is the single layout authority for the
/// sidebar's width: drag-resize stays clamped between
/// [`SIDEBAR_MIN_WIDTH`] and [`SIDEBAR_MAX_WIDTH`], and the
/// collapse-toggle animation operates by tweening the Paned's
/// position rather than by hiding the sidebar widget.
pub(crate) fn build_content_area(
    sidebar: &gtk::ScrolledWindow,
    main_content: &impl IsA<gtk::Widget>,
) -> gtk::Paned {
    let content_area = gtk::Paned::new(gtk::Orientation::Horizontal);
    content_area.add_css_class("sidebar-split");
    content_area.set_hexpand(true);
    content_area.set_vexpand(true);
    content_area.set_wide_handle(false);
    content_area.set_resize_start_child(false);
    content_area.set_shrink_start_child(true);
    content_area.set_resize_end_child(true);
    content_area.set_shrink_end_child(false);
    content_area.set_start_child(Some(sidebar));
    content_area.set_end_child(Some(main_content));
    content_area.set_position(SIDEBAR_DEFAULT_WIDTH);
    content_area.connect_position_notify(clamp_sidebar_width);
    content_area
}

/// Clamps a user drag-resize back into the [`SIDEBAR_MIN_WIDTH`] /
/// [`SIDEBAR_MAX_WIDTH`] band. Position `0` is treated as the
/// collapsed state and is allowed through — the collapse-toggle
/// animation drives the Paned through zero on its way to collapsed,
/// and clamping that to MIN_WIDTH would visibly snap the sidebar back
/// open mid-animation.
fn clamp_sidebar_width(content_area: &gtk::Paned) {
    let current_width = content_area.position();
    if current_width == 0 {
        return;
    }
    let clamped_width = current_width.clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
    if clamped_width != current_width {
        content_area.set_position(clamped_width);
    }
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, rc::Rc};

    use gtk::prelude::*;
    use gtk::{gio, glib};
    use sustain_app_runtime::{ApplicationRuntime, PlaylistId, PlaylistItem};

    use super::{
        PlaylistSidebar, RowActivation, SidebarDeviceEntry, SidebarSelection, build_row_factory,
        build_standalone_sidebar_row, build_standalone_sidebar_row_parts, connect_row_activation,
        lands_on_button, sidebar_eject_button,
    };
    use sustain_app_runtime::{
        ConnectedDevice, DeviceKind, DeviceTarget, PlaylistTreeNode, RawTocTrack, SyncDeviceId,
        TocSnapshot,
    };

    #[test]
    fn a_standalone_row_activates_on_enter_once_focused() {
        crate::test_support::with_gtk(|| {
            let row = build_standalone_sidebar_row("Statistics", "sustain-statistics-symbolic");
            let activated = Rc::new(RefCell::new(Vec::new()));
            let activations = activated.clone();
            connect_row_activation(&row, move |_, activation| {
                activations.borrow_mut().push(activation);
            });
            assert!(row.is_focusable(), "a keyboard user can reach it");

            let controllers = row.observe_controllers();
            let keys = (0..controllers.n_items())
                .find_map(|index| {
                    controllers
                        .item(index)
                        .and_downcast::<gtk::ShortcutController>()
                })
                .expect("the row handles keys");
            let shortcut = keys
                .item(0)
                .and_downcast::<gtk::Shortcut>()
                .expect("an activation shortcut");
            let trigger = shortcut.trigger().expect("a trigger");
            assert!(
                trigger.to_str().contains("Return"),
                "Enter activates it, not {}",
                trigger.to_str()
            );
            let activated_by_key = shortcut.action().expect("an action").activate(
                gtk::ShortcutActionFlags::empty(),
                &row,
                None,
            );

            assert!(activated_by_key);
            assert_eq!(
                *activated.borrow(),
                [RowActivation::OpenAndPlay],
                "as a double-click does"
            );
        });
    }

    #[test]
    fn activating_a_playlist_row_opens_it_then_plays_it() {
        crate::test_support::with_gtk(|| {
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            runtime
                .borrow_mut()
                .handle_command(sustain_app_runtime::ApplicationCommand::CreatePlaylist {
                    name: "Mix".to_owned(),
                    parent_folder_id: None,
                })
                .expect("create the playlist");
            let sidebar = PlaylistSidebar::new(runtime, false);
            let events = Rc::new(RefCell::new(Vec::new()));
            sidebar.set_selection_changed(Rc::new({
                let events = events.clone();
                move |selection| events.borrow_mut().push(format!("open {selection:?}"))
            }));
            sidebar.set_open_and_play_callback(Rc::new({
                let events = events.clone();
                move || events.borrow_mut().push("play".to_owned())
            }));
            // Installing the callback reports the current selection.
            events.borrow_mut().clear();
            let playlist = PlaylistItem::Playlist(PlaylistId::new(1).expect("positive id"));
            let position =
                super::model::row_position(&sidebar.selection, playlist).expect("a row shows it");

            sidebar
                .list_view
                .emit_by_name::<()>("activate", &[&position]);

            assert_eq!(
                *events.borrow(),
                [
                    format!("open {:?}", Some(SidebarSelection::Item(playlist))),
                    "play".to_owned()
                ]
            );
        });
    }

    /// Delete on the selected playlist asks to delete it, as its menu's
    /// Delete does; with a modifier it is left to others.
    #[test]
    fn delete_on_a_playlist_asks_to_delete_it() {
        use gtk::{gdk, glib, glib::translate::IntoGlib};
        crate::test_support::with_gtk(|| {
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            runtime
                .borrow_mut()
                .handle_command(sustain_app_runtime::ApplicationCommand::CreatePlaylist {
                    name: "Mix".to_owned(),
                    parent_folder_id: None,
                })
                .expect("create the playlist");
            let sidebar = PlaylistSidebar::new(runtime, false);
            let window = gtk::Window::new();
            window.set_child(Some(&sidebar.widget()));
            window.present();
            sidebar.select_item(PlaylistItem::Playlist(
                PlaylistId::new(1).expect("positive id"),
            ));
            let controllers = sidebar.list_view.observe_controllers();
            let keys = (0..controllers.n_items())
                .find_map(|index| {
                    controllers
                        .item(index)
                        .and_downcast::<gtk::EventControllerKey>()
                })
                .expect("the list handles keys");
            let press = |modifiers: gdk::ModifierType| {
                keys.emit_by_name::<bool>(
                    "key-pressed",
                    &[&gdk::Key::Delete.into_glib(), &0u32, &modifiers],
                )
            };
            let other_windows = || {
                gtk::Window::list_toplevels()
                    .into_iter()
                    .filter(|toplevel| *toplevel != window)
                    .count()
            };
            let before = other_windows();

            assert!(
                !press(gdk::ModifierType::SHIFT_MASK),
                "Shift+Delete is not it"
            );
            assert!(press(gdk::ModifierType::empty()), "Delete is handled");
            let context = glib::MainContext::default();
            while context.iteration(false) {}

            assert_eq!(other_windows(), before + 1, "the confirmation is shown");
            for toplevel in gtk::Window::list_toplevels() {
                if let Ok(toplevel) = toplevel.downcast::<gtk::Window>() {
                    toplevel.destroy();
                }
            }
        });
    }

    /// The menu of the Music row plays what the row lists, as a
    /// double-click does, or shuffles the whole library (#454).
    #[test]
    fn the_music_row_menu_plays_and_shuffles() {
        crate::test_support::with_gtk(|| {
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            let sidebar = PlaylistSidebar::new(runtime, false);
            let events = Rc::new(RefCell::new(Vec::new()));
            sidebar.set_selection_changed(Rc::new({
                let events = events.clone();
                move |selection| events.borrow_mut().push(format!("open {selection:?}"))
            }));
            sidebar.set_open_and_play_callback(Rc::new({
                let events = events.clone();
                move || events.borrow_mut().push("play".to_owned())
            }));
            sidebar.set_shuffle_library_callback(Rc::new({
                let events = events.clone();
                move || events.borrow_mut().push("shuffle".to_owned())
            }));
            events.borrow_mut().clear();
            let window = gtk::Window::new();
            window.set_child(Some(&sidebar.widget()));
            window.present();
            let row = sidebar.library_rows.music.clone();

            let controllers = row.observe_controllers();
            let menu_key = (0..controllers.n_items())
                .filter_map(|index| {
                    controllers
                        .item(index)
                        .and_downcast::<gtk::ShortcutController>()
                })
                .filter_map(|keys| keys.item(0).and_downcast::<gtk::Shortcut>())
                .find(|shortcut| {
                    shortcut
                        .trigger()
                        .is_some_and(|trigger| trigger.to_str().contains("Menu"))
                })
                .and_then(|shortcut| shortcut.action())
                .expect("the row opens a menu from the keyboard");
            assert!(menu_key.activate(gtk::ShortcutActionFlags::empty(), &row, None));

            for action in ["library-row.shuffle", "library-row.play"] {
                row.activate_action(action, None)
                    .expect("the menu offers the action");
            }

            assert_eq!(
                *events.borrow(),
                [
                    "shuffle".to_owned(),
                    format!("open {:?}", Some(SidebarSelection::Music)),
                    "play".to_owned()
                ]
            );
            assert!(
                sidebar
                    .library_rows
                    .statistics
                    .activate_action("library-row.play", None)
                    .is_err(),
                "a row that lists no tracks has no such menu"
            );
            window.destroy();
        });
    }

    /// The folders a session left folded open folded at the next launch;
    /// the others open expanded.
    #[test]
    fn a_folded_folder_is_reported_and_restored() {
        crate::test_support::with_gtk(|| {
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            for name in ["Folded", "Open"] {
                runtime
                    .borrow_mut()
                    .handle_command(
                        sustain_app_runtime::ApplicationCommand::CreatePlaylistFolder {
                            name: name.to_owned(),
                            parent_folder_id: None,
                        },
                    )
                    .expect("create the folder");
            }
            let folded = runtime
                .borrow()
                .playlist_folders()
                .iter()
                .find(|folder| folder.name == "Folded")
                .expect("the folder exists")
                .id;
            let sidebar = PlaylistSidebar::new(runtime.clone(), false);
            assert!(sidebar.collapsed_playlist_folders().is_empty());

            sidebar.collapse_playlist_folders(&[folded]);

            assert_eq!(sidebar.collapsed_playlist_folders(), [folded]);
            let relaunched = PlaylistSidebar::new(runtime, false);
            relaunched.collapse_playlist_folders(&sidebar.collapsed_playlist_folders());
            assert_eq!(relaunched.collapsed_playlist_folders(), [folded]);
        });
    }

    /// A new playlist or folder opens on its name even with the Playlists
    /// section folded: the section unfolds to show it.
    #[test]
    fn a_rename_armed_in_a_folded_section_unfolds_it() {
        crate::test_support::with_gtk(|| {
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            let sidebar = PlaylistSidebar::new(runtime.clone(), true);
            runtime
                .borrow_mut()
                .handle_command(sustain_app_runtime::ApplicationCommand::CreatePlaylist {
                    name: "Mix".to_owned(),
                    parent_folder_id: None,
                })
                .expect("create the playlist");

            sidebar.arm_pending_rename(PlaylistItem::Playlist(
                PlaylistId::new(1).expect("positive id"),
            ));
            sidebar.refresh();

            assert!(!sidebar.playlists_section_collapsed());
            assert!(sidebar.list_view.is_visible());
        });
    }

    #[test]
    fn a_new_playlist_enters_rename_with_the_whole_name_selected() {
        crate::test_support::with_gtk(|| {
            let runtime = crate::test_support::runtime_with_tracks(Vec::new());
            let sidebar = PlaylistSidebar::new(runtime.clone(), false);
            let window = gtk::Window::new();
            window.set_default_size(250, 300);
            window.set_child(Some(&sidebar.widget()));
            window.present();
            let context = glib::MainContext::default();
            while context.iteration(false) {}
            runtime
                .borrow_mut()
                .handle_command(sustain_app_runtime::ApplicationCommand::CreatePlaylist {
                    name: "Mix".into(),
                    parent_folder_id: None,
                })
                .expect("create");
            sidebar.arm_pending_rename(PlaylistItem::Playlist(PlaylistId::new(1).expect("id")));
            sidebar.refresh();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            let focused = loop {
                context.iteration(false);
                if let Some(entry) = gtk::prelude::GtkWindowExt::focus(&window)
                    .and_then(|w| w.ancestor(gtk::Entry::static_type()))
                    .and_downcast::<gtk::Entry>()
                    && entry.selection_bounds() == Some((0, 3))
                {
                    break Some(entry);
                }
                if std::time::Instant::now() >= deadline {
                    break None;
                }
            };
            window.destroy();
            assert_eq!(
                focused.expect("focused entry with selected name").text(),
                "Mix"
            );
        });
    }
    #[test]
    fn the_eject_button_ejects_from_the_keyboard() {
        crate::test_support::with_gtk(|| {
            let ejected = Rc::new(std::cell::Cell::new(0));
            let counter = ejected.clone();
            let eject = sidebar_eject_button(move || counter.set(counter.get() + 1));
            // A button activates only once realized.
            let window = gtk::Window::new();
            window.set_child(Some(&eject));
            window.present();

            // What Enter on the focused button does: the button
            // shows itself pressed for a moment, then clicks.
            eject.activate();
            let context = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while ejected.get() == 0 && std::time::Instant::now() < deadline {
                context.iteration(false);
                std::thread::sleep(std::time::Duration::from_millis(1));
            }

            assert_eq!(ejected.get(), 1);
            window.destroy();
        });
    }

    /// A press on a row's Eject button is left to the button, which acts
    /// on release; a press anywhere else in the row opens it.
    #[test]
    fn a_press_on_the_eject_button_is_the_button_s() {
        crate::test_support::with_gtk(|| {
            let parts = build_standalone_sidebar_row_parts("iPod", "multimedia-player-symbolic");
            let eject = sidebar_eject_button(|| {});
            parts.content.append(&eject);
            let window = gtk::Window::new();
            window.set_default_size(240, 40);
            window.set_child(Some(&parts.row));
            window.present();
            let context = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while eject.width() == 0 && std::time::Instant::now() < deadline {
                context.iteration(false);
            }
            let row = parts.row.upcast_ref::<gtk::Widget>();
            let centre = |widget: &gtk::Widget| {
                let bounds = widget.compute_bounds(row).expect("bounds in the row");
                (
                    f64::from(bounds.x() + bounds.width() / 2.0),
                    f64::from(bounds.y() + bounds.height() / 2.0),
                )
            };

            let (x, y) = centre(eject.upcast_ref());
            assert!(lands_on_button(row, x, y));
            assert!(!lands_on_button(row, 2.0, y));
            window.destroy();
        });
    }

    /// A playlist's count stays at the right end of its row however wide
    /// the sidebar is, rather than following the end of the name.
    #[test]
    fn playlist_count_sits_at_the_right_end_of_a_wide_row() {
        crate::test_support::with_gtk(|| {
            let factory = build_row_factory(
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                super::SidebarCounts::new(
                    crate::test_support::runtime_with_tracks(Vec::new()),
                    true,
                ),
            );
            let store = gio::ListStore::new::<glib::BoxedAnyObject>();
            store.append(&glib::BoxedAnyObject::new(PlaylistTreeNode {
                name: "Short".to_owned(),
                item: PlaylistItem::Playlist(PlaylistId::new(1).expect("positive id")),
            }));
            let tree = gtk::TreeListModel::new(store, false, false, |_| None);
            let list_view =
                gtk::ListView::new(Some(gtk::NoSelection::new(Some(tree))), Some(factory));
            let window = gtk::Window::new();
            window.set_default_size(600, 200);
            window.set_child(Some(&list_view));
            window.present();
            drain_main_context();

            let expander = list_view
                .first_child()
                .and_then(|item| item.first_child())
                .and_downcast::<gtk::TreeExpander>()
                .expect("the row's expander");
            let row = expander.child().expect("the row");
            let count = row
                .first_child()
                .and_then(|content| content.last_child())
                .expect("the count label");
            let right_end = |widget: &gtk::Widget| {
                let bounds = widget.compute_bounds(&expander).expect("bounds");
                bounds.x() + bounds.width()
            };
            assert!(
                row.width() > 400,
                "the row spans the sidebar, not just its name"
            );
            assert_eq!(right_end(&count), right_end(&row));
            window.destroy();
        });
    }

    /// A row's widgets must go with the row. The rename entry, the drag
    /// source, the drop target, and the context-menu gesture are wired
    /// once per row and none of them may hold the row or its list item,
    /// or every row the sidebar drops stays alive behind it.
    #[test]
    fn widgets_of_rows_that_leave_the_sidebar_are_released() {
        crate::test_support::with_gtk(|| {
            let factory = build_row_factory(
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                Default::default(),
                super::SidebarCounts::new(
                    crate::test_support::runtime_with_tracks(Vec::new()),
                    true,
                ),
            );
            let store = gio::ListStore::new::<glib::BoxedAnyObject>();
            for id in 1..=300 {
                store.append(&glib::BoxedAnyObject::new(PlaylistTreeNode {
                    name: format!("Playlist {id}"),
                    item: PlaylistItem::Playlist(PlaylistId::new(id).expect("positive id")),
                }));
            }
            let tree = gtk::TreeListModel::new(store.clone(), false, false, |_| None);
            let list_view =
                gtk::ListView::new(Some(gtk::NoSelection::new(Some(tree))), Some(factory));
            let scrolled = gtk::ScrolledWindow::new();
            scrolled.set_child(Some(&list_view));
            let window = gtk::Window::new();
            window.set_default_size(200, 300);
            window.set_child(Some(&scrolled));
            window.present();
            drain_main_context();

            let list_root: &gtk::Widget = list_view.upcast_ref();
            let mut widgets = Vec::new();
            collect_descendants(list_root, &mut widgets);
            assert!(
                widgets.len() > 300,
                "the sidebar built widgets for its visible rows"
            );

            store.splice(1, store.n_items() - 1, &[] as &[glib::Object]);
            drain_main_context();

            let detached_alive = widgets
                .iter()
                .filter_map(glib::WeakRef::upgrade)
                .filter(|widget| !widget.is_ancestor(list_root))
                .count();
            assert_eq!(
                detached_alive, 0,
                "widgets of the rows that left the sidebar must be released"
            );
            window.destroy();
        });
    }

    /// The previous session's selection lands once the library has loaded,
    /// and is what gets persisted until then.
    #[test]
    fn launch_selection_lands_when_applied() {
        crate::test_support::with_gtk(|| {
            let sidebar = test_sidebar();
            let shown = record_selection_changes(&sidebar);
            sidebar.defer_launch_selection(SidebarSelection::Artists);
            assert_eq!(sidebar.current_selection(), Some(SidebarSelection::Music));
            assert_eq!(
                sidebar.persisted_selection(),
                Some(SidebarSelection::Artists)
            );

            sidebar.apply_launch_selection();

            assert_eq!(sidebar.current_selection(), Some(SidebarSelection::Artists));
            assert_eq!(*shown.borrow(), [Some(SidebarSelection::Artists)]);
        });
    }

    /// A view the user opens while the library loads is not overridden by
    /// the previous session's selection when the load ends.
    #[test]
    fn navigation_during_the_load_supersedes_the_launch_selection() {
        crate::test_support::with_gtk(|| {
            let library_row = test_sidebar();
            library_row.defer_launch_selection(SidebarSelection::Artists);
            library_row.select_statistics();
            library_row.apply_launch_selection();
            assert_eq!(
                library_row.current_selection(),
                Some(SidebarSelection::Statistics)
            );
            assert_eq!(
                library_row.persisted_selection(),
                Some(SidebarSelection::Statistics)
            );

            let transient = test_sidebar();
            transient.defer_launch_selection(SidebarSelection::Artists);
            transient.activate_transient_view(
                super::TransientSubject::Duplicates,
                gtk::Box::new(gtk::Orientation::Vertical, 0).upcast_ref(),
            );
            let shown = record_selection_changes(&transient);
            transient.apply_launch_selection();
            assert!(shown.borrow().is_empty(), "the transient view stays shown");
            assert_eq!(
                transient.persisted_selection(),
                Some(SidebarSelection::Music)
            );
        });
    }

    /// A device plugged in while Duplicates is shown neither forgets the
    /// view to restore at launch nor strands Duplicates' highlight.
    #[test]
    fn a_devices_rebuild_keeps_the_shown_transient_view() {
        crate::test_support::with_gtk(|| {
            let sidebar = test_sidebar();
            sidebar.select_artists();
            sidebar.activate_transient_view(
                super::TransientSubject::Duplicates,
                sidebar.duplicates_row.upcast_ref(),
            );

            sidebar.set_devices(&[SidebarDeviceEntry::AudioCd(disc("/dev/sr0", "disc"))]);

            assert_eq!(
                sidebar.persisted_selection(),
                Some(SidebarSelection::Artists)
            );
            // What leaving the view for a library row or playlist does.
            sidebar.clear_transient_highlight();
            assert!(
                !sidebar.duplicates_row.has_css_class("selected"),
                "leaving Duplicates clears its highlight"
            );
        });
    }

    /// The shown device's highlight follows it onto the row a rebuild
    /// makes for it.
    #[test]
    fn a_devices_rebuild_keeps_the_shown_device_highlighted() {
        crate::test_support::with_gtk(|| {
            let sidebar = test_sidebar();
            let shown = disc("/dev/sr0", "disc");
            let entries = [SidebarDeviceEntry::AudioCd(shown.clone())];
            sidebar.set_devices(&entries);
            let row = sidebar.devices_body.first_child().expect("the disc's row");
            sidebar.activate_transient_view(
                super::TransientSubject::Device(super::DeviceRowSubject::Disc(shown.identity())),
                &row,
            );

            sidebar.set_devices(&entries);

            let rebuilt = sidebar
                .devices_body
                .first_child()
                .expect("the disc's new row");
            assert_ne!(rebuilt, row);
            assert!(rebuilt.has_css_class("selected"));
            sidebar.clear_transient_highlight();
            assert!(!rebuilt.has_css_class("selected"));
        });
    }

    /// Only the row of the disc being ripped shows the rip badge, with
    /// two drives too, and a rebuild of the Devices rows mid-rip keeps it
    /// on that disc.
    #[test]
    fn only_the_disc_being_ripped_shows_the_rip_badge() {
        crate::test_support::with_gtk(|| {
            let sidebar = test_sidebar();
            let first = disc("/dev/sr0", "first");
            let second = disc("/dev/sr1", "second");
            let discs = [
                SidebarDeviceEntry::AudioCd(first.clone()),
                SidebarDeviceEntry::AudioCd(second.clone()),
            ];
            sidebar.set_devices(&discs);
            assert_eq!(transfer_badges_shown(&sidebar), [false, false]);

            sidebar.show_transfer_badges(Some(&second.identity()), None);
            assert_eq!(transfer_badges_shown(&sidebar), [false, true]);

            sidebar.show_transfer_badges(None, None);
            assert_eq!(transfer_badges_shown(&sidebar), [false, false]);

            sidebar.show_transfer_badges(Some(&first.identity()), None);
            sidebar.set_devices(&discs);
            assert_eq!(
                transfer_badges_shown(&sidebar),
                [false, false],
                "a rebuild reads the runtime, which rips no disc"
            );

            sidebar.set_devices(&[]);
            assert!(transfer_badges_shown(&sidebar).is_empty());
        });
    }

    /// Rebuilding the Devices rows releases the rows it replaces.
    #[test]
    fn a_device_refresh_releases_the_rows_it_replaces() {
        crate::test_support::with_gtk(|| {
            let sidebar = test_sidebar();
            let discs = [SidebarDeviceEntry::AudioCd(disc("/dev/sr0", "only"))];
            sidebar.set_devices(&discs);
            let replaced = sidebar
                .devices_body
                .first_child()
                .expect("the disc has a row")
                .downgrade();

            sidebar.set_devices(&discs);
            let ctx = glib::MainContext::default();
            while ctx.iteration(false) {}

            assert!(
                replaced.upgrade().is_none(),
                "a replaced device row must not keep itself alive"
            );
        });
    }

    /// The sync badge marks the device being synced, not the disc beside
    /// it, and a rip marks the disc, not the device.
    #[test]
    fn the_device_being_synced_shows_the_transfer_badge() {
        crate::test_support::with_gtk(|| {
            let sidebar = test_sidebar();
            let stick = ConnectedDevice {
                id: SyncDeviceId::new("usb-stick").expect("valid device id"),
                kind: DeviceKind::UsbDrive,
                target: DeviceTarget::Filesystem {
                    mount_path: std::path::PathBuf::from("/media/stick"),
                },
                volume_id: None,
                label: "Stick".to_owned(),
                is_known: true,
                has_marker: true,
            };
            let cd = disc("/dev/sr0", "only");
            sidebar.set_devices(&[
                SidebarDeviceEntry::SyncTarget(stick.clone()),
                SidebarDeviceEntry::AudioCd(cd.clone()),
            ]);
            assert_eq!(transfer_badges_shown(&sidebar), [false, false]);

            sidebar.show_transfer_badges(None, Some(&stick.id));
            assert_eq!(transfer_badges_shown(&sidebar), [true, false]);

            sidebar.show_transfer_badges(Some(&cd.identity()), None);
            assert_eq!(transfer_badges_shown(&sidebar), [false, true]);
        });
    }

    fn disc(device: &str, disc_id: &str) -> TocSnapshot {
        TocSnapshot::from_raw(
            std::path::PathBuf::from(device),
            disc_id.to_owned(),
            String::new(),
            &[RawTocTrack {
                number: 1,
                offset: 150,
                sectors: 13_350,
            }],
        )
    }

    fn transfer_badges_shown(sidebar: &PlaylistSidebar) -> Vec<bool> {
        sidebar
            .transfer_badges
            .borrow()
            .iter()
            .map(|(_subject, badge)| badge.is_visible())
            .collect()
    }

    fn test_sidebar() -> PlaylistSidebar {
        PlaylistSidebar::new(Rc::new(RefCell::new(ApplicationRuntime::new())), false)
    }

    /// The selections the sidebar shows from here on, past the current one
    /// the callback is installed with.
    fn record_selection_changes(
        sidebar: &PlaylistSidebar,
    ) -> Rc<RefCell<Vec<Option<SidebarSelection>>>> {
        let shown = Rc::new(RefCell::new(Vec::new()));
        sidebar.set_selection_changed(Rc::new({
            let shown = shown.clone();
            move |selection| shown.borrow_mut().push(selection)
        }));
        shown.borrow_mut().clear();
        shown
    }

    #[test]
    fn the_music_and_artists_rows_count_the_library_unless_counts_are_turned_off() {
        crate::test_support::with_gtk(|| {
            let runtime = crate::test_support::runtime_with_tracks(
                [(1, "Air", "Blue"), (2, "Air", "Blue"), (3, "Muse", "Red")]
                    .into_iter()
                    .map(|(id, artist, album)| {
                        let mut track = crate::test_support::track(id, &format!("Song {id}"));
                        track.metadata.artist = Some(artist.to_owned());
                        track.metadata.album = Some(album.to_owned());
                        track
                    })
                    .collect(),
            );
            let sidebar = PlaylistSidebar::new(runtime.clone(), false);
            sidebar.request_count_refresh();
            drain_main_context();
            let music = sidebar.counts.music_label().clone();
            let artists = sidebar.counts.artists_label().clone();
            assert_eq!(music.text(), "3");
            assert_eq!(artists.text(), "2");

            let mut ui = runtime.borrow().settings().ui.clone();
            ui.sidebar_show_counts = false;
            sidebar.apply_view_settings(&ui);
            assert!(!music.is_visible());
            assert!(!artists.is_visible());
        });
    }

    fn drain_main_context() {
        let context = glib::MainContext::default();
        for _ in 0..200 {
            if !context.iteration(false) {
                break;
            }
        }
    }

    /// Every widget under `root`, except a `GtkEntry`'s internals: GTK
    /// 4.24 never frees the text widget of a finalized entry, whatever
    /// holds the entry.
    fn collect_descendants(root: &gtk::Widget, widgets: &mut Vec<glib::WeakRef<gtk::Widget>>) {
        let mut child = root.first_child();
        while let Some(widget) = child {
            widgets.push(widget.downgrade());
            if !widget.is::<gtk::Entry>() {
                collect_descendants(&widget, widgets);
            }
            child = widget.next_sibling();
        }
    }
}
