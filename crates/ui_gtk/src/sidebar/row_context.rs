// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use sustain_app_runtime::{
    AnalysisCapability, AnalysisRunRequest, OnlineCapability, OnlineRunRequest, PlaylistItem,
};
use sustain_i18n::{gettext, pgettext, tr_format};

use super::model::{bound_playlist_item, bound_tree_node};
use super::{
    AnalysisEnabledQueryHolder, AnalysisRunCallbackHolder, EditSmartPlaylistCallbackHolder,
    ItemCallbackHolder, ListPlayerHolder, OnlineBusyQueryHolder, OnlineRunCallbackHolder,
    RenameCallbackHolder,
};
use crate::slow_click::SlowClick;

const ROW_CONTEXT_ACTION_GROUP: &str = "playlist-row-context";
const EDIT_ACTION: &str = "edit-smart-playlist";
const DUPLICATE_ACTION: &str = "duplicate";
const RENAME_ACTION: &str = "rename";
const DELETE_ACTION: &str = "delete";
const ANALYZE_BPM_ACTION: &str = "analyze-bpm";
const ANALYZE_KEY_ACTION: &str = "analyze-key";
const ANALYZE_AUDIO_ACTION: &str = "analyze-audio";
const ANALYZE_ALL_ACTION: &str = "analyze-all";
const RETRIEVE_LYRICS_ACTION: &str = "retrieve-lyrics";
const RETRIEVE_TAGS_ACTION: &str = "retrieve-tags";
const RETRIEVE_ARTWORK_ACTION: &str = "retrieve-artwork";
const RETRIEVE_ALL_ACTION: &str = "retrieve-all";
static NEXT_ROW_CONTEXT_MENU_SERIAL: AtomicU64 = AtomicU64::new(0);

/// What a row's context menu acts on: the item the row shows when the
/// menu opens, and the row's actions.
#[derive(Clone)]
pub(super) struct SidebarRowContext {
    pub(super) item: PlaylistItem,
    pub(super) current_name: String,
    pub(super) actions: SidebarRowActions,
}

/// A sidebar row's rename widgets and the sidebar's playlist callbacks,
/// shared by every item the row shows.
#[derive(Clone)]
pub(super) struct SidebarRowActions {
    pub(super) name_stack: gtk::Stack,
    pub(super) label: gtk::Label,
    pub(super) entry: gtk::Entry,
    pub(super) on_duplicate: ItemCallbackHolder,
    pub(super) on_delete: ItemCallbackHolder,
    pub(super) on_edit_smart_playlist: EditSmartPlaylistCallbackHolder,
    pub(super) on_analysis_run: AnalysisRunCallbackHolder,
    pub(super) on_online_run: OnlineRunCallbackHolder,
    pub(super) analysis_enabled_query: AnalysisEnabledQueryHolder,
    pub(super) online_busy_query: OnlineBusyQueryHolder,
    pub(super) list_player: ListPlayerHolder,
}

/// Wire a row's context menu once, when the row is set up. The menu
/// acts on the item the row shows when it opens.
pub(super) fn attach_row_context_menu(
    row: &gtk::Widget,
    list_item: &gtk::ListItem,
    actions: SidebarRowActions,
) {
    let gesture = gtk::GestureClick::new();
    gesture.set_button(gdk::BUTTON_SECONDARY);
    let list_item = list_item.downgrade();
    gesture.connect_pressed(move |gesture, _n_press, x, y| {
        let (Some(row), Some(shown)) = (gesture.widget(), bound_tree_node(&list_item)) else {
            return;
        };
        gesture.set_state(gtk::EventSequenceState::Claimed);
        let context = SidebarRowContext {
            item: shown.item,
            current_name: shown.name,
            actions: actions.clone(),
        };
        popup_row_context_menu(&row, context, x, y);
    });
    row.add_controller(gesture);
}

fn popup_row_context_menu(anchor: &gtk::Widget, context: SidebarRowContext, x: f64, y: f64) {
    let invocation_serial = NEXT_ROW_CONTEXT_MENU_SERIAL.fetch_add(1, Ordering::Relaxed);
    let local_action_group = format!("{ROW_CONTEXT_ACTION_GROUP}-{invocation_serial}");
    let action_group = gio::SimpleActionGroup::new();
    let menu = row_context_menu_model(&context, &action_group, &local_action_group, anchor);

    anchor.insert_action_group(&local_action_group, Some(&action_group));

    let popover = playlist_row_context_popover();
    popover.set_has_arrow(false);
    popover.set_parent(anchor);
    popover.set_menu_model(Some(&menu));

    let action_scope = anchor.downgrade();
    // The handler uses the popover it is given; owning a clone would keep
    // the popover alive through its own signal handler once unparented.
    popover.connect_closed(move |popover| {
        let popover_for_close = popover.clone();
        let action_scope = action_scope.clone();
        let local_action_group = local_action_group.clone();
        glib::idle_add_local_once(move || {
            popover_for_close.unparent();
            if let Some(action_scope) = action_scope.upgrade() {
                action_scope
                    .insert_action_group(&local_action_group, None::<&gio::SimpleActionGroup>);
            }
        });
    });

    let rect = gdk::Rectangle::new(x as i32, y as i32, 1, 1);
    popover.set_pointing_to(Some(&rect));
    popover.popup();
}

fn playlist_row_context_popover() -> gtk::PopoverMenu {
    gtk::PopoverMenu::builder()
        .flags(gtk::PopoverMenuFlags::NESTED)
        .build()
}

fn row_context_menu_model(
    context: &SidebarRowContext,
    action_group: &gio::SimpleActionGroup,
    local_action_group: &str,
    anchor: &gtk::Widget,
) -> gio::Menu {
    let menu = gio::Menu::new();
    if let Some(player) = context.actions.list_player.borrow().clone() {
        let item = context.item;
        let player_for_queue = player.clone();
        menu.append_section(
            None,
            &player.menu_section(
                action_group,
                local_action_group,
                Rc::new(move || player_for_queue.playlist_item_queue(item)),
            ),
        );
    }

    let edit_section = gio::Menu::new();
    if let PlaylistItem::SmartPlaylist(smart_playlist_id) = context.item {
        let on_edit = context.actions.on_edit_smart_playlist.clone();
        add_local_action(action_group, EDIT_ACTION, true, move || {
            if let Some(callback) = on_edit.borrow().as_ref() {
                callback(smart_playlist_id);
            }
        });
        append_local_action_item(
            &edit_section,
            &gettext("Edit\u{2026}"),
            local_action_group,
            EDIT_ACTION,
        );
    }

    if !matches!(context.item, PlaylistItem::Folder(_)) {
        let item = context.item;
        let duplicate = context.actions.on_duplicate.clone();
        add_local_action(action_group, DUPLICATE_ACTION, true, move || {
            if let Some(callback) = duplicate.borrow().as_ref() {
                callback(item);
            }
        });
        append_local_action_item(
            &edit_section,
            &gettext("Duplicate"),
            local_action_group,
            DUPLICATE_ACTION,
        );
    }

    let name_stack_for_rename = context.actions.name_stack.clone();
    let label_for_rename = context.actions.label.clone();
    let entry_for_rename = context.actions.entry.clone();
    add_local_action(action_group, RENAME_ACTION, true, move || {
        begin_rename(&name_stack_for_rename, &label_for_rename, &entry_for_rename);
    });
    append_local_action_item(
        &edit_section,
        &gettext("Rename"),
        local_action_group,
        RENAME_ACTION,
    );

    let anchor_for_delete = anchor.clone();
    let item_for_delete = context.item;
    let current_name_for_delete = context.current_name.clone();
    let on_delete_for_delete = context.actions.on_delete.clone();
    add_local_action(action_group, DELETE_ACTION, true, move || {
        confirm_and_delete(
            &anchor_for_delete,
            item_for_delete,
            current_name_for_delete.clone(),
            on_delete_for_delete.clone(),
        );
    });
    append_local_action_item(
        &edit_section,
        &delete_label_for(context.item),
        local_action_group,
        DELETE_ACTION,
    );
    menu.append_section(None, &edit_section);

    if matches!(
        context.item,
        PlaylistItem::Playlist(_) | PlaylistItem::SmartPlaylist(_)
    ) {
        let run_section = gio::Menu::new();
        run_section.append_submenu(
            Some(&gettext("Analyze\u{2026}")),
            &analyze_submenu_model(context, action_group, local_action_group),
        );
        run_section.append_submenu(
            Some(&gettext("Retrieve\u{2026}")),
            &retrieve_submenu_model(context, action_group, local_action_group),
        );
        menu.append_section(None, &run_section);
    }

    menu
}

/// Build the "Analyze" submenu model: BPM / Key / Audio / All.
/// Each per-capability action is insensitive when the matching global
/// toggle is on (the background sweep is already going to cover it).
/// `All` is always sensitive and always submits the full mask.
fn analyze_submenu_model(
    context: &SidebarRowContext,
    action_group: &gio::SimpleActionGroup,
    local_action_group: &str,
) -> gio::Menu {
    let model = gio::Menu::new();
    let analysis_globally_on = |capability: AnalysisCapability| -> bool {
        context
            .actions
            .analysis_enabled_query
            .borrow()
            .as_ref()
            .map(|query| query(capability))
            .unwrap_or(false)
    };

    for (action_name, label, capability) in [
        (ANALYZE_BPM_ACTION, gettext("BPM"), AnalysisCapability::Bpm),
        (
            ANALYZE_KEY_ACTION,
            pgettext("musical key", "Key"),
            AnalysisCapability::Key,
        ),
        (
            ANALYZE_AUDIO_ACTION,
            gettext("Audio"),
            AnalysisCapability::Audio,
        ),
    ] {
        let item = context.item;
        let on_analysis_run = context.actions.on_analysis_run.clone();
        add_local_action(
            action_group,
            action_name,
            !analysis_globally_on(capability),
            move || {
                if let Some(callback) = on_analysis_run.borrow().as_ref() {
                    callback(item, AnalysisRunRequest::Single(capability));
                }
            },
        );
        append_local_action_item(&model, &label, local_action_group, action_name);
    }

    let all = gio::Menu::new();
    let item = context.item;
    let on_analysis_run = context.actions.on_analysis_run.clone();
    add_local_action(action_group, ANALYZE_ALL_ACTION, true, move || {
        if let Some(callback) = on_analysis_run.borrow().as_ref() {
            callback(item, AnalysisRunRequest::All);
        }
    });
    append_local_action_item(
        &all,
        &gettext("All"),
        local_action_group,
        ANALYZE_ALL_ACTION,
    );
    model.append_section(None, &all);

    model
}

/// Build the "Retrieve" submenu model: Lyrics / Tags / Artwork / All.
/// Unlike Analyze, entries are insensitive only while a retrieval run
/// is in flight — when the process is idle they are clickable
/// regardless of the background toggle, so a manual retrieval can
/// re-contact tracks that previously found nothing (issue #61).
fn retrieve_submenu_model(
    context: &SidebarRowContext,
    action_group: &gio::SimpleActionGroup,
    local_action_group: &str,
) -> gio::Menu {
    let model = gio::Menu::new();
    let online_busy = context
        .actions
        .online_busy_query
        .borrow()
        .as_ref()
        .map(|query| query())
        .unwrap_or(false);

    for (action_name, label, capability) in [
        (
            RETRIEVE_LYRICS_ACTION,
            gettext("Lyrics"),
            OnlineCapability::Lyrics,
        ),
        (
            RETRIEVE_TAGS_ACTION,
            gettext("Tags"),
            OnlineCapability::Tags,
        ),
        (
            RETRIEVE_ARTWORK_ACTION,
            gettext("Artwork"),
            OnlineCapability::Artwork,
        ),
    ] {
        let item = context.item;
        let on_online_run = context.actions.on_online_run.clone();
        add_local_action(action_group, action_name, !online_busy, move || {
            if let Some(callback) = on_online_run.borrow().as_ref() {
                callback(item, OnlineRunRequest::Single(capability));
            }
        });
        append_local_action_item(&model, &label, local_action_group, action_name);
    }

    let all = gio::Menu::new();
    let item = context.item;
    let on_online_run = context.actions.on_online_run.clone();
    add_local_action(action_group, RETRIEVE_ALL_ACTION, !online_busy, move || {
        if let Some(callback) = on_online_run.borrow().as_ref() {
            callback(item, OnlineRunRequest::All);
        }
    });
    append_local_action_item(
        &all,
        &gettext("All"),
        local_action_group,
        RETRIEVE_ALL_ACTION,
    );
    model.append_section(None, &all);

    model
}

fn append_local_action_item(
    menu: &gio::Menu,
    label: &str,
    local_action_group: &str,
    action_name: &str,
) {
    menu.append(
        Some(label),
        Some(&format!("{local_action_group}.{action_name}")),
    );
}

fn add_local_action(
    action_group: &gio::SimpleActionGroup,
    name: &str,
    enabled: bool,
    callback: impl Fn() + 'static,
) {
    let action = gio::SimpleAction::new(name, None);
    action.set_enabled(enabled);
    action.connect_activate(move |_action, _parameter| callback());
    action_group.add_action(&action);
}

fn delete_label_for(item: PlaylistItem) -> String {
    match item {
        PlaylistItem::Folder(_) => gettext("Delete Folder…"),
        PlaylistItem::Playlist(_) => gettext("Delete Playlist"),
        PlaylistItem::SmartPlaylist(_) => gettext("Delete Smart Playlist"),
    }
}

pub(super) fn begin_rename(name_stack: &gtk::Stack, label: &gtk::Label, entry: &gtk::Entry) {
    entry.set_text(&label.text());
    name_stack.set_visible_child_name("entry");
    focus_once_laid_out(entry);
}

/// Give the rename entry the cursor at the end of the next frame, once
/// that frame has laid the entry's row out. Not synchronously: a closing
/// popover (right-click "Rename") still has focus in flight. And not
/// before layout: focusing a list row scrolls it into view, and GTK
/// estimates a row it never allocated at zero height, so a row just
/// appended at the bottom edge would be scrolled to sit just out of view.
fn focus_once_laid_out(entry: &gtk::Entry) {
    // A tick callback is the frame hook that also works on a row being
    // bound, which is not yet in the window. It runs ahead of its frame's
    // layout, so it hands the focus on to that frame's after-paint.
    entry.add_tick_callback(|entry, clock| {
        let handler: Rc<Cell<Option<glib::SignalHandlerId>>> = Rc::default();
        let entry = entry.clone();
        let handler_for_paint = handler.clone();
        let id = clock.connect_after_paint(move |clock| {
            if let Some(id) = handler_for_paint.take() {
                clock.disconnect(id);
            }
            entry.grab_focus();
            entry.select_region(0, -1);
        });
        handler.set(Some(id));
        glib::ControlFlow::Break
    });
}

fn cancel_rename(name_stack: &gtk::Stack, label: &gtk::Label, entry: &gtk::Entry) {
    entry.set_text(&label.text());
    name_stack.set_visible_child_name("label");
}

fn commit_rename(
    name_stack: &gtk::Stack,
    label: &gtk::Label,
    entry: &gtk::Entry,
    item: PlaylistItem,
    on_rename: &RenameCallbackHolder,
) {
    let new_name = entry.text().to_string();
    let trimmed = new_name.trim();
    if trimmed.is_empty() || trimmed == label.text().as_str() {
        cancel_rename(name_stack, label, entry);
        return;
    }
    name_stack.set_visible_child_name("label");
    if let Some(callback) = on_rename.borrow().as_ref() {
        callback(item, trimmed.to_owned());
    }
}

/// Wire a row's rename entry once, when the row is set up. The list
/// rebinds the row to other items as it scrolls and updates, so the
/// handlers read the item the row shows when they fire. They hold the
/// entry's stack and label weakly: the stack owns the entry.
pub(super) fn attach_rename_entry_signals(
    entry: &gtk::Entry,
    name_stack: &gtk::Stack,
    label: &gtk::Label,
    list_item: &gtk::ListItem,
    on_rename: RenameCallbackHolder,
) {
    let name_stack = name_stack.downgrade();
    let label = label.downgrade();
    let list_item = list_item.downgrade();

    let name_stack_for_activate = name_stack.clone();
    let label_for_activate = label.clone();
    let list_item_for_activate = list_item.clone();
    let on_rename_for_activate = on_rename.clone();
    entry.connect_activate(move |entry| {
        let (Some(name_stack), Some(label), Some(item)) = (
            name_stack_for_activate.upgrade(),
            label_for_activate.upgrade(),
            bound_playlist_item(&list_item_for_activate),
        ) else {
            return;
        };
        commit_rename(&name_stack, &label, entry, item, &on_rename_for_activate);
    });

    let key_controller = gtk::EventControllerKey::new();
    let name_stack_for_escape = name_stack.clone();
    let label_for_escape = label.clone();
    key_controller.connect_key_pressed(move |controller, key, _keycode, _state| {
        if key != gdk::Key::Escape {
            return glib::Propagation::Proceed;
        }
        let (Some(name_stack), Some(label), Some(entry)) = (
            name_stack_for_escape.upgrade(),
            label_for_escape.upgrade(),
            controller.widget().and_downcast::<gtk::Entry>(),
        ) else {
            return glib::Propagation::Proceed;
        };
        cancel_rename(&name_stack, &label, &entry);
        glib::Propagation::Stop
    });
    entry.add_controller(key_controller);

    let focus_controller = gtk::EventControllerFocus::new();
    focus_controller.connect_leave(move |controller| {
        let (Some(name_stack), Some(label), Some(entry)) = (
            name_stack.upgrade(),
            label.upgrade(),
            controller.widget().and_downcast::<gtk::Entry>(),
        ) else {
            return;
        };
        if name_stack.visible_child_name().as_deref() != Some("entry") {
            return;
        }
        let Some(item) = bound_playlist_item(&list_item) else {
            return;
        };
        commit_rename(&name_stack, &label, &entry, item, &on_rename);
    });
    entry.add_controller(focus_controller);
}

/// Wire a row's name to open its rename entry on a slow click: a plain
/// click on the row already selected, not followed by a second click that
/// would play it instead. See [`crate::slow_click`].
///
/// The gesture runs in the capture phase, ahead of the list's own, which
/// selects the row only on release: `is_selected()` on press therefore
/// tells whether the row was selected before this click. It never claims,
/// so selection, activation and drags are untouched.
pub(super) fn attach_slow_click_rename(
    name_stack: &gtk::Stack,
    label: &gtk::Label,
    entry: &gtk::Entry,
    list_item: &gtk::ListItem,
    slow_click: SlowClick,
) {
    let gesture = gtk::GestureClick::new();
    gesture.set_button(gdk::BUTTON_PRIMARY);
    gesture.set_propagation_phase(gtk::PropagationPhase::Capture);

    // The item of the already-selected row a plain press landed on.
    let pressed: Rc<RefCell<Option<glib::Object>>> = Rc::default();

    let pressed_on_press = pressed.clone();
    let slow_click_on_press = slow_click.clone();
    let name_stack_on_press = name_stack.downgrade();
    let list_item_on_press = list_item.downgrade();
    gesture.connect_pressed(move |gesture, n_press, _x, _y| {
        pressed_on_press.borrow_mut().take();
        if n_press >= 2 {
            // A double-click's second press: it plays the row instead.
            slow_click_on_press.cancel();
            return;
        }
        if gesture
            .current_event_state()
            .intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
        {
            return;
        }
        let (Some(name_stack), Some(list_item)) =
            (name_stack_on_press.upgrade(), list_item_on_press.upgrade())
        else {
            return;
        };
        if name_stack.visible_child_name().as_deref() == Some("entry") || !list_item.is_selected() {
            return;
        }
        *pressed_on_press.borrow_mut() = list_item.item();
    });

    let name_stack_weak = name_stack.downgrade();
    let label = label.downgrade();
    let entry = entry.downgrade();
    let list_item = list_item.downgrade();
    gesture.connect_released(move |_gesture, n_press, _x, _y| {
        let Some(armed_item) = pressed.borrow_mut().take() else {
            return;
        };
        if n_press != 1 {
            return;
        }
        let name_stack = name_stack_weak.clone();
        let label = label.clone();
        let entry = entry.clone();
        let list_item = list_item.clone();
        slow_click.arm(move || {
            let (Some(name_stack), Some(label), Some(entry), Some(list_item)) = (
                name_stack.upgrade(),
                label.upgrade(),
                entry.upgrade(),
                list_item.upgrade(),
            ) else {
                return;
            };
            // Still the row clicked, still selected: the list rebinds rows
            // as it updates, and a click elsewhere moves the selection.
            if !list_item.is_selected() || list_item.item().as_ref() != Some(&armed_item) {
                return;
            }
            // The click focused the list. If focus has left it since, the
            // user moved on, and the entry would pull their typing back.
            if !focus_within_list(name_stack.upcast_ref()) {
                return;
            }
            begin_rename(&name_stack, &label, &entry);
        });
    });

    name_stack.add_controller(gesture);
}

/// Whether the keyboard focus is in the list `widget` is a row of.
fn focus_within_list(widget: &gtk::Widget) -> bool {
    let Some(list) = widget.ancestor(gtk::ListView::static_type()) else {
        return false;
    };
    widget
        .root()
        .and_then(|root| root.focus())
        .is_some_and(|focus| focus == list || focus.is_ancestor(&list))
}

/// Ask before deleting `item`, then hand it to the delete callback.
pub(super) fn confirm_and_delete(
    anchor: &gtk::Widget,
    item: PlaylistItem,
    current_name: String,
    on_delete: ItemCallbackHolder,
) {
    let Some(root) = anchor.root() else {
        return;
    };
    let Ok(parent_window) = root.downcast::<gtk::Window>() else {
        return;
    };

    let (title, detail) = match item {
        PlaylistItem::Folder(_) => (
            gettext("Delete Folder"),
            gettext(
                "\"{current_name}\" will be deleted along with every playlist, smart playlist, and folder inside it. This cannot be undone.",
            ),
        ),
        PlaylistItem::Playlist(_) => (
            gettext("Delete Playlist"),
            gettext(
                "\"{current_name}\" will be removed from the sidebar. The tracks themselves stay in your library.",
            ),
        ),
        PlaylistItem::SmartPlaylist(_) => (
            gettext("Delete Smart Playlist"),
            gettext(
                "\"{current_name}\" will be removed from the sidebar. The tracks it currently matches stay in your library.",
            ),
        ),
    };
    let detail = tr_format!(detail, current_name = current_name);

    crate::confirmation::show_confirmation_alert(
        &parent_window,
        &title,
        &detail,
        &title,
        move || {
            if let Some(callback) = on_delete.borrow().as_ref() {
                callback(item);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use std::{
        cell::{Cell, RefCell},
        rc::Rc,
        time::Duration,
    };

    use gtk::prelude::*;
    use gtk::{gio, glib};
    use sustain_app_runtime::{
        AnalysisCapability, AnalysisRunRequest, OnlineCapability, OnlineRunRequest,
        PlaylistFolderId, PlaylistId, PlaylistItem, SmartPlaylistId,
    };

    use super::{
        ANALYZE_ALL_ACTION, ANALYZE_AUDIO_ACTION, ANALYZE_BPM_ACTION, ANALYZE_KEY_ACTION,
        RETRIEVE_ALL_ACTION, RETRIEVE_ARTWORK_ACTION, RETRIEVE_LYRICS_ACTION, RETRIEVE_TAGS_ACTION,
        ROW_CONTEXT_ACTION_GROUP, RenameCallbackHolder, SidebarRowActions, SidebarRowContext,
        attach_rename_entry_signals, playlist_row_context_popover, popup_row_context_menu,
        row_context_menu_model,
    };
    use sustain_app_runtime::PlaylistTreeNode;

    #[test]
    fn playlist_row_context_popover_uses_nested_submenus() {
        crate::test_support::with_gtk(|| {
            let popover = playlist_row_context_popover();
            assert_eq!(
                popover.flags(),
                gtk::PopoverMenuFlags::NESTED,
                "playlist row context menus should use desktop nested submenus"
            );
        });
    }

    #[test]
    fn playlist_row_context_model_contains_run_submenus_for_playlists() {
        crate::test_support::with_gtk(|| {
            let context = row_context(PlaylistItem::Playlist(playlist_id(5)));
            let action_group = gio::SimpleActionGroup::new();
            let anchor = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let menu = row_context_menu_model(
                &context,
                &action_group,
                ROW_CONTEXT_ACTION_GROUP,
                anchor.upcast_ref(),
            );

            assert_eq!(menu.n_items(), 2);
            let edit_section = menu
                .item_link(0, "section")
                .expect("playlist rows include an edit section");
            assert_menu_item_action(
                &edit_section,
                0,
                "Duplicate",
                "playlist-row-context.duplicate",
            );
            assert_menu_item_action(&edit_section, 1, "Rename", "playlist-row-context.rename");
            assert_menu_item_action(
                &edit_section,
                2,
                "Delete Playlist",
                "playlist-row-context.delete",
            );

            let run_section = menu
                .item_link(1, "section")
                .expect("playlist rows include a run section");
            assert_eq!(run_section.n_items(), 2);
            assert_menu_item_label(&run_section, 0, "Analyze…");
            assert_menu_item_label(&run_section, 1, "Retrieve…");

            let analyze = run_section
                .item_link(0, "submenu")
                .expect("Analyze is a nested submenu");
            assert_menu_item_action(&analyze, 0, "BPM", "playlist-row-context.analyze-bpm");
            assert_menu_item_action(&analyze, 1, "Key", "playlist-row-context.analyze-key");
            assert_menu_item_action(&analyze, 2, "Audio", "playlist-row-context.analyze-audio");
            assert!(
                analyze.item_attribute_value(0, "custom", None).is_none(),
                "playlist row submenus must be model-backed, not custom-child placeholders"
            );
            let analyze_all = analyze
                .item_link(3, "section")
                .expect("Analyze All is separated from individual capabilities");
            assert_menu_item_action(&analyze_all, 0, "All", "playlist-row-context.analyze-all");

            let retrieve = run_section
                .item_link(1, "submenu")
                .expect("Retrieve is a nested submenu");
            assert_menu_item_action(
                &retrieve,
                0,
                "Lyrics",
                "playlist-row-context.retrieve-lyrics",
            );
            assert_menu_item_action(&retrieve, 1, "Tags", "playlist-row-context.retrieve-tags");
            assert_menu_item_action(
                &retrieve,
                2,
                "Artwork",
                "playlist-row-context.retrieve-artwork",
            );
            let retrieve_all = retrieve
                .item_link(3, "section")
                .expect("Retrieve All is separated from individual capabilities");
            assert_menu_item_action(&retrieve_all, 0, "All", "playlist-row-context.retrieve-all");
        });
    }

    #[test]
    fn folder_row_context_model_does_not_offer_run_submenus() {
        crate::test_support::with_gtk(|| {
            let context = row_context(PlaylistItem::Folder(folder_id(7)));
            let action_group = gio::SimpleActionGroup::new();
            let anchor = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let menu = row_context_menu_model(
                &context,
                &action_group,
                ROW_CONTEXT_ACTION_GROUP,
                anchor.upcast_ref(),
            );

            assert_eq!(menu.n_items(), 1);
            let edit_section = menu
                .item_link(0, "section")
                .expect("folder rows include an edit section");
            assert_menu_item_action(&edit_section, 0, "Rename", "playlist-row-context.rename");
            assert_menu_item_action(
                &edit_section,
                1,
                "Delete Folder…",
                "playlist-row-context.delete",
            );
        });
    }

    #[test]
    fn playlist_row_context_analysis_actions_invoke_callbacks_and_reflect_global_toggles() {
        crate::test_support::with_gtk(|| {
            let context = row_context(PlaylistItem::Playlist(playlist_id(11)));
            let received = Rc::new(RefCell::new(None));
            let received_for_callback = received.clone();
            context
                .actions
                .on_analysis_run
                .replace(Some(Rc::new(move |item, request| {
                    received_for_callback.replace(Some((item, request)));
                })));
            context
                .actions
                .analysis_enabled_query
                .replace(Some(Rc::new(|capability| {
                    capability == AnalysisCapability::Bpm
                })));

            let action_group = gio::SimpleActionGroup::new();
            let anchor = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let _menu = row_context_menu_model(
                &context,
                &action_group,
                ROW_CONTEXT_ACTION_GROUP,
                anchor.upcast_ref(),
            );

            assert_action_enabled(&action_group, ANALYZE_BPM_ACTION, false);
            assert_action_enabled(&action_group, ANALYZE_KEY_ACTION, true);
            assert_action_enabled(&action_group, ANALYZE_AUDIO_ACTION, true);
            assert_action_enabled(&action_group, ANALYZE_ALL_ACTION, true);

            action_group.activate_action(ANALYZE_KEY_ACTION, None::<&glib::Variant>);
            assert_eq!(
                *received.borrow(),
                Some((
                    PlaylistItem::Playlist(playlist_id(11)),
                    AnalysisRunRequest::Single(AnalysisCapability::Key),
                ))
            );

            action_group.activate_action(ANALYZE_ALL_ACTION, None::<&glib::Variant>);
            assert_eq!(
                *received.borrow(),
                Some((
                    PlaylistItem::Playlist(playlist_id(11)),
                    AnalysisRunRequest::All
                ))
            );
        });
    }

    #[test]
    fn playlist_row_context_retrieve_actions_disable_while_busy() {
        crate::test_support::with_gtk(|| {
            let context = row_context(PlaylistItem::SmartPlaylist(smart_playlist_id(13)));
            context
                .actions
                .online_busy_query
                .replace(Some(Rc::new(|| true)));

            let action_group = gio::SimpleActionGroup::new();
            let anchor = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let _menu = row_context_menu_model(
                &context,
                &action_group,
                ROW_CONTEXT_ACTION_GROUP,
                anchor.upcast_ref(),
            );

            assert_action_enabled(&action_group, RETRIEVE_LYRICS_ACTION, false);
            assert_action_enabled(&action_group, RETRIEVE_TAGS_ACTION, false);
            assert_action_enabled(&action_group, RETRIEVE_ARTWORK_ACTION, false);
            assert_action_enabled(&action_group, RETRIEVE_ALL_ACTION, false);
        });
    }

    #[test]
    fn playlist_row_context_retrieve_action_invokes_callback_when_idle() {
        crate::test_support::with_gtk(|| {
            let context = row_context(PlaylistItem::SmartPlaylist(smart_playlist_id(17)));
            let received = Rc::new(RefCell::new(None));
            let received_for_callback = received.clone();
            context
                .actions
                .on_online_run
                .replace(Some(Rc::new(move |item, request| {
                    received_for_callback.replace(Some((item, request)));
                })));
            context
                .actions
                .online_busy_query
                .replace(Some(Rc::new(|| false)));

            let action_group = gio::SimpleActionGroup::new();
            let anchor = gtk::Box::new(gtk::Orientation::Vertical, 0);
            let _menu = row_context_menu_model(
                &context,
                &action_group,
                ROW_CONTEXT_ACTION_GROUP,
                anchor.upcast_ref(),
            );

            assert_action_enabled(&action_group, RETRIEVE_ARTWORK_ACTION, true);
            action_group.activate_action(RETRIEVE_ARTWORK_ACTION, None::<&glib::Variant>);
            assert_eq!(
                *received.borrow(),
                Some((
                    PlaylistItem::SmartPlaylist(smart_playlist_id(17)),
                    OnlineRunRequest::Single(OnlineCapability::Artwork),
                ))
            );

            action_group.activate_action(RETRIEVE_ALL_ACTION, None::<&glib::Variant>);
            assert_eq!(
                *received.borrow(),
                Some((
                    PlaylistItem::SmartPlaylist(smart_playlist_id(17)),
                    OnlineRunRequest::All,
                ))
            );
        });
    }

    #[test]
    fn playlist_row_context_popup_with_submenus_does_not_panic() {
        crate::test_support::with_gtk(|| {
            let window = gtk::Window::new();
            let anchor = gtk::Box::new(gtk::Orientation::Vertical, 0);
            window.set_child(Some(&anchor));
            window.present();

            let context = row_context(PlaylistItem::Playlist(playlist_id(19)));
            popup_row_context_menu(anchor.upcast_ref(), context, 0.0, 0.0);
            let popover = descendant_of_type(anchor.upcast_ref(), "GtkPopoverMenu")
                .expect("playlist row context popover was parented to the anchor");
            popover
                .downcast::<gtk::Popover>()
                .expect("GtkPopoverMenu is a GtkPopover")
                .popdown();

            let ctx = glib::MainContext::default();
            while ctx.iteration(false) {}
            window.destroy();
        });
    }

    #[test]
    fn a_row_rebound_to_another_item_renames_only_that_item() {
        crate::test_support::with_gtk(|| {
            let renamed: Rc<RefCell<Vec<(PlaylistItem, String)>>> = Rc::default();
            let renamed_for_callback = renamed.clone();
            let on_rename: RenameCallbackHolder = Rc::new(RefCell::new(Some(Rc::new(
                move |item: PlaylistItem, name: String| {
                    renamed_for_callback.borrow_mut().push((item, name));
                },
            ))));
            let factory = gtk::SignalListItemFactory::new();
            factory.connect_setup(move |_factory, list_item| {
                let list_item = list_item
                    .downcast_ref::<gtk::ListItem>()
                    .expect("a list item");
                let name_stack = gtk::Stack::new();
                let label = gtk::Label::new(None);
                let entry = gtk::Entry::new();
                name_stack.add_named(&label, Some("label"));
                name_stack.add_named(&entry, Some("entry"));
                list_item.set_child(Some(&name_stack));
                attach_rename_entry_signals(
                    &entry,
                    &name_stack,
                    &label,
                    list_item,
                    on_rename.clone(),
                );
            });
            factory.connect_bind(|_factory, list_item| {
                let list_item = list_item
                    .downcast_ref::<gtk::ListItem>()
                    .expect("a list item");
                let name = list_item
                    .item()
                    .and_downcast::<gtk::TreeListRow>()
                    .and_then(|row| row.item())
                    .and_downcast::<glib::BoxedAnyObject>()
                    .expect("a sidebar row")
                    .borrow::<PlaylistTreeNode>()
                    .name
                    .clone();
                let name_stack = list_item
                    .child()
                    .and_downcast::<gtk::Stack>()
                    .expect("the row's name stack");
                name_stack
                    .child_by_name("label")
                    .and_downcast::<gtk::Label>()
                    .expect("the row's label")
                    .set_text(&name);
                name_stack.set_visible_child_name("label");
            });
            let sidebar_row = |id: i64, name: &str| {
                glib::BoxedAnyObject::new(PlaylistTreeNode {
                    name: name.to_owned(),
                    item: PlaylistItem::Playlist(playlist_id(id)),
                })
            };
            // More rows than a list keeps widgets for, so scrolling to the
            // end hands the top rows' widgets on to other items.
            let store = gio::ListStore::new::<glib::BoxedAnyObject>();
            for id in 1..=1000 {
                store.append(&sidebar_row(id, &format!("Row {id}")));
            }
            let tree = gtk::TreeListModel::new(store, false, false, |_| None);
            let list_view =
                gtk::ListView::new(Some(gtk::NoSelection::new(Some(tree))), Some(factory));
            let scrolled = gtk::ScrolledWindow::new();
            scrolled.set_child(Some(&list_view));
            let window = gtk::Window::new();
            window.set_default_size(200, 300);
            window.set_child(Some(&scrolled));
            window.present();
            let settle = || {
                let context = glib::MainContext::default();
                for _ in 0..200 {
                    if !context.iteration(false) {
                        break;
                    }
                }
            };
            settle();
            // Not the first row: the list keeps the widget of the row its
            // keyboard focus is on, which starts there.
            let name_stack = list_view
                .first_child()
                .and_then(|row| row.next_sibling())
                .and_then(|row| row.first_child())
                .and_downcast::<gtk::Stack>()
                .expect("a bound row");
            let label = name_stack
                .child_by_name("label")
                .and_downcast::<gtk::Label>()
                .expect("the row's label");
            assert_eq!(label.text(), "Row 2");

            list_view.scroll_to(999, gtk::ListScrollFlags::NONE, None);
            let context = glib::MainContext::default();
            let timed_out = Rc::new(Cell::new(false));
            let timed_out_for_timer = timed_out.clone();
            let timer = glib::timeout_add_local_once(Duration::from_secs(5), move || {
                timed_out_for_timer.set(true)
            });
            while label.text() == "Row 2" && !timed_out.get() {
                context.iteration(true);
            }
            if !timed_out.get() {
                timer.remove();
            }
            let shown_id: i64 = label
                .text()
                .strip_prefix("Row ")
                .and_then(|id| id.parse().ok())
                .expect("the widget shows another row");
            assert_ne!(shown_id, 2, "the list hands the widget on to another item");
            let entry = name_stack
                .child_by_name("entry")
                .and_downcast::<gtk::Entry>()
                .expect("the row's rename entry");
            name_stack.set_visible_child_name("entry");
            entry.set_text("Renamed");
            entry.emit_activate();

            assert_eq!(
                *renamed.borrow(),
                vec![(
                    PlaylistItem::Playlist(playlist_id(shown_id)),
                    "Renamed".to_owned()
                )]
            );
            window.destroy();
        });
    }

    fn row_context(item: PlaylistItem) -> SidebarRowContext {
        let name_stack = gtk::Stack::new();
        let label = gtk::Label::new(Some("Playlist"));
        let entry = gtk::Entry::new();
        name_stack.add_named(&label, Some("label"));
        name_stack.add_named(&entry, Some("entry"));
        name_stack.set_visible_child_name("label");

        SidebarRowContext {
            item,
            current_name: "Playlist".to_owned(),
            actions: SidebarRowActions {
                name_stack,
                label,
                entry,
                on_duplicate: Rc::new(RefCell::new(None)),
                on_delete: Rc::new(RefCell::new(None)),
                on_edit_smart_playlist: Rc::new(RefCell::new(None)),
                on_analysis_run: Rc::new(RefCell::new(None)),
                on_online_run: Rc::new(RefCell::new(None)),
                analysis_enabled_query: Rc::new(RefCell::new(None)),
                online_busy_query: Rc::new(RefCell::new(None)),
                list_player: Rc::new(RefCell::new(None)),
            },
        }
    }

    fn assert_action_enabled(
        action_group: &gio::SimpleActionGroup,
        action_name: &str,
        expected: bool,
    ) {
        let action = action_group
            .lookup_action(action_name)
            .expect("row context action should be registered");
        assert_eq!(action.is_enabled(), expected);
    }

    fn assert_menu_item_label(menu: &impl IsA<gio::MenuModel>, index: i32, expected: &str) {
        assert_eq!(
            menu.item_attribute_value(index, "label", Some(glib::VariantTy::STRING))
                .and_then(|value| value.get::<String>()),
            Some(expected.to_owned())
        );
    }

    fn assert_menu_item_action(
        menu: &impl IsA<gio::MenuModel>,
        index: i32,
        expected_label: &str,
        expected_action: &str,
    ) {
        assert_menu_item_label(menu, index, expected_label);
        assert_eq!(
            menu.item_attribute_value(index, "action", Some(glib::VariantTy::STRING))
                .and_then(|value| value.get::<String>()),
            Some(expected_action.to_owned())
        );
    }

    fn playlist_id(value: i64) -> PlaylistId {
        PlaylistId::new(value).expect("positive playlist id")
    }

    fn smart_playlist_id(value: i64) -> SmartPlaylistId {
        SmartPlaylistId::new(value).expect("positive smart playlist id")
    }

    fn folder_id(value: i64) -> PlaylistFolderId {
        PlaylistFolderId::new(value).expect("positive playlist folder id")
    }

    fn descendant_of_type(widget: &gtk::Widget, type_name: &str) -> Option<gtk::Widget> {
        let mut child = widget.first_child();
        while let Some(widget) = child {
            if widget.type_().name() == type_name {
                return Some(widget);
            }
            if let Some(found) = descendant_of_type(&widget, type_name) {
                return Some(found);
            }
            child = widget.next_sibling();
        }
        None
    }
}
