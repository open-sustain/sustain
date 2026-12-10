// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Encoding an audio file into another: the audio of a library track,
//! decoded whatever its format, into a new file under an
//! [`EncodingProfile`].

use std::path::Path;

use gst::prelude::*;
use gstreamer as gst;
use sustain_domain::EncodingProfile;

use crate::pipeline::{add_encoding_chain, ensure_available, make, path_to_gst_string, run_to_end};
use crate::{EncodeError, EncodeProgress, EncodeResult};

/// The elements that read and decode a file, ahead of the encoding chain.
pub const FILE_SOURCE_FACTORIES: [&str; 2] = ["filesrc", "decodebin"];

/// Encodes audio files into new ones. The production implementation is
/// [`GStreamerFileEncoder`]; tests inject a fake.
pub trait AudioFileEncoder: Send + Sync {
    /// Verify every GStreamer element `profile` needs is installed, so the
    /// UI can refuse to start with a precise message rather than failing
    /// part-way.
    fn ensure_available(&self, profile: EncodingProfile) -> EncodeResult<()>;

    /// Decode the audio of `source` and encode it under `profile` into
    /// `destination`, reporting monotonic progress and polling `cancelled`.
    /// Returns once the file is fully written, or with an error /
    /// [`EncodeError::Cancelled`].
    fn encode_file(
        &self,
        source: &Path,
        profile: EncodingProfile,
        destination: &Path,
        progress: &mut dyn FnMut(EncodeProgress),
        cancelled: &dyn Fn() -> bool,
    ) -> EncodeResult<()>;
}

/// GStreamer-backed file encoder. Zero-sized: every pipeline is built on
/// the calling worker thread.
#[derive(Clone, Copy, Debug, Default)]
pub struct GStreamerFileEncoder;

impl AudioFileEncoder for GStreamerFileEncoder {
    fn ensure_available(&self, profile: EncodingProfile) -> EncodeResult<()> {
        ensure_available(&FILE_SOURCE_FACTORIES, profile)
    }

    fn encode_file(
        &self,
        source: &Path,
        profile: EncodingProfile,
        destination: &Path,
        progress: &mut dyn FnMut(EncodeProgress),
        cancelled: &dyn Fn() -> bool,
    ) -> EncodeResult<()> {
        gst::init().map_err(|_| EncodeError::GstInitFailed)?;
        let pipeline = gst::Pipeline::new();
        let [source_factory, decode_factory] = FILE_SOURCE_FACTORIES;
        let file = make(source_factory)?;
        file.set_property("location", path_to_gst_string(source)?);
        let decode = make(decode_factory)?;
        pipeline
            .add_many([&file, &decode])
            .map_err(|_| EncodeError::PipelineBuildFailed)?;
        file.link(&decode)
            .map_err(|_| EncodeError::PipelineBuildFailed)?;
        let chain = add_encoding_chain(&pipeline, profile, destination)?;

        // The decoder's pads appear once it has read the stream: link the
        // first audio one. A file with no audio leaves the chain unlinked,
        // and the decoder then posts the error that ends the run.
        let chain_input = chain
            .static_pad("sink")
            .ok_or(EncodeError::PipelineBuildFailed)?;
        decode.connect_pad_added(move |_, pad| {
            let is_audio = pad
                .current_caps()
                .and_then(|caps| caps.structure(0).map(|s| s.name().starts_with("audio/")))
                .unwrap_or(false);
            if is_audio && !chain_input.is_linked() {
                let _ = pad.link(&chain_input);
            }
        });

        run_to_end(&pipeline, progress, cancelled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The metadata crate's short WAV fixture.
    const SINE_WAV: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../metadata/testdata/sine.wav");

    /// A real round trip through GStreamer: a WAV encoded to FLAC and MP3.
    /// Skips a profile whose plugins are not installed.
    #[test]
    fn a_wav_file_encodes_under_each_profile() {
        let encoder = GStreamerFileEncoder;
        let directory =
            std::env::temp_dir().join(format!("sustain_encode_file_{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("create test directory");
        for profile in EncodingProfile::ALL {
            if encoder.ensure_available(profile).is_err() {
                continue;
            }
            let destination = directory.join(format!("sine.{}", profile.file_extension()));
            let mut last = 0;
            encoder
                .encode_file(
                    Path::new(SINE_WAV),
                    profile,
                    &destination,
                    &mut |progress| last = progress.percent,
                    &|| false,
                )
                .expect("encode the fixture");
            let bytes = std::fs::read(&destination).expect("read the encoded file");
            match profile {
                EncodingProfile::Flac => assert!(bytes.starts_with(b"fLaC")),
                EncodingProfile::Mp3Cbr256 | EncodingProfile::Mp3Cbr320 => {
                    assert_eq!(bytes[0], 0xff, "an MP3 frame sync opens the file");
                }
            }
            assert!(last <= 100);
        }
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A second of 24-bit mono silence, as a WAV file.
    fn wav_24_bit() -> Vec<u8> {
        const SAMPLE_RATE: u32 = 44_100;
        const BYTES_PER_SAMPLE: u32 = 3;
        let data_len = SAMPLE_RATE * BYTES_PER_SAMPLE;
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_len).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
        wav.extend_from_slice(&(SAMPLE_RATE * BYTES_PER_SAMPLE).to_le_bytes());
        wav.extend_from_slice(&(BYTES_PER_SAMPLE as u16).to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_len.to_le_bytes());
        wav.resize(wav.len() + data_len as usize, 0);
        wav
    }

    /// The FLAC profile writes 16-bit files, whatever the source's depth
    /// (#486).
    #[test]
    fn a_24_bit_file_encodes_to_16_bit_flac() {
        let encoder = GStreamerFileEncoder;
        if encoder.ensure_available(EncodingProfile::Flac).is_err() {
            return;
        }
        let directory =
            std::env::temp_dir().join(format!("sustain_encode_24bit_{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("create test directory");
        let source = directory.join("deep.wav");
        std::fs::write(&source, wav_24_bit()).expect("write source");
        let destination = directory.join("deep.flac");
        encoder
            .encode_file(
                &source,
                EncodingProfile::Flac,
                &destination,
                &mut |_| {},
                &|| false,
            )
            .expect("encode the 24-bit file");
        let bytes = std::fs::read(&destination).expect("read the encoded file");
        assert!(bytes.starts_with(b"fLaC"));
        // STREAMINFO follows the marker and its own 4-byte header; its
        // bits per sample, less one, are the 5 bits from bit 107.
        let stream_info = &bytes[8..];
        let bits_per_sample = (((stream_info[12] & 0x01) << 4) | (stream_info[13] >> 4)) + 1;
        assert_eq!(bits_per_sample, 16);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_file_without_audio_fails_instead_of_hanging() {
        let encoder = GStreamerFileEncoder;
        if encoder.ensure_available(EncodingProfile::Flac).is_err() {
            return;
        }
        let directory =
            std::env::temp_dir().join(format!("sustain_encode_noaudio_{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("create test directory");
        let source = directory.join("notes.txt");
        std::fs::write(&source, "not audio at all").expect("write source");
        let outcome = encoder.encode_file(
            &source,
            EncodingProfile::Flac,
            &directory.join("notes.flac"),
            &mut |_| {},
            &|| false,
        );
        assert!(matches!(outcome, Err(EncodeError::EncodeFailed(_))));
        let _ = std::fs::remove_dir_all(&directory);
    }
}
