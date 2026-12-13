// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 AnnoyingTechnology

//! Symphonia-based audio decoder. Two entry points: a full decode for
//! whole-track work (the waveform on normal-length tracks) and a
//! *windowed* decode that seeks to an offset and collects a bounded
//! span — used to pull a centered analysis window without decoding the
//! material on either side of it. Both produce interleaved-collapsed
//! mono `f32` samples plus the original sample rate, and the region's
//! loudness, metered channel by channel before the channels are mixed
//! (`loudness`).
//!
//! A decoded sample that is not a finite number (a NaN or an infinity a
//! float file can hold) is read as silence. It carries no level, and one
//! would otherwise poison every stateful filter after it — the loudness
//! meter, the waveform's band split — for the rest of the track.
//!
//! The windowed path seeks rather than decode-and-discards: reaching
//! the centre of a two-hour file by discarding the first ~56 minutes
//! would defeat the entire point of windowing. When the container
//! cannot seek (or reports no seek support), it falls back to decoding
//! from the start and dropping the lead-in — bounded in memory (the
//! skipped samples are never retained), only costly in CPU, and only on
//! the handful of formats that cannot seek. All formats Sustain imports
//! (FLAC, MP3, M4A/AAC, Ogg Vorbis and Opus, WAV, AIFF) seek.
//!
//! Both decode the track's *presented* audio. An MP4 file records which
//! of its decoded frames to present, leaving out the AAC encoder's
//! priming and padding; Symphonia does not apply the record, so the
//! decoder does (`mp4_presentation`). Every other format Sustain imports
//! is presented as Symphonia decodes it: its MP3 and Vorbis decoders trim
//! their own delay. Opus is the exception: the Ogg demuxer records the
//! stream's pre-skip only as the track's delay, marking it on no packet,
//! and the Opus decoder ignores the padding the demuxer does mark on the
//! last packets. So an Opus decode opens on the pre-skip (312 frames,
//! 6.5 ms, from libopus) and closes on its padding. Opus never goes to a
//! Pioneer drive, the one place a beat grid's timing shows, and a few
//! milliseconds move no tempo, key, loudness or waveform.
//!
//! The decoder comes from [`codecs`]: the codecs enabled in
//! `Cargo.toml`'s `symphonia` features, and Opus, which Symphonia does not
//! decode itself. Unsupported codecs surface as
//! `AnalysisError::DecoderError`.

use std::path::Path;
use std::sync::LazyLock;

use crate::audio_bytes::AudioBytes;

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::registry::CodecRegistry;
use symphonia::core::errors::Error as SymphoniaError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::FORMAT_ID_ISOMP4;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;

use crate::loudness::{Loudness, LoudnessMeter};
use crate::{AnalysisError, mp4_presentation};

/// The decoders analysis reads audio with: Symphonia's own, and the Opus
/// decoder Symphonia lacks.
fn codecs() -> &'static CodecRegistry {
    static CODECS: LazyLock<CodecRegistry> = LazyLock::new(|| {
        let mut registry = CodecRegistry::new();
        symphonia::default::register_enabled_codecs(&mut registry);
        registry.register_audio_decoder::<symphonia_opus::OpusDecoder>();
        registry
    });
    &CODECS
}

/// One contiguous block of mono `f32` samples plus the rate they were
/// captured at. Multi-channel sources are averaged down to mono so
/// downstream DSP only ever sees one stream.
pub(crate) struct DecodedAudio {
    pub(crate) samples: Vec<f32>,
    pub(crate) sample_rate: u32,
}

/// A decoded region: its mono samples, and the loudness of its channels.
pub(crate) struct DecodedRegion {
    pub(crate) audio: DecodedAudio,
    pub(crate) loudness: Loudness,
    /// The whole-track decode ran past its `max_secs` with audio left: it
    /// holds only the start of the track.
    pub(crate) truncated: bool,
}

/// Which span of the track to decode.
#[derive(Clone, Copy)]
enum Region {
    /// The whole track, start to finish, keeping at most `max_secs` of
    /// it.
    Full { max_secs: f64 },
    /// `len_secs` of audio starting `start_secs` into the track. The
    /// decoder seeks to `start_secs`; collection stops after `len_secs`
    /// of mono samples (or at end-of-stream, whichever comes first).
    Window { start_secs: f64, len_secs: f64 },
}

/// Decode the entire audio file to mono `f32`. Used by the waveform
/// pass on normal-length tracks (and acoustics, which reuses the same
/// decode) so the result reflects the whole track.
///
/// A track longer than `max_secs` keeps only its first `max_secs` and is
/// reported `truncated`: a file whose container records no length can
/// still be hours long, and the samples it holds are kept in memory.
pub(crate) fn decode_full(path: &Path, max_secs: f64) -> Result<DecodedRegion, AnalysisError> {
    decode_region(path, Region::Full { max_secs })
}

/// Decode `len_secs` of audio starting `start_secs` into the track,
/// seeking to the offset rather than decoding the lead-in. Used to pull
/// a centered analysis window (BPM/key, and acoustics on long tracks)
/// without paying for the material outside it.
pub(crate) fn decode_window(
    path: &Path,
    start_secs: f64,
    len_secs: f64,
) -> Result<DecodedRegion, AnalysisError> {
    decode_region(
        path,
        Region::Window {
            start_secs: start_secs.max(0.0),
            len_secs: len_secs.max(0.0),
        },
    )
}

fn decode_region(path: &Path, region: Region) -> Result<DecodedRegion, AnalysisError> {
    let path_label = path.display().to_string();

    let file = std::fs::File::open(path).map_err(|source| AnalysisError::OpenFailed {
        path: path_label.clone(),
        source: std::sync::Arc::new(source),
    })?;
    let audio_bytes = AudioBytes::new(file).map_err(|source| AnalysisError::OpenFailed {
        path: path_label.clone(),
        source: std::sync::Arc::new(source),
    })?;
    let media_source = MediaSourceStream::new(Box::new(audio_bytes), Default::default());

    let mut hint = Hint::new();
    if let Some(extension) = path.extension().and_then(|ext| ext.to_str()) {
        hint.with_extension(extension);
    }

    // 0.6's probe returns the `FormatReader` directly (no `probed.format`
    // wrapper) and takes the format/metadata options by value.
    let mut format = symphonia::default::get_probe()
        .probe(
            &hint,
            media_source,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|err| AnalysisError::DecoderError {
            path: path_label.clone(),
            message: format!("probe failed: {err}"),
        })?;

    // 0.6 moved non-codec track info out of codec parameters and made
    // `Track::codec_params` optional (`None` for unknown/non-audio
    // tracks), so the old `CODEC_TYPE_NULL` scan becomes "the default
    // audio track, if it carries audio codec parameters". The Copy values
    // and the decoder are pulled out in this block so the immutable borrow
    // of `format` ends before the seek / decode loop borrows it mutably.
    let (track_id, sample_rate, mut decoder) = {
        let track =
            format
                .default_track(TrackType::Audio)
                .ok_or_else(|| AnalysisError::NoAudioTrack {
                    path: path_label.clone(),
                })?;
        let track_id = track.id;
        let codec_params = track
            .codec_params
            .as_ref()
            .and_then(|params| params.audio())
            .ok_or_else(|| AnalysisError::NoAudioTrack {
                path: path_label.clone(),
            })?;
        let decoder = codecs()
            .make_audio_decoder(codec_params, &AudioDecoderOptions::default())
            .map_err(|err| AnalysisError::DecoderError {
                path: path_label.clone(),
                message: format!("decoder factory failed: {err}"),
            })?;
        // The rate is the decoder's, not the container's: an MP4 sample
        // entry holds its rate in sixteen bits, so an 88.2 or 96 kHz
        // stream is declared at another rate there, and only the codec's
        // own configuration, which the decoder reads, has the real one.
        let sample_rate =
            decoder
                .codec_params()
                .sample_rate
                .ok_or_else(|| AnalysisError::DecoderError {
                    path: path_label.clone(),
                    message: "no sample rate reported by decoder".to_string(),
                })?;
        (track_id, sample_rate, decoder)
    };

    // The presented span of the decoded frames: `lead` frames to drop
    // before it, and its length when the container records one.
    let presentation = if format.format_info().format == FORMAT_ID_ISOMP4 {
        mp4_presentation::read(path, track_id).map_err(|err| AnalysisError::DecoderError {
            path: path_label.clone(),
            message: format!("read the MP4 presentation: {err}"),
        })?
    } else {
        None
    };
    let lead = presentation.map_or(0, |span| span.lead_frames(sample_rate));
    let presented = presentation.and_then(|span| span.frame_count(sample_rate));

    // Plan the collection bounds for this region. `skip_samples` is the
    // mono-sample lead-in to discard, the presentation's and, when we
    // could not seek, the window's; `max_samples` caps how many mono
    // samples we keep; `full_limit` is the whole-track decode's limit.
    let (skip_samples, max_samples, full_limit) = match region {
        Region::Full { max_secs } => {
            let limit = (max_secs * sample_rate as f64) as usize;
            // One sample past the limit tells a track that runs past it
            // from one that ends on it.
            let cap = limit.saturating_add(1);
            let max = presented.map_or(cap, |presented| presented.min(cap));
            (lead, Some(max), Some(limit))
        }
        Region::Window {
            start_secs,
            len_secs,
        } => {
            let start = (start_secs * sample_rate as f64) as usize;
            let len = (len_secs * sample_rate as f64) as usize;
            let len = presented.map_or(len, |presented| len.min(presented.saturating_sub(start)));
            let max = Some(len.max(1));
            let decoded_start_secs = start_secs + lead as f64 / sample_rate as f64;
            if start_secs <= 0.0 {
                (lead, max, None)
            } else if seek_to(&mut *format, &mut *decoder, track_id, decoded_start_secs) {
                // Seek landed; decode forward from there with no lead-in
                // to drop.
                (0, max, None)
            } else {
                // Seek unsupported: decode from the top and drop the
                // lead-in as mono samples stream in.
                (lead + start, max, None)
            }
        }
    };

    let mut meter = LoudnessMeter::new(sample_rate);
    let samples = collect_samples(
        &mut *format,
        &mut *decoder,
        track_id,
        skip_samples,
        max_samples,
        &mut meter,
        &path_label,
    )?;

    Ok(DecodedRegion {
        truncated: full_limit.is_some_and(|limit| samples.len() > limit),
        audio: DecodedAudio {
            samples,
            sample_rate,
        },
        loudness: meter.finish(),
    })
}

/// Best-effort accurate seek to `start_secs`. Returns `true` when the
/// container seeked, `false` when seeking is unsupported (the caller
/// falls back to decode-and-discard). A successful seek is followed by
/// a decoder reset, as symphonia requires after a discontinuity.
fn seek_to(
    format: &mut dyn FormatReader,
    decoder: &mut dyn AudioDecoder,
    track_id: u32,
    start_secs: f64,
) -> bool {
    // 0.6's `Time` is a seconds/nanoseconds pair built from a float total;
    // a non-finite offset has no representation, so treat that as "cannot
    // seek" and let the caller fall back to decode-and-discard.
    let Some(time) = Time::try_from_secs_f64(start_secs) else {
        return false;
    };
    let seeked = format
        .seek(
            SeekMode::Accurate,
            SeekTo::Time {
                time,
                track_id: Some(track_id),
            },
        )
        .is_ok();
    if seeked {
        decoder.reset();
    }
    seeked
}

/// Drive the decode loop, collapsing every packet of `track_id` to mono,
/// dropping the first `skip_samples` mono samples, and stopping once
/// `max_samples` have been retained (or at end-of-stream). Every frame
/// retained is also metered, channel by channel, by `meter`.
fn collect_samples(
    format: &mut dyn FormatReader,
    decoder: &mut dyn AudioDecoder,
    track_id: u32,
    mut skip_samples: usize,
    max_samples: Option<usize>,
    meter: &mut LoudnessMeter,
    path_label: &str,
) -> Result<Vec<f32>, AnalysisError> {
    let mut samples: Vec<f32> = Vec::new();
    // Reused across packets so the interleaved copy does not reallocate
    // every iteration.
    let mut interleaved: Vec<f32> = Vec::new();
    // Whether the decoder rejected a packet of the track, and whether it
    // accepted one. A stream the decoder rejects every packet of holds no
    // audio it can read: a failure, not a silent track. A packet it
    // accepts counts even when it yields no frames — gapless trimming
    // drops a whole packet of encoder delay or padding by design.
    let mut rejected_any = false;
    let mut accepted_any = false;

    loop {
        let packet = match format.next_packet() {
            Ok(Some(packet)) => packet,
            // 0.6 signals end-of-media as `Ok(None)`; an IO `UnexpectedEof`
            // is now a genuine error rather than the terminator.
            Ok(None) => break,
            Err(err) => {
                return Err(AnalysisError::DecoderError {
                    path: path_label.to_string(),
                    message: format!("read packet: {err}"),
                });
            }
        };

        if packet.track_id != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(buffer) => buffer,
            // A bad packet should not abort the whole decode; symphonia
            // recommends skipping and continuing. Real-world files
            // occasionally have a corrupted frame in the middle, and the
            // first packet after a seek can also surface as a recoverable
            // decode error.
            Err(SymphoniaError::DecodeError(_)) => {
                rejected_any = true;
                continue;
            }
            Err(err) => {
                return Err(AnalysisError::DecoderError {
                    path: path_label.to_string(),
                    message: format!("decode packet: {err}"),
                });
            }
        };

        accepted_any = true;

        // 0.6 removed `SampleBuffer`; copy the decoded audio into an
        // interleaved `f32` scratch buffer via the audio-buffer API.
        // `num_planes` is the channel count for interleaved audio.
        let channel_count = decoded.num_planes().max(1);
        interleaved.resize(decoded.samples_interleaved(), 0.0);
        decoded.copy_to_slice_interleaved(&mut interleaved);
        for sample in &mut interleaved {
            if !sample.is_finite() {
                *sample = 0.0;
            }
        }
        meter.set_layout(decoded.spec().channels(), channel_count);

        // Collapse to mono on the fly, honoring the lead-in skip and the
        // collection cap so a windowed decode never materializes more
        // than the window it was asked for. The mono sample is the mean
        // of the channels; if any one saturates we accept the attenuation.
        // It is summed in f64, so channels far beyond full scale cannot
        // overflow the sum.
        let inverse = 1.0 / channel_count as f64;
        for frame in interleaved.chunks_exact(channel_count) {
            if skip_samples > 0 {
                skip_samples -= 1;
                continue;
            }
            meter.push_frame(frame);
            let sum: f64 = frame.iter().copied().map(f64::from).sum();
            samples.push((sum * inverse) as f32);
            if max_samples.is_some_and(|cap| samples.len() >= cap) {
                return Ok(samples);
            }
        }
    }

    if rejected_any && !accepted_any {
        return Err(AnalysisError::DecoderError {
            path: path_label.to_string(),
            message: "the decoder rejected every packet of the audio track".to_string(),
        });
    }
    Ok(samples)
}

#[cfg(test)]
mod tests {
    use super::{decode_full, decode_window};
    use tempfile::TempDir;

    /// Write a mono 16-bit PCM WAV whose samples are a linear ramp from
    /// −1 to +1, so each sample's value uniquely encodes its frame index
    /// (`value ≈ index / (frames − 1) · 2 − 1`). That lets a decode test
    /// recover *where* in the track a returned sample came from and so
    /// assert that a seek landed at the requested offset.
    fn write_ramp_wav(path: &std::path::Path, sample_rate: u32, frames: u32) {
        let data_len = frames * 2; // 16-bit mono
        let mut bytes = Vec::with_capacity(44 + data_len as usize);
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
        bytes.extend_from_slice(&sample_rate.to_le_bytes());
        bytes.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
        bytes.extend_from_slice(&2u16.to_le_bytes()); // block align
        bytes.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for i in 0..frames {
            let normalized = (i as f64 / (frames - 1) as f64) * 2.0 - 1.0;
            let sample = (normalized * 32767.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes).expect("write wav fixture");
    }

    /// Recover a sample's original frame index from its ramp value.
    fn recovered_index(value: f32, frames: u32) -> f64 {
        ((value as f64 + 1.0) / 2.0) * (frames - 1) as f64
    }

    /// Silent MPEG-1 audio at 44.1 kHz: `frame_count` frames that open
    /// with `header` and carry a zeroed payload, which allocates no bits to
    /// any subband.
    fn write_silent_mpeg_audio(
        path: &std::path::Path,
        header: [u8; 4],
        frame_len: usize,
        frame_count: usize,
    ) {
        let mut frame = header.to_vec();
        frame.resize(frame_len, 0);
        std::fs::write(path, frame.repeat(frame_count)).expect("write mpeg fixture");
    }

    /// A whole-track decode keeps at most its limit, and says when the
    /// track ran past it; a track that ends on the limit is whole.
    #[test]
    fn the_whole_track_decode_stops_at_its_limit() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("two-seconds.wav");
        let samples = crate::test_audio::sine(8_000, 2.0, 440.0, 0.1);
        crate::test_audio::write_float_wav(&path, 8_000, 1, &samples);

        let capped = decode_full(&path, 1.0).expect("decode the fixture");
        assert!(capped.truncated);
        assert!(capped.audio.samples.len() <= 8_001);

        let whole = decode_full(&path, 2.0).expect("decode the fixture");
        assert!(!whole.truncated);
        assert_eq!(whole.audio.samples.len(), samples.len());
    }

    #[test]
    fn a_sample_that_is_not_a_number_is_read_as_silence() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("nonfinite.wav");
        let mut samples = crate::test_audio::sine(48_000, 4.0, 1_000.0, 0.1);
        samples[1_000] = f32::NAN;
        samples[2_000] = f32::INFINITY;
        crate::test_audio::write_float_wav(&path, 48_000, 1, &samples);

        let region =
            decode_full(&path, crate::LONG_TRACK_THRESHOLD_SECS).expect("decode the fixture");

        assert!(region.audio.samples.iter().all(|sample| sample.is_finite()));
        assert_eq!(region.audio.samples[1_000], 0.0);
        assert_eq!(region.audio.samples[2_000], 0.0);
        let integrated = region.loudness.integrated().expect("the tone is measured");
        assert!(
            (integrated - -23.0).abs() < 0.1,
            "the tone after them reads as it is: {integrated}"
        );
    }

    #[test]
    fn channels_far_beyond_full_scale_mix_to_a_number() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("beyond.wav");
        let mut interleaved = vec![0.0; 640];
        interleaved.extend([f32::MAX, f32::MAX]);
        crate::test_audio::write_float_wav(&path, 48_000, 2, &interleaved);

        let region =
            decode_full(&path, crate::LONG_TRACK_THRESHOLD_SECS).expect("decode the fixture");

        assert_eq!(region.audio.samples.last(), Some(&f32::MAX));
    }

    #[test]
    fn channels_are_metered_before_they_are_mixed() {
        // Opposite polarity: the mono mix is silent, the channels are not.
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("opposite.wav");
        let tone = crate::test_audio::sine(48_000, 4.0, 1_000.0, 0.1);
        let interleaved: Vec<f32> = tone.iter().flat_map(|sample| [*sample, -*sample]).collect();
        crate::test_audio::write_float_wav(&path, 48_000, 2, &interleaved);

        let region =
            decode_full(&path, crate::LONG_TRACK_THRESHOLD_SECS).expect("decode the fixture");

        assert!(region.audio.samples.iter().all(|sample| *sample == 0.0));
        let integrated = region
            .loudness
            .integrated()
            .expect("the channels are measured");
        assert!(
            (integrated - -20.0).abs() < 0.1,
            "both channels count: {integrated}"
        );
    }

    #[test]
    fn decode_full_reads_the_older_mpeg_audio_layers_an_mp3_file_may_hold() {
        // Layers I and II also travel in `.mp3` files, and play.
        let layer_one = ([0xFF, 0xFF, 0x90, 0x00], 312, 384); // 288 kbps
        let layer_two = ([0xFF, 0xFD, 0x90, 0x00], 522, 1152); // 160 kbps
        for (header, frame_len, samples_per_frame) in [layer_one, layer_two] {
            let dir = TempDir::new().expect("temp dir");
            let path = dir.path().join("older-layer.mp3");
            write_silent_mpeg_audio(&path, header, frame_len, 100);

            let audio = decode_full(&path, crate::LONG_TRACK_THRESHOLD_SECS)
                .expect("decode an older MPEG audio layer")
                .audio;
            assert_eq!(audio.sample_rate, 44_100);
            assert_eq!(audio.samples.len(), 100 * samples_per_frame);
        }
    }

    #[test]
    fn decode_full_reads_the_whole_track() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("ramp.wav");
        let sample_rate = 8_000;
        let frames = sample_rate * 4; // 4 s
        write_ramp_wav(&path, sample_rate, frames);

        let audio = decode_full(&path, crate::LONG_TRACK_THRESHOLD_SECS)
            .expect("decode full")
            .audio;
        assert_eq!(audio.sample_rate, sample_rate);
        assert_eq!(audio.samples.len(), frames as usize);
    }

    /// PCM whose bytes spell `TAG` 128 bytes before the end of a WAV is
    /// audio, not an ID3v1 tag: the RIFF container says where its data
    /// ends (#346, A7-24).
    #[test]
    fn decode_full_reads_a_wav_whose_last_samples_spell_tag() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("ramp.wav");
        let sample_rate = 8_000;
        let frames = sample_rate;
        write_ramp_wav(&path, sample_rate, frames);
        let mut bytes = std::fs::read(&path).expect("read wav fixture");
        let tag_start = bytes.len() - 128;
        bytes[tag_start..tag_start + 3].copy_from_slice(b"TAG");
        std::fs::write(&path, bytes).expect("write wav fixture");

        let audio = decode_full(&path, crate::LONG_TRACK_THRESHOLD_SECS)
            .expect("decode full")
            .audio;
        assert_eq!(audio.samples.len(), frames as usize);
    }

    #[test]
    fn decode_window_seeks_to_the_requested_offset() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("ramp.wav");
        let sample_rate = 8_000;
        let frames = sample_rate * 4; // 4 s
        write_ramp_wav(&path, sample_rate, frames);

        // Pull 1 s starting 2 s in — the centre of the file.
        let audio = decode_window(&path, 2.0, 1.0).expect("decode window").audio;
        assert_eq!(audio.sample_rate, sample_rate);
        // Roughly one second of samples (seek lands on a frame boundary).
        let collected = audio.samples.len() as i64;
        assert!(
            (collected - sample_rate as i64).abs() < 256,
            "expected ~{sample_rate} samples, got {collected}"
        );
        // The first returned sample must come from ~frame 16_000 (2 s in),
        // proving the seek positioned the read rather than starting at 0.
        // A container seek lands on the packet boundary containing the
        // timestamp (WAV packs 1024 frames per packet), so allow a packet
        // of slack — that 0.13 s is negligible against a 120 s window.
        let first_index = recovered_index(audio.samples[0], frames);
        assert!(
            (first_index - (2.0 * sample_rate as f64)).abs() < 2_048.0,
            "seek landed at frame {first_index}, expected ~{}",
            2.0 * sample_rate as f64
        );
    }

    /// One second of a 440 Hz sine — one fixture per container and codec
    /// (generated with ffmpeg; see `testdata/`).
    fn assert_sine_decodes(name: &str) -> super::DecodedAudio {
        assert_sine_decodes_at(name, 44_100)
    }

    fn assert_sine_decodes_at(name: &str, sample_rate: u32) -> super::DecodedAudio {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata")
            .join(name);
        let audio = decode_full(&path, crate::LONG_TRACK_THRESHOLD_SECS)
            .expect("decode the fixture")
            .audio;
        assert_eq!(audio.sample_rate, sample_rate);
        let seconds = audio.samples.len() as f64 / f64::from(sample_rate);
        assert!((seconds - 1.0).abs() < 0.05, "{name}: decoded {seconds} s");
        let peak = audio
            .samples
            .iter()
            .fold(0.0_f32, |peak, s| peak.max(s.abs()));
        assert!(peak > 0.1, "{name}: decoded silence");
        audio
    }

    #[test]
    fn a_stream_whose_every_packet_is_undecodable_fails_to_decode() {
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata")
            .join("sine-alac.m4a");
        let mut bytes = std::fs::read(fixture).expect("read the fixture");
        let mdat = bytes
            .windows(4)
            .position(|window| window == b"mdat")
            .expect("the fixture has an mdat box");
        let size = u32::from_be_bytes(bytes[mdat - 4..mdat].try_into().expect("box size"));
        let payload = mdat + 4..mdat - 4 + usize::try_from(size).expect("size");
        // A payload of 0x55 bytes is one the ALAC decoder rejects packet
        // by packet (a recoverable decode error each time), rather than
        // failing outright or reading as an empty frame.
        for byte in &mut bytes[payload] {
            *byte = 0x55;
        }
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("corrupt-alac.m4a");
        std::fs::write(&path, bytes).expect("write the corrupted copy");

        assert!(matches!(
            decode_full(&path, crate::LONG_TRACK_THRESHOLD_SECS),
            Err(crate::AnalysisError::DecoderError { .. })
        ));
    }

    #[test]
    fn decode_full_reads_aac_and_apple_lossless_m4a() {
        let _ = assert_sine_decodes("sine-aac.m4a");
        let _ = assert_sine_decodes("sine-alac.m4a");
    }

    #[test]
    fn decode_full_reads_aac_above_the_rate_an_mp4_sample_entry_can_hold() {
        let _ = assert_sine_decodes_at("sine-aac-96k.m4a", 96_000);
    }

    #[test]
    fn decode_full_reads_a_flac_followed_by_an_id3v1_tag_to_its_last_sample() {
        let plain = assert_sine_decodes("sine.flac");
        let tagged = assert_sine_decodes("sine-id3v1.flac");
        assert_eq!(plain.samples.len(), 44_100);
        assert_eq!(tagged.samples, plain.samples);
    }

    #[test]
    fn decode_full_reads_big_and_little_endian_aiff_alike() {
        let plain = assert_sine_decodes_at("sine.aiff", 8_000);
        let aifc = assert_sine_decodes_at("sine-sowt.aifc", 8_000);
        assert_eq!(plain.samples.len(), 8_000);
        assert_eq!(aifc.samples, plain.samples);
    }

    /// A 2 ms burst half a second into one second of silence, in AAC,
    /// with the encoder's priming recorded by an edit list or by iTunes'
    /// `iTunSMPB` (see `testdata/`). GStreamer plays the burst's first
    /// sample above 0.3 at frame 22,054 of 44,100 in both.
    fn burst_onset_and_length(name: &str, region: Option<(f64, f64)>) -> (usize, usize) {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata")
            .join(name);
        let audio = match region {
            None => decode_full(&path, crate::LONG_TRACK_THRESHOLD_SECS),
            Some((start_secs, len_secs)) => decode_window(&path, start_secs, len_secs),
        }
        .expect("decode m4a")
        .audio;
        let onset = audio
            .samples
            .iter()
            .position(|sample| sample.abs() > 0.3)
            .expect("the burst");
        (onset, audio.samples.len())
    }

    #[test]
    fn aac_m4a_decodes_without_the_encoder_priming() {
        for name in ["click-aac.m4a", "click-aac-itunsmpb.m4a"] {
            let (onset, len) = burst_onset_and_length(name, None);
            assert!(
                onset.abs_diff(22_054) <= 8,
                "{name}: burst at frame {onset}"
            );
            assert_eq!(len, 44_100, "{name}: presented length");
        }
    }

    #[test]
    fn aac_m4a_window_starts_on_the_presented_timeline() {
        let (onset, len) = burst_onset_and_length("click-aac.m4a", Some((0.25, 10.0)));
        // A seek lands on the AAC packet holding the target, up to 1,024
        // frames early.
        let expected = 22_054 - 11_025;
        assert!(
            expected <= onset + 8 && onset <= expected + 1_024 + 8,
            "burst at frame {onset} of the window, expected ~{expected}"
        );
        // The window stops at the end of the presented audio, not of the
        // padding.
        assert!(len <= 44_100 - 11_025 + 1_024, "window of {len} frames");
    }

    #[test]
    fn decode_full_reads_opus() {
        let _ = assert_sine_decodes_at("sine.opus", 48_000);
    }

    #[test]
    fn decode_window_from_zero_starts_at_the_top() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("ramp.wav");
        let sample_rate = 8_000;
        let frames = sample_rate * 4;
        write_ramp_wav(&path, sample_rate, frames);

        // start_secs == 0 takes the no-seek fast path; the first sample is
        // frame 0 and we collect the requested span.
        let audio = decode_window(&path, 0.0, 1.0).expect("decode window").audio;
        assert!(recovered_index(audio.samples[0], frames) < 8.0);
        let collected = audio.samples.len() as i64;
        assert!((collected - sample_rate as i64).abs() < 256);
    }
}
