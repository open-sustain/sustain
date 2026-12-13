// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Application-level keyboard shortcuts wired as `gio::Action`s with
//! accelerators registered on the [`gtk::Application`].
//!
//! Routing the shortcuts through actions (rather than a raw
//! [`gtk::EventControllerKey`]) keeps them inspectable from the GTK
//! shortcuts overlay and from GNOME's standard accelerator-override
//! plumbing. Each action's callback inspects the live view state at fire
//! time so a Ctrl+I press always operates on the table the user is
//! currently looking at, with no need to swap action enabled-states on
//! every selection change.
//!
//! Actions that conflict with text editing are disabled while an
//! [`gtk::Editable`] owns focus. That keeps the full shortcut surface in the
//! application action registry without stealing Space, Ctrl+A, Ctrl+L, or
//! Ctrl+Left / Ctrl+Right from text fields.
//!
//! An application accelerator is matched before the focused widget sees
//! the key, so a key that widgets inside a track table also use, such as
//! Delete and Backspace on a rating or an inline edit, is not one: the
//! tables bind those themselves, and [`TABLE_KEYS`] only lists them in
//! the overlay.

use std::{collections::HashSet, rc::Rc};

use gtk::gio;
use gtk::prelude::*;
use sustain_app_runtime::{ApplicationCommand, PlaybackCommand, PlaylistId, PlaylistItem, ViewAs};
use sustain_i18n::{gettext, pgettext};

use super::{
    ALBUMS_VIEW, ARTISTS_VIEW, ArtworkChangedHolder, DUPLICATES_VIEW, HISTORY_VIEW, PLAYLISTS_VIEW,
    PlaybackChangedCallback, SONGS_VIEW, SharedRuntime,
    albums::AlbumsView,
    artists::ArtistsView,
    artwork_loader::ArtworkLoader,
    command_controller::SharedCommandController,
    content_stack::ContentStack,
    duplicates::DuplicatesView,
    history::HistoryView,
    main_window::{SHOW_SIDEBAR_ACTION, SidebarCollapseController},
    mini_player::MiniPlayer,
    playlists_page::PlaylistsPage,
    preferences::{TAB_ABOUT, TAB_LIBRARY, settings_menu_item},
    sidebar::PlaylistSidebar,
    sidebar_context::{
        new_playlist_default_name, new_smart_playlist_default_name, unique_default_name,
    },
    smart_playlist_editor::{SmartPlaylistEditorMode, open_smart_playlist_editor},
    titlebar::{Titlebar, VolumeStep},
    track_context::{TrackActionInvocation, TrackContextInvocationState},
    track_context_ops::{GetInfoCallbackContext, get_info_callback, show_in_folder_callback},
    track_table::TrackTable,
    view_as::{self, ViewAsChoice},
};

pub(crate) struct GlobalShortcutContext {
    pub(crate) app: gtk::Application,
    pub(crate) window: gtk::ApplicationWindow,
    pub(crate) command_controller: SharedCommandController,
    pub(crate) runtime: SharedRuntime,
    pub(crate) sidebar: PlaylistSidebar,
    pub(crate) view_as: ViewAsChoice,
    pub(crate) sidebar_collapse: SidebarCollapseController,
    pub(crate) titlebar: Titlebar,
    pub(crate) mini_player: MiniPlayer,
    pub(crate) songs_table: TrackTable,
    pub(crate) playlists_page: PlaylistsPage,
    pub(crate) duplicates_view: DuplicatesView,
    pub(crate) history_view: HistoryView,
    pub(crate) albums_view: AlbumsView,
    pub(crate) artists_view: ArtistsView,
    pub(crate) content_stack: ContentStack,
    pub(crate) toggle_or_start_playback: Rc<dyn Fn()>,
    pub(crate) shuffle_play: Rc<dyn Fn()>,
    pub(crate) playback_changed: PlaybackChangedCallback,
    pub(crate) artwork_changed_holder: ArtworkChangedHolder,
    pub(crate) artwork_loader: ArtworkLoader,
    pub(crate) track_context_invocation: TrackContextInvocationState,
}

pub(crate) fn install_global_shortcuts(context: GlobalShortcutContext) {
    let mut focus_aware_actions = Vec::new();

    install_new_playlist(&context);
    install_new_smart_playlist(&context);
    install_focus_search(&context);
    install_get_info(&context);
    install_show_in_folder(&context);
    install_play_pause(&context, &mut focus_aware_actions);
    install_previous_track(&context, &mut focus_aware_actions);
    install_next_track(&context, &mut focus_aware_actions);
    install_shuffle_play(&context, &mut focus_aware_actions);
    install_playback_option_cycles(&context);
    install_volume_steps(&context);
    install_jump_to_current_track(&context, &mut focus_aware_actions);
    install_select_all(&context, &mut focus_aware_actions);
    install_select_none(&context, &mut focus_aware_actions);
    install_view_shortcuts(&context);
    install_mini_player(&context);
    install_close_window(&context);
    install_quit(&context);
    install_help(&context);
    install_shortcuts_overlay(&context);
    install_focus_aware_action_state(&context.window, focus_aware_actions);
}

#[derive(Clone, Copy)]
struct ShortcutDescription {
    /// The detailed action name, without its `app.` prefix: the name the
    /// accelerator is registered on and the overlay row looks it up by.
    action: &'static str,
    accelerator: &'static str,
    /// The localized title the shortcuts overlay lists it under, looked up
    /// when the overlay is built.
    title: fn() -> String,
}

const fn shortcut(
    action: &'static str,
    accelerator: &'static str,
    title: fn() -> String,
) -> ShortcutDescription {
    ShortcutDescription {
        action,
        accelerator,
        title,
    }
}

const NEW_PLAYLIST: ShortcutDescription =
    shortcut("new-playlist", "<Primary>n", || gettext("New playlist"));
const NEW_SMART_PLAYLIST: ShortcutDescription =
    shortcut("new-smart-playlist", "<Primary><Alt>n", || {
        gettext("New smart playlist")
    });
const FOCUS_SEARCH: ShortcutDescription =
    shortcut("focus-search", "<Primary>f", || gettext("Focus search bar"));
const GET_INFO: ShortcutDescription = shortcut("get-info", "<Primary>i", || gettext("Song Info"));
const SHOW_IN_FOLDER: ShortcutDescription = shortcut("show-in-folder", "<Primary>r", || {
    gettext("Reveal selected track in Files")
});
const PLAY_PAUSE: ShortcutDescription = shortcut("play-pause", "space", || gettext("Play / pause"));
const PREVIOUS_TRACK: ShortcutDescription = shortcut("previous-track", "<Primary>Left", || {
    gettext("Previous track")
});
const NEXT_TRACK: ShortcutDescription =
    shortcut("next-track", "<Primary>Right", || gettext("Next track"));
const SHUFFLE_PLAY: ShortcutDescription =
    shortcut("shuffle-play", "<Primary>space", || gettext("Shuffle play"));
const CYCLE_SHUFFLE: ShortcutDescription = shortcut("cycle-shuffle", "<Primary><Shift>s", || {
    gettext("Change the shuffle mode")
});
const CYCLE_REPEAT: ShortcutDescription = shortcut("cycle-repeat", "<Primary><Shift>r", || {
    gettext("Change the repeat mode")
});
const VOLUME_UP: ShortcutDescription =
    shortcut("volume-up", "<Primary>Up", || gettext("Volume up"));
const VOLUME_DOWN: ShortcutDescription =
    shortcut("volume-down", "<Primary>Down", || gettext("Volume down"));
const JUMP_TO_CURRENT_TRACK: ShortcutDescription =
    shortcut("jump-to-current-track", "<Primary>l", || {
        gettext("Jump to currently playing track")
    });
const SELECT_ALL: ShortcutDescription =
    shortcut("select-all", "<Primary>a", || gettext("Select all tracks"));
const SELECT_NONE: ShortcutDescription = shortcut("select-none", "<Primary><Shift>a", || {
    gettext("Select none")
});
const SHOW_MUSIC_AS_LIST: ShortcutDescription =
    shortcut("show-music-as-list", "<Primary>1", || {
        gettext("Music as a list")
    });
const SHOW_MUSIC_AS_ALBUMS: ShortcutDescription =
    shortcut("show-music-as-albums", "<Primary>2", || {
        gettext("Music as albums")
    });
const SHOW_ARTISTS: ShortcutDescription =
    shortcut("show-artists", "<Primary>3", || gettext("Artists"));
const TOGGLE_SIDEBAR: ShortcutDescription =
    shortcut(SHOW_SIDEBAR_ACTION, "<Primary><Shift>l", || {
        gettext("Show or hide the sidebar")
    });
const MINI_PLAYER: ShortcutDescription = shortcut("mini-player", "<Primary><Shift>m", || {
    gettext("Mini player")
});
const CLOSE_WINDOW: ShortcutDescription =
    shortcut("close-window", "<Primary>w", || gettext("Close window"));
const QUIT: ShortcutDescription = shortcut("quit", "<Primary>q", || gettext("Quit Sustain"));
const HELP: ShortcutDescription = shortcut("help", "F1", || gettext("Help"));
const SHOW_SHORTCUTS: ShortcutDescription = shortcut("show-shortcuts", "<Primary>question", || {
    gettext("Keyboard shortcuts")
});
/// Opens Settings on its Library tab, the action's string target.
const PREFERENCES: ShortcutDescription = shortcut("preferences::library", "<Primary>comma", || {
    gettext("Settings")
});

const PLAYBACK_SHORTCUTS: &[ShortcutDescription] = &[
    PLAY_PAUSE,
    PREVIOUS_TRACK,
    NEXT_TRACK,
    SHUFFLE_PLAY,
    CYCLE_SHUFFLE,
    CYCLE_REPEAT,
    VOLUME_UP,
    VOLUME_DOWN,
    JUMP_TO_CURRENT_TRACK,
];
const LIBRARY_SHORTCUTS: &[ShortcutDescription] = &[
    NEW_PLAYLIST,
    NEW_SMART_PLAYLIST,
    FOCUS_SEARCH,
    SELECT_ALL,
    SELECT_NONE,
    GET_INFO,
    SHOW_IN_FOLDER,
];
const VIEW_SHORTCUTS: &[ShortcutDescription] = &[
    SHOW_MUSIC_AS_LIST,
    SHOW_MUSIC_AS_ALBUMS,
    SHOW_ARTISTS,
    TOGGLE_SIDEBAR,
    MINI_PLAYER,
];

/// A key the track tables bind themselves (see
/// [`crate::track_table`]), listed in the overlay with the library
/// shortcuts.
struct TableKeyDescription {
    accelerator: &'static str,
    title: fn() -> String,
}

const TABLE_KEYS: &[TableKeyDescription] = &[
    TableKeyDescription {
        accelerator: "Delete",
        title: || gettext("Move to Trash"),
    },
    TableKeyDescription {
        accelerator: "BackSpace",
        title: || gettext("Remove from the playlist, or from the library"),
    },
];
const APPLICATION_SHORTCUTS: &[ShortcutDescription] =
    &[PREFERENCES, HELP, SHOW_SHORTCUTS, CLOSE_WINDOW, QUIT];

fn install_new_playlist(context: &GlobalShortcutContext) {
    if context.app.lookup_action(NEW_PLAYLIST.action).is_some() {
        return;
    }
    let action = gio::SimpleAction::new(NEW_PLAYLIST.action, None);
    let command_controller = context.command_controller.clone();
    let runtime = context.runtime.clone();
    let sidebar = context.sidebar.clone();
    let sidebar_collapse = context.sidebar_collapse.clone();
    action.connect_activate(move |_action, _parameter| {
        // The just-created playlist row needs to be visible for its
        // armed inline rename to receive visible keystrokes.
        sidebar_collapse.expand_if_collapsed();
        create_new_playlist(&command_controller, &runtime, &sidebar);
    });
    register_action(&context.app, NEW_PLAYLIST, &action);
}

fn install_new_smart_playlist(context: &GlobalShortcutContext) {
    if context
        .app
        .lookup_action(NEW_SMART_PLAYLIST.action)
        .is_some()
    {
        return;
    }
    let action = gio::SimpleAction::new(NEW_SMART_PLAYLIST.action, None);
    let parent = context.window.clone();
    let command_controller = context.command_controller.clone();
    let runtime = context.runtime.clone();
    let sidebar = context.sidebar.clone();
    let sidebar_collapse = context.sidebar_collapse.clone();
    action.connect_activate(move |_action, _parameter| {
        sidebar_collapse.expand_if_collapsed();
        open_new_smart_playlist_editor(&parent, command_controller.clone(), &runtime, &sidebar);
    });
    register_action(&context.app, NEW_SMART_PLAYLIST, &action);
}

fn install_focus_search(context: &GlobalShortcutContext) {
    if context.app.lookup_action(FOCUS_SEARCH.action).is_some() {
        return;
    }
    let action = gio::SimpleAction::new(FOCUS_SEARCH.action, None);
    let titlebar = context.titlebar.clone();
    action.connect_activate(move |_action, _parameter| {
        titlebar.focus_search();
    });
    register_action(&context.app, FOCUS_SEARCH, &action);
}

fn install_get_info(context: &GlobalShortcutContext) {
    if context.app.lookup_action(GET_INFO.action).is_some() {
        return;
    }
    let action = gio::SimpleAction::new(GET_INFO.action, None);
    let parent_window = context.window.clone().upcast::<gtk::Window>();
    let callback = get_info_callback(GetInfoCallbackContext {
        parent_window: &parent_window,
        runtime: &context.runtime,
        command_controller: &context.command_controller,
        artwork_changed_holder: &context.artwork_changed_holder,
        playback_changed: context.playback_changed.clone(),
        artwork_loader: &context.artwork_loader,
    });
    let songs_table = context.songs_table.clone();
    let artists_view = context.artists_view.clone();
    let playlists_page = context.playlists_page.clone();
    let duplicates_view = context.duplicates_view.clone();
    let history_view = context.history_view.clone();
    let content_stack = context.content_stack.clone();
    let track_context_invocation = context.track_context_invocation.clone();
    action.connect_activate(move |_action, _parameter| {
        let invocation = track_context_invocation.current().unwrap_or_else(|| {
            TrackActionInvocation::for_selection(
                current_view_selection(
                    &content_stack,
                    &songs_table,
                    &artists_view,
                    &playlists_page,
                    &duplicates_view,
                    &history_view,
                ),
                current_view_order(
                    &content_stack,
                    &songs_table,
                    &artists_view,
                    &playlists_page,
                    &duplicates_view,
                    &history_view,
                ),
            )
        });
        if invocation.selected_track_ids.is_empty() {
            return;
        }
        callback(invocation);
    });
    register_action(&context.app, GET_INFO, &action);
}

fn install_show_in_folder(context: &GlobalShortcutContext) {
    if context.app.lookup_action(SHOW_IN_FOLDER.action).is_some() {
        return;
    }
    let action = gio::SimpleAction::new(SHOW_IN_FOLDER.action, None);
    let callback = show_in_folder_callback(
        &context.runtime,
        &context.window.clone().upcast::<gtk::Window>(),
    );
    let songs_table = context.songs_table.clone();
    let artists_view = context.artists_view.clone();
    let playlists_page = context.playlists_page.clone();
    let duplicates_view = context.duplicates_view.clone();
    let history_view = context.history_view.clone();
    let content_stack = context.content_stack.clone();
    let track_context_invocation = context.track_context_invocation.clone();
    action.connect_activate(move |_action, _parameter| {
        let invocation = track_context_invocation.current().unwrap_or_else(|| {
            TrackActionInvocation::for_selection(
                current_view_selection(
                    &content_stack,
                    &songs_table,
                    &artists_view,
                    &playlists_page,
                    &duplicates_view,
                    &history_view,
                ),
                Vec::new(),
            )
        });
        if invocation.selected_track_ids.is_empty() {
            return;
        }
        // Multi-row scope: act on the first selected track. Opening one
        // file-manager window per track on a large selection would be
        // hostile; cross-folder selections still resolve to a single,
        // predictable parent directory.
        callback(invocation);
    });
    register_action(&context.app, SHOW_IN_FOLDER, &action);
}

fn install_play_pause(
    context: &GlobalShortcutContext,
    focus_aware_actions: &mut Vec<gio::SimpleAction>,
) {
    let toggle_or_start_playback = context.toggle_or_start_playback.clone();
    install_focus_aware_action(
        &context.app,
        PLAY_PAUSE,
        move || toggle_or_start_playback(),
        focus_aware_actions,
    );
}

fn install_previous_track(
    context: &GlobalShortcutContext,
    focus_aware_actions: &mut Vec<gio::SimpleAction>,
) {
    let command_controller = context.command_controller.clone();
    let playback_changed = context.playback_changed.clone();
    install_focus_aware_action(
        &context.app,
        PREVIOUS_TRACK,
        move || {
            dispatch_transport(
                &command_controller,
                &playback_changed,
                PlaybackCommand::PlayPreviousTrack,
            );
        },
        focus_aware_actions,
    );
}

fn install_next_track(
    context: &GlobalShortcutContext,
    focus_aware_actions: &mut Vec<gio::SimpleAction>,
) {
    let command_controller = context.command_controller.clone();
    let playback_changed = context.playback_changed.clone();
    install_focus_aware_action(
        &context.app,
        NEXT_TRACK,
        move || {
            // Match the top-bar Next button: a user-requested advance is a
            // skip, unlike end-of-stream auto-advance.
            dispatch_transport(
                &command_controller,
                &playback_changed,
                PlaybackCommand::SkipCurrentTrack,
            );
        },
        focus_aware_actions,
    );
}

/// Yields to text entries like Space does: Ctrl+Space is also the key
/// input methods are switched with.
fn install_shuffle_play(
    context: &GlobalShortcutContext,
    focus_aware_actions: &mut Vec<gio::SimpleAction>,
) {
    let shuffle_play = context.shuffle_play.clone();
    install_focus_aware_action(
        &context.app,
        SHUFFLE_PLAY,
        move || shuffle_play(),
        focus_aware_actions,
    );
}

/// The shortcuts of the Shuffle and Repeat controls in Now Playing: each
/// press moves to the mode the next click on the control would.
fn install_playback_option_cycles(context: &GlobalShortcutContext) {
    for (shortcut, command) in [
        (CYCLE_SHUFFLE, PlaybackCommand::CycleShuffleMode),
        (CYCLE_REPEAT, PlaybackCommand::CycleRepeatMode),
    ] {
        let command_controller = context.command_controller.clone();
        let playback_changed = context.playback_changed.clone();
        install_action(&context.app, shortcut, move || {
            dispatch_transport(&command_controller, &playback_changed, command.clone());
        });
    }
}

fn install_volume_steps(context: &GlobalShortcutContext) {
    for (shortcut, step) in [(VOLUME_UP, VolumeStep::Up), (VOLUME_DOWN, VolumeStep::Down)] {
        let titlebar = context.titlebar.clone();
        install_action(&context.app, shortcut, move || titlebar.step_volume(step));
    }
}

fn dispatch_transport(
    command_controller: &SharedCommandController,
    playback_changed: &PlaybackChangedCallback,
    command: PlaybackCommand,
) {
    if command_controller.dispatch_succeeded(ApplicationCommand::Playback(command)) {
        playback_changed();
    }
}

fn install_jump_to_current_track(
    context: &GlobalShortcutContext,
    focus_aware_actions: &mut Vec<gio::SimpleAction>,
) {
    let runtime = context.runtime.clone();
    let songs_table = context.songs_table.clone();
    let playlists_page = context.playlists_page.clone();
    let albums_view = context.albums_view.clone();
    let artists_view = context.artists_view.clone();
    let content_stack = context.content_stack.clone();
    let sidebar = context.sidebar.clone();
    install_focus_aware_action(
        &context.app,
        JUMP_TO_CURRENT_TRACK,
        move || {
            jump_to_current_track(
                &runtime,
                &songs_table,
                &playlists_page,
                &albums_view,
                &artists_view,
                &content_stack,
                &sidebar,
            );
        },
        focus_aware_actions,
    );
}

fn install_select_all(
    context: &GlobalShortcutContext,
    focus_aware_actions: &mut Vec<gio::SimpleAction>,
) {
    let songs_table = context.songs_table.clone();
    let artists_view = context.artists_view.clone();
    let playlists_page = context.playlists_page.clone();
    let duplicates_view = context.duplicates_view.clone();
    let history_view = context.history_view.clone();
    let content_stack = context.content_stack.clone();
    install_focus_aware_action(
        &context.app,
        SELECT_ALL,
        move || {
            select_all_in_current_view(
                &content_stack,
                &songs_table,
                &artists_view,
                &playlists_page,
                &duplicates_view,
                &history_view,
            );
        },
        focus_aware_actions,
    );
}

fn install_select_none(
    context: &GlobalShortcutContext,
    focus_aware_actions: &mut Vec<gio::SimpleAction>,
) {
    let songs_table = context.songs_table.clone();
    let artists_view = context.artists_view.clone();
    let playlists_page = context.playlists_page.clone();
    let duplicates_view = context.duplicates_view.clone();
    let history_view = context.history_view.clone();
    let content_stack = context.content_stack.clone();
    install_focus_aware_action(
        &context.app,
        SELECT_NONE,
        move || match content_stack.visible_child_name().as_deref() {
            Some(SONGS_VIEW) => songs_table.unselect_all(),
            Some(ARTISTS_VIEW) => {
                if let Some(table) = artists_view.shown_table() {
                    table.unselect_all();
                }
            }
            Some(PLAYLISTS_VIEW) => {
                if let Some(table) = playlists_page.shown_table() {
                    table.unselect_all();
                }
            }
            Some(DUPLICATES_VIEW) => duplicates_view.unselect_all(),
            Some(HISTORY_VIEW) => history_view.unselect_all(),
            _ => {}
        },
        focus_aware_actions,
    );
}

/// Ctrl+1 and 2 open Music as a list and as albums, Ctrl+3 opens
/// Artists, and Ctrl+Shift+L shows or hides the sidebar itself.
fn install_view_shortcuts(context: &GlobalShortcutContext) {
    for (shortcut, shown_as) in [
        (SHOW_MUSIC_AS_LIST, ViewAs::List),
        (SHOW_MUSIC_AS_ALBUMS, ViewAs::Albums),
    ] {
        let view_as = context.view_as.clone();
        let sidebar = context.sidebar.clone();
        install_action(&context.app, shortcut, move || {
            view_as.show_music(shown_as, &sidebar);
        });
    }
    let sidebar = context.sidebar.clone();
    install_action(&context.app, SHOW_ARTISTS, move || {
        // The Artists row is optional: with it hidden there is no Artists
        // view to open.
        if sidebar.shows_artists() {
            sidebar.select_artists();
        }
    });
    // Stateful, so the main menu shows it checked while the sidebar is
    // shown: the controller keeps its state.
    register_action(
        &context.app,
        TOGGLE_SIDEBAR,
        &context.sidebar_collapse.show_action(),
    );
}

fn install_mini_player(context: &GlobalShortcutContext) {
    let mini_player = context.mini_player.clone();
    install_action(&context.app, MINI_PLAYER, move || mini_player.toggle());
}

fn install_close_window(context: &GlobalShortcutContext) {
    let window = context.window.downgrade();
    install_action(&context.app, CLOSE_WINDOW, move || {
        if let Some(window) = window.upgrade() {
            window.close();
        }
    });
}

fn install_quit(context: &GlobalShortcutContext) {
    let app = context.app.downgrade();
    install_action(&context.app, QUIT, move || {
        if let Some(app) = app.upgrade() {
            crate::quit_application(&app);
        }
    });
}

fn install_help(context: &GlobalShortcutContext) {
    let window = context.window.downgrade();
    install_action(&context.app, HELP, move || {
        let window = window.upgrade();
        crate::preferences::open_documentation(window.as_ref().map(|window| window.upcast_ref()));
    });
}

#[allow(deprecated)]
fn install_shortcuts_overlay(context: &GlobalShortcutContext) {
    // GtkShortcutsWindow is the GTK-only shortcuts overlay. GTK 4.18
    // deprecated it in favour of libadwaita's replacement, but Sustain does
    // not depend on libadwaita. Keep this one boundary explicit until the
    // application's toolkit policy changes.
    let overlay = build_shortcuts_overlay(&context.window);
    context.window.set_help_overlay(Some(&overlay));

    let overlay = overlay.downgrade();
    install_action(&context.app, SHOW_SHORTCUTS, move || {
        if let Some(overlay) = overlay.upgrade() {
            overlay.present();
        }
    });
}

#[allow(deprecated)]
fn build_shortcuts_overlay(window: &gtk::ApplicationWindow) -> gtk::ShortcutsWindow {
    let overlay = gtk::ShortcutsWindow::builder()
        .transient_for(window)
        .modal(true)
        .build();
    let section = gtk::ShortcutsSection::builder()
        .section_name("general")
        .title(gettext("Sustain shortcuts"))
        .build();
    for (title, shortcuts, table_keys) in [
        (
            pgettext("shortcuts group", "Playback"),
            PLAYBACK_SHORTCUTS,
            &[][..],
        ),
        (
            pgettext("shortcuts group", "Library"),
            LIBRARY_SHORTCUTS,
            TABLE_KEYS,
        ),
        (pgettext("shortcuts group", "View"), VIEW_SHORTCUTS, &[]),
        (
            pgettext("shortcuts group", "Application"),
            APPLICATION_SHORTCUTS,
            &[],
        ),
    ] {
        let group = gtk::ShortcutsGroup::builder().title(title).build();
        for shortcut in shortcuts {
            group.add_shortcut(
                &gtk::ShortcutsShortcut::builder()
                    .title((shortcut.title)())
                    .accelerator(shortcut.accelerator)
                    .action_name(detailed_action_name(*shortcut))
                    .build(),
            );
        }
        for key in table_keys {
            group.add_shortcut(
                &gtk::ShortcutsShortcut::builder()
                    .title((key.title)())
                    .accelerator(key.accelerator)
                    .build(),
            );
        }
        section.add_group(&group);
    }
    overlay.add_section(&section);
    overlay
}

fn install_action(
    app: &gtk::Application,
    shortcut: ShortcutDescription,
    callback: impl Fn() + 'static,
) {
    if app.lookup_action(shortcut.action).is_some() {
        return;
    }
    let action = gio::SimpleAction::new(shortcut.action, None);
    action.connect_activate(move |_action, _parameter| callback());
    register_action(app, shortcut, &action);
}

fn install_focus_aware_action(
    app: &gtk::Application,
    shortcut: ShortcutDescription,
    callback: impl Fn() + 'static,
    actions: &mut Vec<gio::SimpleAction>,
) {
    if app.lookup_action(shortcut.action).is_some() {
        return;
    }
    let action = gio::SimpleAction::new(shortcut.action, None);
    action.connect_activate(move |_action, _parameter| callback());
    register_action(app, shortcut, &action);
    actions.push(action);
}

fn register_action(
    app: &gtk::Application,
    shortcut: ShortcutDescription,
    action: &gio::SimpleAction,
) {
    app.add_action(action);
    app.set_accels_for_action(&detailed_action_name(shortcut), &[shortcut.accelerator]);
}

/// Registers Ctrl+, on the Settings action, which
/// [`crate::preferences`] installs with its tab target.
pub(crate) fn register_preferences_accelerator(app: &gtk::Application) {
    app.set_accels_for_action(
        &detailed_action_name(PREFERENCES),
        &[PREFERENCES.accelerator],
    );
}

/// The main menu, next to the window controls (#464): View As, History's
/// Clear and Purge, what the window shows, then Settings, the shortcuts, Help and About. The menu shows each
/// entry's accelerator from the application.
pub(crate) fn main_menu() -> gio::Menu {
    let shown = gio::Menu::new();
    shown.append(
        Some(&gettext("Show sidebar")),
        Some(&detailed_action_name(TOGGLE_SIDEBAR)),
    );
    shown.append(
        Some(&(MINI_PLAYER.title)()),
        Some(&detailed_action_name(MINI_PLAYER)),
    );
    let application = gio::Menu::new();
    for shortcut in [SHOW_SHORTCUTS, HELP] {
        application.append(
            Some(&(shortcut.title)()),
            Some(&detailed_action_name(shortcut)),
        );
    }
    application.append_item(&settings_menu_item(&(PREFERENCES.title)(), TAB_LIBRARY));
    application.append_item(&settings_menu_item(&gettext("About Sustain"), TAB_ABOUT));
    let menu = gio::Menu::new();
    menu.append_section(None, &view_as::menu_section());
    menu.append_section(None, &crate::history::menu_section());
    menu.append_section(None, &shown);
    menu.append_section(None, &application);
    menu
}

fn detailed_action_name(shortcut: ShortcutDescription) -> String {
    format!("app.{}", shortcut.action)
}

fn install_focus_aware_action_state(
    window: &gtk::ApplicationWindow,
    actions: Vec<gio::SimpleAction>,
) {
    set_focus_aware_actions_enabled(window, &actions);
    window.connect_focus_widget_notify(move |window| {
        set_focus_aware_actions_enabled(window, &actions);
    });
}

fn set_focus_aware_actions_enabled(window: &gtk::ApplicationWindow, actions: &[gio::SimpleAction]) {
    let enabled = !focus_accepts_text(window);
    for action in actions {
        action.set_enabled(enabled);
    }
}

fn focus_accepts_text(window: &gtk::ApplicationWindow) -> bool {
    let Some(focus) = gtk::prelude::RootExt::focus(window) else {
        return false;
    };
    widget_or_ancestor_accepts_text(focus)
}

fn widget_or_ancestor_accepts_text(mut focus: gtk::Widget) -> bool {
    loop {
        if focus.is::<gtk::Editable>() {
            return true;
        }

        let Some(parent) = focus.parent() else {
            return false;
        };
        focus = parent;
    }
}

/// Reveal the currently playing track in the active view, or fall back to
/// Music if the active view cannot show it. Paused tracks still qualify.
fn jump_to_current_track(
    runtime: &SharedRuntime,
    songs_table: &TrackTable,
    playlists_page: &PlaylistsPage,
    albums_view: &AlbumsView,
    artists_view: &ArtistsView,
    content_stack: &ContentStack,
    sidebar: &PlaylistSidebar,
) {
    let Some(track_id) = runtime
        .borrow()
        .now_playing()
        .item
        .as_ref()
        .and_then(sustain_app_runtime::NowPlayingItem::library_track)
        .map(|track| track.id)
    else {
        return;
    };

    let revealed_in_active = match content_stack.visible_child_name().as_deref() {
        Some(ALBUMS_VIEW) => albums_view.reveal_album_for_track(track_id),
        Some(ARTISTS_VIEW) => artists_view.reveal_track(track_id),
        Some(PLAYLISTS_VIEW) => playlists_page.reveal_track(track_id),
        Some(SONGS_VIEW) => songs_table.reveal_track(track_id),
        _ => false,
    };

    if revealed_in_active {
        return;
    }

    sidebar.select_music();
    songs_table.reveal_track(track_id);
}

fn select_all_in_current_view(
    content_stack: &ContentStack,
    songs_table: &TrackTable,
    artists_view: &ArtistsView,
    playlists_page: &PlaylistsPage,
    duplicates_view: &DuplicatesView,
    history_view: &HistoryView,
) {
    match content_stack.visible_child_name().as_deref() {
        Some(SONGS_VIEW) => songs_table.select_all(),
        Some(ARTISTS_VIEW) => {
            if let Some(table) = artists_view.shown_table() {
                table.select_all();
            }
        }
        Some(PLAYLISTS_VIEW) => {
            if let Some(table) = playlists_page.shown_table() {
                table.select_all();
            }
        }
        Some(DUPLICATES_VIEW) => duplicates_view.select_all(),
        Some(HISTORY_VIEW) => history_view.select_all(),
        _ => {}
    }
}

/// Returns the selection from whichever track table is visible right now.
/// The Albums grid is intentionally excluded — it does not expose a
/// per-track selection model, so Song Info / Show in Folder are no-ops
/// in that mode. Callers must tolerate an empty vector for any non-track
/// view.
fn current_view_selection(
    content_stack: &ContentStack,
    songs_table: &TrackTable,
    artists_view: &ArtistsView,
    playlists_page: &PlaylistsPage,
    duplicates_view: &DuplicatesView,
    history_view: &HistoryView,
) -> Vec<sustain_app_runtime::TrackId> {
    match content_stack.visible_child_name().as_deref() {
        Some(SONGS_VIEW) => songs_table.selected_track_ids(),
        Some(ARTISTS_VIEW) => artists_view
            .shown_table()
            .map_or_else(Vec::new, TrackTable::selected_track_ids),
        Some(PLAYLISTS_VIEW) => playlists_page
            .shown_table()
            .map_or_else(Vec::new, TrackTable::selected_track_ids),
        Some(DUPLICATES_VIEW) => duplicates_view.selected_track_ids(),
        Some(HISTORY_VIEW) => history_view.selected_track_ids(),
        _ => Vec::new(),
    }
}

fn current_view_order(
    content_stack: &ContentStack,
    songs_table: &TrackTable,
    artists_view: &ArtistsView,
    playlists_page: &PlaylistsPage,
    duplicates_view: &DuplicatesView,
    history_view: &HistoryView,
) -> Vec<sustain_app_runtime::TrackId> {
    match content_stack.visible_child_name().as_deref() {
        Some(SONGS_VIEW) => songs_table.ordered_track_ids(),
        Some(ARTISTS_VIEW) => artists_view
            .shown_table()
            .map_or_else(Vec::new, TrackTable::ordered_track_ids),
        Some(PLAYLISTS_VIEW) => playlists_page
            .shown_table()
            .map_or_else(Vec::new, TrackTable::ordered_track_ids),
        Some(DUPLICATES_VIEW) => duplicates_view.ordered_track_ids(),
        Some(HISTORY_VIEW) => history_view.ordered_track_ids(),
        _ => Vec::new(),
    }
}

/// Create a fresh empty playlist with a unique default name and refresh
/// the sidebar so the new row is visible immediately. Arms the inline
/// rename on the new row so the user can type the desired name without
/// a second action — matching the iTunes / Sustain sidebar context-menu
/// "New Playlist" flow this helper is shared with.
pub(crate) fn create_new_playlist(
    command_controller: &SharedCommandController,
    runtime: &SharedRuntime,
    sidebar: &PlaylistSidebar,
) {
    let (existing_ids, existing_names): (HashSet<PlaylistId>, Vec<String>) = {
        let runtime = runtime.borrow();
        let ids = runtime.playlists().iter().map(|p| p.id).collect();
        let names = runtime
            .playlists()
            .iter()
            .map(|playlist| playlist.name.clone())
            .collect();
        (ids, names)
    };
    let name = unique_default_name(existing_names, &new_playlist_default_name());
    if command_controller.dispatch_succeeded(ApplicationCommand::CreatePlaylist {
        name,
        parent_folder_id: None,
    }) {
        let new_id = runtime
            .borrow()
            .playlists()
            .iter()
            .map(|playlist| playlist.id)
            .find(|id| !existing_ids.contains(id));
        if let Some(id) = new_id {
            sidebar.arm_pending_rename(PlaylistItem::Playlist(id));
        }
        sidebar.refresh();
    }
}

/// Open the smart-playlist editor pre-populated with a unique default
/// name. On save the sidebar refreshes so the new entry is visible.
/// Shared between the sidebar context-menu "New Smart Playlist" action
/// and the Ctrl+Alt+N keyboard shortcut.
pub(crate) fn open_new_smart_playlist_editor(
    parent: &gtk::ApplicationWindow,
    command_controller: SharedCommandController,
    runtime: &SharedRuntime,
    sidebar: &PlaylistSidebar,
) {
    let existing_names: Vec<String> = runtime
        .borrow()
        .smart_playlists()
        .iter()
        .map(|smart| smart.name.clone())
        .collect();
    let name = unique_default_name(existing_names, &new_smart_playlist_default_name());
    let sidebar_for_saved = sidebar.clone();
    open_smart_playlist_editor(
        parent,
        command_controller,
        Rc::new(move || sidebar_for_saved.refresh()),
        SmartPlaylistEditorMode::Create { name },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::with_gtk;

    fn all_shortcuts() -> impl Iterator<Item = &'static ShortcutDescription> {
        PLAYBACK_SHORTCUTS
            .iter()
            .chain(LIBRARY_SHORTCUTS)
            .chain(VIEW_SHORTCUTS)
            .chain(APPLICATION_SHORTCUTS)
    }

    #[test]
    fn overlay_descriptors_keep_actions_and_accelerators_unique() {
        let mut actions = HashSet::new();
        let mut accelerators: HashSet<&str> =
            TABLE_KEYS.iter().map(|key| key.accelerator).collect();

        for shortcut in all_shortcuts() {
            assert!(
                actions.insert(shortcut.action),
                "duplicate shortcut action: {}",
                shortcut.action
            );
            assert!(
                accelerators.insert(shortcut.accelerator),
                "duplicate shortcut accelerator: {}",
                shortcut.accelerator
            );
        }
    }

    #[test]
    fn editable_focus_detection_yields_to_text_widgets() {
        with_gtk(|| {
            assert!(widget_or_ancestor_accepts_text(
                gtk::Entry::new().upcast::<gtk::Widget>()
            ));
            assert!(!widget_or_ancestor_accepts_text(
                gtk::Label::new(Some("not editable")).upcast::<gtk::Widget>()
            ));
        });
    }

    #[test]
    fn shortcuts_overlay_constructs_on_the_gtk_thread() {
        with_gtk(|| {
            let window = gtk::ApplicationWindow::default();
            let overlay = build_shortcuts_overlay(&window);

            for accelerator in all_shortcuts()
                .map(|shortcut| shortcut.accelerator)
                .chain(TABLE_KEYS.iter().map(|key| key.accelerator))
            {
                assert!(
                    gtk::accelerator_parse(accelerator).is_some(),
                    "invalid shortcut accelerator: {accelerator}"
                );
            }
            assert!(overlay.is_modal());
            assert_eq!(overlay.transient_for().as_ref(), Some(window.upcast_ref()));

            overlay.close();
            window.close();
        });
    }
}
