// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! MPRIS / media-key bridge: projects the runtime's now-playing state into
//! desktop metadata and routes incoming MPRIS commands (media keys, MPRIS
//! clients, GNOME shortcuts) back into the application's command surface.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use gtk::gdk;
use sustain_app_runtime::{NowPlaying, NowPlayingItem, PlayableId, VolumePercent};

use super::*;
use crate::artwork_loader::ArtworkSource;

/// What the window tells the desktop's media controls.
#[derive(Clone)]
pub(super) struct MprisPublisher {
    service: SharedMprisService,
    cover: MprisCover,
}

impl MprisPublisher {
    pub(super) fn new(
        service: SharedMprisService,
        runtime: SharedRuntime,
        artwork_loader: ArtworkLoader,
        artwork_cache_dir: &Path,
    ) -> Self {
        Self {
            cover: MprisCover {
                service: service.clone(),
                runtime,
                artwork_loader,
                directory: artwork_cache_dir.join("mpris"),
                run: glib::uuid_string_random().into(),
                state: Rc::default(),
            },
            service,
        }
    }

    /// Playback changed: its state, and maybe its track.
    pub(super) fn publish_playback(&self, now_playing: &NowPlaying) {
        self.service
            .publish_playback_state(now_playing.state.clone());
        self.publish_track(now_playing);
    }

    /// The playing track's metadata and cover, which can change while its
    /// playback does not.
    pub(super) fn publish_track(&self, now_playing: &NowPlaying) {
        self.service
            .publish_now_playing(now_playing_to_mpris_metadata(now_playing));
        self.cover
            .show(now_playing.item.as_ref().map(NowPlayingItem::playable));
    }

    pub(super) fn publish_volume(&self, volume: VolumePercent) {
        self.service.publish_volume(volume);
    }
}

/// Gives the desktop the playing track's cover as a PNG file: MPRIS
/// shares covers by URI, and the artwork cache keeps them in a database.
///
/// Each cover is written to a file of its own, so a client never reads
/// one cover under another's name, and the file of the cover before is
/// removed once the next is published. Files are named after the run, so
/// the first write of a run can remove what earlier runs left, and a name
/// never comes back with another cover: the process id would, in a
/// sandbox that gives each run the same one.
#[derive(Clone)]
struct MprisCover {
    service: SharedMprisService,
    runtime: SharedRuntime,
    artwork_loader: ArtworkLoader,
    directory: PathBuf,
    run: String,
    state: Rc<RefCell<MprisCoverState>>,
}

#[derive(Default)]
struct MprisCoverState {
    /// The track the cover is wanted for: the one playing.
    track_id: Option<PlayableId>,
    /// The cover being written or published, and its track.
    cover: Option<(PlayableId, gdk::Texture)>,
    /// Counts the covers: names their files, and tells a write whether
    /// its cover is still the one wanted when it finishes.
    serial: u64,
    /// The file given out.
    published: Option<PathBuf>,
}

impl MprisCover {
    /// Show the cover of `track_id`, `None` when nothing plays. Cheap when
    /// the cover is the one already shown.
    fn show(&self, track_id: Option<PlayableId>) {
        self.state.borrow_mut().track_id = track_id;
        // Only a library track has a cover to show.
        let source = track_id
            .and_then(PlayableId::library_track_id)
            .and_then(|id| ArtworkSource::of_library_track(&self.runtime.borrow(), id));
        let Some(source) = source else {
            self.settle(None);
            return;
        };
        let cover = self.clone();
        self.artwork_loader.request_detail(
            source,
            Box::new(move |artwork| {
                if cover.state.borrow().track_id != track_id {
                    return;
                }
                cover.settle(track_id.zip(artwork.detail_texture));
            }),
        );
    }

    /// Write `cover`, or with `None` take the one shown away.
    fn settle(&self, cover: Option<(PlayableId, gdk::Texture)>) {
        let serial = {
            let mut state = self.state.borrow_mut();
            if state.cover == cover {
                return;
            }
            state.cover = cover.clone();
            state.serial += 1;
            state.serial
        };
        let Some((track_id, texture)) = cover else {
            self.publish(None);
            return;
        };
        let path = self.directory.join(format!("{}-{serial}.png", self.run));
        let this = self.clone();
        glib::spawn_future_local(async move {
            let written = gio::spawn_blocking({
                let path = path.clone();
                let run = this.run.clone();
                move || write_cover(&texture, &path, &run)
            })
            .await
            .unwrap_or_else(|_| Err(io::Error::other("the cover writer panicked")));
            if this.state.borrow().serial != serial {
                // Another cover is wanted by now.
                let _ = fs::remove_file(&path);
                return;
            }
            match written {
                Ok(()) => this.publish(Some((track_id, path))),
                Err(error) => {
                    eprintln!("Sustain: the cover could not be shared with the desktop: {error}");
                    let _ = fs::remove_file(&path);
                    // Forgotten, so the next time it is shown it is tried again.
                    this.state.borrow_mut().cover = None;
                    this.publish(None);
                }
            }
        });
    }

    fn publish(&self, cover: Option<(PlayableId, PathBuf)>) {
        let art = cover
            .as_ref()
            .map(|(track_id, path)| sustain_desktop::TrackArt {
                track_id: *track_id,
                url: gio::File::for_path(path).uri().into(),
            });
        let previous = std::mem::replace(
            &mut self.state.borrow_mut().published,
            cover.map(|(_, path)| path),
        );
        self.service.publish_art(art);
        if let Some(previous) = previous {
            let _ = fs::remove_file(previous);
        }
    }
}

/// Write `texture` to `path` as a PNG, after removing the covers runs
/// other than `run` left in its directory. Slow: run it off the GTK thread.
fn write_cover(texture: &gdk::Texture, path: &Path, run: &str) -> io::Result<()> {
    let directory = path
        .parent()
        .ok_or_else(|| io::Error::other("the cover path has no directory"))?;
    fs::create_dir_all(directory)?;
    let this_run = format!("{run}-");
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if !entry.file_name().to_string_lossy().starts_with(&this_run) {
            let _ = fs::remove_file(entry.path());
        }
    }
    fs::write(path, texture.save_to_png_bytes())
}

fn now_playing_to_mpris_metadata(now_playing: &NowPlaying) -> sustain_desktop::NowPlayingMetadata {
    let Some(item) = now_playing.item.as_ref() else {
        return sustain_desktop::NowPlayingMetadata::default();
    };
    let metadata = item.metadata();
    sustain_desktop::NowPlayingMetadata {
        track_id: Some(item.playable()),
        title: metadata.title.clone(),
        artist: metadata.artist.clone(),
        album: metadata.album.clone(),
        album_artist: metadata.album_artist.clone(),
        genre: metadata.genre.clone(),
        track_number: metadata.track_number,
        disc_number: metadata.disc_number,
        duration: metadata.duration,
    }
}

pub(super) fn install_mpris_command_consumer(
    receiver: MprisCommandReceiver,
    command_controller: SharedCommandController,
    playback_changed: PlaybackChangedCallback,
    titlebar: Titlebar,
    app: gtk::Application,
    window: gtk::ApplicationWindow,
) {
    // No receiver means MPRIS startup failed; the UI just runs without
    // a media-key bridge, and the dropped sender on the desktop side
    // means future try_send calls would silently no-op anyway.
    glib::MainContext::default().spawn_local(async move {
        while let Ok(command) = receiver.recv().await {
            handle_mpris_command(
                command,
                &command_controller,
                &playback_changed,
                &titlebar,
                &app,
                &window,
            );
        }
    });
}

fn handle_mpris_command(
    command: sustain_desktop::MprisCommand,
    command_controller: &SharedCommandController,
    playback_changed: &PlaybackChangedCallback,
    titlebar: &Titlebar,
    app: &gtk::Application,
    window: &gtk::ApplicationWindow,
) {
    use sustain_desktop::MprisCommand;

    // Mapping MPRIS semantics into Sustain's PlaybackCommand surface:
    //
    // * `Play` is "resume from paused/stopped"; MPRIS clients use it as a
    //   distinct verb from `Pause`/`PlayPause` for state machines that
    //   want to be explicit. Map to `Resume`, which the runtime no-ops
    //   when there is no track loaded — the equivalent of MPRIS's
    //   "Play has no effect" clause for an empty queue.
    // * `Stop` is a hard stop with position reset; map to the existing
    //   `Stop` command.
    // * `Raise` / `Quit` are not playback at all; they are routed to GTK
    //   window/application actions directly.
    // * A volume moves the slider, which plays and saves it as a drag
    //   there would.
    let playback_command = match command {
        MprisCommand::Raise => {
            window.present();
            return;
        }
        MprisCommand::Quit => {
            crate::quit_application(app);
            return;
        }
        MprisCommand::SetVolume(volume) => {
            titlebar.set_volume(volume);
            return;
        }
        MprisCommand::PlayPause => PlaybackCommand::TogglePlayPause,
        MprisCommand::Play => PlaybackCommand::Resume,
        MprisCommand::Pause => PlaybackCommand::Pause,
        MprisCommand::Stop => PlaybackCommand::Stop,
        // Treat the desktop-integration Next (media keys, MPRIS clients,
        // GNOME shortcuts) as a user-initiated skip, matching the
        // titlebar Next button. Only the EOS auto-advance path stays on
        // PlayNextTrack so natural track endings never inflate
        // skip_count.
        MprisCommand::Next => PlaybackCommand::SkipCurrentTrack,
        MprisCommand::Previous => PlaybackCommand::PlayPreviousTrack,
        MprisCommand::SetPosition { track_id, position } => {
            let playing = command_controller
                .runtime()
                .borrow()
                .playback_state()
                .playable();
            if playing != Some(track_id) {
                return;
            }
            PlaybackCommand::Seek(position)
        }
    };
    if command_controller.dispatch_succeeded(ApplicationCommand::Playback(playback_command)) {
        playback_changed();
    }
}
