// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! MPRIS 2.2 server.
//!
//! Wayland desktops (and most modern Linux DEs) do not deliver the XF86
//! media keys to applications as keyboard events. The compositor catches
//! them and dispatches `Play`/`Pause`/`Next`/`Previous` over D-Bus to
//! whichever process implements the standard MPRIS interfaces at
//! `/org/mpris/MediaPlayer2`. Without an MPRIS server, an application is
//! invisible to the media-key bridge regardless of focus or GTK keyboard
//! shortcuts.
//!
//! ## Threading model
//!
//! zbus is async-first, but the rest of Sustain runs the domain model on
//! the GTK main thread inside `Rc<RefCell<…>>`. Mixing the two requires a
//! handoff:
//!
//! * A dedicated `sustain-mpris` thread runs `async_io::block_on` driving
//!   the zbus connection. It is the only thread that ever touches the bus.
//! * Inbound method calls (delivered by zbus on the worker thread) invoke
//!   the caller-supplied [`MprisPlaybackSink`] closure. The UI side wires
//!   that closure to push a [`MprisCommand`] into a cross-thread channel
//!   that a `glib::MainContext::spawn_local` task drains on the main
//!   thread, where it is safe to touch the runtime.
//! * Outbound state updates from the main thread come in through the
//!   `MprisService::publish_*` methods. They are forwarded to the worker
//!   thread through an internal unbounded channel; the worker mutates the
//!   interface state and emits `PropertiesChanged`.
//!
//! ## Startup and shutdown
//!
//! [`MprisService::start`] returns immediately: the bus connection and
//! name acquisition happen on the worker thread, off the cold-start
//! critical path, so window launch never waits on D-Bus. A hung or
//! unavailable bus is bounded by a timeout and disables MPRIS rather than
//! hanging anything.
//!
//! [`MprisService`] holds the only senders for the outbound update channel
//! and a shutdown channel. Dropping the service closes both: closing the
//! update channel makes a connected worker's `recv().await` return `Err`
//! and exit its drain loop (dropping the zbus connection releases the bus
//! name); closing the shutdown channel cancels a worker still racing the
//! bus connection. Either way the drop joins the worker thread, so the bus
//! name is gone by the time the call returns.

use std::{
    collections::HashMap,
    future::Future,
    sync::Arc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use async_channel::Sender;
use async_io::Timer;
use futures_lite::FutureExt;
use sustain_app_runtime::{PlayableId, PlaybackState, VolumePercent};
use zbus::{
    ObjectPath, OwnedObjectPath, OwnedVariant, Variant, connection, interface,
    object_server::{InterfaceRef, SignalEmitter},
};

use crate::{DesktopError, DesktopResult, NowPlayingMetadata};

/// Well-known bus name. The MPRIS 2.2 spec recommends
/// `org.mpris.MediaPlayer2.<player>` where `<player>` is a short, stable
/// application identifier. We deliberately use the short `sustain` name
/// rather than the full reverse-DNS app id (`io.github.open_sustain.sustain`)
/// because that is what every other Linux music player ships and what
/// `playerctl`/`gnome-shell` autocomplete against. Multi-instance
/// disambiguation per the spec (`.instance<pid>` suffix) is deferred
/// until the single-instance enforcement work lands.
const BUS_NAME: &str = "org.mpris.MediaPlayer2.sustain";
const OBJECT_PATH: &str = "/org/mpris/MediaPlayer2";
const DESKTOP_ENTRY: &str = "io.github.open_sustain.sustain";
const IDENTITY: &str = "Sustain";

/// The path used for `mpris:trackid` when no track is currently active.
/// MPRIS 2.2 reserves `/org/mpris/MediaPlayer2/TrackList/NoTrack` for
/// this purpose; some clients (e.g. plasma-applets) misbehave if the
/// trackid is missing or empty rather than this sentinel.
const TRACK_ID_NONE: &str = "/org/mpris/MediaPlayer2/TrackList/NoTrack";

/// Inbound command from the bus. Translated by the UI side into the
/// appropriate `PlaybackCommand` / GTK action; the desktop crate stays
/// agnostic of what `Play` vs `Resume` means in the domain model.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MprisCommand {
    Raise,
    Quit,
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    /// Move `track_id` to `position`: a `Seek` or `SetPosition` the
    /// service checked against the track it names. Ignore it unless
    /// `track_id` still is the one playing: the bus may have answered for
    /// a track that has just ended.
    SetPosition {
        track_id: PlayableId,
        position: Duration,
    },
    SetVolume(VolumePercent),
}

/// The cover of `track_id`, as a URI the desktop can read. Shown only
/// while `track_id` is the track the metadata describes, so a cover still
/// being written for an earlier track never shows on the next one.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackArt {
    pub track_id: PlayableId,
    pub url: String,
}

/// Callback invoked on the MPRIS worker thread whenever the bus delivers
/// a method call. Implementations MUST be cheap and non-blocking — they
/// run inside the zbus async runtime — and MUST be safe to call from a
/// thread that does not own the GTK runtime. The typical pattern is to
/// push the command into a thread-safe channel and let a main-thread
/// task drain it.
pub struct MprisPlaybackSink(Box<dyn Fn(MprisCommand) + Send + Sync>);

impl MprisPlaybackSink {
    pub fn new<F>(callback: F) -> Self
    where
        F: Fn(MprisCommand) + Send + Sync + 'static,
    {
        Self(Box::new(callback))
    }

    fn invoke(&self, command: MprisCommand) {
        (self.0)(command);
    }
}

pub struct MprisStartConfig {
    pub command_sink: MprisPlaybackSink,
}

/// How long the background worker waits for the session bus before
/// giving up and disabling MPRIS. It bounds resource use and shutdown
/// latency on a hung or unhealthy bus; it never gates window
/// presentation, which has already happened by the time it matters.
const BOOTSTRAP_TIMEOUT: Duration = Duration::from_secs(5);

pub struct MprisService {
    update_tx: Sender<MprisUpdate>,
    /// Closed on drop to cancel a worker still racing the bus connection
    /// (the update channel only wakes a worker that already reached its
    /// drain loop).
    shutdown_tx: Sender<()>,
    worker: Option<JoinHandle<()>>,
}

impl MprisService {
    /// Spawn the MPRIS worker and return immediately. Connecting to the
    /// session bus, acquiring the well-known name, and publishing the
    /// objects all happen on the worker thread, *off* the cold-start
    /// critical path — `start` never blocks on D-Bus, so window
    /// presentation and the 400 ms first-idle budget never wait on it.
    ///
    /// State published before the bus is ready queues on the unbounded
    /// update channel and is applied once bootstrap completes; a hung or
    /// unavailable bus is bounded by a fixed `BOOTSTRAP_TIMEOUT` and
    /// surfaces as a logged "disabled" rather than as a launch hang.
    /// `start` itself only fails if the worker thread cannot be spawned.
    pub fn start(config: MprisStartConfig) -> DesktopResult<Self> {
        Self::start_with_connector(config, BOOTSTRAP_TIMEOUT, build_connection)
    }

    /// Bootstrap seam shared by [`Self::start`] and the tests: `connect`
    /// produces the bus-connection future. Tests substitute connectors
    /// that delay, fail, or never resolve to exercise the bounded-timeout
    /// and shutdown-cancellation paths without a live session bus.
    fn start_with_connector<C, F>(
        config: MprisStartConfig,
        bootstrap_timeout: Duration,
        connect: C,
    ) -> DesktopResult<Self>
    where
        C: FnOnce(Arc<MprisPlaybackSink>) -> F + Send + 'static,
        F: Future<Output = zbus::Result<zbus::Connection>>,
    {
        let (update_tx, update_rx) = async_channel::unbounded::<MprisUpdate>();
        let (shutdown_tx, shutdown_rx) = async_channel::bounded::<()>(1);
        let command_sink = Arc::new(config.command_sink);
        let profiler = sustain_profiler::ProfileScope::start();

        let worker = thread::Builder::new()
            .name("sustain-mpris".to_owned())
            .spawn(move || {
                async_io::block_on(async move {
                    // Race the connection against a bounded timeout and the
                    // shutdown signal so neither a hung bus nor an early
                    // drop can wedge the worker — launch already returned
                    // and never waits on any of these.
                    let timeout = async {
                        Timer::after(bootstrap_timeout).await;
                        Err::<zbus::Connection, _>(zbus::Error::Failure(
                            "MPRIS session bus connection timed out".to_owned(),
                        ))
                    };
                    let cancelled = async {
                        let _ = shutdown_rx.recv().await;
                        Err::<zbus::Connection, _>(zbus::Error::Failure(
                            "MPRIS bootstrap cancelled".to_owned(),
                        ))
                    };
                    let connection = match connect(command_sink).or(timeout).or(cancelled).await {
                        Ok(connection) => connection,
                        Err(error) => {
                            eprintln!("Sustain: MPRIS (media key) integration disabled: {error}");
                            return;
                        }
                    };
                    if let Some(profiler) = profiler {
                        sustain_profiler::profile!(
                            "mpris: ready at {:.1}ms (off the cold-start path)",
                            profiler.elapsed_ms()
                        );
                    }

                    let player_ref: InterfaceRef<PlayerInterface> =
                        match connection.object_server().interface(OBJECT_PATH).await {
                            Ok(player_ref) => player_ref,
                            Err(error) => {
                                eprintln!("sustain MPRIS: lost player interface handle: {error:?}");
                                return;
                            }
                        };

                    while let Ok(update) = update_rx.recv().await {
                        if let Err(error) = apply_update(&player_ref, update).await {
                            eprintln!("sustain MPRIS: property push failed: {error:?}");
                        }
                    }

                    // The outbound channel was closed (service dropped).
                    // Releasing `connection` here drops the bus name.
                    drop(connection);
                });
            })
            .map_err(DesktopError::ThreadSpawnFailed)?;

        Ok(Self {
            update_tx,
            shutdown_tx,
            worker: Some(worker),
        })
    }

    pub fn publish_playback_state(&self, state: PlaybackState) {
        // Unbounded channel: send only fails when the channel is closed,
        // i.e. the worker thread has exited. In that case the silent drop
        // is intentional — there is no point in surfacing it to the UI
        // and a panic here would crash the app over a missing media-key
        // bridge.
        let _ = self.update_tx.try_send(MprisUpdate::PlaybackState(state));
    }

    pub fn publish_now_playing(&self, metadata: NowPlayingMetadata) {
        let _ = self.update_tx.try_send(MprisUpdate::NowPlaying(metadata));
    }

    /// The cover to show, or `None` to show none.
    pub fn publish_art(&self, art: Option<TrackArt>) {
        let _ = self.update_tx.try_send(MprisUpdate::Art(art));
    }

    pub fn publish_volume(&self, volume: VolumePercent) {
        let _ = self.update_tx.try_send(MprisUpdate::Volume(volume));
    }
}

impl Drop for MprisService {
    fn drop(&mut self) {
        // Close both channels so the worker exits promptly whatever phase
        // it is in: the update channel wakes a connected worker's drain
        // loop (dropping the connection releases the bus name); the
        // shutdown channel cancels a worker still racing the bus
        // connection. The join then returns without waiting on the bus.
        self.update_tx.close();
        self.shutdown_tx.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[derive(Debug)]
enum MprisUpdate {
    PlaybackState(PlaybackState),
    NowPlaying(NowPlayingMetadata),
    Art(Option<TrackArt>),
    Volume(VolumePercent),
}

async fn build_connection(command_sink: Arc<MprisPlaybackSink>) -> zbus::Result<zbus::Connection> {
    let root = RootInterface {
        command_sink: Arc::clone(&command_sink),
    };
    let player = PlayerInterface::new(command_sink);
    connection::Builder::session()
        .name(BUS_NAME)
        .serve_at(OBJECT_PATH, root)
        .serve_at(OBJECT_PATH, player)
        .build()
        .await
}

async fn apply_update(
    player_ref: &InterfaceRef<PlayerInterface>,
    update: MprisUpdate,
) -> zbus::Result<()> {
    match update {
        MprisUpdate::PlaybackState(state) => {
            let new_status = playback_status_text(&state).to_owned();
            let new_has_track = state.playable().is_some();
            // A loading track does not take a seek yet.
            let new_seekable = matches!(
                state,
                PlaybackState::Playing { .. } | PlaybackState::Paused { .. }
            );
            let (status_changed, capabilities_changed, seeked_to) = {
                let mut iface = player_ref.get_mut().await;
                let status_changed = iface.playback_status != new_status;
                let capabilities_changed =
                    iface.has_active_track != new_has_track || iface.seekable != new_seekable;
                iface.playback_status = new_status;
                // Re-anchor the position baseline to this state. While
                // playing it advances from here without further updates;
                // pause/seek/track-change/stop re-anchor or freeze it.
                let now = iface.origin.elapsed();
                let seeked_to = iface.position.apply_state(&state, now);
                iface.has_active_track = new_has_track;
                iface.seekable = new_seekable;
                (status_changed, capabilities_changed, seeked_to)
            };
            let iface = player_ref.get().await;
            let emitter = player_ref.signal_emitter();
            if status_changed {
                iface.playback_status_changed(emitter).await?;
            }
            if capabilities_changed {
                iface.can_play_changed(emitter).await?;
                iface.can_pause_changed(emitter).await?;
                iface.can_go_next_changed(emitter).await?;
                iface.can_go_previous_changed(emitter).await?;
                iface.can_seek_changed(emitter).await?;
            }
            if let Some(position) = seeked_to {
                PlayerInterface::seeked(emitter, position).await?;
            }
        }
        MprisUpdate::NowPlaying(metadata) => {
            let duration_micros = metadata.duration.map(duration_to_micros).unwrap_or(0);
            let metadata_changed = {
                let mut iface = player_ref.get_mut().await;
                // Keep the clamp bound current so the advancing position
                // never runs past the end of the track.
                iface.position.set_duration_micros(duration_micros);
                iface.now_playing = metadata;
                iface.rebuild_metadata()
            };
            // A pause/resume re-publishes the same now-playing snapshot;
            // only a real change is worth a PropertiesChanged broadcast
            // (matching the equality guard the PlaybackState branch
            // already applies).
            if metadata_changed {
                let iface = player_ref.get().await;
                iface.metadata_changed(player_ref.signal_emitter()).await?;
            }
        }
        MprisUpdate::Art(art) => {
            let metadata_changed = {
                let mut iface = player_ref.get_mut().await;
                iface.art = art;
                iface.rebuild_metadata()
            };
            if metadata_changed {
                let iface = player_ref.get().await;
                iface.metadata_changed(player_ref.signal_emitter()).await?;
            }
        }
        MprisUpdate::Volume(volume) => {
            let volume_changed = {
                let mut iface = player_ref.get_mut().await;
                let volume_changed = iface.volume != volume;
                iface.volume = volume;
                volume_changed
            };
            if volume_changed {
                let iface = player_ref.get().await;
                iface.volume_changed(player_ref.signal_emitter()).await?;
            }
        }
    }
    Ok(())
}

/// Where a `Seek` by `offset_micros` from `position_micros` lands, in a
/// track `duration_micros` long (`0` when unknown).
#[derive(Debug, Eq, PartialEq)]
enum SeekTarget {
    Position(Duration),
    /// Past the end: the spec has the seek act as `Next`.
    PastTheEnd,
}

fn seek_target(position_micros: i64, offset_micros: i64, duration_micros: i64) -> SeekTarget {
    let target = position_micros.saturating_add(offset_micros);
    if duration_micros > 0 && target > duration_micros {
        return SeekTarget::PastTheEnd;
    }
    // Back past the start lands on the start.
    SeekTarget::Position(micros_to_duration(target.max(0)))
}

/// The position a `SetPosition` to `position_micros` moves to, in a track
/// `duration_micros` long (`0` when unknown). `None` for a position before
/// the start or past the end, which the spec has the call ignore.
fn set_position_target(position_micros: i64, duration_micros: i64) -> Option<Duration> {
    if position_micros < 0 || (duration_micros > 0 && position_micros > duration_micros) {
        return None;
    }
    Some(micros_to_duration(position_micros))
}

fn micros_to_duration(micros: i64) -> Duration {
    Duration::from_micros(u64::try_from(micros).unwrap_or(0))
}

fn playback_status_text(state: &PlaybackState) -> &'static str {
    match state {
        PlaybackState::Playing { .. } | PlaybackState::Loading { .. } => "Playing",
        PlaybackState::Paused { .. } => "Paused",
        PlaybackState::Stopped => "Stopped",
    }
}

fn playback_position_micros(state: &PlaybackState) -> i64 {
    let position = match state {
        PlaybackState::Playing { position, .. } | PlaybackState::Paused { position, .. } => {
            *position
        }
        PlaybackState::Loading { .. } | PlaybackState::Stopped => return 0,
    };
    duration_to_micros(position)
}

fn duration_to_micros(duration: Duration) -> i64 {
    i64::try_from(duration.as_micros()).unwrap_or(i64::MAX)
}

/// MPRIS `Position` modelled as a monotonic baseline rather than a frozen
/// scalar. While playing, the reported position is the last sampled
/// position plus the monotonic time elapsed since that sample; while
/// paused, loading, or stopped it stays frozen. Computing it at read time
/// means the property advances for polling clients (`playerctl`, GNOME)
/// without any periodic GTK publication, and a wall-clock change cannot
/// perturb it because the baseline is taken from a monotonic source.
/// How far a published position may sit from the one the tracker had
/// reached before it counts as a jump. A position is sampled, then crosses
/// a thread to get here, so two readings of one uninterrupted playback
/// never agree to the microsecond.
const SEEK_TOLERANCE_MICROS: u64 = 250_000;

#[derive(Debug, Default)]
struct PositionTracker {
    /// What the position belongs to; a jump is only one within it.
    playable: Option<PlayableId>,
    /// Position sampled the last time [`Self::apply_state`] ran.
    base_micros: i64,
    /// Monotonic clock reading when `base_micros` was sampled, set only
    /// while playing. `None` freezes the position at `base_micros`.
    advancing_since: Option<Duration>,
    /// Known track duration in micros, or `0` when unknown. Clamps the
    /// advancing position so it can never run past the end of the track.
    duration_micros: i64,
}

impl PositionTracker {
    /// Adopt a playback state sampled at monotonic time `now`. Playing
    /// starts the position advancing from its reported offset; pause and
    /// seek re-anchor to the new offset and freeze/continue accordingly;
    /// loading and stop reset to zero.
    ///
    /// Returns the new position when it is a jump within the same track:
    /// one that clients following the position on their own clock could
    /// not have predicted, and must be told of with `Seeked`.
    fn apply_state(&mut self, state: &PlaybackState, now: Duration) -> Option<i64> {
        let predicted = self.position_micros(now);
        let playable = state.playable();
        let same_track = playable.is_some() && playable == self.playable;
        self.playable = playable;
        self.base_micros = playback_position_micros(state);
        self.advancing_since = matches!(state, PlaybackState::Playing { .. }).then_some(now);
        let position = self.position_micros(now);
        (same_track && position.abs_diff(predicted) > SEEK_TOLERANCE_MICROS).then_some(position)
    }

    /// Update the clamp bound when now-playing metadata changes.
    fn set_duration_micros(&mut self, duration_micros: i64) {
        self.duration_micros = duration_micros.max(0);
    }

    /// The current position in micros at monotonic time `now`.
    fn position_micros(&self, now: Duration) -> i64 {
        let mut micros = self.base_micros;
        if let Some(since) = self.advancing_since {
            let elapsed = now.saturating_sub(since);
            micros = micros.saturating_add(duration_to_micros(elapsed));
        }
        if self.duration_micros > 0 {
            micros = micros.min(self.duration_micros);
        }
        micros.max(0)
    }
}

fn build_mpris_metadata(
    metadata: &NowPlayingMetadata,
    art: Option<&TrackArt>,
) -> HashMap<String, OwnedVariant> {
    let mut map: HashMap<String, OwnedVariant> = HashMap::new();

    let track_id_path = metadata
        .track_id
        .map(track_object_path)
        .unwrap_or_else(|| OwnedObjectPath::try_from(TRACK_ID_NONE).unwrap_or_default());
    map.insert(
        "mpris:trackid".to_owned(),
        owned_value(Variant::from(track_id_path)),
    );

    if let Some(duration) = metadata.duration {
        let micros = i64::try_from(duration.as_micros()).unwrap_or(i64::MAX);
        map.insert(
            "mpris:length".to_owned(),
            owned_value(Variant::from(micros)),
        );
    }

    if let Some(title) = metadata.title.as_deref().filter(|value| !value.is_empty()) {
        map.insert(
            "xesam:title".to_owned(),
            owned_value(Variant::from(title.to_owned())),
        );
    }
    if let Some(artist) = metadata.artist.as_deref().filter(|value| !value.is_empty()) {
        map.insert(
            "xesam:artist".to_owned(),
            owned_value(Variant::from(vec![artist.to_owned()])),
        );
    }
    if let Some(album) = metadata.album.as_deref().filter(|value| !value.is_empty()) {
        map.insert(
            "xesam:album".to_owned(),
            owned_value(Variant::from(album.to_owned())),
        );
    }
    if let Some(album_artist) = metadata
        .album_artist
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        map.insert(
            "xesam:albumArtist".to_owned(),
            owned_value(Variant::from(vec![album_artist.to_owned()])),
        );
    }
    if let Some(genre) = metadata.genre.as_deref().filter(|value| !value.is_empty()) {
        map.insert(
            "xesam:genre".to_owned(),
            owned_value(Variant::from(vec![genre.to_owned()])),
        );
    }
    if let Some(track_number) = metadata.track_number {
        let value = i32::try_from(track_number).unwrap_or(i32::MAX);
        map.insert(
            "xesam:trackNumber".to_owned(),
            owned_value(Variant::from(value)),
        );
    }
    if let Some(disc_number) = metadata.disc_number {
        let value = i32::try_from(disc_number).unwrap_or(i32::MAX);
        map.insert(
            "xesam:discNumber".to_owned(),
            owned_value(Variant::from(value)),
        );
    }
    if let Some(art) = art.filter(|art| metadata.track_id == Some(art.track_id)) {
        map.insert(
            "mpris:artUrl".to_owned(),
            owned_value(Variant::from(art.url.clone())),
        );
    }

    map
}

fn track_object_path(playable: PlayableId) -> OwnedObjectPath {
    // Wrap the integer track id in a path under our app's reverse-DNS
    // root so clients can disambiguate Sustain's track ids from other
    // players'. Underscores in path segments are valid per the D-Bus
    // spec, so the `open_sustain` segment is fine as-is. A disc track
    // has a path of its own, so it never aliases a library track.
    let path = match playable {
        PlayableId::Library(track_id) => {
            format!("/io/github/open_sustain/sustain/track/{}", track_id.get())
        }
        PlayableId::AudioCdTrack { number } => {
            format!("/io/github/open_sustain/sustain/audio_cd_track/{number}")
        }
    };
    OwnedObjectPath::try_from(path)
        .unwrap_or_else(|_| OwnedObjectPath::try_from(TRACK_ID_NONE).unwrap_or_default())
}

fn owned_value(value: Variant<'_>) -> OwnedVariant {
    // zbus's `Variant::try_to_owned` is fallible only for unrepresentable
    // variants (file descriptors, etc.); the variants we construct above
    // are all simple containers. Fall back to an empty string on the
    // theoretical error to keep the metadata dict well-typed rather than
    // panicking inside the publish path.
    value
        .try_to_owned()
        .unwrap_or_else(|_| OwnedVariant::from(zbus::Str::from_static("")))
}

struct RootInterface {
    command_sink: Arc<MprisPlaybackSink>,
}

#[interface(name = "org.mpris.MediaPlayer2")]
#[allow(
    clippy::unused_async,
    reason = "zbus D-Bus methods use async signatures even when a method only forwards a command"
)]
impl RootInterface {
    async fn raise(&self) {
        self.command_sink.invoke(MprisCommand::Raise);
    }

    async fn quit(&self) {
        self.command_sink.invoke(MprisCommand::Quit);
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn fullscreen(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn can_set_fullscreen(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> &str {
        IDENTITY
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> &str {
        DESKTOP_ENTRY
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct PlayerInterface {
    command_sink: Arc<MprisPlaybackSink>,
    playback_status: String,
    /// What the metadata describes, and the cover last published: the
    /// two `metadata` is built from.
    now_playing: NowPlayingMetadata,
    art: Option<TrackArt>,
    metadata: HashMap<String, OwnedVariant>,
    volume: VolumePercent,
    /// Monotonic origin for the position baseline. `origin.elapsed()` is
    /// the clock fed to [`PositionTracker`]; it never runs backward and is
    /// immune to wall-clock adjustments.
    origin: Instant,
    position: PositionTracker,
    /// Tracks whether the current `PlaybackState` carries an active track,
    /// which is what `CanPlay` / `CanPause` / `CanGoNext` / `CanGoPrevious`
    /// gate on for now. The queue layer always allows next/previous to
    /// fall through to a no-op so the buttons can stay always-enabled in
    /// the UI; we mirror that policy here.
    has_active_track: bool,
    /// Whether the track plays or is paused: what `CanSeek` gates on.
    seekable: bool,
}

impl PlayerInterface {
    fn new(command_sink: Arc<MprisPlaybackSink>) -> Self {
        Self {
            command_sink,
            playback_status: "Stopped".to_owned(),
            now_playing: NowPlayingMetadata::default(),
            art: None,
            metadata: HashMap::new(),
            volume: VolumePercent::default(),
            origin: Instant::now(),
            position: PositionTracker::default(),
            has_active_track: false,
            seekable: false,
        }
    }

    /// Rebuild `metadata` from what it is built from; whether it changed.
    fn rebuild_metadata(&mut self) -> bool {
        let metadata = build_mpris_metadata(&self.now_playing, self.art.as_ref());
        let changed = self.metadata != metadata;
        self.metadata = metadata;
        changed
    }
}

#[interface(name = "org.mpris.MediaPlayer2.Player")]
#[allow(
    clippy::unused_async,
    reason = "zbus D-Bus methods use async signatures even when a method only forwards a command"
)]
impl PlayerInterface {
    async fn next(&self) {
        self.command_sink.invoke(MprisCommand::Next);
    }

    async fn previous(&self) {
        self.command_sink.invoke(MprisCommand::Previous);
    }

    async fn pause(&self) {
        self.command_sink.invoke(MprisCommand::Pause);
    }

    async fn play_pause(&self) {
        self.command_sink.invoke(MprisCommand::PlayPause);
    }

    async fn stop(&self) {
        self.command_sink.invoke(MprisCommand::Stop);
    }

    async fn play(&self) {
        self.command_sink.invoke(MprisCommand::Play);
    }

    /// Seek by `offset` microseconds from the current position.
    async fn seek(&self, offset: i64) {
        let Some(track_id) = self.position.playable.filter(|_| self.seekable) else {
            return;
        };
        let position = self.position.position_micros(self.origin.elapsed());
        let command = match seek_target(position, offset, self.position.duration_micros) {
            SeekTarget::Position(position) => MprisCommand::SetPosition { track_id, position },
            SeekTarget::PastTheEnd => MprisCommand::Next,
        };
        self.command_sink.invoke(command);
    }

    /// Move to `position` microseconds into the track `track_id` names,
    /// unless another track plays by now.
    async fn set_position(&self, track_id: ObjectPath<'_>, position: i64) {
        let Some(playing) = self.position.playable.filter(|_| self.seekable) else {
            return;
        };
        if track_object_path(playing).as_str() != track_id.as_str() {
            return;
        }
        if let Some(position) = set_position_target(position, self.position.duration_micros) {
            self.command_sink.invoke(MprisCommand::SetPosition {
                track_id: playing,
                position,
            });
        }
    }

    #[zbus(property)]
    fn playback_status(&self) -> &str {
        &self.playback_status
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedVariant> {
        // zbus serializes the value, so this clone is unavoidable — the
        // dict is small (a handful of entries) and only sent on
        // PropertiesChanged plus explicit Get calls.
        let mut clone = HashMap::with_capacity(self.metadata.len());
        for (key, value) in &self.metadata {
            if let Ok(owned) = value.try_clone() {
                clone.insert(key.clone(), owned);
            }
        }
        clone
    }

    #[zbus(property)]
    fn position(&self) -> i64 {
        // Computed at read time so the property advances during playback
        // without any periodic publication; frozen while paused/stopped.
        self.position.position_micros(self.origin.elapsed())
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.volume.as_scalar()
    }

    /// Below 0.0 is silence, as the spec has it; Sustain plays no louder
    /// than full volume, 1.0. The value is the one asked for until the
    /// player confirms the one it took.
    #[zbus(property)]
    fn set_volume(&mut self, volume: f64) {
        self.volume = VolumePercent::from_scalar(volume);
        self.command_sink
            .invoke(MprisCommand::SetVolume(self.volume));
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        1.0
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        self.has_active_track
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        self.has_active_track
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        self.has_active_track
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        self.has_active_track
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.seekable
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }

    /// The position moved in a way the playback status does not explain;
    /// `position` is the new one, in microseconds.
    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use sustain_app_runtime::{PlayableId, PlaybackState, TrackId};

    use super::{
        MprisPlaybackSink, MprisService, MprisStartConfig, NowPlayingMetadata, PositionTracker,
        SeekTarget, TrackArt, build_mpris_metadata, playback_position_micros, playback_status_text,
        seek_target, set_position_target,
    };

    fn track_id(value: i64) -> PlayableId {
        PlayableId::Library(TrackId::new(value).expect("positive test track id"))
    }

    fn silent_config() -> MprisStartConfig {
        MprisStartConfig {
            command_sink: MprisPlaybackSink::new(|_command| {}),
        }
    }

    #[test]
    fn start_does_not_block_on_the_bus_and_drops_cleanly() {
        // Uses the real connector. In the test environment the session bus
        // is typically absent, so the connection fails fast on the worker
        // thread — but either way `start` must return promptly (it never
        // waits on D-Bus) and publishing before the bus is ready must be
        // safe, queueing rather than panicking.
        let started = Instant::now();
        let service = MprisService::start(silent_config()).expect("spawn worker");
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "start must not block on the session bus"
        );

        service.publish_playback_state(PlaybackState::Stopped);
        service.publish_now_playing(NowPlayingMetadata::default());

        drop(service);
    }

    #[test]
    fn bootstrap_is_bounded_by_the_timeout() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        struct DropFlag(Arc<AtomicBool>);
        impl Drop for DropFlag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let connect_future_dropped = Arc::new(AtomicBool::new(false));
        let flag = connect_future_dropped.clone();
        // A connector that never resolves stands in for a hung session bus.
        let service = MprisService::start_with_connector(
            silent_config(),
            Duration::from_millis(50),
            move |_sink| {
                let guard = DropFlag(flag);
                async move {
                    // Held inside the future so it drops only when the
                    // bootstrap is abandoned — i.e. when the timeout wins.
                    let _guard = guard;
                    std::future::pending::<zbus::Result<zbus::Connection>>().await
                }
            },
        )
        .expect("spawn worker");

        // Without ever dropping the service, the timeout alone must end the
        // bootstrap and abandon the connect future.
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            connect_future_dropped.load(Ordering::SeqCst),
            "a hung bus connection must be bounded by the bootstrap timeout"
        );

        drop(service);
    }

    #[test]
    fn dropping_the_service_cancels_an_in_flight_bootstrap() {
        // Never-resolving connector + effectively-infinite timeout: only
        // the shutdown signal from drop can end the bootstrap.
        let service = MprisService::start_with_connector(
            silent_config(),
            Duration::from_secs(3600),
            |_sink| std::future::pending::<zbus::Result<zbus::Connection>>(),
        )
        .expect("spawn worker");

        let started = Instant::now();
        drop(service);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "drop must cancel an in-flight bootstrap and join promptly"
        );
    }

    /// Drives `PositionTracker` with an explicit monotonic clock so the
    /// advancing-position logic is tested without a real bus or wall time.
    fn at(micros: u64) -> Duration {
        Duration::from_micros(micros)
    }

    #[test]
    fn position_advances_while_playing_without_republication() {
        let mut tracker = PositionTracker::default();
        // Playback starts at 1s, sampled at monotonic t=10s.
        tracker.apply_state(
            &PlaybackState::Playing {
                track_id: track_id(1),
                position: Duration::from_secs(1),
            },
            at(10_000_000),
        );

        // 2.5s of monotonic time later, with no further update, the
        // position has advanced by 2.5s.
        assert_eq!(tracker.position_micros(at(12_500_000)), 3_500_000);
    }

    #[test]
    fn position_freezes_while_paused_and_resumes_from_the_paused_offset() {
        let mut tracker = PositionTracker::default();
        tracker.apply_state(
            &PlaybackState::Paused {
                track_id: track_id(1),
                position: Duration::from_secs(5),
            },
            at(10_000_000),
        );

        // Monotonic time keeps moving, but a paused position does not.
        assert_eq!(tracker.position_micros(at(13_000_000)), 5_000_000);

        // Resuming re-anchors at the paused offset and advances from there.
        tracker.apply_state(
            &PlaybackState::Playing {
                track_id: track_id(1),
                position: Duration::from_secs(5),
            },
            at(13_000_000),
        );
        assert_eq!(tracker.position_micros(at(14_000_000)), 6_000_000);
    }

    #[test]
    fn seek_reanchors_the_advancing_baseline() {
        let mut tracker = PositionTracker::default();
        tracker.apply_state(
            &PlaybackState::Playing {
                track_id: track_id(1),
                position: Duration::from_secs(1),
            },
            at(10_000_000),
        );
        // A seek republishes Playing at the new offset (e.g. 30s).
        let seeked_to = tracker.apply_state(
            &PlaybackState::Playing {
                track_id: track_id(1),
                position: Duration::from_secs(30),
            },
            at(11_000_000),
        );
        assert_eq!(seeked_to, Some(30_000_000));
        assert_eq!(tracker.position_micros(at(11_500_000)), 30_500_000);
    }

    #[test]
    fn a_position_the_clock_predicted_is_not_a_seek() {
        let mut tracker = PositionTracker::default();
        let playing = |seconds: u64| PlaybackState::Playing {
            track_id: track_id(1),
            position: Duration::from_secs(seconds),
        };
        assert_eq!(tracker.apply_state(&playing(1), at(10_000_000)), None);
        // One second later the same playback is published a second in.
        assert_eq!(tracker.apply_state(&playing(2), at(11_000_000)), None);
        // Pausing and resuming where it stood moves nothing.
        let paused = PlaybackState::Paused {
            track_id: track_id(1),
            position: Duration::from_secs(3),
        };
        assert_eq!(tracker.apply_state(&paused, at(12_000_000)), None);
        assert_eq!(tracker.apply_state(&playing(3), at(60_000_000)), None);
    }

    #[test]
    fn another_track_starting_is_not_a_seek() {
        let mut tracker = PositionTracker::default();
        tracker.apply_state(
            &PlaybackState::Playing {
                track_id: track_id(1),
                position: Duration::from_secs(90),
            },
            at(10_000_000),
        );
        let next = PlaybackState::Playing {
            track_id: track_id(2),
            position: Duration::ZERO,
        };
        assert_eq!(tracker.apply_state(&next, at(11_000_000)), None);
        assert_eq!(
            tracker.apply_state(&PlaybackState::Stopped, at(12_000_000)),
            None
        );
    }

    #[test]
    fn stop_and_track_replacement_reset_the_baseline() {
        let mut tracker = PositionTracker::default();
        tracker.apply_state(
            &PlaybackState::Playing {
                track_id: track_id(1),
                position: Duration::from_secs(42),
            },
            at(10_000_000),
        );

        tracker.apply_state(&PlaybackState::Stopped, at(11_000_000));
        assert_eq!(tracker.position_micros(at(20_000_000)), 0);

        // A new track starts near zero and advances from there.
        tracker.apply_state(
            &PlaybackState::Playing {
                track_id: track_id(2),
                position: Duration::ZERO,
            },
            at(12_000_000),
        );
        assert_eq!(tracker.position_micros(at(12_750_000)), 750_000);
    }

    #[test]
    fn advancing_position_is_clamped_to_known_duration() {
        let mut tracker = PositionTracker::default();
        tracker.set_duration_micros(2_000_000);
        tracker.apply_state(
            &PlaybackState::Playing {
                track_id: track_id(1),
                position: Duration::from_secs(1),
            },
            at(10_000_000),
        );

        // 5s of elapsed monotonic time would put the raw position at 6s,
        // but the 2s track duration clamps it.
        assert_eq!(tracker.position_micros(at(15_000_000)), 2_000_000);
    }

    #[test]
    fn playback_status_text_maps_each_variant() {
        assert_eq!(playback_status_text(&PlaybackState::Stopped), "Stopped");
        assert_eq!(
            playback_status_text(&PlaybackState::Loading {
                track_id: track_id(1)
            }),
            "Playing"
        );
        assert_eq!(
            playback_status_text(&PlaybackState::Playing {
                track_id: track_id(1),
                position: Duration::ZERO,
            }),
            "Playing"
        );
        assert_eq!(
            playback_status_text(&PlaybackState::Paused {
                track_id: track_id(1),
                position: Duration::ZERO,
            }),
            "Paused"
        );
    }

    #[test]
    fn playback_position_micros_handles_each_state() {
        assert_eq!(playback_position_micros(&PlaybackState::Stopped), 0);
        assert_eq!(
            playback_position_micros(&PlaybackState::Loading {
                track_id: track_id(1)
            }),
            0
        );
        assert_eq!(
            playback_position_micros(&PlaybackState::Playing {
                track_id: track_id(1),
                position: Duration::from_micros(123_456_789),
            }),
            123_456_789
        );
        assert_eq!(
            playback_position_micros(&PlaybackState::Paused {
                track_id: track_id(1),
                position: Duration::from_secs(42),
            }),
            42_000_000
        );
    }

    #[test]
    fn build_mpris_metadata_includes_track_id_sentinel_when_no_track() {
        let metadata = NowPlayingMetadata::default();
        let map = build_mpris_metadata(&metadata, None);

        assert!(map.contains_key("mpris:trackid"));
        assert!(!map.contains_key("xesam:title"));
        assert!(!map.contains_key("mpris:length"));
    }

    #[test]
    fn build_mpris_metadata_emits_xesam_fields_for_set_values() {
        let metadata = NowPlayingMetadata {
            track_id: Some(track_id(7)),
            title: Some("Angel".to_owned()),
            artist: Some("Massive Attack".to_owned()),
            album: Some("Mezzanine".to_owned()),
            album_artist: Some("Massive Attack".to_owned()),
            genre: Some("Trip Hop".to_owned()),
            track_number: Some(1),
            disc_number: Some(1),
            duration: Some(Duration::from_secs(383)),
        };

        let map = build_mpris_metadata(&metadata, None);

        assert!(map.contains_key("mpris:trackid"));
        assert!(map.contains_key("mpris:length"));
        assert!(map.contains_key("xesam:title"));
        assert!(map.contains_key("xesam:artist"));
        assert!(map.contains_key("xesam:album"));
        assert!(map.contains_key("xesam:albumArtist"));
        assert!(map.contains_key("xesam:genre"));
        assert!(map.contains_key("xesam:trackNumber"));
        assert!(map.contains_key("xesam:discNumber"));
    }

    #[test]
    fn build_mpris_metadata_skips_empty_strings() {
        let metadata = NowPlayingMetadata {
            title: Some(String::new()),
            artist: Some(String::new()),
            ..NowPlayingMetadata::default()
        };

        let map = build_mpris_metadata(&metadata, None);

        assert!(!map.contains_key("xesam:title"));
        assert!(!map.contains_key("xesam:artist"));
    }

    #[test]
    fn the_cover_shows_only_with_its_own_track() {
        let art = TrackArt {
            track_id: track_id(7),
            url: "file:///cache/mpris/7.png".to_owned(),
        };
        let playing = |id| NowPlayingMetadata {
            track_id: Some(track_id(id)),
            ..NowPlayingMetadata::default()
        };

        assert!(build_mpris_metadata(&playing(7), Some(&art)).contains_key("mpris:artUrl"));
        // The next track starts before its cover is written.
        assert!(!build_mpris_metadata(&playing(8), Some(&art)).contains_key("mpris:artUrl"));
        assert!(!build_mpris_metadata(&playing(7), None).contains_key("mpris:artUrl"));
    }

    #[test]
    fn a_seek_lands_within_the_track_or_moves_to_the_next() {
        let seconds = |value: u64| SeekTarget::Position(Duration::from_secs(value));

        assert_eq!(
            seek_target(30_000_000, 10_000_000, 200_000_000),
            seconds(40)
        );
        assert_eq!(
            seek_target(30_000_000, -10_000_000, 200_000_000),
            seconds(20)
        );
        // Back past the start lands on the start.
        assert_eq!(seek_target(5_000_000, -10_000_000, 200_000_000), seconds(0));
        // Past the end acts as Next.
        assert_eq!(
            seek_target(195_000_000, 10_000_000, 200_000_000),
            SeekTarget::PastTheEnd
        );
        // A track of unknown length has no end to pass.
        assert_eq!(seek_target(195_000_000, 10_000_000, 0), seconds(205));
    }

    #[test]
    fn set_position_ignores_a_position_outside_the_track() {
        assert_eq!(
            set_position_target(30_000_000, 200_000_000),
            Some(Duration::from_secs(30))
        );
        assert_eq!(set_position_target(-1, 200_000_000), None);
        assert_eq!(set_position_target(200_000_001, 200_000_000), None);
        assert_eq!(
            set_position_target(300_000_000, 0),
            Some(Duration::from_secs(300))
        );
    }
}
