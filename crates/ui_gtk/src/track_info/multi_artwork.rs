// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! The artwork row of the multi-track Song Info dialog: one image chosen
//! for every selected track, written on OK with the rest of the dialog's
//! edits through the same tag writer as a single track's artwork.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};
use sustain_app_runtime::{ApplicationCommand, TrackId};
use sustain_artwork::{ArtworkReadError, normalize_artwork, read_artwork_file};
use sustain_i18n::{gettext, ngettext, plural_count, tr_format};

use super::COVER_THUMB_SIZE;
use super::artwork::{ArtworkChangePublisher, set_frame_texture};
use crate::artwork_loader::{ArtworkSource, PrimedArtwork};
use crate::artwork_picker::artwork_file_dialog;
use crate::command_controller::SharedCommandController;

/// The chosen artwork, normalized, and how it shows once written.
struct ChosenArtwork {
    bytes: Vec<u8>,
    decoded: PrimedArtwork,
}

pub(super) struct BatchArtwork {
    pub(super) widget: gtk::Box,
    chosen: Rc<RefCell<Option<ChosenArtwork>>>,
}

impl BatchArtwork {
    pub(super) fn new(
        parent_window: &gtk::Window,
        command_controller: &SharedCommandController,
        file_count: usize,
    ) -> Self {
        let widget = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let frame = gtk::Frame::new(None);
        frame.add_css_class("track-info-artwork-frame");
        frame.set_size_request(COVER_THUMB_SIZE, COVER_THUMB_SIZE);
        frame.set_valign(gtk::Align::Center);
        set_frame_texture(&frame, None, COVER_THUMB_SIZE);
        widget.append(&frame);

        let column = gtk::Box::new(gtk::Orientation::Vertical, 6);
        column.set_valign(gtk::Align::Center);
        let add_button = gtk::Button::with_label(&gettext("Add Artwork\u{2026}"));
        add_button.set_halign(gtk::Align::Start);
        column.append(&add_button);
        let note = gtk::Label::new(Some(&gettext("Each track keeps its own artwork.")));
        note.add_css_class("dim-label");
        note.set_wrap(true);
        note.set_xalign(0.0);
        column.append(&note);
        widget.append(&column);

        let chosen = Rc::new(RefCell::new(None));
        // Advanced by every choice, so an image still loading for an
        // earlier one is not staged over a later one.
        let generation = Rc::new(Cell::new(0_u64));
        // Weak: the dialog owns this button.
        let parent_window = parent_window.downgrade();
        let command_controller = command_controller.clone();
        let staged = chosen.clone();
        add_button.connect_clicked(move |_| {
            let (frame, note) = (frame.downgrade(), note.downgrade());
            let (staged, generation) = (staged.clone(), generation.clone());
            let command_controller = command_controller.clone();
            artwork_file_dialog(&gettext("Choose Artwork")).open(
                parent_window.upgrade().as_ref(),
                None::<&gio::Cancellable>,
                move |result| {
                    let Some(path) = result.ok().and_then(|file| file.path()) else {
                        return;
                    };
                    let this_choice = generation.get().wrapping_add(1);
                    generation.set(this_choice);
                    glib::MainContext::default().spawn_local(async move {
                        // Normalized once here rather than written as chosen:
                        // the same cover goes into every selected file.
                        let loaded = gio::spawn_blocking(move || {
                            let bytes = read_artwork_file(&path).and_then(|bytes| {
                                normalize_artwork(&bytes).map_err(ArtworkReadError::from)
                            })?;
                            let (decoded, preview) =
                                PrimedArtwork::decode_with_preview(&bytes, COVER_THUMB_SIZE);
                            Ok::<_, ArtworkReadError>((bytes, decoded, preview))
                        })
                        .await;
                        if generation.get() != this_choice {
                            return;
                        }
                        let (bytes, decoded, preview) = match loaded {
                            Ok(Ok(loaded)) => loaded,
                            Ok(Err(error)) => {
                                command_controller.report_artwork_selection_error(&error);
                                return;
                            }
                            // The worker panicked; the panic was reported.
                            Err(_) => return,
                        };
                        let (Some(frame), Some(note)) = (frame.upgrade(), note.upgrade()) else {
                            return;
                        };
                        set_frame_texture(&frame, preview.as_ref(), COVER_THUMB_SIZE);
                        note.set_text(&tr_format!(
                            ngettext(
                                "On OK, this artwork replaces that of {count} file.",
                                "On OK, this artwork replaces that of {count} files.",
                                plural_count(file_count)
                            ),
                            count = file_count
                        ));
                        staged.replace(Some(ChosenArtwork { bytes, decoded }));
                    });
                },
            );
        });

        Self { widget, chosen }
    }

    /// Write the chosen artwork, if any, to every track of `track_ids`,
    /// reporting failures once for the batch, and show it as the new cover
    /// of each track it reached. Returns how many tracks it did not reach.
    pub(super) fn apply(
        &self,
        command_controller: &SharedCommandController,
        publisher: &ArtworkChangePublisher,
        track_ids: &[TrackId],
    ) -> usize {
        let Some(ChosenArtwork { bytes, decoded }) = self.chosen.borrow_mut().take() else {
            return 0;
        };
        let mut written = Vec::new();
        let mut first_error = None;
        for &track_id in track_ids {
            match command_controller.dispatch_unreported(ApplicationCommand::SetArtwork {
                track_id,
                artwork: Some(bytes.clone()),
            }) {
                Ok(()) => written.push(track_id),
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        match (written.is_empty(), first_error.as_ref()) {
            (true, Some(error)) => command_controller.report_command_error(error),
            (false, Some(_)) => command_controller.report_command_warning(gettext(
                "The artwork could not be written to some of the selected tracks.",
            )),
            (_, None) => {}
        }
        if written.is_empty() {
            if first_error.is_some() {
                // It reached no track: the dialog stays open for a retry.
                self.chosen.replace(Some(ChosenArtwork { bytes, decoded }));
            }
        } else {
            let runtime = command_controller.runtime();
            let sources: Vec<(TrackId, Option<ArtworkSource>)> = {
                let runtime = runtime.borrow();
                written
                    .iter()
                    .map(|&track_id| {
                        (
                            track_id,
                            ArtworkSource::of_library_track(&runtime, track_id),
                        )
                    })
                    .collect()
            };
            publisher.publish_many(&sources, &decoded);
        }
        track_ids.len() - written.len()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use sustain_app_runtime::TrackId;

    use super::{ArtworkChangePublisher, BatchArtwork, ChosenArtwork};
    use crate::artwork_loader::PrimedArtwork;
    use crate::test_support::{self, VALID_PNG};

    fn ids(ids: &[i64]) -> Vec<TrackId> {
        ids.iter()
            .map(|&id| TrackId::new(id).expect("valid test track id"))
            .collect()
    }

    #[test]
    fn a_chosen_cover_goes_to_every_track_it_can_reach_once_and_only_once() {
        test_support::with_gtk(|| {
            let runtime = test_support::runtime_with_tracks(vec![
                test_support::track(1, "One"),
                test_support::track(2, "Two"),
            ]);
            let command_controller: crate::command_controller::SharedCommandController =
                Rc::new(crate::command_controller::UiCommandController::new(runtime));
            let announced = Rc::new(RefCell::new(Vec::new()));
            let announced_for_callback = announced.clone();
            let artwork_changed: crate::ArtworkChangedHolder = Rc::new(RefCell::new(Some(
                Rc::new(move |track_ids: &[TrackId]| {
                    announced_for_callback.borrow_mut().push(track_ids.to_vec());
                }),
            )));
            let publisher = ArtworkChangePublisher::new(
                &artwork_changed,
                Rc::new(|| {}),
                &test_support::artwork_loader(),
            );
            let artwork = BatchArtwork::new(&gtk::Window::new(), &command_controller, 3);

            assert_eq!(
                artwork.apply(&command_controller, &publisher, &ids(&[1, 2])),
                0,
                "nothing chosen, nothing to write"
            );
            assert!(announced.borrow().is_empty());

            artwork.chosen.replace(Some(ChosenArtwork {
                bytes: VALID_PNG.to_vec(),
                decoded: PrimedArtwork::decode(Some(VALID_PNG)),
            }));
            // Track 3 is not in the library.
            assert_eq!(
                artwork.apply(&command_controller, &publisher, &ids(&[3])),
                1
            );
            assert!(
                artwork.chosen.borrow().is_some(),
                "a cover that reached no track is kept for a retry"
            );
            assert_eq!(
                artwork.apply(&command_controller, &publisher, &ids(&[1, 2, 3])),
                1
            );
            assert_eq!(*announced.borrow(), [ids(&[1, 2])]);

            assert_eq!(
                artwork.apply(&command_controller, &publisher, &ids(&[1, 2])),
                0,
                "written once"
            );
            assert_eq!(announced.borrow().len(), 1);
        });
    }
}
