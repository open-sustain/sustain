// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The Retrieve buttons of the Details and Lyrics tabs (#482): each looks
//! the shown track up online and puts what it finds in the form, where
//! the user sees it before OK saves it or Cancel leaves it.

use std::{
    cell::RefCell,
    rc::{Rc, Weak},
};

use gtk::glib;
use gtk::prelude::*;
use sustain_app_runtime::{
    ApplicationRuntimeResult, CandidateCompletion, LyricsFetchOutcome, NotificationCategory,
    NotificationSeverity, TagsFetchOutcome, TrackMetadata,
};
use sustain_i18n::gettext;

use super::{DETAILS_PAGE, DialogCursor, DialogPages};
use crate::command_controller::SharedCommandController;

/// Connect the Retrieve buttons of `pages`. The handlers reach the pages
/// that own the buttons weakly (#370).
pub(super) fn connect_retrieve_buttons(
    pages: &Rc<DialogPages>,
    cursor: &Rc<RefCell<DialogCursor>>,
    command_controller: &SharedCommandController,
) {
    let lookup = Rc::new(Lookup {
        pages: Rc::downgrade(pages),
        cursor: cursor.clone(),
        command_controller: command_controller.clone(),
    });
    {
        let lookup = lookup.clone();
        pages
            .details
            .retrieve_button
            .connect_clicked(move |button| lookup.retrieve_tags(button));
    }
    pages
        .lyrics
        .retrieve_button
        .connect_clicked(move |button| lookup.retrieve_lyrics(button));
}

struct Lookup {
    pages: Weak<DialogPages>,
    cursor: Rc<RefCell<DialogCursor>>,
    command_controller: SharedCommandController,
}

impl Lookup {
    fn retrieve_tags(&self, button: &gtk::Button) {
        self.retrieve(
            button,
            NotificationCategory::TagsFetch,
            gettext("Retrieving tags…"),
            |runtime, metadata, completion| runtime.fetch_tags_candidate(metadata, completion),
            |pages, outcome| match outcome {
                TagsFetchOutcome::Filled(found) => {
                    pages.details.fill_empty(&found);
                    None
                }
                TagsFetchOutcome::NothingMissing => Some((
                    NotificationSeverity::Info,
                    gettext("This track has every tag Retrieve fills."),
                )),
                TagsFetchOutcome::NoMatch => Some((
                    NotificationSeverity::Info,
                    gettext("No tags found for this track."),
                )),
                TagsFetchOutcome::Failed => Some((
                    NotificationSeverity::Error,
                    gettext("Could not retrieve tags."),
                )),
            },
        );
    }

    fn retrieve_lyrics(&self, button: &gtk::Button) {
        self.retrieve(
            button,
            NotificationCategory::LyricsFetch,
            gettext("Retrieving lyrics…"),
            |runtime, metadata, completion| runtime.fetch_lyrics_candidate(&metadata, completion),
            |pages, outcome| match outcome {
                LyricsFetchOutcome::Fetched(lyrics) => {
                    pages.lyrics.show_found(&lyrics);
                    None
                }
                LyricsFetchOutcome::NoMatch => Some((
                    NotificationSeverity::Info,
                    gettext("No lyrics found for this track."),
                )),
                LyricsFetchOutcome::Failed => Some((
                    NotificationSeverity::Error,
                    gettext("Could not retrieve lyrics."),
                )),
            },
        );
    }

    /// Look up the track as the form shows it, unsaved edits included,
    /// through `request`, then give the outcome to `show`. The outcome is
    /// for that form only: a track left for another while the lookup ran
    /// is not touched, and nothing is said about it; a form edited
    /// meanwhile is not touched either, so neither what was typed nor
    /// what the lookup was asked for is lost, and the user is told.
    /// `show` returns what to tell the user, if anything.
    fn retrieve<Outcome: Send + 'static>(
        &self,
        button: &gtk::Button,
        category: NotificationCategory,
        progress: String,
        request: impl FnOnce(
            &sustain_app_runtime::ApplicationRuntime,
            TrackMetadata,
            CandidateCompletion<Outcome>,
        ) -> ApplicationRuntimeResult<()>,
        show: impl FnOnce(&DialogPages, Outcome) -> Option<(NotificationSeverity, String)> + 'static,
    ) {
        let Some(pages) = self.pages.upgrade() else {
            return;
        };
        let track_id = self.cursor.borrow().current_track.id;
        let metadata = match pages.form_metadata(&self.cursor.borrow()) {
            Ok(metadata) => metadata,
            Err(invalid) => {
                pages.refuse(DETAILS_PAGE, invalid, &self.command_controller);
                return;
            }
        };
        let requested_form = metadata.clone();
        let runtime = self.command_controller.runtime();
        let (sender, receiver) = async_channel::bounded::<Outcome>(1);
        let requested = request(
            &runtime.borrow(),
            metadata,
            // The receiver lives on the main loop until it gets this
            // outcome; a send failure just means it closed first.
            Box::new(move |outcome| {
                let _ = sender.send_blocking(outcome);
            }),
        );
        if let Err(error) = requested {
            self.command_controller.report_command_error(&error);
            return;
        }
        button.set_sensitive(false);
        let notification_id = runtime.borrow_mut().push_persistent_notification(
            category,
            NotificationSeverity::Info,
            progress,
            false,
        );
        let pages = self.pages.clone();
        let cursor = self.cursor.clone();
        let button = button.downgrade();
        glib::MainContext::default().spawn_local(async move {
            let outcome = receiver.recv().await;
            runtime.borrow_mut().dismiss_notification(notification_id);
            if let Some(button) = button.upgrade() {
                button.set_sensitive(true);
            }
            let (Ok(outcome), Some(pages)) = (outcome, pages.upgrade()) else {
                return;
            };
            let cursor = cursor.borrow();
            if cursor.current_track.id != track_id {
                return;
            }
            let notice = if pages.form_metadata(&cursor).ok() == Some(requested_form) {
                drop(cursor);
                show(&pages, outcome)
            } else {
                Some((
                    NotificationSeverity::Info,
                    gettext(
                        "The song's details changed during the lookup, so nothing was filled in.",
                    ),
                ))
            };
            if let Some((severity, body)) = notice {
                runtime
                    .borrow_mut()
                    .push_ephemeral_notification(category, severity, body);
            }
        });
    }
}
