// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

use std::{
    cell::{Cell, RefCell},
    io,
    path::PathBuf,
    rc::Rc,
};

use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use sustain_app_runtime::{
    ApplicationCommand, ArtworkFetchOutcome, NotificationCategory, NotificationSeverity, TrackId,
};
use sustain_artwork::{
    ArtworkReadError, MAX_ENCODED_ARTWORK_BYTES, read_artwork_file, validate_encoded_artwork,
};
use sustain_i18n::gettext;

use super::{ARTWORK_PREVIEW_SIZE, COVER_THUMB_SIZE};
use crate::artwork_loader::{ArtworkLoader, ArtworkSource, PrimedArtwork};
use crate::artwork_picker::{
    ARTWORK_MIME_TYPES, artwork_file_dialog, unsuccessful_artwork_fetch_notice,
};
use crate::command_controller::SharedCommandController;
use crate::{ArtworkChangedHolder, PlaybackChangedCallback};

/// Updates the preview frame, the header thumbnail, the explanatory
/// note, and the buttons from what the page shows, and whether a cover
/// is being looked for online. A texture is always decoded off the GTK
/// thread before this runs (#107).
type ArtworkRefreshCallback = Rc<dyn Fn(&ArtworkView, bool)>;

/// What the page shows.
enum ArtworkView {
    /// The track's cover, or the edit staged for it: a (possibly absent)
    /// decoded texture, and whether the track carries artwork.
    Cover {
        texture: Option<gdk::Texture>,
        has_artwork: bool,
    },
    /// A cover found online, for the user to take or leave.
    Candidate { texture: gdk::Texture },
}

#[derive(Clone)]
pub(super) struct ArtworkChangePublisher {
    artwork_changed_holder: ArtworkChangedHolder,
    playback_changed: PlaybackChangedCallback,
    artwork_loader: ArtworkLoader,
}

impl ArtworkChangePublisher {
    pub(super) fn new(
        artwork_changed_holder: &ArtworkChangedHolder,
        playback_changed: PlaybackChangedCallback,
        artwork_loader: &ArtworkLoader,
    ) -> Self {
        Self {
            artwork_changed_holder: artwork_changed_holder.clone(),
            playback_changed,
            artwork_loader: artwork_loader.clone(),
        }
    }

    /// Show `artwork`, already decoded, as `track_id`'s new cover — or as
    /// its absence — everywhere.
    fn publish(
        &self,
        track_id: TrackId,
        artwork_source: Option<ArtworkSource>,
        artwork: PrimedArtwork,
    ) {
        if let Some(source) = artwork_source {
            self.artwork_loader.prime(source, artwork);
        }
        self.announce(&[track_id]);
    }

    /// Show `artwork`, already decoded, as the new cover of each track of
    /// `tracks`, given with where its cover is read from.
    pub(super) fn publish_many(
        &self,
        tracks: &[(TrackId, Option<ArtworkSource>)],
        artwork: &PrimedArtwork,
    ) {
        for (_, source) in tracks {
            if let Some(source) = source {
                self.artwork_loader.prime(source.clone(), artwork.clone());
            }
        }
        let track_ids: Vec<TrackId> = tracks.iter().map(|(track_id, _)| *track_id).collect();
        self.announce(&track_ids);
    }

    fn announce(&self, track_ids: &[TrackId]) {
        if let Some(callback) = self.artwork_changed_holder.borrow().as_ref() {
            callback(track_ids);
        }
        (self.playback_changed)();
    }
}

pub(super) struct ArtworkPage {
    pub(super) widget: gtk::Box,
    /// Looks the cover up online (#470). The dialog shows it in its bottom
    /// bar while the tab is shown.
    pub(super) retrieve_button: gtk::Button,
    editor: Rc<ArtworkEditor>,
    /// Advanced by every change of track, so the artwork still loading for
    /// the last one is not shown for this one.
    load_generation: Rc<Cell<u64>>,
    artwork_loader: ArtworkLoader,
}

impl ArtworkPage {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        parent_window: &gtk::Window,
        command_controller: &SharedCommandController,
        artwork_changed_holder: &ArtworkChangedHolder,
        playback_changed: PlaybackChangedCallback,
        track_id: TrackId,
        header_cover: gtk::Frame,
        artwork_loader: &ArtworkLoader,
        artwork_source: Option<ArtworkSource>,
        has_embedded_artwork: bool,
    ) -> Self {
        let page = gtk::Box::new(gtk::Orientation::Vertical, 6);
        page.add_css_class("track-info-artwork");
        page.set_margin_top(10);
        page.set_halign(gtk::Align::Center);

        let frame = gtk::Frame::new(None);
        frame.add_css_class("track-info-artwork-frame");
        frame.set_size_request(ARTWORK_PREVIEW_SIZE, ARTWORK_PREVIEW_SIZE);
        // The frame hugs the cover whatever the width of the note below.
        frame.set_halign(gtk::Align::Center);
        page.append(&frame);

        let note = gtk::Label::new(None);
        note.add_css_class("dim-label");
        note.set_margin_top(4);
        note.set_wrap(true);
        note.set_justify(gtk::Justification::Center);
        note.set_max_width_chars(44);
        page.append(&note);

        // Two rows of two: four labels in one row make the dialog much
        // wider in the languages whose word for artwork is long.
        let buttons = gtk::Grid::new();
        buttons.set_row_spacing(8);
        buttons.set_column_spacing(8);
        buttons.set_column_homogeneous(true);
        buttons.set_halign(gtk::Align::Center);
        buttons.set_margin_top(12);
        let add_button = gtk::Button::with_label(&gettext("Add Artwork\u{2026}"));
        let paste_button = gtk::Button::with_label(&gettext("Paste Artwork"));
        paste_button.set_tooltip_text(Some(&gettext(
            "Use the image, or the image file, on the clipboard (Ctrl+V)",
        )));
        let retrieve_button = gtk::Button::with_label(&gettext("Retrieve Artwork"));
        retrieve_button.set_tooltip_text(Some(&gettext(
            "Look for the cover online, and show it before anything is replaced",
        )));
        let remove_button = gtk::Button::with_label(&gettext("Remove Artwork"));
        remove_button.add_css_class("destructive-action");
        buttons.attach(&add_button, 0, 0, 1, 1);
        buttons.attach(&paste_button, 1, 0, 1, 1);
        buttons.attach(&remove_button, 2, 0, 1, 1);
        page.append(&buttons);

        // Shown in place of the buttons above while a cover found online
        // waits to be taken or left.
        let candidate_buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        candidate_buttons.set_halign(gtk::Align::Center);
        candidate_buttons.set_margin_top(12);
        candidate_buttons.set_visible(false);
        let use_button = gtk::Button::with_label(&gettext("Use This Cover"));
        use_button.add_css_class("suggested-action");
        let discard_button = gtk::Button::with_label(&gettext("Discard"));
        candidate_buttons.append(&discard_button);
        candidate_buttons.append(&use_button);
        page.append(&candidate_buttons);

        // The page's buttons own the editor, which owns this refresh: it
        // reaches the widgets it updates, the Remove button among them,
        // weakly (#370).
        let refresh: ArtworkRefreshCallback = {
            let frame = frame.downgrade();
            let header_cover = header_cover.downgrade();
            let note = note.downgrade();
            let buttons = buttons.downgrade();
            let candidate_buttons = candidate_buttons.downgrade();
            let retrieve_button = retrieve_button.downgrade();
            let remove_button = remove_button.downgrade();
            Rc::new(move |view: &ArtworkView, retrieving: bool| {
                let (
                    Some(frame),
                    Some(header_cover),
                    Some(note),
                    Some(buttons),
                    Some(candidate_buttons),
                    Some(retrieve_button),
                    Some(remove_button),
                ) = (
                    frame.upgrade(),
                    header_cover.upgrade(),
                    note.upgrade(),
                    buttons.upgrade(),
                    candidate_buttons.upgrade(),
                    retrieve_button.upgrade(),
                    remove_button.upgrade(),
                )
                else {
                    return;
                };
                match view {
                    ArtworkView::Cover {
                        texture,
                        has_artwork,
                    } => {
                        set_frame_texture(&frame, texture.as_ref(), ARTWORK_PREVIEW_SIZE);
                        set_frame_texture(&header_cover, texture.as_ref(), COVER_THUMB_SIZE);
                        note.set_text(&if *has_artwork {
                            gettext("Artwork is embedded in the audio file.")
                        } else {
                            gettext("This track has no embedded artwork.")
                        });
                        remove_button.set_sensitive(*has_artwork);
                    }
                    // The header keeps the track's cover: this one is not
                    // the track's until it is taken.
                    ArtworkView::Candidate { texture } => {
                        set_frame_texture(&frame, Some(texture), ARTWORK_PREVIEW_SIZE);
                        note.set_text(&gettext(
                            "This cover was found online. The track keeps its artwork unless you use it.",
                        ));
                    }
                }
                let is_candidate = matches!(view, ArtworkView::Candidate { .. });
                buttons.set_visible(!is_candidate);
                candidate_buttons.set_visible(is_candidate);
                // A cover found online waits to be taken or left before
                // another is looked for.
                retrieve_button.set_sensitive(!retrieving && !is_candidate);
            })
        };

        let editor = Rc::new(ArtworkEditor {
            parent_window: parent_window.clone(),
            command_controller: command_controller.clone(),
            publisher: ArtworkChangePublisher {
                artwork_changed_holder: artwork_changed_holder.clone(),
                playback_changed,
                artwork_loader: artwork_loader.clone(),
            },
            refresh,
            current_track_id: Cell::new(track_id),
            current_artwork_source: RefCell::new(None),
            edit_generation: Cell::new(0),
            staged: RefCell::new(None),
            shown: RefCell::new((None, false)),
            candidate: RefCell::new(None),
            retrieving: Cell::new(false),
        });
        {
            let editor = editor.clone();
            add_button.connect_clicked(move |_| editor.choose());
        }
        {
            let editor = editor.clone();
            paste_button.connect_clicked(move |button| editor.paste(button.clipboard()));
        }
        {
            let editor = editor.clone();
            remove_button.connect_clicked(move |_| editor.remove());
        }
        {
            let editor = editor.clone();
            retrieve_button.connect_clicked(move |_| editor.retrieve());
        }
        {
            let editor = editor.clone();
            use_button.connect_clicked(move |_| editor.use_candidate());
        }
        {
            let editor = editor.clone();
            discard_button.connect_clicked(move |_| editor.discard_candidate());
        }

        let page = Self {
            widget: page,
            retrieve_button,
            editor,
            load_generation: Rc::new(Cell::new(0)),
            artwork_loader: artwork_loader.clone(),
        };
        page.reload(track_id, artwork_source, has_embedded_artwork);
        page
    }

    pub(super) fn reload(
        &self,
        track_id: TrackId,
        artwork_source: Option<ArtworkSource>,
        has_embedded_artwork: bool,
    ) {
        self.editor.current_track_id.set(track_id);
        self.editor
            .current_artwork_source
            .replace(artwork_source.clone());
        // Another track: the edit staged for the last one was committed or
        // is dropped, and one still loading for it is superseded.
        self.editor.start_edit();
        self.editor.staged.replace(None);
        let generation = self.load_generation.get().wrapping_add(1);
        self.load_generation.set(generation);
        self.editor.show_cover(None, has_embedded_artwork);
        if let Some(source) = artwork_source {
            // Weak: a slow read must not keep a closed dialog's edits.
            let editor = Rc::downgrade(&self.editor);
            let load_generation = self.load_generation.clone();
            self.artwork_loader.request_detail(
                source,
                Box::new(move |decoded| {
                    let Some(editor) = editor.upgrade() else {
                        return;
                    };
                    // Another track took over while the track's artwork
                    // loaded, or an edit was staged meanwhile, which the
                    // page shows instead.
                    if load_generation.get() != generation || editor.staged.borrow().is_some() {
                        return;
                    }
                    let has_artwork = has_embedded_artwork || decoded.has_cover();
                    editor.show_cover(decoded.detail_texture, has_artwork);
                }),
            );
        }
    }

    /// Set the shown track's artwork from the clipboard, as the Paste
    /// Artwork button does.
    pub(super) fn paste(&self) {
        self.editor.paste(self.widget.clipboard());
    }

    /// Write the staged artwork edit, if any, to its track: what OK and
    /// navigating to another track do. `false` when the write failed; the
    /// edit stays staged, so the dialog can try again.
    pub(super) fn commit(&self) -> bool {
        self.editor.commit()
    }
}

/// The artwork edits — choose a file, paste, remove — staged for the
/// track the page shows when the edit starts, and written with the rest
/// of the dialog's edits: on OK, or on moving to another track. Cancel
/// drops them, as it drops the other fields'.
struct ArtworkEditor {
    parent_window: gtk::Window,
    command_controller: SharedCommandController,
    publisher: ArtworkChangePublisher,
    refresh: ArtworkRefreshCallback,
    current_track_id: Cell<TrackId>,
    current_artwork_source: RefCell<Option<ArtworkSource>>,
    /// Advanced by every edit and every change of track, so an image
    /// still loading for a superseded edit is not staged when it lands.
    edit_generation: Cell<u64>,
    staged: RefCell<Option<StagedArtwork>>,
    /// The track's cover or the staged edit, as last shown: what the page
    /// goes back to when a candidate is discarded.
    shown: RefCell<(Option<gdk::Texture>, bool)>,
    /// A cover found online, shown for the user to take or leave. It is
    /// no edit until taken: OK does not write it.
    candidate: RefCell<Option<ArtworkCandidate>>,
    /// Whether a cover is being looked for online.
    retrieving: Cell<bool>,
}

/// A cover found online: the edit taking it stages, and its preview.
struct ArtworkCandidate {
    edit: StagedArtwork,
    preview: gdk::Texture,
}

/// What an image being loaded is for.
#[derive(Clone, Copy)]
enum ArtworkRole {
    /// An edit: chosen or pasted, it is staged as it lands.
    Edit,
    /// A cover found online: shown first, staged if taken.
    Candidate,
}

/// An artwork edit not yet written: the new cover, or `None` to remove it,
/// and how it shows once written.
struct StagedArtwork {
    target: ArtworkTarget,
    artwork: Option<Vec<u8>>,
    decoded: PrimedArtwork,
}

/// Where new artwork comes from: an image file, or encoded image bytes
/// already in memory (pasted).
enum ArtworkInput {
    File(PathBuf),
    Bytes(Vec<u8>),
}

/// The track an artwork edit targets, and the edit, captured when the
/// edit starts so a slow read cannot land on the track navigated to in
/// the meantime, nor over a later edit.
struct ArtworkTarget {
    track_id: TrackId,
    artwork_source: Option<ArtworkSource>,
    edit_generation: u64,
}

impl ArtworkEditor {
    /// Start an edit, or leave the track: the image still loading for
    /// the last edit is superseded, and a candidate not taken is dropped.
    fn start_edit(&self) -> u64 {
        let generation = self.edit_generation.get().wrapping_add(1);
        self.edit_generation.set(generation);
        // Its two buttons go with it, even if the edit comes to nothing.
        if self.candidate.take().is_some() {
            self.refresh_view();
        }
        generation
    }

    /// Show the track's cover, or the edit staged for it. Under a
    /// candidate it only becomes what discarding the candidate shows.
    fn show_cover(&self, texture: Option<gdk::Texture>, has_artwork: bool) {
        self.shown.replace((texture, has_artwork));
        self.refresh_view();
    }

    fn refresh_view(&self) {
        let view = match self.candidate.borrow().as_ref() {
            Some(candidate) => ArtworkView::Candidate {
                texture: candidate.preview.clone(),
            },
            None => {
                let (texture, has_artwork) = self.shown.borrow().clone();
                ArtworkView::Cover {
                    texture,
                    has_artwork,
                }
            }
        };
        (self.refresh)(&view, self.retrieving.get());
    }

    /// Start an edit of the shown track.
    fn target(&self) -> ArtworkTarget {
        ArtworkTarget {
            track_id: self.current_track_id.get(),
            artwork_source: self.current_artwork_source.borrow().clone(),
            edit_generation: self.start_edit(),
        }
    }

    fn commit(&self) -> bool {
        let Some(staged) = self.staged.borrow_mut().take() else {
            return true;
        };
        if !self
            .command_controller
            .dispatch_succeeded(ApplicationCommand::SetArtwork {
                track_id: staged.target.track_id,
                artwork: staged.artwork.clone(),
            })
        {
            self.staged.replace(Some(staged));
            return false;
        }
        let StagedArtwork {
            target, decoded, ..
        } = staged;
        self.publisher
            .publish(target.track_id, target.artwork_source, decoded);
        true
    }

    fn choose(self: &Rc<Self>) {
        let dialog = artwork_file_dialog(&gettext("Choose Artwork"));

        let target = self.target();
        let editor = self.clone();
        dialog.open(
            Some(&self.parent_window),
            None::<&gio::Cancellable>,
            move |result| {
                let Ok(file) = result else {
                    return;
                };
                let Some(path) = file.path() else {
                    return;
                };
                editor.load(target, ArtworkInput::File(path), ArtworkRole::Edit);
            },
        );
    }

    /// Take the artwork from `clipboard`: an image copied from another
    /// application, or an image file copied in a file manager.
    fn paste(self: &Rc<Self>, clipboard: gdk::Clipboard) {
        let target = self.target();
        let editor = self.clone();
        glib::MainContext::default().spawn_local(async move {
            match read_clipboard_artwork(&clipboard).await {
                Ok(Some(input)) => editor.load(target, input, ArtworkRole::Edit),
                Ok(None) => editor
                    .command_controller
                    .report_command_warning(gettext("The clipboard holds no image.")),
                Err(error) => editor
                    .command_controller
                    .report_artwork_selection_error(&error),
            }
        });
    }

    fn remove(&self) {
        let target = self.target();
        self.staged.replace(Some(StagedArtwork {
            target,
            artwork: None,
            decoded: PrimedArtwork::decode(None),
        }));
        self.show_cover(None, false);
    }

    /// Look for the shown track's cover online, whether or not it has
    /// one, and show what is found as a candidate (#470). Nothing found,
    /// or a failure, is told through the notifications and leaves the
    /// page as it is.
    fn retrieve(self: &Rc<Self>) {
        if self.retrieving.get() {
            return;
        }
        let target = self.target();
        let runtime = self.command_controller.runtime();
        let (sender, receiver) = async_channel::bounded::<ArtworkFetchOutcome>(1);
        let requested = runtime.borrow().fetch_artwork_candidate(
            target.track_id,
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
        self.retrieving.set(true);
        self.refresh_view();
        let notification_id = runtime.borrow_mut().push_persistent_notification(
            NotificationCategory::ArtworkFetch,
            NotificationSeverity::Info,
            gettext("Fetching artwork…"),
            false,
        );
        // Weak: the lookup must not keep a closed dialog's edits; its
        // notification is dismissed either way.
        let editor = Rc::downgrade(self);
        glib::MainContext::default().spawn_local(async move {
            let outcome = receiver.recv().await;
            runtime.borrow_mut().dismiss_notification(notification_id);
            if let Ok(outcome) = &outcome
                && let Some((severity, body)) = unsuccessful_artwork_fetch_notice(outcome)
            {
                runtime.borrow_mut().push_ephemeral_notification(
                    NotificationCategory::ArtworkFetch,
                    severity,
                    body,
                );
            }
            let Some(editor) = editor.upgrade() else {
                return;
            };
            editor.retrieving.set(false);
            editor.refresh_view();
            if let Ok(ArtworkFetchOutcome::Fetched(bytes)) = outcome {
                editor.load(target, ArtworkInput::Bytes(bytes), ArtworkRole::Candidate);
            }
        });
    }

    /// Take the candidate: it becomes the staged edit, written on OK like
    /// a chosen or pasted image.
    fn use_candidate(&self) {
        let Some(ArtworkCandidate { edit, preview }) = self.candidate.take() else {
            return;
        };
        self.staged.replace(Some(edit));
        self.show_cover(Some(preview), true);
    }

    /// Leave the candidate: the page shows what it showed before it.
    fn discard_candidate(&self) {
        self.candidate.replace(None);
        self.refresh_view();
    }

    /// Read and decode `input` off the GTK thread, then apply it to
    /// `target` on the main loop. A large image or a slow mount can make
    /// both steps take a while; running them inline would freeze the
    /// dialog (#107).
    fn load(self: &Rc<Self>, target: ArtworkTarget, input: ArtworkInput, role: ArtworkRole) {
        let (sender, receiver) = async_channel::bounded::<LoadedArtwork>(1);
        std::thread::Builder::new()
            .name("sustain-artwork-load".to_owned())
            .spawn(move || {
                let bytes = match input {
                    ArtworkInput::File(path) => read_artwork_file(&path),
                    ArtworkInput::Bytes(bytes) => validate_encoded_artwork(&bytes)
                        .map(|_| bytes)
                        .map_err(ArtworkReadError::from),
                };
                let outcome = match bytes {
                    Ok(bytes) => {
                        let (decoded, preview) =
                            PrimedArtwork::decode_with_preview(&bytes, ARTWORK_PREVIEW_SIZE);
                        LoadedArtwork::Ready {
                            bytes,
                            decoded,
                            preview,
                        }
                    }
                    Err(error) => LoadedArtwork::Failed(error),
                };
                // The receiver lives on the main loop until it gets this
                // outcome; a send failure just means it closed first.
                let _ = sender.send_blocking(outcome);
            })
            .expect("spawn artwork load worker thread");

        let editor = self.clone();
        glib::MainContext::default().spawn_local(async move {
            let Ok(outcome) = receiver.recv().await else {
                return;
            };
            editor.apply(target, outcome, role);
        });
    }

    fn apply(&self, target: ArtworkTarget, outcome: LoadedArtwork, role: ArtworkRole) {
        // A later edit, or another track, took over while this loaded.
        if target.edit_generation != self.edit_generation.get() {
            return;
        }
        match outcome {
            LoadedArtwork::Ready {
                bytes,
                decoded,
                preview,
            } => {
                let edit = StagedArtwork {
                    target,
                    artwork: Some(bytes),
                    decoded,
                };
                match role {
                    ArtworkRole::Edit => {
                        self.staged.replace(Some(edit));
                        self.show_cover(preview, true);
                    }
                    ArtworkRole::Candidate => match preview {
                        Some(preview) => {
                            self.candidate
                                .replace(Some(ArtworkCandidate { edit, preview }));
                            self.refresh_view();
                        }
                        // A cover that cannot be shown is none to judge:
                        // the track keeps its own.
                        None => self
                            .command_controller
                            .report_command_warning(gettext("Could not fetch cover art.")),
                    },
                }
            }
            LoadedArtwork::Failed(error) => {
                eprintln!("sustain: failed to read new artwork: {error}");
                self.command_controller
                    .report_artwork_selection_error(&error);
            }
        }
    }
}

/// Bytes read from the clipboard per step.
const CLIPBOARD_READ_CHUNK: usize = 64 * 1024;

/// The artwork `clipboard` offers: encoded image bytes when it holds an
/// image, else the first file when it holds files, else `None`.
#[allow(
    clippy::future_not_send,
    reason = "GTK clipboard objects are main-thread only; it runs on the main loop via spawn_local"
)]
async fn read_clipboard_artwork(
    clipboard: &gdk::Clipboard,
) -> Result<Option<ArtworkInput>, ArtworkReadError> {
    // Another application's clipboard advertises MIME types only; the
    // union adds the types GDK can deserialize from them, such as the file
    // list a file manager's `text/uri-list` carries.
    let formats = clipboard.formats().union_deserialize_types();
    if ARTWORK_MIME_TYPES
        .iter()
        .any(|mime_type| formats.contain_mime_type(mime_type))
    {
        let (stream, _mime_type) = clipboard
            .read_future(&ARTWORK_MIME_TYPES, glib::Priority::DEFAULT)
            .await
            .map_err(io::Error::other)?;
        return Ok(Some(ArtworkInput::Bytes(read_capped(&stream).await?)));
    }
    if formats.contains_type(gdk::FileList::static_type()) {
        let value = clipboard
            .read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT)
            .await
            .map_err(io::Error::other)?;
        let path = value
            .get::<gdk::FileList>()
            .ok()
            .and_then(|files| files.files().into_iter().find_map(|file| file.path()));
        return Ok(path.map(ArtworkInput::File));
    }
    Ok(None)
}

/// Read `stream` to its end, stopping just past the artwork size limit so
/// an oversized payload is rejected by the policy without being buffered
/// whole.
#[allow(
    clippy::future_not_send,
    reason = "GIO streams are main-thread objects here; it runs on the main loop via spawn_local"
)]
async fn read_capped(stream: &gio::InputStream) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while bytes.len() <= MAX_ENCODED_ARTWORK_BYTES {
        let chunk = stream
            .read_bytes_future(CLIPBOARD_READ_CHUNK, glib::Priority::DEFAULT)
            .await
            .map_err(io::Error::other)?;
        if chunk.is_empty() {
            break;
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// Place a pre-decoded texture (or the missing-artwork placeholder) into
/// `frame` at `size`. Does no decoding — the texture is produced off the
/// GTK thread by the shared loader or the artwork load worker.
pub(super) fn set_frame_texture(frame: &gtk::Frame, texture: Option<&gdk::Texture>, size: i32) {
    frame.set_child(None::<&gtk::Widget>);
    if let Some(texture) = texture {
        let image = gtk::Image::from_paintable(Some(texture));
        image.set_pixel_size(size);
        frame.set_child(Some(&image));
    } else {
        let placeholder = gtk::Image::from_icon_name("image-missing-symbolic");
        let icon_size = if size > 100 { size / 3 } else { size / 2 };
        placeholder.set_pixel_size(icon_size.max(16));
        frame.set_child(Some(&placeholder));
    }
}

/// Outcome of the off-thread read+decode of new artwork, chosen or pasted.
enum LoadedArtwork {
    /// Valid bytes, how they show once written, and a preview of the
    /// whole image. The bytes are staged even when they did not decode (a
    /// format the policy accepts but pixbuf cannot render), so the file's
    /// tag is updated and a placeholder shown.
    Ready {
        bytes: Vec<u8>,
        decoded: PrimedArtwork,
        preview: Option<gdk::Texture>,
    },
    Failed(ArtworkReadError),
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, cell::RefCell, rc::Rc};

    use super::{
        ArtworkPage, ArtworkRole, LoadedArtwork, MAX_ENCODED_ARTWORK_BYTES, read_capped,
        set_frame_texture,
    };
    use crate::artwork_loader::PrimedArtwork;
    use crate::test_support::with_gtk;
    use gtk::prelude::*;
    use gtk::{gio, glib};

    /// An artwork page on track 1, and how many artwork changes it has
    /// published.
    fn artwork_page() -> (ArtworkPage, Rc<Cell<usize>>) {
        let (page, published, _header_cover) =
            artwork_page_over(&crate::test_support::artwork_loader());
        (page, published)
    }

    /// [`artwork_page`], over `artwork_loader`, and the header cover it
    /// updates: the page reaches its widgets weakly, so it shows nothing
    /// once the header cover is gone.
    fn artwork_page_over(
        artwork_loader: &crate::artwork_loader::ArtworkLoader,
    ) -> (ArtworkPage, Rc<Cell<usize>>, gtk::Frame) {
        let runtime =
            crate::test_support::runtime_with_tracks(vec![crate::test_support::track(1, "One")]);
        let command_controller: crate::command_controller::SharedCommandController =
            Rc::new(crate::command_controller::UiCommandController::new(runtime));
        let published = Rc::new(Cell::new(0));
        let counter = published.clone();
        let artwork_changed: crate::ArtworkChangedHolder =
            Rc::new(RefCell::new(Some(Rc::new(move |_: &[_]| {
                counter.set(counter.get() + 1);
            }))));
        let header_cover = gtk::Frame::new(None);
        let page = ArtworkPage::new(
            &gtk::Window::new(),
            &command_controller,
            &artwork_changed,
            Rc::new(|| {}),
            sustain_app_runtime::TrackId::new(1).expect("valid id"),
            header_cover.clone(),
            artwork_loader,
            None,
            true,
        );
        (page, published, header_cover)
    }

    /// The page's Remove Artwork button.
    fn remove_button(page: &ArtworkPage) -> gtk::Button {
        fn find(widget: &gtk::Widget) -> Option<gtk::Button> {
            if let Some(button) = widget.downcast_ref::<gtk::Button>()
                && button.label().as_deref() == Some("Remove Artwork")
            {
                return Some(button.clone());
            }
            let mut child = widget.first_child();
            while let Some(widget) = child {
                if let Some(button) = find(&widget) {
                    return Some(button);
                }
                child = widget.next_sibling();
            }
            None
        }
        find(page.widget.upcast_ref()).expect("the page has a Remove Artwork button")
    }

    /// Show track 1, whose file holds a cover, do `edit` while the page
    /// still loads that cover, and return whether the page then offers to
    /// remove artwork, once the cover landed.
    fn removable_once_the_cover_lands(edit: impl FnOnce(&ArtworkPage)) -> bool {
        let loader = crate::test_support::artwork_loader_with_cover(crate::test_support::VALID_PNG);
        let (page, _published, _header_cover) = artwork_page_over(&loader);
        // No file: the cover is read through the metadata service, never
        // from the disk cache.
        let path = std::path::PathBuf::from("/nonexistent/sustain-artwork-page-test.flac");
        let source = crate::artwork_loader::ArtworkSource::embedded_track(path.clone(), path);
        page.reload(
            sustain_app_runtime::TrackId::new(1).expect("valid id"),
            Some(source.clone()),
            false,
        );
        assert!(!remove_button(&page).is_sensitive(), "nothing shown yet");

        // The load is answered on the main loop, so it lands after `edit`.
        edit(&page);
        let context = glib::MainContext::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while loader.cached_detail(&source).is_none() && std::time::Instant::now() < deadline {
            context.iteration(false);
        }
        while context.iteration(false) {}
        assert!(loader.cached_detail(&source).is_some(), "the cover landed");
        remove_button(&page).is_sensitive()
    }

    #[test]
    fn a_removal_staged_while_the_tracks_artwork_loads_stays_shown() {
        with_gtk(|| {
            assert!(
                !removable_once_the_cover_lands(|page| page.editor.remove()),
                "the page still shows the staged removal"
            );
        });
    }

    #[test]
    fn an_edit_abandoned_while_the_tracks_artwork_loads_lets_it_show() {
        with_gtk(|| {
            // An image chosen or pasted, which never arrives.
            assert!(
                removable_once_the_cover_lands(|page| {
                    page.editor.target();
                }),
                "the track's cover is shown"
            );
        });
    }

    #[test]
    fn an_artwork_edit_waits_for_ok_and_cancel_drops_it() {
        with_gtk(|| {
            let (page, published) = artwork_page();

            page.editor.remove();
            assert_eq!(published.get(), 0, "nothing is written before OK");
            // Cancel: the dialog closes without committing.
            drop(page);
            assert_eq!(published.get(), 0);

            let (page, published) = artwork_page();
            page.editor.remove();
            assert!(page.commit(), "OK writes the removal");
            assert_eq!(published.get(), 1);
            assert!(page.commit(), "and only once");
            assert_eq!(published.get(), 1);
        });
    }

    #[test]
    fn an_image_that_loads_after_a_later_edit_is_dropped() {
        with_gtk(|| {
            let (page, _published) = artwork_page();
            let pasted = page.editor.target();
            page.editor.remove();

            page.editor.apply(
                pasted,
                LoadedArtwork::Ready {
                    bytes: crate::test_support::VALID_PNG.to_vec(),
                    decoded: PrimedArtwork::decode(Some(crate::test_support::VALID_PNG)),
                    preview: None,
                },
                ArtworkRole::Edit,
            );

            let staged = page.editor.staged.borrow();
            let staged = staged.as_ref().expect("the removal stays staged");
            assert!(staged.artwork.is_none(), "not the late image");
        });
    }

    /// The page's button labelled `label`.
    fn button(page: &ArtworkPage, label: &str) -> gtk::Button {
        crate::test_support::descendants(page.widget.upcast_ref())
            .into_iter()
            .filter_map(|widget| widget.downcast::<gtk::Button>().ok())
            .find(|button| button.label().as_deref() == Some(label))
            .unwrap_or_else(|| unreachable!("the page has a {label} button"))
    }

    /// A cover found online lands on `page`.
    fn find_a_cover_online(page: &ArtworkPage) {
        let retrieved = page.editor.target();
        let (decoded, preview) =
            PrimedArtwork::decode_with_preview(crate::test_support::VALID_PNG, 96);
        assert!(preview.is_some(), "the cover found decodes");
        page.editor.apply(
            retrieved,
            LoadedArtwork::Ready {
                bytes: crate::test_support::VALID_PNG.to_vec(),
                decoded,
                preview,
            },
            ArtworkRole::Candidate,
        );
    }

    /// A cover found online is shown with its own two buttons, and is no
    /// edit: OK writes nothing while it is neither taken nor left.
    #[test]
    fn a_cover_found_online_is_not_written_until_it_is_used() {
        with_gtk(|| {
            let (page, published, _header_cover) =
                artwork_page_over(&crate::test_support::artwork_loader());
            find_a_cover_online(&page);
            let use_button = button(&page, "Use This Cover");
            let edit_buttons = button(&page, "Add Artwork\u{2026}")
                .parent()
                .expect("the row of edit buttons");
            assert!(use_button.parent().is_some_and(|row| row.get_visible()));
            assert!(!edit_buttons.get_visible(), "the edits wait for the answer");

            assert!(page.commit());
            assert_eq!(published.get(), 0, "OK did not write the candidate");

            use_button.emit_clicked();

            assert!(edit_buttons.get_visible(), "the edit buttons are back");
            assert!(page.commit(), "OK writes the cover that was taken");
            assert_eq!(published.get(), 1);
        });
    }

    /// Discarding the cover found online brings back what the page
    /// showed, and leaves the edit staged before it as it was.
    #[test]
    fn a_discarded_cover_found_online_leaves_the_staged_edit() {
        with_gtk(|| {
            let (page, published, _header_cover) =
                artwork_page_over(&crate::test_support::artwork_loader());
            page.editor.remove();
            find_a_cover_online(&page);

            button(&page, "Discard").emit_clicked();

            assert!(page.editor.candidate.borrow().is_none());
            assert!(
                !remove_button(&page).is_sensitive(),
                "the page shows the removal again"
            );
            assert!(
                page.editor
                    .staged
                    .borrow()
                    .as_ref()
                    .is_some_and(|staged| staged.artwork.is_none()),
                "the removal stays staged"
            );
            assert!(page.commit());
            assert_eq!(published.get(), 1, "OK writes the removal");
        });
    }

    /// Leaving the track drops a cover found online that was not taken.
    #[test]
    fn a_cover_found_online_does_not_follow_to_another_track() {
        with_gtk(|| {
            let (page, _published, _header_cover) =
                artwork_page_over(&crate::test_support::artwork_loader());
            find_a_cover_online(&page);

            page.reload(
                sustain_app_runtime::TrackId::new(1).expect("valid id"),
                None,
                false,
            );

            assert!(page.editor.candidate.borrow().is_none());
            assert!(
                button(&page, "Add Artwork\u{2026}")
                    .parent()
                    .is_some_and(|row| row.get_visible())
            );
        });
    }

    /// An edit started over a cover found online takes its two buttons
    /// away at once, even an edit that comes to nothing (a paste with no
    /// image on the clipboard).
    #[test]
    fn an_edit_started_over_a_cover_found_online_brings_the_edit_buttons_back() {
        with_gtk(|| {
            let (page, _published, _header_cover) =
                artwork_page_over(&crate::test_support::artwork_loader());
            find_a_cover_online(&page);

            let _edit = page.editor.target();

            assert!(page.editor.candidate.borrow().is_none());
            assert!(
                button(&page, "Add Artwork\u{2026}")
                    .parent()
                    .is_some_and(|row| row.get_visible())
            );
        });
    }

    fn read_capped_blocking(payload: Vec<u8>) -> Vec<u8> {
        let stream = gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(payload));
        glib::MainContext::new()
            .block_on(read_capped(stream.upcast_ref()))
            .expect("memory stream reads")
    }

    #[test]
    fn picker_decode_rejects_unparseable_bytes() {
        // The picker worker decodes off the GTK thread; garbage must
        // degrade to no texture (the file's bytes are still applied and a
        // placeholder shown) rather than producing a bogus image.
        with_gtk(|| {
            let preview = |bytes: &[u8]| PrimedArtwork::decode_with_preview(bytes, 320).1;
            assert!(preview(b"definitely not an image").is_none());
            assert!(preview(crate::test_support::VALID_PNG).is_some());
        });
    }

    #[test]
    fn frame_shows_placeholder_without_texture_and_image_with_one() {
        with_gtk(|| {
            let frame = gtk::Frame::new(None);

            let shown_image = |frame: &gtk::Frame| {
                frame
                    .child()
                    .expect("frame child present")
                    .downcast::<gtk::Image>()
                    .expect("the frame shows an image")
            };

            set_frame_texture(&frame, None, 96);
            let placeholder = shown_image(&frame);
            assert_eq!(placeholder.storage_type(), gtk::ImageType::IconName);
            assert_eq!(
                placeholder.icon_name().as_deref(),
                Some("image-missing-symbolic"),
                "absent artwork renders the missing-image placeholder"
            );

            let texture = PrimedArtwork::decode_with_preview(crate::test_support::VALID_PNG, 96)
                .1
                .expect("valid png decodes");
            set_frame_texture(&frame, Some(&texture), 96);
            let cover = shown_image(&frame);
            assert_eq!(cover.storage_type(), gtk::ImageType::Paintable);
            assert_eq!(
                cover.paintable(),
                Some(texture.upcast::<gtk::gdk::Paintable>()),
                "present artwork renders the supplied texture"
            );
        });
    }

    #[test]
    fn clipboard_read_takes_whole_payloads_and_stops_past_the_size_limit() {
        let small = vec![7; 200_000];
        assert_eq!(read_capped_blocking(small.clone()), small);

        let oversized = read_capped_blocking(vec![0; MAX_ENCODED_ARTWORK_BYTES * 2]);
        assert!(oversized.len() > MAX_ENCODED_ARTWORK_BYTES);
        assert!(oversized.len() < MAX_ENCODED_ARTWORK_BYTES * 2);
    }
}
