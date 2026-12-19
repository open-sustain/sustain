// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Playback of a whole list — a playlist, folder or album — as its Play
//! and Shuffle controls start it, and the Play / Shuffle / Play Next /
//! Add to Queue menu section that sidebar playlists and album covers
//! share.

use std::rc::Rc;

use gtk::gio;
use gtk::prelude::*;
use sustain_app_runtime::{
    ApplicationCommand, PlaybackCommand, PlaybackQueueRequest, PlaybackQueueSource, PlaylistItem,
};
use sustain_i18n::{gettext, pgettext};

use crate::{PlaybackChangedCallback, command_controller::SharedCommandController};

/// Play a whole list from its start, in order or shuffled (see
/// [`PlaybackCommand::PlayList`]).
pub(crate) fn play_list(
    command_controller: &SharedCommandController,
    queue: PlaybackQueueRequest,
    shuffle: bool,
    playback_changed: &PlaybackChangedCallback,
) {
    if command_controller.dispatch_succeeded(ApplicationCommand::Playback(
        PlaybackCommand::PlayList { queue, shuffle },
    )) {
        playback_changed();
    }
}

/// What a list's menu does with the list.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ListPlaybackAction {
    Play,
    Shuffle,
    PlayNext,
    AddToQueue,
}

impl ListPlaybackAction {
    const ALL: [Self; 4] = [Self::Play, Self::Shuffle, Self::PlayNext, Self::AddToQueue];

    fn action_name(self) -> &'static str {
        match self {
            Self::Play => "list-play",
            Self::Shuffle => "list-shuffle",
            Self::PlayNext => "list-play-next",
            Self::AddToQueue => "list-add-to-queue",
        }
    }

    fn label(self) -> String {
        match self {
            Self::Play => pgettext("playback control", "Play"),
            Self::Shuffle => pgettext("playback control", "Shuffle"),
            Self::PlayNext => gettext("Play Next"),
            Self::AddToQueue => gettext("Add to Queue"),
        }
    }

    /// Whether the action adds to the queue of the playing track, and
    /// so means nothing while none plays.
    fn enqueues(self) -> bool {
        matches!(self, Self::PlayNext | Self::AddToQueue)
    }
}

/// Plays and enqueues whole lists.
#[derive(Clone)]
pub(crate) struct ListPlayer {
    command_controller: SharedCommandController,
    playback_changed: PlaybackChangedCallback,
}

impl ListPlayer {
    pub(crate) fn new(
        command_controller: &SharedCommandController,
        playback_changed: &PlaybackChangedCallback,
    ) -> Self {
        Self {
            command_controller: command_controller.clone(),
            playback_changed: playback_changed.clone(),
        }
    }

    pub(crate) fn perform(&self, queue: PlaybackQueueRequest, action: ListPlaybackAction) {
        let command = match action {
            ListPlaybackAction::Play | ListPlaybackAction::Shuffle => {
                play_list(
                    &self.command_controller,
                    queue,
                    action == ListPlaybackAction::Shuffle,
                    &self.playback_changed,
                );
                return;
            }
            ListPlaybackAction::PlayNext => PlaybackCommand::EnqueueNext(queue.ordered_track_ids),
            ListPlaybackAction::AddToQueue => PlaybackCommand::EnqueueLast(queue.ordered_track_ids),
        };
        let _result = self
            .command_controller
            .dispatch(ApplicationCommand::Playback(command));
    }

    /// A sidebar playlist, smart playlist or folder as a whole, in its own
    /// order, whatever the shown view filters or sorts. `None` once the
    /// item is gone.
    pub(crate) fn playlist_item_queue(&self, item: PlaylistItem) -> Option<PlaybackQueueRequest> {
        let ordered_track_ids = self
            .command_controller
            .runtime()
            .borrow()
            .playlist_item_track_ids(item)?;
        Some(PlaybackQueueRequest {
            source: PlaybackQueueSource::of_playlist_item(item),
            ordered_track_ids,
        })
    }

    /// The menu section acting on the list `queue` resolves when an item
    /// is picked, its actions added to `action_group`, which the menu
    /// reaches as `group_name`. Play Next and Add to Queue are left out
    /// while no track plays, as in a track's menu.
    pub(crate) fn menu_section(
        &self,
        action_group: &gio::SimpleActionGroup,
        group_name: &str,
        queue: Rc<dyn Fn() -> Option<PlaybackQueueRequest>>,
    ) -> gio::Menu {
        let can_enqueue = self
            .command_controller
            .runtime()
            .borrow()
            .playback_queue_current_track_id()
            .is_some();
        let section = gio::Menu::new();
        for action in ListPlaybackAction::ALL {
            if action.enqueues() && !can_enqueue {
                continue;
            }
            let player = self.clone();
            let queue = queue.clone();
            let simple_action = gio::SimpleAction::new(action.action_name(), None);
            simple_action.connect_activate(move |_, _| {
                if let Some(queue) = queue() {
                    player.perform(queue, action);
                }
            });
            action_group.add_action(&simple_action);
            section.append(
                Some(&action.label()),
                Some(&format!("{group_name}.{}", action.action_name())),
            );
        }
        section
    }

    /// Pop the list's menu up at `x`, `y` in `anchor`.
    pub(crate) fn popup_menu(
        &self,
        anchor: &gtk::Widget,
        x: f64,
        y: f64,
        queue: Rc<dyn Fn() -> Option<PlaybackQueueRequest>>,
    ) {
        let action_group = gio::SimpleActionGroup::new();
        let menu = self.menu_section(&action_group, LIST_MENU_GROUP, queue);
        popup_list_menu(anchor, x, y, &menu, &action_group);
    }
}

/// The name a list's menu reaches its actions by.
pub(crate) const LIST_MENU_GROUP: &str = "list-playback";

/// Pop `menu` up at `x`, `y` in `anchor`, its actions in `action_group`,
/// which it reaches as [`LIST_MENU_GROUP`]. `anchor` lays its children out
/// with a layout manager, as the parent of any menu must (see
/// [`crate::track_context::TrackRowContextMenu::popup_at_parent`]).
pub(crate) fn popup_list_menu(
    anchor: &gtk::Widget,
    x: f64,
    y: f64,
    menu: &gio::Menu,
    action_group: &gio::SimpleActionGroup,
) {
    anchor.insert_action_group(LIST_MENU_GROUP, Some(action_group));
    let popover = gtk::PopoverMenu::from_model(Some(menu));
    popover.set_has_arrow(false);
    popover.set_parent(anchor);
    popover.set_pointing_to(Some(&gtk::gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
    // Unparented once the picked action has run, which follows the
    // closing.
    popover.connect_closed(|popover| {
        let popover = popover.clone();
        gtk::glib::idle_add_local_once(move || popover.unparent());
    });
    popover.popup();
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use gtk::gio;
    use gtk::prelude::*;
    use sustain_app_runtime::{
        PlayableId, PlaybackQueueRequest, PlaybackQueueSource, PlaybackState, TrackId,
    };

    use super::{ListPlaybackAction, ListPlayer};
    use crate::{command_controller::UiCommandController, test_support};

    fn album(ids: &[i64]) -> PlaybackQueueRequest {
        PlaybackQueueRequest {
            source: PlaybackQueueSource::Album,
            ordered_track_ids: ids
                .iter()
                .map(|&id| TrackId::new(id).expect("valid test track id"))
                .collect(),
        }
    }

    fn labels(menu: &gio::Menu) -> Vec<String> {
        (0..menu.n_items())
            .map(|index| {
                menu.item_attribute_value(index, "label", None)
                    .and_then(|label| label.get::<String>())
                    .expect("a labelled item")
            })
            .collect()
    }

    #[test]
    fn a_list_menu_plays_and_enqueues_only_while_a_track_plays() {
        test_support::with_gtk(|| {
            let root = std::env::temp_dir().join(format!(
                "sustain-ui-test-list-playback-{}",
                std::process::id()
            ));
            let runtime = test_support::playable_runtime_with_tracks(
                &root,
                (1..=3)
                    .map(|id| test_support::track(id, &format!("Track {id}")))
                    .collect(),
            );
            let player = ListPlayer::new(
                &Rc::new(UiCommandController::new(runtime.clone())),
                &(Rc::new(|| {}) as crate::PlaybackChangedCallback),
            );
            let menu = |player: &ListPlayer| {
                player.menu_section(
                    &gio::SimpleActionGroup::new(),
                    "list",
                    Rc::new(|| Some(album(&[1]))),
                )
            };
            assert_eq!(labels(&menu(&player)), ["Play", "Shuffle"]);

            player.perform(album(&[1]), ListPlaybackAction::Play);
            assert_eq!(
                runtime.borrow().playback_state().playable(),
                Some(PlayableId::Library(
                    TrackId::new(1).expect("valid test track id")
                ))
            );
            assert_eq!(
                labels(&menu(&player)),
                ["Play", "Shuffle", "Play Next", "Add to Queue"]
            );

            player.perform(album(&[2, 3]), ListPlaybackAction::AddToQueue);
            player.perform(album(&[3]), ListPlaybackAction::PlayNext);
            let upcoming: Vec<PlayableId> = runtime
                .borrow()
                .playback_queue_upcoming_preview(10)
                .iter()
                .map(|entry| entry.track_id())
                .collect();
            assert_eq!(
                upcoming,
                [3, 2].map(|id| PlayableId::Library(TrackId::new(id).expect("valid id")))
            );
            assert!(matches!(
                runtime.borrow().playback_state(),
                PlaybackState::Playing { .. }
            ));
            let _ = std::fs::remove_dir_all(root);
        });
    }
}
