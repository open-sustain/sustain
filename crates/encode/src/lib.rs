// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Encoding audio into the formats Sustain creates files in.
//!
//! Sustain creates audio files in two places: ripping an audio CD and
//! converting a library track. Both end in the same chain — convert,
//! resample, the [`EncodingProfile`]'s encoder, a file sink — fed by a
//! different source, so the chain and the loop that runs it to the end
//! live here, and the CD source stays with CD import.
//!
//! Pipelines are built from trusted, typed values, never by interpolating
//! user-supplied text into a parse-launch string. The element selection per
//! profile is a pure function ([`encoder_element`] / [`required_elements`]),
//! so the encoder configuration and the missing-plugin guard are
//! unit-testable without GStreamer's plugins installed.

#![forbid(unsafe_code)]

mod error;
mod file;
pub mod pipeline;

use sustain_domain::EncodingProfile;

pub use error::{EncodeError, EncodeResult};
pub use file::{AudioFileEncoder, FILE_SOURCE_FACTORIES, GStreamerFileEncoder};

/// Monotonic progress of one encode, derived from the pipeline's
/// position/duration query. `percent` only ever moves forward.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EncodeProgress {
    pub percent: u8,
}

/// A single typed property to set on the encoder element.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncoderProperty {
    Bool(&'static str, bool),
    Int(&'static str, i32),
    /// An enum-typed property set by its GStreamer nick (e.g. `target` =
    /// `"bitrate"`). Set through `set_property_from_str` with a constant
    /// nick — never user input.
    EnumNick(&'static str, &'static str),
}

/// The encoder element for a profile: its factory name plus the typed
/// properties to apply.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncoderElement {
    pub factory: &'static str,
    pub properties: Vec<EncoderProperty>,
    /// The raw sample format the encoder is fed, where the profile fixes
    /// the bit depth of its files; `None` leaves it to the encoder.
    pub sample_format: Option<&'static str>,
}

pub const CONVERT_FACTORY: &str = "audioconvert";
pub const RESAMPLE_FACTORY: &str = "audioresample";
pub const SINK_FACTORY: &str = "filesink";

/// The encoder element selection for a profile.
///
/// FLAC uses `flacenc` at its normal lossless settings (compression level
/// is file-size/CPU only and is not a user setting), fed 16-bit samples:
/// a deeper source is dithered down to them by the chain's converter, and
/// a CD's pass through as they are. The MP3 profiles use
/// `lamemp3enc` targeting a constant bitrate of exactly 256 or 320 kbps —
/// `target=bitrate`, `cbr=true`, and the explicit `bitrate`.
pub fn encoder_element(profile: EncodingProfile) -> EncoderElement {
    match profile {
        EncodingProfile::Flac => EncoderElement {
            factory: "flacenc",
            properties: Vec::new(),
            sample_format: Some("S16LE"),
        },
        EncodingProfile::Mp3Cbr256 | EncodingProfile::Mp3Cbr320 => {
            let bitrate = profile
                .mp3_bitrate_kbps()
                .expect("the MP3 profiles always report a bitrate");
            EncoderElement {
                factory: "lamemp3enc",
                properties: vec![
                    EncoderProperty::EnumNick("target", "bitrate"),
                    EncoderProperty::Int("bitrate", bitrate as i32),
                    EncoderProperty::Bool("cbr", true),
                ],
                sample_format: None,
            }
        }
    }
}

/// Every GStreamer element factory a pipeline fed by `source` needs to
/// encode under `profile`, in pipeline order.
pub fn required_elements(source: &[&'static str], profile: EncodingProfile) -> Vec<&'static str> {
    source
        .iter()
        .copied()
        .chain([
            CONVERT_FACTORY,
            RESAMPLE_FACTORY,
            encoder_element(profile).factory,
            SINK_FACTORY,
        ])
        .collect()
}

/// The first of `elements` that `is_available` reports missing, if any.
/// Factored out so the missing-plugin path is testable with an injected
/// predicate, independent of which plugins happen to be installed.
pub fn first_missing_element(
    elements: &[&'static str],
    is_available: impl Fn(&str) -> bool,
) -> Option<&'static str> {
    elements.iter().copied().find(|name| !is_available(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flac_profile_uses_flacenc_fed_sixteen_bit_samples() {
        let element = encoder_element(EncodingProfile::Flac);
        assert_eq!(element.factory, "flacenc");
        assert!(element.properties.is_empty());
        assert_eq!(element.sample_format, Some("S16LE"));
    }

    #[test]
    fn mp3_profiles_target_their_constant_bitrate() {
        for (profile, bitrate) in [
            (EncodingProfile::Mp3Cbr256, 256),
            (EncodingProfile::Mp3Cbr320, 320),
        ] {
            let element = encoder_element(profile);
            assert_eq!(element.factory, "lamemp3enc");
            assert_eq!(element.sample_format, None);
            assert_eq!(
                element.properties,
                vec![
                    EncoderProperty::EnumNick("target", "bitrate"),
                    EncoderProperty::Int("bitrate", bitrate),
                    EncoderProperty::Bool("cbr", true),
                ]
            );
        }
    }

    #[test]
    fn required_elements_follow_the_source_with_the_shared_chain() {
        assert_eq!(
            required_elements(&["filesrc", "decodebin"], EncodingProfile::Mp3Cbr320),
            vec![
                "filesrc",
                "decodebin",
                "audioconvert",
                "audioresample",
                "lamemp3enc",
                "filesink",
            ]
        );
    }

    #[test]
    fn missing_plugin_is_reported_precisely() {
        let elements = required_elements(&["filesrc"], EncodingProfile::Mp3Cbr256);
        assert_eq!(first_missing_element(&elements, |_| true), None);
        assert_eq!(
            first_missing_element(&elements, |name| name != "lamemp3enc"),
            Some("lamemp3enc")
        );
        assert_eq!(
            first_missing_element(&elements, |name| name != "filesrc"),
            Some("filesrc")
        );
    }
}
