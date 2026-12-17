// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

#![forbid(unsafe_code)]

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};

use gst::glib;
use gst::prelude::*;
use gstreamer as gst;
pub use sustain_domain::{
    PlaybackCommand, PlaybackLocation, PlaybackRange, PlaybackSource, PlaybackState,
    VolumeAdjustment, VolumePercent,
};

pub type PlaybackResult<T> = Result<T, PlaybackError>;

const APPLICATION_ID: &str = "io.github.open_sustain.sustain";
const APPLICATION_NAME: &str = "Sustain";
const PULSE_SINK_FACTORY: &str = "pulsesink";
const TRACK_GAIN_FACTORY: &str = "volume";
const PULSE_STREAM_PROPERTIES_NAME: &str = "props";

/// A fatal asynchronous backend failure reported after a play request was
/// accepted, such as a decoder error discovered during preroll.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlaybackBackendError {
    pub track_id: Option<sustain_domain::PlayableId>,
    pub message: String,
    /// Whether the track had started playing: a failure mid-track rather
    /// than a start that failed.
    pub started: bool,
}

/// An asynchronous notification from the playback backend, delivered to the
/// single event sink registered with [`PlaybackService::set_on_event`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaybackEvent {
    /// The track being loaded started playing: its position, held at its
    /// start while it loaded, moves from now on.
    Started,
    /// The current track finished naturally (end-of-stream). Not emitted for
    /// manual stops, pauses, seeks, or `play_track` replacements — only when
    /// the audio runs to its end.
    TrackEnded,
    /// A fatal backend failure surfaced after a play request was accepted,
    /// such as a decoder error discovered during preroll.
    FatalError(PlaybackBackendError),
    /// The sound server asked the player to pause: the output device the
    /// stream played to went away (headphones disconnected), or a stream
    /// with priority claimed the device. The backend does not pause on
    /// its own; the receiver decides, so the pause goes through the same
    /// path as the user's.
    PauseRequested,
}

pub type PlaybackEventCallback = Box<dyn Fn(PlaybackEvent)>;
type SharedPlaybackEventCallback = Rc<dyn Fn(PlaybackEvent)>;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PlaybackError {
    BackendUnavailable,
    MissingSourcePath,
    PlaybackFailed,
    SourceUriFailed,
}

pub trait PlaybackService {
    fn play_track(&self, source: PlaybackSource) -> PlaybackResult<()>;
    fn pause(&self) -> PlaybackResult<()>;
    fn resume(&self) -> PlaybackResult<()>;
    fn stop(&self) -> PlaybackResult<()>;
    fn seek(&self, position: Duration) -> PlaybackResult<()>;
    fn set_volume(&self, volume: VolumePercent) -> PlaybackResult<()>;
    fn volume(&self) -> VolumePercent;
    /// Change the volume adjustment of the track being played; the next
    /// track brings its own.
    fn set_volume_adjustment(&self, adjustment: VolumeAdjustment);
    fn volume_adjustment(&self) -> VolumeAdjustment;
    fn state(&self) -> PlaybackState;
    fn set_on_event(&self, callback: PlaybackEventCallback);
}

#[derive(Default)]
pub struct NullPlaybackService {
    state: RefCell<PlaybackState>,
    volume: RefCell<VolumePercent>,
    volume_adjustment: Cell<VolumeAdjustment>,
    on_event: RefCell<Option<PlaybackEventCallback>>,
}

impl NullPlaybackService {
    pub fn new() -> Self {
        Self::default()
    }
}

impl PlaybackService for NullPlaybackService {
    fn play_track(&self, source: PlaybackSource) -> PlaybackResult<()> {
        source_uri(&source.location)?;

        self.volume_adjustment.set(source.volume_adjustment);
        self.state.replace(PlaybackState::Playing {
            track_id: source.track_id,
            position: source.range.start().unwrap_or(Duration::ZERO),
        });
        Ok(())
    }

    fn pause(&self) -> PlaybackResult<()> {
        let current = self.state();
        if let PlaybackState::Playing { track_id, position } = current {
            self.state
                .replace(PlaybackState::Paused { track_id, position });
        }
        Ok(())
    }

    fn resume(&self) -> PlaybackResult<()> {
        let current = self.state();
        if let PlaybackState::Paused { track_id, position } = current {
            self.state
                .replace(PlaybackState::Playing { track_id, position });
        }
        Ok(())
    }

    fn stop(&self) -> PlaybackResult<()> {
        self.state.replace(PlaybackState::Stopped);
        Ok(())
    }

    fn seek(&self, position: Duration) -> PlaybackResult<()> {
        let next = match self.state() {
            PlaybackState::Playing { track_id, .. } => {
                PlaybackState::Playing { track_id, position }
            }
            PlaybackState::Paused { track_id, .. } => PlaybackState::Paused { track_id, position },
            other => other,
        };
        self.state.replace(next);
        Ok(())
    }

    fn set_volume(&self, volume: VolumePercent) -> PlaybackResult<()> {
        self.volume.replace(volume);
        Ok(())
    }

    fn volume(&self) -> VolumePercent {
        *self.volume.borrow()
    }

    fn set_volume_adjustment(&self, adjustment: VolumeAdjustment) {
        self.volume_adjustment.set(adjustment);
    }

    fn volume_adjustment(&self) -> VolumeAdjustment {
        self.volume_adjustment.get()
    }

    fn state(&self) -> PlaybackState {
        self.state.borrow().clone()
    }

    fn set_on_event(&self, callback: PlaybackEventCallback) {
        self.on_event.replace(Some(callback));
    }
}

pub struct GStreamerPlaybackService {
    playbin: gst::Element,
    /// Scales the track being played by its volume adjustment, ahead of
    /// the volume of the stream. A track with no adjustment passes through
    /// with every sample as decoded.
    track_gain: gst::Element,
    state: Rc<RefCell<PlaybackState>>,
    volume: RefCell<VolumePercent>,
    volume_adjustment: Cell<VolumeAdjustment>,
    /// The part of the current track that plays. A seek keeps its stop.
    range: Cell<PlaybackRange>,
    /// The range the track being loaded is still to be confined to: a
    /// stream takes a seek only once it is open.
    pending_range: Rc<Cell<Option<PlaybackRange>>>,
    on_event: Rc<RefCell<Option<SharedPlaybackEventCallback>>>,
    // Bus watch is removed when the guard drops; keep it alive for the
    // lifetime of the service so EOS messages keep reaching us.
    _bus_watch: gst::bus::BusWatchGuard,
}

impl GStreamerPlaybackService {
    pub fn new() -> PlaybackResult<Self> {
        gst::init().map_err(|_| PlaybackError::BackendUnavailable)?;
        let playbin = gst::ElementFactory::make("playbin")
            .build()
            .map_err(|_| PlaybackError::BackendUnavailable)?;
        let track_gain = gst::ElementFactory::make(TRACK_GAIN_FACTORY)
            .build()
            .map_err(|_| PlaybackError::BackendUnavailable)?;
        playbin.set_property("audio-filter", &track_gain);

        let state = Rc::new(RefCell::new(PlaybackState::Stopped));
        let pending_range = Rc::new(Cell::new(None));
        let on_event: Rc<RefCell<Option<SharedPlaybackEventCallback>>> =
            Rc::new(RefCell::new(None));

        let bus = playbin.bus().ok_or(PlaybackError::BackendUnavailable)?;
        let bus_on_event = on_event.clone();
        let bus_state = state.clone();
        let bus_playbin = playbin.clone();
        let bus_pending_range = pending_range.clone();
        let bus_watch = bus
            .add_watch_local(move |_bus, message| {
                match message.view() {
                    gst::MessageView::Eos(_) => {
                        let callback = bus_on_event.borrow().clone();
                        if let Some(callback) = callback {
                            callback(PlaybackEvent::TrackEnded);
                        }
                    }
                    gst::MessageView::Error(error) => {
                        let (track_id, started) = {
                            let state = bus_state.borrow();
                            (
                                state.playable(),
                                matches!(
                                    *state,
                                    PlaybackState::Playing { .. } | PlaybackState::Paused { .. }
                                ),
                            )
                        };
                        let backend_error = PlaybackBackendError {
                            track_id,
                            message: gst_error_message(error),
                            started,
                        };
                        let _ = bus_playbin.set_state(gst::State::Null);
                        bus_pending_range.set(None);
                        bus_state.replace(PlaybackState::Stopped);

                        let callback = bus_on_event.borrow().clone();
                        if let Some(callback) = callback {
                            callback(PlaybackEvent::FatalError(backend_error));
                        }
                    }
                    gst::MessageView::StateChanged(state_changed)
                        if message_source_is_playbin(message, &bus_playbin)
                            && state_changed.current() == gst::State::Playing =>
                    {
                        let loading_track_id = match *bus_state.borrow() {
                            PlaybackState::Loading { track_id } => Some(track_id),
                            _ => None,
                        };
                        if let Some(track_id) = loading_track_id {
                            bus_state.replace(PlaybackState::Playing {
                                track_id,
                                position: Duration::ZERO,
                            });
                            let callback = bus_on_event.borrow().clone();
                            if let Some(callback) = callback {
                                callback(PlaybackEvent::Started);
                            }
                        }
                    }
                    gst::MessageView::AsyncDone(_)
                        if message_source_is_playbin(message, &bus_playbin) =>
                    {
                        start_in_pending_range(&bus_playbin, &bus_pending_range);
                    }
                    gst::MessageView::RequestState(_) if is_pause_request(message) => {
                        let callback = bus_on_event.borrow().clone();
                        if let Some(callback) = callback {
                            callback(PlaybackEvent::PauseRequested);
                        }
                    }
                    gst::MessageView::Warning(warning) => {
                        eprintln!(
                            "Sustain: GStreamer warning: {}",
                            gst_warning_message(warning)
                        );
                    }
                    _ => {}
                }
                glib::ControlFlow::Continue
            })
            .map_err(|_| PlaybackError::BackendUnavailable)?;

        Ok(Self {
            playbin,
            track_gain,
            state,
            volume: RefCell::new(VolumePercent::default()),
            volume_adjustment: Cell::new(VolumeAdjustment::default()),
            range: Cell::new(PlaybackRange::default()),
            pending_range,
            on_event,
            _bus_watch: bus_watch,
        })
    }
}

impl PlaybackService for GStreamerPlaybackService {
    fn play_track(&self, source: PlaybackSource) -> PlaybackResult<()> {
        let uri = source_uri(&source.location)?;

        self.playbin
            .set_state(gst::State::Null)
            .map_err(|_| PlaybackError::PlaybackFailed)?;
        install_stream_audio_sink(&self.playbin);
        self.playbin.set_property("uri", uri.as_str());
        self.set_volume_adjustment(source.volume_adjustment);
        self.range.set(source.range);
        self.state.replace(PlaybackState::Loading {
            track_id: source.track_id,
        });
        // A track that plays whole starts as soon as it is open. One
        // confined to a range is opened paused, and started from the
        // range's start once the stream can take the seek.
        let confined = source.range != PlaybackRange::default();
        self.pending_range.set(confined.then_some(source.range));
        let opened_as = if confined {
            gst::State::Paused
        } else {
            gst::State::Playing
        };
        let state_change = self
            .playbin
            .set_state(opened_as)
            .map_err(|_| PlaybackError::PlaybackFailed)?;
        if !matches!(state_change, gst::StateChangeSuccess::Async) {
            start_in_pending_range(&self.playbin, &self.pending_range);
            self.state.replace(PlaybackState::Playing {
                track_id: source.track_id,
                position: Duration::ZERO,
            });
        }

        Ok(())
    }

    fn pause(&self) -> PlaybackResult<()> {
        let current = self.state();
        let PlaybackState::Playing { track_id, position } = current else {
            return Ok(());
        };
        self.playbin
            .set_state(gst::State::Paused)
            .map_err(|_| PlaybackError::PlaybackFailed)?;
        self.state
            .replace(PlaybackState::Paused { track_id, position });

        Ok(())
    }

    fn resume(&self) -> PlaybackResult<()> {
        let current = self.state();
        let PlaybackState::Paused { track_id, position } = current else {
            return Ok(());
        };
        self.playbin
            .set_state(gst::State::Playing)
            .map_err(|_| PlaybackError::PlaybackFailed)?;
        self.state
            .replace(PlaybackState::Playing { track_id, position });

        Ok(())
    }

    fn stop(&self) -> PlaybackResult<()> {
        self.playbin
            .set_state(gst::State::Null)
            .map_err(|_| PlaybackError::PlaybackFailed)?;
        self.pending_range.set(None);
        self.state.replace(PlaybackState::Stopped);

        Ok(())
    }

    fn seek(&self, position: Duration) -> PlaybackResult<()> {
        let next = match self.state() {
            PlaybackState::Playing { track_id, .. } => {
                PlaybackState::Playing { track_id, position }
            }
            PlaybackState::Paused { track_id, .. } => PlaybackState::Paused { track_id, position },
            other => {
                self.state.replace(other);
                return Ok(());
            }
        };
        // The track still ends at its stop time, unless the seek goes
        // past it: then it plays to its end.
        let stop = self.range.get().stop().filter(|stop| position < *stop);
        seek_within(&self.playbin, position, stop, gst::SeekFlags::KEY_UNIT)
            .map_err(|_| PlaybackError::PlaybackFailed)?;

        self.state.replace(next);

        Ok(())
    }

    fn set_volume(&self, volume: VolumePercent) -> PlaybackResult<()> {
        self.playbin.set_property("volume", volume.as_scalar());
        self.volume.replace(volume);
        Ok(())
    }

    fn volume(&self) -> VolumePercent {
        *self.volume.borrow()
    }

    fn set_volume_adjustment(&self, adjustment: VolumeAdjustment) {
        self.track_gain.set_property("volume", adjustment.gain());
        self.volume_adjustment.set(adjustment);
    }

    fn volume_adjustment(&self) -> VolumeAdjustment {
        self.volume_adjustment.get()
    }

    fn state(&self) -> PlaybackState {
        match self.state.borrow().clone() {
            PlaybackState::Playing { track_id, position } => PlaybackState::Playing {
                track_id,
                position: self.current_position().unwrap_or(position),
            },
            PlaybackState::Paused { track_id, position } => PlaybackState::Paused {
                track_id,
                position: self.current_position().unwrap_or(position),
            },
            state => state,
        }
    }

    fn set_on_event(&self, callback: PlaybackEventCallback) {
        self.on_event.replace(Some(Rc::from(callback)));
    }
}

impl GStreamerPlaybackService {
    fn current_position(&self) -> Option<Duration> {
        self.playbin
            .query_position::<gst::ClockTime>()
            .map(duration_from_clock_time)
    }
}

impl Drop for GStreamerPlaybackService {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

/// Start the track `playbin` has just opened paused from the start of the
/// range it is confined to, to end at the range's stop. Does nothing when
/// no range is pending. A stream that refuses the seek plays whole.
fn start_in_pending_range(playbin: &gst::Element, pending_range: &Cell<Option<PlaybackRange>>) {
    let Some(range) = pending_range.take() else {
        return;
    };
    let start = range.start().unwrap_or(Duration::ZERO);
    if seek_within(playbin, start, range.stop(), gst::SeekFlags::ACCURATE).is_err() {
        eprintln!("Sustain: the track does not seek to its start and stop times; playing it whole");
    }
    // A failure to start is reported on the bus, as for any track.
    let _ = playbin.set_state(gst::State::Playing);
}

/// Seek `playbin` to `position`, to play from there to `stop`, the end of
/// the stream when there is none.
fn seek_within(
    playbin: &gst::Element,
    position: Duration,
    stop: Option<Duration>,
    precision: gst::SeekFlags,
) -> Result<(), glib::BoolError> {
    playbin.seek(
        1.0,
        gst::SeekFlags::FLUSH | precision,
        gst::SeekType::Set,
        clock_time_from_duration(position),
        gst::SeekType::Set,
        stop.map(clock_time_from_duration),
    )
}

/// `duration` as a clock time, the longest one past the end of the
/// clock's range: `u64::MAX` is no time at all, and refused.
fn clock_time_from_duration(duration: Duration) -> gst::ClockTime {
    let max = gst::ClockTime::MAX.nseconds();
    gst::ClockTime::from_nseconds(duration.as_nanos().min(u128::from(max)) as u64)
}

fn duration_from_clock_time(clock_time: gst::ClockTime) -> Duration {
    Duration::from_nanos(clock_time.nseconds())
}

/// The URI `playbin` opens for `location`: a `file://` URI for a library
/// file, a `cdda://` URI naming the drive and the track for a disc track.
fn source_uri(location: &PlaybackLocation) -> PlaybackResult<String> {
    match location {
        PlaybackLocation::File(path) => {
            if path.as_os_str().is_empty() {
                return Err(PlaybackError::MissingSourcePath);
            }
            gst::glib::filename_to_uri(path, None)
                .map(String::from)
                .map_err(|_| PlaybackError::SourceUriFailed)
        }
        PlaybackLocation::AudioCd {
            device,
            track_number,
        } => {
            let device = device.to_str().filter(|device| !device.is_empty());
            let device = device.ok_or(PlaybackError::MissingSourcePath)?;
            let device = gst::glib::uri_escape_string(device, Some("/"), false);
            Ok(format!("cdda://{device}#{track_number}"))
        }
    }
}

fn message_source_is_playbin(message: &gst::MessageRef, playbin: &gst::Element) -> bool {
    message
        .src()
        .is_some_and(|source| source.as_ptr() == playbin.upcast_ref::<gst::Object>().as_ptr())
}

/// Whether `message` is the sound server asking for a pause. The audio
/// sink relays it as a state request: `pulsesink` turns PulseAudio's (and
/// PipeWire's) cork request into a request for `Paused`.
fn is_pause_request(message: &gst::MessageRef) -> bool {
    matches!(
        message.view(),
        gst::MessageView::RequestState(request) if request.requested_state() == gst::State::Paused
    )
}

fn gst_error_message(error: &gst::message::Error) -> String {
    match error.debug() {
        Some(debug) => format!("{} ({debug})", error.error()),
        None => error.error().to_string(),
    }
}

fn gst_warning_message(warning: &gst::message::Warning) -> String {
    match warning.debug() {
        Some(debug) => format!("{} ({debug})", warning.error()),
        None => warning.error().to_string(),
    }
}

/// Gives the stream `playbin` is about to open an audio sink of its own.
///
/// A `pulsesink` records the device its stream connected to in its own
/// `device` property and keeps it once stopped, so a reused sink opens
/// every later stream pinned to that device: after the user changes the
/// default output while nothing plays, playback would stay on the old
/// device. A fresh sink connects each stream to the default output of
/// the moment, and the sound server moves it along from there.
/// `playbin` must be in `Null`; it carries its volume over to the sink.
fn install_stream_audio_sink(playbin: &gst::Element) {
    if let Some(audio_sink) = pulse_audio_sink() {
        playbin.set_property("audio-sink", &audio_sink);
    }
}

fn pulse_audio_sink() -> Option<gst::Element> {
    let sink = gst::ElementFactory::make(PULSE_SINK_FACTORY).build().ok()?;
    sink.set_property("client-name", APPLICATION_NAME);
    sink.set_property("stream-properties", pulse_stream_properties());
    Some(sink)
}

fn pulse_stream_properties() -> gst::Structure {
    gst::Structure::builder(PULSE_STREAM_PROPERTIES_NAME)
        .field("application.id", APPLICATION_ID)
        .field("application.name", APPLICATION_NAME)
        .field("media.role", "music")
        .build()
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use gst::prelude::*;
    use gstreamer as gst;
    use sustain_domain::{PlayableId, TrackId};

    use super::{
        APPLICATION_ID, APPLICATION_NAME, NullPlaybackService, PULSE_STREAM_PROPERTIES_NAME,
        PlaybackError, PlaybackService, PlaybackState, VolumePercent, is_pause_request,
        pulse_stream_properties,
    };
    use crate::{PlaybackLocation, PlaybackSource, source_uri};

    #[test]
    fn null_service_starts_stopped() {
        let playback = NullPlaybackService::new();

        assert_eq!(playback.state(), PlaybackState::Stopped);
    }

    #[test]
    fn null_service_tracks_basic_state_transitions() {
        let playback = NullPlaybackService::new();
        let track_id = positive_track_id();

        assert_eq!(
            playback.play_track(PlaybackSource::file(
                track_id,
                PathBuf::from("/music/track.flac")
            )),
            Ok(())
        );
        assert_eq!(
            playback.state(),
            PlaybackState::Playing {
                track_id,
                position: Duration::ZERO
            }
        );

        assert_eq!(playback.seek(Duration::from_secs(42)), Ok(()));
        assert_eq!(
            playback.state(),
            PlaybackState::Playing {
                track_id,
                position: Duration::from_secs(42)
            }
        );

        assert_eq!(playback.pause(), Ok(()));
        assert_eq!(
            playback.state(),
            PlaybackState::Paused {
                track_id,
                position: Duration::from_secs(42)
            }
        );

        assert_eq!(playback.resume(), Ok(()));
        assert_eq!(
            playback.state(),
            PlaybackState::Playing {
                track_id,
                position: Duration::from_secs(42)
            }
        );

        assert_eq!(playback.stop(), Ok(()));
        assert_eq!(playback.state(), PlaybackState::Stopped);
    }

    #[test]
    fn null_service_rejects_missing_source_path() {
        let playback = NullPlaybackService::new();

        assert_eq!(
            playback.play_track(PlaybackSource::file(positive_track_id(), PathBuf::new())),
            Err(PlaybackError::MissingSourcePath)
        );
    }

    #[test]
    fn null_service_tracks_volume() {
        let playback = NullPlaybackService::new();
        let volume = VolumePercent::new(42).expect("valid test volume");

        assert_eq!(playback.set_volume(volume), Ok(()));

        assert_eq!(playback.volume(), volume);
    }

    #[test]
    fn pulse_stream_properties_identify_sustain_as_music() {
        gst::init().expect("GStreamer init");
        let properties = pulse_stream_properties();

        assert_eq!(properties.name().as_str(), PULSE_STREAM_PROPERTIES_NAME);
        assert_eq!(
            properties
                .get::<String>("application.id")
                .expect("application id property"),
            APPLICATION_ID
        );
        assert_eq!(
            properties
                .get::<String>("application.name")
                .expect("application name property"),
            APPLICATION_NAME
        );
        assert_eq!(
            properties
                .get::<String>("media.role")
                .expect("media role property"),
            "music"
        );
    }

    #[test]
    fn only_a_request_for_paused_is_a_pause_request() {
        gst::init().expect("GStreamer init");
        let request = |state| gst::message::RequestState::builder(state).build();

        assert!(is_pause_request(&request(gst::State::Paused)));
        assert!(!is_pause_request(&request(gst::State::Playing)));
        assert!(!is_pause_request(&gst::message::Eos::new()));
    }

    #[test]
    fn a_disc_track_opens_the_named_track_of_the_named_drive() {
        gst::init().expect("GStreamer init");
        let uri = source_uri(&PlaybackLocation::AudioCd {
            device: PathBuf::from("/dev/sr1"),
            track_number: 4,
        })
        .expect("disc track uri");

        assert_eq!(uri, "cdda:///dev/sr1#4");
        let Ok(source) = gst::ElementFactory::make_with_name("cdparanoiasrc", None) else {
            return;
        };
        source
            .dynamic_cast_ref::<gst::URIHandler>()
            .expect("cdda source handles URIs")
            .set_uri(&uri)
            .expect("cdda source accepts the uri");
        assert_eq!(source.property::<String>("device"), "/dev/sr1");
        assert_eq!(source.property::<u32>("track"), 4);
    }

    #[test]
    fn a_disc_track_without_a_drive_is_refused() {
        assert_eq!(
            source_uri(&PlaybackLocation::AudioCd {
                device: PathBuf::new(),
                track_number: 1,
            }),
            Err(PlaybackError::MissingSourcePath)
        );
    }

    fn positive_track_id() -> PlayableId {
        match TrackId::new(1) {
            Some(track_id) => PlayableId::Library(track_id),
            None => unreachable!("hard-coded positive track id should be valid"),
        }
    }
}
