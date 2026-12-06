// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Audio extraction and encoding of physical CD tracks via GStreamer.
//!
//! One pipeline is built per physical track: a `cdparanoiasrc` reading it,
//! feeding the encoding chain [`sustain_encode`] shares with track
//! conversion.

use std::path::PathBuf;

use sustain_domain::{CdReadMode, EncodingProfile};
use sustain_encode::EncodeProgress;

use crate::error::CdImportResult;

/// One physical track to extract and encode.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodeRequest {
    /// Optical device to read from (e.g. `/dev/sr0`).
    pub device_path: PathBuf,
    /// Physical track number to extract.
    pub track: u32,
    /// Encoding profile captured at task preparation.
    pub profile: EncodingProfile,
    /// How thoroughly to read the disc — error-correction depth and the
    /// read-speed cap — captured at task preparation.
    pub read_mode: CdReadMode,
    /// Where to write the encoded file — a staging path on the library
    /// filesystem, on the same filesystem as its eventual destination.
    pub destination: PathBuf,
}

/// The element that reads a physical track, ahead of the encoding chain.
pub const SOURCE_FACTORY: &str = "cdparanoiasrc";

/// Every GStreamer element factory a profile's rip pipeline needs, in
/// pipeline order. Used both to build the pipeline and to verify
/// availability before an import is offered.
pub fn required_elements(profile: EncodingProfile) -> Vec<&'static str> {
    sustain_encode::required_elements(&[SOURCE_FACTORY], profile)
}

/// Extracts and encodes physical CD tracks. The production implementation
/// is [`GStreamerCdEncoder`]; tests inject a fake.
pub trait CdEncoder: Send + Sync {
    /// Verify every GStreamer element the profile needs is installed, so the
    /// UI can refuse to start an import with a precise message rather than
    /// failing mid-rip.
    fn ensure_available(&self, profile: EncodingProfile) -> CdImportResult<()>;

    /// Extract and encode one physical track to `request.destination`,
    /// reporting monotonic progress and polling `cancelled` so a long rip
    /// stops responsively. Returns once the file is fully written, or with
    /// an error / [`CdImportError::Cancelled`](crate::CdImportError::Cancelled).
    fn encode_track(
        &self,
        request: &EncodeRequest,
        progress: &mut dyn FnMut(EncodeProgress),
        cancelled: &dyn Fn() -> bool,
    ) -> CdImportResult<()>;
}

pub use gst_backend::GStreamerCdEncoder;

mod gst_backend {
    use gst::prelude::*;
    use gstreamer as gst;

    use sustain_domain::EncodingProfile;
    use sustain_encode::EncodeProgress;
    use sustain_encode::pipeline::{
        add_encoding_chain, ensure_available, make, path_to_gst_string, run_to_end,
    };

    use super::{CdEncoder, EncodeRequest, SOURCE_FACTORY};
    use crate::error::{CdImportError, CdImportResult};

    /// GStreamer-backed encoder. Zero-sized: every pipeline is built on the
    /// calling worker thread, so the encoder itself is trivially `Send`.
    #[derive(Clone, Copy, Debug, Default)]
    pub struct GStreamerCdEncoder;

    impl GStreamerCdEncoder {
        pub fn new() -> Self {
            Self
        }

        /// The `cdparanoiasrc` element reading `request`'s track. Requires
        /// an initialized GStreamer; reads nothing until the pipeline runs.
        pub(super) fn configured_source(request: &EncodeRequest) -> CdImportResult<gst::Element> {
            let source = make(SOURCE_FACTORY)?;
            source.set_property("device", path_to_gst_string(&request.device_path)?);
            // `cdparanoiasrc`'s `track` is a `guint` (range 1–99); set it with
            // the `u32` track number directly. Passing an `i32` here makes
            // GObject reject the value type and panics the worker thread.
            source.set_property("track", request.track);
            // Error-correction depth and read-speed cap for the chosen read
            // mode. The paranoia-mode nick is a trusted constant, never user
            // input; `read-speed` is a plain `gint` (`-1` = full drive speed).
            source.set_property_from_str("paranoia-mode", request.read_mode.paranoia_mode_nick());
            source.set_property("read-speed", request.read_mode.read_speed());
            Ok(source)
        }
    }

    impl CdEncoder for GStreamerCdEncoder {
        fn ensure_available(&self, profile: EncodingProfile) -> CdImportResult<()> {
            Ok(ensure_available(&[SOURCE_FACTORY], profile)?)
        }

        fn encode_track(
            &self,
            request: &EncodeRequest,
            progress: &mut dyn FnMut(EncodeProgress),
            cancelled: &dyn Fn() -> bool,
        ) -> CdImportResult<()> {
            gst::init().map_err(|_| CdImportError::GstInitFailed)?;

            let pipeline = gst::Pipeline::new();
            let source = Self::configured_source(request)?;
            pipeline
                .add(&source)
                .map_err(|_| CdImportError::PipelineBuildFailed)?;
            let chain = add_encoding_chain(&pipeline, request.profile, &request.destination)?;
            source
                .link(&chain)
                .map_err(|_| CdImportError::PipelineBuildFailed)?;

            // Torn down whatever the outcome, so the drive and bus are
            // released before the next track.
            Ok(run_to_end(&pipeline, progress, cancelled)?)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_elements_cover_the_full_chain_per_profile() {
        assert_eq!(
            required_elements(EncodingProfile::Flac),
            vec![
                "cdparanoiasrc",
                "audioconvert",
                "audioresample",
                "flacenc",
                "filesink",
            ]
        );
        assert_eq!(
            required_elements(EncodingProfile::Mp3Cbr320),
            vec![
                "cdparanoiasrc",
                "audioconvert",
                "audioresample",
                "lamemp3enc",
                "filesink",
            ]
        );
    }

    #[test]
    fn the_encoder_configures_cdparanoiasrc_for_the_requested_track_and_read_mode() {
        // Regression guard for the worker-crashing property mismatch:
        // `cdparanoiasrc.track` is a `guint`, so setting it with an `i32`
        // makes GObject reject the value and panics the rip thread (surfacing
        // only as a generic "could not be imported"). Builds the source the
        // encoder itself builds; no drive is read. Skips cleanly where the
        // cdparanoia plugin is not installed (e.g. minimal CI).
        use gst::prelude::*;
        use gstreamer as gst;

        if gst::init().is_err() || gst::ElementFactory::find(SOURCE_FACTORY).is_none() {
            return;
        }
        let source = GStreamerCdEncoder::configured_source(&EncodeRequest {
            device_path: PathBuf::from("/dev/sr7"),
            track: 7,
            profile: EncodingProfile::Flac,
            read_mode: CdReadMode::Paranoid,
            destination: PathBuf::from("/nonexistent/track.flac"),
        })
        .expect("configure the source");

        assert_eq!(source.property::<u32>("track"), 7);
        assert_eq!(source.property::<String>("device"), "/dev/sr7");
        assert_eq!(source.property::<i32>("read-speed"), 1);
        // The exact mask, probed one bit at a time: matching named flags
        // would not do, because `full` overlaps every other mode's bits.
        let paranoia_bits = |element: &gst::Element| {
            let value = element.property_value("paranoia-mode");
            let flags = gst::glib::FlagsClass::with_type(value.type_())
                .expect("paranoia-mode is a flags property");
            (0..u32::BITS)
                .map(|bit| 1_u32 << bit)
                .filter(|&bit| flags.is_set(&value, bit))
                .fold(0, |mask, bit| mask | bit)
        };
        let reference = gst::ElementFactory::make(SOURCE_FACTORY)
            .build()
            .expect("reference source");
        reference.set_property_from_str("paranoia-mode", CdReadMode::Paranoid.paranoia_mode_nick());
        assert_eq!(paranoia_bits(&source), paranoia_bits(&reference));
        assert_ne!(
            paranoia_bits(&source),
            paranoia_bits(
                &gst::ElementFactory::make(SOURCE_FACTORY)
                    .build()
                    .expect("default source")
            ),
            "the requested mode differs from the element's default"
        );
    }
}
