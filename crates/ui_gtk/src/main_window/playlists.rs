// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Playlists view: the lazy view activator and dirty-flag rebuild, the
//! playlists-header state projection, the per-playlist/smart-playlist row
//! construction, and the add-to-playlist menu provider and callback.

use std::{collections::HashSet, time::SystemTime};

use sustain_app_runtime::CollationKey;

use sustain_artwork::{ArtworkReadError, normalize_artwork, read_artwork_file};

use super::*;
use crate::{
    albums::list_cover_source, artwork_loader::ArtworkSource, artwork_picker::artwork_file_dialog,
    library_view_update::LibraryViewUpdate, local_time_zone_monitor::LocalTimeZoneMonitor,
    playlists_header::PlaylistCover, playlists_page::PlaylistsPage,
    wall_clock_alarm::WallClockAlarm,
};

#[derive(Clone)]
pub(super) struct PlaylistsViewRefreshContext {
    content_stack: ContentStack,
    page: PlaylistsPage,
    playlists_table: TrackTable,
    playlists_header: PlaylistsHeader,
    status_bar: StatusBar,
    playlists_dirty: Rc<Cell<bool>>,
    /// Rings when the time alone may change the shown smart playlist's
    /// tracks: one leaves a relative date rule's window ("played in the
    /// last 7 days"), which each rebuild sets it to; the wall clock is
    /// set; or the local time zone, which calendar rules ("before
    /// 2024-01-01") read dates in, changes.
    reevaluation_alarm: WallClockAlarm,
}

impl PlaylistsViewRefreshContext {
    pub(super) fn new(
        content_stack: &ContentStack,
        page: &PlaylistsPage,
        status_bar: &StatusBar,
        playlists_dirty: &Rc<Cell<bool>>,
        time_zone: &LocalTimeZoneMonitor,
    ) -> Self {
        let reevaluation_alarm = WallClockAlarm::new()
            .expect("create the timer that re-evaluates the shown smart playlist");
        let alarm = reevaluation_alarm.clone();
        time_zone.connect_change(move || alarm.ring_now());
        Self {
            content_stack: content_stack.clone(),
            page: page.clone(),
            playlists_table: page.table().clone(),
            playlists_header: page.header().clone(),
            status_bar: status_bar.clone(),
            playlists_dirty: playlists_dirty.clone(),
            reevaluation_alarm,
        }
    }

    /// Re-evaluate the shown smart playlist at `at` at the latest, after
    /// an in-place update to tracks whose verdict time changes then.
    pub(super) fn reevaluate_no_later_than(&self, at: SystemTime) {
        self.reevaluation_alarm.ring_no_later_than(at);
    }

    pub(super) fn mark_dirty(&self) {
        self.playlists_dirty.set(true);
    }

    pub(super) fn dirty(&self) -> bool {
        self.playlists_dirty.get()
    }

    pub(super) fn is_visible(&self) -> bool {
        self.content_stack.visible_child_name().as_deref() == Some(PLAYLISTS_VIEW)
    }

    pub(super) fn mark_dirty_and_was_dirty(&self) -> bool {
        self.playlists_dirty.replace(true)
    }

    /// Show `item`'s current name in the header, after a rename of the
    /// shown item. Its rows are unchanged, so the table is left alone.
    pub(super) fn retitle(&self, runtime: &ApplicationRuntime, item: PlaylistItem) {
        if let Some(title) = playlist_item_title(runtime, item) {
            self.playlists_header.set_title(&title);
        }
    }
}

/// Mirror of `install_albums_view_activator` for the Playlists view.
/// The table is built empty and stays empty while another page is
/// visible; library-change / selection-changed / search rebuilds
/// flip a `dirty` flag instead of running `replace_rows`. When the
/// user picks a playlist row in the sidebar, the activator pays the
/// rebuild cost once with the current state and clears the flag.
/// Music is the default landing page, so in the common case the
/// playlists table is never populated for a session that does not
/// visit a playlist.
pub(super) fn install_playlists_view_activator(
    refresh_context: &PlaylistsViewRefreshContext,
    runtime: &SharedRuntime,
    sidebar: &PlaylistSidebar,
    current_search_text: &Rc<RefCell<String>>,
) {
    // Time passing re-derives the shown smart playlist the way a track
    // change that moves its membership does. Like the playback heartbeat,
    // the alarm lives as long as the main window.
    {
        let runtime = runtime.clone();
        let context = refresh_context.clone();
        let sidebar = sidebar.clone();
        let current_search_text = current_search_text.clone();
        refresh_context.reevaluation_alarm.connect_ring(move || {
            // Only a smart playlist whose rules read the time can change
            // with it, shown alone or in a folder; any other stays as it
            // is (a random pick included).
            let reads_the_time = |smart_id| {
                runtime
                    .borrow()
                    .smart_playlists()
                    .iter()
                    .find(|smart_playlist| smart_playlist.id == smart_id)
                    .is_some_and(|smart_playlist| smart_playlist.rules.reads_the_time())
            };
            let may_change = match sidebar.current_selection() {
                Some(SidebarSelection::Item(PlaylistItem::SmartPlaylist(smart_id))) => {
                    reads_the_time(smart_id)
                }
                Some(SidebarSelection::Item(PlaylistItem::Folder(folder_id))) => {
                    let tree = runtime.borrow().playlist_tree();
                    tree.depth_first_under(Some(folder_id))
                        .iter()
                        .any(|node| match node.item {
                            PlaylistItem::SmartPlaylist(smart_id) => reads_the_time(smart_id),
                            _ => false,
                        })
                }
                _ => false,
            };
            if !may_change {
                return;
            }
            schedule_playlists_structural_refresh(
                runtime.clone(),
                context.clone(),
                sidebar.clone(),
                current_search_text.clone(),
            );
        });
    }
    let runtime = runtime.clone();
    let refresh_context = refresh_context.clone();
    let sidebar = sidebar.clone();
    let current_search_text = current_search_text.clone();
    let content_stack = refresh_context.content_stack.clone();
    content_stack.connect_visible_child_name_notify(move |stack| {
        let shown = stack.visible_child_name().as_deref() == Some(PLAYLISTS_VIEW);
        if shown && refresh_context.dirty() {
            let search_text = current_search_text.borrow().clone();
            rebuild_playlists_view(
                &runtime,
                &refresh_context,
                sidebar.current_selection(),
                &search_text,
                RowSetUpdate::Replace,
            );
            refresh_context.playlists_dirty.set(false);
        }
        // After the rebuild, so a grid shown groups the list it shows.
        refresh_context.page.set_shown(shown);
    });
}

/// Rebuild the playlists table only when the user is actually looking
/// at it. Triggers that fire while another view is visible (library
/// scan completion, search keystrokes, sidebar selection change) just
/// flip the dirty flag; `install_playlists_view_activator` runs the
/// rebuild on the next visit. See its doc-comment for the rationale.
pub(super) fn refresh_playlists_view_if_visible(
    runtime: &SharedRuntime,
    refresh_context: &PlaylistsViewRefreshContext,
    sidebar_selection: Option<SidebarSelection>,
    search_text: &str,
    update: RowSetUpdate,
) -> bool {
    if refresh_context.is_visible() {
        rebuild_playlists_view(
            runtime,
            refresh_context,
            sidebar_selection,
            search_text,
            update,
        );
        refresh_context.playlists_dirty.set(false);
        true
    } else {
        refresh_context.mark_dirty();
        false
    }
}

/// Re-derive a shown folder's rows after the lists nested in it changed:
/// one was moved in or out, deleted, or had its rules edited.
pub(super) fn refresh_shown_folder_callback(
    runtime: &SharedRuntime,
    refresh_context: &PlaylistsViewRefreshContext,
    sidebar: &PlaylistSidebar,
    current_search_text: &Rc<RefCell<String>>,
) -> Rc<dyn Fn()> {
    let runtime = runtime.clone();
    let refresh_context = refresh_context.clone();
    let sidebar = sidebar.clone();
    let current_search_text = current_search_text.clone();
    Rc::new(move || {
        if matches!(
            sidebar.current_selection(),
            Some(SidebarSelection::Item(PlaylistItem::Folder(_)))
        ) {
            schedule_playlists_structural_refresh(
                runtime.clone(),
                refresh_context.clone(),
                sidebar.clone(),
                current_search_text.clone(),
            );
        }
    })
}

/// Re-derive the shown playlist's rows on the next idle, once for a burst
/// of track changes, keeping the user's place in the table; a hidden view
/// is rebuilt on its next visit.
/// Let the header's cover menu choose a picture for the shown list, or
/// return the list to its album artwork. The header shows the change once
/// the library has kept it.
pub(super) fn install_playlists_header_picture(
    refresh_context: &PlaylistsViewRefreshContext,
    runtime: &SharedRuntime,
    command_controller: &SharedCommandController,
    sidebar: &PlaylistSidebar,
    current_search_text: &Rc<RefCell<String>>,
) {
    let set_picture: Rc<dyn Fn(PlaylistItem, Option<Vec<u8>>)> = {
        let refresh_context = refresh_context.clone();
        let runtime = runtime.clone();
        let command_controller = command_controller.clone();
        let sidebar = sidebar.clone();
        let current_search_text = current_search_text.clone();
        Rc::new(move |item, picture| {
            if command_controller
                .dispatch_succeeded(ApplicationCommand::SetPlaylistItemPicture { item, picture })
            {
                schedule_playlists_structural_refresh(
                    runtime.clone(),
                    refresh_context.clone(),
                    sidebar.clone(),
                    current_search_text.clone(),
                );
            }
        })
    };

    let header = refresh_context.playlists_header.clone();
    {
        let set_picture = set_picture.clone();
        let command_controller = command_controller.clone();
        let parent = header.widget().clone();
        header.connect_choose_picture(Rc::new(move |item| {
            let set_picture = set_picture.clone();
            let command_controller = command_controller.clone();
            artwork_file_dialog(&gettext("Choose Picture")).open(
                parent.root().and_downcast::<gtk::Window>().as_ref(),
                None::<&gio::Cancellable>,
                move |result| {
                    let Some(path) = result.ok().and_then(|file| file.path()) else {
                        return;
                    };
                    glib::MainContext::default().spawn_local(async move {
                        // Reading and scaling a large image takes a while:
                        // off the GTK thread.
                        let picture = gio::spawn_blocking(move || {
                            read_artwork_file(&path).and_then(|bytes| {
                                normalize_artwork(&bytes).map_err(ArtworkReadError::from)
                            })
                        })
                        .await;
                        match picture {
                            Ok(Ok(picture)) => set_picture(item, Some(picture)),
                            Ok(Err(error)) => {
                                command_controller.report_artwork_selection_error(&error);
                            }
                            // The worker panicked; the panic was reported.
                            Err(_) => {}
                        }
                    });
                },
            );
        }));
    }
    header.connect_use_album_artwork(Rc::new(move |item| set_picture(item, None)));
}

pub(super) fn schedule_playlists_structural_refresh(
    runtime: SharedRuntime,
    playlists_refresh: PlaylistsViewRefreshContext,
    sidebar: PlaylistSidebar,
    current_search_text: Rc<RefCell<String>>,
) {
    if !playlists_refresh.is_visible() {
        playlists_refresh.mark_dirty();
        return;
    }
    if playlists_refresh.mark_dirty_and_was_dirty() {
        return;
    }
    glib::idle_add_local_once(move || {
        let search_text = current_search_text.borrow().clone();
        refresh_playlists_view_if_visible(
            &runtime,
            &playlists_refresh,
            sidebar.current_selection(),
            &search_text,
            RowSetUpdate::Reconcile,
        );
    });
}

/// Brings the playlists view up to date with a change to `update`'s
/// tracks: `rows` holds the row of each the library still holds, and
/// `departed` those it no longer does. A shown regular
/// playlist whose entries changed reconciles with the runtime, as does a
/// shown smart playlist whose membership may have changed; otherwise the
/// rows refresh in place, and the re-evaluation alarm is brought forward
/// to when time passing next changes a touched track's verdict.
pub(super) fn update_playlists_view_tracks(
    runtime: &SharedRuntime,
    refresh_context: &PlaylistsViewRefreshContext,
    sidebar: &PlaylistSidebar,
    current_search_text: &Rc<RefCell<String>>,
    update: &LibraryViewUpdate,
    rows: &HashMap<TrackId, TrackTableRow>,
    departed: &HashSet<TrackId>,
) {
    if refresh_context.playlists_table.remove_rows(departed) > 0 {
        refresh_context.page.regroup_from_table();
    }
    let selection = sidebar.current_selection();
    // Whether the rows change, and, when they stay, when time passing
    // next changes a verdict on a touched track.
    let (playlist_rows_changed, changes_at) = match selection {
        Some(SidebarSelection::Item(PlaylistItem::Playlist(playlist_id))) => {
            (update.playlist_entries.contains(&playlist_id), None)
        }
        Some(SidebarSelection::Item(PlaylistItem::SmartPlaylist(smart_id))) => {
            // Smart-playlist *membership* may change with the edit —
            // but in the overwhelmingly common case (BPM/key/waveform
            // scan updating a track that either already matches or
            // already doesn't) the set is unchanged and only the row's
            // data needs to repaint. The runtime's per-track status
            // check tells the two apart; a track that left the library
            // counts too, as it may have held another out of a limited
            // playlist.
            let verdicts = runtime
                .borrow()
                .smart_playlist_track_verdicts(smart_id, &update.track_ids);
            (
                membership_changed(refresh_context, update, verdicts.statuses),
                verdicts.changes_at,
            )
        }
        Some(SidebarSelection::Item(PlaylistItem::Folder(folder_id))) => {
            let runtime = runtime.borrow();
            let nested_entries_changed = runtime
                .playlist_tree()
                .depth_first_under(Some(folder_id))
                .iter()
                .any(|node| match node.item {
                    PlaylistItem::Playlist(playlist_id) => {
                        update.playlist_entries.contains(&playlist_id)
                    }
                    _ => false,
                });
            let verdicts = runtime.playlist_folder_track_verdicts(folder_id, &update.track_ids);
            (
                nested_entries_changed
                    || membership_changed(refresh_context, update, verdicts.statuses),
                verdicts.changes_at,
            )
        }
        _ => (false, None),
    };
    if playlist_rows_changed {
        schedule_playlists_structural_refresh(
            runtime.clone(),
            refresh_context.clone(),
            sidebar.clone(),
            current_search_text.clone(),
        );
    } else {
        // In-place row updates are idempotent for a hidden table; no
        // visibility gating needed.
        refresh_context.playlists_table.update_rows(rows);
        // The rows stay, but a touched track's new date may leave a
        // relative date rule's window before any shown track does.
        if let Some(at) = changes_at {
            refresh_context.reevaluate_no_later_than(at);
        }
    }
}

/// Whether the shown rows no longer match the verdicts on `update`'s
/// tracks: one joined or left the shown list, or the list cannot tell
/// without a full re-evaluation.
fn membership_changed(
    refresh_context: &PlaylistsViewRefreshContext,
    update: &LibraryViewUpdate,
    statuses: Vec<SmartPlaylistTrackStatus>,
) -> bool {
    let visible_track_ids = refresh_context
        .playlists_table
        .contained_track_ids(&update.track_ids.iter().copied().collect());
    update
        .track_ids
        .iter()
        .zip(statuses)
        .any(|(track_id, status)| {
            let was_in_table = visible_track_ids.contains(track_id);
            matches!(
                (status, was_in_table),
                (SmartPlaylistTrackStatus::Included, false)
                    | (SmartPlaylistTrackStatus::Excluded, true)
                    | (SmartPlaylistTrackStatus::RequiresFullRebuild, _)
            )
        })
}

/// Unconditional rebuild of the playlists view (header + track table)
/// from the current selection + search filter. Header summary is derived
/// from the same row set fed to the table, so the visible "N songs, X
/// duration" text always matches what's drawn below it. The
/// re-evaluation alarm is set to when time passing next changes the rows.
///
/// The runtime is borrowed only to derive the rows: showing them can call
/// back into it, as a re-sort does to reorder the play queue.
fn rebuild_playlists_view(
    runtime: &SharedRuntime,
    refresh_context: &PlaylistsViewRefreshContext,
    sidebar_selection: Option<SidebarSelection>,
    search_text: &str,
    update: RowSetUpdate,
) {
    let rows_profile = sustain_profiler::ProfileScope::start();
    let (rows, changes_at, header_state, position_digits) = {
        let runtime = runtime.borrow();
        let PlaylistTableRows {
            rows,
            changes_at,
            album_cover,
            position_digits,
        } = playlist_table_rows_for(&runtime, sidebar_selection, search_text);
        let summary = TrackSummary::of_rows(&rows);
        let header_state =
            playlists_header_state_for(&runtime, sidebar_selection, summary, album_cover);
        (rows, changes_at, header_state, position_digits)
    };
    let row_count = rows.len();
    sustain_profiler::profile_mark!(rows_profile, "playlist rows built ({} rows)", row_count);
    refresh_context.reevaluation_alarm.set(changes_at);
    refresh_context
        .playlists_table
        .set_playlist_position_digits(position_digits);
    let summary = TrackSummary::of_rows(&rows);
    refresh_context.playlists_header.set_state(header_state);
    refresh_context.status_bar.update_summary(Some(summary));
    refresh_context
        .page
        .albums()
        .set_tracks(rows.iter().filter_map(|row| row.track_id));
    let show_profile = sustain_profiler::ProfileScope::start();
    refresh_context.playlists_table.show_rows(rows, update);
    sustain_profiler::profile_mark!(
        show_profile,
        "playlist table rows shown ({update:?}, {} rows)",
        row_count
    );
}

fn playlists_header_state_for(
    runtime: &ApplicationRuntime,
    selection: Option<SidebarSelection>,
    summary: TrackSummary,
    album_cover: Option<ArtworkSource>,
) -> Option<PlaylistsHeaderState> {
    // Music / Albums selections do not render the playlists header at
    // all (the stack shows a different child).
    let Some(SidebarSelection::Item(item)) = selection else {
        return None;
    };
    let title = playlist_item_title(runtime, item)?;
    // A picture that cannot be read leaves the album artwork shown; the
    // failure has nothing to tell the user they could act on.
    let cover = match (runtime.playlist_item_picture(item), album_cover) {
        (Ok(Some(picture)), _) => PlaylistCover::Picture(picture),
        (_, Some(source)) => PlaylistCover::Album(source),
        (_, None) => PlaylistCover::None,
    };
    Some(PlaylistsHeaderState {
        item,
        title,
        summary,
        cover,
    })
}

/// Name and parent folder of a sidebar item, looked up by typed identity.
fn playlist_item_meta(
    runtime: &ApplicationRuntime,
    item: PlaylistItem,
) -> Option<(&str, Option<PlaylistFolderId>)> {
    match item {
        PlaylistItem::Playlist(id) => runtime
            .playlists()
            .iter()
            .find(|playlist| playlist.id == id)
            .map(|playlist| (playlist.name.as_str(), playlist.parent_folder_id)),
        PlaylistItem::SmartPlaylist(id) => runtime
            .smart_playlists()
            .iter()
            .find(|playlist| playlist.id == id)
            .map(|playlist| (playlist.name.as_str(), playlist.parent_folder_id)),
        PlaylistItem::Folder(id) => runtime
            .playlist_folders()
            .iter()
            .find(|folder| folder.id == id)
            .map(|folder| (folder.name.as_str(), folder.parent_folder_id)),
    }
}

/// The name the playlists header shows for a sidebar item.
fn playlist_item_title(runtime: &ApplicationRuntime, item: PlaylistItem) -> Option<String> {
    playlist_item_meta(runtime, item).map(|(name, _)| name.to_owned())
}

/// The rows the playlists table shows for a sidebar selection.
#[derive(Default)]
struct PlaylistTableRows {
    rows: Vec<TrackTableRow>,
    /// When time passing alone next changes `rows`: a smart playlist's
    /// track leaving a relative date rule's window.
    changes_at: Option<SystemTime>,
    /// The cover of the album most of the list's tracks come from, all of
    /// them whatever the search shows: a sidebar item's own.
    album_cover: Option<ArtworkSource>,
    /// Digit count needed for the playlist's highest unfiltered 1-based slot.
    position_digits: usize,
}

fn playlist_table_rows_for(
    runtime: &ApplicationRuntime,
    selection: Option<SidebarSelection>,
    search_text: &str,
) -> PlaylistTableRows {
    // Carry the playlist_position alongside each Track so the row built
    // below mirrors PlaylistEntry::position one-to-one for the regular-
    // playlist branch. Library / Smart Playlist / folder selections never have an
    // authoritative play-order, so their pairs hold None — those rows
    // collate equal under the status column sorter and are unaffected by
    // the play-order sort.
    let (candidates, changes_at): (Vec<(Track, Option<u32>)>, _) = match selection {
        // The playlists table mirrors the Music view's rows when the
        // Music entry is selected — same library track set, no
        // play-position. (PLAYLISTS_VIEW is not actually shown for
        // Music / Albums, but the table-rebuild path is shared.)
        Some(SidebarSelection::Music) => (
            runtime
                .library_tracks()
                .iter()
                .map(|track| (track.clone(), None))
                .collect(),
            None,
        ),
        Some(SidebarSelection::Item(PlaylistItem::Playlist(playlist_id))) => {
            let Some(playlist) = runtime
                .playlists()
                .iter()
                .find(|playlist| playlist.id == playlist_id)
            else {
                return PlaylistTableRows::default();
            };
            let mut entries: Vec<&PlaylistEntry> = playlist.entries.iter().collect();
            entries.sort_by_key(|entry| entry.position);
            let candidates = entries
                .into_iter()
                .filter_map(|entry| {
                    runtime
                        .library_track(entry.track_id)
                        .cloned()
                        .map(|track| (track, Some(entry.position)))
                })
                .collect();
            (candidates, None)
        }
        Some(SidebarSelection::Item(PlaylistItem::SmartPlaylist(smart_playlist_id))) => {
            let selection = runtime.smart_playlist_selection(smart_playlist_id);
            let candidates = selection
                .tracks
                .into_iter()
                .map(|track| (track.clone(), None))
                .collect();
            (candidates, selection.changes_at)
        }
        Some(SidebarSelection::Item(PlaylistItem::Folder(folder_id))) => {
            let selection = runtime.playlist_folder_selection(folder_id);
            let candidates = selection
                .tracks
                .into_iter()
                .map(|track| (track.clone(), None))
                .collect();
            (candidates, selection.changes_at)
        }
        _ => return PlaylistTableRows::default(),
    };

    let position_digits = candidates
        .iter()
        .filter_map(|(_, position)| *position)
        .max()
        .map(|max_pos| (u64::from(max_pos) + 1).ilog10() as usize + 1)
        .unwrap_or(0);
    let album_cover = match selection {
        Some(SidebarSelection::Item(_)) => list_cover_source(
            candidates.iter().map(|(track, _)| track),
            runtime.settings().library_path(),
        ),
        _ => None,
    };
    let normalized = normalize_query(search_text);
    let rows = candidates
        .into_iter()
        .filter(|(track, _)| normalized.is_empty() || runtime.search_matches(track.id, &normalized))
        .map(|(track, position)| {
            TrackTableRow::of_library_track(runtime, &track).with_playlist_position(position)
        })
        .collect();
    PlaylistTableRows {
        rows,
        changes_at,
        album_cover,
        position_digits,
    }
}

fn playlist_folders_by_id(
    runtime: &ApplicationRuntime,
) -> HashMap<PlaylistFolderId, &PlaylistFolder> {
    runtime
        .playlist_folders()
        .iter()
        .map(|folder| (folder.id, folder))
        .collect()
}

pub(super) fn add_to_playlist_provider(runtime: &SharedRuntime) -> AddToPlaylistProvider {
    let runtime = runtime.clone();
    Rc::new(move || {
        let runtime = runtime.borrow();
        let folders = playlist_folders_by_id(&runtime);
        let mut entries: Vec<AddToPlaylistEntry> = runtime
            .playlists()
            .iter()
            .map(|playlist| AddToPlaylistEntry {
                playlist_id: playlist.id,
                display_path: playlist_item_display_path(
                    &playlist.name,
                    playlist.parent_folder_id,
                    &folders,
                ),
            })
            .collect();
        entries.sort_by_cached_key(|entry| CollationKey::new(&entry.display_path));
        entries
    })
}

pub(super) fn show_in_playlist_provider(
    runtime: &SharedRuntime,
    sidebar: &PlaylistSidebar,
    content_stack_holder: &Rc<RefCell<Option<ContentStack>>>,
) -> ShowInPlaylistProvider {
    let runtime = runtime.clone();
    let sidebar = sidebar.clone();
    let content_stack_holder = content_stack_holder.clone();
    Rc::new(move |track_id| {
        let current_playlist = content_stack_holder
            .borrow()
            .as_ref()
            .filter(|stack| stack.visible_child_name().as_deref() == Some(PLAYLISTS_VIEW))
            .and_then(|_| sidebar.current_selection())
            .and_then(|selection| match selection {
                SidebarSelection::Item(item) => Some(item),
                _ => None,
            });
        let runtime = runtime.borrow();
        let folders = playlist_folders_by_id(&runtime);
        let mut entries: Vec<ShowInPlaylistEntry> = runtime
            .playlists_containing_track(track_id)
            .into_iter()
            .filter(|item| {
                Some(*item) != current_playlist && !matches!(item, PlaylistItem::Folder(_))
            })
            .filter_map(|item| {
                let (name, parent_folder_id) = playlist_item_meta(&runtime, item)?;
                Some(ShowInPlaylistEntry {
                    item,
                    display_path: playlist_item_display_path(name, parent_folder_id, &folders),
                })
            })
            .collect();
        entries.sort_by_cached_key(|entry| {
            (
                CollationKey::new(&entry.display_path),
                playlist_destination_tie_break(entry.item),
            )
        });
        entries
    })
}

pub(super) fn show_in_playlist_in_view(
    runtime: &SharedRuntime,
    sidebar: &PlaylistSidebar,
    view_as: &ViewAsChoice,
    playlists_page: &PlaylistsPage,
    search_clear: &NavigationSearchClear,
    target: PlaylistItem,
    track_id: TrackId,
) {
    if matches!(target, PlaylistItem::Folder(_))
        || !sidebar.contains_item(target)
        || playlist_item_meta(&runtime.borrow(), target).is_none()
    {
        return;
    }
    view_as.set_playlists(ViewAs::List);
    if !sidebar.try_select_item(target) {
        return;
    }
    if playlists_page.reveal_track(track_id) {
        return;
    }
    if search_clear.search_is_active()
        && runtime
            .borrow()
            .playlist_item_track_ids(target)
            .is_some_and(|ids| ids.contains(&track_id))
    {
        search_clear.clear();
        playlists_page.reveal_track(track_id);
    }
}

fn playlist_destination_tie_break(item: PlaylistItem) -> (u8, i64) {
    match item {
        PlaylistItem::Playlist(id) => (0, id.get()),
        PlaylistItem::SmartPlaylist(id) => (1, id.get()),
        PlaylistItem::Folder(id) => (2, id.get()),
    }
}

/// Adds tracks to a playlist. A refused addition is reported by the
/// dispatch; a committed one reaches the views as a runtime change.
pub(super) fn add_to_playlist_callback(
    command_controller: &SharedCommandController,
) -> AddToPlaylistCallback {
    let command_controller = command_controller.clone();

    Rc::new(move |playlist_id, track_ids| {
        if track_ids.is_empty() {
            return;
        }
        let _result = command_controller.dispatch(ApplicationCommand::AddTracksToPlaylist {
            playlist_id,
            track_ids,
        });
    })
}

fn playlist_item_display_path(
    name: &str,
    parent_folder_id: Option<PlaylistFolderId>,
    folders: &HashMap<PlaylistFolderId, &PlaylistFolder>,
) -> String {
    let mut segments: Vec<&str> = Vec::new();
    let mut seen: HashSet<PlaylistFolderId> = HashSet::new();
    let mut current = parent_folder_id;
    while let Some(folder_id) = current {
        if !seen.insert(folder_id) {
            break;
        }
        let Some(folder) = folders.get(&folder_id) else {
            break;
        };
        segments.push(&folder.name);
        current = folder.parent_folder_id;
    }
    segments.reverse();
    segments.push(name);
    segments.join(" / ")
}

#[cfg(test)]
#[path = "playlists_tests.rs"]
mod tests;
