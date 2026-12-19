// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! An album's menu, which its cover offers on a right-click.

use std::rc::Rc;

use gtk::gio;
use gtk::prelude::*;
use sustain_app_runtime::PlaybackQueueRequest;
use sustain_i18n::gettext;

use crate::list_playback::{LIST_MENU_GROUP, ListPlayer, popup_list_menu};
use crate::track_context::{TrackContextActionId, TrackRowContextMenu};

const ALBUM_INFO_ACTION: &str = "album-info";

/// An album's menu: Play, Shuffle, Play Next and Add to Queue, as a
/// playlist's, then Album Info, which opens Song Info for every track of
/// the album, to edit them together (#507).
#[derive(Clone)]
pub(crate) struct AlbumMenu {
    list_player: ListPlayer,
    track_menu: TrackRowContextMenu,
}

impl AlbumMenu {
    /// The menu playing albums through `list_player`, and opening Song
    /// Info as `track_menu` does.
    pub(crate) fn new(list_player: ListPlayer, track_menu: TrackRowContextMenu) -> Self {
        Self {
            list_player,
            track_menu,
        }
    }

    pub(crate) fn list_player(&self) -> &ListPlayer {
        &self.list_player
    }

    /// Pop the menu up at `x`, `y` in `anchor`, which lays its children
    /// out with a layout manager, for the album whose tracks `queue`
    /// resolves when an item is picked.
    pub(crate) fn popup(
        &self,
        anchor: &gtk::Widget,
        x: f64,
        y: f64,
        queue: Rc<dyn Fn() -> Option<PlaybackQueueRequest>>,
    ) {
        let action_group = gio::SimpleActionGroup::new();
        let menu = self.menu_model(&action_group, queue);
        popup_list_menu(anchor, x, y, &menu, &action_group);
    }

    fn menu_model(
        &self,
        action_group: &gio::SimpleActionGroup,
        queue: Rc<dyn Fn() -> Option<PlaybackQueueRequest>>,
    ) -> gio::Menu {
        let menu = gio::Menu::new();
        menu.append_section(
            None,
            &self
                .list_player
                .menu_section(action_group, LIST_MENU_GROUP, queue.clone()),
        );

        let album_info = gio::SimpleAction::new(ALBUM_INFO_ACTION, None);
        let track_menu = self.track_menu.clone();
        album_info.connect_activate(move |_, _| {
            if let Some(queue) = queue() {
                track_menu.run_action(
                    TrackContextActionId::GetInfo,
                    &queue.ordered_track_ids,
                    queue.ordered_track_ids.clone(),
                );
            }
        });
        action_group.add_action(&album_info);
        let info = gio::Menu::new();
        info.append(
            Some(&gettext("Album Info")),
            Some(&format!("{LIST_MENU_GROUP}.{ALBUM_INFO_ACTION}")),
        );
        menu.append_section(None, &info);
        menu
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gtk::gio;
    use gtk::prelude::*;
    use sustain_app_runtime::{PlaybackQueueRequest, PlaybackQueueSource, TrackId};

    use super::AlbumMenu;
    use crate::test_support;
    use crate::track_context::{
        TrackContextAction, TrackContextActionSet, TrackContextInvocationState, TrackRowContextMenu,
    };

    #[test]
    fn album_info_opens_song_info_for_every_track_of_the_album() {
        test_support::with_gtk(|| {
            let runtime = test_support::runtime_with_tracks(Vec::new());
            let opened = Rc::new(RefCell::new(Vec::new()));
            let opened_by_info = opened.clone();
            let track_menu = TrackRowContextMenu::new(
                TrackContextActionSet::new(vec![TrackContextAction::get_info(Rc::new(
                    move |invocation| {
                        opened_by_info
                            .borrow_mut()
                            .push(invocation.selected_track_ids);
                    },
                ))]),
                gtk::Window::new(),
                TrackContextInvocationState::default(),
            );
            let menu = AlbumMenu::new(test_support::list_player(runtime), track_menu);
            let album: Vec<TrackId> = (1..=3)
                .map(|id| TrackId::new(id).expect("valid test track id"))
                .collect();
            let album_for_queue = album.clone();
            let action_group = gio::SimpleActionGroup::new();
            let model = menu.menu_model(
                &action_group,
                Rc::new(move || {
                    Some(PlaybackQueueRequest {
                        source: PlaybackQueueSource::Album,
                        ordered_track_ids: album_for_queue.clone(),
                    })
                }),
            );

            let info = model
                .item_link(1, gio::MENU_LINK_SECTION)
                .expect("an info section after the playback one");
            assert_eq!(
                info.item_attribute_value(0, "label", None)
                    .and_then(|label| label.get::<String>())
                    .as_deref(),
                Some("Album Info")
            );
            action_group.activate_action("album-info", None);
            assert_eq!(*opened.borrow(), vec![album]);
        });
    }
}
