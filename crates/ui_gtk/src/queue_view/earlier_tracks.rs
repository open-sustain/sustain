// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The tracks before the current one, listed from the transport Previous
//! button (#457): the counterpart of the Up Next popover on Next.
//!
//! The list is the queue's own order behind the current track, nearest
//! first: what Previous steps back to, press after press. It is read from
//! the queue in memory, not from the History log, so a track skipped
//! after a second is in it, and it works with History logging off. A
//! track the queue played twice is listed twice; picking a row goes back
//! to that place in the queue, not to the nearest occurrence of its
//! track.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;

use sustain_app_runtime::{ApplicationCommand, PlayableId, PlaybackCommand};
use sustain_i18n::gettext;

use super::{
    QUEUE_CONTENT_WIDTH, hang_from_controls, install_popup_openers, playable_title_and_artist,
    queue_row_artist_label, queue_row_title_label,
};
use crate::{
    PlaybackChangedCallback, SharedRuntime, backdrop_blur::BackdropBlur,
    command_controller::SharedCommandController,
};

/// How many tracks back the list reaches.
const EARLIER_TRACKS_LIMIT: usize = 20;

/// The height past which the list scrolls inside the popover: about ten
/// rows.
const EARLIER_TRACKS_MAX_HEIGHT: i32 = 480;

#[derive(Clone)]
pub(super) struct EarlierTracks {
    runtime: SharedRuntime,
    popover: gtk::Popover,
    list: gtk::ListBox,
    scroller: gtk::ScrolledWindow,
    empty: gtk::Label,
    /// The tracks the rows show, nearest first: row `n` is `n + 1` steps
    /// behind the current track.
    shown: Rc<RefCell<Vec<PlayableId>>>,
}

impl EarlierTracks {
    pub(super) fn new(
        runtime: SharedRuntime,
        command_controller: SharedCommandController,
        playback_changed: PlaybackChangedCallback,
        previous_button: &gtk::Button,
        window: &gtk::Window,
    ) -> Self {
        let popover = gtk::Popover::new();
        popover.add_css_class("queue-popover");
        popover.set_autohide(true);
        popover.set_position(gtk::PositionType::Bottom);
        popover.set_has_arrow(true);
        // Where the queue opens: from the start edge of the transport
        // controls, moved at each opening by `hang_from_controls`.
        popover.set_halign(gtk::Align::Start);

        let list = gtk::ListBox::new();
        list.add_css_class("earlier-tracks-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_activate_on_single_click(true);

        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_propagate_natural_height(true);
        scroller.set_max_content_height(EARLIER_TRACKS_MAX_HEIGHT);
        scroller.set_child(Some(&list));

        let empty = gtk::Label::new(Some(&gettext("No earlier track")));
        empty.add_css_class("queue-empty");
        empty.add_css_class("queue-empty-title");

        let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
        content.add_css_class("queue-popover-content");
        // The queue's width; titles and artists ellipsize within it.
        content.set_width_request(QUEUE_CONTENT_WIDTH);
        content.append(&scroller);
        content.append(&empty);
        popover.set_child(Some(&BackdropBlur::new(&content, window)));
        popover.set_parent(previous_button);
        {
            // A popover attached with `set_parent` must be unparented before
            // its parent is finalized or GTK warns and leaks the surface.
            let popover = popover.clone();
            previous_button.connect_destroy(move |_| {
                if popover.parent().is_some() {
                    popover.unparent();
                }
            });
        }

        let shown = Rc::new(RefCell::new(Vec::new()));
        {
            let shown = shown.clone();
            let popover = popover.downgrade();
            list.connect_row_activated(move |_, row| {
                let Ok(index) = usize::try_from(row.index()) else {
                    return;
                };
                let Some(track_id) = shown.borrow().get(index).copied() else {
                    return;
                };
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
                if command_controller.dispatch_succeeded(ApplicationCommand::Playback(
                    PlaybackCommand::PlayEarlierQueueEntry {
                        steps_back: index + 1,
                        track_id,
                    },
                )) {
                    playback_changed();
                }
            });
        }

        let earlier_tracks = Self {
            runtime,
            popover,
            list,
            scroller,
            empty,
            shown,
        };
        install_popup_openers(previous_button, {
            let earlier_tracks = earlier_tracks.clone();
            let previous_button = previous_button.downgrade();
            Rc::new(move || {
                earlier_tracks.rebuild();
                if let Some(previous_button) = previous_button.upgrade() {
                    hang_from_controls(&earlier_tracks.popover, &previous_button, &previous_button);
                }
                earlier_tracks.popover.popup();
            })
        });
        earlier_tracks
    }

    /// List the tracks now behind the current one, if the popover is
    /// open: playback moving on while it is shifts every row by one.
    pub(super) fn refresh_if_visible(&self) {
        if self.popover.is_visible() {
            self.rebuild();
        }
    }

    fn rebuild(&self) {
        let rows: Vec<_> = {
            let runtime = self.runtime.borrow();
            runtime
                .playback_queue_previous_preview(EARLIER_TRACKS_LIMIT)
                .into_iter()
                .map(|track_id| {
                    let text = playable_title_and_artist(&runtime, track_id).unwrap_or_default();
                    (track_id, text)
                })
                .collect()
        };
        self.list.remove_all();
        for (_, (title, artist)) in &rows {
            self.list.append(&build_row(title, artist));
        }
        self.scroller.set_visible(!rows.is_empty());
        self.empty.set_visible(rows.is_empty());
        self.shown
            .replace(rows.into_iter().map(|(track_id, _)| track_id).collect());
    }
}

/// A row of the list: the queue's title over artist, without the cover.
fn build_row(title: &str, artist: &str) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Vertical, 2);
    let title_label = queue_row_title_label();
    title_label.set_text(title);
    let artist_label = queue_row_artist_label();
    artist_label.set_text(artist);
    row.append(&title_label);
    row.append(&artist_label);
    row
}

#[cfg(test)]
mod tests {
    use gtk::prelude::*;
    use sustain_app_runtime::{
        ApplicationCommand, PlayableId, PlaybackCommand, PlaybackQueueRequest, PlaybackQueueSource,
        TrackId,
    };

    /// The Menu key on Previous lists the tracks before the current one,
    /// nearest first, and a row goes back to its track.
    #[test]
    fn a_row_of_the_list_under_previous_goes_back_to_its_track() {
        crate::test_support::with_gtk(|| {
            let id = |value| TrackId::new(value).expect("valid test track id");
            let root = std::env::temp_dir().join(format!(
                "sustain-ui-test-earlier-tracks-{}",
                std::process::id()
            ));
            let runtime = crate::test_support::playable_runtime_with_tracks(
                &root,
                vec![
                    crate::test_support::track(1, "One"),
                    crate::test_support::track(2, "Two"),
                    crate::test_support::track(3, "Three"),
                ],
            );
            runtime
                .borrow_mut()
                .handle_command(ApplicationCommand::Playback(PlaybackCommand::PlayTrack {
                    track_id: id(3),
                    queue: PlaybackQueueRequest {
                        source: PlaybackQueueSource::Library,
                        ordered_track_ids: vec![id(1), id(2), id(3)],
                    },
                }))
                .expect("the track plays");
            let command_controller: crate::command_controller::SharedCommandController =
                std::rc::Rc::new(crate::command_controller::UiCommandController::new(
                    runtime.clone(),
                ));
            let previous = gtk::Button::new();
            let window = gtk::Window::new();
            window.set_child(Some(&previous));
            window.present();
            let earlier_tracks = super::EarlierTracks::new(
                runtime.clone(),
                command_controller,
                std::rc::Rc::new(|| {}),
                &previous,
                &window,
            );

            let controllers = previous.observe_controllers();
            (0..controllers.n_items())
                .find_map(|index| {
                    controllers
                        .item(index)
                        .and_downcast::<gtk::ShortcutController>()
                })
                .and_then(|keys| keys.item(0).and_downcast::<gtk::Shortcut>())
                .and_then(|shortcut| shortcut.action())
                .expect("the Previous button handles the menu keys")
                .activate(gtk::ShortcutActionFlags::empty(), &previous, None);

            assert!(earlier_tracks.popover.is_visible(), "the list opened");
            let titles: Vec<_> = crate::test_support::descendants(earlier_tracks.list.upcast_ref())
                .into_iter()
                .filter_map(|widget| widget.downcast::<gtk::Label>().ok())
                .filter(|label| label.has_css_class("queue-row-title"))
                .map(|label| label.text().to_string())
                .collect();
            assert_eq!(titles, ["Two", "One"]);

            let farthest = earlier_tracks
                .list
                .row_at_index(1)
                .expect("the row of the first track");
            earlier_tracks
                .list
                .emit_by_name::<()>("row-activated", &[&farthest]);

            assert_eq!(
                runtime.borrow().playback_queue_current_track_id(),
                Some(PlayableId::Library(id(1)))
            );
            assert!(!earlier_tracks.popover.is_visible(), "the list closed");
            window.destroy();
            std::fs::remove_dir_all(&root).expect("the library folder is removed");
        });
    }
}
